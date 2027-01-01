//! The System Log: what the drivers, the network, Windows programs' support code and the
//! rest of Zarus OS report about themselves. Everything `print!` writes goes here unless
//! it comes from a command typed in the Terminal (term.rs), so the Terminal only shows
//! what was asked for there. Control Panel > System Log shows it (logapp.rs), and so
//! does `dmesg` in the Terminal; the serial port and the PC still get everything too.

use crate::framebuffer::{Color, colors};
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use spin::Mutex;
use x86_64::instructions::interrupts::without_interrupts;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Area {
    System,
    Network,
    Programs,
}

impl Area {
    pub fn name(self) -> &'static str {
        match self {
            Area::System => "System",
            Area::Network => "Network",
            Area::Programs => "Programs",
        }
    }
}

#[derive(Clone)]
pub struct Line {
    /// Counts up from 1: names a line while others come and go.
    pub id: u64,
    /// When (ms since start).
    pub ms: u64,
    pub warning: bool,
    pub area: Area,
    pub text: String,
}

/// Lines kept; the oldest go first.
const KEEP: usize = 4000;
/// Longer lines are cut (a program can print megabytes without a line end).
const LONGEST: usize = 1000;

struct Log {
    lines: VecDeque<Line>,
    /// The line being printed (no line end yet), and whether part of it was a warning.
    open: String,
    open_warning: bool,
}

static LOG: Mutex<Log> = Mutex::new(Log { lines: VecDeque::new(), open: String::new(), open_warning: false });
static READY: AtomicBool = AtomicBool::new(false);
/// Id of the newest line.
static NEWEST: AtomicU64 = AtomicU64::new(0);

/// The heap is up: start keeping lines.
pub fn enable() {
    without_interrupts(|| LOG.lock().lines.reserve(KEEP));
    READY.store(true, Ordering::Release);
}

pub fn ready() -> bool {
    READY.load(Ordering::Acquire)
}

fn area_of(text: &str) -> Area {
    let t = text.trim_start().to_ascii_lowercase();
    const NETWORK: &[&str] = &["wifi", "wi-fi", "[net]", "[put]", "[update]", "[firewall]", "firewall", "bluetooth", "inet", "dhcp", "mac ", "[bt]", "connecting to"];
    const PROGRAMS: &[&str] = &["[wine]", "[nt]", "wine", "[win]", "win ", "[sandbox]", "[startup]", "[debug]", "started ", "install", "apps:", "[scan]", "scan:"];
    if NETWORK.iter().any(|p| t.starts_with(p)) {
        Area::Network
    } else if PROGRAMS.iter().any(|p| t.starts_with(p)) || t.contains(".exe") || t.contains(".dll") {
        Area::Programs
    } else {
        Area::System
    }
}

fn is_warning(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    ["failed", "can't", "couldn't", "could not", "[warn]", "refused", "exception", "timed out"].iter().any(|w| t.contains(w))
}

/// Keep printed text. `color`: what it was printed in (the warning colour marks it).
pub fn add(color: Option<Color>, text: &str) {
    if !READY.load(Ordering::Acquire) {
        return;
    }
    without_interrupts(|| {
        let mut log = LOG.lock();
        for (k, part) in text.split('\n').enumerate() {
            if k > 0 {
                close(&mut log);
            }
            // A line drawn over itself (progress): only its last state counts.
            let part = part.trim_end_matches('\r');
            if part.contains('\r') {
                log.open.clear();
            }
            let room = LONGEST.saturating_sub(log.open.len());
            let part = part.rsplit('\r').next().unwrap_or("");
            log.open.extend(part.chars().filter(|c| !c.is_control()).take(room));
            if !part.trim().is_empty() && color == Some(colors::WARN) {
                log.open_warning = true;
            }
        }
    });
}

fn close(log: &mut Log) {
    let text = core::mem::take(&mut log.open);
    let marked = core::mem::take(&mut log.open_warning);
    // Answers for the automatic UI tests are not messages.
    if text.trim().is_empty() || text.starts_with("UISTATE ") {
        return;
    }
    if log.lines.len() >= KEEP {
        log.lines.pop_front();
    }
    let id = NEWEST.fetch_add(1, Ordering::Relaxed) + 1;
    log.lines.push_back(Line { id, ms: crate::time::uptime_ms(), warning: marked || is_warning(&text), area: area_of(&text), text: String::from(text.trim_end()) });
}

/// Id of the newest line (changes whenever a line is added).
pub fn newest() -> u64 {
    NEWEST.load(Ordering::Relaxed)
}

/// The kept lines `keep` accepts, oldest first.
pub fn lines(keep: impl Fn(&Line) -> bool) -> Vec<Line> {
    without_interrupts(|| LOG.lock().lines.iter().filter(|l| keep(l)).cloned().collect())
}

pub fn clear() {
    without_interrupts(|| LOG.lock().lines.clear());
}

/// Clock time (HH:MM:SS) of a line stamped `ms`, given the seconds since midnight now.
pub fn clock_text(ms: u64, today: Option<u32>) -> String {
    let ago = crate::time::uptime_ms().saturating_sub(ms) / 1000;
    match today {
        Some(s) => {
            let t = (s as i64 - ago as i64).rem_euclid(86_400);
            alloc::format!("{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
        }
        None => alloc::format!("+{} s", ms / 1000),
    }
}

/// The lines as text, one per row (Copy, Save, `dmesg`).
pub fn text(list: &[Line]) -> String {
    let today = crate::time::seconds_today();
    let mut out = String::new();
    for l in list {
        out.push_str(&alloc::format!("{}  {:<8} {}{}\n", clock_text(l.ms, today), l.area.name(), if l.warning { "! " } else { "" }, l.text));
    }
    out
}
