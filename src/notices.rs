//! What each app's notifications may do (Settings > Notifications): pop up a card, only
//! light the dot in the menu bar, or nothing at all, and whether they make a sound,
//! and which (tunes.rs).
//! Android's idea of a level for each kind of notification; no code is taken from it.
//! The choices are kept in PREFS.TXT, one `notify-NAME=value` a line, and
//! `tune-NAME=bell` where the sound isn't the usual one.

use alloc::format;
use alloc::string::String;
use crate::tunes::TUNES;
use core::sync::atomic::{AtomicU8, AtomicU32, Ordering::Relaxed};

/// How an app's notification shows.
pub const OFF: u8 = 0;
/// In the list under the menu bar's dot only.
pub const SILENT: u8 = 1;
/// Also as a card at the top of the screen for a few seconds.
pub const POPUP: u8 = 2;
pub const SHOWS: [&str; 3] = ["Off", "Silent", "Pop up"];
/// Added to the above: with a sound.
const SOUND: u8 = 4;

/// Something that sends notifications.
pub struct Source {
    /// In PREFS.TXT, and for the shell.
    pub key: &'static str,
    pub name: &'static str,
    /// What it tells.
    pub about: &'static str,
    /// Symbol in icons.rs. An app's is its number in desktop.rs' TILES.
    pub icon: usize,
    pub color: (u8, u8, u8),
    usual: u8,
    /// A warning that can be silent, but not off.
    pub warning: bool,
}

const fn app(key: &'static str, name: &'static str, about: &'static str, icon: usize, color: (u8, u8, u8)) -> Source {
    Source { key, name, about, icon, color, usual: SILENT, warning: false }
}

pub const BATTERY: usize = 0;
const CHARGER: usize = 1;
const ANTIVIRUS: usize = 2;
const FIREWALL: usize = 3;
const PRIVACY: usize = 4;
const APPS: usize = 5;
const FILES: usize = 6;
const CLIPBOARD: usize = 7;
const CAMERA: usize = 8;
const GALLERY: usize = 9;
const DRAW: usize = 10;
const EDITOR: usize = 11;
const MUSIC: usize = 12;
const VIDEO: usize = 13;
const BROWSER: usize = 14;
const WIFI: usize = 15;
const BLUETOOTH: usize = 16;
const SYSTEM: usize = 17;

// Silent unless chosen otherwise: the owner wanted no cards over the apps, except for a
// battery running low.
pub const SOURCES: [Source; 18] = [
    Source { usual: POPUP, warning: true, ..app("battery", "Battery warnings", "Running low", 22, (0xE0, 0x4A, 0x4A)) },
    app("charger", "Charger", "Plugged in or out", 22, (0x34, 0xB0, 0x52)),
    Source { warning: true, ..app("antivirus", "Antivirus", "Malware found", 72, (0x2E, 0xA0, 0x4E)) },
    app("firewall", "Firewall", "Blocked apps", 29, (0xE0, 0x6A, 0x2A)),
    Source { warning: true, ..app("privacy", "Camera and mic", "In use by an app", 28, (0x2F, 0x6E, 0xE6)) },
    app("apps", "Apps and installs", "Added, removed", 11, (0x2B, 0x5D, 0x9E)),
    app("files", "Files", "Copied, moved", 10, (0x2A, 0x8C, 0xE8)),
    app("clipboard", "Screenshots, paste", "Saved, can't paste", 43, (0x7A, 0x80, 0x8C)),
    app("camera", "Camera", "Taking photos", 1, (0x3C, 0xA5, 0x5C)),
    app("gallery", "Gallery", "Albums, collages", 14, (0xE0, 0x4F, 0x7F)),
    app("draw", "Draw", "Can't open", 2, (0xE8, 0x9A, 0x2C)),
    app("editor", "Text Editor", "Can't open", 15, (0x1E, 0x9E, 0xB8)),
    app("music", "Music", "Can't play", 16, (0xE2, 0x3B, 0x5A)),
    app("video", "Video", "Can't play", 17, (0xE8, 0x7A, 0x2C)),
    app("browser", crate::desktop::BROWSER_NAME, "When it can't start", 13, (0x5B, 0x5C, 0xE6)),
    app("wifi", "Wi-Fi", "Connected", 3, (0x2F, 0x7D, 0xE1)),
    app("bluetooth", "Bluetooth", "Keyboard on, off", 4, (0x1F, 0x5F, 0xC8)),
    app("system", "System", "Everything else", 7, (0x6E, 0x74, 0x7F)),
];

static CHOICE: [AtomicU8; SOURCES.len()] = {
    let mut a = [const { AtomicU8::new(0) }; SOURCES.len()];
    let mut k = 0;
    while k < a.len() {
        a[k] = AtomicU8::new(SOURCES[k].usual);
        k += 1;
    }
    a
};
/// The sound of each: its place in TUNES.
static TUNE: [AtomicU8; SOURCES.len()] = [const { AtomicU8::new(0) }; SOURCES.len()];
/// How many each has sent since start-up, also those that were off.
static SENT: [AtomicU32; SOURCES.len()] = [const { AtomicU32::new(0) }; SOURCES.len()];

