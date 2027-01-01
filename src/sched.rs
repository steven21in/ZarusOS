//! Preemptive round-robin scheduler for kernel threads, shared by all CPU cores.
//!
//! Each CPU's APIC timer fires 250 times a second. The interrupt entry code (see
//! interrupts.rs) pushes every register plus the SSE state onto the current thread's
//! stack and calls `schedule` with that stack pointer. We park the current thread,
//! pick the next one and return *its* saved stack pointer; the entry code then pops
//! that thread's registers and `iretq`s into it. A thread switch is just a stack switch.

use crate::memory::paging::{self, Stack};
use crate::smp::{self, MAX_CPUS};
use crate::{apic, time};
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use spin::Mutex;
use x86_64::instructions::interrupts;

pub const YIELD_VECTOR: u8 = 0x81;
const STACK_SIZE: u64 = 64 * 1024;
const MAX_THREADS: usize = 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Ready,
    Sleeping(u64),
    Dead,
}

pub struct Thread {
    id: u64,
    rsp: u64,
    stack: Option<Stack>,
    state: State,
    idle: bool,
    /// For a thread running an app: its address space (PML4), the kernel stack top the
    /// CPU switches to when the app is interrupted, and its GS base (Windows apps find
    /// their thread block through GS). All 0 for kernel threads.
    cr3: u64,
    rsp0: u64,
    gs_base: u64,
    /// The program's shadow tables (gates.rs), if it has any.
    shadow: u64,
    /// What the thread does, for Activity Monitor (the file that started it until
    /// `set_name` gives a better one).
    name: &'static str,
    /// What a Windows program calls it ("" if it doesn't say).
    title: &'static str,
    /// Line of the `spawn` call that started it.
    line: u32,
    /// Time stamp counter ticks spent running, and when it last started running.
    run_tsc: u64,
    since: u64,
    /// How often it started running (`wakeups`).
    runs: u64,
    /// Asleep until its deadline to the millisecond, not to the next timer tick (`sleep_exact`).
    exact: bool,
    /// Asleep in `sleep_lazy` or `sleep_shared` (`lazy_now` before it decided to), which
    /// `wake_lazy` ends; else 0.
    lazy: u64,
    /// How soon it gets its turn when something wakes it, and since when it waits for one,
    /// moved by that (`enqueue`).
    rank: Rank,
    turn: u64,
    /// It has, or waits for, something the disk needs (`held`), also while it sleeps.
    held: u32,
}

/// One thread as Activity Monitor sees it.
#[derive(Clone, Copy)]
pub struct ThreadInfo {
    pub id: u64,
    pub name: &'static str,
    /// What a Windows program calls it ("" if it doesn't say).
    pub title: &'static str,
    pub rank: Rank,
    /// Line of the `spawn` call that started it (0 if named).
    pub line: u32,
    /// Time stamp counter ticks spent running so far.
    pub run_tsc: u64,
    /// How often it started running so far.
    pub runs: u64,
    /// The program it belongs to (its address space; 0: the system's own).
    pub cr3: u64,
    /// 0 ready (waiting for a processor), 1 running, 2 sleeping.
    pub state: u8,
}

struct Cpu {
    current: Option<Box<Thread>>,
    idle: Option<Box<Thread>>,
    /// A thread that exited on this CPU. Its stack was still in use while we switched
    /// away from it, so it is only handed to the reaper on the next switch.
    just_died: Option<Box<Thread>>,
}

/// How urgent a thread is. It counts most when something wakes the thread. One that used up
/// its time slice has little lead left, and none when it gave the slice away: so an urgent
/// thread that spins on something can't keep out the one it waits for.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Rank {
    /// Sound: a few milliseconds late are heard.
    Sound,
    /// Pictures, touch, the system's own threads.
    Soon,
    Normal,
    /// Work nobody waits for.
    Later,
}

/// Whether ranks count (`threads ranks off`: everyone in one line, to compare).
pub static RANKS: AtomicBool = AtomicBool::new(true);

/// Put a thread in line. Its turn comes by the time it has waited, with a start (or a delay)
/// by its rank: so the busiest processors still get round to everyone. `woken`: something
/// woke it, or `slice`: its time slice is used up.
fn enqueue(q: &mut Queues, mut t: Box<Thread>, woken: bool, slice: bool) {
    let ms = time::tsc_per_ms();
    let now = time::rdtsc();
    t.turn = match t.rank {
        _ if !RANKS.load(Ordering::Relaxed) => now,
        Rank::Sound if woken => now.saturating_sub(100 * ms),
        Rank::Soon if woken => now.saturating_sub(12 * ms),
        // Two time slices for one of the others'.
        Rank::Soon if slice => now.saturating_sub(8 * ms),
        Rank::Later => now + 16 * ms,
        _ => now,
    };
    t.since = now;
    q.ready.push_back(t);
}

