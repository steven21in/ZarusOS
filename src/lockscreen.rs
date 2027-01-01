//! The lock screen, iOS style: the date and a big clock on the wallpaper, the person's
//! picture and name, PIN dots and round number keys; the other people at the bottom
//! left (tap one to switch). Face ID picks whoever is looking.

use super::*;
use crate::{accounts, prefs};

/// The person the lock screen is for (accounts index).
static LOCK_USER: AtomicU8 = AtomicU8::new(0);

pub(super) fn lock_user() -> usize {
    let i = LOCK_USER.load(Ordering::Relaxed) as usize;
    // Someone was removed meanwhile: back to whoever is signed in.
    if i < accounts::list().len() { i } else { accounts::current() }
}

pub(super) fn set_lock_user(i: usize) {
    LOCK_USER.store(i as u8, Ordering::Relaxed);
}

/// The PIN of the person on the lock screen.
pub(super) fn lock_pin() -> Option<accounts::Pin> {
    accounts::get(lock_user()).and_then(|a| a.pin)
}

/// The clock is small, or in two lines (only where there is room: a wide screen).
fn clock_style(a: Rect) -> u8 {
    match prefs::LOCK_STYLE.load(Ordering::Relaxed) {
        prefs::LOCK_TWO if a.w * 10 < a.h * 12 => 0,
        s => s,
    }
}

/// How high the whole clock is.
fn clock_block(a: Rect) -> usize {
    let h = framebuffer::clock_height();
    match clock_style(a) {
        prefs::LOCK_SMALL => h / 2,
        prefs::LOCK_TWO => h * 9 / 4,
        _ => h,
    }
}

fn draw_clock(a: Rect, cx: usize, y: usize, clock: &str) {
    let style = clock_style(a);
    let small = style == prefs::LOCK_SMALL;
    let line = |y: usize, t: &str| {
        let w = framebuffer::clock_width(t) / if small { 2 } else { 1 };
        framebuffer::with_console(|c| c.draw_clock(cx.saturating_sub(w / 2), y, t, colors::TEXT, small));
    };
    match clock.split_once(':').filter(|_| style == prefs::LOCK_TWO) {
        Some((h, m)) => {
            line(y, h);
            line(y + framebuffer::clock_height() * 5 / 4, m);
        }
        None => line(y, clock),
    }
}

struct Geo {
    a: Rect,
    /// Date and clock: their centre x (left column on a wide screen).
    tx: usize,
    date_y: usize,
    clock_y: usize,
    /// Battery / Wi-Fi card under the clock (wide screens).
    info: Option<Rect>,
    /// Frosted panel holding the picture, name, PIN dots and keys (wide screens).
    panel: Option<Rect>,
    /// Picture: centre and radius.
    av: (usize, usize, usize),
    /// Centre x of the name, message, dots and keys.
    px: usize,
    name_y: usize,
    msg_y: usize,
    dots_y: usize,
    /// Keys: top-left of the grid, key size, gap.
    keys: (usize, usize, usize, usize),
}

