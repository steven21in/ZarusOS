//! Picture in picture: Video's film in a small window over every other app.
//!
//! The film's program (videoapp.rs) goes on as before, in a window of this size; what it
//! presents lies over whatever the screen shows (`Console::set_pip`), so no app has to
//! know. A finger drags it and it comes to rest at the nearer side, two fingers (or the
//! wheel) make it larger or smaller, and a tap goes to the program, which shows its buttons.
//! It is out of sight while a menu or a question is open over it, and on the lock screen.

use super::*;
use crate::user::applink::{self, Event};
use crate::user::gui;
use core::sync::atomic::{AtomicI32, AtomicU64};

/// The parts of the screen's width it may take, in hundredths; and at first.
const LEAST: i32 = 16;
const MOST: i32 = 55;
static PART: AtomicI32 = AtomicI32::new(27);

static ON: AtomicBool = AtomicBool::new(false);
/// Something else is over it now.
static HIDDEN: AtomicBool = AtomicBool::new(false);
/// Where it is, or is to be as soon as the program has drawn it in that size.
static AT: Mutex<Place> = Mutex::new(Place { x: 0, y: 0, w: 0, h: 0 });
/// Where it may be: from x0, y0 up to x1, y1.
static ROOM: Mutex<(i32, i32, i32, i32)> = Mutex::new((0, 0, 0, 0));
/// The room it was put in last.
static ROOM_WAS: Mutex<(i32, i32, i32, i32)> = Mutex::new((0, 0, 0, 0));
/// When the program was asked for a picture last.
static ASKED: AtomicU64 = AtomicU64::new(0);
static HAND: Mutex<Hand> = Mutex::new(Hand { fingers: [None; 2], moved: false, start: (0, 0), grip: None, speed: 0.0, then: 0 });
/// Each way to a side has a number: a new touch ends it.
static WAY: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, PartialEq, Debug)]
struct Place {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

struct Hand {
    /// Slot and place.
    fingers: [Option<(usize, i32, i32)>; 2],
    moved: bool,
    start: (i32, i32),
    /// Two fingers: how far apart they were, and the width then.
    grip: Option<(f32, i32)>,
    /// Sideways, pixels a second.
    speed: f32,
    then: u64,
}

pub(crate) fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Is it on the screen now (then nothing may be laid over the console by the GPU)?
pub fn shown() -> bool {
    on() && !HIDDEN.load(Ordering::Relaxed)
}

fn win() -> &'static progwin::ProgWin {
    &videoapp::WIN
}

/// The film's height for a width of `w`.
fn high(w: i32) -> i32 {
    let l = win().line("picture ");
    let mut p = l.split(' ').filter_map(|v| v.parse::<i32>().ok());
    let (fw, fh) = (p.next().unwrap_or(16).max(1), p.next().unwrap_or(9).max(1));
    // (A tall film isn't higher than it would be wide.)
    (w * fh / fw).clamp(w / 4, w * 5 / 4)
}

/// Measure where it may be. False: the desktop is busy.
fn measure() -> bool {
    let Some(g) = DESK.try_lock() else { return false };
    let Some(d) = g.as_ref() else { return false };
    let edge = (d.bar / 3) as i32;
    let top = if floating::full() { 0 } else { d.top as i32 };
    // Above the dock, or the on-screen keyboard.
    let low = ui::keyboard_top().map_or(d.h, |t| t.min(d.h)) as i32;
    *ROOM.lock() = (edge, top + edge, d.w as i32 - edge, low - edge);
    true
}

fn inside(p: Place) -> Place {
    let r = *ROOM.lock();
    Place { x: p.x.clamp(r.0, (r.2 - p.w).max(r.0)), y: p.y.clamp(r.1, (r.3 - p.h).max(r.1)), ..p }
}

/// Ask the program for a picture of this size.
fn ask(p: Place) {
    ASKED.store(time::uptime_ms(), Ordering::Relaxed);
    win().link.push(Event { kind: applink::EV_SIZE, x: p.w, y: p.h, ..Default::default() });
}

/// The program's button or menu: into the small window (1), back to the app (2), or gone (0).
pub(crate) fn set(what: u64) {
    // (On a thread of its own: the program goes on meanwhile.)
    let _ = crate::sched::spawn(move || match what {
        1 => start(),
        2 => show(View::Video),
        _ => end(),
    });
}

fn start() {
    if on() || view() != View::Video {
        return;
    }
    while !measure() {
        crate::sched::sleep_ms(5);
    }
    videoapp::no_full();
    // The app that was behind comes to the front, as when its window is minimised.
    minimise_front();
    let r = *ROOM.lock();
    *ROOM_WAS.lock() = r;
    let mut w = (r.2 - r.0) * PART.load(Ordering::Relaxed) / 100;
    if high(w) > r.3 - r.1 {
        w = w * (r.3 - r.1) / high(w);
    }
    let old = *AT.lock();
    // (Where it was the last time, or at the lower right.)
    let at = if old.w > 0 { old } else { Place { x: r.2, y: r.3, w, h: 0 } };
    let p = inside(Place { x: at.x, y: at.y, w, h: high(w) });
    *AT.lock() = p;
    HIDDEN.store(false, Ordering::Relaxed);
    ON.store(true, Ordering::Relaxed);
    win().forget_size();
    win().link.push(Event { kind: applink::EV_COMMAND, a: applink::PIP, b: 1, ..Default::default() });
    ask(p);
    crate::println!("[video] picture in picture, {} x {}", p.w, p.h);
}

