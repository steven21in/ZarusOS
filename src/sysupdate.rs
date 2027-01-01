//! New versions of the system over the internet (Settings > About > Update).
//!
//! Once a day the signed list of the newest version is fetched (system.txt, beside zStore's
//! list). It must carry the reserve key's signature and not be older than one seen before
//! (apps/zlist, system.rs). If its version is newer than ours, the page offers it:
//!
//! 1. Download: the parts of the version's one large file that differ from what is here,
//!    into \ZARUS\NEXT\. A file counts once its SHA-256 is the signed one. Nothing in use
//!    changes, and what came stays when it is stopped or the power goes.
//! 2. All of them are read back from the drive and compared again: ready.
//! 3. Restart: the files in use go to \ZARUS\OLD, the new ones take their places, the
//!    kernel goes beside the running one (safeupdate.rs). Cut off, or not starting twice, it
//!    all goes back, and a version that didn't start isn't offered again.
//!
//! What fetches is a program (user/getprog.rs); it is never asked whether something is good.
//! UPDATE.TXT and SYSTEM.TXT in \ZARUS\, where no program may write, keep what is known.

use crate::fat::{DirEntry, Stream, Volume};
use crate::inet::{self, Iface};
use crate::sysfiles::DIR;
use crate::{prefs, safeupdate, sched, time, version};
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};
use spin::Mutex;
pub use zlist::system::Release;
use zlist::system::{self, KERNEL, Part};
use zlist::{Key, Refused, newer, unhex};

/// Settings: look once a day; install by itself at night, while charging.
pub static LOOK: AtomicU8 = AtomicU8::new(1);
pub static NIGHT: AtomicU8 = AtomicU8::new(0);

const LIST_URL: &str = "https://raw.githubusercontent.com/steven21in/zstore/main/system.txt";
const NEXT: &str = "NEXT";
const NOTES: &str = "ZARUS\\UPDATE.TXT";
const LIST: &str = "ZARUS\\SYSTEM.TXT";
/// Stays free on the drive.
const ROOM: u64 = 64 << 20;
/// After a look that failed, or a night that did.
const AGAIN_MS: u64 = 3_600_000;
/// The hours of "at night", and how long nobody may have used it (seconds).
const HOURS: core::ops::Range<u8> = 2..5;
const UNUSED_S: u64 = 30 * 60;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Stage {
    Idle,
    Looking,
    /// Bytes so far, of all.
    Downloading(u64, u64),
    /// Reading back what came: the same.
    Checking(u64, u64),
    Ready,
    Installing,
}

/// What the page shows.
#[derive(Clone)]
pub struct Now {
    pub stage: Stage,
    /// The newer version there is.
    pub new: Option<Arc<Release>>,
    /// What has to be fetched for it (None: not known yet).
    pub size: Option<u64>,
    /// The version that didn't start.
    pub failed: Option<String>,
    /// The day of the last look that got an answer ("2027-01-12").
    pub looked: String,
    pub error: Option<String>,
}

static NOW: Mutex<Now> = Mutex::new(Now { stage: Stage::Idle, new: None, size: None, failed: None, looked: String::new(), error: None });
/// One piece of work at a time.
static BUSY: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);

pub fn now() -> Now {
    NOW.lock().clone()
}

/// Does a new version wait for the person?
pub fn waits() -> bool {
    NOW.lock().new.is_some()
}

fn set(f: impl FnOnce(&mut Now)) {
    f(&mut NOW.lock());
    crate::desktop::update_changed();
}

fn stage(s: Stage) {
    set(|n| n.stage = s);
}

/// The version that runs. (The test's new kernels are this one, but say they are newer.)
fn ours() -> &'static str {
    if safeupdate::test_fault(b'8') { "999.0" } else { version::VERSION }
}

// ---- where from ----

struct Setup {
    key: Option<Key>,
    url: String,
    host: Option<String>,
}

