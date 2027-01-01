//! Windows left floating behind the app in front, and full-screen windows whose
//! menu bar and title bar come back when a finger touches the top edge.
//!
//! Only the app in front is live: the windows behind it are pictures of how they
//! were left (grey lights, like an inactive macOS window). Tapping one brings its
//! app to the front.

use super::*;

/// Most windows kept floating behind the front one (each is a full-size picture).
const MAX_BACK: usize = 6;

/// Windows behind the front one, back to front: app (`TILES` index), frame, picture.
static BACK: Mutex<Vec<(usize, Rect, Vec<u32>)>> = Mutex::new(Vec::new());

/// The app in front fills the whole screen (no menu bar, no dock).
static FULL: AtomicBool = AtomicBool::new(false);
/// Full screen with the menu bar and title bar slid down; the picture they cover.
static REVEAL: Mutex<Option<Vec<u32>>> = Mutex::new(None);
static REVEAL_GEN: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
const REVEAL_FOR_MS: u64 = 4000;

pub(super) fn full() -> bool {
    FULL.load(Ordering::Relaxed)
}

pub(super) fn revealed() -> bool {
    REVEAL.lock().is_some()
}

/// The menu bar is on screen (not hidden by a full-screen app).
pub(super) fn bar_shown() -> bool {
    !full() || revealed()
}

pub(super) fn set_full(on: bool) {
    FULL.store(on, Ordering::Relaxed);
    *REVEAL.lock() = None;
}

/// App `tile` left the front: keep its window floating (if it was a window on the
/// wallpaper, not maximised or in Split View).
pub(super) fn push(d: &Desk, tile: usize) {
    remove(tile);
    let f = d.frame;
    if f.w >= d.w || f.w == 0 || split_other(tile).is_some() || !is_running(tile) {
        return;
    }
    super::settle_menu_fade();
    // A menu, banner or Spotlight still on screen: what it covers goes back first
    // (only in the back buffer; the screen is drawn again next).
    if let Some((r, px, _)) = d.under.as_ref() {
        framebuffer::with_console(|c| {
            let was = c.set_over(true);
            c.write_rect(r.x, r.y, r.w, r.h, px, false);
            c.set_over(was);
        });
    }
    // The window as it is beneath the dock's island too.
    let Some(pic) = framebuffer::with_console(|c| c.grab_lower(f.x, f.y, f.w, f.h)) else { return };
    let mut b = BACK.lock();
    if b.len() >= MAX_BACK {
        b.remove(0);
    }
    b.push((tile, f, pic));
}

pub(super) fn remove(tile: usize) {
    BACK.lock().retain(|b| b.0 != tile);
}

/// Show Desktop (Win+D) and screen turns: nothing floats any more.
pub(super) fn clear() {
    BACK.lock().clear();
}

/// The app of the window just behind the front one (it comes forward when the
/// front window closes or minimises).
pub(super) fn top_tile(except: Option<usize>) -> Option<usize> {
    BACK.lock().iter().rev().map(|b| b.0).find(|&t| Some(t) != except && is_running(t))
}

/// The frame of the window in front of the others (for opening the next one offset).
pub(super) fn top_frame() -> Option<Rect> {
    BACK.lock().last().map(|b| b.1)
}

/// Draw the floating windows (back to front) on the wallpaper.
pub(super) fn draw_back(d: &Desk) {
    let b = BACK.lock();
    let front = current_tile();
    let r = d.bar / 3;
    for (tile, f, pic) in b.iter() {
        if Some(*tile) == front || f.y + f.h > d.h || f.x + f.w > d.w {
            continue;
        }
        window_shadow(d, *f, r);
        framebuffer::with_console(|c| c.put_window(pic, f.w, f.h, f.x as i32, f.y as i32, (f.x, f.y, f.x + f.w, f.y + f.h), r));
        // Grey lights: not the window in front.
        let lr = (d.tb / 4).max(7);
        let gap = lr * 4 + lr / 2;
        let cy = f.y + d.tb / 2;
        let x0 = f.x + d.tb * 3 / 4 + lr;
        for k in 0..3 {
            let cx = x0 + k * gap;
            let grey = if crate::lightlook::ON.load(Ordering::Relaxed) { Color(0xBC, 0xC1, 0xCD) } else { Color(0x5A, 0x5D, 0x66) };
            aa_round_own(cx - lr, cy - lr, 2 * lr, 2 * lr, lr, grey, TITLE_BG);
        }
    }
}