/// Off the screen; the program stays as it is.
pub(crate) fn end() {
    if !ON.swap(false, Ordering::Relaxed) {
        return;
    }
    WAY.fetch_add(1, Ordering::Relaxed);
    framebuffer::with_console(|c| c.set_pip(None));
    win().link.push(Event { kind: applink::EV_COMMAND, a: applink::PIP, b: 0, ..Default::default() });
}

/// The program drew part (x, y, w, h) of its picture, `size` large. True: it is shown.
pub(super) fn present(id: u64, size: (usize, usize), x: usize, y: usize, w: usize, h: usize) -> bool {
    let p = *AT.lock();
    if (p.w as usize, p.h as usize) != size {
        return false; // (another size is on its way)
    }
    let swap = progwin::swapped();
    let same = framebuffer::with_console(|c| c.pip()).flatten().is_some_and(|r| (r.2, r.3) == size);
    let (px, py, pw, ph) = if same { (x, y, w, h) } else { (0, 0, size.0, size.1) };
    let Some(mut part) = gui::own_part(id, px, py, pw, ph) else { return false };
    if swap {
        part.iter_mut().for_each(|v| *v = progwin::turned(*v));
    }
    framebuffer::with_console(|c| {
        if same {
            c.pip_part(&part, px, py, pw, ph);
        } else {
            c.set_pip(Some((p.x.max(0) as usize, p.y.max(0) as usize, pw, ph, part, (pw / 28).max(6))));
            c.hide_pip(HIDDEN.load(Ordering::Relaxed));
        }
    });
    true
}

fn put(p: Place) {
    *AT.lock() = p;
    framebuffer::with_console(|c| c.move_pip(p.x.max(0) as usize, p.y.max(0) as usize));
}

/// About thirty times a second: out of the way of menus, the lock screen and the keyboard.
pub(super) fn look_after() {
    if !on() {
        return;
    }
    if view() == View::Video {
        end(); // (its window is back)
        return;
    }
    let p = *AT.lock();
    let over = {
        let Some(g) = DESK.try_lock() else { return };
        let Some(d) = g.as_ref() else { return };
        let menu = d.panel.is_some_and(|m| {
            let m = (m.x as i32, m.y as i32, (m.x + m.w) as i32, (m.y + m.h) as i32);
            m.0 < p.x + p.w && p.x < m.2 && m.1 < p.y + p.h && p.y < m.3
        });
        view() == View::Lock || menu || d.mag.is_some() || asking_permission()
    };
    if HIDDEN.swap(over, Ordering::Relaxed) != over {
        framebuffer::with_console(|c| c.hide_pip(over));
    }
    if over || HAND.lock().fingers.iter().any(Option::is_some) || !measure() {
        return;
    }
    // The room changed: the keyboard came, or the screen was turned.
    let room = *ROOM.lock();
    let was = core::mem::replace(&mut *ROOM_WAS.lock(), room);
    if was != room {
        let mut q = p;
        q.w = q.w.min(room.2 - room.0);
        q.h = high(q.w);
        if q.x + q.w / 2 > (was.0 + was.2) / 2 {
            q.x = room.2; // (it stays at its side)
        }
        q = inside(q);
        if (q.w, q.h) != (p.w, p.h) {
            *AT.lock() = q;
            ask(q);
        } else if q != p {
            glide(q);
        }
    }
    let late = time::uptime_ms() > ASKED.load(Ordering::Relaxed) + 400;
    if late && framebuffer::with_console(|c| c.pip()).flatten().is_none() {
        ask(p); // (the screen was turned: it was taken off)
    }
}

/// To `to`, quickly at first.
fn glide(to: Place) {
    let from = *AT.lock();
    let way = WAY.fetch_add(1, Ordering::Relaxed) + 1;
    let _ = crate::sched::spawn(move || {
        const MS: u64 = 240;
        let start = time::uptime_ms();
        loop {
            crate::sched::sleep_ms(12);
            if WAY.load(Ordering::Relaxed) != way || !on() {
                return;
            }
            let t = ((time::uptime_ms() - start) as f32 / MS as f32).min(1.0);
            let e = 1.0 - (1.0 - t) * (1.0 - t) * (1.0 - t);
            let at = |a: i32, b: i32| a + ((b - a) as f32 * e) as i32;
            put(Place { x: at(from.x, to.x), y: at(from.y, to.y), ..to });
            if t >= 1.0 {
                return;
            }
        }
    });
}

