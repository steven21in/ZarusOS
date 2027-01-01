//! The desktop: a thin menu bar across the top (the GO! button, the app's name and
//! commands, status and clock), a dock of app icons down the right edge, and a desktop
//! of app icons on a wallpaper. Apps (Draw, Sensors, Settings, the command apps, the
//! terminal) get the area between the two bars. The terminal's text keeps landing in
//! its own buffer while another app is on screen.
//!
//! Tapping the status area opens the control panel (lock, sleep, restart, shut down).
//! The on-screen keyboard only takes space in the terminal (and not while a Bluetooth
//! keyboard is in use).

use crate::field::Field;
use crate::framebuffer::{self, Color, RasterHeight, colors};
use crate::touch::TouchEvent;
use crate::theme::{accent, tint};
use crate::{lightlook, power, time, ui, wallpaper};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicI64, AtomicBool, AtomicU32, AtomicU8, Ordering};
use spin::Mutex;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum View {
    Home = 0,
    Terminal = 1,
    Draw = 2,
    Sensors = 3,
    Settings = 4,
    /// The lock screen: nothing else can be reached until face or PIN unlocks.
    Lock = 5,
    /// The Camera (camapp.rs).
    App = 6,
    /// Activity Monitor: open apps, Windows programs, CPU and memory, End buttons.
    Activity = 7,
    /// Files: Explorer-style browsing of the drives (filesapp.rs).
    Files = 8,
    /// A Windows program's window (winapp.rs).
    Win = 9,
    /// System Log (logapp.rs).
    Log = 10,
    /// The Text Editor (editapp.rs).
    Editor = 11,
    /// Music (musicapp.rs).
    Music = 12,
    /// Video (videoapp.rs).
    Video = 13,
    /// The Gallery (galleryapp.rs).
    Gallery = 14,
    /// zStore (storeapp.rs).
    Store = 15,
}

impl View {
    fn from(v: u8) -> View {
        match v {
            1 => View::Terminal,
            2 => View::Draw,
            3 => View::Sensors,
            4 => View::Settings,
            5 => View::Lock,
            6 => View::App,
            7 => View::Activity,
            8 => View::Files,
            9 => View::Win,
            10 => View::Log,
            11 => View::Editor,
            12 => View::Music,
            13 => View::Video,
            14 => View::Gallery,
            15 => View::Store,
            _ => View::Home,
        }
    }
    fn title(self) -> &'static str {
        match self {
            View::Home => "",
            View::Terminal => "Terminal",
            View::Draw => "Draw",
            View::Sensors => "Sensors",
            View::Settings => "Settings",
            View::Lock => "Locked",
            View::Activity => "Activity Monitor",
            View::Files => "Files",
            View::Log => "System Log",
            View::Editor => "Text Editor",
            View::Music => "Music",
            View::Video => "Video",
            View::Gallery => "Gallery",
            View::Store => "zStore",
            View::Win => winapp::title(),
            View::App => "Camera",
        }
    }
}

/// The app on screen. Terminal until the desktop starts, so boot text shows.
static VIEW: AtomicU8 = AtomicU8::new(View::Terminal as u8);
static STARTED: AtomicBool = AtomicBool::new(false);
/// Auto-brightness from the ambient light sensor.
pub(crate) static AUTO_BRIGHT: AtomicBool = AtomicBool::new(false);
/// Turn the screen with the device (accelerometer).
pub(crate) static AUTO_ROTATE: AtomicBool = AtomicBool::new(false);

pub fn view() -> View {
    View::from(VIEW.load(Ordering::Relaxed))
}

/// Whether a Windows program's window is the app on screen (it gets the keys).
pub fn win_app_shown() -> bool {
    STARTED.load(Ordering::Relaxed) && view() == View::Win
}

/// Whether the terminal is the app on screen (the on-screen keyboard only shows there).
pub fn terminal_shown() -> bool {
    !STARTED.load(Ordering::Relaxed) || view() == View::Terminal
}

/// The Terminal is in front and gets the keys (Spotlight isn't open over it).
pub fn typing_in_terminal() -> bool {
    STARTED.load(Ordering::Relaxed) && view() == View::Terminal && !spotlight_open_now()
}

/// Let the Terminal paint its text with `paint`, unless a menu or a notification is open
/// over it or the desktop is being drawn (false: try again soon). None can open while
/// it paints.
/// The desktop is up (after the boot text).
pub fn started() -> bool {
    STARTED.load(Ordering::Relaxed)
}

/// Draw the screen again as it is (no animation), on its own thread.
pub fn redraw_screen() {
    crate::sched::spawn(|| {
        *NEXT_ANIM.lock() = Anim::None;
        show(view());
    });
}

pub fn paint_terminal(paint: impl FnOnce()) -> bool {
    if STARTED.load(Ordering::Relaxed) {
        // A window being dragged: the Terminal's rows wait (they'd land at its old place).
        if dragging() {
            return false;
        }
        let Some(g) = DESK.try_lock() else { return false };
        if g.as_ref().is_some_and(|d| d.panel.is_some()) {
            return false;
        }
        paint();
    } else {
        paint();
    }
    true
}

const BAR_BG: Color = Color(0x0D, 0x13, 0x26);
const PRESSED: Color = Color(0x3A, 0x7C, 0xA5);
const RED: Color = Color(0xE0, 0x6C, 0x75);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Rect {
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Show(View),
    /// 2 is the Camera; Wi-Fi (0), Bluetooth (1), Face ID (3) and System (4) open their pages
    /// of Settings.
    App(u8),
    /// Run a command without changing the app.
    Cmd(&'static str),
    /// Needs a second tap within a few seconds.
    Confirm(&'static str),
    /// Zarus OS's browser: its window forward, or start it.
    Browser,
    Lock,
    /// Close the menu, nothing else.
    Cancel,
}

struct TileDef {
    title: &'static str,
    color: Color,
    action: Action,
}

/// The System tile and app number: no app of its own any more, it opens Settings > About.
/// Wi-Fi, Bluetooth and Face ID (tiles 3, 4, 6) open their Settings pages too.
const SYSTEM_TILE: usize = 8;
const SETTINGS_PAGE_TILES: [usize; 4] = [3, 4, 6, SYSTEM_TILE];
const SYSTEM_APP: u8 = 4;

/// The most apps there can be: open apps and the like are kept as bits of a u32.
pub(super) const APPS_MAX: usize = 32;

const TILES: [TileDef; 19] = [
    TileDef { title: "Terminal", color: Color(0x45, 0x4B, 0x58), action: Action::Show(View::Terminal) },
    TileDef { title: "Camera", color: Color(0x3C, 0xA5, 0x5C), action: Action::App(2) },
    TileDef { title: "Draw", color: Color(0xE8, 0x9A, 0x2C), action: Action::Show(View::Draw) },
    TileDef { title: "Wi-Fi", color: Color(0x2F, 0x7D, 0xE1), action: Action::App(0) },
    TileDef { title: "Bluetooth", color: Color(0x1F, 0x5F, 0xC8), action: Action::App(1) },
    TileDef { title: "Sensors", color: Color(0x14, 0x9C, 0x9C), action: Action::Show(View::Sensors) },
    TileDef { title: "Face ID", color: Color(0x8E, 0x5C, 0xE0), action: Action::App(3) },
    TileDef { title: "Settings", color: Color(0x6E, 0x74, 0x7F), action: Action::Show(View::Settings) },
    TileDef { title: "System", color: Color(0x4A, 0x55, 0x68), action: Action::App(4) },
    TileDef { title: "Activity", color: Color(0x2E, 0x9E, 0x6A), action: Action::Show(View::Activity) },
    TileDef { title: "Files", color: Color(0x2A, 0x8C, 0xE8), action: Action::Show(View::Files) },
    // A Windows program's window (winapp::TILE): in the dock only while one is open.
    TileDef { title: "Windows program", color: Color(0x2B, 0x5D, 0x9E), action: Action::Show(View::Win) },
    // logapp::TILE. Not in the dock unless put there.
    TileDef { title: "System Log", color: Color(0x5B, 0x6B, 0x8C), action: Action::Show(View::Log) },
    // winapp::BROWSER: a program of its own (apps/browser), shown as a Windows program's window.
    TileDef { title: winapp::BROWSER_NAME, color: Color(0x5B, 0x5C, 0xE6), action: Action::Browser },
    // The Camera's photos and videos (galleryapp.rs).
    TileDef { title: "Gallery", color: Color(0xE0, 0x4F, 0x7F), action: Action::Show(View::Gallery) },
    // editapp::TILE.
    TileDef { title: "Text Editor", color: Color(0x1E, 0x9E, 0xB8), action: Action::Show(View::Editor) },
    // musicapp::TILE.
    TileDef { title: "Music", color: Color(0xE2, 0x3B, 0x5A), action: Action::Show(View::Music) },
    // videoapp::TILE. Not in the dock unless put there.
    TileDef { title: "Video", color: Color(0xE8, 0x7A, 0x2C), action: Action::Show(View::Video) },
    // storeapp::TILE. Not in the dock unless put there.
    TileDef { title: "zStore", color: Color(0x2F, 0x6E, 0xE6), action: Action::Show(View::Store) },
];
const _: () = assert!(TILES.len() <= APPS_MAX);

/// The apps a system may come without, by `TILES` index: their program's file, their name in
/// zStore.
fn from_store(i: usize) -> Option<(usize, &'static str)> {
    match i {
        winapp::BROWSER => Some((crate::sysfiles::BROWSER, BROWSER_NAME)),
        musicapp::TILE | videoapp::TILE => Some((crate::sysfiles::PLAYER, "Music and Video")),
        _ => None,
    }
}

/// The UI tests show every app, there or not: their pictures are the same for all copies.
static SHOW_ALL: AtomicBool = AtomicBool::new(false);

/// The shell's `uitest apps`. The dock is then a complete system's too, without the zStore
/// that a system lacking apps starts with (`deskicons::load`).
pub fn show_all(on: bool) {
    if SHOW_ALL.swap(on, Ordering::Relaxed) != on && lacks_apps() {
        deskicons::set_in_dock(storeapp::TILE, !on);
        redraw_screen();
    }
}

/// Is app `i` on this computer? Asked each time: zStore may install or remove it at any moment.
pub fn app_there(i: usize) -> bool {
    let there = match i {
        CAMERA_TILE | FACE_TILE => crate::camera::there(),
        _ => from_store(i).is_none_or(|(file, _)| crate::store::there(file)),
    };
    there || SHOW_ALL.load(Ordering::Relaxed)
}

/// Did the system come without an app that zStore has?
fn lacks_apps() -> bool {
    (0..TILES.len()).any(|i| from_store(i).is_some_and(|(file, _)| !crate::store::there(file)))
}

/// Something wants app `i`. False: it isn't here, and the person is asked whether to get it.
fn app_or_offer(i: usize) -> bool {
    if app_there(i) {
        return true;
    }
    let Some((file, name)) = from_store(i) else {
        let _ = crate::sched::spawn(move || notify(Some(i), TILES[i].title, "The camera driver (CAMDRV.EXE) is missing"));
        return false;
    };
    // (On a thread of its own: who opens an app may hold the desktop.)
    let _ = crate::sched::spawn(move || {
        ask(&format!("Get {name}?"), &format!("{name} isn't on this computer yet. You can get it for free from zStore, the app store of {}.", crate::OS_NAME), OPEN_STORE, move || storeapp::open_page(crate::store::id(file).unwrap_or("")));
    });
    false
}
/// The Gallery's tile.
const GALLERY_TILE: usize = 14;
const CAMERA_TILE: usize = 1;
const FACE_TILE: usize = 6;

/// The menu-bar menus next to GO!: name and the apps (`TILES` indexes) they list.
/// They open as folders of big icons, in the groups of `FOLDER_GROUPS`.
const FOLDERS: [(&str, &[usize]); 2] = [
    ("Control Panel", &[7, 5, 12]),
    ("Applications", &[10, 13, 1, GALLERY_TILE, musicapp::TILE, videoapp::TILE, 2, editapp::TILE, 9, 0, storeapp::TILE]),
];
/// `Desk::menu` when the open drop-down is the status control panel.
const MENU_STATUS: u8 = 255;

/// `Desk::menu` for the GO! menu (like the Apple menu).
const MENU_GO: u8 = 254;
/// `Desk::menu` for the battery menu.
const MENU_BATTERY: u8 = 253;
/// `Desk::menu` for a dock icon's menu (long press).
const MENU_DOCK: u8 = 252;
/// The long-press menu of a desktop icon.
const MENU_DESKICON: u8 = 244;
/// Dock icon menu rows (the actions are handled by row number).
/// The long-press menu of a dock icon, or of an app in a menu-bar menu.
const MENU_APPCTX: u8 = 243;
/// The long-press menu of a file or folder in Files (Copy, Cut, Paste...).
const MENU_FILECTX: u8 = 242;
/// The Gallery's menu behind More.
const MENU_GALLERY: u8 = 237;
/// A question with Cancel and a red button (Shift+Delete, Empty Bin), mid-screen.
const MENU_CONFIRM: u8 = 241;
/// After signing in: someone tried to sign in while you were away (with photos).
const MENU_SIGNIN: u8 = 239;
/// `Desk::menu` for the right-click menu on the empty desktop.
const MENU_HOMECTX: u8 = 240;
const HOME_MENU: [(&str, Action); 6] =
    [
        ("Refresh", Action::Lock),
        ("Open Files\tWin+E", Action::Lock),
        ("Open Terminal\tWin+R", Action::Lock),
        ("Change Wallpaper", Action::Lock),
        ("Display Settings", Action::Lock),
        ("Settings\tWin+I", Action::Lock),
    ];
/// Where the desktop's right-click menu opens.
static HOME_SPOT: Mutex<(usize, usize)> = Mutex::new((0, 0));
/// The top bar's menus of the app in front: MENU_APPBAR + menu number.
const MENU_APPBAR: u8 = 100;

struct Ask {
    title: String,
    body: String,
    button: &'static str,
    then: Option<alloc::boxed::Box<dyn FnOnce() + Send>>,
    /// A privacy question instead (Allow Once, Allow Always, Don't Allow): gets 0, 1 or 2.
    pick: Option<alloc::boxed::Box<dyn FnOnce(u8) + Send>>,
}
static ASK: Mutex<Option<Ask>> = Mutex::new(None);

/// Ask before something that can't be undone; `then` runs (on its own thread) if the
/// red button is pressed. For callers holding the desktop.
fn ask_in(d: &mut Desk, title: &str, body: &str, button: &'static str, then: impl FnOnce() + Send + 'static) {
    *ASK.lock() = Some(Ask { title: String::from(title), body: String::from(body), button, then: Some(alloc::boxed::Box::new(then)), pick: None });
    if d.panel.is_some() {
        close_menu_now(d);
    }
    d.panel_armed = None;
    d.menu = MENU_CONFIRM;
    draw_panel(d);
}

/// `ask_in` for callers that don't hold the desktop.
fn ask(title: &str, body: &str, button: &'static str, then: impl FnOnce() + Send + 'static) {
    let mut g = DESK.lock();
    if let Some(d) = g.as_mut() {
        ask_in(d, title, body, button, then);
    }
}

/// The button of an offer: nothing is changed or lost by it.
const SHOW_ME: &str = "Show Me";
const OPEN_STORE: &str = "Open zStore";

/// The first start from a USB stick of the image people write: where the installer is.
/// False: not now (locked, or a menu is open).
pub fn welcome() -> bool {
    let mut g = DESK.lock();
    let Some(d) = g.as_mut().filter(|d| d.panel.is_none() && view() != View::Lock) else { return false };
    let os = crate::OS_NAME;
    let body = "It runs from the USB stick, keeps your settings and files on it, and changes nothing on this Surface. If you like it, you can put it on the SSD, next to Windows: Settings, Storage, Partitions.";
    ask_in(d, &format!("Welcome to {os}"), body, SHOW_ME, || open_settings("install"));
    true
}

/// `ask` for other modules (the malware scanner's "Delete it?").
pub fn ask_confirm(title: &str, body: &str, button: &'static str, then: impl FnOnce() + Send + 'static) {
    ask(title, body, button, then);
}

/// An app wants the camera or microphone: Allow Once (0), Allow Always (1) or Don't
/// Allow (2) goes to `pick`. Shown over everything, mid-screen.
pub fn ask_permission(title: &str, body: &str, _dev: u8, pick: impl FnOnce(u8) + Send + 'static) {
    let mut g = DESK.lock();
    let Some(d) = g.as_mut() else { return };
    crate::println!("[privacy] question shown: {title}");
    *ASK.lock() = Some(Ask { title: String::from(title), body: String::from(body), button: "", then: None, pick: Some(alloc::boxed::Box::new(pick)) });
    if d.panel.is_some() {
        close_menu_now(d);
    }
    d.panel_armed = None;
    d.menu = MENU_CONFIRM;
    draw_panel(d);
}

/// The privacy question timed out: take it away.
pub fn close_permission() {
    let mut g = DESK.lock();
    let Some(d) = g.as_mut() else { return };
    if ASK.lock().as_ref().is_some_and(|a| a.pick.is_some()) {
        ASK.lock().take();
        if d.panel.is_some() && d.menu == MENU_CONFIRM {
            close_menu(d);
        }
    }
}

/// The privacy question's answer (0 once, 1 always, 2 don't allow).
fn answer_pick(d: &mut Desk, k: u8) {
    let pick = ASK.lock().take().and_then(|a| a.pick);
    crate::println!("[privacy] answered: {}", ["allow once", "always allow", "don't allow"].get(k as usize).unwrap_or(&"?"));
    close_menu(d);
    if let Some(f) = pick {
        f(k);
    }
}

/// Fingers that landed outside an open privacy question (their moves and lift are
/// swallowed too). One bit per touch slot.
static HELD_BY_QUESTION: AtomicU32 = AtomicU32::new(0);

/// A privacy question is modal, like Windows' consent prompts: while it is open a
/// touch anywhere else does nothing (the program that asked can't be used, and the
/// question isn't put away unanswered). The question is drawn again on top, in case
/// the program painted over it. Keys are held the same way in `key`.
fn permission_holds(event: TouchEvent) -> bool {
    let bit = |slot: usize| 1u32 << (slot & 31);
    match event {
        TouchEvent::Down { slot, x, y } => {
            let mut g = DESK.lock();
            let Some(d) = g.as_mut() else { return false };
            let Some(p) = d.panel else { return false };
            if d.menu != MENU_CONFIRM || !asking_permission() || p.contains(x, y) {
                return false;
            }
            HELD_BY_QUESTION.fetch_or(bit(slot), Ordering::Relaxed);
            crate::println!("[privacy] touch at {x},{y} held: answer the question first");
            draw_panel(d);
            true
        }
        TouchEvent::Move { slot, .. } => HELD_BY_QUESTION.load(Ordering::Relaxed) & bit(slot) != 0,
        TouchEvent::Up { slot } => HELD_BY_QUESTION.fetch_and(!bit(slot), Ordering::Relaxed) & bit(slot) != 0,
        #[allow(unreachable_patterns)]
        _ => false,
    }
}

/// Is the question on screen a privacy one?
fn asking_permission() -> bool {
    ASK.lock().as_ref().is_some_and(|a| a.pick.is_some())
}

/// The question's answer: run its action if `yes`, and put it away.
fn answer(d: &mut Desk, yes: bool) {
    if asking_permission() {
        return answer_pick(d, if yes { 0 } else { 2 });
    }
    let then = ASK.lock().take().and_then(|a| a.then);
    close_menu(d);
    if yes {
        if let Some(f) = then {
            crate::sched::spawn(move || f());
        }
    }
}

/// The card after signing in: failed sign-ins since, with their photos.
fn draw_signin_card(d: &mut Desk) {
    let tries = crate::photos::attempts();
    let n = (SIGNIN_NEW.load(Ordering::SeqCst) as usize).min(tries.len());
    if n == 0 {
        return;
    }
    let (big, small) = (d.big, d.small);
    let w = (d.bar * 11).min(d.sw - d.bar);
    let pad = d.bar / 2;
    let th = d.bar * 3 / 2;
    let rows = n.min(2);
    let bh = d.bar;
    let h = pad + big.val() + pad / 3 + small.val() + pad + rows * (th + pad / 2) + pad / 2 + bh + pad;
    let (x, y) = (d.sw.saturating_sub(w + d.bar / 3), d.top + d.bar / 4);
    let first = menu_begin(d, Rect { x, y, w, h });
    d.bar_hits.retain(|(_, t)| !in_menu(t));
    framebuffer::with_console(|c| c.draw_text_over(x + pad, y + pad, "Someone tried to sign in", colors::TEXT, big, true));
    let sub = if n == 1 { String::from("1 attempt while you were away") } else { format!("{n} attempts while you were away") };
    framebuffer::with_console(|c| c.draw_text_over(x + pad, y + pad + big.val() + pad / 3, &sub, Color(0xC0, 0xC4, 0xCE), small, false));
    let mut ry = y + pad + big.val() + pad / 3 + small.val() + pad;
    for t in tries.iter().take(rows) {
        crate::photos::draw_rect_px(&t.px, t.w, t.h, x + pad, ry, th, th);
        let tx = x + pad + th + pad / 2;
        let what = t.what();
        let when = format!("{}, {} camera", t.when(), if t.ir { "IR" } else { "front" });
        framebuffer::with_console(|c| {
            c.draw_text_over(tx, ry + th / 2 - small.val() - 2, &what, colors::TEXT, small, true);
            c.draw_text_over(tx, ry + th / 2 + 4, &when, Color(0xB0, 0xB4, 0xC0), small, false);
        });
        ry += th + pad / 2;
    }
    let by = ry + pad / 2;
    let bw = (w - pad * 3) / 2;
    for (k, (label, color, fg)) in [("See Photos", accent(), colors::TEXT), ("Delete All", Color(0x3A, 0x3E, 0x4C), Color(0xFF, 0x6E, 0x64))].iter().enumerate() {
        let r = Rect { x: x + pad + k * (bw + pad), y: by, w: bw, h: bh };
        let down = d.pressed.iter().any(|p| *p == Some(Target::PanelItem(k as u8)));
        let col = if down { Color(color.0 / 2 + 20, color.1 / 2 + 20, color.2 / 2 + 20) } else { *color };
        round_rect(r.x, r.y, r.w, r.h, bh / 3, col);
        let lw = framebuffer::text_width(label, small, true);
        framebuffer::with_console(|c| c.draw_text_over(r.x + (r.w.saturating_sub(lw)) / 2, r.y + (r.h - small.val()) / 2, label, *fg, small, true));
        d.bar_hits.push((r, Target::PanelItem(k as u8)));
    }
    menu_end(d, first);
}

/// How many photos the sign-in card shows.
static SIGNIN_NEW: AtomicU32 = AtomicU32::new(0);

fn show_signin_card(n: u32) {
    SIGNIN_NEW.store(n, Ordering::SeqCst);
    let mut g = DESK.lock();
    let Some(d) = g.as_mut() else { return };
    if view() == View::Lock {
        return;
    }
    if d.panel.is_some() {
        close_menu_now(d);
    }
    d.panel_armed = None;
    d.menu = MENU_SIGNIN;
    draw_panel(d);
}

/// The Camera app took a profile photo (Settings > Account > Take Photo): back to Settings.
pub fn profile_photo_taken() {
    camera_saved("Profile photo saved");
    settings::reopen_sheet();
    open_settings("account");
}

/// Show Files (Settings' "From Files" for a profile photo).
pub fn open_files_view() {
    show(View::Files);
}

/// Settings' Take Photo: the Camera app, taking person `i`'s profile photo.
pub fn take_profile_photo(i: usize) {
    crate::photos::start_profile_photo(i);
    if let Some(k) = TILES.iter().position(|t| t.title == "Camera") {
        let _ = crate::sched::spawn(move || open_tile(k));
    }
}

fn draw_confirm(d: &mut Desk) {
    let (title, body, button, pick) = match ASK.lock().as_ref() {
        Some(a) => (a.title.clone(), a.body.clone(), a.button, a.pick.is_some()),
        None => return,
    };
    let (big, small) = (d.big, d.small);
    let w = (d.bar * 10).min(d.sw - d.bar);
    let pad = d.bar / 2;
    // Words wrapped to the box (a question can name a long web address).
    let wrap = |text: &str, font, bold| {
        let mut lines: Vec<String> = Vec::new();
        for word in text.split(' ') {
            match lines.last_mut() {
                Some(l) if framebuffer::text_width(&format!("{l} {word}"), font, bold) + pad * 2 <= w => {
                    l.push(' ');
                    l.push_str(word);
                }
                _ => lines.push(String::from(word)),
            }
        }
        lines
    };
    let (heads, lines) = (wrap(&title, big, true), wrap(&body, small, false));
    let hh = big.val() + big.val() / 4;
    let head_h = big.val() + (heads.len() - 1) * hh;
    let lh = small.val() + small.val() / 3;
    let bh = d.bar * 5 / 4;
    // A privacy question: three buttons, one above the other.
    let buttons_h = if pick { 3 * bh + 2 * (pad / 2) } else { bh };
    let h = pad + head_h + pad / 2 + lines.len() * lh + pad + buttons_h + pad;
    let (x, y) = ((d.sw - w) / 2, (d.sh.saturating_sub(h)) / 2);
    let first = menu_begin(d, Rect { x, y, w, h });
    d.bar_hits.retain(|(_, t)| !in_menu(t));
    for (k, l) in heads.iter().enumerate() {
        let tw = framebuffer::text_width(l, big, true);
        framebuffer::with_console(|c| c.draw_text_over(x + (w.saturating_sub(tw)) / 2, y + pad + k * hh, l, colors::TEXT, big, true));
    }
    let mut ty = y + pad + head_h + pad / 2;
    for l in &lines {
        let lw = framebuffer::text_width(l, small, false);
        framebuffer::with_console(|c| c.draw_text_over(x + (w.saturating_sub(lw)) / 2, ty, l, Color(0xC0, 0xC4, 0xCE), small, false));
        ty += lh;
    }
    let by = ty + pad;
    if pick {
        let rows = [("Allow Once", Color(0x3A, 0x3E, 0x4C), colors::TEXT), ("Allow Always", accent(), colors::TEXT), ("Don't Allow", Color(0x3A, 0x3E, 0x4C), Color(0xFF, 0x6E, 0x64))];
        for (k, (label, color, fg)) in rows.iter().enumerate() {
            let r = Rect { x: x + pad, y: by + k * (bh + pad / 2), w: w - 2 * pad, h: bh };
            let down = d.pressed.iter().any(|p| *p == Some(Target::PanelItem(k as u8)));
            let col = if down { Color(color.0 / 2 + 20, color.1 / 2 + 20, color.2 / 2 + 20) } else { *color };
            round_rect(r.x, r.y, r.w, r.h, bh / 3, col);
            let lw = framebuffer::text_width(label, small, true);
            framebuffer::with_console(|c| c.draw_text_over(r.x + (r.w.saturating_sub(lw)) / 2, r.y + (r.h - small.val()) / 2, label, *fg, small, true));
            d.bar_hits.push((r, Target::PanelItem(k as u8)));
        }
        return menu_end(d, first);
    }
    let bw = (w - pad * 3) / 2;
    // An offer isn't red.
    let (no, yes) = if matches!(button, SHOW_ME | OPEN_STORE) { ("Later", accent()) } else { ("Cancel", IOS_RED) };
    for (k, (label, color)) in [(no, Color(0x3A, 0x3E, 0x4C)), (button, yes)].iter().enumerate() {
        let r = Rect { x: x + pad + k * (bw + pad), y: by, w: bw, h: bh };
        let down = d.pressed.iter().any(|p| *p == Some(Target::PanelItem(k as u8)));
        let col = if down { Color(color.0 / 2 + 20, color.1 / 2 + 20, color.2 / 2 + 20) } else { *color };
        round_rect(r.x, r.y, r.w, r.h, bh / 3, col);
        let lw = framebuffer::text_width(label, small, true);
        framebuffer::with_console(|c| c.draw_text_over(r.x + (r.w.saturating_sub(lw)) / 2, r.y + (r.h - small.val()) / 2, label, colors::TEXT, small, true));
        d.bar_hits.push((r, Target::PanelItem(k as u8)));
    }
    menu_end(d, first);
}

/// The rows of an app's long-press menu (dock or Applications menu). Built once per
/// combination and kept, since menus hand out `'static` rows.
fn app_menu(app: usize, from_dock: bool) -> &'static [(&'static str, Action)] {
    if app == PROGRAM_CTX {
        // An installed Windows program (from the Applications menu).
        static MADE: Mutex<[Option<&'static [(&'static str, Action)]>; 4]> = Mutex::new([None; 4]);
        let name = PROG_CTX.lock().clone();
        let docked = deskicons::program_in_dock(&name);
        let on_desk = deskicons::has_program(&name);
        let key = docked as usize | (on_desk as usize) << 1;
        let mut made = MADE.lock();
        return *made[key].get_or_insert_with(|| {
            let mut v = alloc::vec![("Open", Action::Lock), (if docked { "Remove from Dock" } else { "Add to Dock" }, Action::Lock)];
            if !on_desk {
                v.push(("Add to Desktop", Action::Lock));
            }
            v.push(("Uninstall...", Action::Lock));
            alloc::boxed::Box::leak(v.into_boxed_slice())
        });
    }
    if app >= deskicons::DOCK_FOLDER {
        const FOLDER: [(&str, Action); 2] = [("Open", Action::Lock), ("Remove from Dock", Action::Lock)];
        return &FOLDER;
    }
    static MADE: Mutex<[Option<&'static [(&'static str, Action)]>; 16]> = Mutex::new([None; 16]);
    let running = is_running(app) && from_dock;
    let docked = deskicons::in_dock(app);
    let on_desk = deskicons::has_app(app);
    let key = from_dock as usize | (running as usize) << 1 | (docked as usize) << 2 | (on_desk as usize) << 3;
    let mut made = MADE.lock();
    *made[key].get_or_insert_with(|| {
        let mut v = alloc::vec![("Open", Action::Lock)];
        if from_dock {
            v.push(("Split View", Action::Lock));
        }
        if running {
            v.push(("Quit", Action::Lock));
        }
        v.push((if docked { "Remove from Dock" } else { "Add to Dock" }, Action::Lock));
        if !on_desk {
            v.push(("Add to Desktop", Action::Lock));
        }
        alloc::boxed::Box::leak(v.into_boxed_slice())
    })
}

/// Do what row `label` of an app's long-press menu says. Returns the screen to show
/// (and whether the menu should just close).
fn app_menu_pick(d: &mut Desk, app: usize, label: &str) -> Option<View> {
    if app == PROGRAM_CTX {
        let name = PROG_CTX.lock().clone();
        match label {
            "Open" => run_program(&name),
            "Add to Dock" | "Remove from Dock" => deskicons::set_program_in_dock(&name, label == "Add to Dock"),
            "Add to Desktop" => {
                deskicons::add(deskicons::Item::Program(name));
            }
            "Uninstall..." => {
                // The question opens once this menu has closed.
                crate::sched::spawn(move || ask_uninstall(alloc::vec![name]));
            }
            _ => {}
        }
        return None;
    }
    if app >= deskicons::DOCK_FOLDER {
        let n = app - deskicons::DOCK_FOLDER;
        if label == "Open" {
            return deskicons::open_dock_folder(n);
        }
        if label == "Remove from Dock" {
            deskicons::remove_dock_folder(n);
        }
        return None;
    }
    match label {
        "Open" | "Split View" => {
            if label == "Split View" {
                // Split View: the app on screen on the left, this one on the right.
                if let Some(cur) = current_tile().filter(|&c| c != app && split_ok(c) && split_ok(app)) {
                    *SPLIT.lock() = Some((cur, app, d.w / 2));
                }
            }
            let mut none = None;
            run_action(TILES[app].action, app as u8, &mut none)
        }
        "Quit" => quit_app(app),
        "Remove from Dock" | "Add to Dock" => {
            deskicons::set_in_dock(app, label == "Add to Dock");
            None
        }
        "Add to Desktop" => {
            deskicons::add(deskicons::Item::App(app as u8));
            None
        }
        _ => None,
    }
}

// ---- installed Windows programs (crate::install) ----

/// `APPCTX` app number for an installed program's menu (its name in `PROG_CTX`).
const PROGRAM_CTX: usize = 1000;
static PROG_CTX: Mutex<String> = Mutex::new(String::new());
/// Applications menu rows past the apps: programs (+ index), Install..., App Manager.
const ROW_PROGRAM: u8 = 100;
/// The whole names of the open folder's icons (`Target::PanelItem`), for tips.rs.
static FOLDER_NAMES: Mutex<Vec<(u8, String)>> = Mutex::new(Vec::new());
const ROW_INSTALL: u8 = 150;
const ROW_MANAGER: u8 = 151;
/// The Applications menu (`FOLDERS` index) lists the installed programs too.
const APPS_FOLDER: usize = 1;

/// Start installed Windows program `name` (desktop icon, dock, Applications menu).
pub(super) fn run_program(name: &str) {
    let n = String::from(name);
    crate::sched::spawn(move || {
        if let Err(e) = crate::install::run(&n, "") {
            notify(Some(winapp::TILE), "Windows programs", &e);
        }
    });
}

/// Program `name` was uninstalled: its desktop icon and dock entry go (called by
/// `crate::install`, never with the desktop held). Returns how many went.
pub fn program_removed(name: &str) -> usize {
    let n = deskicons::forget_program(name);
    if n > 0 {
        {
            let mut g = DESK.lock();
            if let Some(d) = g.as_mut() {
                if d.panel.is_none() {
                    draw_dock(d);
                }
            }
        }
        deskicons::refresh();
    }
    n
}

/// Ask, then uninstall programs `names` (Applications menu, App Manager).
pub fn ask_uninstall(names: Vec<String>) {
    if names.is_empty() {
        return;
    }
    let (title, body) = if names.len() == 1 {
        (format!("Uninstall {}?", names[0]), String::from("Its files, saved data, settings, registry keys and shortcuts are all removed. This can't be undone."))
    } else {
        (format!("Uninstall {} programs?", names.len()), format!("{}: their files, saved data, settings, registry keys and shortcuts are all removed. This can't be undone.", names.join(", ")))
    };
    ask(&title, &body, "Uninstall", move || uninstall_now(names));
}

/// Uninstall `names` one after another (own thread) and say how it went.
pub fn uninstall_now(names: Vec<String>) {
    UNINSTALLING.lock().extend(names.iter().cloned());
    crate::install::GENERATION.fetch_add(1, Ordering::Relaxed);
    let (mut ok, mut bad) = (Vec::new(), Vec::new());
    for n in &names {
        match crate::install::uninstall(n) {
            Ok(r) if r.left.is_empty() => {
                crate::println!("uninstall {n}: {} files, data {}, {} registry keys, {} settings; record removed", r.files, r.data, r.keys, r.settings);
                ok.push(n.clone());
            }
            Ok(r) => {
                crate::println!("uninstall {n}: {} left: {}", r.left.len(), r.left.join("; "));
                bad.push(format!("{n} (some parts were left; see App Manager)"));
            }
            Err(e) => {
                crate::println!("uninstall {n}: {e}");
                bad.push(format!("{n}: {e}"));
            }
        }
        UNINSTALLING.lock().retain(|x| x != n);
    }
    crate::install::GENERATION.fetch_add(1, Ordering::Relaxed);
    if !ok.is_empty() {
        notify(Some(winapp::TILE), "Uninstalled", &format!("{} removed completely.", ok.join(", ")));
    }
    if !bad.is_empty() {
        notify(Some(winapp::TILE), "Uninstall", &bad.join(". "));
    }
}

/// Programs being uninstalled right now (the App Manager greys them).
pub(super) static UNINSTALLING: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Put the open menu away at once (no fade), for when what was under it changes
/// right after (the dock gets shorter, an icon goes from the desktop).
fn close_menu_now(d: &mut Desk) {
    settle_menu_fade();
    MENU_GEN.fetch_add(1, Ordering::SeqCst);
    if let Some((a, under, _)) = d.under.take() {
        with_over(|c| c.write_rect(a.x, a.y, a.w, a.h, &under, true));
    }
    d.panel = None;
    *PANEL_AREA.lock() = None;
    d.panel_armed = None;
    d.bar_hits.retain(|(_, t)| !in_menu(t));
    draw_menu_bar(d);
}

/// Put the open menu away at once (no fade) and open menu `m` instead.
fn swap_menu(d: &mut Desk, m: u8) {
    settle_menu_fade();
    if let Some((a, under, _)) = d.under.take() {
        with_over(|c| c.write_rect(a.x, a.y, a.w, a.h, &under, true));
    }
    d.panel = None;
    *PANEL_AREA.lock() = None;
    d.bar_hits.retain(|(_, t)| !in_menu(t));
    d.menu = m;
    draw_panel(d);
}

/// Long-press menus: which app, where (x, y), when the finger went down on a menu
/// row, and which row.
static APPCTX: Mutex<(usize, usize, usize)> = Mutex::new((0, 0, 0));
static ROW_DOWN: Mutex<(u64, u8)> = Mutex::new((0, 0));

/// The GO! menu, and the rows a separator follows.
const GO_MENU: [(&str, Action); 7] = [
    ("Home", Action::Show(View::Home)),
    ("About Zarus OS", Action::App(4)),
    ("Settings...", Action::Show(View::Settings)),
    ("Sleep", Action::Cmd("sleep")),
    ("Restart...", Action::Confirm("reboot")),
    ("Shut Down...", Action::Confirm("shutdown")),
    ("Lock Screen", Action::Lock),
];
const GO_SEPARATORS: [usize; 2] = [2, 5];
/// GO! while an app is open: Control Panel and Applications move in from the bar.
/// Force Quit ends that app and the programs it started (`appmenu`).
const GO_MENU_APP: [(&str, Action); 10] = [
    ("Control Panel", Action::Cmd("")),
    ("Applications", Action::Cmd("")),
    ("Home", Action::Show(View::Home)),
    ("About Zarus OS", Action::App(4)),
    ("Settings...", Action::Show(View::Settings)),
    ("Force Quit", Action::Confirm(appmenu::FORCE_QUIT)),
    ("Sleep", Action::Cmd("sleep")),
    ("Restart...", Action::Confirm("reboot")),
    ("Shut Down...", Action::Confirm("shutdown")),
    ("Lock Screen", Action::Lock),
];
const GO_SEPARATORS_APP: [usize; 4] = [1, 4, 5, 8];
const PANEL_SEPARATORS: [usize; 1] = [0];

/// `Desk::menu` for the power menu (power button held), in the middle of the screen.
const MENU_POWER: u8 = 251;
// ---- notifications ----

/// A banner sliding down at the top, and Notification Centre (swipe down from the
/// top-left corner) listing the recent ones.
const MENU_BANNER: u8 = 248;
const MENU_NOTES: u8 = 247;
/// The volume (or brightness) pill, levels.rs.
const MENU_LEVEL: u8 = 238;
/// Notification Centre's "Clear" button (PanelItem number).
const NOTES_CLEAR: u8 = 200;
/// ... and its "Settings" button.
const NOTES_SETTINGS: u8 = 201;
const NOTES_KEEP: usize = 30;
const BANNER_MS: u64 = 4000;

struct Note {
    id: u64,
    /// Who sent it (notices::SOURCES).
    source: usize,
    /// The app it is about (`TILES` index): its icon, and tapping it opens the app.
    tile: Option<usize>,
    title: String,
    body: String,
    at: Option<(u8, u8)>,
}
static NOTES: Mutex<Vec<Note>> = Mutex::new(Vec::new());
/// The notification the banner shows: a later silent one doesn't take its place.
static BANNER: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Post a notification: kept in Notification Centre and shown as a banner for a
/// few seconds (unless a menu is open).
/// A key while the screenshot editor or a snip is open (Escape closes it). True:
/// taken.
pub fn overlay_key(key: crate::xhci::Key) -> bool {
    use crate::xhci::Key;
    if !STARTED.load(Ordering::Relaxed) {
        return false;
    }
    if shotedit::key(key) || (galleryapp::show_open() && galleryapp::key(key)) {
        return true;
    }
    // A question on screen: Enter says yes, Escape (or the ` key some keyboards send
    // for it) says no.
    let mut g = DESK.lock();
    let Some(d) = g.as_mut() else { return false };
    if d.panel.is_some() && d.menu == MENU_CONFIRM {
        match key {
            Key::Enter if !asking_permission() => answer(d, true),
            Key::Escape | Key::Char('`') => answer(d, false),
            _ => {}
        }
        return true;
    }
    false
}

/// Once a second: a screen left frozen for 10 s with nothing on purpose holding it
/// (a screen change that never finished) is shown again, so it can't look hung.
pub fn unstick_screen() {
    if !STARTED.load(Ordering::Relaxed) || shotedit::open() || galleryapp::show_open() {
        return;
    }
    let ms = framebuffer::with_console(|c| c.frozen_ms()).unwrap_or(0);
    if ms > 10_000 {
        framebuffer::with_console(|c| {
            c.set_frozen(false);
            let (w, h) = (c.width(), c.height());
            c.show_rect(0, 0, w, h);
        });
        let (f, l) = framebuffer::with_console(|c| c.last_freeze()).unwrap_or(("?", 0));
        crate::println!("screen: was frozen for {} s with nothing holding it (last frozen at {f}:{l}); showing it again", ms / 1000);
    }
}

/// Is the desktop up, and does it still answer (safeupdate.rs asks after an update)?
pub fn answers() -> bool {
    STARTED.load(Ordering::Relaxed) && !crate::bootanim::playing() && DESK.try_lock().is_some_and(|d| d.is_some()) && framebuffer::with_console(|c| c.frozen_ms()).is_some_and(|ms| ms < 10_000)
}

/// A note from the power code (Low Power Mode and so on).
pub fn notify_power(body: &str) {
    notify(Some(7), "Battery", body);
}

pub fn notify(tile: Option<usize>, title: &str, body: &str) {
    // The card shows the app's own icon: found by its name when not given.
    let tile = tile.or_else(|| {
        let t = title.to_ascii_lowercase();
        TILES.iter().position(|d| !d.title.is_empty() && t.starts_with(&d.title.to_ascii_lowercase()))
    });
    notify_from(crate::notices::source(tile, title), tile, title, body);
}

/// Settings > Notifications, Try it: one from source `k`, to see and hear what it does.
fn try_note(k: usize) {
    let s = &crate::notices::SOURCES[k];
    let tile = TILES.iter().position(|t| t.title == s.name);
    crate::sound::notify_again();
    notify_from(k, tile, s.name, "This is how a notification from here looks.");
}

fn notify_from(source: usize, tile: Option<usize>, title: &str, body: &str) {
    let (how, heard) = crate::notices::count(source);
    if how == crate::notices::OFF {
        crate::println!("notification (off): {title}: {body}");
        return;
    }
    static NEXT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    {
        let mut n = NOTES.lock();
        n.push(Note { id, source, tile, title: String::from(title), body: String::from(body), at: time::clock() });
        if n.len() > NOTES_KEEP {
            n.remove(0);
        }
    }
    crate::println!("notification: {title}: {body}");
    UNREAD.store(true, Ordering::Relaxed);
    if !STARTED.load(Ordering::Relaxed) {
        return;
    }
    if heard {
        crate::sound::notify(crate::notices::tune(source));
    }
    // The dot in the menu bar, and a card only from the apps that may pop up
    // (Settings > Notifications).
    crate::sched::spawn(move || {
        let generation = {
            let mut g = DESK.lock();
            let Some(d) = g.as_mut() else { return };
            if d.panel.is_some() && d.menu == MENU_NOTES {
                draw_panel(d);
            } else if view() != View::Lock && floating::bar_shown() {
                draw_menu_bar(d);
            }
            // No card over the lock screen, an open menu or a window being dragged.
            if how != crate::notices::POPUP || view() == View::Lock || (d.panel.is_some() && d.menu != MENU_BANNER) || DRAG.lock().is_some() || !NOTES.lock().iter().any(|n| n.id == id) {
                return;
            }
            BANNER.store(id, Ordering::Relaxed);
            d.panel_armed = None;
            d.menu = MENU_BANNER;
            draw_panel(d);
            MENU_GEN.load(Ordering::SeqCst)
        };
        crate::sched::sleep_ms(BANNER_MS);
        let mut g = DESK.lock();
        let Some(d) = g.as_mut() else { return };
        // Still this banner (not a newer one, not another menu): slide it away.
        if d.panel.is_some() && d.menu == MENU_BANNER && MENU_GEN.load(Ordering::SeqCst) == generation && !d.pressed.iter().any(|p| p.is_some()) {
            close_menu(d);
        }
    });
}

/// One notification card: icon, title, body, time. Returns nothing; draws on glass.
fn draw_note_card(d: &Desk, r: Rect, n: &Note, pressed: bool) {
    let (big, small) = (d.big, d.small);
    let rad = r.h / 4;
    let under = menu_frost_at(d, r.x + r.w / 2, r.y);
    let bg = if pressed { Color(0x4A, 0x4E, 0x5A) } else { Color(0x33, 0x36, 0x40) };
    aa_round(r.x, r.y, r.w, r.h, rad, bg, under);
    let icon = r.h * 3 / 5;
    let pad = (r.h - icon) / 2;
    draw_icon_on(r.x + pad, r.y + pad, icon, n.tile.unwrap_or(8), false, None, Some(bg));
    let tx = r.x + pad * 2 + icon;
    let when = match n.at {
        Some((h, m)) => crate::prefs::time_text(h, m),
        None => String::new(),
    };
    let ww = framebuffer::text_width(&when, small, false);
    // Body cut to fit one line.
    let room = r.w.saturating_sub(tx - r.x + pad);
    let mut body = n.body.clone();
    if framebuffer::text_width(&body, small, false) > room {
        // Shorten the text itself, then add "..." once (adding it inside the loop
        // made the length flip back and forth forever and froze the desktop).
        let dots = framebuffer::text_width("...", small, false);
        while !body.is_empty() && framebuffer::text_width(&body, small, false) + dots > room {
            body.pop();
        }
        body.push_str("...");
    }
    framebuffer::with_console(|c| {
        c.draw_text_over(tx, r.y + r.h / 2 - big.val() + 2, &n.title, colors::TEXT, big, true);
        c.draw_text_over(tx, r.y + r.h / 2 + 4, &body, colors::DIM, small, false);
        c.draw_text_over(r.x + r.w - pad - ww, r.y + pad, &when, colors::DIM, small, false);
    });
}

fn draw_banner(d: &mut Desk) {
    let notes = NOTES.lock();
    let id = BANNER.load(Ordering::Relaxed);
    let Some(n) = notes.iter().find(|n| n.id == id) else { return };
    let rh = d.bar;
    let w = (char_w(d.small) * 46).min(d.w - rh);
    let h = rh * 3 / 2;
    let x = (d.w - w) / 2;
    let y = d.top + rh / 6;
    let first = menu_begin(d, Rect { x, y, w, h });
    d.bar_hits.retain(|(_, t)| !in_menu(t));
    let r = Rect { x, y, w, h };
    draw_note_card(d, r, n, d.pressed.iter().any(|p| *p == Some(Target::PanelItem(0))));
    d.bar_hits.push((r, Target::PanelItem(0)));
    drop(notes);
    menu_end(d, first);
}

/// Notifications came in since the list was last looked at (the dot is blue).
static UNREAD: AtomicBool = AtomicBool::new(false);

fn draw_notes(d: &mut Desk) {
    UNREAD.store(false, Ordering::Relaxed);
    let notes = NOTES.lock();
    let rh = d.bar;
    let gap = (rh / 4).max(8);
    let card_h = rh * 3 / 2;
    let w = (char_w(d.small) * 46).min(d.w - rh);
    let shown = notes.len().min(6);
    let head = rh;
    let h = head + gap + shown.max(1) * (card_h + gap) + gap;
    // Under the notification dot, at the right (it opens from there).
    let (x, y) = (d.sw.saturating_sub(w + rh / 4), d.top + rh / 8);
    let first = menu_begin(d, Rect { x, y, w, h });
    d.bar_hits.retain(|(_, t)| !in_menu(t));
    let (big, small) = (d.big, d.small);
    framebuffer::with_console(|c| c.draw_text_over(x + gap * 2, y + gap + (head - big.val()) / 2, "Notifications", colors::TEXT, big, true));
    let mut right = x + w - gap;
    for (name, k) in [("Clear", NOTES_CLEAR), ("Settings", NOTES_SETTINGS)] {
        if k == NOTES_CLEAR && notes.is_empty() {
            continue;
        }
        let cw = framebuffer::text_width(name, small, true) + gap * 3;
        let cr = Rect { x: right - cw, y: y + gap + (head - small.val() * 2) / 2, w: cw, h: small.val() * 2 };
        let down = d.pressed.iter().any(|p| *p == Some(Target::PanelItem(k)));
        let under = menu_frost_at(d, cr.x, cr.y);
        aa_round(cr.x, cr.y, cr.w, cr.h, cr.h / 2, if down { Color(0x55, 0x59, 0x66) } else { Color(0x3A, 0x3D, 0x48) }, under);
        framebuffer::with_console(|c| c.draw_text_over(cr.x + gap * 3 / 2, cr.y + (cr.h - small.val()) / 2, name, colors::TEXT, small, true));
        d.bar_hits.push((cr, Target::PanelItem(k)));
        right = cr.x - gap;
    }
    if notes.is_empty() {
        framebuffer::with_console(|c| c.draw_text_over(x + gap * 2, y + head + gap + (card_h - small.val()) / 2, "No notifications", colors::DIM, small, false));
    }
    for (k, n) in notes.iter().rev().take(shown).enumerate() {
        let r = Rect { x: x + gap, y: y + head + gap + k * (card_h + gap), w: w - 2 * gap, h: card_h };
        draw_note_card(d, r, n, d.pressed.iter().any(|p| *p == Some(Target::PanelItem(k as u8))));
        d.bar_hits.push((r, Target::PanelItem(k as u8)));
    }
    drop(notes);
    menu_end(d, first);
}

/// The last few of source `k`, newest first: title, text and when.
pub(crate) fn latest_notes(k: usize, most: usize) -> Vec<(String, String, String)> {
    let when = |n: &Note| n.at.map_or(String::new(), |(h, m)| crate::prefs::time_text(h, m));
    NOTES.lock().iter().rev().filter(|n| n.source == k).take(most).map(|n| (n.title.clone(), n.body.clone(), when(n))).collect()
}

fn open_notes() {
    let mut g = DESK.lock();
    let Some(d) = g.as_mut() else { return };
    d.panel_armed = None;
    d.menu = MENU_NOTES;
    draw_panel(d);
}

/// A tap on a banner or a notification: open its app (or Notification Centre).
fn note_action(d: &mut Desk, k: u8) -> Option<View> {
    if d.menu == MENU_NOTES && k == NOTES_CLEAR {
        NOTES.lock().clear();
        // Nothing left: the list and the dot go.
        close_menu(d);
        draw_menu_bar(d);
        return None;
    }
    if d.menu == MENU_NOTES && k == NOTES_SETTINGS {
        settings::set_page(settings::P_NOTICES);
        drop_menu(d);
        return Some(View::Settings);
    }
    let tile = {
        let notes = NOTES.lock();
        let n = if d.menu == MENU_BANNER { notes.iter().find(|n| n.id == BANNER.load(Ordering::Relaxed)) } else { notes.iter().rev().nth(k as usize) };
        n.map(|n| n.tile)
    };
    match tile {
        Some(Some(i)) => {
            let mut none = None;
            let v = run_action(TILES[i].action, i as u8, &mut none);
            drop_menu(d);
            if v.is_none() {
                close_menu(d);
            }
            v
        }
        _ => {
            if d.menu == MENU_BANNER {
                d.menu = MENU_NOTES;
                draw_panel(d);
            } else {
                close_menu(d);
            }
            None
        }
    }
}

// ---- Split View ----

/// Two apps side by side: (left tile, right tile, divider x). The app in use is live;
/// the other side shows its window as it last looked, and a tap there switches.
static SPLIT: Mutex<Option<(usize, usize, usize)>> = Mutex::new(None);
/// Each app's window as last drawn in Split View, with where it was.
static SPLIT_PICS: Mutex<[Option<(Rect, Vec<u32>)>; APPS_MAX]> = Mutex::new([const { None }; APPS_MAX]);

/// Shell: `split A B` (TILES numbers) puts two apps side by side, `split off` ends it.
pub fn split_cmd(a: Option<usize>, b: Option<usize>) -> String {
    let (Some(a), Some(b)) = (a, b) else {
        let was = SPLIT.lock().take().is_some();
        if was {
            *NEXT_ANIM.lock() = Anim::None;
            show(view());
        }
        return String::from("split view off");
    };
    if a == b || a >= TILES.len() || b >= TILES.len() || !split_ok(a) || !split_ok(b) {
        return String::from("split A B: two different apps, not the Terminal (0)");
    }
    let w = DESK.lock().as_ref().map_or(0, |d| d.w);
    *SPLIT.lock() = Some((a, b, w / 2));
    // Open the left one, then the right one (so both have a picture).
    for t in [a, b] {
        let mut none = None;
        if let Some(v) = run_action(TILES[t].action, t as u8, &mut none) {
            *NEXT_ANIM.lock() = Anim::None;
            show(v);
        }
    }
    format!("split view: {} | {}", TILES[a].title, TILES[b].title)
}

/// The Terminal keeps the whole screen (its text is laid out for it).
fn split_ok(tile: usize) -> bool {
    // (The browser's window is a Windows program's, whose tile this isn't.)
    tile != 0 && tile != winapp::BROWSER
}

/// The other app of the split this tile is in.
fn split_other(tile: usize) -> Option<usize> {
    match *SPLIT.lock() {
        Some((l, r, _)) if l == tile => Some(r),
        Some((l, r, _)) if r == tile => Some(l),
        _ => None,
    }
}

fn split_gap(d: &Desk) -> usize {
    (d.bar / 4).max(10)
}

/// Where an app's side is: (left, right) rectangles below the menu bar.
fn split_rects(d: &Desk, div: usize) -> (Rect, Rect) {
    let g = split_gap(d);
    let (y, h) = (d.top, d.h - d.top);
    (Rect { x: 0, y, w: div - g / 2, h }, Rect { x: div + g / 2, y, w: d.w - div - g / 2, h })
}

/// The live app's frame when it is in Split View.
fn split_frame(d: &Desk) -> Option<Rect> {
    let (l, r, div) = (*SPLIT.lock())?;
    let cur = current_tile()?;
    let (lr, rr) = split_rects(d, div);
    if cur == l {
        Some(lr)
    } else if cur == r {
        Some(rr)
    } else {
        None
    }
}

fn save_split_pic(tile: usize) {
    settle_menu_fade();
    if split_other(tile).is_none() {
        return;
    }
    let Some(f) = DESK.lock().as_ref().map(|d| d.frame) else { return };
    if let Some(pic) = framebuffer::with_console(|c| c.grab(f.x, f.y, f.w, f.h)) {
        SPLIT_PICS.lock()[tile] = Some((f, pic));
    }
}

/// After the live app is drawn: the other side and the divider.
fn draw_split_rest(d: &mut Desk) {
    let Some(cur) = current_tile() else { return };
    let Some(other) = split_other(cur) else { return };
    let Some((l, _, div)) = *SPLIT.lock() else { return };
    let (lr, rr) = split_rects(d, div);
    let side = if other == l { lr } else { rr };
    let pics = SPLIT_PICS.lock();
    match pics[other].as_ref() {
        Some((r, pic)) if r.w == side.w && r.h == side.h => {
            framebuffer::with_console(|c| c.put_part(pic, r.w, side.x, side.y, side.x, side.y, side.x + side.w, side.y + side.h));
        }
        _ => {
            // Not seen at this size yet: its icon and name until it is used.
            let bg = Color(0x1E, 0x22, 0x2C);
            framebuffer::with_console(|c| c.fill_rect(side.x, side.y, side.w, side.h, bg));
            let icon = d.bar * 2;
            let (ix, iy) = (side.x + (side.w - icon) / 2, side.y + side.h / 2 - icon);
            draw_icon_on(ix, iy, icon, other, false, None, Some(bg));
            let t = TILES[other].title;
            let tw = framebuffer::text_width(t, d.big, true);
            framebuffer::with_console(|c| c.draw_text_over(side.x + (side.w - tw) / 2, iy + icon + d.bar / 3, t, colors::TEXT, d.big, true));
        }
    }
    drop(pics);
    d.app_hits.push((side, Target::SplitOther));
    d.split_x = div as i32;
    draw_split_divider(d, div, false);
    let g = split_gap(d);
    d.app_hits.insert(0, (Rect { x: div.saturating_sub(g * 2), y: d.top, w: g * 4, h: d.h - d.top }, Target::SplitDivider));
}

/// The divider between the two sides, with a handle in the middle.
fn draw_split_divider(d: &Desk, div: usize, active: bool) {
    let g = split_gap(d);
    let hl = d.bar * 3 / 2;
    framebuffer::with_console(|c| {
        c.fill_rect(div - g / 2, d.top, g, d.h - d.top, Color(0x0B, 0x0D, 0x12));
    });
    let hw = (g / 2).max(4);
    let col = if active { colors::ACCENT } else { Color(0x8A, 0x8F, 0x9A) };
    aa_round(div - hw / 2, d.top + (d.h - d.top - hl) / 2, hw, hl, hw / 2, col, Color(0x0B, 0x0D, 0x12));
    framebuffer::with_console(|c| c.show_rect(div - g / 2, d.top, g, d.h - d.top));
}

/// Dragging the divider: it follows the finger; the sides are laid out when it lifts.
fn split_divider_move(d: &mut Desk, x: i32) {
    let w = d.w as i32;
    let x = x.clamp(w / 4, w * 3 / 4);
    let g = split_gap(d) as i32;
    if (x - d.split_x).abs() < 2 {
        return;
    }
    // Put back what the old divider covered: a plain dark strip is enough while moving.
    let old = d.split_x as usize;
    framebuffer::with_console(|c| {
        c.fill_rect(old - g as usize / 2, d.top, g as usize, d.h - d.top, Color(0x1E, 0x22, 0x2C));
        c.show_rect(old - g as usize / 2, d.top, g as usize, d.h - d.top);
    });
    d.split_x = x;
    draw_split_divider(d, x as usize, true);
}

// ---- app switcher ----

/// The app switcher: swipe up from the bottom edge and keep going past the middle.
const MENU_SWITCHER: u8 = 246;
/// PanelItem numbers: cards 0.., their close buttons from here.
const SWITCH_CLOSE: u8 = 100;
/// Each app's window as it was last seen, at a third of its size: (w, h, pixels).
static THUMBS: Mutex<[Option<(usize, usize, Vec<u32>)>; APPS_MAX]> = Mutex::new([const { None }; APPS_MAX]);

fn save_thumb(tile: usize) {
    settle_menu_fade();
    let Some(f) = DESK.lock().as_ref().map(|d| d.frame) else { return };
    let Some(pic) = framebuffer::with_console(|c| c.grab(f.x, f.y, f.w, f.h)) else { return };
    let (tw, th) = (f.w / 3, f.h / 3);
    if tw == 0 || th == 0 || pic.len() < f.w * f.h {
        return;
    }
    let mut out = Vec::with_capacity(tw * th);
    for y in 0..th {
        let row = &pic[(y * 3) * f.w..];
        for x in 0..tw {
            out.push(row[x * 3]);
        }
    }
    THUMBS.lock()[tile] = Some((tw, th, out));
}

/// The running apps, in dock order.
fn switcher_apps() -> Vec<usize> {
    (0..TILES.len()).filter(|&i| is_open(i)).collect()
}

fn open_switcher() {
    // The app on screen goes into the switcher as it looks now.
    if let Some(t) = front_tile() {
        save_thumb(t);
    }
    let mut g = DESK.lock();
    let Some(d) = g.as_mut() else { return };
    d.panel_armed = None;
    d.menu = MENU_SWITCHER;
    draw_panel(d);
}

fn draw_switcher(d: &mut Desk) {
    let apps = switcher_apps();
    let (big, small) = (d.big, d.small);
    let area = Rect { x: d.bar / 2, y: d.top + d.bar / 2, w: d.w - d.bar, h: d.h - d.top - d.bar };
    let first = menu_begin(d, area);
    d.bar_hits.retain(|(_, t)| !in_menu(t));
    if apps.is_empty() {
        let t = "No apps open";
        let tw = framebuffer::text_width(t, big, true);
        framebuffer::with_console(|c| c.draw_text_over(area.x + (area.w - tw) / 2, area.y + area.h / 2, t, colors::DIM, big, true));
        menu_end(d, first);
        return;
    }
    // Cards in up to two rows of four, each with the app's icon and name above.
    let per_row = apps.len().min(4);
    let rows = apps.len().div_ceil(4);
    let gap = d.bar / 2;
    let head = d.bar;
    let cw = ((area.w - gap * (per_row + 1)) / per_row).min(area.w * 2 / 7);
    let ch_max = (area.h - gap * (rows + 1)) / rows - head;
    let ch = (cw * 3 / 4).min(ch_max);
    let cw = cw.min(ch * 4 / 3);
    let row_w = per_row * cw + (per_row - 1) * gap;
    let x0 = area.x + (area.w - row_w) / 2;
    let total_h = rows * (head + ch) + (rows - 1) * gap;
    let y0 = area.y + (area.h - total_h) / 2;
    let thumbs = THUMBS.lock();
    for (k, &app) in apps.iter().enumerate() {
        let (col, row) = (k % 4, k / 4);
        let cx = x0 + col * (cw + gap);
        let cy = y0 + row * (head + ch + gap);
        let icon = head * 2 / 3;
        let under = menu_frost_at(d, cx + icon / 2, cy + head / 2);
        draw_icon_on(cx, cy + (head - icon) / 2, icon, app, false, None, Some(under));
        framebuffer::with_console(|c| c.draw_text_over(cx + icon + gap / 2, cy + (head - small.val()) / 2, TILES[app].title, colors::TEXT, small, true));
        let card = Rect { x: cx, y: cy + head, w: cw, h: ch };
        let pressed = d.pressed.iter().any(|p| *p == Some(Target::PanelItem(k as u8)));
        match thumbs[app].as_ref() {
            Some((tw, th, pic)) => {
                framebuffer::with_console(|c| {
                    c.put_scaled(pic, *tw, *th, card.x as i32, card.y as i32, card.w, card.h, (card.x, card.y, card.x + card.w, card.y + card.h));
                });
            }
            None => {
                let under = menu_frost_at(d, card.x + card.w / 2, card.y);
                aa_round(card.x, card.y, card.w, card.h, d.bar / 4, Color(0x1E, 0x22, 0x2C), under);
                let i2 = card.h / 3;
                draw_icon_on(card.x + (card.w - i2) / 2, card.y + (card.h - i2) / 2, i2, app, false, None, Some(Color(0x1E, 0x22, 0x2C)));
            }
        }
        if pressed {
            framebuffer::with_console(|c| {
                c.fill_rect(card.x, card.y, card.w, 3, tint(MENU_HILITE));
                c.fill_rect(card.x, card.y + card.h - 3, card.w, 3, tint(MENU_HILITE));
                c.fill_rect(card.x, card.y, 3, card.h, tint(MENU_HILITE));
                c.fill_rect(card.x + card.w - 3, card.y, 3, card.h, tint(MENU_HILITE));
            });
        }
        d.bar_hits.push((card, Target::PanelItem(k as u8)));
        // Close button: a round x at the card's top right, above the card.
        let b = head * 3 / 5;
        let br = Rect { x: cx + cw - b, y: cy + (head - b) / 2, w: b, h: b };
        let under = menu_frost_at(d, br.x + b / 2, br.y + b / 2);
        let down = d.pressed.iter().any(|p| *p == Some(Target::PanelItem(SWITCH_CLOSE + k as u8)));
        aa_round(br.x, br.y, b, b, b / 2, if down { Color(0x8A, 0x2A, 0x30) } else { Color(0x4A, 0x4E, 0x5A) }, under);
        let s = b / 4;
        framebuffer::with_console(|c| {
            for i in 0..=2 * s {
                let (px, py) = (br.x + b / 2 - s + i, br.y + b / 2 - s + i);
                c.fill_rect(px.saturating_sub(1), py.saturating_sub(1), 2, 2, colors::TEXT);
                c.fill_rect(px.saturating_sub(1), br.y + b / 2 + s - i - 1, 2, 2, colors::TEXT);
            }
        });
        // A bigger area than the button, for a fingertip.
        d.bar_hits.insert(0, (Rect { x: br.x.saturating_sub(b / 2), y: cy, w: b * 2, h: head }, Target::PanelItem(SWITCH_CLOSE + k as u8)));
    }
    drop(thumbs);
    menu_end(d, first);
}

fn switcher_action(d: &mut Desk, k: u8) -> Option<View> {
    let apps = switcher_apps();
    if k >= SWITCH_CLOSE {
        let Some(&app) = apps.get((k - SWITCH_CLOSE) as usize) else { return None };
        let v = quit_app(app);
        THUMBS.lock()[app] = None;
        draw_dock(d);
        if switcher_apps().is_empty() {
            close_menu(d);
        } else {
            draw_panel(d);
        }
        if v.is_some() {
            drop_menu(d);
        }
        return v;
    }
    let Some(&app) = apps.get(k as usize) else { return None };
    let mut none = None;
    let v = run_action(TILES[app].action, app as u8, &mut none);
    drop_menu(d);
    if v.is_none() {
        close_menu(d);
    }
    v
}

/// Control Centre: swipe down from the top-right corner, or tap the status area.
const MENU_CC: u8 = 249;
/// Control Centre's buttons (PanelItem numbers).
const CC_WIFI: u8 = 0;
const CC_BT: u8 = 1;
const CC_ROTATE: u8 = 2;
const CC_AUTO_BRIGHT: u8 = 3;
const CC_LOCK: u8 = 4;
const CC_SLEEP: u8 = 5;
const CC_SETTINGS: u8 = 6;
/// Where Control Centre's brightness slider is (for touches that move along it).
static CC_SLIDER: Mutex<Rect> = Mutex::new(Rect { x: 0, y: 0, w: 0, h: 0 });

/// Open Control Centre (from the swipe, which has no `Desk`).
fn open_control_centre() {
    let mut g = DESK.lock();
    let Some(d) = g.as_mut() else { return };
    d.panel_armed = None;
    d.menu = MENU_CC;
    draw_panel(d);
}

/// Control Centre, iOS-style: rounded tiles on frosted glass, at the top right.
fn draw_control_centre(d: &mut Desk) {
    let (big, small) = (d.big, d.small);
    let u = d.bar * 3 / 2;
    // Columns a bit wider than rows, so the labels fit.
    let uw = u * 4 / 3;
    let gap = (d.bar / 4).max(8);
    let w = 4 * uw + 5 * gap;
    // What plays, below the rest.
    let card = if musicapp::has_card() { d.bar * 5 / 2 + 2 * gap } else { 0 };
    let h = 5 * u + 6 * gap + if card > 0 { card + gap } else { 0 };
    let x = d.sw - w - gap;
    let y = d.top + gap / 2;
    let first = menu_begin(d, Rect { x, y, w, h });
    d.bar_hits.retain(|(_, t)| !in_menu(t));
    let tile = |col: usize, row: usize, cw: usize, rh: usize| Rect {
        x: x + gap + col * (uw + gap),
        y: y + gap + row * (u + gap),
        w: cw * uw + (cw - 1) * gap,
        h: rh * u + (rh - 1) * gap,
    };
    let rad = u / 4;
    let pressed = |d: &Desk, k: u8| d.pressed.iter().any(|p| *p == Some(Target::PanelItem(k)));
    let off_bg = Color(0x3A, 0x3D, 0x48);
    let base = |d: &Desk, r: Rect, k: u8, bg: Color| {
        let under = menu_frost_at(d, r.x + r.w / 2, r.y);
        let bg = if pressed(d, k) { Color(bg.0 / 4 * 3, bg.1 / 4 * 3, bg.2 / 4 * 3) } else { bg };
        aa_round(r.x, r.y, r.w, r.h, rad, bg, under);
        bg
    };
    // Connectivity: Wi-Fi and Bluetooth rows (icon, name, state).
    let conn = tile(0, 0, 2, 2);
    let under = menu_frost_at(d, conn.x + conn.w / 2, conn.y);
    aa_round(conn.x, conn.y, conn.w, conn.h, rad, Color(0x2A, 0x2D, 0x37), under);
    let wifi_state = match crate::wifi::status_short().as_deref() {
        Some("Wi-Fi off") => String::from("Off"),
        Some("Wi-Fi on") | None => String::from("On"),
        Some(name) => String::from(name),
    };
    let bt_state = String::from(if crate::bluetooth::running() { "On" } else { "Off" });
    for (k, tile_i, name, state) in [(CC_WIFI, 3usize, "Wi-Fi", wifi_state), (CC_BT, 4usize, "Bluetooth", bt_state)] {
        let r = Rect { x: conn.x, y: conn.y + k as usize * conn.h / 2, w: conn.w, h: conn.h / 2 };
        let bg = if pressed(d, k) { Color(0x3A, 0x3D, 0x48) } else { Color(0x2A, 0x2D, 0x37) };
        if pressed(d, k) {
            aa_round(r.x + gap / 2, r.y + gap / 2, r.w - gap, r.h - gap, rad, bg, Color(0x2A, 0x2D, 0x37));
        }
        let icon = r.h * 3 / 5;
        let (ix, iy) = (r.x + gap, r.y + (r.h - icon) / 2);
        draw_icon_on(ix, iy, icon, tile_i, false, None, Some(bg));
        let tx = ix + icon + gap;
        framebuffer::with_console(|c| {
            c.draw_text_over(tx, r.y + r.h / 2 - small.val() - 2, name, colors::TEXT, small, true);
            c.draw_text_over(tx, r.y + r.h / 2 + 2, &state, colors::DIM, small, false);
        });
        d.bar_hits.push((r, Target::PanelItem(k)));
    }
    // Small round-cornered toggles: lit when on, like iOS.
    let auto_rot = AUTO_ROTATE.load(Ordering::Relaxed);
    let auto_bright = AUTO_BRIGHT.load(Ordering::Relaxed);
    let small_tiles: [(u8, usize, usize, &str, &str, bool); 4] = [
        (CC_ROTATE, 2, 0, "Rotation", if auto_rot { "Auto" } else { "Locked" }, !auto_rot),
        (CC_AUTO_BRIGHT, 3, 0, "Auto", "Brightness", auto_bright),
        (CC_LOCK, 2, 1, "Lock", "Screen", false),
        (CC_SLEEP, 3, 1, "Sleep", "Now", false),
    ];
    for (k, col, row, l1, l2, on) in small_tiles {
        let r = tile(col, row, 1, 1);
        let bg = base(d, r, k, if on { Color(0xF2, 0xF2, 0xF5) } else { off_bg });
        let fg = if on { Color(0x1C, 0x1C, 0x1E) } else { colors::TEXT };
        let dim = if on { Color(0x55, 0x55, 0x5A) } else { colors::DIM };
        let _ = bg;
        framebuffer::with_console(|c| {
            c.draw_text_over(r.x + gap, r.y + r.h - 2 * small.val() - gap, l1, fg, small, true);
            c.draw_text_over(r.x + gap, r.y + r.h - small.val() - gap / 2 - 2, l2, dim, small, false);
        });
        d.bar_hits.push((r, Target::PanelItem(k)));
    }
    // Brightness: a wide slider filled from the left.
    let sr = tile(0, 2, 4, 1);
    *CC_SLIDER.lock() = sr;
    cc_draw_slider(d, sr);
    d.bar_hits.push((sr, Target::CcSlider));
    levels::draw_cc(d, tile(0, 3, 4, 1));
    // Battery and Settings.
    let br = tile(0, 4, 3, 1);
    base(d, br, 250, off_bg);
    let (btext, bsub) = match crate::battery::state() {
        Some(b) => (format!("Battery {}%", b.percent), String::from(b.source())),
        None => (String::from("Battery"), String::from("not available")),
    };
    framebuffer::with_console(|c| {
        c.draw_text_over(br.x + gap, br.y + br.h / 2 - big.val() + 2, &btext, colors::TEXT, big, true);
        c.draw_text_over(br.x + gap, br.y + br.h / 2 + 6, &bsub, colors::DIM, small, false);
    });
    let st = tile(3, 4, 1, 1);
    let bg = base(d, st, CC_SETTINGS, off_bg);
    let icon = st.h * 3 / 5;
    draw_icon_on(st.x + (st.w - icon) / 2, st.y + (st.h - icon) / 2, icon, 7, false, None, Some(bg));
    d.bar_hits.push((st, Target::PanelItem(CC_SETTINGS)));
    if card > 0 {
        musicapp::draw_card(d, Rect { x: x + gap, y: y + 5 * (u + gap) + gap, w: w - 2 * gap, h: card });
    } else {
        musicapp::no_card();
    }
    menu_end(d, first);
}

/// The brightness slider: a track filled from the left, with its value.
fn cc_draw_slider(d: &Desk, sr: Rect) {
    let pct = power::brightness().unwrap_or(100).min(100) as usize;
    levels::wide(d, sr, pct, 100, 20, &format!("Brightness {pct}%"));
}

/// Control Centre's slider under the finger at x.
fn cc_slider_set(d: &mut Desk, x: i32) {
    let s = *CC_SLIDER.lock();
    let pct = levels::percent_at(s, x).max(2);
    let was_auto = AUTO_BRIGHT.swap(false, Ordering::Relaxed);
    power::set_brightness(pct as u32);
    if was_auto {
        // The Auto tile goes off too.
        draw_panel(d);
        return;
    }
    cc_show_slider(d);
}

/// The brightness changed: draw its slider alone (the whole glass panel is slow).
fn cc_show_slider(d: &Desk) {
    let s = *CC_SLIDER.lock();
    framebuffer::with_console(|c| c.set_hidden(true));
    cc_draw_slider(d, s);
    framebuffer::with_console(|c| {
        c.set_hidden(false);
        c.show_rect(s.x, s.y, s.w, s.h);
    });
}

/// A Control Centre button was tapped. Returns the app to switch to, if any.
fn cc_action(d: &mut Desk, k: u8) -> Option<View> {
    match k {
        musicapp::CC_CARD..=musicapp::CC_SEEK => musicapp::card_button(d, k),
        CC_WIFI | CC_BT | CC_SETTINGS => {
            let tile_i = match k {
                CC_WIFI => 3,
                CC_BT => 4,
                _ => 7,
            };
            let mut none = None;
            let v = run_action(TILES[tile_i].action, tile_i as u8, &mut none);
            drop_menu(d);
            v
        }
        CC_ROTATE => {
            let on = !AUTO_ROTATE.load(Ordering::Relaxed);
            AUTO_ROTATE.store(on, Ordering::Relaxed);
            if on && !crate::ish::running() {
                crate::sched::spawn(crate::ish::switch_on);
            }
            crate::sched::spawn(save_settings);
            draw_panel(d);
            None
        }
        CC_AUTO_BRIGHT => {
            let on = !AUTO_BRIGHT.load(Ordering::Relaxed);
            AUTO_BRIGHT.store(on, Ordering::Relaxed);
            if on && !crate::ish::running() {
                crate::sched::spawn(crate::ish::switch_on);
            }
            crate::sched::spawn(save_settings);
            draw_panel(d);
            None
        }
        CC_SLEEP => {
            close_menu(d);
            crate::sched::spawn(|| {
                // Let the menu fade first.
                crate::sched::sleep_ms(250);
                power::sleep();
            });
            None
        }
        _ => {
            draw_panel(d);
            None
        }
    }
}

/// The software update card in the middle of the screen (`update` from the PC).
const MENU_UPDATE: u8 = 250;
/// What the update card shows: status line and progress (0..=100, or none).
static UPDATE_INFO: Mutex<(String, Option<u8>)> = Mutex::new((String::new(), None));

/// The PC is sending a new build: show (or refresh) the update card, whatever app is
/// on screen. The last call before the restart says "Restarting...".
pub fn update_status(text: &str, progress: Option<u8>) {
    *UPDATE_INFO.lock() = (String::from(text), progress);
    if !STARTED.load(Ordering::Relaxed) {
        return;
    }
    let mut g = DESK.lock();
    let Some(d) = g.as_mut() else { return };
    if d.panel.is_some() && d.menu != MENU_UPDATE {
        close_menu(d);
    }
    d.panel_armed = None;
    d.menu = MENU_UPDATE;
    draw_panel(d);
}

/// The update finished without a restart: say so, then put the card away.
pub fn update_done(text: &str) {
    update_status(text, Some(100));
    let _ = crate::sched::spawn(|| {
        crate::sched::sleep_ms(2500);
        let mut g = DESK.lock();
        if let Some(d) = g.as_mut() {
            if d.panel.is_some() && d.menu == MENU_UPDATE {
                close_menu(d);
            }
        }
    });
}

fn draw_update_panel(d: &mut Desk) {
    let (big, small) = (d.big, d.small);
    let (text, progress) = UPDATE_INFO.lock().clone();
    let rh = d.bar;
    let pad = rh / 2;
    // Wide enough for the title and a typical status line, never wider than half
    // the screen; longer text wraps onto more lines inside the card.
    let min_w = framebuffer::text_width("Downloading the new build: 0000 of 0000 KiB", small, false) + 2 * pad;
    let w = min_w.max(framebuffer::text_width("Software Update", big, true) + 2 * pad).min(d.sw / 2).min(d.sw - rh);
    let lines = wrap_text(&text, small, w - 2 * pad);
    let lh = small.val() + small.val() / 3;
    let h = pad + big.val() + pad / 2 + lines.len().max(1) * lh + pad / 2 + (rh / 6).max(6) + pad;
    let (x, y) = ((d.sw - w) / 2, (d.h.saturating_sub(h)) / 2);
    let first = menu_begin(d, Rect { x, y, w, h });
    d.bar_hits.retain(|(_, t)| !in_menu(t));
    let mut ty = y + pad;
    framebuffer::with_console(|c| {
        c.draw_text_over(x + pad, ty, "Software Update", colors::TEXT, big, true);
        ty += big.val() + pad / 2;
        for l in &lines {
            c.draw_text_over(x + pad, ty, l, colors::DIM, small, false);
            ty += lh;
        }
    });
    let (bx, by, bw, bh) = (x + pad, ty + pad / 2, w - 2 * pad, (rh / 6).max(6));
    round_rect(bx, by, bw, bh, bh / 2, Color(0x3A, 0x3E, 0x4A));
    if let Some(p) = progress {
        let fw = (bw * p.min(100) as usize / 100).max(bh);
        round_rect(bx, by, fw, bh, bh / 2, if p >= 100 { colors::OK } else { colors::ACCENT });
    }
    menu_end(d, first);
}

/// Split `text` into lines no wider than `max` pixels (at word breaks; a single
/// over-long word is cut).
fn wrap_text(text: &str, size: RasterHeight, max: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let mut try_line = line.clone();
        if !try_line.is_empty() {
            try_line.push(' ');
        }
        try_line.push_str(word);
        if framebuffer::text_width(&try_line, size, false) <= max || line.is_empty() {
            line = try_line;
            while framebuffer::text_width(&line, size, false) > max && line.len() > 1 {
                // One word longer than the line: cut it.
                let mut cut = String::new();
                for ch in line.chars() {
                    cut.push(ch);
                    if framebuffer::text_width(&cut, size, false) > max {
                        cut.pop();
                        break;
                    }
                }
                let rest = String::from(&line[cut.len()..]);
                out.push(cut);
                line = rest;
            }
        } else {
            out.push(core::mem::take(&mut line));
            line = String::from(word);
        }
    }
    if !line.is_empty() {
        out.push(line);
    }
    out
}
const POWER_MENU: [(&str, Action); 5] = [
    ("Restart", Action::Cmd("reboot")),
    ("Restart into Windows", Action::Cmd("windows")),
    ("Shut Down", Action::Cmd("shutdown")),
    ("Sleep", Action::Cmd("sleep")),
    ("Cancel", Action::Cancel),
];

/// The power button was held: show the power menu.
pub fn power_menu() {
    if !STARTED.load(Ordering::Relaxed) {
        return;
    }
    let mut g = DESK.lock();
    let Some(d) = g.as_mut() else { return };
    d.panel_armed = None;
    d.menu = MENU_POWER;
    draw_panel(d);
}

/// The app of the open dock menu (for `list_menu`, which has no `Desk`).
static DOCK_APP: AtomicU8 = AtomicU8::new(0);

/// The rows of a list menu (GO! or the status panel) and their separators.
fn list_menu(m: u8) -> (&'static [(&'static str, Action)], &'static [usize]) {
    if m == MENU_DOCK {
        return (app_menu(DOCK_APP.load(Ordering::Relaxed) as usize, true), &[0]);
    }
    if m == MENU_APPCTX {
        return (app_menu(APPCTX.lock().0, false), &[0]);
    }
    if m == MENU_DESKICON {
        return (deskicons::menu_items(), &[0]);
    }
    if m == MENU_FILECTX {
        return filesapp::menu_rows();
    }
    if m == MENU_GALLERY {
        return galleryapp::MENU;
    }
    if m == MENU_HOMECTX {
        return (&HOME_MENU, &[0, 2]);
    }
    if (MENU_APPBAR..MENU_APPBAR + 10).contains(&m) {
        return appmenu::rows(view(), (m - MENU_APPBAR) as usize);
    }
    if m == MENU_GO && !appmenu::menus(view()).is_empty() {
        return (&GO_MENU_APP, &GO_SEPARATORS_APP);
    }
    if m == MENU_POWER {
        return (&POWER_MENU, &[3]);
    }
    if m == MENU_GO { (&GO_MENU, &GO_SEPARATORS) } else { (&PANEL, &PANEL_SEPARATORS) }
}

/// The menu a menu-bar title opens.
fn menu_of(t: Target) -> Option<u8> {
    match t {
        Target::Home => Some(MENU_GO),
        Target::Battery => Some(MENU_BATTERY),
        Target::Menu(k) => Some(k),
        Target::Panel => Some(MENU_CC),
        _ => None,
    }
}

/// The control panel (tap the status area in the menu bar).
const PANEL: [(&str, Action); 5] = [
    ("Lock screen", Action::Lock),
    ("Sleep", Action::Cmd("sleep")),
    ("Restart", Action::Confirm("reboot")),
    ("Shut down", Action::Confirm("shutdown")),
    ("Terminal", Action::Show(View::Terminal)),
];

/// The app of `View::App`: only the Camera (its number in `Action::App`).
static APP: AtomicU8 = AtomicU8::new(2);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Target {
    Home,
    Keyboard,
    #[allow(dead_code)]
    Tile(usize),
    #[allow(dead_code)]
    LockNow,
    Digit(u8),
    PinDel,
    PinOk,
    FaceRetry,
    /// Dock icon: 0 is the desktop, then the apps.
    Dock(u8),
    Panel,
    PanelItem(u8),
    /// Control Centre's brightness slider.
    CcSlider,
    /// A slider of levels.rs.
    Level(u8),
    /// Split View: the other app's side (tap to switch to it) and the divider.
    SplitOther,
    SplitDivider,
    /// The Wi-Fi icon in the menu bar.
    Wifi,
    /// The battery icon in the menu bar.
    Battery,
    /// The magnifier in the menu bar: Spotlight.
    Search,
    /// The notification dot in the menu bar.
    NoteDot,
    /// A menu-bar menu next to GO! (`FOLDERS` index).
    Menu(u8),
    /// Window title bar: close (quit), minimise (to the dock), maximise / restore.
    WinClose,
    WinMin,
    WinZoom,
    /// The title bar itself: drag to move the window.
    WinDrag,
    /// A window edge or corner: drag to resize (RS_LEFT | RS_RIGHT | RS_TOP | RS_BOTTOM).
    WinResize(u8),
    /// A window floating behind the front one (`TILES` index): tap brings it forward.
    Raise(u8),
    /// Activity Monitor: end an open app (`TILES` index) or a Windows program (pid).
    EndApp(u8),
    /// Activity Monitor: end every other open app and every Windows program.
    EndAll,
    /// Files' Install sheet: a code of installui.rs.
    Exp(u16),
    /// The Camera app (camapp.rs codes).
    Cam(u16),
    EndPid(u64),
    /// A desktop icon (index into `deskicons::items()`).
    DeskIcon(u8),
    /// Activity Monitor: show tab 0 Apps, 1 Processes, 2 Threads.
    ActTab(u8),
    /// Activity Monitor: sort the Processes or Threads list by this column.
    ActSort(u8),
    /// Activity Monitor: end one thread of a Windows program.
    EndTid(u64),
    /// Settings window: a code from settings.rs.
    Set(u16),
    /// Lock screen: another person (accounts index), and Sign In (no PIN).
    LockUser(u8),
    SignIn,
    /// Inside a Windows program's window (winapp.rs).
    WinApp,
    /// Inside the window of one of Zarus OS's own programs (progwin.rs `ALL`).
    Prog(u8),
    /// A scrolling list (scrolllist.rs): list id << 1, | 1 for its scroll bar.
    Scroll(u8),
    /// The System Log (logapp.rs codes).
    Log(u16),
}

/// A finger on it stays its (for scrolllist.rs).
fn is_slider(t: Target) -> bool {
    matches!(t, Target::Level(_))
}

struct Desk {
    /// Split View divider as last drawn (moves with the finger while dragged).
    split_x: i32,
    /// Width of the app area (the screen minus the dock), and the screen's size.
    w: usize,
    sw: usize,
    h: usize,
    /// Size unit for buttons and gaps (not a position).
    bar: usize,
    /// Height of the menu bar (the app area starts below it), height of the dock's
    /// strip at the bottom (`h` is where it starts), and the whole screen's height.
    top: usize,
    dock_h: usize,
    sh: usize,
    /// Control panel open, and the item waiting for its second tap.
    panel: Option<Rect>,
    /// Which drop-down `panel` is: a `FOLDERS` menu, or MENU_STATUS.
    menu: u8,
    /// Open drop-down: the area it and its shadow cover, the picture beneath, and
    /// its frosted background.
    under: Option<(Rect, Vec<Color>, Vec<Color>)>,
    /// Per finger: it touched the title of the menu already open (close on lift).
    menu_toggle: [bool; 16],
    /// The app whose dock menu is open (MENU_DOCK).
    dock_app: u8,
    /// The app's window: its whole frame, the area under its title bar, and the
    /// title bar's height (`win` is the whole app area on Home and Lock).
    frame: Rect,
    win: Rect,
    tb: usize,
    panel_armed: Option<(u8, u64)>,
    big: RasterHeight,
    small: RasterHeight,
    tiles: Vec<Rect>,
    /// Hit areas of the current screen (status bar buttons + the app's controls).
    bar_hits: Vec<(Rect, Target)>,
    app_hits: Vec<(Rect, Target)>,
    /// Finger slots the desktop owns, and what each pressed.
    owner: [bool; 16],
    pressed: [Option<Target>; 16],
    /// Fingers that landed on the dock (they zoom it again when they come back to it).
    dock_finger: [bool; 16],
    /// Dock magnification in progress (see `Mag`).
    mag: Option<Mag>,
    /// Tile waiting for its second tap, and until when (uptime ms).
    armed: Option<(usize, u64)>,
    status: String,
    /// Lock screen: PIN typed so far, message, wrong tries, locked out until (uptime ms).
    pin_entry: String,
    lock_msg: String,
    fails: u32,
    blocked_until: u64,
    clock_shown: String,
    /// Output panel: top edge, and the capture generation last drawn.
    /// Gestures: where each finger went down and where it is now, the edge it
    /// started on, the most fingers down at once, and whether a multi-finger
    /// swipe is under way (then single-finger taps are ignored).
    g_start: [Option<(i32, i32)>; 16],
    g_last: [(i32, i32); 16],
    g_edge: [Option<Edge>; 16],
    g_max: usize,
    g_multi: bool,
    g_dx: i32,
    /// When each finger last reported (uptime ms). A finger silent for long lost its
    /// lift somewhere: it must not hold a gesture open (that froze the screen).
    g_seen: [u64; 16],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edge {
    Bottom,
    Left,
    /// The menu bar's right end: swiping down from there opens Control Centre.
    TopRight,
    /// Its left end: Notification Centre.
    TopLeft,
}

static DESK: Mutex<Option<Desk>> = Mutex::new(None);

fn sizes(h: usize) -> (RasterHeight, RasterHeight) {
    if h >= 1000 { (RasterHeight::Size32, RasterHeight::Size24) } else { (RasterHeight::Size24, RasterHeight::Size16) }
}

/// Menu bar height and dock strip height for a screen of height `h`.
fn bar_sizes(lh: usize, h: usize) -> (usize, usize) {
    // Tall enough to hit with a finger at the screen's top edge (about 7 mm).
    let top = lh * 2;
    (top, dock_dims(h).3)
}

/// The screen's height, for the wallpaper gradient (it runs behind the dock too).
static WALL_H: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

fn char_w(size: RasterHeight) -> usize {
    framebuffer::char_width_of(size)
}

/// Reserve the status bar, then show the home screen. Called once the shell is up.
pub fn start() {
    let Some((w, h, lh)) = framebuffer::with_console(|c| (c.width(), c.height(), c.line_height())) else { return };
    let bar = lh * 2 + 4;
    let (big, small) = sizes(h);
    let (top, dock_h) = bar_sizes(lh, h);
    let tb = title_bar_height(top);
    WALL_H.store(h, Ordering::Relaxed);
    framebuffer::with_console(|c| {
        // Terminal text starts below its window's title bar, and ends above the dock.
        c.reserve_top(top + tb);
        c.reserve_dock(dock_h);
    });
    ui::relayout();
    *DESK.lock() = Some(Desk {
        w,
        sw: w,
        h: h - dock_h,
        sh: h,
        bar,
        top,
        dock_h,
        panel: None,
        menu: MENU_STATUS,
        under: None,
        menu_toggle: [false; 16],
        dock_app: 0,
        frame: Rect { x: 0, y: top, w, h: h - dock_h - top },
        win: Rect { x: 0, y: top, w, h: h - dock_h - top },
        tb,
        panel_armed: None,
        big,
        small,
        tiles: Vec::new(),
        bar_hits: Vec::new(),
        app_hits: Vec::new(),
        owner: [false; 16],
        pressed: [None; 16],
        dock_finger: [false; 16],
        mag: None,
        armed: None,
        status: String::new(),
        pin_entry: String::new(),
        lock_msg: String::new(),
        fails: 0,
        blocked_until: 0,
        clock_shown: String::new(),
        g_start: [None; 16],
        g_last: [(0, 0); 16],
        g_edge: [None; 16],
        g_max: 0,
        g_multi: false,
        g_dx: 0,
        g_seen: [0; 16],
        split_x: 0,
    });
    // Nothing reachable until the saved settings say whether the screen is locked.
    VIEW.store(View::Lock as u8, Ordering::Relaxed);
    STARTED.store(true, Ordering::Relaxed);
    crate::power::start_history();
    crate::idle::start();
    winapp::start();
    // The display's cursor plane draws the pointer (moves never wait for a redraw);
    // without an Intel GPU, or if the plane can't be set up, we keep drawing it.
    crate::sched::spawn_named("gpu-cursor", || {
        // Settings > Display & Brightness > Graphics may have switched it off.
        for _ in 0..100 {
            if crate::prefs::LOADED.load(Ordering::Relaxed) {
                break;
            }
            crate::sched::sleep_ms(50);
        }
        let r = if crate::gpu::uses::wanted(crate::gpu::uses::POINTER) { crate::gpu::cursor("on") } else { String::from("cursor: off in Settings (processor draws the pointer)") };
        crate::serial_log!("{r}");
        // Tear-free screen: self-test, then frames.
        crate::sched::sleep_ms(3000);
        let r = crate::gpu::frames_at_start();
        crate::serial_log!("{r}");
    });
    framebuffer::with_console(|c| c.set_terminal_visible(false));
    ui::refresh_keyboard();
    crate::sched::spawn(|| {
        load_settings();
        crate::prefs::load();
        crate::wallpaper::load();
        let old_pin = *PIN.lock();
        crate::accounts::load(old_pin);
        crate::photos::load_all();
        crate::signins::load();
        deskicons::load();
        // Installed programs, for the Applications menu (read once here, not while drawing).
        let _ = crate::install::installed();
        *PIN.lock() = crate::accounts::current_account().pin;
        lockscreen::set_lock_user(crate::accounts::current());
        crate::face::preload(crate::accounts::list().len() as u8);
        if lock_enabled() {
            lock_now();
        } else {
            show_inner(View::Home, true);
        }
        crate::sched::spawn_named("Dock icon drawing", prewarm_dock);
        crate::sched::spawn_named("Dock island", island_keeper);
        // The start-up animation fades into the first screen (ready in the back buffer).
        crate::bootanim::finish();
        // The first screen is ready in the back buffer: show it in one go.
        framebuffer::with_console(|c| {
            c.set_frozen(false);
            let (w, h) = (c.width(), c.height());
            c.show_rect(0, 0, w, h);
        });
        crate::sched::set_name("Desktop");
        crate::sched::spawn(reopen_apps);
        desk_loop();
    });
}

// ---- saved settings (SETTINGS.BIN on the stick) ----

const SETTINGS_FILE: &[u8; 11] = b"SETTINGSBIN";
const SETTINGS_MAGIC: &[u8; 8] = b"LZSET001";
/// Lock the screen at start and on wake (needs a PIN).
pub(crate) static LOCK_ON: AtomicBool = AtomicBool::new(false);
/// Reopen the apps and programs that were open before a restart (Settings >
/// Battery & Sleep; off unless switched on).
pub(crate) static REOPEN: AtomicBool = AtomicBool::new(false);
/// Text and control size of Windows programs, in percent (Settings > Display;
/// adjustable, for easier reading). Programs read it when they start.
pub(crate) static WINE_SCALE: AtomicU8 = AtomicU8::new(150);
pub(super) const WINE_SCALES: [u8; 6] = [100, 125, 150, 175, 200, 250];

/// `winsize [PERCENT]`: show or set the Windows programs' size (as in Settings > Display).
pub fn wine_size_command(arg: &str) -> String {
    if let Ok(s) = arg.trim_end_matches('%').parse::<u8>() {
        if !WINE_SCALES.contains(&s) {
            return alloc::format!("sizes: {:?}\n", WINE_SCALES);
        }
        WINE_SCALE.store(s, Ordering::Relaxed);
        save_settings();
        crate::sched::spawn(|| {
            if view() == View::Win {
                *NEXT_ANIM.lock() = Anim::None;
                show(View::Win);
            }
        });
    }
    alloc::format!("Windows programs: {}% ({} dpi); open programs are enlarged now, sharp from their next start\n", WINE_SCALE.load(Ordering::Relaxed), wine_dpi())
}

/// One size up or down (Ctrl + scroll over a Windows program): saved, and the
/// program's window drawn again at once (stretched until it next starts).
pub(super) fn step_wine_scale(up: bool) {
    // One size step per 300 ms: a two-finger slide sends many wheel reports.
    static LAST_MS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    let t = crate::time::uptime_ms();
    if t.saturating_sub(LAST_MS.load(Ordering::Relaxed)) < 300 {
        return;
    }
    LAST_MS.store(t, Ordering::Relaxed);
    let now = WINE_SCALE.load(Ordering::Relaxed);
    let k = WINE_SCALES.iter().position(|&s| s == now).unwrap_or(2);
    let k = if up { (k + 1).min(WINE_SCALES.len() - 1) } else { k.saturating_sub(1) };
    if WINE_SCALES[k] == now {
        return;
    }
    WINE_SCALE.store(WINE_SCALES[k], Ordering::Relaxed);
    crate::println!("[win] Windows programs at {}%", WINE_SCALES[k]);
    save_settings();
    crate::sched::spawn(|| {
        if view() == View::Win {
            *NEXT_ANIM.lock() = Anim::None;
            show(View::Win);
        }
    });
}

/// The DPI Windows programs are told (96 = 100%).
pub fn wine_dpi() -> u32 {
    96 * WINE_SCALE.load(Ordering::Relaxed) as u32 / 100
}
const REOPEN_FILE: &[u8; 11] = b"REOPEN  BIN";
/// PIN as (salt, SHA-1 of salt + PIN).
static PIN: Mutex<Option<([u8; 8], [u8; 20])>> = Mutex::new(None);

fn lock_enabled() -> bool {
    LOCK_ON.load(Ordering::Relaxed) && crate::accounts::list().iter().any(|a| a.pin.is_some())
}

fn load_settings() {
    // The stick may still be starting up: try for a few seconds.
    let until = time::uptime_ms() + 6000;
    let data = loop {
        let r = crate::fat::boot_volume().and_then(|(v, _)| match v.root_file(SETTINGS_FILE)? {
            Some(e) => v.read_file(&e).map(Some),
            None => Ok(None),
        });
        match r {
            Ok(d) => break d,
            Err(_) if time::uptime_ms() < until => crate::sched::sleep_ms(250),
            Err(e) => {
                crate::println!("settings: stick not readable ({e}), using defaults");
                return;
            }
        }
    };
    let Some(b) = data else { return };
    if b.len() < 41 || &b[..8] != SETTINGS_MAGIC {
        crate::println!("settings: SETTINGS.BIN not understood, using defaults");
        return;
    }
    LOCK_ON.store(b[8] != 0, Ordering::Relaxed);
    AUTO_BRIGHT.store(b[9] != 0, Ordering::Relaxed);
    ui::set_osk_mode(b[10]);
    if b[11] != 0 && !AUTO_BRIGHT.load(Ordering::Relaxed) {
        power::set_brightness(b[11] as u32);
    }
    if b[12] != 0 {
        *PIN.lock() = Some((b[13..21].try_into().unwrap(), b[21..41].try_into().unwrap()));
    }
    if let Some(&ar) = b.get(41) {
        AUTO_ROTATE.store(ar & 0x80 != 0, Ordering::Relaxed);
        rotate(ar & 3);
    }
    if b.len() >= 51 {
        use crate::idle::{set, Timer};
        for (k, t) in [Timer::Dim, Timer::Battery, Timer::Plugged, Timer::Grace].into_iter().enumerate() {
            set(t, u16::from_le_bytes([b[42 + 2 * k], b[43 + 2 * k]]) as u32);
        }
        if b[50] != 0 {
            crate::idle::set_low_power(true);
        }
    }
    if let Some(&r) = b.get(51) {
        REOPEN.store(r != 0, Ordering::Relaxed);
    }
    if let Some(&s) = b.get(52).filter(|s| WINE_SCALES.contains(s)) {
        WINE_SCALE.store(s, Ordering::Relaxed);
    }
    if let Some(&m) = b.get(53) {
        crate::thermal::set_mode(m);
    }
    if (AUTO_BRIGHT.load(Ordering::Relaxed) || AUTO_ROTATE.load(Ordering::Relaxed)) && !crate::ish::running() {
        crate::sched::spawn(crate::ish::switch_on);
    }
}

/// Write the settings to the stick (in the background).
fn save_settings() {
    let mut b = Vec::with_capacity(41);
    b.extend_from_slice(SETTINGS_MAGIC);
    b.push(LOCK_ON.load(Ordering::Relaxed) as u8);
    b.push(AUTO_BRIGHT.load(Ordering::Relaxed) as u8);
    b.push(ui::osk_mode());
    b.push(power::brightness().unwrap_or(0).min(100) as u8);
    match *PIN.lock() {
        Some((salt, hash)) => {
            b.push(1);
            b.extend_from_slice(&salt);
            b.extend_from_slice(&hash);
        }
        None => b.extend_from_slice(&[0; 29]),
    }
    let rot = framebuffer::with_console(|c| c.rotation()).unwrap_or(0);
    b.push(rot | if AUTO_ROTATE.load(Ordering::Relaxed) { 0x80 } else { 0 });
    // Battery & Sleep: dim, sleep on battery, plugged in, lock grace (seconds, u16
    // each), then Low Power Mode.
    use crate::idle::{get, Timer};
    for t in [Timer::Dim, Timer::Battery, Timer::Plugged, Timer::Grace] {
        b.extend_from_slice(&(get(t).min(65535) as u16).to_le_bytes());
    }
    b.push(crate::idle::low_power() as u8);
    b.push(REOPEN.load(Ordering::Relaxed) as u8);
    b.push(WINE_SCALE.load(Ordering::Relaxed));
    b.push(crate::thermal::mode());
    crate::sched::spawn(move || {
        if let Err(e) = crate::fat::boot_volume().and_then(|(v, _)| v.write_root_file(SETTINGS_FILE, &b)) {
            crate::println!("settings: not saved: {e}");
        }
    });
}

/// Just before a restart: with Reopen on, note the open apps and Windows programs
/// (REOPEN.BIN on the stick) so the next start opens them again.
pub fn remember_open_apps() {
    if !REOPEN.load(Ordering::Relaxed) || !STARTED.load(Ordering::Relaxed) {
        return;
    }
    let mut text = String::from("LZREOPEN1\n");
    let running = RUNNING.load(Ordering::Relaxed);
    for t in 0..TILES.len() {
        if running & (1 << t) != 0 && t != winapp::TILE {
            text += &format!("tile {t}\n");
        }
    }
    for a in crate::install::installed() {
        if crate::install::running(&a) {
            text += &format!("prog {}\n", a.name);
        }
    }
    match crate::fat::boot_volume().and_then(|(v, _)| v.write_root_file(REOPEN_FILE, text.as_bytes())) {
        Ok(()) => crate::println!("reopen: noted {} open app(s) for after the restart", text.lines().count() - 1),
        Err(e) => crate::println!("reopen: not noted: {e}"),
    }
}

/// At start, after the desktop (and any lock screen) is up: open what was open
/// before the restart, if Reopen is on. The note is used once.
fn reopen_apps() {
    let Ok((v, _)) = crate::fat::boot_volume() else { return };
    let Ok(Some(e)) = v.root_file(REOPEN_FILE) else { return };
    let Ok(data) = v.read_file(&e) else { return };
    if data.len() > 10 {
        let _ = v.write_root_file(REOPEN_FILE, b"LZREOPEN1\n");
    }
    if !REOPEN.load(Ordering::Relaxed) {
        return;
    }
    let text = String::from_utf8_lossy(&data).into_owned();
    if !text.starts_with("LZREOPEN1") {
        return;
    }
    // Not behind the lock screen: wait until someone signs in.
    while view() == View::Lock {
        crate::sched::sleep_ms(500);
    }
    for line in text.lines().skip(1) {
        match line.split_once(' ') {
            Some(("tile", n)) => {
                if let Ok(t) = n.trim().parse::<usize>() {
                    if t < TILES.len() && t != winapp::TILE && app_there(t) && !is_running(t) {
                        crate::println!("reopen: {}", TILES[t].title);
                        demo_open(t);
                        crate::sched::sleep_ms(800);
                    }
                }
            }
            Some(("prog", name)) => {
                crate::println!("reopen: {name}");
                if let Err(e) = crate::install::run(name.trim(), "") {
                    crate::println!("reopen: {name}: {e}");
                }
                crate::sched::sleep_ms(800);
            }
            _ => {}
        }
    }
}

/// The signed-in person's PIN is this one.
pub fn is_my_pin(pin: &str) -> bool {
    crate::accounts::current_account().pin.is_some_and(|(salt, hash)| pin_hash(&salt, pin) == hash)
}

fn pin_hash(salt: &[u8; 8], pin: &str) -> [u8; 20] {
    let mut m = Vec::from(&salt[..]);
    m.extend_from_slice(pin.as_bytes());
    crate::crypto::sha1(&m)
}

/// Set (Some) or remove (None) the signed-in person's PIN, and save.
/// With nobody left with a PIN, the lock at start and wake goes off.
fn set_my_pin(pin: Option<&str>) {
    let p = pin.map(|pin| {
        let r = crate::crypto::random32();
        let salt: [u8; 8] = r[..8].try_into().unwrap();
        (salt, pin_hash(&salt, pin))
    });
    *PIN.lock() = p;
    crate::accounts::update(crate::accounts::current(), |a| a.pin = p);
    if !crate::accounts::list().iter().any(|a| a.pin.is_some()) {
        LOCK_ON.store(false, Ordering::Relaxed);
    }
    save_settings();
}

/// Lock, or (with nothing to lock with) open Settings to set a PIN.
fn lock_or_set_pin() {
    if can_lock() {
        lock_now();
    } else {
        open_settings("pin");
    }
}

/// The `lock` shell command: lock | lock pin | lock on | lock off | lock clear.
pub fn lock_command(arg: Option<&str>) {
    match arg {
        Some("pin") => ui::ask_secret("New PIN (4 to 8 digits):", |pin| {
            let pin = String::from(pin.trim());
            if !(4..=8).contains(&pin.len()) || !pin.bytes().all(|c| c.is_ascii_digit()) {
                crate::println!("PIN not changed: use 4 to 8 digits");
                return;
            }
            set_my_pin(Some(&pin));
            crate::println!("PIN set. Turn the lock screen on in Settings, or type: lock on");
        }),
        Some("on") => {
            if PIN.lock().is_none() {
                crate::println!("Set a PIN first: lock pin");
                return;
            }
            LOCK_ON.store(true, Ordering::Relaxed);
            save_settings();
            crate::println!("Lock screen on: at start and after sleep. Unlock with your face or PIN.");
        }
        Some("off") => {
            LOCK_ON.store(false, Ordering::Relaxed);
            save_settings();
            crate::println!("Lock screen off");
        }
        Some("clear") => {
            set_my_pin(None);
            crate::println!("PIN removed");
        }
        None => {
            let people = crate::accounts::list();
            if !people.iter().any(|a| a.pin.is_some()) && people.len() < 2 {
                crate::println!("Set a PIN first: lock pin");
            } else {
                lock_now();
            }
        }
        // UI tests: Face ID's longest kind of message under the name (`lock msg`).
        Some("msg") => {
            set_lock_msg("Face ID: no face seen. Tap your picture, or enter your PIN.");
        }
        // UI tests: the lock screen's Face ID eyes (0 rest, 1 looking, 2 found, 3 matching, 4 ok, 5 not you).
        Some(r) if r.starts_with("ring") => {
            let n = r[4..].parse::<u8>().unwrap_or(1);
            crate::face::demo_live(if n == 3 { 0.30 } else { 0.0 });
            if n == 1 {
                crate::face::demo_live(0.0);
                crate::face::clear_live();
            }
            lockscreen::set_ring(match n {
                0 => lockscreen::RING_REST,
                4 => lockscreen::RING_OK,
                5 => lockscreen::RING_FAIL,
                _ => lockscreen::RING_LOOK,
            });
            // The eyes at a fixed moment (looking to one side), for steady pictures;
            // `lock ring0` lets them go.
            if n != 0 {
                lockscreen::freeze_eyes(1000);
            }
        }
        Some(_) => crate::println!("lock | lock pin | lock on | lock off | lock clear"),
    }
}

/// Show the lock screen and start looking for the owner's face.
/// Locking makes sense: someone has a PIN, or there is someone to switch to.
fn can_lock() -> bool {
    let people = crate::accounts::list();
    people.iter().any(|a| a.pin.is_some()) || people.len() > 1
}

pub fn lock_now() {
    if !can_lock() {
        return;
    }
    crate::vault::unsure();
    lockscreen::set_lock_user(crate::accounts::current());
    crate::photos::locked();
    if let Some(d) = DESK.lock().as_mut() {
        d.pin_entry.clear();
        d.lock_msg.clear();
    }
    show_inner(View::Lock, true);
    if crate::face::opts().lock_screen {
        crate::sched::spawn(face_unlock);
    }
}

/// Before the screen goes off: lock, so waking shows the lock screen.
pub fn before_sleep() {
    crate::vault::unsure();
    // With a grace time, waking decides (asleep long enough: the lock screen).
    if crate::idle::get(crate::idle::Timer::Grace) > 0 {
        return;
    }
    if STARTED.load(Ordering::Relaxed) && lock_enabled() && view() != View::Lock {
        lockscreen::set_lock_user(crate::accounts::current());
        show_inner(View::Lock, true);
    }
}

/// After waking: look for the owner's face.
pub fn after_wake() {
    if STARTED.load(Ordering::Relaxed) && crate::idle::get(crate::idle::Timer::Grace) > 0 && lock_enabled() && view() != View::Lock && crate::idle::lock_on_wake() {
        lockscreen::set_lock_user(crate::accounts::current());
        show_inner(View::Lock, true);
    }
    if STARTED.load(Ordering::Relaxed) && view() == View::Lock && crate::face::opts().lock_screen {
        crate::sched::spawn(face_unlock);
    }
}

static FACE_BUSY: AtomicBool = AtomicBool::new(false);

fn set_lock_msg(m: &str) {
    if let Some(d) = DESK.lock().as_mut() {
        d.lock_msg = String::from(m);
        if view() == View::Lock {
            draw_lock_text(d);
        }
    }
}

fn face_unlock() {
    if FACE_BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    let people = crate::accounts::list();
    let say = |m: &str| {
        if view() == View::Lock {
            set_lock_msg(m);
        }
    };
    let anyone = (0..people.len().min(8)).any(|k| crate::face::enrolled_in(k as u8).is_some());
    if anyone && view() == View::Lock {
        lockscreen::set_ring(lockscreen::RING_LOOK);
    }
    let r = crate::face::identify(people.len() as u8, &say);
    FACE_BUSY.store(false, Ordering::SeqCst);
    let failed = matches!(r, Some(None)) && crate::face::no_picture_reason().is_none();
    lockscreen::set_ring(match r {
        Some(Some(_)) => lockscreen::RING_OK,
        _ if failed => lockscreen::RING_FAIL,
        _ => lockscreen::RING_REST,
    });
    if failed && view() == View::Lock {
        crate::photos::face_failed(lockscreen::lock_user());
        crate::signins::note(lockscreen::lock_user(), crate::signins::How::WrongFace);
    }
    if view() != View::Lock {
        return;
    }
    match r {
        Some(Some(k)) if (k as usize) < people.len() => {
            crate::println!("unlocked by face: {}", people[k as usize].name);
            lockscreen::set_lock_user(k as usize);
            // Like Windows Hello: who was recognised, a moment before the desktop.
            if crate::face::opts().welcome {
                if let Some(d) = DESK.lock().as_mut() {
                    draw_lock(d);
                }
                set_lock_msg(&format!("Welcome back, {}", people[k as usize].name));
                crate::sched::sleep_ms(450);
                if view() != View::Lock {
                    return;
                }
            }
            crate::signins::note(k as usize, crate::signins::How::Face);
            unlock();
        }
        Some(_) => match crate::face::no_picture_reason() {
            // Looking away, too far, eyes not seen: not a failed match.
            // Face ID's camera permission turned off (Settings > Privacy): tapping the
            // picture can't help, so only the PIN and where to turn it back on.
            Some(why) if why == crate::face::CAMERA_DENIED => set_lock_msg("Face ID can't use the camera (Settings > Privacy). Enter your PIN."),
            Some(why) => set_lock_msg(&format!("Face ID: {why}. Tap your picture, or enter your PIN.")),
            None => set_lock_msg("Face not recognised. Enter your PIN, or tap your picture."),
        },
        None => {}
    }
}

fn unlock() {
    let who = lockscreen::lock_user();
    if who != crate::accounts::current() {
        // Someone else signs in: pictures of the last person's windows go.
        floating::clear();
        crate::accounts::set_current(who);
    }
    *PIN.lock() = crate::accounts::current_account().pin;
    if let Some(d) = DESK.lock().as_mut() {
        d.pin_entry.clear();
        d.fails = 0;
        d.lock_msg.clear();
    }
    show_inner(View::Home, true);
    // Failed sign-ins while away, with their photos (administrators only).
    let n = crate::photos::unlocked(crate::accounts::current_account().admin);
    if n > 0 {
        crate::sched::spawn(move || {
            crate::sched::sleep_ms(600);
            show_signin_card(n);
        });
    }
}


/// A PIN key: digit, Del or OK. Returns true when the PIN was right.
fn pin_key(d: &mut Desk, t: Target) -> bool {
    let now = time::uptime_ms();
    if now < d.blocked_until {
        d.lock_msg = format!("Too many wrong PINs. Try again in {} s.", (d.blocked_until - now).div_ceil(1000));
        draw_lock_text(d);
        return false;
    }
    match t {
        Target::Digit(n) if d.pin_entry.len() < 8 => {
            d.pin_entry.push((b'0' + n) as char);
            // No OK key: right as soon as it matches; wrong once 8 digits don't.
            let pin = lockscreen::lock_pin();
            if d.pin_entry.len() >= 4 && pin.is_some_and(|(salt, hash)| pin_hash(&salt, &d.pin_entry) == hash) {
                d.pin_entry.clear();
                return true;
            }
            if d.pin_entry.len() == 8 {
                return pin_key(d, Target::PinOk);
            }
        }
        Target::PinDel => {
            d.pin_entry.pop();
        }
        Target::PinOk => {
            let ok = lockscreen::lock_pin().is_some_and(|(salt, hash)| pin_hash(&salt, &d.pin_entry) == hash);
            d.pin_entry.clear();
            if ok {
                return true;
            }
            d.fails += 1;
            crate::photos::wrong_pin(lockscreen::lock_user());
            crate::signins::note(lockscreen::lock_user(), crate::signins::How::WrongPin);
            d.lock_msg = String::from("Wrong PIN");
            if d.fails >= 5 {
                d.blocked_until = now + 30_000;
                d.fails = 0;
                d.lock_msg = String::from("Too many wrong PINs. Wait 30 s.");
            }
        }
        _ => {}
    }
    draw_lock_text(d);
    false
}

fn clock_text() -> String {
    match time::clock() {
        // The big digits have no letters: no am or pm on the lock screen.
        Some((h, m)) => String::from(crate::prefs::time_text(h, m).trim_end_matches([' ', 'a', 'p', 'm'])),
        None => String::from("--:--"),
    }
}

/// A key from a physical keyboard while the screen is locked: digits, Backspace and
/// Enter go to the PIN. Returns true if the lock screen took it.
pub fn locked_key(key: crate::xhci::Key) -> bool {
    if !STARTED.load(Ordering::Relaxed) || view() != View::Lock {
        return false;
    }
    use crate::xhci::Key;
    let t = match key {
        Key::Char(c) if c.is_ascii_digit() => Target::Digit(c as u8 - b'0'),
        Key::Backspace => Target::PinDel,
        Key::Enter => Target::PinOk,
        _ => return true,
    };
    let ok = DESK.lock().as_mut().is_some_and(|d| pin_key(d, t));
    if ok {
        pin_unlocked();
    }
    true
}

/// The right PIN was entered: unlock, then let Face ID learn from a face it just missed.
fn pin_unlocked() {
    let who = lockscreen::lock_user();
    crate::signins::note(who, crate::signins::How::Pin);
    unlock();
    crate::face::learn_after_pin(who as u8);
}

// ---- keyboard shortcuts (Windows style) ----

/// Open the app `TILES[i]`.
fn open_tile(i: usize) {
    let mut none = None;
    if let Some(v) = run_action(TILES[i].action, i as u8, &mut none) {
        show(v);
    }
}

/// Open drop-down `menu` (Control Centre, notifications, power...), or close it if open.
fn toggle_menu(menu: u8) {
    let mut g = DESK.lock();
    let Some(d) = g.as_mut() else { return };
    if d.panel.is_some() && d.menu == menu {
        close_menu(d);
    } else {
        d.panel_armed = None;
        d.menu = menu;
        draw_panel(d);
    }
}

/// Ctrl+Alt+Del, Ctrl+Alt+Backspace (keyboards without Delete) or Ctrl+Shift+Esc:
/// Activity Monitor comes to the front, whatever holds the screen (as the task
/// manager does on Windows). A stuck screen is shown again, a plain question or open
/// menu is put away, and the desktop is waited for at most 3 s. Returns whether the
/// keys were these.
pub fn task_manager_keys(mods: u8, code: u8) -> bool {
    use crate::xhci::{MOD_ALT, MOD_CTRL, MOD_SHIFT};
    let hit = (mods == MOD_CTRL | MOD_SHIFT && code == 0x29)
        || (mods & (MOD_CTRL | MOD_ALT) == MOD_CTRL | MOD_ALT && matches!(code, 0x4C | 0x2A));
    if !hit {
        return false;
    }
    if !STARTED.load(Ordering::Relaxed) || view() == View::Lock {
        return true;
    }
    let _ = crate::sched::spawn(move || {
        crate::println!("[keys] task manager keys (mods {mods:#x}, key {code:#x}): Activity Monitor");
        // The screenshot editor or a snip closes.
        if shotedit::open() {
            shotedit::key(crate::xhci::Key::Escape);
        }
        // A screen left frozen is shown again.
        let frozen = framebuffer::with_console(|c| c.frozen_ms()).unwrap_or(0);
        if frozen > 0 {
            let (f, l) = framebuffer::with_console(|c| c.last_freeze()).unwrap_or(("?", 0));
            crate::println!("[keys] screen was frozen for {frozen} ms (frozen at {f}:{l}); showing it again");
            framebuffer::with_console(|c| {
                c.set_frozen(false);
                let (w, h) = (c.width(), c.height());
                c.show_rect(0, 0, w, h);
            });
        }
        // The desktop: a plain question is answered no and a menu closes. A privacy
        // question stays (it's modal to its program, which keeps waiting).
        let start = time::uptime_ms();
        loop {
            if let Some(mut g) = DESK.try_lock() {
                if let Some(d) = g.as_mut() {
                    if d.panel.is_some() {
                        if d.menu == MENU_CONFIRM {
                            if !asking_permission() {
                                answer(d, false);
                            }
                        } else {
                            close_menu(d);
                        }
                    }
                }
                break;
            }
            if time::uptime_ms() - start > 3000 {
                crate::println!("[keys] the desktop stayed busy for 3 s; opening Activity Monitor anyway");
                break;
            }
            crate::sched::sleep_ms(20);
        }
        open_tile(9);
    });
    true
}

/// A volume button on the Surface's edge: zooms while the Camera app shows its picture, else
/// changes the volume (a keyboard's volume keys always do). Not on the caller's thread, as
/// the desktop may be busy.
pub fn volume_button(up: bool) {
    if !STARTED.load(Ordering::Relaxed) {
        return;
    }
    let _ = crate::sched::spawn(move || {
        if !camapp::zoom_button(up) {
            levels::volume_step(up);
        }
    });
}

/// A media key from a physical keyboard (Fn+F1 and the like): brightness and sound also
/// work on the lock screen. Called on the keyboard's thread, so the work is done on another.
pub fn media_key(usage: u16) {
    if !STARTED.load(Ordering::Relaxed) {
        return;
    }
    if usage == crate::xhci::MEDIA_CAPTURE {
        shortcut(0, 0x46); // as Print Screen
        return;
    }
    let _ = crate::sched::spawn(move || {
        match usage {
            crate::xhci::MEDIA_BRIGHTER => levels::brightness_step(true),
            crate::xhci::MEDIA_DIMMER => levels::brightness_step(false),
            crate::xhci::MEDIA_LOUDER => levels::volume_step(true),
            crate::xhci::MEDIA_QUIETER => levels::volume_step(false),
            crate::xhci::MEDIA_MUTE => levels::toggle_mute(),
            crate::xhci::MEDIA_PLAY | crate::xhci::MEDIA_NEXT | crate::xhci::MEDIA_PREVIOUS | crate::xhci::MEDIA_STOP => {
                if !videoapp::media_key(usage) {
                    musicapp::media_key(usage);
                }
            }
            _ => {}
        }
    });
}

/// A shortcut from a physical keyboard (see xhci::Key::Shortcut). Called on the
/// keyboard's thread: the work happens on its own thread.
pub fn shortcut(mods: u8, code: u8) {
    use crate::xhci::{MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_WIN};
    if !STARTED.load(Ordering::Relaxed) || view() == View::Lock {
        return;
    }
    // The screenshot editor or a snip owns the screen.
    if shotedit::key(crate::xhci::Key::Shortcut(mods, code)) {
        return;
    }
    let _ = crate::sched::spawn(move || match (mods, code) {
        _ if winapp::browser_shortcut(mods, code) => {}
        _ if appmenu::key(mods, code) => {}
        // Windows key alone, Win+Space, Win+S: Spotlight.
        (MOD_WIN, 0 | 0x2C | 0x16) => {
            let open = DESK.lock().as_ref().is_some_and(|d| d.panel.is_some() && d.menu == MENU_SPOTLIGHT);
            if open {
                toggle_menu(MENU_SPOTLIGHT);
            } else {
                crate::println!("spotlight: opened by keys (mods {mods:#x}, key {code:#x})");
                open_spotlight("");
            }
        }
        (MOD_WIN, 0x07) => {
            // D: the desktop (every window out of the way).
            floating::clear();
            show(View::Home)
        }
        (MOD_WIN, 0x08) => open_tile(10),             // E: Files
        (MOD_WIN, 0x0C) => open_settings(""),         // I: Settings
        (MOD_WIN, 0x04) => toggle_menu(MENU_CC),      // A: quick settings
        (MOD_WIN, 0x11) => toggle_menu(MENU_NOTES),   // N: notifications
        (MOD_WIN, 0x1B) => toggle_menu(MENU_POWER),   // X: power
        (MOD_WIN, 0x15) => show(View::Terminal),      // R: run
        (MOD_WIN, 0x2B) => open_switcher(),           // Tab: task view
        (MOD_WIN, 0x0F) => {
            // L: lock (a PIN is needed first).
            lock_or_set_pin();
        }
        // Up: maximise. Down: restore, or minimise if already restored.
        (MOD_WIN, 0x52 | 0x51) => {
            let Some(i) = current_tile() else { return };
            if i == 0 {
                if code == 0x51 {
                    show(View::Home);
                }
                return;
            }
            if leave_full() {
                return;
            }
            let maxed = MAXED.load(Ordering::Relaxed) & (1 << i) != 0;
            if code == 0x51 && !maxed {
                show(View::Home);
            } else if (code == 0x52) != maxed {
                let frame = DESK.lock().as_ref().map(|d| d.frame);
                MAXED.fetch_xor(1 << i, Ordering::Relaxed);
                if let Some(f) = frame {
                    *NEXT_ANIM.lock() = Anim::Zoom(f);
                }
                show(view());
            }
        }
        // Left / Right: snap this app to that side, the previous app to the other.
        (MOD_WIN, 0x50 | 0x4F) => {
            let Some(i) = current_tile() else { return };
            let (pv, papp) = *PREVIOUS.lock();
            let Some(p) = tile_of(View::from(pv), papp).filter(|&p| p != i) else { return };
            let (a, b) = if code == 0x50 { (i, p) } else { (p, i) };
            crate::println!("{}", split_cmd(Some(a), Some(b)));
        }
        // Alt+Tab: back to the app before.
        (m, 0x2B) if m & !MOD_SHIFT == MOD_ALT => back(),
        // Alt+F4: close the app.
        (MOD_ALT, 0x3D) => {
            let Some(i) = current_tile() else { return };
            *NEXT_ANIM.lock() = Anim::None;
            let other = split_other(i);
            let mut next = quit_app(i);
            if let Some(o) = other {
                *SPLIT.lock() = None;
                let mut none = None;
                next = run_action(TILES[o].action, o as u8, &mut none).or(next);
            }
            if let Some(v) = next {
                show(v);
            }
        }
        // Win+W: close the window (as its red light does). Win+Q: quit the app, and
        // the Windows program it runs, if any.
        (MOD_WIN, 0x1A | 0x14) => {
            if code == 0x14 && crate::user::foreground() {
                crate::user::stop_foreground();
            }
            close_front();
        }
        // Print Screen (with any keys held): a screenshot. Win+Shift+S: snip.
        (_, 0x46) => clipui::screenshot(None),
        (m, 0x16) if m == MOD_WIN | MOD_SHIFT => shotedit::snip(),
        // Win+Shift+3 and 4: what keyboards made for Apple devices send to capture the
        // screen, or a part of it.
        (m, 0x20) if m == MOD_WIN | MOD_SHIFT => clipui::screenshot(None),
        (m, 0x21) if m == MOD_WIN | MOD_SHIFT => shotedit::snip(),
        // Ctrl+C / Ctrl+X / Ctrl+V.
        (MOD_CTRL, 0x06) => clipui::copy(false),
        (MOD_CTRL, 0x1B) => clipui::copy(true),
        (MOD_CTRL, 0x19) => clipui::paste(),
        _ => {}
    });
}

/// Close the front window (Win+W, Win+Q), as its red light does: the other side of
/// Split View, or the window behind, comes forward.
fn close_front() {
    close_front_as(false);
}

/// `now`: as for `quit_app_as`.
fn close_front_as(now: bool) {
    let Some(i) = current_tile() else { return };
    *NEXT_ANIM.lock() = Anim::None;
    let other = split_other(i);
    let mut next = quit_app_as(i, now);
    if progwin::of_tile(i).is_some() && next.is_none() {
        return; // it stays, with its question
    }
    let mut none = None;
    if let Some(o) = other {
        *SPLIT.lock() = None;
        next = run_action(TILES[o].action, o as u8, &mut none).or(next);
    } else if let Some(b) = floating::top_tile(Some(i)) {
        next = run_action(TILES[b].action, b as u8, &mut none).or(next);
    }
    if let Some(v) = next {
        show(v);
    }
}

/// Settings' person sheet takes the physical keyboard while it is open.
pub fn sheet_key(key: crate::xhci::Key) -> bool {
    filesapp::key(key)
        || (view() == View::Settings && settings::sheet_key(key))
        || (view() == View::Gallery && settings::text_sheet_open() && settings::text_sheet_key(key))
        || (view() == View::Win && winapp::key(key))
        || (view() == View::Draw && drawapp::key(key))
        || (view() == View::Editor && editapp::key(key))
        || (view() == View::Music && musicapp::key(key))
        || (view() == View::Store && storeapp::key(key))
        || (view() == View::Video && videoapp::key(key))
        || galleryapp::key(key)
}

/// A shortcut from a physical keyboard goes to the text box being typed in, or to the
/// Windows program in front. True: it was one for them.
pub fn field_key(key: crate::xhci::Key) -> bool {
    if !STARTED.load(Ordering::Relaxed) || view() == View::Lock {
        return false;
    }
    if crate::input::edit_of(key).is_some() && (spotlight_key(key) || (view() != View::Win && sheet_key(key))) {
        return true;
    }
    // (The Text Editor has its own Ctrl+S, Ctrl+F, Ctrl+W...)
    (view() == View::Editor && !spotlight_open_now() && editapp::key(key)) || (view() == View::Win && !spotlight_open_now() && winapp::edit_shortcut(key))
}

/// Text cut to fit `w` pixels (with "..."), for sheets drawn over Files.
fn explorer_fit(t: &str, size: RasterHeight, w: usize) -> String {
    fit(t, size, w)
}

/// Ask for the password of Wi-Fi network `ssid` in a sheet over Settings > Wi-Fi.
/// False when the desktop isn't running (the caller asks in the Terminal).
pub fn ask_wifi_password(ssid: &str) -> bool {
    if !STARTED.load(Ordering::Relaxed) {
        return false;
    }
    settings::ask_wifi_password(ssid);
    open_settings("wifi");
    true
}

/// Open Settings at page `name` (see settings::NAMES; empty keeps the last page).
pub fn open_settings(name: &str) {
    if name == "add" {
        settings::open_add();
    } else if name == "pin" {
        settings::open_pin();
    } else if !name.is_empty() {
        match settings::page_of(name) {
            Some(p) => settings::set_page(p),
            None => {
                crate::println!("settings: pages are {}", settings::NAMES.join(", "));
                return;
            }
        }
    }
    if view() == View::Settings {
        let mut g = DESK.lock();
        if let Some(d) = g.as_mut() {
            settings::draw(d);
        }
    } else {
        show(View::Settings);
    }
}

pub fn show(view: View) {
    if self::view() == View::Lock || tile_of(view, 0).is_some_and(|i| !app_or_offer(i)) {
        return;
    }
    show_inner(view, false);
}

/// The app on screen before this one (view, command app number), and the command
/// app number of the one on screen.
static PREVIOUS: Mutex<(u8, u8)> = Mutex::new((View::Home as u8, 0));
static SHOWN_APP: AtomicU8 = AtomicU8::new(2);

/// The command app chosen last is the one on screen (not still on its way there).
fn app_settled() -> bool {
    APP.load(Ordering::Relaxed) == SHOWN_APP.load(Ordering::Relaxed)
}

/// Back preview (after Android's predictive back): while a finger swipes in from the
/// left edge, a bubble at the edge grows with it and names where Back will land; past
/// the point where letting go goes back it turns solid. Let go before that, or slide
/// back, and nothing happens. (Picture under the bubble, and where.)
static BACK_PEEK: Mutex<Option<(Rect, Vec<u32>)>> = Mutex::new(None);

/// Where Back goes from here, by name.
fn back_name() -> String {
    let (v, app) = *PREVIOUS.lock();
    match View::from(v) {
        View::Home => String::from("Desktop"),
        View::App => String::from(TILES.get(app as usize).map_or("App", |t| t.title)),
        v => String::from(v.title()),
    }
}

/// Draw the back bubble for a swipe `dx` px in at height `y` (`armed`: letting go
/// goes back). Puts back what was under the last one first.
fn back_peek(d: &Desk, dx: i32, y: i32, armed: bool) {
    if dx <= 4 {
        return back_peek_end();
    }
    let b = d.bar;
    let name = alloc::format!("Back to {}", back_name());
    let small = d.small;
    let tw = framebuffer::text_width(&name, small, true);
    let full = b + b / 2 + tw + b / 2;
    // Width in steps of 4 px: a move of a pixel or two doesn't redraw it.
    let w = ((dx as usize).min(full).max(b / 2) + 2) / 4 * 4;
    let h = b + b / 4;
    let y0 = (y as usize).saturating_sub(h / 2).clamp(d.top, d.sh.saturating_sub(h));
    let r = Rect { x: 0, y: y0, w: w + b / 4, h };
    let key = (w, y0, armed);
    if *BACK_PEEK_KEY.lock() == Some(key) {
        return;
    }
    *BACK_PEEK_KEY.lock() = Some(key);
    let t0 = time::tsc_us();
    // All hidden, shown once: the old bubble's place put back, the new one drawn, then
    // both areas shown together (shown apart, the bubble flickered as it moved).
    let (was_over, was_hidden) = framebuffer::with_console(|c| (c.set_over(true), c.set_hidden(true))).unwrap_or((false, false));
    let old = BACK_PEEK.lock().take();
    framebuffer::with_console(|c| {
        if let Some((o, under)) = old.as_ref() {
            c.put_part(under, o.w, o.x, o.y, o.x, o.y, o.x + o.w, o.y + o.h);
        }
        let under = c.grab_all(r.x, r.y, r.w, r.h);
        *BACK_PEEK.lock() = Some((r, under));
    });
    let fill = if armed { crate::theme::accent() } else { Color(0x3A, 0x40, 0x4C) };
    let bg = framebuffer::with_console(|c| c.read_rect(r.x + r.w - 1, r.y, 1, 1)[0]).unwrap_or(Color(0, 0, 0));
    aa_round(0, y0, w, h, h / 2, fill, bg);
    // The arrow, and the name once there is room for it.
    let ax = w.saturating_sub(b).clamp(b / 4, b / 3);
    framebuffer::with_console(|c| c.draw_text_over(ax, y0 + (h - small.val()) / 2, "<", colors::TEXT, small, true));
    if w >= full {
        framebuffer::with_console(|c| c.draw_text_over(b, y0 + (h - small.val()) / 2, &name, colors::TEXT, small, true));
    }
    framebuffer::with_console(|c| {
        c.set_hidden(was_hidden);
        c.set_over(was_over);
        let (x1, y1) = match old.as_ref() {
            Some((o, _)) => ((o.x + o.w).max(r.x + r.w), (o.y + o.h).max(r.y + r.h)),
            None => (r.x + r.w, r.y + r.h),
        };
        let top = old.as_ref().map_or(r.y, |(o, _)| o.y.min(r.y));
        c.show_rect_always(0, top, x1, y1 - top);
    });
    let us = time::tsc_us() - t0;
    BACK_PEEK_US.fetch_max(us, Ordering::Relaxed);
}

/// The last bubble drawn (width, top, armed): unchanged, it isn't drawn again.
static BACK_PEEK_KEY: Mutex<Option<(usize, usize, bool)>> = Mutex::new(None);
/// Slowest bubble draw (us), for `desk`.
static BACK_PEEK_US: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Take the back bubble away (what was under it comes back).
fn back_peek_end() {
    *BACK_PEEK_KEY.lock() = None;
    let Some((r, under)) = BACK_PEEK.lock().take() else { return };
    framebuffer::with_console(|c| {
        let was = c.set_over(true);
        c.put_part(&under, r.w, r.x, r.y, r.x, r.y, r.x + r.w, r.y + r.h);
        c.set_over(was);
        c.show_rect_always(r.x, r.y, r.w, r.h);
    });
}

/// Go back to the app before this one.
fn back() {
    let (v, app) = *PREVIOUS.lock();
    APP.store(app, Ordering::Relaxed);
    show(View::from(v));
}

/// One app switch at a time (they come from the touch, shell and USB threads).
static SWITCH: Mutex<()> = Mutex::new(());

fn show_inner(view: View, force: bool) {
    // A dragged window's GPU layer left behind by a drag that never ended (it would
    // stay over everything): the screen is drawn whole now.
    if DRAG.lock().is_none() && crate::gpu::layers::any() {
        crate::gpu::layers::drop(DRAG_LAYER);
    }
    show_screen(view, force);
    // A privacy question still waiting for its answer comes back on top: a program's
    // window coming up (KeePass's main window after its first-start box) redraws the
    // whole screen, which wiped the question while the program waited 2 min for it.
    if view != View::Lock && asking_permission() {
        let mut g = DESK.lock();
        if let Some(d) = g.as_mut() {
            if d.panel.is_none() || d.menu != MENU_CONFIRM {
                d.panel_armed = None;
                d.menu = MENU_CONFIRM;
                draw_panel(d);
            }
        }
    }
}

fn show_screen(view: View, _force: bool) {
    if !STARTED.load(Ordering::Relaxed) {
        return;
    }
    crate::resting::wake_programs();
    // The Terminal can change anything: administrators only.
    if view == View::Terminal && !crate::accounts::is_admin() {
        notify(Some(0), "Terminal", "Only people allowed to change settings can use the Terminal.");
        return;
    }
    let _one_at_a_time = SWITCH.lock();
    // Full screen with the bars down: they go first, so no picture taken below
    // (thumbnails, floating windows) has them in it.
    if let Some(d) = DESK.lock().as_mut() {
        floating::hide(d);
        // (Nor the private album's photos.)
        if self::view() == View::Gallery && view != View::Gallery {
            galleryapp::cover(d);
        }
    }
    // A menu fading out (its row was just tapped) finishes first, so no picture
    // taken below (the old screen, thumbnails, floating windows) has it in it.
    settle_menu_fade();
    let anim = core::mem::replace(&mut *NEXT_ANIM.lock(), Anim::Auto);
    // The screen as it is now (below the menu bar), for the window animation.
    let old = if _force || anim == Anim::None || !FIRST_SHOWN.load(Ordering::Relaxed) {
        None
    } else {
        // The whole screen: a full-screen window covers the menu bar too.
        DESK.lock().as_ref().map(|d| (Rect { x: 0, y: 0, w: d.sw, h: d.sh }, d.frame))
    }
    .and_then(|(area, frame)| framebuffer::with_console(|c| (area, frame, c.grab(area.x, area.y, area.w, area.h))));
    let prev_view = self::view();
    let prev_tile = tile_of(prev_view, SHOWN_APP.load(Ordering::Relaxed));
    // Leaving an app: keep a small picture of its window for the app switcher.
    if let Some(t) = prev_tile.filter(|&t| Some(t) != tile_of(view, APP.load(Ordering::Relaxed))) {
        save_thumb(t);
        save_split_pic(t);
        // Another app comes in front: this one stays floating behind it (minimising,
        // going home and closing take it off the screen).
        if windowed(view) {
            if let Some(d) = DESK.lock().as_ref() {
                floating::push(d, t);
            }
        } else if view == View::Home && prev_view != View::Lock {
            floating::remove(t);
        }
    }
    if let Some(t) = tile_of(view, APP.load(Ordering::Relaxed)) {
        floating::remove(t);
    }
    // From here to the animation's end live pictures wait.
    let _flight = old.is_some().then(Flight::begin);
    // Nothing reaches the screen until the whole new screen is drawn (some drawing goes
    // only to the back buffer: floating windows, shadows).
    framebuffer::with_console(|c| c.freeze());
    let prev = VIEW.swap(view as u8, Ordering::Relaxed);
    crate::touch::set_strokes(matches!(view, View::Draw | View::Editor | View::Home));
    // Remember the app we left, for "back" (left-edge swipe, multi-finger swipe).
    let app_now = APP.load(Ordering::Relaxed);
    let app_before = SHOWN_APP.swap(app_now, Ordering::Relaxed);
    if (prev != view as u8 || app_before != app_now) && prev != View::Lock as u8 {
        *PREVIOUS.lock() = (prev, app_before);
    }
    if let Some(i) = current_tile() {
        RUNNING.fetch_or(1 << i, Ordering::Relaxed);
    }
    // A live camera picture belongs to the screen it started on (redrawing the same
    // screen, as after a window drag, keeps it going).
    if prev != view as u8 || app_before != app_now {
        crate::camera::stop_live();
        if prev == View::App as u8 && app_before == 2 {
            camapp::leave();
        }
        if prev == View::Gallery as u8 {
            galleryapp::left();
        }
        if prev == View::Files as u8 {
            filesapp::left();
        }
        if prev == View::Settings as u8 {
            settings::left();
        }
    }
    if prev == View::Terminal as u8 && view != View::Terminal {
        // A password question can't be answered off screen.
        ui::cancel_secret();
    }
    if prev == View::Settings as u8 && view != View::Settings {
        settings::close_sheet();
        save_settings();
    }
    framebuffer::with_console(|c| c.set_terminal_visible(view == View::Terminal));
    // Keyboard first: hiding it paints its area, which the app then draws over.
    ui::refresh_keyboard();
    screen_changed();
    let mut g = DESK.lock();
    let Some(d) = g.as_mut() else {
        framebuffer::with_console(|c| c.thaw());
        return;
    };
    // The whole screen is drawn again: a dock zoom's saved picture is stale.
    d.mag = None;
    d.app_hits.clear();
    d.armed = None;
    drop_menu(d);
    layout_window(d, view);
    draw_window(d, view);
    match view {
        View::Terminal => {
            // Its text lives in its window: moved or resized, every row is drawn again.
            let r = (d.win.x, d.win.y, d.win.w, d.win.h);
            if framebuffer::with_console(|c| c.set_term_window(Some(r))).unwrap_or(false) {
                crate::term::repaint();
            }
            // The on-screen keyboard lives in the window's lower part.
            ui::set_window(Some(r));
            framebuffer::with_console(|c| c.redraw_terminal());
        }
        View::Home => draw_home(d),
        View::Draw => drawapp::WIN.draw(d),
        View::Editor => editapp::WIN.draw(d),
        View::Music => musicapp::WIN.draw(d),
        View::Video => videoapp::WIN.draw(d),
        View::Store => storeapp::WIN.draw(d),
        View::Gallery => {
            galleryapp::draw(d);
            if prev != view as u8 {
                galleryapp::opened();
            }
        }
        View::Sensors => {
            clear_content(d);
            if !crate::ish::running() {
                // Starting the sensor hub takes a moment; its messages go to the terminal.
                crate::sched::spawn(crate::ish::switch_on);
            }
            draw_sensors(d);
        }
        View::Settings => {
            settings::paint(d);
            if prev != view as u8 {
                settings::opened();
            }
        }
        View::Activity => draw_activity(d),
        View::Log => logapp::draw(d),
        View::Files => {
            filesapp::draw(d);
            if prev != view as u8 {
                filesapp::opened();
            }
        }
        View::Win => winapp::draw(d),
        View::Lock => {
            d.pin_entry.clear();
            draw_lock(d)
        }
        View::App => camapp::draw(d),
    }
    draw_split_rest(d);
    draw_bar(d);
    // The window was drawn over the keyboard's area: the keyboard goes on top again
    // now, so the opening animation already shows every key.
    if view == View::Terminal && ui::keyboard_top().is_some() {
        ui::redraw_keyboard();
    }
    FIRST_SHOWN.store(true, Ordering::Relaxed);
    let Some((area, old_frame, before)) = old else {
        // No animation: the new screen appears at once.
        framebuffer::with_console(|c| {
            c.thaw();
            c.show_rect(0, 0, d.sw, d.sh);
        });
        if view == View::Terminal && crate::ui::keyboard_top().is_some() {
            crate::sched::spawn(crate::ui::redraw_keyboard);
        }
        return;
    };
    let after = framebuffer::with_console(|c| c.grab(area.x, area.y, area.w, area.h)).unwrap_or_default();
    framebuffer::with_console(|c| {
        c.thaw();
        // The menu bar (outside the animated area) is shown as it is.
        c.show_rect(0, 0, area.w, area.y);
    });
    // A part of a picture of `area`.
    let cut = |pic: &[u32], r: Rect| -> Vec<u32> {
        let mut out = Vec::with_capacity(r.w * r.h);
        for y in r.y..r.y + r.h {
            let from = (y - area.y) * area.w + (r.x - area.x);
            out.extend_from_slice(&pic[from..from + r.w]);
        }
        out
    };
    let changed = prev_view != view || prev_tile != current_tile();
    let new_frame = d.frame;
    match anim {
        // Maximise grows over the old screen; restore shrinks over the new one.
        Anim::Zoom(from) => {
            let pic = cut(&after, new_frame);
            let bg = if new_frame.w >= from.w { &before } else { &after };
            fly(area, bg, &pic, new_frame.w, new_frame.h, from, new_frame, &after, 200);
        }
        Anim::Auto if changed && windowed(view) => {
            // Opening: the window grows out of its dock icon.
            let from = front_tile().map_or(Rect { x: new_frame.x + new_frame.w / 2, y: new_frame.y + new_frame.h / 2, w: 1, h: 1 }, |i| dock_icon_rect(d, i));
            let pic = cut(&after, new_frame);
            // The keyboard (partly below the window) is there from the first frame.
            let mut bg = before.clone();
            if let Some(top) = ui::keyboard_top().filter(|_| view == View::Terminal && ui::keyboard_shown()) {
                let from_row = top.saturating_sub(area.y).min(area.h) * area.w;
                if after.len() == bg.len() {
                    bg[from_row..].copy_from_slice(&after[from_row..]);
                }
            }
            let bottom = ui::keyboard_top().filter(|_| view == View::Terminal && ui::keyboard_shown()).unwrap_or(area.y + area.h);
            fly_clipped(area, &bg, &pic, new_frame.w, new_frame.h, from, new_frame, &after, 240, bottom);
        }
        Anim::Auto if changed && view == View::Home && windowed(prev_view) => {
            // Going home: the window shrinks into its dock icon.
            if let Some(i) = prev_tile {
                let pic = cut(&before, old_frame);
                fly(area, &after, &pic, old_frame.w, old_frame.h, old_frame, dock_icon_rect(d, i), &after, 260);
            } else {
                framebuffer::with_console(|c| c.show_rect(area.x, area.y, area.w, area.h));
            };
        }
        _ => framebuffer::with_console(|c| c.show_rect(area.x, area.y, area.w, area.h)).unwrap_or(()),
    }
    // The animation's frames come from a picture taken before it started: keys the
    // keyboard drew meanwhile (from another thread) were painted over. Draw it again.
    if view == View::Terminal && crate::ui::keyboard_top().is_some() {
        crate::sched::spawn(crate::ui::redraw_keyboard);
    }
}

/// The first screen after boot has been drawn (it appears without animation).
static FIRST_SHOWN: AtomicBool = AtomicBool::new(false);

fn clear_content(d: &Desk) {
    let a = d.win;
    framebuffer::with_console(|c| {
        let bg = c.background();
        c.fill_rect(a.x, a.y, a.w, a.h, bg)
    });
}

// ---- app windows ----

/// Height of an app window's title bar.
fn title_bar_height(menu_bar: usize) -> usize {
    menu_bar
}

/// Apps whose window fills the screen (bit per `TILES` index); the others sit in a
/// smaller window on the wallpaper. The terminal always fills it.
static MAXED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

const TITLE_BG: Color = Color(0x26, 0x2A, 0x35);
const LIGHT_CLOSE: Color = Color(0xFF, 0x5F, 0x57);
const LIGHT_MIN: Color = Color(0xFE, 0xBC, 0x2E);
const LIGHT_ZOOM: Color = Color(0x28, 0xC8, 0x40);

/// How the next app switch animates.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Anim {
    /// Opening grows from the dock icon, going home shrinks into it.
    Auto,
    None,
    /// The window changes size (maximise or restore): from this frame.
    Zoom(Rect),
}
static NEXT_ANIM: Mutex<Anim> = Mutex::new(Anim::Auto);

/// What an open menu or panel puts in `bar_hits`: gone with the menu, and kept when only
/// the menu bar or the dock is drawn anew.
fn in_menu(t: &Target) -> bool {
    matches!(t, Target::PanelItem(_) | Target::CcSlider | Target::Level(_))
}

/// The menu item nearest to (x, y), if within `reach` px of it.
fn nearest_panel_item(hits: &[(Rect, Target)], x: i32, y: i32, reach: i32) -> Option<Target> {
    hits.iter()
        .filter(|(_, t)| matches!(t, Target::PanelItem(_)))
        .map(|(r, t)| {
            let dx = (r.x as i32 - x).max(x - (r.x + r.w) as i32 + 1).max(0);
            let dy = (r.y as i32 - y).max(y - (r.y + r.h) as i32 + 1).max(0);
            (dx.max(dy), *t)
        })
        .filter(|(dist, _)| *dist <= reach)
        .min_by_key(|(dist, _)| *dist)
        .map(|(_, t)| t)
}

/// Where each app's window was dragged to (top left), per `TILES` index.
static WIN_POS: Mutex<[Option<(usize, usize)>; APPS_MAX]> = Mutex::new([None; APPS_MAX]);
/// Each app's window size, once resized by an edge or corner (until it quits).
static WIN_SIZE: Mutex<[Option<(usize, usize)>; APPS_MAX]> = Mutex::new([None; APPS_MAX]);

const RS_LEFT: u8 = 1;
const RS_RIGHT: u8 = 2;
const RS_TOP: u8 = 4;
const RS_BOTTOM: u8 = 8;

/// The tap areas along the window's edges and at its corners: a finger-wide band
/// half outside, half inside the frame; corners first (they take both directions).
fn resize_hits(d: &Desk, f: Rect) -> Vec<(Rect, Target)> {
    let band = ((crate::gesture::px_per_mm() * 3.0) as usize).clamp(16, 32);
    let corner = band * 2;
    let half = band / 2;
    let (x0, y0) = (f.x.saturating_sub(half), f.y.saturating_sub(half).max(d.top));
    let (x1, y1) = ((f.x + f.w + half).min(d.sw), (f.y + f.h + half).min(d.sh));
    // The top edge only takes a thin strip of the title bar (the rest drags it).
    let top_in = (band / 3).max(4);
    let top_h = (f.y + top_in).saturating_sub(y0).max(1);
    let mut v = Vec::new();
    let cw = corner.min(f.w / 3);
    let ch = corner.min(f.h / 3);
    v.push((Rect { x: x0, y: y0, w: cw, h: top_h.max(ch / 2) }, Target::WinResize(RS_LEFT | RS_TOP)));
    v.push((Rect { x: x1.saturating_sub(cw), y: y0, w: cw, h: top_h.max(ch / 2) }, Target::WinResize(RS_RIGHT | RS_TOP)));
    v.push((Rect { x: x0, y: y1.saturating_sub(ch), w: cw, h: ch }, Target::WinResize(RS_LEFT | RS_BOTTOM)));
    v.push((Rect { x: x1.saturating_sub(cw), y: y1.saturating_sub(ch), w: cw, h: ch }, Target::WinResize(RS_RIGHT | RS_BOTTOM)));
    v.push((Rect { x: x0, y: y0, w: (f.x + half).saturating_sub(x0).max(1), h: y1 - y0 }, Target::WinResize(RS_LEFT)));
    v.push((Rect { x: (f.x + f.w).saturating_sub(half), y: y0, w: x1 - (f.x + f.w).saturating_sub(half), h: y1 - y0 }, Target::WinResize(RS_RIGHT)));
    v.push((Rect { x: x0, y: y0, w: x1 - x0, h: top_h }, Target::WinResize(RS_TOP)));
    v.push((Rect { x: x0, y: (f.y + f.h).saturating_sub(half), w: x1 - x0, h: y1 - (f.y + f.h).saturating_sub(half) }, Target::WinResize(RS_BOTTOM)));
    v
}

/// A resize in progress: which edges move, where the finger started, the frame
/// then, what the screen showed (rows from the menu bar down), and the outline now.
struct Resize {
    edges: u8,
    start: (i32, i32),
    from: Rect,
    back: Vec<u32>,
    shown: Rect,
    moved: bool,
}
static RESIZE: Mutex<Option<Resize>> = Mutex::new(None);

fn resize_start(d: &Desk, edges: u8, x: i32, y: i32) {
    let back = framebuffer::with_console(|c| {
        c.freeze();
        c.grab_all(0, d.top, d.sw, d.sh - d.top)
    })
    .unwrap_or_default();
    *RESIZE.lock() = Some(Resize { edges, start: (x, y), from: d.frame, back, shown: d.frame, moved: false });
}

/// The smallest window an app is laid out for: its cards and rows fit down to
/// this size and no further (smaller, they ran out over the wallpaper: the owner
/// 12-23). The Terminal and Files scroll, so they go smaller.
fn window_min_size(d: &Desk, tile: Option<usize>) -> (usize, usize) {
    let all_h = d.h - d.top;
    let (w, h) = match tile {
        // The keyboard's bottom row (arrows) needs this width.
        Some(0) => (d.w * 3 / 5, all_h / 2),
        Some(10) => (d.w * 2 / 5, all_h / 2),
        // Settings' tab pills (Brightness, Text size, Screen, Night light) need more.
        Some(7) => (d.w * 3 / 5, all_h * 2 / 3),
        _ => (d.w / 2, all_h * 2 / 3),
    };
    (w.max(d.bar * 8).min(d.w), (h + d.tb).min(d.sh - d.top))
}

/// The frame a resize gives for the finger at (x, y).
fn resize_rect(d: &Desk, r: &Resize, x: i32, y: i32) -> Rect {
    let (dx, dy) = (x - r.start.0, y - r.start.1);
    let f = r.from;
    let (min_w, min_h) = window_min_size(d, current_tile());
    let (mut x0, mut y0, mut x1, mut y1) = (f.x as i32, f.y as i32, (f.x + f.w) as i32, (f.y + f.h) as i32);
    if r.edges & RS_LEFT != 0 {
        x0 = (x0 + dx).clamp(0, x1 - min_w as i32);
    }
    if r.edges & RS_RIGHT != 0 {
        x1 = (x1 + dx).clamp(x0 + min_w as i32, d.sw as i32);
    }
    if r.edges & RS_TOP != 0 {
        y0 = (y0 + dy).clamp(d.top as i32, y1 - min_h as i32);
    }
    if r.edges & RS_BOTTOM != 0 {
        y1 = (y1 + dy).clamp(y0 + min_h as i32, d.sh as i32);
    }
    Rect { x: x0 as usize, y: y0 as usize, w: (x1 - x0) as usize, h: (y1 - y0) as usize }
}

/// The four strips (x, y, w, h) of an outline `t` px thick.
fn outline_strips(r: Rect, t: usize) -> [(usize, usize, usize, usize); 4] {
    let t = t.min(r.w / 2).min(r.h / 2).max(1);
    [(r.x, r.y, r.w, t), (r.x, r.y + r.h - t, r.w, t), (r.x, r.y, t, r.h), (r.x + r.w - t, r.y, t, r.h)]
}

const RESIZE_LINE: usize = 4;

fn resize_move(d: &Desk, x: i32, y: i32) {
    let mut g = RESIZE.lock();
    let Some(r) = g.as_mut() else { return };
    let new = resize_rect(d, r, x, y);
    if new == r.shown {
        return;
    }
    r.moved = true;
    let old = r.shown;
    let (sw, top) = (d.sw, d.top);
    framebuffer::with_console(|c| {
        let was = c.set_hidden(true);
        c.set_over(true);
        // The old outline goes (what the screen showed there), the new one comes.
        for (sx, sy, w, h) in outline_strips(old, RESIZE_LINE) {
            if r.back.len() >= sw * (d.sh - top) && sy >= top {
                c.put_part(&r.back, sw, 0, top, sx, sy, sx + w, sy + h);
            }
        }
        for (k, (sx, sy, w, h)) in outline_strips(new, RESIZE_LINE).into_iter().enumerate() {
            let _ = k;
            c.fill_rect(sx, sy, w, h, Color(0x9C, 0xC8, 0xFF));
        }
        c.set_over(false);
        c.set_hidden(was);
        for (sx, sy, w, h) in outline_strips(old, RESIZE_LINE).into_iter().chain(outline_strips(new, RESIZE_LINE)) {
            c.show_rect_always(sx, sy, w, h);
        }
    });
    r.shown = new;
}

/// The finger lifted: true if the window has a new size and place (the caller draws
/// the screen again); otherwise the outline goes.
fn resize_end(d: &mut Desk) -> bool {
    let Some(r) = RESIZE.lock().take() else { return false };
    let changed = r.moved && r.shown != r.from;
    framebuffer::with_console(|c| {
        if !changed && r.back.len() >= d.sw * (d.sh - d.top) {
            let was = c.set_hidden(true);
            c.set_over(true);
            c.put_part(&r.back, d.sw, 0, d.top, 0, d.top, d.sw, d.sh);
            c.set_over(false);
            c.set_hidden(was);
        }
        c.thaw();
        c.show_rect(0, d.top, d.sw, d.sh - d.top);
    });
    if !changed {
        return false;
    }
    let n = r.shown;
    if let Some(i) = current_tile() {
        WIN_SIZE.lock()[i] = Some((n.w, n.h));
        WIN_POS.lock()[i] = Some((n.x, n.y));
        MAXED.fetch_and(!(1 << i), Ordering::Relaxed);
        set_snapped(i, None);
        crate::println!("window: {} resized to {}x{} at {},{}", TILES[i].title, n.w, n.h, n.x, n.y);
    }
    true
}

/// Windows snapped to a screen half by dragging them to the left or right edge
/// (Windows 11 Snap): bit per `TILES` index, [0] left half, [1] right half.
static SNAPPED: [core::sync::atomic::AtomicU32; 2] = [const { core::sync::atomic::AtomicU32::new(0) }; 2];
/// The front window's height before the dock cut it off (it may hang below the dock).
/// The window in front is maximised (laid out down to the screen's bottom): the
/// dock's island is hidden meanwhile.
static MAXED_NOW: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn maxed_now() -> bool {
    MAXED_NOW.load(Ordering::Relaxed) && windowed(view())
}

static FULL_H: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Which half app `i` is snapped to.
fn snapped(i: usize) -> Option<Snap> {
    if SNAPPED[0].load(Ordering::Relaxed) & (1 << i) != 0 {
        Some(Snap::Left)
    } else if SNAPPED[1].load(Ordering::Relaxed) & (1 << i) != 0 {
        Some(Snap::Right)
    } else {
        None
    }
}

fn set_snapped(i: usize, s: Option<Snap>) {
    SNAPPED[0].fetch_and(!(1 << i), Ordering::Relaxed);
    SNAPPED[1].fetch_and(!(1 << i), Ordering::Relaxed);
    match s {
        Some(Snap::Left) => SNAPPED[0].fetch_or(1 << i, Ordering::Relaxed),
        Some(Snap::Right) => SNAPPED[1].fetch_or(1 << i, Ordering::Relaxed),
        _ => 0,
    };
}

/// How much of a window's width stays on the screen when it is pushed off the right
/// edge (enough of the title bar to grab it again, as in Windows 11).
fn window_keep(d: &Desk) -> usize {
    (d.bar * 4).max(160).min(d.w / 2)
}

/// How much of a window's height stays above the dock when it is pulled down behind
/// it: the title bar and a strip of the app (apps lay out into what shows, and some
/// need a little room).
fn window_min_show(d: &Desk) -> usize {
    d.tb + d.bar * 3
}

/// Where a dragged window lets go to: a screen half, or the whole screen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Snap {
    None,
    Left,
    Right,
    Max,
}

/// A window being dragged by its title bar: its picture, where the finger grabbed
/// it (offset in the window), and where the picture is drawn. `bounds`: app area
/// width, menu bar height, app area bottom (the dock's top).
struct Drag {
    pic: Vec<u32>,
    size: (usize, usize),
    /// How round its top corners are.
    round: usize,
    grab: (i32, i32),
    /// Where the picture's top left is drawn now (it may be off the screen).
    at: (i32, i32),
    bounds: (usize, usize, usize),
    /// Width that must stay on the screen, and height that must stay above the dock.
    keep: i32,
    tb: i32,
    /// Where the window is shown (sub-pixel), following the finger.
    pos: (f32, f32),
    /// What is behind the window (wallpaper and floating windows), rows from the
    /// menu bar down, `bounds.0` wide: painted where the window was.
    backdrop: Vec<u32>,
    /// The same with the snap preview on it, while the finger is in a snap zone.
    tinted: Option<Vec<u32>>,
    snap: Snap,
    /// Where the finger started, and whether it has travelled far (a snap needs a
    /// deliberate drag, not a grab that starts next to an edge).
    start: (i32, i32),
    travelled: bool,
    /// Frame-paced following (AOSP-style resampling): the finger's last reported
    /// place and when it came, its smoothed speed (px/ms), and when the last frame
    /// was drawn. Reports come every 4-12 ms with stalls, so drawing each one as it
    /// lands moved the window in uneven steps.
    seen: (i32, i32),
    t_seen: u64,
    vel: (f32, f32),
    t_frame: u64,
    /// When the finger came back after a panel silence (it jumped): the window
    /// glides there more slowly for a moment, so the catch-up isn't a snap.
    t_jump: u64,
    /// The app may snap (not the Terminal, not in Split View).
    can_snap: bool,
    /// The dock's top: snapped windows end there.
    dock: usize,
    /// The window is a GPU layer (tear-free frames on): the console holds only what is
    /// behind it (and, under the dock's island, the window as well, as the island is
    /// drawn over it by the processor); each move just moves the layer.
    layer: bool,
}
static DRAG: Mutex<Option<Drag>> = Mutex::new(None);

/// The GPU layer the dragged window goes into.
const DRAG_LAYER: usize = 0;

/// The dock's island as a hole for a layer (x0, y0, x1, y1).
fn island_hole() -> Option<(usize, usize, usize, usize)> {
    framebuffer::with_console(|c| c.island()).flatten().map(|(x, y, w, h)| (x, y, x + w, y + h))
}

/// GPU-layer drag: the window's part under the dock's island goes into the console
/// (over `back`, the backdrop or its tinted copy), and the island over it; out of
/// sight, shown by the caller.
fn drag_island_part(dr: &Drag, back: &[u32], at: (i32, i32)) {
    let Some((x0, y0, x1, y1)) = island_hole() else { return };
    let (w, top, h) = dr.bounds;
    let (y0, y1, x1) = (y0.max(top), y1.min(h), x1.min(w));
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let was = framebuffer::with_console(|c| {
        let was = c.set_hidden(true);
        if back.len() >= w * (h - top) {
            c.put_part(back, w, 0, top, x0, y0, x1, y1);
        }
        c.put_window(&dr.pic, dr.size.0, dr.size.1, at.0, at.1, (x0, y0, x1, y1), dr.round);
        was
    })
    .unwrap_or(false);
    paint_island();
    framebuffer::with_console(|c| c.set_hidden(was));
}

/// GPU-layer drag over: the window goes into the console where the layer shows it,
/// then the layer goes (in one step for the frame clock, so no frame lacks it).
fn drag_layer_done(dr: &mut Drag) {
    if !dr.layer {
        return;
    }
    dr.layer = false;
    let (w, top, h) = dr.bounds;
    let was = framebuffer::with_console(|c| {
        let was = c.set_hidden(true);
        c.put_window(&dr.pic, dr.size.0, dr.size.1, dr.at.0, dr.at.1, (0, top, w, h), dr.round);
        was
    })
    .unwrap_or(false);
    paint_island();
    framebuffer::with_console(|c| {
        c.set_hidden(was);
        c.show_rect_always(0, top, w, h - top);
        crate::gpu::layers::drop(DRAG_LAYER);
    });
}
static DRAG_RUNNING: AtomicBool = AtomicBool::new(false);
static DRAG_TID: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// A window is being dragged (live pictures hold off drawing meanwhile).
pub fn dragging() -> bool {
    DRAG_ON.load(Ordering::Acquire)
}
static DRAG_ON: AtomicBool = AtomicBool::new(false);
/// The finger dragging the window: its moves skip the desktop lock when another
/// thread holds it (a trace showed the touch reader stuck 225 ms behind a redraw).
static DRAG_FAST: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static DRAG_SLOT: AtomicU8 = AtomicU8::new(u8::MAX);
/// The finger's latest place (x << 32 | y), written by touch without waiting for the
/// drag loop (which holds DRAG while it draws: touch used to wait for each frame,
/// so finger reports bunched up and the window jumped).
static DRAG_FINGER: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
fn pack(x: i32, y: i32) -> u64 {
    (x as u32 as u64) << 32 | y as u32 as u64
}
fn unpack(v: u64) -> (i32, i32) {
    ((v >> 32) as u32 as i32, v as u32 as i32)
}
/// A finger step bigger than this (px) is a jump (the panel paused, or handed the
/// finger to a new contact): the window glides there over a few frames instead.
const DRAG_JUMP: f32 = 28.0;
/// Smooth following on (`drag smooth off` = window jumps to each report, as before).
pub static DRAG_SMOOTH: AtomicBool = AtomicBool::new(true);
/// A dragged window goes on a GPU layer when tear-free frames are on (`desk layers off`
/// leaves it to the processor).
pub static DRAG_LAYERS: AtomicBool = AtomicBool::new(true);
/// Follow time constant (ms): the window closes the gap to the finger with this lag,
/// mostly cancelled by leading the finger by its speed times the same time.
const FOLLOW_MS: f32 = 14.0;
/// How far (px) the window may lead the finger on its speed.
const LEAD_MAX: f32 = 24.0;

/// Next window place for a frame: eases towards where the finger is heading.
fn follow(dr: &mut Drag, finger: (i32, i32), t: (f32, f32)) -> (f32, f32) {
    let now = time::tsc_us();
    if finger != dr.seen {
        let dt = (now.saturating_sub(dr.t_seen) as f32 / 1000.0).max(4.0);
        let n = ((finger.0 - dr.seen.0) as f32 / dt, (finger.1 - dr.seen.1) as f32 / dt);
        // After a stall (panel silence, contact hand-over) the step is a jump, not speed.
        dr.vel = if dt > 60.0 { (0.0, 0.0) } else { (dr.vel.0 * 0.5 + n.0 * 0.5, dr.vel.1 * 0.5 + n.1 * 0.5) };
        let far = (finger.0 - dr.seen.0).abs().max((finger.1 - dr.seen.1).abs());
        if dt > 60.0 && far > 12 {
            dr.t_jump = now;
        }
        dr.seen = finger;
        dr.t_seen = now;
    }
    let age = now.saturating_sub(dr.t_seen) as f32 / 1000.0;
    // No new report for a while: the finger has probably stopped; stop leading.
    let fade = if age <= 16.0 { 1.0 } else { (1.0 - (age - 16.0) / 40.0).max(0.0) };
    let lead = |v: f32| (v * FOLLOW_MS * fade).clamp(-LEAD_MAX, LEAD_MAX);
    let goal = (t.0 + lead(dr.vel.0), t.1 + lead(dr.vel.1));
    let dt = if dr.t_frame == 0 { 8.0 } else { (now.saturating_sub(dr.t_frame) as f32 / 1000.0).clamp(1.0, 50.0) };
    dr.t_frame = now;
    // Panel silences of 0.4-1.2 s with the finger moving (drag9 trace): the finger
    // comes back far away; ~3x slower follow for 200 ms makes that a glide.
    let tau = if now.saturating_sub(dr.t_jump) < 200_000 { FOLLOW_MS * 3.0 } else { FOLLOW_MS };
    let a = dt / (dt + tau);
    let step = |p: f32, g: f32| {
        let d = g - p;
        if d.abs() < 0.5 { g } else { p + d * a }
    };
    (step(dr.pos.0, goal.0), step(dr.pos.1, goal.1))
}
/// Drag stats for `desk`: frames drawn, draws over 8 ms, slowest draw, longest gap
/// between frames, finger updates, biggest finger jump (px) between updates.
static DRAG_STATS: [core::sync::atomic::AtomicU64; 6] = [const { core::sync::atomic::AtomicU64::new(0) }; 6];
fn drag_stat_max(i: usize, v: u64) {
    DRAG_STATS[i].fetch_max(v, Ordering::Relaxed);
}

/// Start dragging the window (finger at x, y on its title bar). The window's shadow
/// is taken off (wallpaper drawn around it), so nothing is left behind as it moves.
fn drag_start(d: &Desk, x: i32, y: i32) {
    // A second finger (or the touchpad) while one drag runs: the window on screen
    // isn't at d.frame any more, so grabbing it again would copy wallpaper.
    if DRAG.lock().is_some() {
        return;
    }
    // Live pictures (the camera) stop drawing first: one drawn while the wallpaper
    // behind is being captured ended up in it, and was then painted wherever the
    // window had been for the whole drag.
    DRAG_ON.store(true, Ordering::Release);
    settle_menu_fade();
    let f = d.frame;
    // A window hanging below the dock is cut off there: the picture gets its full
    // height back (the hidden part plain), so it keeps its shape when pulled up.
    let full_h = FULL_H.load(Ordering::Relaxed).max(f.h);
    let mut pic = framebuffer::with_console(|c| c.grab_lower(f.x, f.y, f.w, f.h)).unwrap_or_default();
    if full_h > f.h {
        let fill = framebuffer::with_console(|c| c.grab_lower(f.x + f.w / 2, f.y + f.h - 1, 1, 1)).unwrap_or_default().first().copied().unwrap_or(0);
        pic.resize(f.w * full_h, fill);
    }
    let was = framebuffer::with_console(|c| c.set_hidden(true)).unwrap_or(false);
    fill_wall(0, d.top, d.w, d.h - d.top, d.h);
    // Down to the screen's bottom (the window may go behind the dock's island).
    fill_wall(0, d.h, d.w, d.sh - d.h, d.sh);
    deskicons::draw(d);
    floating::draw_back(d);
    let backdrop = framebuffer::with_console(|c| c.grab_lower(0, d.top, d.w, d.sh - d.top)).unwrap_or_default();
    let round = if f.w == d.w { 0 } else { d.bar / 3 };
    // Tear-free frames: the window becomes a GPU layer (put before the console
    // changes, so no frame shows the backdrop alone), and the console keeps only its
    // part under the dock's island. `desk layers off` keeps the processor drawing it.
    let layer = DRAG_LAYERS.load(Ordering::Relaxed)
        && crate::gpu::layers::put(DRAG_LAYER, &pic, f.w, full_h, f.x as i32, f.y as i32, (0, d.top, d.w, d.sh), island_hole(), round);
    if layer {
        if let Some((x0, y0, x1, y1)) = island_hole() {
            framebuffer::with_console(|c| c.put_window(&pic, f.w, full_h, f.x as i32, f.y as i32, (x0, y0.max(d.top), x1, y1.min(d.sh)), round));
        }
    } else {
        framebuffer::with_console(|c| c.put_window(&pic, f.w, full_h, f.x as i32, f.y as i32, (0, d.top, d.w, d.sh), round));
    }
    paint_island();
    framebuffer::with_console(|c| {
        c.set_hidden(was);
        c.show_rect(0, d.top, d.w, d.sh - d.top);
        // Until the finger lifts only the drag reaches the screen: an app redrawing
        // itself meanwhile (Files rescanning drives) left its old picture where the
        // window had been.
        c.freeze();
    });
    // The panel hands a moving finger to a new contact every ~70 px; without joining
    // those, each hand-over ended the drag and redrew the whole window (the jitter).
    crate::touch::set_strokes(true);
    DRAG_FINGER.store(pack(x, y), Ordering::Release);
    let can_snap = current_tile().is_some_and(|i| i != 0) && split_frame(d).is_none();
    *DRAG.lock() = Some(Drag {
        pic,
        size: (f.w, full_h),
        round,
        grab: (x - f.x as i32, y - f.y as i32),
        at: (f.x as i32, f.y as i32),
        bounds: (d.w, d.top, d.sh),
        keep: window_keep(d) as i32,
        tb: window_min_show(d) as i32,
        pos: (f.x as f32, f.y as f32),
        backdrop,
        tinted: None,
        snap: Snap::None,
        start: (x, y),
        travelled: false,
        seen: (x, y),
        t_seen: time::tsc_us(),
        vel: (0.0, 0.0),
        t_frame: 0,
        t_jump: 0,
        can_snap,
        dock: d.h,
        layer,
    });
}

/// The finger moved: the drag loop draws the window there right away.
fn drag_move(x: i32, y: i32) {
    if !DRAG_ON.load(Ordering::Acquire) {
        return;
    }
    let (px, py) = unpack(DRAG_FINGER.swap(pack(x, y), Ordering::AcqRel));
    DRAG_STATS[4].fetch_add(1, Ordering::Relaxed);
    drag_stat_max(5, (x - px).abs().max((y - py).abs()) as u64);
    if !DRAG_RUNNING.swap(true, Ordering::SeqCst) {
        let id = crate::sched::spawn(drag_loop);
        DRAG_TID.store(id, Ordering::Release);
    } else {
        // Every touch report gets its own frame (the loop used to wait for a 60 Hz
        // tick, which the 4 ms scheduler stretched: half the reports were never drawn).
        crate::sched::wake(DRAG_TID.load(Ordering::Acquire));
    }
}

/// Draws the dragged window whenever the finger moves (woken by `drag_move`), and
/// keeps drawing while the window glides after a jump.
fn drag_loop() {
    let mut last = 0u64;
    loop {
        let u0 = time::tsc_us();
        {
            let mut g = DRAG.lock();
            let Some(dr) = g.as_mut() else { break };
            if drag_frame(dr, None) {
                let took = time::tsc_us() - u0;
                DRAG_STATS[0].fetch_add(1, Ordering::Relaxed);
                if took > 8_000 {
                    DRAG_STATS[1].fetch_add(1, Ordering::Relaxed);
                }
                drag_stat_max(2, took);
                if last != 0 {
                    drag_stat_max(3, u0 - last);
                }
                last = u0;
            }
        }
        crate::sched::sleep_ms(8);
    }
    DRAG_RUNNING.store(false, Ordering::SeqCst);
}

/// Nearest whole pixel (no `floor` without std).
fn round_px(v: f32) -> i32 {
    let t = v as i32;
    if v - t as f32 >= 0.5 {
        t + 1
    } else if t as f32 - v > 0.5 {
        t - 1
    } else {
        t
    }
}

/// iOS-style rubber band: past `lo` or `hi` the window moves less and less.
fn rubber(v: i32, lo: i32, hi: i32) -> f32 {
    let r = |o: f32| {
        let m = 120.0;
        m * (1.0 - 1.0 / (o * 0.55 / m + 1.0))
    };
    if v < lo {
        lo as f32 - r((lo - v) as f32)
    } else if v > hi {
        hi as f32 + r((v - hi) as f32)
    } else {
        v as f32
    }
}

/// Where the window's top left may rest: x from the left edge up to `keep` px left on
/// the screen at the right, y from under the menu bar down to the title bar sitting on
/// the dock.
fn drag_limits(dr: &Drag) -> ((i32, i32), (i32, i32)) {
    let (w, top, h) = dr.bounds;
    ((0, w as i32 - dr.keep), (top as i32, (h as i32 - dr.tb).max(top as i32)))
}

/// Where the finger puts the window (rubber-banded past the limits).
fn drag_target(dr: &Drag, f: (i32, i32)) -> (f32, f32) {
    let ((lx, hx), (ly, hy)) = drag_limits(dr);
    (rubber(f.0 - dr.grab.0, lx, hx), rubber(f.1 - dr.grab.1, ly, hy))
}

/// The snap zone the finger is in: the left or right screen edge (a half) or the
/// menu bar (the whole screen), only after a deliberate drag.
fn snap_zone(dr: &Drag, f: (i32, i32)) -> Snap {
    if !dr.can_snap || !dr.travelled {
        return Snap::None;
    }
    let (w, top, _) = dr.bounds;
    let zone = ((crate::gesture::px_per_mm() * 2.5) as i32).clamp(10, 32);
    if f.0 <= zone {
        Snap::Left
    } else if f.0 >= w as i32 - 1 - zone {
        Snap::Right
    } else if f.1 < top as i32 * 3 / 4 {
        Snap::Max
    } else {
        Snap::None
    }
}

/// The screen area a snap fills.
fn snap_rect(bounds: (usize, usize, usize), s: Snap) -> Option<Rect> {
    let (w, top, h) = bounds;
    // `h`: the dock's top (the snapped window ends there).
    let hw = w / 2;
    match s {
        Snap::Left => Some(Rect { x: 0, y: top, w: hw, h: h - top }),
        Snap::Right => Some(Rect { x: w - hw, y: top, w: hw, h: h - top }),
        Snap::Max => Some(Rect { x: 0, y: top, w, h: h - top }),
        Snap::None => None,
    }
}

/// The backdrop with a frosted preview of where the window will snap.
fn tint_preview(dr: &Drag, s: Snap) -> Option<Vec<u32>> {
    let r = snap_rect((dr.bounds.0, dr.bounds.1, dr.dock), s)?;
    let (w, top, _) = dr.bounds;
    let mut t = dr.backdrop.clone();
    let m = 10usize;
    let (x0, y0, x1, y1) = (r.x + m, r.y + m, r.x + r.w - m, r.y + r.h - m);
    for y in y0..y1 {
        let row = (y - top) * w;
        for x in x0..x1 {
            let Some(p) = t.get_mut(row + x) else { continue };
            let edge = y < y0 + 2 || y + 2 >= y1 || x < x0 + 2 || x + 2 >= x1;
            let a: u32 = if edge { 150 } else { 70 };
            let k = |s: u32| (((*p >> s & 0xFF) * (256 - a) + 0xFF * a) / 256) << s;
            *p = k(0) | k(8) | k(16);
        }
    }
    Some(t)
}

/// One frame: the window at the finger (`to`: at this place instead).
fn drag_frame(dr: &mut Drag, to: Option<(f32, f32)>) -> bool {
    let finger = unpack(DRAG_FINGER.load(Ordering::Acquire));
    let (w, top, h) = dr.bounds;
    if !dr.travelled {
        let far = ((crate::gesture::px_per_mm() * 8.0) as i32).max(40);
        dr.travelled = (finger.0 - dr.start.0).abs().max((finger.1 - dr.start.1).abs()) > far;
    }
    let (mut px, mut py) = dr.pos;
    if let Some((tx, ty)) = to {
        (px, py) = (tx, ty);
    } else {
        let (tx, ty) = drag_target(dr, finger);
        if DRAG_SMOOTH.load(Ordering::Relaxed) {
            (px, py) = follow(dr, finger, (tx, ty));
        } else {
            let step = |p: f32, t: f32| if (t - p).abs() <= DRAG_JUMP { t } else { p + (t - p) * 0.5 };
            px = step(px, tx);
            py = step(py, ty);
        }
    }
    dr.pos = (px, py);
    // The snap preview comes and goes with the finger.
    let snap = if to.is_some() { dr.snap } else { snap_zone(dr, finger) };
    let repaint = snap != dr.snap;
    if repaint {
        dr.snap = snap;
        dr.tinted = tint_preview(dr, snap);
    }
    let new = (round_px(px), round_px(py));
    let old = dr.at;
    if new == old && !repaint {
        return false;
    }
    let (ww, wh) = (dr.size.0 as i32, dr.size.1 as i32);
    let clip = (0usize, top, w, h);
    if dr.layer {
        // The GPU moves the window. The processor only redraws the island's area
        // (when the window is or was under it) or, when the snap preview came or
        // went, the backdrop; the layer moves in the same step as those reach the
        // console's frame, so the clock never shows one without the other.
        let back = dr.tinted.as_ref().unwrap_or(&dr.backdrop);
        if repaint {
            framebuffer::with_console(|c| {
                let was = c.set_hidden(true);
                if back.len() >= w * (h - top) {
                    c.put_part(back, w, 0, top, 0, top, w, h);
                }
                c.set_hidden(was);
            });
        }
        let low = (old.1.max(new.1) + wh) as usize;
        let island = island_hole().filter(|i| low > i.1);
        if island.is_some() || repaint {
            drag_island_part(dr, back, new);
        }
        framebuffer::with_console(|c| {
            crate::gpu::layers::move_to(DRAG_LAYER, new.0, new.1);
            if repaint {
                c.show_rect_always(0, top, w, h - top);
            } else if let Some((x0, y0, x1, y1)) = island {
                c.show_rect_always(x0, y0, x1 - x0, y1 - y0);
            }
        });
        dr.at = new;
        return true;
    }
    framebuffer::with_console(|c| {
        let was = c.set_hidden(true);
        let back = dr.tinted.as_ref().unwrap_or(&dr.backdrop);
        // What was behind, over everything the old and new places cover (anything
        // drawn there meanwhile goes too), then the window.
        let (x0, y0) = (old.0.min(new.0).max(0), old.1.min(new.1).max(top as i32));
        let (x1, y1) = ((old.0.max(new.0) + ww).min(w as i32), (old.1.max(new.1) + wh).min(h as i32));
        let (x0, y0, x1, y1) = if repaint { (0, top as i32, w as i32, h as i32) } else { (x0, y0, x1, y1) };
        if x0 < x1 && y0 < y1 && back.len() >= w * (h - top) {
            c.put_part(back, w, 0, top, x0 as usize, y0 as usize, x1 as usize, y1 as usize);
        }
        c.put_window(&dr.pic, dr.size.0, dr.size.1, new.0, new.1, clip, dr.round);
        c.set_hidden(was);
        if x0 < x1 && y0 < y1 {
            c.show_rect_always(x0 as usize, y0 as usize, (x1 - x0) as usize, (y1 - y0) as usize);
        }
    });
    // Behind the dock's island: it is drawn again on top.
    let low = (old.1.max(new.1) + wh) as usize;
    if let Some(a) = framebuffer::with_console(|c| c.island()).flatten()
        && low > a.1
    {
        paint_island();
        framebuffer::with_console(|c| c.show_rect_always(a.0, a.1, a.2, a.3));
    }
    dr.at = new;
    true
}

/// Where the title bar was pressed (a drag starts from there on the first move).
static TITLE_AT: Mutex<(i32, i32)> = Mutex::new((0, 0));
/// Where the finger on the title bar is now (full screen: dragged down = restore).
static TITLE_LAST: Mutex<(i32, i32)> = Mutex::new((0, 0));
/// Per finger: it travelled between press and lift (a drag, not a tap).
static TAP_MOVED: [AtomicBool; 16] = [const { AtomicBool::new(false) }; 16];
/// This finger opened the menu by landing on its title. If it then slides into the
/// menu and lifts, nothing is picked (a thumb dragged down from the
/// top-left corner to bring the title bar down opened GO! and lifted on its search
/// row, opening Spotlight). A tap on the open menu picks as usual.
static MENU_BY_FINGER: [AtomicBool; 16] = [const { AtomicBool::new(false) }; 16];
/// When the title bar was last pressed, and the time before (double click / tap).
static TITLE_DOWN: [core::sync::atomic::AtomicU64; 2] = [const { core::sync::atomic::AtomicU64::new(0) }; 2];

/// The finger lifted. The window glides to where it may rest (back from past an
/// edge, like a rubber band), or snaps to a half or the whole screen when the finger
/// let go in a snap zone. None: no window was being dragged; Some(true): it moved
/// or snapped (the caller redraws it there).
fn drag_end(d: &mut Desk) -> Option<bool> {
    let mut dr = DRAG.lock().take()?;
    crate::touch::set_strokes(matches!(view(), View::Draw | View::Editor | View::Home));
    let finger = unpack(DRAG_FINGER.load(Ordering::Acquire));
    let snap = snap_zone(&dr, finger);
    let tile = current_tile();
    let was_snapped = tile.and_then(snapped).is_some();
    if snap != Snap::None
        && let Some(i) = tile
    {
        // Grows from where it is now (the part on the screen) into the snap area.
        let (ax, ay) = dr.at;
        let (x0, y0) = (ax.max(0), ay.max(d.top as i32));
        let x1 = (ax + dr.size.0 as i32).min(d.w as i32);
        let y1 = (ay + dr.size.1 as i32).min(d.h as i32);
        let from = Rect { x: x0 as usize, y: y0 as usize, w: (x1 - x0).max(1) as usize, h: (y1 - y0).max(1) as usize };
        if snap == Snap::Max {
            MAXED.fetch_or(1 << i, Ordering::Relaxed);
        } else {
            set_snapped(i, Some(snap));
        }
        d.frame = from;
        drag_layer_done(&mut dr);
        framebuffer::with_console(|c| c.thaw());
        DRAG_ON.store(false, Ordering::Release);
        *NEXT_ANIM.lock() = Anim::Zoom(from);
        return Some(true);
    }
    // Glide to the resting place (ease-out, ~150 ms when it is far).
    let ((lx, hx), (ly, hy)) = drag_limits(&dr);
    let target = drag_target(&dr, finger);
    let rest = (round_px(target.0).clamp(lx, hx) as f32, round_px(target.1).clamp(ly, hy) as f32);
    let from = dr.pos;
    let dist = (rest.0 - from.0).abs().max((rest.1 - from.1).abs());
    if dr.snap != Snap::None {
        dr.snap = Snap::None;
        dr.tinted = None;
        drag_frame(&mut dr, Some(from));
        // The preview goes: everything behind is painted again.
        framebuffer::with_console(|c| {
            let was = c.set_hidden(true);
            c.put_part(&dr.backdrop, d.w, 0, d.top, 0, d.top, d.w, d.sh);
            if !dr.layer {
                c.put_window(&dr.pic, dr.size.0, dr.size.1, dr.at.0, dr.at.1, (0, d.top, d.w, d.sh), dr.round);
            }
            c.set_hidden(was);
        });
        if dr.layer {
            drag_island_part(&dr, &dr.backdrop, dr.at);
        }
        paint_island();
        framebuffer::with_console(|c| c.show_rect_always(0, d.top, d.w, d.sh - d.top));
    }
    if dist >= 1.0 {
        // On springs that start at the finger's speed (Android's SpringAnimation): a
        // window flicked past an edge carries on a moment before the band pulls it
        // back, instead of turning round at once.
        let (k, damp) = (crate::spring::STIFFNESS_MEDIUM / 2.0, crate::spring::DAMPING_NO_BOUNCE);
        let (vx, vy) = if SPRINGS.load(Ordering::Relaxed) { (dr.vel.0 * 1000.0, dr.vel.1 * 1000.0) } else { (0.0, 0.0) };
        let mut sx = crate::spring::Spring::new(from.0, vx.clamp(-4000.0, 4000.0), rest.0, k, damp, 0.5);
        let mut sy = crate::spring::Spring::new(from.1, vy.clamp(-4000.0, 4000.0), rest.1, k, damp, 0.5);
        let t0 = time::uptime_ms();
        let mut prev = t0;
        loop {
            let now = time::uptime_ms();
            sx.step(now - prev);
            sy.step(now - prev);
            prev = now;
            // Never further out than a rubber band would let the finger take it.
            let x = sx.pos.clamp(rubber(-100_000, lx, hx).min(from.0), rubber(100_000, lx, hx).max(from.0));
            let y = sy.pos.clamp(rubber(-100_000, ly, hy).min(from.1), rubber(100_000, ly, hy).max(from.1));
            let done = (sx.settled() && sy.settled()) || now - t0 > 600;
            drag_frame(&mut dr, Some(if done { rest } else { (x, y) }));
            if done {
                break;
            }
            crate::sched::sleep_ms(8);
        }
    }
    drag_layer_done(&mut dr);
    let (rx, ry) = (rest.0 as usize, rest.1 as usize);
    let moved = (rx, ry) != (d.frame.x, d.frame.y) || was_snapped;
    // The window is there now: anything before the redraw (a new touch, Draw saving
    // its canvas) must see it at its new place.
    let (dx, dy) = (rx as i64 - d.frame.x as i64, ry as i64 - d.frame.y as i64);
    d.frame.x = rx;
    d.frame.y = ry;
    d.win.x = (d.win.x as i64 + dx) as usize;
    d.win.y = (d.win.y as i64 + dy) as usize;
    if let Some(i) = tile {
        WIN_POS.lock()[i] = Some((rx, ry));
        // Dragged out of a half: back to its own size.
        set_snapped(i, None);
    }
    // A live camera picture follows the window from its next frame.
    {
        let mut area = WIN_AREA.lock();
        if area.is_some() {
            *area = Some((d.win.x, d.win.y, d.win.w, d.win.h));
        }
    }
    // The window is at its new place: live pictures may draw again (there).
    framebuffer::with_console(|c| c.thaw());
    if !moved {
        // Nothing is redrawn after: what apps drew meanwhile shows now.
        framebuffer::with_console(|c| c.show_rect(0, d.top, d.w, d.sh - d.top));
    }
    DRAG_ON.store(false, Ordering::Release);
    *NEXT_ANIM.lock() = Anim::None;
    Some(moved)
}

fn windowed(v: View) -> bool {
    !matches!(v, View::Home | View::Lock)
}

fn is_maxed(tile: Option<usize>) -> bool {
    match tile {
        // The Terminal too: a window like every app.
        None => true,
        Some(i) => MAXED.load(Ordering::Relaxed) & (1 << i) != 0,
    }
}

/// Where the window of the app on screen goes.
fn layout_window(d: &mut Desk, v: View) {
    MAXED_NOW.store(false, Ordering::Relaxed);
    FULL_H.store(0, Ordering::Relaxed);
    let all = Rect { x: 0, y: d.top, w: d.w, h: d.h - d.top };
    let bars_down = floating::revealed();
    floating::set_full(false);
    if !windowed(v) {
        d.frame = all;
        d.win = all;
        *WIN_AREA.lock() = None;
        return;
    }
    let split = split_frame(d);
    // Maximised: the area under the menu bar, title bar (close, minimise, restore)
    // always shown, as in Windows 11; the app's menus stay in the menu bar (the owner
    // 12-23). The old macOS-style full screen (bars hidden, slid down by a finger at
    // the top) fought the app over the top rows and hid the close button. Only what is
    // wanted without anything round it gets that one: a film, a video in the browser.
    let full = split.is_none() && (v == View::Video && videoapp::full() || v == View::Gallery && galleryapp::full() || v == View::Win && winapp::wants_full());
    d.frame = if let Some(r) = split {
        r
    } else if full {
        Rect { x: 0, y: 0, w: d.sw, h: d.sh }
    } else if is_maxed(current_tile()) {
        // Down to the screen's bottom: the dock's island hides while an app is
        // maximised, until it is minimised or restored.
        Rect { x: 0, y: d.top, w: d.sw, h: d.sh - d.top }
    } else if let Some(side) = current_tile().and_then(snapped) {
        // Snapped to a half by dragging it to an edge.
        let hw = d.w / 2;
        Rect { x: if side == Snap::Right { d.w - hw } else { 0 }, y: all.y, w: hw, h: all.h }
    } else {
        let tile = current_tile();
        // Its own size once resized by an edge or corner, else the usual one.
        let (w, h) = tile.and_then(|i| WIN_SIZE.lock()[i]).map_or((d.w * 4 / 5, all.h * 5 / 6), |(w, h)| (w.min(d.w), h.min(d.sh - all.y)));
        let pos = tile.and_then(|i| WIN_POS.lock()[i]).or_else(|| {
            // Opening next to the window in front: offset, so both can be seen.
            let t = floating::top_frame()?;
            let (sx, sy) = (d.w / 10, all.h / 12);
            let x = if t.x + sx + w <= d.w { t.x + sx } else { t.x.saturating_sub(sx) };
            let y = if t.y + sy + h <= all.y + all.h { t.y + sy } else { t.y.saturating_sub(sy).max(all.y) };
            if let Some(i) = tile {
                WIN_POS.lock()[i] = Some((x, y));
            }
            Some((x, y))
        });
        let (x, y) = pos.unwrap_or(((d.w - w) / 2, all.y + (all.h - h) / 2));
        // As in Windows 11 a window may hang off the right edge (a strip of its
        // title bar stays) or down behind the dock (its title bar stays above it):
        // the dock cuts it off, so the app draws into the part that shows.
        let x = x.min(d.w - window_keep(d));
        // Down to the screen's bottom: the dock's island floats over it.
        let y = y.clamp(all.y, d.sh.saturating_sub(window_min_show(d)).max(all.y));
        FULL_H.store(h, Ordering::Relaxed);
        Rect { x, y, w, h: h.min(d.sh - y) }
    };
    let f = d.frame;
    MAXED_NOW.store(split.is_none() && !full && is_maxed(current_tile()), Ordering::Relaxed);
    floating::set_full(full);
    if full && bars_down {
        full_screen_begins(); // (laid out again while they showed: they come back)
    }
    winapp::note_title(d.tb, if full { 0 } else { lights_end(d.tb) });
    d.win = if full { f } else { Rect { x: f.x, y: f.y + d.tb, w: f.w, h: f.h - d.tb } };
    *WIN_AREA.lock() = (v != View::Terminal).then_some((d.win.x, d.win.y, d.win.w, d.win.h));
}

/// The window's frame: wallpaper and shadow around it when it is not maximised,
/// the title bar with close, minimise and maximise lights and the app's name.
fn draw_window(d: &mut Desk, v: View) {
    if !windowed(v) {
        d.app_hits.retain(|(_, t)| !matches!(t, Target::WinClose | Target::WinMin | Target::WinZoom | Target::WinDrag | Target::WinResize(_)));
        return;
    }
    let f = d.frame;
    let bgc = framebuffer::with_console(|c| c.background()).unwrap_or(colors::BACKGROUND);
    let r = d.bar / 3;
    if f.w != d.w {
        fill_wall(0, d.top, d.w, d.h - d.top, d.h);
        // The strip behind the dock is the desktop's too (a window may be down
        // there; and the Terminal's text once spilled a dark row into it).
        fill_wall(0, d.h, d.w, d.sh - d.h, d.sh);
        deskicons::draw(d);
        floating::draw_back(d);
        window_shadow(d, f, r);
        let mid = wall_color(f.y + f.h / 2, d.h);
        // (The Terminal and programs stay dark, or draw it all.)
        let ground = if matches!(v, View::Terminal | View::Win) { bgc } else { lightlook::lit(bgc) };
        aa_round_wall(f.x, f.y, f.w, f.h, r, ground, mid, 160);
    }
    if floating::full() {
        // No title bar: it comes down with the menu bar from the top edge.
        d.app_hits.retain(|(_, t)| !matches!(t, Target::WinClose | Target::WinMin | Target::WinZoom | Target::WinDrag | Target::WinResize(_)));
        let bgc = framebuffer::with_console(|c| c.background()).unwrap_or(colors::BACKGROUND);
        framebuffer::with_console(|c| c.fill_rect(f.x, f.y, f.w, f.h, bgc));
        return;
    }
    draw_title_bar(d, v);
}

/// A soft shadow under a window on the wallpaper: the wallpaper darkened by how
/// close each pixel is to the (slightly lowered) window.
fn window_shadow(d: &Desk, f: Rect, r: usize) {
    let g = (d.bar * 2 / 3).max(8) as i32;
    let drop = (d.bar / 6) as i32;
    let (fx, fy, fw, fh, rr) = (f.x as i32, f.y as i32 + drop, f.w as i32, f.h as i32, r as i32);
    let x0 = (fx - g).max(0);
    let x1 = (fx + fw + g).min(d.w as i32);
    let y0 = (fy - g).max(d.top as i32);
    let y1 = (fy + fh + g).min(d.sh as i32);
    framebuffer::with_console(|c| {
        for y in y0..y1 {
            // What is there now (wallpaper, or a window floating behind) gets darker.
            let mut row = c.grab_lower(x0 as usize, y as usize, (x1 - x0) as usize, 1);
            let mut touched = false;
            // Distance outside the rounded rectangle.
            let dy = if y < fy + rr { fy + rr - y } else if y >= fy + fh - rr { y - (fy + fh - rr - 1) } else { 0 };
            let mut x = x0;
            while x < x1 {
                // Inside the window's straight part nothing shows: skip across it.
                if y >= f.y as i32 + rr && y < (f.y + f.h) as i32 - rr && x >= fx && x < fx + fw {
                    x = fx + fw;
                    continue;
                }
                let dx = if x < fx + rr { fx + rr - x } else if x >= fx + fw - rr { x - (fx + fw - rr - 1) } else { 0 };
                let dist = (isqrt((dx * dx + dy * dy) as i64) as i32 - rr).max(0);
                if dist < g {
                    let a = ((g - dist) * (g - dist) * 110 / (g * g)) as u32; // up to 43% darker
                    let p = &mut row[(x - x0) as usize];
                    let k = |s: u32| ((*p >> s & 0xFF) * (256 - a) / 256) << s;
                    *p = k(0) | k(8) | k(16);
                    touched = true;
                }
                x += 1;
            }
            if touched {
                c.put_part(&row, (x1 - x0) as usize, x0 as usize, y as usize, x0 as usize, y as usize, x1 as usize, y as usize + 1);
            }
        }
    });
}

/// How far from the window's left edge the lights and their touch areas reach.
fn lights_end(tb: usize) -> usize {
    let lr = (tb / 4).max(7);
    let gap = lr * 4 + lr / 2;
    tb * 3 / 4 + lr + 2 * gap + gap / 2
}

/// The title bar's height and `lights_end` (0 in full screen), for a program that draws
/// in its own title bar.
pub fn title_strip() -> (usize, usize) {
    winapp::title_strip()
}

/// The window's title bar: the three lights and the app's name.
fn draw_title_bar(d: &mut Desk, v: View) {
    d.app_hits.retain(|(_, t)| !matches!(t, Target::WinClose | Target::WinMin | Target::WinZoom | Target::WinDrag | Target::WinResize(_)));
    let f = d.frame;
    let tb = d.tb;
    // A program that draws in its title bar (the browser's tabs) gives it its colour.
    let own = if v == View::Win { winapp::strip_color(d) } else { None };
    let title_bg = own.unwrap_or(lightlook::lit(TITLE_BG));
    let bgc = framebuffer::with_console(|c| c.background()).unwrap_or(colors::BACKGROUND);
    let bgc = if matches!(v, View::Terminal | View::Win) { bgc } else { lightlook::lit(bgc) };
    let maxed = f.w == d.w;
    let r = d.bar / 3;
    if maxed {
        framebuffer::with_console(|c| c.fill_as_is(f.x, f.y, f.w, tb, title_bg));
    } else {
        let mid = wall_color(f.y + f.h / 2, d.h);
        aa_round_wall(f.x, f.y, f.w, tb + r, r, title_bg, mid, 160);
        framebuffer::with_console(|c| c.fill_as_is(f.x, f.y + tb, f.w, r, bgc));
    }
    if own.is_none() {
        framebuffer::with_console(|c| c.fill_rect(f.x, f.y + tb - 1, f.w, 1, Color(0x14, 0x17, 0x1E)));
    }
    // The three lights, with their symbols always shown (no hover on a touch screen).
    // Big enough for a fingertip: lights about 5 mm across, 9 mm apart.
    let lr = (tb / 4).max(7);
    let gap = lr * 4 + lr / 2;
    let cy = f.y + tb / 2;
    let x0 = f.x + tb * 3 / 4 + lr;
    let targets = [(LIGHT_CLOSE, Target::WinClose), (LIGHT_MIN, Target::WinMin), (LIGHT_ZOOM, Target::WinZoom)];
    let zoom_ok = true;
    for (k, (col, t)) in targets.iter().enumerate() {
        let cx = x0 + k * gap;
        let down = d.pressed.iter().any(|p| *p == Some(*t));
        let off = *t == Target::WinZoom && !zoom_ok;
        let col = if off { Color(0x55, 0x59, 0x63) } else if down { Color((col.0 as u16 * 3 / 4) as u8, (col.1 as u16 * 3 / 4) as u8, (col.2 as u16 * 3 / 4) as u8) } else { *col };
        aa_round(cx - lr, cy - lr, 2 * lr, 2 * lr, lr, col, title_bg);
        let ink = Color(0x4A, 0x10, 0x0C);
        let ink = match t {
            Target::WinMin => Color(0x6A, 0x45, 0x05),
            Target::WinZoom => Color(0x0A, 0x55, 0x14),
            _ => ink,
        };
        let s = lr / 2;
        framebuffer::with_console(|c| match t {
            Target::WinClose => {
                for i in 0..=2 * s {
                    let (px, py) = (cx - s + i, cy - s + i);
                    c.fill_as_is(px.saturating_sub(1), py.saturating_sub(1), 2, 2, ink);
                    c.fill_as_is(px.saturating_sub(1), cy + s - i - 1, 2, 2, ink);
                }
            }
            Target::WinMin => c.fill_as_is(cx - s, cy - 1, 2 * s + 1, 2, ink),
            _ if !off => {
                // Two small triangles pointing apart (maximise) or together (restore).
                for i in 0..s {
                    let len = if maxed { i + 1 } else { s - i };
                    c.fill_as_is(cx - s + 1, cy - s + 1 + i, len, 1, ink);
                    c.fill_as_is(cx + s - len, cy + s - 1 - i, len, 1, ink);
                }
            }
            _ => {}
        });
        // Easy to hit: the full title-bar height around each light.
        let hit = Rect { x: (cx - gap / 2).max(f.x), y: f.y, w: gap, h: tb };
        if !off {
            d.app_hits.push((hit, *t));
        }
    }
    // The bar drags the window; a double click or double tap on it maximises or
    // restores (maximised: only the double tap).
    if split_frame(d).is_none() {
        d.app_hits.push((Rect { x: f.x, y: f.y, w: f.w, h: tb }, Target::WinDrag));
    }
    // Edges and corners resize it (not maximised or in Split View), as in Windows 11
    //: first in the list, so they win over the title bar and the app.
    if split_frame(d).is_none() && !MAXED_NOW.load(Ordering::Relaxed) {
        let mut edges = resize_hits(d, f);
        edges.append(&mut d.app_hits);
        d.app_hits = edges;
    }
    if own.is_some() {
        winapp::paint_strip(d);
        return;
    }
    let title = v.title();
    let small = d.small;
    let tw = framebuffer::text_width(title, small, true);
    let tx = (f.x + (f.w.saturating_sub(tw)) / 2).max(x0 + 3 * gap);
    framebuffer::with_console(|c| c.draw_text_sized(tx, f.y + (tb - small.val()) / 2, title, Color(0xC8, 0xCC, 0xD4), TITLE_BG, small, true));
}

/// Where the app on screen may draw a camera picture: its window, if any.
pub fn picture_area() -> Option<(usize, usize, usize, usize)> {
    *WIN_AREA.lock()
}
static WIN_AREA: Mutex<Option<(usize, usize, usize, usize)>> = Mutex::new(None);

/// Window animations move on a spring (Android's SpringAnimation): it settles a little
/// past and back, like something with weight, in about the time the old eased
/// animation took. `desk springs off`: no bounce.
pub static SPRINGS: AtomicBool = AtomicBool::new(true);

/// A window is on its way to its place (opening, maximising). What draws into its place
/// by itself, like the camera, waits: the animation's frames come from a picture taken
/// before it, so the two would take turns on the screen.
static FLYING: AtomicBool = AtomicBool::new(false);

pub fn window_flying() -> bool {
    FLYING.load(Ordering::Acquire)
}

/// `window_flying` until dropped (one at a time: `SWITCH` is held).
struct Flight;
impl Flight {
    fn begin() -> Flight {
        FLYING.store(true, Ordering::Release);
        Flight
    }
}
impl Drop for Flight {
    fn drop(&mut self) {
        FLYING.store(false, Ordering::Release);
    }
}

/// The spring a window animation runs on: 0 (from) to 1 (to), first frame already
/// a step in (the old animation drew its first frame 16 ms in too).
fn fly_spring(ms: u64) -> crate::spring::Spring {
    let damping = if SPRINGS.load(Ordering::Relaxed) { 0.82 } else { crate::spring::DAMPING_NO_BOUNCE };
    let mut sp = crate::spring::Spring::new(0.0, 0.0, 1.0, crate::spring::stiffness_for(ms * 3 / 2), damping, 0.002);
    sp.step(16);
    sp
}

/// The window's rectangle `e` of the way from `from` to `to`. A spring goes a little
/// past 1; where that would leave `area`, the rectangle stops at its end instead.
fn fly_rect(from: Rect, to: Rect, e: f32, area: Rect) -> Option<Rect> {
    let at = |e: f32| {
        let lerp = |a: usize, b: usize| (a as f32 + (b as f32 - a as f32) * e).max(0.0) as usize;
        Rect { x: lerp(from.x, to.x), y: lerp(from.y, to.y), w: lerp(from.w, to.w).max(1), h: lerp(from.h, to.h).max(1) }
    };
    let r = at(e.max(0.0));
    let inside = r.x >= area.x && r.y >= area.y && r.x + r.w <= area.x + area.w && r.y + r.h <= area.y + area.h;
    Some(if inside || e <= 1.0 { r } else { at(1.0) })
}

/// Animate a window picture (`pic`, `pw` x `ph`) flying from one rectangle to another
/// over `bg` (the screen area `area` as it should look behind it). The back buffer
/// holds `last` (the final picture of `area`) when this returns, shown.
#[allow(clippy::too_many_arguments)]
fn fly(area: Rect, bg: &[u32], pic: &[u32], pw: usize, ph: usize, from: Rect, to: Rect, last: &[u32], ms: u64) {
    fly_clipped(area, bg, pic, pw, ph, from, to, last, ms, area.y + area.h);
}

/// Like `fly`, but the moving picture is never drawn at or below row `bottom`
/// (used to keep the opening Terminal window off the keyboard).
fn fly_clipped(area: Rect, bg: &[u32], pic: &[u32], pw: usize, ph: usize, from: Rect, to: Rect, last: &[u32], ms: u64, bottom: usize) {
    let clip = (area.x, area.y, area.x + area.w, bottom.clamp(area.y, area.y + area.h));
    if FLY_GPU.load(Ordering::Relaxed) && crate::gpu::layers::can_compose() && fly_gpu(area, bg, pic, pw, ph, from, to, last, ms, clip) {
        return;
    }
    let mut prev: Option<Rect> = None;
    framebuffer::with_console(|c| {
        let was = c.set_hidden(true);
        c.put_part(bg, area.w, area.x, area.y, area.x, area.y, area.x + area.w, area.y + area.h);
        c.set_hidden(was);
    });
    let mut sp = fly_spring(ms);
    let start = time::uptime_ms();
    let mut prev_ms = start;
    let mut k = 0u64;
    loop {
        // Time-based, so a slow frame skips ahead instead of stretching the animation.
        k += 1;
        let now = time::uptime_ms();
        sp.step(now - prev_ms);
        prev_ms = now;
        if sp.settled() || now - start >= 3 * ms {
            break;
        }
        let Some(r) = fly_rect(from, to, sp.pos, area) else { break };
        framebuffer::with_console(|c| {
            let was = c.set_hidden(true);
            if let Some(p) = prev {
                c.put_part(bg, area.w, area.x, area.y, p.x.max(area.x), p.y.max(area.y), p.x + p.w, p.y + p.h);
            }
            c.put_scaled(pic, pw, ph, r.x as i32, r.y as i32, r.w, r.h, clip);
            c.set_hidden(was);
            let u = match prev {
                Some(p) => {
                    let (x0, y0) = (p.x.min(r.x), p.y.min(r.y));
                    let (x1, y1) = ((p.x + p.w).max(r.x + r.w), (p.y + p.h).max(r.y + r.h));
                    Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
                }
                None => area,
            };
            c.show_rect(u.x, u.y, u.w, u.h);
        });
        prev = Some(r);
        let due = start + k * 16;
        let now = time::uptime_ms();
        if due > now {
            crate::sched::sleep_ms(due - now);
        }
    }
    framebuffer::with_console(|c| {
        let was = c.set_hidden(true);
        c.put_part(last, area.w, area.x, area.y, area.x, area.y, area.x + area.w, area.y + area.h);
        c.set_hidden(was);
        c.show_rect(area.x, area.y, area.w, area.h);
    });
}

/// The GPU layer window animations use (the drag uses layer 0).
const FLY_LAYER: usize = 1;
/// Window animations scale the picture on the GPU (`desk flygpu off`: the processor).
pub static FLY_GPU: AtomicBool = AtomicBool::new(true);

/// `fly` on the GPU: the background goes into the console once, the picture becomes
/// a layer the frame clock scales into each frame; per frame the processor only
/// moves the layer. False (nothing done) if the layer couldn't be made.
#[allow(clippy::too_many_arguments)]
fn fly_gpu(area: Rect, bg: &[u32], pic: &[u32], pw: usize, ph: usize, from: Rect, to: Rect, last: &[u32], ms: u64, clip: (usize, usize, usize, usize)) -> bool {
    let layers = crate::gpu::layers::any();
    if layers || pic.len() < pw * ph {
        return false; // a drag's layer is up (or a picture is missing)
    }
    let ok = framebuffer::with_console(|c| {
        if !crate::gpu::layers::put(FLY_LAYER, pic, pw, ph, from.x as i32, from.y as i32, clip, None, 0) {
            return false;
        }
        crate::gpu::layers::place(FLY_LAYER, from.x as i32, from.y as i32, from.w, from.h, 256);
        let was = c.set_hidden(true);
        c.put_part(bg, area.w, area.x, area.y, area.x, area.y, area.x + area.w, area.y + area.h);
        c.set_hidden(was);
        c.show_rect(area.x, area.y, area.w, area.h);
        true
    })
    .unwrap_or(false);
    if !ok {
        return false;
    }
    let mut sp = fly_spring(ms);
    let start = time::uptime_ms();
    let mut prev_ms = start;
    let mut k = 0u64;
    loop {
        k += 1;
        let now = time::uptime_ms();
        sp.step(now - prev_ms);
        prev_ms = now;
        if sp.settled() || now - start >= 3 * ms {
            break;
        }
        let Some(r) = fly_rect(from, to, sp.pos, area) else { break };
        crate::gpu::layers::place(FLY_LAYER, r.x as i32, r.y as i32, r.w, r.h, 256);
        let due = start + k * 16;
        let now = time::uptime_ms();
        if due > now {
            crate::sched::sleep_ms(due - now);
        }
    }
    // The end picture into the console and the layer gone, in one step for the clock.
    framebuffer::with_console(|c| {
        let was = c.set_hidden(true);
        c.put_part(last, area.w, area.x, area.y, area.x, area.y, area.x + area.w, area.y + area.h);
        c.set_hidden(was);
        c.show_rect(area.x, area.y, area.w, area.h);
        crate::gpu::layers::drop(FLY_LAYER);
    });
    true
}

// ---- status bar ----

fn status_text() -> String {
    static WIFI: Mutex<String> = Mutex::new(String::new());
    if let Some(s) = crate::wifi::status_short() {
        *WIFI.lock() = s;
    }
    // First character: the Wi-Fi icon's state (0 off, 1 on, 2 connected).
    let s = match WIFI.lock().as_str() {
        "" | "Wi-Fi off" => '0',
        "Wi-Fi on" => '1',
        _ => '2',
    };
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let date = time::date().map(|(_, mo, d, wd)| format!("{} {}  ", DAYS[wd as usize], crate::prefs::day_text(mo, d))).unwrap_or_default();
    let clock = match time::clock() {
        Some((h, m)) => format!("{date}{}", crate::prefs::time_text(h, m)),
        None => {
            let m = time::uptime_ms() / 60_000;
            format!("up {}:{:02}", m / 60, m % 60)
        }
    };
    // Next four: battery percent (999 unknown) and 1 if the charger is in.
    let bat = match crate::battery::state() {
        Some(b) => format!("{:03}{}", b.percent, b.ac as u8),
        None => String::from("9990"),
    };
    // Next four: the temperature (999 unknown) and how bad it is.
    let heat = match crate::thermal::shown() {
        Some((t, bad)) => format!("{:03}{bad}", t.min(998)),
        None => String::from("9990"),
    };
    format!("{s}{bat}{heat}{clock}")
}

fn draw_bar(d: &mut Desk) {
    draw_menu_bar(d);
    draw_dock(d);
}

/// The menu bar: GO! (home), the app's name and its command, then status and clock.
fn draw_menu_bar(d: &mut Desk) {
    if !floating::bar_shown() {
        d.bar_hits.retain(|(_, t)| in_menu(t));
        return;
    }
    let view = view();
    let (top, sw, size) = (d.top, d.sw, d.big);
    let cw = char_w(size);
    let ty = (top - size.val()) / 2;
    d.status = status_text();
    let pressed = |t: Target| d.pressed.iter().any(|p| *p == Some(t));
    framebuffer::with_console(|c| c.fill_rect(0, 0, sw, top, BAR_BG));
    d.bar_hits.retain(|(_, t)| matches!(t, Target::Dock(_)) || in_menu(t));
    let pad = cw;
    let mut x = pad / 2;
    let item = |x: usize, label: &str, bold: bool, on: bool, down: bool| {
        let w = framebuffer::text_width(label, size, bold) + pad;
        // Rounded, see-through-looking highlights like macOS menu titles.
        let bg = if down { Color(0x3C, 0x48, 0x66) } else if on { Color(0x2A, 0x35, 0x52) } else { BAR_BG };
        if bg != BAR_BG {
            round_rect(x, top / 8, w, top - top / 4, top / 5, bg);
        }
        framebuffer::with_console(|c| {
            c.draw_text_sized(x + pad / 2, ty, label, colors::TEXT, bg, size, bold);
        });
        w
    };
    if view != View::Lock {
        let w = item(x, "GO!", true, d.panel.is_some() && d.menu == MENU_GO, pressed(Target::Home));
        d.bar_hits.push((Rect { x: 0, y: 0, w: x + w + pad / 2, h: top }, Target::Home));
        x += w + pad / 2;
        let app_menus = appmenu::menus(view);
        if app_menus.is_empty() {
            // On the desktop: Control Panel and Applications, with a gap between them.
            for (k, (name, _)) in FOLDERS.iter().enumerate() {
                x += pad * 2;
                let open = d.panel.is_some() && d.menu == k as u8;
                let w = item(x, name, false, open, pressed(Target::Menu(k as u8)));
                d.bar_hits.push((Rect { x, y: 0, w, h: top }, Target::Menu(k as u8)));
                x += w;
            }
            x += pad * 2;
        } else {
            // An app in front: its name, then its menus (File, Edit, ...).
            x += pad;
            let title = view.title();
            x += item(x, title, true, false, false) + pad / 2;
            for (k, (name, _, _)) in app_menus.iter().enumerate() {
                let id = MENU_APPBAR + k as u8;
                let open = d.panel.is_some() && d.menu == id;
                let w = item(x, name, false, open, pressed(Target::Menu(id)));
                d.bar_hits.push((Rect { x, y: 0, w, h: top }, Target::Menu(id)));
                x += w + pad / 2;
            }
            x += pad;
        }
    }
    let title = view.title();
    if !title.is_empty() && appmenu::menus(view).is_empty() {
        x += item(x, title, true, false, false) + pad / 2;
    }
    let extra = match view {
        View::Terminal => Some(("Keyboard", Target::Keyboard)),
        _ => None,
    };
    if let Some((label, t)) = extra {
        let on = t == Target::Keyboard && ui::keyboard_top().is_some();
        let w = item(x, label, false, on, pressed(t));
        d.bar_hits.push((Rect { x, y: 0, w, h: top }, t));
    }
    // Right: the Wi-Fi icon (opens Wi-Fi), then date and clock (open the control panel).
    let st = d.status.clone();
    let (wifi, rest) = st.split_at(1);
    let (bat, rest) = rest.split_at(4);
    let (heat, clock) = rest.split_at(4);
    let w = framebuffer::text_width(clock, size, false) + pad;
    let sx = sw.saturating_sub(w + pad / 2);
    item(sx, clock, false, d.panel.is_some() && d.menu == MENU_STATUS, pressed(Target::Panel));
    let isz = top * 7 / 10;
    let mut sx = sx;
    // Notifications: a small dot (blue = new since last looked, grey = seen) that
    // opens the list; none = no dot.
    if !NOTES.lock().is_empty() && view != View::Lock {
        let r = top / 7;
        let unread = UNREAD.load(Ordering::Relaxed);
        let open = d.panel.is_some() && d.menu == MENU_NOTES;
        let hw = top;
        let hx = sx.saturating_sub(hw);
        if open || pressed(Target::NoteDot) {
            round_rect(hx + hw / 2 - top * 3 / 10, top / 8, top * 3 / 5, top - top / 4, top / 5, Color(0x2A, 0x35, 0x52));
        }
        let col = if unread { Color(0x0A, 0x84, 0xFF) } else { Color(0x8A, 0x8F, 0x9A) };
        let bg = if open || pressed(Target::NoteDot) { Color(0x2A, 0x35, 0x52) } else { BAR_BG };
        aa_round(hx + hw / 2 - r, top / 2 - r, 2 * r, 2 * r, r, col, bg);
        d.bar_hits.push((Rect { x: hx, y: 0, w: hw, h: top }, Target::NoteDot));
        sx = hx;
    }
    // Camera (green) and microphone (orange) dots while they are on (Settings > Privacy).
    for (dev, col) in [(crate::privacy::MIC, Color(0xFF, 0x96, 0x1E)), (crate::privacy::CAMERA, Color(0x32, 0xC8, 0x5A))] {
        if crate::privacy::in_use(dev) {
            let r = top / 7;
            sx = sx.saturating_sub(r * 3);
            aa_round(sx, top / 2 - r, 2 * r, 2 * r, r, col, BAR_BG);
        }
    }
    let wx = sx.saturating_sub(isz + pad * 2);
    let down = pressed(Target::Wifi);
    let bg = if down { PRESSED } else { BAR_BG };
    framebuffer::with_console(|c| c.fill_rect(wx - pad / 2, 2, isz + pad, top - 4, bg));
    let fg = match wifi {
        "2" => colors::TEXT,
        "1" => Color(0x9A, 0xA0, 0xAC),
        _ => Color(0x5A, 0x60, 0x6C),
    };
    crate::icons::glyph(3, wx, (top - isz) / 2, isz, fg, bg);
    // Battery: outline, fill to the charge, a cap on the right.
    let (bw, bh) = (top * 4 / 5, top * 2 / 5);
    let bx = wx.saturating_sub(bw + pad * 2);
    let pct: usize = bat[..3].parse().unwrap_or(999);
    let ac = &bat[3..] == "1";
    let bdown = pressed(Target::Battery);
    let open = d.panel.is_some() && d.menu == MENU_BATTERY;
    let bbg = if bdown { Color(0x3C, 0x48, 0x66) } else if open { Color(0x2A, 0x35, 0x52) } else { BAR_BG };
    if pct <= 100 {
        if bbg != BAR_BG {
            round_rect(bx - pad / 2, top / 8, bw + pad + bh / 4, top - top / 4, top / 5, bbg);
        }
        let by = (top - bh) / 2;
        let outline = Color(0xB8, 0xBE, 0xCA);
        aa_round(bx, by, bw, bh, bh / 4, outline, bbg);
        aa_round(bx + 2, by + 2, bw - 4, bh - 4, bh / 4 - 1, bbg, outline);
        let fill = if ac { IOS_GREEN } else if pct <= 20 { Color(0xFF, 0x45, 0x3A) } else { colors::TEXT };
        let fw = ((bw - 8) * pct / 100).max(2);
        aa_round(bx + 4, by + 4, fw, bh - 8, (bh - 8) / 4, fill, bbg);
        framebuffer::with_console(|c| c.fill_rect(bx + bw + 1, by + bh / 3, (bh / 6).max(2), bh / 3, outline));
    }
    // The temperature, left of the battery and part of it (a tap opens the same menu).
    let mut hx = if pct <= 100 { bx } else { wx };
    let mut heat_w = 0;
    if let Some(t) = heat[..3].parse::<u32>().ok().filter(|&t| t != 999) {
        let label = format!("{t}");
        let color = match &heat[3..] {
            "0" => colors::TEXT,
            "1" => Color(0xFF, 0x9F, 0x0A),
            _ => Color(0xFF, 0x45, 0x3A),
        };
        // The fonts have no degree sign: a small ring.
        let ring = (size.val() / 4).max(5);
        let tw = framebuffer::text_width(&label, size, false);
        heat_w = tw + 2 + ring + pad;
        hx = hx.saturating_sub(heat_w);
        framebuffer::with_console(|c| c.draw_text_sized(hx, ty, &label, color, BAR_BG, size, false));
        let (rx, ry) = (hx + tw + 2, ty + size.val() / 8);
        aa_round(rx, ry, ring, ring, ring / 2, color, BAR_BG);
        aa_round(rx + 2, ry + 2, ring - 4, ring - 4, (ring - 4) / 2, BAR_BG, color);
    }
    // Spotlight's magnifier, left of the battery.
    let ssz = top * 9 / 20;
    let sx2 = hx.saturating_sub(ssz + pad * 2);
    let sdown = pressed(Target::Search);
    let sopen = d.panel.is_some() && d.menu == MENU_SPOTLIGHT;
    if view != View::Lock {
        let sbg = if sdown { Color(0x3C, 0x48, 0x66) } else if sopen { Color(0x2A, 0x35, 0x52) } else { BAR_BG };
        framebuffer::with_console(|c| c.fill_rect(sx2 - pad / 2, 2, ssz + pad, top - 4, BAR_BG));
        if sbg != BAR_BG {
            round_rect(sx2 - pad / 2, top / 8, ssz + pad, top - top / 4, top / 5, sbg);
        }
        draw_magnifier(sx2, (top - ssz) / 2, ssz, colors::TEXT);
        d.bar_hits.push((Rect { x: sx2 - pad / 2, y: 0, w: ssz + pad, h: top }, Target::Search));
    }
    if view != View::Lock {
        if pct <= 100 || heat_w > 0 {
            let right = if pct <= 100 { bx + bw + pad / 2 + bh / 4 } else { wx - pad / 2 };
            let left = hx - pad / 2;
            d.bar_hits.push((Rect { x: left, y: 0, w: right - left, h: top }, Target::Battery));
        }
        d.bar_hits.push((Rect { x: wx - pad / 2, y: 0, w: isz + pad, h: top }, Target::Wifi));
        d.bar_hits.push((Rect { x: sx, y: 0, w: sw - sx, h: top }, Target::Panel));
    }
}

/// An app icon (see icons.rs). `wall`: drawn on the wallpaper of a screen this high
/// (with a shadow), else on the dock.
#[track_caller]
fn draw_icon_on(x: usize, y: usize, size: usize, i: usize, dim: bool, wall: Option<usize>, solid: Option<Color>) {
    let color = TILES[i].color;
    if let Some(bg) = solid {
        let bg = if lightlook::on(core::panic::Location::caller()) { lightlook::fill(bg) } else { bg };
        let key = 2 << 27 | (bg.0 as u64) << 16 | (bg.1 as u64) << 8 | bg.2 as u64;
        crate::icons::draw(i, color, x, y, size, &|_| bg, key, dim, false);
        return;
    }
    match wall {
        Some(h) => {
            let key = (h as u64) << 12 | (TILT.load(Ordering::Relaxed) + 2048) as u64 & 0xFFF;
            crate::icons::draw(i, color, x, y, size, &|yy| wall_color(yy, h), 1 << 27 | key, dim, true)
        }
        None => crate::icons::draw(i, color, x, y, size, &|_| DOCK_BG, 0, dim, false),
    }
}

/// Which app is on screen (for the dock's dot), as a `TILES` index.
/// Apps opened and not quit (bit per `TILES` index): they get a dot in the dock.
static RUNNING: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

fn is_running(i: usize) -> bool {
    i < APPS_MAX && RUNNING.load(Ordering::Relaxed) & (1 << i) != 0
}

/// Quit app `i`: stop what it started and forget it. Returns the screen to show if it
/// was the one on screen.
/// App `i` quit: opened again it comes back as it first did, a normal window at its
/// own place and size: not full screen, half the screen or where it was dragged
/// (every app alike). Minimising keeps all of that.
pub(super) fn reset_window(i: usize) {
    MAXED.fetch_and(!(1 << i), Ordering::Relaxed);
    if let Some(s) = WIN_SIZE.lock().get_mut(i) {
        *s = None;
    }
    set_snapped(i, None);
    if let Some(p) = WIN_POS.lock().get_mut(i) {
        *p = None;
    }
}

/// The app in front goes to the dock: what is to be shown then.
fn minimised() -> Option<View> {
    let cur = current_tile();
    let b = floating::top_tile(cur)?;
    if let Some(c) = cur {
        floating::remove(c);
    }
    let mut none = None;
    run_action(TILES[b].action, b as u8, &mut none)
}

/// The same, asked by a program.
fn minimise_front() {
    let next = minimised().unwrap_or(View::Home);
    show(next);
}

fn quit_app(i: usize) -> Option<View> {
    quit_app_as(i, false)
}

/// `now`: one of our own programs doesn't ask about unsaved work first.
fn quit_app_as(i: usize, now: bool) -> Option<View> {
    if i == winapp::TILE {
        // The program decides (it may ask to save); the desktop comes back when its
        // window has gone. The next program opens as a normal window.
        reset_window(i);
        winapp::close();
        return None;
    }
    if i == winapp::BROWSER {
        winapp::close_browser(); // (it saves its tabs, then its window goes)
        return None;
    }
    let prog = progwin::of_tile(i);
    if !now && prog.is_some_and(|p| p.asks_first()) {
        return None; // unsaved work: it asks, and closes after the answer
    }
    RUNNING.fetch_and(!(1u32 << i), Ordering::Relaxed);
    floating::remove(i);
    reset_window(i);
    if let Some(p) = prog {
        p.quit();
    }
    match TILES[i].action {
        // The camera app may have left a sensor powered.
        Action::App(2) => ui::type_line("cam off"),
        Action::App(3) => ui::type_line("cam ir off"),
        // (A quit must not bring the Install sheet back.)
        Action::Show(View::Files) => installui::quit(),
        _ => {}
    }
    (current_tile() == Some(i)).then_some(View::Home)
}

/// The app on screen by its dock icon: as `current_tile` (which knows windows, and the
/// browser's is a Windows program's), but the browser has an icon of its own
/// (also in the moment between its window closing and the desktop coming back).
fn front_tile() -> Option<usize> {
    current_tile().map(|i| if i == winapp::TILE && (winapp::browser_front() || (is_running(winapp::BROWSER) && !winapp::others())) { winapp::BROWSER } else { i })
}

/// Is app `i` open, as the dock and the app lists show it?
fn is_open(i: usize) -> bool {
    is_running(i) && (i != winapp::TILE || winapp::others())
}

/// When each app was last on screen (uptime ms; 0: never).
static SEEN_AT: [core::sync::atomic::AtomicU64; APPS_MAX] = [const { core::sync::atomic::AtomicU64::new(0) }; APPS_MAX];

/// About once a second: the apps on screen were just seen.
pub fn note_seen() {
    if let Some(i) = front_tile().filter(|_| !crate::power::asleep()) {
        for t in [Some(i), split_other(i)].into_iter().flatten() {
            SEEN_AT[t].store(time::uptime_ms(), Ordering::Relaxed);
        }
    }
}

/// An app whose program could be ended for its memory (memkeep.rs).
pub struct Closable {
    pub title: &'static str,
    /// Bytes it uses.
    pub mem: u64,
    /// How long ago it was on screen (ms).
    pub away: u64,
    /// The browser's engine: processes it can end itself, those of tabs nobody sees.
    pub helpers: usize,
    /// Why it stays, whatever happens.
    pub needed: Option<&'static str>,
    tile: usize,
}

/// The apps that run programs, in the order they would be closed in: the one not seen for
/// the longest time first, and the browser last, as it takes longest to come back.
pub fn closable() -> Vec<Closable> {
    let mem = crate::user::processes();
    let of = |pids: &[u64]| mem.iter().filter(|p| pids.contains(&p.pid)).map(|p| p.mem).sum::<u64>();
    let front = front_tile();
    let on_screen = |i: usize| front.is_some_and(|f| f == i || split_other(f) == Some(i));
    let make = |tile: usize, mem: u64, needed: Option<&'static str>| Closable {
        title: TILES[tile].title,
        mem,
        away: time::uptime_ms().saturating_sub(SEEN_AT[tile].load(Ordering::Relaxed)),
        helpers: 0,
        needed: if on_screen(tile) { Some("is on screen") } else { needed },
        tile,
    };
    let mut all: Vec<Closable> = progwin::ALL.iter().filter(|p| p.link.pid() != 0).map(|p| make(p.tile(), of(&[p.link.pid()]), p.needed())).collect();
    all.sort_by_key(|c| core::cmp::Reverse(c.away));
    if winapp::browser_pids()[0] != 0 {
        let mut pids = crate::user::engine_processes();
        let helpers = pids.len();
        pids.push(winapp::browser_pids()[0]);
        all.push(Closable { helpers, ..make(winapp::BROWSER, of(&pids), winapp::browser_needed()) });
    }
    all
}

/// The programs that swap.rs leaves to memkeep.rs: ours and the browser. One with unsaved
/// work that nobody sees can't be closed, so it isn't among them.
pub fn closed_instead() -> Vec<u64> {
    let seen = |tile: usize| current_tile().is_some_and(|c| c == tile || split_other(c) == Some(tile));
    let mut out: Vec<u64> = progwin::ALL.iter().filter(|p| p.shown(&seen) || !p.dirty()).map(|p| p.link.pid()).collect();
    out.extend(winapp::browser_pids());
    if winapp::browser_pids()[0] != 0 {
        out.extend(crate::user::engine_processes());
    }
    out
}

/// End the program of `c`. False: it had to stay after all.
pub fn close_for_memory(c: &Closable) -> bool {
    if c.tile == winapp::BROWSER {
        winapp::close_browser(); // (it keeps its tabs, and opens them again)
        notify(Some(c.tile), c.title, "Closed to free memory. Your tabs are kept.");
        return true;
    }
    progwin::of_tile(c.tile).is_some_and(|p| p.put_away())
}

/// The programs with a window that nobody sees and nobody hears (resting.rs).
pub fn hidden_programs() -> Vec<u64> {
    let seen = |tile: usize| !crate::power::asleep() && current_tile().is_some_and(|c| c == tile || split_other(c) == Some(tile));
    let mut out: Vec<u64> = progwin::ALL.iter().filter(|p| !p.shown(&seen) && !p.playing()).map(|p| p.link.pid()).filter(|&p| p != 0).collect();
    let front = if seen(winapp::TILE) { winapp::front_pid() } else { 0 };
    let browser = winapp::browser_pids();
    for w in crate::user::gui::windows() {
        if w.pid != front && !out.contains(&w.pid) && !(browser[0] == w.pid && crate::user::web::heard()) {
            out.push(w.pid);
            if browser[0] == w.pid {
                out.extend(crate::user::engine_processes());
            }
        }
    }
    out
}

fn current_tile() -> Option<usize> {
    tile_of(view(), APP.load(Ordering::Relaxed))
}

/// The `TILES` index of a screen (and command app number, for `View::App`).
fn tile_of(v: View, app: u8) -> Option<usize> {
    TILES.iter().position(|t| match t.action {
        Action::Show(s) => s == v && v != View::App,
        Action::App(n) => v == View::App && app == n,
        _ => false,
    })
}

/// The dock: a frosted glass shelf of app icons, floating at the bottom centre of the
/// screen (like the iPad's). Hidden while the on-screen keyboard covers it.
fn draw_dock(d: &mut Desk) {
    if d.mag.is_some() {
        return; // zoomed: the zoom draws it, and draws it plain again at the end
    }
    d.bar_hits.retain(|(_, t)| !matches!(t, Target::Dock(_)));
    if floating::full() || crate::ui::keyboard_shown() || maxed_now() {
        // A full-screen or maximised app or the keyboard covers it: no island on top.
        framebuffer::with_console(|c| c.set_island(None));
        *ISLAND.lock() = None;
        return;
    }
    let (y0, sh, w) = (d.h, d.sh, d.sw);
    if view() == View::Lock {
        framebuffer::with_console(|c| c.set_island(None));
        *ISLAND.lock() = None;
        lockscreen::fill(0, y0, w, sh - y0);
        framebuffer::with_console(|c| c.show_rect(0, y0, w, sh - y0));
        return;
    }
    let g = dock_geom(d);
    let area = island_area(&g, sh);
    framebuffer::with_console(|c| c.set_island(Some((area.x, area.y, area.w, area.h))));
    // The strip around the island is the desktop's: wallpaper, unless a window hangs
    // down into it (then the window drew it, and shows beside and under the island).
    if !window_in_strip(d) {
        fill_wall(0, y0, w, sh - y0, sh);
    }
    let cur = front_tile();
    let tiles: Vec<(usize, bool, bool)> = dock_tiles()
        .into_iter()
        .map(|i| (i, d.pressed.iter().any(|p| *p == Some(Target::Dock(i as u8))), cur == Some(i) || is_running(i)))
        .collect();
    for (k, &(i, _, _)) in tiles.iter().enumerate() {
        let r = g.icon_rect(k);
        // The whole slot answers (the gaps between icons too).
        let hx = r.x - g.gap / 2;
        d.bar_hits.push((Rect { x: hx, y: r.y, w: r.w + g.gap, h: g.shelf.y + g.shelf.h - r.y }, Target::Dock(i as u8)));
    }
    *ISLAND.lock() = Some((g, tiles));
    paint_island();
    framebuffer::with_console(|c| c.show_rect(0, y0.min(area.y), w, sh - y0.min(area.y)));
}

/// The dock island as last laid out: geometry and its icons (app, pressed, open).
static ISLAND: Mutex<Option<(DockGeom, Vec<(usize, bool, bool)>)>> = Mutex::new(None);

/// The island's area: the shelf with the icons standing on it, down to the screen's
/// bottom (its shadow).
fn island_area(g: &DockGeom, sh: usize) -> Rect {
    let y = g.base.saturating_sub(g.icon + 4);
    Rect { x: g.shelf.x.saturating_sub(2), y, w: g.shelf.w + 4, h: sh - y }
}

/// A window (the one in front, or one floating behind it) reaches down past the dock's top.
fn window_in_strip(d: &Desk) -> bool {
    if !windowed(view()) || floating::full() {
        return floating::frames().iter().any(|(_, f)| f.y + f.h > d.h) && view() != View::Home && view() != View::Lock;
    }
    d.frame.y + d.frame.h > d.h || floating::frames().iter().any(|(_, f)| f.y + f.h > d.h)
}

/// Draw the island again over what is beneath it (back buffer only). No `Desk`
/// needed: the drag and the redraw-when-something-changed-beneath use it.
fn paint_island() {
    let g = ISLAND.lock();
    let Some((g, tiles)) = g.as_ref() else { return };
    // Painted out of sight (back buffer only); callers show the island in one go.
    // Each piece reaching the screen on its own (glass first, icons after) made the
    // island flicker while a window moved behind it, most visibly with tear-free
    // frames, which show whatever state the drawing is in at each refresh.
    let was = framebuffer::with_console(|c| {
        c.island_lower();
        c.set_over(true);
        c.set_hidden(true)
    })
    .unwrap_or(false);
    draw_dock_glass(g);
    for (k, &(i, down, open)) in tiles.iter().enumerate() {
        let r = g.icon_rect(k);
        draw_dock_icon(i, r.x, r.y, r.w, down);
        if open {
            let dot = (g.pad * 2 / 5).max(5);
            let dy = g.base + ISLAND_FRONT.saturating_sub(dot) / 2;
            aa_round(r.x + (r.w - dot) / 2, dy, dot, dot, dot / 2, Color(0xFF, 0xFF, 0xFF), island_top_at(dy + dot / 2));
        }
    }
    framebuffer::with_console(|c| {
        c.set_over(false);
        c.set_hidden(was);
    });
    framebuffer::ISLAND_DIRTY.store(false, Ordering::Relaxed);
}

/// Something was drawn beneath the island (a window behind it): its see-through
/// parts are drawn again, at most 25 times a second.
fn island_keeper() {
    loop {
        crate::sched::sleep_lazy(40, 64);
        if !framebuffer::ISLAND_DIRTY.swap(false, Ordering::Relaxed) || DRAG_ON.load(Ordering::Relaxed) {
            continue;
        }
        let Some(g) = DESK.try_lock() else {
            framebuffer::ISLAND_DIRTY.store(true, Ordering::Relaxed);
            continue;
        };
        if g.as_ref().is_some_and(|d| d.mag.is_none()) {
            paint_island();
            if let Some(a) = framebuffer::with_console(|c| c.island()).flatten() {
                framebuffer::with_console(|c| c.show_rect(a.0, a.1, a.2, a.3));
            }
        }
        drop(g);
    }
}

/// Dock sizes for a screen of height `h`: icon, padding inside the shelf, space
/// under the shelf (the home swipe starts there), and the whole strip's height.
fn dock_dims(h: usize) -> (usize, usize, usize, usize) {
    let (icon, pad) = if h >= 1000 { (76, 14) } else { (52, 10) };
    let below = (h / 50).max(12);
    let above = pad;
    (icon, pad, below, above + icon + 2 * pad + below)
}

/// The dock: a low glass tray (`shelf`) with the icons standing on it, their
/// bottoms at `base`.
struct DockGeom {
    shelf: Rect,
    icon: usize,
    pad: usize,
    gap: usize,
    base: usize,
    /// Space between the island's ends and the first and last icons.
    side: usize,
}

impl DockGeom {
    fn icon_rect(&self, i: usize) -> Rect {
        Rect { x: self.shelf.x + self.side + i * (self.icon + self.gap), y: self.base - self.icon, w: self.icon, h: self.icon }
    }
}

/// What the dock shows, left to right: the apps kept there and any open app, then
/// the folders kept there (`deskicons::DOCK_FOLDER + n`).
fn dock_tiles() -> Vec<usize> {
    let cur = front_tile();
    let mut v: Vec<usize> = (0..TILES.len())
        .filter(|&i| !SETTINGS_PAGE_TILES.contains(&i))
        .filter(|&i| (deskicons::in_dock(i) && i != winapp::TILE) || is_open(i) || cur == Some(i))
        .filter(|&i| app_there(i))
        .collect();
    v.extend((0..deskicons::dock_folders()).map(|n| deskicons::DOCK_FOLDER + n));
    v
}

/// Folders on the dock: the folder picture in a lighter blue than the Files app.
const DOCK_FOLDER_COLOR: Color = Color(0x5A, 0xC8, 0xFA);

/// The name a dock entry shows.
fn dock_title(i: usize) -> String {
    if i >= deskicons::DOCK_FOLDER {
        deskicons::dock_folder_title(i - deskicons::DOCK_FOLDER)
    } else {
        String::from(TILES[i].title)
    }
}

fn dock_geom(d: &Desk) -> DockGeom {
    let (mut icon, mut pad, below, _) = dock_dims(d.sh);
    let n = dock_tiles().len().max(1);
    let mut gap = icon * 3 / 10;
    // Narrow screen (portrait): shrink to fit.
    let room = d.sw.saturating_sub(d.bar);
    let want = |icon: usize, gap: usize, pad: usize| n * icon + (n - 1) * gap + 2 * pad;
    while want(icon, gap, pad) > room && icon > 24 {
        icon -= 2;
        gap = icon * 3 / 10;
        pad = pad.min(icon / 4).max(6);
    }
    let side = pad * 2;
    let sw = want(icon, gap, side);
    // The island: its top surface from 2/5 up the icons to a little in front of
    // them, then a slim edge; it floats over its shadow.
    let bottom = d.sh - below;
    let base = bottom - ISLAND_EDGE - ISLAND_FRONT;
    let top = base - icon * 2 / 5;
    DockGeom { shelf: Rect { x: (d.sw - sw) / 2, y: top, w: sw, h: bottom - top }, icon, pad, gap, base, side }
}

/// The shelf's frosted glass over the wallpaper at row `y`.
fn glass_at(y: usize) -> Color {
    let b = wall_color(y, 0);
    let mix = |p: u8, q: u8, a: u32| ((p as u32 * (256 - a) + q as u32 * a) / 256) as u8;
    // Lighter, and pulled towards a neutral grey (the blur takes the colour out).
    let g = (b.0 as u32 + b.1 as u32 + b.2 as u32) / 3;
    let n = Color(mix(b.0, g as u8, 110), mix(b.1, g as u8, 110), mix(b.2, g as u8, 110));
    Color(mix(n.0, 0xFF, 52), mix(n.1, 0xFF, 52), mix(n.2, 0xFF, 52))
}

/// The island's top surface runs this far in front of the icons (the dots sit
/// there), then its edge is this thick.
const ISLAND_FRONT: usize = 12;
const ISLAND_EDGE: usize = 8;

fn island_top_at(y: usize) -> Color {
    let c = glass_at(y);
    let m = |p: u8| (p as u32 + (0xFF - p as u32) * 80 / 256) as u8;
    Color(m(c.0), m(c.1), m(c.2))
}

/// Draw the dock's island: a rounded glass slab with a lit top surface, a bright
/// rim, a slim darker edge, floating over a soft shadow.
fn draw_dock_glass(g: &DockGeom) {
    let s = g.shelf;
    let bottom = s.y + s.h;
    let edge = bottom - ISLAND_EDGE;
    let r = (s.h as f32 / 2.0).min(22.0);
    let lighten = |c: Color, a: u32| {
        let m = |p: u8| (p as u32 + (0xFF - p as u32) * a / 256) as u8;
        Color(m(c.0), m(c.1), m(c.2))
    };
    let darken = |c: Color, a: u32| {
        let m = |p: u8| (p as u32 * (256 - a) / 256) as u8;
        Color(m(c.0), m(c.1), m(c.2))
    };
    let pic = wallpaper::now();
    // The wallpaper itself at a place (its colour on that row, unless it is a picture).
    let wall_at = |c: &framebuffer::Console, x: usize, y: usize, row: Color| pic.as_ref().map_or(row, |p| c.decode(p.raw(x, y)));
    framebuffer::with_console(|c| {
        // The shadow first, a little below: an oval that fades out.
        for k in 0..18usize {
            let y = bottom + 3 + k;
            let dist = (k as i32 - 7).unsigned_abs();
            let a = 70u32.saturating_sub(dist * 8);
            let inset = s.w / 14 + dist as usize * 5;
            if a > 0 && s.w > 2 * inset {
                // Only over the plain desktop: a window slid behind the dock has no
                // wallpaper-coloured shadow band across it.
                let wall = wall_color(y, 0);
                let (x0, n) = (s.x + inset, s.w - 2 * inset);
                let shade = darken(wall, a);
                if pic.is_some() {
                    let under = c.grab_all(x0, y, n, 1);
                    for (k, &u) in under.iter().enumerate() {
                        let v = wall_at(c, x0 + k, y, wall);
                        if c.decode(u) == v {
                            c.put_rgb(x0 + k, y, darken(v, a));
                        }
                    }
                    continue;
                }
                let near = |p: u32| {
                    let d = |sh: u32, w: u8| ((p >> sh & 0xFF) as i32 - w as i32).abs();
                    d(16, wall.0) <= 6 && d(8, wall.1) <= 6 && d(0, wall.2) <= 6
                };
                let under = c.grab_all(x0, y, n, 1);
                let mut run: Option<usize> = None;
                for k in 0..=n {
                    let wallpaper = k < n && under.get(k).is_some_and(|&p| near(p));
                    match (wallpaper, run) {
                        (true, None) => run = Some(k),
                        (false, Some(from)) => {
                            c.fill_as_is(x0 + from, y, k - from, 1, shade);
                            run = None;
                        }
                        _ => {}
                    }
                }
            }
        }
        for y in s.y..bottom {
            let wall = wall_color(y, 0);
            let fy = y as f32 + 0.5;
            let col = if y < edge {
                let rim = y < s.y + 2;
                let front = y + 1 == edge;
                let base = island_top_at(y);
                if rim || front { lighten(base, 120) } else { base }
            } else {
                let t = (fy - edge as f32) / ISLAND_EDGE as f32;
                darken(glass_at(y), 110 + (t * 40.0) as u32)
            };
            // Rounded corners top and bottom.
            let from_end = (fy - s.y as f32).min(bottom as f32 - fy);
            let inset = if from_end < r {
                let dy = r - from_end;
                r - (r * r - dy * dy).max(0.0).sqrt_approx()
            } else {
                0.0
            };
            let left = s.x as f32 + inset;
            let right = (s.x + s.w) as f32 - inset;
            let (li, ri) = (left as usize, right as usize);
            if ri > li + 1 {
                c.fill_as_is(li + 1, y, ri - li - 1, 1, col);
            }
            let blend = |wall: Color, a: f32| {
                let m = |p: u8, q: u8| (p as f32 + (q as f32 - p as f32) * a.clamp(0.0, 1.0)) as u8;
                Color(m(wall.0, col.0), m(wall.1, col.1), m(wall.2, col.2))
            };
            c.put_rgb(li, y, blend(wall_at(c, li, y, wall), 1.0 - (left - li as f32)));
            if ri < s.x + s.w {
                c.put_rgb(ri, y, blend(wall_at(c, ri, y, wall), right - ri as f32));
            }
        }
    });
}

/// The dock icon of app `i` (where windows grow from and shrink into).
fn dock_icon_rect(d: &Desk, i: usize) -> Rect {
    let g = dock_geom(d);
    match dock_tiles().iter().position(|&t| t == i) {
        Some(k) => g.icon_rect(k),
        // Not in the dock: the middle of the dock.
        None => Rect { x: g.shelf.x + g.shelf.w / 2 - g.icon / 2, y: g.base - g.icon, w: g.icon, h: g.icon },
    }
}

/// Bumped whenever the screen is drawn again (kept for callers that track changes).
static SCREEN_GEN: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

pub fn screen_changed() {
    SCREEN_GEN.fetch_add(1, Ordering::Relaxed);
}

/// An app was installed or removed in zStore: the dock shows what there is.
pub fn apps_changed() {
    dock_changed();
}

/// The keyboard was shown or hidden: the dock under it goes or comes back.
pub fn dock_changed() {
    if !STARTED.load(Ordering::Relaxed) {
        return;
    }
    crate::sched::spawn(|| {
        let mut covered = false;
        if let Some(d) = DESK.lock().as_mut() {
            // Its icon menu goes with it (the keyboard covered or uncovered it).
            if d.panel.is_some() && d.menu == MENU_DOCK {
                drop_menu(d);
            }
            // A zoom still running would draw the dock (and later the picture it
            // saved) over the keyboard: it just stops.
            if crate::ui::keyboard_shown() && d.mag.take().is_some() {
                covered = true;
            }
            draw_dock(d);
        }
        if covered {
            crate::ui::redraw_keyboard();
        }
    });
}

/// Draw dock icon `i`: open apps lean back into the tray (so what is left open is
/// easy to spot), still standing on it.
fn draw_dock_icon(i: usize, x: usize, y: usize, size: usize, down: bool) {
    if i >= deskicons::DOCK_FOLDER && deskicons::dock_is_program(i - deskicons::DOCK_FOLDER) {
        crate::icons::draw_over(11, deskicons::PROGRAM_COLOR, x, y, size, down);
    } else if let Some(it) = i.checked_sub(deskicons::DOCK_FOLDER).and_then(deskicons::dock_system) {
        // A system icon from the desktop (This PC, Network, USB Stick, Recycle Bin).
        let bg = framebuffer::with_console(|c| c.read_rect(x, y + size / 2, 1, 1).first().copied()).flatten().unwrap_or(BAR_BG);
        deskicons::draw_dock_system(&it, x, y, size, down, bg);
    } else if i >= deskicons::DOCK_FOLDER {
        // A folder: the Files picture.
        crate::icons::draw_over(10, DOCK_FOLDER_COLOR, x, y, size, down);
    } else if is_running(i) || front_tile() == Some(i) {
        crate::icons::draw_over_leaned(i, TILES[i].color, x, y, size, down);
    } else {
        crate::icons::draw_over(i, TILES[i].color, x, y, size, down);
    }
    update_dot(i, x, y, size);
}

/// A dot on Settings while a new version waits. Nothing else tells: it isn't urgent.
fn update_dot(i: usize, x: usize, y: usize, size: usize) {
    if TILES.get(i).is_some_and(|t| matches!(t.action, Action::Show(View::Settings))) && crate::sysupdate::waits() {
        let s = (size / 5).max(6);
        aa_round_on(x + size - s - size / 16, y + size / 16, s, s, s / 2, IOS_RED, |c, px, py| c.read_rect(px, py, 1, 1)[0]);
    }
}

/// The biggest size a zoomed dock icon reaches.
fn zoom_master(g: &DockGeom) -> usize {
    // (The zoom spring overshoots by up to 15%.)
    (g.icon as f32 * (1.0 + MAG_GROW * 1.15)) as usize / 2 * 2 + 2
}

/// A dock icon during the zoom (sizes come and go each frame): see
/// `icons::draw_over_zoom`. System icons draw as usual.
fn draw_dock_icon_zoom(i: usize, x: usize, y: usize, size: usize, master: usize) {
    let (sym, color, leaned) = if i >= deskicons::DOCK_FOLDER && deskicons::dock_is_program(i - deskicons::DOCK_FOLDER) {
        (11, deskicons::PROGRAM_COLOR, false)
    } else if i >= deskicons::DOCK_FOLDER && deskicons::dock_system(i - deskicons::DOCK_FOLDER).is_none() {
        (10, DOCK_FOLDER_COLOR, false)
    } else if i >= deskicons::DOCK_FOLDER {
        return draw_dock_icon(i, x, y, size, false);
    } else {
        (i, TILES[i].color, is_running(i) || front_tile() == Some(i))
    };
    crate::icons::draw_over_zoom(sym, color, x, y, size, false, leaned, master);
    update_dot(i, x, y, size);
}

/// How long a finger rests on a dock icon to open its menu (ms).
const LONG_PRESS_MS: u64 = crate::gesture::LONG_PRESS_MS;

// ---- dock magnification (like the macOS dock, growing upwards) ----

/// Dock magnification state. Touches only set the target; `mag_loop` animates
/// towards it at about 60 frames a second (so a slow frame never queues up input).
struct Mag {
    /// The area the zoomed icons may cover, and the picture beneath it.
    zone: Rect,
    under: Vec<Color>,
    /// Where the finger is (x), and where the animation has got to.
    target: i32,
    x: f32,
    /// How much the dock is zoomed (0..1), and whether a finger is still on it.
    amount: f32,
    active: bool,
    hover: bool,
    /// Long press: when and where the finger last settled.
    still_since: u64,
    still_x: i32,
    /// Where the finger landed, and whether it has slid along the dock since (a
    /// finger that slid and pauses doesn't open the icon's menu).
    land_x: i32,
    slid: bool,
    /// The finger position and zoom last drawn (no redraw while they hold still).
    shown: (f32, f32),
    /// SCREEN_GEN when `under` was read: if the screen changed since, `under` is
    /// stale and must not be put back.
    screen_gen: u32,
    /// The springs' speeds (zoom amount per second, px per second) and when they
    /// last moved.
    amount_vel: f32,
    x_vel: f32,
    sprung: u64,
}

/// Put back what the dock zoom covered, unless the screen changed under it (then the
/// whole screen is drawn again).
fn mag_restore(m: &Mag) {
    let z = m.zone;
    if crate::ui::keyboard_shown() {
        // The keyboard came up meanwhile: what was saved is under it now.
        crate::sched::spawn(crate::ui::redraw_keyboard);
        return;
    }
    if m.screen_gen == SCREEN_GEN.load(Ordering::Relaxed) {
        with_over(|c| c.write_rect(z.x, z.y, z.w, z.h, &m.under, true));
    } else {
        crate::sched::spawn(|| {
            *NEXT_ANIM.lock() = Anim::None;
            show_inner(view(), true);
        });
    }
}

static MAG_RUNNING: AtomicBool = AtomicBool::new(false);

/// How much the icon under the finger grows (1 + this).
const MAG_GROW: f32 = 1.1;

/// Icon sizes and left edges with the finger at `x`, zoomed by `amount` (0..1): the
/// icon under it grows most, its neighbours a little, each in its own place (the
/// tray stays as it is).
/// Each dock icon zoomed for a finger at `x`: (app, size, left edge).
fn dock_layout(d: &Desk, x: f32, amount: f32) -> Vec<(usize, usize, usize)> {
    let g = dock_geom(d);
    let step = g.icon + g.gap;
    let reach = step as f32 * 1.5;
    dock_tiles()
        .into_iter()
        .enumerate()
        .map(|(k, i)| {
            let r = g.icon_rect(k);
            let c = (r.x + g.icon / 2) as f32;
            let u = (x - c) / reach;
            let t = if u.abs() >= 1.0 { 0.0 } else { (1.0 - u * u) * (1.0 - u * u) };
            let sz = ((g.icon as f32 * (1.0 + MAG_GROW * t * amount) / 2.0) as usize * 2).max(g.icon);
            (i, sz, (r.x + g.icon / 2).saturating_sub(sz / 2))
        })
        .collect()
}

/// A finger (or the pointer, `hover`) is on the dock at `x`: zoom it there. Returns
/// the icon under x.
fn dock_magnify(d: &mut Desk, x: i32, hover: bool) -> Option<u8> {
    match d.mag.as_mut() {
        Some(m) => {
            m.target = x;
            if !m.active {
                m.land_x = x;
                m.slid = false;
            } else if (x - m.land_x).abs() > 24 {
                m.slid = true;
            }
            if !m.active || (x - m.still_x).abs() > 12 {
                m.still_since = time::uptime_ms();
                m.still_x = x;
            }
            m.active = true;
            m.hover = hover;
        }
        None => {
            let g = dock_geom(d);
            // Room above the shelf for the grown icons and the name pill.
            let rise = g.icon + (g.icon as f32 * MAG_GROW) as usize + d.small.val() + d.bar;
            let y = g.base.saturating_sub(rise);
            // Only the island's width and some room each side (the end icons grow
            // past it, the name pill is kept inside): every frame puts this back.
            let room = zoom_master(&g) + d.sw / 10;
            let x0 = g.shelf.x.saturating_sub(room);
            let zone = Rect { x: x0, y, w: (g.shelf.x + g.shelf.w + room).min(d.sw) - x0, h: d.sh - y };
            let under = framebuffer::with_console(|c| c.read_rect(zone.x, zone.y, zone.w, zone.h)).unwrap_or_default();
            let now = time::uptime_ms();
            d.mag = Some(Mag { zone, under, target: x, x: x as f32, amount: 0.0, active: true, hover, still_since: now, still_x: x, land_x: x, slid: false, shown: (-1.0, -1.0), screen_gen: SCREEN_GEN.load(Ordering::Relaxed), amount_vel: 0.0, x_vel: 0.0, sprung: now });
        }
    }
    if !MAG_RUNNING.swap(true, Ordering::SeqCst) {
        crate::sched::spawn(mag_loop);
    }
    dock_pick(d, x)
}

/// The dock icon under x (in the fully zoomed layout).
fn dock_pick(d: &Desk, x: i32) -> Option<u8> {
    let g = dock_geom(d);
    let gap = g.gap as i32;
    let tiles = dock_tiles();
    (0..tiles.len()).find(|&k| {
        let r = g.icon_rect(k);
        x >= r.x as i32 - gap / 2 && x < (r.x + r.w) as i32 + (gap + 1) / 2
    }).map(|k| tiles[k] as u8)
}

/// The finger left the dock: shrink back (animated), then the plain dock returns.
fn dock_unmagnify(d: &mut Desk) {
    if let Some(m) = d.mag.as_mut() {
        if m.active && !m.hover {
            // For the log: a hold that ended without its menu says why.
            let held = time::uptime_ms().saturating_sub(m.still_since);
            crate::println!("dock: finger up, still {held} ms{}", if m.slid { ", slid along the dock" } else { "" });
        }
        m.active = false;
    }
}

/// Animate the dock zoom until it has shrunk back.
fn mag_loop() {
    let mut due = time::uptime_ms();
    loop {
        let next = {
            let mut g = DESK.lock();
            match g.as_mut() {
                Some(d) if d.mag.is_some() => {
                    // The zoom draws on top of the island.
                    let was = framebuffer::with_console(|c| c.set_over(true)).unwrap_or(false);
                    let r = mag_frame(d);
                    framebuffer::with_console(|c| c.set_over(was));
                    r
                }
                _ => false,
            }
        };
        if !next {
            break;
        }
        // Frames every 16 ms, whatever a frame took (no drift, no pile-up).
        due += 16;
        let now = time::uptime_ms();
        if due > now {
            crate::sched::sleep_ms(due - now);
        } else {
            due = now;
            crate::sched::yield_now();
        }
    }
    MAG_RUNNING.store(false, Ordering::SeqCst);
}

/// One frame: ease towards the finger, draw. False once finished.
fn mag_frame(d: &mut Desk) -> bool {
    if crate::ui::keyboard_shown() {
        // The keyboard covers the dock: no zoom over it.
        if d.mag.take().is_some() {
            crate::sched::spawn(crate::ui::redraw_keyboard);
        }
        return false;
    }
    let Some(m) = d.mag.as_mut() else { return false };
    // A finger resting on an icon: its menu (Open / Split View / Quit).
    if m.active && !m.hover && !m.slid && time::uptime_ms().saturating_sub(m.still_since) >= LONG_PRESS_MS && LIFTS_WAITING.load(Ordering::SeqCst) == 0 {
        let target = m.target;
        let Some(app) = dock_pick(d, target).inspect(|&a| crate::println!("dock: held {} -> its menu", dock_title(a as usize))) else {
            crate::println!("dock: held at x {target}, no icon there");
            if let Some(m) = d.mag.as_mut() {
                m.still_since = u64::MAX / 2;
            }
            return true;
        };
        let Some(m) = d.mag.take() else { return false };
        mag_restore(&m);
        for p in d.pressed.iter_mut() {
            if matches!(p, Some(Target::Dock(_))) {
                *p = None;
            }
        }
        draw_dock(d);
        d.dock_app = app;
        DOCK_APP.store(app, Ordering::Relaxed);
        d.menu = MENU_DOCK;
        draw_panel(d);
        return false;
    }
    let goal = if m.active { 1.0 } else { 0.0 };
    if SPRINGS.load(Ordering::Relaxed) {
        // Springs keep their speed as the finger slides on or lifts (a little bounce
        // as the icons grow; none following the finger, which must not lag).
        let now = time::uptime_ms();
        let dt = now.saturating_sub(m.sprung).clamp(1, 50);
        m.sprung = now;
        let mut a = crate::spring::Spring::new(m.amount, m.amount_vel, goal, crate::spring::STIFFNESS_MEDIUM / 3.0, 0.7, 0.004);
        a.step(dt);
        (m.amount, m.amount_vel) = (a.pos.clamp(0.0, 1.15), a.vel);
        let mut s = crate::spring::Spring::new(m.x, m.x_vel, m.target as f32, crate::spring::STIFFNESS_MEDIUM, crate::spring::DAMPING_NO_BOUNCE, 0.3);
        s.step(dt);
        (m.x, m.x_vel) = (s.pos, s.vel);
    } else {
        m.amount += (goal - m.amount) * 0.32;
        m.x += (m.target as f32 - m.x) * 0.45;
        if (goal - m.amount).abs() < 0.004 {
            m.amount = goal;
        }
        if (m.target as f32 - m.x).abs() < 0.3 {
            m.x = m.target as f32;
        }
    }
    if m.active && m.shown == (m.x, m.amount) {
        return true;
    }
    m.shown = (m.x, m.amount);
    if !m.active && m.amount < 0.03 {
        let Some(m) = d.mag.take() else { return false };
        mag_restore(&m);
        draw_dock(d);
        return false;
    }
    let (x, amount, zone) = (m.x, m.amount, m.zone);
    let g = dock_geom(d);
    let layout = dock_layout(d, x, amount);
    let base = g.base;
    // Zoomed icons are scaled from one picture each at the biggest size.
    let master = zoom_master(&g);
    framebuffer::with_console(|c| {
        c.set_hidden(true);
        if let Some(m) = d.mag.as_ref() {
            c.write_rect(zone.x, zone.y, zone.w, zone.h, &m.under, false);
        }
    });
    draw_dock_glass(&g);
    let cur = front_tile();
    // Smaller icons first, so the one under the finger is on top.
    let mut order: Vec<usize> = (0..layout.len()).collect();
    order.sort_by_key(|&k| layout[k].1);
    for k in order {
        let (i, sz, lx) = layout[k];
        draw_dock_icon_zoom(i, lx, base - sz, sz, master);
        if cur == Some(i) || is_running(i) {
            let dot = (g.pad * 2 / 5).max(5);
            let dy = base + ISLAND_FRONT.saturating_sub(dot) / 2;
            aa_round(lx + (sz - dot) / 2, dy, dot, dot, dot / 2, Color(0xFF, 0xFF, 0xFF), island_top_at(dy + dot / 2));
        }
    }
    // The name of the icon under the finger, in a pill above it.
    let fx = x as i32;
    if amount > 0.6 {
        if let Some(&(k, sz, lx)) = dock_pick(d, fx).and_then(|t| layout.iter().find(|l| l.0 == t as usize)) {
            let name = dock_title(k);
            let name = name.as_str();
            let small = d.small;
            let tw = framebuffer::text_width(name, small, true);
            let (pw, ph) = (tw + d.bar * 2 / 3, small.val() + d.bar / 3);
            let px = (lx + sz / 2).saturating_sub(pw / 2).min(zone.x + zone.w.saturating_sub(pw)).max(zone.x);
            let py = (base - sz).saturating_sub(ph + d.bar / 6).max(zone.y);
            let pill = Color(0x2E, 0x32, 0x3E);
            let bg = framebuffer::with_console(|c| c.read_rect(px, py + ph / 2, 1, 1)).and_then(|v| v.first().copied()).unwrap_or(BAR_BG);
            aa_round(px, py, pw, ph, ph / 2, pill, bg);
            framebuffer::with_console(|c| c.draw_text_sized(px + (pw - tw) / 2, py + (ph - small.val()) / 2, name, colors::TEXT, pill, small, true));
        }
    }
    framebuffer::with_console(|c| {
        c.set_hidden(false);
        c.show_rect(zone.x, zone.y, zone.w, zone.h);
    });
    true
}

/// Render the dock icons ahead of time (so the first dock draw is quick).
pub fn prewarm_dock() {
    let icon = {
        let g = DESK.lock();
        let Some(d) = g.as_ref() else { return };
        dock_geom(d).icon
    };
    for i in 0..TILES.len() {
        let mut sz = icon;
        while sz <= (icon as f32 * (1.0 + MAG_GROW)) as usize + 2 {
            crate::icons::prerender(i, TILES[i].color, sz);
            sz += 2;
        }
    }
}

/// A mouse wheel or two-finger touchpad scroll at the pointer (x, y): `steps`
/// notches, positive = up. Scrolls the Files window under the pointer.
pub fn wheel(x: i32, y: i32, steps: i32) {
    if !STARTED.load(Ordering::Relaxed) || steps == 0 || pip::wheel(x, y, steps) {
        return;
    }
    let mut g = DESK.lock();
    let Some(d) = g.as_mut() else { return };
    if view() == View::Terminal && d.panel.is_none() && crate::xhci::MODS_HELD.load(Ordering::Relaxed) & crate::xhci::MOD_CTRL == 0 {
        if ui::keyboard_top().is_none_or(|t| y < t as i32) && d.win.contains(x, y) {
            crate::term::scroll(steps as isize * 2);
        }
        return;
    }
    if d.panel.is_some() || crate::ui::keyboard_shown() || !d.win.contains(x, y) {
        return;
    }
    // Ctrl + scroll (or Ctrl + two fingers) means zoom, never scroll: a
    // Windows program changes size, Zarus OS's own windows ignore it.
    if crate::xhci::MODS_HELD.load(Ordering::Relaxed) & crate::xhci::MOD_CTRL != 0 {
        if view() == View::Win {
            winapp::wheel(d, x, y, steps);
        } else if let Some(p) = progwin::of_view(view()) {
            p.wheel(d, x, y, steps);
        }
        return;
    }
    if scrolllist::wheel(d, x, y, steps) {
        return;
    }
    if view() == View::Win {
        winapp::wheel(d, x, y, steps);
    } else if let Some(p) = progwin::of_view(view()) {
        p.wheel(d, x, y, steps);
    }
}

/// Two fingers on the touchpad moved sideways, or a wheel was tilted: `steps` to the right.
/// (Only the browser and zStore do something with it.)
pub fn pan(x: i32, y: i32, steps: i32) {
    if !STARTED.load(Ordering::Relaxed) || !matches!(view(), View::Win | View::Store) {
        return;
    }
    let g = DESK.lock();
    if let Some(d) = g.as_ref().filter(|d| d.panel.is_none() && !crate::ui::keyboard_shown() && d.win.contains(x, y)) {
        if view() == View::Store {
            storeapp::WIN.pan(d, x, y, steps);
        } else {
            winapp::pan(d, x, y, steps);
        }
    }
}

/// A window just got the whole screen: its title and buttons show for a moment, so that
/// one can see whose picture it is and where the way back is.
pub fn full_screen_begins() {
    crate::sched::spawn(|| {
        // (The window gets its new size at the pump's next look; laying it out hides the
        // bars, so they come once it has settled.)
        for _ in 0..30 {
            crate::sched::sleep_ms(100);
            if floating::full() {
                break;
            }
        }
        crate::sched::sleep_ms(400);
        let mut g = DESK.lock();
        if let Some(d) = g.as_mut().filter(|d| d.panel.is_none()) {
            floating::reveal(d); // (does nothing if it isn't full screen any more)
        }
    });
}

/// The pointer reached the top edge while the desktop was busy (full screen reveal).
static REVEAL_WANTED: AtomicBool = AtomicBool::new(false);
/// It moved meanwhile over what may be the browser: that hears of it at the next tick (over
/// a video the desktop is busy most of the time).
static HOVER_WANTED: AtomicBool = AtomicBool::new(false);

/// The touchpad pointer moved (no button): magnify the dock under it.
pub fn hover(x: i32, y: i32) {
    if !STARTED.load(Ordering::Relaxed) {
        return;
    }
    // Never wait for a redraw (Activity Monitor's takes a while): the pointer loop
    // would stall and the pointer jump. A missed hover only delays the dock zoom.
    let Some(mut g) = DESK.try_lock() else {
        // Busy: the top edge still has to bring the bars down, from the next tick.
        if y <= 4 {
            REVEAL_WANTED.store(true, Ordering::Relaxed);
        }
        HOVER_WANTED.store(true, Ordering::Relaxed);
        return;
    };
    let Some(d) = g.as_mut() else { return };
    if view() == View::Lock || d.panel.is_some() || d.pressed.iter().any(|p| p.is_some()) || crate::ui::keyboard_shown() {
        return;
    }
    winapp::hover(d, x, y);
    if floating::full() {
        if y <= 4 {
            floating::reveal(d);
        }
        return;
    }
    let on_dock = y >= (dock_geom(d).base - dock_geom(d).icon) as i32 && d.bar_hits.iter().any(|(r, t)| matches!(t, Target::Dock(_)) && x >= r.x as i32 && x < (r.x + r.w) as i32);
    match (on_dock, d.mag.as_ref().map(|m| m.hover)) {
        (true, None) | (true, Some(true)) => {
            dock_magnify(d, x, true);
        }
        (false, Some(true)) => dock_unmagnify(d),
        _ => {}
    }
}

/// The control panel under the status area.
fn draw_panel(d: &mut Desk) {
    if (d.menu as usize) < FOLDERS.len() {
        return draw_app_menu(d);
    }
    if d.menu == MENU_BATTERY {
        return draw_battery_menu(d);
    }
    if d.menu == MENU_UPDATE {
        return draw_update_panel(d);
    }
    if d.menu == MENU_CC {
        return draw_control_centre(d);
    }
    if d.menu == MENU_BANNER {
        return draw_banner(d);
    }
    if d.menu == MENU_LEVEL {
        return levels::draw_pill(d);
    }
    if d.menu == MENU_SWITCHER {
        return draw_switcher(d);
    }
    if d.menu == MENU_SPOTLIGHT {
        return draw_spotlight(d);
    }
    if d.menu == MENU_NOTES {
        return draw_notes(d);
    }
    if d.menu == MENU_SIGNIN {
        return draw_signin_card(d);
    }
    if d.menu == MENU_CONFIRM {
        return draw_confirm(d);
    }
    let (items, seps) = list_menu(d.menu);
    let small = d.small;
    let cw = char_w(small);
    let rh = if d.menu == MENU_POWER { d.bar * 5 / 4 } else { d.bar };
    let w = cw * 26;
    // Long-press menus: as wide as their longest row.
    let rows_w = items.iter().map(|r| framebuffer::text_width(r.0, small, false)).max().unwrap_or(0) + d.bar * 3 / 2;
    let (x, y, w) = if d.menu == MENU_POWER {
        let h = rh * items.len() + rh / 3;
        ((d.sw - w) / 2, (d.h - h) / 2, w)
    } else if d.menu == MENU_APPCTX {
        let (_, x, y) = *APPCTX.lock();
        let w = rows_w;
        let h = rh * items.len() + rh / 3;
        (x.min(d.sw - w - d.bar / 4), y.min(d.h.saturating_sub(h + d.bar / 4)), w)
    } else if (MENU_APPBAR..MENU_APPBAR + 10).contains(&d.menu) {
        // Under its title in the bar, as wide as its rows (name, gap, shortcut).
        let m = d.menu;
        let x = d.bar_hits.iter().find(|(_, t)| *t == Target::Menu(m)).map_or(d.bar / 4, |(r, _)| r.x);
        let w = items
            .iter()
            .map(|r| {
                let (a, b) = r.0.split_once('\t').unwrap_or((r.0, ""));
                framebuffer::text_width(a, small, false) + if b.is_empty() { 0 } else { framebuffer::text_width(b, small, false) + d.bar * 3 / 2 }
            })
            .max()
            .unwrap_or(0)
            + d.bar * 3 / 2;
        let w = w.max(cw * 12);
        (x.min(d.sw - w - d.bar / 4), d.top + d.bar / 8, w)
    } else if d.menu == MENU_FILECTX {
        let (x, y) = filesapp::menu_spot();
        let w = rows_w.max(cw * 10);
        let h = rh * items.len() + rh / 3;
        (x.min(d.sw - w - d.bar / 4), y.min(d.h.saturating_sub(h + d.bar / 4)), w)
    } else if d.menu == MENU_GALLERY {
        // (Its right edge under its button's.)
        let (right, y) = galleryapp::menu_spot();
        let w = rows_w.max(cw * 12);
        (right.saturating_sub(w).min(d.sw - w - d.bar / 4), y, w)
    } else if d.menu == MENU_HOMECTX {
        let (x, y) = *HOME_SPOT.lock();
        let w = rows_w.max(cw * 10);
        let h = rh * items.len() + rh / 3;
        (x.min(d.sw - w - d.bar / 4), y.min(d.h.saturating_sub(h + d.bar / 4)), w)
    } else if d.menu == MENU_DESKICON {
        let (x, y) = deskicons::menu_spot(d);
        let w = rows_w;
        (x.min(d.sw - w - d.bar / 4), y, w)
    } else if d.menu == MENU_DOCK {
        // Above the icon, over the dock.
        DOCK_APP.store(d.dock_app, Ordering::Relaxed);
        let g = dock_geom(d);
        let r = dock_icon_rect(d, d.dock_app as usize);
        let w = rows_w.max(cw * 12);
        let h = rh * items.len() + rh / 3;
        let x = (r.x + r.w / 2).saturating_sub(w / 2).clamp(d.bar / 4, d.sw - w - d.bar / 4);
        (x, r.y.min(g.shelf.y).saturating_sub(h + d.bar / 4), w)
    } else if d.menu == MENU_GO {
        (d.bar / 4, d.top + d.bar / 8, w)
    } else {
        (d.sw - w - d.bar / 4, d.top + d.bar / 8, w)
    };
    let h = rh * items.len() + rh / 3;
    let first = menu_begin(d, Rect { x, y, w, h });
    d.bar_hits.retain(|(_, t)| !in_menu(t));
    for (k, (label, act)) in items.iter().enumerate() {
        let r = Rect { x: x + rh / 6, y: y + rh / 6 + k * rh, w: w - rh / 3, h: rh - rh / 10 };
        let armed = d.panel_armed.is_some_and(|(a, t)| a == k as u8 && time::uptime_ms() < t);
        let down = d.pressed.iter().any(|p| *p == Some(Target::PanelItem(k as u8)));
        if down || armed {
            round_rect(r.x, r.y, r.w, r.h, rh / 5, if down { tint(MENU_HILITE) } else { Color(0x8A, 0x2A, 0x30) });
        }
        let (label, keys) = label.split_once('\t').unwrap_or((label, ""));
        let text = if armed { format!("{label}: tap again") } else { String::from(label) };
        let greyed = *act == Action::Cancel && ((MENU_APPBAR..MENU_APPBAR + 10).contains(&d.menu) || d.menu == MENU_FILECTX);
        let col = if greyed {
            Color(0x6A, 0x70, 0x7E)
        } else if matches!(act, Action::Confirm(_)) && !down && !armed {
            RED
        } else {
            colors::TEXT
        };
        framebuffer::with_console(|c| c.draw_text_over(r.x + rh / 3, r.y + (r.h - small.val()) / 2, &text, col, small, false));
        if !keys.is_empty() {
            let kw = framebuffer::text_width(keys, small, false);
            let kc = if greyed { Color(0x55, 0x5A, 0x66) } else { Color(0x9A, 0xA0, 0xAE) };
            framebuffer::with_console(|c| c.draw_text_over(r.x + r.w - rh / 3 - kw, r.y + (r.h - small.val()) / 2, keys, kc, small, false));
        }
        if k + 1 < items.len() && seps.contains(&k) {
            menu_separator(r.x + rh / 4, r.y + r.h + (rh - r.h) / 2, r.w - rh / 2);
        }
        d.bar_hits.push((r, Target::PanelItem(k as u8)));
    }
    menu_end(d, first);
}

/// The battery panel's buttons: the three modes (`thermal::MODES`), then these.
const BAT_LOW: u8 = 10;
const BAT_SETTINGS: u8 = 11;
const BAT_GRAPHICS: u8 = 12;

fn battery_action(d: &mut Desk, k: u8) -> Option<View> {
    match k {
        BAT_LOW => crate::idle::set_low_power(!crate::idle::low_power()),
        BAT_SETTINGS => {
            settings::set_page(settings::P_BATTERY);
            drop_menu(d);
            return Some(View::Settings);
        }
        BAT_GRAPHICS => {
            // Settings > Display & Brightness > Graphics (a switch for each chip use).
            settings::set_page(settings::page_of("graphics").unwrap_or(settings::P_BATTERY));
            drop_menu(d);
            return Some(View::Settings);
        }
        k => crate::thermal::set_mode(k),
    }
    crate::sched::spawn(save_settings);
    draw_panel(d);
    None
}

/// A gauge: a ring filled clockwise from the top to `part` of `of`, with round ends.
fn ring_gauge(x: usize, y: usize, size: usize, part: u32, of: u32, color: Color) {
    let track = Color(0x3A, 0x3D, 0x48);
    let light = lightlook::ON.load(Ordering::Relaxed);
    let (color, track) = if light { (lightlook::fill(color), lightlook::fill(track)) } else { (color, track) };
    let r = size as f32 / 2.0;
    let half = size as f32 / 20.0; // of the ring's thickness
    let mid = r - half - 0.5;
    let turn = part.min(of) as f32 / of.max(1) as f32;
    let a = turn * core::f32::consts::TAU;
    let (ex, ey) = (crate::floats::sin(a), -crate::floats::cos(a));
    let cover = |d: f32| (0.5 - d).clamp(0.0, 1.0);
    let far = |x: f32, y: f32| (x * x + y * y).sqrt_approx();
    let mut px = Vec::with_capacity(size * size);
    for py in 0..size {
        for qx in 0..size {
            let (dx, dy) = (qx as f32 + 0.5 - r, py as f32 + 0.5 - r);
            let off = far(dx, dy) - mid;
            let ring = cover(off.abs() - half);
            if ring == 0.0 {
                px.push((track, 0));
                continue;
            }
            // Right of the line from the middle to the top, and left of the one to the end.
            let (after, before) = (dx >= 0.0, ex * dy - ey * dx <= 0.0);
            let inside = turn >= 1.0 || part > 0 && if turn <= 0.5 { after && before } else { after || before };
            let ends = if part == 0 { 0.0 } else { cover(far(dx, dy + mid) - half).max(cover(far(dx - ex * mid, dy - ey * mid) - half)) };
            let lit = if inside { 1.0 } else { ends };
            let m = |p: u8, q: u8| (p as f32 + (q as f32 - p as f32) * lit + 0.5) as u8;
            px.push((Color(m(track.0, color.0), m(track.1, color.1), m(track.2, color.2)), (ring * 255.0) as u8));
        }
    }
    crate::icons::put_straight(x, y, size, size, &px);
}

/// One of the battery panel's gauges: name, number, unit, how much of what, colour.
type Gauge = (&'static str, Option<u32>, char, u32, u32, Color);

/// What the battery panel shows now: its gauges and its status lines.
fn battery_status() -> ([Gauge; 3], [(&'static str, String); 3]) {
    const ORANGE: Color = Color(0xFF, 0x9F, 0x0A);
    const RED: Color = Color(0xFF, 0x45, 0x3A);
    let bat = crate::battery::state();
    let percent = bat.as_ref().map(|b| b.percent as u32);
    let charging = bat.as_ref().is_some_and(|b| b.ac);
    let bat_color = match percent {
        Some(p) if p <= 10 && !charging => RED,
        Some(p) if p <= 20 && !charging => ORANGE,
        _ => IOS_GREEN,
    };
    let level = |l: u8| [IOS_GREEN, ORANGE, RED][l.min(2) as usize];
    let heat = |name, t: Option<(u32, u8)>, full: u32| -> Gauge {
        // From a room's temperature to where it would switch off.
        (name, t.map(|t| t.0), 'o', t.map_or(0, |t| t.0.saturating_sub(20)), full - 20, level(t.map_or(0, |t| t.1)))
    };
    let (case, chip) = crate::thermal::gauges();
    let power = match &bat {
        None => String::from("Not available"),
        Some(b) => {
            let now = b.source().trim_start_matches("Power source: ");
            match b.time_text() {
                Some(t) if b.ac => format!("{now}, {t}"),
                Some(t) => format!("On battery, {t}"),
                None => String::from(if b.ac { now } else { "On battery" }),
            }
        }
    };
    let (thermal, speed) = crate::thermal::status();
    (
        [("Battery", percent, '%', percent.unwrap_or(0), 100, bat_color), heat("Case", case, 53), heat("Processor", chip, 100)],
        [("Power", power), ("Thermal state", String::from(thermal)), ("Processor speed", speed)],
    )
}

/// The status lines as last drawn (`battery_live`).
static BATTERY_SHOWN: Mutex<String> = Mutex::new(String::new());

/// The open battery panel follows what it shows.
fn battery_live(d: &mut Desk) {
    if d.panel.is_some() && d.menu == MENU_BATTERY && !d.pressed.iter().any(|p| p.is_some()) && *BATTERY_SHOWN.lock() != battery_key() {
        draw_battery_menu(d);
    }
}

fn battery_key() -> String {
    let (g, l) = battery_status();
    format!("{:?} {l:?}", g.map(|g| (g.1, g.3, g.5.0)))
}

/// The battery panel: charge and temperatures, how fast the processor may run, Low Power
/// Mode, and the way to the settings.
fn draw_battery_menu(d: &mut Desk) {
    *BATTERY_SHOWN.lock() = battery_key();
    let (big, small) = (d.big, d.small);
    let (gauges, lines) = battery_status();
    let rh = d.bar;
    let lh = small.val() + rh / 4;
    let modes = &crate::thermal::MODES;
    let on = crate::thermal::mode() as usize;
    let pad = rh / 2;
    let wide = |t: &str| framebuffer::text_width(t, small, false);
    // As wide as the longest texts need, so that it never changes while it is open.
    let seg = modes.iter().map(|m| framebuffer::text_width(m.name, small, true)).max().unwrap_or(0) + rh / 2;
    let text_w = wide("Processor speed") + rh / 2 + wide("Power adapter (not charging)");
    let w = (seg * modes.len()).max(text_w).max(modes.iter().map(|m| wide(m.about)).max().unwrap_or(0)) + 2 * pad;
    let x = d.bar_hits.iter().find(|(_, t)| *t == Target::Battery).map_or(d.sw - w, |(r, _)| r.x + r.w / 2).saturating_sub(w / 2).min(d.sw - w - d.bar / 4);
    let y = d.top + d.bar / 8;
    let gap = rh / 4;
    let ring = rh * 2;
    let h = 2 * gap + ring + lh + 2 * gap + lines.len() * lh + gap + (gap + lh + rh + gap + lh) + (gap + rh) + (gap + rh) + (gap + rh) + gap;
    let first = menu_begin(d, Rect { x, y, w, h });
    d.bar_hits.retain(|(_, t)| !in_menu(t));
    let pressed = |d: &Desk, k: u8| d.pressed.contains(&Some(Target::PanelItem(k)));
    let put = |x: usize, y: usize, t: &str, col: Color, size: RasterHeight, bold: bool| {
        framebuffer::with_console(|c| c.draw_text_over(x, y, t, col, size, bold));
    };
    let mut cy = y + 2 * gap;
    let cell = (w - 2 * pad) / gauges.len();
    for (k, (name, value, unit, part, of, color)) in gauges.iter().enumerate() {
        let mid = x + pad + k * cell + cell / 2;
        ring_gauge(mid - ring / 2, cy, ring, *part, *of, *color);
        let t = value.map_or(String::from("--"), |v| format!("{v}"));
        let tw = framebuffer::text_width(&t, big, true);
        let (tx, ty) = (mid - tw / 2, cy + (ring - big.val()) / 2);
        put(tx, ty, &t, colors::TEXT, big, true);
        if value.is_some() {
            if *unit == '%' {
                put(tx + tw + 1, ty + (big.val() - small.val()) * 3 / 4, "%", colors::DIM, small, false);
            } else {
                // The fonts have no degree sign.
                let s = (big.val() * 3 / 10).max(7);
                ring_gauge(tx + tw + 2, ty + big.val() / 8, s, 1, 1, if lightlook::ON.load(Ordering::Relaxed) { lightlook::ink(colors::TEXT, Color(0xF0, 0xF0, 0xF4)) } else { colors::TEXT });
            }
        }
        put(mid - wide(name) / 2, cy + ring + gap / 2, name, colors::DIM, small, false);
    }
    cy += ring + lh + 2 * gap;
    for (name, value) in lines.iter() {
        put(x + pad, cy, name, colors::DIM, small, false);
        put((x + w - pad).saturating_sub(wide(value)), cy, value, colors::TEXT, small, false);
        cy += lh;
    }
    cy += gap / 2;
    menu_separator(x + pad, cy, w - 2 * pad);
    // The modes, as one bar of three.
    cy += gap;
    put(x + pad, cy, "Processor mode", colors::TEXT, small, true);
    cy += lh;
    let (sx, sw) = (x + pad, (w - 2 * pad) / modes.len());
    let bar_bg = Color(0x3A, 0x3D, 0x48);
    let under = menu_frost_at(d, x + w / 2, cy);
    aa_round(sx, cy, sw * modes.len(), rh, rh / 4, bar_bg, under);
    for (k, m) in modes.iter().enumerate() {
        let r = Rect { x: sx + k * sw, y: cy, w: sw, h: rh };
        let lit = if k == on { Some(accent()) } else if pressed(d, k as u8) { Some(Color(0x5F, 0x62, 0x6E)) } else { None };
        if let Some(c) = lit {
            aa_round(r.x + 3, r.y + 3, r.w - 6, r.h - 6, rh / 5, c, bar_bg);
        }
        let tw = framebuffer::text_width(m.name, small, true);
        put(r.x + (sw - tw) / 2, cy + (rh - small.val()) / 2, m.name, if k == on { Color(0xFF, 0xFF, 0xFF) } else { colors::TEXT }, small, true);
        d.bar_hits.push((r, Target::PanelItem(k as u8)));
    }
    cy += rh + gap;
    put(x + pad, cy, modes[on].about, colors::DIM, small, false);
    cy += lh;
    for (k, name) in [(BAT_LOW, "Low Power Mode"), (BAT_SETTINGS, "Battery Settings..."), (BAT_GRAPHICS, "Graphics Chip...")] {
        cy += gap / 2;
        menu_separator(x + pad, cy, w - 2 * pad);
        cy += gap / 2;
        let r = Rect { x: x + pad / 2, y: cy, w: w - pad, h: rh };
        if pressed(d, k) {
            aa_round(r.x, r.y, r.w, r.h, rh / 5, Color(0x4A, 0x4D, 0x58), under);
        }
        put(x + pad, cy + (rh - small.val()) / 2, name, colors::TEXT, small, true);
        if k == BAT_LOW {
            let th = rh * 3 / 5;
            toggle(x + w - pad - th * 13 / 8, cy + (rh - th) / 2, th, crate::idle::low_power(), under);
        }
        d.bar_hits.push((r, Target::PanelItem(k)));
        cy += rh;
    }
    menu_end(d, first);
}

/// A menu-bar app menu: a vertical list of its apps (icon + name) under its title.
/// Applications also lists the installed Windows programs, then "Install a
/// Program..." and "App Manager".
/// The groups inside each menu-bar folder (`FOLDERS` index): heading and apps.
/// Together, in order, they are that folder's `FOLDERS` list.
const FOLDER_GROUPS: [&[(&str, &[usize])]; 2] = [
    &[("SYSTEM", &[7, 5, 12])],
    &[("BUILT-IN", &[10, 13, 1, GALLERY_TILE, musicapp::TILE, videoapp::TILE, 2, editapp::TILE, 9, 0, storeapp::TILE])],
];
/// The Applications folder's search pill (opens Spotlight).
const ROW_SEARCH: u8 = 152;
/// Rows of installed programs scrolled past in the Applications folder.
static FOLDER_SCROLL: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
/// The programs grid as last drawn: area, row height, rows in all, rows shown.
static FOLDER_GRID: Mutex<(Rect, usize, usize, usize)> = Mutex::new((Rect { x: 0, y: 0, w: 0, h: 0 }, 1, 0, 0));
/// A finger that may scroll the programs: slot, where it landed (y), rows scrolled then.
static FOLDER_DRAG: Mutex<Option<(usize, i32, usize, bool)>> = Mutex::new(None);

/// A menu-bar folder (Control Panel, Applications): frosted glass under the bar with
/// big icons in groups, like an iPad folder. Installed programs scroll inside it, so
/// it never grows past the screen (mockup A).
fn draw_app_menu(d: &mut Desk) {
    let k = (d.menu as usize).min(FOLDERS.len() - 1);
    let groups = FOLDER_GROUPS[k];
    let small = d.small;
    let bar = d.bar;
    let apps_folder = k == APPS_FOLDER;
    let progs = if apps_folder { crate::install::names() } else { Vec::new() };
    FOLDER_NAMES.lock().clear();
    let cols = if apps_folder { 5 } else { 4 };
    let icon = bar * 5 / 4;
    let (cell_w, cell_h) = (bar * 23 / 10, icon + small.val() * 2 + bar / 4);
    let pad = bar / 2;
    let head = small.val() * 2;
    let title_h = bar;
    let w = pad * 2 + cols * cell_w;
    let x = d
        .bar_hits
        .iter()
        .find(|(_, t)| *t == Target::Menu(k as u8))
        .map_or(bar / 4, |(r, _)| r.x.saturating_sub(bar / 4))
        .min(d.sw.saturating_sub(w + bar / 4));
    let y = d.top + bar / 8;
    let rows_of = |n: usize| n.div_ceil(cols);
    let count = |a: &[usize]| a.iter().filter(|&&t| app_there(t)).count();
    let fixed: usize = groups.iter().map(|(_, a)| head + rows_of(count(a)) * cell_h).sum();
    let buttons = if apps_folder { pad / 2 + bar * 3 / 4 } else { 0 };
    let prog_rows = rows_of(progs.len());
    // What fits above the dock: the rest of the programs scroll.
    let room = (d.h.saturating_sub(y + bar / 4)).saturating_sub(pad * 2 + title_h + fixed + buttons + if prog_rows > 0 { head + pad / 2 } else { 0 });
    let shown_rows = prog_rows.min((room / cell_h).max(1));
    let max_scroll = prog_rows.saturating_sub(shown_rows);
    let scroll = FOLDER_SCROLL.load(Ordering::Relaxed).min(max_scroll);
    FOLDER_SCROLL.store(scroll, Ordering::Relaxed);
    let h = pad * 2 + title_h + fixed + buttons + if prog_rows > 0 { head + pad / 2 + shown_rows * cell_h } else { 0 };
    let h = h.min(d.sh.saturating_sub(y + bar / 4));
    let first = menu_begin(d, Rect { x, y, w, h });
    d.bar_hits.retain(|(_, t)| !in_menu(t));
    // Title (and the search pill in Applications).
    let big = d.big;
    let title = FOLDERS[k].0;
    framebuffer::with_console(|c| c.draw_text_over(x + pad, y + pad + (title_h - big.val()) / 2, title, colors::TEXT, big, true));
    if apps_folder {
        let pw = cell_w * 2;
        let ph = bar * 2 / 3;
        let r = Rect { x: x + w - pad - pw, y: y + pad + (title_h - ph) / 2, w: pw, h: ph };
        let down = d.pressed.iter().any(|p| *p == Some(Target::PanelItem(ROW_SEARCH)));
        let bg = menu_frost_at(d, r.x, r.y + r.h / 2);
        let fill = if down { tint(MENU_HILITE) } else { Color(0x50, 0x54, 0x64) };
        aa_round(r.x, r.y, r.w, r.h, r.h / 2, fill, bg);
        // A small magnifier, then the hint.
        let (cx, cy, rr) = (r.x + r.h / 2 + 2, r.y + r.h / 2 - 1, (r.h / 6).max(4));
        aa_round(cx - rr, cy - rr, 2 * rr, 2 * rr, rr, colors::DIM, fill);
        aa_round(cx - rr + 2, cy - rr + 2, 2 * rr - 4, 2 * rr - 4, rr - 2, fill, colors::DIM);
        framebuffer::with_console(|c| {
            for i in 0..rr {
                let p = (rr as f32 * 0.7) as usize + i;
                c.fill_rect(cx + p, cy + p, 2, 2, colors::DIM);
            }
            c.draw_text_over(cx + rr * 2 + bar / 6, r.y + (r.h - small.val()) / 2, "Search apps", colors::DIM, small, false);
        });
        d.bar_hits.push((r, Target::PanelItem(ROW_SEARCH)));
    }
    // One icon with its name; the whole cell takes the tap (rows had gaps that
    // dropped taps landing between them).
    let cell = |d: &mut Desk, cx: usize, cy: usize, n: u8, label: &str, ic: usize, color: Color| {
        let r = Rect { x: cx, y: cy, w: cell_w, h: cell_h };
        let down = d.pressed.iter().any(|p| *p == Some(Target::PanelItem(n)));
        let (ix, iy) = (cx + (cell_w - icon) / 2, cy + bar / 8);
        if down {
            let bg = menu_frost_at(d, cx + 2, cy + 2);
            aa_round(cx + 4, cy, cell_w - 8, cell_h - 4, bar / 4, Color(0x3A, 0x55, 0x8C), bg);
        }
        // Blended onto the glass already drawn there, from pictures kept per icon:
        // drawn against the glass's colour, they were made again on every open (the
        // colour changes with what is under the menu), which held the folder up.
        crate::icons::draw_over(ic, color, ix, iy, icon, false);
        let t = explorer_fit(label, small, cell_w - bar / 6);
        let tw = framebuffer::text_width(&t, small, false);
        framebuffer::with_console(|c| c.draw_text_over(cx + (cell_w - tw.min(cell_w)) / 2, iy + icon + small.val() / 3, &t, colors::TEXT, small, false));
        d.bar_hits.push((r, Target::PanelItem(n)));
        FOLDER_NAMES.lock().push((n, String::from(label)));
    };
    let heading = |d: &Desk, hy: usize, t: &str| {
        let _ = d;
        framebuffer::with_console(|c| c.draw_text_over(x + pad, hy + (head - small.val()) / 2, t, colors::DIM, small, true));
    };
    let mut cy = y + pad + title_h;
    let mut n = 0u8;
    for (gi, (name, apps)) in groups.iter().enumerate() {
        if gi > 0 {
            menu_separator(x + pad, cy, w - 2 * pad);
        }
        heading(d, cy, name);
        cy += head;
        let mut j = 0;
        for &app in apps.iter() {
            if app_there(app) {
                cell(d, x + pad + (j % cols) * cell_w, cy + (j / cols) * cell_h, n, TILES[app].title, app, TILES[app].color);
                j += 1;
            }
            n += 1; // (its place in FOLDERS, there or not)
        }
        cy += rows_of(j) * cell_h;
    }
    if prog_rows > 0 {
        menu_separator(x + pad, cy, w - 2 * pad);
        heading(d, cy, "WINDOWS PROGRAMS");
        cy += head;
        let area = Rect { x: x + pad, y: cy, w: cols * cell_w, h: shown_rows * cell_h };
        *FOLDER_GRID.lock() = (area, cell_h, prog_rows, shown_rows);
        for (p, name) in progs.iter().enumerate().skip(scroll * cols).take(shown_rows * cols).take(50) {
            let j = p - scroll * cols;
            cell(d, area.x + (j % cols) * cell_w, cy + (j / cols) * cell_h, ROW_PROGRAM + p as u8, name, 11, deskicons::PROGRAM_COLOR);
        }
        if max_scroll > 0 {
            // A thin scroll bar at the grid's right.
            let th = (area.h * shown_rows / prog_rows).max(bar / 2);
            let ty = area.y + (area.h - th) * scroll / max_scroll;
            let bx = x + w - pad / 2;
            let bg = menu_frost_at(d, bx, ty);
            aa_round(bx - 2, ty, 5, th, 2, Color(0xC8, 0xCC, 0xD4), bg);
        }
        cy += shown_rows * cell_h + pad / 2;
    } else {
        *FOLDER_GRID.lock() = (Rect { x: 0, y: 0, w: 0, h: 0 }, 1, 0, 0);
    }
    if apps_folder {
        menu_separator(x + pad, cy, w - 2 * pad);
        let by = cy + pad / 2;
        let bh = bar * 3 / 4;
        let pill = |d: &mut Desk, bx: usize, bw: usize, n: u8, label: &str, primary: bool| {
            let r = Rect { x: bx, y: by, w: bw, h: bh };
            let down = d.pressed.iter().any(|p| *p == Some(Target::PanelItem(n)));
            let bg = menu_frost_at(d, r.x, r.y + r.h / 2);
            let fill = match (primary, down) {
                (true, false) => tint(Color(0x2F, 0x6F, 0xD8)),
                (true, true) => tint(Color(0x24, 0x56, 0xA8)),
                (false, false) => Color(0x50, 0x54, 0x64),
                (false, true) => Color(0x3C, 0x40, 0x4C),
            };
            aa_round(r.x, r.y, r.w, r.h, r.h / 2, fill, bg);
            let tw = framebuffer::text_width(label, small, false);
            framebuffer::with_console(|c| c.draw_text_over(r.x + r.w.saturating_sub(tw) / 2, r.y + (r.h - small.val()) / 2, label, colors::TEXT, small, false));
            // The tap area reaches a little around the pill.
            d.bar_hits.push((Rect { x: r.x, y: r.y.saturating_sub(bar / 8), w: r.w, h: r.h + bar / 4 }, Target::PanelItem(n)));
        };
        let bw = (w - 2 * pad - pad / 2) / 2;
        pill(d, x + pad, bw, ROW_INSTALL, "Install a Program...", true);
        pill(d, x + pad + bw + pad / 2, bw, ROW_MANAGER, "App Manager", false);
    }
    menu_end(d, first);
}

/// Touch on an open folder's programs: a finger moving up or down scrolls them (a
/// row at a time) instead of tapping. Returns true while it scrolls.
fn folder_scroll_move(d: &mut Desk, slot: usize, y: i32) -> bool {
    if (d.menu as usize) >= FOLDERS.len() {
        return false;
    }
    let (area, cell_h, rows, shown) = *FOLDER_GRID.lock();
    let mut g = FOLDER_DRAG.lock();
    let Some((s, y0, from, scrolling)) = g.as_mut() else { return false };
    if *s != slot || rows <= shown {
        return false;
    }
    let dy = y - *y0;
    let slop = ((crate::gesture::px_per_mm() * 2.5) as i32).max(10);
    if !*scrolling && dy.abs() < slop {
        return false;
    }
    *scrolling = true;
    let _ = area;
    let step = (-dy as f32 / cell_h as f32 + if dy < 0 { 0.5 } else { -0.5 }) as i32;
    let to = (*from as i32 + step).clamp(0, (rows - shown) as i32) as usize;
    drop(g);
    if to != FOLDER_SCROLL.swap(to, Ordering::Relaxed) {
        draw_panel(d);
    }
    true
}

/// The long-press menu of folder row `n` (an app, or an installed program), beside
/// it. False if the row has none.
fn folder_row_menu(d: &mut Desk, n: u8) -> bool {
    let Some(folder) = FOLDERS.get(d.menu as usize) else { return false };
    let app = if (n as usize) < folder.1.len() {
        folder.1[n as usize]
    } else if (ROW_PROGRAM..ROW_INSTALL).contains(&n) {
        let Some(name) = crate::install::names().get((n - ROW_PROGRAM) as usize).cloned() else { return false };
        *PROG_CTX.lock() = name;
        PROGRAM_CTX
    } else {
        return false;
    };
    let Some(r) = d.bar_hits.iter().find(|(_, t)| *t == Target::PanelItem(n)).map(|(r, _)| *r) else { return false };
    *APPCTX.lock() = (app, r.x + r.w, r.y);
    swap_menu(d, MENU_APPCTX);
    true
}

/// A finger went down on folder row `n` at `at`: still there, unmoved (not
/// scrolling), after the hold time, its menu opens at once, under the finger, as on
/// the dock (it used to wait for the lift). The lift then does nothing.
fn folder_hold_soon(slot: usize, at: u64, n: u8, menu: u8) {
    crate::sched::spawn(move || {
        crate::sched::sleep_ms(LONG_PRESS_MS);
        let mut g = DESK.lock();
        let Some(d) = g.as_mut() else { return };
        let scrolling = FOLDER_DRAG.lock().as_ref().is_some_and(|f| f.0 == slot && f.3);
        if *ROW_DOWN.lock() != (at, n) || d.menu != menu || d.pressed[slot] != Some(Target::PanelItem(n)) || scrolling {
            return;
        }
        // The finger is no longer on a row (the new menu's own rows aren't pressed).
        d.pressed[slot] = None;
        if folder_row_menu(d, n) {
            crate::println!("menu: held row {n} -> its menu");
            *ROW_DOWN.lock() = (0, u8::MAX);
            *FOLDER_DRAG.lock() = None;
        } else {
            d.pressed[slot] = Some(Target::PanelItem(n));
        }
    });
}

/// Applications menu: "Install a Program...": Files on the stick, with a hint.
fn install_a_program() {
    crate::sched::spawn(|| {
        crate::files::open_stick();
        files_changed();
        notify(Some(10), "Install a Program", "Pick a .zip, .msix, .appx or setup .exe file, then tap Install (or long-press it).");
    });
}

// ---- drop-down menus: frosted glass, soft shadow, slide-and-fade ----

/// Highlight of the row under the finger (a macOS-like accent blue).
const MENU_HILITE: Color = Color(0x2F, 0x6F, 0xD8);
/// The glass tint mixed over the blurred picture beneath.
const MENU_TINT: Color = Color(0x26, 0x28, 0x32);
/// Bumped by every menu drawing: an animation still running for an older one stops.
static MENU_GEN: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// The area a menu at `r` paints, with room for its shadow.
fn menu_area(d: &Desk, r: Rect) -> Rect {
    let sm = d.bar / 3;
    let x = r.x.saturating_sub(sm);
    let w = (r.w + 2 * sm).min(d.sw - x);
    let h = (r.h + sm + sm / 2).min(d.sh - r.y);
    Rect { x, y: r.y, w, h }
}

/// Start drawing a menu at `r`: everything until `menu_end` goes to the back buffer
/// only. Paints the glass. Returns whether the menu is just opening.
fn menu_begin(d: &mut Desk, r: Rect) -> bool {
    // A menu still sliding in or fading out finishes first: stopped half way, its
    // half-faded glass stayed on screen (and went into this menu's saved background,
    // coming back as a patch when this one closed).
    settle_menu_fade();
    MENU_GEN.fetch_add(1, Ordering::SeqCst);
    levels::cc_open(if d.menu == MENU_CC { d.bar } else { 0 });
    // Menus are drawn on top of the dock's island (until `menu_end`).
    framebuffer::with_console(|c| c.set_over(true));
    let area = menu_area(d, r);
    let first = d.panel.is_none() || d.under.as_ref().is_none_or(|(a, _, _)| *a != area);
    if first {
        // Anything a previous menu left on the screen goes back first.
        if let Some((a, under, _)) = d.under.take() {
            with_over(|c| c.write_rect(a.x, a.y, a.w, a.h, &under, true));
        }
        let t0 = time::uptime_us();
        let under = framebuffer::with_console(|c| c.read_rect(area.x, area.y, area.w, area.h)).unwrap_or_default();
        MENU_T.lock().0 = t0;
        // The app switcher covers the screen: a plain dimmed picture (frosting and
        // sliding that much glass took seconds).
        let frost = if d.menu == MENU_SWITCHER || d.menu == MENU_SPOTLIGHT {
            under.iter().map(|c| Color(c.0 / 3, c.1 / 3, c.2 / 3 + 4)).collect()
        } else {
            frost_cached(&under, area, r, d.bar)
        };
        d.under = Some((area, under, frost));
        MENU_T.lock().1 = time::uptime_us();
    }
    d.panel = Some(r);
    *PANEL_AREA.lock() = Some((r.x, r.y, r.w, r.h));
    framebuffer::with_console(|c| {
        c.set_hidden(true);
    });
    if let Some((a, _, frost)) = d.under.as_ref() {
        framebuffer::with_console(|c| c.write_rect(a.x, a.y, a.w, a.h, frost, false));
    }
    first
}

/// When the last menu began and when its glass was ready (us), for the timing log.
static MENU_T: Mutex<(u64, u64)> = Mutex::new((0, 0));

/// Finish a menu: show it (sliding and fading in when it just opened).
fn menu_end(d: &mut Desk, first: bool) {
    framebuffer::with_console(|c| {
        c.set_hidden(false);
        c.set_over(false);
    });
    let Some((a, under, _)) = d.under.as_ref() else { return };
    let a = *a;
    if !first || d.menu == MENU_SWITCHER || d.menu == MENU_SPOTLIGHT {
        framebuffer::with_console(|c| c.show_rect(a.x, a.y, a.w, a.h));
        return;
    }
    {
        let (t0, t1) = *MENU_T.lock();
        let t2 = time::uptime_us();
        if t1 >= t0 && t2 >= t1 && t0 != 0 {
            let by = if FROST_WAS_GPU.load(Ordering::Relaxed) { alloc::format!(" (GPU: {})", crate::gpu::frost_times()) } else { String::new() };
            crate::println!("menu: {}x{} glass {} us{by}, contents {} us", a.w, a.h, t1 - t0, t2 - t1);
        }
    }
    let menu = framebuffer::with_console(|c| c.read_rect(a.x, a.y, a.w, a.h)).unwrap_or_default();
    let under = under.clone();
    // The back buffer keeps the picture beneath until the frames take over.
    with_over(|c| c.write_rect(a.x, a.y, a.w, a.h, &under, false));
    let slide = d.bar as i32 / 3;
    start_menu_fade(a, under, menu, slide, 150);
}

/// Close the open menu: it fades out, uncovering the picture beneath.
fn close_menu(d: &mut Desk) {
    d.panel = None;
    *PANEL_AREA.lock() = None;
    levels::cc_open(0);
    d.panel_armed = None;
    d.bar_hits.retain(|(_, t)| !in_menu(t));
    settle_menu_fade();
    MENU_GEN.fetch_add(1, Ordering::SeqCst);
    if let Some((a, under, _)) = d.under.take() {
        let shown = framebuffer::with_console(|c| c.read_rect(a.x, a.y, a.w, a.h)).unwrap_or_default();
        start_menu_fade(a, shown, under, 0, 110);
    }
    draw_menu_bar(d);
}

/// Forget an open menu without drawing (the whole screen is being redrawn).
fn drop_menu(d: &mut Desk) {
    settle_menu_fade();
    MENU_GEN.fetch_add(1, Ordering::SeqCst);
    d.mag = None;
    d.panel = None;
    *PANEL_AREA.lock() = None;
    levels::cc_open(0);
    d.under = None;
}

/// The menu animation running now (only one at a time): where, its last picture,
/// and what it drew last (so whatever anything else draws there meanwhile stays).
struct Fade {
    id: u32,
    a: Rect,
    to: Vec<Color>,
    last: Vec<Color>,
}
static FADE: Mutex<Option<Fade>> = Mutex::new(None);
static FADE_ID: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// A menu still sliding in or fading out jumps to its end picture now. Call before
/// anything takes a picture of the screen or draws a new menu: a half-faded menu left
/// in such a picture came back later as a patch of old menu.
pub(super) fn settle_menu_fade() {
    let Some(mut f) = FADE.lock().take() else { return };
    with_over(|c| {
        c.write_rect_where(f.a.x, f.a.y, f.a.w, f.a.h, &f.to, &mut f.last, true);
    });
}

/// Is what lies over the app only a notice (the volume box, a notification's card), not a
/// menu? The app beneath goes on, and so does its picture (`put_beneath`).
fn only_notice(d: &Desk) -> bool {
    d.panel.is_some() && matches!(d.menu, MENU_LEVEL | MENU_BANNER)
}

/// May a program's new picture go to the screen, as far as menus are concerned? (With
/// `put_beneath`: a notice may be over it.)
pub(super) fn no_menu_over(d: &Desk) -> bool {
    d.panel.is_none() || only_notice(d)
}

/// Not `shade`: the notice itself, which stays as it is.
const NOTICE: u16 = u16::MAX;

/// For each pixel of a menu's `area` (the menu is at `r`): how much of what is beneath its
/// shadow takes away, out of 256, or `NOTICE`. Kept for the last shape.
fn notice_shade(area: Rect, r: Rect, bar: usize) -> alloc::sync::Arc<Vec<u16>> {
    type Kept = ((Rect, Rect, usize), alloc::sync::Arc<Vec<u16>>);
    static KEPT: Mutex<Option<Kept>> = Mutex::new(None);
    if let Some((k, v)) = KEPT.lock().as_ref()
        && *k == (area, r, bar)
    {
        return v.clone();
    }
    let (rad, left) = (bar / 4, r.x - area.x);
    let (cx, cy, hw, hh) = (left as f32 + r.w as f32 / 2.0, r.h as f32 / 2.0, r.w as f32 / 2.0, r.h as f32 / 2.0);
    let sm = (bar / 3).max(1) as f32;
    let mut out = Vec::with_capacity(area.w * area.h);
    for y in 0..area.h {
        for x in 0..area.w {
            // (Floating point is slow here: only near the edge and in the shadow.)
            let wide = x >= left && x < left + r.w && y < r.h;
            let corner = (x < left + rad || x + rad >= left + r.w) && (y < rad || y + rad >= r.h);
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let inside = wide && !corner || crate::icons::rrect_px(px, py, cx, cy, hw, hh, rad as f32) < 0.5;
            out.push(if inside { NOTICE } else { menu_shadow(px, py, (cx, cy), (hw, hh), rad as f32, sm) });
        }
    }
    let out = alloc::sync::Arc::new(out);
    *KEPT.lock() = Some(((area, r, bar), out.clone()));
    out
}

/// A menu's soft shadow at (px, py), out of 256; it lies a little below the menu.
fn menu_shadow(px: f32, py: f32, (cx, cy): (f32, f32), (hw, hh): (f32, f32), radius: f32, sm: f32) -> u16 {
    let ds = crate::icons::rrect_px(px, py, cx, cy + sm / 3.0, hw, hh, radius);
    let sh = (1.0 - ds / sm).clamp(0.0, 1.0);
    ((sh * sh * 0.45).clamp(0.0, 1.0) * 256.0 + 0.5) as u16
}

/// Put columns x0..x1, rows y0..y1 of a program's new picture on the screen (`src` in the
/// screen's byte order, `sw` wide, its top left at `at`). A notice over it stays on top:
/// the picture goes on around it and in its shadow, and is up to date beneath it for when
/// the notice goes.
pub(super) fn put_beneath(d: &mut Desk, src: &[u32], sw: usize, at: (usize, usize), (x0, y0, x1, y1): (usize, usize, usize, usize)) -> bool {
    let (sw_max, sh_max, bar) = (d.sw, d.sh, d.bar);
    let notice = d.panel.filter(|_| only_notice(d));
    let over = notice.zip(d.under.as_mut()).and_then(|(r, (a, under, frost))| {
        let (ax0, ay0) = (a.x.max(x0), a.y.max(y0));
        let (ax1, ay1) = ((a.x + a.w).min(x1).min(sw_max), (a.y + a.h).min(y1).min(sh_max));
        (ax0 < ax1 && ay0 < ay1 && under.len() >= a.w * a.h && frost.len() >= a.w * a.h).then(|| (*a, under, frost, notice_shade(*a, r, bar), (ax0, ay0, ax1, ay1)))
    });
    let Some((a, under, frost, shade, (ax0, ay0, ax1, ay1))) = over else {
        return framebuffer::with_console(|c| {
            c.put_part(src, sw, at.0, at.1, x0, y0, x1, y1);
            c.show_rect(x0, y0, x1 - x0, y1 - y0);
        })
        .is_some();
    };
    // Still sliding in: its place belongs to the animation for that moment.
    let moving = FADE.lock().is_some();
    framebuffer::with_console(|c| {
        let w = ax1 - ax0;
        let mut seen = c.grab_all(ax0, ay0, w, ay1 - ay0);
        c.put_part(src, sw, at.0, at.1, x0, y0, x1, y1);
        for y in ay0..ay1 {
            for x in ax0..ax1 {
                let Some(&v) = src.get((y - at.1) * sw + (x - at.0)) else { continue };
                let i = (y - a.y) * a.w + (x - a.x);
                let p = c.decode(v);
                under[i] = p;
                if moving || shade[i] == NOTICE {
                    continue;
                }
                let dim = |v: u8| (v as u32 * (256 - shade[i] as u32) / 256) as u8;
                frost[i] = Color(dim(p.0), dim(p.1), dim(p.2));
                seen[(y - ay0) * w + (x - ax0)] = c.encode(frost[i]);
            }
        }
        let was = c.set_over(true);
        c.put_part(&seen, w, ax0, ay0, ax0, ay0, ax1, ay1);
        c.set_over(was);
        c.show_rect(x0, y0, x1 - x0, y1 - y0);
    })
    .is_some()
}

/// Cross-fade `from` (on screen now) into `to` over `ms` (ease-out), `to` sliding
/// down `slide` pixels into place, on its own thread. Only pixels still showing the
/// animation's own last frame change: an app or the clock drawing there meanwhile
/// is never painted over with an old picture.
fn start_menu_fade(a: Rect, from: Vec<Color>, to: Vec<Color>, slide: i32, ms: u64) {
    settle_menu_fade();
    if from.len() < a.w * a.h || to.len() < a.w * a.h {
        with_over(|c| c.write_rect(a.x, a.y, a.w, a.h, &to, true));
        return;
    }
    let id = FADE_ID.fetch_add(1, Ordering::SeqCst) + 1;
    *FADE.lock() = Some(Fade { id, a, to, last: from.clone() });
    crate::sched::spawn(move || menu_animate(id, a, from, slide, ms));
}

fn menu_animate(id: u32, a: Rect, from: Vec<Color>, slide: i32, ms: u64) {
    let start = time::uptime_ms();
    let mut frame = alloc::vec![Color(0, 0, 0); a.w * a.h];
    // The slide runs on a spring that settles a touch past its place and back (the
    // fade stays eased and on time).
    let bounce = if SPRINGS.load(Ordering::Relaxed) { 0.6 } else { crate::spring::DAMPING_NO_BOUNCE };
    let mut sp = crate::spring::Spring::new(0.0, 0.0, 1.0, crate::spring::stiffness_for(ms * 2), bounce, 0.01);
    let mut prev = start;
    loop {
        let now = time::uptime_ms();
        let t = ((now - start) as f32 / ms as f32).min(1.0);
        let e = 1.0 - (1.0 - t) * (1.0 - t) * (1.0 - t);
        sp.step(now - prev);
        prev = now;
        let done = t >= 1.0 && (slide == 0 || sp.settled() || now - start > 4 * ms);
        let mut g = FADE.lock();
        // Settled (finished at once) or replaced by a newer menu: nothing left to do.
        let Some(f) = g.as_mut().filter(|f| f.id == id) else { return };
        if done {
            let mut f = g.take().unwrap();
            with_over(|c| {
                c.write_rect_where(a.x, a.y, a.w, a.h, &f.to, &mut f.last, true);
            });
            return;
        }
        let al = (e * 256.0) as u32;
        // Rows the menu's picture is shifted up (it slides down into place; below 0
        // for a moment as the spring passes its place).
        let off = ((1.0 - sp.pos) * slide as f32) as i32;
        for y in 0..a.h {
            for x in 0..a.w {
                let p = from[y * a.w + x];
                let sy = y as i32 + off;
                let s = if sy >= 0 && (sy as usize) < a.h { f.to[sy as usize * a.w + x] } else { p };
                let m = |p: u8, q: u8| ((p as u32 * (256 - al) + q as u32 * al) >> 8) as u8;
                frame[y * a.w + x] = Color(m(p.0, s.0), m(p.1, s.1), m(p.2, s.2));
            }
        }
        with_over(|c| {
            c.write_rect_where(a.x, a.y, a.w, a.h, &frame, &mut f.last, true);
        });
        drop(g);
        crate::sched::sleep_ms(14);
    }
}

/// Draw on top of the dock's island (menus, the dock itself, its zoom).
fn with_over<R>(f: impl FnOnce(&mut framebuffer::Console) -> R) -> Option<R> {
    framebuffer::with_console(|c| {
        let was = c.set_over(true);
        let r = f(c);
        c.set_over(was);
        r
    })
}

/// The glass colour near (x, y) of the open menu (for icon edges).
fn menu_frost_at(d: &Desk, x: usize, y: usize) -> Color {
    match d.under.as_ref() {
        Some((a, _, f)) if a.contains(x as i32, y as i32) => f[(y - a.y) * a.w + (x - a.x)],
        _ => MENU_TINT,
    }
}

/// A thin line between menu sections.
fn menu_separator(x: usize, y: usize, w: usize) {
    framebuffer::with_console(|c| c.fill_rect(x, y, w, 1, Color(0x4A, 0x4D, 0x58)));
}

/// The menu's background over `under` (the picture of `area`): blurred, tinted glass
/// with rounded corners, a faint light rim, and a soft shadow around it.
/// `make_frost`, kept for the last few menus: opening the same folder again over the
/// same screen (the usual case) reuses its glass (56 ms each time on the Surface).
fn frost_cached(under: &[Color], area: Rect, r: Rect, bar: usize) -> Vec<Color> {
    static KEPT: Mutex<Vec<(u64, Vec<Color>)>> = Mutex::new(Vec::new());
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |v: u64| h = (h ^ v).wrapping_mul(0x0100_0000_01b3);
    for v in [area.x, area.y, area.w, area.h, r.x, r.y, r.w, r.h, bar] {
        feed(v as u64);
    }
    for c in under {
        feed((c.0 as u64) << 16 | (c.1 as u64) << 8 | c.2 as u64);
    }
    if let Some((_, f)) = KEPT.lock().iter().find(|(k, _)| *k == h) {
        return f.clone();
    }
    let f = make_frost(under, area, r, bar);
    let mut kept = KEPT.lock();
    if kept.len() >= 4 {
        kept.remove(0);
    }
    kept.push((h, f.clone()));
    f
}

/// Menu glass is blurred by the GPU when its kernels passed their check (`desk
/// frostgpu off`: the processor does it).
/// `gpu frost bench` on the Surface (12-25), 682x551: GPU 1.4 ms at its top clock
/// (7 ms at its usual one) against 11 ms on the processor. (The 63-76 ms menus seen
/// first were the edge band's float maths, now worked out once per shape.)
pub static FROST_GPU: AtomicBool = AtomicBool::new(true);
/// Whether the last menu glass came from the GPU (for the timing log).
static FROST_WAS_GPU: AtomicBool = AtomicBool::new(false);

/// Menu edge bands worked out (see `make_frost`), by shape.
type Band = alloc::sync::Arc<Vec<[u16; 3]>>;
static BAND_KEPT: Mutex<Vec<([usize; 6], Band)>> = Mutex::new(Vec::new());

fn make_frost(under: &[Color], area: Rect, r: Rect, bar: usize) -> Vec<Color> {
    let (w, h) = (area.w, area.h);
    if under.len() < w * h || w == 0 || h == 0 {
        return alloc::vec![MENU_TINT; w * h];
    }
    // Box blur, twice each way (close to a Gaussian), on a picture a quarter the
    // size: frosted glass shows no fine detail anyway, and the full-size blur plus
    // per-pixel shape maths made the big folders open late.
    const S: usize = 4;
    let (sw, sh) = (w.div_ceil(S), h.div_ceil(S));
    let rad = (bar / 4 / S).max(1);
    let tint = if lightlook::ON.load(Ordering::Relaxed) { [0xEC, 0xEE, 0xF4] } else { [MENU_TINT.0 as u32, MENU_TINT.1 as u32, MENU_TINT.2 as u32] };
    // The GPU's glass (shrink, blur, enlarge and tint on its execution units): the
    // whole picture, rows of `w`, 0x00RRGGBB.
    let mut gpu: Vec<u32> = Vec::new();
    if FROST_GPU.load(Ordering::Relaxed) {
        let fill = |buf: &mut [u32], pitch: usize| {
            for y in 0..h {
                for (o, c) in buf[y * pitch..y * pitch + w].iter_mut().zip(&under[y * w..y * w + w]) {
                    *o = (c.0 as u32) << 16 | (c.1 as u32) << 8 | c.2 as u32;
                }
            }
        };
        crate::gpu::frost(w, h, rad, tint[0] << 16 | tint[1] << 8 | tint[2], fill, |g| gpu.extend_from_slice(g));
    }
    FROST_WAS_GPU.store(!gpu.is_empty(), Ordering::Relaxed);
    let mut buf: Vec<[u32; 3]> = Vec::new();
    if gpu.is_empty() {
        buf = alloc::vec![[0; 3]; sw * sh];
        for y in 0..h {
            let row = &under[y * w..y * w + w];
            let brow = &mut buf[(y / S) * sw..(y / S + 1) * sw];
            for (x, c) in row.iter().enumerate() {
                let b = &mut brow[x / S];
                b[0] += c.0 as u32;
                b[1] += c.1 as u32;
                b[2] += c.2 as u32;
            }
        }
        for (i, b) in buf.iter_mut().enumerate() {
            let (bx, by) = (i % sw, i / sw);
            let n = ((w - bx * S).min(S) * (h - by * S).min(S)) as u32;
            b.iter_mut().for_each(|v| *v /= n.max(1));
        }
        let mut tmp = buf.clone();
        for _ in 0..2 {
            for (len, stride, lines, lstride) in [(sw, 1usize, sh, sw), (sh, sw, sw, 1usize)] {
                for l in 0..lines {
                    let base = l * lstride;
                    let mut acc = [0u32; 3];
                    let n = (2 * rad + 1) as u32;
                    let at = |i: isize| base + (i.clamp(0, len as isize - 1) as usize) * stride;
                    for i in -(rad as isize)..=(rad as isize) {
                        let p = buf[at(i)];
                        (0..3).for_each(|k| acc[k] += p[k]);
                    }
                    for i in 0..len as isize {
                        tmp[at(i)] = [acc[0] / n, acc[1] / n, acc[2] / n];
                        let (add, sub) = (buf[at(i + rad as isize + 1)], buf[at(i - rad as isize)]);
                        (0..3).for_each(|k| acc[k] = acc[k] + add[k] - sub[k]);
                    }
                }
                core::mem::swap(&mut buf, &mut tmp);
            }
        }
    }
    // Back to full size (bilinear, in 1/256 steps), tinted: the glass.
    // Column steps, worked out once: left sample, right sample, weight of the right.
    let cols: Vec<(usize, usize, u32)> = if !gpu.is_empty() {
        Vec::new()
    } else {
        (0..w)
            .map(|x| {
                let fx = ((x * 256 + 128) / S).saturating_sub(128);
                let x0 = (fx >> 8).min(sw - 1);
                (x0, (x0 + 1).min(sw - 1), (fx & 255) as u32)
            })
            .collect()
    };
    // This row's blur, blended between its two sample rows (redone per row).
    let mut vrow: Vec<[u32; 3]> = alloc::vec![[0; 3]; if gpu.is_empty() { sw } else { 0 }];
    let fill_row = |vrow: &mut Vec<[u32; 3]>, y: usize| {
        if !gpu.is_empty() {
            return;
        }
        let fy = ((y * 256 + 128) / S).saturating_sub(128);
        let y0 = (fy >> 8).min(sh - 1);
        let y1 = (y0 + 1).min(sh - 1);
        let ty = (fy & 255) as u32;
        for (i, v) in vrow.iter_mut().enumerate() {
            let (a, b) = (buf[y0 * sw + i], buf[y1 * sw + i]);
            *v = [(a[0] * (256 - ty) + b[0] * ty) >> 8, (a[1] * (256 - ty) + b[1] * ty) >> 8, (a[2] * (256 - ty) + b[2] * ty) >> 8];
        }
    };
    let glass_at = |vrow: &[[u32; 3]], y: usize, x: usize| -> Color {
        if let Some(&p) = gpu.get(y * w + x) {
            return Color((p >> 16) as u8, (p >> 8) as u8, p as u8);
        }
        let (x0, x1, tx) = cols[x];
        let (a, b) = (vrow[x0], vrow[x1]);
        // 72% of the way to the tint.
        let ch = |k: usize| ((((a[k] * (256 - tx) + b[k] * tx) >> 8) * 72 + tint[k] * 184) >> 8) as u8;
        Color(ch(0), ch(1), ch(2))
    };
    let radius = (bar / 4) as f32;
    let (cx, cy) = ((r.x - area.x) as f32 + r.w as f32 / 2.0, r.h as f32 / 2.0);
    let (hw, hh) = (r.w as f32 / 2.0, r.h as f32 / 2.0);
    let sm = (bar / 3).max(1) as f32;
    // The kernel does floating point in software (the UEFI target has no SSE), so the
    // per-pixel tests are worked out once per column and once per row, and the edge
    // band's shadow, rim and cover once per menu shape (kept): with them worked out
    // for every opening, the band's float maths took most of the glass's time on the
    // Surface (60-80 ms for a big menu, 12-25).
    let col_in2: Vec<bool> = (0..w).map(|x| ((x as f32 + 0.5) - cx).abs() <= hw - 2.0).collect();
    let col_inr: Vec<bool> = (0..w).map(|x| ((x as f32 + 0.5) - cx).abs() <= hw - radius).collect();
    let col_out: Vec<bool> = (0..w).map(|x| ((x as f32 + 0.5) - cx).abs() > hw + sm + 1.0).collect();
    let rows: Vec<(bool, bool, bool)> = (0..h)
        .map(|y| {
            let py = y as f32 + 0.5;
            let dy = (py - cy).abs();
            (dy <= hh - radius, dy <= hh - 2.0, (py - cy - sm / 3.0).abs() > hh + sm + 1.0)
        })
        .collect();
    let class = |x: usize, y: usize| -> u8 {
        let (row_inr, row_in2, row_out) = rows[y];
        if (col_in2[x] && row_inr) || (col_inr[x] && row_in2) {
            0 // well inside: plain glass, no rim, no shadow (most of the menu)
        } else if col_out[x] || row_out {
            1 // well outside the menu and its shadow: the screen as it is
        } else {
            2
        }
    };
    let key = [w, h, r.x - area.x, r.w, r.h, bar];
    let band = {
        let kept = BAND_KEPT.lock().iter().find(|(k, _)| *k == key).map(|(_, b)| b.clone());
        match kept {
            Some(b) => b,
            None => {
                // Per band pixel, in scan order, out of 256: shadow, rim, cover.
                let mut b: Vec<[u16; 3]> = Vec::new();
                let q = |t: f32| (t.clamp(0.0, 1.0) * 256.0 + 0.5) as u16;
                for y in 0..h {
                    let py = y as f32 + 0.5;
                    for x in 0..w {
                        if class(x, y) != 2 {
                            continue;
                        }
                        let px = x as f32 + 0.5;
                        let dist = crate::icons::rrect_px(px, py, cx, cy, hw, hh, radius);
                        // Faint light rim just inside the edge.
                        let rim = (1.0 - (dist + 1.0).abs()).clamp(0.0, 1.0);
                        b.push([menu_shadow(px, py, (cx, cy), (hw, hh), radius, sm), q(rim * 0.16), q(0.5 - dist)]);
                    }
                }
                let b = alloc::sync::Arc::new(b);
                let mut kept = BAND_KEPT.lock();
                if kept.len() >= 8 {
                    kept.remove(0);
                }
                kept.push((key, b.clone()));
                b
            }
        }
    };
    let mix = |a: Color, b: Color, t: u16| {
        let t = t as i32;
        let m = |x: u8, y: u8| (x as i32 + (((y as i32 - x as i32) * t + 128) >> 8)) as u8;
        Color(m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
    };
    let mut out = Vec::with_capacity(w * h);
    let mut next = band.iter();
    for y in 0..h {
        fill_row(&mut vrow, y);
        for x in 0..w {
            match class(x, y) {
                0 => out.push(glass_at(&vrow, y, x)),
                1 => out.push(under[y * w + x]),
                _ => {
                    let &[sh, rim, inside] = next.next().unwrap_or(&[0, 0, 0]);
                    let mut col = mix(under[y * w + x], Color(0, 0, 0), sh);
                    if inside > 0 {
                        let glass = mix(glass_at(&vrow, y, x), Color(0xFF, 0xFF, 0xFF), rim);
                        col = mix(col, glass, inside);
                    }
                    out.push(col);
                }
            }
        }
    }
    out
}

/// Run an action from a desktop icon, the dock or the control panel. `armed` holds
/// the item waiting for a second tap (Confirm actions).
fn run_action(act: Action, key: u8, armed: &mut Option<(u8, u64)>) -> Option<View> {
    let app = match act {
        Action::Show(v) => tile_of(v, 0),
        Action::App(n) => tile_of(View::App, n),
        Action::Browser => Some(winapp::BROWSER),
        _ => None,
    };
    if app.is_some_and(|i| !app_or_offer(i)) {
        return None;
    }
    match act {
        Action::Show(v) => Some(v),
        Action::Browser => winapp::open_browser(),
        // The old System app is Settings > About now.
        Action::App(SYSTEM_APP | 0 | 1 | 3) => {
            let page = match act {
                Action::App(0) => "wifi",
                Action::App(1) => "bluetooth",
                Action::App(3) => "face",
                _ => "about",
            };
            settings::set_page(settings::page_of(page).unwrap_or(0));
            Some(View::Settings)
        }
        Action::App(n) => {
            APP.store(n, Ordering::Relaxed);
            Some(View::App)
        }
        Action::Cmd(c) => {
            if !power_action(c) {
                ui::type_line(c);
            }
            None
        }
        Action::Lock | Action::Cancel => None,
        Action::Confirm(c) => match *armed {
            Some((a, until)) if a == key && time::uptime_ms() < until => {
                *armed = None;
                if power_action(c) {
                    return None;
                }
                ui::type_line(c);
                Some(View::Terminal)
            }
            _ => {
                // (`uitest hold`: a busy PC can take longer for the second tap.)
                let wait = if levels::HOLD.load(Ordering::Relaxed) { 60_000 } else { 4000 };
                *armed = Some((key, time::uptime_ms() + wait));
                None
            }
        },
    }
}

// ---- desktop ----

const DOCK_BG: Color = Color(0x26, 0x2C, 0x38);

/// Wallpaper tilt offset (from the accelerometer), in pixels of gradient shift.
static TILT: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);

/// The wallpaper's colour at row `y`: the average of the picture's row,
/// or the dusk gradient (deep blue, violet, warm glow) that slides a little as the
/// Surface tilts.
fn wall_color(y: usize, h: usize) -> Color {
    let _ = h;
    if let Some(p) = wallpaper::now() {
        return p.row_color(y);
    }
    dusk_color(y)
}

fn dusk_color(y: usize) -> Color {
    let stops = &wallpaper::DUSK;
    let h = WALL_H.load(Ordering::Relaxed).max(1);
    let t = ((y as i64 + TILT.load(Ordering::Relaxed) as i64) * 1000 / h as i64).clamp(0, 1000);
    let k = stops.iter().rposition(|(p, _)| *p <= t).unwrap_or(0).min(stops.len() - 2);
    let ((p0, a), (p1, b)) = (stops[k], stops[k + 1]);
    let f = (t - p0) * 256 / (p1 - p0).max(1);
    let mix = |a: u8, b: u8| (a as i64 + (b as i64 - a as i64) * f / 256) as u8;
    Color(mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

fn fill_wall(x: usize, y: usize, w: usize, h: usize, screen_h: usize) {
    if let Some(p) = wallpaper::now() {
        framebuffer::with_console(|c| {
            c.put_part(&p.px, p.w, 0, 0, x, y, x + w, (y + h).min(p.h));
            c.show_rect(x, y, w, h);
        });
        return;
    }
    fill_rows(x, y, w, h, |row| wall_color(row, screen_h));
}

fn fill_rows(x: usize, y: usize, w: usize, h: usize, color: impl Fn(usize) -> Color) {
    framebuffer::with_console(|c| {
        let mut row = y;
        while row < y + h {
            let n = 4.min(y + h - row);
            c.fill_as_is(x, row, w, n, color(row));
            row += n;
        }
    });
}

/// Settings again, if it is on the screen (something on its page is ready).
pub fn redraw_settings() {
    settings::redraw_soon();
}

/// Another wallpaper is ready: draw the screen again (asleep: once it is awake).
pub fn wallpaper_changed() {
    if !STARTED.load(Ordering::Relaxed) {
        return;
    }
    while crate::power::asleep() {
        crate::sched::sleep_ms(500);
    }
    let msg = DESK.lock().as_ref().map(|d| d.lock_msg.clone()).unwrap_or_default();
    show_inner(view(), true);
    if view() == View::Lock {
        set_lock_msg(&msg);
    }
}

/// `aa_round` for something standing on the wallpaper. `flat`: the colour behind it where
/// the wallpaper isn't a picture; `shade`: how much of the picture's light is left there
/// (of 256), in the shadow of a window. `color` is the same in the light look.
#[allow(clippy::too_many_arguments)]
fn aa_round_wall(x: usize, y: usize, w: usize, h: usize, r: usize, color: Color, flat: Color, shade: u32) {
    let Some(p) = wallpaper::now() else { return aa_round_on(x, y, w, h, r, color, |_, _, _| flat) };
    aa_round_on(x, y, w, h, r, color, |c, px, py| {
        let v = c.decode(p.raw(px, py));
        let m = |q: u8| (q as u32 * shade / 256) as u8;
        Color(m(v.0), m(v.1), m(v.2))
    });
}

/// Darken the wallpaper softly around a rounded rectangle (a shadow, or the ground behind
/// a name): `a` of 256 in the middle, nothing `soft` pixels outside.
fn shade_wall(r: Rect, soft: usize, a: u32) {
    let (x0, y0) = (r.x.saturating_sub(soft), r.y.saturating_sub(soft));
    let (w, h) = (r.x + r.w + soft - x0, r.y + r.h + soft - y0);
    let (cx, cy, hw, hh) = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0, r.w as f32 / 2.0, r.h as f32 / 2.0);
    framebuffer::with_console(|c| {
        let mut px = c.grab(x0, y0, w, h);
        for (k, p) in px.iter_mut().enumerate() {
            let d = crate::icons::rrect_px((x0 + k % w) as f32 + 0.5, (y0 + k / w) as f32 + 0.5, cx, cy, hw, hh, hw.min(hh));
            let t = (1.0 - d / soft as f32).clamp(0.0, 1.0);
            let keep = 256 - (a as f32 * t * t) as u32;
            let m = |s: u32| ((*p >> s & 0xFF) * keep / 256) << s;
            *p = m(16) | m(8) | m(0);
        }
        c.put_part(&px, w, x0, y0, x0, y0, x0 + w, y0 + h);
    });
}

/// Desktop icon cells: (icon size, cell width, cell height).
fn icon_metrics(d: &Desk) -> (usize, usize, usize) {
    let icon = d.bar * 15 / 8;
    (icon, icon + icon * 2 / 3, icon + d.small.val() * 2 + d.bar / 2)
}

fn draw_home(d: &mut Desk) {
    fill_wall(0, d.top, d.w, d.h - d.top, d.h);
    deskicons::draw(d);
    floating::draw_back(d);
    d.tiles = alloc::vec![Rect { x: 0, y: 0, w: 0, h: 0 }; TILES.len()];
}

fn draw_tile(d: &Desk, i: usize, pressed: bool) {
    let t = d.tiles[i];
    if t.w == 0 {
        return;
    }
    let (icon, _, _) = icon_metrics(d);
    let small = d.small;
    let ix = t.x + (t.w - icon) / 2;
    let iy = t.y + d.bar / 6;
    draw_icon_on(ix, iy, icon, i, pressed, Some(d.h), None);
    let label = TILES[i].title;
    let lw = framebuffer::text_width(label, small, false) + small.val() / 2;
    let lx = t.x + t.w.saturating_sub(lw) / 2;
    let ly = iy + icon + d.bar / 8;
    // White label straight on the wallpaper.
    let bg = wall_color(ly + small.val() / 2, d.h);
    framebuffer::with_console(|c| c.draw_text_sized(lx + small.val() / 4, ly, label, colors::TEXT, bg, small, false));
}

// ---- sensors ----

fn draw_sensors(d: &Desk) {
    let mut lines: Vec<String> = Vec::new();
    let r = crate::ish::readings();
    if r.is_empty() {
        lines.push(String::from(if crate::ish::running() { "Waiting for readings..." } else { "Starting the sensor hub..." }));
    }
    for (name, text) in r {
        lines.push(format!("{name:<20} {text}"));
    }
    if let Some(lux) = crate::ish::values(0x41).and_then(|v| v.first().copied()) {
        lines.push(format!("Screen brightness for {} lux: {}%", lux / 1000, auto_level(lux)));
    }
    let size = d.big;
    let lh = size.val() + size.val() / 2;
    let a = d.win;
    let x = a.x + d.bar;
    framebuffer::with_console(|c| {
        let bg = c.background();
        for (k, l) in lines.iter().enumerate() {
            let y = a.y + d.bar / 2 + k * lh;
            if y + lh > a.y + a.h {
                break;
            }
            let mut padded = l.clone();
            while padded.len() < 60 {
                padded.push(' ');
            }
            c.draw_text_mono(x, y, &padded, colors::TEXT, bg, size, false);
        }
    });
}

/// What a menu row that asks for a second tap does, without passing through the
/// terminal: end the app in front, or restart / shut down (the Zarus story, then the
/// power goes).
fn power_action(cmd: &str) -> bool {
    let restart = match cmd {
        appmenu::FORCE_QUIT => {
            appmenu::force_quit();
            return true;
        }
        "reboot" => true,
        "shutdown" => false,
        _ => return false,
    };
    crate::sched::spawn(move || {
        if restart {
            remember_open_apps();
        }
        crate::bootanim::farewell(restart);
        if restart { ui::reboot() } else { ui::shutdown() }
    });
    true
}

/// Something about a new version of the system changed: the page that shows it, and the dot
/// on Settings.
pub fn update_changed() {
    if !STARTED.load(Ordering::Relaxed) {
        return;
    }
    settings::update_changed();
    static DOT: AtomicBool = AtomicBool::new(false);
    let dot = crate::sysupdate::waits();
    if DOT.swap(dot, Ordering::Relaxed) != dot {
        framebuffer::ISLAND_DIRTY.store(true, Ordering::Relaxed);
    }
}

/// Is nothing open that a restart would lose? (A program that isn't ours can't say.)
pub fn nothing_open() -> bool {
    progwin::ALL.iter().all(|p| p.link.pid() == 0 || p.needed().is_none()) && crate::user::gui::windows().is_empty()
}

/// Restart into a new version that is in place. `quiet`: at night, without the picture.
pub fn restart_updated(quiet: bool) -> ! {
    remember_open_apps();
    if !quiet {
        crate::bootanim::farewell(true);
    }
    ui::reboot()
}

// ---- start-up picture ----

static SPLASH_STEPS: AtomicU8 = AtomicU8::new(0);

/// Draw the start-up picture: the boot text keeps going to the hidden terminal.
pub fn splash() {
    // The animation draws straight onto the screen; the back buffer stays plain.
    let story = crate::bootanim::splash();
    framebuffer::with_console(|c| {
        c.set_frozen(story);
        c.set_terminal_visible(false);
        let (w, h) = (c.width(), c.height());
        let bg = c.background();
        c.fill_rect(0, 0, w, h, bg);
        if story {
            return;
        }
        let (big, small) = sizes(h);
        let title = "Zarus OS";
        let scale = 3;
        let tw = framebuffer::text_width(title, big, true) * scale;
        let ty = h / 2 - big.val() * scale;
        c.draw_text_scaled(w.saturating_sub(tw) / 2, ty, title, colors::TEXT, bg, big, true, scale);
        let sub = "Starting...";
        c.draw_text_sized(w.saturating_sub(framebuffer::text_width(sub, small, false)) / 2, ty + big.val() * scale + h / 30, sub, colors::DIM, bg, small, false);
        c.fill_rect(w / 4, h * 2 / 3, w / 2, 6, colors::PANEL_BG);
        // Everything else waits in the back buffer until the desktop is ready.
        c.set_frozen(true);
    });
}

/// One boot step done: move the progress bar along (about 10 steps).
pub fn splash_step(_what: &str) {
    if STARTED.load(Ordering::Relaxed) {
        return;
    }
    let n = (SPLASH_STEPS.fetch_add(1, Ordering::Relaxed) as usize + 1).min(10);
    if crate::bootanim::playing() {
        return;
    }
    framebuffer::with_console(|c| {
        if c.terminal_shown() {
            return;
        }
        let (w, h) = (c.width(), c.height());
        c.fill_rect(w / 4, h * 2 / 3, w / 2 * n / 10, 6, colors::ACCENT);
        c.show_rect_always(w / 4, h * 2 / 3, w / 2, 6);
    });
}

/// Boot steps done so far, 0..1.
pub fn splash_progress() -> f32 {
    SPLASH_STEPS.load(Ordering::Relaxed).min(10) as f32 / 10.0
}

// ---- settings ----

/// Draw the app on screen again after one of its lists scrolled.
/// Shell `scroll stats`.
pub fn scroll_stats() -> String {
    scrolllist::stats_text()
}

fn redraw_list(d: &mut Desk) {
    match view() {
        View::Activity => draw_activity(d),
        View::Log => logapp::draw(d),
        _ => {}
    }
}

// ---- Activity Monitor ----

/// Shell `icons ...`: desktop icons and the dock, for tests.
/// `icons app N` / `icons folder DRIVE/A/B` add a shortcut, `icons dock N on|off`,
/// `icons open K`, `icons remove K`, `icons pick K LABEL`, `icons home`, `icons list`.
pub fn desk_command(rest: &str) {
    let mut w = rest.split_whitespace();
    let n = |s: Option<&str>| s.and_then(|v| v.parse::<usize>().ok());
    match w.next() {
        Some("app") => match n(w.next()).filter(|&t| t < TILES.len()) {
            Some(t) => crate::println!("{}", deskicons::add(deskicons::Item::App(t as u8))),
            None => crate::println!("desk app N"),
        },
        Some("folder") => {
            let p: Vec<String> = w.collect::<Vec<_>>().join(" ").split('/').map(String::from).collect();
            crate::println!("{}", deskicons::add(deskicons::Item::Folder(p)));
        }
        Some("dock") => {
            if let Some(t) = n(w.next()).filter(|&t| t < TILES.len()) {
                deskicons::set_in_dock(t, w.next() != Some("off"));
            }
        }
        Some("remove") => {
            if let Some(k) = n(w.next()) {
                deskicons::remove(k);
            }
        }
        Some("open") => {
            if let Some(v) = n(w.next()).and_then(deskicons::open) {
                show(v);
            }
            return;
        }
        Some("home") => {
            show(View::Home);
            return;
        }
        Some("pick") => {
            // `icons pick K Add to Dock`: a row of icon K's long-press menu.
            if let Some(k) = n(w.next()) {
                let label = w.collect::<Vec<_>>().join(" ");
                deskicons::MENU_ICON.store(k as u8, Ordering::Relaxed);
                let ok = deskicons::menu_items().iter().any(|(l, _)| *l == label);
                crate::println!("{}", if ok { "picked" } else { "not in its menu" });
                if ok {
                    deskicons::menu_pick(k, &label);
                }
            }
        }
        _ => {
            for (k, it) in deskicons::items().iter().enumerate() {
                crate::println!("{k}: {}", deskicons::describe(it));
            }
        }
    }
    if let Some(d) = DESK.lock().as_mut() {
        draw_dock(d);
    }
}

/// Choose the Activity Monitor tab (shell `acttab N`, for tests).
pub fn set_activity_tab(t: u8) {
    activity::set_tab(t);
}

/// Open Activity Monitor on tab `t` (the System app's Power card).
pub fn open_activity_tab(t: u8) {
    activity::set_tab(t);
    crate::sched::spawn(|| show(View::Activity));
}

const IOS_RED: Color = Color(0xFF, 0x45, 0x3A);

/// CPU use per core since the last call, in percent (the previous counters are kept).
fn cpu_use() -> Vec<u32> {
    static PREV: Mutex<[(u64, u64, u32); crate::smp::MAX_CPUS]> = Mutex::new([(0, 0, 0); crate::smp::MAX_CPUS]);
    let mut prev = PREV.lock();
    (0..crate::smp::online().min(crate::smp::MAX_CPUS))
        .map(|c| {
            let t = crate::sched::STATS[c].time.load(Ordering::Relaxed);
            let i = crate::sched::STATS[c].idle_time.load(Ordering::Relaxed);
            let (pt, pi, last) = prev[c];
            let (dt, di) = (t.saturating_sub(pt), i.saturating_sub(pi));
            // Too short a gap (a redraw right after a tap): keep the last figure.
            if dt < 20 * crate::time::tsc_per_ms() {
                return last;
            }
            let pct = (100 - (di.min(dt) * 100 / dt)) as u32;
            prev[c] = (t, i, pct);
            pct
        })
        .collect()
}

/// Activity Monitor: open apps and Windows programs, each with an End button, and
/// how busy the Surface is. Redrawn every second off screen, then shown in one go.
fn draw_activity(d: &mut Desk) {
    let t0 = crate::time::rdtsc();
    draw_activity_inner(d);
    // A slow redraw holds up other work: note it (at most every 10 s).
    let ms = (crate::time::rdtsc() - t0) / crate::time::tsc_per_ms().max(1);
    static NOTED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    let now = crate::time::uptime_ms();
    if ms >= 10 && now.saturating_sub(NOTED.load(Ordering::Relaxed)) >= 10_000 {
        NOTED.store(now, Ordering::Relaxed);
        crate::println!("[activity] redraw of tab {} took {ms} ms", activity::tab());
    }
}

fn draw_activity_inner(d: &mut Desk) {
    let was = framebuffer::with_console(|c| c.set_hidden(true)).unwrap_or(false);
    clear_content(d);
    d.app_hits.retain(|(_, t)| {
        !matches!(t, Target::EndApp(_) | Target::EndPid(_) | Target::EndAll | Target::ActTab(_) | Target::ActSort(_) | Target::EndTid(_) | Target::Scroll(_))
    });
    let (big, small) = (d.big, d.small);
    let bgc = framebuffer::with_console(|c| c.background()).unwrap_or(colors::BACKGROUND);
    let a = d.win;
    let below_tabs = activity::draw_tabs(d, a.y + d.bar / 2, bgc);
    if activity::tab() != 0 {
        if activity::tab() == 3 {
            activity::draw_power(d, below_tabs, bgc);
        } else {
            activity::draw_list(d, below_tabs, bgc);
        }
        framebuffer::with_console(|c| {
            c.set_hidden(was);
            c.show_rect(a.x, a.y, a.w, a.h);
        });
        return;
    }
    let cw = a.w.saturating_sub(2 * d.bar).min(d.bar * 24);
    let x0 = a.x + (a.w - cw) / 2;
    // Rows get shorter in a small window so the whole page fits.
    let rh = (d.bar * 3 / 2).min(a.h / 12).max(d.bar * 3 / 4);
    let pad = d.bar / 2;
    let bottom = a.y + a.h;
    let mut y = below_tabs;
    let header = |y: &mut usize, t: &str| {
        framebuffer::with_console(|c| c.draw_text_sized(x0 + pad, *y, t, colors::DIM, bgc, small, false));
        *y += small.val() + d.bar / 4;
    };
    let cell = |y: usize, rows: usize| {
        aa_round(x0, y, cw, rh * rows, d.bar / 3, CELL_BG, bgc);
        for k in 1..rows {
            framebuffer::with_console(|c| c.fill_rect(x0 + pad, y + k * rh, cw - pad, 1, Color(0x33, 0x37, 0x42)));
        }
    };
    let text = |x: usize, y: usize, t: &str, fg: Color, size: RasterHeight, bold: bool| {
        framebuffer::with_console(|c| c.draw_text_sized(x, y + (rh - size.val()) / 2, t, fg, CELL_BG, size, bold));
    };
    // Right-aligned text in a row; returns its left edge.
    let right_text = |y: usize, t: &str, fg: Color| -> usize {
        let w = framebuffer::text_width(t, small, false);
        let x = x0 + cw - pad - w;
        framebuffer::with_console(|c| c.draw_text_sized(x, y + (rh - small.val()) / 2, t, fg, CELL_BG, small, false));
        x
    };
    // An "End" pill at the right of a row.
    let end_button = |y: usize| -> Rect {
        let tw = framebuffer::text_width("End", small, true);
        let (bw, bh) = (tw + d.bar, rh * 3 / 5);
        let (bx, by) = (x0 + cw - pad - bw, y + (rh - bh) / 2);
        aa_round(bx, by, bw, bh, bh / 2, IOS_FILL, CELL_BG);
        framebuffer::with_console(|c| c.draw_text_sized(bx + (bw - tw) / 2, by + (bh - small.val()) / 2, "End", IOS_RED, IOS_FILL, small, true));
        // The whole right part of the row answers, so it is easy to hit.
        Rect { x: bx - pad, y, w: bw + 2 * pad, h: rh }
    };
    let gap = d.bar * 2 / 3;

    // Open apps (the ones with a dot in the dock).
    let apps: Vec<usize> = (0..TILES.len()).filter(|&i| is_open(i)).collect();
    // "End All" on the heading's line: every other app and every Windows program.
    let others = apps.iter().filter(|&&i| Some(i) != current_tile()).count() + crate::user::list().len();
    if others > 0 {
        let t = "End All";
        let tw = framebuffer::text_width(t, small, true);
        let (bw, bh) = (tw + d.bar, small.val() + d.bar / 3);
        let (bx, by) = (x0 + cw - pad - bw, y.saturating_sub(bh / 4));
        aa_round(bx, by, bw, bh, bh / 2, IOS_RED, bgc);
        framebuffer::with_console(|c| c.draw_text_sized(bx + (bw - tw) / 2, by + (bh - small.val()) / 2, t, colors::TEXT, IOS_RED, small, true));
        d.app_hits.push((Rect { x: bx - pad / 2, y: by.saturating_sub(pad / 2), w: bw + pad, h: bh + pad }, Target::EndAll));
    }
    header(&mut y, "OPEN APPS");
    // The list shrinks to fit as more apps are open: first shorter rows, then two or
    // three columns, so the sections below always keep their room.
    let n = apps.len().max(1);
    let head = small.val() + d.bar / 4;
    let progs_rows = crate::user::list().len().clamp(1, 6);
    let below = head + progs_rows * rh + gap + head + 4 * rh;
    let budget = bottom.saturating_sub(y + gap + below).max(rh);
    let min_h = d.bar * 3 / 4;
    let mut cols = 1;
    let mut arh = rh;
    for c in 1..=3usize {
        cols = c;
        let per = (n + c - 1) / c;
        arh = (budget / per).min(rh);
        if arh >= min_h {
            break;
        }
    }
    let arh = arh.max(min_h);
    let per = (n + cols - 1) / cols;
    let colw = cw / cols;
    aa_round(x0, y, cw, arh * per, d.bar / 3, CELL_BG, bgc);
    for k in 1..per {
        for c in 0..cols {
            framebuffer::with_console(|con| con.fill_rect(x0 + c * colw + pad, y + k * arh, colw - pad, 1, Color(0x33, 0x37, 0x42)));
        }
    }
    for c in 1..cols {
        framebuffer::with_console(|con| con.fill_rect(x0 + c * colw, y + arh / 6, 1, arh * per - arh / 3, Color(0x33, 0x37, 0x42)));
    }
    let tsize = if arh >= rh * 4 / 5 && cols == 1 { big } else { small };
    let atext = |x: usize, y: usize, t: &str, fg: Color, size: RasterHeight| {
        framebuffer::with_console(|c| c.draw_text_sized(x, y + arh.saturating_sub(size.val()) / 2, t, fg, CELL_BG, size, false));
    };
    if apps.is_empty() {
        atext(x0 + pad, y, "No apps open", colors::DIM, big);
    }
    let isz = arh * 2 / 3;
    for (k, &i) in apps.iter().enumerate() {
        let (c, r) = (k / per, k % per);
        let cx = x0 + c * colw;
        let ry = y + r * arh;
        draw_icon_on(cx + pad, ry + (arh - isz) / 2, isz, i, false, None, Some(CELL_BG));
        // The End pill, sized to the row.
        let tw = framebuffer::text_width("End", small, true);
        let (bw, bh) = (tw + d.bar * 2 / 3, (arh * 3 / 5).max(small.val() + 6));
        let (bx, by) = (cx + colw - pad - bw, ry + arh.saturating_sub(bh) / 2);
        aa_round(bx, by, bw, bh, bh / 2, IOS_FILL, CELL_BG);
        framebuffer::with_console(|con| con.draw_text_sized(bx + (bw - tw) / 2, by + bh.saturating_sub(small.val()) / 2, "End", IOS_RED, IOS_FILL, small, true));
        d.app_hits.push((Rect { x: bx - pad / 2, y: ry, w: bw + pad / 2 + (cx + colw - bx - bw), h: arh }, Target::EndApp(i as u8)));
        // Title, cut to the room left of the pill.
        let tx = cx + pad + isz + pad / 2;
        let room = bx.saturating_sub(tx + pad / 2);
        let on = front_tile() == Some(i);
        let mut title = String::from(TILES[i].title);
        while title.len() > 1 && framebuffer::text_width(&title, tsize, false) > room {
            title.pop();
        }
        atext(tx, ry, &title, if on { accent() } else { colors::TEXT }, tsize);
        if on && cols == 1 {
            let w = framebuffer::text_width(&title, tsize, false);
            if tx + w + pad + framebuffer::text_width("on screen", small, false) < bx {
                atext(tx + w + pad / 2, ry, "on screen", colors::DIM, small);
            }
        }
    }
    y += per * arh + gap;

    // Windows programs (started from the terminal with `run`).
    if y + rh < bottom {
        header(&mut y, "WINDOWS PROGRAMS");
        let progs = crate::user::list();
        let rows = progs.len().clamp(1, 6);
        cell(y, rows);
        if progs.is_empty() {
            text(x0 + pad, y, "No programs running", colors::DIM, big, false);
        }
        for (k, (pid, name)) in progs.iter().take(rows).enumerate() {
            let ry = y + k * rh;
            text(x0 + pad, ry, name, colors::TEXT, big, false);
            let r = end_button(ry);
            let label = format!("process {pid}");
            let w = framebuffer::text_width(&label, small, false);
            framebuffer::with_console(|c| c.draw_text_sized(r.x - w, ry + (rh - small.val()) / 2, &label, colors::DIM, CELL_BG, small, false));
            d.app_hits.push((r, Target::EndPid(*pid)));
        }
        y += rows * rh + gap;
    }

    // How busy the Surface is.
    if y + rh < bottom {
        header(&mut y, "SYSTEM");
        cell(y, 4);
        // CPU: one bar per core.
        let cpus = cpu_use();
        text(x0 + pad, y, "CPU", colors::TEXT, big, false);
        let avg = cpus.iter().sum::<u32>() / cpus.len().max(1) as u32;
        let lx = right_text(y, &format!("{avg}%"), colors::DIM);
        let bars_x = x0 + pad + framebuffer::text_width("Memory", big, false) + pad;
        let bw = lx.saturating_sub(bars_x + pad);
        let n = cpus.len().max(1);
        let each = bw / n;
        let bh = (rh / 7).max(4);
        for (k, p) in cpus.iter().enumerate() {
            let bx = bars_x + k * each;
            let by = y + (rh - bh) / 2;
            let w = each.saturating_sub(pad / 2);
            aa_round(bx, by, w, bh, bh / 2, IOS_FILL, CELL_BG);
            let fw = (w * (*p as usize).min(100) / 100).max(bh);
            let col = if *p > 80 { IOS_RED } else { IOS_GREEN };
            aa_round(bx, by, fw, bh, bh / 2, col, IOS_FILL);
        }
        // Memory.
        let (managed, used) = x86_64::instructions::interrupts::without_interrupts(|| {
            let f = crate::memory::frames::FRAMES.lock();
            (f.managed, f.allocated)
        });
        let used = crate::memory::heap::in_use(used);
        let ry = y + rh;
        text(x0 + pad, ry, "Memory", colors::TEXT, big, false);
        let lx = right_text(ry, &format!("{} of {} MiB", used >> 20, managed >> 20), colors::DIM);
        let mw = lx.saturating_sub(bars_x + pad);
        let by = ry + (rh - bh) / 2;
        aa_round(bars_x, by, mw, bh, bh / 2, IOS_FILL, CELL_BG);
        if managed > 0 {
            let fw = ((mw as u64 * used / managed) as usize).max(bh);
            aa_round(bars_x, by, fw, bh, bh / 2, accent(), IOS_FILL);
        }
        // Uptime and battery.
        let s = time::uptime_ms() / 1000;
        let up = if s >= 3600 { format!("{} h {} min", s / 3600, s / 60 % 60) } else { format!("{} min {} s", s / 60, s % 60) };
        text(x0 + pad, y + 2 * rh, "Up for", colors::TEXT, big, false);
        right_text(y + 2 * rh, &up, colors::DIM);
        text(x0 + pad, y + 3 * rh, "Battery", colors::TEXT, big, false);
        let b = match crate::battery::state() {
            Some(b) => format!("{}%{}", b.percent, if b.ac { ", charging" } else { "" }),
            None => String::from("not found"),
        };
        right_text(y + 3 * rh, &b, colors::DIM);
    }
    framebuffer::with_console(|c| {
        c.set_hidden(was);
        c.show_rect(a.x, a.y, a.w, a.h);
    });
}

/// Screen brightness (percent) for the light in the room (thousandths of a lux). Between two
/// points of the curve it goes evenly, so a little more light is a little more brightness.
fn auto_level(milli_lux: i64) -> u32 {
    const CURVE: [(i64, i64); 11] =
        [(0, 8), (2, 11), (10, 18), (30, 26), (60, 32), (120, 40), (300, 53), (700, 66), (1500, 79), (4000, 92), (10_000, 100)];
    let l = milli_lux.max(0);
    CURVE
        .windows(2)
        .find(|w| l < w[1].0 * 1000)
        .map_or(100, |w| {
            let ((l0, p0), (l1, p1)) = (w[0], w[1]);
            (p0 + (p1 - p0) * (l - l0 * 1000) / ((l1 - l0) * 1000)) as u32
        })
}

/// Automatic brightness, four times a second: follow the light evenly, but leave the screen
/// alone for changes too small to matter (a hand passing, a flickering lamp).
fn auto_bright_step() {
    /// The light averaged over about a second (milli-lux, -1: not known yet).
    static LIGHT: AtomicI64 = AtomicI64::new(-1);
    static CHANGING: AtomicBool = AtomicBool::new(false);
    if !AUTO_BRIGHT.load(Ordering::Relaxed) || crate::idle::dimmed() {
        LIGHT.store(-1, Ordering::Relaxed);
        CHANGING.store(false, Ordering::Relaxed);
        return;
    }
    let Some(seen) = crate::ish::values(0x41).and_then(|v| v.first().copied()) else { return };
    let was = LIGHT.load(Ordering::Relaxed);
    let light = if was < 0 { seen } else { was + (seen - was) / 4 };
    LIGHT.store(light, Ordering::Relaxed);
    let mut target = auto_level(light) as i64;
    if crate::idle::low_power() {
        target = target.min(40);
    }
    let Some(now) = power::brightness().map(i64::from) else { return };
    let away = target - now;
    if !CHANGING.load(Ordering::Relaxed) {
        // Just switched on: go there at once, however little it is.
        if was >= 0 && away.abs() < (now / 8).max(3) || away == 0 {
            return;
        }
        CHANGING.store(true, Ordering::Relaxed);
        crate::println!("auto brightness: {} lux, {now}% to {target}%", light / 1000);
    }
    if away == 0 {
        CHANGING.store(false, Ordering::Relaxed);
        return;
    }
    let mut g = DESK.lock();
    let Some(d) = g.as_mut() else { return };
    // The finger took over meanwhile.
    if !AUTO_BRIGHT.load(Ordering::Relaxed) || d.pressed.iter().any(|p| p.is_some()) {
        return;
    }
    power::set_brightness((now + away / 6 + away.signum()) as u32);
    if d.panel.is_some() && d.menu == MENU_CC {
        cc_show_slider(d);
    }
}

// ---- rotation ----

/// Turn the screen (quarter turns clockwise) and lay everything out again.
pub fn rotate(rot: u8) {
    if framebuffer::with_console(|c| c.rotation()) == Some(rot % 4) {
        return;
    }
    if framebuffer::with_console(|c| c.set_rotation(rot)) != Some(true) {
        return;
    }
    ui::relayout();
    let Some((w, h)) = framebuffer::with_console(|c| (c.width(), c.height())) else { return };
    if let Some(d) = DESK.lock().as_mut() {
        let (_, dock_h) = bar_sizes(d.top / 2, h);
        floating::clear();
        d.dock_h = dock_h;
        d.w = w;
        d.sw = w;
        d.h = h - dock_h;
        d.sh = h;
        WALL_H.store(h, Ordering::Relaxed);
        framebuffer::with_console(|c| c.reserve_dock(dock_h));
        drop_menu(d);
        d.pressed = [None; 16];
        d.owner = [false; 16];
    }
    if STARTED.load(Ordering::Relaxed) {
        let v = view();
        if v == View::Terminal {
            if let Some(d) = DESK.lock().as_mut() {
                draw_bar(d);
            }
        } else {
            let msg = DESK.lock().as_ref().map(|d| d.lock_msg.clone()).unwrap_or_default();
            show_inner(v, true);
            if v == View::Lock {
                set_lock_msg(&msg);
            }
        }
    }
    crate::wallpaper::turned();
    // Turning leaves the GPU's tear-free frames (they are upright only): back upright,
    // they come back if they were on.
    if rot % 4 == 0 {
        let r = crate::gpu::frames_resume();
        if !r.is_empty() {
            crate::serial_log!("{r}");
        }
    }
}

/// Which way up the device is, from gravity (x, y in milli-g), as a rotation; None
/// when it lies flat or is in between. The sign convention is checked on the Surface
/// with `rotate` (it prints the readings).
fn rotation_for(x: i64, y: i64) -> Option<u8> {
    const T: i64 = 600;
    if y < -T && y.abs() > x.abs() * 2 {
        Some(0)
    } else if x > T && x.abs() > y.abs() * 2 {
        Some(1)
    } else if y > T && y.abs() > x.abs() * 2 {
        Some(2)
    } else if x < -T && x.abs() > y.abs() * 2 {
        Some(3)
    } else {
        None
    }
}

/// The `rotate` command: rotate 0|90|180|270 | auto | off.
pub fn rotate_command(arg: Option<&str>) {
    let accel = crate::ish::values(0x73);
    match arg {
        Some("auto") => {
            AUTO_ROTATE.store(true, Ordering::Relaxed);
            if !crate::ish::running() {
                crate::sched::spawn(crate::ish::switch_on);
            }
            crate::println!("auto-rotate on");
        }
        Some("off") => {
            AUTO_ROTATE.store(false, Ordering::Relaxed);
            crate::println!("auto-rotate off");
        }
        Some(a) => match a.parse::<u32>() {
            Ok(deg @ (0 | 90 | 180 | 270)) => {
                AUTO_ROTATE.store(false, Ordering::Relaxed);
                rotate((deg / 90) as u8);
            }
            _ => crate::println!("rotate 0|90|180|270 | auto | off"),
        },
        None => {
            let rot = framebuffer::with_console(|c| c.rotation()).unwrap_or(0);
            crate::println!(
                "screen turned {} degrees, auto-rotate {}; accelerometer (milli-g) {:?} -> {:?}",
                rot as u32 * 90,
                if AUTO_ROTATE.load(Ordering::Relaxed) { "on" } else { "off" },
                accel,
                accel.as_ref().and_then(|v| (v.len() >= 2).then(|| rotation_for(v[0], v[1]))).flatten().map(|r| r as u32 * 90)
            );
            return;
        }
    }
    save_settings();
}

// ---- touch ----

/// Called for every touch or pointer event before the keyboard sees it. Returns true
/// if the desktop took it.
/// Finger lifts on their way in (waiting for the desktop's lock). A finger already
/// lifted is never a long press, however late a slow frame looks at its timer.
static LIFTS_WAITING: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// When each finger's last event came (uptime ms), before it waited for that lock.
static CAME_AT: [core::sync::atomic::AtomicU64; 32] = [const { core::sync::atomic::AtomicU64::new(0) }; 32];

struct LiftGuard(bool);
impl Drop for LiftGuard {
    fn drop(&mut self) {
        if self.0 {
            LIFTS_WAITING.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

pub fn touch(event: TouchEvent) -> bool {
    if !STARTED.load(Ordering::Relaxed) {
        return false;
    }
    let (TouchEvent::Down { slot, .. } | TouchEvent::Move { slot, .. } | TouchEvent::Up { slot }) = event;
    CAME_AT[slot % 32].store(time::uptime_ms(), Ordering::Relaxed);
    let lift = matches!(event, TouchEvent::Up { .. });
    if lift {
        LIFTS_WAITING.fetch_add(1, Ordering::SeqCst);
    }
    let _lift = LiftGuard(lift);
    // The magnifier over text (it only watches: the touch goes on as usual).
    match event {
        TouchEvent::Down { slot, x, y } => {
            let text = matches!(view(), View::Editor | View::Terminal) && DESK.lock().as_ref().is_some_and(|d| d.win.contains(x, y) && (y as usize) >= d.win.y + d.tb);
            crate::loupe::down(slot, x, y, text);
        }
        TouchEvent::Move { slot, x, y } => crate::loupe::moved(slot, x, y),
        TouchEvent::Up { slot } => crate::loupe::up(slot),
    }
    // The finger dragging a window: if the desktop is busy (an app or the clock
    // drawing), the move goes straight to the drag loop instead of waiting, so the
    // touch reader never stalls behind a redraw.
    if let TouchEvent::Move { slot, x, y } = event
        && DRAG_ON.load(Ordering::Acquire)
        && DRAG_SLOT.load(Ordering::Relaxed) == slot as u8
        && crate::gesture::fingers_down() <= 1
        && DESK.try_lock().is_none()
    {
        DRAG_FAST.fetch_add(1, Ordering::Relaxed);
        drag_move(x, y);
        return true;
    }
    if shotedit::touch(event) || show_touch(event) {
        return true;
    }
    if editpill::touch(event) {
        return true;
    }
    if permission_holds(event) {
        return true;
    }
    if pip::touch(event) {
        return true;
    }
    if let Some(taken) = gesture(event) {
        return taken;
    }
    let mut next_view = None;
    {
        let mut g = DESK.lock();
        let Some(d) = g.as_mut() else { return false };
        match event {
            TouchEvent::Down { slot, x, y } => {
                // An open menu takes the touch, or closes on a touch elsewhere (a touch
                // on another menu title switches to that menu, like macOS).
                if let Some(p) = d.panel {
                    let on_title = d.bar_hits.iter().any(|(r, t)| r.contains(x, y) && menu_of(*t).is_some());
                    if !p.contains(x, y) && !on_title && !levels::near_pill(d, x, y) {
                        if d.menu == MENU_BANNER || d.menu == MENU_LEVEL {
                            // A banner doesn't hold up the screen: it goes, and the
                            // touch carries on to what is under the finger.
                            close_menu(d);
                        } else {
                            d.owner[slot] = true;
                            d.pressed[slot] = None;
                            close_menu(d);
                            return true;
                        }
                    }
                }
                // Full screen: a finger at the top edge brings the menu bar and the
                // title bar down; a touch below them sends them away again.
                if floating::full() && d.panel.is_none() {
                    // The whole bar height (was half): the panel's heights come in
                    // ~8 mm steps, and a thumb starting a little low missed it.
                    if !floating::revealed() && (y as usize) < d.top && !videoapp::locked() {
                        floating::reveal(d);
                        d.owner[slot] = true;
                        d.pressed[slot] = None;
                        return true;
                    }
                    if floating::revealed() {
                        // Half a bar of grace below the title bar: the panel's rows come
                        // in ~8 mm steps, and a thumb on the close button could read
                        // just under it and send the bars away.
                        if (y as usize) >= d.top + d.tb + d.tb / 2 {
                            floating::hide(d);
                        } else {
                            floating::touched();
                            // The app may have redrawn since the bars came down, taking
                            // the window buttons' tap areas with it (they showed but did
                            // nothing): draw the title bar again first.
                            if !d.app_hits.iter().any(|(_, t)| *t == Target::WinClose) {
                                crate::println!("full screen: title bar buttons were lost, drawn again");
                                floating::draw_title(d);
                            }
                            if !d.bar_hits.iter().any(|(_, t)| *t == Target::Home) {
                                crate::println!("full screen: menu bar buttons were lost, drawn again");
                                draw_menu_bar(d);
                            }
                        }
                    }
                }
                let bars = floating::bar_shown();
                // The dock strip belongs to the keyboard while it covers the dock.
                let on_dock = (y as usize) >= d.h && !crate::ui::keyboard_shown() && !floating::full() && !maxed_now();
                let in_bar = ((y as usize) < d.top && bars) || on_dock || d.panel.is_some();
                let in_title = if floating::full() {
                    floating::revealed() && (y as usize) >= d.top && (y as usize) < d.top + d.tb + d.tb / 2
                } else {
                    d.frame.contains(x, y) && (y as usize) < d.frame.y + d.tb
                };
                // The Terminal (and its keyboard) take touches inside its window only.
                let on_edge = d.app_hits.iter().any(|(r, t)| matches!(t, Target::WinResize(_)) && r.contains(x, y));
                if !in_bar && !in_title && !on_edge && view() == View::Terminal && (d.win.contains(x, y) || !STARTED.load(Ordering::Relaxed)) {
                    d.owner[slot] = false;
                    return false;
                }
                d.owner[slot] = true;
                let hits = if in_bar { &d.bar_hits } else { &d.app_hits };
                // A menu over the dock (Control Centre) takes the touch, not the dock below.
                let in_panel = d.panel.is_some_and(|p| p.contains(x, y));
                // A list's own area only takes the touch when nothing else is there.
                // On the title bar only its own buttons count: a full-screen app's
                // toolbar lies under the slid-down bar, and the touch went to it
                // instead of the close or green button.
                let title_only = |t: &Target| !in_title || in_bar || matches!(t, Target::WinClose | Target::WinMin | Target::WinZoom | Target::WinDrag | Target::WinResize(_)) || (*t == Target::WinApp && !floating::full());
                let mut t = hits
                    .iter()
                    .filter(|(r, t)| r.contains(x, y) && title_only(t) && (!in_panel || in_menu(t)))
                    .min_by_key(|(_, t)| scrolllist::is_area(t))
                    .map(|(_, t)| *t);
                if t.is_none() && in_title && !in_bar {
                    // Just under the bar (the grace strip): the button above the finger.
                    t = hits
                        .iter()
                        .filter(|(r, t)| title_only(t) && (r.x as i32..(r.x + r.w) as i32).contains(&x))
                        .map(|(_, t)| *t)
                        .next();
                }
                if t.is_none() && y < TOUCH_COARSE_BAND && !in_panel {
                    t = nearest_hit(hits, x, y);
                }
                // Elsewhere a finger (not the mouse) that hits nothing takes the
                // button just above or below within a few mm.
                if t.is_none() && !in_panel && slot != ui::POINTER_SLOT {
                    t = nearest_hit(hits, x, y).and_then(|n| {
                        let (r, _) = hits.iter().find(|(_, h)| *h == n)?;
                        let dist = if y < r.y as i32 { r.y as i32 - y } else { y - (r.y + r.h) as i32 + 1 };
                        (dist <= TOUCH_SNAP_REACH && !scrolllist::is_area(&n)).then_some(n)
                    });
                }
                // In a menu, a touch between items (or just past one) takes the nearest
                // item within a few mm: such touches used to do nothing.
                if t.is_none() && in_panel {
                    t = nearest_panel_item(&d.bar_hits, x, y, (d.bar / 2) as i32);
                }
                if levels::near_pill(d, x, y) {
                    levels::cc_forget(slot);
                    t = Some(Target::Level(levels::PILL));
                } else if in_panel && d.menu == MENU_CC {
                    t = levels::cc_down(d, slot, x, y, t);
                } else {
                    levels::cc_forget(slot);
                }
                *FOLDER_DRAG.lock() = (in_panel && (d.menu as usize) < FOLDERS.len() && FOLDER_GRID.lock().0.contains(x, y)).then_some((slot, y, FOLDER_SCROLL.load(Ordering::Relaxed), false));
                // Outside the front window: a window floating behind it.
                if t.is_none() && !in_bar && !in_panel && (view() == View::Home || (windowed(view()) && !d.frame.contains(x, y))) {
                    t = floating::hit(x, y).map(|i| Target::Raise(i as u8));
                    if t.is_none() {
                        t = deskicons::hit(x, y).map(Target::DeskIcon);
                    }
                }
                // Two fingers on a film or a photo zoom it, also where one of them lands beside it.
                // (Or on Files' folder: its icons.)
                let film = match view() {
                    View::Gallery => galleryapp::WIN.target(),
                    View::Files => filesapp::WIN.target(),
                    _ => videoapp::WIN.target(),
                };
                if matches!(view(), View::Video | View::Gallery | View::Files) && !in_panel && (0..d.pressed.len()).any(|s| s != slot && d.pressed[s] == Some(film)) {
                    t = Some(film);
                }
                if t.is_none() && d.panel.is_some() && (d.menu == MENU_SWITCHER || d.menu == MENU_SPOTLIGHT) {
                    // A tap between the cards closes the switcher.
                    d.pressed[slot] = None;
                    close_menu(d);
                    return true;
                }
                // Every finger on a list may become a scroll (or grabs its bar).
                scrolllist::down(d, slot, x, y, t, !in_bar && !in_panel);
                d.pressed[slot] = t;
                if let Some(m) = t.and_then(menu_of) {
                    // Menus open as the finger lands; a second touch on the open
                    // menu's title closes it when the finger lifts.
                    let open = d.panel.is_some() && d.menu == m;
                    d.menu_toggle[slot] = open;
                    MENU_BY_FINGER[slot & 15].store(!open && slot != ui::POINTER_SLOT, Ordering::Relaxed);
                    if !open {
                        d.menu = m;
                        FOLDER_SCROLL.store(0, Ordering::Relaxed);
                        draw_panel(d);
                    }
                    draw_menu_bar(d);
                    return true;
                }
                match t {
                    Some(Target::Tile(i)) => draw_tile(d, i, true),
                    // Control Centre's sliders wait for the finger to move, or lift.
                    Some(Target::CcSlider | Target::Level(levels::CC_VOLUME)) => {}
                    Some(Target::Level(k)) => levels::touch(d, k, x, false),
                    Some(Target::Home | Target::Keyboard | Target::LockNow | Target::Panel | Target::Menu(_) | Target::Wifi | Target::Battery | Target::Search | Target::NoteDot) => draw_menu_bar(d),
                    Some(Target::Dock(_)) => {
                        d.dock_finger[slot] = true;
                        d.pressed[slot] = dock_magnify(d, x, false).map(Target::Dock);
                    }
                    Some(Target::PanelItem(n)) => {
                        let at = time::uptime_ms();
                        *ROW_DOWN.lock() = (at, n);
                        draw_panel(d);
                        if d.menu == MENU_CC && n == musicapp::CC_SEEK {
                            musicapp::seek(d, x, false);
                        }
                        if (d.menu as usize) < FOLDERS.len() {
                            folder_hold_soon(slot, at, n, d.menu);
                        }
                    }
                    Some(Target::WinClose | Target::WinMin | Target::WinZoom) => floating::draw_title(d),
                    Some(Target::WinResize(edges)) => resize_start(d, edges, x, y),
                    // Maximised: the bar doesn't drag (a double tap restores it).
                    Some(Target::WinDrag) => {
                        TITLE_DOWN[0].store(TITLE_DOWN[1].load(Ordering::Relaxed), Ordering::Relaxed);
                        TITLE_DOWN[1].store(time::uptime_ms(), Ordering::Relaxed);
                        // The drag starts on the first movement: a tap (or the first of
                        // a double tap) costs nothing.
                        *TITLE_AT.lock() = (x, y);
                        *TITLE_LAST.lock() = (x, y);
                    }
                    Some(Target::Cam(c)) => camapp::down(d, c, slot, x, y),
                    Some(Target::WinApp) => winapp::touch(d, slot, x, y, 0),
                    Some(Target::Prog(k)) => progwin::ALL[k as usize].touch(d, slot, x, y, 0),
                    Some(Target::DeskIcon(k)) => deskicons::down(d, slot, k, x, y),
                    _ => {}
                }
                if t.is_none() && !in_bar && view() == View::Home {
                    deskicons::clear_selection(d);
                }
            }
            TouchEvent::Move { slot, x, y } => {
                if !d.owner[slot] {
                    return false;
                }
                if let Some(Target::DeskIcon(k)) = d.pressed[slot] {
                    deskicons::moved(d, slot, k, x, y);
                    return true;
                }
                if d.panel.is_some() && d.menu == MENU_CC {
                    if d.pressed[slot] == Some(Target::PanelItem(musicapp::CC_SEEK)) {
                        musicapp::seek(d, x, false);
                        return true;
                    }
                    if levels::cc_move(d, slot, x, y) {
                        return true;
                    }
                }
                if d.panel.is_some() && d.pressed[slot].is_none_or(|t| menu_of(t).is_some() || matches!(t, Target::PanelItem(_))) {
                    // A finger moving up or down on a folder's programs scrolls them.
                    if folder_scroll_move(d, slot, y) {
                        if d.pressed[slot].take().is_some() {
                            draw_panel(d);
                        }
                        return true;
                    }
                    // Sliding over the bar switches menus; over a menu, the item under
                    // the finger lights up (and runs when it lifts).
                    let mut t = d.bar_hits.iter().find(|(r, t)| r.contains(x, y) && (menu_of(*t).is_some() || matches!(t, Target::PanelItem(_)))).map(|(_, t)| *t);
                    // A finger wobbling off its item (into a gap, or a few px past
                    // the edge) keeps it: that dropped taps.
                    if t.is_none() && matches!(d.pressed[slot], Some(Target::PanelItem(_))) && d.panel.is_some_and(|p| p.contains(x, y)) {
                        let near = nearest_panel_item(&d.bar_hits, x, y, (d.bar / 2) as i32);
                        if near.is_none() || near == d.pressed[slot] {
                            t = d.pressed[slot];
                        } else {
                            t = near;
                        }
                    }
                    if t != d.pressed[slot] {
                        let was = d.pressed[slot];
                        d.pressed[slot] = t;
                        match t.and_then(menu_of) {
                            Some(m) if m != d.menu => {
                                d.menu_toggle[slot] = false;
                                d.menu = m;
                                FOLDER_SCROLL.store(0, Ordering::Relaxed);
                                draw_panel(d);
                                draw_menu_bar(d);
                            }
                            _ => {
                                if matches!(t, Some(Target::PanelItem(_))) || matches!(was, Some(Target::PanelItem(_))) {
                                    draw_panel(d);
                                }
                                if t.and_then(menu_of).is_some() || was.and_then(menu_of).is_some() {
                                    d.menu_toggle[slot] = false;
                                    draw_menu_bar(d);
                                }
                            }
                        }
                    }
                    return true;
                }
                if d.dock_finger[slot] && crate::ui::keyboard_shown() {
                    d.dock_finger[slot] = false;
                    d.pressed[slot] = None;
                }
                if d.dock_finger[slot] && d.panel.is_none() && d.pressed[slot].is_none_or(|t| matches!(t, Target::Dock(_))) {
                    // Sliding along the dock: icons grow under the finger; sliding well
                    // up off it shrinks them, and coming back zooms again.
                    let zone_y = d.mag.as_ref().map_or(d.h, |m| m.zone.y) as i32;
                    if y < zone_y {
                        if d.pressed[slot].is_some() || d.mag.as_ref().is_some_and(|m| m.active) {
                            d.pressed[slot] = None;
                            dock_unmagnify(d);
                        }
                    } else {
                        d.pressed[slot] = dock_magnify(d, x, false).map(Target::Dock);
                    }
                    return true;
                }
                if scrolllist::moved(d, slot, y).is_some() {
                    // The finger scrolls a list (drawn on its own thread): its lift
                    // taps nothing.
                    d.pressed[slot] = Some(Target::Scroll(scrolllist::SCROLLING));
                    return true;
                }
                // A row of choices (segmented control: Front/Infrared/Back, Off/3 s/10 s,
                // Allow/Block...): sliding the finger along it picks the one under it;
                // it acts when the finger lifts.
                if let Some(t) = d.pressed[slot] {
                    if let Some(n) = segment_under(&d.app_hits, t, x, y) {
                        d.pressed[slot] = Some(n);
                        if let Target::Cam(c) = n {
                            camapp::preview_choice(d, c);
                        }
                        return true;
                    }
                }
                match d.pressed[slot] {
                    Some(Target::SplitDivider) => split_divider_move(d, x),
                    Some(Target::WinResize(_)) => resize_move(d, x, y),
                    Some(Target::Level(k)) if k != levels::CC_VOLUME => levels::touch(d, k, x, false),
                    Some(Target::WinDrag) => {
                        if floating::full() {
                            *TITLE_LAST.lock() = (x, y);
                            return true;
                        }
                        if DRAG.lock().is_none() && d.frame.w != d.w {
                            let (x0, y0) = *TITLE_AT.lock();
                            if (x - x0).abs() + (y - y0).abs() < 6 {
                                return true;
                            }
                            drag_start(d, x0, y0);
                        }
                        DRAG_SLOT.store(slot as u8, Ordering::Relaxed);
                        drag_move(x, y)
                    }
                    Some(Target::Cam(c)) => camapp::moved(d, c, slot, x, y),
                    Some(Target::WinApp) => winapp::touch(d, slot, x, y, 1),
                    Some(Target::Prog(k)) => progwin::ALL[k as usize].touch(d, slot, x, y, 1),
                    Some(Target::Tile(i)) if !d.tiles[i].contains(x, y) => {
                        d.pressed[slot] = None;
                        draw_tile(d, i, false);
                    }
                    _ => {}
                }
            }
            TouchEvent::Up { slot } => {
                d.dock_finger[slot] = false;
                if !d.owner[slot] {
                    return false;
                }
                d.owner[slot] = false;
                if d.mag.as_ref().is_some_and(|m| !m.hover) {
                    dock_unmagnify(d);
                }
                if MENU_BY_FINGER[slot & 15].swap(false, Ordering::Relaxed) && matches!(d.pressed[slot], Some(Target::PanelItem(_))) {
                    d.pressed[slot] = None;
                    draw_panel(d);
                    draw_menu_bar(d);
                    return true;
                }
                if TAP_MOVED[slot & 15].load(Ordering::Relaxed)
                    && matches!(d.pressed[slot], Some(Target::Search | Target::NoteDot | Target::Wifi | Target::Battery | Target::Panel | Target::Home | Target::LockNow))
                {
                    d.pressed[slot] = None;
                    draw_menu_bar(d);
                    return true;
                }
                if scrolllist::up(slot) {
                    // It scrolled a list (or held its bar): no tap.
                    d.pressed[slot] = None;
                    return true;
                }
                match d.pressed[slot].take() {
                    Some(Target::Keyboard) => {
                        drop(g);
                        ui::toggle_keyboard();
                        if let Some(d) = DESK.lock().as_mut() {
                            draw_bar(d);
                        }
                        return true;
                    }
                    Some(Target::Tile(i)) => {
                        draw_tile(d, i, false);
                        let mut none = None;
                        next_view = run_action(TILES[i].action, i as u8, &mut none);
                    }
                    Some(Target::NoteDot) => {
                        if d.panel.is_some() && d.menu == MENU_NOTES {
                            close_menu(d);
                        } else {
                            d.panel_armed = None;
                            d.menu = MENU_NOTES;
                            draw_panel(d);
                        }
                        draw_menu_bar(d);
                        return true;
                    }
                    Some(Target::Search) => {
                        draw_menu_bar(d);
                        if d.panel.is_some() && d.menu == MENU_SPOTLIGHT {
                            close_menu(d);
                        } else {
                            QUERY.lock().clear();
                            crate::files::index_start(spotlight_refresh);
                            crate::println!("spotlight: opened by the search button (slot {slot}, at {:?}, full screen {}, bars shown {})", d.g_last[slot & 15], floating::full(), floating::revealed());
                            d.panel_armed = None;
                            d.menu = MENU_SPOTLIGHT;
                            draw_panel(d);
                        }
                        return true;
                    }
                    Some(Target::Wifi) => {
                        let mut none = None;
                        next_view = run_action(TILES[3].action, 3, &mut none);
                        if next_view.is_none() {
                            draw_menu_bar(d);
                        }
                    }
                    Some(Target::Menu(_) | Target::Panel | Target::Home | Target::Battery) => {
                        // Opened on touch-down; lifting on the open menu's title again closes it.
                        if d.menu_toggle[slot] && d.panel.is_some() {
                            close_menu(d);
                            return true;
                        }
                        draw_menu_bar(d);
                    }
                    Some(Target::Dock(i)) => {
                        dock_unmagnify(d);
                        let mut none = None;
                        // The app already on screen: tapping its icon minimises it (Windows).
                        next_view = if i as usize >= deskicons::DOCK_FOLDER {
                            deskicons::open_dock_folder(i as usize - deskicons::DOCK_FOLDER)
                        } else if i > 0 && front_tile() == Some(i as usize) && split_other(i as usize).is_none() {
                            Some(View::Home)
                        } else {
                            if i as usize == winapp::TILE {
                                winapp::pick_other();
                            }
                            run_action(TILES[i as usize].action, i, &mut none)
                        };
                        if next_view.is_none() {
                            draw_dock(d);
                        }
                    }
                    Some(Target::PanelItem(n)) if d.menu == MENU_GO && n < 2 && !appmenu::menus(view()).is_empty() => {
                        // Control Panel / Applications from GO!: their app list instead.
                        swap_menu(d, n);
                        return true;
                    }
                    Some(Target::PanelItem(n)) if d.menu == MENU_CONFIRM && asking_permission() => {
                        answer_pick(d, n.min(2));
                        return true;
                    }
                    Some(Target::PanelItem(n)) if d.menu == MENU_CONFIRM => {
                        answer(d, n == 1);
                        return true;
                    }
                    Some(Target::PanelItem(n)) if d.menu == MENU_SIGNIN => {
                        close_menu_now(d);
                        if n == 0 {
                            crate::sched::spawn(|| {
                                settings::open_attempts();
                                open_settings("account");
                            });
                        } else {
                            crate::photos::delete_attempts(None);
                        }
                        return true;
                    }
                    Some(Target::PanelItem(n)) if d.menu >= MENU_APPBAR && d.menu < MENU_APPBAR + 10 => {
                        let label = list_menu(d.menu).0.get(n as usize).map_or("", |r| r.0);
                        let off = list_menu(d.menu).0.get(n as usize).is_some_and(|r| r.1 == Action::Cancel);
                        if off {
                            return true;
                        }
                        let (m, label) = (d.menu - MENU_APPBAR, String::from(label));
                        close_menu_now(d);
                        let v = view();
                        crate::sched::spawn(move || appmenu::pick(v, m, &label));
                        return true;
                    }
                    Some(Target::PanelItem(n)) if d.menu == MENU_GALLERY => {
                        let label = list_menu(d.menu).0.get(n as usize).map_or("", |r| r.0);
                        close_menu_now(d);
                        let _ = crate::sched::spawn(move || galleryapp::command(label));
                        return true;
                    }
                    Some(Target::PanelItem(n)) if d.menu == MENU_HOMECTX => {
                        let label = list_menu(d.menu).0.get(n as usize).map_or("", |r| r.0);
                        close_menu_now(d);
                        let label = label.split('\t').next().unwrap_or("");
                        if label == "Refresh" {
                            if view() == View::Home {
                                draw_home(d);
                                framebuffer::with_console(|c| c.show_rect(0, d.top, d.w, d.h - d.top));
                            }
                            return true;
                        }
                        let label = String::from(label);
                        let _ = crate::sched::spawn(move || match label.as_str() {
                            "Open Files" => shortcut(crate::xhci::MOD_WIN, 0x08),
                            "Open Terminal" => shortcut(crate::xhci::MOD_WIN, 0x15),
                            "Change Wallpaper" => open_settings("wallpaper"),
                            "Display Settings" => open_settings("display"),
                            _ => open_settings(""),
                        });
                        return true;
                    }
                    Some(Target::PanelItem(n)) if d.menu == MENU_FILECTX && list_menu(d.menu).0.get(n as usize).is_some_and(|r| r.1 == Action::Cancel) => {
                        // A greyed row: nothing to do, the menu stays.
                        return true;
                    }
                    Some(Target::PanelItem(n)) if d.menu == MENU_FILECTX => {
                        close_menu_now(d);
                        filesapp::menu_pick(n);
                        return true;
                    }
                    Some(Target::PanelItem(n)) if d.menu == MENU_DESKICON => {
                        let k = deskicons::MENU_ICON.load(Ordering::Relaxed) as usize;
                        let label = list_menu(d.menu).0.get(n as usize).map_or("", |r| r.0);
                        close_menu_now(d);
                        let (v, dock) = deskicons::menu_pick(k, label);
                        if dock {
                            draw_dock(d);
                        }
                        if v.is_some() {
                            next_view = v;
                        } else {
                            if view() == View::Home {
                                draw_home(d);
                                framebuffer::with_console(|c| c.show_rect(0, d.top, d.w, d.h - d.top));
                            } else {
                                return true;
                            }
                        }
                    }
                    Some(Target::PanelItem(n)) if d.menu == MENU_DOCK || d.menu == MENU_APPCTX => {
                        let app = if d.menu == MENU_DOCK { d.dock_app as usize } else { APPCTX.lock().0 };
                        let label = list_menu(d.menu).0.get(n as usize).map_or("", |r| r.0);
                        if d.menu == MENU_DOCK {
                            crate::println!("dock: {} menu: {label}", dock_title(app));
                        }
                        next_view = app_menu_pick(d, app, label);
                        if next_view.is_none() {
                            close_menu_now(d);
                            draw_dock(d);
                            if label == "Add to Desktop" && view() == View::Home {
                                draw_home(d);
                                framebuffer::with_console(|c| c.show_rect(0, d.top, d.w, d.h - d.top));
                            }
                            return true;
                        }
                        drop_menu(d);
                    }
                    Some(Target::PanelItem(n))
                        if (d.menu as usize) < FOLDERS.len() && (n as usize) >= FOLDERS[d.menu as usize].1.len() && (ROW_PROGRAM..ROW_INSTALL).contains(&n) && {
                            let (at, row) = *ROW_DOWN.lock();
                            row == n && time::uptime_ms().saturating_sub(at) >= LONG_PRESS_MS
                        } =>
                    {
                        // A long press on an installed program: Open, Dock, Desktop, Uninstall.
                        folder_row_menu(d, n);
                        return true;
                    }
                    Some(Target::PanelItem(ROW_SEARCH)) if (d.menu as usize) < FOLDERS.len() => {
                        // The folder's search pill: Spotlight instead.
                        crate::println!("spotlight: opened by a folder menu's search row (slot {slot}, menu {})", d.menu);
                        close_menu_now(d);
                        QUERY.lock().clear();
                        crate::files::index_start(spotlight_refresh);
                        d.panel_armed = None;
                        d.menu = MENU_SPOTLIGHT;
                        draw_panel(d);
                        return true;
                    }
                    Some(Target::PanelItem(n)) if (d.menu as usize) < FOLDERS.len() && (n as usize) >= FOLDERS[d.menu as usize].1.len() => {
                        close_menu(d);
                        match n {
                            ROW_INSTALL => install_a_program(),
                            ROW_MANAGER => {
                                crate::sched::spawn(|| open_settings("apps"));
                            }
                            _ => {
                                if let Some(name) = crate::install::names().get((n.wrapping_sub(ROW_PROGRAM)) as usize) {
                                    run_program(name);
                                }
                            }
                        }
                        return true;
                    }
                    Some(Target::PanelItem(n))
                        if (d.menu as usize) < FOLDERS.len() && {
                            let (at, row) = *ROW_DOWN.lock();
                            row == n && time::uptime_ms().saturating_sub(at) >= LONG_PRESS_MS
                        } =>
                    {
                        // A long press on an app in a menu-bar menu: its menu beside it.
                        folder_row_menu(d, n);
                        return true;
                    }
                    Some(Target::PanelItem(n)) if (d.menu as usize) < FOLDERS.len() => {
                        // An app picked from a menu-bar menu.
                        let app = FOLDERS[d.menu as usize].1[n as usize];
                        let mut none = None;
                        next_view = run_action(TILES[app].action, app as u8, &mut none);
                        if next_view.is_none() {
                            close_menu(d);
                            return true;
                        }
                        drop_menu(d);
                    }
                    Some(Target::PanelItem(k)) if d.menu == MENU_CC && k == CC_LOCK => {
                        drop_menu(d);
                        drop(g);
                        lock_or_set_pin();
                        return true;
                    }
                    Some(Target::PanelItem(k)) if d.menu == MENU_SPOTLIGHT => {
                        next_view = spotlight_action(d, k);
                        if next_view.is_none() {
                            return true;
                        }
                    }
                    Some(Target::PanelItem(k)) if d.menu == MENU_SWITCHER => {
                        next_view = switcher_action(d, k);
                        if next_view.is_none() {
                            return true;
                        }
                    }
                    Some(Target::PanelItem(k)) if d.menu == MENU_BANNER || d.menu == MENU_NOTES => {
                        next_view = note_action(d, k);
                        if next_view.is_none() {
                            return true;
                        }
                    }
                    Some(Target::PanelItem(k)) if d.menu == MENU_BATTERY => {
                        next_view = battery_action(d, k);
                        if next_view.is_none() {
                            return true;
                        }
                    }
                    Some(Target::PanelItem(k)) if d.menu == MENU_CC => {
                        crate::println!("control centre: button {k}{}", levels::cc_finger(slot));
                        next_view = cc_action(d, k);
                        if next_view.is_none() {
                            return true;
                        }
                    }
                    Some(t @ (Target::CcSlider | Target::Level(levels::CC_VOLUME))) => levels::cc_up(d, slot, t),
                    Some(Target::Level(k)) => levels::touch(d, k, 0, true),
                    Some(Target::PanelItem(k)) => {
                        let act = list_menu(d.menu).0[k as usize].1;
                        if act == Action::Lock {
                            drop_menu(d);
                            drop(g);
                            lock_or_set_pin();
                            return true;
                        }
                        let mut armed = d.panel_armed;
                        next_view = run_action(act, k, &mut armed);
                        d.panel_armed = armed;
                        let ended = d.panel_armed.is_none() && matches!(act, Action::Confirm(appmenu::FORCE_QUIT));
                        if ended || next_view.is_some() || matches!(act, Action::Cmd(_) | Action::Cancel) {
                            d.panel_armed = None;
                            if next_view.is_none() {
                                close_menu(d);
                                return true;
                            }
                            drop_menu(d);
                        } else {
                            draw_panel(d);
                        }
                    }
                    Some(Target::WinClose) => {
                        if let Some(i) = current_tile() {
                            *NEXT_ANIM.lock() = Anim::None;
                            // Closing one side of Split View: the other app takes the screen.
                            let other = split_other(i);
                            next_view = quit_app(i);
                            if let Some(o) = other {
                                *SPLIT.lock() = None;
                                let mut none = None;
                                next_view = run_action(TILES[o].action, o as u8, &mut none).or(next_view);
                            } else if let Some(b) = floating::top_tile(Some(i)) {
                                // The window behind comes forward, live (it used to stay a
                                // picture: closing it took two taps).
                                let mut none = None;
                                next_view = run_action(TILES[b].action, b as u8, &mut none).or(next_view);
                            }
                        }
                    }
                    Some(Target::WinMin) => {
                        next_view = minimised().or(Some(View::Home));
                    }
                    Some(Target::Raise(i)) => {
                        let mut none = None;
                        next_view = run_action(TILES[i as usize].action, i, &mut none);
                    }
                    Some(Target::DeskIcon(k)) => {
                        next_view = deskicons::up(d, slot, k);
                    }
                    Some(Target::SplitOther) => {
                        if let Some(o) = current_tile().and_then(split_other) {
                            *NEXT_ANIM.lock() = Anim::None;
                            let mut none = None;
                            next_view = run_action(TILES[o].action, o as u8, &mut none);
                        }
                    }
                    Some(Target::SplitDivider) => {
                        // Snap to a third, a half or two thirds, like an iPad.
                        let w = d.w as i32;
                        let snaps = [w / 3, w / 2, w * 2 / 3];
                        let to = *snaps.iter().min_by_key(|s| (*s - d.split_x).abs()).unwrap();
                        if let Some(sp) = SPLIT.lock().as_mut() {
                            sp.2 = to as usize;
                        }
                        *NEXT_ANIM.lock() = Anim::None;
                        next_view = Some(view());
                    }
                    Some(Target::WinResize(_)) => {
                        if resize_end(d) {
                            *NEXT_ANIM.lock() = Anim::None;
                            next_view = Some(view());
                        }
                    }
                    Some(Target::WinDrag) => {
                        let res = drag_end(d);
                        let ended = res.is_some();
                        let moved = res == Some(true);
                        // Two presses on the bar within 500 ms (not a drag): maximise or
                        // restore, as on Windows. Timed from the presses: grabbing the
                        // window for a drag takes a while on each.
                        let (prev, cur) = (TITLE_DOWN[0].load(Ordering::Relaxed), TITLE_DOWN[1].load(Ordering::Relaxed));
                        // Full screen: the bar dragged down restores the window (as
                        // dragging a maximised window's title does in Windows).
                        let pulled = floating::full() && {
                            let ((_, y0), (_, y1)) = (*TITLE_AT.lock(), *TITLE_LAST.lock());
                            y1 - y0 > d.bar as i32
                        };
                        let double = pulled || (!moved && prev != 0 && cur.saturating_sub(prev) < 500);
                        if moved {
                            TITLE_DOWN[1].store(0, Ordering::Relaxed);
                        }
                        if double && current_tile().and_then(split_other).is_none() {
                            TITLE_DOWN[0].store(0, Ordering::Relaxed);
                            TITLE_DOWN[1].store(0, Ordering::Relaxed);
                            if leave_full() {
                                *NEXT_ANIM.lock() = Anim::None;
                                next_view = Some(view());
                            } else if let Some(i) = current_tile() {
                                MAXED.fetch_xor(1 << i, Ordering::Relaxed);
                                *NEXT_ANIM.lock() = Anim::Zoom(d.frame);
                                next_view = Some(view());
                            }
                        } else if ended && moved {
                            next_view = Some(view());
                        } else if ended {
                            // A tap, not a drag: the window is where it was. No redraw
                            // (it would hold up a second tap past the double-tap time).
                            *NEXT_ANIM.lock() = Anim::None;
                        }
                    }
                    Some(Target::WinZoom) if current_tile().and_then(split_other).is_some() => {
                        // Full screen again: Split View ends.
                        *SPLIT.lock() = None;
                        *NEXT_ANIM.lock() = Anim::None;
                        if let Some(i) = current_tile() {
                            MAXED.fetch_or(1 << i, Ordering::Relaxed);
                        }
                        next_view = Some(view());
                    }
                    Some(Target::WinZoom) if leave_full() => {
                        *NEXT_ANIM.lock() = Anim::None;
                        next_view = Some(view());
                    }
                    Some(Target::WinZoom) => {
                        if let Some(i) = current_tile() {
                            MAXED.fetch_xor(1 << i, Ordering::Relaxed);
                            *NEXT_ANIM.lock() = Anim::Zoom(d.frame);
                            next_view = Some(view());
                        }
                    }
                    // (Files' Install sheet.)
                    Some(Target::Exp(c)) => {
                        if installui::tap(c) {
                            filesapp::draw(d);
                        }
                    }
                    Some(Target::Cam(c)) => camapp::up(d, c, slot),
                    Some(Target::WinApp) => winapp::touch(d, slot, 0, 0, 2),
                    Some(Target::Prog(k)) => progwin::ALL[k as usize].touch(d, slot, 0, 0, 2),
                    Some(Target::Set(c)) => settings::tap(d, c),
                    Some(Target::EndApp(i)) => {
                        next_view = quit_app(i as usize);
                        if next_view.is_none() {
                            draw_activity(d);
                            draw_dock(d);
                        }
                    }
                    Some(Target::EndAll) => {
                        let me = current_tile();
                        for i in 0..TILES.len() {
                            if is_running(i) && Some(i) != me {
                                quit_app(i);
                                THUMBS.lock()[i] = None;
                            }
                        }
                        for (pid, _) in crate::user::list() {
                            crate::user::kill(pid);
                        }
                        crate::sched::sleep_ms(30);
                        draw_activity(d);
                        draw_dock(d);
                    }
                    Some(Target::ActTab(t)) => {
                        activity::set_tab(t);
                        draw_activity(d);
                    }
                    Some(Target::Log(c)) => logapp::tap(d, c),
                    Some(Target::ActSort(k)) => {
                        activity::sort_by(k);
                        draw_activity(d);
                    }
                    // A tap on a list's empty area, or a lift off its bar.
                    Some(Target::Scroll(_)) => {}
                    Some(Target::EndTid(tid)) => {
                        crate::user::kill_thread(tid);
                        crate::sched::sleep_ms(30);
                        draw_activity(d);
                    }
                    Some(Target::EndPid(pid)) => {
                        crate::user::kill(pid);
                        // It ends at its next system call: show the list a moment later.
                        crate::sched::sleep_ms(30);
                        draw_activity(d);
                    }
                    Some(Target::LockNow) => {
                        drop(g);
                        lock_now();
                        return true;
                    }
                    Some(t @ (Target::Digit(_) | Target::PinDel | Target::PinOk)) => {
                        if pin_key(d, t) {
                            drop(g);
                            pin_unlocked();
                            return true;
                        }
                    }
                    Some(Target::FaceRetry) => {
                        crate::sched::spawn(face_unlock);
                    }
                    Some(Target::LockUser(i)) => {
                        lockscreen::set_lock_user(i as usize);
                        d.pin_entry.clear();
                        d.lock_msg.clear();
                        draw_lock(d);
                    }
                    Some(Target::SignIn) => {
                        if lockscreen::lock_pin().is_none() {
                            drop(g);
                            crate::signins::note(lockscreen::lock_user(), crate::signins::How::Button);
                            unlock();
                            return true;
                        }
                    }
                    None => {}
                }
            }
        }
    }
    if let Some(v) = next_view {
        show(v);
    }
    true
}

/// A finger while a slide show has the screen: all of them are its own, from the edges too.
fn show_touch(event: crate::touch::TouchEvent) -> bool {
    use crate::touch::TouchEvent;
    if view() != View::Gallery || !galleryapp::show_open() || asking_permission() {
        return false;
    }
    if let Some(d) = DESK.lock().as_ref() {
        let (slot, x, y, what) = match event {
            TouchEvent::Down { slot, x, y } => (slot, x, y, 0),
            TouchEvent::Move { slot, x, y } => (slot, x, y, 1),
            TouchEvent::Up { slot } => (slot, 0, 0, 2),
        };
        galleryapp::WIN.touch(d, slot, x, y, what);
    }
    true
}

/// A three-finger pinch already restored the window during this touch.
static PINCHED: AtomicBool = AtomicBool::new(false);

fn isqrt_i(v: i64) -> i64 {
    if v < 2 {
        return v.max(0);
    }
    let (mut x, mut y) = (v, (v + 1) / 2);
    while y < x {
        x = y;
        y = (x + v / x) / 2;
    }
    x
}

/// The person ends the full screen a video in the browser or a film has. False: there is
/// none.
fn leave_full() -> bool {
    if view() == View::Video && floating::full() {
        videoapp::command("Full Screen"); // (its program says when)
        return true;
    }
    galleryapp::end_show() || winapp::leave_full()
}

/// The pinch gesture: the full-screen app goes back to its floating window.
fn unmaximise_by_pinch() {
    if leave_full() {
        return; // (the pump lays the window out again)
    }
    let Some(i) = current_tile() else { return };
    if MAXED.load(Ordering::Relaxed) & (1 << i) == 0 {
        return;
    }
    crate::println!("pinch: {} back to a window", TILES[i].title);
    let frame = DESK.lock().as_ref().map(|d| d.frame);
    MAXED.fetch_and(!(1 << i), Ordering::Relaxed);
    if let Some(f) = frame {
        *NEXT_ANIM.lock() = Anim::Zoom(f);
    }
    show(view());
}

/// iPad-style gestures, seen before anything else:
/// - swipe up from the bottom edge: the desktop
/// - swipe right from the left edge: back to the previous app
/// - three or more fingers swiping sideways: back to the previous app
/// - three fingers pinching (or sliding down) on a full-screen app: a window again
/// - four or more fingers pinching: the desktop; sliding up: the app switcher
/// Returns Some(taken) when the gesture code decided about the event.
fn gesture(event: TouchEvent) -> Option<bool> {
    let locked = view() == View::Lock;
    let mut action: Option<fn()> = None;
    let mut return_now: Option<Option<bool>> = None;
    let r = {
        let mut g = DESK.lock();
        let d = g.as_mut()?;
        let edge = (d.sh / 50).max(12) as i32;
        match event {
            TouchEvent::Down { slot, x, y } => {
                let now = time::uptime_ms();
                for s in 0..16 {
                    if s != slot && d.g_start[s].is_some() && now - d.g_seen[s] > 600 {
                        d.g_start[s] = None;
                        d.g_edge[s] = None;
                        d.owner[s] = false;
                        if let Some(Target::Prog(k)) = d.pressed[s].take() {
                            progwin::ALL[k as usize].touch(d, s, 0, 0, 2); // (else the next finger looks like a pinch)
                        }
                        STALE_FINGERS.fetch_add(1, Ordering::Relaxed);
                    }
                }
                if d.g_multi && d.g_start.iter().all(|s| s.is_none()) {
                    d.g_multi = false;
                    d.g_max = 0;
                }
                d.g_seen[slot] = now;
                if d.g_start.iter().all(|s| s.is_none()) {
                    PINCHED.store(false, Ordering::Relaxed);
                }
                d.g_start[slot] = Some((x, y));
                d.g_last[slot] = (x, y);
                let down = d.g_start.iter().filter(|s| s.is_some()).count();
                d.g_max = d.g_max.max(down);
                if down >= 3 && !d.g_multi {
                    // Several fingers: a swipe, not taps. Let go of what they pressed.
                    d.g_multi = true;
                    d.g_dx = 0;
                    cancel_presses(d);
                }
                if d.g_multi {
                    d.owner[slot] = true;
                    return Some(true);
                }
                if locked {
                    return None;
                }
                let e = if y >= d.sh as i32 - edge {
                    Some(Edge::Bottom)
                } else if x <= edge
                    && y > d.top as i32
                    && !(d.frame.contains(x, y) && (y as usize) < d.frame.y + d.tb && windowed(view()))
                    // Full screen: the top band is the menu bar + title bar (shown or
                    // about to be): a thumb in the top-left corner is for them (close
                    // button, bringing the bars down), not a back swipe.
                    && !(floating::full() && (y as usize) < d.top + d.tb + d.tb / 2)
                {
                    Some(Edge::Left)
                } else {
                    None
                };
                // Full screen with the bars hidden: a finger at the top only brings
                // the bars down (Notifications popped up while he
                // swiped down to reveal them).
                let bars_hidden = floating::full() && !floating::revealed();
                if e.is_none() && !bars_hidden && (y as usize) < d.top && (x as usize > d.sw * 3 / 4 || (x as usize) < d.sw / 4) {
                    // Not owned: a tap there still reaches the menu bar.
                    d.g_edge[slot] = Some(if x as usize > d.sw / 2 { Edge::TopRight } else { Edge::TopLeft });
                    return None;
                }
                d.g_edge[slot] = e;
                if e.is_some() {
                    d.owner[slot] = true;
                    Some(true)
                } else {
                    None
                }
            }
            TouchEvent::Move { slot, x, y } => {
                d.g_last[slot] = (x, y);
                d.g_seen[slot] = time::uptime_ms();
                // Three or more fingers pinching together (or sliding down) on a full-screen app: back to
                // a floating window ("3 finger pinch", so the
                // Camera's two-finger zoom stays as it is).
                let count = (0..16).filter(|&k| d.g_start[k].is_some()).count();
                // Four or more fingers, as on an iPad, anywhere: pinching together goes
                // to the desktop, sliding up together opens the app switcher.
                if d.g_multi && !locked && count >= 4 && !PINCHED.load(Ordering::Relaxed) {
                    if let Some((scale, dx, dy)) = crate::gesture::multi() {
                        let up = -dy;
                        if scale < 0.6 {
                            crate::println!("gesture: {count}-finger pinch -> desktop");
                            PINCHED.store(true, Ordering::Relaxed);
                            action = Some(go_home);
                            return_now = Some(Some(true));
                        } else if up > (d.h / 8) as i32 && up > dx.abs() * 2 {
                            crate::println!("gesture: {count}-finger swipe up -> app switcher");
                            PINCHED.store(true, Ordering::Relaxed);
                            action = Some(open_switcher);
                            return_now = Some(Some(true));
                        }
                    }
                }
                if d.g_multi && !locked && floating::full() && !PINCHED.load(Ordering::Relaxed) {
                    let fingers: Vec<usize> = (0..16).filter(|&k| d.g_start[k].is_some()).collect();
                    if fingers.len() == 3 {
                        let spread = |pts: &[(i32, i32)]| {
                            let n = pts.len() as i64;
                            let (cx, cy) = (pts.iter().map(|p| p.0 as i64).sum::<i64>() / n, pts.iter().map(|p| p.1 as i64).sum::<i64>() / n);
                            pts.iter().map(|p| isqrt_i((p.0 as i64 - cx).pow(2) + (p.1 as i64 - cy).pow(2))).sum::<i64>() / n
                        };
                        let start: Vec<(i32, i32)> = fingers.iter().map(|&k| d.g_start[k].unwrap_or_default()).collect();
                        let now: Vec<(i32, i32)> = fingers.iter().map(|&k| d.g_last[k]).collect();
                        let (s0, s1) = (spread(&start), spread(&now));
                        // Or all three sliding down together, anywhere on the screen
                        // (the owner: "the 3 finger to move in the same direction").
                        let n = fingers.len() as i32;
                        let down_by = now.iter().zip(&start).map(|(p, q)| p.1 - q.1).sum::<i32>() / n;
                        let side_by = (now.iter().zip(&start).map(|(p, q)| p.0 - q.0).sum::<i32>() / n).abs();
                        let together = now.iter().zip(&start).all(|(p, q)| p.1 - q.1 > (d.h / 30) as i32);
                        let swipe_down = together && down_by > (d.h / 8) as i32 && down_by > side_by * 2;
                        if (s0 >= d.sw as i64 / 20 && s1 * 100 < s0 * 60) || swipe_down {
                            PINCHED.store(true, Ordering::Relaxed);
                            action = Some(unmaximise_by_pinch);
                            return_now = Some(Some(true));
                        }
                    }
                }
                if let Some(r) = return_now.take() {
                    r
                } else if !d.g_multi && matches!(d.g_edge[slot], Some(Edge::TopRight | Edge::TopLeft)) {
                    let sy = d.g_start[slot].map_or(y, |s| s.1);
                    if y - sy > (d.h / 14) as i32 {
                        let (menu, open): (u8, fn()) =
                            if matches!(d.g_edge[slot], Some(Edge::TopRight)) { (MENU_CC, open_control_centre) } else { (MENU_NOTES, open_notes) };
                        d.g_edge[slot] = None;
                        d.owner[slot] = true;
                        d.pressed[slot] = None;
                        if !(d.panel.is_some() && d.menu == menu) {
                            action = Some(open);
                        }
                        Some(true)
                    } else {
                        None
                    }
                } else if !d.g_multi && matches!(d.g_edge[slot], Some(Edge::Left)) {
                    // At the height the finger came in at: the panel's coarse heights
                    // made a bubble that followed the finger up and down jump (12-26).
                    let (sx, sy) = d.g_start[slot].unwrap_or((x, y));
                    back_peek(d, x - sx, sy, x - sx > d.w as i32 / 8);
                    Some(true)
                } else if d.g_multi || d.g_edge[slot].is_some() { Some(true) } else { None }
            }
            TouchEvent::Up { slot } => {
                let start = d.g_start[slot].take();
                let (lx, ly) = d.g_last[slot];
                // A finger that travelled is a drag: menu bar buttons under its end
                // don't fire (a drag down the bar of a full-screen app opened Spotlight).
                // Moves under the tap slop never arrive (touch holds them), so any
                // travel past ~2.5 mm is a drag (half a bar let Spotlight open when a
                // swipe started on the search button).
                let far = ((crate::gesture::px_per_mm() * 2.5) as i32).clamp(12, (d.bar as i32 / 2).max(12));
                TAP_MOVED[slot & 15].store(start.is_some_and(|(sx, sy)| (lx - sx).abs() > far || (ly - sy).abs() > far), Ordering::Relaxed);
                let edge = d.g_edge[slot].take().filter(|e| !matches!(e, Edge::TopRight | Edge::TopLeft));
                back_peek_end();
                let any_left = d.g_start.iter().any(|s| s.is_some());
                let r = if d.g_multi {
                    if let Some((sx, _)) = start {
                        d.g_dx += lx - sx;
                    }
                    d.owner[slot] = false;
                    if !any_left {
                        let fingers = d.g_max.max(1) as i32;
                        if (d.g_dx / fingers).abs() > d.w as i32 / 8 && !PINCHED.load(Ordering::Relaxed) {
                            action = Some(back);
                        }
                        d.g_multi = false;
                    }
                    Some(true)
                } else if let (Some(e), Some((sx, sy))) = (edge, start) {
                    d.owner[slot] = false;
                    match e {
                        // A long swipe up (past the middle) opens the app switcher, a
                        // short one goes home, as on an iPad.
                        Edge::Bottom if sy - ly > d.h as i32 * 2 / 5 => action = Some(open_switcher),
                        Edge::Bottom if sy - ly > d.h as i32 / 10 => action = Some(go_home),
                        Edge::Left if lx - sx > d.w as i32 / 8 => action = Some(back),
                        _ => {}
                    }
                    Some(true)
                } else {
                    None
                };
                if !any_left {
                    d.g_max = 0;
                }
                r
            }
        }
    };
    if let Some(f) = action {
        if !locked {
            f();
        }
    }
    r
}

/// Fingers dropped because they never lifted (see `g_seen`).
static STALE_FINGERS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// `desk`: the desktop's state, for finding a stuck screen.
pub fn debug_text() -> String {
    let Some(g) = DESK.try_lock() else { return String::from("desktop busy (its lock is held)") };
    let Some(d) = g.as_ref() else { return String::from("desktop not started") };
    let now = time::uptime_ms();
    let mut s = format!(
        "view {:?}, multi-finger swipe {}, most fingers {}, panel {}, stale fingers dropped {}, switch lock {}\n",
        view(),
        d.g_multi,
        d.g_max,
        d.panel.is_some(),
        STALE_FINGERS.load(Ordering::Relaxed),
        if SWITCH.try_lock().is_some() { "free" } else { "held" }
    );
    let ds = |i: usize| DRAG_STATS[i].load(Ordering::Relaxed);
    s.push_str(&format!(
        "window drag: {} frames, {} draws over 8 ms, slowest draw {:.1} ms, longest gap {:.1} ms, {} finger updates ({} past a busy desktop), biggest finger jump {} px; back bubble slowest draw {} us\n",
        ds(0), ds(1), ds(2) as f32 / 1000.0, ds(3) as f32 / 1000.0, ds(4), DRAG_FAST.load(Ordering::Relaxed), ds(5), BACK_PEEK_US.load(Ordering::Relaxed)
    ));
    for k in 0..16 {
        if d.g_start[k].is_some() || d.owner[k] || d.pressed[k].is_some() {
            s.push_str(&format!(
                "  slot {k}: down {:?}, owned {}, pressed {}, edge {}, last seen {} ms ago\n",
                d.g_start[k],
                d.owner[k],
                d.pressed[k].is_some(),
                d.g_edge[k].is_some(),
                now - d.g_seen[k]
            ));
        }
    }
    s
}

fn go_home() {
    show(View::Home);
}

/// A multi-finger swipe started: drop the taps its fingers began.
fn cancel_presses(d: &mut Desk) {
    let pressed: Vec<(usize, Target)> = d.pressed.iter_mut().enumerate().filter_map(|(s, p)| Some((s, p.take()?))).collect();
    for (slot, t) in pressed {
        match t {
            Target::WinApp => winapp::cancel(slot),
            Target::Tile(i) => draw_tile(d, i, false),
            Target::Dock(_) => draw_dock(d),
            Target::PanelItem(_) => draw_panel(d),
            Target::Prog(k) => progwin::ALL[k as usize].cancel(),
            _ => draw_menu_bar(d),
        }
    }
}

/// A live camera picture was stopped by a screen switch: draw the current screen
/// again in case a last frame landed on it (the Camera app clears itself).
pub fn after_camera() {
    let v = view();
    if STARTED.load(Ordering::Relaxed) && v != View::Terminal && v != View::App {
        crate::sched::spawn(move || show_inner(v, true));
    }
}

/// A key on a physical keyboard: typing goes to the terminal, so bring it up.
/// A key from a physical keyboard, outside Spotlight and the lock screen. Returns
/// whether it goes on to the Terminal: letters and digits open it from any app (like
/// typing into a search); Esc only closes an open menu; other keys do nothing there.
pub fn key_typed(key: crate::xhci::Key) -> bool {
    use crate::xhci::Key;
    if !STARTED.load(Ordering::Relaxed) || view() == View::Terminal || view() == View::Lock {
        return true;
    }
    if !crate::accounts::is_admin() {
        return false;
    }
    // Not on the USB thread: drawing a whole screen would delay key releases.
    static PENDING: AtomicBool = AtomicBool::new(false);
    if PENDING.load(Ordering::SeqCst) {
        // The Terminal is on its way: everything typed meanwhile goes there.
        return true;
    }
    match key {
        // Letters typed in another app stay there: they used to open the Terminal
        // ("just start typing"), which pulled it in front of everything (and Paste
        // with it). The Terminal opens from its icon or Win+R.
        Key::Char(_) => false,
        Key::Escape => {
            crate::xhci::release_keys();
            let _ = crate::sched::spawn(|| {
                let mut g = DESK.lock();
                if let Some(d) = g.as_mut().filter(|d| d.panel.is_some()) {
                    close_menu(d);
                }
            });
            false
        }
        _ => false,
    }
}

/// Redraw the status bar soon, from another thread (callers may hold anything).
pub fn refresh_bar_soon() {
    let _ = crate::sched::spawn(|| {
        if let Some(d) = DESK.lock().as_mut() {
            draw_menu_bar(d);
        }
    });
}

/// Redraw the status bar now (e.g. after the keyboard was shown or hidden).
pub fn refresh_bar() {
    if let Some(d) = DESK.try_lock().as_mut().and_then(|g| g.as_mut()) {
        draw_bar(d);
    }
}

/// Background work: status bar updates, live sensor readings, auto-brightness,
/// and the time-out of a "tap again" tile.
/// Charger plugged in or out, battery low: a notification.
fn battery_notes() {
    static LAST: Mutex<Option<(bool, u8)>> = Mutex::new(None);
    let Some(b) = crate::battery::state() else { return };
    let mut last = LAST.lock();
    if let Some((ac, pct)) = *last {
        if b.ac && !ac {
            notify(Some(7), "Charging", &format!("Battery {}%, power adapter connected", b.percent));
        } else if !b.ac && ac {
            notify(Some(7), "On battery", &format!("Battery {}%", b.percent));
        }
        for level in [20u8, 10, 5] {
            if !b.ac && b.percent <= level && pct > level {
                notify(Some(7), "Low battery", &format!("{}% left. Connect the charger.", b.percent));
                break;
            }
        }
    }
    *last = Some((b.ac, b.percent));
}

fn desk_loop() {
    let mut tick = 0u64;
    loop {
        crate::sched::sleep_ms(250);
        tick += 1;
        if power::asleep() {
            continue;
        }
        if tick % 20 == 0 {
            battery_notes();
        }
        auto_bright_step();
        if tick % 2 == 0 && AUTO_ROTATE.load(Ordering::Relaxed) {
            static CANDIDATE: AtomicU8 = AtomicU8::new(0xFF);
            let want = crate::ish::values(0x73).filter(|v| v.len() >= 2).and_then(|v| rotation_for(v[0], v[1]));
            let now = framebuffer::with_console(|c| c.rotation()).unwrap_or(0);
            match want {
                // Same reading twice in a row (half a second apart) before turning.
                Some(r) if r != now && CANDIDATE.swap(r, Ordering::Relaxed) == r => {
                    let busy = DESK.lock().as_ref().is_some_and(|d| d.pressed.iter().any(|p| p.is_some()) || d.owner.iter().any(|o| *o));
                    if !busy {
                        rotate(r);
                    }
                }
                Some(_) => {}
                None => CANDIDATE.store(0xFF, Ordering::Relaxed),
            }
        }
        if tick % 8 == 0 && view() == View::Home {
            // The wallpaper's colours slide a little as the Surface tilts sideways.
            let rot = framebuffer::with_console(|c| c.rotation()).unwrap_or(0);
            if let Some(v) = crate::ish::values(0x73).filter(|v| v.len() >= 2) {
                let side = match rot {
                    0 => v[0],
                    1 => -v[1],
                    2 => -v[0],
                    _ => v[1],
                };
                let want = (side / 3).clamp(-250, 250) as i32;
                let now = TILT.load(Ordering::Relaxed);
                // (Only the gradient slides: a picture stays where it is.)
                if (want - now).abs() > 40 && crate::wallpaper::CHOICE.load(Ordering::Relaxed) == 0 {
                    TILT.store(want, Ordering::Relaxed);
                    show_inner(View::Home, true);
                }
            }
        }
        let mut g = DESK.lock();
        let Some(d) = g.as_mut() else { continue };
        if let Some((i, until)) = d.armed {
            if time::uptime_ms() >= until {
                d.armed = None;
                if view() == View::Home {
                    draw_tile(d, i, false);
                }
            }
        }
        if HOVER_WANTED.swap(false, Ordering::Relaxed) && d.panel.is_none() && d.pressed.iter().all(|p| p.is_none()) {
            if let Some((x, y)) = framebuffer::with_console(|c| c.pointer_at()).flatten() {
                winapp::hover(d, x as i32, y as i32);
            }
        }
        if REVEAL_WANTED.swap(false, Ordering::Relaxed) && floating::full() && d.panel.is_none() {
            let at_top = framebuffer::with_console(|c| c.pointer_at()).flatten().is_some_and(|(_, y)| y <= 4);
            if at_top {
                floating::reveal(d);
            }
        }
        if view() == View::Sensors && tick % 2 == 0 {
            draw_sensors(d);
        }
        if view() == View::Activity && tick % 4 == 0 && d.panel.is_none() && d.pressed.iter().all(|p| p.is_none()) {
            draw_activity(d);
        }
        if view() == View::Log && tick % 4 == 0 && d.panel.is_none() && d.pressed.iter().all(|p| p.is_none()) {
            logapp::tick(d);
        }
        // Full screen with the bars slid down: the app's live picture would paint over
        // them (the Camera preview hid the window buttons), so it waits until they go.
        let bars_down = floating::full() && floating::revealed();
        // The next app is already chosen but not on screen yet: drawn now, it would land
        // in this one's window (and stay in its picture behind the next).
        let settled = app_settled();
        if view() == View::App && settled {
            if d.panel.is_none() && d.pressed.iter().all(|p| p.is_none()) && !bars_down {
                camapp::tick(d);
            }
        }
        if view() == View::Lock && tick % 4 == 0 && clock_text() != d.clock_shown {
            draw_lock_text(d);
        }
        if tick % 4 == 0 && status_text() != d.status {
            draw_bar(d);
        }
        if tick % 4 == 0 {
            battery_live(d);
        }
    }
}

/// The demo tour is running (`demo stop` ends it after the current step).
static DEMO: AtomicBool = AtomicBool::new(false);

/// `demo`: a hands-free tour of the desktop, for showing it off or filming it.
pub fn demo_command(arg: Option<&str>) -> String {
    if arg == Some("stop") {
        DEMO.store(false, Ordering::SeqCst);
        return String::from("demo: stopping after this step");
    }
    if DEMO.swap(true, Ordering::SeqCst) {
        return String::from("demo already running (demo stop)");
    }
    let _ = crate::sched::spawn(demo_tour);
    String::from("demo: started (about 70 s; demo stop to end)")
}

/// `menu applications|control`: open that menu-bar menu on the desktop (for tests
/// without touch).
pub fn menu_command(arg: Option<&str>) -> String {
    let k = match arg {
        Some("applications" | "apps") => APPS_FOLDER,
        Some("control") => 0,
        _ => return String::from("menu applications|control"),
    };
    show(View::Home);
    crate::sched::sleep_ms(600);
    let mut g = DESK.lock();
    if let Some(d) = g.as_mut() {
        if d.panel.is_some() {
            close_menu_now(d);
        }
        d.menu = k as u8;
        draw_panel(d);
    }
    format!("opened {}", FOLDERS[k].0)
}

/// `open N`: open app N (the dock's order, from 0).
pub fn open_command(arg: Option<&str>) -> String {
    match arg.and_then(|a| a.parse::<usize>().ok()) {
        Some(t) if t < TILES.len() => {
            demo_open(t);
            format!("opened {}", TILES[t].title)
        }
        _ => (0..TILES.len()).map(|t| format!("{t} {}", TILES[t].title)).collect::<Vec<_>>().join(", "),
    }
}

/// `net-demo` builds: sample data, then a tour of the Wi-Fi and Bluetooth windows, one
/// step every 8 s from 20 s after start (for screenshots from QEMU's monitor).
#[cfg(feature = "net-demo")]
pub fn net_demo() {
    crate::sched::sleep_ms(20_000);
    crate::wifi::demo();
    crate::bluetooth::demo();
    let tap = |code: u16| {
        let mut g = DESK.lock();
        if let Some(d) = g.as_mut() {
            netapps::tap(d, settings::PAGE.load(Ordering::Relaxed) == settings::codes::settings::P_WIFI, code);
        }
    };
    let steps: [&dyn Fn(); 10] = [
        &|| demo_open(3),
        &|| tap(11),
        &|| tap(12),
        &|| tap(13),
        &|| tap(101),
        &|| demo_open(4),
        &|| tap(11),
        &|| tap(102),
        &|| {
            demo_open(3);
            tap(10);
            tap(101);
            tap(406);
        },
        &|| crate::ui::type_line("uptime"),
    ];
    for (k, s) in steps.iter().enumerate() {
        s();
        crate::sched::sleep_ms(6000);
        crate::serial_log!("net-demo: step {k} ready");
        crate::sched::sleep_ms(3000);
    }
}

fn demo_open(tile: usize) {
    let mut none = None;
    if let Some(v) = run_action(TILES[tile].action, tile as u8, &mut none) {
        *NEXT_ANIM.lock() = Anim::Auto;
        show(v);
    }
}

fn demo_close_menu() {
    let mut g = DESK.lock();
    if let Some(d) = g.as_mut() {
        if d.panel.is_some() {
            close_menu(d);
        }
    }
    drop(g);
    // Let the closing fade finish, so the next panel doesn't keep it as background.
    crate::sched::sleep_ms(400);
}

fn demo_tour() {
    use crate::sched::sleep_ms;
    // Each step, then how long it stays on screen.
    let wait = |ms: u64| -> bool {
        let mut left = ms;
        while left > 0 {
            if !DEMO.load(Ordering::SeqCst) {
                return false;
            }
            let s = left.min(100);
            sleep_ms(s);
            left -= s;
        }
        DEMO.load(Ordering::SeqCst)
    };
    *SPLIT.lock() = None;
    demo_close_menu();
    show(View::Home);
    'tour: {
        if !wait(2500) { break 'tour; }
        notify(Some(7), "Welcome to Zarus OS", "A tour of the touch desktop");
        if !wait(4500) { break 'tour; }
        // Apps open from their dock icons, each in its own window.
        demo_open(7); // Settings
        if !wait(3500) { break 'tour; }
        demo_open(9); // Activity
        if !wait(4000) { break 'tour; }
        demo_open(2); // Draw
        if !wait(3000) { break 'tour; }
        show(View::Home);
        if !wait(2500) { break 'tour; }
        // Control Centre, then Notification Centre.
        open_control_centre();
        if !wait(4000) { break 'tour; }
        demo_close_menu();
        if !wait(1500) { break 'tour; }
        notify(Some(9), "Activity", "Three apps are open");
        if !wait(3000) { break 'tour; }
        demo_close_menu();
        open_notes();
        if !wait(4000) { break 'tour; }
        demo_close_menu();
        if !wait(1500) { break 'tour; }
        // The app switcher with the open apps.
        demo_open(7);
        if !wait(2500) { break 'tour; }
        open_switcher();
        if !wait(5000) { break 'tour; }
        demo_close_menu();
        if !wait(1000) { break 'tour; }
        // Split View: two apps side by side, then the divider moves.
        split_cmd(Some(7), Some(9));
        if !wait(4000) { break 'tour; }
        let w = DESK.lock().as_ref().map_or(0, |d| d.w);
        if let Some(s) = SPLIT.lock().as_mut() {
            s.2 = w / 3;
        }
        demo_open(9);
        if !wait(3500) { break 'tour; }
        if let Some(s) = SPLIT.lock().as_mut() {
            s.2 = w * 2 / 3;
        }
        demo_open(7);
        if !wait(3500) { break 'tour; }
        *SPLIT.lock() = None;
        show(View::Home);
        if !wait(1500) { break 'tour; }
        notify(None, "Zarus OS", "Thanks for watching");
        wait(4500);
    }
    demo_close_menu();
    DEMO.store(false, Ordering::SeqCst);
}

#[path = "filesapp.rs"]
pub(crate) mod filesapp;
#[path = "fieldui.rs"]
mod fieldui;
#[path = "installui.rs"]
mod installui;
#[path = "settings.rs"]
pub mod settings;
#[path = "lockscreen.rs"]
mod lockscreen;
#[path = "clipui.rs"]
pub mod clipui;
#[path = "floating.rs"]
mod floating;
#[path = "levels.rs"]
pub mod levels;
#[path = "logapp.rs"]
mod logapp;
#[path = "activity.rs"]
mod activity;
#[path = "netapps.rs"]
pub(crate) mod netapps;
#[path = "faceapp.rs"]
pub(crate) mod faceapp;
#[path = "deskicons.rs"]
mod deskicons;
#[path = "shotedit.rs"]
mod shotedit;
#[path = "editpill.rs"]
mod editpill;
#[path = "appmenu.rs"]
mod appmenu;
#[path = "camapp.rs"]
mod camapp;
#[path = "galleryapp.rs"]
pub(crate) mod galleryapp;
#[path = "winapp.rs"]
mod winapp;
pub use winapp::present_report;
pub use winapp::{BROWSER_NAME, is_browser, present_part, shown_app};
#[path = "drawapp.rs"]
pub(crate) mod drawapp;
#[path = "editapp.rs"]
pub(crate) mod editapp;
#[path = "musicapp.rs"]
pub(crate) mod musicapp;
#[path = "videoapp.rs"]
pub(crate) mod videoapp;
#[path = "storeapp.rs"]
pub(crate) mod storeapp;
#[path = "pip.rs"]
pub(crate) mod pip;
#[path = "progwin.rs"]
pub(crate) mod progwin;
#[path = "progopen.rs"]
pub(crate) mod progopen;
#[path = "tips.rs"]
pub mod tips;
#[path = "wordbar.rs"]
pub mod wordbar;
#[path = "uistate.rs"]
pub mod uistate;
#[path = "drawing.rs"]
mod drawing;
pub(crate) use drawing::{aa_round, draw_round_px};
use drawing::{CELL_BG, IOS_FILL, IOS_GREEN, SqrtApprox, aa_round_own, draw_magnifier, knob, toggle, TOUCH_COARSE_BAND, TOUCH_COARSE_REACH, TOUCH_SNAP_REACH, aa_round_on, fit, isqrt, nearest_hit, round_rect, segment_under};
#[path = "scrolllist.rs"]
#[allow(dead_code)] // (the Gallery uses the rest)
mod scrolllist;
use lockscreen::{draw_lock, draw_lock_text};

/// Shell: Files view settings (`files select N | list | grid`).
pub fn files_shell(word: &str, arg: &str) {
    let said = filesapp::shell(&format!("{word} {arg}"));
    if !said.is_empty() {
        crate::println!("{said}");
    }
    if matches!(word, "copy" | "cut") {
        crate::println!("clipboard: {}", crate::clipboard::describe());
    }
}

/// Show a file the browser saved in Files, or open it (filesapp.rs).
pub fn show_download(name: &str, open: bool) -> bool {
    filesapp::show_download(name, open)
}

/// "Paste" in the browser's menu: what Ctrl+V does there.
pub fn paste_in_browser() {
    if view() == View::Win && winapp::browser_front() {
        winapp::browser_shortcut(crate::xhci::MOD_CTRL, 0x19);
    }
}

/// Files' folder changed, from the shell or by another app: it looks again.
pub fn files_changed() {
    filesapp::changed();
}

// ---------------------------------------------------------------------------------
// Spotlight: search apps, settings and files, from the menu-bar magnifier or
// `spotlight [text]`.

const MENU_SPOTLIGHT: u8 = 245;
/// Spotlight's on-screen keys: letters from here, then space / delete / cancel.
const SPOT_KEYS: u8 = 100;
const SPOT_SPACE: u8 = 140;
const SPOT_DEL: u8 = 141;
const SPOT_CANCEL: u8 = 142;
const SPOT_ROWS: [&str; 3] = ["qwertyuiop", "asdfghjkl", "zxcvbnm"];
const SPOT_RESULTS: usize = 7;

static QUERY: Mutex<Field> = Mutex::new(Field::new(200));

#[derive(Clone)]
enum SpotAct {
    Tile(usize),
    Notes,
    Control,
    Power,
    Sleep,
    Lock,
    File(crate::files::Found),
    Terminal(String),
    /// A Settings page.
    Setting(u8),
}

struct SpotHit {
    title: String,
    kind: String,
    icon: Option<usize>,
    act: SpotAct,
}

/// Things that aren't apps but can be found, and where they lead.
const SPOT_PLACES: [(&str, &str, u8); 34] = [
    ("Brightness", "Settings", 103),
    ("Auto-Brightness", "Settings", 103),
    ("Auto-Rotate", "Settings", 103),
    ("On-Screen Keyboard", "Settings", 104),
    ("Passcode and Face ID", "Settings", 107),
    ("PIN", "Settings", 107),
    ("Account", "Settings", 100),
    ("Storage", "Settings", 109),
    ("Battery Health", "Settings", 105),
    ("Advanced Settings", "Settings", 117),
    ("Swap File", "Settings", 117),
    ("Palm Rejection", "Settings", 117),
    ("Wi-Fi Networks", "Wi-Fi", 3),
    ("Bluetooth Keyboard", "Bluetooth", 4),
    ("Battery", "System", 8),
    ("About Zarus OS", "System", 8),
    ("Memory", "System", 8),
    ("Processor", "System", 8),
    ("Task Manager", "Activity", 9),
    ("Processes", "Activity", 9),
    ("Disks and SSD", "Files", 10),
    ("USB Stick", "Files", 10),
    ("Photo", "Camera", 1),
    ("Photos", "Gallery", GALLERY_TILE as u8),
    ("Videos", "Gallery", GALLERY_TILE as u8),
    ("Sketch", "Draw", 2),
    ("App Store", "zStore", storeapp::TILE as u8),
    ("Command Line", "Terminal", 0),
    ("Control Centre", "Desktop", 200),
    ("Notifications", "Desktop", 201),
    ("Sleep", "Power", 202),
    ("Restart", "Power", 203),
    ("Shut Down", "Power", 203),
    ("Lock Screen", "Power", 204),
];

/// How well `name` matches `q` (lower case): 3 starts with it, 2 a word starts with
/// it, 1 contains it, 0 no match.
pub fn match_score(name: &str, q: &str) -> u8 {
    if q.is_empty() {
        return 0;
    }
    let n = name.to_lowercase();
    if n.starts_with(q) {
        3
    } else if n.split(|c: char| !c.is_alphanumeric()).any(|w| w.starts_with(q)) {
        2
    } else if n.contains(q) {
        1
    } else {
        0
    }
}

fn spot_results(q: &str) -> Vec<SpotHit> {
    let q = q.trim().to_lowercase();
    let mut out: Vec<(u8, SpotHit)> = Vec::new();
    if q.is_empty() {
        // Suggestions: the apps in the dock.
        return [10usize, 7, 9, 0, 3, 2]
            .iter()
            .map(|&t| SpotHit { title: String::from(TILES[t].title), kind: String::from("Application"), icon: Some(t), act: SpotAct::Tile(t) })
            .collect();
    }
    for (t, tile) in TILES.iter().enumerate().filter(|&(t, _)| t != winapp::TILE && app_there(t)) {
        let s = match_score(tile.title, &q);
        if s > 0 {
            out.push((s + 4, SpotHit { title: String::from(tile.title), kind: String::from("Application"), icon: Some(t), act: SpotAct::Tile(t) }));
        }
    }
    for (name, kind, to) in SPOT_PLACES {
        let s = match_score(name, &q);
        if s == 0 || !app_there(to as usize) || name.contains("Face ID") && !app_there(FACE_TILE) {
            continue;
        }
        let (icon, act) = match to {
            200 => (Some(7), SpotAct::Control),
            201 => (Some(7), SpotAct::Notes),
            202 => (None, SpotAct::Sleep),
            203 => (None, SpotAct::Power),
            204 => (None, SpotAct::Lock),
            p @ 100..=120 => (Some(7), SpotAct::Setting(p - 100)),
            t => (Some(t as usize), SpotAct::Tile(t as usize)),
        };
        out.push((s + 2, SpotHit { title: String::from(name), kind: String::from(kind), icon, act }));
    }
    for (s, f) in crate::files::search(&q, SPOT_RESULTS) {
        let kind = if f.dir { String::from("Folder") } else { f.place() };
        out.push((s, SpotHit { title: f.name.clone(), kind, icon: Some(10), act: SpotAct::File(f) }));
    }
    out.sort_by(|a, b| b.0.cmp(&a.0));
    let mut hits: Vec<SpotHit> = out.into_iter().map(|(_, h)| h).take(SPOT_RESULTS - 1).collect();
    hits.push(SpotHit { title: format!("Type \"{}\" in Terminal", q.trim()), kind: String::from("Terminal"), icon: Some(0), act: SpotAct::Terminal(String::from(q.trim())) });
    hits
}

/// Spotlight was drawn last among the menus (keys go to it while it is open).
static SPOT_SHOWN: AtomicBool = AtomicBool::new(false);

/// Called from the USB thread: never wait for the desktop lock there (a desktop
/// holder may be waiting for USB, e.g. Files reading the stick).
fn spotlight_open_now() -> bool {
    if !SPOT_SHOWN.load(Ordering::SeqCst) {
        return false;
    }
    match DESK.try_lock() {
        Some(g) => {
            let open = g.as_ref().is_some_and(|d| d.panel.is_some() && d.menu == MENU_SPOTLIGHT);
            SPOT_SHOWN.store(open, Ordering::SeqCst);
            open
        }
        None => true,
    }
}

/// Open Spotlight with `text` typed.
pub fn open_spotlight(text: &str) {
    QUERY.lock().set(text);
    crate::files::index_start(spotlight_refresh);
    let mut g = DESK.lock();
    let Some(d) = g.as_mut() else { return };
    d.panel_armed = None;
    d.menu = MENU_SPOTLIGHT;
    draw_panel(d);
}

/// Redraw Spotlight if it is open (the file index finished, or a key came in).
fn spotlight_refresh() {
    let mut g = DESK.lock();
    if let Some(d) = g.as_mut() {
        if d.panel.is_some() && d.menu == MENU_SPOTLIGHT {
            draw_panel(d);
        }
    }
}

/// `spotlight [text]`.
pub fn spotlight_command(text: &str) -> String {
    let text = String::from(text.trim());
    // After the shell has finished printing, so the Terminal doesn't draw over it.
    let _ = crate::sched::spawn(move || {
        crate::sched::sleep_ms(300);
        open_spotlight(&text);
    });
    String::new()
}

/// A key from a real keyboard while Spotlight is open: true if Spotlight took it.
pub fn spotlight_key(key: crate::xhci::Key) -> bool {
    use crate::xhci::Key;
    if !spotlight_open_now() {
        return false;
    }
    let mut enter = false;
    {
        let mut q = QUERY.lock();
        match key {
            // Esc (some small keyboards send the ~ / ` key for it): close Spotlight.
            Key::Escape | Key::Char('~' | '`') => {
                // Held a moment too long, it would repeat and reach the app behind.
                crate::xhci::release_keys();
                q.clear();
                drop(q);
                let _ = crate::sched::spawn(|| {
                    let mut g = DESK.lock();
                    if let Some(d) = g.as_mut() {
                        if d.panel.is_some() && d.menu == MENU_SPOTLIGHT {
                            close_menu(d);
                        }
                    }
                });
                return true;
            }
            Key::Tab => q.insert(' '),
            Key::Enter => enter = true,
            _ if fieldui::press(&mut q, key) => {}
            _ => return true,
        }
    }
    // Drawing happens off the USB thread (key releases mustn't wait for it).
    static PENDING: AtomicBool = AtomicBool::new(false);
    if enter {
        let _ = crate::sched::spawn(|| {
            let mut g = DESK.lock();
            let Some(d) = g.as_mut() else { return };
            let v = spotlight_action(d, 0);
            drop(g);
            if let Some(v) = v {
                show(v);
            }
        });
    } else if !PENDING.swap(true, Ordering::SeqCst) {
        let _ = crate::sched::spawn(|| {
            PENDING.store(false, Ordering::SeqCst);
            spotlight_refresh();
        });
    }
    true
}

fn spotlight_action(d: &mut Desk, k: u8) -> Option<View> {
    if d.menu != MENU_SPOTLIGHT || d.panel.is_none() {
        return None;
    }
    let letter = |k: u8| SPOT_ROWS.concat().chars().nth((k - SPOT_KEYS) as usize);
    match k {
        SPOT_CANCEL => {
            QUERY.lock().clear();
            close_menu(d);
            return None;
        }
        SPOT_DEL => {
            QUERY.lock().back();
            draw_panel(d);
            return None;
        }
        SPOT_SPACE => {
            QUERY.lock().insert(' ');
            draw_panel(d);
            return None;
        }
        k if k >= SPOT_KEYS => {
            if let Some(c) = letter(k) {
                QUERY.lock().insert(c);
            }
            draw_panel(d);
            return None;
        }
        _ => {}
    }
    let q = QUERY.lock().clone();
    let hits = spot_results(&q);
    let Some(hit) = hits.into_iter().nth(k as usize) else { return None };
    QUERY.lock().clear();
    let mut none = None;
    let v = match hit.act {
        SpotAct::Tile(t) => run_action(TILES[t].action, t as u8, &mut none),
        SpotAct::Setting(p) => {
            settings::set_page(p);
            if view() == View::Settings {
                close_menu(d);
                settings::draw(d);
                return None;
            }
            Some(View::Settings)
        }
        SpotAct::File(f) => {
            // Reading the folder happens off the desktop lock.
            drop_menu(d);
            let _ = crate::sched::spawn(move || {
                crate::files::reveal(&f);
                show(View::Files);
                files_changed();
            });
            return None;
        }
        SpotAct::Terminal(line) => {
            // Put it on the command line; it runs only when Enter is pressed there.
            drop_menu(d);
            ui::type_text(&line);
            return Some(View::Terminal);
        }
        SpotAct::Control => {
            d.menu = MENU_CC;
            draw_panel(d);
            return None;
        }
        SpotAct::Notes => {
            d.menu = MENU_NOTES;
            draw_panel(d);
            return None;
        }
        SpotAct::Power => {
            d.menu = MENU_POWER;
            draw_panel(d);
            return None;
        }
        SpotAct::Sleep => {
            close_menu(d);
            let _ = crate::sched::spawn(|| ui::type_line("sleep"));
            return None;
        }
        SpotAct::Lock => {
            drop_menu(d);
            let _ = crate::sched::spawn(lock_now);
            return None;
        }
    };
    drop_menu(d);
    if v.is_none() {
        close_menu(d);
    }
    v
}

fn draw_spotlight(d: &mut Desk) {
    SPOT_SHOWN.store(true, Ordering::SeqCst);
    let (big, small) = (d.big, d.small);
    let area = Rect { x: d.bar / 2, y: d.top + d.bar / 2, w: d.w - d.bar, h: d.h - d.top - d.bar };
    let first = menu_begin(d, area);
    d.bar_hits.retain(|(_, t)| !in_menu(t));
    let q = QUERY.lock().clone();
    let gap = d.bar / 4;
    // The search field.
    let fw = (area.w * 3 / 5).max(d.bar * 8).min(area.w);
    let fh = d.bar * 5 / 4;
    let fx = area.x + (area.w - fw) / 2;
    let fy = area.y + d.bar / 3;
    let field = Color(0x2C, 0x30, 0x3C);
    aa_round(fx, fy, fw, fh, fh / 3, field, menu_frost_at(d, fx + fw / 2, fy));
    let ms = fh / 2;
    draw_magnifier(fx + fh / 3, fy + (fh - ms) / 2, ms, Color(0x9A, 0xA0, 0xAC));
    let tx = fx + fh / 3 + ms + gap;
    let ty = fy + (fh - big.val()) / 2;
    if q.is_empty() {
        framebuffer::with_console(|c| c.draw_text_over(tx, ty, "Spotlight Search", Color(0x8A, 0x90, 0x9C), big, false));
    }
    let look = fieldui::Look { size: big, fg: colors::TEXT, bg: None, caret: Some((fy + fh / 5, fh * 3 / 5, 3, tint(Color(0x3A, 0x8D, 0xFF)))) };
    framebuffer::with_console(|c| fieldui::draw(c, (tx, ty), (fx + fw - fh / 3).saturating_sub(tx), &q, false, &look));

    // The keyboard (only without a real one).
    let keyboard = !ui::bt_keyboard_connected();
    let kh = d.bar * 5 / 4;
    let kgap = (d.bar / 8).max(4);
    let kb_h = if keyboard { 4 * kh + 5 * kgap } else { 0 };
    let kb_y = area.y + area.h - kb_h;
    // Results, between the field and the keyboard.
    let hits = spot_results(&q);
    let rh = d.bar * 5 / 4;
    let ry0 = fy + fh + d.bar * 4 / 5;
    let room = kb_y.saturating_sub(ry0 + gap) / rh;
    let shown = hits.len().min(room);
    let card = Color(0x1E, 0x22, 0x2C);
    let head = if q.is_empty() { "SUGGESTIONS" } else { "TOP HITS" };
    framebuffer::with_console(|c| c.draw_text_over(fx + gap, ry0 - small.val() - gap / 2, head, Color(0x9A, 0xA0, 0xAC), small, false));
    if shown > 0 {
        aa_round(fx, ry0, fw, shown * rh, d.bar / 3, card, menu_frost_at(d, fx + fw / 2, ry0));
    }
    for (k, h) in hits.iter().take(shown).enumerate() {
        let r = Rect { x: fx, y: ry0 + k * rh, w: fw, h: rh };
        let down = d.pressed.iter().any(|p| *p == Some(Target::PanelItem(k as u8)));
        let bg = if down { tint(MENU_HILITE) } else { card };
        if down {
            framebuffer::with_console(|c| c.fill_rect(r.x + 2, r.y + 1, r.w - 4, r.h - 2, bg));
        }
        let isz = rh * 2 / 3;
        let ix = r.x + gap;
        match h.icon {
            Some(t) => draw_icon_on(ix, r.y + (rh - isz) / 2, isz, t, false, None, Some(bg)),
            None => draw_magnifier(ix + isz / 6, r.y + (rh - isz) / 2 + isz / 6, isz * 2 / 3, Color(0x9A, 0xA0, 0xAC)),
        }
        let lx = ix + isz + gap;
        let kind_w = framebuffer::text_width(&h.kind, small, false);
        let max_kind = fw / 3;
        let kind: String = if kind_w > max_kind {
            // Long places: keep the end, where the folder is.
            let mut s = h.kind.clone();
            while s.len() > 4 && framebuffer::text_width(&s, small, false) > max_kind {
                s.remove(0);
            }
            format!("...{s}")
        } else {
            h.kind.clone()
        };
        let kw = framebuffer::text_width(&kind, small, false);
        framebuffer::with_console(|c| {
            c.draw_text_over(lx, r.y + (rh - big.val()) / 2, &h.title, colors::TEXT, big, false);
            c.draw_text_over(r.x + r.w - kw - gap * 2, r.y + (rh - small.val()) / 2, &kind, Color(0x9A, 0xA0, 0xAC), small, false);
        });
        if k + 1 < shown && !down {
            menu_separator(lx, r.y + rh - 1, r.x + r.w - lx);
        }
        d.bar_hits.push((r, Target::PanelItem(k as u8)));
    }
    if crate::files::indexing() {
        let t = "Looking through files...";
        framebuffer::with_console(|c| c.draw_text_over(fx + gap, ry0 + shown * rh + gap, t, Color(0x8A, 0x90, 0x9C), small, false));
    }

    if keyboard {
        let kw = ((area.w - 11 * kgap) / 10).min(kh * 3 / 2);
        let key_bg = Color(0x4A, 0x4E, 0x5A);
        let special = Color(0x34, 0x38, 0x44);
        let key = |d: &mut Desk, x: usize, y: usize, w: usize, label: &str, id: u8, bg: Color| {
            let down = d.pressed.iter().any(|p| *p == Some(Target::PanelItem(id)));
            let under = menu_frost_at(d, x + w / 2, y);
            aa_round(x, y, w, kh, kh / 6, if down { Color(0x7A, 0x80, 0x8E) } else { bg }, under);
            let lw = framebuffer::text_width(label, big, false);
            framebuffer::with_console(|c| c.draw_text_over(x + (w.saturating_sub(lw)) / 2, y + (kh - big.val()) / 2, label, colors::TEXT, big, false));
            d.bar_hits.push((Rect { x, y, w, h: kh }, Target::PanelItem(id)));
        };
        let mut id = SPOT_KEYS;
        for (row, letters) in SPOT_ROWS.iter().enumerate() {
            let n = letters.len();
            let row_w = n * kw + (n - 1) * kgap;
            let x0 = area.x + (area.w - row_w) / 2;
            let y = kb_y + kgap + row * (kh + kgap);
            for (i, ch) in letters.chars().enumerate() {
                let mut b = [0u8; 4];
                key(d, x0 + i * (kw + kgap), y, kw, ch.encode_utf8(&mut b), id, key_bg);
                id += 1;
            }
            if row == 2 {
                key(d, x0 + row_w + kgap, y, kw * 3 / 2, "del", SPOT_DEL, special);
            }
        }
        let y = kb_y + kgap + 3 * (kh + kgap);
        let space_w = kw * 6;
        let total = kw * 2 + kgap + space_w;
        let x0 = area.x + (area.w - total) / 2;
        key(d, x0, y, kw * 2, "Cancel", SPOT_CANCEL, special);
        key(d, x0 + kw * 2 + kgap, y, space_w, "space", SPOT_SPACE, key_bg);
    }
    menu_end(d, first);
}

/// A right click at (x, y). On the empty desktop (wallpaper, not an icon, a window
/// or the dock) it opens the desktop menu and returns true; anywhere else false (it
/// acts as a long press there).
pub fn context_click(x: i32, y: i32) -> bool {
    let mut g = DESK.lock();
    let Some(d) = g.as_mut() else { return false };
    // Another right click while a right-click menu is open: that one goes first
    // (as on Windows), then this click acts.
    if d.panel.is_some() && matches!(d.menu, MENU_HOMECTX | MENU_FILECTX | MENU_DESKICON) {
        close_menu_now(d);
    }
    if d.panel.is_some() || x < 0 || y < d.top as i32 {
        return false;
    }
    let v = view();
    let on_wall = v == View::Home || (windowed(v) && !d.frame.contains(x, y) && !floating::full());
    if !on_wall || y >= dock_geom(d).shelf.y as i32 || floating::hit(x, y).is_some() || deskicons::hit(x, y).is_some() {
        return false;
    }
    *HOME_SPOT.lock() = (x as usize, y as usize);
    d.panel_armed = None;
    d.menu = MENU_HOMECTX;
    draw_panel(d);
    true
}

/// Where the open menu is (the Camera app's live picture doesn't draw over it).
static PANEL_AREA: Mutex<Option<(usize, usize, usize, usize)>> = Mutex::new(None);

/// The Camera app is the screen in front.
pub fn camera_app_shown() -> bool {
    STARTED.load(Ordering::Relaxed) && view() == View::App && APP.load(Ordering::Relaxed) == 2 && !crate::power::asleep()
}

/// The Camera app's viewfinder (x, y, w, h) when the live picture may draw there.
pub fn camera_view() -> Option<(usize, usize, usize, usize)> {
    if !camera_app_shown() || window_flying() {
        return None;
    }
    let win = (*WIN_AREA.lock())?;
    camapp::view_rect(win, *PANEL_AREA.lock())
}

/// Draw what the camera suggests over its live picture.
pub fn draw_camera_suggestion(c: &mut framebuffer::Console, view: (usize, usize, usize, usize), text: &str, usable: bool) {
    camapp::draw_suggestion(c, view, text, usable);
}

/// The zoom to show over the camera's live picture, for a moment after a volume button changed it.
pub fn camera_zoom_note() -> Option<String> {
    camapp::zoom_note()
}

/// Draw that zoom over the live picture `at` (x, y, w, h).
pub fn draw_camera_zoom(c: &mut framebuffer::Console, at: (usize, usize, usize, usize), text: &str) {
    camapp::draw_zoom_note(c, at, text);
}

/// The Face ID window's camera area (x, y, w, h) when the IR picture may draw there.
pub fn face_view() -> Option<(usize, usize, usize, usize)> {
    if !STARTED.load(Ordering::Relaxed) || crate::power::asleep() {
        return None;
    }
    if view() != View::Settings {
        return None;
    }
    let win = (*WIN_AREA.lock())?;
    let r = settings::camera_spot((win.0, win.1))?;
    let r = (r.x, r.y, r.w, r.h);
    if let Some((mx, my, mw, mh)) = *PANEL_AREA.lock() {
        if mx < r.0 + r.2 && r.0 < mx + mw && my < r.1 + r.3 && r.1 < my + mh {
            return None;
        }
    }
    Some(r)
}

pub fn camera_saved(msg: &str) {
    notify(Some(1), "Camera", msg);
}

/// Files' icon size (percent), for the shell's `files zoom`.
pub fn files_zoom(set: Option<u32>) -> u32 {
    filesapp::shell(&set.map_or(String::from("zoom"), |n| format!("zoom {n}"))).parse().unwrap_or(0)
}
