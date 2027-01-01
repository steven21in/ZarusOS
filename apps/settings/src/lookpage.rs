//! Settings > Wallpaper & Themes, in four tabs: ready-made themes; the wallpaper (our
//! pictures, the person's photo, plain colours, and what the screen shows now); accent
//! colours; fonts and icon styles. theme.rs and wallpaper.rs make and keep it all.

use super::*;
use alloc::sync::Arc;
use crate::{theme, wallpaper};
pub(in super::super) use crate::codes::lookpage::{FIRST};
pub(super) use crate::codes::lookpage::{ADD};
use crate::codes::lookpage::{FIT, LOCK, DAILY, TABS, THEME, ACCENT, FONT, ICONS, LOOK};

const T_THEMES: usize = 0;
const T_WALLPAPER: usize = 1;
const T_COLORS: usize = 2;

/// Files, Browser, Draw and Gallery: what shows an icon style.
const SAMPLES: [(usize, Color); 4] = [(10, Color(0x3D, 0x8E, 0xE0)), (13, Color(0x4F, 0xA3, 0x6A)), (2, Color(0xDC, 0x9A, 0x3C)), (GALLERY_TILE, Color(0xE0, 0x60, 0x8C))];

pub(super) fn describe() -> Pg {
    let at = |p: &AtomicU8| p.load(Ordering::Relaxed) as usize;
    let mix = || theme::now().map_or("Your own mix", |k| theme::THEMES[k].name);
    let status = match tab(P_LOOK) {
        T_THEMES => String::from(mix()),
        T_WALLPAPER => format!("{}, on the desktop{}", wallpaper::name(), if at(&wallpaper::LOCK) != 0 { " and the lock screen" } else { "" }),
        T_COLORS => format!("{}, with {} for switches, selections and buttons", theme::LOOKS[at(&theme::LOOK)], theme::ACCENTS[at(&theme::ACCENT)].0.to_lowercase()),
        _ => format!("{}, with {} icons", theme::FONTS[at(&theme::FONT)].0, theme::STYLES[at(&theme::ICONS)]),
    };
    Pg {
        status,
        dot: None,
        buttons: if tab(P_LOOK) == T_WALLPAPER { vec![button("Add a Photo", Look::Blue, ADD)] } else { Vec::new() },
        ..Pg::default()
    }
}

/// 0xRRGGBB pixels as a picture with round corners, on what is drawn there already.
fn picture(px: &[u32], x: usize, y: usize, w: usize, h: usize, r: usize) {
    framebuffer::with_console(|c| {
        let mut out: Vec<u32> = px.iter().map(|&p| c.encode_rgb(p)).collect();
        for (row, col) in (0..r).chain(h - r..h).flat_map(|row| (0..r).chain(w - r..w).map(move |col| (row, col))) {
            let d = crate::icons::rrect_px(col as f32 + 0.5, row as f32 + 0.5, w as f32 / 2.0, h as f32 / 2.0, w as f32 / 2.0, h as f32 / 2.0, r as f32);
            let a = ((0.5 - d).clamp(0.0, 1.0) * 256.0) as u32;
            let p = px[row * w + col];
            let under = c.read_rect(x + col, y + row, 1, 1)[0];
            let m = |v: u32, u: u8| (v & 0xFF) * a + u as u32 * (256 - a) >> 8;
            out[row * w + col] = c.encode_rgb(m(p >> 16, under.0) << 16 | m(p >> 8, under.1) << 8 | m(p, under.2));
        }
        c.put_part(&out, w, x, y, x, y, x + w, y + h);
        c.show_rect(x, y, w, h);
    });
}

/// What the desktop shows now, `w` x `h`.
fn preview(w: usize, h: usize) -> Vec<u32> {
    crate::more::wallpaper_now(w, h).or_else(|| small(0, w, h).map(|p| p.to_vec())).unwrap_or_else(|| vec![0; w * h])
}

/// A small picture of wallpaper `which`: the ready-made ones are asked for once.
fn small(which: u8, w: usize, h: usize) -> Option<Arc<Vec<u32>>> {
    static KNOWN: Mutex<Vec<(u8, usize, usize, Arc<Vec<u32>>)>> = Mutex::new(Vec::new());
    let mut known = KNOWN.lock();
    if let Some(p) = known.iter().find(|p| (p.0, p.1, p.2) == (which, w, h)) {
        return Some(p.3.clone());
    }
    let p = wallpaper::small(which, w, h)?;
    if which != wallpaper::PHOTO {
        // (Two sizes of each: the choices, and the large one beside them.)
        if known.len() >= 2 * wallpaper::NAMES.len() + 2 {
            known.remove(0);
        }
        known.push((which, w, h, p.clone()));
    }
    Some(p)
}

