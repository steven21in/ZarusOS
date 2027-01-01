//! The Camera app: a live viewfinder with a side panel (Photo / Video, shutter,
//! camera switch, self-timer, exposure, brightness, contrast, saturation, white balance)
//! and a button to the Gallery (galleryapp.rs).

use super::*;
use crate::camera::{self, Adjust};
use core::sync::atomic::AtomicUsize;

/// Video mode (the shutter records instead of taking a photo).
use crate::camera::VIDEO_MODE as VIDEO;
/// Self-timer: 0 off, 1 three seconds, 2 ten seconds.
static TIMER: AtomicU8 = AtomicU8::new(0);
/// The panel's page when its window is too short for everything: 0 Controls, 1 Adjust.
static PAGE: AtomicU8 = AtomicU8::new(0);
/// The live preview is on (it starts on whenever the app opens).
static PREVIEW: AtomicBool = AtomicBool::new(true);
/// The camera runs only for a photo taken with the preview off: stop it after.
static JUST_FOR_PHOTO: AtomicBool = AtomicBool::new(false);
/// The menu bar height the window was laid out with (for the camera thread).
static BAR: AtomicUsize = AtomicUsize::new(0);
/// What the panel showed last (redrawn when it changes).
static SHOWN: Mutex<String> = Mutex::new(String::new());

const PANEL_BG: Color = Color(0x16, 0x19, 0x21);
const SEG_BG: Color = Color(0x2C, 0x2F, 0x3A);
const SEG_ON: Color = Color(0x5C, 0x60, 0x70);
const DIMMED: Color = Color(0x5F, 0x64, 0x72);
const LABEL: Color = Color(0x8C, 0x92, 0xA0);
const TRACK: Color = Color(0x46, 0x4A, 0x58);
const SHUTTER_RED: Color = Color(0xFF, 0x3B, 0x30);

// Tap codes (`Target::Cam`).
const PHOTO: u16 = 1;
const VIDEO_TAB: u16 = 2;
const SHUTTER: u16 = 3;
const GALLERY: u16 = 4;
const SWITCH: u16 = 5;
const CAMERA_SEG: u16 = 10; // + 0 front, 1 infrared, 2 back
const TIMER_SEG: u16 = 20; // + 0 off, 1 3 s, 2 10 s
const AUTO: u16 = 30;
const SLIDER: u16 = 40; // + 0 exposure, 1 brightness, 2 contrast, 3 saturation
const WB_SEG: u16 = 50; // + 0 auto, 1 sun, 2 cloud, 3 lamp
const RESET: u16 = 60;
const RETRY: u16 = 70;
const PREVIEW_BTN: u16 = 71;
const ENHANCE_BTN: u16 = 72;
/// The viewfinder itself (pinch to zoom).
const VIEW: u16 = 73;
/// Zoom's slider is SLIDER + ZOOM_K.
const ZOOM_K: u16 = 4;
const PAGE_SEG: u16 = 75; // + 0 controls, 1 adjust
const AF_SEG: u16 = 80; // + 0 auto, 1 locked (back camera)
const AF_NOW: u16 = 82;
const SMART_BTN: u16 = 90;
/// On the suggestion over the picture.
const SUGGEST_USE: u16 = 91;
const SUGGEST_NO: u16 = 92;

/// Viewfinder and side panel inside the window's content area `win`.
fn layout(win: Rect, bar: usize) -> (Rect, Rect) {
    let pad = bar / 4;
    let pw = (bar * 11 / 2).min(win.w / 3);
    let panel = Rect { x: win.x + win.w - pw - pad, y: win.y + pad, w: pw, h: win.h.saturating_sub(2 * pad) };
    let vf = Rect { x: win.x + pad, y: win.y + pad, w: panel.x.saturating_sub(win.x + 2 * pad), h: win.h.saturating_sub(2 * pad) };
    (vf, panel)
}

/// The viewfinder on screen, for the camera thread (None: not showing, or covered).
pub(super) fn view_rect(win: (usize, usize, usize, usize), menu: Option<(usize, usize, usize, usize)>) -> Option<(usize, usize, usize, usize)> {
    let bar = BAR.load(Ordering::Relaxed);
    if bar == 0 {
        return None;
    }
    let (vf, _) = layout(Rect { x: win.0, y: win.1, w: win.2, h: win.3 }, bar);
    if let Some((mx, my, mw, mh)) = menu {
        if mx < vf.x + vf.w && vf.x < mx + mw && my < vf.y + vf.h && vf.y < my + mh {
            return None;
        }
    }
    (vf.w > 16 && vf.h > 16).then_some((vf.x, vf.y, vf.w, vf.h))
}

/// The suggestion's bar along the bottom of the viewfinder `vf`, its "Use" button (if
/// there is something to use) and its close button.
fn suggestion_rects(vf: Rect, bar: usize, usable: bool) -> (Rect, Option<Rect>, Rect) {
    // The picture is 4:3, in the middle of the viewfinder; only it is redrawn.
    let pw = vf.w.min(vf.h * 4 / 3);
    let ph = pw * 3 / 4;
    let (px, bottom) = (vf.x + (vf.w - pw) / 2, vf.y + (vf.h + ph) / 2);
    let h = bar * 4 / 5;
    let m = bar / 3;
    let b = Rect { x: px + m, y: bottom.saturating_sub(h + m), w: pw.saturating_sub(2 * m), h };
    let close = Rect { x: (b.x + b.w).saturating_sub(h), y: b.y, w: h, h };
    let uw = bar * 5 / 4;
    let take = Rect { x: close.x.saturating_sub(uw), y: b.y + h / 8, w: uw, h: h - h / 4 };
    (b, usable.then_some(take), close)
}

const PILL_BG: Color = Color(0x20, 0x23, 0x2D);

fn pill(c: &mut framebuffer::Console, r: Rect, color: Color) {
    let q = r.h / 2;
    for k in 0..r.h {
        let d = if k < q { q - k } else { k + 1 - (r.h - q) } as i64;
        let inset = q - isqrt((q * q) as i64 - (d - 1).max(0) * (d - 1).max(0)) as usize;
        c.fill_rect(r.x + inset, r.y + k, r.w - 2 * inset, 1, color);
    }
}

