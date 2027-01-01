//! How hot the processor is, and running it slower before the Surface gets too hot.
//!
//! The Surface Go has no fan: it only cools down when it does less. If it passes its limit
//! the firmware switches it off and shows a thermometer. The processor has its own last
//! resort near 100 degrees, but by then the case is hot too, so [`run`] lowers its speed
//! step by step from `HOT` on, and gives it back below `COOL`. The same goes for the inside
//! of the case (`Mode`), which warms up over minutes and is what the firmware watches:
//! its tables call 53 degrees there "hot".

use alloc::format;
use alloc::string::String;
use core::arch::x86_64::__cpuid;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

/// From this many degrees Celsius (averaged) the processor is slowed down...
const HOT: u32 = 80;
/// ... and at this many it gets its speed back, a step at a time.
const COOL: u32 = 72;
/// The case follows slowly, so its rule looks ahead (`Trend`): a step every `BODY_LOOKS`
/// looks, towards the fastest speed that keeps it at the mode's limit; at once when
/// it is 2 degrees above that, or at `BODY_URGENT`.
const BODY_URGENT: u32 = 51;
const BODY_LOOKS: u32 = 10;
/// This far below the limit nothing is slowed yet, however fast it warms up.
const BODY_NEAR: u32 = 3;

/// How the processor is to run, chosen in the battery panel.
pub struct Mode {
    pub name: &'static str,
    pub about: &'static str,
    /// The case's temperature that isn't to be passed. Not higher than 50: the
    /// firmware's own limit is somewhere above, its tables say 53, and it switches the Surface off without asking. (Video at 1080p while charging got to
    /// 48 after ten minutes; idle on a desk it is 41 to 44.)
    hot: u32,
    /// Never faster than this, in 100 MHz.
    top: u32,
    /// The case alone doesn't make it slower than this before it is 2 degrees
    /// above `hot` (or at `BODY_URGENT`). (At 800 MHz a video dropped from 30 to 10 pictures a second and the case stayed at 48 all the same,
    /// while charging: the last few hundred MHz cost much and cool little.)
    low: u32,
}

pub static MODES: [Mode; 3] = [
    Mode { name: "Performance", about: "Full speed, thermal limit 50 C", hot: 50, top: u32::MAX, low: 12 },
    Mode { name: "Balanced", about: "Full speed, thermal limit 48 C", hot: 48, top: u32::MAX, low: 11 },
    Mode { name: "Moderate", about: "Up to 1200 MHz, thermal limit 45 C", hot: 45, top: 12, low: 8 },
];
pub const BALANCED: u8 = 1;
static MODE: AtomicU8 = AtomicU8::new(BALANCED);
/// Chosen since `run` last looked: it starts from that mode's top speed.
static MODE_NEW: AtomicBool = AtomicBool::new(false);

pub fn mode() -> u8 {
    MODE.load(Ordering::Relaxed)
}

pub fn set_mode(m: u8) {
    if (m as usize) < MODES.len() && MODE.swap(m, Ordering::Relaxed) != m {
        MODE_NEW.store(true, Ordering::Relaxed);
        crate::println!("temperature: {} mode", MODES[m as usize].name);
    }
}

fn chosen() -> &'static Mode {
    &MODES[mode() as usize]
}

/// The speed limit of the mode alone (0: none).
fn mode_cap() -> u32 {
    if chosen().top < crate::power::rated_speed() { chosen().top } else { 0 }
}

/// Slower than the mode asks for: because of heat.
fn slowed() -> bool {
    let cap = crate::power::speed_cap();
    cap != 0 && (mode_cap() == 0 || cap < mode_cap())
}
/// Slowest it is made to run, in 100 MHz.
const SLOWEST: u32 = 8;
/// Slowed for this long: say so on the screen, but not more often than `TELL_AGAIN_MS`.
const TELL_AFTER_MS: u64 = 60_000;
const TELL_AGAIN_MS: u64 = 30 * 60_000;
/// How often the log gets a line: while hot, and otherwise.
const LOG_HOT_MS: u64 = 30_000;
const LOG_MS: u64 = 10 * 60_000;

const CORE_STATUS: u32 = 0x19C;
const PACKAGE_STATUS: u32 = 0x1B1;
const TEMPERATURE_TARGET: u32 = 0x1A2;

static NOW: AtomicU32 = AtomicU32::new(0);
static TOP: AtomicU32 = AtomicU32::new(0);
static TOP_AT: AtomicU64 = AtomicU64::new(0);
/// `temp sim N`: pretend it is N degrees (0: the real reading).
static PRETEND: AtomicU32 = AtomicU32::new(0);
static PRETEND_BODY: AtomicU32 = AtomicU32::new(0);
/// `temp guard off`: only watch.
static GUARD: AtomicBool = AtomicBool::new(true);