/// Another width, around (x, y) of the screen.
fn resize(w: i32, x: i32, y: i32) {
    let r = *ROOM.lock();
    let all = r.2 - r.0;
    let mut w = w.clamp(all * LEAST / 100, all * MOST / 100);
    if high(w) > r.3 - r.1 {
        w = w * (r.3 - r.1) / high(w);
    }
    let p = *AT.lock();
    // (Four pixels at least: each size is a new picture.)
    if (w - p.w).abs() < 4 {
        return;
    }
    let h = high(w);
    let q = inside(Place { x: x - (x - p.x) * w / p.w.max(1), y: y - (y - p.y) * h / p.h.max(1), w, h });
    *AT.lock() = q;
    PART.store(w * 100 / all.max(1), Ordering::Relaxed);
    ask(q);
}

fn on_it(x: i32, y: i32) -> bool {
    let p = *AT.lock();
    shown() && x >= p.x && y >= p.y && x < p.x + p.w && y < p.y + p.h
}

/// The wheel over it: larger and smaller.
pub(super) fn wheel(x: i32, y: i32, steps: i32) -> bool {
    if !on_it(x, y) {
        return false;
    }
    let w = AT.lock().w;
    resize(w - steps * (w / 12).max(8), x, y);
    true
}

/// The pointer rests on it: nothing beneath is meant.
pub(super) fn under_pointer(x: i32, y: i32) -> bool {
    on_it(x, y)
}

fn apart(f: &[Option<(usize, i32, i32)>; 2]) -> Option<(f32, i32, i32)> {
    let (a, b) = (f[0]?, f[1]?);
    let (dx, dy) = ((a.1 - b.1) as f32, (a.2 - b.2) as f32);
    Some((crate::floats::sqrt(dx * dx + dy * dy).max(1.0), (a.1 + b.1) / 2, (a.2 + b.2) / 2))
}

/// True: the finger is its own.
pub(super) fn touch(event: TouchEvent) -> bool {
    if !on() {
        return false;
    }
    let mut hand = HAND.lock();
    match event {
        TouchEvent::Down { slot, x, y } => {
            let Some(k) = hand.fingers.iter().position(Option::is_none).filter(|_| on_it(x, y)) else { return false };
            WAY.fetch_add(1, Ordering::Relaxed);
            let first = hand.fingers.iter().all(Option::is_none);
            hand.fingers[k] = Some((slot, x, y));
            if first {
                (hand.moved, hand.start, hand.speed, hand.then) = (false, (x, y), 0.0, time::uptime_ms());
            }
            hand.grip = apart(&hand.fingers).map(|a| (a.0, AT.lock().w));
            hand.moved |= hand.grip.is_some();
            true
        }
        TouchEvent::Move { slot, x, y } => {
            let Some(k) = hand.fingers.iter().position(|f| f.is_some_and(|f| f.0 == slot)) else { return false };
            let (_, ox, oy) = hand.fingers[k].unwrap_or((slot, x, y));
            if !hand.moved && (x - hand.start.0).abs() + (y - hand.start.1).abs() < 16 {
                return true;
            }
            hand.moved = true;
            hand.fingers[k] = Some((slot, x, y));
            if let Some((was, w)) = hand.grip {
                if let Some((now, mx, my)) = apart(&hand.fingers) {
                    resize((w as f32 * now / was) as i32, mx, my);
                }
                return true;
            }
            let now = time::uptime_ms();
            let dt = now.saturating_sub(hand.then).max(1) as f32 / 1000.0;
            hand.speed = hand.speed * 0.6 + (x - ox) as f32 / dt * 0.4;
            hand.then = now;
            let p = *AT.lock();
            put(inside(Place { x: p.x + x - ox, y: p.y + y - oy, ..p }));
            true
        }
        TouchEvent::Up { slot } => {
            let Some(k) = hand.fingers.iter().position(|f| f.is_some_and(|f| f.0 == slot)) else { return false };
            let was = hand.fingers[k].take();
            hand.grip = None;
            if hand.fingers.iter().any(Option::is_some) {
                return true;
            }
            let p = *AT.lock();
            if !hand.moved {
                if let Some((_, x, y)) = was {
                    let e = Event { slot: slot as u32, x: x - p.x, y: y - p.y, ..Default::default() };
                    win().link.push(Event { kind: applink::EV_DOWN, ..e });
                    win().link.push(Event { kind: applink::EV_UP, ..e });
                }
                return true;
            }
            // To the side it is nearer to, or was thrown at.
            let r = *ROOM.lock();
            let fast = if time::uptime_ms().saturating_sub(hand.then) < 60 { hand.speed } else { 0.0 };
            let mid = p.x + p.w / 2 + (fast * 0.25) as i32;
            glide(inside(Place { x: if mid * 2 > r.0 + r.2 { r.2 } else { r.0 }, ..p }));
            true
        }
        #[allow(unreachable_patterns)]
        _ => false,
    }
}

/// For the UI tests: where it is.
pub(super) fn place() -> Option<Rect> {
    let p = *AT.lock();
    shown().then_some(Rect { x: p.x.max(0) as usize, y: p.y.max(0) as usize, w: p.w.max(0) as usize, h: p.h.max(0) as usize })
}
