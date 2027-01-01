//! The Terminal's screen: the text printed there (kept, so it can be scrolled back), the
//! command line being typed, and who may print there at all.
//!
//! Only commands typed in the Terminal print in it: the shell's thread, threads such a
//! command starts (for a minute, so `wifi scan` can answer a little later) and Windows
//! programs started from it. All other `print!` text is a system message (syslog.rs).
//!
//! Printing only adds to `TERM`; the painter thread draws what changed, so a command
//! that prints a thousand lines isn't held up by a thousand screen scrolls.

use crate::framebuffer::{self, Color, colors};
use alloc::collections::{BTreeSet, VecDeque};
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use spin::Mutex;
use x86_64::instructions::interrupts::without_interrupts;

/// Lines that can be scrolled back to.
const KEEP: usize = 3000;
const LONGEST: usize = 4000;

/// One character on the screen; `inv` = the cursor block.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub fg: Color,
    pub inv: bool,
}

struct Term {
    /// Finished lines and, last, the open one.
    lines: VecDeque<Vec<Cell>>,
    /// A carriage return came: the next character starts the line again.
    restart: bool,
    /// Colour set by an escape sequence, and the sequence being read.
    color: Option<Color>,
    esc: Option<String>,
    /// The command line: prompt and text, and where the cursor is in `input`.
    input: Vec<Cell>,
    cursor: Option<usize>,
    /// Rows scrolled back (0 = the newest text).
    back: usize,
}

static TERM: Mutex<Term> =
    Mutex::new(Term { lines: VecDeque::new(), restart: false, color: None, esc: None, input: Vec::new(), cursor: None, back: 0 });
static OPEN: AtomicBool = AtomicBool::new(false);
static DIRTY: AtomicBool = AtomicBool::new(false);

fn with<R>(f: impl FnOnce(&mut Term) -> R) -> R {
    let r = without_interrupts(|| f(&mut TERM.lock()));
    DIRTY.store(true, Ordering::Release);
    r
}

// ---- who prints here ----

/// Kernel stacks of the threads that print here: lowest and highest address, until when
/// (ms since start). A stack's addresses are never used again, so stale ones do no harm.
/// Looked up by the stack pointer: `print!` may run where the scheduler's locks are held.
struct Speaker {
    lo: AtomicU64,
    hi: AtomicU64,
    until: AtomicU64,
}
static SPEAKERS: [Speaker; 32] = [const { Speaker { lo: AtomicU64::new(0), hi: AtomicU64::new(0), until: AtomicU64::new(0) } }; 32];
/// How long a thread started by a command may print here.
const SPEAK_MS: u64 = 60_000;

fn stack_pointer() -> u64 {
    let rsp: u64;
    // SAFETY: only reads the stack pointer.
    unsafe { core::arch::asm!("mov {}, rsp", out(reg) rsp, options(nomem, nostack, preserves_flags)) };
    rsp
}

fn speaker() -> Option<&'static Speaker> {
    let sp = stack_pointer();
    SPEAKERS.iter().find(|s| {
        let lo = s.lo.load(Ordering::Acquire);
        lo != 0 && sp >= lo && sp < s.hi.load(Ordering::Relaxed)
    })
}

/// Does what the calling thread prints belong in the Terminal?
pub fn speaking() -> bool {
    speaker().is_some_and(|s| s.until.load(Ordering::Relaxed) > crate::time::uptime_ms())
}

fn let_speak(lo: u64, hi: u64, until: u64) {
    without_interrupts(|| {
        static ADDING: Mutex<()> = Mutex::new(());
        let _one = ADDING.lock();
        // A free place, else the one that ends first (never the shell's own).
        if let Some(s) = SPEAKERS.iter().min_by_key(|s| s.until.load(Ordering::Relaxed)) {
            s.lo.store(0, Ordering::Release);
            s.hi.store(hi, Ordering::Relaxed);
            s.until.store(until, Ordering::Relaxed);
            s.lo.store(lo, Ordering::Release);
        }
    });
}

/// The shell's own thread: always prints here.
pub fn speak_always(stack: (u64, u64)) {
    let_speak(stack.0, stack.1, u64::MAX);
}

/// The calling thread is starting one with this stack: it may print here if we may.
pub fn thread_started(lo: u64, hi: u64) {
    let Some(s) = speaker() else { return };
    let now = crate::time::uptime_ms();
    let until = s.until.load(Ordering::Relaxed);
    if until > now {
        let_speak(lo, hi, if until == u64::MAX { now + SPEAK_MS } else { until });
    }
}

