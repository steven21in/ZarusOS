//! Input: the Terminal's on-screen keyboard, physical keys, the pointer, and Zarus OS's
//! own commands (`run`). The Terminal's command line itself is in shell/.

use crate::framebuffer::{self, Color, colors};
use crate::memory::frames::FRAMES;
use crate::touch::{self, TouchEvent};
use crate::{pci, print, println, smp, time, xhci};
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use spin::Mutex;

/// Command lines from buttons and from the PC, with their number. They run one after
/// the other on their own thread, so a slow one never holds up input; what they print
/// goes to the System Log.
static COMMAND_LINES: Mutex<VecDeque<(u32, String)>> = Mutex::new(VecDeque::new());

fn commands_loop() {
    loop {
        let Some((n, line)) = COMMAND_LINES.lock().pop_front() else {
            crate::sched::sleep_ms(if crate::power::asleep() { 50 } else { 5 });
            continue;
        };
        if crate::user::foreground() && !crate::user::terminal_foreground() {
            // A Windows program one of these lines started is running: this is its input.
            crate::user::console_line(&line);
        } else if !line.trim().is_empty() {
            println!("> {}", line.trim());
            run(line.trim());
        }
        LINES_DONE.store(n, Ordering::SeqCst);
    }
}

// iOS-like dark keyboard: lighter letter keys, darker function keys.
const KEY_BG: Color = Color(0x5A, 0x5E, 0x6A);
const KEY_SPECIAL_BG: Color = Color(0x38, 0x3C, 0x47);
const KEY_PRESSED: Color = Color(0x8A, 0x8E, 0x9A);
const KEY_ACTIVE: Color = Color(0xE6, 0xE9, 0xEF);
const KEYBOARD_LINES: usize = 15;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Char(char, char),
    Shift,
    /// Holds for the next key, as Shift does.
    Ctrl,
    Space,
    /// A key that acts as the same one on a real keyboard.
    Key(crate::xhci::Key),
}

#[derive(Clone, Copy)]
struct Key {
    kind: Kind,
    label: &'static str,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

impl Key {
    fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x as i32 && y >= self.y as i32 && x < (self.x + self.w) as i32 && y < (self.y + self.h) as i32
    }
}

struct Ui {
    keys: Vec<Key>,
    top: usize,
    /// The keyboard's left edge, width and bottom edge (the whole screen width, or the
    /// Terminal's window).
    x: usize,
    w: usize,
    bottom: usize,
    shift: bool,
    ctrl: bool,
    /// Key currently held by each finger slot.
    held: [Option<usize>; 16],
    /// Where each finger scrolling the text last moved it a row.
    drag: [Option<i32>; 16],
    /// On-screen keyboard hidden (Bluetooth keyboard connected, or `osk off`).
    hidden: bool,
}

/// On-screen keyboard mode: 0 auto (hide while the Bluetooth keyboard is connected), 1 always on, 2 off.
static OSK_MODE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// Show or hide the on-screen keyboard; text then uses the freed space.
fn set_keyboard_visible(visible: bool) {
    let mut guard = UI.lock();
    let Some(ui) = guard.as_mut() else { return };
    // Decided again under the lock, so a late decision can't cover another app.
    let visible = visible && crate::desktop::terminal_shown();
    if ui.hidden != visible {
        return;
    }
    ui.hidden = !visible;
    let windowed = KB_WIN.lock().is_some();
    KB_SHOWN.store(visible && !windowed, core::sync::atomic::Ordering::Relaxed);
    ui.held = [None; 16];
    crate::desktop::screen_changed();
    if windowed {
        // Inside the Terminal's window: its text makes room above the keys, or takes
        // the whole window again.
        framebuffer::with_console(|c| c.set_term_keys(visible.then_some(ui.top)));
        crate::term::repaint();
        if visible {
            draw_all_keys(ui);
        } else {
            crate::desktop::redraw_screen();
        }
        return;
    }
    framebuffer::with_console(|c| {
        let (w, h) = (c.content_width(), c.height());
        if visible {
            c.reserve_bottom(KEYBOARD_LINES);
        } else {
            c.reserve_bottom(0);
            // Before the desktop (boot text): the whole width is the Terminal's.
            if !crate::desktop::started() {
                let bg = c.background();
                c.fill_rect(0, ui.top, w, h - ui.top, bg);
            }
        }
    });
    if !visible && crate::desktop::started() {
        // The Terminal is a window now: what the keyboard covered (the window's lower
        // part, the wallpaper, the dock) is drawn again (it stayed dark).
        crate::desktop::redraw_screen();
    }
    crate::term::repaint();
    if visible {
        draw_all_keys(ui);
    }
    crate::desktop::dock_changed();
}

/// Draw the on-screen keyboard again, if it is shown (after something drew over it).
pub fn redraw_keyboard() {
    let guard = UI.lock();
    let Some(ui) = guard.as_ref() else { return };
    if ui.hidden {
        return;
    }
    draw_all_keys(ui);
}

/// Draw every key off screen, then show the keyboard in one go (key by key, the keys
/// visibly popped in).
fn draw_all_keys(ui: &Ui) {
    framebuffer::with_console(|c| {
        c.set_hidden(true);
        let (w, h) = (c.content_width(), c.height());
        let _ = (w, h);
        c.fill_rect(ui.x, ui.top, ui.w, ui.bottom - ui.top, colors::PANEL_BG);
    });
    for i in 0..ui.keys.len() {
        draw_key(ui, i, false);
    }
    framebuffer::with_console(|c| {
        // Always back to shown (another thread's "previous" setting may be stale and
        // would leave the screen stuck); other drawing held back meanwhile shows too.
        c.set_hidden(false);
        let (w, h) = (c.width(), c.height());
        c.show_rect(0, 0, w, h);
    });
}

/// The Terminal's window (x, y, w, h) on the desktop: the keyboard sits in its lower
/// part ("the keyboard should be drawn in the app"). None: across the
/// bottom of the screen (boot text).
static KB_WIN: Mutex<Option<(usize, usize, usize, usize)>> = Mutex::new(None);

/// The Terminal's window moved, changed size or opened: the keyboard goes with it.
pub fn set_window(r: Option<(usize, usize, usize, usize)>) {
    if *KB_WIN.lock() == r {
        return;
    }
    let covered = keyboard_shown();
    *KB_WIN.lock() = r;
    relayout();
    if covered && !keyboard_shown() {
        // It covered the dock's strip across the screen until now: drawn again.
        crate::desktop::redraw_screen();
    }
}

/// Where the keyboard goes: top, left, width, bottom, gap. Makes the text area room.
fn keyboard_area(c: &mut framebuffer::Console, shown: bool) -> (usize, usize, usize, usize, usize) {
    let margin = c.margin() / 2;
    if let Some((x, y, w, h)) = *KB_WIN.lock() {
        // As tall as the screen-wide one, but at most a little over half the window.
        let full = KEYBOARD_LINES * c.line_height() + c.margin() / 2;
        let kh = full.min(h * 11 / 20);
        let top = y + h - kh;
        c.unreserve_quiet();
        c.set_term_keys(shown.then_some(top));
        return (top, x, w, y + h, margin);
    }
    c.set_term_keys(None);
    let top = if shown { c.reserve_bottom(KEYBOARD_LINES) } else { c.bottom_panel_top(KEYBOARD_LINES) };
    (top, 0, c.content_width(), c.height(), margin)
}

/// The on-screen keyboard is on screen across the bottom (it covers the dock). In
/// the Terminal's window it covers nothing else: false.
static KB_SHOWN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

pub fn keyboard_shown() -> bool {
    KB_SHOWN.load(core::sync::atomic::Ordering::Relaxed)
}

/// Bluetooth keyboard connected for a second or more (set by `keyboard_watch`).
static BT_KEYBOARD: AtomicBool = AtomicBool::new(false);
/// The status bar's Keyboard button: 0 none, 1 show, 2 hide. Cleared when the
/// Bluetooth keyboard comes or goes, so auto mode takes over again.
static OSK_OVERRIDE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// Whether the on-screen keyboard should be on screen now.
fn keyboard_wanted() -> bool {
    if !crate::desktop::terminal_shown() {
        return false;
    }
    match OSK_OVERRIDE.load(Ordering::Relaxed) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    match OSK_MODE.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => !BT_KEYBOARD.load(Ordering::Relaxed),
    }
}

/// A Bluetooth keyboard has been connected for a second or more.
pub fn bt_keyboard_connected() -> bool {
    BT_KEYBOARD.load(Ordering::Relaxed)
}

/// Show or hide the on-screen keyboard to match the current app and settings.
pub fn refresh_keyboard() {
    set_keyboard_visible(keyboard_wanted());
}

/// The status bar's Keyboard button.
pub fn toggle_keyboard() {
    let shown = keyboard_top().is_some();
    OSK_OVERRIDE.store(if shown { 2 } else { 1 }, Ordering::Relaxed);
    refresh_keyboard();
}

/// On-screen keyboard mode: 0 auto, 1 always, 2 never.
pub fn osk_mode() -> u8 {
    OSK_MODE.load(Ordering::Relaxed)
}

pub fn set_osk_mode(mode: u8) {
    OSK_MODE.store(mode.min(2), Ordering::Relaxed);
    OSK_OVERRIDE.store(0, Ordering::Relaxed);
    refresh_keyboard();
}

/// Background thread: in auto mode, hide the on-screen keyboard while the Bluetooth
/// keyboard is connected (after it has been connected for a second) and bring it back
/// as soon as it drops.
fn keyboard_watch() {
    let mut connected_for = 0u32;
    loop {
        crate::sched::sleep_ms(500);
        if crate::power::asleep() {
            continue;
        }
        let bt = crate::bluetooth::keyboard_connected();
        connected_for = if bt { connected_for.saturating_add(1) } else { 0 };
        let stable = connected_for >= 2;
        if BT_KEYBOARD.swap(stable, Ordering::Relaxed) != stable {
            OSK_OVERRIDE.store(0, Ordering::Relaxed);
            crate::desktop::notify(Some(4), "Bluetooth", if stable { "Keyboard connected" } else { "Keyboard disconnected" });
        }
        let before = keyboard_top().is_some();
        refresh_keyboard();
        if keyboard_top().is_some() != before {
            crate::desktop::refresh_bar();
        }
    }
}

static UI: Mutex<Option<Ui>> = Mutex::new(None);

/// Top edge of the on-screen keyboard, if it is shown.
pub fn keyboard_top() -> Option<usize> {
    UI.try_lock().and_then(|u| u.as_ref().filter(|u| !u.hidden).map(|u| u.top))
}

type Row = &'static [(Kind, &'static str, usize)];

