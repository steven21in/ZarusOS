//! Step 3a: discover the hardware and run a touchscreen test.
//!
//! Finds the I2C controllers on the PCI bus, the I2C devices listed in ACPI, probes
//! them for HID-over-I2C, and if a touchscreen answers, draws your fingers on screen.

use crate::framebuffer::{self, Color, colors};
use crate::hid::{self, Contact, PAGE_DIGITIZER, USAGE_TOUCH_SCREEN};
use crate::i2c::Bus;
use crate::i2c_hid;
use crate::sched;
use crate::{acpi, pci, tagged, time};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use spin::Mutex;

static REPORTS: AtomicU64 = AtomicU64::new(0);
static ERRORS: AtomicU64 = AtomicU64::new(0);
static FINGERS: AtomicU32 = AtomicU32::new(0);
/// Longest time between two reads of the touchscreen (ms), and lifts we had to guess.
static MAX_GAP_MS: AtomicU64 = AtomicU64::new(0);
static GUESSED_LIFTS: AtomicU64 = AtomicU64::new(0);
/// Fingers that went quiet and then carried on (strokes kept whole).
static RESUMED: AtomicU64 = AtomicU64::new(0);
/// Reports skipped as stale (count 0 outside a frame).
static STALE: AtomicU64 = AtomicU64::new(0);
/// Touchscreen resets after repeated read errors (or `touch reset`), and the last error.
static RESETS: AtomicU64 = AtomicU64::new(0);
static RESET_ASKED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static LAST_ERROR: Mutex<String> = Mutex::new(String::new());
/// `touch log`: the last read errors and resets, with the time since boot.
static EVENTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn log_event(text: String) {
    let ms = time::uptime_ms();
    let mut e = EVENTS.lock();
    if e.len() >= 60 {
        e.remove(0);
    }
    e.push(format!("{}.{:03} s  {text}", ms / 1000, ms % 1000));
}

pub fn event_log() -> String {
    let e = EVENTS.lock();
    if e.is_empty() {
        return String::from("no touch errors or resets since boot");
    }
    e.join("\n")
}

/// Shell: touch reset.
pub fn reset() {
    RESET_ASKED.store(true, Ordering::Relaxed);
}

static POWER_ASKED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Shell: touch power (switch the panel off and on, then reset it).
pub fn power_cycle_soon() {
    POWER_ASKED.store(true, Ordering::Relaxed);
    RESET_ASKED.store(true, Ordering::Relaxed);
}

/// The panel's power line on the Surface Go: GPP_B14 (the firmware's touch power
/// resource drives this pad's output: high = on, then 300 ms before it answers).
/// Pad config DW0 in the sideband window (community port 0xAF, pad 24 + 14).
const POWER_DW0: u64 = 0xFD00_0000 + (0xAF << 16) + 0x400 + 38 * 8;

/// `touch power` text: the pad's DW0 now and whether it can be switched.
pub fn power_pad() -> String {
    // SAFETY: the chipset's sideband register window is mapped (other drivers use it).
    let v = unsafe { (POWER_DW0 as *const u32).read_volatile() };
    format!("GPP_B14 DW0 {v:#010x}, {}", if power_switchable(v) { "output on" } else { "not a GPIO output: left alone" })
}

/// GPIO mode (PMODE 0) with its output enabled (TXDIS clear).
fn power_switchable(dw0: u32) -> bool {
    dw0 != 0xFFFF_FFFF && dw0 >> 10 & 7 == 0 && dw0 & 1 << 8 == 0
}

/// Switch the panel's power off and on, as the firmware's power resource does (only a
/// full restart used to bring a panel back that stopped answering its address).
fn power_cycle(off_ms: u64) -> bool {
    let p = POWER_DW0 as *mut u32;
    // SAFETY: as in power_pad; only the output bit (0) changes.
    let v = unsafe { p.read_volatile() };
    if !power_switchable(v) {
        log_event(format!("power cycle skipped: GPP_B14 DW0 {v:#010x}"));
        return false;
    }
    unsafe { p.write_volatile(v & !1) };
    sched::sleep_ms(off_ms);
    unsafe { p.write_volatile(v | 1) };
    // _ON waits 300 ms; more for the panel's own start (200 ms off didn't bring it back).
    sched::sleep_ms(600);
    log_event(format!("panel power off {off_ms} ms, on (GPP_B14 DW0 {v:#010x})"));
    crate::println!("touch: touchscreen power off {off_ms} ms / on");
    true
}
/// Fingers lifted because a report left them out, and contact ids renumbered mid-stroke.
static MISSING_LIFTS: AtomicU64 = AtomicU64::new(0);
static ID_SWITCHES: AtomicU64 = AtomicU64::new(0);
static LAST: Mutex<(u32, u32)> = Mutex::new((0, 0));
static RAW: Mutex<String> = Mutex::new(String::new());
/// `touch trace N`: every report and what it became, for N seconds.
static TRACE: Mutex<(u64, Vec<String>)> = Mutex::new((0, Vec::new()));
static LAYOUT: Mutex<String> = Mutex::new(String::new());

fn tracing() -> bool {
    TRACE.try_lock().is_some_and(|t| time::uptime_ms() < t.0)
}

fn trace(line: String) {
    let mut t = TRACE.lock();
    if t.1.len() < 4000 {
        t.1.push(line);
    }
}

/// Start a trace of `secs` seconds (shell: touch trace N).
pub fn trace_start(secs: u64) {
    let mut t = TRACE.lock();
    t.0 = time::uptime_ms() + secs * 1000;
    t.1.clear();
}

/// The trace so far (shell: touch dump).
pub fn trace_dump() -> String {
    let t = TRACE.lock();
    let mut s = format!("touch layout: {}\n{} lines\n", LAYOUT.lock(), t.1.len());
    for l in &t.1 {
        s.push_str(l);
        s.push('\n');
    }
    s
}
static STATUS: Mutex<String> = Mutex::new(String::new());
/// I2C controllers the touchscreen doesn't use (cameras, sensors), ready for other drivers.
pub static SPARE_BUSES: Mutex<Vec<Bus>> = Mutex::new(Vec::new());

fn note(color: Color, tag: &str, text: &str) {
    tagged!(color, tag, "{text}");
}