/// The calling thread's messages are system messages from now on.
pub fn hush() {
    if let Some(s) = speaker() {
        s.until.store(0, Ordering::Relaxed);
    }
}

/// `until` of a thread whose command was stopped with Ctrl+C.
const CANCELLED: u64 = 1;

/// Ctrl+C: the threads that Terminal commands started should stop, and print here no more.
pub fn cancel_started() {
    for s in &SPEAKERS {
        // Not the shell's own thread, and not those that hushed themselves.
        let _ = s.until.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |u| (u != 0 && u != u64::MAX).then_some(CANCELLED));
    }
}

/// Is the calling thread at work for a Terminal command that Ctrl+C stopped? Anything a
/// command waits in for more than a moment asks this, tidies up and returns.
pub fn interrupted() -> bool {
    speaker().is_some_and(|s| match s.until.load(Ordering::Relaxed) {
        u64::MAX => crate::shell::stopped(),
        u => u == CANCELLED,
    })
}

/// Windows programs started from the Terminal (process ids).
static PROGRAMS: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());

/// The calling thread becomes program `pid`: what the program itself writes shows here
/// if a Terminal command started it; what our support code says about it does not.
pub fn program_starts(pid: u64) {
    if speaking() {
        own(pid);
        hush();
    }
}

pub fn own(pid: u64) {
    without_interrupts(|| PROGRAMS.lock().insert(pid));
}

pub fn owns(pid: u64) -> bool {
    without_interrupts(|| PROGRAMS.lock().contains(&pid))
}

pub fn program_ended(pid: u64) {
    without_interrupts(|| PROGRAMS.lock().remove(&pid));
}

/// Text the calling Windows program wrote to its console.
pub fn program_text(text: &str) {
    program_say(None, text);
}

/// About the calling Windows program, for whoever started it (it crashed...).
pub fn program_note(text: &str) {
    program_say(Some(colors::WARN), text);
}

fn program_say(color: Option<Color>, text: &str) {
    if !owns(crate::user::current_pid()) {
        match color {
            Some(c) => crate::cprint!(c, "{text}"),
            None => crate::print!("{text}"),
        }
        return;
    }
    without_interrupts(|| {
        if color.is_none() && capture(format_args!("{text}")) {
            return;
        }
        let _ = crate::serial::SERIAL.lock().write_str(text);
        write(color, text);
    });
}

// ---- pipes ----

/// What the running command prints, collected for `|` and `>` instead of shown.
static SINK: Mutex<Option<Vec<u8>>> = Mutex::new(None);
/// A pipe holds this much; the rest is dropped (and the command told to stop).
const SINK_MAX: usize = 32 << 20;

pub fn capture_start() {
    without_interrupts(|| *SINK.lock() = Some(Vec::new()));
}

pub fn capture_end() -> Vec<u8> {
    without_interrupts(|| SINK.lock().take()).unwrap_or_default()
}

/// Take printed text into the pipe, if there is one.
pub fn capture(args: core::fmt::Arguments) -> bool {
    struct Bytes<'a>(&'a mut Vec<u8>);
    impl Write for Bytes<'_> {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            if self.0.len() + s.len() <= SINK_MAX {
                self.0.extend_from_slice(s.as_bytes());
            }
            Ok(())
        }
    }
    without_interrupts(|| match SINK.lock().as_mut() {
        Some(v) => {
            let _ = Bytes(v).write_fmt(args);
            true
        }
        None => false,
    })
}

/// Raw bytes into the pipe (`cat picture.png > copy.png`). False: there is no pipe.
pub fn capture_bytes(b: &[u8]) -> bool {
    without_interrupts(|| match SINK.lock().as_mut() {
        Some(v) => {
            if v.len() + b.len() <= SINK_MAX {
                v.extend_from_slice(b);
            }
            true
        }
        None => false,
    })
}

/// An error message: shown even when the output goes into a pipe or a file.
pub fn error(text: &str) {
    without_interrupts(|| {
        let _ = crate::serial::SERIAL.lock().write_str(text);
    });
    write(Some(colors::RED), text);
}

// ---- the text ----

/// The start-up text is over: the screen now belongs to the Terminal.
pub fn open() {
    framebuffer::with_console(|c| c.clear_text_area());
    without_interrupts(|| TERM.lock().lines.push_back(Vec::new()));
    OPEN.store(true, Ordering::Release);
    crate::sched::spawn_named("Terminal screen", painter);
}

pub fn is_open() -> bool {
    OPEN.load(Ordering::Acquire)
}

