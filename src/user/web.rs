//! Between Zarus OS's browser (\ZARUS\BROWSER.EXE: the window, tabs and address bar)
//! and the engine that draws web pages (\ZARUS\ENGINE\ENGINE.EXE, or beside a browser from
//! zStore: store.rs; Chromium, on Wine):
//! two programs, so that neither can take the other down.
//!
//! They send each other short messages, which the kernel only carries (what they say:
//! apps/engine/engine.c), and share the memory of the pictures of the pages in front.
//!
//! Calls, beside those of gui.rs (the engine reaches them like win32u.dll does):
//!   LzWebStart() -> 1 the engine runs (started now if need be), 0 it isn't installed,
//!                   2 an old one is still ending: ask again
//!   LzWebSend(bytes, length) -> 1, or 0: nobody there, or far behind
//!   LzWebNext(buffer, size, timeout ms) -> the next message's length, 0 none came,
//!                   u64::MAX the other side is gone
//!   LzWebPixels(k) -> where picture k (0 or 1) is: room for the whole screen
//!   LzWebKeep(name, length) -> a file the engine saved is in \Downloads now: 1 under its
//!                   name, k as "name (k)"; 0 it isn't
//!   LzWebMarks(op, buffer, size, name length): HTML files in \Downloads, for bookmarks
//!   LzWebFile(op, name, length): a file in \Downloads: is it there, open it, show it
//!   LzWebChip() -> does the graphics chip draw the pages (Settings), or the processor?
//! The browser also gets an event (gui's LzGuiEvent, kind 11) when a message waits.

use super::win32::{Func, arg};
use super::{Frame, current_pid, end_if_killed, with_process, write_user};
use crate::memory::paging;
use crate::nt::files::SharedPages;
use crate::sound::Stream;
use crate::{sched, time};
use alloc::collections::VecDeque;
use alloc::format;
use alloc::sync::{Arc, Weak};
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;
use x86_64::instructions::interrupts;

/// The engine's program, and Chromium itself: some 290 MB, so it comes separately
/// (tools/zarus.py).
const EXE: &str = "ENGINE.EXE";
const CHROMIUM: &str = "LIBCEF.DLL";
/// Where they are when they came with the system.
const BUILT_IN: &str = "ZARUS\\ENGINE";

/// Is `dir` a folder the engine is kept in: with the system, or beside a browser that zStore
/// brought? (No program can write to either.)
pub fn is_engine_folder(dir: &str) -> bool {
    let dir = dir.trim_matches('\\').to_ascii_lowercase();
    let stored = dir.strip_prefix("zarus\\apps\\daybreak-").and_then(|d| d.strip_suffix("\\engine"));
    dir.eq_ignore_ascii_case(BUILT_IN) || stored.is_some_and(|v| zlist::number(v).is_some())
}

/// The one that belongs to the browser that runs.
fn folder() -> String {
    crate::store::started_in(crate::sysfiles::BROWSER).map_or_else(|| String::from(BUILT_IN), |d| d + "\\ENGINE")
}

/// Where it saves files: its private folder.
const SAVED: &str = "AppData\\ENGINE\\Downloads";
/// Where the pictures go in both programs: after the window surfaces (gui.rs).
const PIXELS_BASE: u64 = 0x131_0000_0000;
const PIXELS_SLOT: u64 = 64 << 20;
const PICTURES: usize = 2;
/// The longest message, and how much may wait for a side that doesn't read.
const LONGEST: usize = 64 << 10;
const WAITING: usize = 4 << 20;

#[derive(Default)]
struct Side {
    pid: u64,
    messages: VecDeque<Vec<u8>>,
    bytes: usize,
    /// Its thread in LzWebNext.
    reader: u64,
}

struct Link {
    /// The browser, the engine.
    sides: [Side; 2],
}

const NOBODY: Side = Side { pid: 0, messages: VecDeque::new(), bytes: 0, reader: 0 };
static LINK: Mutex<Link> = Mutex::new(Link { sides: [NOBODY; 2] });
/// The browser's name in Privacy and in the firewall.
pub const BROWSER: &str = "browser.exe";