/// Find the touchscreen and start reading it (drivers.rs).
pub fn start(acpi_info: &acpi::Info) -> Result<String, String> {
    // 1. PCI devices
    let devices = pci::scan();
    crate::serial_log!("PCI devices:");
    for d in &devices {
        crate::serial_log!(
            "  {:02x}:{:02x}.{} {:04x}:{:04x} class {:02x}.{:02x} {}",
            d.bus, d.dev, d.func, d.vendor, d.device, d.class, d.subclass, d.description()
        );
    }
    let interesting: Vec<&pci::Device> =
        devices.iter().filter(|d| !matches!(d.description(), "Other device" | "PCI bridge" | "Host bridge")).collect();
    note(colors::OK, "  [ ok ] ", &format!("PCI         {} devices found (full list on serial)", devices.len()));
    for d in &interesting {
        tagged!(
            colors::DIM,
            "         ",
            "{:02x}:{:02x}.{}  {:04x}:{:04x}  {}",
            d.bus, d.dev, d.func, d.vendor, d.device, d.description()
        );
    }

    // 2. I2C devices described in ACPI
    let acpi_i2c = acpi::find_i2c_devices(acpi_info);
    note(
        colors::OK,
        "  [ ok ] ",
        &format!("ACPI I2C    {} devices in {} AML tables", acpi_i2c.len(), acpi_info.aml_tables.len()),
    );
    for d in &acpi_i2c {
        tagged!(
            colors::DIM,
            "         ",
            "{} addr {:#04x} {} kHz  {}",
            d.controller, d.address, d.speed_hz / 1000, if d.hid.is_empty() { "?" } else { &d.hid }
        );
    }

    // 3. I2C controllers
    let mut buses: Vec<Bus> = Vec::new();
    for d in devices.iter().filter(|d| d.vendor == 0x8086 && (0x9D60..=0x9D65).contains(&d.device)) {
        let index = (d.device - 0x9D60) as usize;
        d.enable();
        match d.bar(0) {
            Some(bar) => match Bus::init(bar, index) {
                Some(bus) => buses.push(bus),
                None => note(colors::WARN, "  [warn] ", &format!("I2C{index} at {bar:#x} did not respond")),
            },
            None => note(colors::WARN, "  [warn] ", &format!("I2C{index} has no address assigned")),
        }
    }
    let names: Vec<String> = buses.iter().map(|b| format!("I2C{}", b.index)).collect();
    if buses.is_empty() {
        note(colors::WARN, "  [warn] ", "I2C         no Intel LPSS I2C controllers found");
    } else {
        note(colors::OK, "  [ ok ] ", &format!("I2C         {} controllers ready: {}", buses.len(), names.join(", ")));
    }

    // 4. Probe for HID-over-I2C devices: ACPI addresses first, else a read-only scan.
    let mut candidates: Vec<(usize, u8)> = acpi_i2c
        .iter()
        .filter(|d| d.address <= 0x7F)
        .filter_map(|d| d.controller_index().map(|i| (i, d.address as u8)))
        .filter(|(i, _)| buses.iter().any(|b| b.index == *i))
        .collect();
    if candidates.is_empty() {
        for bus in &buses {
            for addr in 0x08..0x78u8 {
                let mut b = [0u8; 1];
                if bus.read(addr, &mut b).is_ok() {
                    candidates.push((bus.index, addr));
                }
            }
        }
        note(colors::DIM, "         ", &format!("no ACPI hints, bus scan found {} devices", candidates.len()));
    }

    let mut touch: Option<(Bus, i2c_hid::Device)> = None;
    for (index, addr) in candidates {
        let Some(pos) = buses.iter().position(|b| b.index == index) else { continue };
        match i2c_hid::probe(&buses[pos], addr) {
            Ok(dev) => {
                tagged!(
                    colors::OK,
                    "  [ ok ] ",
                    "HID device  {:04X}:{:04X} {} on I2C{index} at {addr:#04x} (desc reg {:#x}, {} fields)",
                    dev.vendor, dev.product, dev.kind(), dev.desc_register, dev.report.fields.len()
                );
                if touch.is_none() && dev.report.has_app((PAGE_DIGITIZER, USAGE_TOUCH_SCREEN)) {
                    let layout = hid::layout_summary(&dev.report, (PAGE_DIGITIZER, USAGE_TOUCH_SCREEN));
                    tagged!(colors::DIM, "         ", "touch layout: {layout}");
                    *LAYOUT.lock() = layout;
                    let bus = buses.remove(pos);
                    touch = Some((bus, dev));
                }
            }
            Err(e) => tagged!(colors::DIM, "         ", "I2C{index} {addr:#04x}: not HID ({e})"),
        }
    }

    *SPARE_BUSES.lock() = buses;
    let mut found = touch.is_some();
    match touch {
        Some((bus, dev)) => {
            match dev.start(&bus) {
                Ok(()) => *STATUS.lock() = format!("touchscreen {:04X}:{:04X} on I2C{}", dev.vendor, dev.product, bus.index),
                Err(e) => {
                    found = false;
                    *STATUS.lock() = format!("touchscreen did not start: {e}");
                }
            }
            *FEATURES.lock() = dev.feature_summary();
            set_mode(&bus, &dev);
            sched::spawn_named("Touch reader", move || touch_loop(bus, dev));
        }
        None => {
            *STATUS.lock() = String::from("no touchscreen found (see the lines above)");
            tagged!(colors::WARN, "  [warn] ", "Touch       no HID touchscreen found yet. Please send a photo of this screen.");
        }
    }
    let status = STATUS.lock().clone();
    if found { Ok(status) } else { Err(status) }
}

/// The panel's feature settings (from its descriptor) and the last Input Mode result.
static FEATURES: Mutex<String> = Mutex::new(String::new());
static MODE: Mutex<String> = Mutex::new(String::new());
static MODE_ASKED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Shell: touch mode set (read the Win8 blob and set the mode again, now).
pub fn mode_again() {
    MODE_ASKED.store(true, Ordering::Relaxed);
}

fn set_mode(bus: &Bus, dev: &i2c_hid::Device) {
    let r = format!("{}; {}", dev.read_win8_features(bus), dev.set_input_mode(bus));
    crate::serial_log!("touch: {r}");
    log_event(r.clone());
    *MODE.lock() = r;
}

/// Shell: touch mode.
pub fn mode_report() -> String {
    format!("{}\nfeatures: {}", MODE.lock(), FEATURES.lock())
}

/// The panel's interrupt line (active while it has a report waiting). Reading it is
/// one memory read; an I2C read busy-waits for a whole report. While no finger is
/// down the loop only reads the panel when the line says there is something.
struct IrqLine {
    dw0: *const u32,
    /// The pad's latched interrupt status (GPI_IS, write 1 to clear) and its bit: the
    /// pad is set for edge events, and the level alone missed short pulses (touches
    /// waited up to the 500 ms safety read).
    status: *mut u32,
    bit: u32,
    /// The line's level when the panel has nothing (learned from empty reads).
    idle_level: Option<bool>,
    agree: u32,
}

/// Off by default: on the Surface the first touch after a lift still came ~105 ms
/// late with it on (the latched status doesn't catch that edge). `touch irq on` to try.
pub static IRQ_GATE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static READS: AtomicU64 = AtomicU64::new(0);
static LAST_REALIGNED: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);
static IRQ_INFO: Mutex<String> = Mutex::new(String::new());

/// Shell: touch irq on|off (reading only when the line says so).
pub fn set_irq_gate(on: bool) {
    IRQ_GATE.store(on, Ordering::Relaxed);
}

impl IrqLine {
    fn find() -> Option<IrqLine> {
        let (pid, pad) = acpi::touch_irq_pad();
        let dw0 = (0xFD00_0000u64 + (pid << 16) + 0x400 + pad as u64 * 8) as *const u32;
        // SAFETY: PCH sideband register window, identity mapped; read only.
        let v = unsafe { dw0.read_volatile() };
        // GPIO mode (PMODE 0) with its input buffer on (RXDIS clear).
        let ok = v != 0xFFFF_FFFF && v >> 10 & 7 == 0 && v & 1 << 9 == 0;
        *IRQ_INFO.lock() = format!("interrupt line: port {pid:#x} pad {pad}, DW0 {v:#010x}{}", if ok { "" } else { " (not a GPIO input: not used)" });
        let status = (0xFD00_0000u64 + (pid << 16) + 0x100 + (pad / 24) as u64 * 4) as *mut u32;
        ok.then_some(IrqLine { dw0, status, bit: 1 << (pad % 24), idle_level: None, agree: 0 })
    }

    fn level(&self) -> bool {
        // SAFETY: as in find.
        (unsafe { self.dw0.read_volatile() }) & 2 != 0
    }

    /// After a read: it gave no report, so the line now shows "nothing waiting".
    fn learn_empty(&mut self) {
        let l = self.level();
        if self.idle_level == Some(l) {
            self.agree = (self.agree + 1).min(1000);
        } else {
            self.idle_level = Some(l);
            self.agree = 1;
        }
    }

    /// True when the line has said "nothing waiting" consistently and says so now.
    fn quiet(&self) -> bool {
        // SAFETY: as in find.
        let latched = unsafe { self.status.read_volatile() } & self.bit != 0;
        !latched && self.agree >= 20 && self.idle_level == Some(self.level())
    }

    /// Clear the latched event before a read: an edge after this means a new report.
    fn clear(&self) {
        // SAFETY: as in find; write-1-to-clear touches only this pad's bit.
        unsafe { self.status.write_volatile(self.bit) };
    }
}

