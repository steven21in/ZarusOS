//! Installing on the internal SSD from the USB stick we started from, and "Restart into
//! Windows". Settings > Storage > Partitions has the button; `ssd install` does the same
//! into a partition of ours that is there already.
//!
//! `find` says where it can go: a partition of ours (nvme::fence), or else the largest space
//! no partition uses, where nvme::newpart makes one. Windows has to give up that space first,
//! with its own Disk Management: we never shrink or move a partition, and delete none but ours
//! (`remove`, started from the stick).
//!
//! Before and after, the first and last MiB of every other partition (and, while copying,
//! both partition tables) are checksummed; the install reports whether they are unchanged.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use spin::Mutex;

use crate::disks;
use crate::fat::Volume;
use crate::nvme::newpart::{self, Room};
use crate::println;

/// Never copied from the stick: the swap file (made fresh where it's needed) and
/// Windows' own folder on removable drives.
const SKIP: [&str; 3] = ["SWAP.BIN", "System Volume Information", "EFI"];

/// Where an install can go.
#[derive(Clone)]
pub enum Place {
    /// A partition of ours is there already (its size in blocks).
    Ours(u64),
    Free(Room),
    /// The largest free space is too small (blocks).
    Small(u64),
    /// No SSD, or one we leave alone, and why.
    No(String),
}