/// The longest wait for a processor since `busiest` was last called, by `Rank` (ticks).
static WAITED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

struct Queues {
    ready: VecDeque<Box<Thread>>,
    sleeping: Vec<Box<Thread>>,
    zombies: Vec<Box<Thread>>,
    /// Threads woken (`wake`) just before they went to sleep: they don't.
    early: Vec<u64>,
    /// When the next thread in `sleep_exact` is due (u64::MAX: none), and the deadline an
    /// idle CPU has set its timer for.
    due: u64,
    armed: u64,
    /// The CPU whose timer that is.
    armer: usize,
}

#[derive(Default)]
pub struct CpuStats {
    /// Time counted so far, and the part it had nothing to do (time stamp counter).
    pub time: AtomicU64,
    pub idle_time: AtomicU64,
    pub switches: AtomicU64,
    /// How often it was woken from its idle state (each time costs power).
    pub wakes: AtomicU64,
}

static CPUS: [Mutex<Cpu>; MAX_CPUS] =
    [const { Mutex::new(Cpu { current: None, idle: None, just_died: None }) }; MAX_CPUS];
// Interrupt handlers must never allocate (the heap lock may be held by the thread they
// interrupted), so the queues get all their capacity up front.
static QUEUES: Mutex<Option<Queues>> = Mutex::new(None);
pub static STATS: [CpuStats; MAX_CPUS] = [const {
    CpuStats { time: AtomicU64::new(0), idle_time: AtomicU64::new(0), switches: AtomicU64::new(0), wakes: AtomicU64::new(0) }
}; MAX_CPUS];
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
pub static ALIVE: AtomicUsize = AtomicUsize::new(0);
pub static FINISHED: AtomicUsize = AtomicUsize::new(0);

pub fn init() {
    *QUEUES.lock() = Some(Queues {
        ready: VecDeque::with_capacity(MAX_THREADS),
        sleeping: Vec::with_capacity(MAX_THREADS),
        zombies: Vec::with_capacity(MAX_THREADS),
        early: Vec::with_capacity(MAX_THREADS),
        due: u64::MAX,
        armed: 0,
        armer: 0,
    });
}

/// Turn the code currently running on this CPU into its idle thread.
pub fn init_cpu(cpu: usize) {
    let idle = Box::new(Thread { id: 0, rsp: 0, stack: None, state: State::Ready, idle: true, cr3: 0, rsp0: 0, gs_base: 0, shadow: 0, name: "Idle", title: "", line: 0, run_tsc: 0, since: time::rdtsc(), runs: 0, exact: false, lazy: 0, rank: Rank::Soon, turn: 0, held: 0 });
    CPUS[cpu].lock().current = Some(idle);
}

/// CPUs with nothing to do: they are halted (or about to be) until an interrupt.
static IDLING: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
/// CPU `c` has nothing to do (freeze.rs).
pub fn idling(c: usize) -> bool {
    IDLING[c].load(Ordering::SeqCst)
}

/// Name and id of the thread on CPU `c`, if its lock is free (for a report of a freeze).
pub fn name_on(c: usize) -> Option<(&'static str, u64)> {
    let g = CPUS[c].try_lock()?;
    g.current.as_ref().map(|t| (if t.title.is_empty() { t.name } else { t.title }, t.id))
}

/// Per CPU: the second its speed was last looked at.
static SPEED_AT: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// Ticks a second of a processor with nothing to do while it is quiet. (Only in case: every
/// sleeping thread's time is kept by a timer of its own then.)
const QUIET_TICK_HZ: u64 = 2;
/// While the Surface sleeps, every thread sleeps until a multiple of this (ms).
const ASLEEP_BEAT_MS: u64 = 50;

/// Nobody uses the Surface and little goes on, or it sleeps (resting.rs decides): the
/// processors with nothing to do tick slowly and wake at the next sleeper's time instead, and the system's
/// own regular looks (`sleep_lazy`) are further apart and all at the same moments.
static QUIET: AtomicBool = AtomicBool::new(false);
/// Per CPU: its timer ticks slowly.
static SLOW: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];

/// How often `wake_lazy` was called, plus 1.
static LAZY: AtomicU64 = AtomicU64::new(1);

/// To be read before deciding on a `sleep_shared`, so that a `wake_lazy` after it counts.
pub fn lazy_now() -> u64 {
    LAZY.load(Ordering::SeqCst)
}

pub fn quiet() -> bool {
    QUIET.load(Ordering::SeqCst)
}

/// It is quiet from now on, or not any more: then every `sleep_lazy` ends at once.
pub fn set_quiet(on: bool) {
    if QUIET.swap(on, Ordering::SeqCst) && !on {
        wake_lazy(0);
    }
}