/// `t` in font `k` (Inter while that isn't there): how wide, and how dark each point is.
fn letters(k: usize, t: &str, size: RasterHeight, bold: bool) -> Arc<(usize, Vec<u8>)> {
    type Known = Vec<((usize, String, usize, bool), Arc<(usize, Vec<u8>)>)>;
    static KNOWN: Mutex<Known> = Mutex::new(Vec::new());
    let key = (k, String::from(t), size.val(), bold);
    if let Some(l) = KNOWN.lock().iter().find(|l| l.0 == key) {
        return l.1.clone();
    }
    let l = Arc::new(crate::more::letters(k, t, size.val(), bold));
    if crate::more::fetch_fonts() {
        KNOWN.lock().push((key, l.clone()));
    }
    l
}

/// The page under its header.
pub(super) fn body(d: &mut Desk, u: &mut Ui, x0: usize, x1: usize, y: usize, bottom: usize) {
    let now = tab(P_LOOK).min(3);
    let n = u.hits.len();
    let th = u.segments_in(x0, y, &["Themes", "Wallpaper", "Colours", "Font & Icons"], now, u.bg, 0, x1 - x0);
    let above = u.pad() / 4;
    retarget(u, n, y.saturating_sub(above), th + 2 * above, |k| Target::Set(TABS + k as u16));
    let y = y + th + u.pad() / 2 + 4;
    match now {
        T_THEMES => themes(u, x0, x1, y, bottom),
        T_WALLPAPER => wallpapers(d, u, x0, x1, y, bottom),
        T_COLORS => colours(u, x0, x1, y, bottom),
        _ => fonts(u, x0, x1, y, bottom),
    }
}

/// A ring around the chosen one of some boxes: the accent colour, a little of the card.
fn ring(r: Rect, corner: usize, space: usize) {
    let (a, b) = (space * 2 / 5, space / 5);
    aa_round(r.x - a, r.y - a, r.w + 2 * a, r.h + 2 * a, corner + a, accent(), CELL_BG);
    aa_round(r.x - b, r.y - b, r.w + 2 * b, r.h + 2 * b, corner + b, CELL_BG, accent());
}

/// A picture being put together: 0xRRGGBB pixels, `w` wide.
struct Paint {
    px: Vec<u32>,
    w: usize,
}

impl Paint {
    fn dot(&mut self, x: usize, y: usize, c: Color, a: u8) {
        if x < self.w && y * self.w + x < self.px.len() {
            let p = &mut self.px[y * self.w + x];
            let m = |s: u32, v: u8| ((*p >> s & 0xFF) * (255 - a as u32) + v as u32 * a as u32) / 255 << s;
            *p = m(16, c.0) | m(8, c.1) | m(0, c.2);
        }
    }

    fn round(&mut self, r: Rect, corner: usize, c: Color) {
        for (y, x) in (0..r.h).flat_map(|y| (0..r.w).map(move |x| (y, x))) {
            let d = crate::icons::rrect_px(x as f32 + 0.5, y as f32 + 0.5, r.w as f32 / 2.0, r.h as f32 / 2.0, r.w as f32 / 2.0, r.h as f32 / 2.0, corner as f32);
            self.dot(r.x + x, r.y + y, c, ((0.5 - d).clamp(0.0, 1.0) * 255.0) as u8);
        }
    }

    /// A window with its title bar.
    fn window(&mut self, r: Rect, light: bool, corner: usize) {
        let (title, page) = if light { (Color(0xDF, 0xE2, 0xEA), Color(0xF8, 0xF9, 0xFB)) } else { (Color(0x26, 0x2A, 0x35), Color(0x10, 0x14, 0x1C)) };
        let bar = r.h / 5;
        self.round(r, corner, title);
        self.round(Rect { y: r.y + bar, h: r.h - bar, ..r }, corner, page);
    }

    fn icon(&mut self, style: u8, (i, color): (usize, Color), x: usize, y: usize, size: usize) {
        for (k, (c, a)) in crate::icons::sample(style, i, color, size).into_iter().enumerate() {
            self.dot(x + k % size, y + k / size, c, a);
        }
    }

