//! Time keeping based on the CPU timestamp counter (TSC). The Pentium Gold 4415Y has
//! an invariant TSC, so it ticks at a constant rate on every core in every power state.

pub use crate::calendar::{MONTHS, civil_from_days, days_from_civil};
use core::sync::atomic::{AtomicU64, Ordering};

static TSC_PER_MS: AtomicU64 = AtomicU64::new(1_000_000);
static BOOT_TSC: AtomicU64 = AtomicU64::new(0);

pub fn rdtsc() -> u64 {
    // SAFETY: RDTSC is available on every x86_64 CPU.
    unsafe { core::arch::x86_64::_rdtsc() }
}

pub fn set_calibration(boot_tsc: u64, tsc_per_ms: u64) {
    BOOT_TSC.store(boot_tsc, Ordering::Relaxed);
    TSC_PER_MS.store(tsc_per_ms.max(1), Ordering::Relaxed);
}

/// Microseconds from the time stamp counter (for timing short pieces of work).
pub fn tsc_us() -> u64 {
    rdtsc() * 1000 / tsc_per_ms()
}

pub fn tsc_per_ms() -> u64 {
    TSC_PER_MS.load(Ordering::Relaxed)
}

/// Milliseconds since the firmware started our kernel.
pub fn uptime_ms() -> u64 {
    (rdtsc() - BOOT_TSC.load(Ordering::Relaxed)) / tsc_per_ms()
}

/// Microseconds since the firmware started our kernel.
pub fn uptime_us() -> u64 {
    ((rdtsc() - BOOT_TSC.load(Ordering::Relaxed)) as u128 * 1000 / tsc_per_ms().max(1) as u128) as u64
}

/// For programs that work out `ticks` themselves (nt/kuser.rs): the TSC at the start, and
/// what to multiply with (then the upper 64 of the 128 bits count).
pub fn ticks_scale() -> (u64, u64) {
    (BOOT_TSC.load(Ordering::Relaxed), ((10_000u128 << 64) / tsc_per_ms().max(10_001) as u128) as u64)
}

/// Uptime in 100 ns steps: Windows' performance counter.
pub fn ticks() -> u64 {
    let (boot, scale) = ticks_scale();
    ((rdtsc() - boot) as u128 * scale as u128 >> 64) as u64
}

/// TSC value `ms` milliseconds from now.
pub fn deadline(ms: u64) -> u64 {
    rdtsc() + ms * tsc_per_ms()
}

/// TSC value of the first whole multiple of `beat` ms of uptime that is more than `ms` away.
pub fn next_multiple(ms: u64, beat: u64) -> u64 {
    let (boot, per_ms) = (BOOT_TSC.load(Ordering::Relaxed), tsc_per_ms());
    let at = (rdtsc() - boot) / per_ms + ms;
    boot + (at / beat.max(1) + 1) * beat.max(1) * per_ms
}

pub fn busy_wait_us(us: u64) {
    let end = rdtsc() + us * tsc_per_ms() / 1000;
    while rdtsc() < end {
        core::hint::spin_loop();
    }
}

/// Read one CMOS RTC register.
fn cmos(reg: u8) -> u8 {
    use x86_64::instructions::port::Port;
    // SAFETY: the standard RTC index/data ports; bit 7 of the index keeps NMIs enabled as they are.
    unsafe {
        Port::<u8>::new(0x70).write(reg);
        Port::<u8>::new(0x71).read()
    }
}

/// What the clock chip says, in seconds since 1970 as if it were GMT. Windows keeps it in
/// its own local time, so it is only read here. None if it looks unset.
pub fn chip_seconds() -> Option<i64> {
    x86_64::instructions::interrupts::without_interrupts(|| {
        // Wait out an update in progress (at most ~2 ms, once a second).
        let until = deadline(5);
        while cmos(0x0A) & 0x80 != 0 && rdtsc() < until {}
        let b = cmos(0x0B);
        let conv = |v: u8| if b & 0x04 == 0 { (v >> 4) * 10 + (v & 0x0F) } else { v };
        let (s, m, mut h) = (cmos(0x00), cmos(0x02), cmos(0x04));
        let (d, mo, y) = (conv(cmos(0x07)), conv(cmos(0x08)), 2000 + conv(cmos(0x09)) as i64);
        if h == 0xFF || m == 0xFF || !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
            return None;
        }
        let pm = h & 0x80 != 0;
        h = conv(h & 0x7F);
        if b & 0x02 == 0 {
            // 12-hour mode.
            h = (h % 12) + if pm { 12 } else { 0 };
        }
        let m = conv(m);
        (h < 24 && m < 60).then(|| days_from_civil(y, mo as i64, d as i64) * 86_400 + h as i64 * 3600 + m as i64 * 60 + conv(s).min(59) as i64)
    })
}

/// The time to show, in seconds since 1970 as if it were GMT: the clock chip's, moved
/// to the time zone chosen in Settings.
pub fn local_seconds() -> Option<i64> {
    chip_seconds().map(|t| t + crate::zones::shift(t))
}

/// The clock or its zone changed: Windows programs get the new time.
pub fn changed() {
    BOOT_NT_TIME.store(0, Ordering::Relaxed);
}

/// The date: year, month (1-12), day, weekday (0 = Sunday).
pub fn date() -> Option<(u16, u8, u8, u8)> {
    let day = local_seconds()?.div_euclid(86_400);
    let (y, m, d) = civil_from_days(day);
    // 1970-01-01 was a Thursday.
    Some((y as u16, m, d, (day + 4).rem_euclid(7) as u8))
}

/// Wall clock time (hours, minutes).
pub fn clock() -> Option<(u8, u8)> {
    seconds_today().map(|s| ((s / 3600) as u8, (s / 60 % 60) as u8))
}

/// Seconds since midnight.
pub fn seconds_today() -> Option<u32> {
    local_seconds().map(|t| t.rem_euclid(86_400) as u32)
}

/// Windows time at start-up (100 ns units since 1601), from the real-time clock, read
/// once. It is GMT once a time zone is picked or the internet has said it (`zones`): sites
/// compare a browser's clock with theirs. Before that it is the chip's time, local on the
/// Surface (Windows set it last): the right day at least, for certificates.
static BOOT_NT_TIME: AtomicU64 = AtomicU64::new(0);

/// 2026-01-01, if the clock chip looks unset.
const FALLBACK_NT_TIME: u64 = 134_118_144_000_000_000;

/// The current time as Windows counts it (100 ns units since 1601-01-01).
pub fn nt_now() -> u64 {
    let mut boot = BOOT_NT_TIME.load(Ordering::Relaxed);
    if boot == 0 {
        let up = uptime_ms() * 10_000;
        let now = match crate::zones::gmt_now() {
            // From 2024 on: the chip is set.
            Some(unix) if unix >= 1_704_067_200 => (unix as u64 + 11_644_473_600) * 10_000_000,
            _ => FALLBACK_NT_TIME + up,
        };
        boot = now.saturating_sub(up).max(1);
        BOOT_NT_TIME.store(boot, Ordering::Relaxed);
    }
    boot + uptime_ms() * 10_000
}
