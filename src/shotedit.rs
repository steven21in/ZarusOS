//! Screenshot tools: the small picture that shows bottom left after a screenshot,
//! the editor it opens (pen, marker, eraser, crop; Copy, Save, Delete) and
//! Win+Shift+S snipping (drag a box, or Full Screen, or the window in front).
//!
//! The editor and the snip own the whole screen while they are open: the screen is
//! frozen, so nothing else shows through, and what was there comes back on close.

use super::*;
use crate::clipboard::{self, Picture};
use core::sync::atomic::AtomicU32;

// ---- saving ----

/// How far a screenshot's file is.
#[derive(Clone)]
enum Saved {
    /// Still being written.
    Writing,
    /// Deleted in the editor while still being written: it goes once it is there.
    Unwanted,
    /// Saved under this name.
    As(String),
    Failed,
}

/// The last screenshots' files, by shot number (for Delete).
static SAVED: Mutex<Vec<(u32, Saved)>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicU32 = AtomicU32::new(1);

/// Encode `pic` as PNG and save it as the next SHOTnnnn.PNG.
fn save_png(pic: &Picture) -> Result<(String, usize, u64), String> {
    let low_red = framebuffer::with_console(|c| c.decode(0xFF).0 == 0xFF).unwrap_or(false);
    let t = crate::time::uptime_ms();
    let png = clipboard::png(pic, |v| if low_red { (v as u8, (v >> 8) as u8, (v >> 16) as u8) } else { ((v >> 16) as u8, (v >> 8) as u8, v as u8) });
    let enc = crate::time::uptime_ms() - t;
    clipboard::save_shot(&png).map(|n| (n, png.len(), enc))
}

/// A screenshot was taken (whole screen, an area or a snip): copy it, save it in the
/// background and show it small in the corner.
pub(super) fn finish(pic: Picture) {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    clipboard::set_picture(pic.clone());
    let save = pic.clone();
    {
        let mut s = SAVED.lock();
        if s.len() > 16 {
            s.remove(0);
        }
        s.push((id, Saved::Writing));
    }
    // Encoding and writing take a while: in the background (zlib needs a big stack).
    let _ = crate::sched::spawn_sized(512 * 1024, move || {
        while HOLD_SAVING.load(Ordering::SeqCst) {
            crate::sched::sleep_ms(10);
        }
        match save_png(&save) {
            Ok((name, size, enc)) => {
                crate::println!("screenshot: {name}, {}x{}, {size} bytes, encoded in {enc} ms", save.w, save.h);
                if let Saved::Unwanted = set_saved(id, Saved::As(name.clone())) {
                    delete_file(&name);
                }
            }
            Err(e) => {
                set_saved(id, Saved::Failed);
                crate::println!("screenshot: not saved: {e}");
                notify(Some(2), "Screenshot", &format!("Copied, but not saved: {e}."));
            }
        }
    });
    show_thumb(pic, id);
}

/// Note how shot `id`'s file is doing; returns what was noted before.
fn set_saved(id: u32, now: Saved) -> Saved {
    match SAVED.lock().iter_mut().find(|s| s.0 == id) {
        Some(s) => core::mem::replace(&mut s.1, now),
        None => Saved::Failed,
    }
}

fn name_of(id: u32) -> Option<String> {
    SAVED.lock().iter().find_map(|s| match &s.1 {
        Saved::As(n) if s.0 == id => Some(n.clone()),
        _ => None,
    })
}

fn delete_file(name: &str) {
    match clipboard::delete_shot(name) {
        Ok(()) => {
            notify(Some(2), "Screenshot", &format!("{name} deleted."));
            // Files may be showing its folder (not drawn under an open editor).
            if view() == View::Files && !open() {
                crate::files::refresh_here();
                files_changed();
            }
        }
        Err(e) => notify(Some(2), "Screenshot", &format!("Not deleted: {e}")),
    }
}

/// Delete in the editor: the file goes now, or as soon as it has been written.
fn delete(id: u32) {
    let was = {
        let mut all = SAVED.lock();
        let Some(s) = all.iter_mut().find(|s| s.0 == id) else {
            drop(all);
            notify(Some(2), "Screenshot", "This picture has no file to delete.");
            return;
        };
        let was = s.1.clone();
        if let Saved::Writing = was {
            s.1 = Saved::Unwanted;
        }
        was
    };
    match was {
        Saved::As(name) => delete_file(&name),
        Saved::Failed => notify(Some(2), "Screenshot", "It wasn't saved: nothing to delete."),
        Saved::Writing | Saved::Unwanted => crate::println!("screenshot: still being saved, deleted after that"),
    }
}

// ---- the thumbnail ----

struct Thumb {
    r: Rect,
    under: Vec<u32>,
    drawn: Vec<u32>,
    pic: Picture,
    id: u32,
}
static THUMB: Mutex<Option<Thumb>> = Mutex::new(None);
/// How long the thumbnail stays (ms).
const THUMB_MS: u64 = 5000;

