//! A flight recorder for freezes that stop the whole machine, and a watchdog that ends them.
//!
//! From the first time a program uses the 3D device (gpu_drm.rs) until the system ends (the
//! third freeze came seconds after a program had closed it):
//! - every access to a GPU register is noted *before* it is made, and ticked off after, in
//!   a block of memory that the next start leaves alone. If the processor never comes back
//!   from one (the hardware stopped answering), its last note has no tick;
//! - each processor's last timer tick is noted, with what it was running;
//! - the chipset's own watchdog (TCO) counts down unless the system ticks. When nothing
//!   moves any more it restarts the Surface, without cutting the memory's power, so the
//!   next start can read the notes: in the log, and with `freeze last`.
//!
//! The notes are pushed out of the caches one by one: a reset throws the caches away.
//! The chipset's registers: Linux's iTCO_wdt.c, i2c-i801.c and p2sb.c say where they are
//! (facts only, no code taken).

use crate::smp;
use crate::time;
use alloc::string::String;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering::Relaxed, Ordering::SeqCst};
use spin::Mutex;
use x86_64::instructions::port::Port;

pub const SIZE: u64 = 64 << 10;
const MAGIC: u64 = 0x5842_4b43_414c_425a;
/// Processors noted (the Surface has 4).
const CPUS: usize = 4;
const TEXT_AT: u64 = 0x200;
const TEXT_MAX: usize = 0xE00;
const BEATS_AT: u64 = 0x1000;
const RINGS_AT: u64 = 0x2000;
const RING: u64 = 256;
/// Notes shown per processor.
const SHOWN: u64 = 24;
/// The watchdog's time; it restarts the machine at the second run-out in a row.
const WATCH_S: u16 = 12;

/// Where the block is (0: none).
static AT: AtomicU64 = AtomicU64::new(0);
static ON: AtomicBool = AtomicBool::new(false);
static NEXT: [AtomicU64; CPUS] = [const { AtomicU64::new(0) }; CPUS];
/// The watchdog's I/O ports (0: none, or it can't restart the machine).
static TCO: AtomicU16 = AtomicU16::new(0);
static FED: AtomicU64 = AtomicU64::new(0);
static LAST: Mutex<String> = Mutex::new(String::new());

/// The block's place in a memory map: 32 MiB below the end of the highest big piece of free
/// memory. The same at every start of the same machine, and where the firmware has no
/// business. Called before the memory is handed out.
pub fn choose(free: impl Iterator<Item = (u64, u64)>) -> (u64, u64) {
    let at = free.filter(|(a, b)| b - a >= 128 << 20).max_by_key(|r| r.1).map_or(0, |(_, b)| (b - (32 << 20)) & !0x1F_FFFF);
    AT.store(at, Relaxed);
    (at, if at == 0 { 0 } else { at + SIZE })
}

fn push(at: u64) {
    // SAFETY: our block, identity mapped.
    unsafe {
        core::arch::x86_64::_mm_clflush(at as *const u8);
        core::arch::x86_64::_mm_mfence();
    }
}

fn put(at: u64, v: u64) {
    // SAFETY: inside our block.
    unsafe { (at as *mut u64).write_volatile(v) }
}

fn get(at: u64) -> u64 {
    // SAFETY: as above.
    unsafe { (at as *const u64).read_volatile() }
}

/// What a note is about.
#[derive(Clone, Copy)]
pub enum Kind {
    Read = 1,
    Write = 2,
}

/// About to touch GPU register `off`. Returns the note, for `done`.
#[inline]
pub fn about_to(kind: Kind, off: u64, v: u32) -> u64 {
    if !ON.load(Relaxed) {
        return 0;
    }
    let c = smp::current();
    if c >= CPUS {
        return 0;
    }
    let n = NEXT[c].fetch_add(1, Relaxed);
    let e = AT.load(Relaxed) + RINGS_AT + c as u64 * RING * 32 + n % RING * 32;
    put(e + 24, 0);
    put(e, time::rdtsc());
    put(e + 8, (kind as u64) << 32 | off);
    put(e + 16, v as u64);
    push(e);
    e
}

/// The access noted at `e` came back, with `v`.
#[inline]
pub fn done(e: u64, v: u32) {
    if e != 0 {
        put(e + 16, v as u64);
        put(e + 24, 1);
        push(e);
    }
}

/// Every timer tick on processor `c`: note it, and feed the watchdog (unless the system has
/// crashed: then it may restart it).
pub fn tick(c: usize) {
    if !ON.load(Relaxed) {
        return;
    }
    let now = time::rdtsc();
    if c < CPUS {
        let b = AT.load(Relaxed) + BEATS_AT + c as u64 * 64;
        put(b, now);
        let name = crate::sched::name_on(c).map_or("the scheduler", |t| t.0).as_bytes();
        for i in 0..24 {
            // SAFETY: inside this processor's line.
            unsafe { ((b + 8 + i) as *mut u8).write_volatile(name.get(i as usize).copied().unwrap_or(0)) };
        }
        push(b);
    }
    let fed = FED.load(Relaxed);
    if now.saturating_sub(fed) > 1000 * time::tsc_per_ms()
        && !crate::crash::CRASHED.load(Relaxed)
        && FED.compare_exchange(fed, now, Relaxed, Relaxed).is_ok()
    {
        feed();
    }
}