/// End the `sleep_lazy` of the system's threads (`cr3` 0), or the `sleep_shared` of the
/// program with that address space.
pub fn wake_lazy(cr3: u64) {
    interrupts::without_interrupts(|| {
        let mut guard = QUEUES.lock();
        LAZY.fetch_add(1, Ordering::SeqCst); // (for those about to lie down)
        let Some(q) = guard.as_mut() else { return };
        let mut i = 0;
        let mut any = false;
        while i < q.sleeping.len() {
            if q.sleeping[i].lazy != 0 && q.sleeping[i].cr3 == cr3 {
                let mut t = q.sleeping.swap_remove(i);
                t.state = State::Ready;
                t.lazy = 0;
                enqueue(q, t, true, false);
                any = true;
            } else {
                i += 1;
            }
        }
        drop(guard);
        if any {
            kick();
        }
    });
}

pub fn idle_loop() -> ! {
    loop {
        // Interrupts off from the look at the queue until the CPU is halted: a `kick`
        // in between stays pending and ends the halt at once.
        interrupts::disable();
        let c = smp::current();
        IDLING[c].store(true, Ordering::SeqCst);
        if work_waits() {
            IDLING[c].store(false, Ordering::SeqCst);
            interrupts::enable();
            yield_now();
            // (Back at once: another CPU is only just leaving that thread.)
            for _ in 0..100 {
                core::hint::spin_loop();
            }
            continue;
        }
        crate::power::idle();
        crate::freeze::alive(c);
        STATS[c].wakes.fetch_add(1, Ordering::Relaxed);
        IDLING[c].store(false, Ordering::SeqCst);
    }
}

/// For an idle CPU: is a thread ready? If not, its timer is set for the next thread in
/// `sleep_exact`, when that is due before the next tick.
fn work_waits() -> bool {
    let mut guard = QUEUES.lock();
    let Some(q) = guard.as_mut() else { return false };
    let frozen = crate::swap::FROZEN.load(Ordering::Relaxed);
    if q.ready.iter().any(|t| frozen == 0 || t.cr3 != frozen) {
        return true;
    }
    let c = smp::current();
    if quiet() && !SLOW[c].swap(true, Ordering::Relaxed) {
        apic::retune_timer(QUIET_TICK_HZ);
        if q.armer == c {
            q.armed = 0;
        }
    }
    if q.due != u64::MAX && q.due != q.armed {
        let left = q.due.saturating_sub(time::rdtsc());
        let tick = if SLOW[c].load(Ordering::Relaxed) { QUIET_TICK_HZ } else { apic::TIMER_HZ };
        if left < time::tsc_per_ms() * 1000 / tick {
            (q.armed, q.armer) = (q.due, c);
            apic::tick_after(left);
        }
    }
    false
}

/// A thread became ready: have an idle CPU take it now, not at its next timer tick (up
/// to 4 ms later, which a page in the browser met several times for every picture).
/// Call it with interrupts off, after the thread is in the queue.
fn kick() {
    let me = smp::current();
    if IDLING[me].load(Ordering::SeqCst) {
        return; // an interrupt handler on an idle CPU: it looks before it halts again
    }
    for (c, idle) in IDLING.iter().enumerate().take(smp::online().min(MAX_CPUS)) {
        if c != me && idle.load(Ordering::SeqCst) && idle.swap(false, Ordering::SeqCst) {
            smp::kick(c);
            return;
        }
    }
}

/// Per CPU: the thread (id) it is switching away from while still running on that
/// thread's stack; 0 otherwise. The thread is already in the queues then, but another
/// CPU that resumed it would overwrite the stack `schedule` is about to return on (a
/// jump into saved register contents: the whole system stopped, rarely). The entry code
/// clears it after changing stacks.
static LEAVING: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// What `schedule` tells the entry code (in rax and rdx).
#[repr(C)]
pub struct Switch {
    /// Stack pointer of the thread to resume.
    rsp: u64,
    /// Set to 0 once on that stack.
    leaving: *const AtomicU64,
}

/// Called from the timer and yield interrupt entry code with the saved stack pointer
/// of the interrupted thread.
pub extern "sysv64" fn schedule(rsp: u64, from_timer: bool) -> Switch {
    let c = smp::current();
    Switch { rsp: pick(c, rsp, from_timer), leaving: &LEAVING[c] }
}

