//! The parts of the desktop (src/desktop.rs) that the files of Files work with: the window's
//! size, what can be tapped in it, and how fingers become taps, scrolling and pinching.

use crate::field::Field;
use crate::framebuffer::{self, Color, RasterHeight, colors};
use crate::host::{self, Op};
use crate::kernel::{info, wordbar};
use crate::theme::{accent, tint};
use crate::touch::TouchEvent;
use crate::xhci::Key;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering::Relaxed};
use spin::Mutex;

#[path = "../../../src/drawing.rs"]
#[allow(dead_code)]
mod drawing;
#[path = "explorer.rs"]
mod explorer;
#[path = "../../../src/fieldui.rs"]
mod fieldui;
#[path = "renameui.rs"]
mod renameui;
pub(crate) use drawing::aa_round;
use drawing::{TOUCH_COARSE_BAND, TOUCH_SNAP_REACH, fit, nearest_hit};

const LONG_PRESS_MS: u64 = crate::gesture::LONG_PRESS_MS;
// (As the desktop's.)
const IOS_GREEN: Color = Color(0x34, 0xC7, 0x59);
const IOS_RED: Color = Color(0xFF, 0x45, 0x3A);
const CELL_BG: Color = Color(0x1E, 0x22, 0x2C);

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

impl Rect {
    fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x as i32 && y >= self.y as i32 && x < (self.x + self.w) as i32 && y < (self.y + self.h) as i32
    }
}

/// What a finger is on: `Exp`, a code of explorer.rs or renameui.rs. The shared files name the
/// others.
#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
enum Target {
    Exp(u16),
    Cam(u16),
    Set(u16),
}

/// (For scrolllist.rs: there are none here.)
fn is_slider(_: Target) -> bool {
    false
}

/// The window of Files.
pub struct Desk {
    /// Its inside, `sw` x `h`; the top left corner is (0, 0).
    win: Rect,
    sw: usize,
    h: usize,
    /// The menu bar's height, which sizes here are counted in.
    bar: usize,
    small: RasterHeight,
    big: RasterHeight,
    app_hits: Vec<(Rect, Target)>,
    pressed: [Option<Target>; 16],
}

static DESK: Mutex<Option<Desk>> = Mutex::new(None);
/// Per finger: it travelled between press and lift.
static TAP_MOVED: [AtomicBool; 16] = [const { AtomicBool::new(false) }; 16];
/// Files is the app in front.
static FRONT: AtomicBool = AtomicBool::new(false);
/// Where the window's inside starts on the screen.
static TOP: AtomicI32 = AtomicI32::new(0);
/// When the touch being handled happened (uptime ms): a busy Files hears of it later.
static EVENT_MS: AtomicU64 = AtomicU64::new(0);

fn front() -> bool {
    FRONT.load(Relaxed)
}

fn event_ms() -> u64 {
    match EVENT_MS.load(Relaxed) {
        0 => crate::time::uptime_ms(),
        t => t,
    }
}

fn notify(title: &str, body: &str) {
    host::tell(Op::Notify, &[title, body]);
}

/// `aa_round` for part of a picture: its colour is the same in the light look.
fn aa_round_own(x: usize, y: usize, w: usize, h: usize, r: usize, color: Color, bg: Color) {
    let light = crate::lightlook::ON.load(Relaxed);
    let bg = if light { framebuffer::with_console(|c| c.read_rect(x, y, 1, 1)[0]).unwrap_or(bg) } else { bg };
    drawing::aa_round_on(x, y, w, h, r, color, |_, _, _| bg);
}

/// Look at the folder again, and draw it. (Not with `DESK` held.)
fn files_changed() {
    crate::files::look();
    if explorer::in_bin() {
        explorer::load_bin();
    }
    redraw();
}

/// Something about the folder changed: the kernel says so. (In front, or it can wait: it is
/// looked at again then.)
pub fn changed() {
    if front() {
        crate::sched::spawn(files_changed);
    }
}

/// The window is `w` x `h` now.
pub fn resize(w: usize, h: usize) {
    let mut g = DESK.lock();
    framebuffer::with_console(|c| c.resize(w, h));
    let win = Rect { x: 0, y: 0, w, h };
    let bar = info::number("bar").max(16);
    let (big, small) = if info::number("height") >= 1000 { (RasterHeight::Size32, RasterHeight::Size24) } else { (RasterHeight::Size24, RasterHeight::Size16) };
    let d = g.get_or_insert(Desk { win, sw: w, h, bar, small, big, app_hits: Vec::new(), pressed: [None; 16] });
    (d.win, d.sw, d.h, d.bar, d.small, d.big) = (win, w, h, bar, small, big);
    explorer::draw(d);
}

pub fn redraw() {
    if let Some(d) = DESK.lock().as_mut() {
        explorer::draw(d);
    }
}

/// The app came to the front (or left it).
pub fn to_front(on: bool) {
    FRONT.store(on, Relaxed);
    if on {
        info::read();
        crate::sched::spawn(files_changed);
    }
}

pub fn start() {
    if let Ok(t) = host::text(Op::Kept, &[]) {
        explorer::keep(&t);
    }
    crate::files::look();
}

/// How it is shown, for the next start.
pub fn kept() -> String {
    explorer::kept()
}

pub fn command(label: &str) {
    crate::files::look();
    explorer::menu_command(label);
}

