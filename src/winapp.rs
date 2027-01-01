//! Windows programs' windows on the desktop (`View::Win`, dock tile `TILE`).
//!
//! A Windows program draws its windows itself (our user32.dll / gdi32.dll, apps/user32)
//! into surfaces the kernel keeps (user/gui.rs). This shows the front one inside the
//! desktop's window frame, and passes it touches, the pointer and keys. For now one
//! program window is on screen at a time: the newest, or the one the program brings
//! forward.
//!
//! A helper thread (`pump`) watches the surfaces: it brings a new window forward,
//! draws again when the program presents a new picture, and goes back to the desktop
//! when the last window closes. It never holds the desktop lock while switching.

use super::*;
use crate::user::gui;
use core::sync::atomic::AtomicU64;

/// The dock / `TILES` index of the Windows program window.
pub(super) const TILE: usize = 11;

/// The surface on screen (0: none yet).
static FRONT: AtomicU64 = AtomicU64::new(0);
/// The surface generation last drawn.
static DRAWN: AtomicU64 = AtomicU64::new(0);
/// Last place of each finger on the window, for the lift (which has no place).
static LAST: Mutex<[(i32, i32); 16]> = Mutex::new([(0, 0); 16]);
/// Window titles handed out as `&'static str` (each distinct title once).
static TITLES: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
/// The process of Zarus OS's browser (\ZARUS\BROWSER.EXE, dock tile `BROWSER`), and
/// that tile. Its window is shown like any Windows program's, but it has its own icon.
static BROWSER_PID: AtomicU64 = AtomicU64::new(0);
/// Its window has been on screen (so without one, it is ending).
static BROWSER_SHOWN: AtomicBool = AtomicBool::new(false);
/// Asked for again while it was ending: start it once it has.
static BROWSER_AGAIN: AtomicBool = AtomicBool::new(false);
/// Held while it is started or marked as ended.
static BROWSER_STARTING: Mutex<()> = Mutex::new(());
pub(super) const BROWSER: usize = 13;
#[path = "../apps/common/src/browser_name.rs"]
mod browser_name;
/// Its name, wherever people see it.
pub use browser_name::NAME as BROWSER_NAME;

/// How a program is called where people see it: the browser by its name, any other by its file.
pub fn shown_app(app: &str) -> &str {
    if app.eq_ignore_ascii_case(crate::user::web::BROWSER) { BROWSER_NAME } else { app }
}
/// The title bar's height and how far the lights reach (0: full screen), for programs
/// that draw in it (`gui`'s LzGuiStrip).
static STRIP: AtomicU64 = AtomicU64::new(0);
static PUMP: AtomicBool = AtomicBool::new(false);
/// Draw the whole window again at this uptime (ms, 0: no), even with no new
/// picture: a menu, panel or the full-screen bars just went away, and what came
/// back over the window may be an old picture of it (Notifications
/// stayed over full-screen KeePass).
static REPAINT_AT: AtomicU64 = AtomicU64::new(0);

/// Draw the program's window again shortly (after a closing menu's fade).
pub(super) fn repaint_soon() {
    REPAINT_AT.store(time::uptime_ms() + 200, Ordering::Relaxed);
}

/// The program on screen: its main window (its oldest) and the window on top of it
/// (its newest: a message box or dialog, or the main window itself).
struct Stack {
    main: gui::WinInfo,
    top: gui::WinInfo,
    /// Its open menus, drop-down lists and tooltips, oldest first: drawn beside the
    /// top window where the program put them.
    pops: Vec<gui::WinInfo>,
}

fn stack() -> Option<Stack> {
    let wins = gui::windows();
    let f = FRONT.load(Ordering::Relaxed);
    let pick = wins.iter().find(|w| w.id == f).or_else(|| wins.last())?;
    let pid = pick.pid;
    // Its main window: the first with a title. (An untitled pop-up shown before it,
    // such as a browser's bubble, isn't: taken as the main window it made the real
    // one a "box" that held every touch outside it.)
    let main = wins.iter().find(|w| w.pid == pid && !w.title.trim().is_empty()).or_else(|| wins.iter().find(|w| w.pid == pid))?.clone();
    // The box on top: the latest window with a title. Untitled ones (tooltips,
    // drop-down lists) are not boxes: they used to be drawn as one over the
    // window and took its close button's tap.
    let top = wins.iter().rev().find(|w| w.pid == pid && (w.id == main.id || !w.title.trim().is_empty())).unwrap_or(&main).clone();
    let pops = match top.pos {
        Some(_) => wins.iter().filter(|w| w.pid == pid && w.id != main.id && w.id != top.id && w.title.trim().is_empty() && w.pos.is_some()).cloned().collect(),
        None => Vec::new(),
    };
    Some(Stack { main, top, pops })
}

/// How much the program's picture is enlarged on screen, in thousandths: the text
/// size was changed in Settings after the program started (it keeps drawing at the
/// DPI it started with, so it is stretched like Windows does, a little soft, until
/// it is opened again).
fn zoom(st: &Stack) -> u32 {
    if st.main.strip.is_some() {
        return 1000; // it follows the text size itself, and its title bar fits the desktop's
    }
    let start = gui::process_dpi(st.main.pid).max(48);
    (super::wine_dpi() * 1000 / start).clamp(250, 4000)
}

/// The window area as the program sees it: `a` shrunk (or grown) by the zoom,
/// within the screen.
fn logical(a: Rect, z: u32) -> Rect {
    if z == 1000 {
        return a;
    }
    let (sw, sh) = framebuffer::with_console(|c| (c.width(), c.height())).unwrap_or((a.w, a.h));
    let w = ((a.w as u64 * 1000 / z as u64) as usize).clamp(1, sw);
    let h = ((a.h as u64 * 1000 / z as u64) as usize).clamp(1, sh);
    Rect { x: a.x, y: a.y, w, h }
}