fn show_thumb(pic: Picture, id: u32) {
    hide_thumb();
    let Some((bar, dock_top)) = DESK.lock().as_ref().map(|d| (d.bar, d.h)) else { return };
    let (sw, _) = framebuffer::with_console(|c| (c.width(), c.height())).unwrap_or((0, 0));
    if pic.w == 0 || pic.h == 0 || sw == 0 {
        return;
    }
    let w = (sw / 6).max(120);
    let h = (w * pic.h / pic.w).clamp(40, w * 2);
    let b = (bar / 10).max(3);
    let r = Rect { x: bar / 2, y: dock_top.saturating_sub(h + 2 * b + bar / 2), w: w + 2 * b, h: h + 2 * b };
    let under = framebuffer::with_console(|c| c.grab(r.x, r.y, r.w, r.h)).unwrap_or_default();
    let bg = framebuffer::with_console(|c| c.decode(under.first().copied().unwrap_or(0))).unwrap_or(Color(0, 0, 0));
    aa_round(r.x, r.y, r.w, r.h, b * 3, Color(0xFF, 0xFF, 0xFF), bg);
    let drawn = framebuffer::with_console(|c| {
        c.put_scaled(&pic.px, pic.w, pic.h, (r.x + b) as i32, (r.y + b) as i32, w, h, (r.x + b, r.y + b, r.x + b + w, r.y + b + h));
        c.show_rect(r.x, r.y, r.w, r.h);
        c.grab(r.x, r.y, r.w, r.h)
    })
    .unwrap_or_default();
    *THUMB.lock() = Some(Thumb { r, under, drawn, pic, id });
    crate::sched::spawn(move || {
        crate::sched::sleep_ms(THUMB_MS);
        if THUMB.lock().as_ref().is_some_and(|t| t.id == id) {
            hide_thumb();
        }
    });
}

/// Take the thumbnail away: put back what was under it, unless something has
/// already drawn over it.
fn hide_thumb() {
    let Some(t) = THUMB.lock().take() else { return };
    framebuffer::with_console(|c| {
        // Pixels drawn over since (a window, a menu) stay; the rest of the thumbnail
        // goes, so no strip of it is left where nothing redrew.
        let now = c.grab(t.r.x, t.r.y, t.r.w, t.r.h);
        if now.len() != t.drawn.len() || t.under.len() != t.drawn.len() {
            return;
        }
        let out: Vec<u32> = now.iter().zip(&t.drawn).zip(&t.under).map(|((&n, &d), &u)| if n == d { u } else { n }).collect();
        c.put_part(&out, t.r.w, t.r.x, t.r.y, t.r.x, t.r.y, t.r.x + t.r.w, t.r.y + t.r.h);
        c.show_rect(t.r.x, t.r.y, t.r.w, t.r.h);
    });
}

// ---- shared by the editor and the snip ----

/// What the screen held when an overlay opened, and that picture darkened.
struct Backdrop {
    back: Vec<u32>,
    dim: Vec<u32>,
    sw: usize,
    sh: usize,
}

fn darken(v: u32, keep: u32) -> u32 {
    let ch = |s: u32| (((v >> s) & 0xFF) * keep / 256) << s;
    ch(16) | ch(8) | ch(0)
}

fn take_backdrop(keep: u32) -> Option<Backdrop> {
    let (sw, sh) = framebuffer::with_console(|c| (c.width(), c.height()))?;
    let back = framebuffer::with_console(|c| c.grab_all(0, 0, sw, sh))?;
    let dim = back.iter().map(|&v| darken(v, keep)).collect();
    framebuffer::with_console(|c| {
        c.freeze();
        // The editor covers the dock's island too.
        c.set_over(true);
    });
    Some(Backdrop { back, dim, sw, sh })
}

fn give_back(b: &Backdrop) {
    framebuffer::with_console(|c| {
        c.put_part(&b.back, b.sw, 0, 0, 0, 0, b.sw, b.sh);
        c.set_over(false);
        c.thaw();
        c.show_rect(0, 0, b.sw, b.sh);
    });
}

fn show(r: Rect) {
    framebuffer::with_console(|c| c.show_rect_always(r.x, r.y, r.w, r.h));
}

/// The colour already on screen at (x, y) (to round corners against).
fn under_at(x: usize, y: usize) -> Color {
    framebuffer::with_console(|c| c.read_rect(x, y, 1, 1).first().copied()).flatten().unwrap_or(Color(0, 0, 0))
}

/// A pill button with centred text.
fn button(r: Rect, text: &str, fill: Color, fg: Color, size: RasterHeight) {
    aa_round(r.x, r.y, r.w, r.h, r.h / 2, fill, under_at(r.x + r.w / 2, r.y.saturating_sub(1)));
    let tw = framebuffer::text_width(text, size, true);
    framebuffer::with_console(|c| c.draw_text_over(r.x + r.w.saturating_sub(tw) / 2, r.y + r.h.saturating_sub(size.val()) / 2, text, fg, size, true));
}

