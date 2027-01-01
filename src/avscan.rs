//! Scan Now for Settings > Antivirus: look through the disk for malware with the same
//! checks programs get before they run (malscan.rs: the MalwareBazaar fingerprints,
//! the pattern rules, the EICAR test file), on a thread of its own, with progress for
//! the page. Also what the page's History tab lists besides blocked files: scans and
//! threat list updates, since start-up.
//!
//! A quick scan looks at what can run (programs, DLLs, installers, zips, scripts) in
//! Downloads, Desktop and Apps; a full scan at every file on the disk but our own
//! \ZARUS\ folder and the swap file; a folder scan at every file in one folder.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};
use spin::Mutex;
use x86_64::instructions::interrupts::without_interrupts;

/// Settings > Antivirus > Protection: tell me when something is blocked (prefs.rs).
pub static NOTIFY: AtomicU8 = AtomicU8::new(1);

/// What a quick scan looks at.
const QUICK_FOLDERS: [&str; 3] = ["Downloads", "Desktop", "Apps"];
const RUNNABLE: [&str; 17] = ["exe", "dll", "sys", "scr", "com", "cpl", "ocx", "msi", "msix", "appx", "zip", "bat", "cmd", "ps1", "vbs", "js", "jar"];

/// Could opening this file run something in it?
pub fn runs(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, e)| RUNNABLE.contains(&e.to_ascii_lowercase().as_str()))
}

/// Never looked at: our own files (shipped by our updates), the swap file.
const SKIP_TOP: [&str; 3] = ["ZARUS", "SWAP.BIN", "System Volume Information"];
/// Files bigger than this are read in pieces and only fingerprinted.
const WHOLE_MAX: u64 = 64 << 20;
const PIECE: usize = 1 << 20;

#[derive(Clone, PartialEq)]
pub enum Kind {
    Quick,
    Full,
    Folder(String),
}

impl Kind {
    pub fn name(&self) -> String {
        match self {
            Kind::Quick => String::from("Quick scan"),
            Kind::Full => String::from("Full scan"),
            Kind::Folder(f) => format!("Scan of {f}"),
        }
    }
}

/// A scan going on: what it looks at, files and bytes in all (from a first count),
/// done so far, found, the file being read.
#[derive(Clone)]
pub struct Progress {
    pub kind: Kind,
    pub counting: bool,
    pub files: u64,
    pub bytes: u64,
    pub done_files: u64,
    pub done_bytes: u64,
    pub found: u64,
    pub now: String,
}

impl Progress {
}

/// Something for the History tab.
#[derive(Clone)]
pub enum Ev {
    /// A scan ended: what, files looked at, found, milliseconds, stopped by the person.
    Scan(Kind, u64, u64, u64, bool),
    /// An Update Now of the threat lists ended: worked, what it said.
    Lists(bool, String),
}

#[derive(Clone)]
pub struct Event {
    pub ev: Ev,
    /// Seconds since start-up.
    pub at: u64,
}

static NOW: Mutex<Option<Progress>> = Mutex::new(None);
static STOP: AtomicBool = AtomicBool::new(false);
static EVENTS: Mutex<Vec<Event>> = Mutex::new(Vec::new());
const KEEP: usize = 40;
/// Bumped whenever something the page shows changes.
pub static GENERATION: AtomicU64 = AtomicU64::new(0);

fn bump() {
    GENERATION.fetch_add(1, Relaxed);
}

pub fn progress() -> Option<Progress> {
    without_interrupts(|| NOW.lock().clone())
}

pub fn events() -> Vec<Event> {
    without_interrupts(|| EVENTS.lock().clone())
}

/// The last scan that ran to its end (or was stopped).
pub fn last_scan() -> Option<Event> {
    events().into_iter().rev().find(|e| matches!(e.ev, Ev::Scan(..)))
}

pub fn clear() {
    without_interrupts(|| EVENTS.lock().clear());
    bump();
}