pub fn shell(line: &str) -> String {
    crate::files::look();
    explorer::shell(line.trim())
}

pub fn picked(row: usize) {
    explorer::picked(row);
}

pub fn answered() {
    explorer::answered();
}

pub fn key(k: Key) {
    if !renameui::key(k) && !explorer::path_key(k) {
        explorer::key(k);
    }
}

// ---- fingers ----

/// Where each finger landed.
static LANDED: Mutex<[(i32, i32); 16]> = Mutex::new([(0, 0); 16]);

/// A finger's (or the mouse's) event, in the window; `top` is where the window's inside
/// starts on the screen, `at` when it happened (uptime ms).
pub fn touch(e: TouchEvent, top: i32, at: u64) {
    crate::gesture::track(e);
    let mut g = DESK.lock();
    let Some(d) = g.as_mut() else { return };
    EVENT_MS.store(at, Relaxed);
    match e {
        TouchEvent::Down { slot, x, y } => {
            TOP.store(top, Relaxed);
            LANDED.lock()[slot & 15] = (x, y);
            TAP_MOVED[slot & 15].store(false, Relaxed);
            let t = target(d, slot, x, y);
            d.pressed[slot & 15] = t;
            if let Some(Target::Exp(c)) = t {
                explorer::down(d, slot, c, x, y);
            }
        }
        TouchEvent::Move { slot, x, y } => {
            let (x0, y0) = LANDED.lock()[slot & 15];
            let far = ((crate::gesture::px_per_mm() * 2.5) as i32).clamp(12, (d.bar as i32 / 2).max(12));
            if (x - x0).abs().max((y - y0).abs()) > far {
                TAP_MOVED[slot & 15].store(true, Relaxed);
            }
            if d.pressed[slot & 15].is_some() {
                explorer::moved(d, slot, x, y);
            }
        }
        TouchEvent::Up { slot } => {
            if let Some(Target::Exp(c)) = d.pressed[slot & 15].take() {
                explorer::up(d, slot, c);
            }
        }
    }
    EVENT_MS.store(0, Relaxed);
}

/// What a finger landing at (x, y) is on: as the desktop finds it (src/desktop.rs).
fn target(d: &Desk, slot: usize, x: i32, y: i32) -> Option<Target> {
    // A second finger while one is on the folder: the pinch takes it wherever it lands, on a
    // button too (zooming out starts with the fingers far apart "unpinch
    // doesn't unzoom").
    let pinched = (0..16).filter(|s| *s != slot).find_map(|s| d.pressed[s].filter(|t| matches!(t, Target::Exp(c) if explorer::pinchable(*c))));
    if pinched.is_some() {
        return pinched;
    }
    let mut t = d.app_hits.iter().find(|(r, _)| r.contains(x, y)).map(|(_, t)| *t);
    if t.is_none() && y + TOP.load(Relaxed) < TOUCH_COARSE_BAND {
        t = nearest_hit(&d.app_hits, x, y);
    }
    if t.is_none() && slot != crate::ui::POINTER_SLOT {
        t = nearest_hit(&d.app_hits, x, y).and_then(|n| {
            let (r, _) = d.app_hits.iter().find(|(_, h)| *h == n)?;
            let dist = if y < r.y as i32 { r.y as i32 - y } else { y - (r.y + r.h) as i32 + 1 };
            (dist <= TOUCH_SNAP_REACH).then_some(n)
        });
    }
    t
}

/// The fingers turned out to be one of the desktop's own gestures.
pub fn cancel() {
    if let Some(d) = DESK.lock().as_mut() {
        for slot in 0..16 {
            if d.pressed[slot].take().is_some() {
                crate::gesture::track(TouchEvent::Up { slot });
            }
        }
        explorer::cancel();
    }
}

pub fn wheel(x: i32, y: i32, steps: i32) {
    if let Some(d) = DESK.lock().as_mut() {
        explorer::wheel(d, x, y, steps);
    }
}

/// What the desktop knows of us: what is where, what its menus can do, and the state for
/// the UI tests.
pub fn report() -> String {
    let hits = DESK.lock().as_ref().map(|d| d.app_hits.clone()).unwrap_or_default();
    let sheet = renameui::open();
    let mut t = String::new();
    for (r, h) in &hits {
        let Target::Exp(c) = h else { continue };
        let at = format!("{} {} {} {}", r.x, r.y, r.w, r.h);
        t.push_str(&format!("hit {at} Exp({c})\n"));
        if let Some(tip) = explorer::tip(*c) {
            t.push_str(&format!("tip {at} {}\n", tip.replace(char::is_control, " ")));
        }
    }
    for l in explorer::COMMANDS.iter().filter(|l| explorer::can(l)) {
        t.push_str(&format!("can {l}\n"));
    }
    t.push_str(&format!("pane {}\n", explorer::pane_on() as u8));
    t.push_str(&format!("sheet {}\n", if sheet { "rename" } else { "none" }));
    t.push_str(&format!("typing {}\n", (sheet || explorer::editing_path()) as u8));
    t.push_str(&format!("selected {}\n", explorer::selected()));
    let typed = crate::input::typed();
    if !typed.is_empty() {
        t.push_str(&format!("typed {typed}\n"));
    }
    t.push_str(&wordbar::spot());
    t
}