fn text_at(x: usize, y: usize, text: &str, fg: Color, size: RasterHeight, bold: bool) {
    framebuffer::with_console(|c| c.draw_text_over(x, y, text, fg, size, bold));
}

const RED: Color = Color(0xFF, 0x45, 0x3A);
const PILL: Color = Color(0x2C, 0x2E, 0x38);

// ---- the editor ----

const TOOL_PEN: u8 = 0;
const TOOL_MARKER: u8 = 1;
const TOOL_ERASER: u8 = 2;
const TOOL_CROP: u8 = 3;
const B_COPY: u8 = 10;
const B_SAVE: u8 = 11;
const B_DONE: u8 = 12;
const B_DELETE: u8 = 13;

struct Editor {
    bd: Backdrop,
    orig: Picture,
    pic: Picture,
    id: u32,
    tool: u8,
    /// Where the picture is on screen.
    r: Rect,
    buttons: Vec<(Rect, u8)>,
    /// Per finger: last point in picture pixels (drawing), or where a crop began
    /// (screen pixels).
    last: [Option<(i32, i32)>; 16],
    crop: Option<(i32, i32, i32, i32)>,
    pressed: [Option<u8>; 16],
    status: String,
    bar: usize,
    small: RasterHeight,
    big: RasterHeight,
}

static EDITOR: Mutex<Option<Editor>> = Mutex::new(None);

pub(super) fn editor_open() -> bool {
    EDITOR.lock().is_some()
}

fn open_editor(pic: Picture, id: u32) {
    let Some((bar, small, big)) = DESK.lock().as_ref().map(|d| (d.bar, d.small, d.big)) else { return };
    let Some(bd) = take_backdrop(56) else { return };
    let mut e = Editor { bd, orig: pic.clone(), pic, id, tool: TOOL_PEN, r: Rect { x: 0, y: 0, w: 0, h: 0 }, buttons: Vec::new(), last: [None; 16], crop: None, pressed: [None; 16], status: String::new(), bar, small, big };
    if name_of(id).is_some() {
        e.status = format!("Saved to the stick as {}", name_of(id).unwrap_or_default());
    }
    layout(&mut e);
    draw_editor(&mut e);
    *EDITOR.lock() = Some(e);
}

/// Where the picture goes: as big as fits between the title and the tools.
fn layout(e: &mut Editor) {
    let (sw, sh, bar) = (e.bd.sw, e.bd.sh, e.bar);
    let top = bar * 3 / 2;
    let maxw = sw * 4 / 5;
    let maxh = sh.saturating_sub(top + bar * 4);
    let (pw, ph) = (e.pic.w.max(1), e.pic.h.max(1));
    let s = (maxw as f32 / pw as f32).min(maxh as f32 / ph as f32);
    let (w, h) = (((pw as f32 * s) as usize).max(1), ((ph as f32 * s) as usize).max(1));
    e.r = Rect { x: (sw - w) / 2, y: top + (maxh - h) / 2, w, h };
}