fn geo(d: &Desk) -> Geo {
    let a = Rect { x: 0, y: d.top, w: d.w, h: d.h - d.top };
    let big = d.big.val();
    let small = d.small.val();
    let clock_h = clock_block(a);
    let u = a.h / 60;
    let gap = (d.bar / 3).max(8);
    if a.w * 10 >= a.h * 12 {
        // Wide (landscape): clock and date on the left, a frosted panel on the right.
        let pw = (a.w * 32 / 100).max(d.bar * 8).min(a.w / 2);
        let panel = Rect { x: a.x + a.w * 58 / 100, y: a.y + u * 3, w: pw, h: a.h - u * 6 };
        let px = panel.x + pw / 2;
        let r = d.bar * 3 / 2;
        let av_cy = panel.y + u * 3 + d.bar / 2 + r;
        let name_y = av_cy + r + d.bar / 3 + 6 + d.bar / 8 + 4 + u * 2;
        // Room for a message of two lines round msg_y.
        let msg_y = name_y + big + u + small / 2;
        let dots_y = msg_y + small * 3 / 2 + u * 2;
        let top = dots_y + u * 4;
        let room = (panel.y + panel.h).saturating_sub(top + u * 3);
        let k = ((room.saturating_sub(3 * gap)) / 4).min(d.bar * 2).min((pw.saturating_sub(4 * gap)) / 3).max(d.bar);
        let gx = px - (3 * k + 2 * gap) / 2;
        let tx = a.x + panel.x.saturating_sub(a.x) / 2;
        // The middle of the clock stays put whatever its style.
        let clock_y = (a.y + a.h * 30 / 100 + framebuffer::clock_height() / 2).saturating_sub(clock_h / 2);
        let date_y = clock_y + clock_h + u * 2;
        let iw = (panel.x.saturating_sub(a.x) * 7 / 10).min(d.bar * 14);
        let lines = prefs::LOCK_BATTERY.load(Ordering::Relaxed) as usize + prefs::LOCK_WIFI.load(Ordering::Relaxed) as usize;
        let info = (lines > 0).then(|| Rect { x: tx - iw / 2, y: date_y + big + u * 4, w: iw, h: (small + 6) * lines - 6 + d.bar * 2 / 3 + 6 });
        return Geo { a, tx, date_y, clock_y, info, panel: Some(panel), av: (px, av_cy, r), px, name_y, msg_y, dots_y, keys: (gx, top, k, gap) };
    }
    // A message goes above the date here.
    let date_y = a.y + u * 2 + if prefs::message().is_empty() { 0 } else { small + u / 2 };
    let clock_y = date_y + big + u;
    let r = d.bar * 5 / 4;
    let av_cy = clock_y + clock_h + u * 2 + r + d.bar / 3;
    let name_y = av_cy + r + d.bar / 3 + 6 + d.bar / 8 + 4 + u;
    let msg_y = name_y + big + u / 2 + small / 2;
    let dots_y = msg_y + small * 3 / 2 + u * 2;
    // The keys take what is left (four rows).
    let top = dots_y + u * 4;
    let room = (a.y + a.h).saturating_sub(top + u * 2);
    let k = ((room.saturating_sub(3 * gap)) / 4).min(d.bar * 2).max(d.bar);
    let gx = a.x + (a.w - (3 * k + 2 * gap)) / 2;
    let cx = a.x + a.w / 2;
    Geo { a, tx: cx, date_y, clock_y, info: None, panel: None, av: (cx, av_cy, r), px: cx, name_y, msg_y, dots_y, keys: (gx, top, k, gap) }
}

/// The wallpaper, if the lock screen shows it as a picture.
fn picture() -> Option<alloc::sync::Arc<wallpaper::Pic>> {
    if wallpaper::LOCK.load(Ordering::Relaxed) != 0 { wallpaper::now() } else { None }
}

/// How much of a picture's light is left (of 256): the writing is white.
fn light(p: &wallpaper::Pic) -> u32 {
    if p.bright { 150 } else { 215 }
}

fn dimmed(c: Color, keep: u32) -> Color {
    let m = |v: u8| (v as u32 * keep / 256) as u8;
    Color(m(c.0), m(c.1), m(c.2))
}

/// The lock screen's colour on row `y`, and at a place.
fn ground(y: usize) -> Color {
    if let Some(p) = picture() {
        return dimmed(p.row_color(y), light(&p));
    }
    dusk_color(y)
}

fn ground_at(x: usize, y: usize) -> Color {
    match picture() {
        Some(p) => dimmed(framebuffer::with_console(|c| c.decode(p.raw(x, y))).unwrap_or(p.row_color(y)), light(&p)),
        None => ground(y),
    }
}

/// Fill a part of the screen with the lock screen's wallpaper.
pub(super) fn fill(x: usize, y: usize, w: usize, h: usize) {
    let Some(p) = picture() else { return fill_rows(x, y, w, h, ground) };
    let keep = light(&p);
    let x1 = (x + w).min(p.w);
    if x >= x1 {
        return;
    }
    let mut part = Vec::with_capacity((x1 - x) * h);
    for row in y..(y + h).min(p.h) {
        part.extend(p.px[row * p.w + x..row * p.w + x1].iter().map(|v| ((v & 0xFF00FF) * keep >> 8 & 0xFF00FF) | ((v & 0xFF00) * keep >> 8 & 0xFF00)));
    }
    framebuffer::with_console(|c| {
        c.put_part(&part, x1 - x, x, y, x, y, x1, y + h);
        c.show_rect(x, y, w, h);
    });
}

/// The frosted panel's colour on row `y` (the wallpaper there, lightened).
fn glass_color(y: usize) -> Color {
    mix_color(ground(y), Color(255, 255, 255), 0.13)
}

/// What lies under point (x, y): the panel or the wallpaper.
fn under(g: &Geo, x: usize, y: usize) -> Color {
    match g.panel {
        Some(p) if x >= p.x && x < p.x + p.w && y >= p.y && y < p.y + p.h => glass_color(y),
        _ => ground_at(x, y),
    }
}