/// The floating window under (x, y), topmost first.
pub(super) fn hit(x: i32, y: i32) -> Option<usize> {
    let front = current_tile();
    BACK.lock().iter().rev().find(|(t, f, _)| Some(*t) != front && f.contains(x, y)).map(|b| b.0)
}

/// Full screen: slide the menu bar and the title bar (three lights) down.
pub(super) fn reveal(d: &mut Desk) {
    if !full() || revealed() {
        return;
    }
    let h = d.top + d.tb;
    let Some(under) = framebuffer::with_console(|c| c.grab(0, 0, d.sw, h + 6)) else { return };
    *REVEAL.lock() = Some(under);
    let was = framebuffer::with_console(|c| c.set_hidden(true)).unwrap_or(false);
    draw_menu_bar(d);
    draw_bars_title(d);
    framebuffer::with_console(|c| {
        // A thin shadow under the bars.
        for k in 0..6usize {
            let a = (6 - k) as u32 * 14;
            let px = c.grab(0, h + k, d.sw, 1);
            let dark: Vec<u32> = px.iter().map(|&p| {
                let ch = |s: u32| ((p >> s & 0xFF) * (256 - a) / 256) << s;
                ch(0) | ch(8) | ch(16)
            }).collect();
            c.put_part(&dark, d.sw, 0, h + k, 0, h + k, d.sw, h + k + 1);
        }
        c.set_hidden(was);
        c.show_rect(0, 0, d.sw, h + 6);
    });
    // They slide away again after a while without a touch on them.
    touched();
}

/// Full screen again: the app's picture goes back over the bars.
pub(super) fn hide(d: &mut Desk) {
    let Some(under) = REVEAL.lock().take() else { return };
    let h = under.len() / d.sw.max(1);
    d.app_hits.retain(|(_, t)| !matches!(t, Target::WinClose | Target::WinMin | Target::WinZoom | Target::WinDrag | Target::WinResize(_)));
    d.bar_hits.retain(|(_, t)| in_menu(t));
    framebuffer::with_console(|c| {
        c.put_part(&under, d.sw, 0, 0, 0, 0, d.sw, h);
        c.show_rect(0, 0, d.sw, h);
    });    // That picture is from when the bars came down: the program may have drawn since.
    if view() == View::Win {
        super::winapp::repaint_soon();
    }
}

/// A touch kept the bars: start their timer again.
pub(super) fn touched() {
    let n = REVEAL_GEN.fetch_add(1, Ordering::Relaxed) + 1;
    let _ = crate::sched::spawn(move || {
        crate::sched::sleep_ms(REVEAL_FOR_MS);
        let mut g = DESK.lock();
        if let Some(d) = g.as_mut() {
            if REVEAL_GEN.load(Ordering::Relaxed) == n && d.panel.is_none() && d.pressed.iter().all(|p| p.is_none()) {
                // The pointer resting on the bars keeps them (it needs the buttons).
                let on_bars = framebuffer::with_console(|c| c.pointer_at()).flatten().is_some_and(|(_, y)| y < d.top + d.tb);
                if on_bars {
                    drop(g);
                    touched();
                    return;
                }
                hide(d);
            }
        }
    });
}

/// The title bar where it shows: under the slid-down menu bar in full screen.
fn draw_bars_title(d: &mut Desk) {
    let real = d.frame;
    d.frame = Rect { x: 0, y: d.top, w: d.sw, h: d.tb + d.bar };
    draw_title_bar(d, view());
    d.frame = real;
    // A full-screen window isn't dragged, but its bar keeps the WinDrag hit: a
    // double tap or double click on it restores the window.
}

/// A light pressed or let go: draw the title bar again where it is.
pub(super) fn draw_title(d: &mut Desk) {
    if !full() {
        draw_title_bar(d, view());
    } else if revealed() {
        draw_bars_title(d);
        framebuffer::with_console(|c| c.show_rect(0, d.top, d.sw, d.tb));
    }
}

/// The floating windows behind the front one, back to front (app, frame), for `uistate`.
pub(super) fn frames() -> Vec<(usize, Rect)> {
    let front = current_tile();
    BACK.lock().iter().filter(|b| Some(b.0) != front).map(|b| (b.0, b.1)).collect()
}