fn draw_editor(e: &mut Editor) {
    let (sw, sh, bar) = (e.bd.sw, e.bd.sh, e.bar);
    framebuffer::with_console(|c| c.put_part(&e.bd.dim, sw, 0, 0, 0, 0, sw, sh));
    e.buttons.clear();
    // Title row on its own dark band (the dimmed menu bar would show through).
    framebuffer::with_console(|c| c.fill_rect(0, 0, sw, bar * 3 / 2, Color(0x14, 0x15, 0x1C)));
    let (small, big) = (e.small, e.big);
    let ty = (bar * 3 / 2).saturating_sub(big.val()) / 2;
    text_at(bar / 2, ty, "Done", accent(), big, true);
    let dw = framebuffer::text_width("Done", big, true);
    e.buttons.push((Rect { x: 0, y: 0, w: dw + bar, h: bar * 3 / 2 }, B_DONE));
    let tw = framebuffer::text_width("Screenshot", big, true);
    text_at((sw - tw) / 2, ty, "Screenshot", colors::TEXT, big, true);
    let xw = framebuffer::text_width("Delete", big, true);
    text_at(sw - bar / 2 - xw, ty, "Delete", RED, big, true);
    e.buttons.push((Rect { x: sw - xw - bar, y: 0, w: xw + bar, h: bar * 3 / 2 }, B_DELETE));
    // The picture with a thin light edge.
    let r = e.r;
    framebuffer::with_console(|c| {
        c.fill_rect(r.x.saturating_sub(2), r.y.saturating_sub(2), r.w + 4, r.h + 4, Color(0x8E, 0x8E, 0x93));
        c.put_scaled(&e.pic.px, e.pic.w, e.pic.h, r.x as i32, r.y as i32, r.w, r.h, (r.x, r.y, r.x + r.w, r.y + r.h));
    });
    // The tools.
    let names = ["Pen", "Marker", "Eraser", "Crop"];
    let dots = [Color(0xFF, 0x45, 0x3A), Color(0xFF, 0xD6, 0x0A), Color(0xD1, 0xD1, 0xD6), Color(0xFF, 0xFF, 0xFF)];
    let slot = bar * 2;
    let bw = framebuffer::text_width("Save", small, true) + bar;
    let pw = slot * 4 + bw * 2 + bar * 2;
    let ph = bar * 3 / 2;
    let px = (sw - pw) / 2;
    let py = (r.y + r.h + bar / 2).min(sh.saturating_sub(ph + bar * 2));
    aa_round(px, py, pw, ph, ph / 2, PILL, under_at(px + pw / 2, py.saturating_sub(1)));
    for k in 0..4 {
        let cx = px + bar / 2 + k * slot + slot / 2;
        let dd = bar / 2;
        let dy = py + ph / 2 - dd + 2;
        if e.tool == k as u8 {
            aa_round(cx - dd / 2 - 4, dy - 4, dd + 8, dd + 8, (dd + 8) / 2, accent(), PILL);
        }
        aa_round(cx - dd / 2, dy, dd, dd, dd / 2, dots[k], if e.tool == k as u8 { accent() } else { PILL });
        let lw = framebuffer::text_width(names[k], small, false);
        text_at(cx - lw / 2, dy + dd + 4, names[k], colors::TEXT, small, false);
        e.buttons.push((Rect { x: cx - slot / 2, y: py, w: slot, h: ph }, k as u8));
    }
    let by = py + (ph - bar) / 2;
    let copy = Rect { x: px + bar / 2 + 4 * slot + bar / 2, y: by, w: bw, h: bar };
    let save = Rect { x: copy.x + bw + bar / 3, y: by, w: bw, h: bar };
    button(copy, "Copy", accent(), colors::TEXT, small);
    button(save, "Save", accent(), colors::TEXT, small);
    e.buttons.push((copy, B_COPY));
    e.buttons.push((save, B_SAVE));
    draw_status(e, py + ph + bar / 3);
    show(Rect { x: 0, y: 0, w: sw, h: sh });
}

fn draw_status(e: &Editor, y: usize) {
    if e.status.is_empty() {
        return;
    }
    let tw = framebuffer::text_width(&e.status, e.small, false);
    text_at((e.bd.sw - tw) / 2, y, &e.status, colors::DIM, e.small, false);
}

/// Screen point to picture pixel.
fn to_pic(e: &Editor, x: i32, y: i32) -> (i32, i32) {
    let px = (x - e.r.x as i32) * e.pic.w as i32 / e.r.w.max(1) as i32;
    let py = (y - e.r.y as i32) * e.pic.h as i32 / e.r.h.max(1) as i32;
    (px, py)
}

fn brush(e: &Editor) -> i32 {
    let w = e.pic.w as i32;
    match e.tool {
        TOOL_PEN => (w / 400).max(2),
        TOOL_MARKER => (w / 70).max(6),
        _ => (w / 50).max(8),
    }
}

/// Paint a round dab at (x, y) in picture pixels.
fn dab(e: &mut Editor, x: i32, y: i32, enc: &dyn Fn(Color) -> u32, dec: &dyn Fn(u32) -> Color) {
    let r = brush(e);
    let (w, h) = (e.pic.w as i32, e.pic.h as i32);
    for dy in -r..=r {
        for dx in -r..=r {
            if dx * dx + dy * dy > r * r {
                continue;
            }
            let (px, py) = (x + dx, y + dy);
            if px < 0 || py < 0 || px >= w || py >= h {
                continue;
            }
            let i = (py * w + px) as usize;
            e.pic.px[i] = match e.tool {
                TOOL_PEN => enc(Color(0xFF, 0x3B, 0x30)),
                TOOL_MARKER => {
                    // Half yellow over what is there, never darker than the original.
                    let o = dec(e.orig.px[i]);
                    let m = |a: u8, b: u8| ((a as u16 + b as u16) / 2) as u8;
                    enc(Color(m(o.0, 0xFF), m(o.1, 0xE0), m(o.2, 0x20)))
                }
                _ => e.orig.px[i],
            };
        }
    }
}

