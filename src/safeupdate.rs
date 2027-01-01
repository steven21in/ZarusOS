//! Updates that undo themselves: the old system stays beside the new one until the new
//! one has shown that it works (the idea of Android's A/B updates; no code from there).
//! Everything is in \ZARUS\ on our own disk or partition.
//!
//! - Two kernels, KERNELA.EFI and KERNELB.EFI. The firmware starts a small program
//!   (apps/starter, as \EFI\BOOT\BOOTX64.EFI) that picks one, as START.TXT says
//!   (startfile.rs). An update writes the kernel that isn't running.
//! - A new kernel is on trial: it may try to start twice, and has to show the desktop
//!   for a few seconds (`watch`). If it crashes or takes too long it restarts the machine,
//!   and after the second time the starter goes back to the old kernel. A hang so hard
//!   that no interrupt runs needs the power button, which counts the same.
//! - System files (Draw, the browser, chip firmware...) that an update replaces are moved
//!   to \ZARUS\OLD first. When the old kernel comes back it reads those, then puts them
//!   back in place; when the new one has proven itself they are deleted.
//!
//! An update cut off half-way is undone the same way at the next start.
//!
//! The first update made by a kernel with this code moves the system over to the two
//! kernels. Until then (and on a fresh stick) BOOTX64.EFI is the kernel itself.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed, Ordering::SeqCst};

use crate::fat::Volume;
use crate::startfile::{FILE, KERNELS, Phase, State, TRIES};
use crate::sysfiles::DIR;
use crate::{println, time};

/// In \ZARUS\: the files the update under way (or on trial) replaced.
pub const OLD: &str = "OLD";
const STARTER: &str = "STARTER.EFI";
const BOOT: &str = "EFI\\BOOT\\BOOTX64.EFI";
/// A new kernel has this long (from its own start) to show a working desktop...
const LIMIT_MS: u64 = 60_000;
/// ...for this long without a break.
const PROOF_MS: u64 = 10_000;

/// The kernel that runs: 0 or 1, or NONE when it was started as BOOTX64.EFI itself.
static SLOT: AtomicU8 = AtomicU8::new(NONE);
const NONE: u8 = 0xFF;
/// START.TXT as it was at this start.
static AT_START: spin::Once<State> = spin::Once::new();
/// This kernel is new and hasn't shown yet that it works.
static TRIAL: AtomicBool = AtomicBool::new(false);
/// While on trial: restart when the clock gets here (uptime in ms; 0: no limit).
static LIMIT: AtomicU64 = AtomicU64::new(0);
/// The last update is still being finished or undone.
static BUSY: AtomicBool = AtomicBool::new(false);

// ---- at start-up ----

/// Before ExitBootServices: which kernel are we, and how is the last update going?
pub fn early() {
    use uefi::boot;
    use uefi::proto::loaded_image::LoadedImage;
    if let Ok(li) = boot::open_protocol_exclusive::<LoadedImage>(boot::image_handle())
        && let Some(p) = li.file_path()
    {
        let is = |name: &str| p.as_bytes().windows(name.len() * 2).any(|w| w.chunks(2).zip(name.bytes()).all(|(c, n)| c[1] == 0 && c[0].eq_ignore_ascii_case(&n)));
        if let Some(k) = KERNELS.iter().position(|n| is(n)) {
            SLOT.store(k as u8, Relaxed);
        }
    }
    let state = boot::get_image_file_system(boot::image_handle()).ok().and_then(|mut fs| {
        let mut root = fs.open_volume().ok()?;
        crate::oldnames::started_from(&mut root);
        let mut path = [0u8; 40];
        let mut n = 0;
        for b in ["\\", crate::oldnames::system_folder(&mut root), "\\", FILE].iter().flat_map(|p| p.bytes()) {
            path[n] = b;
            n += 1;
        }
        State::parse(crate::sysfiles::read_from_firmware(&mut root, core::str::from_utf8(&path[..n]).ok()?)?)
    });
    BUSY.store(crate::oldnames::pending(), SeqCst);
    let Some(state) = state else { return };
    AT_START.call_once(|| state);
    BUSY.store(state.phase != Phase::Idle || crate::oldnames::pending(), SeqCst);
    if state.phase == Phase::Trial && slot() == Some(1 - state.good) {
        TRIAL.store(true, SeqCst);
        LIMIT.store(LIMIT_MS, SeqCst);
    }
}

