//! Press and hold on a text field (the Terminal's command line, the Spotlight
//! search field): a small bar with Cut, Copy and Paste comes up above the finger,
//! as on an iPad.

use super::*;
use core::sync::atomic::AtomicU32;

struct Press {
    slot: usize,
    x: i32,
    y: i32,
    id: u32,
}
static PRESS: Mutex<Option<Press>> = Mutex::new(None);
static PRESS_ID: AtomicU32 = AtomicU32::new(0);

struct Pill {
    r: Rect,
    under: Vec<u32>,
    drawn: Vec<u32>,
    buttons: Vec<(Rect, u8)>,
    /// The finger that opened it (its lift is ours), and a button being pressed.
    opener: Option<usize>,
    pressed: Option<(usize, u8)>,
}
static PILL: Mutex<Option<Pill>> = Mutex::new(None);

const CUT: u8 = 0;
const COPY: u8 = 1;
const PASTE: u8 = 2;

/// Does a press here mean a text field?
fn text_field(x: i32, y: i32) -> bool {
    let Some(g) = DESK.try_lock() else { return false };
    let Some(d) = g.as_ref() else { return false };
    if let Some(p) = d.panel.filter(|_| d.menu == MENU_SPOTLIGHT) {
        return p.contains(x, y) && (y as usize) < p.y + d.bar * 3 / 2;
    }
    let above_keys = ui::keyboard_top().is_none_or(|t| (y as usize) < t);
    view() == View::Terminal && d.win.contains(x, y) && above_keys
}

fn hide() {
    let Some(p) = PILL.lock().take() else { return };
    framebuffer::with_console(|c| {
        if c.grab(p.r.x, p.r.y, p.r.w, p.r.h) == p.drawn {
            c.put_part(&p.under, p.r.w, p.r.x, p.r.y, p.r.x, p.r.y, p.r.x + p.r.w, p.r.y + p.r.h);
            c.show_rect(p.r.x, p.r.y, p.r.w, p.r.h);
        }
    });
}

fn show(x: i32, y: i32, opener: usize) {
    hide();
    let Some((bar, small, sw)) = DESK.lock().as_ref().map(|d| (d.bar, d.small, d.sw)) else { return };
    let names = ["Cut", "Copy", "Paste"];
    let pad = bar / 2;
    let tws: Vec<usize> = names.iter().map(|n| framebuffer::text_width(n, small, false)).collect();
    let w = tws.iter().sum::<usize>() + pad * 2 * names.len() + names.len() - 1;
    let h = bar * 4 / 5;
    let rx = (x as usize).saturating_sub(w / 2).min(sw.saturating_sub(w + 4));
    let ry = (y as usize).saturating_sub(h + bar);
    let r = Rect { x: rx, y: ry, w, h };
    let under = framebuffer::with_console(|c| c.grab(r.x, r.y, r.w, r.h)).unwrap_or_default();
    let bg = framebuffer::with_console(|c| c.decode(under.first().copied().unwrap_or(0))).unwrap_or(Color(0, 0, 0));
    let fill = Color(0x3A, 0x3C, 0x46);
    aa_round(r.x, r.y, r.w, r.h, h / 3, fill, bg);
    let mut buttons = Vec::new();
    let mut bx = r.x;
    for (k, n) in names.iter().enumerate() {
        let bw = tws[k] + pad * 2;
        framebuffer::with_console(|c| {
            c.draw_text_sized(bx + pad, r.y + (h - small.val()) / 2, n, colors::TEXT, fill, small, false);
            if k + 1 < names.len() {
                c.fill_rect(bx + bw, r.y + h / 5, 1, h * 3 / 5, Color(0x5A, 0x5C, 0x66));
            }
        });
        buttons.push((Rect { x: bx, y: r.y, w: bw, h }, k as u8));
        bx += bw + 1;
    }
    let drawn = framebuffer::with_console(|c| {
        c.show_rect(r.x, r.y, r.w, r.h);
        c.grab(r.x, r.y, r.w, r.h)
    })
    .unwrap_or_default();
    *PILL.lock() = Some(Pill { r, under, drawn, buttons, opener: Some(opener), pressed: None });
}

/// Touches go here first. True: taken.
pub(super) fn touch(event: TouchEvent) -> bool {
    match event {
        TouchEvent::Down { slot, x, y } => {
            {
                let mut g = PILL.lock();
                if let Some(p) = g.as_mut() {
                    if let Some(&(_, b)) = p.buttons.iter().find(|(r, _)| r.contains(x, y)) {
                        p.pressed = Some((slot, b));
                        return true;
                    }
                }
            }
            // Anywhere else: the bar goes, and the touch carries on as usual.
            hide();
            if text_field(x, y) {
                let id = PRESS_ID.fetch_add(1, Ordering::Relaxed) + 1;
                *PRESS.lock() = Some(Press { slot, x, y, id });
                crate::sched::spawn(move || {
                    crate::sched::sleep_ms(LONG_PRESS_MS);
                    let p = PRESS.lock().take_if(|p| p.id == id);
                    if let Some(p) = p {
                        show(p.x, p.y, p.slot);
                    }
                });
            }
            false
        }
        TouchEvent::Move { slot, x, y } => {
            let mut g = PRESS.lock();
            if g.as_ref().is_some_and(|p| p.slot == slot && ((p.x - x).abs() > 24 || (p.y - y).abs() > 24)) {
                *g = None;
            }
            drop(g);
            PILL.lock().as_ref().is_some_and(|p| p.opener == Some(slot) || p.pressed.is_some_and(|q| q.0 == slot))
        }
        TouchEvent::Up { slot } => {
            if PRESS.lock().as_ref().is_some_and(|p| p.slot == slot) {
                *PRESS.lock() = None;
            }
            let mut g = PILL.lock();
            let Some(p) = g.as_mut() else { return false };
            if p.opener == Some(slot) {
                p.opener = None;
                return true;
            }
            let Some((s, b)) = p.pressed else { return false };
            if s != slot {
                return false;
            }
            drop(g);
            hide();
            let _ = crate::sched::spawn(move || match b {
                CUT => clipui::copy(true),
                COPY => clipui::copy(false),
                PASTE => clipui::paste(),
                _ => {}
            });
            true
        }
    }
}
