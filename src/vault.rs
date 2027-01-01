//! Daybreak's saved passwords. The kernel keeps them, not the browser: the master key and
//! the open list are here only, and a password leaves for the browser one at a time, when
//! the person showed that it is them. (vaultfile.rs: what is on the drive.)
//!
//! The master password opens them, once after each start of the Surface. After that Face ID
//! or the PIN of the signed-in person is enough, and counts for `SURE_MS`, or until the
//! screen locks, the Surface sleeps or the browser closes. Five wrong PINs, another person
//! signing in or "Lock when Daybreak closes" need the master password again.
//!
//! LzVault(op, buffer, length, size): text goes in as the buffer's first `length` bytes;
//! answers are written to it, up to `size`. For the browser alone.
//!    0 how things are (`state`)
//!    1 a first master password, 2 open with it: done when `WORKING` is off
//!    3 look for the person's face, 4 stop looking
//!    5 the PIN: 1 right, 0 wrong
//!    6 all of them, 7 those for a site: "ID SITE\tNAME\tWHEN" lines
//!    8 the password of ID, 9 the same to the clipboard, for a minute
//!   10 save "SITE\tNAME\tWHEN\tPASSWORD": 1, or 0
//!   11 remove ID
//!   12 lock; 13 lock (1) when the browser closes, or don't
//!   14 "OLD\nNEW": another master password
//!   16 "SITE\tNAME\tPASSWORD": 0 none is saved for that name, 1 this one, 2 another
//!   15 away with all of them and the master password

use crate::fat::Volume;
use crate::gallerylock::{self as lock, Key, Secret};
use crate::user::win32::{Func, arg};
use crate::user::{Frame, current_pid, read_user, write_user};
use crate::vaultfile::Book;
use crate::{accounts, clipboard, face, sched, time};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use spin::Mutex;

const FOLDER: &str = "Zarus Passwords";
/// How long a look or a PIN counts.
const SURE_MS: u64 = 5 * 60_000;
const COPIED_MS: u64 = 60_000;
const PIN_TRIES: u8 = 5;
/// The shortest master password.
const SHORTEST: usize = 8;

// `state`'s bits.
const EXISTS: u64 = 1;
const OPEN: u64 = 2;
/// The person showed that it is them.
const SURE: u64 = 4;
const HAS_PIN: u64 = 8;
const HAS_FACE: u64 = 16;
const WORKING: u64 = 32;
/// Passwords can be saved here (not for a guest, nor without good random numbers).
const CAN: u64 = 64;
const LOOKING: u64 = 128;
/// From bit 8: what the last thing led to.
#[derive(Clone, Copy, PartialEq)]
#[repr(u8)]
enum Said {
    Nothing,
    Good,
    WrongPassword,
    WrongPin,
    /// The camera saw a face, but not theirs.
    NotYou,
    /// It saw none, or isn't allowed.
    NoFace,
    TooManyPins,
    Failed,
    TooShort,
}

/// The open passwords, and whose.
static BOOK: Mutex<Option<(usize, Book)>> = Mutex::new(None);
static SURE_AT: AtomicU64 = AtomicU64::new(0);
static WORKS: AtomicBool = AtomicBool::new(false);
static LOOKS: AtomicBool = AtomicBool::new(false);
static SAID: AtomicU8 = AtomicU8::new(0);
static PINS: AtomicU8 = AtomicU8::new(0);
static WITH_BROWSER: AtomicBool = AtomicBool::new(false);
/// Whose file was looked for last, and was it there?
static THERE: Mutex<Option<(usize, bool)>> = Mutex::new(None);

fn say(s: Said) {
    SAID.store(s as u8, Ordering::SeqCst);
}

fn random<const N: usize>() -> [u8; N] {
    // (Mixed from two draws.)
    let mut seed = [0; 64];
    seed[..32].copy_from_slice(&crate::crypto::random32());
    seed[32..].copy_from_slice(&crate::crypto::random32());
    let mut out = [0; N];
    out.copy_from_slice(&crate::crypto::sha256(&seed)[..N]);
    lock::erase(&mut seed);
    out
}

// ---- The drive -------------------------------------------------------------------------

/// Person `who`'s two files: written one after the other, so one is whole at any moment.
fn names(who: usize) -> [String; 2] {
    ["BIN", "BAK"].map(|e| format!("PERSON{who}.{e}"))
}

