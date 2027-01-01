//! zStore's checks (the app itself is a program, apps/store): nothing it fetches is
//! believed here because the program says so.
//!
//! 1. The list of apps carries a signature by the key in `EVERYDAY`, or by one the reserve
//!    key has named since (apps/zlist).
//! 2. It isn't older than one seen before.
//! 3. The app is made for the calls this system has (`OLDEST` to `INTERFACE` in apps/lzapp).
//! 4. What came has the size and the SHA-256 the list says.
//! 5. The malware scanner knows nothing bad of it.
//!
//! An app is one file in `\ZARUS\APPS\`, with its version in the name, and the one before
//! it stays beside it to go back to. Which one counts is in `\ZARUS\STORE.TXT`. No program
//! may write, move or delete anything in \ZARUS\ (nt/files.rs, user/files.rs). STORE.TXT changes last and at once, so a power cut leaves either
//! the old version or the new one. Each time an app is started its file is compared with
//! what is written there. An app that comes with Zarus OS is started from \ZARUS\ when that
//! copy is as new, or when the other one is gone or changed. Others are only there once
//! zStore brought them, and can be removed.
//!
//! A large app (Daybreak with its engine, some 350 MB) is a folder, `\ZARUS\APPS\ID-VERSION\`.
//! Its files are written as they come, and one gets its name only when its SHA-256 is the
//! signed one, so what is there after a break needn't come again. An update fetches the
//! files that changed; the others move over from the folder before (`settle`), when the app
//! isn't open. So there is no going back to the one before.

use crate::fat::{Stream, Volume};
use crate::sysfiles;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use spin::Mutex;
use zlist::{App, Key, List, Refused, Trust, hex, newer, unhex};

/// The public halves of the two keys: the reserve key, and the everyday key with its number.
/// (None: no list is good.) The keys themselves are only with their owner (tools/zstore.py
/// makes them).
const KEYS: Option<(Key, u32, Key)> = Some(([0xa3, 0x90, 0x9d, 0x16, 0xbc, 0xdc, 0xba, 0x01, 0xea, 0x4e, 0xa2, 0x0e, 0x0d, 0x95, 0xd1, 0xbc, 0x80, 0xc3, 0xdc, 0x92, 0xa9, 0xcb, 0x64, 0xf5, 0x9a, 0xb9, 0xcb, 0x6e, 0x7f, 0xd1, 0xe3, 0xaf], 1, [0x86, 0x05, 0xd6, 0x69, 0x7d, 0x82, 0xfb, 0x8b, 0xf4, 0x2a, 0xcc, 0x15, 0x17, 0xef, 0xa5, 0x22, 0x25, 0x2e, 0x44, 0x1a, 0x7e, 0x8a, 0x58, 0x2f, 0x4b, 0xb2, 0x52, 0xc0, 0x35, 0x4f, 0x1e, 0x0d]));

/// Where the list is.
const LIST_URL: &str = "https://raw.githubusercontent.com/steven21in/zstore/main/list.txt";
/// Where zStore may go. (It needs nothing else; what is fetched is checked all the same.)
pub const HOSTS: [&str; 5] = ["github.com", "raw.githubusercontent.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com", "codeload.github.com"];

const STATE: &str = "ZARUS\\STORE.TXT";
const FOLDER: &str = "ZARUS\\APPS";
const LIST: &str = "ZARUS\\ZSTORE.TXT";
const FIRST_LINE: &str = "store 1";

/// The apps this system has a window for. One that isn't here can't be installed, whatever
/// the list says.
struct Known {
    id: &'static str,
    name: &'static str,
    /// The copy that comes with the system (sysfiles.rs), if it does, and its version.
    file: usize,
    version: &'static str,
    /// Where the system comes with it, that copy can more than zStore's (it plays H.264 and
    /// AAC, which need licences to be given out): it stays, whatever the list has.
    fuller: bool,
}
const KNOWN: [Known; 5] = [
    Known { id: "draw", name: "Draw", file: sysfiles::DRAW, version: env!("DRAW_VERSION"), fuller: false },
    Known { id: "editor", name: "Text Editor", file: sysfiles::EDITOR, version: env!("EDITOR_VERSION"), fuller: false },
    Known { id: "media", name: "Music and Video", file: sysfiles::PLAYER, version: env!("PLAYER_VERSION"), fuller: true },
    Known { id: "daybreak", name: crate::desktop::BROWSER_NAME, file: sysfiles::BROWSER, version: env!("BROWSER_VERSION"), fuller: true },
    // Not an app but what Windows programs need: Wine, in files of its own.
    Known { id: "wine", name: "Windows programs", file: sysfiles::WINE, version: "9.0", fuller: true },
];

/// Stays free on the drive when a large app comes.
const ROOM: u64 = 64 << 20;

/// A version that was installed. `size` and `sha256` are the program's.
#[derive(Clone, PartialEq, Debug)]
struct Copy {
    version: String,
    interface: u32,
    size: u64,
    sha256: Key,
    /// The files of a large app, the program first.
    parts: Vec<Part>,
}

#[derive(Clone, PartialEq, Debug)]
struct Part {
    /// With "/" between folders.
    name: String,
    size: u64,
    sha256: Key,
}

impl Copy {
    fn of(a: &App) -> Copy {
        let (size, sha256) = a.program();
        let parts = a.parts.iter().map(|p| Part { name: p.name.clone(), size: p.size, sha256: p.sha256 }).collect();
        Copy { version: a.version.clone(), interface: a.interface, size, sha256, parts }
    }
}

#[derive(Clone)]
struct Have {
    id: String,
    now: Copy,
    /// The one to go back to; of a large app, the one whose files are still to be moved.
    before: Option<Copy>,
    /// When it came (`time::clock`, for "Updated lately").
    when: String,
}