/// Draw the suggestion (by the camera's thread, with the console held, on each frame).
pub(super) fn draw_suggestion(c: &mut framebuffer::Console, view: (usize, usize, usize, usize), text: &str, usable: bool) {
    let bar = BAR.load(Ordering::Relaxed);
    let vf = Rect { x: view.0, y: view.1, w: view.2, h: view.3 };
    let (b, take, close) = suggestion_rects(vf, bar, usable);
    pill(c, b, PILL_BG);
    let size = RasterHeight::Size24;
    let ty = b.y + b.h.saturating_sub(size.val()) / 2;
    let end = take.map_or(close.x, |t| t.x);
    let mut t = String::from(text);
    let room = end.saturating_sub(b.x + b.h * 3 / 4);
    while framebuffer::text_width(&t, size, false) > room && t.len() > 4 {
        t.truncate(t.char_indices().rev().nth(3).map_or(0, |(i, _)| i));
        t.push_str("...");
    }
    c.draw_text_over(b.x + b.h / 2, ty, &t, colors::TEXT, size, false);
    if let Some(r) = take {
        pill(c, r, accent());
        let w = framebuffer::text_width("Use", size, true);
        c.draw_text_over(r.x + r.w.saturating_sub(w) / 2, ty, "Use", colors::TEXT, size, true);
    }
    let q = b.h / 7;
    let (cx, cy) = (close.x + close.w / 2, close.y + close.h / 2);
    for k in 0..2 * q {
        c.fill_rect(cx - q + k, cy - q + k, 3, 2, LABEL);
        c.fill_rect(cx + q - k, cy - q + k, 3, 2, LABEL);
    }
}

/// What the icon `code` does (tips.rs).
pub(super) fn tip(code: u16) -> Option<&'static str> {
    Some(match code {
        SHUTTER if camera::recording_secs().is_some() => "Stop",
        SHUTTER if VIDEO.load(Ordering::Relaxed) => "Record a video",
        SHUTTER => "Take a photo",
        GALLERY => "Gallery",
        SWITCH => "Switch camera",
        _ => return None,
    })
}

/// Start the live view if the app is showing the camera and it isn't running.
fn ensure_live() {
    if camera::live_running() || camera::app_error().is_some() {
        return;
    }
    if !PREVIEW.load(Ordering::Relaxed) && !JUST_FOR_PHOTO.load(Ordering::Relaxed) {
        return;
    }
    static STARTING: AtomicBool = AtomicBool::new(false);
    if STARTING.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = crate::sched::spawn_named("Camera", || {
        // The previous run may still be finishing (a camera switch).
        let mut stopped = false;
        for _ in 0..100 {
            if !camera::live_running() {
                stopped = true;
                break;
            }
            crate::sched::sleep_ms(20);
        }
        STARTING.store(false, Ordering::SeqCst);
        if !stopped {
            crate::println!("camera app: the last camera didn't stop within 2 s");
        }
        if !camera_app_shown() {
            return;
        }
        match camera::SOURCE.load(Ordering::SeqCst) {
            1 => camera::app_live_ir(),
            2 => camera::app_live_rear(),
            _ => camera::app_live(),
        }
    });
}

/// The finger on the viewfinder became a pinch (not a tap to focus).
static PINCHED: AtomicBool = AtomicBool::new(false);

/// The whole app (window content).
pub(super) fn draw(d: &mut Desk) {
    BAR.store(d.bar, Ordering::Relaxed);
    // (Disk reads never run with the desktop held.)
    galleryapp::camera_opened();
    d.app_hits.retain(|(_, t)| matches!(t, Target::WinClose | Target::WinMin | Target::WinZoom | Target::WinDrag | Target::WinResize(_)));
    let was = framebuffer::with_console(|c| c.set_hidden(true)).unwrap_or(false);
    clear_content(d);
    let (vf, _) = layout(d.win, d.bar);
    round_rect(vf.x, vf.y, vf.w, vf.h, d.bar / 4, Color(0, 0, 0));
    // Running already (the window moved or changed size): its picture stays.
    if camera::app_error().is_some() || !camera::draw_last_view((vf.x, vf.y, vf.w, vf.h)) {
        draw_view_note(d, vf);
    }
    draw_panel_only(d);
    // Last, so buttons over it (Try Again) win.
    d.app_hits.push((vf, Target::Cam(VIEW)));
    framebuffer::with_console(|c| {
        c.set_hidden(was);
        c.show_rect(d.win.x, d.win.y, d.win.w, d.win.h);
    });
    ensure_live();
}

/// Text in the viewfinder when there is no picture (starting, or an error).
fn draw_view_note(d: &mut Desk, vf: Rect) {
    let off = !PREVIEW.load(Ordering::Relaxed) && !JUST_FOR_PHOTO.load(Ordering::Relaxed);
    let (t, retry) = match camera::app_error() {
        Some(e) => (e, true),
        None if off => (String::from("Preview is off. The camera is not in use."), false),
        None => (String::from(match camera::SOURCE.load(Ordering::Relaxed) { 1 => "Starting the infrared camera...", 2 => "Starting the rear camera...", _ => "Starting the camera..." }), false),
    };
    let mut y = vf.y + vf.h / 2 - d.bar / 2;
    if retry {
        // A plain headline; the technical reason stays small underneath.
        let head = "The camera couldn't start.";
        let hw = framebuffer::text_width(head, d.small, true);
        text(vf.x + vf.w.saturating_sub(hw) / 2, y - d.small.val() * 3 / 2, head, colors::TEXT, d.small, true);
    }
    let mut t = t;
    while framebuffer::text_width(&t, d.small, false) > vf.w.saturating_sub(d.bar) && t.len() > 4 {
        t.truncate(t.char_indices().rev().nth(3).map(|(i, _)| i).unwrap_or(0));
        t.push_str("...");
    }
    let w = framebuffer::text_width(&t, d.small, false);
    text(vf.x + vf.w.saturating_sub(w) / 2, y, &t, LABEL, d.small, false);
    y += d.small.val() / 2;
    if off && !retry {
        let bw = framebuffer::text_width("Turn On Preview", d.small, true) + d.bar;
        let r = Rect { x: vf.x + vf.w.saturating_sub(bw) / 2, y: y + d.bar, w: bw, h: d.bar * 3 / 4 };
        round_rect(r.x, r.y, r.w, r.h, r.h / 2, accent());
        centred(r, "Turn On Preview", colors::TEXT, d.small, true);
        d.app_hits.push((r, Target::Cam(PREVIEW_BTN)));
    }
    if retry {
        let bw = framebuffer::text_width("Try Again", d.small, true) + d.bar;
        let r = Rect { x: vf.x + vf.w.saturating_sub(bw) / 2, y: y + d.bar, w: bw, h: d.bar * 3 / 4 };
        round_rect(r.x, r.y, r.w, r.h, r.h / 2, SEG_BG);
        centred(r, "Try Again", colors::TEXT, d.small, true);
        d.app_hits.push((r, Target::Cam(RETRY)));
    }
}