/// A screen point in the window area `a` -> the same point in the program's area.
fn unzoom(a: Rect, z: u32, x: i32, y: i32) -> (i32, i32) {
    if z == 1000 {
        return (x, y);
    }
    (a.x as i32 + ((x - a.x as i32) as i64 * 1000 / z as i64) as i32, a.y as i32 + ((y - a.y as i32) as i64 * 1000 / z as i64) as i32)
}

/// The desktop laid a window out: its title bar's height, and how far the lights reach.
pub(super) fn note_title(rows: usize, lights: usize) {
    STRIP.store(rows as u64 | (lights as u64) << 32, Ordering::Relaxed);
}

pub(super) fn title_strip() -> (usize, usize) {
    let s = STRIP.load(Ordering::Relaxed);
    (s as u32 as usize, (s >> 32) as usize)
}

/// Where the program's picture goes: the window's inside, and its title bar too when
/// the program draws that itself (not in full screen, where there is none).
fn area(d: &Desk, st: &Stack) -> Rect {
    let a = d.win;
    if st.main.strip.is_none() || floating::full() {
        return a;
    }
    Rect { x: a.x, y: a.y - d.tb, w: a.w, h: a.h + d.tb }
}

/// Where (x, y) of window `id` is on the screen, and how tall `h` is there. None: it isn't
/// the window that keys go to.
pub(super) fn on_desk(d: &Desk, id: u64, x: i32, y: i32, h: i32) -> Option<(i32, i32, i32)> {
    let st = stack().filter(|s| s.top.id == id && view() == View::Win)?;
    let (z, a) = (zoom(&st), area(d, &st));
    let r = top_rect(logical(a, z), &st);
    let big = |v: i32| (v as i64 * z as i64 / 1000) as i32;
    Some((a.x as i32 + big(r.x as i32 - a.x as i32 + x), a.y as i32 + big(r.y as i32 - a.y as i32 + y), big(h)))
}

/// The program on screen, when it draws its own title bar and there is one.
fn stripped(d: &Desk) -> Option<Stack> {
    if floating::full() || d.win.y < d.tb {
        return None;
    }
    stack().filter(|s| s.main.strip.is_some())
}

/// The colour the program gives its title bar (the lights sit on it).
pub(super) fn strip_color(d: &Desk) -> Option<Color> {
    color_of(&stripped(d)?)
}

/// Does the program on screen want all of it? (Not while a box of its own is open.)
pub(super) fn wants_full() -> bool {
    stack().is_some_and(|s| s.main.full && s.top.id == s.main.id)
}

/// The person ends the program's full screen. False: it had none.
pub(super) fn leave_full() -> bool {
    let Some(st) = stack().filter(|s| view() == View::Win && s.main.full) else { return false };
    gui::leave_full(st.main.id);
    true
}

fn color_of(st: &Stack) -> Option<Color> {
    st.main.strip?;
    let mut col = None;
    gui::with_top_rows(st.main.id, 1, |_, row| col = row.first().map(|&p| Color((p >> 16) as u8, (p >> 8) as u8, p as u8)));
    col
}

/// How long the desktop waits for a program's picture of a new size (ms), so that the
/// animation shows that. A slower one is shown stretched meanwhile.
pub(super) const WAIT_MS: u64 = 90;

/// The main window's picture for a place of `w` x `h`: stretched to it while the program
/// is between two sizes, else as it is.
fn main_picture(st: &Stack, w: usize, h: usize) -> Option<gui::Picture> {
    let settling = gui::settling(st.main.id);
    let p = gui::picture(st.main.id)?;
    if (p.w, p.h) == (w, h) || !settling {
        return Some(p);
    }
    if gui::drawn_at(st.main.id, (p.w, p.h)) {
        // It hasn't answered yet, and may refuse: then it is shown as it is.
        REPAINT_AT.store(time::uptime_ms() + gui::ACCEPT_MS + 50, Ordering::Relaxed);
    }
    Some(gui::Picture { w, h, px: stretch(&p.px, p.w, p.h, w, h) })
}

/// The program's part of the title bar, right of the lights. The window's round corner
/// stays as the desktop drew it.
pub(super) fn paint_strip(d: &Desk) {
    let Some(st) = stripped(d) else { return };
    let f = d.frame;
    let from = title_strip().1;
    let r = if f.w == d.w { 0 } else { d.bar / 3 };
    let a = area(d, &st);
    // (Between two sizes: the top of the stretched picture, as `paint` shows it.)
    let whole = if gui::settling(st.main.id) { main_picture(&st, a.w, a.h) } else { None };
    framebuffer::with_console(|c| {
        let swap = c.encode_rgb(0xFF0000) != 0xFF0000;
        let mut line = |y: usize, row: &[u32]| {
            let up = r.saturating_sub(y) as f32;
            let cut = r as f32 - crate::icons::sqrt((r * r) as f32 - up * up);
            let to = row.len().min(f.w - if y < r { cut as usize + 2 } else { 0 });
            if from >= to {
                return;
            }
            let line: Vec<u32> = row[from..to].iter().map(|&p| if swap { (p & 0xFF) << 16 | (p & 0xFF00) | (p >> 16 & 0xFF) } else { p & 0xFF_FFFF }).collect();
            c.put_part(&line, line.len(), f.x + from, f.y + y, f.x + from, f.y + y, f.x + to, f.y + y + 1);
        };
        match &whole {
            Some(p) => p.px.chunks_exact(p.w).take(d.tb).enumerate().for_each(|(y, row)| line(y, row)),
            None => {
                gui::with_top_rows(st.main.id, d.tb, line);
            }
        }
    });
}

