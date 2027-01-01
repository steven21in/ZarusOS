//! The kernel's `time` for Settings.

pub use crate::calendar::{DAYS, MONTHS, civil_from_days, days_from_civil};
pub use crate::more::{date, local_seconds};
use spin::Once;

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn GetTickCount64() -> u64;
    fn QueryPerformanceFrequency(f: *mut u64) -> i32;
}

fn rdtsc() -> u64 {
    // SAFETY: only reads the counter.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// Since the Surface started, on the kernel's clock (events carry its times).
pub fn uptime_us() -> u64 {
    /// The counter at some moment, that moment in us, and counts per second.
    static BASE: Once<(u64, u64, u64)> = Once::new();
    let (from, at, per_s) = *BASE.call_once(|| {
        let mut f = 0;
        // SAFETY: plain system calls.
        unsafe {
            QueryPerformanceFrequency(&mut f);
            (rdtsc(), GetTickCount64() * 1000, f.max(1))
        }
    });
    at + (rdtsc().saturating_sub(from) as u128 * 1_000_000 / per_s as u128) as u64
}

pub fn uptime_ms() -> u64 {
    uptime_us() / 1000
}

/// Hour and minute.
pub fn clock() -> Option<(u8, u8)> {
    let s = local_seconds()?.rem_euclid(86400);
    Some(((s / 3600) as u8, (s / 60 % 60) as u8))
}