#[track_caller]
fn text(x: usize, y: usize, t: &str, fg: Color, size: RasterHeight, bold: bool) {
    let at = core::panic::Location::caller();
    framebuffer::with_console(|c| c.drawn_from(at, |c| c.draw_text_over(x, y, t, fg, size, bold)));
}

#[track_caller]
fn centred(r: Rect, t: &str, fg: Color, size: RasterHeight, bold: bool) {
    let w = framebuffer::text_width(t, size, bold);
    text(r.x + r.w.saturating_sub(w) / 2, r.y + r.h.saturating_sub(size.val()) / 2, t, fg, size, bold);
}

/// A filled circle.
#[track_caller]
fn disc(cx: usize, cy: usize, r: usize, color: Color) {
    let color = if crate::lightlook::on(core::panic::Location::caller()) { crate::lightlook::fill(color) } else { color };
    framebuffer::with_console(|c| {
        for dy in 0..r {
            let half = isqrt((r * r) as i64 - (dy * dy) as i64) as usize;
            c.fill_rect(cx - half, cy + dy, 2 * half, 1, color);
            c.fill_rect(cx - half, cy - dy - 1, 2 * half, 1, color);
        }
    });
}

/// The choice a finger is sliding over in a segmented row (shown as picked; it takes
/// effect when the finger lifts, so the camera doesn't restart on every step).
static SLIDE_PICK: core::sync::atomic::AtomicU16 = core::sync::atomic::AtomicU16::new(u16::MAX);

/// The finger slid to choice `code` of a row: show it picked.
pub(super) fn preview_choice(d: &mut Desk, code: u16) {
    if SLIDE_PICK.swap(code, Ordering::Relaxed) != code {
        draw_panel_only(d);
    }
}

/// A row of choices; `on` is highlighted, `off` (bit per choice) greyed. They take touches from `top` for `tall` px: its heading and the
/// space around it too.
#[allow(clippy::too_many_arguments)]
fn segments_tall(d: &mut Desk, r: Rect, top: usize, tall: usize, labels: &[&str], on: usize, off: u32, base: u16) {
    round_rect(r.x, r.y, r.w, r.h, r.h / 2, SEG_BG);
    let n = labels.len();
    let p = SLIDE_PICK.load(Ordering::Relaxed);
    let on = if (base..base + n as u16).contains(&p) { (p - base) as usize } else { on };
    for (i, l) in labels.iter().enumerate() {
        let cell = Rect { x: r.x + r.w * i / n, y: r.y, w: r.w / n, h: r.h };
        if i == on {
            round_rect(cell.x + 3, cell.y + 3, cell.w - 6, cell.h - 6, (cell.h - 6) / 2, SEG_ON);
        }
        let greyed = off & (1 << i) != 0;
        centred(cell, l, if greyed { DIMMED } else { colors::TEXT }, d.small, false);
        if !greyed {
            d.app_hits.push((Rect { y: top, h: tall, ..cell }, Target::Cam(base + i as u16)));
        }
    }
}

/// Slider `k` (label, value text, 0..=1000 position), with an AUTO pill for exposure.
fn slider(d: &mut Desk, x: usize, y: usize, w: usize, k: u16, label: &str, shown: &str, pos: usize, auto: Option<bool>, g: usize) -> usize {
    let lh = d.small.val();
    let knob = lh * 2 / 3;
    text(x, y, label, colors::TEXT, d.small, false);
    let sw = framebuffer::text_width(shown, d.small, false);
    text(x + w - sw, y, shown, LABEL, d.small, false);
    if let Some(on) = auto {
        let pw = d.bar * 5 / 4;
        // Before the value; at the edge when there is none.
        let end = if sw == 0 { x + w } else { x + w - sw - d.bar / 4 };
        let r = Rect { x: end - pw, y: y.saturating_sub(lh / 6), w: pw, h: lh * 4 / 3 };
        round_rect(r.x, r.y, r.w, r.h, r.h / 2, if on { accent() } else { SEG_BG });
        centred(r, "AUTO", colors::TEXT, d.small, true);
        d.app_hits.push((Rect { x: r.x, y: y.saturating_sub(lh / 2), w: r.w, h: lh * 2 }, Target::Cam(AUTO)));
    }
    let ty = y + lh + knob + lh / 12 * g / 1000;
    let kx = x + knob + (w - 2 * knob) * pos / 1000;
    round_rect(x, ty - 3, w, 6, 3, TRACK);
    let dim = auto == Some(true);
    round_rect(x, ty - 3, kx - x, 6, 3, if dim { DIMMED } else { accent() });
    disc(kx, ty, knob, if dim { Color(0xA0, 0xA4, 0xB0) } else { Color(0xFF, 0xFF, 0xFF) });
    d.app_hits.push((Rect { x, y: ty - lh, w, h: 2 * lh }, Target::Cam(SLIDER + k)));
    ty + knob + lh * 5 / 6 * g / 1000
}

