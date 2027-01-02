//! One list of the disks our FAT code can use: USB storage devices (0, 1, ...) and
//! our own partition on the internal SSD (`SSD`), which looks like a whole disk
//! starting at block 0. Nothing outside that partition can be named from here.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

/// Disk number of the Zarus OS partition on the SSD.
pub const SSD: usize = 64;

/// Reads, blocks read, writes and blocks written since the start (`stick` shows them).
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn note(what: usize, blocks: u64) {
    COUNTS[what].fetch_add(1, Ordering::Relaxed);
    COUNTS[what + 1].fetch_add(blocks, Ordering::Relaxed);
}

/// What programs saved: folder -> (saves, bytes).
static SAVED: spin::Mutex<alloc::collections::BTreeMap<String, (u32, u64)>> = spin::Mutex::new(alloc::collections::BTreeMap::new());

/// A program's file was saved (`stick files` shows the folders with the most).
pub fn note_save(path: &str, bytes: usize) {
    let folder = path.rsplit_once('\\').map_or("", |p| p.0);
    let mut m = SAVED.lock();
    if m.len() < 2000 || m.contains_key(folder) {
        let e = m.entry(String::from(folder)).or_default();
        *e = (e.0 + 1, e.1 + bytes as u64);
    }
}

/// `stick files`: the folders that most was saved in.
pub fn saves() -> Vec<String> {
    let mut all: Vec<(u64, u32, String)> = SAVED.lock().iter().map(|(f, &(n, b))| (b, n, f.clone())).collect();
    all.sort_unstable_by(|a, b| b.cmp(a));
    all.into_iter().take(15).map(|(b, n, f)| alloc::format!("{:>8} KiB in {n:>5} saves  \\{f}", b / 1024)).collect()
}

/// What was read and written since the start.
pub fn traffic() -> String {
    let [r, rb, w, wb] = [0, 1, 2, 3].map(|i| COUNTS[i].load(Ordering::Relaxed));
    alloc::format!("{r} reads ({} KiB), {w} writes ({} KiB) since the start; longest wait for a USB drive {} ms", rb / 2, wb / 2, crate::usbstorage::longest_ms())
}

pub fn read(disk: usize, lba: u64, count: usize) -> Result<Vec<u8>, String> {
    note(0, count as u64);
    if disk == SSD {
        return crate::nvme::part_read(lba, count);
    }
    // (In pieces: other programs get their turn in between.)
    let mut out = Vec::with_capacity(count * 512);
    for at in (0..count).step_by(PIECE) {
        let n = PIECE.min(count - at);
        out.append(&mut crate::usbstorage::read(disk, lba + at as u64, n)?);
    }
    Ok(out)
}

/// Blocks a USB drive reads or writes in one turn.
const PIECE: usize = 128;

pub fn write(disk: usize, lba: u64, data: &[u8]) -> Result<(), String> {
    note(2, data.len() as u64 / 512);
    if disk == SSD {
        return crate::nvme::part_write(lba, data);
    }
    if data.len() <= PIECE * 512 {
        return crate::usbstorage::write(disk, lba, data);
    }
    let block = block_size(disk).unwrap_or(512);
    for (i, part) in data.chunks(PIECE * block).enumerate() {
        crate::usbstorage::write(disk, lba + (i * PIECE) as u64, part)?;
    }
    Ok(())
}

pub fn block_size(disk: usize) -> Option<usize> {
    if disk == SSD {
        return crate::nvme::part_blocks().map(|_| 512);
    }
    crate::usbstorage::facts(disk).map(|f| f.0)
}

/// (name, size in blocks)
pub fn describe(disk: usize) -> Option<(String, u64)> {
    if disk == SSD {
        return crate::nvme::part_blocks().map(|b| (String::from("Zarus OS (SSD)"), b));
    }
    crate::usbstorage::facts(disk).map(|f| (f.2, f.1))
}

/// Every disk there is: USB ones, then the SSD partition once it passed its checks.
pub fn list() -> Vec<usize> {
    let mut v: Vec<usize> = (0..crate::usbstorage::count()).collect();
    if crate::nvme::fence().is_ok() {
        v.push(SSD);
    }
    v
}

/// Did the firmware start us from the SSD (our partition), not a USB stick?
pub fn booted_from_ssd() -> bool {
    let (nvme, guid) = crate::bootdev::booted();
    nvme && crate::nvme::fence().is_ok_and(|f| guid == Some(f.guid))
}