const ROWS: [Row; 5] = [
    &[
        (Kind::Char('1', '!'), "1", 2), (Kind::Char('2', '@'), "2", 2), (Kind::Char('3', '#'), "3", 2),
        (Kind::Char('4', '$'), "4", 2), (Kind::Char('5', '%'), "5", 2), (Kind::Char('6', '^'), "6", 2),
        (Kind::Char('7', '&'), "7", 2), (Kind::Char('8', '*'), "8", 2), (Kind::Char('9', '('), "9", 2),
        (Kind::Char('0', ')'), "0", 2), (Kind::Char('-', '_'), "-", 2), (Kind::Key(xhci::Key::Backspace), "<- Del", 4),
    ],
    &[
        (Kind::Char('q', 'Q'), "q", 2), (Kind::Char('w', 'W'), "w", 2), (Kind::Char('e', 'E'), "e", 2),
        (Kind::Char('r', 'R'), "r", 2), (Kind::Char('t', 'T'), "t", 2), (Kind::Char('y', 'Y'), "y", 2),
        (Kind::Char('u', 'U'), "u", 2), (Kind::Char('i', 'I'), "i", 2), (Kind::Char('o', 'O'), "o", 2),
        (Kind::Char('p', 'P'), "p", 2), (Kind::Char('/', '?'), "/", 2), (Kind::Char('=', '+'), "=", 2),
        (Kind::Char('\'', '"'), "'", 2),
    ],
    &[
        (Kind::Char('a', 'A'), "a", 2), (Kind::Char('s', 'S'), "s", 2), (Kind::Char('d', 'D'), "d", 2),
        (Kind::Char('f', 'F'), "f", 2), (Kind::Char('g', 'G'), "g", 2), (Kind::Char('h', 'H'), "h", 2),
        (Kind::Char('j', 'J'), "j", 2), (Kind::Char('k', 'K'), "k", 2), (Kind::Char('l', 'L'), "l", 2),
        (Kind::Char(';', ':'), ";", 2), (Kind::Key(xhci::Key::Enter), "Enter", 6),
    ],
    &[
        (Kind::Shift, "Shift", 4), (Kind::Char('z', 'Z'), "z", 2), (Kind::Char('x', 'X'), "x", 2),
        (Kind::Char('c', 'C'), "c", 2), (Kind::Char('v', 'V'), "v", 2), (Kind::Char('b', 'B'), "b", 2),
        (Kind::Char('n', 'N'), "n", 2), (Kind::Char('m', 'M'), "m", 2), (Kind::Char(',', '<'), ",", 2),
        (Kind::Char('.', '>'), ".", 2), (Kind::Char('[', '{'), "[", 2), (Kind::Char(']', '}'), "]", 2),
    ],
    &[
        (Kind::Key(xhci::Key::Tab), "Tab", 3), (Kind::Ctrl, "Ctrl", 3), (Kind::Char('|', '\\'), "|", 2), (Kind::Char('~', '`'), "~", 2),
        (Kind::Space, "", 8),
        (Kind::Key(xhci::Key::Left), "Left", 2), (Kind::Key(xhci::Key::Up), "Up", 2), (Kind::Key(xhci::Key::Down), "Down", 2), (Kind::Key(xhci::Key::Right), "Right", 2),
    ],
];

fn layout_keys(top: usize, left: usize, width: usize, height: usize, margin: usize) -> Vec<Key> {
    let gap = 10;
    let rows_h = (height - top - margin) / ROWS.len();
    let mut keys = Vec::new();
    for (r, row) in ROWS.iter().enumerate() {
        let units: usize = row.iter().map(|k| k.2).sum();
        let unit_w = (width - 2 * margin) / units;
        let row_w = unit_w * units;
        let mut x = left + (width - row_w) / 2;
        for &(kind, label, u) in row.iter() {
            keys.push(Key { kind, label, x: x + gap / 2, y: top + r * rows_h + gap / 2, w: unit_w * u - gap, h: rows_h - gap });
            x += unit_w * u;
        }
    }
    keys
}

/// The screen turned: lay the keyboard out again for the new width.
pub fn relayout() {
    let mut guard = UI.lock();
    let Some(ui) = guard.as_mut() else { return };
    let shown = !ui.hidden;
    let Some((top, left, width, height, margin)) = framebuffer::with_console(|c| keyboard_area(c, shown)) else { return };
    (ui.top, ui.x, ui.w, ui.bottom) = (top, left, width, height);
    ui.keys = layout_keys(top, left, width, height, margin);
    ui.held = [None; 16];
    KB_SHOWN.store(shown && KB_WIN.lock().is_none(), core::sync::atomic::Ordering::Relaxed);
    crate::term::repaint();
    if shown {
        framebuffer::with_console(|c| c.fill_rect(left, top, width, height - top, colors::PANEL_BG));
        for i in 0..ui.keys.len() {
            draw_key(ui, i, false);
        }
    }
}

/// Lay out the keyboard and show the prompt.
pub fn start() {
    let (top, width, height, margin) = framebuffer::with_console(|c| {
        (c.reserve_bottom(KEYBOARD_LINES), c.content_width(), c.height(), c.margin() / 2)
    })
    .expect("console");
    let keys = layout_keys(top, 0, width, height, margin);
    let ui = Ui { keys, top, x: 0, w: width, bottom: height, shift: false, ctrl: false, held: [None; 16], drag: [None; 16], hidden: false };
    framebuffer::with_console(|c| c.fill_rect(0, top, width, height - top, colors::PANEL_BG));
    for i in 0..ui.keys.len() {
        draw_key(&ui, i, false);
    }
    println!();
    // tools/zarus.py and the UI tests wait for this line.
    crate::cprint!(colors::ACCENT, "Zarus OS is ready. Touch the keys to type.\n");
    crate::term::open();
    *UI.lock() = Some(ui);
    crate::desktop::start();
    crate::sched::spawn_named_sized("Terminal", 256 * 1024, crate::shell::session);
    crate::sched::spawn_named("Commands", commands_loop);
    crate::sched::spawn_named("Keyboard watch", keyboard_watch);
    crate::sched::spawn_named("Pointer", pointer_loop);
    crate::sched::spawn_named("Power button", crate::power::button_loop);
    crate::sched::spawn_named("Temperature", crate::thermal::run);
    crate::sched::spawn_named("Key repeat", crate::xhci::repeat_loop);
}

/// Mouse/touchpad input collected since the pointer thread last looked.
#[derive(Default)]
struct PointerIn {
    dx: i32,
    dy: i32,
    buttons: u8,
    taps: u32,
    /// Taps on the right half of a position touchpad (right clicks).
    right_taps: u32,
    /// The finger on a position touchpad is on its right half.
    right_side: bool,
    /// Wheel notches (a mouse wheel, or two fingers on a touchpad): positive = up.
    wheel: i32,
    /// The same sideways: positive = to the right.
    pan: i32,
    changed: bool,
}
static POINTER_IN: Mutex<PointerIn> = Mutex::new(PointerIn { dx: 0, dy: 0, buttons: 0, taps: 0, right_taps: 0, right_side: false, wheel: 0, pan: 0, changed: false });
/// The first wheel report is logged (to tell whether a touchpad scrolls at all).
static WHEEL_SEEN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static PAN_SEEN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Finger slot used for pointer clicks (touch uses the low slots).
pub const POINTER_SLOT: usize = 15;

/// A report from a mouse or touchpad (called from the USB polling thread).
pub fn pointer_input(r: crate::hid::PointerReport) {
    if crate::power::asleep() {
        // A touchpad click or tap, or moving the mouse or a finger on the touchpad
        // (more than a jitter), wakes the screen.
        if r.buttons != 0 || r.tap || r.dx.abs() + r.dy.abs() >= 4 {
            crate::power::wake_soon();
        }
        return;
    }
    crate::idle::activity();
    let mut p = POINTER_IN.lock();
    p.dx = p.dx.saturating_add(r.dx);
    p.dy = p.dy.saturating_add(r.dy);
    p.buttons = r.buttons;
    if r.tap && r.right_side {
        p.right_taps += 1;
    } else {
        p.taps += r.tap as u32;
    }
    p.right_side = r.right_side;
    if r.wheel != 0 {
        p.wheel = p.wheel.saturating_add(r.wheel);
        if !WHEEL_SEEN.swap(true, core::sync::atomic::Ordering::Relaxed) {
            crate::println!("pointer: wheel {} (two-finger scroll works)", r.wheel);
        }
    }
    if r.pan != 0 {
        p.pan = p.pan.saturating_add(r.pan);
        if !PAN_SEEN.swap(true, core::sync::atomic::Ordering::Relaxed) {
            crate::println!("pointer: sideways {} (two fingers scroll sideways too)", r.pan);
        }
    }
    p.changed = true;
}

/// Touchpad settings (Bluetooth window > Touchpad): pointer speed in percent, tap to
/// click, and natural (reversed) scrolling.
pub static POINTER_SPEED: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(100);
pub static TAP_CLICK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
pub static NATURAL_SCROLL: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Speed up fast movements so the pointer can cross the screen with one swipe.
/// In quarter pixels, so slow movements keep their fractions.
fn accel(d: i32) -> i32 {
    (d * 3 + d * d.abs() * 2 / 5) * POINTER_SPEED.load(core::sync::atomic::Ordering::Relaxed) / 100
}

