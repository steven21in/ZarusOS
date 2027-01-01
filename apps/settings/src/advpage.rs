//! Settings > Advanced: what only Terminal commands could change or show before. Groups on
//! the left, the switches of the picked one on the right (advanced.rs keeps them).
//! The graphics chip's switches are on Display & Brightness, the processor's modes on Battery.

use super::*;
use crate::advanced as adv;
use crate::codes::advpage::{OPT, DEEP, LINKS, USB, FACE, CLOSE, GRAPHICS, TOUCH, USUAL, TERMINAL, REPORT};

/// Group: name, what it is about, icon, colour, its switches.
const GROUPS: [(&str, &str, usize, Color, &[usize]); 6] = [
    ("Touch screen", "Palms, edges, steady taps", 75, IOS_BLUE, &[adv::PALMS, adv::GRIP, adv::STILL, adv::STEADY, adv::POINT, adv::READING, adv::LATE]),
    ("Movement", "Windows, dragging, magnifier", 11, PURPLE, &[adv::SPRINGS, adv::SMOOTH, adv::MAGNIFIER]),
    ("Memory", "Swap file, closing apps", 8, GREEN, &[adv::SWAP]),
    ("Processor & power", "What goes first, resting", 22, ORANGE, &[adv::URGENT]),
    ("Face ID match", "How alike a face must be", 6, Color(0x8E, 0x5C, 0xE0), &[]),
    ("Reports", "What the hardware says", 0, Color(0x7A, 0x80, 0x8C), &[]),
];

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

fn opt_switch(label: &str, k: usize) -> It {
    let on = adv::get(k) != 0;
    switch(label, on, Target::Set(OPT + 10 * k as u16 + !on as u16))
}

fn opt_choice(label: &str, names: &[&str], k: usize) -> It {
    choice(label, names, adv::get(k) as usize, OPT + 10 * k as u16)
}

fn mib(bytes: u64) -> String {
    format!("{} MB", bytes >> 20)
}