struct State {
    trust: Trust,
    have: Vec<Have>,
}

/// None: not read yet.
static NOW: Mutex<Option<State>> = Mutex::new(None);
static APPS: Mutex<Option<List>> = Mutex::new(None);
/// One change at a time.
static CHANGE: Mutex<()> = Mutex::new(());

/// The apps of `KNOWN` that came from zStore, a bit each.
static HERE: AtomicU32 = AtomicU32::new(UNREAD);
const UNREAD: u32 = 1 << 31;

/// What was started last of each app, by its program file.
struct Started {
    file: usize,
    version: String,
    /// The folder it is in, if it is a large app from zStore.
    folder: Option<String>,
}
static STARTED: Mutex<Vec<Started>> = Mutex::new(Vec::new());

/// What is on its way.
struct Coming {
    app: App,
    what: What,
    /// Why it can't go on.
    wrong: Option<String>,
}

enum What {
    One(Vec<u8>),
    Many(Files),
}

/// The files of a large app that aren't here yet.
struct Files {
    vol: Volume,
    /// The numbers of those still to come, the first one on its way.
    left: VecDeque<usize>,
    open: Option<(Stream, crate::crypto::Sha256)>,
}
static COMING: Mutex<Option<Coming>> = Mutex::new(None);

// ---- keys ----

/// The keys, and where the list is. In an emulator the person who runs it may name others
/// (tools/storetest.py), as they could change anything else there; a real computer never asks.
struct Setup {
    keys: Option<(Key, u32, Key)>,
    url: String,
    host: Option<String>,
}

fn setup() -> &'static Setup {
    static ONCE: spin::Once<Setup> = spin::Once::new();
    ONCE.call_once(|| {
        if let Some(t) = crate::fwcfg::read("opt/zarus/store").and_then(|b| String::from_utf8(b).ok()) {
            let p: Vec<&str> = t.split_whitespace().collect();
            if let [reserve, everyday, url] = p[..] && let (Some(r), Some(e)) = (unhex(reserve), unhex(everyday)) {
                crate::println!("[store] keys and address of this emulator are used: {url}");
                let host = url.split("://").nth(1).and_then(|r| r.split(['/', ':']).next()).map(String::from);
                return Setup { keys: Some((r, 1, e)), url: String::from(url), host };
            }
        }
        Setup { keys: KEYS, url: String::from(LIST_URL), host: None }
    })
}

pub fn list_url() -> &'static str {
    &setup().url
}

/// The reserve key's public half: new versions of the system are signed with it.
pub fn reserve() -> Option<Key> {
    KEYS.map(|k| k.0)
}

/// For what else the everyday key signs, the protection lists (listsync.rs): the reserve key,
/// the everyday key as it is now, and where their list is (beside zStore's).
pub fn signers() -> Option<(Key, Trust, String)> {
    let (reserve, ..) = setup().keys?;
    let url = format!("{}lists.txt", setup().url.strip_suffix("list.txt")?);
    Some((reserve, with(|s| s.trust).ok()?, url))
}

/// Is `host` one of GitHub's, where the list and the files are?
pub fn github(host: &str) -> bool {
    HOSTS.iter().any(|h| h.eq_ignore_ascii_case(host))
}

/// May zStore connect to `host`?
pub fn may_reach(host: &str) -> bool {
    github(host) || setup().host.as_deref() == Some(host)
}

/// The key to begin with, or the one of a newer system than the one that wrote STORE.TXT.
fn at_least(t: Trust) -> Trust {
    match setup().keys {
        Some((_, n, key)) if n > t.key_number => Trust { key_number: n, key, list: 0 },
        _ => t,
    }
}

// ---- what is kept ----

fn volume() -> Result<Volume, String> {
    crate::fat::boot_volume().map(|(v, _)| v)
}

fn copy_line(c: &Copy) -> String {
    format!("{} {} {} {}", c.version, c.interface, c.size, hex(&c.sha256))
}

fn copy_from(p: &[&str]) -> Option<Copy> {
    let [version, interface, size, sha] = p else { return None };
    zlist::number(version)?;
    Some(Copy { version: version.to_string(), interface: interface.parse().ok()?, size: size.parse().ok()?, sha256: unhex(sha)?, parts: Vec::new() })
}

fn state_from(t: &str) -> State {
    let mut s = State { trust: Trust { key_number: 0, key: [0; 32], list: 0 }, have: Vec::new() };
    let mut lines = t.lines();
    if lines.next() == Some(FIRST_LINE) {
        for l in lines {
            let p: Vec<&str> = l.split(' ').collect();
            match p[..] {
                ["trust", n, key, list] => {
                    if let (Ok(n), Some(key), Ok(list)) = (n.parse(), unhex(key), list.parse()) {
                        s.trust = Trust { key_number: n, key, list };
                    }
                }
                ["app", id, ref c @ ..] => {
                    if let Some(now) = copy_from(c) {
                        s.have.push(Have { id: id.to_string(), now, before: None, when: String::new() });
                    }
                }
                ["before", ref c @ ..] => {
                    if let Some(h) = s.have.last_mut() {
                        h.before = copy_from(c);
                    }
                }
                // (Of the version in the line before.)
                ["part", name, size, sha] => {
                    if let (Some(h), Ok(size), Some(sha256)) = (s.have.last_mut(), size.parse(), unhex(sha)) {
                        h.before.as_mut().unwrap_or(&mut h.now).parts.push(Part { name: name.to_string(), size, sha256 });
                    }
                }
                ["when", ..] => {
                    if let Some(h) = s.have.last_mut() {
                        h.when = String::from(&l[5..]);
                    }
                }
                _ => {}
            }
        }
    }
    s.trust = at_least(s.trust);
    s
}

