//! The sliders and the meter of the Sound page. (The pill and Control Centre have theirs
//! in the kernel's src/levels.rs, which also does what the finger says.)

use super::*;
use crate::sound::{MIC_LEVEL, MUTED};
use crate::at_levels::{NOW, WHY_NOT};

/// Where each slider is; the index is in `Target::Level`.
static SPOTS: Mutex<[Rect; 5]> = Mutex::new([Rect { x: 0, y: 0, w: 0, h: 0 }; 5]);
pub(super) const PAGE_VOLUME: u8 = 2;
pub(super) const PAGE_MIC: u8 = 3;
/// Not a slider: how loud the microphone is now.
const METER: usize = 4;

const ICON_SPEAKER: usize = 30;
const ICON_MUTED: usize = 33;
pub(super) const ICON_MIC: usize = 32;
/// The volume above 100%, with the booster.
const LOUD: Color = Color(0xFF, 0x9F, 0x0A);
const BARS: usize = 22;

/// What of the volume is heard: 0 when muted.
fn heard() -> usize {
    if MUTED.load(Relaxed) != 0 { 0 } else { crate::sound::volume() as usize }
}

/// A Settings page is drawn anew: its sliders are put again by `place`.
pub(super) fn clear_page() {
    *SPOTS.lock() = [Rect { x: 0, y: 0, w: 0, h: 0 }; 5];
}

/// Put slider `k` in `r` and draw it.
pub(super) fn place(k: u8, r: Rect) {
    SPOTS.lock()[k as usize] = r;
    draw_thin(k);
}

pub(super) fn spot(k: u8) -> Rect {
    SPOTS.lock()[(k as usize).min(METER - 1)]
}

pub(super) fn page_icon(k: u8) -> usize {
    match k {
        PAGE_MIC => ICON_MIC,
        _ if MUTED.load(Relaxed) != 0 => ICON_MUTED,
        _ => ICON_SPEAKER,
    }
}

pub(super) fn listening() -> bool {
    crate::at_levels::LISTENING.load(Relaxed)
}

/// Why the last try didn't work.
pub(super) fn mic_error() -> String {
    WHY_NOT.lock().clone()
}

pub(super) fn place_meter(r: Rect) {
    SPOTS.lock()[METER] = r;
    draw_meter(r);
}

/// The meter alone, as it is now.
pub(super) fn follow_meter() {
    let r = SPOTS.lock()[METER];
    if r.w > 0 {
        draw_meter(r);
        framebuffer::with_console(|c| c.show_rect(r.x, r.y, r.w, r.h));
    }
}

pub(super) fn draw_thin(k: u8) {
    let r = SPOTS.lock()[k as usize];
    let (v, top) = if k == PAGE_MIC { (MIC_LEVEL.load(Relaxed).min(100) as usize, 100) } else { (heard(), crate::sound::loudest() as usize) };
    let track = (r.h / 7).max(3);
    let ty = r.y + (r.h - track) / 2;
    let kx = r.x + (r.w - r.h) * v / top;
    framebuffer::with_console(|c| c.fill_rect(r.x, r.y, r.w, r.h + 2, CELL_BG));
    aa_round(r.x, ty, r.w, track, track / 2, IOS_FILL, CELL_BG);
    if top > 100 {
        // Where 100% is.
        let (x, w, h) = (r.x + r.h / 2 + (r.w - r.h) * 100 / top, (r.h / 12).max(2), r.h / 2);
        framebuffer::with_console(|c| c.fill_rect(x - w / 2, r.y + (r.h - h) / 2, w, h, colors::DIM));
    }
    aa_round(r.x, ty, kx - r.x + r.h / 2, track, track / 2, if v > 100 { LOUD } else { accent() }, CELL_BG);
    knob(kx, r.y, r.h, CELL_BG);
}

fn draw_meter(r: Rect) {
    let lit = if listening() { NOW.load(Relaxed) as usize * BARS / 100 } else { 0 };
    let w = r.w / BARS;
    for k in 0..BARS {
        let c = match k {
            _ if k >= lit => IOS_FILL,
            _ if k >= BARS - 2 => Color(0xFF, 0x45, 0x3A),
            _ => Color(0x30, 0xD1, 0x58),
        };
        aa_round(r.x + k * w, r.y, w * 2 / 3, r.h, w / 5, c, CELL_BG);
    }
}
