//! Settings > Advanced: what only Terminal commands could change or show before. Groups on
//! the left, the switches of the picked one on the right (advanced.rs keeps them).
//! The graphics chip's switches are on Display & Brightness, the processor's modes on Battery.
//! SETTINGS.EXE (apps/settings) draws the page, here is what a tap does.

use super::*;
use crate::advanced as adv;
use super::super::codes::advpage::{OPT, DEEP, LINKS, USB, FACE, CLOSE, GRAPHICS, TOUCH, USUAL, TERMINAL, REPORT};

// Touch codes inside `Target::Set`.
pub(in super::super) const FIRST: u16 = 21000;
pub(in super::super) const LAST: u16 = 21299;

/// Button, the command it runs in the Terminal, by card.
const REPORTS: [(&str, &str, usize); 15] = [
    ("Processor", "cpu", 0),
    ("Memory", "mem", 0),
    ("Temperature", "temp", 0),
    ("Threads", "threads", 0),
    ("Wake-ups", "wakeups", 0),
    ("Touch screen", "touchscreen", 1),
    ("Graphics chip", "gpu", 1),
    ("USB", "usb", 1),
    ("PCI", "pci", 1),
    ("Sound chip", "sound chip", 1),
    ("Drives", "ssd", 1),
    ("Network", "ip", 2),
    ("Bluetooth", "bt", 2),
    ("Update", "update status", 2),
    ("Last restart", "power last", 2),
];

/// The page asks for a face match between these (x1000): lower would let others in.
const FACE_FROM: u32 = 350;
const FACE_TO: u32 = 700;

fn usb_rests() -> bool {
    crate::power::STOP_USB_IN_SLEEP.load(Ordering::Relaxed)
}

/// Do `f` on a thread of its own, one at a time, then draw the page again.
fn aside(f: impl FnOnce() + Send + 'static) {
    static WORKING: AtomicBool = AtomicBool::new(false);
    if WORKING.swap(true, Ordering::Relaxed) {
        return;
    }
    let _ = crate::sched::spawn(move || {
        f();
        WORKING.store(false, Ordering::Relaxed);
        redraw_soon();
    });
}

/// Show the Terminal and run `line` there, as if typed.
fn in_terminal(line: &'static str) {
    let _ = crate::sched::spawn(move || {
        use crate::xhci::{Key, MOD_CTRL};
        show(View::Terminal);
        // Ctrl+U and Ctrl+K: what was half typed there goes first.
        crate::shell::key(Key::Shortcut(MOD_CTRL, 0x18));
        crate::shell::key(Key::Shortcut(MOD_CTRL, 0x0E));
        ui::type_text(line);
        crate::shell::key(Key::Enter);
    });
}

pub(in super::super) fn tap(d: &mut Desk, code: u16) {
    if !crate::accounts::is_admin() {
        return;
    }
    match code {
        c if (OPT..OPT + 10 * adv::OPTS.len() as u16).contains(&c) => adv::set(((c - OPT) / 10) as usize, ((c - OPT) % 10) as u8),
        DEEP => {
            let on = crate::power::deep_idle() == Some(true);
            crate::println!("settings: {}", crate::power::set_idle(!on));
        }
        LINKS => {
            let on = crate::power::aspm() == Some(true);
            crate::println!("settings: {}", crate::power::set_aspm(!on));
        }
        USB => {
            crate::println!("settings: {}", crate::power::set_usb_in_sleep(!usb_rests()));
        }
        c if c == FACE || c == FACE + 1 => {
            let now = crate::face::opts().limit;
            let new = if c == FACE { now.saturating_sub(10).max(FACE_FROM.min(now)) } else { (now + 10).min(FACE_TO.max(now)) };
            // (It is written to the disk.)
            return aside(move || crate::face::set_limit(new as f32 / 1000.0));
        }
        CLOSE => {
            return aside(|| {
                let t = crate::memkeep::command("close");
                notify(None, "Memory", &t);
            });
        }
        GRAPHICS => {
            let _ = crate::sched::spawn(|| open_settings(if page_of("graphics").is_some() { "graphics" } else { "display" }));
            return;
        }
        TOUCH => crate::touch::reset(),
        c if c == TOUCH + 1 => crate::touch::power_cycle_soon(),
        USUAL => {
            return super::super::super::ask_in(d, "Put these settings back to usual?", "The switches on this page go back to how Zarus OS comes. Face ID and your other settings stay.", "Back to usual", || {
                adv::all_usual();
                redraw_soon();
            });
        }
        TERMINAL => {
            let _ = crate::sched::spawn(|| show(View::Terminal));
            return;
        }
        c if (REPORT..REPORT + REPORTS.len() as u16).contains(&c) => return in_terminal(REPORTS[(c - REPORT) as usize].1),
        _ => return,
    }
    super::super::draw(d);
}