fn state_text(s: &State) -> String {
    let mut t = format!("{FIRST_LINE}\ntrust {} {} {}\n", s.trust.key_number, hex(&s.trust.key), s.trust.list);
    let parts = |c: &Copy| c.parts.iter().map(|p| format!("part {} {} {}\n", p.name, p.size, hex(&p.sha256))).collect::<String>();
    for h in &s.have {
        t += &format!("app {} {}\n{}", h.id, copy_line(&h.now), parts(&h.now));
        if let Some(b) = &h.before {
            t += &format!("before {}\n{}", copy_line(b), parts(b));
        }
        if !h.when.is_empty() {
            t += &format!("when {}\n", h.when);
        }
    }
    t
}

fn read_text(path: &str) -> Result<Vec<u8>, String> {
    Ok(volume()?.read_path(path)?.unwrap_or_default())
}

/// Which apps of `KNOWN` `s` has.
fn mask(s: &State) -> u32 {
    KNOWN.iter().enumerate().filter(|(_, k)| s.have.iter().any(|h| h.id == k.id)).fold(0, |m, (n, _)| m | 1 << n)
}

/// Is the program `file` (a sysfiles.rs number) here: with the system, or from zStore?
/// (Quick, and right from the first picture of the desktop on.)
pub fn there(file: usize) -> bool {
    if HERE.load(Relaxed) == UNREAD {
        // (As the firmware read it: the drive may not be ready yet.)
        let s = state_from(&String::from_utf8_lossy(sysfiles::store_at_start()));
        let _ = HERE.compare_exchange(UNREAD, mask(&s), Relaxed, Relaxed);
    }
    let here = HERE.load(Relaxed);
    sysfiles::there(file) || KNOWN.iter().enumerate().any(|(n, k)| k.file == file && here & 1 << n != 0)
}

/// The id of the app in zStore whose program is `file`.
pub fn id(file: usize) -> Option<&'static str> {
    KNOWN.iter().find(|k| k.file == file).map(|k| k.id)
}

/// Look at what is kept, reading it first if that wasn't done yet. Err: the drive can't be
/// read now (then nothing is taken for missing).
fn with<R>(f: impl FnOnce(&mut State) -> R) -> Result<R, String> {
    let mut g = NOW.lock();
    if g.is_none() {
        *g = Some(state_from(&String::from_utf8_lossy(&read_text(STATE)?)));
    }
    Ok(f(g.as_mut().unwrap()))
}

/// Write `new`, and only then go by it.
fn keep(new: State) -> Result<(), String> {
    volume()?.write_path(STATE, state_text(&new).as_bytes())?;
    let (was, is) = (HERE.swap(mask(&new), Relaxed), mask(&new));
    *NOW.lock() = Some(new);
    // (Where Wine is may be another place now; what runs on it stays where it is.)
    if KNOWN.iter().any(|k| k.file == sysfiles::WINE && !busy(k)) {
        WINE_AT.lock().clear();
    }
    if was != is {
        crate::desktop::apps_changed();
    }
    Ok(())
}

// ---- the list ----

/// zStore fetched the list: check it, and keep it for when there is no internet.
pub fn offer(data: &[u8]) -> Result<(), String> {
    let _one = CHANGE.lock();
    let Some((reserve, ..)) = setup().keys else { return Err(String::from("zStore isn't open yet.")) };
    let (trust, have) = with(|s| (s.trust, s.have.clone()))?;
    let (list, now) = zlist::open(data, &reserve, &trust).map_err(|e| {
        crate::println!("[store] the list was refused: {e:?}");
        String::from(match e {
            Refused::Form => "The list of apps can't be read. It may be for a later Zarus OS.",
            Refused::Signature => "The list of apps isn't signed for Zarus OS, so it isn't used.",
            Refused::Old => "The list of apps is older than the one before, so it isn't used.",
        })
    })?;
    if now != trust || APPS.lock().is_none() {
        volume()?.write_path(LIST, data)?;
        keep(State { trust: now, have })?;
    }
    crate::println!("[store] list {} of {}: {} apps", list.number, list.date, list.apps.len());
    *APPS.lock() = Some(list);
    Ok(())
}

/// The newest list there was, checked again.
fn load_list() {
    if APPS.lock().is_some() {
        return;
    }
    let Some((reserve, ..)) = setup().keys else { return };
    let (Ok(trust), Ok(d)) = (with(|s| s.trust), read_text(LIST)) else { return };
    if let Ok((l, _)) = zlist::open(&d, &reserve, &trust) {
        *APPS.lock() = Some(l);
    }
}

fn listed(id: &str) -> Option<App> {
    load_list();
    APPS.lock().as_ref()?.apps.iter().find(|a| a.id == id).cloned()
}

/// The program file (a sysfiles.rs number) of app `id`.
pub fn file_of(id: &str) -> Option<usize> {
    known(id).map(|k| k.file)
}

fn fits(interface: u32) -> bool {
    lzapp::fits(interface).is_ok()
}

fn known(id: &str) -> Option<&'static Known> {
    KNOWN.iter().find(|k| k.id == id)
}

/// The version from zStore that is started, if it is one: newer than the built-in, and fit.
fn chosen(k: &Known) -> Option<Copy> {
    with(|s| s.have.iter().find(|h| h.id == k.id).map(|h| h.now.clone())).ok()?.filter(|c| fits(c.interface) && (!sysfiles::there(k.file) || !k.fuller && newer(&c.version, k.version)))
}

/// Does the list's `version` of `k` take the place of what is here?
fn wanted(k: &Known, v: &str) -> bool {
    !(k.fuller && sysfiles::there(k.file)) && newer(v, &version(k))
}

/// The version there is of `k` now ("": none).
fn version(k: &Known) -> String {
    chosen(k).map(|c| c.version).unwrap_or_else(|| String::from(if sysfiles::there(k.file) { k.version } else { "" }))
}

