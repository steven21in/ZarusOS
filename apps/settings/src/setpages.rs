//! The Settings pages in the layout of the Wi-Fi and Bluetooth pages: a header (icon,
//! name, status, buttons), a list card on the left, tabs and cards on the right.
//!
//! A page only describes itself (`Pg`: rows and cards made of `It`ems); this file lays
//! it out. The touch panel gives heights in steps of about 69 px, so everything that
//! takes a tap is at least `row_h` high.

use super::super::netapps::Ui;
use super::super::scrolllist as sl;
use super::*;
use crate::at_pages::{TABS, PICKS, PV_PICKED, NEWS, ALL_NEWS, BY_OFFSET, CAL_MONTH, CAL_DAY};
use crate::{cleanup, nettime, prefs, signins, version, zones};
use crate::codes::setpages::{TAB, PICK, CMD, LEVEL, TRIES, KEEP, CAM, FWMODE, SLEEP, LOOK, TRIED, MODE, PREF, MESSAGE, RELEASE, ZONES_BY, MONTH, SET_DATE, TYPING, AUTO_TIME, CLOCK, DAY, FORGET, TICK, CLEAN, SOUND, GPU_USE, INSTALL, RESTART, REMOVE, TO_WINDOWS, UPDATE};
pub(super) use crate::codes::setpages::SHORTCUT;

#[path = "lookpage.rs"]
pub(super) mod lookpage;
#[path = "avpage.rs"]
pub(super) mod avpage;
#[path = "notepage.rs"]
pub(super) mod notepage;
#[path = "advpage.rs"]
pub(super) mod advpage;

const ZONE_ICON: usize = 76;
const CALENDAR_ICON: usize = 31; // clear the sign-in history

static PREFS: [&AtomicU8; 10] = [
    &prefs::CLOCK12,
    &prefs::DATE,
    &prefs::LOCK_STYLE,
    &prefs::LOCK_BATTERY,
    &prefs::LOCK_WIFI,
    &prefs::NIGHT,
    &prefs::NIGHT_HOURS,
    &prefs::NIGHT_WARMTH,
    &prefs::NIGHT_FROM,
    &prefs::NIGHT_UNTIL,
];

/// Brightness levels in the list on the Display page.
const LEVELS: [(&str, &str, u32); 4] = [("Dark room", "20%", 20), ("Indoors", "50%", 50), ("Bright room", "75%", 75), ("Outdoors", "100%", 100)];

const GREEN: Color = Color(0x30, 0xD1, 0x58);
const RED: Color = Color(0xFF, 0x45, 0x3A);
const ORANGE: Color = Color(0xFF, 0x9F, 0x0A);
const PURPLE: Color = Color(0xBF, 0x5A, 0xF2);
const TEAL: Color = Color(0x40, 0xC8, 0xE0);
const PICKED: Color = Color(0x1E, 0x3E, 0x6E);
const BTN_BLUE: Color = Color(0x16, 0x35, 0x5E);
const BTN_RED: Color = Color(0x4A, 0x1E, 0x22);

const CLOCK_STEPS: [(&str, i64); 4] = [("Hour -", -3600), ("Hour +", 3600), ("Minute -", -60), ("Minute +", 60)];
static DRAWN: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Look {
    Plain,
    Blue,
    Red,
}

