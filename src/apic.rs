//! Local APIC (one per CPU core: timer, inter-processor interrupts) and IO APIC
//! (routes device interrupts), replacing the legacy 8259 PIC.
//!
//! Supports both the classic memory-mapped xAPIC mode and x2APIC (MSR) mode, because
//! some firmware hands over with x2APIC already switched on.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use x86_64::instructions::port::Port;
use x86_64::registers::model_specific::Msr;

pub const TIMER_VECTOR: u8 = 0x40;
pub const SPURIOUS_VECTOR: u8 = 0xFF;
pub const TIMER_HZ: u64 = 250;

const IA32_APIC_BASE: u32 = 0x1B;
const REG_ID: u32 = 0x20;
const REG_TPR: u32 = 0x80;
const REG_EOI: u32 = 0xB0;
const REG_SVR: u32 = 0xF0;
const REG_ICR_LOW: u32 = 0x300;
const REG_ICR_HIGH: u32 = 0x310;
const REG_LVT_TIMER: u32 = 0x320;
const REG_LVT_COUNTER: u32 = 0x340;
const REG_TIMER_INITIAL: u32 = 0x380;
const REG_TIMER_CURRENT: u32 = 0x390;
const REG_TIMER_DIVIDE: u32 = 0x3E0;

static BASE: AtomicU64 = AtomicU64::new(0xFEE0_0000);
static X2APIC: AtomicBool = AtomicBool::new(false);
static TIMER_TICKS_PER_MS: AtomicU32 = AtomicU32::new(0);

fn read(reg: u32) -> u32 {
    if X2APIC.load(Ordering::Relaxed) {
        // SAFETY: x2APIC registers are MSRs 0x800 + reg/16.
        unsafe { Msr::new(0x800 + (reg >> 4)).read() as u32 }
    } else {
        // SAFETY: the APIC MMIO page is identity mapped as uncached.
        unsafe { ((BASE.load(Ordering::Relaxed) + reg as u64) as *const u32).read_volatile() }
    }
}

fn write(reg: u32, value: u32) {
    if X2APIC.load(Ordering::Relaxed) {
        unsafe { Msr::new(0x800 + (reg >> 4)).write(value as u64) }
    } else {
        unsafe { ((BASE.load(Ordering::Relaxed) + reg as u64) as *mut u32).write_volatile(value) }
    }
}

pub fn is_x2apic() -> bool {
    X2APIC.load(Ordering::Relaxed)
}

/// Mask the legacy 8259 PICs; everything goes through the APICs from now on.
pub fn disable_legacy_pic() {
    unsafe {
        Port::<u8>::new(0x21).write(0xFF);
        Port::<u8>::new(0xA1).write(0xFF);
    }
}

/// Enable the local APIC on the calling CPU.
pub fn init_local(madt_address: u64) {
    let mut msr = Msr::new(IA32_APIC_BASE);
    // SAFETY: setting the global-enable bit (11) keeps whatever mode firmware chose.
    let value = unsafe { msr.read() } | (1 << 11);
    unsafe { msr.write(value) };
    X2APIC.store(value & (1 << 10) != 0, Ordering::Relaxed);
    let base = if madt_address != 0 { madt_address } else { value & 0xF_FFFF_F000 };
    BASE.store(base, Ordering::Relaxed);

    write(REG_TPR, 0);
    write(REG_SVR, 0x100 | SPURIOUS_VECTOR as u32);
}

pub fn id() -> u32 {
    let raw = read(REG_ID);
    if is_x2apic() { raw } else { raw >> 24 }
}

pub fn eoi() {
    write(REG_EOI, 0);
}

/// Measure the APIC timer against the (already calibrated) TSC. Same rate on all cores.
pub fn calibrate_timer(tsc_per_ms: u64) {
    write(REG_TIMER_DIVIDE, 0x3); // divide by 16
    write(REG_LVT_TIMER, 1 << 16); // masked, one-shot
    write(REG_TIMER_INITIAL, u32::MAX);
    let start = crate::time::rdtsc();
    while crate::time::rdtsc() - start < tsc_per_ms * 10 {
        core::hint::spin_loop();
    }
    let elapsed = u32::MAX - read(REG_TIMER_CURRENT);
    write(REG_TIMER_INITIAL, 0);
    TIMER_TICKS_PER_MS.store(elapsed / 10, Ordering::Relaxed);
}

pub fn timer_ticks_per_ms() -> u32 {
    TIMER_TICKS_PER_MS.load(Ordering::Relaxed)
}

/// Start the periodic scheduler tick on the calling CPU.
pub fn start_timer() {
    write(REG_TIMER_DIVIDE, 0x3);
    write(REG_LVT_TIMER, TIMER_VECTOR as u32 | (1 << 17)); // periodic
    write(REG_TIMER_INITIAL, (timer_ticks_per_ms() as u64 * 1000 / TIMER_HZ) as u32);
}

/// This CPU's next tick comes in `tsc` time stamp counter ticks (and `retune_timer` in it
/// sets the usual rate again).
pub fn tick_after(tsc: u64) {
    let per_ms = timer_ticks_per_ms() as u64;
    // (A little late rather than early: the thread wouldn't be due yet.)
    write(REG_TIMER_INITIAL, (tsc * per_ms / crate::time::tsc_per_ms() + per_ms / 50 + 1) as u32);
}

/// Change this CPU's tick rate, if it isn't already `hz` (called from its timer interrupt).
pub fn retune_timer(hz: u64) {
    let want = (timer_ticks_per_ms() as u64 * 1000 / hz.max(1)) as u32;
    if want != 0 && read(REG_TIMER_INITIAL) != want {
        write(REG_TIMER_INITIAL, want);
    }
}

/// This CPU's performance counters interrupt it with a non-maskable interrupt.
pub fn counter_nmi() {
    write(REG_LVT_COUNTER, 4 << 8);
}

/// Send an inter-processor interrupt and wait until the APIC has delivered it.
pub fn send_ipi(apic_id: u32, command: u32) {
    if is_x2apic() {
        unsafe { Msr::new(0x830).write(((apic_id as u64) << 32) | command as u64) };
    } else {
        write(REG_ICR_HIGH, apic_id << 24);
        write(REG_ICR_LOW, command);
        while read(REG_ICR_LOW) & (1 << 12) != 0 {
            core::hint::spin_loop();
        }
    }
}

/// Mask every input of an IO APIC. Device drivers unmask their own line later.
/// Returns the number of interrupt inputs it has.
pub fn init_io_apic(address: u64) -> u32 {
    let sel = address as *mut u32;
    let win = (address + 0x10) as *mut u32;
    // SAFETY: IO APIC MMIO, identity mapped as uncached.
    unsafe {
        sel.write_volatile(1);
        let inputs = ((win.read_volatile() >> 16) & 0xFF) + 1;
        for i in 0..inputs {
            sel.write_volatile(0x10 + 2 * i);
            win.write_volatile(1 << 16); // masked
        }
        inputs
    }
}