fn path(k: &Known, version: &str) -> String {
    format!("{FOLDER}\\{}-{version}.exe", k.id)
}

/// The folder of a large app's `version`, and file `name` of it.
fn folder(k: &Known, version: &str) -> String {
    format!("{FOLDER}\\{}-{version}", k.id)
}

fn inside(k: &Known, version: &str, name: &str) -> String {
    format!("{}\\{}", folder(k, version), name.replace('/', "\\"))
}

/// What is at `path`, also when its folder isn't there.
fn find(v: &Volume, path: &str) -> Result<Option<crate::fat::DirEntry>, String> {
    let mut dir = v.folder(0);
    let mut parts = path.split('\\').peekable();
    while let Some(name) = parts.next() {
        match v.find_name(dir, name)? {
            Some(e) if parts.peek().is_none() => return Ok(Some(e)),
            Some(e) if e.is_dir => dir = v.folder(e.first),
            _ => return Ok(None),
        }
    }
    Ok(None)
}

/// Is the file at `path` there, `size` bytes long?
fn is_there(v: &Volume, path: &str, size: u64) -> Result<bool, String> {
    Ok(find(v, path)?.is_some_and(|e| !e.is_dir && e.size as u64 == size))
}

/// Are the files of `k` in use?
fn busy(k: &Known) -> bool {
    if k.file == sysfiles::WINE {
        // (One that is just starting isn't counted among the programs yet.)
        let last = WINE_START.load(Relaxed);
        return crate::nt::any_runs() || last != 0 && crate::time::uptime_ms() < last + 5000;
    }
    crate::desktop::storeapp::runs(k.file) || k.file == sysfiles::BROWSER && crate::user::web::engine_runs()
}

// ---- Wine ----

/// Where Wine's files are ("": to be found out), and when a program was last started on it.
static WINE_AT: Mutex<String> = Mutex::new(String::new());
static WINE_START: AtomicU64 = AtomicU64::new(0);

/// The folder of Wine's files: the system's own, or the one from zStore. It stays the same
/// as long as a program runs on it, whatever zStore brings meanwhile.
pub fn wine_dir() -> String {
    let at = WINE_AT.lock().clone();
    if !at.is_empty() {
        return at;
    }
    let own = String::from("ZARUS\\WINE");
    let Some(k) = KNOWN.iter().find(|k| k.file == sysfiles::WINE) else { return own };
    if sysfiles::there(k.file) {
        return own;
    }
    // (With a version before it, its files aren't together yet.)
    let Ok(h) = with(|s| s.have.iter().find(|h| h.id == k.id).cloned()) else { return own };
    // (None there isn't remembered: one may be installed any moment.)
    let Some(h) = h else { return own };
    let at = folder(k, &h.before.as_ref().unwrap_or(&h.now).version);
    *WINE_AT.lock() = at.clone();
    at
}

/// A program starts on Wine: if it is the first, an update that came meanwhile is used now.
pub fn wine_starts() {
    let Some(k) = KNOWN.iter().find(|k| k.file == sysfiles::WINE) else { return };
    let waits = with(|s| s.have.iter().any(|h| h.id == k.id && h.before.is_some())).unwrap_or(false);
    if waits && !busy(k) {
        let _one = CHANGE.lock();
        if let Err(e) = volume().and_then(|v| settle(&v, k)) {
            crate::println!("[store] {}: {e}", k.name);
        }
    }
    WINE_START.store(crate::time::uptime_ms(), Relaxed);
}

/// Is Wine here?
pub fn wine_there() -> bool {
    there(sysfiles::WINE)
}

/// What app `k` needs that isn't here: the browser's engine is a Windows program.
fn needs(k: &Known) -> Option<&'static Known> {
    KNOWN.iter().find(|w| w.file == sysfiles::WINE && k.file == sysfiles::BROWSER && !wine_there())
}

/// Bring the files of a large app together that an update left where they were, and take
/// away what isn't needed any more. False: they are in use where they are.
fn settle(v: &Volume, k: &Known) -> Result<bool, String> {
    let Some(h) = with(|s| s.have.iter().find(|h| h.id == k.id).cloned())?.filter(|h| !h.now.parts.is_empty()) else { return Ok(true) };
    let Some(b) = &h.before else {
        tidy(v, k, false); // (what a power cut left)
        return Ok(true);
    };
    if busy(k) {
        return Ok(false);
    }
    for p in &h.now.parts {
        let to = inside(k, &h.now.version, &p.name);
        let same = b.parts.iter().any(|o| o == p);
        if !same || is_there(v, &to, p.size)? {
            continue;
        }
        if let Some(e) = find(v, &inside(k, &b.version, &p.name))? {
            crate::net::make_folders(v, &format!("APPS/{}-{}/{}", k.id, h.now.version, p.name))?;
            v.rename_entry(&e, v.lookup(&to)?.0, p.name.rsplit('/').next().unwrap_or(&p.name))?;
        }
    }
    let (trust, mut have) = with(|s| (s.trust, s.have.clone()))?;
    if let Some(h) = have.iter_mut().find(|h| h.id == k.id) {
        h.before = None;
    }
    keep(State { trust, have })?;
    crate::println!("[store] {} {} is together", k.name, h.now.version);
    tidy(v, k, false);
    Ok(true)
}

/// The folder that the large app `file` was started from, if that is one of zStore's.
pub fn started_in(file: usize) -> Option<String> {
    STARTED.lock().iter().find(|s| s.file == file)?.folder.clone()
}

// ---- starting ----

