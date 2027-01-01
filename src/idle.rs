//! Left alone, the Surface dims its screen and then sleeps, as an iPad does. The
//! times are set on the Battery & Sleep page in Settings (saved with the settings).
//!
//! Low Power Mode dims the screen and sleeps sooner; it turns on by itself at 20%
//! on battery and off again when the charger goes in.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// Seconds of no touch, key or pointer before dimming, and before sleeping on
/// battery or plugged in. 0: never.
static DIM_AFTER: AtomicU32 = AtomicU32::new(60);
static SLEEP_BATTERY: AtomicU32 = AtomicU32::new(5 * 60);
static SLEEP_PLUGGED: AtomicU32 = AtomicU32::new(15 * 60);
/// Asleep at least this long (seconds) before waking asks for the PIN or Face ID.
static LOCK_GRACE: AtomicU32 = AtomicU32::new(0);
static LOW_POWER: AtomicBool = AtomicBool::new(false);
/// Low Power Mode was turned on by the battery reaching 20% (so the charger ends it).
static LOW_POWER_AUTO: AtomicBool = AtomicBool::new(false);

static LAST_INPUT: AtomicU64 = AtomicU64::new(0);
/// Brightness before dimming (0: not dimmed).
static DIMMED_FROM: AtomicU32 = AtomicU32::new(0);
/// When the screen last went to sleep (ms since start).
static SLEPT_AT: AtomicU64 = AtomicU64::new(0);
static STARTED: AtomicBool = AtomicBool::new(false);

/// Steps the sliders snap to (seconds; 0 = Never).
pub const DIM_STEPS: [u32; 6] = [15, 30, 60, 120, 300, 0];
pub const SLEEP_STEPS: [u32; 7] = [60, 120, 300, 600, 900, 1800, 0];
pub const GRACE_STEPS: [u32; 4] = [0, 60, 300, 900];

/// Low Power Mode keeps the screen at or under this brightness (percent).
const LOW_POWER_BRIGHTNESS: u32 = 40;

#[derive(Clone, Copy, PartialEq)]
pub enum Timer {
    Dim,
    Battery,
    Plugged,
    Grace,
}

fn cell(t: Timer) -> &'static AtomicU32 {
    match t {
        Timer::Dim => &DIM_AFTER,
        Timer::Battery => &SLEEP_BATTERY,
        Timer::Plugged => &SLEEP_PLUGGED,
        Timer::Grace => &LOCK_GRACE,
    }
}

pub fn get(t: Timer) -> u32 {
    cell(t).load(Ordering::Relaxed)
}

pub fn set(t: Timer, secs: u32) {
    cell(t).store(secs, Ordering::Relaxed);
}

pub fn low_power() -> bool {
    LOW_POWER.load(Ordering::Relaxed)
}

pub fn set_low_power(on: bool) {
    LOW_POWER.store(on, Ordering::Relaxed);
    LOW_POWER_AUTO.store(false, Ordering::Relaxed);
    if on {
        cap_brightness();
    }
}

fn cap_brightness() {
    if DIMMED_FROM.load(Ordering::Relaxed) == 0 && crate::power::brightness().is_some_and(|b| b > LOW_POWER_BRIGHTNESS) {
        crate::power::set_brightness(LOW_POWER_BRIGHTNESS);
    }
}

/// "1 minute", "30 seconds", "Never".
pub fn describe(secs: u32) -> alloc::string::String {
    use alloc::format;
    match secs {
        0 => "Never".into(),
        s if s < 60 => format!("{s} seconds"),
        60 => "1 minute".into(),
        s => format!("{} minutes", s / 60),
    }
}

/// The times in force now: (dim, sleep), in seconds, 0 = never.
pub fn effective() -> (u32, u32) {
    let plugged = crate::battery::state().is_some_and(|b| b.ac);
    let mut sleep = if plugged { get(Timer::Plugged) } else { get(Timer::Battery) };
    let mut dim = get(Timer::Dim);
    if low_power() {
        sleep = if sleep == 0 { 120 } else { sleep.min(120) };
        dim = if dim == 0 { 30 } else { dim.min(30) };
    }
    (dim, sleep)
}

/// Someone touched, typed or moved the pointer: undim, and start counting again.
pub fn activity() {
    LAST_INPUT.store(crate::time::uptime_ms(), Ordering::Relaxed);
    crate::sched::set_quiet(false);
    let was = DIMMED_FROM.swap(0, Ordering::Relaxed);
    if was != 0 && !crate::power::asleep() {
        crate::power::set_brightness(was);
    }
}

/// Seconds since the last touch, key or pointer movement.
pub fn idle_secs() -> u64 {
    crate::time::uptime_ms().saturating_sub(LAST_INPUT.load(Ordering::Relaxed)) / 1000
}

pub fn dimmed() -> bool {
    DIMMED_FROM.load(Ordering::Relaxed) != 0
}

/// Going to sleep (by the timer, the power button or a menu).
pub fn going_to_sleep() {
    SLEPT_AT.store(crate::time::uptime_ms(), Ordering::Relaxed);
    // Sleep keeps the normal brightness for waking, not the dimmed one.
    let was = DIMMED_FROM.swap(0, Ordering::Relaxed);
    if was != 0 {
        crate::power::set_brightness(was);
    }
}

/// Should waking ask for the PIN or Face ID (asleep long enough)?
pub fn lock_on_wake() -> bool {
    let slept = crate::time::uptime_ms().saturating_sub(SLEPT_AT.load(Ordering::Relaxed)) / 1000;
    slept >= get(Timer::Grace) as u64
}

/// Start the timer thread (once the desktop runs).
pub fn start() {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    LAST_INPUT.store(crate::time::uptime_ms(), Ordering::Relaxed);
    crate::sched::spawn_named("Sleep timer", run);
}

fn run() {
    loop {
        crate::sched::sleep_lazy(1000, 1024);
        crate::resting::look();
        if crate::power::asleep() {
            continue;
        }
        crate::desktop::unstick_screen();
        // Low Power Mode on its own at 20% on battery; off again on the charger.
        if let Some(b) = crate::battery::state() {
            if !b.ac && b.percent <= 20 && !low_power() {
                set_low_power(true);
                LOW_POWER_AUTO.store(true, Ordering::Relaxed);
                crate::println!("power: battery at {}%, Low Power Mode on", b.percent);
                crate::desktop::notify_power("Low Power Mode is on: the battery is at 20%.");
            } else if b.ac && LOW_POWER_AUTO.load(Ordering::Relaxed) {
                set_low_power(false);
                crate::println!("power: charging, Low Power Mode off");
            }
        }
        let (dim, sleep) = effective();
        if crate::desktop::videoapp::watching() || crate::ssdinstall::working() {
            activity(); // the screen stays bright
        }
        let idle = idle_secs();
        // Read again: a wake (which counts as use) may have come in meanwhile.
        // (Nor while something plays: it would stop.)
        if sleep != 0 && idle >= sleep as u64 && !crate::desktop::musicapp::playing() && !crate::desktop::videoapp::playing() && idle_secs() >= sleep as u64 && !crate::power::asleep() {
            crate::println!("power: nobody used the Surface for {}, going to sleep", describe(sleep));
            crate::power::sleep();
            continue;
        }
        if dim != 0 && idle >= dim as u64 && (sleep == 0 || dim < sleep) && !dimmed() {
            if let Some(b) = crate::power::brightness() {
                let low = (b / 4).max(5).min(b);
                if low < b {
                    DIMMED_FROM.store(b, Ordering::Relaxed);
                    crate::power::set_brightness(low);
                }
            }
        }
    }
}