fn note(ev: Ev) {
    without_interrupts(|| {
        let mut l = EVENTS.lock();
        l.push(Event { ev, at: crate::time::uptime_ms() / 1000 });
        if l.len() > KEEP {
            l.remove(0);
        }
    });
    bump();
}

/// net.rs: Update Now of the threat lists ended.
pub fn note_update(ok: bool, text: &str) {
    note(Ev::Lists(ok, String::from(text)));
}

/// Stop the scan going on (it ends after the file it is reading).
pub fn stop() {
    STOP.store(true, Relaxed);
}

/// Start a scan. Err: one is going already, or the disk can't be read.
pub fn start(kind: Kind) -> Result<(), String> {
    let vol = crate::fat::stick_volume()?;
    let fresh = without_interrupts(|| {
        let mut n = NOW.lock();
        if n.is_some() {
            return false;
        }
        *n = Some(Progress { kind: kind.clone(), counting: true, files: 0, bytes: 0, done_files: 0, done_bytes: 0, found: 0, now: String::new() });
        true
    });
    if !fresh {
        return Err(String::from("A scan is going already"));
    }
    STOP.store(false, Relaxed);
    bump();
    crate::sched::spawn_named("avscan", move || run(vol, kind));
    Ok(())
}

fn set(f: impl FnOnce(&mut Progress)) {
    without_interrupts(|| {
        if let Some(p) = NOW.lock().as_mut() {
            f(p);
        }
    });
}

/// The folders a scan starts from, as (path, folder cluster).
fn roots(vol: &crate::fat::Volume, kind: &Kind) -> Vec<(String, u32)> {
    let names: Vec<String> = match kind {
        Kind::Quick => QUICK_FOLDERS.iter().map(|s| String::from(*s)).collect(),
        Kind::Full => return vec_of(String::new(), vol.dir_cluster("").ok()),
        Kind::Folder(f) => alloc::vec![f.clone()],
    };
    names.into_iter().filter_map(|n| vol.dir_cluster(&n).ok().map(|c| (n, c))).collect()
}

fn vec_of(path: String, c: Option<u32>) -> Vec<(String, u32)> {
    c.map(|c| alloc::vec![(path, c)]).unwrap_or_default()
}

fn wanted(kind: &Kind, name: &str) -> bool {
    match kind {
        Kind::Quick => name.rsplit_once('.').is_some_and(|(_, e)| RUNNABLE.iter().any(|r| r.eq_ignore_ascii_case(e))),
        _ => true,
    }
}

/// Every file the scan looks at, in folder order: `f(path, entry)`; false stops.
fn walk(vol: &crate::fat::Volume, kind: &Kind, mut f: impl FnMut(&str, &crate::fat::DirEntry) -> bool) {
    let mut todo = roots(vol, kind);
    while let Some((path, dir)) = todo.pop() {
        let Ok(list) = vol.list_dir(dir) else { continue };
        for e in &list {
            if e.attr & 0x08 != 0 {
                continue; // the disk's label
            }
            if path.is_empty() && SKIP_TOP.iter().any(|s| s.eq_ignore_ascii_case(&e.name)) {
                continue;
            }
            let p = if path.is_empty() { e.name.clone() } else { format!("{path}\\{}", e.name) };
            if e.is_dir {
                if e.first != 0 {
                    todo.push((p, e.first));
                }
            } else if wanted(kind, &e.name) && !f(&p, e) {
                return;
            }
            if STOP.load(Relaxed) {
                return;
            }
        }
    }
}

