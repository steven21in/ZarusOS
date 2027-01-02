//! Settings: an iPad-style window with two columns of icons (search, the account,
//! grouped pages) and the chosen page on the right as grouped rows.
//!
//! Pages with switches and sliders are drawn here; the others are lists of rows
//! (`appscreens::Section`), shared with the Wi-Fi, Bluetooth, Face ID and System apps.

use super::*;
use crate::at_settings::PAGE;
use alloc::vec;
use crate::codes::settings::{SIDE, SEARCH, P_WIFI, P_BT, P_KEYBOARD, P_FACE, P_ABOUT, P_STORAGE, P_PRIVACY, P_FIREWALL, P_APPS, P_SOUND, P_LOOK, P_ANTIVIRUS, P_ADVANCED, PW_LOW, PW_REOPEN, PW_GRACE, PV_DOT, PV_CLEAR, ACC_NAME, ACC_PERSON, ACC_ADD, ACC_GUEST, ACC_SWITCH, SG_ON, SG_SEE, LK_SET, LK_REMOVE};
pub(super) use crate::codes::settings::{P_ACCOUNT, P_DISPLAY, P_BATTERY, P_LOCK, P_NOTICES};

const SIDE_BG: Color = Color(0x19, 0x1C, 0x25);
const LINE: Color = Color(0x2A, 0x2F, 0x3B);

#[path = "fwpage.rs"]
mod fwpage;
#[path = "apppage.rs"]
mod apppage;
#[path = "setpages.rs"]
mod setpages;
/// Title, icon symbol (icons.rs) and badge colour of each page.
const PAGES: [(&str, usize, Color); 18] = [
    ("Account", 25, Color(0x6E, 0x78, 0x96)),
    ("Wi-Fi", 3, Color(0x2F, 0x7D, 0xE1)),
    ("Bluetooth", 4, Color(0x1F, 0x5F, 0xC8)),
    ("Display & Brightness", 20, Color(0x58, 0x56, 0xD6)),
    ("Keyboard", 21, Color(0x7A, 0x80, 0x8C)),
    ("Battery & Sleep", 22, Color(0x34, 0xB0, 0x52)),
    ("Face ID", 6, Color(0x8E, 0x5C, 0xE0)),
    ("Lock Screen & PIN", 23, Color(0xE0, 0x4A, 0x4A)),
    ("About", 8, Color(0x7A, 0x80, 0x8C)),
    ("Storage", 24, Color(0x7A, 0x80, 0x8C)),
    ("Privacy", 28, Color(0x2F, 0x6E, 0xE6)),
    ("Firewall", 29, Color(0xE0, 0x6A, 0x2A)),
    ("Apps", 11, Color(0x8E, 0x5C, 0xE0)),
    ("Sound", 30, Color(0xE6, 0x3E, 0x62)),
    ("Wallpaper & Themes", 70, Color(0xD1, 0x4F, 0xA0)),
    ("Antivirus", 72, Color(0x2E, 0xA0, 0x4E)),
    ("Notifications", 73, Color(0xD6, 0x45, 0x45)),
    ("Advanced", 74, Color(0x5B, 0x67, 0x7D)),
];

/// The sidebar's pages, two to a row, under the row with search and the account.
const SIDE_ROWS: [&[u8]; 9] = [&[P_WIFI, P_BT], &[P_DISPLAY, P_LOOK], &[P_SOUND, P_KEYBOARD], &[P_BATTERY, P_FACE], &[P_LOCK, P_PRIVACY], &[P_FIREWALL, P_ANTIVIRUS], &[P_APPS, P_STORAGE], &[P_NOTICES, P_ADVANCED], &[P_ABOUT]];


/// The sidebar is the same narrow rail of icons on every page, so nothing moves when
/// switching. The page itself shows its name. Two columns: the touch panel gives heights
/// in steps of about 68 px, and one column of 14 icons put them 48 px apart, so some could
/// not be hit at all (Display went to Bluetooth or Keyboard).
pub(super) fn sidebar_w(d: &Desk) -> usize {
    d.bar * 11 / 4
}

