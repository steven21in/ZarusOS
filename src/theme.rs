//! Themes: a wallpaper (wallpaper.rs), an accent colour, a font, an icon style and a dark
//! or light look (lightlook.rs) that
//! belong together. Each of them can also be chosen by itself; Settings > Wallpaper &
//! Themes does both.
//!
//! Inter is built in. The other fonts are system files (\ZARUS\FONTS\, made by
//! tools/mkthemefonts.py), read when they are first wanted and kept.

use crate::framebuffer::{self, Color};
use crate::{lightlook, prefs, wallpaper};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU8, Ordering::Relaxed};

/// Dark, light, or light by day (`LOOKS`).
pub static LOOK: AtomicU8 = AtomicU8::new(0);
pub static ACCENT: AtomicU8 = AtomicU8::new(0);
pub static FONT: AtomicU8 = AtomicU8::new(0);
pub static ICONS: AtomicU8 = AtomicU8::new(0);

pub const ACCENTS: [(&str, Color); 8] = [
    ("Blue", Color(0x0A, 0x84, 0xFF)),
    ("Green", Color(0x30, 0xB1, 0x58)),
    ("Pink", Color(0xE8, 0x58, 0x8C)),
    ("Orange", Color(0xF0, 0x8A, 0x24)),
    ("Purple", Color(0xA3, 0x5C, 0xF0)),
    ("Teal", Color(0x1F, 0xA3, 0xB5)),
    ("Red", Color(0xE8, 0x45, 0x3C)),
    ("Grey", Color(0x7D, 0x84, 0x94)),
];

/// The fonts' names and files. ("Serif" and "Soft" are made from Source Serif and
/// Quicksand: their licence keeps those names for the originals, see NOTICE.)
pub const FONTS: [(&str, &str); framebuffer::FONTS] =
    [("Inter", ""), ("Figtree", "FIGTREE"), ("Space Grotesk", "GROTESK"), ("Nunito", "NUNITO"), ("Serif", "SERIF"), ("Soft", "SOFT")];

pub const STYLES: [&str; 6] = ["Classic", "Flat", "Round", "Outline", "Soft", "Mono"];

pub const LOOKS: [&str; 3] = ["Dark", "Light", "By the hour"];

pub struct Theme {
    pub name: &'static str,
    /// Numbers in wallpaper::NAMES, ACCENTS, FONTS and STYLES.
    pub wallpaper: u8,
    pub accent: u8,
    pub font: u8,
    pub icons: u8,
    /// Number in LOOKS.
    pub look: u8,
}

const fn theme(name: &'static str, wallpaper: u8, accent: u8, font: u8, icons: u8, look: u8) -> Theme {
    Theme { name, wallpaper, accent, font, icons, look }
}

pub const THEMES: [Theme; 8] = [
    theme("Zarus OS", 0, 0, 0, 0, 0),
    theme("Mountain", 1, 3, 1, 1, 0),
    theme("Aurora", 2, 1, 2, 3, 0),
    theme("Lagoon", 3, 5, 1, 2, 0),
    theme("Meadow", 4, 1, 3, 2, 1),
    theme("Dunes", 5, 3, 4, 1, 1),
    theme("Blossom", 6, 2, 5, 4, 1),
    theme("Graphite", 7, 7, 0, 5, 0),
];

/// The theme everything chosen belongs to (None: a mix of the person's own).
pub fn now() -> Option<usize> {
    let is = [&wallpaper::CHOICE, &ACCENT, &FONT, &ICONS, &LOOK].map(|p| p.load(Relaxed));
    THEMES.iter().position(|t| [t.wallpaper, t.accent, t.font, t.icons, t.look] == is)
}

pub fn accent() -> Color {
    ACCENTS[(ACCENT.load(Relaxed) as usize).min(ACCENTS.len() - 1)].1
}

/// A shade of the standard blue (a selected row, a pressed button) as the same shade of
/// the accent colour.
pub fn tint(c: Color) -> Color {
    if ACCENT.load(Relaxed) == 0 {
        return c;
    }
    lightlook::tint(c, accent())
}