/// The key, and where the list is. In an emulator the person who runs it may name others
/// (tools/sysupdatetest.py), or "none" for no updates at all (tools/uitest.py); a real
/// computer never asks.
fn setup() -> &'static Setup {
    static ONCE: spin::Once<Setup> = spin::Once::new();
    ONCE.call_once(|| {
        let test = crate::fwcfg::read("opt/zarus/system").and_then(|b| String::from_utf8(b).ok());
        if test.as_deref() == Some("none") {
            return Setup { key: None, url: String::new(), host: None };
        }
        if let Some(t) = test
            && let Some((key, url)) = t.trim().split_once(' ')
            && let Some(key) = unhex(key)
        {
            crate::println!("[update] key and address of this emulator are used: {url}");
            let host = url.split("://").nth(1).and_then(|r| r.split(['/', ':']).next()).map(String::from);
            return Setup { key: Some(key), url: String::from(url), host };
        }
        Setup { key: crate::store::reserve(), url: String::from(LIST_URL), host: None }
    })
}

/// Are there updates at all? (Not before there is a key.)
pub fn open() -> bool {
    setup().key.is_some()
}

pub fn may_reach(host: &str) -> bool {
    // (zStore's, for the protection lists: listsync.rs.)
    crate::store::may_reach(host) || setup().host.as_deref() == Some(host)
}

// ---- what is kept ----

#[derive(Clone, Default)]
struct Notes {
    /// The highest list number seen.
    seen: u64,
    looked: String,
    /// The version the last restart was for, until it is known how that went.
    trying: Option<String>,
    failed: Option<String>,
}

fn notes(v: &Volume) -> Notes {
    let mut n = Notes::default();
    let t = v.read_path(NOTES).ok().flatten().unwrap_or_default();
    for (k, v) in String::from_utf8_lossy(&t).lines().filter_map(|l| l.split_once(' ')) {
        match k {
            "seen" => n.seen = v.parse().unwrap_or(0),
            "looked" => n.looked = v.into(),
            "trying" => n.trying = Some(v.into()),
            "failed" => n.failed = Some(v.into()),
            _ => {}
        }
    }
    n
}

fn keep(v: &Volume, n: &Notes) -> Result<(), String> {
    let mut t = format!("seen {}\nlooked {}\n", n.seen, n.looked);
    for (k, v) in [("trying", &n.trying), ("failed", &n.failed)] {
        if let Some(v) = v {
            t += &format!("{k} {v}\n");
        }
    }
    v.write_path(NOTES, t.as_bytes())
}

pub fn today() -> String {
    time::date().map_or(String::new(), |(y, m, d, _)| format!("{y}-{m:02}-{d:02}"))
}

// ---- files ----

fn path_of(name: &str) -> String {
    format!("{DIR}\\{}", name.replace('/', "\\"))
}

/// What part number `k` is called until it is installed.
fn waiting(k: usize, p: &Part) -> String {
    format!("{:02X}{:02X}{:02X}{:02X}.{k:03X}", p.sha256[0], p.sha256[1], p.sha256[2], p.sha256[3])
}

/// Is the file `e` what the list says? `far` hears how many bytes were read.
fn is(v: &Volume, e: &DirEntry, p: &Part, far: &mut dyn FnMut(u64)) -> bool {
    if e.is_dir || e.size as u64 != p.size {
        return false;
    }
    let mut h = crate::crypto::Sha256::new();
    let mut buf = alloc::vec![0u8; (p.size as usize).min(1 << 20)];
    let mut at = 0;
    while at < p.size {
        match v.read_file_range(e.first, p.size, at, &mut buf) {
            Ok(n) if n > 0 => {
                h.update(&buf[..n]);
                at += n as u64;
                far(n as u64);
            }
            _ => return false,
        }
    }
    h.finish() == p.sha256
}