pub fn clear() {
    with(|t| {
        t.lines.clear();
        t.lines.push_back(Vec::new());
        t.back = 0;
    });
}

/// Add text (in `color`, or the normal one). Understands backspace, tab, carriage
/// return and the ANSI colour and clear sequences.
pub fn write(color: Option<Color>, text: &str) {
    with(|t| {
        let mut added = 0;
        for ch in text.chars() {
            if let Some(mut e) = t.esc.take() {
                // "ESC [ numbers letter"; anything else is dropped.
                if e.is_empty() && ch != '[' {
                    continue;
                }
                if ('@'..='~').contains(&ch) && !e.is_empty() {
                    t.escape(&e[1..], ch);
                } else if e.len() < 32 {
                    e.push(ch);
                    t.esc = Some(e);
                }
                continue;
            }
            match ch {
                '\x1b' => t.esc = Some(String::new()),
                '\n' => {
                    t.restart = false;
                    t.lines.push_back(Vec::new());
                    added += 1;
                    if t.lines.len() > KEEP {
                        t.lines.pop_front();
                    }
                }
                '\r' => t.restart = true,
                '\x08' => {
                    if let Some(l) = t.lines.back_mut() {
                        l.pop();
                    }
                }
                _ => {
                    let fg = color.or(t.color).unwrap_or(colors::TEXT);
                    let restart = core::mem::take(&mut t.restart);
                    let Some(l) = t.lines.back_mut() else { continue };
                    if restart {
                        l.clear();
                    }
                    let n = if ch == '\t' { 8 - l.len() % 8 } else { 1 };
                    let ch = if ch == '\t' { ' ' } else { ch };
                    if ch.is_control() || l.len() + n > LONGEST {
                        continue;
                    }
                    for _ in 0..n {
                        l.push(Cell { ch, fg, inv: false });
                    }
                }
            }
        }
        // Scrolled back: the text on screen stays put while more comes.
        if t.back > 0 {
            t.back += added;
        }
    });
}

impl Term {
    fn escape(&mut self, numbers: &str, letter: char) {
        match letter {
            'm' => {
                for n in numbers.split(';') {
                    self.color = match n.parse::<u32>().unwrap_or(0) {
                        31 | 91 => Some(colors::RED),
                        32 | 92 => Some(colors::OK),
                        33 | 93 => Some(colors::WARN),
                        34 | 94 | 36 | 96 => Some(colors::ACCENT),
                        35 | 95 => Some(Color(0xD0, 0x9A, 0xF0)),
                        30 | 90 | 2 => Some(colors::DIM),
                        0 | 39 | 37 | 97 => None,
                        _ => self.color,
                    };
                }
            }
            'J' if numbers != "0" && !numbers.is_empty() => {
                self.lines.clear();
                self.lines.push_back(Vec::new());
            }
            _ => {}
        }
    }

    /// Everything to show, oldest first: the lines and the command line under them.
    fn shown(&self) -> impl DoubleEndedIterator<Item = &Vec<Cell>> {
        // An open line with nothing in it is only the place the command line goes.
        let n = self.lines.len() - usize::from(self.lines.back().is_some_and(|l| l.is_empty()));
        self.lines.iter().take(n).chain((!self.input.is_empty()).then_some(&self.input))
    }
}

// ---- the command line ----

/// Show the command line: prompt, text, cursor and what is selected (letters of `text`).
pub fn show_input(prompt: &[(Color, &str)], text: &str, cursor: usize, selected: core::ops::Range<usize>, secret: bool) {
    let mut cells: Vec<Cell> = Vec::new();
    for (fg, s) in prompt {
        cells.extend(s.chars().map(|ch| Cell { ch, fg: *fg, inv: false }));
    }
    let at = cells.len() + cursor;
    cells.extend(text.chars().enumerate().map(|(k, ch)| Cell { ch: if secret { '*' } else { ch }, fg: colors::TEXT, inv: selected.contains(&k) }));
    cells.push(Cell { ch: ' ', fg: colors::TEXT, inv: false });
    if let Some(c) = cells.get_mut(at) {
        c.inv = true;
    }
    with(|t| {
        // Text printed without a line end keeps its own line.
        if t.input.is_empty() && t.lines.back().is_some_and(|l| !l.is_empty()) {
            t.lines.push_back(Vec::new());
        }
        t.input = cells;
        t.cursor = Some(at);
    });
}

