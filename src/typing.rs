//! What suggesting and correcting words needs (apps/words does the work, in wordbar.rs and in
//! the programs with words over their on-screen keys): the word list, the person's choices,
//! and the words learned from them.
//!
//! Learned words stay on this Surface, a file for each person (\ZARUS\TYPED0.TXT is the
//! first account's), a guest has none. Nothing typed on web pages or in Windows programs is learned.
//!
//!   LzWords(0) -> address of WORDS.BIN in the program (0: it isn't there)
//!   LzWords(1) -> the choices (words::SUGGEST...), and above bit 8 a number that changes
//!                 with what is learned or who is signed in
//!   LzWords(2, to, room) -> the learned words as text; its length
//!   LzWords(3, at, len): learn "how\tbefore\tword" (how: 1 at once, 0 when typed again)
//!   LzWords(4, at, len): what is typed in window ID of the program has its caret here, for
//!                 wordbar.rs: "ID X Y H OVER PROSE LEARN\tBEFORE\tAFTER"; "ID": nowhere

use crate::prefs;
use crate::user::{self, Frame, applink, win32::arg};
use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use spin::Mutex;
use words::learned::{LONGEST, Learned};

pub static SUGGEST: AtomicU8 = AtomicU8::new(1);
pub static CORRECT: AtomicU8 = AtomicU8::new(1);
pub static LEARN: AtomicU8 = AtomicU8::new(1);

/// The words of the person signed in (their place in the list of accounts), once read.
static LEARNED: Mutex<Option<(usize, Learned)>> = Mutex::new(None);
static VERSION: AtomicU32 = AtomicU32::new(1);
/// When to write them (uptime ms; 0: nothing new).
static SAVE_AT: AtomicU64 = AtomicU64::new(0);
const SAVE_AFTER_MS: u64 = 4000;

fn file(who: usize) -> String {
    format!("{}\\TYPED{who}.TXT", crate::sysfiles::DIR)
}

fn read(who: usize) -> Learned {
    let t = crate::fat::boot_volume().and_then(|(v, _)| v.read_path(&file(who))).ok().flatten();
    t.map_or_else(Learned::default, |t| Learned::from_text(&String::from_utf8_lossy(&t)))
}

fn write(who: usize, l: &Learned) {
    if let Err(e) = crate::fat::boot_volume().and_then(|(v, _)| v.write_path(&file(who), l.text().as_bytes())) {
        crate::println!("typing: learned words not saved: {e}");
    }
}

fn guest() -> bool {
    crate::accounts::current_account().guest
}

/// Do something with the learned words of the person signed in. (Uses the drive the first
/// time: never on a driver's thread.)
fn with<T>(f: impl FnOnce(&mut Learned) -> T) -> T {
    let who = crate::accounts::current();
    if LEARNED.lock().as_ref().is_none_or(|l| l.0 != who) {
        save_now();
        let l = if guest() { Learned::default() } else { read(who) };
        *LEARNED.lock() = Some((who, l));
        VERSION.fetch_add(1, Relaxed);
    }
    let mut g = LEARNED.lock();
    f(&mut g.get_or_insert_with(|| (who, Learned::default())).1)
}

/// How many words were learned.
pub fn learned() -> usize {
    with(|l| l.count())
}

/// Forget them all.
pub fn forget() {
    with(|l| *l = Learned::default());
    VERSION.fetch_add(1, Relaxed);
    SAVE_AT.store(1, Relaxed);
    save_now();
}

/// Account `i` goes, those after it move up (`n` are left).
pub fn remove_slot(i: usize, n: usize) {
    save_now();
    *LEARNED.lock() = None;
    for k in i..=n {
        write(k, &if k < n { read(k + 1) } else { Learned::default() });
    }
    VERSION.fetch_add(1, Relaxed);
}

fn save_now() {
    if SAVE_AT.swap(0, Relaxed) == 0 {
        return;
    }
    let now = LEARNED.lock().clone();
    if let Some((who, l)) = now {
        write(who, &l);
    }
}