/// The parts that aren't here yet as they should be. (Files of the same length are read
/// whole: a minute from a slow stick, but only when there is a new version.)
fn missing(v: &Volume, r: &Release) -> Result<Vec<usize>, String> {
    let mut out = Vec::new();
    for (k, p) in r.files.iter().enumerate() {
        let here = if p.name == KERNEL {
            safeupdate::running_kernel(v).is_ok_and(|d| crate::crypto::sha256(&d) == p.sha256)
        } else {
            v.lookup(&path_of(&p.name))?.1.is_some_and(|e| is(v, &e, p, &mut |_| ()))
        };
        if !here {
            out.push(k);
        }
    }
    Ok(out)
}

fn next_folder(v: &Volume) -> Result<u32, String> {
    let dir = v.dir_cluster(DIR)?;
    Ok(match v.find_name(dir, NEXT)? {
        Some(e) if e.is_dir => e.first,
        Some(_) => return Err(format!("\\{DIR}\\{NEXT} is a file.")),
        None => v.create_dir_in(dir, NEXT)?.first,
    })
}

fn clear_next(v: &Volume) {
    if let Ok((_, Some(e))) = v.lookup(&format!("{DIR}\\{NEXT}")) {
        let _ = v.delete_tree(&e);
    }
}

// ---- the list ----

fn refused(e: Refused) -> String {
    crate::println!("[update] the list was refused: {e:?}");
    String::from(match e {
        Refused::Form => "The update list can't be read.",
        Refused::Signature => "The update list isn't signed for this system, so it isn't used.",
        Refused::Old => "The update list is older than the one before, so it isn't used.",
    })
}

/// Something came from UPDATER.EXE.
pub fn piece(d: &[u8]) -> Result<(), String> {
    if STOP.load(Relaxed) {
        return Err(String::from("Stopped."));
    }
    // (Taken out: writing to the drive takes its time.)
    let Some(mut to) = COMING.lock().take() else { return Err(String::from("Nothing is wanted.")) };
    let r = to.take(d);
    *COMING.lock() = Some(to);
    r
}

/// Where the pieces go.
enum Coming {
    List(Vec<u8>),
    /// A protection list (listsync.rs): how many bytes it may have.
    Bytes(Vec<u8>, usize),
    Files(Files),
}
static COMING: Mutex<Option<Coming>> = Mutex::new(None);

struct Files {
    vol: Volume,
    next: u32,
    release: Arc<Release>,
    /// Those of this part of the pack, the first one on its way.
    parts: VecDeque<usize>,
    open: Option<(Stream, crate::crypto::Sha256)>,
    /// Bytes, for the page.
    got: u64,
    all: u64,
    shown: u64,
}

impl Coming {
    fn take(&mut self, d: &[u8]) -> Result<(), String> {
        match self {
            Coming::List(v) if v.len() + d.len() > zlist::LIST_MAX => Err(String::from("The update list is too long.")),
            Coming::List(v) => {
                v.extend_from_slice(d);
                Ok(())
            }
            Coming::Bytes(v, most) if v.len() + d.len() > *most => Err(String::from("More came than was asked for.")),
            Coming::Bytes(v, _) => {
                v.extend_from_slice(d);
                FAR.store(v.len() as u64, Relaxed);
                Ok(())
            }
            Coming::Files(f) => f.take(d),
        }
    }
}

