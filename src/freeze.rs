//! Catches a frozen system: a processor that has taken no timer tick for ten seconds, as
//! when it waits with interrupts off for a lock that nobody will ever give back. Until
//! this, such a freeze left a still picture and nothing to go by.
//!
//! Two ways to notice, because either can fail:
//! - the other processors look, at their own ticks, at when each last ticked;
//! - each processor's own cycle counter, wound up again at every tick, runs out after
//!   about ten seconds of work without one and raises a non-maskable interrupt, which
//!   comes even with interrupts off. That finds a freeze of all processors at once. (Only
//!   where the processor has such a counter; QEMU without KVM has none: there QMP's
//!   `inject-nmi` stands in for it.)
//!
//! Then the stuck processors are stopped by a non-maskable interrupt each, and the crash
//! screen says where they were: thread, instruction, and likely return addresses on the
//! stack, as places in kernel.efi: `llvm-symbolizer --obj=kernel.efi --relative-address
//! 0x...` names them (with the same build's kernel.pdb beside it).
//! If a freeze leaves the old picture standing, this code couldn't run either: then it is
//! the hardware that stands still (a device that doesn't answer the processor).

use crate::smp::{self, MAX_CPUS};
use crate::{apic, crash, time};
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst, Ordering::Relaxed};
use x86_64::registers::model_specific::Msr;
use x86_64::structures::idt::InterruptStackFrame;

/// Without a tick for this long, a processor counts as stuck.
const LIMIT_MS: u64 = 10_000;
/// And the others must have seen it like that for this long (after a sleep, the first
/// one awake finds everybody's last tick long ago).
const SEEN_MS: u64 = 3_000;

/// Per processor: when it last ticked or left its idle halt, and since when the others
/// have seen it stuck (0: they haven't).
static BEAT: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
static SEEN: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
/// Per processor: what to wind its cycle counter to (0: it has none, or not set up).
static WIND: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
/// Someone writes the report; the others only say where they are and stop.
static REPORTING: AtomicBool = AtomicBool::new(false);

/// Where a stopped processor was: instruction, stack pointer, return addresses.
const HINTS: usize = 10;
static AT: [[AtomicU64; 2 + HINTS]; MAX_CPUS] = [const { [const { AtomicU64::new(0) }; 2 + HINTS] }; MAX_CPUS];
static STOPPED: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];

// The second fixed counter: core cycles while not halted.
const FIXED_CTR1: u32 = 0x30A;
const FIXED_CTR_CTRL: u32 = 0x38D;
const GLOBAL_CTRL: u32 = 0x38F;
const GLOBAL_OVF_CTRL: u32 = 0x390;
const CTR1: u64 = 1 << 33;

/// This processor's cycle counter, on that processor, at start.
pub fn init_cpu(c: usize) {
    BEAT[c].store(time::rdtsc(), Relaxed);
    // SAFETY: CPUID is always there; the counters' registers when leaf 10 says so.
    unsafe {
        if core::arch::x86_64::__cpuid(0).eax < 10 {
            return;
        }
        let l = core::arch::x86_64::__cpuid(10);
        let width = l.edx >> 5 & 0xFF;
        if l.eax & 0xFF < 2 || l.edx & 0x1F < 2 || !(40..=63).contains(&width) {
            return;
        }
        let mask = (1u64 << width) - 1;
        let wind = (time::tsc_per_ms() * LIMIT_MS).wrapping_neg() & mask;
        Msr::new(GLOBAL_CTRL).write(0);
        Msr::new(FIXED_CTR1).write(wind);
        if Msr::new(FIXED_CTR1).read() != wind {
            return; // it doesn't take a whole number: better without than too early
        }
        // Count in the kernel and in programs, and interrupt when it runs over.
        let ctrl = Msr::new(FIXED_CTR_CTRL).read() & !0xF0;
        Msr::new(FIXED_CTR_CTRL).write(ctrl | 0xB0);
        Msr::new(GLOBAL_OVF_CTRL).write(CTR1);
        apic::counter_nmi();
        Msr::new(GLOBAL_CTRL).write(CTR1);
        WIND[c].store(wind, Relaxed);
    }
}

/// Processor `c` left its idle halt, or ticked.
pub fn alive(c: usize) {
    BEAT[c].store(time::rdtsc(), Relaxed);
    SEEN[c].store(0, Relaxed);
}

/// Every timer tick, on processor `c`, before the scheduler takes any lock.
pub fn tick(c: usize) {
    alive(c);
    let wind = WIND[c].load(Relaxed);
    if wind != 0 {
        // SAFETY: set up above, on this processor.
        unsafe { Msr::new(FIXED_CTR1).write(wind) };
    }
    if REPORTING.load(Relaxed) || crash::CRASHED.load(Relaxed) {
        return;
    }
    let mut found = false;
    for o in (0..smp::online().min(MAX_CPUS)).filter(|&o| o != c) {
        if !stuck(o, LIMIT_MS) {
            SEEN[o].store(0, Relaxed);
            continue;
        }
        let now = time::rdtsc();
        match SEEN[o].compare_exchange(0, now, Relaxed, Relaxed) {
            Ok(_) => {}
            Err(since) => found |= now.saturating_sub(since) > SEEN_MS * time::tsc_per_ms(),
        }
    }
    if found && !REPORTING.swap(true, SeqCst) {
        report(None);
    }
}