/// Where touches go to the program: its window, and what it uses of the title bar.
fn set_hits(d: &mut Desk, st: &Stack) {
    d.app_hits.retain(|(_, t)| *t != Target::WinApp);
    d.app_hits.push((d.win, Target::WinApp));
    if let Some((x0, x1)) = st.main.strip.filter(|_| !floating::full()) {
        let x0 = (x0.max(0) as usize).max(title_strip().1).min(d.frame.w);
        let x1 = (x1.max(0) as usize).clamp(x0, d.frame.w);
        // Before the bar's own dragging, but after the window's edges (resizing).
        let at = d.app_hits.iter().rposition(|(_, t)| matches!(t, Target::WinResize(_))).map_or(0, |k| k + 1);
        d.app_hits.insert(at, (Rect { x: d.frame.x + x0, y: d.frame.y, w: x1 - x0, h: d.tb }, Target::WinApp));
    }
}

// ---- the browser ----

fn browser_window() -> Option<u64> {
    let pid = BROWSER_PID.load(Ordering::Relaxed);
    let id = gui::windows().iter().find(|w| pid != 0 && w.pid == pid).map(|w| w.id);
    if id.is_some() {
        BROWSER_SHOWN.store(true, Ordering::SeqCst);
    }
    id
}

/// Is the program on screen (or last on screen) the browser?
pub(super) fn browser_front() -> bool {
    let pid = BROWSER_PID.load(Ordering::Relaxed);
    pid != 0 && stack().is_some_and(|s| s.main.pid == pid)
}

/// Is a window of any other Windows program open?
pub(super) fn others() -> bool {
    let pid = BROWSER_PID.load(Ordering::Relaxed);
    gui::windows().iter().any(|w| w.pid != pid)
}

/// The program on screen while a Windows program's is.
pub(super) fn front_pid() -> u64 {
    stack().map_or(0, |s| s.main.pid)
}

/// The browser (0: not running) and its engine's process.
pub(super) fn browser_pids() -> [u64; 2] {
    [BROWSER_PID.load(Ordering::SeqCst), crate::user::web::engine()]
}

/// Why the memory manager leaves the browser open, if it does (the browser says it itself,
/// by `LzGuiKeep`).
pub(super) fn browser_needed() -> Option<&'static str> {
    if browser_window().is_none() {
        return Some("is starting or ending");
    }
    if crate::user::web::heard() {
        return Some("plays");
    }
    match gui::kept(BROWSER_PID.load(Ordering::SeqCst)) {
        0 => None,
        1 => Some("has a page that was typed in"),
        2 => Some("saves a file"),
        _ => Some("has a question open"),
    }
}

/// The dock's "Windows program" icon: not the browser, which has an icon of its own.
pub(super) fn pick_other() {
    let pid = BROWSER_PID.load(Ordering::Relaxed);
    if browser_front() {
        if let Some(w) = gui::windows().iter().rev().find(|w| w.pid != pid) {
            bring_forward(w.id);
        }
    }
}

fn bring_forward(id: u64) {
    if FRONT.swap(id, Ordering::Relaxed) != id {
        crate::resting::wake_programs();
        gui::focus(id, true);
    }
}

/// Is the browser running?
pub(super) fn browser_runs() -> bool {
    BROWSER_PID.load(Ordering::SeqCst) != 0
}

/// Is `pid` the browser?
pub fn is_browser(pid: u64) -> bool {
    pid != 0 && BROWSER_PID.load(Ordering::SeqCst) == pid
}

/// Open the browser: bring its window forward, or start it (its window comes up by itself).
pub(super) fn open_browser() -> Option<View> {
    if let Some(id) = browser_window() {
        bring_forward(id);
        return Some(View::Win);
    }
    let _one = BROWSER_STARTING.lock();
    if BROWSER_PID.load(Ordering::SeqCst) != 0 {
        // On its way; or its window has just closed and it is still ending: then it
        // starts again once it has.
        BROWSER_AGAIN.store(BROWSER_SHOWN.load(Ordering::SeqCst), Ordering::SeqCst);
        return None;
    }
    // The copy from zStore, if there is a newer one, or the only one.
    let pid = if let Some(image) = crate::store::program(crate::sysfiles::BROWSER) {
        crate::user::start_exe("browser.exe", image, String::from("browser.exe"))
    } else {
        let Some(image) = crate::sysfiles::get(crate::sysfiles::BROWSER) else {
            // (One that is damaged was told about already.)
            if !crate::store::there(crate::sysfiles::BROWSER) {
                notify(Some(BROWSER), BROWSER_NAME, "It isn't on this computer. Get it in zStore.");
            }
            return None;
        };
        if let Err(m) = lzapp::check(image) {
            notify(Some(BROWSER), BROWSER_NAME, if m == lzapp::Misfit::TooNew { "It needs a newer Zarus OS. Update Zarus OS to use it." } else { "It is too old for this Zarus OS. Update Zarus OS to get the one that fits." });
            return None;
        }
        crate::user::start_own("browser.exe", image, String::from("browser.exe"))
    };
    BROWSER_PID.store(pid, Ordering::SeqCst);
    // It keeps to its private folder (its tabs and choices): no question about files.
    crate::user::sandbox::share_answers(pid, [0, 2, 2]);
    let _ = crate::sched::spawn(move || {
        crate::term::hush();
        let code = crate::user::wait(pid);
        crate::println!("[win] browser.exe ended with code {code:#x}");
        let again = {
            let _one = BROWSER_STARTING.lock();
            BROWSER_SHOWN.store(false, Ordering::SeqCst);
            BROWSER_PID.store(0, Ordering::SeqCst);
            BROWSER_AGAIN.swap(false, Ordering::SeqCst)
        };
        if again {
            open_browser();
        }
    });
    None
}

