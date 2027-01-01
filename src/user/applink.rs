//! What ties one of Zarus OS's own programs (DRAW.EXE, EDITOR.EXE, PLAYER.EXE) to the desktop: its
//! events, its pictures, and text and files going in and out of its memory. Each has a
//! `Link` of its own (in src/progwin.rs), and only the program started for it may use it.
//!
//! Unlike gui.rs's events, finger moves are never merged: a stroke needs every point.

use super::win32::arg;
use super::{Frame, current_pid, end_if_killed, read_user, write_user};
use crate::desktop::progwin::ProgWin;
use crate::{sched, time};
use alloc::collections::VecDeque;
use alloc::string::String;
use core::sync::atomic::{AtomicU64, Ordering};
use spin::Mutex;
use x86_64::instructions::interrupts;

pub use lzapp::PIECE;
pub use lzapp::event::*;

pub struct Link {
    /// The program (its process, which is also its only thread); 0: not running.
    pid: AtomicU64,
    queue: Mutex<VecDeque<Event>>,
    /// When the last event came (uptime ms).
    last: AtomicU64,
    /// Time from a finger's event to its paint being on the screen (us): total, count, worst.
    lag: Mutex<(u64, u64, u64)>,
    /// The oldest finger event not on the screen yet (uptime us; 0: none).
    waiting: AtomicU64,
}

/// Events come faster than they are drawn: past this many, moves are dropped.
const QUEUE_MAX: usize = 1024;

impl Link {
    pub const fn new() -> Link {
        Link { pid: AtomicU64::new(0), queue: Mutex::new(VecDeque::new()), last: AtomicU64::new(0), lag: Mutex::new((0, 0, 0)), waiting: AtomicU64::new(0) }
    }

    pub fn pid(&self) -> u64 {
        self.pid.load(Ordering::Relaxed)
    }

    /// The desktop started program `pid` (0: it ended).
    pub fn set_pid(&self, pid: u64) {
        interrupts::without_interrupts(|| self.queue.lock().clear());
        self.waiting.store(0, Ordering::Relaxed);
        self.pid.store(pid, Ordering::Relaxed);
    }

    /// Program `pid` isn't ours any more. False: it already wasn't (somebody else is
    /// tidying up after it).
    pub fn release(&self, pid: u64) -> bool {
        let ours = self.pid.compare_exchange(pid, 0, Ordering::Relaxed, Ordering::Relaxed).is_ok();
        if ours {
            self.set_pid(0);
        }
        ours
    }

    /// Queue an event (`t` 0: it happened now).
    pub fn push(&self, mut e: Event) {
        let pid = self.pid();
        if pid == 0 {
            return;
        }
        let now = time::uptime_ms();
        if e.t == 0 {
            e.t = now;
        }
        interrupts::without_interrupts(|| {
            let mut q = self.queue.lock();
            if q.len() < QUEUE_MAX || e.kind != EV_MOVE {
                q.push_back(e);
            }
        });
        self.last.store(now, Ordering::Relaxed);
        if e.kind == EV_MOVE || e.kind == EV_DOWN {
            let _ = self.waiting.compare_exchange(0, time::uptime_us(), Ordering::Relaxed, Ordering::Relaxed);
        }
        sched::wake(pid);
    }

    /// A finger's lift waits to be taken.
    pub fn lift_waits(&self) -> bool {
        interrupts::without_interrupts(|| self.queue.lock().iter().any(|e| e.kind == EV_UP))
    }

    /// How long paint takes to follow the finger (then starts again).
    pub fn stats(&self, word: &str) -> String {
        let (total, n, worst) = interrupts::without_interrupts(|| core::mem::take(&mut *self.lag.lock()));
        if n == 0 {
            return alloc::format!("{word}: nothing painted yet");
        }
        alloc::format!("{word}: finger to screen {} us on average, worst {worst} us ({n} updates)", total / n)
    }

    /// A part of the picture reached the screen.
    fn shown(&self) {
        let since = self.waiting.swap(0, Ordering::Relaxed);
        if since != 0 {
            let us = time::uptime_us().saturating_sub(since);
            interrupts::without_interrupts(|| {
                let mut l = self.lag.lock();
                *l = (l.0 + us, l.1 + 1, l.2.max(us));
            });
        }
    }

    /// Is this system call from the program itself?
    pub fn ours(&self) -> bool {
        let p = self.pid();
        p != 0 && current_pid() == p
    }

    /// Lz...Event(*event (40 bytes), ms) -> 0/1: the next event, waiting up to `ms`.
    pub fn event(&self, f: &mut Frame) -> u64 {
        if !self.ours() {
            return 0;
        }
        let (out, ms) = (arg(f, 0), arg(f, 1) as u32 as u64);
        let start = time::uptime_ms();
        loop {
            if let Some(e) = interrupts::without_interrupts(|| self.queue.lock().pop_front()) {
                let mut b = [0u8; SIZE];
                for (k, v) in [e.kind, e.slot, e.x as u32, e.y as u32, e.a as u32, e.b as u32].into_iter().enumerate() {
                    b[k * 4..k * 4 + 4].copy_from_slice(&v.to_le_bytes());
                }
                b[24..32].copy_from_slice(&e.t.to_le_bytes());
                return write_user(out, &b) as u64;
            }
            let now = time::uptime_ms();
            if now - start >= ms {
                return 0;
            }
            end_if_killed();
            // `push` wakes us at once. An event that came just between the look and the
            // sleep waits for the sleep's end: short while a finger may be busy.
            if crate::resting::doze(ms - (now - start)) {
                continue;
            }
            let busy = now.saturating_sub(self.last.load(Ordering::Relaxed)) < 1000;
            sched::sleep_ms((ms - (now - start)).min(if busy { 4 } else { 250 }));
        }
    }
}

/// Lz...Present(surface, x|y, w|h): this part of the program's picture changed.
pub fn present(p: &'static ProgWin, f: &mut Frame) -> u64 {
    if !p.link.ours() {
        return 0;
    }
    let (id, at, size) = (arg(f, 0), arg(f, 1), arg(f, 2));
    let lo = |v: u64| v as u32 as usize;
    if p.present(id, lo(at), (at >> 32) as usize, lo(size), (size >> 32) as usize) {
        p.link.shown();
    }
    1
}

/// Largest file a program may save or open (it holds it in its own memory).
pub const SAVE_MAX: usize = 512 << 20;

/// All of the `len` bytes the program has at `at` are its own to read.
pub fn readable(at: u64, len: usize) -> bool {
    (0..len).step_by(PIECE).all(|o| at.checked_add(o as u64).is_some_and(|a| read_user(a, PIECE.min(len - o) as u64).is_some()))
}

/// Copies bytes from `at` in the program: `piece(from, out)`, for writing a file.
pub fn piece(at: u64) -> impl Fn(usize, &mut [u8]) {
    move |from, out| {
        if let Some(b) = read_user(at + from as u64, out.len() as u64) {
            out.copy_from_slice(&b);
        }
    }
}

pub fn user_text(at: u64, len: u64) -> String {
    read_user(at, len.min(1 << 20)).map_or(String::new(), |b| String::from_utf8_lossy(&b).into_owned())
}

/// Give text back in the program's buffer; returns its length.
pub fn answer(at: u64, room: u64, t: &str) -> u64 {
    let b = &t.as_bytes()[..t.len().min(room as usize)];
    if write_user(at, b) { b.len() as u64 } else { 0 }
}
