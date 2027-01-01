//! Events from the Surface Go's embedded controller: the volume buttons on its edge.
//!
//! They aren't wired to the processor's pins. The controller raises a flag in its status
//! port, and answers "which event?" with a number (the ACPI embedded controller interface).
//! The other numbers (charger, lid, heat...) are read from elsewhere, or not needed yet:
//! they are only noted for `power buttons`. [`tick`] is called every 20 ms by
//! `power::button_loop`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use spin::Mutex;
use x86_64::instructions::port::Port;

const DATA: u16 = 0x62;
/// Status when read, commands when written.
const COMMAND: u16 = 0x66;
const OUTPUT_FULL: u8 = 1 << 0;
const INPUT_FULL: u8 = 1 << 1;
const EVENT: u8 = 1 << 5;
const QUERY: u8 = 0x84;

/// Event numbers of the volume buttons.
const UP_PRESSED: u8 = 0xD1;
const UP_RELEASED: u8 = 0xD2;
const DOWN_PRESSED: u8 = 0xD3;
const DOWN_RELEASED: u8 = 0xD4;
/// A temperature changed or passed a limit.
const HEAT: u8 = 0x14;

/// A held button repeats after the first wait, then at every step, but not for ever (the
/// controller could lose the release).
const REPEAT_WAIT_MS: u64 = 500;
const REPEAT_STEP_MS: u64 = 150;
const REPEAT_LIMIT_MS: u64 = 5000;

/// The controller's memory window has a switch for sending button events (bit 2).
const BUTTON_SWITCH: u64 = 0xFE70_8300;
const BUTTON_SWITCH_BIT: u8 = 1 << 2;

#[derive(Clone, Copy)]
struct Held {
    up: bool,
    since: u64,
    next: u64,
}

static HELD: Mutex<Option<Held>> = Mutex::new(None);
/// The latest events (uptime ms, number), and how many there were.
static RECENT: Mutex<Vec<(u64, u8)>> = Mutex::new(Vec::new());
static COUNT: AtomicU32 = AtomicU32::new(0);
/// The firmware describes this controller and the button device.
static PRESENT: AtomicBool = AtomicBool::new(false);

fn status() -> u8 {
    // SAFETY: reading the controller's status port changes nothing.
    unsafe { Port::<u8>::new(COMMAND).read() }
}

/// Look for the controller in the firmware's tables. Without it the ports are left alone.
pub fn init() {
    // PNP0C09 (packed) is the controller, INT33D5 the device its button events are for.
    let has = |pat: &[u8]| {
        crate::acpi::aml_tables().iter().any(|&(at, len)| {
            // SAFETY: the firmware's tables, identity mapped and never freed.
            unsafe { core::slice::from_raw_parts(at as *const u8, len) }.windows(pat.len()).any(|w| w == pat)
        })
    };
    let there = has(&[0x41, 0xD0, 0x0C, 0x09]) && has(b"INT33D5") && status() != 0xFF;
    PRESENT.store(there, Ordering::Relaxed);
    if there {
        // Without both, a press never gets here (tried on the Surface, 2026-12-24). The power
        // button is read from its own pin, so it stays as it was.
        switch(Some(true));
        crate::acpi::acpi_mode(true);
        crate::println!("volume buttons: {}", state());
    }
}

/// Wait up to 2 ms for the status bits in `mask` to be `want`.
fn wait(mask: u8, want: u8) -> bool {
    for _ in 0..20 {
        if status() & mask == want {
            return true;
        }
        crate::time::busy_wait_us(100);
    }
    false
}

/// Rounds an answer has been waited for since asking (0: nothing asked).
static ASKED: AtomicU32 = AtomicU32::new(0);
/// Rounds of `tick` after which a question counts as lost.
const ASK_ROUNDS: u32 = 50;

/// The next event's number, if the controller has one.
fn next_event() -> Option<u8> {
    let s = status();
    if ASKED.load(Ordering::Relaxed) == 0 {
        if s & OUTPUT_FULL != 0 {
            // Left over from the firmware; it would be mistaken for our answer.
            // SAFETY: only takes the waiting byte. Nothing else here uses this port.
            let _ = unsafe { Port::<u8>::new(DATA).read() };
            return None;
        }
        if s & EVENT == 0 || s & INPUT_FULL != 0 {
            return None;
        }
        // SAFETY: the standard "which event?" command, to a controller the firmware lists.
        unsafe { Port::<u8>::new(COMMAND).write(QUERY) };
    }
    // A slow answer is picked up at a later tick.
    if !wait(OUTPUT_FULL, OUTPUT_FULL) {
        let n = ASKED.load(Ordering::Relaxed) + 1;
        ASKED.store(if n > ASK_ROUNDS { 0 } else { n }, Ordering::Relaxed);
        return None;
    }
    ASKED.store(0, Ordering::Relaxed);
    // SAFETY: the answer is ready.
    match unsafe { Port::<u8>::new(DATA).read() } {
        0 => None,
        n => Some(n),
    }
}