/// Everything: sidebar and page.
pub(super) fn draw(d: &mut Desk) {
    let was = framebuffer::with_console(|c| c.set_hidden(true)).unwrap_or(false);
    clear_content(d);
    d.app_hits.clear();
    draw_sidebar(d);
    draw_page(d);
    let a = d.win;
    framebuffer::with_console(|c| {
        c.set_hidden(was);
        c.show_rect(a.x, a.y, a.w, a.h);
    });
}

/// Only the page again (a list on it scrolled): the sidebar stays as it is.
pub(super) fn draw_scrolled(d: &mut Desk) {
    let was = framebuffer::with_console(|c| c.set_hidden(true)).unwrap_or(false);
    let t0 = crate::time::uptime_us();
    draw_page(d);
    let t1 = crate::time::uptime_us();
    let a = d.win;
    let sw = sidebar_w(d);
    framebuffer::with_console(|c| {
        c.set_hidden(was);
        c.show_rect(a.x + sw + 1, a.y, a.w - sw - 1, a.h);
    });
    super::scrolllist::stat(1, t1 - t0);
    super::scrolllist::stat(2, crate::time::uptime_us() - t1);
}

fn draw_sidebar(d: &mut Desk) {
    let a = d.win;
    let sw = sidebar_w(d);
    let small = d.small;
    let page = PAGE.load(Ordering::Relaxed);
    d.app_hits.retain(|(_, t)| !matches!(t, Target::Set(c) if *c < 200));
    framebuffer::with_console(|c| {
        c.fill_rect(a.x, a.y, sw, a.h, SIDE_BG);
        c.fill_rect(a.x + sw, a.y, 1, a.h, LINE);
    });
    // Search and the account picture, then the pages. The cells touch each other, so a
    // finger between two icons still picks one.
    let cw = (sw - 8) / 2;
    let top = a.y + d.bar / 8;
    let rh = (a.h.saturating_sub(d.bar / 4) / (SIDE_ROWS.len() + 1)).min(d.bar * 2);
    let cell = |row: usize, col: usize| Rect { x: a.x + 4 + col * cw, y: top + row * rh, w: cw, h: rh };
    // The chosen icon's blue square, in the middle of its cell.
    let sq = cw.min(rh) - 4;
    let mark = |r: Rect, sel: bool| {
        if sel {
            aa_round(r.x + (r.w - sq) / 2, r.y + (r.h - sq) / 2, sq, sq, sq / 4, accent(), SIDE_BG);
            accent()
        } else {
            SIDE_BG
        }
    };
    // Search opens Spotlight, which also finds settings.
    let r = cell(0, 0);
    let ms = sq / 2;
    draw_magnifier(r.x + (r.w - ms) / 2, r.y + (r.h - ms) / 2, ms, colors::DIM);
    d.app_hits.push((r, Target::Set(SEARCH)));
    let r = cell(0, 1);
    let bg = mark(r, page == P_ACCOUNT);
    let av = sq * 7 / 10;
    let (ax, ay) = (r.x + (r.w - av) / 2, r.y + (r.h - av) / 2);
    if !crate::photos::draw_round(crate::accounts::current(), ax + av / 2, ay + av / 2, av / 2) {
        let me = crate::accounts::current_account();
        let mc = crate::accounts::color(&me);
        aa_round(ax, ay, av, av, av / 2, mc, bg);
        let ini = crate::accounts::initial(&me.name);
        let iw = framebuffer::text_width(&ini, small, true);
        framebuffer::with_console(|c| c.draw_text_sized(ax + av.saturating_sub(iw) / 2, ay + av.saturating_sub(small.val()) / 2, &ini, colors::TEXT, mc, small, true));
    }
    d.app_hits.push((r, Target::Set(SIDE + P_ACCOUNT as u16)));
    let camera = crate::more::app_there(setpages::FACE_APP);
    for (k, row) in SIDE_ROWS.iter().enumerate() {
        for (col, &p) in row.iter().enumerate().filter(|(_, p)| camera || **p != P_FACE) {
            let (_, icon, color) = PAGES[p as usize];
            let r = cell(k + 1, col);
            let bg = mark(r, p == page);
            let bs = sq * 18 / 25;
            crate::icons::badge(icon, color, r.x + (r.w - bs) / 2, r.y + (r.h - bs) / 2, bs, bg);
            if p == P_ABOUT && crate::sysupdate::waits() {
                let s = (bs / 4).max(6);
                let under = framebuffer::with_console(|c| c.read_rect(r.x + (r.w + bs) / 2 - s, r.y + (r.h - bs) / 2 + s, 1, 1).first().copied()).flatten().unwrap_or(color);
                aa_round(r.x + (r.w + bs) / 2 - s * 2 / 3, r.y + (r.h - bs) / 2 - s / 3, s, s, s / 2, super::IOS_RED, under);
            }
            d.app_hits.push((r, Target::Set(SIDE + p as u16)));
        }
    }
}

