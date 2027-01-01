//! Letting the processor sleep longer, which is most of what an idle tablet's battery goes
//! to: every wake-up costs energy, however little there is to do.
//!
//! Nobody touches the Surface and little goes on: it is quiet (`look`). The system's own
//! regular looks at its devices then come at the same moments instead of each at its own,
//! and processors with nothing to do stop ticking 250 times a second (sched.rs, `QUIET`).
//! The first touch, key or pointer movement ends that at once. While the Surface sleeps it is
//! always quiet.
//!
//! Programs nobody sees rest too (`look_at_programs`), also while the Surface is in use: a
//! wait of theirs that ends by its time limit ends at a moment shared with all the others
//! (`doze`), as Android does for apps in the background. What they wait for still wakes
//! them at once, and so does coming back on screen.

use crate::{desktop, sched, smp, time};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use spin::Mutex;
use x86_64::instructions::interrupts;

/// Quiet begins after this long without a touch, key or pointer movement.
const QUIET_AFTER_S: u64 = 3;
/// ... with the processors busy for less than this part of their time (percent),
const QUIET_BUSY: u64 = 12;
/// ... and fewer packets a second than this.
const QUIET_PACKETS: u64 = 40;

/// About once a second: is it quiet, and which programs may rest?
pub fn look() {
    desktop::note_seen();
    look_at_programs();
    static TIME: AtomicU64 = AtomicU64::new(0);
    static IDLE: AtomicU64 = AtomicU64::new(0);
    static PACKETS: AtomicU64 = AtomicU64::new(0);
    let sum = |f: fn(&sched::CpuStats) -> &AtomicU64| (0..smp::online().min(smp::MAX_CPUS)).map(|c| f(&sched::STATS[c]).load(Ordering::Relaxed)).sum::<u64>();
    let since = |was: &AtomicU64, now: u64| now.saturating_sub(was.swap(now, Ordering::Relaxed));
    let (ran, idle) = (since(&TIME, sum(|s| &s.time)), since(&IDLE, sum(|s| &s.idle_time)));
    let packets = since(&PACKETS, crate::inet::packets() + crate::net::FRAMES_IN.load(Ordering::Relaxed));
    let busy = ran.saturating_sub(idle) * 100 / ran.max(1);
    BUSY.store(busy, Ordering::Relaxed);
    let little = busy < QUIET_BUSY && packets < QUIET_PACKETS && !crate::sound::heard();
    let quiet = (crate::power::asleep() || little) && crate::idle::idle_secs() >= QUIET_AFTER_S;
    sched::set_quiet(quiet);
    // (Somebody may have touched it while this looked.)
    if quiet && crate::idle::idle_secs() < QUIET_AFTER_S {
        sched::set_quiet(false);
    }
}

/// Percent of their time the processors were busy at the last look.
static BUSY: AtomicU64 = AtomicU64::new(0);

/// A program rests this long after it left the screen,
const REST_AFTER_MS: u64 = 10_000;
/// ... while it needs less of one processor than this (percent),
const REST_BUSY: u64 = 3;
/// ... with its waits ending at multiples of this;
const BEAT_MS: u64 = 256;
/// after this long, or in Low Power Mode, of this.
const LONG_AFTER_MS: u64 = 300_000;
const LONG_BEAT_MS: u64 = 1024;

/// A program nobody sees.
struct Unseen {
    pid: u64,
    since: u64,
    /// Processor time it had used at the last look, and at how many looks in a row it had
    /// used little.
    used: u64,
    calm: u32,
}

static UNSEEN: Mutex<Vec<Unseen>> = Mutex::new(Vec::new());
/// Programs that rest, and their beat (ms).
static RESTING: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());
static ANY_REST: AtomicBool = AtomicBool::new(false);