/// Queue the current thread and choose the next one; returns its stack pointer.
fn pick(c: usize, rsp: u64, from_timer: bool) -> u64 {
    if from_timer {
        apic::eoi();
        crate::freeze::tick(c);
        crate::blackbox::tick(c);
        crate::safeupdate::tick();
        // A processor with nothing to do while it is quiet ticks slowly, so that it can stay
        // in deep sleep states longer.
        let slow = SLOW[c].load(Ordering::Relaxed) && quiet();
        SLOW[c].store(slow, Ordering::Relaxed);
        apic::retune_timer(if slow { QUIET_TICK_HZ } else { apic::TIMER_HZ });
    }
    // A thread in the middle of an allocation holds the heap's lock: let it finish
    // (memory/heap.rs).
    if from_timer && crate::memory::heap::IN_HEAP[c].load(Ordering::SeqCst) != 0 {
        return rsp;
    }
    let mut cpu = CPUS[c].lock();
    let Some(mut cur) = cpu.current.take() else { return rsp };
    IDLING[c].store(false, Ordering::SeqCst); // (what it runs next may not be the idle thread)
    if from_timer {
        if c == 0 || SLOW[0].load(Ordering::Relaxed) && cur.cr3 != 0 {
            crate::nt::kuser::tick();
        }
        crate::nt::prof::sample(cur.cr3, cur.id, rsp);
        let second = time::rdtsc() / (time::tsc_per_ms() * 1024);
        if SPEED_AT[c].swap(second, Ordering::Relaxed) != second {
            crate::power::note_speed(c);
        }
    }
    cur.rsp = rsp;
    let prev_id = cur.id;
    let now = time::rdtsc();
    let ran = now.saturating_sub(cur.since);
    cur.run_tsc += ran;
    STATS[c].time.fetch_add(ran, Ordering::Relaxed);
    if cur.idle {
        STATS[c].idle_time.fetch_add(ran, Ordering::Relaxed);
    }

    let mut guard = QUEUES.lock();
    let q = guard.as_mut().expect("scheduler not initialised");
    if let Some(dead) = cpu.just_died.take() {
        q.zombies.push(dead);
    }

    // (Not for another processor's timer: both would be set for every sleeper from then on.)
    if from_timer && q.armer == c {
        q.armed = 0;
    }
    q.due = u64::MAX;
    // While it is quiet the ticks are far apart, so every sleeper needs its own time kept.
    let quiet = QUIET.load(Ordering::SeqCst);
    let mut i = 0;
    while i < q.sleeping.len() {
        let until = if let State::Sleeping(t) = q.sleeping[i].state { t } else { 0 };
        if now >= until {
            let mut t = q.sleeping.swap_remove(i);
            t.state = State::Ready;
            enqueue(q, t, true, false);
        } else {
            if q.sleeping[i].exact || quiet {
                q.due = q.due.min(until);
            }
            i += 1;
        }
    }

    if cur.idle {
        // Only this CPU runs its idle thread.
        cpu.idle = Some(cur);
    } else {
        LEAVING[c].store(prev_id, Ordering::SeqCst);
        match cur.state {
            State::Ready => enqueue(q, cur, false, from_timer),
            State::Sleeping(until) => match q.early.iter().position(|&t| t == prev_id) {
                Some(i) => {
                    q.early.swap_remove(i);
                    cur.state = State::Ready;
                    enqueue(q, cur, true, false);
                }
                // It read the time to sleep before `wake_lazy`, and lay down after it.
                None if cur.lazy != 0 && cur.lazy != lazy_now() => {
                    cur.state = State::Ready;
                    enqueue(q, cur, true, false);
                }
                None => {
                    if cur.exact || quiet {
                        q.due = q.due.min(until);
                    }
                    q.sleeping.push(cur);
                }
            },
            State::Dead => {
                q.early.retain(|&t| t != prev_id);
                cpu.just_died = Some(cur);
            }
        }
    }

    // A program being moved out to swap (swap.rs) doesn't start until that's done.
    let frozen = crate::swap::FROZEN.load(Ordering::Relaxed);
    let mut first: Option<(u64, usize)> = None;
    for (i, t) in q.ready.iter().enumerate() {
        if first.is_some_and(|f| f.0 <= t.turn) || frozen != 0 && t.cr3 == frozen {
            continue;
        }
        // Not one another CPU is still stepping off (see LEAVING): next time.
        if !LEAVING.iter().enumerate().any(|(k, l)| k != c && l.load(Ordering::SeqCst) == t.id) {
            first = Some((t.turn, i));
        }
    }
    let mut next = first.and_then(|f| q.ready.remove(f.1)).unwrap_or_else(|| cpu.idle.take().expect("no idle thread"));
    next.lazy = 0;
    // More threads than this one are ready: for the idle CPUs. (The regular looks of a
    // quiet system are short: this one does them all, and the others stay asleep.)
    for _ in 0..q.ready.iter().filter(|t| t.lazy == 0).count().min(MAX_CPUS) {
        kick();
    }
    if !next.idle {
        WAITED[next.rank as usize].fetch_max(now.saturating_sub(next.since), Ordering::Relaxed);
    }
    next.since = now;
    if next.id != prev_id {
        next.runs += 1;
        STATS[c].switches.fetch_add(1, Ordering::Relaxed);
    }
    let rsp = next.rsp;
    if !next.idle && SLOW[c].swap(false, Ordering::Relaxed) {
        apic::retune_timer(apic::TIMER_HZ);
        if q.armer == c {
            q.armed = 0;
        }
    }
    if next.cr3 != 0 && quiet {
        crate::nt::kuser::tick(); // (its clock stood still between the ticks)
    }
    if next.cr3 != 0 {
        // An app thread: if its program is being ended, steer it into the kernel.
        crate::user::before_resume(next.id, rsp);
    }
    switch_address_space(c, next.cr3, next.rsp0, next.gs_base, next.shadow);
    cpu.current = Some(next);
    rsp
}