/// The processor's pin by which something outside it (the Surface's controller) makes it run
/// at its slowest: "now" and "since last cleared" in the status register.
const OUTSIDE_NOW: u32 = 2;
const OUTSIDE_NOTE: u32 = 3;
/// It counts as over when it wasn't seen for this long.
const OUTSIDE_MS: u64 = 10_000;
/// Slowed from outside: now, and the looks (every 2 s) that saw it since the start.
static OUTSIDE: AtomicBool = AtomicBool::new(false);
static OUTSIDE_LOOKS: AtomicU32 = AtomicU32::new(0);
static PRETEND_OUTSIDE: AtomicBool = AtomicBool::new(false);

/// Slowed from outside since the last call?
fn outside() -> bool {
    if PRETEND_OUTSIDE.load(Ordering::Relaxed) {
        return true;
    }
    let Some(reg) = status_register() else { return false };
    let seen = crate::power::rdmsr(reg) & (1 << OUTSIDE_NOW | 1 << OUTSIDE_NOTE) != 0;
    if seen {
        crate::power::clear_note(reg, OUTSIDE_NOTE);
    }
    seen
}

/// The register with the whole chip's temperature, or else this processor's.
fn status_register() -> Option<u32> {
    if !crate::power::has_meter() || __cpuid(0).eax < 6 {
        return None;
    }
    let leaf = __cpuid(6).eax;
    if leaf & (1 << 6) != 0 {
        Some(PACKAGE_STATUS)
    } else {
        (leaf & 1 != 0).then_some(CORE_STATUS)
    }
}

/// The temperature at which the processor protects itself.
fn limit() -> u32 {
    match (crate::power::rdmsr(TEMPERATURE_TARGET) >> 16) as u32 & 0xFF {
        0 => 100,
        n => n,
    }
}

fn read() -> Option<u32> {
    match PRETEND.load(Ordering::Relaxed) {
        0 => {
            let v = crate::power::rdmsr(status_register()?);
            Some(limit().saturating_sub((v >> 16) as u32 & 0x7F))
        }
        n => Some(n),
    }
}

/// Inside the case, where the firmware's thermal zone is.
fn body() -> Option<u32> {
    match PRETEND_BODY.load(Ordering::Relaxed) {
        0 => crate::battery::temperatures().map(|t| t[3].into()),
        n => Some(n),
    }
}

fn body_text() -> String {
    let real = crate::battery::temperatures();
    match (body(), real) {
        (None, _) => String::from("case unknown"),
        (Some(b), Some([cpu, a, c, _])) => format!("case {b} C (controller: processor {cpu}, near the chips {a} and {c})"),
        (Some(b), None) => format!("case {b} C"),
    }
}

/// For the menu bar: the case's temperature, or else the processor's, and how bad it is
/// (0 fine, 1 hot or slowed down, 2 close to the firmware switching the Surface off).
pub fn shown() -> Option<(u32, u8)> {
    let chip = now()?;
    let (t, urgent) = match body() {
        Some(b) => (b, b >= BODY_URGENT),
        None => (chip, chip >= 95),
    };
    let warm = slowed() || OUTSIDE.load(Ordering::Relaxed) || chip >= HOT || body().is_some_and(|b| b >= chosen().hot);
    Some((t, if urgent { 2 } else { warm as u8 }))
}

/// For the battery panel: the case and the processor, each with how bad it is (as `shown`).
pub fn gauges() -> (Option<(u32, u8)>, Option<(u32, u8)>) {
    let case = now().and(body()).map(|b| (b, if b >= BODY_URGENT { 2 } else { (b >= chosen().hot) as u8 }));
    (case, now().map(|t| (t, if t >= 95 { 2 } else { (t >= HOT) as u8 })))
}

/// For the battery panel: how it is with heat, and how fast the processor may run.
pub fn status() -> (&'static str, String) {
    let state = match shown() {
        None => "Not available",
        Some((_, 2)) => "Critical",
        Some(_) if OUTSIDE.load(Ordering::Relaxed) => "Slowed by the Surface",
        Some(_) if slowed() => "Slowed to cool down",
        Some((_, 1)) => "Warm",
        _ => "Normal",
    };
    if let Some(real) = crate::power::real_speed().filter(|_| OUTSIDE.load(Ordering::Relaxed)) {
        return (state, format!("About {} MHz", (real + 50) / 100 * 100));
    }
    let cap = crate::power::speed_cap();
    (state, format!("Up to {} MHz", if cap == 0 { crate::power::rated_speed() } else { cap } * 100))
}

