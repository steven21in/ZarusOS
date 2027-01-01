//! Waiting in NT system calls. A thread that waits for objects says which ones by key;
//! whoever changes an object calls `signal` with its key, which wakes just the threads
//! waiting for it. Chromium's processes have 150 and more waiting threads: when each of
//! them looked at its objects at every timer tick, that alone kept the processors busy.
//!
//! Requests that finish later (pipe reads, sockets) are moved on by a waiting thread of
//! the program that made them: `poke` wakes one of them for that. While a program has
//! socket requests, one of its waiting threads (the poller) is woken for what comes from
//! the network, and looks now and then for what else can end them (a time limit).

use super::*;
use core::sync::atomic::{AtomicU64, Ordering};

/// The longest a thread sleeps without looking again (should a wake be missing).
const LONGEST_MS: u64 = 250;

pub type Key = usize;

/// The low bits tell the kinds apart (objects behind an Arc are at least 8-aligned).
pub fn alert_key(tid: u64) -> Key {
    (tid as usize) << 3 | 1
}
pub fn port_key(id: u64) -> Key {
    (id as usize) << 3 | 2
}
pub fn thread_key(tid: u64) -> Key {
    (tid as usize) << 3 | 3
}
pub fn pipe_key(id: u64) -> Key {
    (id as usize) << 3 | 4
}
pub fn process_key(pid: u64) -> Key {
    (pid as usize) << 3 | 5
}
/// A thread of program `pid` began to wait in NtWaitForKeyedEvent.
pub fn keyed_key(pid: u64) -> Key {
    (pid as usize) << 3 | 6
}
pub fn sync_key(s: &SyncRef) -> Key {
    alloc::sync::Arc::as_ptr(s) as *const () as usize
}

struct Entry {
    tid: u64,
    pid: u64,
    keys: Vec<Key>,
    /// Something happened since it last looked.
    woken: bool,
    /// It looks after the program's socket requests while it sleeps.
    poller: bool,
}

static WAITING: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
/// Waits that ended only because the longest sleep was over: a missing `signal`.
pub static LATE: AtomicU64 = AtomicU64::new(0);

fn with_waiting<R>(f: impl FnOnce(&mut Vec<Entry>) -> R) -> R {
    interrupts::without_interrupts(|| f(&mut WAITING.lock()))
}

/// The calling thread, waiting. Make it before the first look at the objects, so that
/// nothing that happens after that look is missed.
pub struct Waiter {
    tid: u64,
    pid: u64,
    /// The last sleep went on for as long as it may, with nobody waking it.
    unwoken: bool,
}

impl Waiter {
    pub fn new(keys: Vec<Key>) -> Self {
        let (tid, pid) = (crate::sched::current_id(), crate::user::current_pid());
        with_waiting(|w| w.push(Entry { tid, pid, keys, woken: false, poller: false }));
        Waiter { tid, pid, unwoken: false }
    }

    /// Sleep until something it waits for happens, or for `left` ms (None: no limit).
    /// It may return sooner: look again.
    pub fn sleep(&mut self, left: Option<u64>) {
        let sockets = afd::has_pending(self.pid);
        let poller = with_waiting(|w| {
            let taken = w.iter().any(|e| e.pid == self.pid && e.poller);
            let e = w.iter_mut().find(|e| e.tid == self.tid)?;
            if core::mem::take(&mut e.woken) {
                return None;
            }
            e.poller = sockets && !taken;
            Some(e.poller)
        });
        self.unwoken = false;
        let Some(poller) = poller else { return };
        // (`poke_sockets` wakes the poller when something came for it.)
        let rested = crate::resting::doze(if poller { 1 } else { left.unwrap_or(u64::MAX) });
        let limit = left.unwrap_or(LONGEST_MS).min(LONGEST_MS);
        let ms = if rested { 0 } else if poller { limit.min(afd::LOOK_MS) } else { limit };
        // (Its own time limit is kept to the millisecond: Chromium times its pictures by it.)
        if rested {
            // It slept already.
        } else if !poller && left == Some(ms) {
            crate::sched::sleep_exact(ms);
        } else {
            crate::sched::sleep_ms(ms);
        }
        with_waiting(|w| {
            if let Some(e) = w.iter_mut().find(|e| e.tid == self.tid) {
                self.unwoken = !core::mem::take(&mut e.woken) && ms == LONGEST_MS;
                e.poller = false;
            }
        });
    }

    /// The wait is over because what it waited for happened.
    pub fn done(self) {
        // (A wake that came after the sleep, while it was looking again, is none too late.)
        let woken = with_waiting(|w| w.iter().any(|e| e.tid == self.tid && e.woken));
        if self.unwoken && !woken {
            LATE.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        forget(self.tid);
    }
}

/// Thread `tid` waits no more (or ended while waiting).
pub fn forget(tid: u64) {
    let pid = with_waiting(|w| w.iter().position(|e| e.tid == tid).map(|i| w.swap_remove(i).pid));
    // It may have been the one looking after the program's sockets.
    if let Some(pid) = pid.filter(|&p| afd::has_pending(p)) {
        poke(pid);
    }
}

/// The object with this key changed: wake who waits for it.
pub fn signal(key: Key) {
    wake(|e| e.keys.contains(&key), usize::MAX);
}

/// Program `pid` has a request that may go on now: wake one waiting thread for it. (A
/// thread that isn't waiting looks before it next sleeps.)
pub fn poke(pid: u64) {
    wake(|e| e.pid == pid && !e.woken, 1);
}

/// `poke`, best the thread that waits for completion port `port`: it is the one that wants
/// what comes of it, and wakes only once.
pub fn poke_port(pid: u64, port: Option<u64>) {
    let key = port.map(port_key);
    let found = key.is_some_and(|key| with_waiting(|w| w.iter().any(|e| e.pid == pid && !e.woken && e.keys.contains(&key))));
    if found {
        wake(|e| e.pid == pid && !e.woken && key.is_some_and(|k| e.keys.contains(&k)), 1);
    } else {
        poke(pid);
    }
}

/// Something came from the network: the threads that look after socket requests look now
/// instead of at their next tick.
pub fn poke_sockets() {
    afd::ARRIVALS.fetch_add(1, Ordering::SeqCst);
    wake(|e| e.poller, usize::MAX);
}

/// Wake every waiting thread of program `pid` (it is being ended).
pub fn wake_process(pid: u64) {
    wake(|e| e.pid == pid, usize::MAX);
}

/// Wake thread `tid` if it waits (it is being ended).
pub fn wake_thread(tid: u64) {
    wake(|e| e.tid == tid, 1);
}

fn wake(mut which: impl FnMut(&Entry) -> bool, most: usize) {
    let mut left = most;
    with_waiting(|w| {
        for e in w.iter_mut() {
            if left > 0 && which(e) {
                e.woken = true;
                crate::sched::wake(e.tid);
                left -= 1;
            }
        }
    });
}