/// Moves the pointer and turns clicks into the same events a finger makes.
fn pointer_loop() {
    let (w0, h0) = framebuffer::with_console(|c| (c.width() as i32, c.height() as i32)).unwrap_or((1, 1));
    let (mut x, mut y) = (w0 / 2, h0 / 2);
    let (w, h) = (w0, h0);
    let mut held = false;
    let mut right_held = false;
    let (mut fx, mut fy) = (0i32, 0i32); // quarter-pixel remainders
    loop {
        if crate::power::asleep() {
            crate::sched::sleep_ms(100);
        } else {
            crate::sched::sleep_lazy(8, 64); // (any movement ends the quiet)
        }
        let (dx, dy, buttons, taps, right_taps, right_side, wheel, pan) = {
            let mut p = POINTER_IN.lock();
            if !p.changed {
                continue;
            }
            p.changed = false;
            let r = (p.dx, p.dy, p.buttons, p.taps, p.right_taps, p.right_side, p.wheel, p.pan);
            (p.dx, p.dy, p.taps, p.right_taps, p.wheel, p.pan) = (0, 0, 0, 0, 0, 0);
            r
        };
        // The screen may have turned: keep the pointer inside it.
        let (w, h) = framebuffer::with_console(|c| (c.width() as i32, c.height() as i32)).unwrap_or((w, h));
        fx += accel(dx);
        fy += accel(dy);
        x = (x + fx / 4).clamp(0, w - 1);
        y = (y + fy / 4).clamp(0, h - 1);
        (fx, fy) = (fx % 4, fy % 4);
        framebuffer::with_console(|c| c.set_pointer(Some((x as usize, y as usize))));
        let natural = if NATURAL_SCROLL.load(core::sync::atomic::Ordering::Relaxed) { -1 } else { 1 };
        if wheel != 0 {
            crate::desktop::wheel(x, y, wheel * natural);
        }
        if pan != 0 {
            crate::desktop::pan(x, y, pan * natural);
        }
        let (taps, right_taps) = if TAP_CLICK.load(core::sync::atomic::Ordering::Relaxed) { (taps, right_taps) } else { (0, 0) };
        // Right click: the right button, a click on the right half of a position
        // touchpad, or a click with Alt held (Fn never reaches the computer; Ctrl+click
        // is for picking several files).
        let mods = crate::xhci::MODS_HELD.load(core::sync::atomic::Ordering::Relaxed);
        let any = buttons & 3 != 0;
        if any && !held && !right_held && (buttons & 2 != 0 || right_side || mods & crate::xhci::MOD_ALT != 0) {
            right_held = true;
            right_click(x, y);
            continue;
        }
        if right_held {
            right_held = any;
            continue;
        }
        let down = buttons & 1 != 0;
        if down && !held {
            handle(TouchEvent::Down { slot: POINTER_SLOT, x, y });
        } else if down && (dx != 0 || dy != 0) {
            handle(TouchEvent::Move { slot: POINTER_SLOT, x, y });
        } else if !down && held {
            handle(TouchEvent::Up { slot: POINTER_SLOT });
        } else if !down {
            crate::desktop::hover(x, y);
            crate::desktop::tips::hover(x, y);
        }
        held = down;
        for _ in 0..taps {
            handle(TouchEvent::Down { slot: POINTER_SLOT, x, y });
            handle(TouchEvent::Up { slot: POINTER_SLOT });
        }
        for _ in 0..right_taps {
            right_click(x, y);
        }
    }
}

/// A right click at (x, y): the same as a long press there (item menus in Files, on
/// desktop icons, the dock, ...). Shell `rclick X Y` for tests.
pub fn right_click(x: i32, y: i32) {
    if crate::desktop::context_click(x, y) {
        return;
    }
    RIGHT_CLICK.store(true, Ordering::SeqCst);
    handle(TouchEvent::Down { slot: POINTER_SLOT, x, y });
    RIGHT_CLICK.store(false, Ordering::SeqCst);
    crate::sched::sleep_ms(RIGHT_CLICK_HOLD_MS);
    handle(TouchEvent::Up { slot: POINTER_SLOT });
}
/// The press being handed on is a right click: what waits for a long press can act now.
pub static RIGHT_CLICK: AtomicBool = AtomicBool::new(false);
/// Just past the long-press time (550 ms) of the desktop, Files and the edit bar.
const RIGHT_CLICK_HOLD_MS: u64 = 580;

pub use crate::shell::{ask_secret, cancel_secret, current_line};

fn draw_key(ui: &Ui, i: usize, pressed: bool) {
    if ui.hidden {
        return;
    }
    let k = ui.keys[i];
    let active = match k.kind {
        Kind::Shift => ui.shift,
        Kind::Ctrl => ui.ctrl,
        _ => false,
    };
    let bg = if pressed {
        KEY_PRESSED
    } else if active {
        KEY_ACTIVE
    } else if matches!(k.kind, Kind::Char(..) | Kind::Space) {
        KEY_BG
    } else {
        KEY_SPECIAL_BG
    };
    let label: String = match k.kind {
        Kind::Char(lower, upper) => {
            let c = if ui.shift { upper } else { lower };
            core::iter::once(c).collect()
        }
        _ => String::from(k.label),
    };
    // Rounded key with a darker edge underneath, like iOS keys.
    let r = (k.h / 7).max(4);
    crate::desktop::aa_round(k.x, k.y, k.w, k.h, r, Color(0x14, 0x16, 0x1C), colors::PANEL_BG);
    crate::desktop::aa_round(k.x, k.y, k.w, k.h - 2, r, bg, Color(0x14, 0x16, 0x1C));
    let fg = if active && !pressed { Color(0x10, 0x14, 0x1C) } else { colors::TEXT };
    let size = match framebuffer::with_console(|c| c.line_height()).unwrap_or(24) {
        0..=19 => framebuffer::RasterHeight::Size16,
        20..=27 => framebuffer::RasterHeight::Size24,
        _ => framebuffer::RasterHeight::Size32,
    };
    let tw = framebuffer::text_width(&label, size, false);
    let tx = k.x + k.w.saturating_sub(tw) / 2;
    let ty = k.y + (k.h - 2).saturating_sub(size.val()) / 2;
    framebuffer::with_console(|c| c.draw_text_sized(tx, ty, &label, fg, bg, size, false));
}

fn redraw_letters(ui: &Ui) {
    for i in 0..ui.keys.len() {
        if matches!(ui.keys[i].kind, Kind::Char(..) | Kind::Shift | Kind::Ctrl) {
            draw_key(ui, i, false);
        }
    }
}

fn key_at(ui: &Ui, x: i32, y: i32) -> Option<usize> {
    ui.keys.iter().position(|k| k.contains(x, y))
}

/// Called by the touch driver for every finger event.
pub fn handle(event: TouchEvent) {
    crate::gesture::track(event);
    if crate::power::asleep() {
        return;
    }
    crate::idle::activity();
    if matches!(event, TouchEvent::Down { .. }) {
        crate::desktop::tips::hide();
    }
    if crate::desktop::wordbar::touch(event) || crate::desktop::touch(event) {
        return;
    }
    let mut guard = UI.lock();
    let Some(ui) = guard.as_mut() else { return };
    if let TouchEvent::Down { slot, .. } = event {
        if slot != POINTER_SLOT {
            framebuffer::with_console(|c| c.set_pointer(None));
        }
    }
    match event {
        TouchEvent::Down { slot, x, y } | TouchEvent::Move { slot, x, y } => {
            let on_keys = (y as usize) >= ui.top && (y as usize) < ui.bottom && (x as usize) >= ui.x && (x as usize) < ui.x + ui.w;
            if !on_keys || ui.hidden {
                // Above the keys: the finger moves the text.
                let row = framebuffer::with_console(|c| c.line_height()).unwrap_or(24).max(1) as i32;
                if matches!(event, TouchEvent::Down { .. }) {
                    ui.drag[slot] = Some(y);
                } else if let Some(from) = ui.drag[slot].as_mut() {
                    let rows = (y - *from) / row;
                    if rows != 0 {
                        *from += rows * row;
                        crate::term::scroll(rows as isize);
                    }
                }
                if let Some(old) = ui.held[slot].take() {
                    draw_key(ui, old, false);
                }
                return;
            }
            ui.drag[slot] = None;
            // Keys act when the finger is lifted, so you can slide to the right one.
            let now = key_at(ui, x, y);
            if now != ui.held[slot] {
                if let Some(old) = ui.held[slot] {
                    draw_key(ui, old, false);
                }
                if let Some(new) = now {
                    draw_key(ui, new, true);
                }
                ui.held[slot] = now;
            }
        }
        TouchEvent::Up { slot } => {
            ui.drag[slot] = None;
            if let Some(i) = ui.held[slot].take() {
                draw_key(ui, i, false);
                let key = press(ui, ui.keys[i].kind);
                // Not while the keyboard is locked: some keys reach the desktop.
                drop(guard);
                if let Some(k) = key {
                    terminal_key(k);
                }
            }
        }
    }
}

/// A key of the on-screen keyboard was tapped: what it types, if anything.
fn press(ui: &mut Ui, kind: Kind) -> Option<xhci::Key> {
    use xhci::{Key, MOD_CTRL, MOD_SHIFT};
    let (shift, ctrl) = (ui.shift, ui.ctrl);
    match kind {
        Kind::Shift => ui.shift = !shift,
        Kind::Ctrl => ui.ctrl = !ctrl,
        _ => (ui.shift, ui.ctrl) = (false, false),
    }
    if (ui.shift, ui.ctrl) != (shift, ctrl) {
        redraw_letters(ui);
    }
    // Ctrl with a letter or an arrow: as a real keyboard reports it (USB key codes).
    let with_ctrl = |code: u8| Some(Key::Shortcut(MOD_CTRL | if shift { MOD_SHIFT } else { 0 }, code));
    match kind {
        Kind::Shift | Kind::Ctrl => None,
        Kind::Char(c @ 'a'..='z', _) if ctrl => with_ctrl(4 + (c as u8 - b'a')),
        Kind::Key(k @ (Key::Right | Key::Left | Key::Backspace)) if ctrl || (shift && k != Key::Backspace) => {
            let mods = if ctrl { MOD_CTRL } else { 0 } | if shift { MOD_SHIFT } else { 0 };
            Some(Key::Shortcut(mods, match k {
                Key::Right => 0x4F,
                Key::Left => 0x50,
                _ => 0x2A,
            }))
        }
        Kind::Char(lower, upper) => Some(Key::Char(if shift { upper } else { lower })),
        Kind::Space => Some(Key::Char(' ')),
        Kind::Key(k) => Some(k),
    }
}

/// A key for the Terminal: its own shortcuts, then the desktop's, else typed.
fn terminal_key(key: xhci::Key) {
    use xhci::{Key, MOD_CTRL, MOD_SHIFT};
    match key {
        // Ctrl+Shift+C and Ctrl+Shift+V, since Ctrl+C stops a command; Ctrl+Insert and
        // Shift+Insert.
        Key::Shortcut(m, 0x06) if m == MOD_CTRL | MOD_SHIFT => crate::desktop::shortcut(MOD_CTRL, 0x06),
        Key::Shortcut(m, 0x19) if m == MOD_CTRL | MOD_SHIFT => crate::desktop::shortcut(MOD_CTRL, 0x19),
        Key::Shortcut(MOD_CTRL, 0x49) => crate::desktop::shortcut(MOD_CTRL, 0x06),
        Key::Shortcut(MOD_SHIFT, 0x49) => crate::desktop::shortcut(MOD_CTRL, 0x19),
        Key::Shortcut(mods, code) => {
            if !crate::shell::shortcut(mods, code) {
                crate::desktop::shortcut(mods, code);
            }
        }
        k => crate::shell::key(k),
    }
}

/// Restart the machine.
pub fn reboot() -> ! {
    crate::power::reboot()
}

/// Switch the machine off: ACPI S5 first, then the UEFI firmware's own shutdown.
pub fn shutdown() -> ! {
    crate::nt::live::sync();
    crate::safeupdate::leaving();
    crate::nvme::flush();
    crate::blackbox::stop();
    crate::acpi::power_off();
    // Still running: ask the firmware (its runtime services stay mapped 1:1).
    uefi::runtime::reset(uefi::runtime::ResetType::SHUTDOWN, uefi::Status::SUCCESS, None)
}