/// A frosted rounded rectangle over the wallpaper (rows of lightened wallpaper, a thin
/// light edge), rows y0..y1 of it only (for partial redraws).
fn glass(r: Rect, rad: usize, y0: usize, y1: usize) {
    let edge = |y: usize| mix_color(ground(y), Color(255, 255, 255), 0.32);
    framebuffer::with_console(|c| {
        for y in y0.max(r.y)..y1.min(r.y + r.h) {
            // Inset of the rounded corners on this row.
            let dy = if y < r.y + rad { r.y + rad - y } else if y >= r.y + r.h - rad { y + 1 + rad - (r.y + r.h) } else { 0 };
            let inset = if dy == 0 { 0 } else { rad - crate::floats::sqrt((rad * rad - dy.min(rad) * dy.min(rad)) as f32) as usize };
            let (x0, w) = (r.x + inset, r.w.saturating_sub(2 * inset));
            if w == 0 {
                continue;
            }
            c.fill_rect(x0, y, w, 1, glass_color(y));
            let e = edge(y);
            if y == r.y || y + 1 == r.y + r.h {
                c.fill_rect(x0, y, w, 1, e);
            } else {
                c.put_rgb(x0, y, e);
                c.put_rgb(x0 + w - 1, y, e);
            }
        }
    });
}

fn date_text() -> String {
    const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
    const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    match time::date() {
        Some((y, m, day, _)) => {
            // Day of the week (Sakamoto).
            const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
            let yy = if m < 3 { y as i32 - 1 } else { y as i32 };
            let wd = (yy + yy / 4 - yy / 100 + yy / 400 + T[(m as usize + 11) % 12] + day as i32).rem_euclid(7) as usize;
            let month = MONTHS[(m as usize + 11) % 12];
            // Written out, but in the order chosen in Settings.
            if prefs::DATE.load(Ordering::Relaxed) == 2 { format!("{}, {month} {day}", DAYS[wd]) } else { format!("{} {day} {month}", DAYS[wd]) }
        }
        None => String::new(),
    }
}

/// A light disc over `under` (keys).
fn disc(cx: usize, cy: usize, r: usize, tint: f32, under: Color) -> Color {
    let c = mix_color(under, Color(255, 255, 255), tint);
    aa_round(cx - r, cy - r, 2 * r, 2 * r, r, c, under);
    c
}