/// Processor `c` isn't idle and hasn't ticked for `ms`.
fn stuck(c: usize, ms: u64) -> bool {
    let at = BEAT[c].load(Relaxed);
    at != 0 && !crate::sched::idling(c) && time::rdtsc().saturating_sub(at) > ms * time::tsc_per_ms()
}

/// The non-maskable interrupt, on a stack of its own (gdt.rs).
pub extern "x86-interrupt" fn nmi(frame: InterruptStackFrame) {
    let c = smp::current();
    if REPORTING.load(SeqCst) {
        // Asked to stop.
        note(c, &frame);
        crash::halt_forever();
    }
    // The counter ran out (or some hardware wants attention, which nobody here expects).
    // The time from the last tick is what counts: at a lower speed the counter takes longer.
    if !crash::CRASHED.load(Relaxed) && stuck(c, LIMIT_MS / 2) {
        note(c, &frame);
        if REPORTING.swap(true, SeqCst) {
            crash::halt_forever();
        }
        report(Some(c));
    }
    let wind = WIND[c].load(Relaxed);
    if wind != 0 {
        // SAFETY: as in `init_cpu`.
        unsafe {
            Msr::new(FIXED_CTR1).write(wind);
            Msr::new(GLOBAL_OVF_CTRL).write(CTR1);
        }
        apic::counter_nmi(); // (masked by itself each time)
    }
}

/// Keep where processor `c` was.
fn note(c: usize, frame: &InterruptStackFrame) {
    let rsp = frame.stack_pointer.as_u64();
    AT[c][0].store(frame.instruction_pointer.as_u64(), Relaxed);
    AT[c][1].store(rsp, Relaxed);
    let mut n = 0;
    crash::return_addresses(rsp as usize, |a| {
        AT[c][2 + n].store(a as u64, Relaxed);
        n += 1;
        n < HINTS
    });
    STOPPED[c].store(true, SeqCst);
}

/// Text that needs no memory: the heap may be what everybody waits for.
struct Text {
    b: [u8; 2048],
    n: usize,
}

impl Write for Text {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for &b in s.as_bytes().iter().take(self.b.len() - self.n) {
            self.b[self.n] = if b.is_ascii() { b } else { b'?' };
            self.n += 1;
        }
        Ok(())
    }
}

/// Stop the stuck processors and show where they were. `me`: this one was stuck too (and
/// is noted already).
fn report(me: Option<usize>) -> ! {
    let n = smp::online().min(MAX_CPUS);
    let here = smp::current();
    // (Only those: another may be running a program whose tables lack this handler.)
    let stop: [bool; MAX_CPUS] = core::array::from_fn(|c| c < n && c != here && stuck(c, SEEN_MS));
    for c in (0..n).filter(|&c| stop[c]) {
        smp::nmi(c);
    }
    let until = time::deadline(500);
    while (0..n).any(|c| stop[c] && !STOPPED[c].load(SeqCst)) && time::rdtsc() < until {
        core::hint::spin_loop();
    }
    let mut t = Text { b: [0; 2048], n: 0 };
    let base = crash::code().0 as u64;
    for c in 0..n {
        if !(stop[c] || me == Some(c)) {
            let _ = writeln!(t, "processor {c}: running");
            continue;
        }
        let ms = time::rdtsc().saturating_sub(BEAT[c].load(Relaxed)) / time::tsc_per_ms().max(1);
        let _ = write!(t, "processor {c}: STUCK for {} s in ", ms / 1000);
        let _ = match crate::sched::name_on(c) {
            Some((name, id)) => write!(t, "\"{name}\" (thread {id})"),
            None => write!(t, "the scheduler"),
        };
        if !STOPPED[c].load(SeqCst) {
            let _ = writeln!(t, ", doesn't answer at all");
            continue;
        }
        let _ = write!(t, "\n  at {:x}, from", AT[c][0].load(Relaxed).wrapping_sub(base));
        for a in AT[c][2..].iter().map(|a| a.load(Relaxed)).filter(|&a| a != 0) {
            let _ = write!(t, " {:x}", a.wrapping_sub(base));
        }
        let _ = writeln!(t);
    }
    let _ = write!(t, "\n(build {}; llvm-symbolizer --obj=kernel.efi --relative-address 0x...)", crate::version::BUILD);
    crash::crash("Zarus OS froze", format_args!("{}", core::str::from_utf8(&t.b[..t.n]).unwrap_or("?")));
}

/// `freeze [one|all] really`: freeze one processor or all of them, to test this.
pub fn test(which: &str, sure: &str) -> &'static str {
    if sure != "really" || !matches!(which, "one" | "all") {
        return "freeze one|all really: freezes the system (unsaved work is lost); the crash screen should come after about 13 s (one) or 10 to 20 s (all), and a restart by the watchdog after that";
    }
    crate::blackbox::open(); // (so that this tests the watchdog and the notes, too)
    for _ in 0..if which == "all" { smp::online() } else { 1 } {
        let _ = crate::sched::spawn_named("freeze test", stand_still);
    }
    "freezing now"
}

#[inline(never)]
fn stand_still() {
    x86_64::instructions::interrupts::disable();
    // (A note as of a register that answers, and of one that doesn't.)
    crate::blackbox::done(crate::blackbox::about_to(crate::blackbox::Kind::Write, 0xF_0000, 1), 1);
    crate::blackbox::about_to(crate::blackbox::Kind::Read, 0xF_0004, 0);
    loop {
        core::hint::spin_loop();
    }
}