pub(super) fn close_browser() {
    if let Some(id) = browser_window() {
        gui::close(id);
    }
}

/// A Ctrl key while the browser is in front: its own shortcuts (Ctrl+T, Ctrl+Shift+O...).
/// With Ctrl+V it may fetch the copied text.
pub(super) fn browser_shortcut(mods: u8, code: u8) -> bool {
    use crate::xhci::{MOD_CTRL, MOD_SHIFT};
    // (Ctrl+Shift+Z is typing's: edit_shortcut.)
    let shift = mods == MOD_CTRL | MOD_SHIFT && code != 0x1D;
    if !(mods == MOD_CTRL || shift) || !(0x04..=0x1D).contains(&code) || view() != View::Win || !browser_front() {
        return false;
    }
    if DESK.lock().as_ref().is_none_or(|d| d.panel.is_some()) {
        return false;
    }
    let Some(id) = browser_window() else { return false };
    if code == 0x19 && !shift {
        // (The key lets the browser fetch it, once.)
        let Some(crate::clipboard::Clip::Text(t)) = crate::clipboard::get() else { return true };
        crate::user::web::lend_paste(t);
    }
    gui::key(id, crate::xhci::Key::Shortcut(mods, code));
    true
}

/// Where the top window is drawn in the window area `a`.
fn top_rect(a: Rect, st: &Stack) -> Rect {
    if st.top.id == st.main.id { a } else { box_rect(a, st.top.w, st.top.h) }
}

/// Where a popup is drawn (screen pixels, may stick out of `a`): beside the top
/// window as on the program's own screen.
fn pop_rect(a: Rect, st: &Stack, p: &gui::WinInfo) -> (i32, i32, usize, usize) {
    let t = top_rect(a, st);
    let (tp, pp) = (st.top.pos.unwrap_or((0, 0)), p.pos.unwrap_or((0, 0)));
    (t.x as i32 + pp.0 - tp.0, t.y as i32 + pp.1 - tp.1, p.w, p.h)
}

/// Where a box on top of the main window goes: its own size, centred a little high.
fn box_rect(a: Rect, w: usize, h: usize) -> Rect {
    let (w, h) = (w.min(a.w), h.min(a.h));
    Rect { x: a.x + (a.w - w) / 2, y: a.y + (a.h - h) / 3, w, h }
}

/// The title bar text: the program's main window title.
pub(super) fn title() -> &'static str {
    let Some(st) = stack() else { return "Windows program" };
    let t = if st.main.title.is_empty() { "Windows program" } else { st.main.title.as_str() };
    let mut titles = TITLES.lock();
    if let Some(s) = titles.iter().find(|s| **s == t) {
        return s;
    }
    if titles.len() > 64 {
        return "Windows program"; // a program renaming itself all the time
    }
    let s: &'static str = alloc::boxed::Box::leak(String::from(t).into_boxed_str());
    titles.push(s);
    s
}

/// Draw the window's inside (`d.win`), and take touches there.
pub(super) fn draw(d: &mut Desk) {
    start_pump();
    d.app_hits.retain(|(_, t)| *t != Target::WinApp);
    let a = d.win;
    let Some(st) = stack() else {
        let bg = framebuffer::with_console(|c| c.background()).unwrap_or(colors::BACKGROUND);
        let msg = "No Windows program window is open.";
        let tw = framebuffer::text_width(msg, d.small, false);
        framebuffer::with_console(|c| {
            c.fill_rect(a.x, a.y, a.w, a.h, bg);
            c.draw_text_sized(a.x + a.w.saturating_sub(tw) / 2, a.y + a.h / 2, msg, colors::TEXT, bg, d.small, false);
        });
        return;
    };
    if FRONT.swap(st.main.id, Ordering::Relaxed) != st.main.id {
        gui::focus(st.main.id, true);
    }
    set_hits(d, &st);
    let a = area(d, &st);
    let l = logical(a, zoom(&st));
    if gui::set_size(st.main.id, l.w, l.h, a.x as i32, a.y as i32) {
        gui::wait_drawn(st.main.id, (l.w, l.h), WAIT_MS);
    }
    paint(d, &st);
}