fn pressed(up: bool) {
    crate::idle::activity();
    crate::desktop::volume_button(up);
}

fn event(n: u8, now: u64) {
    COUNT.fetch_add(1, Ordering::Relaxed);
    {
        let mut r = RECENT.lock();
        if r.len() >= 16 {
            r.remove(0);
        }
        r.push((now, n));
    }
    match n {
        // Nothing happens in a bag: the buttons only work while the screen is on.
        UP_PRESSED | DOWN_PRESSED if !crate::power::asleep() => {
            let up = n == UP_PRESSED;
            *HELD.lock() = Some(Held { up, since: now, next: now + REPEAT_WAIT_MS });
            pressed(up);
        }
        UP_RELEASED | DOWN_RELEASED => {
            let mut h = HELD.lock();
            if h.is_some_and(|h| h.up == (n == UP_RELEASED)) {
                *h = None;
            }
        }
        HEAT => crate::thermal::controller_event(),
        _ => {}
    }
}

/// Take the controller's waiting events, and repeat a held button.
pub fn tick() {
    let now = crate::time::uptime_ms();
    if PRESENT.load(Ordering::Relaxed) {
        // A few at most, so a stuck flag can't hold up the power button.
        for _ in 0..4 {
            let Some(n) = next_event() else { break };
            event(n, now);
        }
    }
    let repeat = {
        let mut held = HELD.lock();
        match held.as_mut() {
            Some(h) if crate::power::asleep() || now - h.since > REPEAT_LIMIT_MS => {
                *held = None;
                None
            }
            Some(h) if now >= h.next => {
                h.next = now + REPEAT_STEP_MS;
                Some(h.up)
            }
            _ => None,
        }
    };
    if let Some(up) = repeat {
        pressed(up);
    }
}

fn switch(on: Option<bool>) -> u8 {
    crate::memory::paging::map_mmio(BUTTON_SWITCH & !0xFFF, 0x1000);
    let p = BUTTON_SWITCH as *mut u8;
    // SAFETY: mapped above; only the switch's own bit changes, as the firmware does it.
    unsafe {
        if let Some(on) = on {
            let v = p.read_volatile();
            p.write_volatile(if on { v | BUTTON_SWITCH_BIT } else { v & !BUTTON_SWITCH_BIT });
        }
        p.read_volatile()
    }
}

fn state() -> String {
    let mode = match crate::acpi::acpi_mode(false) {
        Some(true) => "the OS",
        Some(false) => "the firmware",
        None => "nobody known",
    };
    format!("controller status {:#04x}, button switch {}, events go to {mode}", status(), if switch(None) & BUTTON_SWITCH_BIT != 0 { "on" } else { "off" })
}

/// `power buttons`: what the controller sent. `on` / `off` sets its button switch, `take` asks
/// the firmware to hand its events over (both are done at start-up),
/// `sim N` pretends that event N (hex) came, or several (`d1,d2`).
pub fn command(what: Option<&str>, n: Option<&str>) -> String {
    if what == Some("sim") {
        let Some(list) = n.and_then(|n| n.split(',').map(|n| u8::from_str_radix(n, 16).ok()).collect::<Option<Vec<u8>>>()) else {
            return String::from("power buttons sim NUMBER (hex)");
        };
        for &n in &list {
            event(n, crate::time::uptime_ms());
        }
        return format!("volume buttons: {} pretend events", list.len());
    }
    let list: Vec<String> = RECENT.lock().iter().map(|(t, n)| format!("{n:#04x} at {t} ms")).collect();
    let seen = format!("{} events{}{}", COUNT.load(Ordering::Relaxed), if list.is_empty() { "" } else { ", the last: " }, list.join(", "));
    if !PRESENT.load(Ordering::Relaxed) {
        return format!("volume buttons: no such controller here; {seen}");
    }
    match what {
        Some("on") => _ = switch(Some(true)),
        Some("off") => _ = switch(Some(false)),
        // Ask the firmware to leave the events to us (until the next start).
        Some("take") => _ = crate::acpi::acpi_mode(true),
        _ => {}
    }
    format!("volume buttons: {}; {seen}", state())
}
