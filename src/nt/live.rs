//! Files programs have open, one copy each in memory: every handle and every mapped
//! view of a file, in whichever program, sees the same bytes, as on Windows. (Each open
//! had its own copy before: Chromium's processes didn't see each other's changes, and a
//! file mapped for writing was never written.)
//!
//! The bytes are pages of their own, not kernel heap, so a view maps them directly.
//! Changes go to the disk a moment later (`keep`, a kernel thread), many small ones as
//! one: Chromium's start makes thousands of files, most of them renamed or deleted
//! within the second. A program's changes are on the disk when it has ended, and before
//! the system restarts or sleeps (`sync`). Each save replaces the whole file at once
//! (fat.rs), so a power cut leaves the version before or the one after.

use super::files::SharedPages;
use super::*;
use alloc::sync::{Arc, Weak};
use core::sync::atomic::{AtomicBool, Ordering};

/// The biggest file a program may change.
const MAX_FILE: u64 = 1 << 30;
/// Changes wait this long for more of them.
const SETTLE_MS: u64 = 400;
/// ... but no longer than this.
const LATEST_MS: u64 = 3_000;
/// A save writes the whole file, so one that changes all the time (Chromium's cache, some
/// megabytes) isn't saved again before this many times what the last save took, or this long.
const REST: u64 = 20;
const REST_MS: u64 = 30_000;
/// A file nobody has open stays this long in case it is opened again, while all of
/// those together stay under this size.
const IDLE_MS: u64 = 60_000;
const IDLE_BYTES: u64 = 64 << 20;

/// How much of the web's files a browser may think there is room for, in memory (`fleeting`).
/// Chromium takes eight tenths of what is free, and 80 MB at most.
const ROOM: u64 = 100 << 20;

/// Is this in the folder where Chromium keeps what it fetched, in case it needs it again, and
/// did we start from a USB stick? Then it stays in memory and never goes to the disk. Every
/// video that was watched was written to the stick as it played (60 MB of video: 81 MB in
/// 190 saves), and everything else on a cheap stick waited for that.
fn fleeting(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    p.split_once("\\cache\\").is_some_and(|(_, in_it)| in_it.split('\\').next().is_some_and(|f| f.contains("cache_data"))) && crate::user::files::on_usb()
}

/// The room there is for files in the folder `path`, if that isn't what the disk has.
pub fn room_in(path: &str) -> Option<u64> {
    fleeting(path).then(|| ROOM.min(crate::memory::paging::free_bytes() / 4))
}

/// Memory is short: what was kept of the web's files goes, unless a browser uses it. Returns
/// how many bytes that gives back.
pub fn forget_web_files() -> u64 {
    let gone: Vec<Arc<Live>> = with_files(|m| {
        let keys: Vec<String> = m.iter().filter(|(_, l)| l.fleeting()).map(|(k, _)| k.clone()).collect();
        // (All or none: they belong together.)
        if keys.iter().any(|k| !unused(&m[k])) {
            return Vec::new();
        }
        keys.iter().filter_map(|k| m.remove(k)).collect()
    });
    gone.iter().map(|l| l.size()).sum()
}

struct State {
    size: u64,
    dirty: bool,
    /// When the oldest unsaved change was made, and the newest (uptime ms).
    since: u64,
    changed: u64,
    /// When it was last opened or let go of.
    used: u64,
    /// The file as last read or written on the disk: (first cluster, size).
    disk: Option<(u32, u32)>,
    /// `keep` doesn't save it again before this (uptime ms, see `REST`).
    rest: u64,
}

pub struct Live {
    path: Mutex<String>,
    pub pages: Arc<SharedPages>,
    st: Mutex<State>,
    /// Being saved, renamed or deleted: one at a time.
    busy: AtomicBool,
    /// Deleted: never saved again, whoever still has it open.
    gone: AtomicBool,
}

static FILES: Mutex<BTreeMap<String, Arc<Live>>> = Mutex::new(BTreeMap::new());
static KEEPER: AtomicBool = AtomicBool::new(false);

fn with_files<R>(f: impl FnOnce(&mut BTreeMap<String, Arc<Live>>) -> R) -> R {
    interrupts::without_interrupts(|| f(&mut FILES.lock()))
}