/// Enter: the command line becomes printed text. `keep` false: it just goes away.
pub fn end_input(keep: bool) {
    with(|t| {
        let mut l = core::mem::take(&mut t.input);
        t.cursor = None;
        t.back = 0;
        if keep && !l.is_empty() {
            l.pop();
            l.iter_mut().for_each(|c| c.inv = false);
            // Above a line another thread is still printing.
            let open = t.lines.pop_back().unwrap_or_default();
            t.lines.push_back(l);
            t.lines.push_back(open);
        }
    });
}

/// Scroll `rows` back (above 0) or forward. Returns whether anything moved.
pub fn scroll(rows: isize) -> bool {
    let Some((cols, high)) = framebuffer::with_console(|c| c.term_grid()) else { return false };
    with(|t| {
        let total: usize = t.shown().map(|l| l.len().div_ceil(cols).max(1)).sum();
        let to = t.back.saturating_add_signed(rows).min(total.saturating_sub(high));
        core::mem::replace(&mut t.back, to) != to
    })
}

/// The text on screen, for Copy.
pub fn screen_text() -> String {
    let Some(grid) = framebuffer::with_console(|c| c.term_grid()) else { return String::new() };
    let (rows, _) = without_interrupts(|| page_of(&TERM.lock(), grid));
    let mut out = String::new();
    for r in rows {
        let l: String = r.iter().map(|c| c.ch).collect();
        out.push_str(l.trim_end());
        out.push('\n');
    }
    out
}

/// Rows of text on screen (for Page Up / Page Down).
pub fn page() -> usize {
    framebuffer::with_console(|c| c.term_grid().1).unwrap_or(20)
}

/// Back to the newest text (a key was typed).
pub fn to_end() {
    if without_interrupts(|| TERM.lock().back) != 0 {
        with(|t| t.back = 0);
    }
}

/// The text area changed size (keyboard, rotation): draw it all again.
pub fn repaint() {
    REDRAW.store(true, Ordering::Release);
    DIRTY.store(true, Ordering::Release);
}

// ---- drawing ----

static REDRAW: AtomicBool = AtomicBool::new(false);

/// Draw the rows that changed, at most every 15 ms.
fn painter() {
    let mut last = Painted::default();
    loop {
        crate::sched::sleep_lazy(15, 32);
        // A menu open over the Terminal would be painted over: wait until it closes.
        if DIRTY.load(Ordering::Acquire) {
            crate::desktop::paint_terminal(|| paint(&mut last));
        }
    }
}

/// What the painter drew last: the rows, the grid's size and the scroll bar.
#[derive(Default)]
struct Painted {
    rows: Vec<Vec<Cell>>,
    size: (usize, usize),
    bar: Option<(usize, usize)>,
}

fn paint(last: &mut Painted) {
    DIRTY.store(false, Ordering::Release);
    let Some(grid) = framebuffer::with_console(|c| c.term_grid()) else { return };
    let all = REDRAW.swap(false, Ordering::AcqRel) || grid != last.size;
    let (rows, bar) = without_interrupts(|| page_of(&TERM.lock(), grid));
    let old = if all { &[][..] } else { &last.rows[..] };
    for k in 0..grid.1 {
        let row = rows.get(k).map_or(&[][..], |r| &r[..]);
        if all || old.get(k).map_or(&[][..], |r| &r[..]) != row {
            framebuffer::with_console(|c| c.term_row(k, row));
        }
    }
    if all || last.bar != bar || bar.is_some() {
        framebuffer::with_console(|c| c.term_bar(bar));
    }
    *last = Painted { rows, size: grid, bar };
}

/// The rows on screen, and the scroll bar's thumb (from, to, in thousandths) while
/// scrolled back.
fn page_of(t: &Term, (cols, high): (usize, usize)) -> (Vec<Vec<Cell>>, Option<(usize, usize)>) {
    // From the newest line up, until the screen is full.
    let mut rows: Vec<Vec<Cell>> = Vec::with_capacity(high);
    let mut skip = t.back;
    'lines: for l in t.shown().rev() {
        for r in (0..l.len().div_ceil(cols).max(1)).rev() {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            rows.push(l[r * cols..l.len().min((r + 1) * cols)].to_vec());
            if rows.len() == high {
                break 'lines;
            }
        }
    }
    rows.reverse();
    if t.back == 0 {
        return (rows, None);
    }
    let total: usize = t.shown().map(|l| l.len().div_ceil(cols).max(1)).sum::<usize>().max(1);
    let end = total.saturating_sub(t.back);
    (rows, Some((end.saturating_sub(high) * 1000 / total, end * 1000 / total)))
}
