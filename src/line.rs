//! Waiting one's turn, asleep: for things that one thread has for milliseconds (USB, a
//! change to a disk's FAT). Waiting by `yield_now` kept every processor busy for as long as
//! the stick took: a browser of five processes on a system started from a USB stick used all
//! four of them for minutes.

use crate::{sched, time};
use alloc::vec::Vec;
use spin::Mutex;
use x86_64::instructions::interrupts;

/// Those waiting, first come first: (thread, when it last looked in ms).
pub struct Line(Mutex<Vec<(u64, u64)>>);

/// A waiter looks at least this often, whether woken or not.
const LOOK_MS: u64 = 20;
/// One that hasn't looked for this long is gone (its program was ended), or the system slept.
const GONE_MS: u64 = 500;

impl Line {
    pub const fn new() -> Line {
        Line(Mutex::new(Vec::new()))
    }

    /// Does nobody wait before `me`?
    fn first(&self, me: u64) -> bool {
        interrupts::without_interrupts(|| {
            let mut l = self.0.lock();
            let now = time::uptime_ms();
            while l.first().is_some_and(|f| f.0 != me && now.saturating_sub(f.1) > GONE_MS) {
                l.remove(0);
            }
            l.first().is_none_or(|f| f.0 == me)
        })
    }

    fn stand(&self, me: u64) {
        interrupts::without_interrupts(|| {
            let mut l = self.0.lock();
            let now = time::uptime_ms();
            match l.iter_mut().find(|w| w.0 == me) {
                Some(w) => w.1 = now,
                None => l.push((me, now)),
            }
        });
    }

    fn leave(&self, me: u64) {
        interrupts::without_interrupts(|| self.0.lock().retain(|w| w.0 != me));
    }

    /// Try until `take` gives something, in turn with the others. None: `stop` said so.
    /// Call `next` once what was taken is free again. (With interrupts off nobody can sleep:
    /// it then tries without a pause, and before the others.)
    pub fn wait<T>(&self, mut take: impl FnMut() -> Option<T>, stop: impl Fn() -> bool) -> Option<T> {
        if !interrupts::are_enabled() {
            loop {
                if stop() {
                    return None;
                }
                if let Some(t) = take() {
                    sched::held(true);
                    return Some(t);
                }
                core::hint::spin_loop();
            }
        }
        let me = sched::current_id();
        sched::held(true);
        let mut standing = false;
        loop {
            if stop() {
                self.leave(me);
                sched::held(false);
                self.wake(); // (it may have been woken for its turn)
                return None;
            }
            if self.first(me) {
                if let Some(t) = take() {
                    if standing {
                        self.leave(me);
                    }
                    return Some(t);
                }
            }
            // Once more after standing in line: whoever had it may have let go of it
            // before seeing anybody there to wake.
            if standing {
                sched::sleep_ms(LOOK_MS);
            }
            self.stand(me);
            standing = true;
        }
    }

    /// The calling thread has let go of what it took: the first in line gets it.
    pub fn next(&self) {
        sched::held(false);
        self.wake();
    }

    fn wake(&self) {
        let first = interrupts::without_interrupts(|| self.0.lock().first().map(|w| w.0));
        if let Some(id) = first {
            sched::wake(id);
        }
    }
}