/// Who sent a notification: by its title where an app speaks for something else, then by
/// the app's number in TILES.
pub fn source(tile: Option<usize>, title: &str) -> usize {
    match title {
        "Battery" | "Low battery" => return BATTERY,
        "Charging" | "On battery" => return CHARGER,
        "Camera on" | "Microphone on" => return PRIVACY,
        "Firewall" => return FIREWALL,
        "Antivirus" | "Ransomware protection" | "Couldn't delete it" => return ANTIVIRUS,
        "Paste" | "Screenshot" => return CLIPBOARD,
        "App Manager" | "Windows programs" | "Install" | "Uninstall" | "Uninstalled" | "Reset" | "Terminate" => return APPS,
        "Profile photo" => return SYSTEM,
        t if t.starts_with("Malware") => return ANTIVIRUS,
        t if t.starts_with("Install a ") => return APPS,
        _ => {}
    }
    match tile {
        Some(1) => CAMERA,
        Some(2) => DRAW,
        Some(3) => WIFI,
        Some(4) => BLUETOOTH,
        Some(10) => FILES,
        Some(11) => APPS,
        Some(13) => BROWSER,
        Some(14) => GALLERY,
        Some(15) => EDITOR,
        Some(16) => MUSIC,
        Some(17) => VIDEO,
        Some(18) => APPS,
        _ => SYSTEM,
    }
}

/// OFF, SILENT or POPUP.
pub fn shows(k: usize) -> u8 {
    CHOICE[k].load(Relaxed) & 3
}

/// The sound switch; an app that is off makes none all the same.
pub fn sound(k: usize) -> bool {
    CHOICE[k].load(Relaxed) & SOUND != 0
}

/// One more from `k`: how it shows and whether it is heard.
pub fn count(k: usize) -> (u8, bool) {
    SENT[k].fetch_add(1, Relaxed);
    (shows(k), sound(k) && shows(k) != OFF)
}

pub fn sent(k: usize) -> u32 {
    SENT[k].load(Relaxed)
}

/// All of them, to see that something came in.
pub fn sent_all() -> u32 {
    SENT.iter().fold(0, |a, s| a.wrapping_add(s.load(Relaxed)))
}

fn valid(k: usize, v: u8) -> bool {
    v & 3 <= POPUP && v <= SOUND + POPUP && !(SOURCES[k].warning && v & 3 == OFF)
}

fn put(k: usize, v: u8) -> bool {
    let ok = valid(k, v);
    if ok {
        CHOICE[k].store(v, Relaxed);
        crate::prefs::save();
    }
    ok
}

pub fn set_shows(k: usize, how: u8) -> bool {
    put(k, how | CHOICE[k].load(Relaxed) & SOUND)
}

pub fn set_sound(k: usize, on: bool) {
    put(k, shows(k) | if on { SOUND } else { 0 });
}

pub fn tune(k: usize) -> usize {
    TUNE[k].load(Relaxed) as usize
}

pub fn set_tune(k: usize, tune: usize) {
    if tune < TUNES.len() {
        TUNE[k].store(tune as u8, Relaxed);
        crate::prefs::save();
    }
}

/// "Pop up, Bell", for the list.
pub fn text(k: usize) -> String {
    let s = SHOWS[shows(k) as usize];
    if sound(k) && shows(k) != OFF { format!("{s}, {}", TUNES[tune(k)].name) } else { String::from(s) }
}

/// A line of PREFS.TXT. True: it was one of these.
pub fn load_line(key: &str, value: &str) -> bool {
    if let Some(name) = key.strip_prefix("tune-") {
        if let (Some(k), Some(t)) = (SOURCES.iter().position(|s| s.key == name), TUNES.iter().position(|t| t.key == value.trim())) {
            TUNE[k].store(t as u8, Relaxed);
        }
        return true;
    }
    let Some(name) = key.strip_prefix("notify-") else { return false };
    if let (Some(k), Ok(v)) = (SOURCES.iter().position(|s| s.key == name), value.trim().parse::<u8>())
        && valid(k, v)
    {
        CHOICE[k].store(v, Relaxed);
    }
    true
}

/// Only what isn't as usual, so that a later change of the usual reaches everyone else.
pub fn save_text() -> String {
    let mut t = String::new();
    for (k, s) in SOURCES.iter().enumerate() {
        let v = CHOICE[k].load(Relaxed);
        if v != s.usual {
            t += &format!("notify-{}={v}\n", s.key);
        }
        if tune(k) != 0 {
            t += &format!("tune-{}={}\n", s.key, TUNES[tune(k)].key);
        }
    }
    t
}

/// Shell: `notices` lists the choices, `notices APP off|silent|popup [TUNE]` changes one,
/// `notices usual` puts all back.
pub fn command(rest: &str) {
    let mut w = rest.split_whitespace();
    let Some(name) = w.next() else {
        for (k, s) in SOURCES.iter().enumerate() {
            crate::println!("{:<10} {:<14} {} since start-up", s.key, text(k), sent(k));
        }
        return;
    };
    if name == "usual" {
        for (c, s) in CHOICE.iter().zip(&SOURCES) {
            c.store(s.usual, Relaxed);
        }
        for t in &TUNE {
            t.store(0, Relaxed);
        }
        crate::prefs::save();
        crate::println!("notices: all as usual");
        return;
    }
    let how = match w.next() {
        Some("off") => Some(OFF),
        Some("silent") => Some(SILENT),
        Some("popup") => Some(POPUP),
        _ => None,
    };
    let (Some(k), Some(how)) = (SOURCES.iter().position(|s| s.key == name), how) else {
        crate::println!("notices [APP off|silent|popup [TUNE]] | usual; `notices` lists the apps");
        crate::println!("tunes: {}", TUNES.map(|t| t.key).join(" "));
        return;
    };
    // `sound`: with the tune it has.
    let word = w.next();
    let tune = TUNES.iter().position(|t| Some(t.key) == word);
    if let Some(t) = tune {
        set_tune(k, t);
    }
    let on = if tune.is_some() || word == Some("sound") { SOUND } else { 0 };
    if put(k, how | on) {
        crate::println!("notices: {name} {}", text(k));
    } else {
        crate::println!("notices: {name} can be silent, but not off");
    }
}