/// Lines from the PC queued so far, and how many of them the shell has finished (the
/// network console's `done` answers with it, so tests know when a command is over).
static LINES_QUEUED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static LINES_DONE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

pub fn lines_done() -> u32 {
    LINES_DONE.load(Ordering::SeqCst)
}

/// Run a command line from a button or the PC. Returns the line's number: once
/// `lines_done()` reaches it, the command has finished.
pub fn type_line_counted(line: &str) -> u32 {
    // Numbered and queued in one go, so the numbers finish in order.
    let mut q = COMMAND_LINES.lock();
    let n = LINES_QUEUED.fetch_add(1, Ordering::SeqCst) + 1;
    q.push_back((n, String::from(line)));
    n
}

/// Run a command line from a button (its output is in the System Log).
pub fn type_line(line: &str) {
    type_line_counted(line);
}

/// Type text on the Terminal's command line without pressing Enter.
pub fn type_text(text: &str) {
    for c in text.chars() {
        crate::shell::key(xhci::Key::Char(c));
    }
}

static LAST_PHYSICAL: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// A physical keyboard was typed on in the last minute: text fields then need no
/// on-screen keys (as Windows 11 shows its touch keyboard only without one in use).
pub fn physical_keyboard_in_use() -> bool {
    let t = LAST_PHYSICAL.load(Ordering::Relaxed);
    t != 0 && crate::time::uptime_ms().saturating_sub(t) < 60_000
}

/// For the UI tests: as if no physical keyboard had been typed on.
pub fn forget_physical_keyboard() {
    LAST_PHYSICAL.store(0, Ordering::Relaxed);
}

/// A key from a physical keyboard (the Type Cover or any USB keyboard).
pub fn physical_key(key: crate::xhci::Key) {
    if crate::power::asleep() {
        // Any key wakes the screen (and isn't typed).
        crate::power::wake_soon();
        return;
    }
    crate::idle::activity();
    LAST_PHYSICAL.store(crate::time::uptime_ms(), Ordering::Relaxed);
    // Ctrl+Alt+Del (or Ctrl+Shift+Esc) comes before anything that could hold the
    // keys, so the task manager is always reachable.
    if let crate::xhci::Key::Shortcut(mods, code) = key {
        if crate::desktop::task_manager_keys(mods, code) {
            return;
        }
    }
    // Volume, brightness and screen capture work everywhere, also over a question.
    if let crate::xhci::Key::Media(usage) = key {
        crate::desktop::media_key(usage);
        return;
    }
    if crate::desktop::overlay_key(key) || crate::desktop::wordbar::key(key) {
        return;
    }
    let mut key = key;
    if let crate::xhci::Key::Shortcut(mods, code) = key {
        use crate::xhci::{Key, MOD_CTRL, MOD_SHIFT};
        if crate::desktop::typing_in_terminal() {
            terminal_key(key);
            return;
        }
        if crate::desktop::field_key(key) {
            return;
        }
        key = match code {
            // No text box: Ctrl or Shift with an arrow or Backspace is that key (Files
            // looks at Shift itself).
            0x2A | 0x4F..=0x52 if mods & !(MOD_CTRL | MOD_SHIFT) == 0 => match code {
                0x2A => Key::Backspace,
                0x4F => Key::Right,
                0x50 => Key::Left,
                0x51 => Key::Down,
                _ => Key::Up,
            },
            _ => {
                // (Held down, it repeats only in text.)
                crate::xhci::release_keys();
                crate::desktop::shortcut(mods, code);
                return;
            }
        };
    }
    if crate::desktop::locked_key(key) {
        return;
    }
    // Escape stops a console program; a windowed one gets the key.
    if key == crate::xhci::Key::Escape && crate::user::foreground() && !crate::desktop::win_app_shown() {
        crate::user::stop_foreground();
        return;
    }
    if crate::desktop::spotlight_key(key) {
        return;
    }
    if crate::desktop::sheet_key(key) {
        return;
    }
    if !crate::desktop::key_typed(key) {
        return;
    }
    // Typing on a real keyboard (Bluetooth or USB) hides the on-screen one in auto mode, even
    // if the Bluetooth link isn't marked connected yet or the Keyboard button showed it.
    // `keyboard_watch` applies it within half a second (not drawn here, on the USB thread).
    if OSK_MODE.load(Ordering::Relaxed) == 0 {
        OSK_OVERRIDE.store(2, Ordering::Relaxed);
    }
    terminal_key(key);
}

/// Zarus OS's own commands, for the Terminal's Tab key and `help`.
pub const COMMANDS: &[&str] = &[
    "about", "acpi", "acttab", "advanced", "anim", "apps", "bin", "bt", "cam", "clear", "clip", "clock", "cpu", "demo", "desk",
    "draw", "drivers", "dtap", "echo", "edit", "face", "files", "firewall", "gpu", "hold", "hover", "hw", "icons", "idle", "inet",
    "install", "later", "lock", "loupe", "mem", "menu", "net", "night", "notify", "ntprof", "ntwhere", "open", "osk", "pci",
    "power", "privacy", "rclick", "reboot", "rotate", "scan", "scroll", "sendfile", "sensors", "settings",
    "shot", "shotedit", "shutdown", "sleep", "snip", "sound", "split", "spotlight", "ssd", "stick", "store", "swap", "sysfiles",
    "tap", "temp", "threads", "touch", "uistate", "uitest", "update", "uptime", "usb", "wake", "wakeups", "wheel", "wifi", "win",
    "windows", "wine", "winsize",
];

pub const HELP: &[(&str, &str)] = &[
    ("about", "what this is"),
    ("advanced", "the switches of Settings > Advanced; advanced NAME N sets one, advanced usual puts all back"),
    ("clock", "where the time shown comes from"),
    ("drivers", "what started in which order, and how it went"),
    ("cpu", "processor and core load"),
    ("temp", "how hot the processor is; temp mode performance|balanced|moderate; temp guard on|off: run slower when it is hot; temp sim DEGREES [CASE]|off pretends (for tests)"),
    ("mem", "memory use; mem apps lists the apps closed first when memory runs low, mem close closes one now"),
    ("pci", "devices on the PCI bus"),
    ("touch", "touchscreen statistics"),
    ("gpu", "graphics chip; gpu test, show, bench, on, off, min PIXELS"),
    ("night", "Night light: on or off, its colours; night check lists the hours it is warm"),
    ("usb", "what USB setup found"),
    ("bt", "Bluetooth status; bt scan lists devices; bt pair connects your keyboard; bt speaker pairs a speaker; bt keys shows what its Fn keys send; bt forget drops the saved pairing"),
    ("draw", "open Draw, the paint and photo editor; draw stats: how closely paint follows the finger"),
    ("music", "open Music"),
    ("video", "open Video"),
    ("edit", "open the Text Editor; edit stats: how closely its text follows the finger"),
    ("face", "Face ID: face enrol | improve | check | preview [secs] | stop | unlearn | forget | limit N | debug on|off | shot"),
    ("shot", "take a screenshot (saved to the stick as SHOTnnnn.PNG); clip shows the clipboard, clip copy TEXT, clip paste"),
    ("lock", "lock the screen; lock pin sets the PIN; lock on / lock off (lock at start and after sleep); lock clear"),
    ("rotate", "rotate 0|90|180|270 turns the screen; rotate auto follows the accelerometer; rotate alone shows the readings"),
    ("tap", "tap X Y [X2 Y2], X Y ...: fake finger taps or drags (testing the interface from the PC)"),
    ("osk", "on-screen keyboard: osk auto (hide while the Bluetooth keyboard is connected), osk on, osk off"),
    ("uptime", "time since boot"),
    ("echo", "repeat what you type"),
    ("clear", "clear the screen"),
    ("net", "network adapter and network console status"),
    ("stick", "the USB stick we booted from"),
    ("win", "run a Windows program: win NAME.EXE [args]"),
    ("wifi", "start the built-in Wi-Fi chip; again to see its status; wifi scan lists networks; wifi connect <name>; wifi forget"),
    ("update", "load the newest build from the PC and restart; it undoes itself if it doesn't start. update status: which version starts"),
    ("reboot", "restart the Surface"),
    ("shutdown", "switch the Surface off"),
    ("sleep", "screen and backlight off; sleep 30 wakes by itself after 30 s; a short press of the power button wakes (and also sleeps); wake (from the PC)"),
    ("hw", "where the cameras and sensors sit (ACPI ids, I2C addresses, PCI); acpi dump sends the firmware tables to the PC"),
    ("cam", "the cameras the firmware describes; cam on powers the front camera and reads its chip id; cam off; cam shot [bars] [exposure lines] [gain 1-127] takes a picture; cam live 10 shows it live for 10 s"),
    ("cam learn", "what the camera has learnt from your photos; cam learn on | off | forget; cam sim dark | room | sun | off gives the Camera app pretend pictures, cam sim driver has the camera driver make them (for tests)"),
    ("cam ir", "IR (face login) camera: cam ir starts it, reads its id and switches it off; cam ir shot [bars]; cam ir live 10; cam ir off"),
    ("sensors", "start the sensor hub and list its sensors; sensors on switches them on; sensors show prints readings; sensors watch 10 shows raw reports for 10 s"),
    ("sound", "sound chip status; sound test (left, right, both); sound tone HZ [MS]; sound play FILE.WAV; sound stop; sound volume 0-100; sound mute | unmute; sound chip lists how it is wired"),
    ("wakeups", "how often the processors are woken from idle, and by what (wakeups SECONDS)"),
    ("power", "what the firmware says about power states and buttons; power meter measures processor power; power idle hlt|deep; power buttons shows the volume buttons' events; power watch logs chipset pin changes"),
];