impl Files {
    fn take(&mut self, mut d: &[u8]) -> Result<(), String> {
        while !d.is_empty() {
            let k = *self.parts.front().ok_or("More came than was asked for.")?;
            let p = &self.release.files[k];
            if self.open.is_none() {
                self.open = Some((self.vol.stream_start(p.size as usize)?, crate::crypto::Sha256::new()));
            }
            let Some((s, h)) = self.open.as_mut() else { return Ok(()) };
            let n = d.len().min(p.size as usize - s.received());
            h.update(&d[..n]);
            self.vol.stream_push(s, &d[..n])?;
            d = &d[n..];
            self.got += n as u64;
            if s.received() as u64 == p.size
                && let Some((s, h)) = self.open.take()
            {
                if h.finish() != p.sha256 {
                    let _ = self.vol.stream_abort(s);
                    self.got -= p.size;
                    crate::println!("[update] {} isn't what was signed", p.name);
                    return Err(String::from(NOT_SIGNED));
                }
                // (Only now it gets a name.)
                let name = waiting(k, p);
                let e = match self.vol.find_name(self.next, &name)? {
                    Some(e) => e,
                    None => self.vol.create_file_in(self.next, &name)?,
                };
                self.vol.stream_finish(s, &e.entry())?;
                self.parts.pop_front();
            }
        }
        if self.got >= self.shown + (self.all / 200).max(1 << 20) || self.got == self.all {
            self.shown = self.got;
            stage(Stage::Downloading(self.got, self.all));
        }
        Ok(())
    }
}

const NOT_SIGNED: &str = "What came is not what was signed, so it isn't used.";

/// How far `bytes` is.
static FAR: AtomicU64 = AtomicU64::new(0);

/// Fetch what is at `url` into memory: a list (`size` 0), or a file of that size. `far` hears
/// how many bytes came. For listsync.rs, which has the turn.
pub fn bytes(url: &str, size: u64, far: &mut dyn FnMut(u64)) -> Result<Vec<u8>, String> {
    let most = if size == 0 { zlist::LIST_MAX } else { size as usize };
    FAR.store(0, Relaxed);
    *COMING.lock() = Some(Coming::Bytes(Vec::with_capacity(size as usize), most));
    let done = Arc::new(Mutex::new(None));
    let (url, out) = (String::from(url), done.clone());
    let _ = sched::spawn(move || {
        let r = crate::user::getprog::fetch(&url, 0, 0);
        *out.lock() = Some(r);
    });
    let r = loop {
        if let Some(r) = done.lock().take() {
            break r;
        }
        if size != 0 {
            far(FAR.load(Relaxed));
        }
        sched::sleep_ms(250);
    };
    let came = COMING.lock().take();
    r?;
    match came {
        Some(Coming::Bytes(v, _)) => Ok(v),
        _ => Err(String::from("Nothing came.")),
    }
}

/// Only one thing is fetched at a time.
pub fn take_turn() -> bool {
    let mine = !BUSY.swap(true, Relaxed);
    if mine {
        STOP.store(false, Relaxed);
    }
    mine
}

pub fn give_turn() {
    BUSY.store(false, Relaxed);
}

/// Look what the newest version is.
fn look() -> Result<(), String> {
    let before = NOW.lock().stage;
    stage(Stage::Looking);
    let r = look_in();
    // (Unless the look itself found out more: what was ready still is.)
    set(|now| {
        if now.stage == Stage::Looking {
            now.stage = before;
        }
    });
    let Some((version, date, number)) = r? else {
        crate::println!("[update] there is no list yet, so nothing newer than {}", ours());
        return Ok(());
    };
    crate::println!("[update] the list says {version} of {date}, number {number}; this is {}", ours());
    Ok(())
}

/// What the fetcher says of an address with nothing at it (apps/common/src/http.rs).
pub const GONE: &str = "This isn't there any more.";

/// The newest version on the list, its day and the list's number. None: no version has been
/// put there yet.
fn look_in() -> Result<Option<(String, String, u64)>, String> {
    let key = setup().key.ok_or("Updates aren't open yet.")?;
    *COMING.lock() = Some(Coming::List(Vec::new()));
    let r = crate::user::getprog::fetch(&setup().url, 0, 0);
    let came = COMING.lock().take();
    let v = crate::fat::stick_volume()?;
    let mut n = notes(&v);
    // (Once there was a list, one that is gone is a fault.)
    if r.as_ref().is_err_and(|e| e == GONE) && n.seen == 0 {
        n.looked = today();
        keep(&v, &n)?;
        set(|now| now.looked = n.looked.clone());
        return Ok(None);
    }
    r?;
    let Some(Coming::List(d)) = came else { return Err(String::from("Nothing came.")) };
    let r = system::open(&d, &key, n.seen).map_err(refused)?;
    let says = (r.version.clone(), r.date.clone(), r.number);
    if r.number > n.seen {
        v.write_path(LIST, &d)?;
    }
    (n.seen, n.looked) = (r.number, today());
    keep(&v, &n)?;
    set(|now| now.looked = n.looked.clone());
    offer(&v, r, &n);
    Ok(Some(says))
}