/// Is the program `name` started from folder `dir` a part of the engine? (By its folder too:
/// the name alone could be anyone's.)
pub fn is_engine(dir: &str, name: &str) -> bool {
    name.eq_ignore_ascii_case(EXE) && is_engine_folder(dir)
}

/// The pictures, kept by the programs that have them mapped (Process::shared).
static PIXELS: Mutex<[Weak<SharedPages>; PICTURES]> = Mutex::new([const { Weak::new() }; PICTURES]);
/// An engine whose browser is gone, still ending.
static ENDING: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// How long an engine without a browser may take to save its things (ms).
const GRACE_MS: u64 = 8000;

fn with_link<R>(f: impl FnOnce(&mut Link) -> R) -> R {
    interrupts::without_interrupts(|| f(&mut LINK.lock()))
}

/// Is an engine running, or still ending? Its files mustn't change then.
pub fn engine_runs() -> bool {
    with_link(|l| l.sides[1].pid != 0) || interrupts::without_interrupts(|| !ENDING.lock().is_empty())
}

/// Does a page play sound?
pub fn heard() -> bool {
    !SOUNDS.lock().is_empty()
}

/// The engine's process (0: none).
pub fn engine() -> u64 {
    with_link(|l| l.sides[1].pid)
}

/// Which side the calling program is.
fn side(l: &Link) -> Option<usize> {
    let pid = current_pid();
    l.sides.iter().position(|s| s.pid == pid && pid != 0)
}

fn web_start(_: &mut Frame) -> u64 {
    let me = current_pid();
    if !crate::desktop::is_browser(me) {
        return 0;
    }
    if with_link(|l| l.sides[0].pid == me && l.sides[1].pid != 0) {
        return 1;
    }
    if interrupts::without_interrupts(|| !ENDING.lock().is_empty()) {
        return 2;
    }
    let at = folder();
    if [EXE, CHROMIUM].iter().any(|f| !matches!(super::files::lookup(&format!("{at}\\{f}")), Ok((_, Some(e))) if e.size != 0)) {
        return 0;
    }
    // The internet unless the person said no to the browser; files: its private folder.
    let internet = crate::privacy::mode(BROWSER, crate::privacy::NETWORK) != crate::privacy::DENIED;
    let line = super::line_of_descent();
    let pid = with_link(|l| {
        let pid = crate::nt::process::start_engine(&format!("{at}\\{EXE}"), [if internet { 1 } else { 2 }, 2, 2], line);
        l.sides = [Side { pid: me, ..NOBODY }, Side { pid, ..NOBODY }];
        pid
    });
    let _ = sched::spawn(move || {
        crate::term::hush();
        let code = super::wait(pid);
        crate::println!("[web] the engine ended with code {code:#x}");
        interrupts::without_interrupts(|| ENDING.lock().retain(|p| *p != pid));
        drop(core::mem::take(&mut *SOUNDS.lock()));
        let left = with_link(|l| (l.sides[1].pid == pid).then(|| {
            l.sides[1] = NOBODY;
            l.sides[0].pid
        }));
        if let Some(browser) = left {
            super::gui::web_event(browser);
        }
    });
    1
}

fn web_send(f: &mut Frame) -> u64 {
    let (ptr, len) = (arg(f, 0), arg(f, 1) as usize);
    if len == 0 || len > LONGEST {
        return 0;
    }
    let Some(m) = super::read_user(ptr, len as u64) else { return 0 };
    let sent = with_link(|l| {
        let to = 1 - side(l)?;
        let s = &mut l.sides[to];
        if s.pid == 0 || s.bytes + len > WAITING {
            return None;
        }
        s.bytes += len;
        s.messages.push_back(m);
        Some((to, s.pid, s.reader))
    });
    match sent {
        Some((0, browser, _)) => super::gui::web_event(browser),
        Some((_, _, reader)) if reader != 0 => sched::wake(reader),
        Some(_) => {}
        None => return 0,
    }
    1
}