fn slot() -> Option<usize> {
    let s = SLOT.load(Relaxed);
    (s != NONE).then_some(s as usize)
}

/// The last update didn't work out, or was cut off: this is the kernel from before it.
fn went_back() -> bool {
    AT_START.get().is_some_and(undone)
}

/// Does `s` mean that the running kernel is the one from before an update?
fn undone(s: &State) -> bool {
    match s.phase {
        Phase::Writing => slot().is_none_or(|k| k == s.good),
        // (Still "trial": the starter couldn't write that it gave up.)
        Phase::Failed | Phase::Trial => slot() == Some(s.good),
        _ => false,
    }
}

/// The version before this start didn't come up, so this is the one from before it.
/// (Not after an update that was only cut off: that one may be tried again.)
pub fn gave_up() -> bool {
    went_back() && AT_START.get().is_some_and(|s| s.phase != Phase::Writing)
}

/// Should system files be read from \ZARUS\OLD where they are there?
pub fn old_files_first() -> bool {
    went_back()
}

/// Is this a new kernel that hasn't shown yet that it works?
pub fn on_trial() -> bool {
    TRIAL.load(Relaxed)
}

/// A line for the start-up log, if there is something to say.
pub fn report() -> Option<String> {
    let s = AT_START.get()?;
    if on_trial() {
        return Some(format!("first start of this build (try {} of {TRIES}); the old one is kept until it works", TRIES.saturating_sub(s.left)));
    }
    if went_back() {
        return Some(String::from(match s.phase {
            Phase::Writing => "the last update was cut off: this is the version from before it",
            _ => "the new build didn't start: went back to this one",
        }));
    }
    slot().map(|k| format!("started from {}, two versions kept", KERNELS[k]))
}

/// On every timer interrupt, on every processor: out of time?
pub fn tick() {
    let limit = LIMIT.load(Relaxed);
    if limit != 0 && time::uptime_ms() > limit {
        use core::fmt::Write;
        if let Some(mut s) = crate::serial::SERIAL.try_lock() {
            let _ = writeln!(s, "update: no working desktop after {} s, restarting", LIMIT_MS / 1000);
        }
        crate::power::reset_now();
    }
}

/// Finish or undo the last update, in the background.
pub fn start() {
    if !busy() {
        return;
    }
    crate::sched::spawn_named("Update check", || {
        if on_trial() {
            watch();
        } else if let Some(&state) = AT_START.get().filter(|s| s.phase != Phase::Idle) {
            settle(state);
        }
        if crate::oldnames::pending() {
            crate::oldnames::move_over(our_disk(), newer_starter);
        }
        BUSY.store(false, SeqCst);
    });
}

/// On trial: wait for a desktop that keeps answering, then make this kernel the good one.
fn watch() {
    let (mut since, mut last) = (None, 0);
    loop {
        crate::sched::sleep_ms(250);
        if !on_trial() {
            return; // proven by a restart or shut-down meanwhile
        }
        let now = time::uptime_ms();
        if crate::power::asleep() || crate::desktop::answers() {
            last = now;
            since = since.or(Some(now));
        } else if now - last > 3000 {
            since = None; // (busy drawing for a moment is fine)
        }
        if since.is_some_and(|s| now - s >= PROOF_MS) {
            test_crash(b'4');
            match proven() {
                Ok(()) => return,
                // It needs a disk it can write to: the time limit still runs.
                Err(e) => println!("[update] the new build works, but that can't be saved: {e}"),
            }
            crate::sched::sleep_ms(2000);
        }
    }
}

