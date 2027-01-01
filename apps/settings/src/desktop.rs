//! The parts of the desktop (src/desktop.rs) that the pages work with: the window's size, what
//! can be tapped in it, and how fingers become taps, scrolling and sliding.

use crate::framebuffer::{self, Color, RasterHeight, colors};
use crate::host::{self, Op};
use crate::theme::{accent, tint};
use crate::time;
use crate::touch::TouchEvent;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering, Ordering::Relaxed};
use spin::Mutex;

#[path = "../../../src/drawing.rs"]
#[allow(dead_code)]
mod drawing;
#[path = "faceapp.rs"]
mod faceapp;
#[path = "../../../src/fieldui.rs"]
#[allow(dead_code, unused_imports)]
mod fieldui;
#[path = "levels.rs"]
mod levels;
#[path = "netapps.rs"]
mod netapps;
#[path = "../../../src/scrolllist.rs"]
#[allow(dead_code)]
mod scrolllist;
#[path = "settings.rs"]
mod settings;
#[path = "sysinfo.rs"]
mod sysinfo;
use crate::also::wordbar;
use crate::field::Field;
pub(crate) use drawing::{aa_round, draw_round_px};
use drawing::{CELL_BG, IOS_BLUE, IOS_FILL, IOS_GREEN, TOUCH_COARSE_BAND, TOUCH_SNAP_REACH, aa_round_own, draw_magnifier, fit, knob, nearest_hit, segment_under, toggle};

/// The badge of installed programs.
const PROGRAM_COLOR: Color = Color(0x8E, 0x5C, 0xE0);
const GALLERY_TILE: usize = 14;
const IOS_RED: Color = Color(0xFF, 0x45, 0x3A);
/// The sizes of Windows programs (percent).
const WINE_SCALES: [u8; 6] = [100, 125, 150, 175, 200, 250];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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

/// What a finger is on: the same names as in the kernel (`Target` in src/desktop.rs), which
/// the UI tests know them by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Target {
    /// A code of settings.rs and the files of its pages.
    Set(u16),
    /// The Wi-Fi, Bluetooth and Face ID pages: codes of netapps.rs and faceapp.rs.
    Net(u16),
    /// A scrolling list (scrolllist.rs): list id << 1, | 1 for its scroll bar.
    Scroll(u8),
    /// The brightness.
    Slider,
    /// A Battery & Sleep timer (0 dim, 1 sleep on battery, 2 plugged in).
    TimeSlider(u8),
    /// A slider of levels.rs.
    Level(u8),
    AutoBright(bool),
    AutoRotate(bool),
    Osk(u8),
    WineScale(u8),
    LockSetting(bool),
    LockNow,
    /// (drawing.rs names it.)
    #[allow(dead_code)]
    Cam(u16),
}

/// A finger on it stays its: drifting up or down doesn't scroll the page.
fn is_slider(t: Target) -> bool {
    matches!(t, Target::Level(_) | Target::Slider | Target::TimeSlider(_))
}

impl Target {
    /// What a tap on it is called when the kernel is told.
    fn told(self) -> Option<(u8, u16)> {
        Some(match self {
            Target::Set(c) => (0, c),
            Target::Net(c) => (1, c),
            Target::AutoBright(on) => (2, on as u16),
            Target::AutoRotate(on) => (3, on as u16),
            Target::Osk(m) => (4, m as u16),
            Target::WineScale(s) => (5, s as u16),
            Target::LockSetting(on) => (6, on as u16),
            Target::LockNow => (7, 0),
            _ => return None,
        })
    }
}

/// The window of Settings.
pub struct Desk {
    /// Its inside; the top left corner is (0, 0). (On some pages: the page alone.)
    win: Rect,
    /// The unit of all sizes (the menu bar's height, about).
    bar: usize,
    small: RasterHeight,
    big: RasterHeight,
    app_hits: Vec<(Rect, Target)>,
    pressed: [Option<Target>; 16],
    /// The brightness slider.
    slider: Rect,
    /// (The desktop's menu, which scrolllist.rs asks about: there is none here.)
    panel: Option<Rect>,
}

#[path = "../../common/src/browser_name.rs"]
mod browser_name;
use browser_name::NAME as BROWSER_NAME;

static DESK: Mutex<Option<Desk>> = Mutex::new(None);
/// Per finger: it travelled between press and lift.
static TAP_MOVED: [AtomicBool; 16] = [const { AtomicBool::new(false) }; 16];
/// Settings is the app in front.
static FRONT: AtomicBool = AtomicBool::new(false);
/// Where the window's inside starts on the screen.
static TOP: AtomicI32 = AtomicI32::new(0);

/// Whose list it is (scrolllist.rs): there is but one app here.
fn view() -> u8 {
    0
}

/// How a program is called where people see it: the browser by its name, any other by its file.
fn shown_app(app: &str) -> &str {
    if app.eq_ignore_ascii_case("browser.exe") { BROWSER_NAME } else { app }
}

fn explorer_fit(t: &str, size: RasterHeight, w: usize) -> String {
    fit(t, size, w)
}