/// Program file `file` (a sysfiles.rs number) from zStore, if that copy is to be started. It
/// is what the signed list said: compared here, on the bytes that are then run.
pub fn program(file: usize) -> Option<Vec<u8>> {
    let k = KNOWN.iter().find(|k| k.file == file)?;
    let mut c = chosen(k);
    let note = |version: &str, folder: Option<String>| {
        let mut g = STARTED.lock();
        g.retain(|s| s.file != file);
        g.push(Started { file, version: String::from(version), folder });
    };
    let many = c.as_ref().is_some_and(|c| !c.parts.is_empty());
    let mut wrong = None;
    if many {
        match volume().and_then(|v| settle(&v, k)) {
            Ok(true) => {}
            // (Its engine is still saving its things: once more the version before.)
            Ok(false) => c = with(|s| s.have.iter().find(|h| h.id == k.id).and_then(|h| h.before.clone())).ok().flatten(),
            Err(e) => {
                crate::println!("[store] {}: {e}", k.name);
                wrong = Some("can't be read");
            }
        }
    }
    note(c.as_ref().map_or(k.version, |c| &c.version), c.as_ref().filter(|_| many).map(|c| folder(k, &c.version)));
    let c = c?;
    let p = if many { inside(k, &c.version, &c.parts[0].name) } else { path(k, &c.version) };
    let whole = |v: &Volume| -> Result<bool, String> {
        for o in &c.parts {
            if !is_there(v, &inside(k, &c.version, &o.name), o.size)? {
                crate::println!("[store] {} of {} isn't as it was", o.name, k.name);
                return Ok(false);
            }
        }
        Ok(true)
    };
    // (The program itself is compared at every start; an engine of 300 MB only when it came.
    // No program may write there.)
    let d = match volume().and_then(|v| Ok(if whole(&v)? { v.read_path(&p)? } else { None })) {
        _ if wrong.is_some() => wrong.unwrap_or(""),
        Ok(Some(d)) if d.len() as u64 != c.size || crate::crypto::sha256(&d) != c.sha256 => "was changed",
        Ok(Some(d)) if lzapp::check(&d).is_err() => "doesn't fit this Zarus OS",
        Ok(Some(d)) => {
            crate::println!("[store] {} {} is started from \\{p}", k.name, c.version);
            return Some(d);
        }
        Ok(None) => "is gone",
        Err(_) => "can't be read",
    };
    note(k.version, None);
    let then = if sysfiles::there(k.file) {
        crate::println!("[store] \\{p} {d}: the {} that comes with Zarus OS is started", k.name);
        "The version that comes with Zarus OS was opened."
    } else {
        crate::println!("[store] \\{p} {d}: {} can't be started", k.name);
        "Remove it in zStore and install it again. What you saved in it stays."
    };
    // (On a thread of its own: the desktop is held here.)
    let _ = crate::sched::spawn(move || {
        crate::desktop::notify(None, k.name, &format!("{} {} {d}. {then}", k.name, c.version));
    });
    None
}

// ---- installing ----

/// Why the listed app can't be installed here, if it can't.
fn obstacle(a: &App) -> Option<String> {
    if a.interface > lzapp::INTERFACE || known(&a.id).is_none() {
        let what = if a.system.is_empty() { String::from("a later Zarus OS") } else { format!("Zarus OS {}", a.system) };
        return Some(format!("{} needs {what}", a.version));
    }
    (a.interface < lzapp::OLDEST).then(|| format!("{} is too old for this Zarus OS", a.version))
}

/// Get ready to take app `id`. The answer's first line is its address and how many bytes
/// come; for a large app a line for each file follows: where it is in the pack, how long it
/// is there, and how long once it is unpacked. The files are given to `piece` in that order.
pub fn begin(id: &str) -> Result<String, String> {
    let a = listed(id).ok_or("This app isn't on the list any more.")?;
    if let Some(why) = obstacle(&a) {
        return Err(why + ".");
    }
    let k = known(id).ok_or("This app isn't on the list any more.")?;
    if !wanted(k, &a.version) {
        return Err(format!("{} {} is here already.", a.name, a.version));
    }
    stop(false);
    let mut t = format!("{} {}\n", a.file.url, a.file.size);
    let what = if a.parts.is_empty() {
        let mut data = Vec::new();
        data.try_reserve_exact(a.file.size as usize).map_err(|_| "There isn't enough memory for this now. Close an app and try again.")?;
        What::One(data)
    } else {
        let _one = CHANGE.lock();
        let vol = volume()?;
        // (Two updates while it is open: the files of the first must find their place before.)
        if !settle(&vol, k)? {
            return Err(format!("Close {} first, then update it.", k.name));
        }
        if let Some(n) = needs(k) {
            return Err(format!("{} needs \"{}\". Install that first.", k.name, n.name));
        }
        tidy(&vol, k, false);
        let left = missing(&vol, k, &a)?;
        let (all, free) = (left.iter().map(|&n| a.parts[n].size).sum::<u64>(), vol.space()?.1);
        if free < all + ROOM {
            return Err(format!("There isn't enough free space: {} more is needed.", crate::files::size_text(all + ROOM - free)));
        }
        t = format!("{} {}\n", a.file.url, left.iter().map(|&n| a.parts[n].packed).sum::<u64>());
        for &n in &left {
            let p = &a.parts[n];
            t += &format!("{} {} {}\n", p.at, p.packed, p.size);
        }
        crate::println!("[store] {} {}: {} of {} files come, {} KiB", a.name, a.version, left.len(), a.parts.len(), all / 1024);
        What::Many(Files { vol, left, open: None })
    };
    *COMING.lock() = Some(Coming { app: a, what, wrong: None });
    Ok(t)
}