/// This kernel works: from now on it is the one that starts.
fn proven() -> Result<(), String> {
    let Some(k) = slot() else { return Ok(()) };
    let vol = crate::fat::stick_volume()?;
    save(&vol, State { good: k, phase: Phase::Clean, left: 0 })?;
    LIMIT.store(0, SeqCst);
    TRIAL.store(false, SeqCst);
    println!("[update] this build works: it is the one that starts from now on");
    clean(&vol, k)
}

/// Delete the old system files, now that the new ones stay.
fn clean(vol: &Volume, good: usize) -> Result<(), String> {
    if let (_, Some(e)) = vol.lookup(&format!("{DIR}\\{OLD}"))? {
        vol.delete_tree(&e)?;
    }
    save(vol, State { good, phase: Phase::Idle, left: 0 })
}

/// The disk we started from; it may still be coming up.
fn our_disk() -> Result<Volume, String> {
    loop {
        match crate::fat::stick_volume() {
            Err(_) if time::uptime_ms() < 60_000 => crate::sched::sleep_ms(500),
            r => return r,
        }
    }
}

/// Not on trial, and the last update isn't finished: undo it, or tidy up after it.
fn settle(state: State) {
    let vol = match our_disk() {
        Ok(v) => v,
        Err(e) => return println!("[update] can't finish the last update: {e}"),
    };
    let good = slot().unwrap_or(state.good);
    // (Anything else: a kernel copied over by hand. What is in OLD isn't its own.)
    let r = if went_back() { undo_with(&vol, good) } else { clean(&vol, good) };
    if let Err(e) = r {
        println!("[update] can't finish the last update: {e}");
    }
    if went_back() {
        let text = match state.phase {
            Phase::Writing => "The last update was cut off, so nothing was changed.",
            _ => "The new version didn't start, so Zarus OS went back to the one before.",
        };
        crate::desktop::notify(None, "Software Update", &format!("{text} This is build {}.", crate::version::BUILD));
    }
}

/// Before a restart or shut-down someone asked for: that this could be done shows that the
/// new kernel works.
pub fn leaving() {
    if on_trial() && crate::desktop::answers() {
        if let Err(e) = proven() {
            println!("[update] {e}");
        }
    }
}

// ---- files ----

fn read_state(vol: &Volume) -> Option<State> {
    vol.read_path(&format!("{DIR}\\{FILE}")).ok().flatten().and_then(|b| State::parse(&b))
}

fn save(vol: &Volume, s: State) -> Result<(), String> {
    vol.write_path(&format!("{DIR}\\{FILE}"), &s.encode())
}

/// Write a file and read it back.
fn write_checked(vol: &Volume, path: &str, data: &[u8]) -> Result<(), String> {
    vol.write_path(path, data)?;
    if vol.read_path(path)?.is_none_or(|b| b != data) {
        return Err(format!("{path} didn't read back the same"));
    }
    Ok(())
}

/// The starter's version, if `file` is one (the kernel holds the same letters, but is
/// far bigger).
fn starter_version(file: &[u8]) -> Option<u32> {
    let mark = b"LZSTARTER=";
    if file.len() > 512 << 10 || !file.starts_with(b"MZ") {
        return None;
    }
    let at = file.windows(mark.len()).position(|w| w == mark)? + mark.len();
    core::str::from_utf8(file.get(at..at + 2)?).ok()?.parse().ok()
}