fn folder(v: &Volume, make: bool) -> Result<Option<u32>, String> {
    match v.find_name(v.folder(0), FOLDER)? {
        Some(e) if e.is_dir => Ok(Some(v.folder(e.first))),
        Some(_) => Err(format!("A file is called {FOLDER}.")),
        None if !make => Ok(None),
        None => {
            let e = v.create_dir_in(v.folder(0), FOLDER)?;
            v.set_attr(&e, 0x10 | 0x02 | 0x04)?; // folder, hidden, system
            Ok(Some(v.folder(e.first)))
        }
    }
}

fn read(who: usize) -> Result<Vec<Vec<u8>>, String> {
    let v = crate::fat::stick_volume()?;
    let mut out = Vec::new();
    if let Some(dir) = folder(&v, false)? {
        for n in names(who) {
            if let Some(e) = v.find_name(dir, &n)?.filter(|e| !e.is_dir && e.size > 0 && e.size < 16 << 20) {
                out.push(v.read_file(&e.entry())?);
            }
        }
    }
    Ok(out)
}

fn there(who: usize) -> bool {
    if let Some((w, t)) = *THERE.lock() {
        if w == who {
            return t;
        }
    }
    let Ok(t) = read(who).map(|f| !f.is_empty()) else { return false };
    *THERE.lock() = Some((who, t));
    t
}

/// What stood in the old files is overwritten: it had passwords that are removed now, or an
/// old master password would open it.
fn write(who: usize, file: &[u8]) -> Result<(), String> {
    let v = crate::fat::stick_volume()?;
    let dir = folder(&v, true)?.ok_or("There is no folder for the passwords.")?;
    for name in names(who).iter().rev() {
        if let Some(old) = v.find_name(dir, name)? {
            v.wipe(&old.entry())?;
            v.delete_entry(&old)?;
        }
        let e = v.create_file_in(dir, name)?;
        v.replace(&e.entry(), file, |_| {})?;
        let back = v.find_name(dir, name)?.map(|e| v.read_file(&e.entry())).transpose()?;
        if back.as_deref() != Some(file) {
            return Err(String::from("The passwords couldn't be saved."));
        }
    }
    *THERE.lock() = Some((who, true));
    Ok(())
}

fn remove_files(v: &Volume, dir: u32, who: usize) -> Result<(), String> {
    for n in names(who) {
        if let Some(e) = v.find_name(dir, &n)? {
            v.wipe(&e.entry())?;
            v.delete_entry(&e)?;
        }
    }
    Ok(())
}

/// Person `i` of `n + 1` was removed: their passwords go, the ones after move up.
pub fn remove_slot(i: usize, n: usize) {
    close();
    *THERE.lock() = None;
    let r = (|| -> Result<(), String> {
        let v = crate::fat::stick_volume()?;
        let Some(dir) = folder(&v, false)? else { return Ok(()) };
        remove_files(&v, dir, i)?;
        for k in i..n {
            for (from, to) in names(k + 1).iter().zip(names(k)) {
                let Some(e) = v.find_name(dir, from)? else { continue };
                let b = v.read_file(&e.entry())?;
                let new = v.create_file_in(dir, &to)?;
                v.replace(&new.entry(), &b, |_| {})?;
                v.delete_entry(&e)?;
            }
        }
        Ok(())
    })();
    if let Err(e) = r {
        crate::println!("[vault] {e}");
    }
}

// ---- Open, sure, closed -------------------------------------------------------------------

/// The master password is needed again.
fn close() {
    unsure();
    PINS.store(0, Ordering::SeqCst);
    *BOOK.lock() = None;
}

/// Face ID or the PIN is needed again: the screen locks, or the Surface sleeps.
pub fn unsure() {
    SURE_AT.store(0, Ordering::SeqCst);
}

/// The browser is gone.
pub fn browser_ended() {
    unsure();
    if LOOKS.load(Ordering::SeqCst) {
        face::stop();
    }
    if WITH_BROWSER.load(Ordering::SeqCst) {
        close();
    }
}

fn is_sure() -> bool {
    let at = SURE_AT.load(Ordering::SeqCst);
    at != 0 && time::uptime_ms() < at + SURE_MS
}

fn sure() {
    PINS.store(0, Ordering::SeqCst);
    SURE_AT.store(time::uptime_ms().max(1), Ordering::SeqCst);
    say(Said::Good);
}

fn with<R>(f: impl FnOnce(&mut Book) -> R) -> Option<R> {
    let who = accounts::current();
    let mut b = BOOK.lock();
    if b.as_ref().is_some_and(|b| b.0 != who) {
        // Someone else signed in.
        *b = None;
        unsure();
    }
    b.as_mut().map(|b| f(&mut b.1))
}