/// Offer `r` if it is newer than this system and didn't fail before.
fn offer(v: &Volume, r: Release, n: &Notes) {
    if !newer(&r.version, ours()) || n.failed.as_deref() == Some(r.version.as_str()) {
        clear_next(v);
        return set(|now| (now.new, now.size, now.stage) = (None, None, Stage::Idle));
    }
    let known = now();
    if known.new.as_deref() == Some(&r) && known.size.is_some() {
        return;
    }
    let r = Arc::new(r);
    set(|now| (now.new, now.size, now.stage) = (Some(r.clone()), None, Stage::Looking));
    // How much of it isn't here, less what came before it was stopped.
    let size = missing(v, &r).map(|m| to_fetch(v, &r, &m).iter().map(|&k| r.files[k].size).sum());
    match size {
        Ok(0) => ready(v, &r),
        Ok(s) => set(|now| (now.size, now.stage) = (Some(s), Stage::Idle)),
        Err(e) => {
            crate::println!("[update] can't compare the files: {e}");
            stage(Stage::Idle);
        }
    }
}

/// Those of `parts` that don't wait in NEXT already. (Looks at their length only: all are
/// read before they are used.)
fn to_fetch(v: &Volume, r: &Release, parts: &[usize]) -> Vec<usize> {
    let there = next_folder(v).and_then(|d| v.list_dir(d)).unwrap_or_default();
    parts.iter().copied().filter(|&k| !there.iter().any(|e| e.size as u64 == r.files[k].size && e.name.eq_ignore_ascii_case(&waiting(k, &r.files[k])))).collect()
}

// ---- downloading ----

fn download() -> Result<(), String> {
    let r = now().new.ok_or("There is no new version.")?;
    let v = crate::fat::stick_volume()?;
    set(|n| (n.stage, n.error) = (Stage::Downloading(0, n.size.unwrap_or(0)), None));
    let need = missing(&v, &r)?;
    let next = next_folder(&v)?;
    // What an earlier version left there.
    let names: Vec<String> = need.iter().map(|&k| waiting(k, &r.files[k])).collect();
    for e in v.list_dir(next)? {
        if !names.iter().any(|n| n.eq_ignore_ascii_case(&e.name)) {
            v.delete_entry(&e)?;
        }
    }
    let mut left: VecDeque<usize> = to_fetch(&v, &r, &need).into();
    let all: u64 = left.iter().map(|&k| r.files[k].size).sum();
    let (_, free) = v.space()?;
    if free < all + ROOM {
        return Err(format!("There isn't enough free space: {} more is needed.", crate::files::size_text(all + ROOM - free)));
    }
    let mut got = 0;
    crate::println!("[update] {} of {} files of version {} are fetched, {} KiB", left.len(), r.files.len(), r.version, all / 1024);
    stage(Stage::Downloading(0, all));
    let mut failures = 0;
    while let Some(&first) = left.front() {
        // As many as follow each other in the pack.
        let run = left.iter().enumerate().take_while(|(i, k)| **k == first + i).count();
        let parts: VecDeque<usize> = left.iter().take(run).copied().collect();
        let from = r.files[first].at;
        let len = parts.iter().map(|&k| r.files[k].size).sum();
        let vol = crate::fat::stick_volume()?;
        *COMING.lock() = Some(Coming::Files(Files { vol, next, release: r.clone(), parts, open: None, got, all, shown: got }));
        let went = crate::user::getprog::fetch(&r.pack, from, len);
        let Some(Coming::Files(f)) = COMING.lock().take() else { return Err(String::from("The download stopped.")) };
        let done = run - f.parts.len();
        got = f.got;
        if let Some((s, _)) = f.open {
            got -= s.received() as u64;
            let _ = f.vol.stream_abort(s);
        }
        left.drain(..done);
        if STOP.load(Relaxed) {
            return Err(String::new());
        }
        if done == run {
            continue;
        }
        let why = went.err().unwrap_or_else(|| String::from("The download ended too soon."));
        crate::println!("[update] stopped at {}: {why}", r.files[first + done].name);
        // (Another try helps when the connection broke, not against a changed file.)
        failures = if done > 0 { 0 } else { failures + 1 };
        if why == NOT_SIGNED || failures >= 5 {
            return Err(why);
        }
        for _ in 0..failures * 20 + 4 {
            sched::sleep_ms(250);
            if STOP.load(Relaxed) {
                return Err(String::new());
            }
        }
    }
    ready(&v, &r);
    if now().stage == Stage::Ready { Ok(()) } else { Err(String::from("What was downloaded can't be read back from the drive. Try again.")) }
}