/// Draw from picture point a to b, and show that part of the screen again.
fn stroke(e: &mut Editor, a: (i32, i32), b: (i32, i32)) {
    let (enc, dec): (alloc::boxed::Box<dyn Fn(Color) -> u32>, alloc::boxed::Box<dyn Fn(u32) -> Color>) = {
        let order_rgb = framebuffer::with_console(|c| c.decode(0xFF).0 == 0xFF).unwrap_or(false);
        if order_rgb {
            (alloc::boxed::Box::new(|c: Color| (c.2 as u32) << 16 | (c.1 as u32) << 8 | c.0 as u32), alloc::boxed::Box::new(|v: u32| Color(v as u8, (v >> 8) as u8, (v >> 16) as u8)))
        } else {
            (alloc::boxed::Box::new(|c: Color| (c.0 as u32) << 16 | (c.1 as u32) << 8 | c.2 as u32), alloc::boxed::Box::new(|v: u32| Color((v >> 16) as u8, (v >> 8) as u8, v as u8)))
        }
    };
    let n = (b.0 - a.0).abs().max((b.1 - a.1).abs()).max(1);
    let step = (brush(e) / 2).max(1);
    let mut k = 0;
    while k <= n {
        dab(e, a.0 + (b.0 - a.0) * k / n, a.1 + (b.1 - a.1) * k / n, &*enc, &*dec);
        k += step;
    }
    dab(e, b.0, b.1, &*enc, &*dec);
    // The screen area of the stroke.
    let r = brush(e) + 2;
    let sx = |p: i32| e.r.x as i32 + p * e.r.w as i32 / e.pic.w.max(1) as i32;
    let sy = |p: i32| e.r.y as i32 + p * e.r.h as i32 / e.pic.h.max(1) as i32;
    let x0 = sx(a.0.min(b.0) - r).max(e.r.x as i32) as usize;
    let x1 = (sx(a.0.max(b.0) + r) + 2).min((e.r.x + e.r.w) as i32).max(0) as usize;
    let y0 = sy(a.1.min(b.1) - r).max(e.r.y as i32) as usize;
    let y1 = (sy(a.1.max(b.1) + r) + 2).min((e.r.y + e.r.h) as i32).max(0) as usize;
    if x0 < x1 && y0 < y1 {
        let er = e.r;
        framebuffer::with_console(|c| c.put_scaled(&e.pic.px, e.pic.w, e.pic.h, er.x as i32, er.y as i32, er.w, er.h, (x0, y0, x1, y1)));
        show(Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 });
    }
}

/// The crop box while a finger drags it (screen pixels), drawn over the picture.
fn draw_crop(e: &Editor, old: Option<(i32, i32, i32, i32)>) {
    let er = e.r;
    let norm = |b: (i32, i32, i32, i32)| {
        let (x0, x1) = (b.0.min(b.2).max(er.x as i32), b.0.max(b.2).min((er.x + er.w) as i32 - 1));
        let (y0, y1) = (b.1.min(b.3).max(er.y as i32), b.1.max(b.3).min((er.y + er.h) as i32 - 1));
        (x0.max(0) as usize, y0.max(0) as usize, x1.max(x0).max(0) as usize, y1.max(y0).max(0) as usize)
    };
    framebuffer::with_console(|c| {
        if let Some(o) = old {
            let (x0, y0, x1, y1) = norm(o);
            c.put_scaled(&e.pic.px, e.pic.w, e.pic.h, er.x as i32, er.y as i32, er.w, er.h, (x0, y0, x1 + 4, y1 + 4));
        }
        if let Some(b) = e.crop {
            let (x0, y0, x1, y1) = norm(b);
            let t = 3;
            let white = Color(0xFF, 0xFF, 0xFF);
            c.fill_rect(x0, y0, x1 - x0 + t, t, white);
            c.fill_rect(x0, y1, x1 - x0 + t, t, white);
            c.fill_rect(x0, y0, t, y1 - y0 + t, white);
            c.fill_rect(x1, y0, t, y1 - y0 + t, white);
        }
    });
    show(er);
}

fn apply_crop(e: &mut Editor) {
    let Some(b) = e.crop.take() else { return };
    let (a0, a1) = (to_pic(e, b.0.min(b.2), b.1.min(b.3)), to_pic(e, b.0.max(b.2), b.1.max(b.3)));
    let (x0, y0) = (a0.0.clamp(0, e.pic.w as i32) as usize, a0.1.clamp(0, e.pic.h as i32) as usize);
    let (x1, y1) = (a1.0.clamp(0, e.pic.w as i32) as usize, a1.1.clamp(0, e.pic.h as i32) as usize);
    if x1 < x0 + 8 || y1 < y0 + 8 {
        draw_editor(e);
        return;
    }
    let cut = |p: &Picture| {
        let mut px = Vec::with_capacity((x1 - x0) * (y1 - y0));
        for y in y0..y1 {
            px.extend_from_slice(&p.px[y * p.w + x0..y * p.w + x1]);
        }
        Picture { w: x1 - x0, h: y1 - y0, px }
    };
    e.pic = cut(&e.pic);
    e.orig = cut(&e.orig);
    e.tool = TOOL_PEN;
    layout(e);
    draw_editor(e);
}

fn close_editor() {
    if let Some(e) = EDITOR.lock().take() {
        give_back(&e.bd);
    }
}