fn key(path: &str) -> String {
    path.to_ascii_lowercase()
}

/// How the disk has `path` now.
fn on_disk(path: &str) -> Option<(u32, u32)> {
    crate::user::files::lookup(path).ok()?.1.filter(|e| !e.is_dir).map(|e| (e.first, e.size))
}

/// The file at `path`, if it is in memory. One that nobody has open is only used when
/// the disk still has what it was read from (another part of the system may have
/// changed it).
pub fn find(path: &str) -> Option<Arc<Live>> {
    let k = key(path);
    let (l, idle) = with_files(|m| m.get(&k).map(|l| (l.clone(), unused(l))))?;
    if idle && !l.dirty() && on_disk(path) != l.state(|s| s.disk) {
        with_files(|m| m.remove(&k));
        return None;
    }
    l.state(|s| s.used = crate::time::uptime_ms());
    Some(l)
}

/// Nobody has it open, or has a view of it. (Inside `with_files`: only the list has it.)
fn unused(l: &Arc<Live>) -> bool {
    Arc::strong_count(l) == 1 && Arc::strong_count(&l.pages) == 1
}

/// Put a new one in the list, unless another thread was first.
fn add(path: &str, disk: Option<(u32, u32)>, dirty: bool, busy: bool) -> (Arc<Live>, bool) {
    start_keeper();
    let now = crate::time::uptime_ms();
    let l = Arc::new_cyclic(|me: &Weak<Live>| Live {
        path: Mutex::new(String::from(path)),
        pages: Arc::new(SharedPages::of_file(me.clone())),
        st: Mutex::new(State { size: 0, dirty, since: now, changed: now, used: now, disk, rest: 0 }),
        busy: AtomicBool::new(busy),
        gone: AtomicBool::new(false),
    });
    with_files(|m| match m.get(&key(path)) {
        Some(there) => (there.clone(), false),
        None => {
            m.insert(key(path), l.clone());
            (l, true)
        }
    })
}

/// A file that isn't on the disk yet (it will be, a moment later). None: another thread
/// made it first.
pub fn create(path: &str) -> Option<Arc<Live>> {
    let (l, new) = add(path, None, true, false);
    new.then_some(l)
}

/// The file at `path` on the disk, read into memory.
pub fn load(path: &str, first: u32, size: u32) -> Result<Arc<Live>, Status> {
    // Held busy while its contents arrive; others that find it wait in `ready`.
    let (l, new) = add(path, Some((first, size)), false, true);
    if !new {
        l.ready();
        return Ok(l);
    }
    l.state(|s| s.size = size as u64);
    let mut at = 0u64;
    let mut buf = alloc::vec![0u8; (size as usize).min(1 << 20)];
    let r = loop {
        if at >= size as u64 {
            break Ok(());
        }
        let n = (size as u64 - at).min(buf.len() as u64) as usize;
        match crate::user::files::read_range(path, at, &mut buf[..n]) {
            Ok(got) if got > 0 => {
                if !l.put(at, &buf[..got]) {
                    break Err(STATUS_NO_MEMORY);
                }
                at += got as u64;
            }
            _ => break Err(0xC000_0185), // STATUS_IO_DEVICE_ERROR
        }
    };
    if r.is_err() {
        l.gone.store(true, Ordering::SeqCst);
        with_files(|m| m.remove(&key(path)));
    }
    if r.is_ok() && l.fleeting() && key(path).ends_with("\\index") && crate::user::files::delete_path(path).is_ok() {
        // (From before they stayed in memory: without it the next start begins with none,
        // instead of with a list of files as they once were.)
        l.state(|s| (s.disk, s.dirty) = (None, true));
    }
    l.busy.store(false, Ordering::SeqCst);
    r.map(|_| l)
}