/// Value text and slider position (0..=1000) of slider `k`.
fn slider_value(a: &Adjust, k: u16) -> (String, usize) {
    let signed = |v: i8| (if v > 0 { format!("+{v}") } else { format!("{v}") }, ((v as i32 + 50) * 10) as usize);
    match k {
        0 => (if a.auto_exp { String::new() } else { format!("{}", a.exposure) }, a.exposure as usize * 10),
        1 => signed(a.brightness),
        2 => signed(a.contrast),
        _ => signed(a.saturation),
    }
}

/// Everything the panel shows, to skip redraws that change nothing.
fn panel_key() -> String {
    format!(
        "{:?}{}{}{}{}{:?}{}{:?}{:?}",
        crate::camsmart::shown(),
        camera::AF_LOCK.load(Ordering::Relaxed) as u8 * 10 + camera::AF_STATE.load(Ordering::Relaxed),
        VIDEO.load(Ordering::Relaxed),
        TIMER.load(Ordering::Relaxed),
        camera::SOURCE.load(Ordering::Relaxed),
        camera::photo_countdown(),
        camera::photo_saving(),
        camera::last_photo().map(|p| p.0),
        camera::app_error(),
    ) + if PREVIEW.load(Ordering::Relaxed) { "p" } else { "-" }
        + if JUST_FOR_PHOTO.load(Ordering::Relaxed) { "j" } else { "-" }
        + &format!("{:?}{}{}{}", camera::recording_secs(), camera::video_saving(), camera::zoom(), camera::ENHANCE.load(Ordering::Relaxed))
        + &format!("{}{}{:?}", crate::camsmart::on(), crate::camsmart::changed_by_hand(), crate::camsmart::suggestion().map(|s| s.usable()))
}

/// The side panel (drawn over itself; the viewfinder is left alone).
fn draw_panel_only(d: &mut Desk) {
    let (vf, p) = layout(d.win, d.bar);
    *SHOWN.lock() = panel_key();
    // The suggestion's buttons lie over the viewfinder, so they come before it.
    d.app_hits.retain(|(_, t)| !matches!(t, Target::Cam(SUGGEST_USE | SUGGEST_NO)));
    if let Some(s) = crate::camsmart::suggestion() {
        let (_, take, close) = suggestion_rects(vf, d.bar, s.usable());
        d.app_hits.insert(0, (close, Target::Cam(SUGGEST_NO)));
        if let Some(r) = take {
            d.app_hits.insert(0, (r, Target::Cam(SUGGEST_USE)));
        }
    }
    let was = framebuffer::with_console(|c| c.set_hidden(true)).unwrap_or(false);
    // Drawn hidden, as finding the layout draws past the panel in a short window: what
    // lies below is kept.
    let below = p.y + p.h;
    let below_h = framebuffer::with_console(|c| c.height()).unwrap_or(0).saturating_sub(below);
    let saved = framebuffer::with_console(|c| c.grab(p.x, below, p.w, below_h)).unwrap_or_default();
    let clear = |d: &mut Desk| {
        d.app_hits.retain(|(r, t)| !(matches!(t, Target::Cam(_)) && r.x >= p.x && r.y >= p.y && r.x < p.x + p.w));
        framebuffer::with_console(|c| c.fill_rect(p.x, p.y, p.w, p.h, PANEL_BG));
    };
    // Found once per panel size, for the fullest view (the back camera has a focus row),
    // so rows stay where they are when the camera changes.
    static FIT: Mutex<Option<(usize, usize, bool, usize)>> = Mutex::new(None);
    let known = *FIT.lock();
    let (paged, gap) = match known {
        Some((w, h, paged, gap)) if (w, h) == (p.w, p.h) => (paged, gap),
        _ => {
            let mut fit = (true, 100);
            // Everything at once only with room to spare; else two pages.
            for (paged, gap) in [(false, 1250), (false, 1000), (true, 1250), (true, 1000), (true, 650), (true, 350)] {
                let pages: &[Option<u8>] = if paged { &[Some(0), Some(1)] } else { &[None] };
                if pages.iter().all(|&page| panel_body(d, p, gap, 2, page) <= below) {
                    fit = (paged, gap);
                    break;
                }
            }
            *FIT.lock() = Some((p.w, p.h, fit.0, fit.1));
            fit
        }
    };
    clear(d);
    panel_body(d, p, gap, camera::SOURCE.load(Ordering::Relaxed), paged.then(|| PAGE.load(Ordering::Relaxed)));
    if below_h > 0 && saved.len() == p.w * below_h {
        framebuffer::with_console(|c| c.put_part(&saved, p.w, p.x, below, p.x, below, p.x + p.w, below + below_h));
    }
    framebuffer::with_console(|c| {
        c.set_hidden(was);
        c.show_rect(p.x, p.y, p.w, p.h);
    });
}