    /// `t` in font `font`; returns how wide it is.
    fn text(&mut self, font: usize, x: usize, y: usize, t: &str, c: Color, size: RasterHeight, bold: bool) -> usize {
        let l = letters(font, t, size, bold);
        let w = l.0;
        for (k, a) in l.1.iter().copied().enumerate().filter(|m| m.1 > 0) {
            self.dot(x + k % w, y + k / w, c, a);
        }
        w
    }
}

/// The ready-made themes: each a small desktop with a window, in its own font and icons.
fn themes(u: &mut Ui, x0: usize, x1: usize, y: usize, bottom: usize) {
    crate::more::fetch_fonts();
    let p = u.pad() * 2 / 3;
    let head = p + u.small.val() + u.bar / 5;
    let space = u.bar / 3;
    let cols = if x1 - x0 > u.bar * 16 { 4 } else { 2 };
    let rows = theme::THEMES.len() / cols;
    let tw = (x1 - x0 - 2 * p - (cols - 1) * space) / cols;
    let line = u.small.val() + u.bar / 3;
    let room = (bottom - y).saturating_sub(head + p + u.line_h() + u.bar / 4);
    let th = (room / rows).saturating_sub(line + space / 2).min(tw * 2 / 3);
    if th < u.bar {
        return;
    }
    let ch = head + rows * (th + line + space / 2) + p / 2;
    u.card(x0, y, x1 - x0, ch, "READY-MADE THEMES", PURPLE);
    let r = u.bar / 5;
    for (k, t) in theme::THEMES.iter().enumerate() {
        let (x, yy) = (x0 + p + k % cols * (tw + space), y + head + k / cols * (th + line + space / 2));
        if theme::now() == Some(k) {
            ring(Rect { x, y: yy, w: tw, h: th }, r, u.bar / 4);
        }
        let mut pic = Paint { px: wallpaper::small(t.wallpaper, tw, th).map_or_else(|| vec![0; tw * th], |p| p.to_vec()), w: tw };
        let (wx, wy, ww, wh) = (tw * 7 / 100, th * 14 / 100, tw * 52 / 100, th * 72 / 100);
        let bar = wh / 5;
        pic.window(Rect { x: wx, y: wy, w: ww, h: wh }, t.look == 1, r / 2 + 2);
        let ink = if t.look == 1 { Color(0x17, 0x1B, 0x24) } else { colors::TEXT };
        let size = if wh - bar > 64 { RasterHeight::Size32 } else { RasterHeight::Size24 };
        let ty = wy + bar + (wh - bar).saturating_sub(size.val() + u.bar / 4) / 3;
        let tx = wx + ww / 10;
        pic.text(t.font as usize, tx, ty, "Aa", ink, size, true);
        let by = ty + size.val() + u.bar / 8;
        pic.round(Rect { x: tx, y: by, w: ww / 2, h: (u.bar / 8).max(4) }, u.bar / 16, theme::ACCENTS[t.accent as usize].1);
        // Two by two icons beside the window.
        let left = wx + ww;
        let s = ((tw - left) * 36 / 100).min(th * 32 / 100);
        let gap = s / 5;
        let (ix, iy) = (left + (tw - left - 2 * s - gap) / 2, (th - 2 * s - gap) / 2);
        for (n, &icon) in SAMPLES.iter().enumerate() {
            pic.icon(t.icons, icon, ix + n % 2 * (s + gap), iy + n / 2 * (s + gap), s);
        }
        picture(&pic.px, x, yy, tw, th, r);
        u.text(x, yy + th + u.bar / 5, t.name, colors::TEXT, CELL_BG, false, true);
        u.hits.push((Rect { x: x - space / 2, y: yy - space / 4, w: tw + space, h: th + line + space / 2 }, Target::Set(THEME + k as u16)));
    }
    let note = "A theme sets the wallpaper, colours, font and icons. Change any of them after.";
    u.text(x0, y + ch + u.bar / 4, &u.fit(note, x1 - x0, false, false), colors::DIM, u.bg, false, false);
}