fn state() -> u64 {
    let who = accounts::current();
    let me = accounts::current_account();
    let open = with(|_| ()).is_some();
    let mut s = (SAID.load(Ordering::SeqCst) as u64) << 8;
    for (on, bit) in [
        (open || there(who), EXISTS),
        (open, OPEN),
        (open && is_sure(), SURE),
        (me.pin.is_some(), HAS_PIN),
        (face::enrolled().is_some(), HAS_FACE),
        (WORKS.load(Ordering::SeqCst), WORKING),
        (!me.guest && crate::crypto::has_random(), CAN),
        (LOOKS.load(Ordering::SeqCst), LOOKING),
    ] {
        s |= if on { bit } else { 0 };
    }
    s
}

/// A master password is being checked or made safe (for the UI tests).
pub fn works() -> bool {
    WORKS.load(Ordering::SeqCst)
}

/// Something slow, on a thread of its own.
fn work(job: impl FnOnce() -> Result<Said, String> + Send + 'static) -> u64 {
    if WORKS.swap(true, Ordering::SeqCst) {
        return 0;
    }
    say(Said::Nothing);
    let _ = sched::spawn_sized(512 * 1024, move || {
        match job() {
            Ok(Said::Good) => sure(),
            Ok(s) => say(s),
            Err(e) => {
                crate::println!("[vault] {e}");
                say(Said::Failed);
            }
        }
        WORKS.store(false, Ordering::SeqCst);
    });
    1
}

fn first(password: Secret) -> Result<Said, String> {
    let who = accounts::current();
    if password.0.chars().count() < SHORTEST {
        return Ok(Said::TooShort);
    }
    if !read(who)?.is_empty() {
        return Err(String::from("There are saved passwords already."));
    }
    let key = Key::new(random());
    let file = lock::key_file(&key, password.0.as_bytes(), lock::COST, random(), random())?;
    let mut b = Book::new(key, file);
    write(who, &b.seal(random())?)?;
    *BOOK.lock() = Some((who, b));
    Ok(Said::Good)
}

fn open(password: Secret) -> Result<Said, String> {
    let who = accounts::current();
    // (Open already: this is instead of Face ID or a PIN.)
    if let Some((_, file)) = with(|b| b.keys()) {
        let right = lock::open_key_file(&file, password.0.as_bytes())?.is_some();
        return Ok(if right { Said::Good } else { Said::WrongPassword });
    }
    let mut best: Option<Book> = None;
    let mut bad = None;
    let files = read(who)?;
    for (k, f) in files.iter().enumerate() {
        if k > 0 && *f == files[0] {
            continue;
        }
        match Book::open(f, password.0.as_bytes()) {
            Ok(Some(b)) if best.as_ref().is_none_or(|o| b.turn() > o.turn()) => best = Some(b),
            Ok(_) => {}
            Err(e) => bad = Some(e),
        }
    }
    match (best, bad) {
        (Some(b), _) => {
            *BOOK.lock() = Some((who, b));
            Ok(Said::Good)
        }
        (None, Some(e)) if files.len() < 2 => Err(e),
        (None, _) => Ok(Said::WrongPassword),
    }
}

fn change(both: Secret) -> Result<Said, String> {
    let (old, new) = both.0.split_once('\n').ok_or("Two passwords are needed.")?;
    if new.chars().count() < SHORTEST {
        return Ok(Said::TooShort);
    }
    let who = accounts::current();
    let (key, file) = with(|b| b.keys()).ok_or("The passwords are locked.")?;
    if lock::open_key_file(&file, old.as_bytes())?.is_none() {
        return Ok(Said::WrongPassword);
    }
    let new = lock::key_file(&key, new.as_bytes(), lock::COST, random(), random())?;
    let file = with(|b| {
        b.change(new);
        b.seal(random())
    })
    .ok_or("The passwords are locked.")??;
    write(who, &file)?;
    Ok(Said::Good)
}

/// Change the list, and write it down.
fn edit(f: impl FnOnce(&mut Book) -> Result<(), String>) -> u64 {
    let who = accounts::current();
    let r = with(|b| f(b).and_then(|_| b.seal(random()))).unwrap_or_else(|| Err(String::from("The passwords are locked."))).and_then(|file| write(who, &file));
    if let Err(e) = &r {
        crate::println!("[vault] {e}");
    }
    r.is_ok() as u64
}