/// Copy the program's pictures to the screen: the main window into `a` (white where
/// it hasn't drawn yet, e.g. right after the window grew), and a box on top of it
/// (the main window dimmed behind it).
fn paint(d: &mut Desk, st: &Stack) {
    let screen = area(d, st);
    let generation = gui::generation();
    // Composed at the program's own size, then stretched to the window when the
    // text size changed since it started.
    let z = zoom(st);
    let a = logical(screen, z);
    // The screen's byte order: 0x00RRGGBB as is, or red and blue swapped.
    let swap = framebuffer::with_console(|c| c.encode_rgb(0xFF0000) != 0xFF0000).unwrap_or(false);
    let conv = |p: u32, dim: bool| {
        let p = if dim { (p >> 1 & 0x7F7F7F) + (p >> 2 & 0x3F3F3F) } else { p & 0xFF_FFFF };
        if swap { (p & 0xFF) << 16 | (p & 0xFF00) | (p >> 16 & 0xFF) } else { p }
    };
    let boxed = st.top.id != st.main.id;
    let mut buf = alloc::vec![conv(0x00FF_FFFF, boxed); a.w * a.h];
    let mut line = |y: usize, row: &[u32]| {
        if y >= a.h {
            return;
        }
        let out = &mut buf[y * a.w..y * a.w + a.w.min(row.len())];
        for (o, &p) in out.iter_mut().zip(row) {
            *o = conv(p, boxed);
        }
    };
    // (Not whole: it changed size meanwhile.)
    if gui::settling(st.main.id) || gui::with_rows(st.main.id, &mut line).is_none() {
        if let Some(p) = main_picture(st, a.w, a.h) {
            p.px.chunks_exact(p.w).enumerate().for_each(|(y, row)| line(y, row));
        }
    }
    if boxed {
        let b = box_rect(a, st.top.w, st.top.h);
        let (bx, by) = (b.x - a.x, b.y - a.y);
        gui::with_rows(st.top.id, |y, row| {
            if y >= b.h {
                return;
            }
            let at = (by + y) * a.w + bx;
            for (o, &p) in buf[at..at + b.w.min(row.len())].iter_mut().zip(row) {
                *o = conv(p, false);
            }
        });
        // A thin frame around the box.
        let edge = conv(0x8A8F98, false);
        for x in bx.saturating_sub(1)..(bx + b.w + 1).min(a.w) {
            for y in [by.wrapping_sub(1), by + b.h] {
                if y < a.h {
                    buf[y * a.w + x] = edge;
                }
            }
        }
        for y in by.saturating_sub(1)..(by + b.h + 1).min(a.h) {
            for x in [bx.wrapping_sub(1), bx + b.w] {
                if x < a.w {
                    buf[y * a.w + x] = edge;
                }
            }
        }
    }
    // Menus, drop-down lists and tooltips over it (kept inside the window area).
    for p in &st.pops {
        let (px, py, _, _) = pop_rect(a, st, p);
        let (ox, oy) = (px - a.x as i32, py - a.y as i32);
        gui::with_rows(p.id, |y, row| {
            let yy = oy + y as i32;
            if yy < 0 || yy >= a.h as i32 {
                return;
            }
            for (i, &pix) in row.iter().enumerate() {
                let xx = ox + i as i32;
                if xx >= 0 && xx < a.w as i32 {
                    buf[yy as usize * a.w + xx as usize] = conv(pix, false);
                }
            }
        });
    }
    let (buf, a) = if z == 1000 { (buf, a) } else { (stretch(&buf, a.w, a.h, screen.w, screen.h), screen) };
    // Under the slid-down full-screen bars nothing: they'd be gone at the next picture.
    let top = if floating::full() && floating::revealed() { d.top + d.tb } else { d.win.y };
    if d.panel.is_some() {
        // The volume box or a notification's card is over it. (It may be on the title bar
        // too, so that waits: the pump draws all of it once the notice has gone.)
        super::put_beneath(d, &buf, a.w, (a.x, a.y), (a.x, top, a.x + a.w, a.y + a.h));
    } else {
        framebuffer::with_console(|c| {
            c.put_part(&buf, a.w, a.x, a.y, a.x, top, a.x + a.w, a.y + a.h);
        });
        paint_strip(d);
        framebuffer::with_console(|c| c.show_rect(a.x, a.y, a.w, a.h));
    }
    DRAWN.store(generation, Ordering::Relaxed);
}

/// LzGuiPresentPart, on the program's own thread: part `at`, `size` of window `id` is new.
/// True: it is on the screen. (The pump looks every 15 ms and draws the whole window
/// again, which made a scrolled page stutter.)
pub fn present_part(id: u64, (x, y): (usize, usize), (w, h): (usize, usize)) -> bool {
    if view() != View::Win {
        return false;
    }
    // The desktop is busy for a moment at most (a touch, the clock).
    let mut tries = 0;
    let mut g = loop {
        if let Some(g) = DESK.try_lock() {
            break g;
        }
        tries += 1;
        if tries > 8 {
            return false;
        }
        crate::sched::yield_now();
    };
    let clear = |d: &&mut Desk| super::no_menu_over(d) && d.mag.is_none() && view() == View::Win && !super::dragging() && !(floating::full() && floating::revealed());
    let Some(d) = g.as_mut().filter(clear) else { return false };
    if d.panel.is_none() {
        super::settle_menu_fade();
    }
    let Some(st) = stack().filter(|s| s.main.id == id && s.top.id == id && s.pops.is_empty() && zoom(s) == 1000) else { return false };
    let a = area(d, &st);
    // (The title bar part goes the long way: the lights sit on it.)
    if y < d.win.y - a.y || (st.main.w, st.main.h) != (a.w, a.h) {
        return false;
    }
    gui::with_own(id, |px, sw, sh| {
        if (sw, sh) != (a.w, a.h) || w == 0 || h == 0 || x.saturating_add(w) > sw || y.saturating_add(h) > sh {
            return false;
        }
        let (x0, y0) = (a.x + x, a.y + y);
        let t0 = crate::time::tsc_us();
        // The graphics chip copies it, when the screen there is plain and nothing
        // lies over it, such as the volume box (else, or if the
        // screen changed meanwhile, the processor's copy below).
        let plain = |c: &framebuffer::Console| c.gpu_put_ok(x0, y0, x0 + w, y0 + h);
        if d.panel.is_none()
            && crate::gpu::progpic::usable()
            && framebuffer::with_console(|c| plain(c)) == Some(true)
            && let Some(pml4) = crate::user::with_process(|p| p.pml4)
            && crate::gpu::progpic::put(pml4, px.as_ptr() as u64, sw, x, y, w, h, x0, y0)
            && framebuffer::with_console(|c| plain(c).then(|| c.gpu_put_done(x0, y0, x0 + w, y0 + h)).is_some()) == Some(true)
        {
            present_stat(w * h, crate::time::tsc_us() - t0);
            return true;
        }
        let to = (x0, y0, x0 + w, y0 + h);
        let done = if super::progwin::swapped() {
            let part: Vec<u32> = (y..y + h).flat_map(|r| &px[r * sw + x..r * sw + x + w]).map(|&p| super::progwin::turned(p)).collect();
            super::put_beneath(d, &part, w, (x0, y0), to)
        } else {
            super::put_beneath(d, px, sw, (a.x, a.y), to)
        };
        if done {
            present_stat(w * h, crate::time::tsc_us() - t0);
        }
        done
    }) == Some(true)
}