/// Load the address space (and kernel stack, GS base) a thread runs with.
fn switch_address_space(cpu: usize, cr3: u64, rsp0: u64, gs_base: u64, shadow: u64) {
    use x86_64::registers::control::{Cr3, Cr3Flags};
    use x86_64::structures::paging::PhysFrame;
    if rsp0 != 0 {
        crate::gdt::set_kernel_stack(cpu, crate::gates::switch(cpu, cr3, shadow, rsp0));
    }
    let want = if cr3 != 0 { cr3 } else { paging::pml4_phys() };
    LOADED[cpu].store(want, Ordering::Relaxed);
    if Cr3::read().0.start_address().as_u64() != want {
        // SAFETY: every address space shares the kernel's mappings.
        unsafe { Cr3::write(PhysFrame::containing_address(x86_64::PhysAddr::new(want)), Cr3Flags::empty()) };
    }
    if gs_base != 0 {
        // SAFETY: the kernel doesn't use GS; only apps do.
        unsafe { x86_64::registers::model_specific::Msr::new(0xC000_0101).write(gs_base) };
        // A 32-bit Windows program's thread (its 64-bit TEB is below 4 GiB): FS is its
        // 32-bit TEB, 0x2000 further on.
        crate::gdt::set_fs32_base((gs_base >> 32 == 0).then_some(gs_base as u32 + crate::nt::wow64::TEB32_OFFSET as u32));
    }
}

/// The address space each processor has loaded (CR3).
static LOADED: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// The address space processor `cpu` has loaded (CR3).
pub fn loaded_on(cpu: usize) -> u64 {
    LOADED.get(cpu).map_or(0, |l| l.load(Ordering::SeqCst))
}

/// Does any processor have address space `cr3` loaded right now?
pub fn loaded_anywhere(cr3: u64) -> bool {
    LOADED.iter().any(|l| l.load(Ordering::SeqCst) == cr3)
}

/// The calling thread has or waits for something the disk needs (`on`), or no longer: its
/// program isn't stopped then (`all_asleep`). Calls may be nested.
pub fn held(on: bool) {
    interrupts::without_interrupts(|| with_current(|t| t.held = if on { t.held + 1 } else { t.held.saturating_sub(1) }));
}

/// Is every thread of address space `cr3` asleep, with nothing the disk needs, and has no
/// processor it loaded?
pub fn all_asleep(cr3: u64) -> bool {
    interrupts::without_interrupts(|| {
        // (One leaving a processor is in the queues before the next is loaded there.)
        let g = QUEUES.lock();
        !loaded_anywhere(cr3) && g.as_ref().is_some_and(|q| q.ready.iter().all(|t| t.cr3 != cr3) && q.sleeping.iter().all(|t| t.cr3 != cr3 || t.held == 0))
    })
}

/// Time stamp counter ticks the calling thread has run so far.
pub fn current_run_tsc() -> u64 {
    interrupts::without_interrupts(|| {
        let now = time::rdtsc();
        with_current(|t| t.run_tsc + now.saturating_sub(t.since))
    })
}

/// Time stamp counter ticks the living threads of the program with page table `cr3` have
/// run so far.
pub fn run_tsc_of(cr3: u64) -> u64 {
    interrupts::without_interrupts(|| {
        let now = time::rdtsc();
        // (Processors before the queues, like `schedule`; one at a time.)
        let running: u64 = (0..smp::online().min(MAX_CPUS))
            .filter_map(|c| CPUS[c].lock().current.as_ref().filter(|t| t.cr3 == cr3).map(|t| t.run_tsc + now.saturating_sub(t.since)))
            .sum();
        let q = QUEUES.lock();
        let waiting: u64 = q.as_ref().map_or(0, |q| q.ready.iter().chain(q.sleeping.iter()).filter(|t| t.cr3 == cr3).map(|t| t.run_tsc).sum());
        running + waiting
    })
}

/// Id of the thread running this code.
pub fn current_id() -> u64 {
    interrupts::without_interrupts(|| with_current(|t| t.id))
}