/// Before system file `name` ("DRAW.EXE", "WINE/NLS/LOCALE.NLS") is replaced: move the
/// one there is to \ZARUS\OLD.
pub fn keep(vol: &Volume, name: &str) -> Result<(), String> {
    let name = name.replace('/', "\\");
    let Ok((_, Some(e))) = vol.lookup(&format!("{DIR}\\{name}")) else { return Ok(()) };
    let mut to = vol.dir_cluster(DIR)?;
    let (folders, leaf) = name.rsplit_once('\\').unwrap_or(("", &name));
    for sub in core::iter::once(OLD).chain(folders.split('\\')).filter(|s| !s.is_empty()) {
        to = folder_in(vol, to, sub)?;
    }
    if vol.find_name(to, leaf)?.is_some() {
        return Ok(()); // from before this update already
    }
    vol.rename_entry(&e, to, leaf)
}

fn folder_in(vol: &Volume, dir: u32, name: &str) -> Result<u32, String> {
    Ok(match vol.find_name(dir, name)? {
        Some(e) => e.first,
        None => vol.create_dir_in(dir, name)?.first,
    })
}

/// Everything in folder `from` goes back to folder `to`, over what is there. Can be cut
/// off anywhere and done again.
fn put_back(vol: &Volume, from: u32, to: u32) -> Result<usize, String> {
    let mut n = 0;
    for e in vol.list_dir(from)? {
        if e.is_dir {
            n += put_back(vol, e.first, folder_in(vol, to, &e.name)?)?;
            continue;
        }
        if let Some(new) = vol.find_name(to, &e.name)? {
            if new.first == e.first && e.first != 0 {
                // Cut off in the middle of moving this one: both names have the same data.
                vol.forget_name(&e)?;
                continue;
            }
            vol.delete_entry(&new)?;
        }
        vol.rename_entry(&e, to, &e.name)?;
        n += 1;
    }
    Ok(n)
}

fn undo_with(vol: &Volume, good: usize) -> Result<(), String> {
    if let (_, Some(old)) = vol.lookup(&format!("{DIR}\\{OLD}"))? {
        let n = put_back(vol, old.first, vol.dir_cluster(DIR)?)?;
        println!("[update] {n} system files put back as they were");
    }
    clean(vol, good)
}

// ---- an update (net.rs) ----

/// The last update is still on trial or being undone: the next one has to wait.
pub fn busy() -> bool {
    BUSY.load(SeqCst)
}

/// The kernel file that runs now.
pub fn running_kernel(vol: &Volume) -> Result<Vec<u8>, String> {
    match slot() {
        Some(k) => vol.read_path(&format!("{DIR}\\{}", KERNELS[k]))?.ok_or_else(|| format!("no {}", KERNELS[k])),
        None => vol.read_file(&vol.boot_file()?),
    }
}

/// The kernel to come back to (index into KERNELS).
fn good(vol: &Volume) -> usize {
    slot().or_else(|| read_state(vol).map(|s| s.good)).unwrap_or(0)
}

/// An update starts: from here to `install` or `applied`, a power cut means going back.
pub fn begin(vol: &Volume) -> Result<(), String> {
    folder_in(vol, vol.folder(0), DIR)?;
    let good = good(vol);
    // Nothing from an earlier update may be taken for this one's. (Being undone still: the
    // disk had an error when that was tried.)
    match read_state(vol) {
        Some(s) if undone(&s) => undo_with(vol, good)?,
        _ => clean(vol, good)?,
    }
    save(vol, State { good, phase: Phase::Writing, left: 0 })
}

/// The update failed before its kernel was installed: everything back as it was.
pub fn undo(vol: &Volume) {
    if let Err(e) = undo_with(vol, good(vol)) {
        println!("[update] can't put the old files back: {e}; the next start tries again");
    }
}

/// The update needed no restart and is in use: the old files can go.
pub fn applied(vol: &Volume) {
    if let Err(e) = clean(vol, good(vol)) {
        println!("[update] {e}");
    }
}

