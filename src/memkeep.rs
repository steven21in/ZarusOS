//! Which apps to close when memory runs low, as Android does: the one nobody has looked at
//! for the longest time first, one at a time, and only once taking back unused DLLs and
//! moving what Windows programs don't use to the swap file (swap.rs) wasn't enough.
//!
//! An app closed so stays open for the person: Zarus OS's own programs start again where
//! they were when they are shown (progwin.rs, `put_away`), and the browser keeps its tabs.
//! One with unsaved work, sound, a file being saved or a question open is never closed, nor
//! one on screen. Other Windows programs can't say whether they have unsaved work, so they
//! stay too, and the person is told when only they are left.

use crate::memory::paging;
use crate::{desktop, sched, time};
use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicU64, Ordering};

/// Not worth closing for less.
const LEAST: u64 = 16 << 20;
/// Nor right after it was used.
const JUST_USED_MS: u64 = 60_000;
/// The browser closes the tabs nobody sees itself when memory is low (apps/engine/guard.c):
/// it is closed as a whole only when none of them ended for this long.
const TABS_FIRST_MS: u64 = 20_000;
/// The person is told this often at most that memory runs out.
const TELL_EVERY_MS: u64 = 600_000;

fn may_close(c: &desktop::Closable, how: How) -> bool {
    let worth = c.mem >= LEAST && c.away >= JUST_USED_MS;
    c.needed.is_none() && (how == How::Asked || worth && (c.helpers == 0 || !tabs_end(c.helpers) || how == How::Urgent))
}

/// Why an app is to close.
#[derive(Clone, Copy, PartialEq)]
enum How {
    Short,
    /// Hardly any memory is left: no waiting for the browser's tabs.
    Urgent,
    /// `mem close`: also a small one, or one just used.
    Asked,
}

/// Does the browser still make room by itself? Asked at every look while memory is short.
fn tabs_end(helpers: usize) -> bool {
    static HELPERS: AtomicU64 = AtomicU64::new(0);
    static SINCE: AtomicU64 = AtomicU64::new(0);
    static ASKED: AtomicU64 = AtomicU64::new(0);
    let now = time::uptime_ms();
    let fresh = now.saturating_sub(ASKED.swap(now, Ordering::Relaxed)) > TABS_FIRST_MS / 2;
    if fresh || (helpers as u64) < HELPERS.load(Ordering::Relaxed) {
        SINCE.store(now, Ordering::Relaxed);
    }
    HELPERS.store(helpers as u64, Ordering::Relaxed);
    now - SINCE.load(Ordering::Relaxed) < TABS_FIRST_MS
}

fn next(how: How, not: &str) -> Option<desktop::Closable> {
    desktop::closable().into_iter().find(|c| c.title != not && may_close(c, how))
}

/// Close one app, if one can be: its name, and the memory it used.
fn close_one(how: How) -> Option<(&'static str, u64)> {
    // (One that has to stay after all isn't asked again this time.)
    let mut c = next(how, "")?;
    if !desktop::close_for_memory(&c) {
        c = next(how, c.title)?;
        if !desktop::close_for_memory(&c) {
            return None;
        }
    }
    crate::println!("memory: closed {} for its {} MiB, last seen {} s ago", c.title, c.mem >> 20, c.away / 1000);
    Some((c.title, c.mem))
}

/// Memory is still short after swap.rs did what it can: `low` bytes should be free.
pub fn look(low: u64) {
    static TOLD: AtomicU64 = AtomicU64::new(0);
    let free = paging::free_bytes();
    if free >= low / 2 {
        return;
    }
    if crate::nt::live::forget_web_files() > LEAST / 2 {
        return;
    }
    if close_one(if free < low / 4 { How::Urgent } else { How::Short }).is_some() {
        // Its memory comes back in a moment: the next one only if that isn't enough.
        let until = time::uptime_ms() + 3000;
        while paging::free_bytes() < free + LEAST / 2 && time::uptime_ms() < until {
            sched::sleep_ms(100);
        }
        return;
    }
    let told = TOLD.load(Ordering::Relaxed);
    if free < low / 4 && (told == 0 || time::uptime_ms() - told > TELL_EVERY_MS) {
        TOLD.store(time::uptime_ms(), Ordering::Relaxed);
        if let Some(p) = crate::user::processes().into_iter().max_by_key(|p| p.mem) {
            desktop::notify(None, "Memory is almost full", &format!("{} uses the most, {} MB. Save your work and close what you don't need.", p.name, p.mem >> 20));
        }
    }
}

/// `mem apps`: the apps in the order they would be closed in, and why others stay.
/// `mem close`: close the first one now, as when memory is short.
pub fn command(word: &str) -> String {
    if word == "close" {
        return match close_one(How::Asked) {
            Some((name, mem)) => format!("closed {name} for its {} MiB", mem >> 20),
            None => String::from("no app can be closed"),
        };
    }
    let all = desktop::closable();
    if all.is_empty() {
        return String::from("no app with a program of its own is open");
    }
    let mut t = String::new();
    for c in all {
        t += &format!("{}: {} MiB, seen {} s ago, {}\n", c.title, c.mem >> 20, c.away / 1000, c.needed.unwrap_or("can be closed"));
    }
    t.pop();
    t
}