/// Turn the calling thread into an app thread (or back, with zeros) and load its
/// address space right away.
pub fn set_user_context(cr3: u64, rsp0: u64, gs_base: u64) {
    interrupts::without_interrupts(|| {
        let shadow = if cr3 != 0 { paging::shadow_of(cr3) } else { 0 };
        with_current(|t| {
            t.shadow = shadow;
            if t.cr3 == 0 && cr3 != 0 && t.rank == Rank::Soon {
                t.rank = Rank::Normal; // a program's thread, until the program says otherwise
            }
            t.cr3 = cr3;
            t.rsp0 = rsp0;
            t.gs_base = gs_base;
        });
        switch_address_space(smp::current(), cr3, rsp0, gs_base, shadow);
    });
}

/// Name the calling thread (shown in Activity Monitor).
pub fn set_name(name: &'static str) {
    interrupts::without_interrupts(|| {
        with_current(|t| {
            t.name = name;
            t.line = 0;
        })
    });
}

/// The name a Windows program gives the calling thread (`busiest`, `threads`). Kept once
/// each, and only the first few hundred: programs name their threads after what they do.
pub fn set_title(title: &str) {
    static TITLES: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let title: String = title.chars().filter(|c| c.is_ascii_graphic()).take(32).collect();
    interrupts::without_interrupts(|| {
        let mut all = TITLES.lock();
        let known = all.iter().find(|t| **t == title).copied();
        let known = match known {
            Some(t) => t,
            None if all.len() < 300 => {
                all.push(String::leak(title));
                all[all.len() - 1]
            }
            None => return,
        };
        drop(all);
        with_current(|t| t.title = known);
    });
}

/// Set how urgent a thread is (`Rank`).
pub fn set_rank(id: u64, rank: Rank) {
    interrupts::without_interrupts(|| {
        // (It may move from a processor to the queues, or back, between two looks.)
        for _ in 0..3 {
            for cpu in CPUS.iter().take(smp::online().min(MAX_CPUS)) {
                if let Some(t) = cpu.lock().current.as_mut().filter(|t| t.id == id && !t.idle) {
                    t.rank = rank;
                    return;
                }
            }
            if let Some(q) = QUEUES.lock().as_mut()
                && let Some(t) = q.ready.iter_mut().chain(q.sleeping.iter_mut()).find(|t| t.id == id)
            {
                t.rank = rank;
                return;
            }
        }
    });
}

/// Which program threads used the processors most since the last call, and how much of them
/// was idle: "CrRendererMain 41%, ...; idle 63%" (a thread's share is of one processor).
pub fn busiest() -> String {
    static LAST: Mutex<(Vec<(u64, u64)>, u64, u64)> = Mutex::new((Vec::new(), 0, 0));
    let (list, now, idle) = threads();
    let seen = list.iter().map(|t| (t.id, t.run_tsc)).collect();
    let (old, then, idle_then) = interrupts::without_interrupts(|| core::mem::replace(&mut *LAST.lock(), (seen, now, idle)));
    let span = now.saturating_sub(then).max(1);
    let mut used: Vec<(u64, &ThreadInfo)> = list
        .iter()
        .map(|t| {
            let before = old.binary_search_by_key(&t.id, |o| o.0).map_or(0, |i| old[i].1);
            (t.run_tsc.saturating_sub(before) * 100 / span, t)
        })
        .filter(|u| u.0 >= 3)
        .collect();
    used.sort_by_key(|u| core::cmp::Reverse(u.0));
    let mut out = String::new();
    for (percent, t) in used.iter().take(8) {
        out += &alloc::format!("{} {percent}%, ", if t.title.is_empty() { t.name } else { t.title });
    }
    let idle = idle.saturating_sub(idle_then) * 100 / span / smp::online().clamp(1, MAX_CPUS) as u64;
    let [sound, soon, normal, later] = [0, 1, 2, 3].map(|r: usize| WAITED[r].swap(0, Ordering::Relaxed) / time::tsc_per_ms().max(1));
    out + &alloc::format!("processors {}% idle; longest wait for one: sound {sound} ms, urgent {soon}, others {normal}, later {later}", idle.min(100))
}