fn cards(group: usize) -> Vec<Card> {
    match group {
        0 => vec![
            wide("WHAT COUNTS AS A TOUCH", IOS_BLUE, vec![
                opt_choice("Ignore palms", &["Never", "Only large", "Usual"], adv::PALMS),
                opt_switch("Ignore the hand holding the edge", adv::GRIP),
                opt_switch("Keep a resting finger still", adv::STILL),
                opt_switch("Steady a finger when its height is unclear", adv::STEADY),
                opt_choice("Point of a finger used", &["Last", "First"], adv::POINT),
            ]),
            wide("READING THE PANEL", TEAL, vec![
                opt_choice("Look for touches", &["Always", "Less at rest", "When it asks"], adv::READING),
                opt_switch("Repair reports that come late", adv::LATE),
                note("Always is the quickest. The others save a little power, but the first touch can come late."),
            ]),
            wide("IF TOUCH ACTS UP", ORANGE, vec![
                kv("Touch screen", crate::touch::health()),
                It::Buttons(vec![button("Reset it", Look::Plain, TOUCH), button("Power it off and on", Look::Plain, TOUCH + 1)]),
            ]),
        ],
        1 => vec![
            wide("WINDOWS", PURPLE, vec![
                opt_switch("Springs", adv::SPRINGS),
                note("Windows settle with a little bounce and keep your finger's speed."),
                opt_switch("Smooth dragging", adv::SMOOTH),
                note("Evens out the steps in which the panel reports a finger."),
            ]),
            wide("TEXT", IOS_BLUE, vec![opt_switch("Magnifier", adv::MAGNIFIER), note("Hold a finger still on text to see it larger.")]),
            wide("GRAPHICS CHIP", ORANGE, vec![note("What the graphics chip draws is under Display & Brightness."), It::Buttons(vec![button("Graphics settings", Look::Blue, GRAPHICS)])]),
        ],
        2 => {
            let (total, free) = (crate::more::memory().0, crate::more::paging_free());
            let used = total.saturating_sub(free);
            let mut swap = vec![opt_choice("Swap file", &["512 MB", "1 GB", "2 GB", "3 GB"], adv::SWAP)];
            match crate::swap::usage() {
                Some((size, used)) => swap.push(kv("Now", format!("{} of {} used", mib(used), mib(size)))),
                None => swap.push(kv("Now", "Starts with the first Windows program")),
            }
            swap.push(note("A new size counts from the next restart. A smaller one gives no disk space back. Windows programs move there when memory runs low."));
            vec![
                wide("MEMORY", GREEN, vec![It::Big(mib(free), format!("free of {}", mib(total))), It::Bar(vec![((used * 1000 / total.max(1)) as u32, GREEN)])]),
                wide("SWAP", PURPLE, swap),
                wide("MAKE ROOM", ORANGE, vec![note("Closes the app you haven't seen for longest, as Zarus OS does when memory runs low. One with unsaved work stays open."), It::Buttons(vec![button("Close one app", Look::Plain, CLOSE)])]),
            ]
        }
        3 => {
            let mut rest = Vec::new();
            match crate::power::deep_idle() {
                Some(on) => rest.push(switch("Deep rest between tasks", on, Target::Set(DEEP))),
                None => rest.push(kvc("Deep rest between tasks", "Not on this processor", colors::DIM)),
            }
            match crate::power::aspm() {
                Some(on) => rest.push(switch("PCI Express power saving", on, Target::Set(LINKS))),
                None => rest.push(kvc("PCI Express power saving", "No link has it", colors::DIM)),
            }
            rest.push(switch("Pause USB during sleep", usb_rests(), Target::Set(USB)));
            rest.push(note("These three go back to usual at a restart. With USB paused, a USB keyboard or Bluetooth can't wake the Surface; the power button can."));
            vec![
                wide("PROCESSOR", IOS_BLUE, vec![opt_switch("Urgent work first", adv::URGENT), note("Sound, the picture and touch go before long jobs.")]),
                wide("UNTIL THE NEXT RESTART", ORANGE, rest),
                wide("MORE", GREEN, vec![It::Buttons(vec![button("Battery & Sleep", Look::Blue, SIDE + P_BATTERY as u16), button("Power graph", Look::Plain, CMD)])]),
            ]
        }
        4 => {
            let o = crate::face::opts();
            let name = ["Relaxed", "Balanced", "Strict", "Your own"][(o.strict as usize).min(3)];
            vec![wide("MATCH NEEDED", PURPLE, vec![
                It::Big(format!("{:.2}", o.limit as f32 / 1000.0), format!("of 1.00: {name}")),
                It::Bar(vec![(o.limit, PURPLE)]),
                It::Buttons(vec![button("- 0.01", Look::Plain, FACE), button("+ 0.01", Look::Plain, FACE + 1), button("Face ID", Look::Blue, SIDE + P_FACE as u16)]),
                note("Higher is safer, but Face ID may miss you more often. Lower lets it accept faces that are less like yours. Your PIN always works."),
            ])]
        }
        _ => {
            let some = |c: usize| It::Buttons(REPORTS.iter().enumerate().filter(|(_, r)| r.2 == c).map(|(k, r)| button(r.0, Look::Plain, REPORT + k as u16)).collect());
            vec![
                wide("SYSTEM", IOS_BLUE, vec![some(0)]),
                wide("HARDWARE", ORANGE, vec![some(1)]),
                wide("NETWORK AND START-UP", GREEN, vec![some(2)]),
                wide("ABOUT THESE", TEAL, vec![note("Each opens the Terminal and runs its command there. They only show things and change nothing."), It::Buttons(vec![button("Open the Terminal", Look::Blue, TERMINAL)])]),
            ]
        }
    }
}

pub(super) fn describe() -> Pg {
    if !crate::accounts::is_admin() {
        return Pg {
            status: String::from("For people allowed to change settings"),
            list: "Advanced",
            empty: "Only people allowed to change settings can use this page.",
            ..Pg::default()
        };
    }
    let sel = pick(P_ADVANCED, GROUPS.len());
    let changed = |opts: &[usize]| opts.iter().filter(|&&k| !adv::is_usual(k)).count();
    let rows = GROUPS
        .iter()
        .enumerate()
        .filter(|(_, g)| crate::more::app_there(g.2)) // (Face ID's icon is its number; the others are always there)
        .map(|(k, (name, about, icon, color, opts))| {
            let n = changed(opts);
            row(Pic::Symbol(*icon, *color), name, about, &if n == 0 { String::new() } else { format!("{n} changed") }, ORANGE, k, sel)
        })
        .collect();
    let n: usize = GROUPS.iter().map(|g| changed(g.4)).sum();
    Pg {
        status: if n == 0 { String::from("Everything as usual") } else { format!("{} changed from the usual", plural(n, "setting")) },
        dot: Some(if n == 0 { GREEN } else { ORANGE }),
        buttons: if n == 0 { Vec::new() } else { vec![button("Back to usual", Look::Plain, USUAL)] },
        list: "Advanced",
        rows,
        cards: cards(sel),
        ..Pg::default()
    }
}

fn usb_rests() -> bool {
    crate::power::STOP_USB_IN_SLEEP.load(Ordering::Relaxed)
}