fn web_next(f: &mut Frame) -> u64 {
    let (buf, size, ms) = (arg(f, 0), arg(f, 1) as usize, arg(f, 2) as u32);
    let until = time::uptime_ms() + ms as u64;
    loop {
        // Err: the wait goes on; Ok(None): nobody will send any more.
        let r = with_link(|l| {
            let me = side(l)?;
            let gone = l.sides[1 - me].pid == 0;
            let s = &mut l.sides[me];
            s.reader = 0;
            if let Some(m) = s.messages.pop_front() {
                s.bytes -= m.len();
                return Some(Some(m));
            }
            if gone {
                return None;
            }
            s.reader = if ms > 0 { sched::current_id() } else { 0 };
            Some(None)
        });
        match r {
            None => return u64::MAX,
            Some(Some(m)) => {
                let n = m.len().min(size);
                return if write_user(buf, &m[..n]) { n as u64 } else { 0 };
            }
            Some(None) => {}
        }
        let now = time::uptime_ms();
        if now >= until {
            return 0;
        }
        end_if_killed();
        if !crate::resting::doze((until - now).min(1000)) {
            sched::sleep_ms((until - now).min(200));
        }
    }
}

fn web_pixels(f: &mut Frame) -> u64 {
    let k = arg(f, 0) as usize;
    if k >= PICTURES || with_link(|l| side(l)).is_none() {
        return 0;
    }
    let (w, h) = super::gui::screen();
    let n = (w * h * 4).div_ceil(4096);
    let at = PIXELS_BASE + k as u64 * PIXELS_SLOT;
    let Some(pml4) = with_process(|p| p.pml4) else { return 0 };
    if paging::leaf(pml4, at).is_some_and(|e| unsafe { e.read_volatile() } != 0) {
        return at; // it has it already
    }
    let pages = interrupts::without_interrupts(|| {
        let mut p = PIXELS.lock();
        p[k].upgrade().unwrap_or_else(|| {
            let new = Arc::new(SharedPages::new(n));
            p[k] = Arc::downgrade(&new);
            new
        })
    });
    let Some(frames) = pages.get(0, n) else { return 0 };
    // Held by the program before its first page is mapped, until its memory is gone.
    with_process(|p| p.shared.push(pages.clone()));
    if paging::map_user_frames(pml4, at, &frames, true, false).is_err() { 0 } else { at }
}

/// Sound of the pages, one stream for each tab that plays.
struct Playing {
    tab: u64,
    /// None: the sound chip said no; asked again after a while (`tried`).
    stream: Option<Stream>,
    tried: u64,
    /// Samples of pure silence in a row.
    quiet: usize,
    /// Since `looked` (uptime ms): the longest wait for samples, moments of silence within
    /// the sound (Chromium itself was late), and samples dropped because too many waited.
    looked: u64,
    came: u64,
    wait: u64,
    holes: u32,
    hole: usize,
    dropped: usize,
    /// Samples that came.
    frames: usize,
}

impl Playing {
    /// Samples came: a line in the log if the last seconds weren't smooth.
    fn note(&mut self, frames: usize, silent: bool, now: u64) {
        self.wait = self.wait.max(now - self.came);
        self.came = now;
        // (A pause in speech has some noise, so samples of exactly 0 are mostly a hole.)
        if !silent && self.quiet > 0 {
            self.holes += 1;
            self.hole = self.hole.max(self.quiet);
        }
        self.quiet = if silent { self.quiet + frames } else { 0 };
        self.frames += frames;
        if now < self.looked + SOUND_LOOK_MS {
            return;
        }
        let part = self.frames as u64 * 100_000 / SOUND_RATE as u64 / (now - self.looked).max(1);
        self.looked = now;
        let dry = self.stream.as_ref().map_or(0, |s| s.dry());
        if dry > 0 || self.holes > 0 || self.dropped > 0 {
            crate::println!(
                "[engine] sound: {part}% of it came, ran dry {dry} times, {} holes from Chromium (longest {} ms), longest wait {} ms, {} ms dropped, {} ms ahead",
                self.holes,
                self.hole * 1000 / SOUND_RATE as usize,
                self.wait,
                self.dropped * 1000 / SOUND_RATE as usize,
                self.stream.as_ref().map_or(0, |s| s.waiting_ms())
            );
        }
        (self.wait, self.holes, self.hole, self.dropped, self.frames) = (0, 0, 0, 0, 0);
    }
}