/// One of Zarus OS's own commands (from the Terminal, a button or the PC).
pub fn run(line: &str) {
    let mut words = line.split_whitespace();
    let Some(cmd) = words.next() else { return };
    match cmd {
        "help" => {
            for (name, text) in HELP {
                println!("{name:<8} {text}");
            }
        }
        "about" => {
            println!("Zarus OS {}, written from scratch in Rust for the Surface Go.", crate::version::VERSION);
            println!("Build {}, kernel {}.", crate::version::BUILD, crate::version::KERNEL);
            println!("Kernel, scheduler, memory manager, touch driver and this shell: all ours.");
        }
        "cpu" => {
            println!("{}", crate::cpu_brand().as_str());
            for cpu in 0..smp::online() {
                let s = &crate::sched::STATS[cpu];
                let time = s.time.load(core::sync::atomic::Ordering::Relaxed).max(1);
                let idle = s.idle_time.load(core::sync::atomic::Ordering::Relaxed);
                println!("  CPU {cpu}: {}% idle since boot{}", idle / (time / 100).max(1), crate::power::speed(cpu));
            }
        }
        "temp" => println!("{}", crate::thermal::command(words.next(), words.next(), words.next())),
        "mem" if words.clone().next().is_some() => println!("{}", crate::memkeep::command(words.next().unwrap_or(""))),
        "mem" => {
            let f = FRAMES.lock();
            let (total, managed, used) = (f.total_ram, f.managed, f.allocated);
            drop(f);
            let heap = crate::memory::heap::used();
            let real = crate::memory::heap::in_use(used);
            println!(
                "RAM {} MiB, usable {} MiB, in use {} MiB (heap {} of {} MiB), free {} MiB",
                total >> 20, managed >> 20, real >> 20, heap >> 20, crate::memory::heap::HEAP_SIZE >> 20, (managed - real) >> 20
            );
            let (now, list) = crate::memory::heap::speed();
            println!("Small pieces of the heap: blocks of {} MiB; 64 bytes take {now} ns (from the long list {list} ns)", crate::memory::heap::blocks() >> 20);
        }
        "pci" => {
            for d in pci::scan() {
                let at: String = d.memory_at().iter().map(|a| alloc::format!(" {a:#x}")).collect();
                println!("  {:02x}:{:02x}.{} {:04x}:{:04x} {}{}{at}", d.bus, d.dev, d.func, d.vendor, d.device, d.description(), if at.is_empty() { "" } else { ", memory at" });
            }
        }
        "desk" if line.split_whitespace().nth(1) == Some("smooth") => {
            let on = line.split_whitespace().nth(2) != Some("off");
            crate::desktop::DRAG_SMOOTH.store(on, core::sync::atomic::Ordering::Relaxed);
            println!("window drag smoothing {}", if on { "on" } else { "off" });
        }
        "desk" if line.split_whitespace().nth(1) == Some("flygpu") => {
            let on = line.split_whitespace().nth(2) != Some("off");
            crate::desktop::FLY_GPU.store(on, core::sync::atomic::Ordering::Relaxed);
            println!("window animations on the GPU {}", if on { "on (when its compose check passed)" } else { "off (the processor draws them)" });
        }
        "desk" if line.split_whitespace().nth(1) == Some("springs") => {
            let on = line.split_whitespace().nth(2) != Some("off");
            crate::desktop::SPRINGS.store(on, core::sync::atomic::Ordering::Relaxed);
            println!("spring animations {}", if on { "on (windows settle with a little bounce, keep the finger's speed)" } else { "off (eased, no bounce)" });
        }
        "desk" if line.split_whitespace().nth(1) == Some("frostgpu") => {
            let on = line.split_whitespace().nth(2) != Some("off");
            crate::desktop::FROST_GPU.store(on, core::sync::atomic::Ordering::Relaxed);
            println!("menu glass on the GPU {}", if on { "on (when its frost check passed)" } else { "off (the processor blurs it)" });
        }
        "desk" if line.split_whitespace().nth(1) == Some("layers") => {
            let on = line.split_whitespace().nth(2) != Some("off");
            crate::desktop::DRAG_LAYERS.store(on, core::sync::atomic::Ordering::Relaxed);
            println!("dragged windows on a GPU layer {}", if on { "on (with tear-free frames)" } else { "off (the processor draws them)" });
        }
        "desk" => {
            let on = |b: &core::sync::atomic::AtomicBool| if b.load(core::sync::atomic::Ordering::Relaxed) { "on" } else { "off" };
            use crate::desktop as dk;
            println!("{}\nscreen: {}", dk::debug_text(), crate::framebuffer::with_console(|c| c.picture_report()).unwrap_or_default());
            println!(
                "settings: flygpu {}, frostgpu {}, springs {}, layers {}, smooth {}",
                on(&dk::FLY_GPU), on(&dk::FROST_GPU), on(&dk::SPRINGS), on(&dk::DRAG_LAYERS), on(&dk::DRAG_SMOOTH)
            );
        }
        "loupe" => {
            let w: Vec<&str> = line.split_whitespace().skip(1).collect();
            match w.as_slice() {
                ["off"] => crate::loupe::hide(),
                ["on"] => crate::loupe::ENABLED.store(true, core::sync::atomic::Ordering::Relaxed),
                ["never"] => crate::loupe::ENABLED.store(false, core::sync::atomic::Ordering::Relaxed),
                [x, y] => crate::loupe::show(x.parse().unwrap_or(0), y.parse().unwrap_or(0)),
                _ => {}
            }
            println!("loupe {}{}", if crate::loupe::shown() { "shown" } else { "hidden" }, if crate::loupe::ENABLED.load(core::sync::atomic::Ordering::Relaxed) { "" } else { " (never)" });
        }
        "gallery" => {
            let z: f32 = crate::desktop::galleryapp::shell(line.trim_start().strip_prefix("gallery").unwrap_or("").trim()).parse().unwrap_or(1.0);
            println!("gallery zoom {}.{}x", z as u32, ((z * 10.0) as u32) % 10);
        }
        "files" if line.split_whitespace().nth(1) == Some("zoom") => {
            let n = line.split_whitespace().nth(2).and_then(|v| v.parse().ok());
            println!("files zoom {}%", crate::desktop::files_zoom(n));
        }
        "files" => crate::files::command(line.trim_start().strip_prefix("files").unwrap_or("")),
        "clock" => crate::nettime::command(line),
        "sound" => crate::sound::command(line.trim_start().strip_prefix("sound").unwrap_or("")),
        "bin" => crate::recycle::command(line.trim_start().strip_prefix("bin").unwrap_or("")),
        "winsize" => print!("{}", crate::desktop::wine_size_command(line.trim_start().strip_prefix("winsize").unwrap_or("").trim())),
        "spotlight" => print!("{}", crate::desktop::spotlight_command(line.trim_start().strip_prefix("spotlight").unwrap_or(""))),
        "open" => println!("{}", crate::desktop::open_command(words.next())),
        "menu" => println!("{}", crate::desktop::menu_command(words.next())),
        "scroll" => println!("{}", crate::desktop::scroll_stats()),
        // `uistate`: the screen, windows, menus and tap targets as one JSON line (UI tests).
        "uistate" => println!("{}", crate::desktop::uistate::report()),
        "uitest" => match words.next() {
            Some("reset") => println!("{}", crate::desktop::uistate::reset()),
            Some(w @ ("hold" | "go")) => crate::desktop::uistate::hold(w == "hold"),
            Some("songs") => match crate::desktop::musicapp::test_songs(words.next() != Some("clear")) {
                Ok(()) => println!("test songs: done"),
                Err(e) => println!("test songs: {e}"),
            },
            Some("films") => match crate::desktop::videoapp::test_films(words.next() != Some("clear")) {
                Ok(()) => println!("test films: done"),
                Err(e) => println!("test films: {e}"),
            },
            Some("apps") => crate::desktop::show_all(words.next() != Some("real")),
            _ => println!("uitest reset | hold | go | apps [real] | songs [clear] | films [clear]"),
        },
        // `threads`: every thread with what started it and its CPU time so far.
        // `threads ranks on|off`: urgent ones first (sched::Rank), or everyone in one line.
        "threads" if words.clone().next() == Some("ranks") => {
            let on = words.nth(1) != Some("off");
            crate::sched::RANKS.store(on, core::sync::atomic::Ordering::Relaxed);
            println!("urgent threads first: {}", if on { "on" } else { "off" });
        }
        "threads" => {
            let (list, _, _) = crate::sched::threads();
            for t in list {
                let ms = t.run_tsc / crate::time::tsc_per_ms().max(1);
                println!("  {:>4}  {:<28} line {:<5} {:>8} ms  {:<8}  {:?}", t.id, if t.title.is_empty() { t.name } else { t.title }, t.line, ms, ["ready", "running", "sleeping"][t.state.min(2) as usize], t.rank);
            }
        }
        // `freeze last`: what the last run noted before it froze (blackbox.rs).
        // `freeze one|all really`: tests the freeze catcher (the system stops).
        // `freeze watch`: record, and keep the watchdog on, from now on.
        "freeze" if line.split_whitespace().nth(1) == Some("watch") => {
            crate::blackbox::open();
            println!("watchdog {}", if crate::blackbox::watching() { "on until the next start" } else { "not available" });
        }
        "freeze" if line.split_whitespace().nth(1) == Some("last") => println!("{}", crate::blackbox::last()),
        "freeze" => println!("{}", crate::freeze::test(words.next().unwrap_or(""), words.next().unwrap_or(""))),
        // `wakeups [SECONDS]`: how often the processors are woken from idle, and by what.
        "wakeups" => println!("{}", crate::resting::wakeups(words.next().and_then(|w| w.parse().ok()).unwrap_or(3))),
        // `ntwhere`: what each Windows program thread is waiting in.
        "ntwhere" => crate::nt::where_report(),
        // `ntprof [PID]`: where Windows programs' start-up time went (nt/prof.rs).
        "ntprof" => crate::nt::prof::command(words.next()),
        "icons" => crate::desktop::desk_command(words.collect::<Vec<_>>().join(" ").as_str()),
        // `acttab 1`: Activity Monitor shows Processes (0 Apps, 2 Threads) next time.
        "acttab" => {
            let t = words.next().and_then(|w| w.parse().ok()).unwrap_or(0);
            if words.next() == Some("open") {
                crate::desktop::open_activity_tab(t);
            } else {
                crate::desktop::set_activity_tab(t);
            }
        }
        "ssd" => {
            let a = words.next();
            match a {
                // `ssd install [system]`: copy Zarus OS from the stick to our SSD partition
                // (`system`: kernel + \ZARUS\ only, no user files).
                Some("install") => crate::ssdinstall::command(words.next() != Some("system")),
                Some("guard") => crate::ssdinstall::guard_command(),
                _ => crate::nvme::command(a, words.next()),
            }
        }
        "demo" => println!("{}", crate::desktop::demo_command(words.next())),
        "split" => {
            let a = words.next().and_then(|w| w.parse().ok());
            let b = words.next().and_then(|w| w.parse().ok());
            println!("{}", crate::desktop::split_cmd(a, b));
        }
        "advanced" => crate::advanced::command(words.next(), words.next()),
        "notices" => crate::notices::command(line.trim_start().strip_prefix("notices").unwrap_or("")),
        "notify" => {
            // notify TITLE: BODY
            let rest: Vec<&str> = words.collect();
            let text = rest.join(" ");
            let (title, body) = text.split_once(':').unwrap_or(("Notification", text.as_str()));
            crate::desktop::notify(None, title.trim(), body.trim());
        }
        "touch" => match words.next() {
            Some("trace") => {
                let secs = words.next().and_then(|w| w.parse().ok()).unwrap_or(10);
                touch::trace_start(secs);
                println!("tracing touch reports for {secs} s; then: touch dump");
            }
            Some("dump") => println!("{}", touch::trace_dump()),
            Some("speed") => println!("{}", crate::gesture::self_test()),
            Some("hold") => {
                let on = words.next() != Some("off");
                touch::set_tap_hold(on);
                println!("touch: small wobbles of a resting finger are {}", if on { "held (taps stay put)" } else { "passed on" });
            }
            Some("weak") => {
                let on = words.next() != Some("off");
                touch::set_weak_guard(on);
                println!("touch: fingers the panel can't place in Y are {}", if on { "held to their last good Y (a landing waits up to 150 ms)" } else { "passed on as reported" });
            }
            Some("inject") => {
                // touch inject down|move|up SLOT [X Y [SIZE]]: through the touch filters.
                let kind = words.next().unwrap_or("");
                let n: Vec<i32> = words.filter_map(|w| w.parse().ok()).collect();
                let slot = n.first().copied().unwrap_or(9) as usize;
                let (x, y) = (n.get(1).copied().unwrap_or(0), n.get(2).copied().unwrap_or(0));
                let size = n.get(3).copied().unwrap_or(2).clamp(0, 255) as u8;
                match kind {
                    "down" => touch::inject(TouchEvent::Down { slot, x, y }, size),
                    "move" => touch::inject(TouchEvent::Move { slot, x, y }, size),
                    "up" => touch::inject(TouchEvent::Up { slot }, size),
                    _ => println!("touch inject down|move|up SLOT [X Y]"),
                }
            }
            Some("palm") => {
                let n = match words.next() {
                    Some("off") => 0,
                    Some(v) => v.parse().unwrap_or(8),
                    None => 8,
                };
                touch::set_palm(n);
                println!("touch: palm rejection {}", if n == 0 { alloc::string::String::from("off") } else { alloc::format!("drops contacts of size {n} or more") });
            }
            Some("grip") => {
                let on = words.next() != Some("off");
                touch::set_grip(on);
                println!("touch: fingers resting on the left/right screen edge are {}", if on { "dropped (a swipe or quick tap from there still counts)" } else { "passed on" });
            }
            Some("pair") => {
                let first = words.next() != Some("last");
                touch::set_first_pair(first);
                println!("touch: positions from the {} X/Y pair of each finger", if first { "first (Linux: the contact point)" } else { "last (Linux: the tool centre)" });
            }
            Some("late") => {
                let on = words.next() == Some("on");
                crate::i2c_hid::REALIGN.store(on, core::sync::atomic::Ordering::Relaxed);
                println!("touch: reports that come a byte late are {}", if on { "realigned and used" } else { "dropped" });
            }
            Some("irq") => {
                let w = words.next();
                let on = w != Some("off");
                touch::set_irq_gate(on);
                touch::set_irq_always(w == Some("always"));
                if w == Some("always") {
                    println!("touch: read the panel only when its interrupt line says so, fingers down too (safety read every 25 ms)");
                    return;
                }
                println!("touch: read the panel {}", if on { "only when its interrupt line says so (while no finger is down)" } else { "every poll" });
            }
            Some("mode") => {
                if words.next() == Some("set") {
                    touch::mode_again();
                    crate::sched::sleep_ms(300);
                }
                println!("{}", touch::mode_report());
            }
            Some("log") => println!("{}", touch::event_log()),
            Some("reset") => {
                touch::reset();
                println!("touchscreen reset asked");
            }
            Some("power") => {
                touch::power_cycle_soon();
                println!("touchscreen power off/on asked ({})", touch::power_pad());
            }
            _ => println!("{}", touch::stats()),
        },
        "hw" => crate::probe::hw(),
        "cam" => match words.next() {
            Some("on") => crate::camera::front_on(),
            Some("off") => crate::camera::front_off(),
            Some("live") => crate::camera::live(words.next().and_then(|w| w.parse().ok()).unwrap_or(10)),
            Some("rear") => crate::camera::rear_probe(),
            Some("learn") => crate::camsmart::command(words.next()),
            Some("sim") => crate::camera::simulate(words.next()),
            Some("demo") => {
                let mut n = || words.next().and_then(|w| w.parse().ok()).unwrap_or(0);
                let (n, series): (usize, usize) = (n(), n());
                let said = crate::desktop::galleryapp::shell(&alloc::format!("demo {n} {series}"));
                if !said.is_empty() {
                    println!("cam demo: {said}");
                }
            }
            Some("ir") => match words.next() {
                Some("off") => crate::camera::ir_off(),
                Some("shot") => crate::camera::ir_capture(0, words.next() == Some("bars")),
                Some("live") => crate::camera::ir_capture(words.next().and_then(|w| w.parse().ok()).unwrap_or(10), false),
                _ => crate::camera::ir_on(),
            },
            Some("shot") => {
                let rest: Vec<&str> = words.collect();
                let bars = rest.contains(&"bars");
                let nums: Vec<u32> = rest.iter().filter_map(|w| w.parse().ok()).collect();
                crate::camera::shot(bars, nums.first().copied().unwrap_or(1000), nums.get(1).copied().unwrap_or(8) as u16);
            }
            _ => crate::camera::info(),
        },
        "sysfiles" => crate::sysfiles::info(),
        "drivers" => crate::drivers::info(),
        "privacy" => crate::privacy::command(line.trim_start().strip_prefix("privacy").unwrap_or("")),
        "sensors" => match words.next() {
            Some("on") => crate::ish::switch_on(),
            Some("show") => crate::ish::show(),
            // A pretend light sensor (QEMU tests).
            Some("light") if !crate::ish::running() => crate::ish::pretend_light(words.next().and_then(|w| w.parse().ok()).unwrap_or(0)),
            Some("watch") => crate::ish::watch(words.next().and_then(|w| w.parse().ok()).unwrap_or(10)),
            _ => crate::ish::info(),
        },
        "acpi" if words.next() == Some("dump") => crate::probe::dump_aml(),
        "usb" => {
            for line in crate::xhci::REPORT.lock().iter() {
                println!("{line}");
            }
        }
        "face" => match words.next() {
            Some("enrol") | Some("enroll") => crate::face::enrol(),
            Some("improve") => crate::face::improve(),
            Some("shot") => crate::face::shot(),
            Some("preview") => crate::face::preview(words.next().and_then(|w| w.parse().ok()).unwrap_or(60)),
            Some("stop") => crate::face::stop(),
            Some("unlearn") => crate::face::forget_learnt(),
            Some("demo") => match words.next() {
                Some("data") => crate::face::demo_data(),
                Some("clear") => crate::face::demo_clear(),
                w => crate::face::demo(w.and_then(|w| w.parse().ok()).unwrap_or(1)),
            },
            Some("debug") => {
                let on = !matches!(words.next(), Some("off"));
                crate::face::DEBUG.store(on, core::sync::atomic::Ordering::Relaxed);
                println!("face: detection log {}", if on { "on" } else { "off" });
            }
            Some("test") => crate::face::test_picture(words.next().unwrap_or("FACE.PGM")),
            Some("limit") => match words.next().and_then(|w| w.parse::<f32>().ok()) {
                Some(v) => crate::face::set_limit(v),
                None => println!("face limit N: accept a look whose similarity is at least N (0.2-0.9)"),
            },
            Some("check") => {
                let _ = crate::face::check();
            }
            Some("forget") => crate::face::forget(),
            _ => crate::face::info(),
        },
        "osk" => {
            let (mode, text) = match words.next() {
                Some("on") => (1, "always shown"),
                Some("off") => (2, "hidden"),
                Some("auto") => (0, "hidden while the Bluetooth keyboard is connected"),
                _ => {
                    let m = OSK_MODE.load(core::sync::atomic::Ordering::Relaxed);
                    let shown = if keyboard_top().is_some() { "shown" } else { "hidden" };
                    let bt = if crate::bluetooth::keyboard_connected() { "connected" } else { "not connected" };
                    println!("on-screen keyboard: {} mode, now {shown}; Bluetooth keyboard {bt} (osk auto | on | off)", ["auto", "on", "off"][m as usize]);
                    return;
                }
            };
            set_osk_mode(mode);
            println!("on-screen keyboard: {text}");
        }
        "bt" => match words.next() {
            Some("scan") => crate::bluetooth::scan(),
            Some("pair") => crate::bluetooth::pair(),
            Some("fw") => crate::bluetooth::firmware(),
            Some("forget") => crate::bluetooth::forget(),
            Some("keys") => crate::bluetooth::special_keys(),
            // `bt media HEX`: as if a keyboard's media key was pressed and let go (tests).
            Some("media") => {
                if let Some(usage) = words.next().and_then(|w| u16::from_str_radix(w.trim_start_matches("0x"), 16).ok()) {
                    let mut keys = Vec::new();
                    xhci::media(&[usage], true, &mut keys);
                    xhci::media(&[], false, &mut keys);
                    keys.into_iter().for_each(crate::input::key);
                }
            }
            Some("speaker") => crate::bluetooth::speaker::shell(&words.collect::<Vec<_>>()),
            Some(v @ ("disconnect" | "connect" | "auto" | "rename" | "set")) => {
                let rest: Vec<&str> = words.collect();
                crate::bluetooth::ui_command(&alloc::format!("{v} {}", rest.join(" ")));
            }
            _ => crate::bluetooth::info(),
        },
        "draw" => match words.next() {
            Some("stats") => println!("{}", crate::desktop::drawapp::WIN.link.stats("draw")),
            _ => crate::desktop::show(crate::desktop::View::Draw),
        },
        "edit" => match words.next() {
            Some("stats") => println!("{}", crate::desktop::editapp::WIN.link.stats("edit")),
            _ => crate::desktop::show(crate::desktop::View::Editor),
        },
        "music" => crate::desktop::show(crate::desktop::View::Music),
        "video" => crate::desktop::show(crate::desktop::View::Video),
        "lock" => crate::desktop::lock_command(words.next()),
        "theme" => crate::theme::command(&words.collect::<Vec<_>>().join(" ")),
        "wallpaper" => crate::wallpaper::command(&words.collect::<Vec<_>>().join(" ")),
        "photos" => crate::photos::command(&words.collect::<Vec<_>>().join(" ")),
        "rotate" => crate::desktop::rotate_command(words.next()),
        // tap X Y [X2 Y2], X Y ...: fake finger taps (or drags), 1.5 s apart, for testing
        // the interface remotely.
        // `later MS COMMAND`: run a command after a while (tests from the PC that
        // need another app in front first).
        "later" => {
            let ms: u64 = words.next().and_then(|w| w.parse().ok()).unwrap_or(0);
            let rest = String::from(words.collect::<Vec<_>>().join(" "));
            crate::sched::spawn(move || {
                crate::sched::sleep_ms(ms);
                if !crate::term::interrupted() {
                    run(&rest);
                }
            });
        }
        // `hold X Y MS`: a finger resting still, then lifting (long press).
        "hold" => {
            let n: Vec<i32> = words.filter_map(|w| w.parse().ok()).collect();
            if n.len() >= 3 {
                handle(TouchEvent::Down { slot: 8, x: n[0], y: n[1] });
                crate::sched::sleep_ms(n[2].clamp(0, 10_000) as u64);
                // (`hold X Y MS X2 Y2`: then it slides there.)
                if n.len() >= 5 {
                    for k in 1..=10 {
                        handle(TouchEvent::Move { slot: 8, x: n[0] + (n[3] - n[0]) * k / 10, y: n[1] + (n[4] - n[1]) * k / 10 });
                        crate::sched::sleep_ms(30);
                    }
                }
                handle(TouchEvent::Up { slot: 8 });
            }
        }
        // `click X Y`: the mouse's button there (`tap` is a finger).
        "click" => {
            let n: Vec<i32> = words.filter_map(|w| w.parse().ok()).collect();
            if n.len() >= 2 {
                handle(TouchEvent::Down { slot: POINTER_SLOT, x: n[0], y: n[1] });
                crate::sched::sleep_ms(60);
                handle(TouchEvent::Up { slot: POINTER_SLOT });
            }
        }
        // `wheel X Y UP [RIGHT]`: the wheel, or two fingers on a touchpad, there.
        "wheel" => {
            let n: Vec<i32> = words.filter_map(|w| w.parse().ok()).collect();
            if n.len() >= 3 {
                crate::desktop::wheel(n[0], n[1], n[2]);
                (0..n.get(3).map_or(0, |v| v.abs())).for_each(|_| {
                    crate::desktop::pan(n[0], n[1], n[3].signum());
                    crate::sched::sleep_ms(30);
                });
            }
        }
        // `rclick X Y`: a right click (as a touchpad's right button gives).
        "rclick" => {
            let n: Vec<i32> = words.filter_map(|w| w.parse().ok()).collect();
            if n.len() >= 2 {
                right_click(n[0], n[1]);
            }
        }
        // `hover X Y`: the touchpad's pointer goes there and rests.
        "hover" => {
            let n: Vec<i32> = words.filter_map(|w| w.parse().ok()).collect();
            if n.len() >= 2 {
                framebuffer::with_console(|c| c.set_pointer(Some((n[0].max(0) as usize, n[1].max(0) as usize))));
                crate::desktop::hover(n[0], n[1]);
                crate::desktop::tips::hover(n[0], n[1]);
            }
        }
        // `dtap X Y`: a double tap.
        "dtap" => {
            let n: Vec<i32> = words.filter_map(|w| w.parse().ok()).collect();
            if n.len() >= 2 {
                for k in 0..2 {
                    if k > 0 {
                        crate::sched::sleep_ms(120);
                    }
                    handle(TouchEvent::Down { slot: 9, x: n[0], y: n[1] });
                    crate::sched::sleep_ms(60);
                    handle(TouchEvent::Up { slot: 9 });
                }
            }
        }
        // `multi X Y X Y ... -> X Y X Y ...`: several fingers down at the first points,
        // sliding together to the second ones, then lifting (gesture tests). More `->`:
        // further points on the way, each held for half a second first.
        // `multi blind ...`: until the second leg, the panel doesn't know the heights.
        "multi" => {
            let rest: Vec<&str> = words.collect();
            let rest = rest.join(" ");
            let blind = rest.starts_with("blind");
            let mut parts = rest.split("->");
            let pts = |s: &str| -> Vec<(i32, i32)> {
                let n: Vec<i32> = s.split_whitespace().filter_map(|w| w.parse().ok()).collect();
                n.chunks(2).filter(|c| c.len() == 2).map(|c| (c[0], c[1])).collect()
            };
            let mut a = pts(parts.next().unwrap_or(""));
            let legs: Vec<Vec<(i32, i32)>> = parts.map(pts).collect();
            if a.is_empty() || legs.is_empty() || legs.iter().any(|b| b.len() != a.len()) {
                println!("multi X Y X Y ... -> X Y X Y ... [-> X Y X Y ...]");
                return;
            }
            for (k, p) in a.iter().enumerate() {
                crate::touch::set_blind(10 + k, blind);
                handle(TouchEvent::Down { slot: 10 + k, x: p.0, y: p.1 });
                crate::sched::sleep_ms(10);
            }
            for (n, b) in legs.into_iter().enumerate() {
                if n > 0 {
                    crate::sched::sleep_ms(500);
                    for k in 0..a.len() {
                        crate::touch::set_blind(10 + k, false);
                    }
                }
                // The later ones quicker, as when the panel puts a height right.
                let steps = if n == 0 { 12 } else { 4 };
                for step in 1..=steps {
                    crate::sched::sleep_ms(16);
                    for (k, (p, q)) in a.iter().zip(&b).enumerate() {
                        handle(TouchEvent::Move { slot: 10 + k, x: p.0 + (q.0 - p.0) * step / steps, y: p.1 + (q.1 - p.1) * step / steps });
                    }
                }
                a = b;
            }
            crate::sched::sleep_ms(30);
            for k in 0..a.len() {
                handle(TouchEvent::Up { slot: 10 + k });
            }
        }
        "tap" => {
            let rest: Vec<&str> = words.collect();
            let rest = rest.join(" ");
            for (k, group) in rest.split(',').enumerate() {
                let n: Vec<i32> = group.split_whitespace().filter_map(|w| w.parse().ok()).collect();
                if n.len() < 2 {
                    println!("tap X Y [X2 Y2 [HOLD_MS]], X Y ...");
                    return;
                }
                if k > 0 {
                    crate::sched::sleep_ms(1500);
                }
                if crate::term::interrupted() {
                    return;
                }
                let slot = 9;
                handle(TouchEvent::Down { slot, x: n[0], y: n[1] });
                if n.len() >= 4 {
                    for k in 1..=10 {
                        crate::sched::sleep_ms(15);
                        let (x, y) = (n[0] + (n[2] - n[0]) * k / 10, n[1] + (n[3] - n[1]) * k / 10);
                        handle(TouchEvent::Move { slot, x, y });
                    }
                }
                // Optional fifth number: hold before lifting (ms), for screenshots.
                crate::sched::sleep_ms(n.get(4).map_or(50, |&h| h.clamp(0, 10_000) as u64));
                handle(TouchEvent::Up { slot });
            }
        }
        "idle" => {
            // idle [dim|battery|plugged|grace SECONDS | low on|off]
            use crate::idle::{describe, get, set, Timer};
            let what = words.next();
            let n: Option<u32> = words.next().and_then(|w| match w {
                "on" => Some(1),
                "off" => Some(0),
                w => w.parse().ok(),
            });
            match (what, n) {
                (Some("dim"), Some(v)) => set(Timer::Dim, v),
                (Some("battery"), Some(v)) => set(Timer::Battery, v),
                (Some("plugged"), Some(v)) => set(Timer::Plugged, v),
                (Some("grace"), Some(v)) => set(Timer::Grace, v),
                (Some("low"), Some(v)) => crate::idle::set_low_power(v != 0),
                (None, _) => {}
                _ => {
                    println!("idle [dim|battery|plugged|grace SECONDS | low on|off]");
                    return;
                }
            }
            let (dim, sleep) = crate::idle::effective();
            println!(
                "idle {} s; dim after {} (now {}), sleep after {} on battery, {} plugged in (now {}); {}; Low Power Mode {}{}",
                crate::idle::idle_secs(),
                describe(get(Timer::Dim)),
                describe(dim),
                describe(get(Timer::Battery)),
                describe(get(Timer::Plugged)),
                describe(sleep),
                match get(Timer::Grace) {
                    // 0: locked as it goes to sleep (desktop::before_sleep).
                    0 => alloc::string::String::from("locks as it goes to sleep"),
                    g => alloc::format!("locks if asleep {} or more", describe(g)),
                },
                if crate::idle::low_power() { "on" } else { "off" },
                if crate::idle::dimmed() { "; dimmed" } else { "" },
            );
        }
        "night" => crate::prefs::command(words.next().unwrap_or("")),
        "gpu" => match words.next() {
            // gpu test [0-5]: stop after a step (0 memory only, 1 memory + table, 2 engine registers,
            // 3 empty run, 4 fill/copy in test memory, 5 = all, maps the screen).
            Some("test") => println!("{}", crate::gpu::test(words.next().and_then(|w| w.parse().ok()).unwrap_or(6))),
            Some("show") => println!("{}", crate::gpu::show()),
            Some("bench") => println!("{}", crate::gpu::bench()),
            // gpu frames on|cpu|off: tear-free frame clock (GPU, or processor copies).
            Some("ggtt") => println!("{}", crate::gpu::ggtt_report()),
            // gpu rtest [1-7]: render engine; 5 = our own GPU program, 6 = fade check, 7 = fade speed.
            Some("rtest") => println!("{}", crate::gpu::rtest(words.next().and_then(|w| w.parse().ok()).unwrap_or(6))),
            // gpu ctxtest [hang]: a program's own GPU context (48-bit addresses) beside the
            // compositor; `hang` also checks that an endless batch is reset and banned.
            Some("ctxtest") => println!("{}", crate::gpu::ctx::selftest(words.next() == Some("hang"))),
            Some("ctx") => println!("{}", crate::gpu::ctx::stats()),
            // `gpu rc6 [on|nopg|off]`: its power saving, off for good once a program used the chip.
            Some("rc6") => println!("{}", crate::gpu::ctx::rc6_command(words.next().unwrap_or(""))),
            // gpu cursor on|off: the display's cursor plane draws the pointer.
            Some("cursor") => println!("{}", crate::gpu::cursor(words.next().unwrap_or("info"))),
            Some("layers") => println!("{}", crate::gpu::layers::info()),
            Some("uses") => match (words.next().and_then(|w| w.parse::<usize>().ok()), words.next()) {
                (Some(k), Some(v @ ("on" | "off"))) => {
                    crate::gpu::uses::set(k, v == "on");
                    println!("{}", crate::gpu::uses::report());
                }
                _ => println!("{}", crate::gpu::uses::report()),
            },
            Some("drm") => println!("{}", crate::gpu::drm::info()),
            Some("present") => println!("{}", crate::desktop::present_report()),
            Some("compose") => println!("{}", crate::gpu::compose_setup()),
            // gpu frost [bench|clock on|off]: menu glass on the GPU (check, speed, top clock).
            Some("frost") => match words.next() {
                Some("bench") => println!("{}", crate::gpu::frost_bench()),
                Some("clock") => {
                    let on = words.next() != Some("off");
                    crate::gpu::FROST_TOP_CLOCK.store(on, core::sync::atomic::Ordering::Relaxed);
                    println!("frost: GPU top clock while frosting {}", if on { "on" } else { "off" });
                }
                _ => println!("{}", crate::gpu::frost_setup()),
            },
            // gpu l3 on|off: our GPU programs use the GPU's L3 cache (off: coherent with the processor).
            Some("l3") => {
                if let Some(w) = words.next() {
                    crate::gpu::L3_CACHED.store(w != "off", core::sync::atomic::Ordering::Relaxed);
                }
                println!("GPU programs' L3 cache {}", if crate::gpu::L3_CACHED.load(core::sync::atomic::Ordering::Relaxed) { "on" } else { "off (reads always see what the processor wrote)" });
            }
            // gpu progpic [on|off|check]: programs' pictures copied to the screen by the GPU.
            Some("progpic") => println!("{}", crate::gpu::progpic::command(words.next())),
            Some("frames") => println!("{}", crate::gpu::frames(words.next().unwrap_or("info"))),
            Some("on") => println!("{}", crate::gpu::set_enabled(true)),
            Some("off") => println!("{}", crate::gpu::set_enabled(false)),
            Some("min") => match words.next().and_then(|w| w.parse().ok()) {
                Some(n) => println!("{}", crate::gpu::set_min(n)),
                None => println!("gpu min PIXELS"),
            },
            _ => println!("{}", crate::gpu::info()),
        },
        "uptime" => {
            let s = time::uptime_ms() / 1000;
            println!("up {} min {} s", s / 60, s % 60);
        }
        "echo" => {
            let rest: Vec<&str> = words.collect();
            println!("{}", rest.join(" "));
        }
        "clear" => {
            crate::term::clear();
        }
        "power" => match words.next() {
            Some("menu") => crate::desktop::power_menu(),
            Some("last") => println!("power: last reset: {}", crate::power::last_reset()),
            Some(w @ ("brighter" | "dimmer")) => crate::desktop::levels::brightness_step(w == "brighter"),
            Some("pins") => crate::acpi::watch_pins(words.next().and_then(|s| s.parse().ok()).unwrap_or(20).min(120)),
            Some("backlight") => println!("{}", crate::power::pretend_backlight(words.next().and_then(|w| w.parse().ok()))),
            Some("buttons") => println!("{}", crate::ec::command(words.next(), words.next())),
            // It has no end: in the Terminal it runs until Ctrl+C.
            Some("watch") if crate::term::speaking() => crate::acpi::watch_gpio_pads(),
            Some("watch") => {
                crate::sched::spawn_named("GPIO watch", crate::acpi::watch_gpio_pads);
            }
            Some("meter") => println!("{}", crate::power::meter(2000)),
            Some("demo") => println!("{}", crate::power::demo()),
            Some("battery") => println!("{}", crate::battery::raw()),
            Some("usb") => match words.next() {
                // power usb test [eps]: suspend USB for 5 s while awake, then resume (diagnostics).
                Some("test") => {
                    let ports = words.next() != Some("eps");
                    crate::xhci::SUSPEND_PORTS.store(ports, core::sync::atomic::Ordering::Relaxed);
                    println!("USB test: suspending {} for 5 s", if ports { "endpoints and ports" } else { "endpoints only" });
                    crate::sched::sleep_ms(300);
                    let a = crate::xhci::suspend();
                    println!("USB suspended: {a}");
                    crate::sched::sleep_ms(5000);
                    let b = crate::xhci::resume();
                    println!("USB resumed: {b}");
                    crate::xhci::SUSPEND_PORTS.store(true, core::sync::atomic::Ordering::Relaxed);
                }
                Some("eps") => {
                    crate::xhci::SUSPEND_PORTS.store(false, core::sync::atomic::Ordering::Relaxed);
                    println!("{}", crate::power::set_usb_in_sleep(true));
                }
                w => {
                    crate::xhci::SUSPEND_PORTS.store(true, core::sync::atomic::Ordering::Relaxed);
                    println!("{}", crate::power::set_usb_in_sleep(w == Some("stop")));
                }
            },
            Some("dc") => println!("{}", crate::power::set_sleep_dc(words.next().and_then(|w| w.parse().ok()).unwrap_or(0))),
            Some("pcie") => println!("{}", crate::power::pcie_info()),
            Some("display") => println!("{}", crate::power::display_info()),
            Some("log") => println!("{}", crate::power::log_text()),
            Some("pipe") => println!("{}", crate::power::set_sleep_pipe(words.next().and_then(|w| w.parse().ok()).unwrap_or(0))),
            Some("aspm") => println!("{}", crate::power::set_aspm(words.next() != Some("off"))),
            Some("pch") => println!("{}", crate::power::pch_info()),
            Some("ltr") => println!("{}", crate::power::ltr_ignore(words.next() == Some("ignore"))),
            Some("idle") => match words.next() {
                Some("hlt") => println!("{}", crate::power::set_idle(false)),
                _ => println!("{}", crate::power::set_idle(true)),
            },
            _ => println!("{}", crate::acpi::power_info()),
        },
        "sleep" => {
            // `sleep 30`: wake by itself after 30 s (for tests where nothing can wake it).
            if let Some(secs) = words.next().and_then(|w| w.parse::<u64>().ok()) {
                crate::sched::spawn(move || {
                    crate::sched::sleep_ms(secs * 1000);
                    crate::power::wake();
                });
            }
            crate::power::sleep()
        }
        "wake" => crate::power::wake(),
        "shutdown" => {
            println!("Switching off ({})...", crate::acpi::power_summary());
            if !crate::bootanim::farewell(false) {
                time::busy_wait_us(500_000);
            }
            shutdown();
        }
        // Restart, and let the firmware start Windows 10 this once.
        "windows" => match crate::ssdinstall::next_start_windows() {
            Ok(()) => {
                println!("Restarting into Windows...");
                crate::desktop::remember_open_apps();
                if !crate::bootanim::farewell(true) {
                    time::busy_wait_us(300_000);
                }
                reboot();
            }
            Err(e) => println!("windows: {e}"),
        },
        "reboot" => {
            println!("Restarting...");
            crate::desktop::remember_open_apps();
            if !crate::bootanim::farewell(true) {
                time::busy_wait_us(300_000);
            }
            reboot();
        }
        // `anim boot|down|restart`: play the start-up or shutdown animation now.
        "anim" => crate::bootanim::command(words.next().unwrap_or("")),
        // `settings [page]`: open Settings (at account, wifi, display, lock, ...).
        "settings" => {
            let page = words.next().unwrap_or("");
            crate::desktop::open_settings(page);
            if page == "apps" {
                let rest = line.trim_start().strip_prefix("settings").unwrap_or("").trim_start();
                let rest = rest.strip_prefix("apps").unwrap_or("").trim();
                if !rest.is_empty() {
                    crate::desktop::settings::apps_command(rest);
                }
            }
        }
        "clip" | "shot" | "snip" | "shotedit" | "sendfile" => crate::desktop::clipui::command(cmd, line.trim_start().strip_prefix(cmd).unwrap_or("")),
        "net" => crate::net::info(),
        "swap" => crate::swap::command(line.trim_start().strip_prefix("swap").unwrap_or("")),
        "firewall" => crate::firewall::command(line.trim_start().strip_prefix("firewall").unwrap_or("")),
        "inet" => crate::inet::command(line.trim_start().strip_prefix("inet").unwrap_or("")),
        "stick" if words.next() == Some("files") => crate::disks::saves().iter().for_each(|l| crate::println!("{l}")),
        "stick" => crate::fat::info(),
        "scan" => crate::malscan::command(line.trim_start().strip_prefix("scan").unwrap_or("")),
        "store" => crate::store::command(line.trim_start().strip_prefix("store").unwrap_or("")),
        "install" => crate::install::install_command(line.trim_start().strip_prefix("install").unwrap_or("")),
        "apps" => crate::install::apps_command(line.trim_start().strip_prefix("apps").unwrap_or("")),
        "win" => crate::user::shell_command(line.trim_start().strip_prefix("win").unwrap_or("")),
        "wine" => crate::nt::process::command(line.trim_start().strip_prefix("wine").unwrap_or("")),
        "update" => match words.next() {
            // `update card TEXT`: show the Software Update card (for checking its look).
            Some("card") => {
                let t = words.collect::<Vec<_>>().join(" ");
                crate::sched::spawn(move || crate::desktop::update_status(&t, Some(40)));
            }
            Some("status") => crate::safeupdate::status(),
            // New versions over the internet (Settings > About > Update).
            Some("wifi") => crate::sysupdate::command(words.next()),
            _ => crate::net::request_update(),
        },
        "wifi" => match words.next() {
            Some("scan") => crate::wifi::scan_command(),
                Some("connect") => crate::wifi::connect_command(&words.collect::<Vec<_>>().join(" ")),
                Some("forget") if line.split_whitespace().count() <= 2 => crate::wifi::forget_command(),
            Some(v @ ("off" | "on" | "disconnect" | "test" | "rescan" | "auto" | "ip" | "dns" | "hidden" | "forget")) => {
                let rest: Vec<&str> = words.collect();
                crate::wifi::ui_command(&alloc::format!("{v} {}", rest.join(" ")));
            }
            _ => crate::wifi::command(),
        },
        _ => println!("unknown command '{cmd}', try help"),
    }
}

