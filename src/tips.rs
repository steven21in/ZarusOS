//! The name of the icon under the pointer, in a small pill beside it: the touchpad's (or
//! a mouse's) pointer rests on an icon and its name comes up, on the desktop, in the menu
//! bar, in Zarus OS's own windows and in programs that say what their icons are
//! (`gui`'s LzGuiTips, Draw's report). The dock names its icons itself, as it zooms them.
//!
//! `hover` only notes where the pointer is; `watch` runs while there is something to
//! wait for. It looks again and again at what is under the pointer, so a tip also goes
//! when the screen changes beneath a pointer that rests.

use super::*;

/// How long the pointer rests on an icon before its name shows, and how long when another
/// name was there just before (ms).
const REST_MS: u64 = 450;
const NEXT_MS: u64 = 80;
/// "Just before".
const JUST_MS: u64 = 500;
/// A name that was read long ago goes again.
const STAY_MS: u64 = 8000;
const LOOK_MS: u64 = 40;

/// Where the name goes.
#[derive(Clone, Copy, PartialEq)]
enum Side {
    Below,
    /// Right of this column (a rail of icons: below would cover the next one).
    Right(usize),
}

/// An icon with a name.
#[derive(Clone, PartialEq)]
struct Named {
    r: Rect,
    name: String,
    side: Side,
}

struct State {
    /// The pointer, and when it last moved.
    at: (i32, i32),
    moved: u64,
    /// What it is on, and since when.
    on: Option<Named>,
    since: u64,
    shown: bool,
    /// When a name last went away.
    gone: u64,
    /// Not again for this one (it was tapped, or its name read) until the pointer leaves it.
    done: bool,
    watching: bool,
}

static STATE: Mutex<State> = Mutex::new(State { at: (0, 0), moved: 0, on: None, since: 0, shown: false, gone: 0, done: false, watching: false });

/// The pointer moved to (x, y), no button held.
pub fn hover(x: i32, y: i32) {
    let mut s = STATE.lock();
    s.at = (x, y);
    s.moved = time::uptime_ms();
    if !core::mem::replace(&mut s.watching, true) {
        drop(s);
        crate::sched::spawn_named("Name tips", watch);
    }
}

/// A finger or button went down: the name goes at once.
pub fn hide() {
    let mut s = STATE.lock();
    s.done = true;
    take_away(&mut s);
}

/// The name on screen now (for tests).
pub(super) fn shown() -> Option<String> {
    let s = STATE.lock();
    s.on.as_ref().filter(|_| s.shown).map(|n| n.name.clone())
}

fn take_away(s: &mut State) {
    if core::mem::replace(&mut s.shown, false) {
        framebuffer::with_console(|c| c.set_tip(None));
        s.gone = time::uptime_ms();
    }
}

fn watch() {
    loop {
        if !look() {
            return;
        }
        crate::sched::sleep_ms(LOOK_MS);
    }
}

/// One look at what is under the pointer. False: nothing more to wait for.
fn look() -> bool {
    let at = STATE.lock().at;
    // (Never wait for the desktop's drawing: the next look is soon.)
    let (found, place) = match DESK.try_lock() {
        None => return true,
        Some(g) => {
            let found = g.as_ref().and_then(|d| find(d, at.0, at.1));
            let place = g.as_ref().zip(found.as_ref()).map(|(d, n)| place(d, n));
            (found, place)
        }
    };
    let now = time::uptime_ms();
    let mut s = STATE.lock();
    if s.at != at {
        return true; // it moved on meanwhile
    }
    if s.on != found {
        take_away(&mut s);
        (s.on, s.since, s.done) = (found, now, false);
    }
    let rested = now.saturating_sub(s.since);
    if s.on.is_none() || s.done {
        // The next move wakes the watch again.
        s.watching = now.saturating_sub(s.moved) < 300;
    } else if s.shown {
        if rested > STAY_MS {
            s.done = true;
            take_away(&mut s);
        }
    } else if rested >= if s.gone > 0 && s.since.saturating_sub(s.gone) < JUST_MS { NEXT_MS } else { REST_MS } {
        if let (Some(n), Some((x, y, h, size))) = (s.on.as_ref(), place) {
            framebuffer::with_console(|c| c.set_tip(Some((&n.name, x, y, h, size))));
            s.shown = true;
        }
    }
    s.watching
}