fn feed() {
    let t = TCO.load(Relaxed);
    if t != 0 {
        // SAFETY: the watchdog's ports, found by `find_watchdog`.
        unsafe {
            Port::<u16>::new(t).write(1);
            Port::<u16>::new(t + 4).write(1 << 3); // (its first run-out, if there was one)
        }
    }
}

/// The watchdog will restart the machine if it stops now.
pub fn watching() -> bool {
    ON.load(Relaxed) && TCO.load(Relaxed) != 0
}

/// A program opened the 3D device: record from now on.
pub fn open() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if AT.load(Relaxed) == 0 || STARTED.swap(true, SeqCst) {
        return;
    }
    let (tco, how) = find_watchdog();
    TCO.store(tco, Relaxed);
    crate::println!("[freeze] notes at {:#x}; {how}", AT.load(Relaxed));
    let at = AT.load(Relaxed);
    put(at + 8, time::tsc_per_ms());
    put(at + 16, 0);
    let b = crate::version::BUILD.as_bytes();
    for i in 0..32 {
        // SAFETY: inside our block.
        unsafe { ((at + 0x20 + i) as *mut u8).write_volatile(b.get(i as usize).copied().unwrap_or(0)) };
    }
    put(at, MAGIC);
    push(at);
    ON.store(true, SeqCst);
    let t = TCO.load(Relaxed);
    if t != 0 {
        // SAFETY: as in `feed`; 0.6 s a step, bit 11 halts it.
        unsafe {
            let tmr = Port::<u16>::new(t + 0x12).read() & 0xFC00;
            Port::<u16>::new(t + 0x12).write(tmr | WATCH_S * 10 / 6);
            feed();
            let cnt = Port::<u16>::new(t + 8).read();
            Port::<u16>::new(t + 8).write(cnt & !(1 << 11));
        }
    }
}

/// The system restarts or switches off on purpose: nothing to tell the next start.
/// (After a crash the notes stay.)
pub fn stop() {
    if crate::crash::CRASHED.load(Relaxed) || !ON.swap(false, SeqCst) {
        return;
    }
    let t = TCO.load(Relaxed);
    if t != 0 {
        // SAFETY: as in `open`.
        unsafe {
            let cnt = Port::<u16>::new(t + 8).read();
            Port::<u16>::new(t + 8).write(cnt | 1 << 11);
        }
    }
    put(AT.load(Relaxed), 0);
    push(AT.load(Relaxed));
}

/// The crash screen's text, in case nobody gets to see it.
pub fn keep_text(t: core::fmt::Arguments) {
    struct W(u64, usize);
    impl Write for W {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            for &b in s.as_bytes().iter().take(TEXT_MAX - self.1) {
                // SAFETY: inside our block's text.
                unsafe { ((self.0 + TEXT_AT) as *mut u8).add(self.1).write_volatile(b) };
                self.1 += 1;
            }
            Ok(())
        }
    }
    if !ON.load(Relaxed) {
        return;
    }
    let at = AT.load(Relaxed);
    let mut w = W(at, 0);
    let _ = w.write_fmt(t);
    put(at + 16, w.1 as u64);
    for l in (0..TEXT_AT + TEXT_MAX as u64).step_by(64) {
        push(at + l);
    }
}