/// What a finger did, in screen pixels.
#[derive(Clone, Copy, Debug)]
pub enum TouchEvent {
    Down { slot: usize, x: i32, y: i32 },
    Move { slot: usize, x: i32, y: i32 },
    Up { slot: usize },
}

/// A finger that hasn't reported for this long is treated as lifted. Polling can miss
/// the "lifted" report, which used to join separate strokes with straight lines.
const LIFT_TIMEOUT_MS: u64 = 50;
/// The panel sometimes goes quiet for longer than that with the finger still down
/// (strokes in Draw broke up, mostly on vertical moves). So a finger that went quiet
/// is only "maybe lifted": if it reports again within this time, near where it was,
/// the stroke carries on; otherwise it is lifted.
const LIFT_CONFIRM_MS: u64 = 200;
const RESUME_DISTANCE: i32 = 200;
/// Hand-over from one contact to the next while drawing: how far apart (the panel
/// steps about 70 px), and how long a lifted finger may wait for its next contact.
const HANDOFF_DISTANCE: i32 = 120;
const HANDOFF_WAIT_MS: u64 = 80;
/// Set while the app on screen draws strokes (Draw, the wallpaper): only then are
/// hand-overs joined, so quick taps on nearby keys stay separate.
static STROKES: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static HANDOFFS: AtomicU64 = AtomicU64::new(0);
/// A finger missing from reports without a lift: how long it may stay away.
const DROPOUT_WAIT_MS: u64 = 150;
/// Extra time a moving finger that went quiet may take to come back.
const MOVING_EXTRA_MS: u64 = 200;
static DROPOUTS: AtomicU64 = AtomicU64::new(0);
/// A moving finger the panel reported lifted (tip off) and found again a few reports
/// later, further on: joined into one stroke (thumb drags in Files
/// broke into up/down pairs 7-115 ms apart and the selection jumped).
static LIFTS_BRIDGED: AtomicU64 = AtomicU64::new(0);
/// Read on the interrupt line with fingers down too (`touch irq always`).
pub static IRQ_ALWAYS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub fn set_irq_always(on: bool) {
    IRQ_ALWAYS.store(on, Ordering::Relaxed);
}
/// Read each finger's first X/Y pair (the contact point), not the last.
pub static FIRST_PAIR: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// Shell: touch pair first|last.
pub fn set_first_pair(on: bool) {
    FIRST_PAIR.store(on, Ordering::Relaxed);
}

pub fn set_strokes(on: bool) {
    STROKES.store(on, Ordering::Relaxed);
}

/// Per finger: where it went down, and whether it has moved past the tap slop.
/// Until it does, its small wobbles are not passed on (as Android's touch slop):
/// a tap lands where the finger went down and items under it don't jump.
static HOLD: Mutex<[Option<(i32, i32, bool)>; 16]> = Mutex::new([None; 16]);
static HELD_MOVES: AtomicU64 = AtomicU64::new(0);
pub static TAP_HOLD: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// Shell: touch hold on|off.
pub fn set_tap_hold(on: bool) {
    TAP_HOLD.store(on, Ordering::Relaxed);
}

/// The slop for holding a finger still: 2 mm (a bit over Android's 8 dp, as this
/// panel's resting finger wanders more).
fn hold_slop() -> i32 {
    (crate::gesture::px_per_mm() * 2.0) as i32
}

/// Contacts the panel can't place in Y (see hid::Contact::b2): their Y is one of a
/// few fixed heights, ~69 px apart. Trace 12-23: 218 of 241 such reports snapped,
/// 23 of 834 others. A finger landing that way waits (up to WEAK_WAIT_MS) for a
/// report it can place; a moving finger keeps its last good Y meanwhile.
pub static WEAK_GUARD: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
const WEAK_WAIT_MS: u64 = 150;
static WEAK_HELD: AtomicU64 = AtomicU64::new(0);
static WEAK_DOWNS_WAITED: AtomicU64 = AtomicU64::new(0);
/// Per slot: a Down held back (x, y, since ms), and the last Y the panel could place.
static PENDING_DOWN: Mutex<[Option<(i32, i32, u64)>; 16]> = Mutex::new([None; 16]);
static GOOD_Y: Mutex<[Option<i32>; 16]> = Mutex::new([None; 16]);
/// Per slot, for moving through unplaced reports: the last good Y's time (ms), the
/// finger's Y speed from good reports (px/ms), the Y last passed on, and whether it is
/// still catching up with the real Y after such a run.
static Y_MOTION: Mutex<[(u64, f32, i32, bool); 16]> = Mutex::new([(0, 0.0, 0, false); 16]);
/// How long an unplaced run may carry the finger on at its last speed.
const PREDICT_MS: u64 = 120;
/// Per slot: the Y an unplaced run reported, while later reports still repeat it.
static WEAK_Y: Mutex<[Option<i32>; 16]> = Mutex::new([None; 16]);
/// Per slot: the first Y of the current unplaced run. When the run's Y moves to
/// another fixed height, the finger really crossed into that row: a hint to follow.
static WEAK_FIRST: Mutex<[Option<i32>; 16]> = Mutex::new([None; 16]);
/// Slots (one bit each) whose finger landed without a height the panel could place, and
/// has had none since: the Y passed on may be a whole row or more off.
static BLIND: AtomicU32 = AtomicU32::new(0);

/// The height of the finger in `slot` isn't known yet.
pub fn blind(slot: usize) -> bool {
    BLIND.load(Ordering::Relaxed) & (1 << (slot % 16)) != 0
}

pub fn set_blind(slot: usize, on: bool) {
    let bit = 1 << (slot % 16);
    if on { BLIND.fetch_or(bit, Ordering::Relaxed) } else { BLIND.fetch_and(!bit, Ordering::Relaxed) };
}
static WEAK_HINTED: AtomicU64 = AtomicU64::new(0);

/// Shell: touch weak on|off.
pub fn set_weak_guard(on: bool) {
    WEAK_GUARD.store(on, Ordering::Relaxed);
}