fn editor_button(e: &mut Editor, b: u8) {
    match b {
        TOOL_PEN | TOOL_MARKER | TOOL_ERASER | TOOL_CROP => {
            e.tool = b;
            draw_editor(e);
        }
        B_COPY => {
            clipboard::set_picture(e.pic.clone());
            e.status = String::from("Copied. Paste it into Draw.");
            draw_editor(e);
        }
        B_SAVE => {
            e.status = String::from("Saving...");
            draw_editor(e);
            let pic = e.pic.clone();
            let _ = crate::sched::spawn_sized(512 * 1024, move || {
                let msg = match save_png(&pic) {
                    Ok((name, ..)) => format!("Saved to the stick as {name}"),
                    Err(e) => format!("Not saved: {e}"),
                };
                if let Some(e) = EDITOR.lock().as_mut() {
                    e.status = msg;
                    draw_editor(e);
                }
            });
        }
        _ => {}
    }
}

/// The editor's button at (x, y). Near the top edge the touch panel reports a finger's
/// height only in coarse steps, so one on Done or Delete can read below the title row:
/// a finger there that is on nothing else gets the button above it.
fn button_at(e: &Editor, slot: usize, x: i32, y: i32) -> Option<u8> {
    if let Some(&(_, b)) = e.buttons.iter().find(|(r, _)| r.contains(x, y)) {
        return Some(b);
    }
    if slot == ui::POINTER_SLOT || e.r.contains(x, y) {
        return None;
    }
    e.buttons
        .iter()
        .find(|(r, b)| matches!(*b, B_DONE | B_DELETE) && r.contains(x, r.y as i32) && y >= r.y as i32 && y < (r.y + r.h) as i32 + TOUCH_COARSE_REACH)
        .map(|&(_, b)| b)
}

fn editor_touch(event: TouchEvent) {
    let mut g = EDITOR.lock();
    let Some(e) = g.as_mut() else { return };
    match event {
        TouchEvent::Down { slot, x, y } => {
            let s = slot.min(15);
            if let Some(b) = button_at(e, slot, x, y) {
                e.pressed[s] = Some(b);
                return;
            }
            if !e.r.contains(x, y) {
                return;
            }
            if e.tool == TOOL_CROP {
                e.last[s] = Some((x, y));
                e.crop = Some((x, y, x, y));
            } else {
                let p = to_pic(e, x, y);
                e.last[s] = Some(p);
                stroke(e, p, p);
            }
        }
        TouchEvent::Move { slot, x, y } => {
            let s = slot.min(15);
            let Some(a) = e.last[s] else { return };
            if e.tool == TOOL_CROP {
                let old = e.crop;
                e.crop = Some((a.0, a.1, x, y));
                draw_crop(e, old);
            } else {
                let p = to_pic(e, x, y);
                stroke(e, a, p);
                e.last[s] = Some(p);
            }
        }
        TouchEvent::Up { slot } => {
            let s = slot.min(15);
            let had = e.last[s].take();
            if had.is_some() && e.tool == TOOL_CROP {
                apply_crop(e);
                return;
            }
            let Some(b) = e.pressed[s].take() else { return };
            match b {
                B_DONE => {
                    drop(g);
                    close_editor();
                }
                B_DELETE => {
                    let id = e.id;
                    drop(g);
                    close_editor();
                    // The drive can be slow: not on the touch reader's time.
                    crate::sched::spawn(move || delete(id));
                }
                b => editor_button(e, b),
            }
        }
    }
}

// ---- Win+Shift+S: snip ----

const S_FULL: u8 = 1;
const S_WINDOW: u8 = 2;
const S_CANCEL: u8 = 3;

struct Snip {
    bd: Backdrop,
    buttons: Vec<(Rect, u8)>,
    bar_r: Rect,
    start: Option<(i32, i32)>,
    cur: (i32, i32),
    pressed: [Option<u8>; 16],
    window: Option<Rect>,
    bar: usize,
    small: RasterHeight,
}
static SNIP: Mutex<Option<Snip>> = Mutex::new(None);

pub(super) fn snip() {
    if SNIP.lock().is_some() || editor_open() {
        return;
    }
    hide_thumb();
    let Some((bar, small, window)) = DESK.lock().as_ref().map(|d| (d.bar, d.small, (view() != View::Home && d.frame.w > 0).then_some(d.frame))) else { return };
    let Some(bd) = take_backdrop(150) else { return };
    let mut s = Snip { bd, buttons: Vec::new(), bar_r: Rect { x: 0, y: 0, w: 0, h: 0 }, start: None, cur: (0, 0), pressed: [None; 16], window, bar, small };
    draw_snip(&mut s, None);
    *SNIP.lock() = Some(s);
}

/// The box between two corners, inside the screen.
fn snip_box(s: &Snip) -> Option<Rect> {
    let (a, b) = (s.start?, s.cur);
    let (x0, x1) = (a.0.min(b.0).max(0) as usize, (a.0.max(b.0).max(0) as usize).min(s.bd.sw));
    let (y0, y1) = (a.1.min(b.1).max(0) as usize, (a.1.max(b.1).max(0) as usize).min(s.bd.sh));
    Some(Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 })
}