/// Every thread but the idle ones, for Activity Monitor. Also returns the time stamp
/// counter now and the ticks each processor spent idle, so callers can work out
/// percentages between two calls.
pub fn threads() -> (Vec<ThreadInfo>, u64, u64) {
    let mut out = Vec::with_capacity(MAX_THREADS + MAX_CPUS);
    let info = |t: &Thread, state: u8, now: u64| ThreadInfo {
        id: t.id,
        name: t.name,
        title: t.title,
        rank: t.rank,
        line: t.line,
        runs: t.runs,
        cr3: t.cr3,
        run_tsc: t.run_tsc + if state == 1 { now.saturating_sub(t.since) } else { 0 },
        state,
    };
    let mut idle = 0;
    let now = interrupts::without_interrupts(|| {
        // All of them held until the queues are read too: a thread that changed places in
        // between was missed (and seemed to take a whole processor at the next look) or
        // counted twice. (Nobody waits for one of these with the queues locked.)
        // Not a `Vec`: nothing is allocated with these held.
        let online = smp::online();
        let cpus: [_; MAX_CPUS] = core::array::from_fn(|c| (c < online).then(|| CPUS[c].lock()));
        let now = time::rdtsc();
        for cpu in cpus.iter().flatten() {
            if let Some(t) = cpu.current.as_ref() {
                if t.idle {
                    idle += t.run_tsc + now.saturating_sub(t.since);
                } else {
                    out.push(info(t, 1, now));
                }
            }
            if let Some(t) = cpu.idle.as_ref() {
                idle += t.run_tsc;
            }
        }
        let q = QUEUES.lock();
        let q = q.as_ref().expect("scheduler not initialised");
        for t in q.ready.iter() {
            out.push(info(t, 0, now));
        }
        for t in q.sleeping.iter() {
            out.push(info(t, 2, now));
        }
        now
    });
    out.sort_by_key(|t| t.id);
    (out, now, idle)
}

/// Top of the calling thread's kernel stack.
pub fn current_stack_top() -> u64 {
    interrupts::without_interrupts(|| with_current(|t| t.stack.map(|s| s.top()).unwrap_or(0)))
}

fn with_current<R>(f: impl FnOnce(&mut Thread) -> R) -> R {
    let mut cpu = CPUS[smp::current()].lock();
    f(cpu.current.as_mut().expect("no current thread"))
}

/// Give up the rest of this time slice.
pub fn yield_now() {
    // SAFETY: vector 0x81 is our yield handler.
    unsafe { core::arch::asm!("int 0x81") };
}

pub fn sleep_ms(ms: u64) {
    // While the Surface sleeps, polling loops (touch, USB, network...) slow down to
    // at most 20 rounds a second, all at the same moments.
    if crate::power::asleep() {
        return sleep_shared(ms, ASLEEP_BEAT_MS, 0);
    }
    interrupts::without_interrupts(|| {
        with_current(|t| (t.state, t.exact, t.lazy) = (State::Sleeping(time::deadline(ms)), false, 0));
        yield_now();
    });
}

/// `sleep_ms` that ends on time: that one's end is noticed at a timer tick, so up to 4 ms
/// late. It takes an extra timer interrupt, so it isn't for loops that look at something
/// again and again (while a CPU is idle; when all are busy it is as `sleep_ms`).
pub fn sleep_exact(ms: u64) {
    if crate::power::asleep() {
        return sleep_ms(ms);
    }
    interrupts::without_interrupts(|| {
        with_current(|t| (t.state, t.exact, t.lazy) = (State::Sleeping(time::deadline(ms)), true, 0));
        yield_now();
    });
}

/// For the system's loops that look at something again and again: `sleep_ms(ms)`, but while
/// it is quiet until the next multiple of `quiet_ms`, where the others look too, so that a
/// processor wakes once for all of them. A touch, a key or sound ends that at once.
pub fn sleep_lazy(ms: u64, quiet_ms: u64) {
    let seen = lazy_now();
    if crate::power::asleep() {
        return sleep_shared(0, quiet_ms.next_multiple_of(ASLEEP_BEAT_MS), seen);
    }
    if !quiet() {
        return sleep_ms(ms);
    }
    sleep_shared(0, quiet_ms, seen);
}

/// Sleep at least `ms`, until a multiple of `beat` ms. It may end sooner (`wake_lazy`
/// since `seen`, a `lazy_now`).
pub fn sleep_shared(ms: u64, beat: u64, seen: u64) {
    let until = time::next_multiple(ms, beat);
    interrupts::without_interrupts(|| {
        with_current(|t| (t.state, t.exact, t.lazy) = (State::Sleeping(until), false, seen));
        yield_now();
    });
}

/// Make sleeping thread `id` ready now instead of at its deadline (which is only
/// checked at a timer tick, 4 ms apart): what a thread waiting on something another
/// thread just did needs. One that isn't asleep doesn't go to sleep the next time.
pub fn wake(id: u64) {
    interrupts::without_interrupts(|| {
        let mut guard = QUEUES.lock();
        let Some(q) = guard.as_mut() else { return };
        if let Some(i) = q.sleeping.iter().position(|t| t.id == id) {
            let mut t = q.sleeping.swap_remove(i);
            t.state = State::Ready;
            enqueue(q, t, true, false);
            drop(guard);
            kick();
        } else if q.early.len() < MAX_THREADS && !q.early.contains(&id) {
            q.early.push(id);
        }
    });
}