fn look_at_programs() {
    let (now, ticks) = (time::uptime_ms(), time::rdtsc());
    static LAST: AtomicU64 = AtomicU64::new(0);
    let gone_by = ticks.saturating_sub(LAST.swap(ticks, Ordering::Relaxed)).max(1);
    let hidden = desktop::hidden_programs();
    let mut unseen = UNSEEN.lock();
    unseen.retain(|u| hidden.contains(&u.pid));
    let mut rest = Vec::new();
    for pid in hidden {
        let used = crate::user::cycles(pid);
        let Some(u) = unseen.iter_mut().find(|u| u.pid == pid) else {
            unseen.push(Unseen { pid, since: now, used, calm: 0 });
            continue;
        };
        let little = used.saturating_sub(u.used) * 100 / gone_by < REST_BUSY;
        (u.used, u.calm) = (used, if little { u.calm + 1 } else { 0 });
        let away = now - u.since;
        if away >= REST_AFTER_MS && u.calm >= 3 {
            let long = away >= LONG_AFTER_MS || crate::idle::low_power() || crate::power::asleep();
            rest.push((pid, if long { LONG_BEAT_MS } else { BEAT_MS }));
        }
    }
    interrupts::without_interrupts(|| {
        ANY_REST.store(!rest.is_empty(), Ordering::SeqCst);
        core::mem::swap(&mut *RESTING.lock(), &mut rest);
    });
}

/// The programs nobody sees, and for how long (ms): what memory is taken from (swap.rs).
pub fn unseen() -> Vec<(u64, u64)> {
    let now = time::uptime_ms();
    UNSEEN.lock().iter().map(|u| (u.pid, now.saturating_sub(u.since))).collect()
}

/// Another program comes on screen: none rests any more (those still unseen soon again).
pub fn wake_programs() {
    UNSEEN.lock().iter_mut().for_each(|u| u.calm = 0);
    let were = interrupts::without_interrupts(|| {
        ANY_REST.store(false, Ordering::SeqCst);
        core::mem::take(&mut *RESTING.lock())
    });
    for (pid, _) in were {
        crate::user::wake_lazy(pid);
    }
}

/// For a program's thread about to sleep up to `ms`: if the program rests, sleep that long
/// or longer, until its next beat. It may end sooner. False: it doesn't rest.
pub fn doze(ms: u64) -> bool {
    if !ANY_REST.load(Ordering::SeqCst) {
        return false;
    }
    let seen = sched::lazy_now();
    let pid = crate::user::current_pid();
    let beat = interrupts::without_interrupts(|| RESTING.lock().iter().find(|r| r.0 == pid).map(|r| r.1));
    beat.map(|beat| sched::sleep_shared(ms.min(LONG_BEAT_MS), beat, seen)).is_some()
}

/// `wakeups`: what wakes the processors, over `secs` seconds.
pub fn wakeups(secs: u64) -> String {
    let secs = secs.clamp(1, 60);
    let ends = || (0..smp::online()).map(|c| sched::STATS[c].wakes.load(Ordering::Relaxed)).collect::<Vec<_>>();
    let (a, was) = (ends(), sched::threads().0);
    sched::sleep_ms(secs * 1000);
    let (b, now) = (ends(), sched::threads().0);
    let per: Vec<u64> = a.iter().zip(&b).map(|(a, b)| (b - a) / secs).collect();
    let mut t = format!("{}, processors {}% busy and woken {} times a second ({per:?}); threads started most often:", if sched::quiet() { "quiet" } else { "in use" }, BUSY.load(Ordering::Relaxed), per.iter().sum::<u64>());
    let mut rows: Vec<(u64, String)> = now
        .iter()
        .map(|n| {
            let before = was.iter().find(|w| w.id == n.id).map_or(0, |w| w.runs);
            ((n.runs - before) * 10 / secs, format!("{} {}{}", n.id, n.name, if n.cr3 != 0 { " (program)" } else { "" }))
        })
        .collect();
    let resting = interrupts::without_interrupts(|| RESTING.lock().clone());
    for (pid, beat) in resting {
        t += &format!("\n  program {pid} rests (looks every {beat} ms)");
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0));
    for (n, name) in rows.iter().filter(|r| r.0 > 0).take(30) {
        t += &format!("\n  {:>5}.{}/s  {name}", n / 10, n % 10);
    }
    t
}