impl Live {
    fn state<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        interrupts::without_interrupts(|| f(&mut self.st.lock()))
    }

    pub fn size(&self) -> u64 {
        self.state(|s| s.size)
    }

    pub fn dirty(&self) -> bool {
        self.state(|s| s.dirty)
    }

    pub fn path(&self) -> String {
        interrupts::without_interrupts(|| self.path.lock().clone())
    }

    fn fleeting(&self) -> bool {
        fleeting(&self.path())
    }

    /// Has it changes for the disk?
    fn to_save(&self) -> bool {
        self.dirty() && !self.fleeting()
    }

    fn changed(&self, s: &mut State) {
        let now = crate::time::uptime_ms();
        if !s.dirty {
            s.since = now;
        }
        s.dirty = true;
        s.changed = now;
    }

    /// A program wrote to a view of it.
    pub fn touched(&self) {
        self.state(|s| self.changed(s));
    }

    /// Wait until its contents have arrived.
    pub fn ready(&self) {
        while self.busy.load(Ordering::SeqCst) {
            crate::sched::sleep_ms(1);
        }
    }

    fn take(&self) {
        while self.busy.swap(true, Ordering::SeqCst) {
            crate::sched::sleep_ms(1);
        }
    }

    fn let_go(&self) {
        self.busy.store(false, Ordering::SeqCst);
    }

    /// Copy bytes from `off` into `to`; returns how many there were.
    pub fn read(&self, off: u64, to: &mut [u8]) -> usize {
        let n = self.size().saturating_sub(off).min(to.len() as u64) as usize;
        self.get(off, &mut to[..n]);
        n
    }

    fn get(&self, off: u64, to: &mut [u8]) {
        let mut done = 0;
        while done < to.len() {
            let at = off + done as u64;
            let inside = (at % 4096) as usize;
            let n = (4096 - inside).min(to.len() - done);
            let part = &mut to[done..done + n];
            self.pages.with(|p| match p.get((at / 4096) as usize) {
                // SAFETY: a page of this file (freed only with this lock held), identity mapped.
                Some(&f) if f != 0 => unsafe { core::ptr::copy_nonoverlapping((f as *const u8).add(inside), part.as_mut_ptr(), n) },
                _ => part.fill(0), // never written
            });
            done += n;
        }
    }

    /// Put bytes at `off`, without counting it as a change. False: no memory.
    fn put(&self, off: u64, from: &[u8]) -> bool {
        let mut done = 0;
        while done < from.len() {
            let at = off + done as u64;
            let inside = (at % 4096) as usize;
            let n = (4096 - inside).min(from.len() - done);
            let ok = self.pages.with(|p| {
                let i = (at / 4096) as usize;
                if p.len() <= i {
                    p.resize(i + 1, 0);
                }
                if p[i] == 0 {
                    match crate::memory::paging::shared_frame() {
                        Some(f) => p[i] = f,
                        None => return false,
                    }
                }
                // SAFETY: as in `get`.
                unsafe { core::ptr::copy_nonoverlapping(from[done..].as_ptr(), (p[i] as *mut u8).add(inside), n) };
                true
            });
            if !ok {
                return false;
            }
            done += n;
        }
        true
    }

    /// Write bytes at `off` (None: at the end); returns where they ended up. None: too
    /// big, or no memory.
    pub fn write(&self, off: Option<u64>, from: &[u8]) -> Option<u64> {
        let off = off.unwrap_or_else(|| self.size());
        let end = off.checked_add(from.len() as u64)?;
        if off == 0 && from.len() >= 512 {
            // The ransomware guard compares what was there with what comes.
            let path = self.path();
            if crate::ransom::protected(&path) {
                let mut old = alloc::vec![0u8; 4096];
                let n = self.read(0, &mut old);
                crate::ransom::overwrite(&path, &old[..n], from);
            }
        }
        if end > MAX_FILE || !self.put(off, from) {
            return None;
        }
        self.state(|s| {
            s.size = s.size.max(end);
            self.changed(s);
        });
        Some(off)
    }

    /// Cut it, or make it longer (with zeros). False: too big.
    pub fn set_size(&self, size: u64) -> bool {
        if size > MAX_FILE {
            return false;
        }
        let old = self.state(|s| {
            let old = s.size;
            if old != size {
                s.size = size;
                self.changed(s);
            }
            old
        });
        if size < old {
            // What was cut off must read as zeros if the file grows again. Pages that a
            // view may show stay; the rest are given back.
            let viewed = Arc::strong_count(&self.pages) > 1;
            self.pages.with(|p| {
                let first = (size / 4096) as usize;
                for i in first..p.len() {
                    let from = if i == first { (size % 4096) as usize } else { 0 };
                    if p[i] == 0 {
                        continue;
                    }
                    if from == 0 && !viewed {
                        crate::memory::frames::FRAMES.lock().free(p[i]);
                        p[i] = 0;
                    } else {
                        // SAFETY: as in `get`.
                        unsafe { core::ptr::write_bytes((p[i] as *mut u8).add(from), 0, 4096 - from) };
                    }
                }
            });
        }
        true
    }

    /// All of it in one piece (a DLL to load; those are small, or read from the disk).
    pub fn whole(&self) -> Vec<u8> {
        let mut v = alloc::vec![0u8; self.size() as usize];
        self.get(0, &mut v);
        v
    }

    /// Write its changes to the disk now.
    pub fn save(&self) {
        self.take();
        self.save_taken();
        self.let_go();
    }

    fn save_taken(&self) {
        if self.fleeting() {
            return;
        }
        let Some(size) = self.state(|s| core::mem::take(&mut s.dirty).then_some(s.size)) else { return };
        if self.gone.load(Ordering::SeqCst) {
            return;
        }
        let path = self.path();
        let from = crate::time::uptime_ms();
        match crate::user::files::write_file_with(&path, size as usize, |from, out| self.get(from as u64, out)) {
            Ok(()) => {
                let d = on_disk(&path);
                self.state(|s| s.disk = d);
            }
            Err(_) => crate::println!("  [wine] couldn't save {path}"),
        }
        let now = crate::time::uptime_ms();
        self.state(|s| s.rest = now + ((now - from) * REST).min(REST_MS));
    }
}