#[derive(Clone)]
pub enum Stage {
    Idle,
    /// What it is doing, and how far it is (0 to 1000).
    Working(&'static str, u32),
    Done,
    Failed(String),
    Removed,
}

pub static STAGE: Mutex<Stage> = Mutex::new(Stage::Idle);
/// How many blocks were written when copying began, and how many there are to write.
static COPYING: Mutex<Option<(u64, u64)>> = Mutex::new(None);

/// What is going on, with the copy's progress as of now.
pub fn stage() -> Stage {
    let s = STAGE.lock().clone();
    match (s, *COPYING.lock()) {
        (Stage::Working(t, _), Some((from, all))) => {
            let n = crate::nvme::WRITTEN.load(Ordering::Relaxed).saturating_sub(from);
            Stage::Working(t, (n * 1000 / all.max(1)).min(999) as u32)
        }
        (s, _) => s,
    }
}

/// Installing: no going to sleep halfway.
pub fn working() -> bool {
    matches!(*STAGE.lock(), Stage::Working(..))
}

/// Look at the drive (reads it; not while holding the desktop).
pub fn find() -> Place {
    if let Ok(f) = crate::nvme::fence_again() {
        return Place::Ours(f.blocks());
    }
    if crate::nvme::init().is_err_and(|e| e.contains("no NVMe")) {
        return Place::No(String::from("no SSD found (the Surface Go with 64 GB has none that can be used)"));
    }
    match newpart::room() {
        Ok(Some(r)) if r.blocks() >= newpart::LEAST => Place::Free(r),
        Ok(r) => Place::Small(r.map_or(0, |r| r.blocks())),
        Err(e) => Place::No(e),
    }
}

/// Install where `find` said. `Free`: with everything on the stick, so the system comes up as
/// it is now; `Ours`: the system only, what is on the partition stays.
pub fn run(place: Place) {
    {
        let mut s = STAGE.lock();
        if matches!(*s, Stage::Working(..)) {
            return;
        }
        *s = Stage::Working("Getting the SSD ready", 0);
    }
    finish(to(place));
}

/// Delete our partition and its start entry, started from the stick. Windows' partitions stay,
/// and so does the space: Windows takes it back with its own Disk Management.
pub fn remove() {
    {
        let mut s = STAGE.lock();
        if matches!(*s, Stage::Working(..)) {
            return;
        }
        *s = Stage::Working("Removing it from the SSD", 0);
    }
    let r = take_away();
    match &r {
        Ok(()) => println!("ssd remove: done, all other partitions unchanged"),
        Err(e) => println!("ssd remove: {e}"),
    }
    *STAGE.lock() = match r {
        Ok(()) => Stage::Removed,
        Err(e) => Stage::Failed(e),
    };
}

fn take_away() -> Result<(), String> {
    if disks::booted_from_ssd() {
        return Err(String::from("running from the SSD: start from the USB stick to remove it"));
    }
    if let Some(b) = crate::battery::state().filter(|b| !b.ac && b.percent < 10) {
        return Err(format!("The battery is at {}%. Plug in the charger first.", b.percent));
    }
    let f = crate::nvme::fence_again()?;
    let before = edges(Some(f.first))?;
    newpart::remove(f)?;
    if edges(None)? != before {
        return Err(String::from("another partition changed: please report this"));
    }
    crate::bootdev::forget(&f);
    // (An install that left its entry to the stick's next start: there is nothing to start now.)
    let _ = crate::fat::stick_volume().and_then(|v| match v.lookup(&format!("{}\\{}", crate::sysfiles::DIR, crate::bootdev::SSDINST))? {
        (_, Some(e)) => v.delete_entry(&e),
        _ => Ok(()),
    });
    Ok(())
}

fn finish(r: Result<String, String>) {
    *COPYING.lock() = None;
    match &r {
        Ok(m) => println!("{m}"),
        Err(e) => println!("ssd install: {e}"),
    }
    *STAGE.lock() = match r {
        Ok(_) => Stage::Done,
        Err(e) => Stage::Failed(e),
    };
}

fn to(place: Place) -> Result<String, String> {
    let Place::Free(room) = place else {
        crate::nvme::fence_again()?;
        // One that was cut off goes on as a new one.
        let (_, whole) = Volume::open(disks::SSD)?.lookup(&format!("{}\\{}", crate::sysfiles::DIR, crate::bootdev::BOOTSET)).unwrap_or((0, None));
        return install(whole.is_none());
    };
    if disks::booted_from_ssd() {
        return Err(String::from("already running from the SSD"));
    }
    if let Some(b) = crate::battery::state().filter(|b| !b.ac && b.percent < 30) {
        return Err(format!("The battery is at {}%. Plug in the charger first.", b.percent));
    }
    // Room for everything on the stick, before anything is written.
    let need = to_copy(&crate::fat::stick_volume()?)? + (1 << 21);
    if need > room.blocks() {
        return Err(format!("The files on the stick need {} GB, more than the free space.", (need * 512).div_ceil(1_000_000_000)));
    }
    let before = edges(None)?;
    newpart::create(room)?;
    let f = crate::nvme::fence_again()?;
    if (f.first, f.last) != (room.first, room.last) {
        return Err(String::from("the new partition isn't where it should be"));
    }
    let done = install(true)?;
    if edges(Some(f.first))? != before {
        return Err(String::from("another partition changed: please report this"));
    }
    Ok(done)
}

fn crc(lba: u64, n: usize) -> Result<u32, String> {
    crate::nvme::read(lba, n).map(|b| crate::sysfiles::crc32(&b))
}

/// (what, crc32) for the first and last MiB of every partition but the one at `ours`.
fn edges(ours: Option<u64>) -> Result<Vec<(String, u32)>, String> {
    let mut out = Vec::new();
    for p in crate::nvme::partitions()? {
        if Some(p.first) == ours {
            continue;
        }
        let len = p.last - p.first + 1;
        let n = len.min(2048) as usize;
        let name = if p.name.is_empty() { String::from(p.kind) } else { p.name.clone() };
        out.push((format!("{name}: first MiB"), crc(p.first, n)?));
        out.push((format!("{name}: last MiB"), crc(p.last + 1 - n as u64, n)?));
    }
    Ok(out)
}

/// (what, crc32) for every area outside our partition that we watch.
fn guard() -> Result<Vec<(String, u32)>, String> {
    let fence = crate::nvme::fence()?;
    let mut out = Vec::new();
    out.push((String::from("partition table"), crc(0, 34)?));
    let hdr = crate::nvme::read(1, 1)?;
    let backup = u64::from_le_bytes(hdr[32..40].try_into().unwrap());
    if backup > 33 {
        out.push((String::from("backup partition table"), crc(backup - 32, 33)?));
    }
    out.extend(edges(Some(fence.first))?);
    Ok(out)
}

/// `ssd guard`: print the checksums (to compare by hand before/after anything).
pub fn guard_command() {
    match guard() {
        Ok(g) => {
            for (what, c) in g {
                println!("  {c:08x}  {what}");
            }
        }
        Err(e) => println!("ssd guard: {e}"),
    }
}

fn install(user_files: bool) -> Result<String, String> {
    let fence = crate::nvme::fence_again()?;
    if disks::booted_from_ssd() {
        return Err(String::from("already running from the SSD: start from the stick (Volume Down + Power) to install again"));
    }
    let (src, kernel) = crate::fat::boot_volume()?;
    if src.disk() == disks::SSD {
        return Err(String::from("started from the SSD already"));
    }
    let before = guard()?;
    println!("ssd install: {} areas outside our partition checksummed", before.len());

    let dst = Volume::open(disks::SSD)?;
    let all = if user_files { to_copy(&src)? } else { system_blocks(&src)? };
    *COPYING.lock() = Some((crate::nvme::WRITTEN.load(Ordering::Relaxed), all));
    *STAGE.lock() = Stage::Working("Copying files", 0);
    let _bulk = Bulk::start();
    // 1. The kernel, where the firmware looks for it.
    println!("ssd install: kernel ({} KiB)", kernel.size / 1024);
    let data = src.read_file(&kernel)?;
    let root = dst.folder(0);
    let efi = match dst.find_name(root, "EFI")? {
        Some(e) => e.first,
        None => dst.create_dir_in(root, "EFI")?.first,
    };
    if dst.find_name(efi, "BOOT")?.is_none() {
        dst.create_dir_in(efi, "BOOT")?;
    }
    dst.write_path("EFI\\BOOT\\BOOTX64.EFI", &data)?;
    // 2. System files (and the user's files unless asked not to).
    let only: Option<&[&str]> = if user_files { None } else { Some(&[crate::sysfiles::DIR]) };
    let (disk, start) = (src.disk(), src_start(&src)?);
    let files = crate::files::copy_top_folder(disk, start, &dst, only, &SKIP, |name| println!("ssd install: copying {name}"))?;
    // 3. Ask the next start to make the firmware boot entry.
    dst.write_path("ZARUS\\BOOTSET.TXT", b"Keep the firmware entry for this partition first.\r\n")?;
    crate::nvme::flush();
    // The firmware's entry, now; if it doesn't take it, the stick makes it when it starts next.
    let part = crate::nvme::partitions()?.iter().find(|p| p.first == fence.first).map_or(0, |p| p.number);
    let entry = after_all(&before)?;
    if crate::bootdev::start_from(part, &fence) {
        return Ok(format!("Installed on the SSD ({files} files + kernel, partition blocks {}..={}); {entry}. The next start is from there.", fence.first, fence.last));
    }
    src.write_path(&format!("{}\\{}", crate::sysfiles::DIR, crate::bootdev::SSDINST), b"Make the SSD's boot entry at the next start.\r\n")?;

    Ok(format!(
        "Installed on the SSD ({} files + kernel, partition blocks {}..={}). Leave the stick in and restart: that start makes the boot entry and moves to the SSD.",
        files, fence.first, fence.last
    ))
}

/// Has anything outside our partition changed since `before`?
fn after_all(before: &[(String, u32)]) -> Result<String, String> {
    let after = guard()?;
    let changed: Vec<&String> = before.iter().zip(&after).filter(|(a, b)| a != b).map(|(a, _)| &a.0).collect();
    if before.len() != after.len() || !changed.is_empty() {
        println!("ssd install: WARNING, changed outside our partition: {changed:?}");
        return Err(String::from("an area outside our partition changed: please report this"));
    }
    Ok(format!("all {} areas outside our partition unchanged", after.len()))
}

/// Blocks in use on the stick, without the swap file.
fn to_copy(v: &Volume) -> Result<u64, String> {
    let (all, free) = v.space()?;
    let swap = v.root_file(b"SWAP    BIN")?.map_or(0, |e| e.size as u64);
    Ok((all - free).saturating_sub(swap) / 512)
}

/// Blocks in use by the kernel and \\ZARUS\\ on the stick, roughly.
fn system_blocks(v: &Volume) -> Result<u64, String> {
    fn size(v: &Volume, dir: u32, depth: usize) -> Result<u64, String> {
        let mut n = 0;
        for e in v.list_dir(dir)?.iter().filter(|e| e.name != "." && e.name != "..") {
            n += if !e.is_dir { (e.size as u64).div_ceil(512) } else if depth < 8 { size(v, e.first, depth + 1)? } else { 0 };
        }
        Ok(n)
    }
    size(v, v.dir_cluster(crate::sysfiles::DIR)?, 0)
}

/// While it lives, writes to our partition aren't flushed one by one.
struct Bulk;

impl Bulk {
    fn start() -> Bulk {
        crate::nvme::BULK.store(true, Ordering::SeqCst);
        Bulk
    }
}

impl Drop for Bulk {
    fn drop(&mut self) {
        crate::nvme::BULK.store(false, Ordering::SeqCst);
        crate::nvme::flush();
    }
}

/// The block where a volume starts on its disk (USB sticks: 0 or a partition).
fn src_start(v: &Volume) -> Result<u64, String> {
    Ok(v.start_block())
}

/// `ssd install`: copy Zarus OS to the SSD partition.
pub fn command(user_files: bool) {
    if !working() {
        finish(install(user_files));
    }
}

/// Leave the marker that makes the next start hand over to Windows Boot Manager.
pub fn next_start_windows() -> Result<(), String> {
    let (v, _) = crate::fat::boot_volume()?;
    let root = v.folder(0);
    if v.find_name(root, crate::sysfiles::DIR)?.is_none() {
        v.create_dir_in(root, crate::sysfiles::DIR)?;
    }
    v.write_path(&format!("{}\\{}", crate::sysfiles::DIR, crate::bootdev::NEXTWIN), b"Start Windows next.\r\n")?;
    crate::nvme::flush();
    Ok(())
}