/// An event from a contact the report gave; `weak` = its Y is one of the fixed heights.
fn emit_contact(e: TouchEvent, weak: bool) {
    if !WEAK_GUARD.load(Ordering::Relaxed) {
        return emit(e);
    }
    let now = time::uptime_ms();
    // The first placeable report after an unplaced run often still carries the
    // snapped Y (drag trace 12-23: 721 raw, then b2 2 with the same 721): it counts
    // as unplaced until its Y changes.
    let mut hint = None;
    let weak = {
        let mut wy = WEAK_Y.lock();
        let mut first = WEAK_FIRST.lock();
        match e {
            TouchEvent::Down { slot, y, .. } | TouchEvent::Move { slot, y, .. } => {
                if weak {
                    wy[slot % 16] = Some(y);
                    match first[slot % 16] {
                        None => first[slot % 16] = Some(y),
                        Some(f) if f != y => hint = Some(y),
                        _ => {}
                    }
                    true
                } else if wy[slot % 16] == Some(y) {
                    true
                } else {
                    wy[slot % 16] = None;
                    first[slot % 16] = None;
                    false
                }
            }
            TouchEvent::Up { slot } => {
                wy[slot % 16] = None;
                first[slot % 16] = None;
                false
            }
        }
    };
    match e {
        TouchEvent::Down { slot, x, y } => {
            if weak {
                PENDING_DOWN.lock()[slot % 16] = Some((x, y, now));
                GOOD_Y.lock()[slot % 16] = None;
                WEAK_DOWNS_WAITED.fetch_add(1, Ordering::Relaxed);
                if tracing() {
                    trace(format!("  -> (down {slot} {x},{y} waits: Y not placed)"));
                }
                return;
            }
            GOOD_Y.lock()[slot % 16] = Some(y);
            Y_MOTION.lock()[slot % 16] = (now, 0.0, y, false);
            set_blind(slot, false);
            emit(e);
        }
        TouchEvent::Move { slot, x, y } => {
            let pending = PENDING_DOWN.lock()[slot % 16];
            if let Some((_, _, t)) = pending {
                if weak && now.saturating_sub(t) < WEAK_WAIT_MS {
                    PENDING_DOWN.lock()[slot % 16] = Some((x, y, t));
                    return;
                }
                PENDING_DOWN.lock()[slot % 16] = None;
                GOOD_Y.lock()[slot % 16] = (!weak).then_some(y);
                Y_MOTION.lock()[slot % 16] = (now, 0.0, y, false);
                set_blind(slot, weak);
                return emit(TouchEvent::Down { slot, x, y });
            }
            let good = GOOD_Y.lock()[slot % 16];
            let mut m = Y_MOTION.lock();
            let (t_good, v, out, catching) = m[slot % 16];
            let y = match (weak, good) {
                // Unplaced: carry the finger on at its speed for a moment instead of
                // freezing it (a frozen Y then jumping made window drags step in
                // rows).
                (true, Some(gy)) => {
                    WEAK_HELD.fetch_add(1, Ordering::Relaxed);
                    let dt = now.saturating_sub(t_good).min(PREDICT_MS) as f32;
                    m[slot % 16].3 = true;
                    let p = gy + ((v * dt) as i32).clamp(-40, 40);
                    // Never back past what was already shown in the other direction.
                    let target = if (v > 0.0 && p < out) || (v < 0.0 && p > out) { out } else { p };
                    if let Some(h) = hint {
                        // The run's height moved to another row: the finger went that
                        // way. Follow at most 4 px per report (~100 ms for a row),
                        // instead of holding still then stepping (drag7 trace: held
                        // ~110 ms, then +35 px).
                        WEAK_HINTED.fetch_add(1, Ordering::Relaxed);
                        out + ((h - out) / 4).clamp(-4, 4)
                    } else if (target - out).abs() > 3 {
                        // Towards it from what is shown, a quarter per report (going
                        // straight there jumped up to 100 px mid catch-up: trace 12:47).
                        out + (target - out) / 4
                    } else {
                        target
                    }
                }
                // No good Y yet this stroke: stay where it is shown.
                (true, None) => {
                    m[slot % 16].3 = true;
                    out
                }
                (false, _) => {
                    set_blind(slot, false);
                    let dt = now.saturating_sub(t_good).max(1) as f32;
                    if let Some(gy) = good {
                        let nv = (y - gy) as f32 / dt;
                        // Smoothed; a step after a long gap counts less.
                        m[slot % 16].1 = if dt > 40.0 { v * 0.5 } else { v * 0.6 + nv * 0.4 };
                    }
                    m[slot % 16].0 = now;
                    drop(m);
                    GOOD_Y.lock()[slot % 16] = Some(y);
                    m = Y_MOTION.lock();
                    // Back from an unplaced run: glide to the real Y, a quarter of the
                    // way per report (they come every ~4-8 ms), instead of jumping.
                    if catching && (y - out).abs() > 3 {
                        out + (y - out) / 4
                    } else {
                        m[slot % 16].3 = false;
                        y
                    }
                }
            };
            m[slot % 16].2 = y;
            drop(m);
            emit(TouchEvent::Move { slot, x, y });
        }
        TouchEvent::Up { .. } => emit(e),
    }
}

/// Grip rejection (after Android's edge/grip suppression): a finger that lands in a
/// thin strip along the left or right edge of the screen is held back. It counts once
/// it moves inwards (an edge swipe, delivered from where it landed) or lifts quickly
/// (a tap); one that rests there is the hand holding the tablet and is dropped.
/// `touch grip off` turns it off.
pub static GRIP_ON: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
/// Strip width (mm) and how long a resting finger may stay before it is a grip (ms).
const GRIP_MM: f32 = 3.0;
const GRIP_MS: u64 = 350;
/// Per slot: a held edge finger (x, y, since ms, dropped as a grip).
static GRIP: Mutex<[Option<(i32, i32, u64, bool)>; 16]> = Mutex::new([None; 16]);
static GRIPS_DROPPED: AtomicU64 = AtomicU64::new(0);
static GRIP_LET_THROUGH: AtomicU64 = AtomicU64::new(0);

/// Shell `touch inject`: a panel event as if it came from a report (tests).
pub fn inject(e: TouchEvent, size: u8) {
    if let TouchEvent::Down { slot, .. } | TouchEvent::Move { slot, .. } = e {
        SIZE_NOW[slot % 16].store(size, Ordering::Relaxed);
    }
    emit(e);
}

/// Shell: touch grip on|off.
pub fn set_grip(on: bool) {
    GRIP_ON.store(on, Ordering::Relaxed);
    *GRIP.lock() = [None; 16];
}

/// Palm rejection (after Android's touch-major palm check): a contact whose reported
/// width or height reaches `PALM_SIZE` is a palm or the side of a hand. Never passed on
/// if it is that big when it lands; if it grows that big later it is lifted there and
/// the rest ignored. `touch palm N|off`; `touch` shows the sizes strokes reached.
pub static PALM_SIZE: AtomicU64 = AtomicU64::new(8);
/// Per slot: size (larger of width/height) in the report being handled, the largest
/// this stroke, and whether the stroke was found to be a palm.
static SIZE_NOW: [core::sync::atomic::AtomicU8; 16] = [const { core::sync::atomic::AtomicU8::new(0) }; 16];
static SIZE_MAX: [core::sync::atomic::AtomicU8; 16] = [const { core::sync::atomic::AtomicU8::new(0) }; 16];
static PALM: [core::sync::atomic::AtomicU8; 16] = [const { core::sync::atomic::AtomicU8::new(0) }; 16];
/// Strokes by the largest size they reached (0..=14, 15 = 15 or more), and palms dropped.
static SIZE_SEEN: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
static PALMS: AtomicU64 = AtomicU64::new(0);

/// Shell: touch palm N|off (0 = off).
pub fn set_palm(n: u64) {
    PALM_SIZE.store(n, Ordering::Relaxed);
}

fn sizes_text() -> String {
    let mut s = String::new();
    for (k, n) in SIZE_SEEN.iter().enumerate() {
        let n = n.load(Ordering::Relaxed);
        if n != 0 {
            s.push_str(&format!(" {}{}:{n}", k, if k == 15 { "+" } else { "" }));
        }
    }
    let p = PALM_SIZE.load(Ordering::Relaxed);
    format!("finger sizes per stroke{}; palms dropped {} (at size {})", if s.is_empty() { " none yet".into() } else { s }, PALMS.load(Ordering::Relaxed), if p == 0 { "off".into() } else { format!("{p}+") })
}

fn emit(e: TouchEvent) {
    // A finger that lifted while its Down was held back: the tap lands where it was.
    if let TouchEvent::Up { slot } = e {
        let pending = PENDING_DOWN.lock()[slot % 16].take();
        if let Some((x, y, _)) = pending {
            emit(TouchEvent::Down { slot, x, y });
        }
    }
    // Palms (0 = not yet, 1 = dropped before it was passed on, 2 = lifted mid-stroke).
    {
        let palm = PALM_SIZE.load(Ordering::Relaxed);
        match e {
            TouchEvent::Down { slot, .. } | TouchEvent::Move { slot, .. } => {
                let k = slot % 16;
                let size = SIZE_NOW[k].load(Ordering::Relaxed);
                if matches!(e, TouchEvent::Down { .. }) {
                    SIZE_MAX[k].store(size, Ordering::Relaxed);
                    PALM[k].store(0, Ordering::Relaxed);
                } else {
                    SIZE_MAX[k].fetch_max(size, Ordering::Relaxed);
                }
                if PALM[k].load(Ordering::Relaxed) != 0 {
                    return;
                }
                if palm != 0 && size as u64 >= palm {
                    PALMS.fetch_add(1, Ordering::Relaxed);
                    if tracing() {
                        trace(format!("  -> (finger {slot} size {size}: palm, dropped)"));
                    }
                    if matches!(e, TouchEvent::Down { .. }) {
                        PALM[k].store(1, Ordering::Relaxed);
                    } else {
                        PALM[k].store(2, Ordering::Relaxed);
                        emit_tail_grip(TouchEvent::Up { slot });
                    }
                    return;
                }
            }
            TouchEvent::Up { slot } => {
                let k = slot % 16;
                let m = SIZE_MAX[k].swap(0, Ordering::Relaxed).min(15) as usize;
                SIZE_SEEN[m].fetch_add(1, Ordering::Relaxed);
                if PALM[k].swap(0, Ordering::Relaxed) != 0 {
                    return;
                }
            }
        }
    }
    emit_tail_grip(e)
}