fn mix_color(a: Color, b: Color, t: f32) -> Color {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t) as u8;
    Color(m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

/// A person's picture: their colour and initial, `r` radius, centred at (cx, cy).
fn avatar(cx: usize, cy: usize, r: usize, i: usize, who: &accounts::Account, ring: bool, size: framebuffer::RasterHeight) {
    avatar_on(cx, cy, r, i, who, ring, size, ground_at(cx, cy))
}

/// Person `i`'s picture: their profile photo, or their colour and initial.
#[allow(clippy::too_many_arguments)]
fn avatar_on(cx: usize, cy: usize, r: usize, i: usize, who: &accounts::Account, ring: bool, size: framebuffer::RasterHeight, under: Color) {
    if ring {
        aa_round(cx - r - 5, cy - r - 5, 2 * r + 10, 2 * r + 10, r + 5, Color(255, 255, 255), under);
        aa_round(cx - r - 2, cy - r - 2, 2 * r + 4, 2 * r + 4, r + 2, under, Color(255, 255, 255));
    }
    if crate::photos::draw_round(i, cx, cy, r) {
        return;
    }
    let c = accounts::color(who);
    aa_round(cx - r, cy - r, 2 * r, 2 * r, r, c, under);
    let t = accounts::initial(&who.name);
    let scale = if r > size.val() * 2 { 2 } else { 1 };
    let tw = framebuffer::text_width(&t, size, true) * scale;
    framebuffer::with_console(|con| con.draw_text_scaled(cx - tw / 2, cy - size.val() * scale / 2, &t, colors::TEXT, c, size, true, scale));
}

/// `t` in at most two lines of at most `w` pixels (the second ends in "..." if cut).
fn wrap(t: &str, w: usize, size: framebuffer::RasterHeight) -> Vec<String> {
    let width = |s: &str| framebuffer::text_width(s, size, false);
    if width(t) <= w {
        return alloc::vec![String::from(t)];
    }
    let mut first = String::new();
    let mut rest = t;
    for (i, _) in t.match_indices(' ') {
        if width(&t[..i]) > w {
            break;
        }
        first = String::from(&t[..i]);
        rest = &t[i + 1..];
    }
    if first.is_empty() {
        first = String::new();
        rest = t;
    }
    let mut second = String::from(rest);
    if width(&second) > w {
        while !second.is_empty() && width(&second) + width("...") > w {
            second.pop();
        }
        second.push_str("...");
    }
    if first.is_empty() { alloc::vec![second] } else { alloc::vec![first, second] }
}

fn centred_over(y: usize, cx: usize, t: &str, fg: Color, size: framebuffer::RasterHeight, bold: bool) {
    let w = framebuffer::text_width(t, size, bold);
    framebuffer::with_console(|c| c.draw_text_over(cx.saturating_sub(w / 2), y, t, fg, size, bold));
}

pub(super) fn draw_lock(d: &mut Desk) {
    let g = geo(d);
    let a = g.a;
    fill(a.x, a.y, a.w, a.h);
    if let Some(p) = g.panel {
        glass(p, d.bar * 2 / 3, p.y, p.y + p.h);
    }
    d.app_hits.clear();
    d.clock_shown.clear();
    let people = accounts::list();
    let me = lock_user().min(people.len() - 1);
    let who = &people[me];
    // Picture with the Face ID ring (tap: look for the face again).
    draw_face(d, false);
    let (cx, cy, r) = g.av;
    d.app_hits.push((Rect { x: cx - r, y: cy - r, w: 2 * r, h: 2 * r }, Target::FaceRetry));
    centred_over(g.name_y, g.px, &who.name, colors::TEXT, d.big, true);
    if who.pin.is_some() {
        // Round number keys, with letters like a phone's; the last row: 0 and delete.
        let (gx, gy, k, gap) = g.keys;
        let labels = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "", "0", "Del"];
        let letters = ["", "ABC", "DEF", "GHI", "JKL", "MNO", "PQRS", "TUV", "WXYZ", "", "", ""];
        for (n, l) in labels.iter().enumerate() {
            if l.is_empty() {
                continue;
            }
            let (kx, ky) = (gx + (n % 3) * (k + gap), gy + (n / 3) * (k + gap));
            let fill = disc(kx + k / 2, ky + k / 2, k / 2, 0.2, under(&g, kx + k / 2, ky + k / 2));
            let t = *l;
            let sub = letters[n];
            let tw = framebuffer::text_width(t, d.big, false);
            let ty = if sub.is_empty() { ky + (k - d.big.val()) / 2 } else { ky + (k - d.big.val() - d.small.val()) / 2 };
            framebuffer::with_console(|c| c.draw_text_sized(kx + (k - tw) / 2, ty, t, colors::TEXT, fill, d.big, false));
            if !sub.is_empty() && k >= d.big.val() + d.small.val() + 8 {
                let sw = framebuffer::text_width(sub, framebuffer::RasterHeight::Size16, true);
                framebuffer::with_console(|c| c.draw_text_sized(kx + (k - sw) / 2, ty + d.big.val(), sub, Color(0xE8, 0xE8, 0xF0), fill, framebuffer::RasterHeight::Size16, true));
            }
            let tgt = match *l {
                "Del" => Target::PinDel,
                n => Target::Digit(n.as_bytes()[0] - b'0'),
            };
            d.app_hits.push((Rect { x: kx, y: ky, w: k, h: k }, tgt));
        }
    } else {
        // No PIN: one button signs in.
        let (gx, gy, k, gap) = g.keys;
        let (bw, bh) = (3 * k + 2 * gap, d.bar * 5 / 4);
        let below = under(&g, gx + bw / 2, gy + bh / 2);
        let fill = mix_color(below, Color(255, 255, 255), 0.22);
        aa_round(gx, gy, bw, bh, bh / 2, fill, below);
        let t = "Sign In";
        let tw = framebuffer::text_width(t, d.big, true);
        framebuffer::with_console(|c| c.draw_text_sized(gx + (bw - tw) / 2, gy + (bh - d.big.val()) / 2, t, colors::TEXT, fill, d.big, true));
        d.app_hits.push((Rect { x: gx, y: gy, w: bw, h: bh }, Target::SignIn));
    }
    // The other people, bottom left.
    if people.len() > 1 {
        let pr = d.bar / 2;
        let mut y = a.y + a.h - d.bar / 2 - pr;
        for (i, p) in people.iter().enumerate().rev() {
            let x = d.bar / 2 + pr;
            avatar(x, y, pr, i, p, i == me, d.small);
            framebuffer::with_console(|c| c.draw_text_over(x + pr + d.bar / 3, y - d.small.val() / 2, &p.name, colors::TEXT, d.small, i == me));
            let w = pr * 2 + d.bar / 3 + framebuffer::text_width(&p.name, d.small, true) + d.bar / 2;
            d.app_hits.push((Rect { x: x - pr, y: y - pr, w, h: 2 * pr }, Target::LockUser(i as u8)));
            y = y.saturating_sub(2 * pr + d.bar / 3);
        }
    }
    // Whatever the person wrote for whoever finds the Surface.
    let msg = prefs::message();
    if !msg.is_empty() {
        let u = a.h / 60;
        let (y, w) = match (g.panel, g.info) {
            (Some(p), Some(r)) => (r.y + r.h + u * 3, p.x.saturating_sub(a.x) * 7 / 10),
            (Some(p), None) => (g.date_y + d.big.val() + u * 4, p.x.saturating_sub(a.x) * 7 / 10),
            _ => (a.y + u, a.w - d.bar),
        };
        // One line only on a tall screen: the date is right below it.
        let most = if g.panel.is_some() { 2 } else { 1 };
        for (k, l) in wrap(&msg, w, d.small).iter().take(most).enumerate() {
            centred_over(y + k * (d.small.val() + 6), g.tx, l, Color(0xEE, 0xEE, 0xF4), d.small, true);
        }
    }
    draw_lock_text(d);
}