/// The panel's rows for camera `source`, with gaps scaled by `gap` per mille; `page`: only
/// that page of the settings (None: all of them). Returns the bottom.
fn panel_body(d: &mut Desk, p: Rect, gap: usize, source: u8, page: Option<u8>) -> usize {
    let ir = source == 1;
    let gp = |v: usize| v * gap / 1000;
    let a = crate::camsmart::shown();
    let b = d.bar;
    let lh = d.small.val();
    let (x, w) = (p.x + b / 4, p.w - b / 2);
    let mut y = p.y + gp(b / 4).max(4);
    let video = VIDEO.load(Ordering::Relaxed);
    let rec = camera::recording_secs();
    match rec {
        // Recording: the time instead of the Photo/Video choice.
        Some(t) => {
            let r = Rect { x, y, w, h: b * 3 / 4 };
            round_rect(r.x, r.y, r.w, r.h, r.h / 2, SHUTTER_RED);
            centred(r, &format!("REC  {}:{:02}", t / 60, t % 60), colors::TEXT, d.small, true);
        }
        // Takes touches up to the panel's edge and down to the shutter.
        None => segments_tall(d, Rect { x, y, w, h: b * 3 / 4 }, p.y, y - p.y + b * 3 / 4 + gp(b / 3), &["Photo", "Video"], video as usize, 0, PHOTO),
    }
    y += b * 3 / 4 + gp(b / 3);
    // Shutter, with the gallery on its left and the camera switch on its right.
    let r = b * 9 / 10;
    let cx = x + w / 2;
    let cy = y + r;
    disc(cx, cy, r, Color(0xFF, 0xFF, 0xFF));
    disc(cx, cy, r - r / 8, PANEL_BG);
    match (video, camera::photo_countdown()) {
        (_, Some(s)) => {
            disc(cx, cy, r - r / 4, Color(0xFF, 0xFF, 0xFF));
            centred(Rect { x: cx - r, y: cy - r, w: 2 * r, h: 2 * r }, &format!("{s}"), Color(0x10, 0x10, 0x10), d.big, true);
        }
        (true, None) if rec.is_some() => {
            // Stop: a rounded red square.
            let q = r * 4 / 5;
            round_rect(cx - q / 2, cy - q / 2, q, q, q / 5, SHUTTER_RED);
        }
        (true, None) => disc(cx, cy, r - r / 4, if camera::video_saving() { Color(0xB0, 0x60, 0x60) } else { SHUTTER_RED }),
        (false, None) => disc(cx, cy, r - r / 4, if camera::photo_saving() { Color(0xB0, 0xB4, 0xC0) } else { Color(0xFF, 0xFF, 0xFF) }),
    }
    d.app_hits.push((Rect { x: cx - r, y: cy - r, w: 2 * r, h: 2 * r }, Target::Cam(SHUTTER)));
    // Gallery: the last photo, small.
    let (tw, th) = (b * 5 / 4, b * 15 / 16);
    let g = Rect { x, y: cy - th / 2 - lh / 2, w: tw, h: th };
    round_rect(g.x, g.y, g.w, g.h, b / 8, SEG_BG);
    if let Some((_, px)) = camera::last_photo() {
        put_small(&px, camera::THUMB_W, camera::THUMB_H, Rect { x: g.x + 2, y: g.y + 2, w: g.w - 4, h: g.h - 4 });
    }
    let gw = framebuffer::text_width("Gallery", d.small, false);
    text(g.x + g.w / 2 - gw.min(g.w + b) / 2, g.y + g.h + lh / 4, "Gallery", LABEL, d.small, false);
    d.app_hits.push((Rect { x: g.x, y: g.y, w: g.w, h: g.h + lh * 3 / 2 }, Target::Cam(GALLERY)));
    let sr = b * 9 / 16;
    let (sx, sy) = (x + w - sr, cy - lh / 2);
    disc(sx, sy, sr, SEG_BG);
    switch_icon(sx, sy, sr * 3 / 5);
    let sw = framebuffer::text_width("Switch", d.small, false);
    text(sx - sw / 2, sy + sr + lh / 4, "Switch", LABEL, d.small, false);
    d.app_hits.push((Rect { x: sx - sr, y: sy - sr, w: 2 * sr, h: 2 * sr + lh * 3 / 2 }, Target::Cam(SWITCH)));
    y = cy + r + lh / 2 + gp(lh / 2);
    // Choice rows take touches at least 8.5 mm tall: the touch panel reports heights in
    // ~8 mm steps, so a shorter row could fall between two steps and never get a touch
    // (Infrared/Back on 12-22). The heading above counts too, so the rows themselves
    // can stay slim, with space between them.
    let sh = b * 2 / 3;
    let head = lh + gp(lh / 3);
    let touch = (crate::gesture::px_per_mm() * 8.5) as usize;
    let tall = (head + sh + gp(lh / 2)).max(touch);
    let heading = |d: &mut Desk, y: usize, t: &str| text(x, y, t, LABEL, d.small, true);
    if let Some(page) = page {
        segments_tall(d, Rect { x, y: y + (touch.max(sh) - sh) / 2, w, h: sh }, y, touch.max(sh), &["Controls", "Adjust"], page as usize, 0, PAGE_SEG);
        y += touch.max(sh) + gp(lh / 3);
    }
    if page != Some(1) {
        heading(d, y, "CAMERA");
        segments_tall(d, Rect { x, y: y + head, w, h: sh }, y, tall, &["Front", "Infrared", "Back"], source as usize, 0, CAMERA_SEG);
        y += tall;
        heading(d, y, "TIMER");
        segments_tall(d, Rect { x, y: y + head, w, h: sh }, y, tall, &["Off", "3 s", "10 s"], TIMER.load(Ordering::Relaxed) as usize, 0, TIMER_SEG);
        // Focus: the back camera has a focus motor; the front one's lens is fixed.
        match source {
            2 => {
                y += tall;
                heading(d, y, "FOCUS");
                let bw = w * 2 / 5;
                let locked = camera::AF_LOCK.load(Ordering::Relaxed);
                segments_tall(d, Rect { x, y: y + head, w: w - bw - b / 6, h: sh }, y, tall, &["Auto", "Locked"], locked as usize, 0, AF_SEG);
                let r = Rect { x: x + w - bw, y: y + head, w: bw, h: sh };
                let busy = camera::AF_STATE.load(Ordering::Relaxed) == 1;
                round_rect(r.x, r.y, r.w, r.h, r.h / 2, if busy { accent() } else { SEG_BG });
                centred(r, if busy { "Focusing" } else { "Focus now" }, colors::TEXT, d.small, false);
                d.app_hits.push((Rect { y, h: tall, ..r }, Target::Cam(AF_NOW)));
            }
            0 => {
                // On the timer's line: nothing to choose, so no row of its own.
                let t = "Focus: fixed lens";
                text(x + w - framebuffer::text_width(t, d.small, false), y, t, LABEL, d.small, false);
            }
            _ => {}
        }
        y += tall + gp(lh / 2);
        // Zoom (digital) and Enhance: front camera only.
        if !ir {
            let z = camera::zoom();
            let shown = zoom_text(z);
            let pos = (z as usize - 100) * 1000 / (camera::ZOOM_MAX as usize - 100);
            y = slider(d, x, y, w, ZOOM_K, "Zoom", &shown, pos, None, gap);
            // Two switches side by side.
            let half = (w - b / 6) / 2;
            for (k, (label, on, code)) in [("Smart tune", crate::camsmart::on(), SMART_BTN), ("Enhance", camera::ENHANCE.load(Ordering::Relaxed), ENHANCE_BTN)].into_iter().enumerate() {
                let r = Rect { x: x + k * (w - half), y: y.saturating_sub(lh / 6), w: half, h: lh * 4 / 3 };
                round_rect(r.x, r.y, r.w, r.h, r.h / 2, if on { accent() } else { SEG_BG });
                centred(r, label, if on { colors::TEXT } else { LABEL }, d.small, on);
                d.app_hits.push((Rect { x: r.x, y: y.saturating_sub(lh / 2), w: r.w, h: lh * 2 }, Target::Cam(code)));
            }
            y += lh * 3 / 2 + gp(lh / 2);
        }
    }
    if page == Some(0) {
        return y;
    }
    // Adjustments (the infrared picture is grey: only exposure applies there).
    for (k, label) in [(0u16, "Exposure"), (1, "Brightness"), (2, "Contrast"), (3, "Saturation")] {
        if ir && k > 0 {
            break;
        }
        let (shown, pos) = slider_value(&a, k);
        y = slider(d, x, y, w, k, label, &shown, pos, (k == 0).then_some(a.auto_exp), gap);
    }
    if !ir {
        heading(d, y, "WHITE BALANCE");
        // Reset sits on the heading's line, right-aligned.
        let rw = framebuffer::text_width("Reset", d.small, false);
        let changed = crate::camsmart::changed_by_hand() || camera::zoom() != 100;
        text(x + w - rw, y, "Reset", if changed { accent() } else { DIMMED }, d.small, false);
        d.app_hits.push((Rect { x: x + w - rw - b / 4, y: y.saturating_sub(lh / 2), w: rw + b / 4, h: lh * 3 / 2 }, Target::Cam(RESET)));
        let top = y;
        y += head;
        segments_tall(d, Rect { x, y, w, h: sh }, top, tall, &["Auto", "Sun", "Cloud", "Lamp"], a.wb as usize, 0, WB_SEG);
        y += sh + gp(lh / 2);
    }
    y
}