fn look() -> u64 {
    if LOOKS.swap(true, Ordering::SeqCst) {
        return 0;
    }
    say(Said::Nothing);
    let _ = sched::spawn(|| {
        let r = face::confirm();
        // (Not if they went on with the PIN, or closed the browser.)
        match r {
            Some(true) if with(|_| ()).is_some() => sure(),
            Some(true) => {}
            Some(false) => say(Said::NotYou),
            None => say(Said::NoFace),
        }
        LOOKS.store(false, Ordering::SeqCst);
    });
    1
}

fn pin(p: &str) -> u64 {
    if crate::desktop::is_my_pin(p) {
        sure();
        return 1;
    }
    if PINS.fetch_add(1, Ordering::SeqCst) + 1 >= PIN_TRIES {
        close();
        say(Said::TooManyPins);
    } else {
        say(Said::WrongPin);
    }
    0
}

/// Empties the clipboard after a while, if this is still what it holds.
fn lend(password: &str) {
    clipboard::set_text(password);
    let mine = clipboard::changes();
    let _ = sched::spawn(move || {
        sched::sleep_ms(COPIED_MS);
        if clipboard::changes() == mine {
            clipboard::clear();
        }
    });
}

fn call(f: &mut Frame) -> u64 {
    let (op, buf, len, size) = (arg(f, 0), arg(f, 1), arg(f, 2), arg(f, 3));
    if !crate::desktop::is_browser(current_pid()) {
        return 0;
    }
    if op == 0 {
        return state();
    }
    // (While something slow goes on, the list may be changing.)
    if WORKS.load(Ordering::SeqCst) || accounts::current_account().guest {
        return 0;
    }
    let Some(b) = (len <= 8192).then(|| read_user(buf, len)).flatten() else { return 0 };
    let text = Secret(match String::from_utf8(b) {
        Ok(t) => t,
        Err(_) => return 0,
    });
    let id = || text.0.parse::<u32>().unwrap_or(0);
    let answer = |t: &str| if t.len() as u64 <= size && write_user(buf, t.as_bytes()) { t.len() as u64 } else { 0 };
    let list = |site: Option<&str>| {
        let line = |l: &crate::vaultfile::Login| format!("{} {}\t{}\t{}\n", l.id, l.site, l.user, l.when);
        with(|b| match site {
            Some(s) => b.at(s).into_iter().map(line).collect::<String>(),
            None => b.list.iter().map(line).collect(),
        })
    };
    let password = |id: u32| with(|b| b.list.iter().find(|l| l.id == id).map(|l| Secret(l.password.0.clone()))).flatten().filter(|_| is_sure());
    match op {
        1 if crate::crypto::has_random() => work(move || first(text)),
        2 => work(move || open(text)),
        3 if with(|_| ()).is_some() => look(),
        4 => {
            if LOOKS.load(Ordering::SeqCst) {
                face::stop();
            }
            1
        }
        5 if with(|_| ()).is_some() => pin(&text.0),
        6 if is_sure() => list(None).map_or(0, |t| answer(&t)),
        7 => list(Some(&text.0)).map_or(0, |t| answer(&t)),
        8 => password(id()).map_or(0, |p| answer(&p.0)),
        9 => password(id()).map_or(0, |p| {
            lend(&p.0);
            1
        }),
        10 => {
            let w: Vec<&str> = text.0.splitn(4, '\t').collect();
            let [site, user, when, password] = w[..] else { return 0 };
            edit(|b| b.put(site, user, password, when.parse().unwrap_or(0)))
        }
        11 if is_sure() => {
            let id = id();
            edit(|b| {
                b.list.retain(|l| l.id != id);
                Ok(())
            })
        }
        12 => {
            close();
            1
        }
        13 => {
            WITH_BROWSER.store(text.0 == "1", Ordering::SeqCst);
            1
        }
        14 if is_sure() => work(move || change(text)),
        16 => {
            let w: Vec<&str> = text.0.splitn(3, '\t').collect();
            let [site, user, password] = w[..] else { return 0 };
            with(|b| b.at(site).iter().find(|l| l.user == user).map_or(0, |l| if l.password.0 == password { 1 } else { 2 })).unwrap_or(0)
        }
        15 => {
            close();
            let who = accounts::current();
            *THERE.lock() = None;
            let r = crate::fat::stick_volume().and_then(|v| match folder(&v, false)? {
                Some(dir) => remove_files(&v, dir, who),
                None => Ok(()),
            });
            r.is_ok() as u64
        }
        _ => 0,
    }
}

/// (Apart: at the end of gui::FUNCS.)
pub const VAULT: (&str, Func) = ("LzVault", call);