// ---- the Face ID ring ---------------------------------------------------------------

/// What the ring around the picture shows: 0 resting, 1 looking (Face ID running),
/// 2 recognised, 3 not recognised. Set by the desktop's face unlock.
static RING: AtomicU8 = AtomicU8::new(0);
static RING_AT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub(super) const RING_REST: u8 = 0;
pub(super) const RING_LOOK: u8 = 1;
pub(super) const RING_OK: u8 = 2;
pub(super) const RING_FAIL: u8 = 3;

const RING_GREEN: Color = Color(0x30, 0xD1, 0x58);
const RING_RED: Color = Color(0xFF, 0x45, 0x3A);
const SEGMENTS: usize = 60;

// ---- the eyes ----

const EYE_DISC: Color = Color(0x16, 0x1A, 0x30);
const EYE_WHITE: Color = Color(0xF5, 0xF5, 0xFF);
const EYE_PUPIL: Color = Color(0x1E, 0x22, 0x3C);

/// UI tests: a fixed moment for the eyes (0: the clock), so pictures don't move.
static EYES_AT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub(super) fn freeze_eyes(at: u64) {
    EYES_AT.store(at, Ordering::SeqCst);
}

/// Paint a shape given by its distance function (< 0 inside) in the box, smoothly
/// edged over `bg`.
fn shape(x0: f32, y0: f32, x1: f32, y1: f32, color: Color, bg: Color, dist: impl Fn(f32, f32) -> f32) {
    let (xa, ya) = (x0.max(0.0) as usize, y0.max(0.0) as usize);
    let (xb, yb) = (x1.max(0.0) as usize + 1, y1.max(0.0) as usize + 1);
    framebuffer::with_console(|c| {
        for py in ya..yb {
            for px in xa..xb {
                let a = (0.5 - dist(px as f32 + 0.5, py as f32 + 0.5)).clamp(0.0, 1.0);
                if a > 0.0 {
                    let m = |p: u8, q: u8| (p as f32 + (q as f32 - p as f32) * a + 0.5) as u8;
                    c.put_rgb(px, py, Color(m(bg.0, color.0), m(bg.1, color.1), m(bg.2, color.2)));
                }
            }
        }
    });
}

fn len(x: f32, y: f32) -> f32 {
    crate::floats::sqrt(x * x + y * y)
}

/// Distance to the segment a-b, less half the thickness.
fn seg_dist(px: f32, py: f32, a: (f32, f32), b: (f32, f32), th: f32) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let t = (((px - a.0) * dx + (py - a.1) * dy) / (dx * dx + dy * dy).max(1e-3)).clamp(0.0, 1.0);
    len(px - a.0 - t * dx, py - a.1 - t * dy) - th / 2.0
}