/// Two arrows chasing each other round a circle (switch camera).
fn switch_icon(cx: usize, cy: usize, r: usize) {
    framebuffer::with_console(|c| {
        let white = Color(0xEB, 0xEE, 0xF5);
        // Dots round the circle, skipping two gaps, then arrow heads at the gaps.
        for deg in 0..360 {
            if (70..110).contains(&deg) || (250..290).contains(&deg) {
                continue;
            }
            let (s, co) = sin_cos(deg);
            let px = (cx as i32 + (r as i32 * co) / 1000) as usize;
            let py = (cy as i32 + (r as i32 * s) / 1000) as usize;
            c.fill_rect(px.saturating_sub(1), py.saturating_sub(1), 3, 3, white);
        }
        let a = r / 3;
        for k in 0..a {
            c.fill_rect(cx + r / 4 - k, cy - r + k.saturating_sub(a / 2), 2 * k / 2 + 1, 1, white);
            c.fill_rect(cx - r / 4, cy + r - k + a / 2, k + 1, 1, white);
        }
    });
}

/// Sine and cosine of `deg` degrees, x1000.
fn sin_cos(deg: i32) -> (i32, i32) {
    // Bhaskara's approximation, good to about 0.2%.
    let s = |d: i32| -> i32 {
        let d = d.rem_euclid(360);
        let (d, sign) = if d > 180 { (d - 180, -1) } else { (d, 1) };
        sign * 4000 * d * (180 - d) / (40500 - d * (180 - d))
    };
    (s(deg), s(deg + 90))
}

/// A small 0xRRGGBB picture scaled into `r`.
fn put_small(px: &[u32], w: usize, h: usize, r: Rect) {
    let rgb = framebuffer::with_console(|c| c.encode_rgb(0xFF0000) == 0xFF0000).unwrap_or(true);
    let mut out = Vec::with_capacity(r.w * r.h);
    for y in 0..r.h {
        for x in 0..r.w {
            let v = px[(y * h / r.h) * w + x * w / r.w];
            out.push(if rgb { v } else { (v & 0xFF) << 16 | (v & 0xFF00) | (v >> 16) & 0xFF });
        }
    }
    framebuffer::with_console(|c| c.put_part(&out, r.w, r.x, r.y, r.x, r.y, r.x + r.w, r.y + r.h));
}

/// About four times a second while the app is in front.
pub(super) fn tick(d: &mut Desk) {
    if JUST_FOR_PHOTO.load(Ordering::Relaxed) && camera::photo_countdown().is_none() && !camera::photo_saving() {
        JUST_FOR_PHOTO.store(false, Ordering::Relaxed);
        if !PREVIEW.load(Ordering::Relaxed) {
            camera::stop_live();
        }
    }
    ensure_live();
    if *SHOWN.lock() != panel_key() {
        // An error appeared or went: the viewfinder text too.
        if !camera::live_running() {
            clear_view(d);
        }
        draw_panel_only(d);
    }
}

/// The viewfinder without a picture: black, with what the camera is doing.
fn clear_view(d: &mut Desk) {
    let (vf, _) = layout(d.win, d.bar);
    let was = framebuffer::with_console(|c| c.set_hidden(true)).unwrap_or(false);
    round_rect(vf.x, vf.y, vf.w, vf.h, d.bar / 4, Color(0, 0, 0));
    d.app_hits.retain(|(_, t)| !matches!(t, Target::Cam(RETRY | PREVIEW_BTN | VIEW)));
    draw_view_note(d, vf);
    // Last, so buttons over it (Try Again) win.
    d.app_hits.push((vf, Target::Cam(VIEW)));
    framebuffer::with_console(|c| {
        c.set_hidden(was);
        c.show_rect(vf.x, vf.y, vf.w, vf.h);
    });
}

/// Fingers on the viewfinder (for pinching), and the zoom and finger distance when a
/// second one came down.
static FINGERS: Mutex<[Option<(i32, i32)>; 16]> = Mutex::new([None; 16]);
static PINCH: Mutex<Option<(u16, i32)>> = Mutex::new(None);