/// Dark, light or by the hour, and the accent colour.
fn colours(u: &mut Ui, x0: usize, x1: usize, y: usize, bottom: usize) {
    let p = u.pad() * 2 / 3;
    let head = p + u.small.val() + u.bar / 5;
    let gap = u.pad() / 2 + 4;
    let at = |a: &AtomicU8| a.load(Ordering::Relaxed) as usize;
    let cols = if x1 - x0 > u.bar * 16 { 8 } else { 4 };
    let cw = (x1 - x0 - 2 * p) / cols;
    let s = (cw / 2).min(u.bar);
    let ch = s + u.line_h() + u.bar / 2;
    let accents = head + theme::ACCENTS.len() / cols * ch + p / 2;
    // The three looks: a window on the wallpaper of now.
    let (space, r) = (u.bar / 2, u.bar / 5);
    let tw = (x1 - x0 - 2 * p - 2 * space) / 3;
    let name_h = u.small.val() + u.bar / 2;
    let th = (bottom - y).saturating_sub(accents + gap + head + name_h).min(tw * 45 / 100);
    if th < u.bar {
        return;
    }
    let h = head + th + name_h;
    u.card(x0, y, x1 - x0, h, "LOOK", ORANGE);
    let wall = preview(tw, th);
    for (k, name) in theme::LOOKS.iter().enumerate() {
        let (x, yy) = (x0 + p + k * (tw + space), y + head);
        if at(&theme::LOOK) == k {
            ring(Rect { x, y: yy, w: tw, h: th }, r, u.bar / 4);
        }
        let mut pic = Paint { px: wall.clone(), w: tw };
        let window = |light: bool| {
            let mut pic = Paint { px: wall.clone(), w: tw };
            pic.window(Rect { x: tw / 5, y: th / 5, w: tw * 3 / 5, h: th * 3 / 5 }, light, r / 2 + 2);
            pic.round(Rect { x: tw * 3 / 10, y: th * 11 / 20, w: tw / 4, h: (u.bar / 8).max(4) }, u.bar / 16, accent());
            pic
        };
        match k {
            0 => pic = window(false),
            1 => pic = window(true),
            _ => {
                // Light on one side of a slanting line, dark on the other.
                let (light, dark) = (window(true), window(false));
                for (n, v) in pic.px.iter_mut().enumerate() {
                    let left = n % tw * 4 + n / tw < tw * 2 + th / 2;
                    *v = if left { light.px[n] } else { dark.px[n] };
                }
            }
        }
        picture(&pic.px, x, yy, tw, th, r);
        u.text(x, yy + th + u.bar / 5, name, colors::TEXT, CELL_BG, false, true);
        if k == 2 {
            let w = u.width(name, false, true) + u.bar / 4;
            u.text(x + w, yy + th + u.bar / 5, &u.fit("Light from 7:00 to 19:00", tw.saturating_sub(w), false, false), colors::DIM, CELL_BG, false, false);
        }
        u.hits.push((Rect { x: x - space / 2, y: yy, w: tw + space, h: th + name_h }, Target::Set(LOOK + k as u16)));
    }
    let y = y + h + gap;
    u.card(x0, y, x1 - x0, accents, "ACCENT COLOUR", accent());
    for (k, (name, color)) in theme::ACCENTS.iter().enumerate() {
        let (x, yy) = (x0 + p + k % cols * cw, y + head + k / cols * ch);
        let r = Rect { x: x + (cw - s) / 2, y: yy + u.bar / 6, w: s, h: s };
        if at(&theme::ACCENT) == k {
            ring(r, s / 2, u.bar / 4);
        }
        aa_round_own(r.x, r.y, s, s, s / 2, *color, CELL_BG);
        let w = u.width(name, false, false);
        u.text(x + cw.saturating_sub(w) / 2, r.y + s + u.bar / 5, name, colors::TEXT, CELL_BG, false, false);
        u.hits.push((Rect { x, y: yy, w: cw, h: ch }, Target::Set(ACCENT + k as u16)));
    }
}