/// The pair of eyes inside the picture: looking around for a face, following the
/// face once seen, smiling when it's you, frowning when it isn't.
fn draw_eyes(cx: usize, cy: usize, r: usize, st: u8, det: Option<&crate::facenet::Det>, now: u64) {
    let t = match EYES_AT.load(Ordering::SeqCst) {
        0 => now,
        f => f,
    };
    let rf = r as f32;
    let (cx, cy) = (cx as f32, cy as f32);
    let (ew, eh, gap) = (rf * 0.27, rf * 0.42, rf * 0.35);
    let bg = EYE_DISC;
    let pi = core::f32::consts::PI;
    match st {
        RING_OK => {
            // Happy: two arcs, like smiling eyes.
            let col = RING_GREEN;
            let th = rf * 0.09;
            for sx in [-1.0f32, 1.0] {
                let (ex, ey) = (cx + sx * gap, cy + rf * 0.05);
                let rr = ew;
                shape(ex - rr - th, ey - rr - th, ex + rr + th, ey + th, col, bg, |x, y| {
                    let ring = (len(x - ex, y - ey) - rr).abs() - th / 2.0;
                    // Only the top: rounded ends where the arc stops.
                    if y <= ey - rr * 0.2 {
                        ring
                    } else {
                        let end = |s: f32| seg_dist(x, y, (ex + s * rr * 0.98, ey - rr * 0.2), (ex + s * rr * 0.98, ey - rr * 0.2), th);
                        end(-1.0).min(end(1.0))
                    }
                });
            }
        }
        RING_FAIL => {
            // Not you: flat, frowning eyes.
            let col = Color(0xFF, 0x8C, 0x82);
            for sx in [-1.0f32, 1.0] {
                let (ex, ey) = (cx + sx * gap, cy);
                let (a, b) = ((ex - ew, ey), (ex + ew, ey));
                let th = rf * 0.09;
                shape(ex - ew - th, ey - th, ex + ew + th, ey + th, col, bg, |x, y| seg_dist(x, y, a, b, th));
                // The brow slopes down towards the middle.
                let inner = -sx;
                let (b0, b1) = ((ex + inner * ew * 0.8, ey - rf * 0.12), (ex - inner * ew * 0.8, ey - rf * 0.2));
                let tb = rf * 0.06;
                shape(ex - ew - tb, ey - rf * 0.2 - tb, ex + ew + tb, ey - rf * 0.12 + tb, col, bg, |x, y| seg_dist(x, y, b0, b1, tb));
            }
        }
        _ => {
            // Where the pupils look (-1..1 each way).
            let (lx, ly) = match det {
                Some(dt) => {
                    // Towards the face, as the person sees it (like a mirror).
                    let (fx, fy) = (dt.x + dt.w / 2.0, dt.y + dt.h / 2.0);
                    if crate::face::match_progress().is_some() {
                        (0.0, 0.0)
                    } else {
                        ((-(fx - 320.0) / 200.0).clamp(-0.9, 0.9), ((fy - 240.0) / 160.0).clamp(-0.8, 0.8))
                    }
                }
                None => {
                    // Looking around: rests at each side, glances up and down.
                    let a = t as f32 / 4000.0 * 2.0 * pi;
                    ((crate::floats::sin(a) * 1.6).clamp(-0.9, 0.9), crate::floats::sin(t as f32 / 2900.0 * 2.0 * pi) * 0.15)
                }
            };
            // A blink every few seconds, quicker once a face is seen.
            let cycle = if det.is_some() { 4200 } else { 3300 };
            let ph = (t % cycle) as f32;
            let open = if ph < 180.0 { (crate::floats::cos(ph / 180.0 * 2.0 * pi) * 0.5 + 0.5).max(0.05) } else { 1.0 };
            for sx in [-1.0f32, 1.0] {
                let (ex, ey) = (cx + sx * gap, cy - rf * 0.04);
                let h = eh * open;
                if open < 0.15 {
                    let th = rf * 0.05;
                    shape(ex - ew - th, ey - th, ex + ew + th, ey + th, EYE_WHITE, bg, |x, y| seg_dist(x, y, (ex - ew, ey), (ex + ew, ey), th));
                    continue;
                }
                // The white: an ellipse.
                shape(ex - ew - 1.0, ey - h - 1.0, ex + ew + 1.0, ey + h + 1.0, EYE_WHITE, bg, |x, y| {
                    let (u, v) = ((x - ex) / ew, (y - ey) / h);
                    (len(u, v) - 1.0) * ew.min(h)
                });
                let pr = (rf * 0.135).min(h * 0.8);
                let (px, py) = (ex + lx * (ew - pr - rf * 0.03), ey + ly * (h - pr - rf * 0.03).max(0.0));
                shape(px - pr - 1.0, py - pr - 1.0, px + pr + 1.0, py + pr + 1.0, EYE_PUPIL, EYE_WHITE, |x, y| len(x - px, y - py) - pr);
                // A small highlight.
                let (hx, hy, hr) = (px + pr * 0.3, py - pr * 0.4, pr * 0.24);
                shape(hx - hr - 1.0, hy - hr - 1.0, hx + hr + 1.0, hy + hr + 1.0, EYE_WHITE, EYE_PUPIL, |x, y| len(x - hx, y - hy) - hr);
            }
        }
    }
}

/// Change the ring's state. Looking starts a thread that animates it until the
/// result has been shown.
pub(super) fn set_ring(state: u8) {
    let was = RING.swap(state, Ordering::SeqCst);
    RING_AT.store(time::uptime_ms(), Ordering::SeqCst);
    EYES_AT.store(0, Ordering::SeqCst);
    if state == RING_LOOK && was != RING_LOOK {
        crate::sched::spawn_named("Lock ring", animate);
    }
}

fn animate() {
    loop {
        crate::sched::sleep_ms(60);
        let st = RING.load(Ordering::SeqCst);
        let age = time::uptime_ms().saturating_sub(RING_AT.load(Ordering::SeqCst));
        let mut g = DESK.lock();
        let Some(d) = g.as_mut() else { return };
        if view() != View::Lock || power::asleep() {
            RING.store(RING_REST, Ordering::SeqCst);
            return;
        }
        // The result stays a moment, then the ring rests.
        // (Not while a UI test holds the picture still.)
        if st != RING_LOOK && age > 1600 && EYES_AT.load(Ordering::SeqCst) == 0 {
            RING.store(RING_REST, Ordering::SeqCst);
            draw_face(d, true);
            return;
        }
        draw_face(d, true);
    }
}