static SOUNDS: Mutex<Vec<Playing>> = Mutex::new(Vec::new());
/// Chromium's samples come at this rate, two channels.
const SOUND_RATE: u32 = 48_000;
/// The most that may wait to be played. The engine's clock isn't the sound chip's: where it
/// runs ahead, the sound would come later and later after the picture.
const SOUND_LATE_MS: usize = 240;
/// What waits before a page's sound begins: with the processors full it comes unevenly.
const SOUND_CUSHION_MS: usize = 120;
/// The log hears this often about sound that wasn't smooth.
const SOUND_LOOK_MS: u64 = 5000;

/// LzWebSound(samples, frames, tab | shown << 32): the engine has sound to play, 16 bits,
/// left and right. No frames: the tab is done, and what waits is played out; at once if
/// `samples` isn't 0 (the person closed the tab). The tab on screen keeps the Surface awake.
fn web_sound(f: &mut Frame) -> u64 {
    let (ptr, frames, tab) = (arg(f, 0), arg(f, 1) as usize, arg(f, 2));
    // (Without a browser nobody listens: the engine is only saving its things.)
    if with_link(|l| side(l) != Some(1) || l.sides[0].pid == 0) || frames > SOUND_RATE as usize / 10 {
        return 0;
    }
    let (tab, shown) = (tab & 0xFFFF_FFFF, tab >> 32 != 0);
    if frames == 0 {
        let gone = {
            let mut s = SOUNDS.lock();
            s.iter().position(|p| p.tab == tab).map(|k| s.swap_remove(k))
        };
        if let Some(s) = gone.and_then(|p| p.stream).filter(|_| ptr == 0) {
            s.finish();
        }
        return 1;
    }
    let Some(b) = super::read_user(ptr, frames as u64 * 4) else { return 0 };
    let samples: Vec<i16> = b.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
    let silent = samples.iter().all(|s| *s == 0);
    let now = time::uptime_ms();
    // Opened without the lock: starting the sound chip takes a moment.
    let (known, open) = {
        let s = SOUNDS.lock();
        match s.iter().find(|p| p.tab == tab) {
            Some(p) => (true, p.stream.is_none() && now > p.tried + 3000),
            None => (false, s.len() < 16),
        }
    };
    if open && !silent {
        let stream = Stream::open(BROWSER, SOUND_RATE, 2).ok();
        if let Some(s) = &stream {
            s.cushion(SOUND_CUSHION_MS);
        }
        let mut s = SOUNDS.lock();
        if known {
            s.retain(|p| p.tab != tab);
        }
        s.push(Playing { tab, stream, tried: now, quiet: 0, looked: now, came: now, wait: 0, holes: 0, hole: 0, dropped: 0, frames: 0 });
    }
    let mut s = SOUNDS.lock();
    let Some(k) = s.iter().position(|p| p.tab == tab) else { return 1 };
    let p = &mut s[k];
    p.note(frames, silent, now);
    if p.quiet > SOUND_RATE as usize {
        // A page that only holds its sound open: the chip may rest.
        s.swap_remove(k);
        return 1;
    }
    if let Some(v) = &p.stream {
        if v.waiting_ms() < SOUND_LATE_MS {
            v.write(&samples);
        } else {
            p.dropped += frames;
        }
    }
    drop(s);
    if shown && !silent {
        crate::idle::activity();
    }
    1
}

pub const SOUND: (&str, Func) = ("LzWebSound", web_sound);