/// Read font `k` if it isn't there yet (this uses the drive).
fn fetch(k: usize) -> bool {
    if framebuffer::has_font(k) {
        return true;
    }
    let path = alloc::format!("ZARUS\\FONTS\\{}.BIN", FONTS[k].1);
    let ok = crate::fat::boot_volume().and_then(|(v, _)| v.read_path(&path)).ok().flatten().is_some_and(|b| framebuffer::add_font(k, b));
    if !ok {
        crate::println!("theme: {path} is missing or damaged, {} stays", FONTS[0].0);
    }
    ok
}

/// Read all fonts, for the page that shows them; then draw it again.
pub fn fetch_all() {
    static BUSY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
    if (0..FONTS.len()).all(framebuffer::has_font) || BUSY.swap(true, Relaxed) {
        return;
    }
    // (BUSY stays set when one is missing: it wouldn't be there the next time either.)
    let _ = crate::sched::spawn(|| {
        if (0..FONTS.len()).fold(true, |all, k| fetch(k) && all) {
            BUSY.store(false, Relaxed);
        }
        crate::desktop::redraw_settings();
    });
}

/// Whether the look chosen is the light one now.
fn is_light() -> bool {
    match LOOK.load(Relaxed) {
        0 => false,
        1 => true,
        _ => crate::time::local_seconds().is_some_and(|s| (7..19).contains(&(s / 3600 % 24))),
    }
}

/// "By the hour": it is time for the other look.
pub fn hourly() {
    if LOOK.load(Relaxed) == 2 && is_light() != lightlook::ON.load(Relaxed) {
        refresh();
    }
}

fn refresh() {
    let _ = crate::sched::spawn_named("Theme", || {
        load();
        crate::desktop::wallpaper_changed();
    });
}

/// Draw with the font, the icons and the look chosen, from now on.
pub fn load() {
    lightlook::ON.store(is_light(), Relaxed);
    let k = (FONT.load(Relaxed) as usize).min(FONTS.len() - 1);
    framebuffer::use_font(if fetch(k) { k } else { 0 });
    crate::icons::set_style(ICONS.load(Relaxed));
    crate::desktop::progwin::look_changed();
}

/// Something chosen by itself: `what` becomes `v`, everywhere.
pub fn choose(what: &AtomicU8, v: u8) {
    prefs::set(what, v);
    refresh();
}

pub fn apply(t: &Theme) {
    wallpaper::DAILY.store(0, Relaxed);
    ACCENT.store(t.accent, Relaxed);
    FONT.store(t.font, Relaxed);
    ICONS.store(t.icons, Relaxed);
    LOOK.store(t.look, Relaxed);
    // (It loads the font and the icons too, once the picture is ready: all changes at once.)
    wallpaper::choose(t.wallpaper);
}

/// Shell: `theme` (what it is), `theme NAME`, `theme accent|font|icons|look NAME`.
pub fn command(rest: &str) {
    let rest = rest.trim();
    let find = |names: Vec<&str>, n: &str| names.iter().position(|x| x.eq_ignore_ascii_case(n.trim())).map(|k| k as u8);
    let (word, name) = rest.split_once(' ').unwrap_or((rest, ""));
    let part = match word {
        "accent" => Some((&ACCENT, ACCENTS.map(|a| a.0).to_vec())),
        "font" => Some((&FONT, FONTS.map(|f| f.0).to_vec())),
        "icons" => Some((&ICONS, STYLES.to_vec())),
        "look" => Some((&LOOK, LOOKS.to_vec())),
        _ => None,
    };
    match part {
        Some((what, names)) => match find(names.clone(), name) {
            Some(v) => choose(what, v),
            None => crate::println!("theme {word} {}", names.join(" | ")),
        },
        None if rest.is_empty() => {}
        None => match THEMES.iter().find(|t| t.name.eq_ignore_ascii_case(rest)) {
            Some(t) => apply(t),
            None => crate::println!("theme {} | accent NAME | font NAME | icons NAME | look NAME", THEMES.each_ref().map(|t| t.name).join(" | ")),
        },
    }
    let at = |p: &AtomicU8| p.load(Relaxed) as usize;
    crate::println!("theme: {}, accent {}, font {}, icons {}, look {}", now().map_or("your own", |k| THEMES[k].name), ACCENTS[at(&ACCENT)].0, FONTS[at(&FONT)].0, STYLES[at(&ICONS)], LOOKS[at(&LOOK)]);
}