fn finger_gap(f: &[Option<(i32, i32)>; 16]) -> Option<i32> {
    let mut on = f.iter().flatten();
    let (a, b) = (on.next()?, on.next()?);
    Some(isqrt(((a.0 - b.0) as i64).pow(2) + ((a.1 - b.1) as i64).pow(2)) as i32)
}

/// A finger went down on `code`.
pub(super) fn down(d: &mut Desk, code: u16, slot: usize, x: i32, y: i32) {
    if (SLIDER..=SLIDER + ZOOM_K).contains(&code) {
        slide(d, code - SLIDER, x);
    }
    if code == VIEW {
        let mut f = FINGERS.lock();
        f[slot.min(15)] = Some((x, y));
        let n = f.iter().flatten().count();
        *PINCH.lock() = finger_gap(&f).map(|g| (camera::zoom(), g.max(1)));
        // One finger: maybe a tap (focus); two: a pinch.
        PINCHED.store(n > 1, Ordering::Relaxed);
    }
}

/// The finger moved, still on what it went down on.
pub(super) fn moved(d: &mut Desk, code: u16, slot: usize, x: i32, y: i32) {
    if (SLIDER..=SLIDER + ZOOM_K).contains(&code) {
        slide(d, code - SLIDER, x);
    }
    if code == VIEW && camera::SOURCE.load(Ordering::Relaxed) != 1 {
        let mut f = FINGERS.lock();
        f[slot.min(15)] = Some((x, y));
        let (Some(g), Some((z0, g0))) = (finger_gap(&f), *PINCH.lock()) else { return };
        drop(f);
        let z = (z0 as i32 * g / g0).clamp(100, camera::ZOOM_MAX as i32) as u16;
        if z != camera::zoom() {
            camera::ZOOM.store(z, Ordering::Relaxed);
            draw_panel_only(d);
        }
    }
}

fn zoom_text(z: u16) -> String {
    format!("{}.{}x", z / 100, z % 100 / 10)
}

/// How much a press of a volume button zooms (x 100), and how long the picture shows it.
const ZOOM_STEP: u16 = 20;
const ZOOM_NOTE_MS: u64 = 1500;
/// When a volume button zoomed last (uptime ms; 0: never).
static ZOOMED_AT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// A volume button on the Surface's edge: zooms in or out. False: the button is for the
/// volume, as no picture that zooms is in front (another app, the infrared
/// camera, or a menu such as Control Centre with its volume slider lies over it).
pub(super) fn zoom_button(up: bool) -> bool {
    if !camera_app_shown() || !app_settled() || shotedit::open() || camera::SOURCE.load(Ordering::Relaxed) == 1 {
        return false;
    }
    let mut g = DESK.lock();
    let Some(d) = g.as_mut() else { return false };
    if d.panel.is_some() && d.menu != MENU_LEVEL && d.menu != MENU_BANNER {
        return false;
    }
    let was = camera::zoom();
    // To whole steps, also after a pinch left it between two.
    let z = if up { (was / ZOOM_STEP + 1) * ZOOM_STEP } else { (was - 1) / ZOOM_STEP * ZOOM_STEP }.clamp(100, camera::ZOOM_MAX);
    camera::ZOOM.store(z, Ordering::Relaxed);
    ZOOMED_AT.store(time::uptime_ms(), Ordering::Relaxed);
    crate::println!("camera zoom {}", zoom_text(z));
    // Otherwise `tick` redraws the slider once nothing is in the way.
    let bars_down = floating::full() && floating::revealed();
    if z != was && d.panel.is_none() && d.pressed.iter().all(|p| p.is_none()) && !bars_down {
        draw_panel_only(d);
    }
    true
}

pub(super) fn zoom_note() -> Option<String> {
    let at = ZOOMED_AT.load(Ordering::Relaxed);
    (at != 0 && time::uptime_ms() < at + ZOOM_NOTE_MS).then(|| zoom_text(camera::zoom()))
}

/// Draw the zoom low in the live picture `at` (by the camera's thread, with the console held).
pub(super) fn draw_zoom_note(c: &mut framebuffer::Console, at: (usize, usize, usize, usize), text: &str) {
    let size = RasterHeight::Size24;
    let tw = framebuffer::text_width(text, size, true);
    let (w, h) = (tw + size.val() * 3 / 2, size.val() * 7 / 4);
    let r = Rect { x: at.0 + at.2.saturating_sub(w) / 2, y: at.1 + at.3.saturating_sub(h * 3 / 2), w, h };
    pill(c, r, PILL_BG);
    c.draw_text_over(r.x + (w - tw) / 2, r.y + (h - size.val()) / 2, text, colors::TEXT, size, true);
}

fn slide(d: &mut Desk, k: u16, x: i32) {
    let (_, p) = layout(d.win, d.bar);
    let (x0, w) = (p.x + d.bar / 4, p.w - d.bar / 2);
    let knob = d.small.val() * 2 / 3;
    let pos = ((x - (x0 + knob) as i32).max(0) as usize * 1000 / (w - 2 * knob).max(1)).min(1000);
    if k == ZOOM_K {
        let z = (100 + pos * (camera::ZOOM_MAX as usize - 100) / 1000) as u16;
        // Snap to whole steps of 0.1x.
        let z = (z + 5) / 10 * 10;
        if z != camera::zoom() {
            camera::ZOOM.store(z, Ordering::Relaxed);
            draw_panel_only(d);
        }
        return;
    }
    let mut a = crate::camsmart::shown();
    let signed = ((pos as i32 + 5) / 10 - 50) as i8;
    match k {
        0 => {
            a.auto_exp = false;
            a.exposure = ((pos + 5) / 10) as u8;
        }
        1 => a.brightness = signed,
        2 => a.contrast = signed,
        _ => a.saturation = signed,
    }
    if a != crate::camsmart::shown() {
        crate::camsmart::set_by_hand(a);
        draw_panel_only(d);
    }
}

