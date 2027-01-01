//! The switches that only a Terminal command could change before Settings > Advanced
//! (advpage.rs) came. A choice made on that page is kept in PREFS.TXT as `adv-NAME=N`; one
//! typed as a command (`touch grip off`) lasts until a restart, as ever, and the page shows it.

use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicU8, Ordering::Relaxed};

pub struct Opt {
    pub key: &'static str,
    /// The value Zarus OS starts with, and how many there are.
    pub usual: u8,
    count: u8,
    get: fn() -> u8,
    set: fn(u8),
}

/// Contacts this large are palms, by the choice (0: none are).
const PALM_SIZES: [u64; 3] = [0, 12, 8];

/// An on/off switch kept in `$flag`.
macro_rules! switch {
    ($key:literal, $usual:literal, $flag:expr) => {
        Opt { key: $key, usual: $usual, count: 2, get: || $flag.load(Relaxed) as u8, set: |v| $flag.store(v != 0, Relaxed) }
    };
}

pub static OPTS: [Opt; 12] = [
    Opt {
        key: "palms",
        usual: 2,
        count: 3,
        get: || match crate::touch::PALM_SIZE.load(Relaxed) {
            0 => 0,
            n if n > PALM_SIZES[2] => 1,
            _ => 2,
        },
        set: |v| crate::touch::set_palm(PALM_SIZES[v as usize]),
    },
    Opt { key: "grip", usual: 1, count: 2, get: || crate::touch::GRIP_ON.load(Relaxed) as u8, set: |v| crate::touch::set_grip(v != 0) },
    switch!("still", 1, crate::touch::TAP_HOLD),
    switch!("steady", 1, crate::touch::WEAK_GUARD),
    // 0: the last point of a finger, 1: the first.
    switch!("point", 1, crate::touch::FIRST_PAIR),
    // 0: all the time, 1: when the panel asks while no finger is down, 2: only when it asks.
    Opt {
        key: "reading",
        usual: 0,
        count: 3,
        get: || match (crate::touch::IRQ_GATE.load(Relaxed), crate::touch::IRQ_ALWAYS.load(Relaxed)) {
            (false, _) => 0,
            (true, false) => 1,
            (true, true) => 2,
        },
        set: |v| {
            crate::touch::set_irq_gate(v != 0);
            crate::touch::set_irq_always(v == 2);
        },
    },
    switch!("late", 0, crate::i2c_hid::REALIGN),
    switch!("springs", 1, crate::desktop::SPRINGS),
    switch!("smooth", 1, crate::desktop::DRAG_SMOOTH),
    switch!("magnifier", 1, crate::loupe::ENABLED),
    switch!("urgent", 1, crate::sched::RANKS),
    Opt { key: "swap", usual: 1, count: crate::swap::SIZES.len() as u8, get: || crate::swap::SIZE.load(Relaxed), set: |v| crate::swap::SIZE.store(v, Relaxed) },
];

const NOT_KEPT: u8 = u8::MAX;
/// What was chosen on the page.
static KEPT: [AtomicU8; OPTS.len()] = [const { AtomicU8::new(NOT_KEPT) }; OPTS.len()];

/// The value in use.
pub fn get(k: usize) -> u8 {
    (OPTS[k].get)()
}

pub fn is_usual(k: usize) -> bool {
    get(k) == OPTS[k].usual
}

/// Use `v` and keep it.
pub fn set(k: usize, v: u8) {
    if v < OPTS[k].count {
        (OPTS[k].set)(v);
        KEPT[k].store(v, Relaxed);
        crate::prefs::save();
    }
}

/// Everything as Zarus OS comes.
pub fn all_usual() {
    for (o, kept) in OPTS.iter().zip(&KEPT) {
        (o.set)(o.usual);
        kept.store(NOT_KEPT, Relaxed);
    }
    crate::prefs::save();
}

/// A line of PREFS.TXT. False: not one of these.
pub fn load_line(key: &str, value: &str) -> bool {
    let Some(name) = key.strip_prefix("adv-") else { return false };
    if let (Some(k), Ok(v)) = (OPTS.iter().position(|o| o.key == name), value.trim().parse::<u8>())
        && v < OPTS[k].count
    {
        (OPTS[k].set)(v);
        KEPT[k].store(v, Relaxed);
    }
    true
}

/// Only what isn't as usual, so that a later change of the usual reaches everyone else.
pub fn save_text() -> String {
    let mut t = String::new();
    for (o, kept) in OPTS.iter().zip(&KEPT) {
        let v = kept.load(Relaxed);
        if v != NOT_KEPT && v != o.usual {
            t += &format!("adv-{}={v}\n", o.key);
        }
    }
    t
}

/// Shell: `advanced` lists the switches, `advanced NAME N` sets and keeps one,
/// `advanced usual` puts all back.
pub fn command(name: Option<&str>, value: Option<&str>) {
    match (name, value.and_then(|v| v.parse::<u8>().ok())) {
        (Some("usual"), _) => all_usual(),
        (Some(name), Some(v)) => match OPTS.iter().position(|o| o.key == name && v < o.count) {
            Some(k) => set(k, v),
            None => {
                crate::println!("advanced: no such switch or value");
                return;
            }
        },
        (None, _) => {}
        _ => {
            crate::println!("advanced [NAME N | usual]");
            return;
        }
    }
    for (k, o) in OPTS.iter().enumerate() {
        let kept = KEPT[k].load(Relaxed);
        crate::println!("  {:<10} {} (0-{}, usual {}{})", o.key, get(k), o.count - 1, o.usual, if kept == NOT_KEPT { "" } else { ", kept" });
    }
}