/// The page area while a Wi-Fi, Bluetooth or Face ID page shows (x, y, w, h).
pub(super) static EMBED: Mutex<Option<(usize, usize, usize, usize)>> = Mutex::new(None);

/// The app window a page shows (`APP` number): Wi-Fi 0, Bluetooth 1, Face ID 3.
fn embedded_app(page: u8) -> Option<u8> {
    match page {
        P_WIFI => Some(0),
        P_BT => Some(1),
        P_FACE => Some(3),
        _ => None,
    }
}

/// The place of the live camera picture, while the Face ID page shows it.
pub(super) fn camera_spot() -> Option<(usize, usize, usize, usize)> {
    faceapp::view_rect((*EMBED.lock()).filter(|_| PAGE.load(Relaxed) == P_FACE)?)
}

/// The right-hand side: the page's title, then its rows.
fn draw_page(d: &mut Desk) {
    let a = d.win;
    let sw = sidebar_w(d);
    let (px, pw) = (a.x + sw + 1, a.w - sw - 1);
    let page = PAGE.load(Ordering::Relaxed);
    let bgc = framebuffer::with_console(|c| c.background()).unwrap_or(colors::BACKGROUND);
    d.app_hits.retain(|(_, t)| !matches!(t, Target::Net(_)));
    // Wi-Fi, Bluetooth and Face ID: their windows (netapps.rs, faceapp.rs) fill the page.
    if let Some(app) = embedded_app(page) {
        let r = Rect { x: px, y: a.y, w: pw, h: a.h };
        *EMBED.lock() = Some((r.x, r.y, r.w, r.h));
        d.app_hits.retain(|(_, t)| !matches!(t, Target::Scroll(_)));
        let whole = d.win;
        d.win = r;
        if app == 3 {
            faceapp::paint(d, bgc);
        } else {
            framebuffer::with_console(|c| c.fill_rect(r.x, r.y, r.w, r.h, bgc));
            netapps::paint(d, app, bgc);
        }
        d.win = whole;
        return;
    }
    *EMBED.lock() = None;
    framebuffer::with_console(|c| c.fill_rect(px, a.y, pw, a.h, bgc));
    // The page's own touch areas (the sidebar's codes are below 200).
    d.app_hits.retain(|(_, t)| !matches!(t, Target::Slider | Target::AutoBright(_) | Target::AutoRotate(_) | Target::WineScale(_) | Target::Osk(_) | Target::LockSetting(_) | Target::LockNow | Target::TimeSlider(_) | Target::Level(_) | Target::Scroll(_)) && !matches!(t, Target::Set(c) if *c >= ACC_NAME));
    setpages::draw(d, page, Rect { x: px, y: a.y, w: pw, h: a.h }, bgc);
}

// ---- pages with switches and sliders ----

// ---- Display ----

pub(super) fn draw_slider(d: &Desk) {
    let s = d.slider;
    let pct = crate::power::brightness().unwrap_or(100) as usize;
    let k = s.h;
    let track = (s.h / 7).max(3);
    let ty = s.y + (s.h - track) / 2;
    let span = s.w - k;
    let kx = s.x + span * pct.min(100) / 100;
    framebuffer::with_console(|c| c.fill_rect(s.x, s.y, s.w, s.h + 2, CELL_BG));
    aa_round(s.x, ty, s.w, track, track / 2, IOS_FILL, CELL_BG);
    aa_round(s.x, ty, kx - s.x + k / 2, track, track / 2, accent(), CELL_BG);
    knob(kx, s.y, k, CELL_BG);
}

// ---- Battery & Sleep ----