/// Draw the snip screen; `area` None: all of it, else only that part.
fn draw_snip(s: &mut Snip, area: Option<Rect>) {
    let (sw, sh, bar, small) = (s.bd.sw, s.bd.sh, s.bar, s.small);
    let a = area.unwrap_or(Rect { x: 0, y: 0, w: sw, h: sh });
    let (ax1, ay1) = ((a.x + a.w).min(sw), (a.y + a.h).min(sh));
    let bx = snip_box(s);
    framebuffer::with_console(|c| {
        c.put_part(&s.bd.dim, sw, 0, 0, a.x, a.y, ax1, ay1);
        if let Some(b) = bx {
            // Inside the box: the screen as it was.
            let (x0, y0) = (b.x.max(a.x), b.y.max(a.y));
            let (x1, y1) = ((b.x + b.w).min(ax1), (b.y + b.h).min(ay1));
            if x0 < x1 && y0 < y1 {
                c.put_part(&s.bd.back, sw, 0, 0, x0, y0, x1, y1);
            }
            let white = Color(0xFF, 0xFF, 0xFF);
            let t = 2;
            c.fill_rect(b.x, b.y, b.w, t, white);
            c.fill_rect(b.x, b.y + b.h, b.w + t, t, white);
            c.fill_rect(b.x, b.y, t, b.h, white);
            c.fill_rect(b.x + b.w, b.y, t, b.h + t, white);
        }
    });
    if let Some(b) = bx {
        let label = format!("{} x {}", b.w, b.h);
        let lw = framebuffer::text_width(&label, small, false);
        let lx = (b.x + b.w).saturating_sub(lw).min(sw.saturating_sub(lw + 4));
        let ly = (b.y + b.h + 8).min(sh.saturating_sub(small.val() + 4));
        text_at(lx, ly, &label, colors::TEXT, small, false);
    }
    // The bar at the top: what to do.
    let items: [(&str, u8); 4] = [("Drag to snip", 0), ("Full Screen", S_FULL), ("Window", S_WINDOW), ("Cancel", S_CANCEL)];
    let gap = bar;
    let tws: Vec<usize> = items.iter().map(|(t, _)| framebuffer::text_width(t, small, true)).collect();
    let pw = tws.iter().sum::<usize>() + gap * (items.len() + 1);
    let ph = bar;
    let px = (sw - pw) / 2;
    let py = bar / 2;
    s.bar_r = Rect { x: px, y: py, w: pw, h: ph };
    if s.bar_r.x < ax1 && s.bar_r.x + pw > a.x && py < ay1 && py + ph > a.y {
        aa_round(px, py, pw, ph, ph / 2, Color(0xE5, 0xE5, 0xEA), under_at(px + pw / 2, py.saturating_sub(1)));
        s.buttons.clear();
        let mut x = px + gap;
        for (k, (t, code)) in items.iter().enumerate() {
            let fg = if *code == 0 { Color(0x1C, 0x1C, 0x1E) } else if *code == S_WINDOW && s.window.is_none() { Color(0x9A, 0x9A, 0xA0) } else { accent() };
            text_at(x, py + (ph - small.val()) / 2, t, fg, small, true);
            if *code != 0 {
                s.buttons.push((Rect { x: x - gap / 2, y: py, w: tws[k] + gap, h: ph }, *code));
            }
            x += tws[k] + gap;
        }
    }
    show(Rect { x: a.x, y: a.y, w: ax1 - a.x, h: ay1 - a.y });
}

/// Cut `r` out of the screen picture and finish as a screenshot.
fn snip_take(s: Snip, r: Rect) {
    give_back(&s.bd);
    let (sw, sh) = (s.bd.sw, s.bd.sh);
    let (x1, y1) = ((r.x + r.w).min(sw), (r.y + r.h).min(sh));
    if r.x >= x1 || r.y >= y1 {
        return;
    }
    let mut px = Vec::with_capacity((x1 - r.x) * (y1 - r.y));
    for y in r.y..y1 {
        px.extend_from_slice(&s.bd.back[y * sw + r.x..y * sw + x1]);
    }
    finish(Picture { w: x1 - r.x, h: y1 - r.y, px });
}