/// One line (or block) of a card.
pub(super) enum It {
    /// Name on the left, value on the right.
    Kv(String, String, Color),
    Switch(String, bool, Target),
    /// A row of choices: label, names, the chosen one.
    Choice(String, Vec<(String, Target)>, usize),
    Note(String),
    Buttons(Vec<(String, Look, Target)>),
    /// A large figure, and small text after it.
    Big(String, String),
    /// Coloured parts, in tenths of a percent.
    Bar(Vec<(u32, Color)>),
    Graph(Vec<u32>, u32, Color),
    /// The brightness slider.
    Bright,
    /// A slider of levels.rs, with its icon.
    Level(u8),
    /// How loud the microphone is now.
    Meter(String),
    /// A timer slider (TIMERS index) under its name.
    Time(usize, &'static str),
    /// Cells of the same width (a week of a calendar): text, its colour, its fill, a tap.
    Cells(Vec<(String, Color, Option<Color>, Option<Target>)>),
    /// Something that happened: dot, text, when or what on the right.
    Event(Color, String, String),
}

pub(super) struct Card {
    pub title: String,
    pub color: Color,
    pub items: Vec<It>,
    /// Over both columns.
    pub wide: bool,
}

pub(super) enum Pic {
    Symbol(usize, Color),
    Person(usize),
}

pub(super) struct Row {
    pub pic: Pic,
    pub name: String,
    pub sub: String,
    pub right: String,
    pub color: Color,
    pub on: bool,
    /// None: only shown.
    pub tap: Option<Target>,
}

#[derive(Default)]
pub(super) struct Pg {
    status: String,
    dot: Option<Color>,
    switch: Option<(&'static str, bool, Target)>,
    buttons: Vec<(String, Look, Target)>,
    list: &'static str,
    note: String,
    empty: &'static str,
    rows: Vec<Row>,
    foot: Option<(&'static str, Target)>,
    tabs: &'static [&'static str],
    cards: Vec<Card>,
}

pub(super) fn card(title: &str, color: Color, items: Vec<It>) -> Card {
    Card { title: String::from(title), color, items, wide: false }
}

fn wide(title: &str, color: Color, items: Vec<It>) -> Card {
    Card { wide: true, ..card(title, color, items) }
}

pub(super) fn kv(k: &str, v: impl Into<String>) -> It {
    It::Kv(String::from(k), v.into(), colors::TEXT)
}

pub(super) fn kvc(k: &str, v: impl Into<String>, c: Color) -> It {
    It::Kv(String::from(k), v.into(), c)
}

pub(super) fn note(t: &str) -> It {
    It::Note(String::from(t))
}

fn switch(t: &str, on: bool, tap: Target) -> It {
    It::Switch(String::from(t), on, tap)
}

pub(super) fn button(t: &str, look: Look, code: u16) -> (String, Look, Target) {
    (String::from(t), look, Target::Set(code))
}

/// Choices with codes `code`, `code + 1`, ...
pub(super) fn choice(label: &str, names: &[&str], sel: usize, code: u16) -> It {
    It::Choice(String::from(label), names.iter().enumerate().map(|(k, n)| (String::from(*n), Target::Set(code + k as u16))).collect(), sel)
}

fn pref_code(p: &'static AtomicU8) -> u16 {
    PREF + 10 * PREFS.iter().position(|q| core::ptr::eq(*q, p)).unwrap_or(0) as u16
}

/// Choices for a value kept in prefs.rs.
fn pref_choice(label: &str, names: &[&str], p: &'static AtomicU8) -> It {
    choice(label, names, p.load(Ordering::Relaxed) as usize, pref_code(p))
}

fn pref_switch(label: &str, p: &'static AtomicU8) -> It {
    let on = p.load(Ordering::Relaxed) != 0;
    switch(label, on, Target::Set(pref_code(p) + !on as u16))
}

fn tab(page: u8) -> usize {
    TABS[page as usize].load(Ordering::Relaxed) as usize
}

fn pick(page: u8, rows: usize) -> usize {
    (PICKS[page as usize].load(Ordering::Relaxed) as usize).min(rows.saturating_sub(1))
}

// ---- layout ----

fn row_h(u: &Ui) -> usize {
    u.bar * 6 / 5
}

fn wrap(u: &Ui, t: &str, w: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in t.split(' ') {
        let longer = if line.is_empty() { String::from(word) } else { format!("{line} {word}") };
        if u.width(&longer, false, false) > w && !line.is_empty() {
            lines.push(core::mem::replace(&mut line, String::from(word)));
        } else {
            line = longer;
        }
    }
    lines.push(line);
    lines
}

/// How wide a row of choices is, at most `max`.
fn choice_w(u: &Ui, names: &[(String, Target)], max: usize) -> usize {
    let texts: usize = names.iter().map(|n| u.width(&n.0, false, true)).sum();
    let n = names.len().max(1);
    let room = (max.saturating_sub(8 + texts) / n).clamp(8, u.bar * 2 / 3);
    texts + room * n + 8
}

/// The choices beside their label (else under it).
fn beside(u: &Ui, label: &str, names: &[(String, Target)], w: usize) -> bool {
    label.is_empty() || u.width(label, false, false) + u.pad() + choice_w(u, names, usize::MAX) <= w
}

/// Buttons in rows no wider than `w`: how many go in each.
fn button_rows(u: &Ui, b: &[(String, Look, Target)], w: usize) -> Vec<usize> {
    let mut rows = Vec::new();
    let (mut n, mut used) = (0, 0);
    for (t, ..) in b {
        let bw = u.button_w(t);
        if n > 0 && used + bw > w {
            rows.push(n);
            (n, used) = (0, 0);
        }
        n += 1;
        used += bw + u.pad() / 2;
    }
    rows.push(n);
    rows
}

fn item_h(u: &Ui, it: &It, w: usize) -> usize {
    match it {
        It::Kv(..) => u.line_h(),
        It::Event(..) => u.line_h() * 5 / 4,
        It::Switch(..) | It::Bright | It::Level(_) | It::Meter(_) => row_h(u),
        It::Cells(c) => if c.iter().any(|c| c.3.is_some()) { row_h(u) } else { u.line_h() },
        It::Choice(l, n, _) => row_h(u) + if beside(u, l, n, w) { 0 } else { u.line_h() },
        It::Note(t) => wrap(u, t, w).len() * u.line_h(),
        It::Buttons(b) => button_rows(u, b, w).len() * row_h(u),
        It::Big(..) => u.big.val() + u.bar / 5,
        It::Bar(_) => u.bar / 3,
        It::Graph(..) => u.bar * 5 / 4,
        It::Time(..) => u.line_h() + row_h(u) * 3 / 4,
    }
}

/// The space above a card's first item; a card without a title has only the margin.
fn head_h(u: &Ui, c: &Card) -> usize {
    let p = u.pad() * 2 / 3;
    if c.title.is_empty() { p / 2 } else { p + u.small.val() + u.bar / 5 }
}

fn card_h(u: &Ui, c: &Card, w: usize) -> usize {
    let p = u.pad() * 2 / 3;
    head_h(u, c) + c.items.iter().map(|i| item_h(u, i, w - 2 * p)).sum::<usize>() + p / 2
}

/// Give what `u` just made tappable (from `n` on) target `t`, over the row's height.
fn retarget(u: &mut Ui, n: usize, y: usize, h: usize, t: impl Fn(usize) -> Target) {
    for (k, hit) in u.hits[n..].iter_mut().enumerate() {
        hit.0.y = y;
        hit.0.h = h;
        hit.1 = t(k);
    }
}

fn draw_button(u: &mut Ui, x: usize, y: usize, h: usize, b: &(String, Look, Target), under: Color) -> usize {
    let (fg, fill) = match b.1 {
        Look::Plain => (colors::TEXT, IOS_FILL),
        Look::Blue => (accent(), tint(BTN_BLUE)),
        Look::Red => (RED, BTN_RED),
    };
    let n = u.hits.len();
    let w = u.button(x, y + (h - u.button_h()) / 2, &b.0, fg, fill, under, 0);
    retarget(u, n, y, h, |_| b.2);
    w
}

fn draw_card(d: &mut Desk, u: &mut Ui, c: &Card, x: usize, y: i32, w: usize, h: usize) {
    let p = u.pad() * 2 / 3;
    // A scrolled card can start above the screen: only its lower part is drawn.
    let above = (-y).max(0) as usize;
    let mut skip = 0;
    let mut yy = if above == 0 && c.title.is_empty() {
        aa_round(x, y as usize, w, h, u.bar / 3, CELL_BG, u.bg);
        y as usize + head_h(u, c)
    } else if above == 0 {
        u.card(x, y as usize, w, h, &c.title, c.color)
    } else {
        aa_round(x, 0, w, h - above, u.bar / 3, CELL_BG, u.bg);
        skip = above;
        head_h(u, c)
    };
    let (ix, iw) = (x + p, w - 2 * p);
    for it in &c.items {
        let ih = item_h(u, it, iw);
        if skip > 0 {
            // `yy` counts from the card's top until the first whole item.
            if yy < skip {
                yy += ih;
                continue;
            }
            yy -= skip;
            skip = 0;
        }
        match it {
            It::Kv(k, v, c) => u.kv(ix, yy, iw, k, v, *c),
            It::Event(c, t, r) => {
                let s = u.small.val() / 2;
                aa_round(ix, yy + (u.small.val() - s) / 2, s, s, s / 2, *c, CELL_BG);
                let rw = u.width(r, false, false);
                u.text(ix + iw - rw, yy, r, colors::DIM, CELL_BG, false, false);
                u.text(ix + 2 * s, yy, &u.fit(t, iw.saturating_sub(rw + 3 * s), false, false), colors::TEXT, CELL_BG, false, false);
            }
            It::Cells(cells) => {
                let cw = iw / cells.len().max(1);
                for (k, (t, fg, fill, tap)) in cells.iter().enumerate() {
                    let cx = ix + k * cw;
                    if let Some(f) = *fill {
                        let s = ih * 3 / 4;
                        aa_round(cx + (cw.saturating_sub(s)) / 2, yy + (ih - s) / 2, s.min(cw), s, s / 3, f, CELL_BG);
                    }
                    let tw = u.width(t, false, fill.is_some());
                    u.text(cx + cw.saturating_sub(tw) / 2, yy + (ih - u.small.val()) / 2, t, *fg, fill.unwrap_or(CELL_BG), false, fill.is_some());
                    if let Some(tap) = tap {
                        u.hits.push((Rect { x: cx, y: yy, w: cw, h: ih }, *tap));
                    }
                }
            }
            It::Switch(t, on, tap) => {
                let sh = u.small.val() + 8;
                u.text(ix, yy + (ih - u.small.val()) / 2, &u.fit(t, iw.saturating_sub(sh * 2 + p), false, false), colors::TEXT, CELL_BG, false, false);
                toggle(ix + iw - sh * 13 / 8, yy + (ih - sh) / 2, sh, *on, CELL_BG);
                u.hits.push((Rect { x, y: yy, w, h: ih }, *tap));
            }
            It::Choice(label, names, sel) => {
                let one = beside(u, label, names, iw);
                let top = if one { yy } else { yy + u.line_h() };
                let rh = row_h(u);
                let ly = if one { yy + (rh - u.small.val()) / 2 } else { yy };
                u.text(ix, ly, label, colors::TEXT, CELL_BG, false, false);
                let cw = choice_w(u, names, iw);
                let cx = if one && !label.is_empty() { ix + iw - cw } else { ix };
                let texts: Vec<&str> = names.iter().map(|n| n.0.as_str()).collect();
                let n = u.hits.len();
                let sh = u.small.val() + u.bar / 2;
                u.segments_in(cx, top + (rh - sh) / 2, &texts, *sel, CELL_BG, 0, iw);
                retarget(u, n, top, rh, |k| names[k].1);
            }
            It::Note(t) => {
                for (k, l) in wrap(u, t, iw).iter().enumerate() {
                    u.text(ix, yy + k * u.line_h(), l, colors::DIM, CELL_BG, false, false);
                }
            }
            It::Buttons(b) => {
                let rh = row_h(u);
                let mut at = 0;
                for (r, n) in button_rows(u, b, iw).into_iter().enumerate() {
                    let mut bx = ix;
                    for k in at..at + n {
                        bx += draw_button(u, bx, yy + r * rh, rh, &b[k], CELL_BG) + u.pad() / 2;
                    }
                    at += n;
                }
            }
            It::Big(t, after) => {
                let bt = u.fit(t, iw, true, true);
                u.text(ix, yy, &bt, colors::TEXT, CELL_BG, true, true);
                let bw = u.width(&bt, true, true) + 10;
                u.text(ix + bw, yy + u.big.val() - u.small.val() - 2, &u.fit(after, iw.saturating_sub(bw), false, false), colors::DIM, CELL_BG, false, false);
            }
            It::Bar(parts) => {
                let bh = (u.bar / 6).max(6);
                aa_round(ix, yy, iw, bh, bh / 2, IOS_FILL, CELL_BG);
                let mut bx = ix;
                for &(tenths, col) in parts {
                    let w = (iw * tenths.min(1000) as usize / 1000).min(ix + iw - bx);
                    framebuffer::with_console(|c| c.fill_rect(bx, yy, w, bh, col));
                    bx += w;
                }
            }
            It::Graph(v, top, col) => u.graph(ix, yy, iw, ih - u.bar / 5, v, *top, *col),
            It::Bright => {
                let sh = u.bar * 3 / 4;
                let sun = sh * 3 / 4;
                crate::icons::glyph(20, ix, yy + (ih - sun) / 2, sun, colors::DIM, CELL_BG);
                let sx = ix + sun + p;
                d.slider = Rect { x: sx, y: yy + (ih - sh) / 2, w: ix + iw - sx, h: sh };
                u.hits.push((Rect { x: sx, y: yy, w: ix + iw - sx, h: ih }, Target::Slider));
                draw_slider(d);
            }
            It::Level(k) => {
                let sh = u.bar * 3 / 4;
                let s = sh * 3 / 4;
                crate::icons::glyph(levels::page_icon(*k), ix, yy + (ih - s) / 2, s, colors::DIM, CELL_BG);
                let sx = ix + s + p;
                let r = Rect { x: sx, y: yy + (ih - sh) / 2, w: ix + iw - sx, h: sh };
                u.hits.push((Rect { x: sx, y: yy, w: r.w, h: ih }, Target::Level(*k)));
                levels::place(*k, r);
            }
            It::Meter(t) => {
                u.text(ix, yy + (ih - u.small.val()) / 2, t, colors::TEXT, CELL_BG, false, false);
                let w = iw / 2;
                let h = u.small.val();
                levels::place_meter(Rect { x: ix + iw - w, y: yy + (ih - h) / 2, w, h });
            }
            It::Time(k, t) => {
                u.text(ix, yy, t, colors::TEXT, CELL_BG, false, false);
                let sh = u.bar * 3 / 5;
                let ty = yy + u.line_h();
                let vw = u.width("30 seconds", false, false);
                let r = Rect { x: ix, y: ty, w: iw.saturating_sub(vw + u.pad() + 2), h: sh };
                TIME_SLIDERS.lock()[*k] = r;
                draw_time_slider(d, *k);
                u.hits.push((Rect { x: ix, y: yy, w: r.w + u.pad() / 2, h: ih }, Target::TimeSlider(*k as u8)));
            }
        }
        yy += ih;
    }
}

fn draw_list(d: &mut Desk, u: &mut Ui, pg: &Pg, x: usize, y: usize, w: usize, h: usize) {
    let pad = u.pad();
    aa_round(x, y, w, h, u.bar / 3, CELL_BG, u.bg);
    let p = pad * 2 / 3;
    let (ix, iw) = (x + p, w - 2 * p);
    let mut yy = y + p;
    u.text(ix, yy, pg.list, colors::TEXT, CELL_BG, true, true);
    let nw = u.width(&pg.note, false, false);
    if u.width(pg.list, true, true) + nw + pad < iw {
        u.text(ix + iw - nw, yy + u.big.val() - u.small.val(), &pg.note, colors::DIM, CELL_BG, false, false);
    }
    yy += u.big.val() + pad / 2;
    let rh = row_h(u);
    let mut bottom = y + h - p / 2;
    if let Some((t, tap)) = pg.foot {
        bottom -= rh;
        framebuffer::with_console(|c| c.fill_rect(ix, bottom, iw, 1, LINE));
        u.text(ix, bottom + (rh - u.small.val()) / 2, &u.fit(t, iw, false, true), accent(), CELL_BG, false, true);
        u.hits.push((Rect { x, y: bottom, w, h: rh }, tap));
    }
    if pg.rows.is_empty() {
        for (k, l) in wrap(u, pg.empty, iw).iter().enumerate() {
            u.text(ix, yy + k * u.line_h(), l, colors::DIM, CELL_BG, false, false);
        }
        return;
    }
    // The rows scroll when there are more than fit.
    let kept = core::mem::take(&mut u.hits);
    d.app_hits.extend(kept);
    let (rx, rw) = (x + p / 2, w - p);
    let sh = sl::layout(d, sl::SIDE, rx, yy, rw, bottom.saturating_sub(yy), pg.rows.len(), rh, 1, CELL_BG);
    let y0 = yy - sh.frac;
    let rw = sh.w;
    for (k, r) in pg.rows.iter().enumerate().skip(sh.first).take(sh.count) {
        let ry = y0 + (k - sh.first) * rh;
        let bg = if r.on { tint(PICKED) } else { CELL_BG };
        if r.on {
            aa_round(rx, ry + 2, rw, rh - 4, u.bar / 5, tint(PICKED), CELL_BG);
        }
        let s = rh * 11 / 20;
        let (px, py) = (rx + p / 2, ry + (rh - s) / 2);
        match r.pic {
            Pic::Symbol(sym, color) => crate::icons::badge(sym, color, px, py, s, bg),
            Pic::Person(i) => person(u, i, px, py, s, bg),
        }
        let tx = px + s + p;
        let end = rx + rw - p / 2;
        let rt = u.fit(&r.right, rw / 2, false, false);
        let rtw = u.width(&rt, false, false);
        u.text(end.saturating_sub(rtw), ry + (rh - u.small.val()) / 2, &rt, r.color, bg, false, false);
        let room = end.saturating_sub(rtw + p + tx);
        let two = !r.sub.is_empty();
        let ty = if two { ry + (rh - u.small.val() * 2 - 4) / 2 } else { ry + (rh - u.small.val()) / 2 };
        u.text(tx, ty, &u.fit(&r.name, room, false, true), colors::TEXT, bg, false, true);
        if two {
            u.text(tx, ty + u.small.val() + 4, &u.fit(&r.sub, room, false, false), colors::DIM, bg, false, false);
        }
        if let Some(t) = r.tap {
            d.app_hits.push((Rect { x: rx, y: ry, w: rw, h: rh }, t));
        }
    }
    sl::end(d);
}

/// Person `i`'s photo, or their initial on their colour.
fn person(u: &Ui, i: usize, x: usize, y: usize, s: usize, under: Color) {
    if crate::photos::draw_round(i, x + s / 2, y + s / 2, s / 2) {
        return;
    }
    let Some(a) = crate::accounts::get(i) else { return };
    let c = crate::accounts::color(&a);
    aa_round(x, y, s, s, s / 2, c, under);
    let ini = crate::accounts::initial(&a.name);
    let w = u.width(&ini, false, true);
    u.text(x + s.saturating_sub(w) / 2, y + s.saturating_sub(u.small.val()) / 2, &ini, colors::TEXT, c, false, true);
}

/// Draw page `page` in the page area `r` (already cleared).
pub(super) fn draw(d: &mut Desk, page: u8, r: Rect, bgc: Color) {
    DRAWN.store(crate::time::uptime_ms(), Ordering::Relaxed);
    *TIME_SLIDERS.lock() = [Rect { x: 0, y: 0, w: 0, h: 0 }; 3];
    d.slider = Rect { x: 0, y: 0, w: 0, h: 0 };
    levels::clear_page();
    let pg = describe(page);
    let mut u = Ui::new(d, bgc);
    let pad = u.pad();
    let (x0, x1) = (r.x + pad, r.x + r.w - pad);
    let bottom = r.y + r.h - pad;
    let mut y = r.y + pad;
    let (title, symbol, color) = PAGES[page as usize];
    // Buttons and the switch at the right, as high as the header.
    let hh = RasterHeight::Size32.val() + u.small.val() + u.bar / 3;
    let mut bx = x1;
    if let Some((t, on, tap)) = pg.switch {
        let sh = u.small.val() + 8;
        let sw = sh * 13 / 8;
        bx -= sw;
        toggle(bx, y + (hh - sh) / 2, sh, on, bgc);
        let tw = u.width(t, false, true);
        bx -= tw + pad / 2;
        u.text(bx, y + (hh - u.small.val()) / 2, t, colors::TEXT, bgc, false, true);
        u.hits.push((Rect { x: bx - pad / 4, y, w: x1 - bx + pad / 4, h: hh }, tap));
        bx -= pad;
    }
    for b in pg.buttons.iter().rev() {
        bx -= u.button_w(&b.0);
        draw_button(&mut u, bx, y, hh, b, bgc);
        bx -= pad / 2;
    }
    u.header(x0, y, symbol, color, title, pg.dot, &pg.status, bx.saturating_sub(x0 + pad / 2));
    y += hh + pad;

    let cw = x1 - x0;
    // The wallpapers need the whole width.
    if page == P_LOOK {
        lookpage::body(d, &mut u, x0, x1, y, bottom);
        d.app_hits.extend(u.hits);
        return;
    }
    let lw = (cw * 9 / 25).max(u.bar * 6).min(cw / 2);
    let gap = pad / 2 + 4;
    draw_list(d, &mut u, &pg, x0, y, lw, bottom - y);

    let rx = x0 + lw + gap;
    let rw = x1 - rx;
    let now = tab(page).min(pg.tabs.len().saturating_sub(1));
    if pg.tabs.len() > 1 {
        let n = u.hits.len();
        let th = u.segments_in(rx, y, pg.tabs, now, bgc, 0, rw);
        retarget(&mut u, n, y.saturating_sub(pad / 4), th + pad / 2, |k| Target::Set(TAB + k as u16));
        y += th + gap;
    }
    d.app_hits.extend(core::mem::take(&mut u.hits));
    // Pages with wide lists of their own.
    match (page, now) {
        (P_FIREWALL, 2..) => return fwpage::tab(d, now, rx, rw, y, bottom, bgc),
        (P_APPS, 3) => return apppage::manage(d, rx, rw, y, bottom, bgc),
        _ => {}
    }
    // Cards: each goes in the shorter column. Returns (x, y, w, h) of each and the height.
    let lay = |u: &Ui, rw: usize| {
        let half = (rw - gap) / 2;
        let mut ends = [0usize; 2];
        let mut at = Vec::new();
        for c in &pg.cards {
            let w = if c.wide { rw } else { half };
            let h = card_h(u, c, w);
            let col = if !c.wide && ends[1] < ends[0] { 1 } else { 0 };
            let top = if c.wide { ends[0].max(ends[1]) } else { ends[col] };
            at.push((rx + if col == 1 { half + gap } else { 0 }, y + top, w, h));
            ends[col] = top + h + gap;
            if c.wide {
                ends[1] = ends[0];
            }
        }
        (at, ends[0].max(ends[1]).saturating_sub(gap))
    };
    let room = bottom.saturating_sub(y);
    let (at, total) = lay(&u, rw);
    if total <= room {
        sl::reset(sl::CARDS);
        for (c, &(cx, cy, w, h)) in pg.cards.iter().zip(&at) {
            draw_card(d, &mut u, c, cx, cy as i32, w, h);
        }
        d.app_hits.extend(u.hits);
        return;
    }
    // More than fits: the cards scroll, a little narrower for the bar. Cards cut by the
    // edges are drawn whole and put back by `end`, which keeps two steps, so a step is
    // half the tallest card.
    let bar = sl::bar_w(d) + d.bar / 2;
    let lw = rw + pad * 3 / 4;
    let (at, total) = lay(&u, lw - bar);
    let step = at.iter().map(|a| a.3).max().unwrap_or(1) / 2 + 1;
    let sh = sl::place(d, sl::CARDS, rx, y, lw, room, total, total.saturating_sub(room).max(1) as i64, step, 1, bgc);
    let off = sh.first * step + sh.frac;
    for (c, &(cx, cy, w, h)) in pg.cards.iter().zip(&at) {
        if cy + h > y + off && cy < y + off + room {
            draw_card(d, &mut u, c, cx, cy as i32 - off as i32, w, h);
        }
    }
    d.app_hits.extend(u.hits);
    sl::end(d);
}

/// Time to draw the page again: its figures change by themselves.
pub(super) fn due(d: &Desk, page: u8) -> bool {
    if d.pressed.iter().any(|p| p.is_some()) {
        return false;
    }
    let age = crate::time::uptime_ms().saturating_sub(DRAWN.load(Ordering::Relaxed));
    match page {
        P_ABOUT | P_ADVANCED | P_BATTERY | P_DISPLAY | P_FIREWALL | P_KEYBOARD | P_STORAGE => age >= 2000,
        P_ANTIVIRUS => age >= 30_000,
        _ => false,
    }
}

// ---- the pages ----

fn describe(page: u8) -> Pg {
    match page {
        P_ACCOUNT => account(),
        P_LOOK => lookpage::describe(),
        P_DISPLAY => display(),
        P_KEYBOARD => keyboard(),
        P_BATTERY => battery(),
        P_LOCK => lock(),
        P_PRIVACY => privacy(),
        P_FIREWALL => firewall(),
        P_ANTIVIRUS => avpage::describe(),
        P_APPS => apps(),
        P_STORAGE => storage(),
        P_ABOUT => about(),
        P_SOUND => sound(),
        P_NOTICES => notepage::describe(),
        P_ADVANCED => advpage::describe(),
        _ => Pg::default(),
    }
}

fn on_off(on: bool) -> (&'static str, Color) {
    if on { ("On", GREEN) } else { ("Off", colors::DIM) }
}

fn row(pic: Pic, name: &str, sub: &str, right: &str, color: Color, k: usize, sel: usize) -> Row {
    Row { pic, name: String::from(name), sub: String::from(sub), right: String::from(right), color, on: k == sel, tap: Some(Target::Set(PICK + k.min(199) as u16)) }
}

fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

fn account() -> Pg {
    let people = crate::accounts::list();
    let cur = crate::accounts::current();
    let me = crate::accounts::current_account();
    let sel = pick(P_ACCOUNT, people.len());
    let rows = people
        .iter()
        .enumerate()
        .map(|(i, a)| row(Pic::Person(i), &a.name, role(a), if i == cur { "Signed in" } else { "" }, GREEN, i, sel))
        .collect();
    let who = &people[sel];
    let has = |b: bool, y: &str, n: &str| if b { kvc("", y, GREEN) } else { kvc("", n, colors::DIM) };
    let named = |k: &str, it: It| if let It::Kv(_, v, c) = it { It::Kv(String::from(k), v, c) } else { it };
    let face = crate::face::enrolled_in(sel as u8).is_some();
    let cards = match tab(P_ACCOUNT) {
        3 => {
            let all: Vec<signins::Entry> = signins::list().into_iter().filter(|e| me.admin || e.who == me.name).collect();
            let today = crate::photos::today().unwrap_or(0);
            let week: Vec<&signins::Entry> = all.iter().filter(|e| e.day + 7 > today).collect();
            let failed = week.iter().filter(|e| !e.how.ok()).count();
            let days: Vec<u32> = (0..7).map(|k| week.iter().filter(|e| e.day + 6 == today + k).count() as u32).collect();
            let top = days.iter().copied().max().unwrap_or(0).max(4);
            let by = |h: signins::How| format!("{}", week.iter().filter(|e| e.how == h).count());
            let mut last: Vec<It> = all.iter().take(12).map(|e| It::Event(if e.how.ok() { GREEN } else { RED }, format!("{}, {}", e.who, e.how.text()), crate::photos::when(e.day, e.minute))).collect();
            if last.is_empty() {
                last.push(note("Nothing yet. Every sign-in on the lock screen is listed here from now on."));
            }
            let mut sum = vec![It::Big(plural(week.len() - failed, "sign-in"), format!("{failed} failed")), It::Graph(days, top, accent())];
            if me.admin && !all.is_empty() {
                sum.push(It::Buttons(vec![button("Clear history", Look::Plain, FORGET)]));
            }
            vec![
                card("LAST 7 DAYS", IOS_BLUE, sum),
                card("HOW", GREEN, vec![kv("Face ID", by(signins::How::Face)), kv("PIN", by(signins::How::Pin)), kv("Wrong PIN", by(signins::How::WrongPin)), kv("Face not recognised", by(signins::How::WrongFace))]),
                wide(if me.admin { "EVERYONE'S SIGN-INS" } else { "YOUR SIGN-INS" }, PURPLE, last),
            ]
        }
        1 => {
            let o = crate::photos::sign_opts();
            let (tries, latest) = crate::more::tries(6);
            if !me.admin {
                vec![card("FAILED SIGN-IN PHOTOS", RED, vec![note("Only an administrator can see and change these.")])]
            } else {
                let keep = crate::photos::KEEP_CHOICES.iter().position(|&k| k == o.keep_days).unwrap_or(1);
                let mut last: Vec<It> = latest.into_iter().map(|(how, what, when)| It::Event(if how == 1 { ORANGE } else { RED }, what, when)).collect();
                if last.is_empty() {
                    last.push(note("No failed sign-ins."));
                } else {
                    last.push(It::Buttons(vec![button(&format!("See {}", plural(tries, "photo")), Look::Blue, SG_SEE)]));
                }
                vec![
                    card("FAILED SIGN-IN PHOTOS", RED, vec![switch("Take a photo", o.on, Target::Set(SG_ON)), choice("After wrong tries", &["1", "2", "3"], (o.tries as usize).saturating_sub(1), TRIES)]),
                    card("KEEPING THEM", ORANGE, vec![choice("Delete after", &["1 day", "7 days", "30 days"], keep, KEEP), choice("Camera", &["Front", "Infrared"], o.ir as usize, CAM)]),
                    wide("LATEST", IOS_BLUE, last),
                    wide("PRIVATE", GREEN, vec![note("Photos stay on this Surface: never logged or sent anywhere.")]),
                ]
            }
        }
        2 => {
            let guest = crate::accounts::guest_index().is_some();
            let admins = people.iter().filter(|a| a.admin).count();
            let mut g = vec![if me.admin { switch("Allow a guest", guest, Target::Set(ACC_GUEST)) } else { kv("Guest", on_off(guest).0) }];
            g.push(note("A guest has no PIN and can't change settings."));
            let mut add = vec![kv("People", format!("{} of {}", people.len(), crate::accounts::MAX)), kv("Administrators", format!("{admins}"))];
            if me.admin && people.len() < crate::accounts::MAX {
                add.push(It::Buttons(vec![button("Add person", Look::Blue, ACC_ADD)]));
            }
            vec![card("GUEST", PURPLE, g), card("PEOPLE", IOS_BLUE, add), wide("WHO MAY DO WHAT", ORANGE, vec![note("Administrators add and change people and see failed sign-ins. Everyone sets their own PIN, Face ID and photo.")])]
        }
        _ => {
            let mut p = vec![kv("Name", who.name.clone()), kv("Role", role(who)), named("Photo", has(crate::photos::photo(sel).is_some(), "Set", "None"))];
            if !who.guest && (sel == cur || me.admin) {
                p.push(It::Buttons(vec![button("Edit name and photo", Look::Blue, if sel == cur { ACC_NAME } else { ACC_PERSON + sel as u16 })]));
            }
            let camera = crate::more::app_there(FACE_APP);
            let mut w = vec![named("PIN", has(who.pin, "Set", "Not set"))];
            if camera {
                w.insert(0, named("Face ID", has(face, "Set up", "Not set up")));
            }
            if who.guest {
                w = vec![note(if camera { "A guest signs in without a PIN or Face ID." } else { "A guest signs in without a PIN." })];
            } else if sel == cur {
                let mut b = vec![button(if who.pin { "Change PIN" } else { "Set a PIN" }, Look::Plain, LK_SET)];
                if camera {
                    b.insert(0, button("Face ID", Look::Plain, SIDE + P_FACE as u16));
                }
                w.push(It::Buttons(b));
            }
            let mut v = vec![card("PROFILE", IOS_BLUE, p), card("WAYS TO SIGN IN", GREEN, w)];
            if sel != cur {
                v.push(wide("SIGN IN", PURPLE, vec![note("Switch User locks the screen; pick a person there."), It::Buttons(vec![button("Switch user", Look::Blue, ACC_SWITCH)])]));
            }
            v
        }
    };
    let status = format!("{}, {}", me.name, role(&me).to_ascii_lowercase());
    Pg {
        status,
        dot: Some(GREEN),
        buttons: vec![button("Switch user", Look::Plain, ACC_SWITCH)],
        list: "People",
        note: format!("{} on this Surface", people.len()),
        rows,
        foot: (me.admin && people.len() < crate::accounts::MAX).then_some(("+  Add person", Target::Set(ACC_ADD))),
        tabs: &["Profile", "Failed sign-ins", "Guest & people", "History"],
        cards,
        ..Pg::default()
    }
}

fn display() -> Pg {
    let (w, h) = framebuffer::with_console(|c| (c.width(), c.height())).unwrap_or((0, 0));
    let level = crate::power::brightness();
    let auto = crate::at_settings::AUTO_BRIGHT.load(Ordering::Relaxed);
    let turn = crate::at_settings::AUTO_ROTATE.load(Ordering::Relaxed);
    let lux = crate::ish::values(0x41).and_then(|v| v.first().copied()).map(|milli| milli / 1000);
    let mut rows = vec![Row {
        pic: Pic::Symbol(20, IOS_BLUE),
        name: String::from("Automatic"),
        sub: String::from("Follows the light sensor"),
        right: String::from(if auto { "In use" } else { "" }),
        color: GREEN,
        on: auto,
        tap: Some(Target::AutoBright(!auto)),
    }];
    for (k, (n, s, v)) in LEVELS.iter().enumerate() {
        let on = !auto && level == Some(*v);
        rows.push(Row { pic: Pic::Symbol(20, [PURPLE, TEAL, ORANGE, RED][k]), name: String::from(*n), sub: String::from(*s), right: String::from(if on { "In use" } else { "" }), color: GREEN, on, tap: Some(Target::Set(LEVEL + k as u16)) });
    }
    let cards = match tab(P_DISPLAY) {
        4 => graphics_cards(),
        3 => {
            let on = prefs::NIGHT.load(Ordering::Relaxed) != 0;
            let warm = prefs::warm_now();
            let hours = |h: &[u8]| -> Vec<String> { h.iter().map(|&h| prefs::time_text(h, 0)).collect() };
            let names = |v: &'static [u8], p: &'static AtomicU8, label: &str| {
                let t = hours(v);
                pref_choice(label, &t.iter().map(|s| s.as_str()).collect::<Vec<_>>(), p)
            };
            let mut night = vec![pref_switch("Night light", &prefs::NIGHT), pref_choice("Warmth", &["Slight", "Medium", "Warm", "Candle"], &prefs::NIGHT_WARMTH)];
            night.push(note("Less blue light in the evening, easier on the eyes. Screenshots keep their colours."));
            if !crate::gpu::can_tint() {
                night.push(note("This display's colours can't be changed."));
            }
            let mut when = vec![pref_choice("On", &["All day", "By the hour"], &prefs::NIGHT_HOURS)];
            if prefs::NIGHT_HOURS.load(Ordering::Relaxed) != 0 {
                when.push(names(&prefs::FROM, &prefs::NIGHT_FROM, "From"));
                when.push(names(&prefs::UNTIL, &prefs::NIGHT_UNTIL, "Until"));
            }
            when.push(kvc("Now", if warm { "Warm" } else if on { "Normal, waiting for its time" } else { "Normal" }, if warm { ORANGE } else { colors::DIM }));
            vec![wide("NIGHT LIGHT", ORANGE, night), wide("WHEN", PURPLE, when)]
        }
        1 => {
            let now = crate::at_settings::WINE_SCALE.load(Ordering::Relaxed);
            let sizes = WINE_SCALES.iter().map(|&s| (format!("{s}%"), Target::WineScale(s))).collect();
            let sel = WINE_SCALES.iter().position(|&s| s == now).unwrap_or(usize::MAX);
            vec![wide("WINDOWS PROGRAMS", IOS_BLUE, vec![It::Choice(String::from("Text size"), sizes, sel), note("Applies at once. Ctrl+scroll over a program also changes it.")])]
        }
        2 => {
            let id = crate::more::graphics_id();
            let gpu = match (id & 0xFFFF, id >> 16) {
                (0x8086, 0x591E) => "Intel HD Graphics 615",
                (0x8086, _) => "Intel graphics",
                _ => "Basic display",
            };
            vec![
                card("PANEL", IOS_BLUE, vec![kv("Resolution", format!("{w} x {h}")), kv("Graphics", gpu), kv("Touch screen", crate::touch::health())]),
                card("ROTATION", GREEN, vec![switch("Auto-rotate", turn, Target::AutoRotate(!turn)), note("Turns the screen when you turn the Surface.")]),
            ]
        }
        _ => {
            let mut light = Vec::new();
            match lux {
                Some(l) => {
                    let place = match l {
                        ..=4 => "Dark",
                        5..=99 => "Dim room",
                        100..=999 => "Indoors",
                        1000..=9999 => "Bright",
                        _ => "Sunlight",
                    };
                    light.push(It::Big(format!("{l} lux"), String::from(place)));
                    light.push(note("What the light sensor sees now."));
                }
                None => light.push(note("The light sensor is off. Auto-brightness turns it on.")),
            }
            vec![
                wide("BRIGHTNESS", ORANGE, vec![It::Bright, switch("Auto-brightness", auto, Target::AutoBright(!auto))]),
                card("DIM WHEN IDLE", PURPLE, vec![It::Time(0, "Dim the screen after"), note("Any touch or key brings it back.")]),
                card("LIGHT IN THE ROOM", GREEN, light),
            ]
        }
    };
    let status = match level {
        Some(b) => format!("{w} x {h}, brightness {b}%{}", if auto { ", automatic" } else { "" }),
        None => format!("{w} x {h}"),
    };
    Pg { status, list: "Brightness", note: String::from("Tap to use"), rows, tabs: &["Brightness", "Text size", "Screen", "Night light", "Graphics"], cards, ..Pg::default() }
}

/// The browser and Face ID, among desktop.rs' TILES.
const BROWSER: usize = 13;
pub(super) const FACE_APP: usize = 6;

/// Display > Graphics: a switch for each thing the graphics chip does.
fn graphics_cards() -> Vec<Card> {
    use crate::uses;
    let browser = crate::more::app_there(BROWSER);
    let sw = |k: usize| {
        let on = uses::wanted(k);
        switch(uses::USES[k].0, on, Target::Set(GPU_USE + 2 * k as u16 + !on as u16))
    };
    let line = |k: usize| {
        let a = uses::active(k);
        kvc(uses::USES[k].0, uses::state(k), if a { GREEN } else { colors::DIM })
    };
    let mut screen = vec![sw(uses::POINTER), note(uses::USES[uses::POINTER].1), sw(uses::FRAMES_USE), note(uses::USES[uses::FRAMES_USE].1)];
    screen.push(note("Off: the processor does it instead. That uses more of the processor, and moving things can stutter."));
    let mut apps = Vec::new();
    for k in [uses::ANIMATIONS, uses::GLASS, uses::DRAG, uses::PROGRAMS, uses::PAGES].into_iter().filter(|&k| browser || k != uses::PAGES) {
        apps.push(sw(k));
        apps.push(note(uses::USES[k].1));
    }
    let mut now = (0..uses::USES.len()).filter(|&k| browser || k != uses::PAGES).map(line).collect::<Vec<_>>();
    if browser {
        now.push(note("Video in the browser is always decoded by the processor."));
    }
    vec![wide("SCREEN", IOS_BLUE, screen), card("APPS AND WINDOWS", PURPLE, apps), card("WHERE IT RUNS NOW", GREEN, now)]
}

fn sound() -> Pg {
    use crate::sound;
    let chip = sound::chip();
    let plugged = chip.as_ref().is_some_and(|c| c.headphones);
    let mic = chip.as_ref().is_none_or(|c| c.microphone);
    let shown = |symbol: usize, color: Color, name: &str, sub: &str, right: &str, on: bool| Row {
        pic: Pic::Symbol(symbol, color),
        name: String::from(name),
        sub: String::from(sub),
        right: String::from(right),
        color: if on { GREEN } else { colors::DIM },
        on: false,
        tap: None,
    };
    let away = crate::speaker::speakers().into_iter().find(|s| s.connected);
    // Without a sound chip there is nothing to list, only the reason under the title.
    let none = chip.is_none() && sound::problem().is_some();
    let mut rows = vec![
        shown(30, RED, "Speakers", "Built in", if plugged || away.is_some() { "" } else { "In use" }, true),
        shown(30, PURPLE, "Headphones", if plugged { "Plugged in" } else { "Not plugged in" }, if plugged && away.is_none() { "In use" } else { "" }, true),
        shown(levels::ICON_MIC, ORANGE, "Microphone", if mic { "Built in" } else { "None found" }, if levels::listening() { "Listening" } else { "" }, true),
    ];
    if let Some(s) = away {
        rows.insert(2, shown(30, IOS_BLUE, &s.name, "Bluetooth", "In use", true));
    }
    if none {
        rows.clear();
    }
    let muted = sound::MUTED.load(Ordering::Relaxed) != 0;
    let boosted = sound::loudest() > 100;
    let tune = sound::CHIME.load(Ordering::Relaxed) != 0;
    let mut hear = vec![It::Level(levels::PAGE_MIC), It::Meter(String::from("Level"))];
    let why = levels::mic_error();
    if !why.is_empty() {
        hear.push(note(&why));
    }
    hear.push(It::Buttons(vec![
        button(if levels::listening() { "Stop" } else { "Try the microphone" }, Look::Blue, SOUND + 3),
        button("Apps that may listen", Look::Plain, SIDE + P_PRIVACY as u16),
    ]));
    let status = match chip {
        Some(c) => format!("{}, {}", c.name, if muted { String::from("muted") } else { format!("volume {}%", sound::volume()) }),
        None => sound::problem().unwrap_or_else(|| String::from("Starts with the first sound")),
    };
    Pg {
        status,
        list: "Devices",
        rows,
        cards: vec![
            wide("SPEAKERS", RED, vec![It::Level(levels::PAGE_VOLUME), switch("Mute", muted, Target::Set(SOUND)), switch("Volume booster, up to 200%", boosted, Target::Set(SOUND + 4))]),
            wide("START-UP", IOS_BLUE, vec![switch("Start-up tune", tune, Target::Set(SOUND + 1)), It::Buttons(vec![button("Play", Look::Blue, SOUND + 2)])]),
            wide("MICROPHONE", ORANGE, hear),
        ],
        ..Pg::default()
    }
}

fn typing_card() -> Card {
    use crate::typing::{CORRECT, LEARN, SUGGEST};
    let on = |a: &core::sync::atomic::AtomicU8| a.load(Ordering::Relaxed) != 0;
    let n = crate::typing::learned();
    let mut its = vec![
        switch("Suggest words", on(&SUGGEST), Target::Set(TYPING)),
        switch("Correct slips", on(&CORRECT), Target::Set(TYPING + 1)),
        switch("Learn my words", on(&LEARN), Target::Set(TYPING + 2)),
        note("Suggestions come in every app: tap one, or press Alt with its number. Slips are corrected on the screen's keys only, and Backspace takes that back. What it learns stays on this Surface."),
    ];
    if n > 0 {
        its.push(It::Buttons(vec![button(&format!("Forget {n} learned word{}", if n == 1 { "" } else { "s" }), Look::Red, TYPING + 3)]));
    }
    wide("WHILE TYPING", GREEN, its)
}

fn keyboard() -> Pg {
    let bt = crate::bluetooth::keyboard_connected();
    let mode = crate::more::osk_mode() as usize;
    let modes = ["Auto", "Always", "Never"];
    let t = tab(P_KEYBOARD);
    let mut rows = vec![
        row(Pic::Symbol(4, IOS_BLUE), "Bluetooth", if bt { "Ready to type" } else { "Tap to pair one" }, if bt { "Connected" } else { "Not connected" }, if bt { GREEN } else { colors::DIM }, 0, usize::MAX),
        row(Pic::Symbol(21, PURPLE), "On-screen", "On the touch screen", modes[mode.min(2)], colors::DIM, 1, usize::MAX),
    ];
    rows[0].tap = Some(Target::Set(SIDE + P_BT as u16));
    rows[1].tap = Some(Target::Set(TAB + 1));
    rows[1].on = t == 1;
    let cards = match t {
        1 => {
            let names = modes.iter().enumerate().map(|(k, n)| (String::from(*n), Target::Osk(k as u8))).collect();
            vec![wide("SHOW KEYBOARD", IOS_BLUE, vec![It::Choice(String::from("When"), names, mode), note("Auto hides it while a Bluetooth keyboard is connected or you type on a real one.")]), typing_card()]
        }
        2 => vec![
            card(
                "IN TEXT",
                TEAL,
                [
                    ("Ctrl+Left, Right", "Jump by word"),
                    ("Shift+arrows", "Select"),
                    ("Ctrl+Shift+Left", "Select a word"),
                    ("Home, End", "Ends of the line"),
                    ("Ctrl+Backspace, Del", "Erase a word"),
                    ("Ctrl+A", "Select all"),
                    ("Ctrl+C, X, V", "Copy, cut, paste"),
                    ("Ctrl+Z, Y", "Undo, redo"),
                    ("Alt+1, 2, 3", "Take a suggested word"),
                ]
                .iter()
                .map(|(k, v)| kv(k, *v))
                .collect(),
            ),
            card("WINDOWS KEY WITH", IOS_BLUE, [("Alone, Space, S", "Search"), ("D", "Desktop"), ("E", "Files"), ("I", "Settings"), ("A", "Quick settings"), ("N", "Notifications"), ("X", "Power menu"), ("R", "Terminal"), ("Tab", "Open apps"), ("L", "Lock")].iter().map(|(k, v)| kv(k, *v)).collect()),
            card("WINDOWS", GREEN, vec![kv("Win+Up", "Full screen"), kv("Win+Down", "Restore, minimise"), kv("Win+Left, Right", "Side by side")]),
            card("SYSTEM", RED, vec![kv("Ctrl+Alt+Del", "Activity Monitor"), kv("Ctrl+Shift+Esc", "Activity Monitor")]),
            card("PICTURES", PURPLE, vec![note("Pick part of the screen to keep."), It::Buttons(vec![button("Snip now", Look::Blue, CMD + 1)])]),
        ],
        _ => {
            let (delay, rate, code) = netapps::key_repeat();
            let c = |label: &str, names: [&str; 3], sel: usize, code: u16| It::Choice(String::from(label), names.iter().enumerate().map(|(k, n)| (String::from(*n), Target::Net(code + k as u16))).collect(), sel);
            vec![wide("KEY REPEAT", IOS_BLUE, vec![c("Wait before repeating", ["Short", "Medium", "Long"], delay, code), c("Repeat speed", ["Slow", "Normal", "Fast"], rate, code + 10), note("Hold a key to try it. For every keyboard, USB too.")])]
        }
    };
    Pg {
        status: String::from(if bt { "Bluetooth keyboard connected" } else { "On-screen keyboard" }),
        dot: bt.then_some(GREEN),
        list: "Keyboards",
        rows,
        foot: Some(("Pair a keyboard", Target::Set(SIDE + P_BT as u16))),
        tabs: &["Typing", "On-screen", "Shortcuts"],
        cards,
        ..Pg::default()
    }
}

fn watts(mw: u32) -> String {
    format!("{}.{} W", mw / 1000, mw % 1000 / 100)
}

fn battery() -> Pg {
    let b = crate::battery::state();
    let b = b.as_ref();
    let low = crate::idle::low_power();
    let meter = crate::power::meter_present();
    let (readings, peak, who, used, total) = crate::more::power_history();
    let rows = used
        .iter()
        .take(12)
        .enumerate()
        .map(|(k, (n, e))| {
            let name = if n.is_empty() { "Idle" } else { n.as_str() };
            let pic = if n.is_empty() { Pic::Symbol(22, Color(0x7A, 0x80, 0x8C)) } else { Pic::Symbol(11, [ORANGE, PURPLE, IOS_BLUE, TEAL][k % 4]) };
            let mut r = row(pic, name, if n.is_empty() { "Nothing running" } else { "" }, &format!("{}%", e * 100 / total), colors::TEXT, k, usize::MAX);
            r.tap = None;
            r
        })
        .collect();
    let cards = match tab(P_BATTERY) {
        1 => {
            let grace = crate::idle::get(crate::idle::Timer::Grace);
            let sel = crate::idle::GRACE_STEPS.iter().position(|&s| s == grace).unwrap_or(0);
            let locks = crate::at_settings::LOCK_ON.load(Ordering::Relaxed);
            vec![
                card("ON BATTERY", ORANGE, vec![It::Time(1, "Sleep after")]),
                card("PLUGGED IN", GREEN, vec![It::Time(2, "Sleep after")]),
                card("DIM THE SCREEN", PURPLE, vec![It::Time(0, "After"), note("On battery and plugged in.")]),
                card("WAKING", IOS_BLUE, vec![choice("Ask for the PIN after", &["Now", "1 min", "5 min", "15 min"], sel, PW_GRACE), note(if locks { "The power button wakes it." } else { "The lock is off: Lock Screen & PIN." })]),
            ]
        }
        2 => match b {
            Some(b) => {
                let mut health = vec![kv("Full charge now", format!("{} mAh", b.full))];
                if let Some(new) = crate::battery::design() {
                    let pct = (b.full as u32 * 100 / new as u32).min(100);
                    health.insert(0, It::Big(format!("{pct}%"), String::from("of what it held when new")));
                    health.insert(1, It::Bar(vec![(pct * 10, if pct >= 80 { GREEN } else { ORANGE })]));
                    health.push(kv("When new", format!("{new} mAh")));
                }
                let mut now = vec![kv("Current", format!("{} mA", b.current)), kv("Remaining", format!("{} mAh", b.remaining))];
                if let Some(mv) = crate::battery::voltage() {
                    now.push(kv("Voltage", format!("{}.{:02} V", mv / 1000, mv % 1000 / 10)));
                }
                vec![card("BATTERY HEALTH", GREEN, health), card("RIGHT NOW", IOS_BLUE, now)]
            }
            None => vec![wide("BATTERY HEALTH", GREEN, vec![note("The battery controller hasn't answered.")])],
        },
        _ => {
            let charge = match b {
                Some(b) => vec![
                    It::Big(format!("{}%", b.percent), b.time_text().unwrap_or_default()),
                    It::Bar(vec![(b.percent as u32 * 10, if b.percent <= 20 { RED } else { GREEN })]),
                    kv("Power", b.source().trim_start_matches("Power source: ")),
                    kv("Remaining", format!("{} of {} mAh", b.remaining, b.full)),
                ],
                None => vec![note("The battery controller hasn't answered.")],
            };
            let power = if meter && !readings.is_empty() {
                let top = readings.iter().copied().max().unwrap_or(0).max(2000);
                let now = readings.last().copied().unwrap_or(0);
                vec![It::Big(watts(now), format!("processor, most {}", watts(peak))), It::Graph(readings, top, ORANGE), kv("At the most", if who.is_empty() { String::from("-") } else { who }), It::Buttons(vec![button("Open the graph", Look::Blue, CMD)])]
            } else {
                vec![note("This processor doesn't report its power.")]
            };
            vec![
                card("CHARGE", GREEN, charge),
                card("POWER NOW", ORANGE, power),
                card("LOW POWER MODE", IOS_BLUE, vec![switch("Low Power Mode", low, Target::Set(PW_LOW)), note("Dims the screen and sleeps after 2 minutes. Turns on by itself at 20%.")]),
            ]
        }
    };
    let status = match b {
        Some(b) => {
            let t = b.time_text().map(|t| format!(", {t}")).unwrap_or_default();
            format!("{}%, {}{t}", b.percent, if !b.ac { "on battery" } else if b.current > 0 { "charging" } else { "plugged in" })
        }
        None => String::from("Battery not found"),
    };
    Pg {
        status,
        dot: b.map(|b| if b.percent <= 20 && !b.ac { RED } else { GREEN }),
        buttons: vec![button("Sleep now", Look::Plain, SLEEP)],
        list: "What used power",
        note: String::from(if meter { "Since start-up" } else { "" }),
        empty: "This processor doesn't report its power, so there's nothing to share out here.",
        rows,
        foot: meter.then_some(("Open in Activity Monitor", Target::Set(CMD))),
        tabs: &["Overview", "Screen & sleep", "Health"],
        cards,
        ..Pg::default()
    }
}

fn lock() -> Pg {
    let me = crate::accounts::current_account();
    let on = crate::at_settings::LOCK_ON.load(Ordering::Relaxed);
    let has = me.pin;
    let face = crate::face::enrolled().is_some();
    let t = tab(P_LOCK);
    let mut rows = vec![
        row(Pic::Symbol(6, PURPLE), "Face ID", "Knows your face", if face { "Set up" } else { "Not set up" }, if face { GREEN } else { colors::DIM }, 0, usize::MAX),
        row(Pic::Symbol(23, RED), "PIN", "Always works", if has { "Set" } else { "Not set" }, if has { GREEN } else { colors::DIM }, 1, usize::MAX),
    ];
    rows[0].tap = Some(Target::Set(SIDE + P_FACE as u16));
    rows[1].tap = Some(Target::Set(TAB + 1));
    rows[1].on = t == 1;
    let camera = crate::more::app_there(FACE_APP);
    if !camera {
        rows.remove(0);
    }
    let mut cards = match t {
        3 => {
            let msg = prefs::message();
            let mut m = vec![note(if msg.is_empty() { "Shown under the clock, for example how to reach you if the Surface is found." } else { &msg })];
            if !me.guest {
                let mut b = vec![button(if msg.is_empty() { "Write one" } else { "Change" }, Look::Blue, MESSAGE)];
                if !msg.is_empty() {
                    b.push(button("Remove", Look::Red, MESSAGE + 1));
                }
                m.push(It::Buttons(b));
            }
            vec![
                wide("CLOCK", IOS_BLUE, vec![pref_choice("Style", &["Large", "Small", "Two lines"], &prefs::LOCK_STYLE)]),
                card("SHOW WHILE LOCKED", GREEN, vec![pref_switch("Battery", &prefs::LOCK_BATTERY), pref_switch("Wi-Fi and keyboard", &prefs::LOCK_WIFI)]),
                card("MESSAGE", PURPLE, m),
            ]
        }
        1 => {
            let mut p = Vec::new();
            if me.guest {
                p.push(note("Guests have no PIN."));
            } else {
                p.push(kvc("PIN", if has { "Set" } else { "Not set" }, if has { GREEN } else { colors::DIM }));
                p.push(kv("For", me.name.clone()));
                p.push(kv("Length", "4 to 8 digits"));
                p.push(It::Buttons(if has { vec![button("Change PIN", Look::Blue, LK_SET), button("Remove PIN", Look::Red, LK_REMOVE)] } else { vec![button("Set a PIN", Look::Blue, LK_SET)] }));
            }
            vec![card("YOUR PIN", IOS_BLUE, p), card("WRONG PINS", RED, vec![note("After five wrong PINs you wait 30 seconds."), It::Buttons(vec![button("Failed sign-ins", Look::Plain, TRIED)])])]
        }
        2 => {
            let re = crate::at_settings::REOPEN.load(Ordering::Relaxed);
            vec![wide("AFTER A RESTART", GREEN, vec![switch("Reopen my apps", re, Target::Set(PW_REOPEN)), note("Opens the apps and Windows programs that were open before the restart, once you sign in.")])]
        }
        _ => {
            let grace = crate::idle::get(crate::idle::Timer::Grace);
            let sel = crate::idle::GRACE_STEPS.iter().position(|&s| s == grace).unwrap_or(0);
            vec![
                card("LOCK", IOS_BLUE, vec![switch("At start and wake", on, Target::LockSetting(!on)), note(if has && camera { "Face ID first; the PIN always works." } else if has { "Your PIN unlocks it." } else { "Set a PIN first: the lock needs one." })]),
                card("ASK FOR THE PIN", ORANGE, vec![choice("After sleeping for", &["Now", "1 min", "5 min", "15 min"], sel, PW_GRACE)]),
                card("FACE ID", PURPLE, vec![kvc("Status", if face { "Unlocks the screen" } else { "Not set up" }, if face { GREEN } else { colors::DIM }), It::Buttons(vec![button("Face ID settings", Look::Plain, SIDE + P_FACE as u16)])]),
            ]
        }
    };
    if t == 0 && !camera {
        cards.pop();
    }
    Pg {
        status: String::from(match (on, has) {
            (true, true) => "Locks at start and after sleep",
            (true, false) => "On, but there is no PIN yet",
            _ => "Lock is off",
        }),
        dot: Some(if on && has { GREEN } else { ORANGE }),
        buttons: if has { vec![(String::from("Lock now"), Look::Blue, Target::LockNow)] } else { vec![button("Set a PIN", Look::Blue, LK_SET)] },
        list: "Ways to unlock",
        rows,
        tabs: &["Security", "PIN", "After a restart", "Look"],
        cards,
        ..Pg::default()
    }
}

/// Every app that asked for something, the most used first.
fn private_apps() -> Vec<String> {
    let mut v: Vec<(String, u32)> = Vec::new();
    for dev in 0..crate::privacy::DEVICES.len() as u8 {
        for a in crate::privacy::apps(dev) {
            match v.iter_mut().find(|x| x.0 == a.app) {
                Some(x) => x.1 += a.count,
                None => v.push((a.app, a.count)),
            }
        }
    }
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v.into_iter().map(|x| x.0).collect()
}

const DEV_NAMES: [&str; 5] = ["CAMERA", "MICROPHONE", "INTERNET", "FILES", "PROTECTED FOLDERS"];
const DEV_COLORS: [Color; 5] = [GREEN, ORANGE, IOS_BLUE, PURPLE, RED];

/// Choose what `app` may do with `dev`. Built-in apps can't ask (Face ID couldn't
/// stop at the lock screen to do it).
fn permission(app: &str, dev: u8) -> It {
    use crate::privacy::{mode, ALWAYS, DENIED};
    let now = mode(app, dev);
    let codes: Vec<u8> = if matches!(app, "Camera" | "Face ID" | "Terminal" | "Settings") { vec![ALWAYS, DENIED] } else { vec![0, 1, 2] };
    let names = codes.iter().map(|&m| (String::from(crate::privacy::MODES[m as usize]), Target::Set(MODE + 10 * dev as u16 + m as u16))).collect();
    It::Choice(String::new(), names, codes.iter().position(|&m| m == now).unwrap_or(usize::MAX))
}

fn privacy() -> Pg {
    use crate::privacy as pv;
    PV_SHOWN.store(pv::GENERATION.load(Ordering::Relaxed), Ordering::Relaxed);
    let names = private_apps();
    let sel = {
        let picked = PV_PICKED.lock();
        names.iter().position(|n| *n == *picked).unwrap_or_else(|| pick(P_PRIVACY, names.len()))
    };
    tell_rows(Rows::Privacy, (sel as u8, &names));
    let hist = pv::history();
    let rows = names
        .iter()
        .enumerate()
        .map(|(k, n)| {
            let last = (0..4).flat_map(pv::apps).filter(|a| &a.app == n).map(|a| a.last).max().unwrap_or((0, 0));
            let sym = match n.as_str() {
                "Camera" => 1,
                "Face ID" => 6,
                "Terminal" => 0,
                _ => 11,
            };
            row(Pic::Symbol(sym, if sym == 11 { PROGRAM_COLOR } else { PURPLE }), shown_app(n), &if last == (0, 0) { String::from("Never used") } else { format!("Last used {}", pv::when(last)) }, "", colors::DIM, k, sel)
        })
        .collect();
    let event = |e: &pv::Event, app: bool| {
        let what = match e.outcome {
            pv::BLOCKED => String::from("blocked"),
            pv::ONCE => format!("allowed once, {}", pv::duration(e.secs)),
            _ => pv::duration(e.secs),
        };
        let t = if app { format!("{}, {}: {what}", shown_app(&e.app), pv::DEVICES[e.dev as usize]) } else { format!("{}: {what}", pv::DEVICES[e.dev as usize]) };
        It::Event(if e.outcome == pv::BLOCKED { RED } else { DEV_COLORS[e.dev as usize] }, t, pv::when(e.at))
    };
    let cards = match tab(P_PRIVACY) {
        1 => {
            // In cards of eight, so a long history scrolls well.
            let mut v: Vec<Card> = hist.chunks(8).take(12).enumerate().map(|(k, c)| wide(if k == 0 { "RECENT ACTIVITY" } else { "BEFORE THAT" }, IOS_BLUE, c.iter().map(|e| event(e, true)).collect())).collect();
            if v.is_empty() {
                v.push(wide("RECENT ACTIVITY", IOS_BLUE, vec![note("Nothing yet.")]));
            }
            v
        }
        2 => {
            let count = |dev: u8| pv::apps(dev).iter().map(|a| a.count).sum::<u32>();
            vec![
                card("WHILE IN USE", GREEN, vec![switch("Show a dot", pv::DOT.load(Ordering::Relaxed), Target::Set(PV_DOT)), note("Green: camera. Orange: microphone. A notice says which app.")]),
                card("USES SO FAR", IOS_BLUE, (0..5).map(|k| kv(["Camera", "Microphone", "Internet", "Files on the stick", "Protected folders"][k as usize], format!("{}", count(k)))).collect()),
                card("HISTORY", RED, vec![kv("Kept", plural(hist.len(), "entry").replace("entrys", "entries")), It::Buttons(vec![button("Clear history", Look::Red, PV_CLEAR)])]),
            ]
        }
        _ => match names.get(sel) {
            Some(app) => {
                let mut v = Vec::new();
                for dev in 0..5u8 {
                    let a = pv::apps(dev).into_iter().find(|a| &a.app == app);
                    let used = match &a {
                        Some(a) if a.count > 0 => format!("{}, last {}", plural(a.count as usize, "use"), pv::when(a.last)),
                        _ => String::from("Not used yet"),
                    };
                    // Built-in apps: only what they use.
                    if a.is_none() && matches!(app.as_str(), "Camera" | "Face ID" | "Terminal" | "Settings") {
                        continue;
                    }
                    v.push(card(DEV_NAMES[dev as usize], DEV_COLORS[dev as usize], vec![permission(app, dev), note(&used)]));
                }
                let mine: Vec<It> = hist.iter().filter(|e| &e.app == app).take(4).map(|e| event(e, false)).collect();
                if !mine.is_empty() {
                    v.push(wide("LATEST", TEAL, mine));
                }
                v
            }
            None => vec![wide("PERMISSIONS", GREEN, vec![note("No app has asked for the camera, the internet or your files yet. When one does, it appears here and you choose what it may do.")])],
        },
    };
    Pg {
        status: format!("{} asked for or got a permission", plural(names.len(), "app")),
        list: "Apps",
        note: String::from("Tap to change"),
        empty: "No app has asked yet.",
        rows,
        tabs: &["Permissions", "History", "Indicators"],
        cards,
        ..Pg::default()
    }
}

fn firewall() -> Pg {
    use crate::firewall as fw;
    fwpage::begin();
    let list = fw::apps();
    let sel = pick(P_FIREWALL, list.len());
    let t = tab(P_FIREWALL);
    let mode_of = |m: &fw::AppMode| match m {
        fw::AppMode::Allow => ("Allowed", GREEN),
        fw::AppMode::Ask => ("Ask", accent()),
        fw::AppMode::Block => ("Blocked", RED),
        fw::AppMode::Hours(..) => ("By the hour", ORANGE),
    };
    let rows = list
        .iter()
        .enumerate()
        .map(|(k, a)| {
            let (m, c) = mode_of(&a.mode);
            row(Pic::Symbol(11, PROGRAM_COLOR), shown_app(&a.app), &format!("{}, {}", plural(a.hosts.len(), "place"), fwpage::kb(a.bytes)), m, c, k, if t == 1 { sel } else { usize::MAX })
        })
        .collect();
    let mode = fw::mode();
    let blocked = fw::BLOCKED_IN.load(Ordering::Relaxed) as usize + fw::BLOCKED_OUT.load(Ordering::Relaxed) as usize;
    let cards = match t {
        1 => match list.get(sel) {
            Some(a) => {
                let now = match a.mode {
                    fw::AppMode::Allow => 0,
                    fw::AppMode::Ask => 1,
                    fw::AppMode::Block => 2,
                    _ => usize::MAX,
                };
                let mut places: Vec<It> = a.hosts.iter().rev().take(12).map(|h| It::Event(TEAL, h.clone(), String::new())).collect();
                if places.is_empty() {
                    places.push(note("None yet."));
                }
                vec![
                    wide(&shown_app(&a.app).to_uppercase(), IOS_BLUE, vec![choice("Internet", &["Allow", "Ask", "Block"], now, FWMODE)]),
                    card("SINCE START-UP", GREEN, vec![kv("Data", fwpage::kb(a.bytes)), kv("Tries", format!("{}", a.attempts)), kv("Blocked", format!("{}", a.blocked))]),
                    card("PLACES IT WENT", TEAL, places),
                ]
            }
            None => vec![wide("APPS", IOS_BLUE, vec![note("No app has used the network yet. Once one does, it appears on the left and you choose what it may do.")])],
        },
        _ => {
            let (net, p) = fw::profile();
            let hours: Vec<u32> = fw::hourly().iter().map(|&v| v as u32).collect();
            let top = hours.iter().copied().max().unwrap_or(0).max(1);
            let opt = |o: fw::Opt, t: &str| switch(t, fw::option(o), Target::Set(fwpage::OPT + o as u16));
            vec![
                wide("NEW CONNECTIONS", if mode == fw::Mode::Lockdown { RED } else { IOS_BLUE }, vec![choice("Apps", &["Allow", "Ask first", "Lockdown"], mode as usize, fwpage::MODE)]),
                card("THIS NETWORK", TEAL, vec![kv("Name", net), choice("", &["Trusted", "Public"], p as usize, fwpage::PROFILE)]),
                card("BLOCKED, LAST 24 HOURS", RED, vec![It::Graph(hours, top, RED), kv("Since start-up", format!("{blocked}"))]),
                card("BLOCK", ORANGE, vec![opt(fw::Opt::Trackers, "Trackers and ads"), opt(fw::Opt::Malware, "Malware and phishing"), opt(fw::Opt::BlockLan, "Apps on my network"), opt(fw::Opt::BlockBareIp, "Bare IP addresses")]),
                card("HIDE AND TELL", PURPLE, vec![opt(fw::Opt::Stealth, "Stealth mode"), note("No reply to pings or port scans."), switch("Tell me when blocked", fw::notify_on(), Target::Set(fwpage::NOTIFY)), kv("Tracker names", format!("{}", fw::tracker_count())), note(&fw::threat_summary())]),
            ]
        }
    };
    let (status, dot) = match mode {
        fw::Mode::Lockdown => ("Lockdown: only your Allow rules get out", RED),
        fw::Mode::Ask => ("Protected: new apps ask first, incoming refused", GREEN),
        fw::Mode::Allow => ("On: apps allowed out, incoming refused", GREEN),
    };
    Pg {
        status: String::from(status),
        dot: Some(dot),
        buttons: vec![button("Add rule", Look::Blue, fwpage::ADD)],
        list: "Apps online",
        note: String::from("Since start-up"),
        empty: "No app has used the network yet.",
        rows,
        tabs: &["Overview", "App", "Rules", "Connections", "Activity"],
        cards,
        ..Pg::default()
    }
}

fn apps() -> Pg {
    let list = apppage::list();
    let sel = pick(P_APPS, list.len());
    let t = tab(P_APPS);
    let rows = list.iter().enumerate().map(|(k, a)| row(Pic::Symbol(a.icon, a.color), &a.name, &a.sub, &a.size, colors::DIM, k, if t == 3 { usize::MAX } else { sel })).collect();
    let programs = list.iter().filter(|a| a.program).count();
    apppage::set_picked(list.get(sel));
    let cards = list.get(sel).map(|a| apppage::cards(a, t, permission)).unwrap_or_default();
    Pg {
        status: format!("{} built in, {} installed", list.len() - programs, programs),
        buttons: vec![button("Install a program", Look::Blue, apppage::INSTALL)],
        list: "Apps",
        note: plural(list.len(), "app"),
        empty: "Reading the list...",
        rows,
        tabs: &["Details", "Permissions", "Storage", "Manage"],
        cards,
        ..Pg::default()
    }
}

/// Where an install could go (None: not looked yet).
static PLACE: spin::Mutex<Option<crate::ssdinstall::Place>> = spin::Mutex::new(None);

fn look_for_room() {
    if !crate::bootdev::booted().0 && !crate::ssdinstall::working() {
        // (The kernel remembers it too: Install... is about what this page shows.)
        *PLACE.lock() = crate::at_pages::look_for_room();
        sysinfo::forget_parts();
    }
}

/// Started from a USB stick: put the system on the SSD.
fn install_card() -> Option<Card> {
    use crate::OS_NAME;
    use crate::nvme::newpart::GOOD;
    use crate::ssdinstall::{Place, Stage};
    if crate::bootdev::booted().0 {
        return Some(wide("REMOVE FROM THIS SURFACE", ORANGE, vec![note(&format!("{OS_NAME} runs from the SSD now. To take it off again, start from your USB stick (hold Volume Down, press Power) and open this page: it has a Remove... button then. Windows stays."))]));
    }
    let size = |blocks: u64| crate::files::size_text(blocks * 512);
    let stage = crate::ssdinstall::stage();
    let title = if matches!(stage, Stage::Removed) { "ON THIS SURFACE" } else { "INSTALL ON THIS SURFACE" };
    // (Once it has ended, the drive has other partitions than the page remembers. Removing is
    // so quick that the page may never have seen it at work.)
    static LAST: AtomicU8 = AtomicU8::new(0);
    let now = match stage {
        Stage::Working(..) => 1,
        Stage::Removed => 2,
        _ => 0,
    };
    if LAST.swap(now, Ordering::Relaxed) != now && now != 1 {
        let _ = crate::sched::spawn(|| {
            look_for_room();
            redraw_soon();
        });
    }
    let items = match stage {
        Stage::Working(what, far) => vec![
            It::Big(format!("{}%", far / 10), String::from(what)),
            It::Bar(vec![(far, GREEN)]),
            note("Leave the USB stick in and the Surface on. You can go on using it."),
        ],
        Stage::Done => vec![
            It::Big(String::from("Installed"), String::new()),
            note(&format!("Restart, and {OS_NAME} starts from the SSD. Take the USB stick out once the screen goes dark, and keep it: it starts {OS_NAME} if the SSD ever doesn't.")),
            It::Buttons(vec![button("Restart now", Look::Blue, RESTART)]),
        ],
        Stage::Removed => vec![
            It::Big(String::from("Removed"), String::new()),
            note(&format!("{OS_NAME} is off the SSD, and Windows is as it was. This USB stick still starts {OS_NAME}.")),
            note("To give Windows the space back: right-click Start there, open Disk Management, right-click drive C: and choose Extend Volume."),
            It::Buttons(vec![button("Restart into Windows", Look::Blue, TO_WINDOWS)]),
        ],
        stage => {
            let place = PLACE.lock().clone();
            let mut v = match place {
                None => {
                    static LOOKED: AtomicBool = AtomicBool::new(false);
                    if !LOOKED.swap(true, Ordering::Relaxed) {
                        let _ = crate::sched::spawn(|| {
                            look_for_room();
                            redraw_soon();
                        });
                    }
                    vec![note("Looking at the SSD...")]
                }
                Some(Place::Free(r)) => vec![
                    It::Big(size(r.blocks()), String::from("free for it")),
                    note(&format!("{OS_NAME} runs from the USB stick now. On the SSD it starts and works faster. It uses only the free space: Windows and every other partition stay as they are. Your files and settings come along.")),
                ],
                Some(Place::Ours(n)) => vec![
                    It::Big(String::from("Already there"), size(n)),
                    note(&format!("The SSD has a {OS_NAME} partition. Installing again puts this stick's version on it. Files and settings on the SSD stay.")),
                ],
                Some(Place::Small(n)) => vec![
                    It::Big(size(n), format!("free, {} or more needed", size(crate::nvme::newpart::LEAST))),
                    note("Make space in Windows first: right-click Start, open Disk Management, right-click drive C: and choose Shrink Volume."),
                    note(&format!("Shrink it by {} MB, leave the new space unallocated, then start from this stick again.", GOOD / 2048)),
                ],
                Some(Place::No(e)) => vec![note(&format!("It can't be installed here: {e}."))],
            };
            if let Stage::Failed(e) = stage {
                v.insert(0, It::Kv(String::from("The last try stopped"), String::new(), ORANGE));
                v.insert(1, note(&e));
            }
            if matches!(*PLACE.lock(), Some(Place::Free(_) | Place::Ours(_))) {
                let mut b = vec![button("Install...", Look::Blue, INSTALL)];
                if matches!(*PLACE.lock(), Some(Place::Ours(_))) {
                    b.push(button("Remove...", Look::Red, REMOVE));
                }
                v.push(if crate::accounts::is_admin() { It::Buttons(b) } else { note("Only an administrator can install or remove it.") });
            }
            v
        }
    };
    Some(wide(title, GREEN, items))
}

fn storage() -> Pg {
    let locs = crate::more::drives();
    if locs.is_empty() {
        // Finding the drives reads them: never while holding the desktop. Once only.
        static LOOKED: AtomicBool = AtomicBool::new(false);
        if !LOOKED.swap(true, Ordering::Relaxed) {
            let _ = crate::sched::spawn(crate::files::ensure_locations);
        }
    }
    let size = crate::files::size_text;
    let sel = pick(P_STORAGE, locs.len());
    let rows = locs
        .iter()
        .enumerate()
        .map(|(k, l)| {
            let sub = match l.free {
                Some(f) if l.start.is_ok() => format!("{} free of {}", size(f), size(l.total)),
                _ => size(l.total),
            };
            let (r, c) = if l.start.is_ok() { ("", colors::DIM) } else { ("Locked", ORANGE) };
            row(Pic::Symbol(24, if l.start.is_ok() { IOS_BLUE } else { Color(0x7A, 0x80, 0x8C) }), &l.name, &sub, r, c, k, sel)
        })
        .collect();
    let junk = cleanup::report();
    if junk.is_none() {
        static LOOKED: AtomicBool = AtomicBool::new(false);
        if !LOOKED.swap(true, Ordering::Relaxed) {
            cleanup::start();
        }
    }
    let wait = || vec![note(if cleanup::busy() { "Looking through the drive..." } else { "Couldn't read the drive. Tap Look again." })];
    let cards = if tab(P_STORAGE) == 2 {
        let admin = crate::accounts::current_account().admin;
        match &junk {
            Some(r) => {
                let mut v: Vec<It> = cleanup::JUNK
                    .iter()
                    .enumerate()
                    .map(|(k, n)| {
                        let (b, files) = r.junk[k];
                        let t = if files == 0 { format!("{n}: none") } else { format!("{n}: {}, {}", size(b), plural(files, "file")) };
                        if files == 0 { It::Kv(t, String::new(), colors::DIM) } else { switch(&t, cleanup::ticked(k), Target::Set(TICK + k as u16)) }
                    })
                    .collect();
                let free = cleanup::to_free(r);
                if !admin {
                    v.push(note("Only an administrator can delete these."));
                } else if free > 0 {
                    v.push(It::Buttons(vec![button(&format!("Free {}", size(free)), Look::Blue, CLEAN)]));
                }
                let big: Vec<It> = r.biggest.iter().map(|(p, b)| It::Event(IOS_BLUE, p.clone(), size(*b))).collect();
                vec![
                    wide("CAN BE DELETED", GREEN, v),
                    wide("WHAT THEY ARE", IOS_BLUE, vec![note("Temporary files belong to Windows programs that are closed. Old installers are the downloads of programs you already installed.")]),
                    wide("BIGGEST FILES", ORANGE, if big.is_empty() { vec![note("No files of yours yet.")] } else { big }),
                ]
            }
            None => vec![wide("CAN BE DELETED", GREEN, wait())],
        }
    } else if tab(P_STORAGE) == 1 {
        let mut cards: Vec<Card> = install_card().into_iter().collect();
        cards.extend(match sysinfo::parts() {
            Some(p) if !p.is_empty() => {
                let bs = crate::nvme::block_size().max(512) as u64;
                let disk: u64 = p.iter().map(|x| x.0).sum::<u64>().max(1);
                let color = |ours: bool, name: &str| if ours { ORANGE } else if name == "Windows" { IOS_BLUE } else { Color(0x5A, 0x60, 0x70) };
                let mut v = vec![It::Big(size(disk * bs), plural(p.len(), "partition")), It::Bar(p.iter().map(|(n, o, name)| ((n * 1000 / disk) as u32, color(*o, name))).collect())];
                v.extend(p.iter().map(|(n, o, name)| It::Event(color(*o, name), name.clone(), size(n * bs))));
                vec![wide("INTERNAL SSD", ORANGE, v), wide("WINDOWS", IOS_BLUE, vec![note("Zarus OS writes only to its own partition. The Windows partitions are never changed.")])]
            }
            _ => vec![wide("INTERNAL SSD", ORANGE, vec![note("No internal SSD found.")])],
        });
        if crate::bootdev::booted().0 {
            cards.rotate_left(1);
        }
        cards
    } else {
        match locs.get(sel) {
            Some(l) => {
                let mut v = Vec::new();
                if let (Ok(_), Some(free)) = (&l.start, l.free) {
                    let used = l.total.saturating_sub(free);
                    let tenths = (used * 1000 / l.total.max(1)) as u32;
                    v.push(It::Big(format!("{} free", size(free)), format!("of {}", size(l.total))));
                    v.push(It::Bar(vec![(tenths, if tenths > 900 { RED } else { accent() })]));
                    v.push(kv("Used", format!("{}, {}%", size(used), tenths / 10)));
                } else {
                    v.push(It::Big(size(l.total), String::new()));
                }
                let mut about = vec![kv("Name", l.name.clone()), kv("Kind", l.detail.clone())];
                about.push(match &l.start {
                    Ok(_) => kvc("Opens", "Yes", GREEN),
                    Err(e) => kvc("Opens", *e, ORANGE),
                });
                let what = match &junk {
                    Some(r) => {
                        let all = r.kinds.iter().sum::<u64>().max(1);
                        let color = [IOS_BLUE, GREEN, ORANGE, RED, PURPLE];
                        let mut w = vec![It::Bar(r.kinds.iter().zip(color).map(|(&b, c)| ((b * 1000 / all) as u32, c)).collect())];
                        w.extend(r.kinds.iter().enumerate().map(|(k, &b)| It::Event(color[k], String::from(cleanup::KINDS[k]), size(b))));
                        w
                    }
                    None => wait(),
                };
                vec![card("SPACE", IOS_BLUE, v), card("DRIVE", PURPLE, about), wide("ON ZARUS OS'S DRIVE", ORANGE, what)]
            }
            None => vec![wide("DRIVES", IOS_BLUE, vec![note("Looking for drives. If none appear, tap Look again.")])],
        }
    };
    Pg {
        status: plural(locs.len(), "drive"),
        buttons: vec![button("Look again", Look::Plain, LOOK)],
        list: "Drives",
        empty: "No drives found yet.",
        rows,
        tabs: &["Usage", "Partitions", "Clean up"],
        cards,
        ..Pg::default()
    }
}

/// The zones of the list on the left, the chosen one first.
fn zone_list() -> Vec<u16> {
    let now = zones::chosen();
    let mut v: Vec<u16> = if now == 0 { Vec::new() } else { vec![now] };
    if BY_OFFSET.load(Ordering::Relaxed) {
        v.extend(zones::OFFSETS.iter().map(|&m| zones::offset(m)).filter(|&z| z != now));
    } else {
        v.extend((0..zones::ZONES.len()).map(zones::place).filter(|&z| z != now));
    }
    v
}

fn zone_rows() -> Vec<Row> {
    let now = zones::chosen();
    zone_list()
        .into_iter()
        .enumerate()
        .map(|(k, z)| {
            let also = zones::ZONES.get((z as usize).wrapping_sub(1)).map_or("", |z| z.also);
            row(Pic::Symbol(ZONE_ICON, if z == now { GREEN } else { IOS_BLUE }), &zones::name(z), also, &if also.is_empty() { String::new() } else { zones::gmt_text(zones::ahead_now(z)) }, colors::DIM, k, if now == 0 { usize::MAX } else { 0 })
        })
        .collect()
}

/// Year and month the calendar shows.
fn cal_month() -> (u32, u8) {
    match CAL_MONTH.load(Ordering::Relaxed) {
        0 => crate::time::date().map_or((2026, 1), |(y, m, ..)| (y as u32, m)),
        n => (n / 12, (n % 12) as u8 + 1),
    }
}

/// A month, weeks from Monday (from Sunday where the month is written first).
fn calendar() -> Vec<It> {
    use crate::time::{DAYS, MONTHS, date, days_from_civil};
    let (y, m) = cal_month();
    let (ty, tm, td, _) = date().unwrap_or((2026, 1, 1, 0));
    let here = (ty as u32, tm) == (y, m);
    let picked = CAL_DAY.load(Ordering::Relaxed);
    let first = days_from_civil(y as i64, m as i64, 1);
    let next = if m == 12 { days_from_civil(y as i64 + 1, 1, 1) } else { days_from_civil(y as i64, m as i64 + 1, 1) };
    let start = if prefs::DATE.load(Ordering::Relaxed) == 2 { 0 } else { 1 };
    let plain = |t: String, fg: Color, tap: Option<Target>| (t, fg, None, tap);
    let mut v = vec![
        It::Cells(vec![
            (String::from("<"), accent(), Some(IOS_FILL), Some(Target::Set(MONTH))),
            plain(format!("{} {y}", MONTHS[m as usize - 1]), colors::TEXT, Some(Target::Set(MONTH + 1))),
            (String::from(">"), accent(), Some(IOS_FILL), Some(Target::Set(MONTH + 2))),
        ]),
        It::Cells((0..7).map(|k| plain(String::from(&DAYS[(k + start) % 7][..3]), colors::DIM, None)).collect()),
    ];
    let before = (first + 4 - start as i64).rem_euclid(7);
    let mut d = 1 - before;
    while d <= next - first {
        let week = (d..d + 7)
            .map(|d| {
                if d < 1 || d > next - first {
                    return plain(String::new(), colors::DIM, None);
                }
                let today = here && d == td as i64;
                let fill = if today { Some(accent()) } else if d == picked as i64 { Some(IOS_FILL) } else { None };
                (format!("{d}"), colors::TEXT, fill, Some(Target::Set(DAY + d as u16)))
            })
            .collect();
        v.push(It::Cells(week));
        d += 7;
    }
    v
}

/// The picked day (days since 1970), when it isn't today.
fn picked_day() -> Option<(i64, i64)> {
    let d = CAL_DAY.load(Ordering::Relaxed);
    let (y, m) = cal_month();
    let day = crate::time::days_from_civil(y as i64, m as i64, d as i64);
    let today = crate::time::local_seconds()?.div_euclid(86_400);
    (d != 0 && day != today).then_some((day, today))
}

/// Beside the calendar: today and the picked day.
fn day_rows() -> Vec<Row> {
    let line = |k: usize, name: &str, day: i64, right: String| {
        let (_, m, d) = crate::time::civil_from_days(day);
        let mut r = row(Pic::Symbol(CALENDAR_ICON, if k == 0 { IOS_BLUE } else { PURPLE }), &format!("{}, {}", crate::time::DAYS[(day + 4).rem_euclid(7) as usize], prefs::day_text(m, d)), name, &right, colors::DIM, k, usize::MAX);
        r.tap = (k == 0).then_some(Target::Set(MONTH + 1));
        r
    };
    let mut v = Vec::new();
    if let Some(t) = crate::time::local_seconds() {
        v.push(line(0, "Today", t.div_euclid(86_400), String::new()));
    }
    if let Some((day, today)) = picked_day() {
        let n = plural((day - today).unsigned_abs() as usize, "day");
        v.push(line(1, "Picked day", day, if day > today { format!("in {n}") } else { format!("{n} ago") }));
    }
    v
}

/// The time and date can be set here: by an administrator, once a zone is picked and
/// while the internet doesn't set them.
fn by_hand() -> bool {
    crate::accounts::current_account().admin && zones::chosen() != 0 && nettime::AUTO.load(Ordering::Relaxed) == 0
}

/// About > Date & time.
fn date_time() -> Vec<Card> {
    let now = crate::time::clock().map_or(String::from("--:--"), |(h, m)| prefs::time_text(h, m));
    let date = crate::time::date().map_or(String::new(), |(_, mo, d, wd)| format!("{}, {}", crate::time::DAYS[wd as usize], prefs::day_text(mo, d)));
    let admin = crate::accounts::current_account().admin;
    let zone = zones::chosen();
    let mut place = vec![choice("Pick by", &["Place", "GMT"], BY_OFFSET.load(Ordering::Relaxed) as usize, ZONES_BY)];
    place.push(note(if zone == 0 { "Pick where you are on the left." } else { "Summer time is included for places. Windows keeps its own time zone." }));
    let mut v = vec![
        card("NOW", IOS_BLUE, vec![It::Big(now, date), kv("Time zone", zones::name(zone)), kv("Offset", if zone == 0 { String::from("-") } else { zones::gmt_text(zones::ahead_now(zone)) })]),
        card("TIME ZONE", GREEN, place),
        wide("HOW THEY ARE WRITTEN", PURPLE, vec![pref_choice("Times", &["17:05", "5:05 pm"], &prefs::CLOCK12), pref_choice("Dates", &["22 Dec", "22/12", "12/22"], &prefs::DATE), note("Used in the menu bar, on the lock screen and in lists.")]),
    ];
    if admin {
        let auto = nettime::AUTO.load(Ordering::Relaxed) != 0;
        let mut set = vec![switch("Set from the internet", auto, Target::Set(AUTO_TIME))];
        if auto {
            set.push(kv("Last checked", nettime::status()));
        } else if zone == 0 {
            set.push(note("Pick a time zone to set the time by hand."));
        } else {
            set.push(It::Buttons(CLOCK_STEPS.iter().enumerate().map(|(k, s)| button(s.0, Look::Plain, CLOCK + k as u16)).collect()));
        }
        set.push(note("Only Zarus OS changes. Windows keeps its own time."));
        v.insert(2, wide("SET THE TIME", ORANGE, set));
    }
    v
}

/// "2026-12-23" in the chosen date format, with the year.
fn iso_day(t: &str) -> String {
    let mut n = t.split('-').map(|p| p.parse::<u16>().unwrap_or(0));
    match (n.next(), n.next(), n.next()) {
        (Some(y), Some(m), Some(d)) => {
            let day = prefs::day_text(m as u8, d as u8);
            let sep = if day.contains('/') { '/' } else { ' ' };
            format!("{day}{sep}{y}")
        }
        _ => String::from("Unknown"),
    }
}

/// About > Software: what runs now, and what the last versions brought.
fn software(up: &str) -> Vec<Card> {
    use version::Kind;
    let sys = crate::more::system();
    let ready = sys.ready_ms;
    let mut v = vec![
        card("ZARUS OS", IOS_BLUE, vec![It::Big(format!("Version {}", sys.version), String::new()), kv("Build", sys.build), kv("Kernel", sys.kernel), kv("Date", iso_day(sys.build_date))]),
        card("THIS START", GREEN, vec![kv("Up for", up), kv("Started in", format!("{ready} ms")), kv("From", if crate::disks::booted_from_ssd() { "The SSD" } else { "The USB stick" }), kv("Device", "Surface Go")]),
    ];
    let all = version::releases();
    let k = (NEWS.load(Ordering::Relaxed) as usize).min(all.len().saturating_sub(1));
    let Some(r) = all.get(k) else { return v };
    let names: Vec<&str> = all.iter().take(3).map(|r| r.version).collect();
    let mut news = vec![choice(&format!("Version {}, {}", r.version, iso_day(r.date)), &names, k, RELEASE)];
    for (kind, title, color) in [(Kind::New, "New features", GREEN), (Kind::Better, "Enhancements", accent()), (Kind::Fixed, "Bug fixes", ORANGE)] {
        let mut it = r.changes.iter().filter(|c| c.0 == kind).peekable();
        if it.peek().is_some() {
            news.push(note(title));
            news.extend(it.map(|c| It::Event(color, String::from(c.1), String::new())));
        }
    }
    v.push(wide("WHAT'S NEW", PURPLE, news));
    v
}

/// About > Update: the new version there is, how it is coming along, and how updates come.
fn updates() -> Vec<Card> {
    use crate::OS_NAME;
    use crate::sysupdate::{self as su, Stage};
    use version::Kind;
    let n = su::now();
    let here = crate::more::system().version;
    let size = crate::files::size_text;
    let new = n.new.as_ref().map_or("", |r| r.version.as_str());
    let percent = |at: u64, all: u64| (at * 100 / all.max(1)).min(100);
    let bar = |at: u64, all: u64| It::Bar(vec![((at * 1000 / all.max(1)).min(1000) as u32, GREEN)]);
    let waits = || note("You can go on working. Nothing changes until you restart, and it asks before it does.");
    let mut v = Vec::new();
    if let Some(f) = &n.failed {
        v.push(wide(&format!("{f} DIDN'T START"), ORANGE, vec![
            It::Big(format!("You are on {} again", here), String::new()),
            note(&format!("Version {f} didn't start twice in a row, so {OS_NAME} went back by itself. Your files and settings are as they were. It won't offer {f} again; the next version will be offered as usual.")),
        ]));
    }
    let mut now = match (n.stage, &n.new) {
        (Stage::Downloading(at, all), _) => {
            let what = if all == 0 { String::from("Comparing with what is here") } else { format!("Downloading, {} of {}", size(at), size(all)) };
            wide(&format!("UPDATING TO {new}"), GREEN, vec![It::Big(format!("{}%", percent(at, all)), what), bar(at, all), waits(), It::Buttons(vec![button("Stop", Look::Plain, UPDATE + 2)])])
        }
        (Stage::Checking(at, all), _) => wide(&format!("UPDATING TO {new}"), GREEN, vec![It::Big(format!("{}%", percent(at, all)), String::from("Checking what came")), bar(at, all), waits()]),
        (Stage::Installing, _) => wide(&format!("UPDATING TO {new}"), GREEN, vec![It::Big(String::from("Installing"), String::from("It restarts in a moment"))]),
        (stage, Some(r)) => {
            let ready = stage == Stage::Ready;
            let mut after = iso_day(&r.date);
            if let Some(s) = n.size.filter(|_| !ready) {
                after = format!("{}, {after}", size(s));
            }
            let mut it = vec![It::Big(format!("{OS_NAME} {new}"), after)];
            let all = ALL_NEWS.load(Ordering::Relaxed);
            for (k, t) in r.news.iter().take(if all { usize::MAX } else { 3 }) {
                it.push(It::Event(match k { Kind::New => GREEN, Kind::Better => accent(), Kind::Fixed => ORANGE }, t.clone(), String::new()));
            }
            if ready {
                it.push(note("It is downloaded and checked. The restart takes about a minute. If the new version doesn't start, this one comes back by itself."));
            }
            let mut b = match stage {
                Stage::Ready => vec![button("Restart", Look::Blue, UPDATE + 3)],
                Stage::Looking => {
                    it.push(note("Comparing it with what is here..."));
                    Vec::new()
                }
                _ => vec![button("Download", Look::Blue, UPDATE + 1)],
            };
            if r.news.len() > 3 {
                b.push(button(if all { "Fewer changes" } else { "All changes" }, Look::Plain, UPDATE + 4));
            }
            if !b.is_empty() {
                it.push(It::Buttons(b));
            }
            wide(if ready { "READY TO RESTART" } else { "READY FOR THIS SURFACE" }, IOS_BLUE, it)
        }
        (stage, None) => {
            let mut it = vec![It::Big(format!("{OS_NAME} {}", here), String::new())];
            if !su::open() {
                it.push(note("Updates over Wi-Fi aren't open yet."));
            } else {
                it.push(note(&match n.looked.as_str() {
                    _ if stage == Stage::Looking => String::from("Looking for a newer version..."),
                    "" => String::from("Nobody looked for a newer version yet."),
                    d if n.failed.is_some() => format!("There is no other new version yet. Last looked on {}.", iso_day(d)),
                    d => format!("The newest version there is. Last looked on {}.", iso_day(d)),
                }));
                it.push(It::Buttons(vec![button("Look now", Look::Plain, UPDATE)]));
            }
            wide("THIS SURFACE", IOS_BLUE, it)
        }
    };
    if let Some(e) = &n.error {
        // (Above the buttons.)
        let at = now.items.iter().position(|i| matches!(i, It::Buttons(_))).unwrap_or(now.items.len());
        now.items.insert(at, It::Event(RED, e.clone(), String::new()));
    }
    if !crate::accounts::is_admin() && su::open() {
        now.items.retain(|i| !matches!(i, It::Buttons(_)));
        now.items.push(note("Someone with an administrator account can update it."));
    }
    v.push(now);
    v.push(wide("HOW UPDATES COME", PURPLE, vec![
        switch("Look for updates once a day, on Wi-Fi", su::LOOK.load(Ordering::Relaxed) != 0, Target::Set(UPDATE + 5)),
        switch("Install by itself at night, while charging", su::NIGHT.load(Ordering::Relaxed) != 0, Target::Set(UPDATE + 6)),
        note("At night means between 2 and 5, when nobody has used it for half an hour and no program with unsaved work is open."),
        note("Every update is signed. One that was changed on the way isn't installed."),
    ]));
    v
}

fn about() -> Pg {
    let s = crate::time::uptime_ms() / 1000;
    let up = if s >= 3600 { format!("{} h {} min", s / 3600, s / 60 % 60) } else { format!("{} min", s / 60) };
    let rows = sysinfo::hardware()
        .into_iter()
        .map(|(n, st, ok)| {
            let sym = match n {
                "Wi-Fi" => 3,
                "Bluetooth" => 4,
                "Cameras" => 1,
                "Battery" => 22,
                "Touch screen" => 5,
                _ => 8,
            };
            Row { pic: Pic::Symbol(sym, if ok { IOS_BLUE } else { Color(0x5A, 0x60, 0x70) }), name: String::from(n), sub: String::new(), right: st, color: if ok { GREEN } else { colors::DIM }, on: false, tap: None }
        })
        .collect();
    let t = tab(P_ABOUT);
    let cards = if t == 5 {
        vec![wide("", RED, calendar())]
    } else if t == 4 {
        date_time()
    } else if t == 0 {
        updates()
    } else if t == 1 {
        software(&up)
    } else {
        sysinfo::cards()
            .into_iter()
            .filter(|c| matches!(c.title, "PROCESSOR" | "MEMORY" | "STORAGE" | "DISPLAY" | "GRAPHICS") == (t == 2))
            .map(|c| {
                let mut v = vec![It::Big(c.big, c.after)];
                if !c.bar.is_empty() {
                    v.push(It::Bar(c.bar));
                }
                if let Some((vals, top, col)) = c.spark {
                    v.push(It::Graph(vals, top, col));
                }
                // The cards here are narrow: one fact a line.
                v.extend(c.lines.iter().flat_map(|l| l.split("   ")).filter(|l| !l.trim().is_empty()).map(|l| note(l.trim())));
                if c.cmd.is_some() {
                    v.pop();
                    v.push(It::Buttons(vec![button("Open the graph", Look::Blue, CMD)]));
                }
                card(c.title, c.color, v)
            })
            .collect()
    };
    Pg {
        status: format!("Zarus OS {}, build {}", crate::more::system().version, crate::more::system().build),
        list: ["Hardware", "Time zone", "Date"][t.saturating_sub(3).min(2)],
        note: if t == 4 && zones::chosen() != 0 { zones::gmt_text(zones::ahead_now(zones::chosen())) } else { String::new() },
        rows: match t {
            4 => zone_rows(),
            5 => day_rows(),
            _ => rows,
        },
        foot: (t == 5 && picked_day().is_some() && by_hand()).then_some(("Set the date to the picked day", Target::Set(SET_DATE))),
        tabs: &["Update", "Software", "System", "Power", "Date & time", "Calendar"],
        cards,
        ..Pg::default()
    }
}

/// What the icon `code` does (tips.rs).
pub(super) fn tip(code: u16) -> Option<&'static str> {
    match code {
        MONTH => Some("Previous month"),
        c if c == MONTH + 2 => Some("Next month"),
        _ => lookpage::tip(code),
    }
}