fn save_soon() {
    if SAVE_AT.swap(crate::time::uptime_ms() + SAVE_AFTER_MS, Relaxed) == 0 {
        crate::sched::spawn(|| {
            // (Later words put it off, so the drive isn't written for each.)
            loop {
                let at = SAVE_AT.load(Relaxed);
                let now = crate::time::uptime_ms();
                if now >= at {
                    break;
                }
                crate::sched::sleep_ms(at - now);
            }
            save_now();
        });
    }
}

/// What the person wants (words::SUGGEST...), and the number that changes with the words
/// learned. None: nothing. (Uses the drive the first time.)
pub fn wants() -> Option<(u8, u32)> {
    with(|_| ());
    let on = |a: &AtomicU8, bit: u8| if a.load(Relaxed) != 0 { bit } else { 0 };
    let w = on(&SUGGEST, words::SUGGEST) | on(&CORRECT, words::CORRECT) | on(&LEARN, words::LEARN);
    (w != 0).then(|| (w, VERSION.load(Relaxed)))
}

pub fn words() -> Learned {
    with(|l| l.clone())
}

pub fn keep(lessons: &[words::Lesson]) {
    lessons.iter().for_each(|l| learn(&format!("{}\t{}\t{}", l.sure as u8, l.before.as_deref().unwrap_or(""), l.word)));
}

/// The same from a driver's thread.
pub fn keep_soon(lessons: alloc::vec::Vec<words::Lesson>) {
    if !lessons.is_empty() {
        crate::sched::spawn(move || keep(&lessons));
    }
}

fn learn(line: &str) {
    let mut p = line.split('\t');
    let (Some(how), Some(before), Some(word)) = (p.next(), p.next(), p.next()) else { return };
    let good = |w: &str| w.len() <= LONGEST && w.bytes().all(|b| b.is_ascii_alphabetic() || b == b'\'');
    if word.is_empty() || !good(word) || !good(before) || LEARN.load(Relaxed) == 0 || guest() {
        return;
    }
    let l = words::Lesson { before: (!before.is_empty()).then(|| before.into()), word: word.into(), sure: how == "1" };
    with(|k| k.learn(&l));
    // (The program that taught it knows it already; the others hear of it.)
    VERSION.fetch_add(1, Relaxed);
    save_soon();
}

/// The programs with keys of their own that may ask.
fn ours() -> bool {
    crate::desktop::editapp::WIN.link.ours() || crate::desktop::is_browser(user::current_pid())
}

/// LzWords(4). A program speaks for its own windows.
fn caret(line: &str) {
    use crate::desktop::wordbar::{Spot, Whose, gone, say};
    let (id, rest) = line.split_once(' ').unwrap_or((line, ""));
    let Ok(id) = id.parse() else { return };
    if user::gui::windows().iter().any(|w| w.id == id && w.pid == user::current_pid()) {
        match Spot::read(Whose::Window(id), rest) {
            // (What is typed there stays there.)
            Some(s) => say(Some(Spot { learn: false, ..s })),
            None => gone(Whose::Window(id)),
        }
    }
}

pub fn call(f: &mut Frame) -> u64 {
    let (op, a, b) = (arg(f, 0), arg(f, 1), arg(f, 2));
    if op == 4 {
        caret(&applink::user_text(a, b.min(2000)));
        return 1;
    }
    if !ours() {
        return 0;
    }
    match op {
        0 => crate::sysfiles::get(crate::sysfiles::WORDS).map_or(0, user::gui::lend_words),
        1 => {
            wants().map_or((VERSION.load(Relaxed) as u64) << 8, |(w, v)| w as u64 | (v as u64) << 8)
        }
        2 => {
            let t = with(|l| l.text());
            applink::answer(a, b, &t);
            t.len() as u64
        }
        3 => {
            learn(&applink::user_text(a, b.min(200)));
            1
        }
        _ => 0,
    }
}

/// Settings' switches: 0 suggest, 1 correct, 2 learn.
pub fn turn(k: u16) {
    let a = [&SUGGEST, &CORRECT, &LEARN][k.min(2) as usize];
    prefs::set(a, 1 - a.load(Relaxed).min(1));
}