/// Program `pid` is ending: the other side hears of it.
pub fn process_ending(pid: u64) {
    let (engine, reader) = with_link(|l| {
        if l.sides[0].pid != pid || pid == 0 {
            return (0, 0);
        }
        l.sides[0] = NOBODY;
        (l.sides[1].pid, l.sides[1].reader)
    });
    if crate::desktop::is_browser(pid) {
        crate::vault::browser_ended();
    }
    if engine == 0 {
        return;
    }
    interrupts::without_interrupts(|| ENDING.lock().push(engine));
    if reader != 0 {
        sched::wake(reader);
    }
    // It saves its things and ends by itself; if not, it is stopped.
    let _ = sched::spawn(move || {
        // The window is gone, so its sound is too.
        drop(core::mem::take(&mut *SOUNDS.lock()));
        let until = time::uptime_ms() + GRACE_MS;
        while interrupts::without_interrupts(|| ENDING.lock().contains(&engine)) {
            if time::uptime_ms() > until {
                crate::println!("[web] the engine doesn't end, stopping it");
                super::kill(engine);
                return;
            }
            sched::sleep_ms(50);
        }
    });
}

/// Move a file the engine saved to \\Downloads, where the person finds it. Only the
/// browser may ask (the person said yes to it there); the engine itself never gets at
/// their folders.
fn web_keep(f: &mut Frame) -> u64 {
    if with_link(|l| side(l)) != Some(0) {
        return 0;
    }
    let len = arg(f, 1);
    let Some(name) = (len <= 255).then(|| super::read_user(arg(f, 0), len)).flatten().and_then(|b| String::from_utf8(b).ok()) else { return 0 };
    if name.is_empty() || name.starts_with('.') || name.chars().any(|c| c < ' ' || "\\/:*?\"<>|".contains(c)) {
        return 0;
    }
    super::files::ensure_folder("Downloads");
    let from = format!("{SAVED}\\{name}");
    let (stem, ext) = name.rsplit_once('.').map_or((name.as_str(), String::new()), |(s, e)| (s, format!(".{e}")));
    // One with that name is there already: "name (2).zip".
    for k in 1..100 {
        let to = if k == 1 { format!("Downloads\\{name}") } else { format!("Downloads\\{stem} ({k}){ext}") };
        match crate::nt::live::rename(&from, &to, false) {
            Ok(()) => return k,
            Err(183) => {} // ERROR_ALREADY_EXISTS
            Err(e) => {
                crate::println!("[web] {name} stays in {SAVED}: error {e}");
                return 0;
            }
        }
    }
    0
}

/// LzWebMarks(op, buffer, size, name length): bookmarks come from other browsers, and go to
/// them, as an HTML file in \\Downloads. The browser has no other way to the person's files,
/// so this one takes HTML files there only.
///   0 -> the names of those files, a line each; returns the length
///   1 -> what the file named at the buffer's start holds; its length, 0: it can't be read
///   2 -> writes the buffer to a new file: 1 Bookmarks.html, 2 Bookmarks (2).html, ...
fn web_marks(f: &mut Frame) -> u64 {
    if !crate::desktop::is_browser(current_pid()) {
        return 0;
    }
    let (buf, size) = (arg(f, 1), arg(f, 2));
    let html = |n: &str| {
        let n = n.to_ascii_lowercase();
        n.ends_with(".html") || n.ends_with(".htm")
    };
    match arg(f, 0) {
        0 => {
            let mut names = String::new();
            for e in super::files::list_folder("Downloads").unwrap_or_default() {
                if !e.is_dir && html(&e.name) && names.len() + e.name.len() + 1 <= size as usize {
                    names.push_str(&e.name);
                    names.push('\n');
                }
            }
            if write_user(buf, names.as_bytes()) { names.len() as u64 } else { 0 }
        }
        1 => {
            let len = arg(f, 3);
            let Some(name) = (len <= 1024).then(|| super::read_user(buf, len)).flatten().and_then(|b| String::from_utf8(b).ok()) else { return 0 };
            if !html(&name) || name.chars().any(|c| c < ' ' || "\\/:*?\"<>|".contains(c)) {
                return 0;
            }
            let path = format!("Downloads\\{name}");
            match super::files::lookup(&path) {
                Ok((_, Some(e))) if !e.is_dir && e.size as u64 <= size => {}
                _ => return 0,
            }
            match super::files::read_file(&path) {
                Ok(Some(b)) if b.len() as u64 <= size && write_user(buf, &b) => b.len() as u64,
                _ => 0,
            }
        }
        2 => {
            let Some(b) = super::read_user(buf, size) else { return 0 };
            super::files::ensure_folder("Downloads");
            for k in 1..100 {
                let path = if k == 1 { String::from("Downloads\\Bookmarks.html") } else { format!("Downloads\\Bookmarks ({k}).html") };
                match super::files::lookup(&path) {
                    Ok((_, Some(_))) => {}
                    Ok(_) if super::files::write_file(&path, &b).is_ok() => return k,
                    _ => return 0,
                }
            }
            0
        }
        _ => 0,
    }
}
/// (Apart: at the end of gui::FUNCS.)
pub const MARKS: (&str, Func) = ("LzWebMarks", web_marks);