/// The names of what a page shows in a list, for the kernel: a tap says "the third".
#[repr(u8)]
enum Rows {
    Wifi = 0,
    Saved = 1,
    Bluetooth = 2,
    /// Privacy: which app is picked, and all of them. (The list is sorted by use, so a row's
    /// number alone can be another app by the time of a tap.)
    Privacy = 3,
    ScanFolders = 4,
    /// The Manage tab of Apps, and the app whose cards show.
    Apps = 5,
    App = 6,
}

fn tell_rows(which: Rows, what: impl crate::wire::Put) {
    host::tell(Op::Rows, (which as u8, what));
}

fn clear_content(d: &Desk) {
    let a = d.win;
    framebuffer::with_console(|c| {
        let bg = c.background();
        c.fill_rect(a.x, a.y, a.w, a.h, bg);
    });
}

/// A list on the page scrolled.
fn redraw_list(d: &mut Desk) {
    settings::draw_scrolled(d);
}

/// Ask how everything is set, and forget where a list was if the kernel says so.
fn follow() {
    static KNOWN: Mutex<[u32; 10]> = Mutex::new([0; 10]);
    crate::kernel::follow();
    let mut known = KNOWN.lock();
    for (id, (n, was)) in crate::at_settings::RESETS.iter().zip(known.iter_mut()).enumerate() {
        let n = n.load(Relaxed);
        if core::mem::replace(was, n) != n {
            scrolllist::reset(id as u8);
        }
    }
}

/// Something changed: the kernel says so, or something here is ready to be shown.
pub fn changed() {
    if let Some(d) = DESK.lock().as_mut() {
        follow();
        settings::draw(d);
    }
}

fn redraw_soon() {
    crate::sched::spawn(changed);
}

/// The window is `w` x `h` now.
pub fn resize(w: usize, h: usize) {
    let mut g = DESK.lock();
    framebuffer::with_console(|c| c.resize(w, h));
    let win = Rect { x: 0, y: 0, w, h };
    let (bar, tall) = crate::more::sizes();
    let (big, small) = if tall { (RasterHeight::Size32, RasterHeight::Size24) } else { (RasterHeight::Size24, RasterHeight::Size16) };
    let d = g.get_or_insert(Desk { win, bar, small, big, app_hits: Vec::new(), pressed: [None; 16], slider: Rect { x: 0, y: 0, w: 0, h: 0 }, panel: None });
    (d.win, d.bar, d.small, d.big) = (win, bar.max(16), small, big);
    follow();
    settings::draw(d);
}

/// The app came to the front (or left it).
pub fn to_front(on: bool) {
    FRONT.store(on, Relaxed);
    if on {
        changed();
    }
}

/// How long until `tick` wants to look again.
pub fn rest_ms() -> u32 {
    if !FRONT.load(Relaxed) {
        5000
    } else if levels::listening() {
        60
    } else {
        250
    }
}

/// Follow values that change by themselves.
pub fn tick() {
    let mut g = DESK.lock();
    let Some(d) = g.as_mut().filter(|d| FRONT.load(Relaxed) && d.pressed.iter().all(|p| p.is_none())) else { return };
    let heard = levels::listening();
    follow();
    if heard && levels::listening() {
        levels::follow_meter();
    } else {
        settings::tick(d);
    }
}

// ---- fingers ----

/// Where each finger landed.
static LANDED: Mutex<[(i32, i32); 16]> = Mutex::new([(0, 0); 16]);

/// A finger's (or the mouse's) event, in the window; `top` is where the window's inside
/// starts on the screen.
pub fn touch(e: TouchEvent, top: i32) {
    crate::gesture::track(e);
    let mut g = DESK.lock();
    let Some(d) = g.as_mut() else { return };
    match e {
        TouchEvent::Down { slot, x, y } => {
            TOP.store(top, Relaxed);
            LANDED.lock()[slot] = (x, y);
            TAP_MOVED[slot].store(false, Relaxed);
            let t = target(d, slot, x, y);
            // Every finger on a list may become a scroll (or grabs its bar).
            scrolllist::down(d, slot, x, y, t, true);
            d.pressed[slot] = t;
            slide(d, t, x, false);
        }
        TouchEvent::Move { slot, x, y } => {
            let (x0, y0) = LANDED.lock()[slot];
            let far = ((crate::gesture::px_per_mm() * 2.5) as i32).clamp(12, (d.bar as i32 / 2).max(12));
            if (x - x0).abs().max((y - y0).abs()) > far {
                TAP_MOVED[slot].store(true, Relaxed);
            }
            if scrolllist::moved(d, slot, y).is_some() {
                d.pressed[slot] = Some(Target::Scroll(scrolllist::SCROLLING));
                return;
            }
            // Sliding along a row of choices picks the one under the finger.
            let Some(t) = d.pressed[slot] else { return };
            match segment_under(&d.app_hits, t, x, y) {
                Some(n) => d.pressed[slot] = Some(n),
                None => slide(d, Some(t), x, false),
            }
        }
        TouchEvent::Up { slot } => {
            let t = d.pressed[slot].take();
            if scrolllist::up(slot) {
                return;
            }
            slide(d, t, 0, true);
            if let Some(told) = t.and_then(Target::told) {
                host::tell(Op::Tap, told);
            }
        }
    }
}