/// The picture, the face marks inside it while Face ID sees a face, and the ring of
/// segments around it. `show`: put it on the screen now.
fn draw_face(d: &mut Desk, show: bool) {
    let g = geo(d);
    let (cx0, cy, r) = g.av;
    let now = time::uptime_ms();
    let st = RING.load(Ordering::SeqCst);
    let age = now.saturating_sub(RING_AT.load(Ordering::SeqCst));
    // "Not you": a short shake.
    let shake = if st == RING_FAIL && age < 500 {
        let t = age as f32 / 500.0;
        (crate::floats::sin(t * 6.0 * core::f32::consts::PI) * (1.0 - t) * (d.bar as f32 / 5.0)) as isize
    } else {
        0
    };
    let cx = (cx0 as isize + shake).max(0) as usize;
    let ro = r + d.bar / 3 + 6;
    // Drawn out of sight, then shown in one go (no half-drawn ring on screen).
    let was = framebuffer::with_console(|c| c.set_hidden(true)).unwrap_or(false);
    let m = d.bar / 8 + 4;
    let (bx, by, bs) = ((cx0 - ro).saturating_sub(m + d.bar / 5), cy - ro - m, 2 * (ro + m) + 1 + 2 * (d.bar / 5));
    let bh = 2 * (ro + m) + 1;
    // Background under the whole block (panel or wallpaper rows).
    match g.panel {
        Some(_) => {
            framebuffer::with_console(|c| {
                for y in by..by + bh {
                    c.fill_rect(bx, y, bs, 1, glass_color(y));
                }
            });
        }
        None => fill(bx, by, bs, bh),
    }
    let people = accounts::list();
    let me = lock_user().min(people.len() - 1);
    let who = &people[me];
    let below = under(&g, cx, cy);
    let det = if st == RING_LOOK || st == RING_OK { crate::face::live() } else { None };
    if st != RING_REST {
        // While Face ID works, a pair of eyes takes the place of the picture.
        aa_round(cx - r, cy - r, 2 * r, 2 * r, r, EYE_DISC, below);
        draw_eyes(cx, cy, r, st, det.as_ref(), now);
    } else {
        avatar_on(cx, cy, r, me, who, false, d.big, below);
    }
    // The ring: SEGMENTS short dashes around the picture.
    let rest = mix_color(below, Color(255, 255, 255), 0.45);
    let (lit, colour, sweep) = match st {
        RING_LOOK => match (crate::face::match_progress(), det.is_some()) {
            (Some(p), _) => (((p * SEGMENTS as f32) as usize).max(3), RING_GREEN, false),
            (None, true) => (SEGMENTS / 6, accent(), false),
            (None, false) => (SEGMENTS / 5, Color(0xF4, 0xF4, 0xFA), true),
        },
        RING_OK => (SEGMENTS, RING_GREEN, false),
        RING_FAIL => (SEGMENTS, RING_RED, false),
        _ => (0, rest, false),
    };
    let head = if sweep { (now / 25) as usize % SEGMENTS } else { 0 };
    let rr = ro as f32;
    let tau = core::f32::consts::TAU;
    for i in 0..SEGMENTS {
        let on = if sweep { (i + SEGMENTS - head) % SEGMENTS < lit } else { i < lit };
        let (c, w) = if on { (colour, (d.bar / 12).max(4)) } else { (rest, (d.bar / 18).max(3)) };
        for t in 0..3 {
            let a = -tau / 4.0 + (i as f32 + t as f32 * 0.2) * tau / SEGMENTS as f32;
            let x = (cx as f32 + rr * crate::floats::cos(a)) as usize;
            let y = (cy as f32 + rr * crate::floats::sin(a)) as usize;
            aa_round(x - w / 2, y - w / 2, w, w, w / 2, c, below);
        }
    }
    framebuffer::with_console(|c| {
        c.set_hidden(was);
        if show {
            c.show_rect(bx, by, bs, bh);
        }
    });
}