/// Program pictures put on the screen the short way (`present_part`): count, pixels,
/// microseconds in all, the longest, since the last report.
static PRESENT_STATS: spin::Mutex<(u64, u64, u64, u64)> = spin::Mutex::new((0, 0, 0, 0));

fn present_stat(px: usize, us: u64) {
    let mut s = PRESENT_STATS.lock();
    s.0 += 1;
    s.1 += px as u64;
    s.2 += us;
    s.3 = s.3.max(us);
}

/// `gpu present`: what putting program pictures on the screen cost the processor
/// since the last report (copy into the back buffer, then into the frame mirror).
pub fn present_report() -> alloc::string::String {
    let (n, px, us, max) = core::mem::take(&mut *PRESENT_STATS.lock());
    if n == 0 {
        return alloc::string::String::from("present: no program pictures since the last report");
    }
    alloc::format!("present: {n} pictures, {} px each on average, {} us each on average (longest {max} us), {} ms in all", px / n, us / n, us / 1000)
}

/// A picture `sw` x `sh` resized to `dw` x `dh` (bilinear, 8-bit fractions).
pub(super) fn stretch(src: &[u32], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u32> {
    let mut out = alloc::vec![0u32; dw * dh];
    if sw == 0 || sh == 0 {
        return out;
    }
    let fx = ((sw as u64) << 16) / dw.max(1) as u64;
    let fy = ((sh as u64) << 16) / dh.max(1) as u64;
    let mix = |a: u32, b: u32, t: u32| -> u32 {
        let mut r = 0;
        for s in [0, 8, 16] {
            let (x, y) = ((a >> s) & 0xFF, (b >> s) & 0xFF);
            r |= ((x * (256 - t) + y * t) >> 8) << s;
        }
        r
    };
    for y in 0..dh {
        let sy = ((y as u64 * fy) + fy / 2).saturating_sub(1 << 15);
        let (y0, ty) = ((sy >> 16) as usize, ((sy >> 8) & 0xFF) as u32);
        let y0 = y0.min(sh - 1);
        let y1 = (y0 + 1).min(sh - 1);
        let (r0, r1) = (&src[y0 * sw..y0 * sw + sw], &src[y1 * sw..y1 * sw + sw]);
        let row = &mut out[y * dw..y * dw + dw];
        for (x, o) in row.iter_mut().enumerate() {
            let sx = ((x as u64 * fx) + fx / 2).saturating_sub(1 << 15);
            let (x0, tx) = (((sx >> 16) as usize).min(sw - 1), ((sx >> 8) & 0xFF) as u32);
            let x1 = (x0 + 1).min(sw - 1);
            *o = mix(mix(r0[x0], r0[x1], tx), mix(r1[x0], r1[x1], tx), ty);
        }
    }
    out
}

/// A finger (or the touchpad button) on the window: to the program's top window, in
/// its own coordinates. While a box is open, touches outside it do nothing.
pub(super) fn touch(d: &Desk, slot: usize, x: i32, y: i32, what: u8) {
    let Some(st) = stack() else { return };
    // Points in the program's own size (its picture may be stretched).
    let z = zoom(&st);
    let all = area(d, &st);
    let la = logical(all, z);
    let (x, y) = unzoom(all, z, x, y);
    let r = top_rect(la, &st);
    // On an open menu or list: the program finds it under the point itself.
    let on_pop = st.pops.iter().any(|p| {
        let (px, py, pw, ph) = pop_rect(la, &st, p);
        x >= px && y >= py && x < px + pw as i32 && y < py + ph as i32
    });
    let what = match what {
        0 => gui::Pointer::Down,
        1 => gui::Pointer::Move,
        _ => gui::Pointer::Up,
    };
    let (cx, cy) = (x - r.x as i32, y - r.y as i32);
    let (cx, cy) = match what {
        gui::Pointer::Up => LAST.lock()[slot & 15],
        gui::Pointer::Down if !r.contains(x, y) && !on_pop => {
            LAST.lock()[slot & 15] = (-1, -1);
            // Logged: a box nobody sees makes a program look frozen.
            if st.top.id != st.main.id {
                crate::println!("[win] tap outside the box \"{}\" ({}x{}) of process {}: not passed on", st.top.title, st.top.w, st.top.h, st.top.pid);
            }
            return;
        }
        _ => {
            LAST.lock()[slot & 15] = (cx, cy);
            (cx, cy)
        }
    };
    if (cx, cy) == (-1, -1) {
        return; // the finger went down outside the box
    }
    // (A right click is a finger held still to all but the browser's pages.)
    let how = match crate::ui::RIGHT_CLICK.load(Ordering::SeqCst) {
        _ if slot != crate::ui::POINTER_SLOT => 0,
        true => gui::KEY_RIGHT,
        false => gui::KEY_MOUSE,
    };
    let key = if browser_front() { (slot as u32) << 8 | how } else { 0 };
    gui::pointer(st.top.id, cx, cy, what, key);
}

/// The finger's touch turned out to be a gesture of the desktop's: the program lets go,
/// and nothing is tapped.
pub(super) fn cancel(slot: usize) {
    let at = core::mem::replace(&mut LAST.lock()[slot & 15], (-1, -1));
    let Some(st) = stack().filter(|_| at != (-1, -1)) else { return };
    if browser_front() {
        gui::pointer(st.top.id, at.0, at.1, gui::Pointer::Up, (slot as u32) << 8 | gui::KEY_DROPPED);
    } else {
        // (A Windows button lifted off itself isn't clicked.)
        gui::pointer(st.top.id, -4000, -4000, gui::Pointer::Move, 0);
        gui::pointer(st.top.id, -4000, -4000, gui::Pointer::Up, 0);
    }
}

/// The mouse moved with no button held: the browser's pages want to know (a video shows
/// its buttons then). Also when it has just left the window.
pub(super) fn hover(d: &Desk, x: i32, y: i32) {
    static INSIDE: AtomicBool = AtomicBool::new(false);
    if view() != View::Win || !browser_front() {
        return;
    }
    let Some(st) = stack() else { return };
    let z = zoom(&st);
    let all = area(d, &st);
    let (x, y) = unzoom(all, z, x, y);
    let r = top_rect(logical(all, z), &st);
    let inside = r.contains(x, y);
    if INSIDE.swap(inside, Ordering::Relaxed) || inside {
        gui::hover(st.top.id, x - r.x as i32, y - r.y as i32);
    }
}

/// Mouse wheel / two-finger scroll over the window.
pub(super) fn wheel(d: &Desk, x: i32, y: i32, steps: i32) {
    if let Some(st) = stack().filter(|s| s.top.id == s.main.id) {
        // Ctrl + scroll (or Ctrl + two fingers on a touchpad): browsers zoom
        // themselves; other programs get the Windows programs' size changed,
        // which shows at once.
        let ctrl = crate::xhci::MODS_HELD.load(Ordering::Relaxed) & crate::xhci::MOD_CTRL != 0;
        if ctrl {
            let name = crate::user::list().into_iter().find(|(p, _)| *p == st.main.pid).map(|(_, n)| n).unwrap_or_default();
            if st.main.strip.is_none() && !crate::nt::profiles::needs_wine(&name) {
                super::step_wine_scale(steps > 0);
                return;
            }
        }
        let a = area(d, &st);
        let (x, y) = unzoom(a, zoom(&st), x, y);
        gui::wheel(st.main.id, x - a.x as i32, y - a.y as i32, steps);
    }
}

/// The same sideways, for the browser: `steps` to the right.
pub(super) fn pan(d: &Desk, x: i32, y: i32, steps: i32) {
    if let Some(st) = stack().filter(|s| s.top.id == s.main.id && browser_front()) {
        let a = area(d, &st);
        let (x, y) = unzoom(a, zoom(&st), x, y);
        gui::pan(st.main.id, x - a.x as i32, y - a.y as i32, steps);
    }
}

/// A key from a physical keyboard while the window is in front: to its top window.
pub(super) fn key(key: crate::xhci::Key) -> bool {
    // Out of full screen is the desktop's to give: a program that hangs would keep the
    // whole screen. (It is told, and so ends its video's full screen too.)
    if key == crate::xhci::Key::Escape && wants_full() && leave_full() {
        return true;
    }
    let Some(st) = stack() else { return false };
    gui::key(st.top.id, key);
    true
}

/// `clipboard::changes` when a Windows program was last told to copy or cut.
static COPIED: AtomicU64 = AtomicU64::new(u64::MAX);

/// A shortcut for typing (Ctrl+Left, Shift+End, Ctrl+Delete, Ctrl+A...): to the window in
/// front. False: it is the desktop's. (On the keyboard's thread: never waits.)
pub(super) fn edit_shortcut(key: crate::xhci::Key) -> bool {
    use crate::xhci::{Key, MOD_CTRL, MOD_SHIFT};
    let Key::Shortcut(mods, code) = key else { return false };
    // Backspace, and Insert to Up without F-keys; letters and digits with Ctrl, but not W,
    // which closes the window. The browser's letters have a way of their own.
    let moves = matches!(code, 0x2A | 0x49..=0x52);
    let letter = mods & MOD_CTRL != 0 && matches!(code, 0x04..=0x27) && code != 0x1A;
    let browsers = !browser_front() || (mods, code) == (MOD_CTRL | MOD_SHIFT, 0x1D);
    if mods & !(MOD_CTRL | MOD_SHIFT) != 0 || !(moves || (letter && browsers)) {
        return false;
    }
    // Under an open menu the keys are the desktop's.
    if DESK.try_lock().is_some_and(|d| d.as_ref().is_none_or(|d| d.panel.is_some())) {
        return false;
    }
    let Some(st) = stack() else { return false };
    let (copy, paste) = match (mods, code) {
        (MOD_CTRL, 0x06 | 0x1B | 0x49) | (MOD_SHIFT, 0x4C) => (true, false),
        (MOD_CTRL, 0x19) | (MOD_SHIFT, 0x49) => (false, true),
        _ => (false, false),
    };
    let changes = crate::clipboard::changes() as u64;
    if copy {
        COPIED.store(changes, Ordering::Relaxed);
    }
    // Windows programs keep a clipboard of their own. Text copied in Zarus OS after their
    // last copy is typed in instead.
    if paste && (browser_front() || COPIED.load(Ordering::Relaxed) != changes) {
        if let Some(crate::clipboard::Clip::Text(t)) = crate::clipboard::get() {
            paste_text(st.top.id, &t);
            return true;
        }
    }
    gui::key(st.top.id, key);
    true
}

/// Type `t`'s first line into window `id`.
fn paste_text(id: u64, t: &str) {
    t.lines().next().unwrap_or("").chars().filter(|c| !c.is_control()).take(400).for_each(|c| gui::key(id, crate::xhci::Key::Char(c)));
}

/// The red light, Win+W or Alt+F4: ask the program to close its window (it may ask
/// to save first; an open box is closed first, as Cancel). The desktop comes back
/// when the window has gone.
pub(super) fn close() {
    if let Some(st) = stack() {
        // (logged, KeePass needed several taps on close)
        crate::println!("[win] close asked: window {} ({:?}) of process {}", st.top.id, st.top.title, st.top.pid);
        gui::close(st.top.id);
    }
}

/// A program's untitled extra window (a tooltip, a drop-down list): showing it
/// doesn't bring the program to the front.
fn helper_window(id: u64) -> bool {
    let wins = gui::windows();
    let Some(w) = wins.iter().find(|w| w.id == id) else { return false };
    w.title.trim().is_empty() && wins.iter().any(|o| o.pid == w.pid && o.id != id)
}

fn start_pump() {
    if !PUMP.swap(true, Ordering::Relaxed) {
        crate::sched::spawn(pump);
    }
}

/// Called when the desktop starts, so a program's first window comes forward.
pub(super) fn start() {
    start_pump();
}

fn pump() {
    let mut shown = (0u64, 0u64, String::new(), None, false);
    let mut covered = false;
    // A question (privacy, confirm) is on screen: the program's window must not come
    // up over it (KeePass's internet question went behind KeePass,
    // and the close button's taps went to the hidden question).
    let mut asking = false;
    let mut in_dock = (false, false);
    loop {
        crate::sched::sleep_lazy(15, 32);
        // A minimised program ended: without its icon the others move, so the dock is
        // drawn again (else a tap on one opens its neighbour).
        let open = (is_running(TILE) && others(), is_running(BROWSER));
        if open != in_dock {
            in_dock = open;
            if view() != View::Win {
                super::dock_changed();
            }
        }
        // A menu or panel over the window was put away: draw it all again soon.
        if let Some(g) = DESK.try_lock() {
            let now_covered = g.as_ref().is_some_and(|d| d.panel.is_some() || d.mag.is_some());
            asking = g.as_ref().is_some_and(|d| d.panel.is_some() && d.menu == MENU_CONFIRM);
            drop(g);
            if covered && !now_covered {
                repaint_soon();
            }
            covered = now_covered;
        }
        if asking {
            continue; // (wants_front stays for later: it's only taken below)
        }
        if let Some(id) = gui::wants_front().filter(|&id| !helper_window(id)) {
            // A box of the program on screen stays over its main window.
            if stack().is_none_or(|st| gui::windows().iter().all(|w| w.id != id || w.pid != st.main.pid)) {
                FRONT.store(id, Ordering::Relaxed);
            }
            gui::focus(id, true);
            if view() == View::Win {
                *NEXT_ANIM.lock() = Anim::None;
            }
            show(View::Win);
            continue;
        }
        let wins = gui::windows();
        if wins.is_empty() {
            let was = is_running(TILE);
            RUNNING.fetch_and(!(1u32 << TILE | 1 << BROWSER), Ordering::Relaxed);
            floating::remove(TILE);
            // The program ended (by itself too): the next one opens as a normal window.
            super::reset_window(TILE);
            if view() == View::Win && (was || FRONT.load(Ordering::Relaxed) != 0) {
                FRONT.store(0, Ordering::Relaxed);
                show(View::Home);
            }
            FRONT.store(0, Ordering::Relaxed);
            continue;
        }
        RUNNING.fetch_or(1 << TILE, Ordering::Relaxed);
        if browser_window().is_some() {
            RUNNING.fetch_or(1 << BROWSER, Ordering::Relaxed);
        } else {
            RUNNING.fetch_and(!(1u32 << BROWSER), Ordering::Relaxed);
        }
        if view() != View::Win {
            continue;
        }
        let Some(st) = stack() else { continue };
        let now = (st.main.id, st.top.id, st.main.title.clone(), color_of(&st).map(|c| (c.0, c.1, c.2)), st.main.full);
        if now != shown {
            // Another window or box, a new title or title bar colour: the whole window again.
            FRONT.store(st.main.id, Ordering::Relaxed);
            shown = now;
            *NEXT_ANIM.lock() = Anim::None;
            show(View::Win);
            continue;
        }
        let due = REPAINT_AT.load(Ordering::Relaxed);
        let forced = due != 0 && time::uptime_ms() >= due;
        if forced || gui::generation() != DRAWN.load(Ordering::Relaxed) {
            // A new picture. Not over an open menu, sheet or the app switcher. (The
            // slid-down full-screen bars ask for this again when they go.)
            // (The volume box and a notification's card are no menus: it goes on beneath.)
            let mut g = DESK.lock();
            if let Some(d) = g.as_mut().filter(|d| super::no_menu_over(d) && d.mag.is_none() && view() == View::Win) {
                if d.panel.is_none() {
                    super::settle_menu_fade();
                }
                if !(floating::full() && floating::revealed()) || !forced {
                    if forced {
                        REPAINT_AT.store(0, Ordering::Relaxed);
                    }
                    if st.main.strip.is_some() {
                        set_hits(d, &st);
                    }
                    paint(d, &st);
                }
            }
        }
    }
}

/// The program's icon at (x, y) of the screen: where it is there, and its name.
pub(super) fn tip_at(d: &Desk, x: i32, y: i32) -> Option<(Rect, String)> {
    let st = stack()?;
    let z = zoom(&st);
    let all = area(d, &st);
    let (px, py) = unzoom(all, z, x, y);
    let r = top_rect(logical(all, z), &st);
    let ([l, t, w, h], name) = gui::tip_at(st.top.id, px - r.x as i32, py - r.y as i32)?;
    // Its place in the window -> on the screen.
    let on = |from: usize, v: i32| (from as i64 + v as i64 * z as i64 / 1000).max(0) as usize;
    let (dx, dy) = ((r.x - all.x) as i32, (r.y - all.y) as i32);
    let (x0, y0) = (on(all.x, dx + l), on(all.y, dy + t));
    Some((Rect { x: x0, y: y0, w: on(all.x, dx + l + w) - x0, h: on(all.y, dy + t + h) - y0 }, name))
}