/// The files of `a` that aren't in its folder yet, nor in the one of the version before.
fn missing(v: &Volume, k: &Known, a: &App) -> Result<VecDeque<usize>, String> {
    let old = with(|s| s.have.iter().find(|h| h.id == k.id).map(|h| h.now.clone()))?;
    let mut out = VecDeque::new();
    for (n, p) in a.parts.iter().enumerate() {
        let kept = old.as_ref().filter(|o| o.parts.iter().any(|q| q.name == p.name && q.sha256 == p.sha256));
        if !is_there(v, &inside(k, &a.version, &p.name), p.size)? && !kept.map_or(Ok(false), |o| is_there(v, &inside(k, &o.version, &p.name), p.size))? {
            out.push_back(n);
        }
    }
    Ok(out)
}

impl Files {
    fn take(&mut self, a: &App, mut d: &[u8]) -> Result<(), String> {
        while !d.is_empty() {
            let p = &a.parts[*self.left.front().ok_or(NOT_SIGNED)?];
            if self.open.is_none() {
                self.open = Some((self.vol.stream_start(p.size as usize)?, crate::crypto::Sha256::new()));
            }
            let Some((s, h)) = self.open.as_mut() else { return Ok(()) };
            let n = d.len().min(p.size as usize - s.received());
            h.update(&d[..n]);
            self.vol.stream_push(s, &d[..n])?;
            d = &d[n..];
            if s.received() as u64 == p.size
                && let Some((s, h)) = self.open.take()
            {
                if h.finish() != p.sha256 {
                    let _ = self.vol.stream_abort(s);
                    crate::println!("[store] {} isn't what was signed", p.name);
                    return Err(String::from(NOT_SIGNED));
                }
                // (Only now it gets a name.)
                let name = format!("APPS/{}-{}/{}", a.id, a.version, p.name);
                crate::net::make_folders(&self.vol, &name)?;
                let e = match self.vol.lookup(&format!("ZARUS\\{}", name.replace('/', "\\")))? {
                    (_, Some(e)) => e,
                    (dir, None) => self.vol.create_file_in(dir, name.rsplit('/').next().unwrap_or(&name))?,
                };
                self.vol.stream_finish(s, &e.entry())?;
                self.left.pop_front();
            }
        }
        Ok(())
    }
}

const NOT_SIGNED: &str = "The downloaded file is not the one that was signed for Zarus OS.";

/// The next bytes of it. False: they are no good (`finish` says why), or nothing is on its way.
pub fn piece(d: &[u8]) -> bool {
    // (Taken out: writing to the drive takes its time.)
    let Some(mut c) = COMING.lock().take() else { return false };
    let r = match &mut c.what {
        _ if c.wrong.is_some() => Err(String::new()),
        What::One(data) if (data.len() + d.len()) as u64 > c.app.file.size => Err(String::from(NOT_SIGNED)),
        What::One(data) => {
            data.extend_from_slice(d);
            Ok(())
        }
        What::Many(f) => f.take(&c.app, d),
    };
    let ok = r.is_ok();
    if let Err(e) = r
        && c.wrong.is_none()
    {
        c.wrong = Some(e);
    }
    *COMING.lock() = Some(c);
    ok
}

/// It doesn't go on. What is here whole stays for another time, unless it isn't wanted
/// any more (`throw`).
pub fn stop(throw: bool) {
    let Some(c) = COMING.lock().take() else { return };
    let What::Many(mut f) = c.what else { return };
    if let Some((s, _)) = f.open.take() {
        let _ = f.vol.stream_abort(s);
    }
    if throw && let Some(k) = known(&c.app.id) {
        let _one = CHANGE.lock();
        tidy(&f.vol, k, true);
    }
}

/// All of it came: check it and make it the version that is started from now on.
pub fn finish() -> Result<(), String> {
    let Coming { app: a, what, wrong } = COMING.lock().take().ok_or("Nothing was downloaded.")?;
    let _one = CHANGE.lock();
    let k = known(&a.id).filter(|_| obstacle(&a).is_none()).ok_or("This app doesn't fit this system.")?;
    if let Some(why) = wrong {
        crate::println!("[store] {} {} isn't installed: {why}", a.name, a.version);
        return Err(why);
    }
    let v = volume()?;
    match what {
        What::One(data) => finish_one(&v, k, &a, &data)?,
        What::Many(mut f) => {
            if let Some((s, _)) = f.open.take() {
                let _ = f.vol.stream_abort(s);
            }
            if !f.left.is_empty() || !missing(&v, k, &a)?.is_empty() {
                return Err(String::from("Not all of it came. Try again: what is here already doesn't come twice."));
            }
            if let Err(e) = look_at_parts(&v, k, &a) {
                crate::println!("[store] {} {} isn't installed: {e}", a.name, a.version);
                tidy(&v, k, true);
                return Err(e);
            }
        }
    }
    // The one that was started until now is the one to go back to.
    let before = chosen(k);
    let (trust, mut have) = with(|s| (s.trust, s.have.clone()))?;
    have.retain(|h| h.id != k.id);
    let (d, t) = crate::fat::now_fat();
    have.push(Have { id: a.id.clone(), now: Copy::of(&a), before, when: format!("{:04}-{:02}-{:02} {:02}:{:02}", 1980 + (d >> 9), d >> 5 & 15, d & 31, t >> 11, t >> 5 & 63) });
    keep(State { trust, have })?;
    crate::println!("[store] {} {} installed", a.name, a.version);
    if !settle(&v, k)? {
        crate::println!("[store] {} is open: its files come together when it is opened again", a.name);
    }
    tidy(&v, k, false);
    Ok(())
}

/// The program that came, checked and written to the drive.
fn finish_one(v: &Volume, k: &Known, a: &App, data: &[u8]) -> Result<(), String> {
    if data.len() as u64 != a.file.size || crate::crypto::sha256(data) != a.file.sha256 {
        crate::println!("[store] {} {}: {} bytes came that aren't what was signed", a.name, a.version, data.len());
        return Err(String::from(NOT_SIGNED));
    }
    let to = path(k, &a.version);
    look_at(&to, a, data)?;
    crate::println!("[store] checked: writing \\{to}");
    match v.lookup(FOLDER)? {
        (_, Some(e)) if e.is_dir => {}
        (_, Some(_)) => return Err(format!("\\{FOLDER} is a file.")),
        (at, None) => {
            v.create_dir_in(at, "APPS")?;
        }
    }
    v.write_path(&to, data)
}