/// Everything for `r` came: read it all back, and only then it may be installed. What isn't
/// good is thrown away.
fn ready(v: &Volume, r: &Release) {
    let check = || -> Result<bool, String> {
        let need = missing(v, r)?;
        let next = next_folder(v)?;
        let all = need.iter().map(|&k| r.files[k].size).sum();
        let (mut at, mut shown, mut good) = (0, 0, true);
        stage(Stage::Checking(0, all));
        for &k in &need {
            let p = &r.files[k];
            let e = v.find_name(next, &waiting(k, p))?;
            let fine = e.as_ref().is_some_and(|e| {
                is(v, e, p, &mut |n| {
                    at += n;
                    if at >= shown + (16 << 20) {
                        shown = at;
                        stage(Stage::Checking(at, all));
                    }
                })
            });
            if !fine {
                good = false;
                crate::println!("[update] {} didn't read back the same", p.name);
                if let Some(e) = e {
                    v.delete_entry(&e)?;
                }
            }
        }
        Ok(good)
    };
    let good = check().unwrap_or_else(|e| {
        crate::println!("[update] can't check what was downloaded: {e}");
        false
    });
    let size = missing(v, r).ok().map(|m| to_fetch(v, r, &m).iter().map(|&k| r.files[k].size).sum());
    set(|n| {
        n.stage = if good { Stage::Ready } else { Stage::Idle };
        n.size = size;
    });
    if good {
        crate::println!("[update] version {} is ready: it is installed at the restart", r.version);
    }
}

// ---- installing ----

/// Put the new version in place and restart. Returns only if that didn't work.
fn install(quiet: bool) -> Result<(), String> {
    if now().stage != Stage::Ready {
        return Err(String::from("The update isn't ready."));
    }
    let r = now().new.ok_or("There is no new version.")?;
    stage(Stage::Installing);
    for _ in 0..100 {
        if !safeupdate::busy() {
            break;
        }
        sched::sleep_ms(1000);
    }
    let v = crate::fat::stick_volume()?;
    let mut n = notes(&v);
    n.trying = Some(r.version.clone());
    keep(&v, &n)?;
    safeupdate::begin(&v)?;
    let done = place(&v, &r);
    if let Err(e) = done {
        safeupdate::undo(&v);
        n.trying = None;
        let _ = keep(&v, &n);
        set(|n| (n.stage, n.size) = (Stage::Idle, None));
        return Err(e);
    }
    crate::println!("[update] version {} is in place, restarting", r.version);
    if quiet {
        prefs::quiet_start();
    }
    crate::desktop::restart_updated(quiet)
}