/// The clock, date, message and PIN dots (redrawn without the keys).
pub(super) fn draw_lock_text(d: &mut Desk) {
    let g = geo(d);
    let a = g.a;
    let clock = clock_text();
    let redraw_clock = clock != d.clock_shown;
    d.clock_shown = clock.clone();
    let cx = g.tx;
    if redraw_clock {
        let ch = clock_block(a);
        let (x0, w0) = match g.panel {
            Some(p) => (a.x, p.x.saturating_sub(a.x + 4)),
            None => (a.x, a.w),
        };
        if g.panel.is_some() {
            // Wide: the clock above the date, then the status card.
            let bottom = g.info.map_or(g.date_y + d.big.val() + 8, |r| r.y + r.h + 2);
            fill(x0, g.clock_y, w0, bottom - g.clock_y);
            draw_clock(a, cx, g.clock_y, &clock);
            centred_over(g.date_y, cx, &date_text(), Color(0xEE, 0xEE, 0xF4), d.big, true);
            if let Some(r) = g.info {
                status_card(d, r);
            }
        } else {
            fill(x0, g.date_y, w0, g.clock_y + ch - g.date_y);
            centred_over(g.date_y, cx, &date_text(), Color(0xEE, 0xEE, 0xF4), d.big, true);
            draw_clock(a, cx, g.clock_y, &clock);
        }
    }
    // Message.
    let small = d.small;
    let (mx, mw) = match g.panel {
        Some(p) => (p.x + 2, p.w - 4),
        None => (a.x, a.w),
    };
    let msg_bg = |y: usize, h: usize| match g.panel {
        Some(_) => {
            framebuffer::with_console(|c| {
                for row in y..y + h {
                    c.fill_rect(mx, row, mw, 1, glass_color(row));
                }
            });
        }
        None => fill(mx, y, mw, h),
    };
    let who = accounts::get(lock_user());
    let msg = if !d.lock_msg.is_empty() {
        d.lock_msg.clone()
    } else if who.as_ref().is_some_and(|w| w.pin.is_none()) {
        String::from("No PIN: tap Sign In")
    } else if crate::face::enrolled_in(lock_user() as u8).is_some() {
        String::from("Look at the screen, or enter your PIN")
    } else {
        String::from("Enter your PIN")
    };
    // Kept inside the panel: wrapped to two lines (the second cut short if need be),
    // the pair centred on the message line.
    let room = mw.saturating_sub(d.bar);
    let lines = wrap(&msg, room, small);
    let lh = small.val() + 4;
    let top = if lines.len() > 1 { g.msg_y.saturating_sub(lh / 2) } else { g.msg_y };
    // The two-line area is cleared either way (a longer message may have been there).
    msg_bg(g.msg_y.saturating_sub(lh / 2), lh * 2 + 2);
    for (k, l) in lines.iter().enumerate() {
        centred_over(top + k * lh, g.px, l, Color(0xE6, 0xE6, 0xEE), small, false);
    }
    // PIN dots: one per digit typed, at least four.
    let dr = (d.bar / 6).max(6);
    msg_bg(g.dots_y, 2 * dr + 4);
    if who.is_some_and(|w| w.pin.is_some()) {
        let n = d.pin_entry.len().max(4);
        let step = dr * 5;
        let x0 = g.px - (n - 1) * step / 2;
        for i in 0..n {
            let (x, y) = (x0 + i * step, g.dots_y + dr);
            let below = under(&g, x, y);
            aa_round(x - dr, y - dr, 2 * dr, 2 * dr, dr, Color(255, 255, 255), below);
            if i >= d.pin_entry.len() {
                aa_round(x - dr + 2, y - dr + 2, 2 * dr - 4, 2 * dr - 4, dr - 2, below, Color(255, 255, 255));
            }
        }
    }
    framebuffer::with_console(|c| c.show_rect(a.x, a.y, a.w, a.h));
}

/// Battery, Wi-Fi and keyboard on a frosted card under the date.
fn status_card(d: &Desk, r: Rect) {
    glass(r, d.bar / 3, r.y, r.y + r.h);
    let mut top = match crate::battery::state() {
        Some(b) if b.ac => format!("Battery {}%  ·  charging", b.percent),
        Some(b) => format!("Battery {}%", b.percent),
        None => String::from("Battery"),
    };
    if crate::battery::state().is_none() {
        top = String::from("On mains power");
    }
    let wifi = match crate::wifi::link_info() {
        Some(l) => format!("Wi-Fi: {}", l.ssid),
        None => String::from("Wi-Fi: not connected"),
    };
    let kb = if crate::bluetooth::keyboard_connected() { "  ·  Keyboard connected" } else { "" };
    let bottom = format!("{wifi}{kb}");
    let pad = d.bar / 3;
    let fit = |t: &str, size| {
        let mut s = String::from(t);
        while s.len() > 4 && framebuffer::text_width(&s, size, false) > r.w - 2 * pad {
            s.pop();
        }
        s
    };
    let mut y = r.y + d.bar / 3 + 3;
    for (t, shown, fg, bold) in [(&top, &prefs::LOCK_BATTERY, colors::TEXT, true), (&bottom, &prefs::LOCK_WIFI, Color(0xDD, 0xDD, 0xE8), false)] {
        if shown.load(Ordering::Relaxed) != 0 {
            framebuffer::with_console(|c| c.draw_text_over(r.x + pad, y, &fit(t, d.small), fg, d.small, bold));
            y += d.small.val() + 6;
        }
    }
}
