//! Settings > Wallpaper & Themes, in four tabs: ready-made themes; the wallpaper (our
//! pictures, the person's photo, plain colours, and what the screen shows now); accent
//! colours; fonts and icon styles. theme.rs and wallpaper.rs make and keep it all;
//! SETTINGS.EXE (apps/settings) draws the page, here is what a tap does.

use super::*;
use crate::{theme, wallpaper};
use super::super::codes::lookpage::{FIT, LOCK, DAILY, TABS, THEME, ACCENT, FONT, ICONS, LOOK};
pub(in super::super) use super::super::codes::lookpage::FIRST;
pub(super) use super::super::codes::lookpage::ADD;

// Touch codes inside `Target::Set`.
pub(in super::super) const LAST: u16 = 20919;

const T_WALLPAPER: usize = 1;

/// Open on the tab with the wallpapers.
pub(in super::super) fn show_wallpapers() {
    super::TABS[P_LOOK as usize].store(T_WALLPAPER as u8, Ordering::Relaxed);
}

/// The Gallery's number for the shell's `open`.
const OPEN_GALLERY: &str = "open 14";

/// Open the Gallery to choose a photo there.
fn add() {
    ui::type_line(OPEN_GALLERY);
    super::super::super::notify(Some(GALLERY_TILE), "Wallpaper", "Open a photo, then choose Wallpaper under it");
}

pub(in super::super) fn tap(d: &mut Desk, code: u16) {
    if (TABS..TABS + 4).contains(&code) {
        super::TABS[P_LOOK as usize].store((code - TABS) as u8, Ordering::Relaxed);
        return super::super::draw(d);
    }
    // (Its answer needs the desktop: said by a thread of its own.)
    if crate::accounts::current_account().guest {
        let _ = crate::sched::spawn(|| notify(None, "Settings", "Guests can't change the look"));
        return;
    }
    let flip = |p: &AtomicU8| prefs::set(p, 1 - p.load(Ordering::Relaxed).min(1));
    match code {
        ADD => {
            let _ = crate::sched::spawn(add);
            return;
        }
        c if (FIT..FIT + 3).contains(&c) => {
            prefs::set(&wallpaper::FIT, (c - FIT) as u8);
            if wallpaper::CHOICE.load(Ordering::Relaxed) == wallpaper::PHOTO {
                wallpaper::refresh();
            }
        }
        LOCK => flip(&wallpaper::LOCK),
        DAILY => {
            flip(&wallpaper::DAILY);
            if wallpaper::daily() {
                wallpaper::refresh();
            }
        }
        c if c == FIRST + wallpaper::PHOTO as u16 && !wallpaper::has_photo() => {
            let _ = crate::sched::spawn(add);
            return;
        }
        c if c <= FIRST + wallpaper::PHOTO as u16 => {
            wallpaper::DAILY.store(0, Ordering::Relaxed);
            wallpaper::choose((c - FIRST) as u8);
        }
        c if (THEME..THEME + theme::THEMES.len() as u16).contains(&c) => theme::apply(&theme::THEMES[(c - THEME) as usize]),
        c if (ACCENT..ACCENT + theme::ACCENTS.len() as u16).contains(&c) => theme::choose(&theme::ACCENT, (c - ACCENT) as u8),
        c if (LOOK..LOOK + theme::LOOKS.len() as u16).contains(&c) => theme::choose(&theme::LOOK, (c - LOOK) as u8),
        c if (FONT..FONT + theme::FONTS.len() as u16).contains(&c) => theme::choose(&theme::FONT, (c - FONT) as u8),
        c if (ICONS..ICONS + theme::STYLES.len() as u16).contains(&c) => theme::choose(&theme::ICONS, (c - ICONS) as u8),
        _ => return,
    }
    super::super::draw(d);
}