/// What a finger landing at (x, y) is on: as the desktop finds it.
fn target(d: &Desk, slot: usize, x: i32, y: i32) -> Option<Target> {
    let hits = &d.app_hits;
    // A list's own area only takes the touch when nothing else is there.
    let mut t = hits.iter().filter(|(r, _)| r.contains(x, y)).min_by_key(|(_, t)| scrolllist::is_area(t)).map(|(_, t)| *t);
    if t.is_none() && y + TOP.load(Relaxed) < TOUCH_COARSE_BAND {
        t = nearest_hit(hits, x, y);
    }
    // Elsewhere a finger that hits nothing takes the button just above or below.
    if t.is_none() && slot != crate::ui::POINTER_SLOT {
        t = nearest_hit(hits, x, y).and_then(|n| {
            let (r, _) = hits.iter().find(|(_, h)| *h == n)?;
            let dist = if y < r.y as i32 { r.y as i32 - y } else { y - (r.y + r.h) as i32 + 1 };
            (dist <= TOUCH_SNAP_REACH && !scrolllist::is_area(&n)).then_some(n)
        });
    }
    t
}

/// A finger on slider `t`, at `x`; `lift`: it has gone. The kernel makes a value of it, and
/// the slider shows that.
fn slide(d: &mut Desk, t: Option<Target>, x: i32, lift: bool) {
    let (kind, k, r) = match t {
        Some(Target::Slider) => (0u8, 0, d.slider),
        Some(Target::TimeSlider(k)) => (1, k, settings::time_spot(k)),
        Some(Target::Level(k)) => (2, k, levels::spot(k)),
        _ => return,
    };
    if r.w == 0 {
        return;
    }
    let muted = crate::sound::MUTED.load(Relaxed);
    host::tell(Op::Slide, ((kind, k, lift), x - r.x as i32, r.w as u32, r.h as u32));
    if lift {
        return;
    }
    let auto = crate::at_settings::AUTO_BRIGHT.load(Relaxed);
    follow();
    // (Mute and Auto go off with it: their switches too.)
    if muted != crate::sound::MUTED.load(Relaxed) || auto != crate::at_settings::AUTO_BRIGHT.load(Relaxed) {
        return settings::draw(d);
    }
    framebuffer::with_console(|c| c.set_hidden(true));
    match kind {
        0 => settings::draw_slider(d),
        1 => settings::draw_time_slider(d, k as usize),
        _ => levels::draw_thin(k),
    }
    let right = if kind == 1 { d.win.x + d.win.w } else { r.x + r.w };
    framebuffer::with_console(|c| {
        c.set_hidden(false);
        c.show_rect(r.x, r.y, right - r.x, r.h + 2);
    });
}

/// The fingers turned out to be one of the desktop's own gestures.
pub fn cancel() {
    if let Some(d) = DESK.lock().as_mut() {
        for slot in 0..16 {
            if d.pressed[slot].take().is_some() {
                crate::gesture::track(TouchEvent::Up { slot });
            }
            scrolllist::let_go(slot);
        }
    }
}

pub fn wheel(x: i32, y: i32, steps: i32) {
    if let Some(d) = DESK.lock().as_ref() {
        scrolllist::wheel(d, x, y, steps);
    }
}

/// Tell the desktop what is where, if that changed.
pub fn tell_report() {
    static TOLD: Mutex<String> = Mutex::new(String::new());
    // (Being drawn or scrolled: the next look round tells it.)
    let Some(g) = DESK.try_lock() else { return };
    let Some(d) = g.as_ref() else { return };
    // (Of which page this is: the desktop waits for it a moment before it shows the window.)
    let mut t = format!("page {}\n", crate::at_settings::PAGE.load(Ordering::Relaxed));
    let mut tips: Vec<(usize, String)> = Vec::new();
    for (r, h) in &d.app_hits {
        let at = format!("{} {} {} {}", r.x, r.y, r.w, r.h);
        t.push_str(&format!("hit {at} {h:?}\n"));
        if let Target::Set(c) = h {
            if let Some(tip) = settings::side_tip(*c) {
                // (To the right of the sidebar, not of the icon.)
                tips.push((r.x, format!("tip {} {} {} {} >{tip}\n", r.x, r.y, settings::sidebar_w(d).saturating_sub(r.x), r.h)));
            } else if let Some(tip) = settings::tip(*c) {
                tips.push((r.x, format!("tip {at} {tip}\n")));
            }
        }
    }
    // (The first that fits is taken, and those of the sidebar's left column reach under the
    // icons of its right one.)
    tips.sort_by_key(|(x, _)| core::cmp::Reverse(*x));
    tips.iter().for_each(|(_, l)| t.push_str(l));
    if let Some((x, y, w, h)) = settings::camera_spot() {
        t.push_str(&format!("camera {x} {y} {w} {h}\n"));
    }
    t.push_str(&wordbar::spot());
    drop(g);
    let mut told = TOLD.lock();
    if *told != t {
        host::tell(Op::Report, &t);
        *told = t;
    }
}