fn fonts(u: &mut Ui, x0: usize, x1: usize, y: usize, bottom: usize) {
    crate::more::fetch_fonts();
    let p = u.pad() * 2 / 3;
    let head = p + u.small.val() + u.bar / 5;
    let space = u.bar / 3;
    let cols = if x1 - x0 > u.bar * 16 { 6 } else { 3 };
    let rows = 6 / cols;
    let tw = (x1 - x0 - 2 * p - (cols - 1) * space) / cols;
    let gap = u.pad() / 2 + 4;
    let room = (bottom - y).saturating_sub(2 * (head + p) + gap + 2 * (rows - 1) * space) / rows;
    // The fonts need less than the icons, two over two.
    let name_h = u.small.val() + u.bar / 6;
    let fh = (room * 2 / 5).min(u.big.val() + name_h + u.bar);
    let ih = (room - fh).min(tw + name_h);
    if fh < u.big.val() + name_h {
        return;
    }
    let (bg, r) = (u.bg, u.bar / 5);
    let cell = |y: usize, h: usize, k: usize| Rect { x: x0 + p + k % cols * (tw + space), y: y + head + k / cols * (h + space), w: tw, h };
    let card_h = |h: usize| head + rows * h + (rows - 1) * space + p;
    u.card(x0, y, x1 - x0, card_h(fh), "FONT", IOS_BLUE);
    let ground = crate::lightlook::lit(bg);
    let back = (ground.0 as u32) << 16 | (ground.1 as u32) << 8 | ground.2 as u32;
    let ink = |c| crate::lightlook::ink(c, ground);
    for (k, (name, _)) in theme::FONTS.iter().enumerate() {
        let c = cell(y, fh, k);
        if theme::FONT.load(Ordering::Relaxed) as usize == k {
            ring(c, r, u.bar / 4);
        }
        let mut pic = Paint { px: vec![back; c.w * c.h], w: c.w };
        let top = (c.h - u.big.val() - name_h) / 2;
        let wide = letters(k, "Aa Bb", u.big, false).0;
        pic.text(k, c.w.saturating_sub(wide) / 2, top, "Aa Bb", ink(colors::TEXT), u.big, false);
        let wide = letters(k, name, u.small, false).0;
        pic.text(k, c.w.saturating_sub(wide) / 2, top + u.big.val() + u.bar / 6, name, ink(colors::DIM), u.small, false);
        picture(&pic.px, c.x, c.y, c.w, c.h, r);
        u.hits.push((Rect { x: c.x - space / 2, w: c.w + space, ..c }, Target::Set(FONT + k as u16)));
    }
    let y = y + card_h(fh) + gap;
    u.card(x0, y, x1 - x0, card_h(ih), "ICONS", ORANGE);
    for (k, name) in theme::STYLES.iter().enumerate() {
        let c = cell(y, ih, k);
        if theme::ICONS.load(Ordering::Relaxed) as usize == k {
            ring(c, r, u.bar / 4);
        }
        let mut pic = Paint { px: vec![back; c.w * c.h], w: c.w };
        let s = ((c.h - name_h) * 38 / 100).min(c.w * 38 / 100);
        let g = s / 6;
        let (ix, iy) = ((c.w - 2 * s - g) / 2, (c.h - name_h - 2 * s - g) / 2 + 2);
        for (n, &icon) in SAMPLES.iter().enumerate() {
            pic.icon(k as u8, icon, ix + n % 2 * (s + g), iy + n / 2 * (s + g), s);
        }
        picture(&pic.px, c.x, c.y, c.w, c.h, r);
        let w = u.width(name, false, false);
        u.text(c.x + c.w.saturating_sub(w) / 2, c.y + c.h - name_h, name, colors::DIM, bg, false, false);
        u.hits.push((Rect { x: c.x - space / 2, w: c.w + space, ..c }, Target::Set(ICONS + k as u16)));
    }
}