fn place(v: &Volume, r: &Release) -> Result<(), String> {
    let next = next_folder(v)?;
    let mut kernel = None;
    // (Lists by which the PC's tools and the browser's engine know their files: after this
    // they would be wrong.)
    safeupdate::keep(v, "BIGFILES.TXT")?;
    for (k, p) in r.files.iter().enumerate() {
        // (What isn't in NEXT is in its place already: `ready` made sure of it.)
        let Some(e) = v.find_name(next, &waiting(k, p))? else { continue };
        if p.name == KERNEL {
            kernel = v.read_path(&format!("{DIR}\\{NEXT}\\{}", waiting(k, p)))?;
            continue;
        }
        crate::net::make_folders(v, &p.name)?;
        safeupdate::keep(v, &p.name)?;
        let (dir, there) = v.lookup(&path_of(&p.name))?;
        if let Some(old) = there {
            v.delete_entry(&old)?;
        }
        v.rename_entry(&e, dir, p.name.rsplit('/').next().unwrap_or(&p.name))?;
    }
    let kernel = kernel.ok_or("The new kernel is missing.")?;
    let signed = r.files.iter().any(|p| p.name == KERNEL && crate::crypto::sha256(&kernel) == p.sha256);
    if !signed {
        return Err(String::from(NOT_SIGNED));
    }
    if !safeupdate::install(v, &kernel)? {
        crate::println!("[update] there is no STARTER.EFI here: this update can't undo itself");
    }
    crate::nvme::flush();
    Ok(())
}

// ---- at the start, once a day, at night ----

/// How the restart for a new version went.
fn settle(v: &Volume) {
    let mut n = notes(v);
    if let Some(t) = n.trying.take() {
        if newer(&t, ours()) {
            if safeupdate::gave_up() {
                crate::println!("[update] version {t} didn't start: it isn't offered again");
                n.failed = Some(t);
            } else {
                crate::println!("[update] version {t} wasn't installed");
            }
        } else {
            crate::println!("[update] version {t} runs");
            n.failed = None;
            clear_next(v);
        }
        if let Err(e) = keep(v, &n) {
            crate::println!("[update] {e}");
        }
    }
    set(|now| (now.failed, now.looked) = (n.failed.clone().filter(|f| newer(f, ours())), n.looked.clone()));
    if let (Some(key), Ok(Some(d))) = (setup().key, v.read_path(LIST))
        && let Ok(r) = system::open(&d, &key, n.seen)
    {
        offer(v, r, &n);
    }
}

pub fn online() -> bool {
    [Iface::Wifi, Iface::Usb].into_iter().any(|i| inet::address(i).is_some())
}

/// Is it a time when a restart bothers nobody?
fn night() -> bool {
    NIGHT.load(Relaxed) != 0
        && time::clock().is_some_and(|(h, _)| HOURS.contains(&h))
        && crate::battery::state().is_some_and(|b| b.ac && b.percent >= 30)
        && (crate::power::asleep() || crate::idle::idle_secs() >= UNUSED_S)
        && !crate::ssdinstall::working()
        && crate::desktop::nothing_open()
}

/// Do `what` on a thread of its own, if nothing else is going on.
fn work(what: fn() -> Result<(), String>) -> bool {
    if BUSY.swap(true, Relaxed) {
        return false;
    }
    STOP.store(false, Relaxed);
    let _ = sched::spawn_named("Software update", move || {
        run(what);
        BUSY.store(false, Relaxed);
    });
    true
}

fn run(what: fn() -> Result<(), String>) -> bool {
    set(|n| n.error = None);
    let r = what();
    if let Err(e) = &r {
        // (What came so far needn't come again. Reading it takes a moment, and until then the
        // page shows no button that wouldn't work yet.)
        let mut size = now().size;
        if let (Some(r), Ok(v)) = (now().new, crate::fat::stick_volume())
            && let Ok(m) = missing(&v, &r)
        {
            size = Some(to_fetch(&v, &r, &m).iter().map(|&k| r.files[k].size).sum());
        }
        set(|n| {
            if n.stage != Stage::Ready {
                n.stage = Stage::Idle;
            }
            n.size = size;
            n.error = Some(e.clone()).filter(|e| !e.is_empty());
        });
        crate::println!("[update] {}", if e.is_empty() { "stopped" } else { e.as_str() });
    }
    r.is_ok()
}