/// QEMU has no touchscreen, so this feature fakes taps to exercise the keyboard.
#[cfg(feature = "ui-demo")]
pub fn demo() {
    crate::sched::sleep_ms(500);
    for cmd in ["help", "mem", "cpu"] {
        let mut text: Vec<char> = cmd.chars().collect();
        text.push('\n');
        for ch in text {
            let target = {
                let g = UI.lock();
                let ui = g.as_ref().expect("ui");
                ui.keys.iter().find(|k| match k.kind {
                    Kind::Char(l, _) => l == ch,
                    Kind::Key(xhci::Key::Enter) => ch == '\n',
                    _ => false,
                }).map(|k| ((k.x + k.w / 2) as i32, (k.y + k.h / 2) as i32))
            };
            if let Some((x, y)) = target {
                handle(TouchEvent::Down { slot: 1, x, y });
                crate::sched::sleep_ms(60);
                handle(TouchEvent::Up { slot: 1 });
                crate::sched::sleep_ms(40);
            }
        }
    }
    // Hold a key down so the screenshot shows the pressed state.
    let g = UI.lock();
    let k = g.as_ref().expect("ui").keys[14];
    drop(g);
    handle(TouchEvent::Down { slot: 2, x: (k.x + 5) as i32, y: (k.y + 5) as i32 });
}