/// The finger lifted on `code`.
pub(super) fn up(d: &mut Desk, code: u16, slot: usize) {
    if code == VIEW {
        let mut f = FINGERS.lock();
        f[slot.min(15)] = None;
        let left = f.iter().flatten().count();
        if left < 2 {
            *PINCH.lock() = None;
        }
        // A tap (no pinch) on the back camera's picture: focus again.
        if left == 0 && !PINCHED.swap(false, Ordering::Relaxed) && camera::SOURCE.load(Ordering::Relaxed) == 2 {
            crate::println!("camera app: tap to focus");
            camera::REFOCUS.store(true, Ordering::SeqCst);
        }
        return;
    }
    SLIDE_PICK.store(u16::MAX, Ordering::Relaxed);
    crate::println!("camera app: tap {code}");
    let mut a = crate::camsmart::shown();
    match code {
        PHOTO | VIDEO_TAB => {
            if camera::recording_secs().is_none() {
                VIDEO.store(code == VIDEO_TAB, Ordering::Relaxed);
            }
        }
        SHUTTER => {
            if camera::photo_countdown().is_some() {
                camera::cancel_photo();
            } else if camera::recording_secs().is_some() {
                camera::stop_recording();
            } else if VIDEO.load(Ordering::Relaxed) && camera::SOURCE.load(Ordering::Relaxed) != 1 && camera::app_error().is_none() {
                if camera::video_saving() {
                    notify(Some(1), "Camera", "Still saving the last video.");
                } else if !camera::live_running() {
                    notify(Some(1), "Camera", "The camera is still starting.");
                } else {
                    camera::start_recording();
                }
            } else if camera::SOURCE.load(Ordering::Relaxed) == 1 {
                notify(Some(1), "Camera", "Photos and videos come from the front or back camera. Switch to Front or Back first.");
            } else if camera::app_error().is_some() {
                notify(Some(1), "Camera", "The camera isn't working. Try Again in the viewfinder first.");
            } else {
                let delay = [0, 3000, 10_000][TIMER.load(Ordering::Relaxed).min(2) as usize];
                if PREVIEW.load(Ordering::Relaxed) {
                    camera::take_photo(delay);
                } else {
                    // Preview off: the camera starts just for this photo (exposure needs
                    // a moment to settle) and stops after.
                    JUST_FOR_PHOTO.store(true, Ordering::Relaxed);
                    camera::take_photo(delay.max(1500));
                    ensure_live();
                }
            }
        }
        GALLERY => {
            let _ = crate::sched::spawn(|| open_tile(GALLERY_TILE));
            return;
        }
        SWITCH => switch_to(d, if camera::SOURCE.load(Ordering::Relaxed) == 0 { 2 } else { 0 }),
        c if (CAMERA_SEG..CAMERA_SEG + 3).contains(&c) => switch_to(d, (c - CAMERA_SEG) as u8),
        c if (PAGE_SEG..PAGE_SEG + 2).contains(&c) => PAGE.store((c - PAGE_SEG) as u8, Ordering::Relaxed),
        c if (TIMER_SEG..TIMER_SEG + 3).contains(&c) => TIMER.store((c - TIMER_SEG) as u8, Ordering::Relaxed),
        c if (AF_SEG..AF_SEG + 2).contains(&c) => {
            let lock = c == AF_SEG + 1;
            camera::AF_LOCK.store(lock, Ordering::SeqCst);
            crate::println!("camera app: focus {}", if lock { "locked" } else { "auto" });
        }
        AF_NOW => camera::REFOCUS.store(true, Ordering::SeqCst),
        AUTO => {
            a.auto_exp = !a.auto_exp;
            crate::camsmart::set_by_hand(a);
        }
        c if (WB_SEG..WB_SEG + 4).contains(&c) => {
            a.wb = (c - WB_SEG) as u8;
            crate::camsmart::set_by_hand(a);
        }
        RESET => {
            crate::camsmart::reset();
            camera::ZOOM.store(100, Ordering::Relaxed);
        }
        ENHANCE_BTN => {
            let on = !camera::ENHANCE.load(Ordering::Relaxed);
            camera::ENHANCE.store(on, Ordering::Relaxed);
        }
        SMART_BTN => crate::camsmart::set_on(!crate::camsmart::on()),
        SUGGEST_USE => crate::camsmart::accept(),
        SUGGEST_NO => crate::camsmart::decline(),
        PREVIEW_BTN => {
            let on = !PREVIEW.load(Ordering::Relaxed);
            PREVIEW.store(on, Ordering::Relaxed);
            if !on {
                camera::cancel_photo();
                JUST_FOR_PHOTO.store(false, Ordering::Relaxed);
                camera::stop_live();
            }
            return draw(d);
        }
        RETRY => {
            camera::clear_app_error();
            return draw(d);
        }
        _ => {}
    }
    draw_panel_only(d);
}

/// Show camera `s` (0 front, 1 infrared, 2 back): the running one stops, the tick starts the other.
fn switch_to(d: &mut Desk, s: u8) {
    let was = camera::SOURCE.swap(s, Ordering::SeqCst);
    crate::println!("camera app: switch {} -> {} (live {})", was, s, camera::live_running());
    if was != s {
        camera::cancel_photo();
        camera::stop_recording();
        camera::clear_app_error();
        camera::stop_live();
        // The last camera's picture goes now (it draws no more once SOURCE changed).
        clear_view(d);
    }
}

/// "Forget What It Learnt" in the Camera menu.
pub(super) fn ask_forget() {
    let n = crate::camsmart::taken();
    if let Some(d) = DESK.lock().as_mut() {
        ask_in(d, "Forget what the camera has learnt?", &format!("It starts again from nothing (now: {n} photos and videos). Your photos stay."), "Forget", || {
            crate::camsmart::forget();
            notify(Some(1), "Camera", "The camera starts learning again.");
        });
    }
}

/// The app is going away (another screen): nothing to keep.
pub(super) fn leave() {
    camera::cancel_photo();
    camera::stop_recording();
    PAGE.store(0, Ordering::Relaxed);
    PREVIEW.store(true, Ordering::Relaxed);
    JUST_FOR_PHOTO.store(false, Ordering::Relaxed);
    crate::camsmart::leave();
    camera::SOURCE.store(0, Ordering::Relaxed);
}