/// The controller said that a temperature changed or passed a limit (ec.rs).
pub fn controller_event() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let ms = crate::time::uptime_ms();
    // It may say so again and again.
    if ms - LAST.load(Ordering::Relaxed) >= 10_000 || LAST.load(Ordering::Relaxed) == 0 {
        LAST.store(ms.max(1), Ordering::Relaxed);
        crate::println!("temperature: the controller reports heat: {}", body_text());
    }
}

/// The latest temperature in degrees Celsius, if this processor tells it.
pub fn now() -> Option<u32> {
    Some(NOW.load(Ordering::Relaxed)).filter(|&t| t != 0)
}

/// What the processor's own protection noted since these notes were last cleared
/// (they can be from before a restart).
fn notes() -> String {
    let Some(reg) = status_register() else { return String::from("no notes") };
    let v = crate::power::rdmsr(reg);
    let mut s = String::new();
    for (bit, what) in [(0, "TOO HOT NOW"), (1, "was too hot"), (3, "was slowed from outside"), (4, "CRITICAL NOW"), (5, "was critical"), (11, "reached its power limit")] {
        if v & (1 << bit) != 0 {
            s += if s.is_empty() { "" } else { ", " };
            s += what;
        }
    }
    format!("its own notes: {} ({v:#x})", if s.is_empty() { "nothing" } else { &s })
}

fn cap_text() -> String {
    let mut s = match crate::power::speed_cap() {
        0 => String::from("full speed"),
        cap => format!("held at {} MHz", cap * 100),
    };
    if OUTSIDE.load(Ordering::Relaxed) {
        s += ", SLOWED FROM OUTSIDE";
    }
    if let Some(real) = crate::power::real_speed() {
        s += &format!(", really {real} MHz");
    }
    s
}

/// The case's temperature smoothed, and a minute of it, in 1/16 degrees (0: none yet).
struct Trend {
    now: i32,
    past: [i32; 30],
    at: usize,
}

impl Trend {
    const NEW: Trend = Trend { now: 0, past: [0; 30], at: 0 };

    /// Take a new reading (every 2 s): the temperature to expect, in 1/16 degrees. Two
    /// minutes ahead while it rises; one while it falls, to be careful with speeding up.
    fn ahead(&mut self, body: u32) -> i32 {
        let t = body as i32 * 16;
        if self.now == 0 {
            *self = Trend { now: t, past: [t; 30], at: 0 };
        }
        // (Rounded away from `now`: else it would stop short of a steady reading.)
        let step = t - self.now;
        self.now += (step + step.signum() * 7) / 8;
        let minute = self.now - self.past[self.at];
        self.past[self.at] = self.now;
        self.at = (self.at + 1) % self.past.len();
        self.now + if minute > 0 { 2 * minute } else { minute }
    }
}

/// The next speed limit (0: none) for an average temperature, the case's (0: not known) and
/// what it is heading for (1/16 degrees). `rated` as in 100 MHz; `look` counts the calls.
fn next_cap(cap: u32, average: u32, body: u32, ahead: i32, rated: u32, look: u32, mode: &Mode) -> u32 {
    let body_turn = look % BODY_LOOKS == 0;
    let top = mode.top.min(rated);
    let speed = if cap == 0 { top } else { cap.min(top) };
    let low = mode.low.min(top);
    let urgent = (mode.hot + 2).min(BODY_URGENT);
    let next = if average >= HOT || body >= urgent {
        (speed - 1).max(SLOWEST.min(rated))
    } else if body_turn && body <= mode.hot && speed < low {
        speed + 1 // (it was urgent)
    } else if body_turn && body + BODY_NEAR >= mode.hot && ahead >= mode.hot as i32 * 16 {
        speed.min(low.max(speed - 1))
    } else if average <= COOL && (body == 0 || body_turn && ahead <= mode.hot as i32 * 16 - 16) {
        (speed + 1).min(top)
    } else {
        speed
    };
    if next >= rated { 0 } else { next }
}