/// After palms: the edge-grip filter, then on to the rest.
fn emit_tail_grip(e: TouchEvent) {
    if !GRIP_ON.load(Ordering::Relaxed) {
        return emit_tail(e);
    }
    let now = time::uptime_ms();
    let release = |slot: usize, x: i32, y: i32| {
        GRIP_LET_THROUGH.fetch_add(1, Ordering::Relaxed);
        emit_tail(TouchEvent::Down { slot, x, y });
    };
    match e {
        TouchEvent::Down { slot, x, y } => {
            let w = crate::framebuffer::with_console(|c| c.width()).unwrap_or(1800) as i32;
            let strip = (crate::gesture::px_per_mm() * GRIP_MM) as i32;
            if x < strip || x >= w - strip {
                GRIP.lock()[slot % 16] = Some((x, y, now, false));
                if tracing() {
                    trace(format!("  -> (down {slot} {x},{y} waits: screen edge)"));
                }
                return;
            }
            GRIP.lock()[slot % 16] = None;
            emit_tail(e)
        }
        TouchEvent::Move { slot, x, y } => {
            let held = GRIP.lock()[slot % 16];
            match held {
                None => emit_tail(e),
                Some((.., true)) => {}
                Some((x0, y0, t, false)) => {
                    let slop = hold_slop();
                    if (x - x0).abs() > slop || (y - y0).abs() > slop {
                        GRIP.lock()[slot % 16] = None;
                        release(slot, x0, y0);
                        emit_tail(e);
                    } else if now.saturating_sub(t) > GRIP_MS {
                        GRIP.lock()[slot % 16] = Some((x0, y0, t, true));
                        GRIPS_DROPPED.fetch_add(1, Ordering::Relaxed);
                        if tracing() {
                            trace(format!("  -> (finger {slot} at the edge dropped: resting grip)"));
                        }
                    }
                }
            }
        }
        TouchEvent::Up { slot } => {
            let held = GRIP.lock()[slot % 16].take();
            match held {
                None => emit_tail(e),
                Some((.., true)) => {}
                Some((x0, y0, t, false)) => {
                    if now.saturating_sub(t) <= GRIP_MS {
                        // A quick tap at the edge.
                        release(slot, x0, y0);
                        emit_tail(e);
                    } else {
                        GRIPS_DROPPED.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }
    }
}

fn emit_tail(e: TouchEvent) {
    if TAP_HOLD.load(Ordering::Relaxed) && !STROKES.load(Ordering::Relaxed) {
        let mut h = HOLD.lock();
        match e {
            TouchEvent::Down { slot, x, y } => h[slot % 16] = Some((x, y, false)),
            TouchEvent::Move { slot, x, y } => {
                if let Some((x0, y0, out)) = h[slot % 16].as_mut() {
                    if !*out {
                        let slop = hold_slop();
                        if (x - *x0).abs() <= slop && (y - *y0).abs() <= slop {
                            HELD_MOVES.fetch_add(1, Ordering::Relaxed);
                            if tracing() {
                                drop(h);
                                trace(format!("  -> (held {slot} {x},{y})"));
                            }
                            return;
                        }
                        *out = true;
                    }
                }
            }
            TouchEvent::Up { slot } => h[slot % 16] = None,
        }
    }
    if tracing() {
        let l = match e {
            TouchEvent::Down { slot, x, y } => format!("  -> down {slot} {x},{y}"),
            TouchEvent::Move { slot, x, y } => format!("  -> move {slot} {x},{y}"),
            TouchEvent::Up { slot } => format!("  -> up {slot}"),
        };
        trace(l);
    }
    crate::ui::handle(e);
}

/// A restart is coming: the touch thread puts the panel to sleep and stops reading.
static PARK_ASKED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static PARKED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Before a restart: put the touchscreen to sleep (after warm restarts it often came
/// back unresponsive until a full power-off). Waits up to 300 ms.
pub fn park_for_restart() {
    PARK_ASKED.store(true, Ordering::SeqCst);
    let until = time::uptime_ms() + 300;
    while !PARKED.load(Ordering::SeqCst) && time::uptime_ms() < until {
        time::busy_wait_us(5_000);
    }
}

fn touch_loop(mut bus: Bus, dev: i2c_hid::Device) {
    let app = (PAGE_DIGITIZER, USAGE_TOUCH_SCREEN);
    let mut buf = Vec::with_capacity(dev.max_input);
    let mut contacts: Vec<Contact> = Vec::with_capacity(16);
    let (w, h) = framebuffer::with_console(|c| (c.width(), c.height())).unwrap_or((1, 1));
    // Per finger slot: last position and when it was seen (TSC).
    let mut active: [Option<(i32, i32, u64)>; 16] = [None; 16];
    // Fingers seen in the current frame, and how many of its fingers are still to come.
    let mut seen = [false; 16];
    // Contact ids the current frame reported with the tip off (lifted).
    let mut lifted = [false; 16];
    let mut frame_left = 0usize;
    let mut errors_in_row = 0u32;
    // After a warm restart the panel often doesn't answer until reset a few times:
    // while it has given no report since the last reset, reset again after 2 errors
    // (at most every 2 s) instead of waiting for 20.
    let mut answered = false;
    let mut last_reset = 0u64;
    let mut first_after_reset = false;
    let mut reset_failed = false;
    let mut retries = 0u32;
    // Resets in a row that brought no report: after a few, the I2C controller itself
    // is reset too (the panel went on refusing its address after plain resets).
    let mut dry_resets = 0u32;
    // Contact ids the panel switched to mid-stroke -> the slot the finger keeps.
    let mut alias: [Option<usize>; 16] = [None; 16];
    // Contact ids a finger was handed over from: ignored until they go away.
    let mut ignored = [false; 16];
    // Fingers gone quiet but not yet lifted: last position and when last seen.
    let mut quiet: [Option<(i32, i32, u64)>; 16] = [None; 16];
    // Per slot: when the finger was really last seen (TSC), where it went down, and
    // whether it has moved past the touch slop since (a drag, not a tap).
    let mut seen_at = [0u64; 16];
    let mut down_at = [(0i32, 0i32); 16];
    let mut moving = [false; 16];
    // The panel said it lifted, but it may come back (`quiet`).
    let mut tip_off = [false; 16];
    let mut last_read = time::rdtsc();
    // When this loop first saw the Surface asleep (ms), for ignoring the lift of
    // the tap that put it to sleep.
    let mut asleep_since: Option<u64> = None;
    let mut irq = IrqLine::find();
    // A read at least this often whatever the line says (a safety net).
    let mut last_forced = 0u64;
    // Since the last report: reads, empty reads, the longest time between two reads.
    let (mut gap_reads, mut gap_empty, mut gap_longest, mut gap_last_read) = (0u64, 0u64, 0u64, time::uptime_ms());
    loop {
        if PARK_ASKED.load(Ordering::SeqCst) {
            let _ = dev.sleep(&bus);
            PARKED.store(true, Ordering::SeqCst);
            loop {
                sched::sleep_ms(1000);
            }
        }
        // Asleep, touches are ignored anyway: reading every 4 ms only kept the
        // processor from its deeper idle states.
        // A finger on the screen wakes it (that touch itself does nothing else).
        if crate::power::asleep() {
            active = [None; 16];
            quiet = [None; 16];
            sched::sleep_ms(100);
            last_read = time::rdtsc();
            let mut touched = false;
            // Read what queued up.
            for _ in 0..8 {
                match dev.read_report(&bus, &mut buf) {
                    // The panel only sends reports while a finger is on it.
                    Ok(Some(_)) => touched = true,
                    _ => break,
                }
            }
            let since = *asleep_since.get_or_insert_with(time::uptime_ms);
            if touched && crate::power::asleep() && time::uptime_ms() - since > 1500 {
                crate::sched::spawn(crate::power::wake);
                // Let the finger lift before touches count again.
                sched::sleep_ms(600);
                while let Ok(Some(_)) = dev.read_report(&bus, &mut buf) {}
            }
            continue;
        }
        asleep_since = None;
        // If this thread didn't get to run for a while (the machine was busy), the
        // missing reports say nothing about the finger: give every finger a fresh
        // timeout instead of treating the silence as a lift (that typed keys twice).
        let now = time::rdtsc();
        let gap = (now - last_read) / time::tsc_per_ms();
        last_read = now;
        MAX_GAP_MS.fetch_max(gap, Ordering::Relaxed);
        if gap > 20 {
            for a in active.iter_mut().chain(quiet.iter_mut()).flatten() {
                a.2 = now;
            }
        }
        // The touchscreen can stop answering (seen once: only read errors from boot
        // on). Power it on and reset it again, as at boot.
        // Read errors in a row mean the panel stopped answering (also mid-session, not
        // only after a restart): reset it after a few, at most every 2 s.
        let quick = errors_in_row >= if answered { 3 } else { 2 } && time::uptime_ms() - last_reset > 2000;
        // A reset the panel didn't take is tried again 200 ms later, without waiting
        // for new read errors (they came seconds apart, leaving touch out that long).
        let retry = reset_failed && time::uptime_ms() - last_reset > 200;
        if quick || retry || errors_in_row >= 20 || RESET_ASKED.swap(false, Ordering::Relaxed) {
            let why = if errors_in_row >= 20 { "20 errors" } else if quick { "quick" } else if retry { "retry" } else { "asked" };
            dry_resets = if answered { 0 } else { dry_resets + 1 };
            errors_in_row = 0;
            answered = false;
            // Asked, or the panel still refuses after resets: its power off and on
            // (as a restart does), then the controller and the panel are set up again.
            let power = POWER_ASKED.swap(false, Ordering::Relaxed) || (dry_resets >= 3 && dry_resets % 3 == 0);
            if power {
                // Off longer each time it didn't help: 1, 2, 4 s (then 4 s).
                let off = 1000u64 << (dry_resets / 3).saturating_sub(1).min(2);
                power_cycle(off);
            }
            if power || (dry_resets >= 3 && dry_resets % 3 == 0) {
                if let Some(b) = Bus::init(bus.base(), bus.index) {
                    bus = b;
                    log_event(format!("I2C{} controller reset ({dry_resets} resets without a report)", bus.index));
                    crate::println!("touch: I2C{} controller reset", bus.index);
                }
                time::busy_wait_us(20_000);
            }
            // After a power cycle the panel starts from nothing: read its descriptors
            // again first, as at boot (the host's first step in HID over I2C).
            if power {
                match i2c_hid::probe(&bus, dev.addr) {
                    Ok(_) => log_event(String::from("descriptor read again after power on")),
                    Err(e) => log_event(format!("descriptor after power on: {e:?}")),
                }
            }
            last_reset = time::uptime_ms();
            let r = dev.start(&bus);
            if r.is_ok() {
                // A reset puts the panel back in its default mode: set multi-touch
                // mode again (the coarse Y steps after auto-resets may come from that).
                set_mode(&bus, &dev);
            }
            RESETS.fetch_add(1, Ordering::Relaxed);
            log_event(format!("reset ({why}): {}", if r.is_ok() { String::from("ok") } else { format!("{:?}", r.as_ref().err()) }));
            first_after_reset = true;
            // Retried at most 10 times in a row, then back to waiting for errors.
            reset_failed = r.is_err() && retries < 10;
            retries = if r.is_err() { retries + 1 } else { 0 };
            crate::println!("touch: touchscreen reset ({})", if r.is_ok() { String::from("ok") } else { format!("{:?}", r.err()) });
            for slot in 0..16 {
                if active[slot].take().is_some() || quiet[slot].take().is_some() {
                    emit(TouchEvent::Up { slot });
                }
            }
            alias = [None; 16];
            ignored = [false; 16];
            frame_left = 0;
        }
        if MODE_ASKED.swap(false, Ordering::Relaxed) {
            set_mode(&bus, &dev);
        }
        let no_fingers = active.iter().all(|a| a.is_none()) && quiet.iter().all(|q| q.is_none()) && frame_left == 0;
        let gate = IRQ_GATE.load(Ordering::Relaxed) && errors_in_row == 0 && !first_after_reset;
        // `touch irq always`: with a finger down too (every read interrupts the panel's
        // own firmware; Windows reads only on its interrupt). A safety read every 25 ms.
        let always = IRQ_ALWAYS.load(Ordering::Relaxed);
        if let (true, true, Some(line)) = (gate, no_fingers || always, irq.as_ref()) {
            let now_ms = time::uptime_ms();
            let (every, nap) = if no_fingers { (100, 8) } else { (25, 2) };
            if line.quiet() && now_ms - last_forced < every {
                SKIPPED.fetch_add(1, Ordering::Relaxed);
                if no_fingers {
                    sched::sleep_lazy(nap, 16);
                } else {
                    sched::sleep_ms(nap);
                }
                continue;
            }
            last_forced = now_ms;
        }
        // Only with the gate on: with it off, the chipset's GPIO registers are left
        // exactly as before stage 2 (touch died after 10-40 min on 12-21; ruling out
        // this write to the interrupt status).
        if let (true, Some(line)) = (IRQ_GATE.load(Ordering::Relaxed), irq.as_ref()) {
            line.clear();
        }
        READS.fetch_add(1, Ordering::Relaxed);
        gap_reads += 1;
        let tnow = time::uptime_ms();
        gap_longest = gap_longest.max(tnow.saturating_sub(gap_last_read));
        gap_last_read = tnow;
        match dev.read_report(&bus, &mut buf) {
            Ok(Some((id, body))) => {
                // The fingers in this report were where they are at this moment.
                crate::gesture::set_stamp(time::uptime_us());
                REPORTS.fetch_add(1, Ordering::Relaxed);
                // A silence with a finger down (scroll lags of 0.4-1.8 s):
                // say whether we kept reading (the panel was quiet) or didn't read.
                let gap = time::uptime_ms().saturating_sub(LAST_REPORT_MS.load(Ordering::Relaxed));
                if gap > 300 && (active.iter().any(|a| a.is_some()) || quiet.iter().any(|q| q.is_some())) {
                    log_event(format!("silence {gap} ms with a finger down: {gap_reads} reads, {gap_empty} empty, longest between reads {gap_longest} ms"));
                }
                gap_reads = 0;
                gap_empty = 0;
                gap_longest = 0;
                LAST_REPORT_MS.store(time::uptime_ms(), Ordering::Relaxed);
                errors_in_row = 0;
                answered = true;
                if first_after_reset {
                    first_after_reset = false;
                    log_event(format!("first report after reset ({} ms later)", time::uptime_ms() - last_reset));
                }
                let mut raw = format!("id {id:02x}:");
                for b in body.iter().take(20) {
                    let _ = write!(raw, " {b:02x}");
                }
                let tr = tracing();
                let late = i2c_hid::REALIGNED.load(Ordering::Relaxed);
                if tr {
                    let tag = if late != LAST_REALIGNED.swap(late, Ordering::Relaxed) { " (late, realigned)" } else { "" };
                    trace(format!("{} {raw}{tag}", time::uptime_ms()));
                }
                *RAW.lock() = raw;
                if !dev.report.fields.iter().any(|f| f.app == app && f.report_id == id) {
                    continue; // e.g. a pen report
                }
                let count = hid::touch_contacts(&dev.report, app, id, body, &mut contacts);
                // Reports have a fixed number of finger slots. The first report of a
                // frame says how many fingers the frame has; when there are more than
                // fit, the next reports carry the rest with a count of 0 ("hybrid
                // mode"). Slots past that hold stale data from earlier touches. A
                // count-0 report outside a frame is stale as a whole: it used to make
                // stray dots and lift a finger that was still down (gaps in Draw).
                let continuing = match count {
                    Some(n) if n > 0 => {
                        contacts.truncate(n as usize);
                        frame_left = n as usize - contacts.len();
                        false
                    }
                    // Count 0 with no finger down: every finger is up.
                    Some(_) if frame_left == 0 && !contacts.iter().any(|c| c.tip) => {
                        contacts.clear();
                        false
                    }
                    Some(_) => {
                        if frame_left == 0 {
                            STALE.fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                        contacts.truncate(frame_left);
                        frame_left -= contacts.len();
                        true
                    }
                    None => false,
                };
                                if tr {
                    let mut l = format!("  count {count:?} left {frame_left}:");
                    for c in contacts.iter() {
                        let _ = write!(l, " [id {} tip {} x {} y {} b2 {:?} w {:?}", c.id, c.tip as u8, c.x, c.y, c.b2, c.w);
                        if c.x_first != Some(c.x) || c.y_first != Some(c.y) {
                            let _ = write!(l, " first {:?},{:?}", c.x_first, c.y_first);
                        }
                        l.push(']');
                    }
                    trace(l);
                }
                // A finger at exactly 0,0 is a half-filled slot, not a touch. (Only one
                // axis at 0 is a real touch on the screen's edge: the menu bar is there.)
                if !continuing {
                    seen = [false; 16];
                    lifted = [false; 16];
                }
                // Fingers this report says lifted (tip off): a real lift. A finger the
                // report just leaves out may only be a dropout (see below).
                for c in contacts.iter().filter(|c| !c.tip && !(c.x == 0 && c.y == 0)) {
                    lifted[c.id.unsigned_abs() as usize % 16] = true;
                }
                // This panel reports two X/Y pairs per finger. Linux's hid-multitouch
                // reads the first as the contact's position and a repeated X/Y as the
                // tool's centre (ABS_MT_TOOL_X/Y); we used the last pair, whose Y
                // comes in ~69 px steps on the Surface. Use the first (`touch pair`).
                if FIRST_PAIR.load(Ordering::Relaxed) {
                    for c in contacts.iter_mut() {
                        if let (Some(fx), Some(fy)) = (c.x_first, c.y_first) {
                            c.x = fx;
                            c.y = fy;
                        }
                    }
                }
                contacts.retain(|c| c.tip && !(c.x == 0 && c.y == 0));
                FINGERS.store(contacts.len() as u32, Ordering::Relaxed);
                let now = time::rdtsc();
                let mut in_report = [false; 16];
                for c in &contacts {
                    in_report[c.id.unsigned_abs() as usize % 16] = true;
                }
                for c in &contacts {
                    let x = (c.x as usize * (w - 1) / 65535) as i32;
                    let y = (c.y as usize * (h - 1) / 65535) as i32;
                    // The panel's own pixels -> screen coordinates for the current rotation.
                    let (x, y) = framebuffer::to_logical(x, y);
                    *LAST.lock() = (x as u32, y as u32);
                    let raw = c.id.unsigned_abs() as usize % 16;
                    if ignored[raw] {
                        continue; // a contact the finger was handed over from (frozen)
                    }
                    // A finger of an earlier stroke still waiting under this id (a
                    // bridged lift) far from here: that stroke is over. Lift it, so
                    // this contact is looked at as a new one (else it lost its Up and
                    // a renumbered finger started a stroke of its own: trace G 12-23).
                    if alias[raw].is_none() && active[raw].is_none() {
                        if let Some((qx, qy, _)) = quiet[raw] {
                            if (qx - x).abs() >= RESUME_DISTANCE || (qy - y).abs() >= RESUME_DISTANCE {
                                quiet[raw] = None;
                                for al in alias.iter_mut() {
                                    if *al == Some(raw) {
                                        *al = None;
                                    }
                                }
                                emit(TouchEvent::Up { slot: raw });
                            }
                        }
                    }
                    let slot = if let Some(s) = alias[raw] {
                        s
                    } else if active[raw].is_none() && quiet[raw].is_none() {
                        // A new contact id right where a finger this report doesn't
                        // mention was: the panel renumbered the finger mid-stroke.
                        let near = |p: &Option<(i32, i32, u64)>| p.is_some_and(|(px, py, _)| (px - x).abs() < RESUME_DISTANCE && (py - y).abs() < RESUME_DISTANCE);
                        let near_handoff = |p: &Option<(i32, i32, u64)>| p.is_some_and(|(px, py, _)| (px - x).abs() < HANDOFF_DISTANCE && (py - y).abs() < HANDOFF_DISTANCE);
                        let fingers: Vec<usize> = (0..16).filter(|&s| active[s].is_some()).collect();
                        match (0..16).find(|&s| s != raw && !in_report[s] && alias.iter().all(|a| *a != Some(s)) && (near(&active[s]) || near(&quiet[s]))) {
                            Some(s) => {
                                ID_SWITCHES.fetch_add(1, Ordering::Relaxed);
                                alias[raw] = Some(s);
                                s
                            }
                            // While drawing, this panel hands a moving finger to a new
                            // contact about every 70 px: the old contact stays reported,
                            // frozen, for a while and the new one starts further on. One
                            // finger down and a new contact close by: the same stroke.
                            None if STROKES.load(Ordering::Relaxed) && fingers.len() == 1 && near_handoff(&active[fingers[0]]) => {
                                let s = fingers[0];
                                HANDOFFS.fetch_add(1, Ordering::Relaxed);
                                let old_raw = (0..16).find(|&r| r != raw && alias[r] == Some(s)).unwrap_or(s);
                                if old_raw != s {
                                    alias[old_raw] = None;
                                }
                                if old_raw != raw {
                                    ignored[old_raw] = true;
                                }
                                if raw != s {
                                    alias[raw] = Some(s);
                                }
                                s
                            }
                            None => raw,
                        }
                    } else {
                        raw
                    };
                    // The panel sometimes reports one finger under two ids at once
                    // while it renumbers it: the first one counts.
                    if seen[slot] && active[slot].is_some() {
                        continue;
                    }
                    seen[slot] = true;
                    // Seen lifting, and placed well away from there: another touch.
                    if let Some((_, qy, _)) = quiet[slot]
                        && tip_off[slot]
                        && c.b2.is_none_or(|b| b > 1)
                        && crate::desktop::levels::new_touch(y - qy)
                    {
                        quiet[slot] = None;
                        emit_contact(TouchEvent::Up { slot }, false);
                    }
                    tip_off[slot] = false;
                    let resumed = quiet[slot].take().is_some_and(|(qx, qy, _)| (qx - x).abs() < RESUME_DISTANCE && (qy - y).abs() < RESUME_DISTANCE);
                    if resumed {
                        RESUMED.fetch_add(1, Ordering::Relaxed);
                    }
                    let event = if active[slot].is_some() || resumed {
                        TouchEvent::Move { slot, x, y }
                    } else {
                        TouchEvent::Down { slot, x, y }
                    };
                    active[slot] = Some((x, y, now));
                    seen_at[slot] = now;
                    match event {
                        TouchEvent::Down { .. } => {
                            down_at[slot] = (x, y);
                            moving[slot] = false;
                        }
                        _ => {
                            let slop = crate::gesture::touch_slop() as i32;
                            if (x - down_at[slot].0).abs() > slop || (y - down_at[slot].1).abs() > slop {
                                moving[slot] = true;
                            }
                        }
                    }
                    SIZE_NOW[slot % 16].store(c.w.unwrap_or(0).max(c.h.unwrap_or(0)).min(255) as u8, Ordering::Relaxed);
                    emit_contact(event, c.b2.is_some_and(|b| b <= 1));
                }
                if frame_left > 0 {
                    continue; // the rest of this frame's fingers come in the next report
                }
                // A handed-over contact that has gone (or lifted) can be a new finger again.
                for r in 0..16 {
                    if ignored[r] && !in_report[r] {
                        ignored[r] = false;
                    }
                }
                let single = active.iter().filter(|a| a.is_some()).count() == 1;
                for (slot, a) in active.iter_mut().enumerate() {
                    if let (false, Some((x, y, _))) = (seen[slot], *a) {
                        *a = None;
                        MISSING_LIFTS.fetch_add(1, Ordering::Relaxed);
                        if STROKES.load(Ordering::Relaxed) && single {
                            // While drawing the panel also lifts the finger and starts it
                            // again a few reports later, further on: wait briefly.
                            let back = (LIFT_CONFIRM_MS - HANDOFF_WAIT_MS) * time::tsc_per_ms();
                            quiet[slot] = Some((x, y, now.saturating_sub(back)));
                            continue;
                        }
                        // Left out without a lift: a held finger can drop out of a few
                        // reports. Lifting it at once made a hold-and-drag in Files end
                        // and start again on another file. Wait up to
                        // DROPOUT_WAIT_MS for it to come back near where it was.
                        let explicit = lifted[slot] || (0..16).any(|r| lifted[r] && alias[r] == Some(slot));
                        // A reported lift in the middle of a drag: this panel does that
                        // with a thumb, then reports the finger again 7-115 ms later
                        // ~70 px on. Wait for it like a dropout; a tap still lifts at once.
                        // Also a finger whose Down still waits for a placeable Y: the
                        // panel lifts it and lands it again 10-100 ms later (trace H).
                        let waiting = PENDING_DOWN.lock()[slot % 16].is_some();
                        if explicit && (moving[slot] || waiting) {
                            LIFTS_BRIDGED.fetch_add(1, Ordering::Relaxed);
                            tip_off[slot] = true;
                            let back = (LIFT_CONFIRM_MS - DROPOUT_WAIT_MS) * time::tsc_per_ms();
                            quiet[slot] = Some((x, y, now.saturating_sub(back)));
                            continue;
                        }
                        if !explicit {
                            DROPOUTS.fetch_add(1, Ordering::Relaxed);
                            let back = (LIFT_CONFIRM_MS - DROPOUT_WAIT_MS) * time::tsc_per_ms();
                            quiet[slot] = Some((x, y, now.saturating_sub(back)));
                            continue;
                        }
                        for al in alias.iter_mut() {
                            if *al == Some(slot) {
                                *al = None;
                            }
                        }
                        emit(TouchEvent::Up { slot });
                    }
                }
                continue; // there may be more reports queued
            }
            Ok(None) => {
                gap_empty += 1;
                if let Some(line) = irq.as_mut() {
                    line.learn_empty();
                }
            }
            Err(e) => {
                ERRORS.fetch_add(1, Ordering::Relaxed);
                *LAST_ERROR.lock() = format!("{e}");
                errors_in_row += 1;
                log_event(format!("read error {errors_in_row} in a row: {e}"));
            }
        }
        crate::gesture::set_stamp(0);
        let timeout = LIFT_TIMEOUT_MS * time::tsc_per_ms();
        let now = time::rdtsc();
        for (slot, a) in active.iter_mut().enumerate() {
            if let Some((x, y, t)) = *a {
                if now - t > timeout {
                    *a = None;
                    quiet[slot] = Some((x, y, t));
                }
            }
        }
        let confirm = LIFT_CONFIRM_MS * time::tsc_per_ms();
        for (slot, q) in quiet.iter_mut().enumerate() {
            if let Some((_, _, t)) = *q {
                // A finger that was scrolling or dragging gets longer: the panel loses
                // it mid-scroll for up to ~300 ms and finds it again nearby (trace H).
                let wait = if moving[slot] { confirm + MOVING_EXTRA_MS * time::tsc_per_ms() } else { confirm };
                if now - t > wait {
                    *q = None;
                    GUESSED_LIFTS.fetch_add(1, Ordering::Relaxed);
                    for al in alias.iter_mut() {
                        if *al == Some(slot) {
                            *al = None;
                        }
                    }
                    let late_us = now.saturating_sub(seen_at[slot]) * 1000 / time::tsc_per_ms().max(1);
                    if tracing() {
                        trace(format!("{} lift guessed: slot {slot} quiet {} ms", time::uptime_ms(), late_us / 1000));
                    }
                    crate::gesture::set_up_late(slot, late_us);
                    emit(TouchEvent::Up { slot });
                }
            }
        }
        // Each read busy-waits on the I2C bus for the panel's whole report: with no
        // finger on the screen for a while, poll every 12 ms instead of 4 (the panel
        // keeps a new touch until it is read, so the first touch is at most 12 ms late).
        let idle = active.iter().all(|a| a.is_none())
            && quiet.iter().all(|q| q.is_none())
            && time::uptime_ms().saturating_sub(LAST_REPORT_MS.load(Ordering::Relaxed)) > 300;
        if idle {
            sched::sleep_lazy(12, 16);
        } else {
            sched::sleep_ms(4);
        }
    }
}

/// When the panel last sent a report (uptime ms), for polling slower while untouched.
static LAST_REPORT_MS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Panel health in a few words (System app).
pub fn health() -> &'static str {
    if REPORTS.load(Ordering::Relaxed) == 0 && READS.load(Ordering::Relaxed) == 0 {
        "not found"
    } else if RESETS.load(Ordering::Relaxed) > 0 {
        "working (recovered)"
    } else {
        "working"
    }
}

/// Touch statistics for the shell's `touch` command.
pub fn stats() -> String {
    let (x, y) = *LAST.lock();
    format!(
        "{}\n{}, panel reads {}, skipped (line quiet) {}{}, late-by-a-byte reports {} (realigned {}), wobbles held {}, dropouts bridged {}, drag lifts bridged {}, unplaced Y: downs waited {} moves held {} (row hints {}), edge grips dropped {} let through {}\nreports {}, read errors {}, fingers now {}, last point {x}, {y}\nlongest pause between reads {} ms, lifts guessed {}, quiet fingers resumed {}, stale reports skipped {}\nlifts by report {}, contact ids switched {}, hand-overs joined {}, resets {}, last error {}\nlast raw report {}\n{}",
        STATUS.lock(),
        IRQ_INFO.lock(),
        READS.load(Ordering::Relaxed),
        SKIPPED.load(Ordering::Relaxed),
        if IRQ_GATE.load(Ordering::Relaxed) { "" } else { " (gate off)" },
        i2c_hid::LATE_SEEN.load(Ordering::Relaxed),
        i2c_hid::REALIGNED.load(Ordering::Relaxed),
        HELD_MOVES.load(Ordering::Relaxed),
        DROPOUTS.load(Ordering::Relaxed),
        LIFTS_BRIDGED.load(Ordering::Relaxed),
        WEAK_DOWNS_WAITED.load(Ordering::Relaxed),
        WEAK_HELD.load(Ordering::Relaxed),
        WEAK_HINTED.load(Ordering::Relaxed),
        GRIPS_DROPPED.load(Ordering::Relaxed),
        GRIP_LET_THROUGH.load(Ordering::Relaxed),
        REPORTS.load(Ordering::Relaxed),
        ERRORS.load(Ordering::Relaxed),
        FINGERS.load(Ordering::Relaxed),
        MAX_GAP_MS.load(Ordering::Relaxed),
        GUESSED_LIFTS.load(Ordering::Relaxed),
        RESUMED.load(Ordering::Relaxed),
        STALE.load(Ordering::Relaxed),
        MISSING_LIFTS.load(Ordering::Relaxed),
        ID_SWITCHES.load(Ordering::Relaxed),
        HANDOFFS.load(Ordering::Relaxed),
        RESETS.load(Ordering::Relaxed),
        LAST_ERROR.lock(),
        RAW.lock(),
        sizes_text()
    )
}