/// Does the program at `to` fit this system, and is nothing bad known of it?
fn look_at(to: &str, a: &App, data: &[u8]) -> Result<(), String> {
    // (The list says the same, but what counts is what the file was built with.)
    if lzapp::check(data).is_err() {
        return Err(format!("{} {} doesn't fit this Zarus OS.", a.name, a.version));
    }
    crate::malscan::guard(to, data).map_err(|_| String::from(FOUND))
}

const FOUND: &str = "The malware scanner found something in the downloaded file.";

/// The same for a large app: its program, and the others of its programs that came. (Those
/// too large for an app of one file are too large for the scanner as well.)
fn look_at_parts(v: &Volume, k: &Known, a: &App) -> Result<(), String> {
    for (n, p) in a.parts.iter().enumerate() {
        let to = inside(k, &a.version, &p.name);
        let code = p.name.rsplit_once('.').is_some_and(|(_, e)| ["exe", "dll"].iter().any(|c| c.eq_ignore_ascii_case(e)));
        if !code || p.size > zlist::APP_MAX {
            continue;
        }
        // (One that didn't change is still in the folder of the version before, and this one
        // may not even have the folder it belongs to.)
        if !is_there(v, &to, p.size)? {
            continue;
        }
        let Some(d) = v.read_path(&to)? else { continue };
        if n == 0 {
            look_at(&to, a, &d)?;
        } else {
            crate::malscan::guard(&to, &d).map_err(|_| String::from(FOUND))?;
        }
    }
    Ok(())
}

/// Take away an app that doesn't come with the system. What the person saved in it stays.
pub fn remove(id: &str) -> Result<(), String> {
    let _one = CHANGE.lock();
    let k = known(id).ok_or("This app isn't from zStore.")?;
    if sysfiles::there(k.file) {
        return Err(format!("{} comes with Zarus OS.", k.name));
    }
    if busy(k) {
        return Err(if k.file == sysfiles::WINE { String::from("Close the Windows programs that are open first.") } else { format!("Close {} first, then remove it.", k.name) });
    }
    if k.file == sysfiles::WINE && there(sysfiles::BROWSER) {
        return Err(format!("{} needs it. Remove {} first.", crate::desktop::BROWSER_NAME, crate::desktop::BROWSER_NAME));
    }
    let (trust, mut have) = with(|s| (s.trust, s.have.clone()))?;
    have.retain(|h| h.id != id);
    keep(State { trust, have })?;
    STARTED.lock().retain(|s| s.file != k.file);
    tidy(&volume()?, k, true);
    crate::println!("[store] {} was removed", k.name);
    Ok(())
}

/// Go back to the version before the last one: the one from zStore, or the built-in.
pub fn back(id: &str) -> Result<(), String> {
    let _one = CHANGE.lock();
    let k = known(id).ok_or("This app isn't from zStore.")?;
    let (trust, mut have) = with(|s| (s.trust, s.have.clone()))?;
    let at = have.iter().position(|h| h.id == id).ok_or("There is no version to go back to.")?;
    let to = target(k, &have[at]).ok_or("There is no version to go back to.")?;
    match to {
        Some(c) => {
            let p = path(k, &c.version);
            let v = volume()?;
            if !v.read_path(&p)?.is_some_and(|d| crate::crypto::sha256(&d) == c.sha256) {
                return Err(format!("{} {} isn't on the drive any more.", k.name, c.version));
            }
            (have[at].now, have[at].before) = (c, None);
        }
        None => {
            have.remove(at);
        }
    }
    keep(State { trust, have })?;
    crate::println!("[store] back to {} {}", k.name, version(k));
    tidy(&volume()?, k, false);
    Ok(())
}

/// Where "back" from `h` leads: Some(None) is the built-in one.
fn target(k: &Known, h: &Have) -> Option<Option<Copy>> {
    if chosen(k).as_ref() != Some(&h.now) {
        return None; // (the built-in one is started already)
    }
    let built_in = sysfiles::there(k.file);
    match &h.before {
        Some(b) if b.parts.is_empty() && h.now.parts.is_empty() && fits(b.interface) && (!built_in || newer(&b.version, k.version)) => Some(Some(b.clone())),
        _ => built_in.then_some(None),
    }
}

/// Take away the files of `k` that nothing leads to any more, also what a power cut left.
/// The files of the listed version that came before a break stay, unless `all`.
fn tidy(v: &Volume, k: &Known, all: bool) {
    let coming = if all { None } else { listed(k.id).filter(|a| !a.parts.is_empty() && newer(&a.version, &version(k))) };
    let Ok(used) = with(|s| {
        let h = s.have.iter().find(|h| h.id == k.id);
        let have = h.into_iter().flat_map(|h| [Some(&h.now), h.before.as_ref()]).flatten();
        let mut used: Vec<String> = have.map(|c| format!("{}-{}{}", k.id, c.version, if c.parts.is_empty() { ".exe" } else { "" })).collect();
        used.extend(coming.map(|a| format!("{}-{}", k.id, a.version)));
        used
    }) else {
        return;
    };
    let Ok((_, Some(dir))) = v.lookup(FOLDER) else { return };
    let start = format!("{}-", k.id);
    let entries = v.list_dir(dir.first).unwrap_or_default();
    let is_used = |name: &str| used.iter().any(|u| u.eq_ignore_ascii_case(name));
    let old: Vec<_> = entries.iter().filter(|e| e.name.starts_with(&start) && (e.is_dir || e.name.ends_with(".exe")) && !is_used(&e.name)).collect();
    if old.iter().any(|e| e.is_dir) && busy(k) {
        return; // (the next time)
    }
    for e in old {
        // A file may have two names, when the power went as it was moved: then only the old
        // name goes, not what is in it.
        let mut r = Ok(());
        if e.is_dir {
            let mut kept = Vec::new();
            r = entries.iter().filter(|e| e.is_dir && is_used(&e.name)).try_for_each(|e| walk(v, e.first, 0, &mut |_, f| {
                kept.push(f.first);
                Ok(())
            }));
            r = r.and_then(|_| walk(v, e.first, 0, &mut |v, f| if kept.contains(&f.first) { v.forget_name(f) } else { Ok(()) }));
        }
        if let Err(why) = r.and_then(|_| v.delete_tree(e)) {
            crate::println!("[store] {} stays on the drive: {why}", e.name);
        }
    }
}