/// The pill's top left corner, its height and its letters' size.
fn place(d: &Desk, n: &Named) -> (usize, usize, usize, RasterHeight) {
    let (h, gap) = (d.small.val() + d.bar / 3, d.bar / 8);
    let w = framebuffer::tip_width(&n.name, h, d.small);
    let r = n.r;
    let (x, y) = match n.side {
        Side::Right(edge) => (edge + gap, (r.y + r.h / 2).saturating_sub(h / 2)),
        Side::Below if r.y + r.h + gap + h <= d.sh => ((r.x + r.w / 2).saturating_sub(w / 2), r.y + r.h + gap),
        Side::Below => ((r.x + r.w / 2).saturating_sub(w / 2), r.y.saturating_sub(h + gap)),
    };
    (x.min(d.sw.saturating_sub(w + gap)).max(gap), y.min(d.sh.saturating_sub(h)), h, d.small)
}

/// The icon at (x, y), if it has a name to show.
fn find(d: &Desk, x: i32, y: i32) -> Option<Named> {
    if !STARTED.load(Ordering::Relaxed) || crate::power::asleep() || shotedit::open() || d.pressed.iter().any(|p| p.is_some()) {
        return None;
    }
    // No pointer on the screen (a finger touched it since).
    framebuffer::with_console(|c| c.pointer_at())??;
    if ui::keyboard_top().is_some_and(|t| y >= t as i32) {
        return None;
    }
    let below = |r: Rect, name: String| Some(Named { r, name, side: Side::Below });
    let hit = |hits: &[(Rect, Target)], ok: &dyn Fn(&Target) -> bool| hits.iter().filter(|(r, t)| r.contains(x, y) && ok(t)).min_by_key(|(_, t)| scrolllist::is_area(t)).copied();
    if d.panel.is_some_and(|p| p.contains(x, y)) {
        let (r, t) = hit(&d.bar_hits, &in_menu)?;
        return below(r, menu_name(d, t)?);
    }
    let on_dock = y >= d.h as i32 && !floating::full() && !maxed_now();
    if y < d.top as i32 && floating::bar_shown() || on_dock {
        let (r, t) = hit(&d.bar_hits, &|t| !in_menu(t))?;
        let name = match t {
            Target::Wifi => "Wi-Fi",
            Target::Battery if crate::thermal::shown().is_some() => "Battery and temperature",
            Target::Battery => "Battery",
            Target::Search => "Search",
            Target::NoteDot => "Notifications",
            _ => return None,
        };
        return below(r, String::from(name));
    }
    if d.panel.is_some() {
        return None;
    }
    let Some((r, t)) = hit(&d.app_hits, &|_| true) else {
        // The desktop, where no window is.
        let open = (view() == View::Home || (windowed(view()) && !floating::full() && !d.frame.contains(x, y))) && floating::hit(x, y).is_none();
        let (r, name) = open.then(|| deskicons::name_at(x, y)).flatten()?;
        return below(r, name);
    };
    match t {
        Target::Prog(k) => progwin::ALL[k as usize].tip_at(d.win, x, y).and_then(|(r, name)| program(r, &name)),
        Target::WinApp => winapp::tip_at(d, x, y).and_then(|(r, name)| program(r, &name)),
        Target::Cam(c) => below(r, String::from(camapp::tip(c)?)),
        Target::WinClose => below(r, String::from("Close")),
        Target::WinMin => below(r, String::from("Minimise")),
        Target::WinZoom => below(r, String::from(if floating::full() || maxed_now() { "Restore" } else { "Maximise" })),
        Target::FaceRetry => below(r, String::from("Look for my face again")),
        _ => None,
    }
}

/// A program's icon; its name after a ">" goes to the right of it.
fn program(r: Rect, name: &str) -> Option<Named> {
    let (name, side) = match name.strip_prefix('>') {
        Some(n) => (n, Side::Right(r.x + r.w)),
        None => (name, Side::Below),
    };
    // (A program could say anything: a line that fits.)
    let name: String = name.chars().filter(|c| !c.is_control()).take(60).collect();
    (!name.is_empty()).then_some(Named { r, name, side })
}

/// Items of an open menu that are icons: a folder's apps, Control Centre's Settings.
fn menu_name(d: &Desk, t: Target) -> Option<String> {
    let Target::PanelItem(n) = t else { return None };
    if d.menu == MENU_CC {
        let name = match n {
            CC_SETTINGS => "Settings",
            musicapp::CC_PREVIOUS => "Previous song",
            musicapp::CC_PLAY if musicapp::playing() => "Pause",
            musicapp::CC_PLAY => "Play",
            musicapp::CC_NEXT => "Next song",
            _ => return None,
        };
        return Some(String::from(name));
    }
    if (d.menu as usize) < FOLDERS.len() {
        return FOLDER_NAMES.lock().iter().find(|(k, _)| *k == n).map(|(_, t)| t.clone());
    }
    None
}