/// Before the system folder gets another name (oldnames.rs): a starter that looks for it.
fn newer_starter(vol: &Volume) -> Result<(), String> {
    const FINDS_FOLDER: u32 = 2;
    if slot().is_none() {
        return Ok(()); // no starter: the firmware starts this kernel itself
    }
    let boot = vol.read_file(&vol.boot_file()?)?;
    if starter_version(&boot).is_some_and(|n| n >= FINDS_FOLDER) {
        return Ok(());
    }
    let s = vol.read_path(&format!("{DIR}\\{STARTER}"))?.filter(|f| starter_version(f).is_some_and(|n| n >= FINDS_FOLDER)).ok_or("the starter is an old one")?;
    println!("[update] installing the starter (version {})", starter_version(&s).unwrap_or(0));
    write_checked(vol, BOOT, &s)
}

/// Install a new kernel beside the running one, for a trial at the next start. False: there
/// was no starter to install (the PC's tools are older than this kernel), so it replaced
/// the old kernel and can't be undone.
pub fn install(vol: &Volume, data: &[u8]) -> Result<bool, String> {
    let boot = vol.read_file(&vol.boot_file()?)?;
    let there = starter_version(&boot);
    let starter = vol.read_path(&format!("{DIR}\\{STARTER}"))?.filter(|f| starter_version(f).is_some());
    let good = good(vol);
    if there.is_none() {
        if starter.is_none() {
            write_checked(vol, BOOT, data)?;
            applied(vol);
            return Ok(false);
        }
        println!("[update] keeping the running kernel as {}", KERNELS[good]);
        write_checked(vol, &format!("{DIR}\\{}", KERNELS[good]), &boot)?;
    }
    println!("[update] writing the new kernel to {}", KERNELS[1 - good]);
    write_checked(vol, &format!("{DIR}\\{}", KERNELS[1 - good]), data)?;
    // The starter only when there is a newer one: it is the one file with no second copy.
    if let Some(s) = starter.filter(|s| starter_version(s) > there) {
        println!("[update] installing the starter (version {})", starter_version(&s).unwrap_or(0));
        write_checked(vol, BOOT, &s)?;
    }
    save(vol, State { good, phase: Phase::Trial, left: TRIES })?;
    Ok(true)
}

/// Shell `update status`.
pub fn status() {
    match crate::fat::stick_volume() {
        Ok(v) => match read_state(&v) {
            Some(s) => println!(
                "update: running {}, {} starts, {}",
                slot().map_or("BOOTX64.EFI", |k| KERNELS[k]),
                KERNELS[s.good],
                match s.phase {
                    Phase::Idle => String::from("nothing going on"),
                    Phase::Writing => String::from("an update is being written"),
                    Phase::Trial => format!("the other one is new and has {} tries left", s.left),
                    Phase::Failed => String::from("the other one didn't start"),
                    Phase::Clean => String::from("tidying up after an update"),
                }
            ),
            None => println!("update: one kernel (BOOTX64.EFI); the next update keeps two"),
        },
        Err(e) => println!("update: {e}"),
    }
}

// ---- broken on purpose, for tools/updatetest.py ----

/// '0' in every build. The test makes broken kernels by changing this byte in the file:
/// 1 gives up at once, 2 crashes early, 3 hangs before the desktop, 4 crashes with the
/// desktop on screen, 5 resets like a triple fault; 8 works, and says it is version 999.0
/// (sysupdate.rs).
#[used]
static FAULT: [u8; 15] = *b"LZ-TEST-FAULT=0";

pub fn test_fault(kind: u8) -> bool {
    // SAFETY: a plain read; volatile, so the compiler doesn't assume the '0'.
    (unsafe { core::ptr::read_volatile(&raw const FAULT[14]) }) == kind
}

pub fn test_crash(at: u8) {
    if at == b'2' && test_fault(b'5') {
        crate::power::reset_now();
    }
    if !test_fault(at) {
        return;
    }
    if at == b'3' {
        crate::sched::idle_loop();
    }
    panic!("broken on purpose (test {})", at as char);
}
