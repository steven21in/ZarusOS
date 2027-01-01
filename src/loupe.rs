//! The magnifier (after Android's `Magnifier` widget, frameworks/base/core/java/android/
//! widget/Magnifier.java, Apache-2.0, see NOTICE): a finger held still for a moment on
//! text (the Text Editor, the Terminal) brings up a loupe above it showing what is under
//! the finger at twice the size, which follows the finger until it lifts. The touch
//! still reaches the app as usual, so placing the text cursor exactly is easier.
//! Shell: `loupe X Y` shows it at a point, `loupe off` hides it, `loupe on|never`.

use crate::framebuffer::{self, Color};
use crate::time;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use spin::Mutex;

/// The magnifier may appear (`loupe never` turns it off).
pub static ENABLED: AtomicBool = AtomicBool::new(true);
/// Counts the presses, so a press's timer knows whether it is still the current one.
static PRESS: AtomicU32 = AtomicU32::new(0);
/// Magnification.
const ZOOM: usize = 2;

struct Held {
    slot: usize,
    press: u32,
    start: (i32, i32),
    at: (i32, i32),
    on: bool,
}

static HELD: Mutex<Option<Held>> = Mutex::new(None);
/// The loupe on screen: where (x, y, w, h), and what was under it.
static SHOWN: Mutex<Option<(usize, usize, usize, usize, Vec<u32>)>> = Mutex::new(None);

/// A finger went down; `text`: on text where a magnifier helps.
pub fn down(slot: usize, x: i32, y: i32, text: bool) {
    if !text || !ENABLED.load(Ordering::Relaxed) || HELD.lock().is_some() {
        return;
    }
    let press = PRESS.fetch_add(1, Ordering::SeqCst) + 1;
    *HELD.lock() = Some(Held { slot, press, start: (x, y), at: (x, y), on: false });
    let _ = crate::sched::spawn(move || {
        crate::sched::sleep_ms(crate::gesture::LONG_PRESS_MS);
        let at = {
            let mut g = HELD.lock();
            let Some(h) = g.as_mut().filter(|h| h.press == press) else { return };
            let slop = crate::gesture::touch_slop();
            if (h.at.0 - h.start.0).abs() > slop || (h.at.1 - h.start.1).abs() > slop {
                *g = None; // it was a scroll or a drag, not a hold
                return;
            }
            h.on = true;
            h.at
        };
        show(at.0, at.1);
    });
}

pub fn moved(slot: usize, x: i32, y: i32) {
    let on = {
        let mut g = HELD.lock();
        let Some(h) = g.as_mut().filter(|h| h.slot == slot) else { return };
        h.at = (x, y);
        h.on
    };
    if on {
        show(x, y);
    }
}

pub fn up(slot: usize) {
    let mine = HELD.lock().as_ref().is_some_and(|h| h.slot == slot);
    if mine {
        *HELD.lock() = None;
        hide();
    }
}

/// Show the loupe for the point (x, y): above the finger (below it near the top).
pub fn show(x: i32, y: i32) {
    let Some((sw, sh)) = framebuffer::with_console(|c| (c.width(), c.height())) else { return };
    let w = (sw / 5).clamp(160, 400);
    let h = w / 2;
    let gap = (crate::gesture::px_per_mm() * 8.0) as usize;
    let (x, y) = (x.max(0) as usize, y.max(0) as usize);
    let lx = x.saturating_sub(w / 2).min(sw.saturating_sub(w));
    let ly = if y >= h + gap { y - h - gap } else { (y + gap).min(sh.saturating_sub(h)) };
    // What is under the finger (the old loupe put back first, so it isn't in it).
    let (srw, srh) = (w / ZOOM, h / ZOOM);
    let sx = x.saturating_sub(srw / 2).min(sw.saturating_sub(srw));
    let sy = y.saturating_sub(srh / 2).min(sh.saturating_sub(srh));
    framebuffer::with_console(|c| {
        let was_over = c.set_over(true);
        let was_hidden = c.set_hidden(true);
        let old = SHOWN.lock().take();
        if let Some((ox, oy, ow, oh, under)) = old.as_ref() {
            c.put_part(under, *ow, *ox, *oy, *ox, *oy, ox + ow, oy + oh);
        }
        let src = c.grab_all(sx, sy, srw, srh);
        let under = c.grab_all(lx, ly, w, h);
        let mut big = Vec::with_capacity(w * h);
        for py in 0..h {
            let row = (py / ZOOM).min(srh - 1) * srw;
            for px in 0..w {
                big.push(src[row + (px / ZOOM).min(srw - 1)]);
            }
        }
        c.put_part(&big, w, lx, ly, lx, ly, lx + w, ly + h);
        // A frame round it.
        let edge = Color(0x8C, 0x96, 0xA8);
        let t = 3;
        c.fill_rect(lx, ly, w, t, edge);
        c.fill_rect(lx, ly + h - t, w, t, edge);
        c.fill_rect(lx, ly, t, h, edge);
        c.fill_rect(lx + w - t, ly, t, h, edge);
        *SHOWN.lock() = Some((lx, ly, w, h, under));
        c.set_hidden(was_hidden);
        c.set_over(was_over);
        if let Some((ox, oy, ow, oh, _)) = old {
            c.show_rect_always(ox, oy, ow, oh);
        }
        c.show_rect_always(lx, ly, w, h);
    });
    let _ = time::uptime_ms();
}

/// Take the loupe away.
pub fn hide() {
    let Some((x, y, w, h, under)) = SHOWN.lock().take() else { return };
    framebuffer::with_console(|c| {
        let was = c.set_over(true);
        c.put_part(&under, w, x, y, x, y, x + w, y + h);
        c.set_over(was);
        c.show_rect_always(x, y, w, h);
    });
}

/// Shown now (for tests).
pub fn shown() -> bool {
    SHOWN.lock().is_some()
}