fn at_night() -> Result<(), String> {
    look()?;
    let n = now();
    if n.new.is_some() && n.stage != Stage::Ready {
        download()?;
    }
    if now().stage == Stage::Ready && night() { install(true) } else { Ok(()) }
}

/// On the page while the firewall asks about every new place.
const ASKS: &str = "The firewall asks first: tap Look now, then Allow Always.";

pub fn start() {
    if !open() {
        return;
    }
    // (On its own thread: the drive and the settings come later.)
    sched::spawn_named("Software updates", || {
        // The drive may still be coming up, and the last update be under way.
        while safeupdate::busy() || !crate::prefs::LOADED.load(Relaxed) {
            sched::sleep_ms(1000);
        }
        if let Ok(v) = crate::fat::stick_volume() {
            BUSY.store(true, Relaxed);
            settle(&v);
            BUSY.store(false, Relaxed);
        }
        // Restarted at night: nobody asked for a lit screen.
        if prefs::QUIET.load(Relaxed) {
            sched::sleep_ms(10_000);
            if crate::idle::idle_secs() >= 10 && !crate::power::asleep() {
                crate::println!("[update] the start after an update at night: back to sleep");
                crate::power::sleep();
            }
        }
        let mut next = time::uptime_ms() + 60_000;
        loop {
            sched::sleep_lazy(5000, 30_000);
            if time::uptime_ms() < next || BUSY.load(Relaxed) || !online() {
                continue;
            }
            // (The day is only known once the clock is.)
            let due = LOOK.load(Relaxed) != 0 && time::date().is_some() && NOW.lock().looked != today() && !crate::power::asleep();
            if !(night() || due) {
                continue;
            }
            // Nobody tapped anything, so the firewall isn't made to ask now.
            if crate::firewall::would_ask(crate::user::playnet::UPDATES, &crate::store::HOSTS) {
                if NOW.lock().error.as_deref() != Some(ASKS) {
                    crate::println!("[update] the firewall would ask first: nothing until somebody looks");
                    set(|n| n.error = Some(String::from(ASKS)));
                }
                continue;
            }
            if !BUSY.swap(true, Relaxed) {
                STOP.store(false, Relaxed);
                let by_night = night();
                crate::println!("[update] {}", if by_night { "nobody uses it now: is there a new version?" } else { "the look of the day" });
                run(if by_night { at_night } else { look });
                BUSY.store(false, Relaxed);
                next = time::uptime_ms() + AGAIN_MS;
            }
        }
    });
}

// ---- what a person asks for ----

pub fn look_now() -> bool {
    work(look)
}

pub fn download_now() -> bool {
    work(download)
}

pub fn stop() {
    STOP.store(true, Relaxed);
}

pub fn restart_now() -> bool {
    work(|| install(false))
}

/// The shell's `update wifi [look|get|stop|restart|night]` (`night`: as if it were one).
pub fn command(word: Option<&str>) {
    let did = match word {
        Some("look") => look_now(),
        Some("get") => download_now(),
        Some("restart") => restart_now(),
        Some("night") => work(|| {
            look()?;
            if now().new.is_some() && now().stage != Stage::Ready {
                download()?;
            }
            install(true)
        }),
        Some("stop") => {
            stop();
            true
        }
        _ => true,
    };
    if !did {
        crate::println!("update: something is going on already");
    }
    let n = now();
    crate::println!("update: this is {}, newest {}, {:?}, to fetch {:?}, failed {:?}, looked {}, {}", ours(), n.new.map_or(String::from("the same"), |r| r.version.clone()), n.stage, n.size, n.failed, n.looked, n.error.unwrap_or_default());
}