/// Delete the file at `path`, in memory and on the disk.
pub fn delete(path: &str) -> Result<(), u32> {
    let r = delete_now(path);
    if r.is_ok() {
        crate::ransom::removed(path);
    }
    r
}

fn delete_now(path: &str) -> Result<(), u32> {
    match with_files(|m| m.remove(&key(path))) {
        Some(l) => {
            l.take();
            l.gone.store(true, Ordering::SeqCst);
            let there = l.state(|s| s.disk.is_some());
            let r = if there { crate::user::files::delete_path(path) } else { Ok(()) };
            l.let_go();
            r
        }
        None => {
            sync_folder(path); // (a folder: what is in it must be seen)
            crate::user::files::delete_path(path)
        }
    }
}

/// Rename the file `from`. Errors are Windows error codes, as rename_path's.
pub fn rename(from: &str, to: &str, replace: bool) -> Result<(), u32> {
    let r = rename_now(from, to, replace);
    if r.is_ok() {
        crate::ransom::renamed(from, to);
    }
    r
}

fn rename_now(from: &str, to: &str, replace: bool) -> Result<(), u32> {
    let Some(l) = find(from) else {
        // A folder, or a file nobody opened.
        sync();
        if replace && find(to).is_some() {
            delete_now(to)?;
        }
        crate::user::files::rename_path(from, to, replace)?;
        moved(from, to);
        return Ok(());
    };
    let same = key(from) == key(to);
    if !same {
        let there = find(to);
        if !replace && (there.is_some() || crate::user::files::lookup(to)?.1.is_some()) {
            return Err(183); // ERROR_ALREADY_EXISTS
        }
        if crate::user::files::lookup(to)?.1.is_some_and(|e| e.is_dir) {
            return Err(5); // ERROR_ACCESS_DENIED
        }
        if let Some(old) = there {
            // Whoever still has the old one open keeps it, but it is no longer this file.
            with_files(|m| m.remove(&key(to)));
            old.take();
            old.gone.store(true, Ordering::SeqCst);
            old.let_go();
        }
    }
    l.take();
    let mut r = Ok(());
    if l.state(|s| s.disk.is_some()) {
        l.save_taken();
        r = crate::user::files::rename_path(from, to, replace);
    }
    if r.is_ok() {
        interrupts::without_interrupts(|| *l.path.lock() = String::from(to));
        with_files(|m| {
            m.remove(&key(from));
            m.insert(key(to), l.clone());
        });
        // (Not on the disk yet: saving it replaces what is there under the new name.)
        let d = on_disk(to);
        l.state(|s| s.disk = d);
    }
    l.let_go();
    r
}