fn snip_touch(event: TouchEvent) {
    let mut g = SNIP.lock();
    let Some(s) = g.as_mut() else { return };
    match event {
        TouchEvent::Down { slot, x, y } => {
            if let Some(&(_, b)) = s.buttons.iter().find(|(r, _)| r.contains(x, y)) {
                s.pressed[slot.min(15)] = Some(b);
            } else if s.start.is_none() && !s.bar_r.contains(x, y) {
                s.start = Some((x, y));
                s.cur = (x, y);
            }
        }
        TouchEvent::Move { x, y, .. } => {
            if s.start.is_none() {
                return;
            }
            let old = snip_box(s);
            s.cur = (x, y);
            let new = snip_box(s);
            // Redraw the area both boxes cover, with room for the edge and the size.
            let (bar, sw, sh) = (s.bar, s.bd.sw, s.bd.sh);
            let union = [old, new].into_iter().flatten().fold(None::<(usize, usize, usize, usize)>, |acc, r| {
                let (x0, y0, x1, y1) = (r.x, r.y, r.x + r.w, r.y + r.h);
                Some(match acc {
                    None => (x0, y0, x1, y1),
                    Some(a) => (a.0.min(x0), a.1.min(y0), a.2.max(x1), a.3.max(y1)),
                })
            });
            if let Some((x0, y0, x1, y1)) = union {
                let (x0, y0) = (x0.saturating_sub(4), y0.saturating_sub(4));
                let (x1, y1) = ((x1 + bar * 4).min(sw), (y1 + bar + 8).min(sh));
                draw_snip(s, Some(Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }));
            }
        }
        TouchEvent::Up { slot } => {
            if let Some(b) = s.pressed[slot.min(15)].take() {
                let full = Rect { x: 0, y: 0, w: s.bd.sw, h: s.bd.sh };
                let target = match b {
                    S_FULL => Some(full),
                    S_WINDOW => s.window,
                    _ => None,
                };
                if b == S_WINDOW && target.is_none() {
                    return;
                }
                let s = g.take().unwrap();
                drop(g);
                match target {
                    Some(r) => snip_take(s, r),
                    None => give_back(&s.bd),
                }
                return;
            }
            let Some(b) = snip_box(s) else { return };
            if b.w < 8 || b.h < 8 {
                // A tap, not a box: start again.
                s.start = None;
                draw_snip(s, None);
                return;
            }
            let s = g.take().unwrap();
            drop(g);
            snip_take(s, b);
        }
    }
}

// ---- from the desktop ----

/// Touches go here first. True: taken (an overlay is open, or the thumbnail was
/// tapped).
pub(super) fn touch(event: TouchEvent) -> bool {
    if SNIP.lock().is_some() {
        snip_touch(event);
        return true;
    }
    if EDITOR.lock().is_some() {
        editor_touch(event);
        return true;
    }
    if let TouchEvent::Down { x, y, .. } = event {
        let hit = THUMB.lock().as_ref().is_some_and(|t| t.r.contains(x, y));
        if hit {
            let t = THUMB.lock().take();
            if let Some(t) = t {
                // The editor covers the screen: the thumbnail's spot comes back with it.
                framebuffer::with_console(|c| c.put_part(&t.under, t.r.w, t.r.x, t.r.y, t.r.x, t.r.y, t.r.x + t.r.w, t.r.y + t.r.h));
                open_editor(t.pic, t.id);
            }
            return true;
        }
    }
    false
}

/// Escape closes an open overlay. True: taken.
/// Is the editor or a snip on screen (they keep the screen frozen on purpose)?
pub(super) fn open() -> bool {
    EDITOR.lock().is_some() || SNIP.lock().is_some()
}

pub(super) fn key(key: crate::xhci::Key) -> bool {
    if key != crate::xhci::Key::Escape {
        return SNIP.lock().is_some() || EDITOR.lock().is_some();
    }
    if let Some(s) = SNIP.lock().take() {
        give_back(&s.bd);
        return true;
    }
    if EDITOR.lock().is_some() {
        close_editor();
        return true;
    }
    false
}

static HOLD_SAVING: AtomicBool = AtomicBool::new(false);

/// `shotedit delete` for tests: screenshots wait before they are written.
pub(super) fn hold_saving(on: bool) {
    HOLD_SAVING.store(on, Ordering::SeqCst);
}

/// `shotedit delete` for tests: a finger on the open editor's Delete.
pub(super) fn tap_delete() {
    let at = EDITOR.lock().as_ref().and_then(|e| e.buttons.iter().find(|(_, b)| *b == B_DELETE).map(|(r, _)| ((r.x + r.w / 2) as i32, (r.y + r.h / 2) as i32)));
    if let Some((x, y)) = at {
        editor_touch(TouchEvent::Down { slot: 9, x, y });
        editor_touch(TouchEvent::Up { slot: 9 });
    }
}

/// `shotedit` for tests: open the editor on the last screenshot.
pub(super) fn open_last() {
    let t = THUMB.lock().take();
    match t {
        Some(t) => {
            framebuffer::with_console(|c| c.put_part(&t.under, t.r.w, t.r.x, t.r.y, t.r.x, t.r.y, t.r.x + t.r.w, t.r.y + t.r.h));
            open_editor(t.pic, t.id);
        }
        None => {
            if let Some(clipboard::Clip::Picture(p)) = clipboard::get() {
                open_editor(p, 0);
            }
        }
    }
}