/// Every file with something in it below folder `dir`.
fn walk(v: &Volume, dir: u32, depth: usize, f: &mut dyn FnMut(&Volume, &crate::fat::DirEntry) -> Result<(), String>) -> Result<(), String> {
    for e in v.list_dir(dir)? {
        if e.is_dir && depth < 8 {
            walk(v, e.first, depth + 1, f)?;
        } else if !e.is_dir && e.first >= 2 {
            f(v, &e)?;
        }
    }
    Ok(())
}

// ---- for zStore ----

/// Everything zStore shows, in lines like the list's own: the apps on it, with what is here.
pub fn report() -> String {
    load_list();
    let mut t = format!("open {}\n", setup().keys.is_some() as u8);
    let g = APPS.lock();
    let Some(list) = g.as_ref() else { return t };
    t += &format!("number {}\ndate {}\n", list.number, list.date);
    for a in &list.apps {
        t += &format!("app {}\nname {}\nby {}\nline {}\nversion {}\nsize {}\nlicence {}\ncode {}\nuses {}\ninternet {}\nsystem {}\n", a.id, a.name, a.by, a.line, a.version, a.file.size, a.licence, a.code, a.uses, a.internet, a.system);
        for (word, all) in [("about", &a.about), ("news", &a.news)] {
            for l in all {
                t += &format!("{word} {l}\n");
            }
        }
        for s in &a.shots {
            t += &format!("shot {} {} {}\n", s.url, s.size, hex(&s.sha256));
        }
        if let Some(why) = obstacle(a) {
            t += &format!("obstacle {why}\n");
        }
        if a.size() != a.file.size {
            t += &format!("room {}\n", a.size());
        }
        let Some(k) = known(&a.id) else { continue };
        if k.file == sysfiles::WINE {
            t += "addon 1\n";
        }
        if let Some(n) = needs(k) {
            t += &format!("needs {}\n", n.id);
        }
        let here = version(k);
        if here.is_empty() {
            continue;
        }
        t += &format!("here {here}\n");
        if wanted(k, &a.version) {
            t += "newer 1\n";
        }
        if !sysfiles::there(k.file) {
            t += "remove 1\n";
        }
        if crate::desktop::storeapp::runs(k.file) && let Some(s) = STARTED.lock().iter().find(|s| s.file == k.file) {
            t += &format!("runs {}\n", s.version);
        }
        let have = with(|s| s.have.iter().find(|h| h.id == k.id).cloned()).ok().flatten();
        if let Some(h) = have.filter(|h| h.now.version == here) {
            t += &format!("when {}\n", h.when);
            if let Some(to) = target(k, &h) {
                t += &format!("back {}\n", to.map_or_else(|| k.version.to_string(), |c| c.version));
            }
        }
    }
    t
}

/// The shell's `store`: what there is; `store list FILE` and `store get APP FILE` with files
/// from the drive in place of zStore's downloads (checked the same way; of a large app all its
/// files, not packed); `store back APP`; `store remove APP`; `store page APP` opens zStore there.
pub fn command(rest: &str) {
    let p: Vec<&str> = rest.split_whitespace().collect();
    let r = match p[..] {
        [] => {
            for l in report().lines().filter(|l| !l.starts_with("about ") && !l.starts_with("shot ")) {
                crate::println!("  {l}");
            }
            for k in &KNOWN {
                let built = if sysfiles::there(k.file) { k.version } else { "no" };
                match version(k).as_str() {
                    "" => crate::println!("  {}: isn't here", k.name),
                    v => crate::println!("  {}: {v} is started (built in: {built})", k.name),
                }
            }
            return;
        }
        ["list", file] => read_text(file).and_then(|d| offer(&d)),
        ["get", id, file] => begin(id).and_then(|want| {
            let d = read_text(file)?;
            // (Those that are wanted, out of all.)
            let all = listed(id).map(|a| a.parts).unwrap_or_default();
            let mut at = 0;
            let mut some = Vec::new();
            for p in &all {
                let end = d.len().min(at + p.size as usize);
                if want.lines().skip(1).any(|l| l.split(' ').next() == Some(&p.at.to_string())) {
                    some.push(&d[at.min(end)..end]);
                }
                at = end;
            }
            if all.is_empty() {
                some.push(&d);
            }
            some.iter().flat_map(|s| s.chunks(1 << 20)).all(piece);
            finish()
        }),
        ["back", id] => back(id),
        ["remove", id] => remove(id),
        ["page", id] => {
            crate::desktop::storeapp::open_page(id);
            Ok(())
        }
        _ => Err(String::from("store | store list FILE | store get APP FILE | store back APP | store remove APP | store page APP")),
    };
    match r {
        Ok(()) => crate::println!("store: done"),
        Err(e) => crate::println!("store: {e}"),
    }
}