/// A folder was renamed (or deleted, `to` empty): the files in memory below it.
fn moved(from: &str, to: &str) {
    let pre = key(from) + "\\";
    let below: Vec<(String, Arc<Live>)> = with_files(|m| m.iter().filter(|(k, _)| k.starts_with(&pre)).map(|(k, l)| (k.clone(), l.clone())).collect());
    for (k, l) in below {
        let new = alloc::format!("{to}\\{}", &l.path()[pre.len()..]);
        interrupts::without_interrupts(|| *l.path.lock() = new.clone());
        with_files(|m| {
            m.remove(&k);
            m.insert(key(&new), l);
        });
    }
}

/// What is in the folder `dir`: as the disk has it, with the files in memory as they
/// are now.
pub fn list_folder(dir: &str) -> Result<Vec<crate::fat::DirEntry>, u32> {
    let pre = if dir.is_empty() { String::new() } else { key(dir) + "\\" };
    // (First the memory: a file saved in between is on the disk then.)
    let changed: Vec<(String, u64)> = with_files(|m| {
        m.iter().filter(|(k, l)| k.strip_prefix(&pre).is_some_and(|r| !r.contains('\\')) && l.dirty()).map(|(_, l)| (l.path(), l.size())).collect()
    });
    let mut list = crate::user::files::list_folder(dir)?;
    for (path, size) in changed {
        let name = path.rsplit('\\').next().unwrap_or("");
        match list.iter_mut().find(|e| e.name.eq_ignore_ascii_case(name)) {
            Some(e) => e.size = size as u32,
            None => list.push(crate::fat::DirEntry::unsaved(name, size as u32)),
        }
    }
    Ok(list)
}

/// Before the folder `dir` is changed on the disk: save the new files in it.
fn sync_folder(dir: &str) {
    let pre = key(dir) + "\\";
    let new: Vec<Arc<Live>> = with_files(|m| m.iter().filter(|(k, l)| k.starts_with(&pre) && l.to_save()).map(|(_, l)| l.clone()).collect());
    for l in new {
        l.save();
    }
}

/// Save every change now.
pub fn sync() {
    let all: Vec<Arc<Live>> = with_files(|m| m.values().filter(|l| l.to_save()).cloned().collect());
    for l in all {
        l.save();
    }
}

fn start_keeper() {
    if !KEEPER.swap(true, Ordering::SeqCst) {
        crate::sched::spawn(keep);
    }
}

/// The kernel thread that saves changes a moment after they were made and lets go of
/// files nobody has open.
fn keep() {
    crate::sched::set_name("Saving files");
    crate::sched::set_rank(crate::sched::current_id(), crate::sched::Rank::Normal);
    let mut looked = 0;
    loop {
        crate::sched::sleep_ms(SETTLE_MS / 2);
        let now = crate::time::uptime_ms();
        let due: Vec<Arc<Live>> = with_files(|m| m.values().filter(|l| l.state(|s| s.dirty && now >= s.rest && (now - s.changed >= SETTLE_MS || now - s.since >= LATEST_MS)) && !l.fleeting()).cloned().collect());
        for l in due {
            l.save();
        }
        // Idle ones, longest unused first (a look at every file, so not each time).
        if now < looked + 2000 {
            continue;
        }
        looked = now;
        let mut idle: Vec<(u64, u64, String)> = with_files(|m| {
            m.iter()
                .filter_map(|(k, l)| {
                    if !unused(l) {
                        l.state(|s| s.used = now);
                        return None;
                    }
                    l.state(|s| (!s.dirty).then(|| (s.used, s.size, k.clone())))
                })
                .collect()
        });
        idle.sort_unstable();
        let mut held: u64 = idle.iter().map(|i| i.1).sum();
        for (used, size, k) in idle {
            if now - used < IDLE_MS && held <= IDLE_BYTES {
                break;
            }
            held -= size;
            // (Its pages are given back outside the lock.)
            let _gone = with_files(|m| m.get(&k).is_some_and(|l| unused(l) && !l.dirty()).then(|| m.remove(&k)));
        }
    }
}

/// The files in memory: how many, their bytes, and how many of them have changes.
pub fn held() -> (usize, u64, usize) {
    with_files(|m| (m.len(), m.values().map(|l| l.size()).sum(), m.values().filter(|l| l.dirty()).count()))
}