/// What the person pasted, until the browser fetches it (web_file 4).
static PASTED: Mutex<Option<String>> = Mutex::new(None);

pub fn lend_paste(t: String) {
    *PASTED.lock() = Some(t);
}

/// LzWebFile(op, name, length): file `name` of \\Downloads, for the browser's list of what it
/// saved. 0: is it still there? 1: open it, 2: show it in Files. (Programs are only shown.)
/// 3: paste, as with Ctrl+V: the browser never gets to read the clipboard by itself.
/// 4: what was pasted, into (name, length), once: how long it is.
fn web_file(f: &mut Frame) -> u64 {
    let (op, len) = (arg(f, 0), arg(f, 2));
    if !crate::desktop::is_browser(current_pid()) || op > 4 {
        return 0;
    }
    if op == 3 {
        sched::spawn(crate::desktop::paste_in_browser);
        return 1;
    }
    if op == 4 {
        let Some(t) = PASTED.lock().take() else { return 0 };
        let mut n = t.len().min(len as usize);
        while !t.is_char_boundary(n) {
            n -= 1;
        }
        return if super::write_user(arg(f, 1), &t.as_bytes()[..n]) { n as u64 } else { 0 };
    }
    let Some(name) = (len <= 1024).then(|| super::read_user(arg(f, 1), len)).flatten().and_then(|b| String::from_utf8(b).ok()) else { return 0 };
    if name.is_empty() || name.starts_with('.') || name.chars().any(|c| c < ' ' || "\\/:*?\"<>|".contains(c)) {
        return 0;
    }
    if !matches!(super::files::lookup(&format!("Downloads\\{name}")), Ok((_, Some(e))) if !e.is_dir) {
        return 0;
    }
    if op > 0 {
        let _ = sched::spawn(move || {
            if !crate::desktop::show_download(&name, op == 1) {
                crate::println!("[web] {name} can't be shown in Files");
            }
        });
    }
    1
}
/// (Apart: at the end of gui::FUNCS.)
pub const FILE: (&str, Func) = ("LzWebFile", web_file);

/// LzWebChip() -> 1 the graphics chip shall draw the pages, 0 the processor.
fn web_chip(_: &mut Frame) -> u64 {
    (with_link(|l| side(l)) == Some(1) && crate::gpu::uses::pages_wanted()) as u64
}
/// (Apart: at the end of gui::FUNCS.)
pub const CHIP: (&str, Func) = ("LzWebChip", web_chip);

pub const FUNCS: [(&str, Func); 5] = [("LzWebStart", web_start), ("LzWebSend", web_send), ("LzWebNext", web_next), ("LzWebPixels", web_pixels), ("LzWebKeep", web_keep)];