/// The three timer sliders: where they are and which timer each sets.
static TIME_SLIDERS: Mutex<[Rect; 3]> = Mutex::new([Rect { x: 0, y: 0, w: 0, h: 0 }; 3]);
const TIMERS: [crate::idle::Timer; 3] = [crate::idle::Timer::Dim, crate::idle::Timer::Battery, crate::idle::Timer::Plugged];

fn steps(k: usize) -> &'static [u32] {
    if k == 0 { &crate::idle::DIM_STEPS } else { &crate::idle::SLEEP_STEPS }
}

pub(super) fn time_spot(k: u8) -> Rect {
    TIME_SLIDERS.lock()[(k as usize).min(2)]
}

/// Slider `k` (dim, sleep on battery, sleep plugged in) with its value on the right.
pub(super) fn draw_time_slider(d: &Desk, k: usize) {
    let r = TIME_SLIDERS.lock()[k];
    if r.w == 0 {
        return;
    }
    let st = steps(k);
    let v = crate::idle::get(TIMERS[k]);
    let i = st.iter().position(|&s| s == v).unwrap_or(st.len() - 1);
    let knob_d = r.h;
    let track = (r.h / 7).max(3);
    let ty = r.y + (r.h - track) / 2;
    let span = r.w - knob_d;
    let kx = r.x + span * i / (st.len() - 1);
    let small = d.small;
    let vw = framebuffer::text_width("30 seconds", small, false);
    let pad = d.bar / 2;
    framebuffer::with_console(|c| c.fill_rect(r.x, r.y, r.w + pad + vw + 2, r.h + 2, CELL_BG));
    aa_round(r.x, ty, r.w, track, track / 2, IOS_FILL, CELL_BG);
    aa_round(r.x, ty, kx - r.x + knob_d / 2, track, track / 2, accent(), CELL_BG);
    // A small mark at every stop.
    for s in 0..st.len() {
        let mx = r.x + knob_d / 2 + span * s / (st.len() - 1);
        let m = (track * 2).max(6);
        aa_round(mx - m / 2, r.y + (r.h - m) / 2, m, m, m / 2, if s <= i { accent() } else { IOS_FILL }, CELL_BG);
    }
    knob(kx, r.y, knob_d, CELL_BG);
    let t = crate::idle::describe(st[i]);
    let tw = framebuffer::text_width(&t, small, false);
    framebuffer::with_console(|c| c.draw_text_sized(r.x + r.w + pad + vw - tw, r.y + (r.h - small.val()) / 2, &t, colors::DIM, CELL_BG, small, false));
}

// ---- Privacy ----

static PV_SHOWN: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(u32::MAX);

// ---- touch ----

/// Every quarter second while Settings shows: follow changing values.
pub(super) fn tick(d: &mut Desk) {
    let page = PAGE.load(Ordering::Relaxed);
    let due = match (embedded_app(page), page) {
        (Some(3), _) => faceapp::due(),
        // (Under a scrolling finger the list stands still.)
        (Some(_), _) => !d.pressed.iter().any(|p| matches!(p, Some(Target::Scroll(_)))) && netapps::due(),
        (_, P_PRIVACY) => crate::privacy::GENERATION.load(Ordering::Relaxed) != PV_SHOWN.load(Ordering::Relaxed),
        (_, P_FIREWALL) => fwpage::wants_redraw() || setpages::due(d, page),
        (_, P_ANTIVIRUS) => setpages::avpage::wants_redraw() || setpages::due(d, page),
        (_, P_NOTICES) => setpages::notepage::wants_redraw(),
        (_, P_APPS) => apppage::wants_redraw(),
        _ => setpages::due(d, page),
    };
    if due {
        draw_scrolled(d);
    }
}

// ---- the Account page and the person sheet ----

fn role(a: &crate::accounts::Account) -> &'static str {
    if a.guest {
        "Guest"
    } else if a.admin {
        "Administrator"
    } else {
        "Standard"
    }
}

// ---- what the desktop is told ----

/// The name of the sidebar's icon `code`.
pub(super) fn side_tip(code: u16) -> Option<&'static str> {
    match code {
        SEARCH => Some("Search"),
        c => PAGES.get(c as usize).map(|p| p.0),
    }
}

/// What an icon on a page does.
pub(super) fn tip(code: u16) -> Option<&'static str> {
    apppage::tip(code).or_else(|| fwpage::tip(code)).or_else(|| setpages::tip(code))
}