pub fn exit() -> ! {
    interrupts::disable();
    with_current(|t| t.state = State::Dead);
    ALIVE.fetch_sub(1, Ordering::SeqCst);
    FINISHED.fetch_add(1, Ordering::SeqCst);
    yield_now();
    unreachable!("a dead thread was scheduled again");
}

type Entry = Box<dyn FnOnce() + Send + 'static>;

extern "sysv64" fn thread_start(arg: u64) -> ! {
    // SAFETY: `spawn` passed us a leaked Box<Entry>.
    let entry = unsafe { Box::from_raw(arg as *mut Entry) };
    entry();
    exit()
}

/// Start a new kernel thread running `f`.
#[track_caller]
pub fn spawn(f: impl FnOnce() + Send + 'static) -> u64 {
    spawn_sized(STACK_SIZE, f)
}

/// `spawn` with a bigger stack (bytes), for work with large locals (zlib compression).
#[track_caller]
pub fn spawn_sized(stack_size: u64, f: impl FnOnce() + Send + 'static) -> u64 {
    let at = core::panic::Location::caller();
    spawn_inner(stack_size, at.file(), at.line(), f)
}

/// `spawn` with a name for Activity Monitor.
pub fn spawn_named(name: &'static str, f: impl FnOnce() + Send + 'static) -> u64 {
    spawn_inner(STACK_SIZE, name, 0, f)
}

/// `spawn_named` with a bigger stack (bytes).
pub fn spawn_named_sized(name: &'static str, stack_size: u64, f: impl FnOnce() + Send + 'static) -> u64 {
    spawn_inner(stack_size, name, 0, f)
}

/// The calling thread's kernel stack (lowest address, highest address).
pub fn current_stack() -> (u64, u64) {
    interrupts::without_interrupts(|| with_current(|t| t.stack.as_ref().map_or((0, 0), |s| (s.bottom, s.top()))))
}

fn spawn_inner(stack_size: u64, name: &'static str, line: u32, f: impl FnOnce() + Send + 'static) -> u64 {
    let stack = paging::alloc_stack(stack_size.max(STACK_SIZE));
    // Started by a Terminal command: what it prints belongs there too (term.rs).
    crate::term::thread_started(stack.bottom, stack.top());
    let arg = Box::into_raw(Box::new(Box::new(f) as Entry)) as u64;

    // Build the stack exactly as the interrupt entry code leaves it, so the first
    // switch to this thread "returns" into `thread_start(arg)` with interrupts on.
    let top = stack.top();
    let frame = top - 64; // 16-byte aligned, like the CPU aligns interrupt frames
    let regs = frame - 40 - 15 * 8;
    let fx = regs - 512;
    // SAFETY: all of this lies inside the freshly mapped stack.
    unsafe {
        let w = |addr: u64, v: u64| (addr as *mut u64).write(v);
        w(top - 8, 0); // fake return address
        w(frame - 40, thread_start as *const () as u64); // RIP
        w(frame - 32, 0x08); // CS
        w(frame - 24, 0x202); // RFLAGS: interrupts enabled
        w(frame - 16, top - 8); // RSP
        w(frame - 8, 0x10); // SS
        for i in 0..15 {
            w(regs + i * 8, 0);
        }
        w(regs + 9 * 8, arg); // RDI = first argument
        core::ptr::write_bytes(fx as *mut u8, 0, 512);
        (fx as *mut u16).write(0x037F); // x87 control word default
        ((fx + 24) as *mut u32).write(0x1F80); // MXCSR default
    }

    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let thread = Box::new(Thread { id, rsp: fx, stack: Some(stack), state: State::Ready, idle: false, cr3: 0, rsp0: 0, gs_base: 0, shadow: 0, name, title: "", line, run_tsc: 0, since: 0, runs: 0, exact: false, lazy: 0, rank: Rank::Soon, turn: 0, held: 0 });
    ALIVE.fetch_add(1, Ordering::SeqCst);
    interrupts::without_interrupts(|| {
        enqueue(QUEUES.lock().as_mut().expect("scheduler not initialised"), thread, true, false);
        kick();
    });
    id
}

/// Free the stacks of exited threads. Runs in thread context, where allocating and
/// freeing is allowed.
pub fn reap() -> usize {
    // Swap in a fresh, fully pre-allocated list so interrupt handlers never allocate.
    let mut zombies = Vec::with_capacity(MAX_THREADS);
    interrupts::without_interrupts(|| {
        let mut q = QUEUES.lock();
        core::mem::swap(&mut q.as_mut().expect("scheduler not initialised").zombies, &mut zombies);
    });
    let n = zombies.len();
    for z in zombies {
        if let Some(stack) = z.stack {
            paging::free_stack(stack);
        }
    }
    n
}