fn wallpapers(d: &mut Desk, u: &mut Ui, x0: usize, x1: usize, y: usize, bottom: usize) {
    let p = u.pad() * 2 / 3;
    let gap = u.pad() / 2 + 4;
    let cw = x1 - x0;
    // Upright there is no room beside the pictures: the rest goes under them.
    let beside = cw > u.bar * 16;
    let side = card(
        "PHOTOS AND THE LOCK SCREEN",
        ORANGE,
        vec![
            choice("Photo size", &["Fill", "Fit", "Centre"], wallpaper::FIT.load(Ordering::Relaxed) as usize, FIT),
            switch("Lock screen too", wallpaper::LOCK.load(Ordering::Relaxed) != 0, Target::Set(LOCK)),
            switch("New one every day", wallpaper::DAILY.load(Ordering::Relaxed) != 0, Target::Set(DAILY)),
        ],
    );
    let gw = if beside { cw * 2 / 3 - gap } else { cw };
    let rw = if beside { cw - gw - gap } else { cw };
    let sh = card_h(u, &side, rw);
    let room = (bottom - y).saturating_sub(if beside { 0 } else { sh + gap });

    // The pictures, three in a row, and the plain colours under them.
    let head = p + u.small.val() + u.bar / 5;
    let dot = (u.bar * 4 / 5).max(u.small.val());
    let space = u.bar / 4;
    let tw = (gw - 2 * p - 2 * space) / 3;
    let th = (room.saturating_sub(head + dot + p + 3 * space) / 3).min(tw * 3 / 5);
    if th < u.small.val() * 2 {
        return;
    }
    let gh = head + 3 * (th + space) + dot + p;
    u.card(x0, y, gw, gh, "PICTURES", IOS_BLUE);
    let chosen = wallpaper::CHOICE.load(Ordering::Relaxed);
    let r = (u.bar / 5).min(th / 3);
    for k in 0..=wallpaper::NAMES.len() {
        let which = if k < wallpaper::NAMES.len() { k as u8 } else { wallpaper::PHOTO };
        let (x, yy) = (x0 + p + k % 3 * (tw + space), y + head + k / 3 * (th + space));
        if which == chosen {
            ring(Rect { x, y: yy, w: tw, h: th }, r, space);
        }
        let name = wallpaper::NAMES.get(k).copied().unwrap_or("Your photo");
        match small(which, tw, th) {
            Some(px) => {
                picture(&px, x, yy, tw, th, r);
                let (tx, ty) = (x + u.bar / 5, yy + th - u.small.val() - u.bar / 7);
                framebuffer::with_console(|c| {
                    c.draw_text_over(tx + 1, ty + 1, name, Color(0, 0, 0), u.small, true);
                    c.draw_text_over(tx + 1, ty + 2, name, Color(0, 0, 0), u.small, true);
                    c.draw_text_over(tx, ty, name, Color(0xFF, 0xFF, 0xFF), u.small, true);
                    c.show_rect(x, yy, tw, th);
                });
            }
            None => {
                aa_round(x, yy, tw, th, r, IOS_FILL, CELL_BG);
                aa_round(x + 2, yy + 2, tw - 4, th - 4, r, CELL_BG, IOS_FILL);
                let w = u.width(name, false, false);
                u.text(x + tw.saturating_sub(w) / 2, yy + (th - u.small.val()) / 2, name, colors::DIM, CELL_BG, false, false);
            }
        }
        let half = space / 2;
        u.hits.push((Rect { x: x - half, y: yy - half, w: tw + 2 * half, h: th + 2 * half }, Target::Set(FIRST + which as u16)));
    }
    let py = y + head + 3 * (th + space);
    u.text(x0 + p, py + (dot - u.small.val()) / 2, "Plain", colors::DIM, CELL_BG, false, false);
    let from = x0 + p + u.width("Plain", false, false) + u.pad();
    let step = ((x0 + gw - p - from) / wallpaper::COLORS.len()).min(dot * 3 / 2);
    let s = dot.min(step - 4);
    for (k, (_, color)) in wallpaper::COLORS.iter().enumerate() {
        let which = wallpaper::PLAIN + k as u8;
        let (x, yy) = (from + k * step, py + (dot - s) / 2);
        let edge = if which == chosen { accent() } else { Color(0x50, 0x54, 0x60) };
        let line = if which == chosen { 4 } else { 1 };
        aa_round(x, yy, s, s, s / 2, edge, CELL_BG);
        aa_round(x + line, yy + line, s - 2 * line, s - 2 * line, s / 2 - line, *color, edge);
        u.hits.push((Rect { x: x - (step - s) / 2, y: py - space / 2, w: step, h: dot + space }, Target::Set(FIRST + which as u16)));
    }

    // Beside them: the screen as it is now, and how it is done.
    let (rx, mut ry) = if beside { (x0 + gw + gap, y) } else { (x0, y + gh + gap) };
    if beside {
        let (sw, shh) = framebuffer::with_console(|c| (c.width(), c.height())).unwrap_or((3, 2));
        let most = (bottom - y).saturating_sub(sh + gap + head + p);
        let mut pw = rw - 2 * p;
        let mut ph = pw * shh / sw;
        if ph > most {
            (pw, ph) = (most * sw / shh, most);
        }
        if ph > u.bar * 2 {
            u.card(rx, ry, rw, head + ph + p, "ON THE SCREEN", GREEN);
            picture(&preview(pw, ph), rx + (rw - pw) / 2, ry + head, pw, ph, r);
            ry += head + ph + p + gap;
        }
    }
    draw_card(d, u, &side, rx, ry as i32, rw, sh);
}

/// The plain colours have no names beside them.
pub(super) fn tip(code: u16) -> Option<&'static str> {
    wallpaper::COLORS.get(code.checked_sub(FIRST + wallpaper::PLAIN as u16)? as usize).map(|c| c.0)
}