/// At start, before anything records: what the last run left, if it ended while recording.
pub fn read_last() {
    let at = AT.load(Relaxed);
    if at == 0 || get(at) != MAGIC {
        return;
    }
    let per_ms = get(at + 8).max(1);
    // SAFETY: inside our block.
    let bytes = |from: u64, n: usize| (0..n as u64).map(move |i| unsafe { ((at + from + i) as *const u8).read_volatile() }).map(|b| if b == b'\n' || (32..127).contains(&b) { b as char } else { '?' });
    let build: String = bytes(0x20, 32).take_while(|&c| c != '?').collect();
    let mut s = alloc::format!("[freeze] the last run (build {build}) stopped dead after a program had used the 3D chip. ms before the last sign of life:");
    // The latest time anywhere is the end.
    let entry = |c: usize, i: u64| at + RINGS_AT + c as u64 * RING * 32 + i * 32;
    let mut end = 0;
    for c in 0..CPUS {
        end = end.max(get(at + BEATS_AT + c as u64 * 64));
        for i in 0..RING {
            end = end.max(get(entry(c, i)));
        }
    }
    let ago = |t: u64| {
        let us = end.saturating_sub(t) / (per_ms / 1000).max(1);
        alloc::format!("-{}.{:03}", us / 1000, us % 1000)
    };
    for c in 0..CPUS {
        let b = at + BEATS_AT + c as u64 * 64;
        if get(b) == 0 {
            continue;
        }
        let _ = write!(s, "\n[freeze] processor {c}: last tick {} in \"{}\"", ago(get(b)), bytes(BEATS_AT + c as u64 * 64 + 8, 24).take_while(|&c| c != '?').collect::<String>());
        let mut es: alloc::vec::Vec<u64> = (0..RING).map(|i| entry(c, i)).filter(|&e| get(e) != 0).collect();
        es.sort_by_key(|&e| get(e));
        for (n, &e) in es.iter().rev().take(SHOWN as usize).rev().enumerate() {
            let (what, v) = (get(e + 8), get(e + 16) as u32);
            s.push_str(if n % 4 == 0 { "\n[freeze]   " } else { "; " });
            let _ = write!(s, "{} {} {:#x} {v:#x}", ago(get(e)), if what >> 32 == 1 { "rd" } else { "wr" }, what as u32);
            if get(e + 24) == 0 {
                s.push_str(" NEVER CAME BACK");
            }
        }
    }
    let n = (get(at + 16) as usize).min(TEXT_MAX);
    if n > 0 {
        s.push_str("\n[freeze] its crash screen said:\n");
        s.extend(bytes(TEXT_AT, n));
    }
    // SAFETY: our block; nobody records yet.
    unsafe { core::ptr::write_bytes(at as *mut u8, 0, SIZE as usize) };
    push(at);
    *LAST.lock() = s;
}

/// At start: forget what memory held there before (first start, power was off).
pub fn clear_if_unused() {
    let at = AT.load(Relaxed);
    if at != 0 {
        // SAFETY: our block; nobody records yet.
        unsafe { core::ptr::write_bytes(at as *mut u8, 0, SIZE as usize) };
        for l in (0..SIZE).step_by(64) {
            push(at + l);
        }
    }
}

/// `freeze last`, and the log at start.
pub fn last() -> String {
    let s = LAST.lock();
    if s.is_empty() { String::from("no freeze noted at the last start") } else { s.clone() }
}

pub fn has_last() -> bool {
    !LAST.lock().is_empty()
}

/// The chipset's watchdog: its I/O ports, once its "never restart" bit is off (0: no use),
/// and a word about it.
fn find_watchdog() -> (u16, String) {
    use crate::pci::{read32, write32};
    let gone = |v: u32| v & 0xFFFF == 0xFFFF;
    let lpc = read32(0, 0x1F, 0, 0);
    if lpc & 0xFFFF != 0x8086 {
        return (0, String::from("no Intel chipset, no watchdog"));
    }
    // (register, its "never restart" bit, I/O base)
    let (reg, bit, base) = if lpc >> 16 == 0x2918 {
        // ICH9: the emulator's chipset.
        let base = (read32(0, 0x1F, 0, 0x40) & 0xFF80) as u16 + 0x60;
        ((read32(0, 0x1F, 0, 0xF0) & 0xFFFF_C000) as u64 + 0x3410, 1u32 << 5, base)
    } else {
        // Sunrise Point: the bit is behind the "P2SB" bridge, which the firmware hides.
        let smbus = read32(0, 0x1F, 4, 0);
        let base = if gone(smbus) {
            0x400
        } else if read32(0, 0x1F, 4, 0x54) & 1 << 8 == 0 {
            return (0, String::from("watchdog switched off by the firmware"));
        } else {
            (read32(0, 0x1F, 4, 0x50) & 0xFFE0) as u16
        };
        let hidden = gone(read32(0, 0x1F, 1, 0));
        if hidden {
            write32(0, 0x1F, 1, 0xE0, 0);
        }
        let id = read32(0, 0x1F, 1, 0);
        let bar = (read32(0, 0x1F, 1, 0x10) & !0xF) as u64 | (read32(0, 0x1F, 1, 0x14) as u64) << 32;
        if hidden {
            write32(0, 0x1F, 1, 0xE0, 1 << 8);
        }
        if gone(id) || bar == 0 || bar >> 40 != 0 {
            return (0, alloc::format!("no watchdog (P2SB id {id:#x}, address {bar:#x})"));
        }
        (bar + 0xC6_000C, 1 << 1, base)
    };
    if base == 0 || base == 0x60 {
        return (0, String::from("no watchdog ports"));
    }
    let r = crate::memory::paging::map_mmio(reg, 4) as *mut u32;
    // SAFETY: the chipset register that holds the "never restart" bit, just mapped.
    let (was, now) = unsafe {
        let was = r.read_volatile();
        r.write_volatile(was & !bit);
        (was, r.read_volatile())
    };
    if now & bit != 0 || now == !0 {
        return (0, alloc::format!("the watchdog may not restart the machine ({was:#x}, still {now:#x})"));
    }
    (base, alloc::format!("watchdog at {base:#x} ready ({was:#x} -> {now:#x})"))
}
