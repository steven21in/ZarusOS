//! Battery and charger state. The Surface Go's embedded controller keeps them in a
//! memory window (the firmware's own ACPI battery methods read the same fields), so
//! no ACPI interpreter or controller protocol is needed: just read the window.

use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicBool, Ordering};

/// The controller's memory window (ACPI OperationRegion EMEM).
const EMEM: u64 = 0xFE70_8000;
const MCUR: u64 = 0x378; // current (signed): + charging, - discharging
const MBRM: u64 = 0x37A; // remaining capacity
const MBVG: u64 = 0x37C; // voltage
const LFCC: u64 = 0x37E; // last full charge capacity
const BTDC: u64 = 0x382; // design capacity
const BTDV: u64 = 0x384; // design voltage
const FLAGS: u64 = 0x388; // bit 0 present, bit 3 fully charged
const ACST: u64 = 0x3A7; // bit 0 charger plugged in

static MAPPED: AtomicBool = AtomicBool::new(false);

fn map() {
    if !MAPPED.swap(true, Ordering::SeqCst) {
        crate::memory::paging::map_mmio(EMEM, 0x1000);
    }
}

fn r16(off: u64) -> u16 {
    map();
    // SAFETY: mapped above; the window is plain controller memory.
    unsafe { ((EMEM + off) as *const u16).read_volatile() }
}

fn r8(off: u64) -> u8 {
    map();
    // SAFETY: as above.
    unsafe { ((EMEM + off) as *const u8).read_volatile() }
}

/// Temperatures the controller measures, in degrees Celsius: the processor, two places near
/// the chips, and the firmware's own thermal zone. None: no such controller here.
pub fn temperatures() -> Option<[u8; 4]> {
    state()?;
    let t = [0x3A0, 0x3A4, 0x3A5, 0x3AD].map(r8);
    (t[3] != 0 && t[3] < 0x80).then_some(t)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct State {
    /// Charge in percent.
    pub percent: u8,
    /// Charger plugged in.
    pub ac: bool,
    /// Current: positive while charging, negative on battery (mA).
    pub current: i16,
    pub remaining: u16,
    pub full: u16,
    pub full_flag: bool,
}

/// The battery now, or None while the controller has not filled in the values.
pub fn state() -> Option<State> {
    let flags = r8(FLAGS);
    let (rem, full) = (r16(MBRM), r16(LFCC));
    if flags & 1 == 0 || full == 0 || full == 0xFFFF || rem == 0xFFFF {
        return None;
    }
    let percent = ((rem as u32 * 100 + full as u32 / 2) / full as u32).min(100) as u8;
    Some(State { percent, ac: r8(ACST) & 1 != 0, current: r16(MCUR) as i16, remaining: rem, full, full_flag: flags & 8 != 0 })
}

impl State {
    /// "Charging" / "Fully charged" / "On battery".
    pub fn source(&self) -> &'static str {
        if !self.ac {
            "Power source: Battery"
        } else if self.full_flag || self.percent >= 100 {
            "Fully charged"
        } else if self.current > 0 {
            "Charging"
        } else {
            "Power adapter (not charging)"
        }
    }

    /// Time to empty (on battery) or to full (charging), as text.
    pub fn time_text(&self) -> Option<String> {
        let cur = self.current as i32;
        let mins = if !self.ac && cur < 0 {
            self.remaining as i32 * 60 / -cur
        } else if self.ac && cur > 0 && self.remaining < self.full {
            (self.full - self.remaining) as i32 * 60 / cur
        } else {
            return None;
        };
        if !(1..=48 * 60).contains(&mins) {
            return None;
        }
        let t = if mins >= 60 { format!("{} h {} min", mins / 60, mins % 60) } else { format!("{mins} min") };
        Some(if self.ac { format!("{t} until full") } else { format!("{t} remaining") })
    }
}

/// What the battery held when new (mAh), if the controller says.
pub fn design() -> Option<u16> {
    Some(r16(BTDC)).filter(|v| (500..20_000).contains(v))
}

/// The voltage now (mV).
pub fn voltage() -> Option<u16> {
    Some(r16(MBVG)).filter(|v| (2_000..20_000).contains(v))
}

/// Raw fields, for `power battery`.
pub fn raw() -> String {
    format!(
        "battery window {EMEM:#x}: current {} mA, remaining {}, voltage {} mV, full charge {}, design {} / {} mV, flags {:#04x}, charger {:#04x}\n{}",
        r16(MCUR) as i16,
        r16(MBRM),
        r16(MBVG),
        r16(LFCC),
        r16(BTDC),
        r16(BTDV),
        r8(FLAGS),
        r8(ACST),
        match state() {
            Some(s) => format!("{}%, {}{}", s.percent, s.source(), s.time_text().map(|t| format!(", {t}")).unwrap_or_default()),
            None => String::from("not ready (controller values unset)"),
        }
    )
}