fn run(vol: crate::fat::Volume, kind: Kind) {
    let t0 = crate::time::uptime_ms();
    // First count, so the bar can show how far it is.
    let (mut files, mut bytes) = (0u64, 0u64);
    walk(&vol, &kind, |_, e| {
        files += 1;
        bytes += e.size as u64;
        true
    });
    set(|p| {
        p.counting = false;
        p.files = files;
        p.bytes = bytes;
    });
    bump();
    let mut found = 0u64;
    let mut done = 0u64;
    let mut last_bump = 0u64;
    walk(&vol, &kind, |path, e| {
        set(|p| p.now = String::from(path));
        if let Some(t) = check_file(&vol, e) {
            found += 1;
            crate::malscan::record(path, t);
        }
        done += 1;
        set(|p| {
            p.done_files = done;
            p.done_bytes += e.size as u64;
            p.found = found;
        });
        let now = crate::time::uptime_ms();
        if now - last_bump >= 250 {
            last_bump = now;
            bump();
        }
        true
    });
    let stopped = STOP.load(Relaxed);
    let ms = crate::time::uptime_ms() - t0;
    crate::println!("[avscan] {} {}: {done} files, {found} found, {ms} ms", kind.name(), if stopped { "stopped" } else { "done" });
    without_interrupts(|| *NOW.lock() = None);
    note(Ev::Scan(kind.clone(), done, found, ms, stopped));
    if found > 0 {
        crate::desktop::notify(None, "Malware found", &format!("{}: {found} {} found. See Settings > Antivirus > History.", kind.name(), if found == 1 { "file" } else { "files" }));
    } else if !stopped && NOTIFY.load(Relaxed) != 0 {
        crate::desktop::notify(None, "Scan finished", &format!("{}: {done} files, nothing found", kind.name()));
    }
}

/// Check one file. Big ones are read in pieces and only fingerprinted.
fn check_file(vol: &crate::fat::Volume, e: &crate::fat::DirEntry) -> Option<crate::malscan::Threat> {
    let size = e.size as u64;
    if size == 0 {
        return None;
    }
    if size <= WHOLE_MAX {
        let data = vol.read_file(&e.entry()).ok()?;
        return crate::malscan::check(&data);
    }
    let mut h = crate::crypto::Sha256::new();
    let mut buf = alloc::vec![0u8; PIECE];
    let mut at = 0u64;
    while at < size {
        if STOP.load(Relaxed) {
            return None;
        }
        let n = vol.read_file_range(e.first, size, at, &mut buf).ok()?;
        if n == 0 {
            return None;
        }
        h.update(&buf[..n]);
        at += n as u64;
    }
    crate::malscan::check_hash(&h.finish())
}

/// The folders at the top of the disk, for Scan a folder (not ours, not hidden).
pub fn top_folders() -> Vec<String> {
    let Ok(vol) = crate::fat::stick_volume() else { return Vec::new() };
    let Ok(root) = vol.dir_cluster("") else { return Vec::new() };
    let Ok(list) = vol.list_dir(root) else { return Vec::new() };
    let mut v: Vec<String> = list
        .iter()
        .filter(|e| e.is_dir && e.attr & 0x06 == 0 && !e.name.starts_with('.') && !e.name.starts_with('$'))
        .filter(|e| !SKIP_TOP.iter().any(|s| s.eq_ignore_ascii_case(&e.name)) && !e.name.eq_ignore_ascii_case("EFI"))
        .map(|e| e.name.clone())
        .collect();
    v.sort_by_key(|n| n.to_ascii_lowercase());
    v
}

/// Shell: `scan quick|full|stop|progress`, `scan folder NAME` (for tests without touch).
pub fn command(rest: &str) {
    let kind = match rest.trim() {
        "progress" => {
            match progress() {
                Some(p) => crate::println!("{}: {} of {} files, {} found, now {}", p.kind.name(), p.done_files, p.files, p.found, p.now),
                None => crate::println!("no scan going"),
            }
            return;
        }
        "stop" => return stop(),
        "quick" => Kind::Quick,
        "full" => Kind::Full,
        f => Kind::Folder(String::from(f.strip_prefix("folder").unwrap_or(f).trim())),
    };
    match start(kind) {
        Ok(()) => crate::println!("scan started"),
        Err(e) => crate::println!("scan: {e}"),
    }
}