pub fn run() {
    if status_register().is_some() {
        crate::println!("temperature: {} C at start, the processor's limit is {} C, {}, {}", read().unwrap_or(0), limit(), body_text(), notes());
    } else {
        crate::println!("temperature: this processor doesn't tell it");
    }
    let mut look = 0u32;
    let mut trend = Trend::NEW;
    let mut average = 0; // in 1/16 degrees
    let mut logged = 0;
    let mut slow_since = None;
    let mut told = None;
    let mut outside_at = None;
    loop {
        crate::sched::sleep_lazy(2000, 2048);
        let ms = crate::time::uptime_ms();
        if outside() {
            OUTSIDE_LOOKS.fetch_add(1, Ordering::Relaxed);
            outside_at = Some(ms);
        }
        let clamped = outside_at.is_some_and(|at| ms - at < OUTSIDE_MS);
        let clamp_changed = OUTSIDE.swap(clamped, Ordering::Relaxed) != clamped;
        if clamp_changed {
            let what = if clamped { "something outside the processor slows it down (the Surface's controller?)" } else { "no longer slowed from outside" };
            crate::println!("temperature: {what}; battery: {}", crate::battery::raw());
        }
        let Some(t) = read() else {
            NOW.store(0, Ordering::Relaxed);
            MODE_NEW.store(false, Ordering::Relaxed);
            crate::power::set_speed_cap(mode_cap());
            average = 0;
            trend = Trend::NEW;
            slow_since = None;
            continue;
        };
        NOW.store(t, Ordering::Relaxed);
        if t > TOP.fetch_max(t, Ordering::Relaxed) {
            TOP_AT.store(ms, Ordering::Relaxed);
        }
        // About the last 8 seconds: a short burst of work is no reason to slow down.
        average = if average == 0 { t * 16 } else { (average * 3 + t * 16) / 4 };
        let b = body().unwrap_or(0);
        let ahead = if b == 0 { 0 } else { trend.ahead(b) };
        look = look.wrapping_add(1);
        let was_slowed = slowed();
        let before = if MODE_NEW.swap(false, Ordering::Relaxed) { 0 } else { crate::power::speed_cap() };
        let cap = if GUARD.load(Ordering::Relaxed) { next_cap(before, average / 16, b, ahead, crate::power::rated_speed(), look, chosen()) } else { 0 };
        crate::power::set_speed_cap(cap);
        let slowed = slowed();
        let wait = if average / 16 >= HOT || b >= chosen().hot || slowed || clamped { LOG_HOT_MS } else { LOG_MS };
        if clamp_changed || slowed != was_slowed || ms - logged >= wait {
            logged = ms;
            crate::println!("temperature: {t} C (average {}, highest {}), {}, heading for {}, {}", average / 16, TOP.load(Ordering::Relaxed), body_text(), ahead / 16, cap_text());
        }
        if !slowed {
            slow_since = None;
        } else if ms - *slow_since.get_or_insert(ms) >= TELL_AFTER_MS && told.is_none_or(|at| ms - at >= TELL_AGAIN_MS) {
            told = Some(ms);
            crate::desktop::notify_power("The Surface is hot, so it runs slower until it cools down.");
        }
    }
}

/// `temp`, `temp guard on|off`, `temp sim N [CASE]|off`.
pub fn command(what: Option<&str>, arg: Option<&str>, case: Option<&str>) -> String {
    match (what, arg) {
        (Some("guard"), Some(w @ ("on" | "off"))) => GUARD.store(w == "on", Ordering::Relaxed),
        (Some("mode"), Some(n)) => match MODES.iter().position(|m| m.name.eq_ignore_ascii_case(n)) {
            Some(m) => set_mode(m as u8),
            None => return String::from("temp mode performance | balanced | moderate"),
        },
        (Some("sim"), Some(n)) => match n.parse::<u32>() {
            Ok(n) if n <= 150 => {
                PRETEND.store(n, Ordering::Relaxed);
                PRETEND_BODY.store(case.and_then(|c| c.parse().ok()).unwrap_or(0), Ordering::Relaxed);
            }
            _ if n == "outside" => PRETEND_OUTSIDE.store(true, Ordering::Relaxed),
            _ if n == "off" => {
                PRETEND_OUTSIDE.store(false, Ordering::Relaxed);
                PRETEND.store(0, Ordering::Relaxed);
                PRETEND_BODY.store(0, Ordering::Relaxed);
                TOP.store(0, Ordering::Relaxed);
            }
            _ => return String::from("temp sim DEGREES [CASE] | outside | off"),
        },
        (None, _) => {}
        _ => return String::from("temp [mode performance|balanced|moderate] [guard on|off] [sim DEGREES [CASE]|outside|off]"),
    }
    let Some(t) = read() else { return String::from("temperature: this processor doesn't tell it") };
    let pretend = PRETEND.load(Ordering::Relaxed) != 0;
    format!(
        "temperature: {t} C{}, highest since start {} C ({} min after it), {}, {}, slowing down from {HOT} C (case {} C, {} mode) {}; slowed from outside for {} s since start; {}",
        if pretend { " (pretend)" } else { "" },
        TOP.load(Ordering::Relaxed).max(t),
        TOP_AT.load(Ordering::Relaxed) / 60_000,
        body_text(),
        cap_text(),
        chosen().hot,
        chosen().name,
        if GUARD.load(Ordering::Relaxed) { "is on" } else { "is OFF" },
        OUTSIDE_LOOKS.load(Ordering::Relaxed) * 2,
        notes()
    )
}
