//! user32: window classes, windows, the message queue, painting, timers and input.
//!
//! One message queue for the program (GUI programs nearly always draw from one
//! thread). Window procedures are plain calls. Child windows draw into their
//! top-level window's surface at their offset, clipped to themselves.

use crate::gdi::{self, Handle, Rect};
use crate::{astr, ctl, now, put_a, put_w, to_string, wstr};
use crate::{LzGuiCreate, LzGuiBuffer, LzGuiDestroy, LzGuiEvent, LzGuiPresent, LzGuiResize, LzGuiShow, LzGuiTitle};
use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec;
use alloc::vec::Vec;
use core::ffi::c_void;

pub type WndProc = unsafe extern "system" fn(usize, u32, usize, isize) -> isize;

pub const WM_CREATE: u32 = 0x01;
pub const WM_DESTROY: u32 = 0x02;
pub const WM_SIZE: u32 = 0x05;
pub const WM_ACTIVATE: u32 = 0x06;
pub const WM_SETFOCUS: u32 = 0x07;
pub const WM_KILLFOCUS: u32 = 0x08;
pub const WM_ENABLE: u32 = 0x0A;
pub const WM_SETTEXT: u32 = 0x0C;
pub const WM_GETTEXT: u32 = 0x0D;
pub const WM_GETTEXTLENGTH: u32 = 0x0E;
pub const WM_PAINT: u32 = 0x0F;
pub const WM_CLOSE: u32 = 0x10;
pub const WM_QUIT: u32 = 0x12;
pub const WM_ERASEBKGND: u32 = 0x14;
pub const WM_SHOWWINDOW: u32 = 0x18;
pub const WM_SETFONT: u32 = 0x30;
pub const WM_GETFONT: u32 = 0x31;
pub const WM_NCCREATE: u32 = 0x81;
pub const WM_NCDESTROY: u32 = 0x82;
pub const WM_KEYDOWN: u32 = 0x100;
pub const WM_KEYUP: u32 = 0x101;
pub const WM_CHAR: u32 = 0x102;
pub const WM_COMMAND: u32 = 0x111;
pub const WM_TIMER: u32 = 0x113;
pub const WM_MOUSEMOVE: u32 = 0x200;
pub const WM_LBUTTONDOWN: u32 = 0x201;
pub const WM_LBUTTONUP: u32 = 0x202;
pub const WM_MOUSEWHEEL: u32 = 0x20A;

pub const WS_CHILD: u32 = 0x4000_0000;
pub const WS_VISIBLE: u32 = 0x1000_0000;
pub const WS_DISABLED: u32 = 0x0800_0000;

pub struct Class {
    pub name: Vec<u16>,
    pub atom: u16,
    pub proc_: WndProc,
    pub style: u32,
    pub brush: Handle,
    pub extra: i32,
    pub unicode: bool,
}

pub struct Win {
    pub class: usize,
    pub proc_: WndProc,
    pub parent: usize,
    pub children: Vec<usize>,
    pub style: u32,
    pub exstyle: u32,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub text: Vec<u16>,
    pub id: usize,
    pub user: usize,
    pub extra: Vec<u8>,
    pub surface: u64,
    pub pixels: *mut u32,
    pub invalid: Option<Rect>,
    pub erase: bool,
    pub unicode: bool,
    pub font: Handle,
    pub dirty: bool,
    /// Built-in controls keep their state here.
    pub ctl: ctl::State,
}

#[derive(Clone, Copy)]
pub struct Msg {
    pub hwnd: usize,
    pub msg: u32,
    pub w: usize,
    pub l: isize,
    pub time: u32,
}

struct Timer {
    hwnd: usize,
    id: usize,
    ms: u64,
    next: u64,
    proc_: usize,
}

pub struct Gui {
    pub classes: Vec<Class>,
    pub wins: BTreeMap<usize, Win>,
    next_win: usize,
    queue: VecDeque<Msg>,
    timers: Vec<Timer>,
    next_timer: usize,
    quit: Option<i32>,
    pub focus: usize,
    pub capture: usize,
    pub active: usize,
    pointer_down: bool,
    pub pointer: (i32, i32),
}

static mut GUI: Option<Gui> = None;

pub fn g() -> &'static mut Gui {
    unsafe {
        if GUI.is_none() {
            GUI = Some(Gui {
                classes: Vec::new(),
                wins: BTreeMap::new(),
                next_win: 0x1_0000,
                queue: VecDeque::new(),
                timers: Vec::new(),
                next_timer: 0x7000,
                quit: None,
                focus: 0,
                capture: 0,
                active: 0,
                pointer_down: false,
                pointer: (0, 0),
            });
            ctl::register_classes();
        }
        GUI.as_mut().unwrap()
    }
}

pub fn win(h: usize) -> Option<&'static mut Win> {
    g().wins.get_mut(&h)
}

fn upper(name: &[u16]) -> Vec<u16> {
    name.iter().map(|&c| if (b'a' as u16..=b'z' as u16).contains(&c) { c - 32 } else { c }).collect()
}

/// Class name pointer (or atom) -> class index.
unsafe fn find_class(name: usize, wide: bool) -> Option<usize> {
    if name < 0x10000 {
        return g().classes.iter().position(|c| c.atom as usize == name);
    }
    let n = upper(&if wide { wstr(name as *const u16, -1) } else { astr(name as *const u8, -1) });
    g().classes.iter().position(|c| c.name == n)
}

pub fn add_class(name: &str, proc_: WndProc, brush: Handle, unicode: bool) -> u16 {
    let w: Vec<u16> = name.encode_utf16().collect();
    let gui = g();
    let atom = 0xC000 + gui.classes.len() as u16;
    gui.classes.push(Class { name: upper(&w), atom, proc_, style: 0, brush, extra: 0, unicode });
    atom
}

// ---- Structure of windows ----------------------------------------------------------------

pub fn root(mut h: usize) -> usize {
    while let Some(w) = win(h) {
        if w.parent == 0 || w.style & WS_CHILD == 0 {
            return h;
        }
        h = w.parent;
    }
    h
}

/// (pixels, width, height, x/y of the window's (0,0) on them, its visible part there).
pub fn surface_of(h: usize) -> Option<(*mut u32, i32, i32, i32, i32, Rect)> {
    let r = root(h);
    let rw = win(r)?;
    if rw.pixels.is_null() {
        return None;
    }
    let (sw, sh, px) = (rw.w, rw.h, rw.pixels);
    let mut clip = Rect::new(0, 0, sw, sh);
    let mut chain = Vec::new();
    let mut c = h;
    while c != r {
        let w = win(c)?;
        chain.push((w.x, w.y, w.w, w.h));
        c = w.parent;
    }
    let (mut ox, mut oy) = (0, 0);
    for &(x, y, w, hh) in chain.iter().rev() {
        ox += x;
        oy += y;
        clip = clip.and(Rect::new(ox, oy, ox + w, oy + hh));
    }
    Some((px, sw, sh, ox, oy, clip))
}

/// Something was drawn into window `h`: its surface goes on screen at the next chance.
pub fn touched(h: usize) {
    if h != 0 {
        if let Some(w) = win(root(h)) {
            w.dirty = true;
        }
    }
}

fn present_all() {
    for w in g().wins.values_mut() {
        if w.dirty && w.surface != 0 {
            w.dirty = false;
            unsafe { LzGuiPresent(w.surface) };
        }
    }
}

fn visible(h: usize) -> bool {
    let mut c = h;
    while let Some(w) = win(c) {
        if w.style & WS_VISIBLE == 0 {
            return false;
        }
        if w.parent == 0 || w.style & WS_CHILD == 0 {
            return true;
        }
        c = w.parent;
    }
    false
}

/// Mark (part of) a window, and the children in it, for repainting.
pub fn invalidate(h: usize, r: Option<Rect>, erase: bool) {
    let Some(w) = win(h) else { return };
    let full = Rect::new(0, 0, w.w, w.h);
    let r = r.unwrap_or(full).and(full);
    if r.empty() {
        return;
    }
    w.invalid = Some(w.invalid.map_or(r, |o| o.union(r)));
    w.erase |= erase;
    let kids = w.children.clone();
    for k in kids {
        let Some(c) = win(k) else { continue };
        let cr = Rect::new(c.x, c.y, c.x + c.w, c.y + c.h);
        if !cr.and(r).empty() {
            invalidate(k, Some(r.off(-c.x, -c.y)), erase);
        }
    }
}

fn first_invalid(h: usize) -> Option<usize> {
    let w = win(h)?;
    if w.style & WS_VISIBLE == 0 {
        return None;
    }
    if w.invalid.is_some() {
        return Some(h);
    }
    let kids = w.children.clone();
    kids.into_iter().find_map(first_invalid)
}

/// The deepest visible, enabled window under (x, y) of top-level `h` (its coordinates).
fn hit(h: usize, x: i32, y: i32) -> (usize, i32, i32) {
    let Some(w) = win(h) else { return (h, x, y) };
    for &k in w.children.iter().rev() {
        let Some(c) = win(k) else { continue };
        if c.style & WS_VISIBLE != 0 && x >= c.x && y >= c.y && x < c.x + c.w && y < c.y + c.h {
            return hit(k, x - c.x, y - c.y);
        }
    }
    (h, x, y)
}

/// Window `h`'s offset inside its top-level window.
fn offset_in_root(h: usize) -> (i32, i32) {
    surface_of(h).map_or((0, 0), |s| (s.3, s.4))
}

// ---- Calling window procedures ---------------------------------------------------------------

pub fn send(h: usize, msg: u32, w: usize, l: isize) -> isize {
    let Some(p) = win(h).map(|x| x.proc_) else { return 0 };
    unsafe { p(h, msg, w, l) }
}

pub fn post(h: usize, msg: u32, w: usize, l: isize) {
    g().queue.push_back(Msg { hwnd: h, msg, w, l, time: now() as u32 });
}

fn lparam(x: i32, y: i32) -> isize {
    ((x as u16 as u32) | ((y as u16 as u32) << 16)) as i32 as isize
}

// ---- Events from the desktop ----------------------------------------------------------------

fn by_surface(id: u64) -> Option<usize> {
    g().wins.iter().find(|(_, w)| w.surface == id).map(|(&h, _)| h)
}

pub fn set_focus(h: usize) -> usize {
    let old = g().focus;
    if old == h {
        return old;
    }
    g().focus = h;
    if old != 0 && win(old).is_some() {
        send(old, WM_KILLFOCUS, h, 0);
    }
    if h != 0 {
        send(h, WM_SETFOCUS, old, 0);
    }
    old
}

fn event(ev: &[u8; 32]) {
    let kind = u32::from_le_bytes(ev[0..4].try_into().unwrap());
    let id = u64::from_le_bytes(ev[8..16].try_into().unwrap());
    let x = i32::from_le_bytes(ev[16..20].try_into().unwrap());
    let y = i32::from_le_bytes(ev[20..24].try_into().unwrap());
    let key = u32::from_le_bytes(ev[24..28].try_into().unwrap());
    let ch = u32::from_le_bytes(ev[28..32].try_into().unwrap());
    let Some(top) = by_surface(id) else { return };
    let gui = g();
    match kind {
        1..=3 => {
            gui.pointer = (x, y);
            let target = if gui.capture != 0 && win(gui.capture).is_some() && root(gui.capture) == top {
                let (ox, oy) = offset_in_root(gui.capture);
                (gui.capture, x - ox, y - oy)
            } else {
                hit(top, x, y)
            };
            let (t, lx, ly) = target;
            match kind {
                1 => {
                    gui.pointer_down = true;
                    if gui.active != top {
                        gui.active = top;
                    }
                    if gui.focus == 0 || root(gui.focus) != top {
                        set_focus(top);
                    }
                    gui.capture = t;
                    post(t, WM_LBUTTONDOWN, 1, lparam(lx, ly));
                }
                2 => post(t, WM_MOUSEMOVE, if gui.pointer_down { 1 } else { 0 }, lparam(lx, ly)),
                _ => {
                    gui.pointer_down = false;
                    gui.capture = 0;
                    post(t, WM_LBUTTONUP, 0, lparam(lx, ly));
                }
            }
        }
        4 | 5 | 6 => {
            let to = if gui.focus != 0 && win(gui.focus).is_some() && root(gui.focus) == top { gui.focus } else { top };
            match kind {
                4 => post(to, WM_KEYDOWN, key as usize, 1),
                5 => post(to, WM_KEYUP, key as usize, 0xC000_0001u32 as i32 as isize),
                _ => post(to, WM_CHAR, ch as usize, 1),
            }
        }
        7 => post(top, WM_CLOSE, 0, 0),
        8 => {
            let (w, h) = (x.max(1), y.max(1));
            if unsafe { LzGuiResize(id, w as u32, h as u32) } != 0 {
                if let Some(t) = win(top) {
                    t.w = w;
                    t.h = h;
                }
                send(top, WM_SIZE, 0, lparam(w, h));
                invalidate(top, None, true);
            }
        }
        9 => {
            send(top, WM_ACTIVATE, (x != 0) as usize, 0);
            if x != 0 {
                gui.active = top;
                if gui.focus == 0 || root(gui.focus) != top {
                    set_focus(top);
                }
            }
        }
        10 => {
            let to = if gui.focus != 0 && root(gui.focus) == top { gui.focus } else { top };
            let delta = (key as i32 * 120) as i16 as u16 as usize;
            post(to, WM_MOUSEWHEEL, delta << 16, lparam(x, y));
        }
        _ => {}
    }
}

// ---- The message loop ------------------------------------------------------------------------

/// The next message (waiting for one if `wait`).
fn next(wait: bool, remove: bool) -> Option<Msg> {
    loop {
        let gui = g();
        if let Some(m) = gui.queue.front().copied() {
            if remove {
                gui.queue.pop_front();
            }
            return Some(m);
        }
        if let Some(code) = gui.quit {
            if remove {
                gui.quit = None;
            }
            return Some(Msg { hwnd: 0, msg: WM_QUIT, w: code as usize, l: 0, time: now() as u32 });
        }
        // Events already waiting.
        let mut ev = [0u8; 32];
        let mut got = false;
        while unsafe { LzGuiEvent(ev.as_mut_ptr(), 0) } != 0 {
            event(&ev);
            got = true;
        }
        if got {
            continue;
        }
        // Timers that are due.
        let t = now();
        let mut fired = false;
        for tm in g().timers.iter_mut() {
            if t >= tm.next {
                tm.next = t + tm.ms.max(10);
                let (h, id, p) = (tm.hwnd, tm.id, tm.proc_);
                g().queue.push_back(Msg { hwnd: h, msg: WM_TIMER, w: id, l: p as isize, time: t as u32 });
                fired = true;
            }
        }
        if fired {
            continue;
        }
        // Windows to paint, top-level windows first, parents before children.
        let tops: Vec<usize> = g().wins.iter().filter(|(_, w)| w.style & WS_CHILD == 0).map(|(&h, _)| h).collect();
        if let Some(h) = tops.into_iter().find_map(first_invalid) {
            return Some(Msg { hwnd: h, msg: WM_PAINT, w: 0, l: 0, time: t as u32 });
        }
        present_all();
        if !wait {
            return None;
        }
        let until = g().timers.iter().map(|tm| tm.next).min();
        let ms = until.map_or(u32::MAX, |u| u.saturating_sub(now()).min(u32::MAX as u64 - 1) as u32);
        if unsafe { LzGuiEvent(ev.as_mut_ptr(), ms) } != 0 {
            event(&ev);
        }
    }
}

unsafe fn write_msg(out: *mut u8, m: &Msg) {
    if out.is_null() {
        return;
    }
    core::ptr::write_bytes(out, 0, 48);
    (out as *mut u64).write_unaligned(m.hwnd as u64);
    (out.add(8) as *mut u32).write_unaligned(m.msg);
    (out.add(16) as *mut u64).write_unaligned(m.w as u64);
    (out.add(24) as *mut i64).write_unaligned(m.l as i64);
    (out.add(32) as *mut u32).write_unaligned(m.time);
    let p = g().pointer;
    (out.add(36) as *mut i32).write_unaligned(p.0);
    (out.add(40) as *mut i32).write_unaligned(p.1);
}

unsafe fn read_msg(p: *const u8) -> Msg {
    Msg {
        hwnd: (p as *const u64).read_unaligned() as usize,
        msg: (p.add(8) as *const u32).read_unaligned(),
        w: (p.add(16) as *const u64).read_unaligned() as usize,
        l: (p.add(24) as *const i64).read_unaligned() as isize,
        time: (p.add(32) as *const u32).read_unaligned(),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetMessageW(out: *mut u8, _h: usize, _min: u32, _max: u32) -> i32 {
    let m = next(true, true).unwrap();
    write_msg(out, &m);
    (m.msg != WM_QUIT) as i32
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetMessageA(out: *mut u8, h: usize, min: u32, max: u32) -> i32 {
    GetMessageW(out, h, min, max)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn PeekMessageW(out: *mut u8, _h: usize, _min: u32, _max: u32, remove: u32) -> i32 {
    match next(false, remove & 1 != 0) {
        Some(m) => {
            write_msg(out, &m);
            1
        }
        None => 0,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn PeekMessageA(out: *mut u8, h: usize, min: u32, max: u32, remove: u32) -> i32 {
    PeekMessageW(out, h, min, max, remove)
}

#[unsafe(no_mangle)]
pub extern "system" fn WaitMessage() -> i32 {
    if let Some(m) = next(true, true) {
        g().queue.push_front(m);
    }
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn TranslateMessage(_m: *const u8) -> i32 {
    0 // characters already come as WM_CHAR
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn DispatchMessageW(m: *const u8) -> isize {
    if m.is_null() {
        return 0;
    }
    let m = read_msg(m);
    if m.msg == WM_TIMER && m.l != 0 {
        let p: unsafe extern "system" fn(usize, u32, usize, u32) = core::mem::transmute(m.l as usize);
        p(m.hwnd, WM_TIMER, m.w, now() as u32);
        return 0;
    }
    let r = send(m.hwnd, m.msg, m.w, m.l);
    if m.msg == WM_PAINT {
        // A window procedure that doesn't paint mustn't get WM_PAINT forever.
        if let Some(w) = win(m.hwnd) {
            w.invalid = None;
        }
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn DispatchMessageA(m: *const u8) -> isize {
    DispatchMessageW(m)
}

#[unsafe(no_mangle)]
pub extern "system" fn PostQuitMessage(code: i32) {
    g().quit = Some(code);
}

#[unsafe(no_mangle)]
pub extern "system" fn PostMessageW(h: usize, msg: u32, w: usize, l: isize) -> i32 {
    post(h, msg, w, l);
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn PostMessageA(h: usize, msg: u32, w: usize, l: isize) -> i32 {
    post(h, msg, w, l);
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn PostThreadMessageW(_t: u32, msg: u32, w: usize, l: isize) -> i32 {
    post(0, msg, w, l);
    1
}

/// SendMessage with text conversion between ANSI callers and Unicode windows (and
/// the other way round) for WM_SETTEXT / WM_GETTEXT.
unsafe fn send_text(h: usize, msg: u32, w: usize, l: isize, from_wide: bool) -> isize {
    let to_wide = win(h).is_some_and(|x| x.unicode);
    if from_wide == to_wide || l == 0 {
        return send(h, msg, w, l);
    }
    match msg {
        WM_SETTEXT => {
            if from_wide {
                let s = to_string(&wstr(l as *const u16, -1));
                let mut b = s.into_bytes();
                b.push(0);
                send(h, msg, w, b.as_ptr() as isize)
            } else {
                let mut v = astr(l as *const u8, -1);
                v.push(0);
                send(h, msg, w, v.as_ptr() as isize)
            }
        }
        WM_GETTEXT => {
            let text = win(h).map(|x| x.text.clone()).unwrap_or_default();
            if from_wide { put_w(&text, l as *mut u16, w) as isize } else { put_a(&text, l as *mut u8, w) as isize }
        }
        _ => send(h, msg, w, l),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SendMessageW(h: usize, msg: u32, w: usize, l: isize) -> isize {
    send_text(h, msg, w, l, true)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SendMessageA(h: usize, msg: u32, w: usize, l: isize) -> isize {
    send_text(h, msg, w, l, false)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CallWindowProcW(p: usize, h: usize, msg: u32, w: usize, l: isize) -> isize {
    if p == 0 {
        return 0;
    }
    let f: WndProc = core::mem::transmute(p);
    f(h, msg, w, l)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CallWindowProcA(p: usize, h: usize, msg: u32, w: usize, l: isize) -> isize {
    CallWindowProcW(p, h, msg, w, l)
}

// ---- Default handling -----------------------------------------------------------------------

pub unsafe fn default_proc(h: usize, msg: u32, w: usize, l: isize, wide: bool) -> isize {
    match msg {
        WM_NCCREATE => 1,
        WM_CLOSE => {
            DestroyWindow(h);
            0
        }
        WM_ERASEBKGND => {
            let brush = win(h).and_then(|x| g().classes.get(x.class)).map_or(0, |c| c.brush);
            let size = win(h).map(|x| (x.w, x.h));
            if let (Some(c), Some((ww, hh))) = (gdi::brush_handle_color(brush), size) {
                if let Some(d) = gdi::dc(w) {
                    gdi::fill_dc(d, Rect::new(0, 0, ww, hh), c);
                }
            }
            1
        }
        WM_PAINT => {
            let mut ps = [0u8; 72];
            BeginPaint(h, ps.as_mut_ptr());
            EndPaint(h, ps.as_ptr());
            0
        }
        WM_SETTEXT => {
            let text = if l == 0 { Vec::new() } else if wide { wstr(l as *const u16, -1) } else { astr(l as *const u8, -1) };
            set_text(h, text);
            1
        }
        WM_GETTEXT => {
            let text = win(h).map(|x| x.text.clone()).unwrap_or_default();
            if wide { put_w(&text, l as *mut u16, w) as isize } else { put_a(&text, l as *mut u8, w) as isize }
        }
        WM_GETTEXTLENGTH => win(h).map_or(0, |x| if wide { x.text.len() } else { to_string(&x.text).len() }) as isize,
        WM_SETFONT => {
            if let Some(x) = win(h) {
                x.font = w;
            }
            if l != 0 {
                invalidate(h, None, true);
            }
            0
        }
        WM_GETFONT => win(h).map_or(0, |x| x.font) as isize,
        _ => 0,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn DefWindowProcW(h: usize, msg: u32, w: usize, l: isize) -> isize {
    default_proc(h, msg, w, l, true)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn DefWindowProcA(h: usize, msg: u32, w: usize, l: isize) -> isize {
    default_proc(h, msg, w, l, false)
}

pub fn set_text(h: usize, text: Vec<u16>) {
    let Some(x) = win(h) else { return };
    x.text = text;
    if x.surface != 0 {
        let mut t = x.text.clone();
        t.push(0);
        unsafe { LzGuiTitle(x.surface, t.as_ptr()) };
    }
    invalidate(h, None, true);
}

// ---- Classes -----------------------------------------------------------------------------------

unsafe fn register(style: u32, proc_: usize, extra: i32, brush: Handle, name: usize, wide: bool) -> u16 {
    if proc_ == 0 || name == 0 {
        return 0;
    }
    let n = upper(&if name < 0x10000 { Vec::new() } else if wide { wstr(name as *const u16, -1) } else { astr(name as *const u8, -1) });
    let gui = g();
    if let Some(i) = gui.classes.iter().position(|c| c.name == n) {
        // Our built-in controls can be replaced; an app's own class can't twice.
        if gui.classes[i].atom < 0xC100 {
            gui.classes.remove(i);
        } else {
            return 0;
        }
    }
    let atom = 0xC100 + gui.classes.len() as u16;
    gui.classes.push(Class { name: n, atom, proc_: core::mem::transmute(proc_), style, brush, extra, unicode: wide });
    atom
}

/// WNDCLASS: style@0 proc@8 cbClsExtra@16 cbWndExtra@20 hInstance@24 hIcon@32
/// hCursor@40 hbrBackground@48 menu@56 name@64.
unsafe fn register_class(p: *const u8, ex: bool, wide: bool) -> u16 {
    if p.is_null() {
        return 0;
    }
    let base = if ex { p.add(0) } else { p };
    let style = if ex { (p.add(4) as *const u32).read_unaligned() } else { (p as *const u32).read_unaligned() };
    let r64 = |o: usize| (base.add(o) as *const u64).read_unaligned() as usize;
    let extra = (base.add(20) as *const i32).read_unaligned();
    register(style, r64(8), extra, r64(48), r64(64), wide)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn RegisterClassW(p: *const u8) -> u16 {
    register_class(p, false, true)
}
#[unsafe(no_mangle)]
pub unsafe extern "system" fn RegisterClassA(p: *const u8) -> u16 {
    register_class(p, false, false)
}
#[unsafe(no_mangle)]
pub unsafe extern "system" fn RegisterClassExW(p: *const u8) -> u16 {
    register_class(p, true, true)
}
#[unsafe(no_mangle)]
pub unsafe extern "system" fn RegisterClassExA(p: *const u8) -> u16 {
    register_class(p, true, false)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn UnregisterClassW(_name: usize, _inst: usize) -> i32 {
    1
}
#[unsafe(no_mangle)]
pub unsafe extern "system" fn UnregisterClassA(_name: usize, _inst: usize) -> i32 {
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetClassInfoExW(_inst: usize, name: usize, out: *mut u8) -> i32 {
    let Some(i) = find_class(name, true) else { return 0 };
    if !out.is_null() {
        let c = &g().classes[i];
        (out.add(8) as *mut u64).write_unaligned(c.proc_ as usize as u64);
        (out.add(48) as *mut u64).write_unaligned(c.brush as u64);
    }
    c_atom(i)
}

fn c_atom(i: usize) -> i32 {
    g().classes[i].atom as i32
}

// ---- Windows -------------------------------------------------------------------------------------

const CW_USEDEFAULT: i32 = 0x8000_0000u32 as i32;

#[allow(clippy::too_many_arguments)]
unsafe fn create(ex: u32, class: usize, name: usize, style: u32, x: i32, y: i32, w: i32, h: i32, parent: usize, menu: usize, inst: usize, param: usize, wide: bool) -> usize {
    let Some(ci) = find_class(class, wide) else { return 0 };
    let text = if name == 0 { Vec::new() } else if wide { wstr(name as *const u16, -1) } else { astr(name as *const u8, -1) };
    let child = style & WS_CHILD != 0 && parent != 0 && win(parent).is_some();
    let (sw, sh) = crate::screen();
    let (w, h) = if child {
        (w.max(0), h.max(0))
    } else {
        let w = if w == CW_USEDEFAULT || w <= 0 { (sw * 2 / 3).max(320) } else { w.min(sw) };
        let h = if h == CW_USEDEFAULT || h <= 0 { (sh * 2 / 3).max(240) } else { h.min(sh) };
        (w, h)
    };
    let (x, y) = if child { (if x == CW_USEDEFAULT { 0 } else { x }, if y == CW_USEDEFAULT { 0 } else { y }) } else { (0, 0) };
    let cls = &g().classes[ci];
    let (proc_, extra, unicode) = (cls.proc_, cls.extra.max(0) as usize, cls.unicode);
    let gui = g();
    gui.next_win += 4;
    let hwnd = gui.next_win;
    let mut surface = 0;
    let mut pixels = core::ptr::null_mut();
    if !child {
        let mut t = text.clone();
        t.push(0);
        surface = LzGuiCreate(w as u32, h as u32, t.as_ptr());
        if surface == 0 {
            return 0;
        }
        pixels = LzGuiBuffer(surface);
    }
    let parent = if child { parent } else { 0 };
    g().wins.insert(
        hwnd,
        Win {
            class: ci,
            proc_,
            parent,
            children: Vec::new(),
            style: style & !WS_VISIBLE,
            exstyle: ex,
            x,
            y,
            w,
            h,
            text,
            id: if child { menu } else { 0 },
            user: 0,
            extra: vec![0; extra],
            surface,
            pixels,
            invalid: None,
            erase: true,
            unicode,
            font: gdi::STOCK + 17 * 4,
            dirty: false,
            ctl: ctl::State::default(),
        },
    );
    if child {
        if let Some(p) = win(parent) {
            p.children.push(hwnd);
        }
    }
    // CREATESTRUCT: params@0 inst@8 menu@16 parent@24 cy@32 cx@36 y@40 x@44 style@48
    // name@56 class@64 exstyle@72.
    let mut cs = [0u8; 80];
    cs[0..8].copy_from_slice(&(param as u64).to_le_bytes());
    cs[8..16].copy_from_slice(&(inst as u64).to_le_bytes());
    cs[16..24].copy_from_slice(&(menu as u64).to_le_bytes());
    cs[24..32].copy_from_slice(&(parent as u64).to_le_bytes());
    cs[32..36].copy_from_slice(&h.to_le_bytes());
    cs[36..40].copy_from_slice(&w.to_le_bytes());
    cs[40..44].copy_from_slice(&y.to_le_bytes());
    cs[44..48].copy_from_slice(&x.to_le_bytes());
    cs[48..52].copy_from_slice(&style.to_le_bytes());
    cs[56..64].copy_from_slice(&(name as u64).to_le_bytes());
    cs[64..72].copy_from_slice(&(class as u64).to_le_bytes());
    cs[72..76].copy_from_slice(&ex.to_le_bytes());
    let csp = cs.as_ptr() as isize;
    if send(hwnd, WM_NCCREATE, 0, csp) == 0 || send(hwnd, WM_CREATE, 0, csp) == -1 {
        DestroyWindow(hwnd);
        return 0;
    }
    if win(hwnd).is_none() {
        return 0;
    }
    send(hwnd, WM_SIZE, 0, lparam(w, h));
    if style & WS_VISIBLE != 0 {
        ShowWindow(hwnd, 5);
    }
    hwnd
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateWindowExW(ex: u32, class: usize, name: usize, style: u32, x: i32, y: i32, w: i32, h: i32, parent: usize, menu: usize, inst: usize, param: usize) -> usize {
    create(ex, class, name, style, x, y, w, h, parent, menu, inst, param, true)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateWindowExA(ex: u32, class: usize, name: usize, style: u32, x: i32, y: i32, w: i32, h: i32, parent: usize, menu: usize, inst: usize, param: usize) -> usize {
    create(ex, class, name, style, x, y, w, h, parent, menu, inst, param, false)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn DestroyWindow(h: usize) -> i32 {
    if win(h).is_none() {
        return 0;
    }
    send(h, WM_DESTROY, 0, 0);
    let kids = win(h).map(|w| w.children.clone()).unwrap_or_default();
    for k in kids {
        DestroyWindow(k);
    }
    send(h, WM_NCDESTROY, 0, 0);
    let Some(w) = g().wins.remove(&h) else { return 1 };
    if w.surface != 0 {
        LzGuiDestroy(w.surface);
    }
    if let Some(p) = win(w.parent) {
        p.children.retain(|&c| c != h);
        invalidate(w.parent, Some(Rect::new(w.x, w.y, w.x + w.w, w.y + w.h)), true);
    }
    let gui = g();
    gui.queue.retain(|m| m.hwnd != h);
    gui.timers.retain(|t| t.hwnd != h);
    if gui.focus == h {
        gui.focus = 0;
    }
    if gui.capture == h {
        gui.capture = 0;
    }
    if gui.active == h {
        gui.active = 0;
    }
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn ShowWindow(h: usize, cmd: i32) -> i32 {
    let Some(w) = win(h) else { return 0 };
    let was = w.style & WS_VISIBLE != 0;
    let show = cmd != 0;
    if show {
        w.style |= WS_VISIBLE;
    } else {
        w.style &= !WS_VISIBLE;
    }
    let (surface, parent, rect) = (w.surface, w.parent, Rect::new(w.x, w.y, w.x + w.w, w.y + w.h));
    if surface != 0 {
        LzGuiShow(surface, show as u64, (show && cmd != 4 && cmd != 8) as u64);
    }
    if show != was {
        send(h, WM_SHOWWINDOW, show as usize, 0);
    }
    if show {
        invalidate(h, None, true);
    } else if parent != 0 {
        invalidate(parent, Some(rect), true);
    }
    was as i32
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn UpdateWindow(h: usize) -> i32 {
    // Paint now if needed (this window and the children in it).
    for _ in 0..64 {
        let Some(t) = first_invalid(h) else { break };
        send(t, WM_PAINT, 0, 0);
        if let Some(w) = win(t) {
            w.invalid = None;
        }
    }
    present_all();
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn IsWindow(h: usize) -> i32 {
    win(h).is_some() as i32
}

#[unsafe(no_mangle)]
pub extern "system" fn IsWindowVisible(h: usize) -> i32 {
    visible(h) as i32
}

#[unsafe(no_mangle)]
pub extern "system" fn IsWindowEnabled(h: usize) -> i32 {
    win(h).is_some_and(|w| w.style & WS_DISABLED == 0) as i32
}

#[unsafe(no_mangle)]
pub extern "system" fn EnableWindow(h: usize, on: i32) -> i32 {
    let Some(w) = win(h) else { return 0 };
    let was_disabled = w.style & WS_DISABLED != 0;
    if on != 0 {
        w.style &= !WS_DISABLED;
    } else {
        w.style |= WS_DISABLED;
    }
    send(h, WM_ENABLE, (on != 0) as usize, 0);
    invalidate(h, None, true);
    was_disabled as i32
}

#[unsafe(no_mangle)]
pub extern "system" fn GetParent(h: usize) -> usize {
    win(h).map_or(0, |w| w.parent)
}

#[unsafe(no_mangle)]
pub extern "system" fn GetAncestor(h: usize, _flags: u32) -> usize {
    root(h)
}

#[unsafe(no_mangle)]
pub extern "system" fn GetDesktopWindow() -> usize {
    0x10
}

#[unsafe(no_mangle)]
pub extern "system" fn GetDlgItem(h: usize, id: i32) -> usize {
    win(h).and_then(|w| w.children.iter().copied().find(|&c| win(c).is_some_and(|x| x.id == id as usize))).unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "system" fn GetDlgCtrlID(h: usize) -> i32 {
    win(h).map_or(0, |w| w.id as i32)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SetDlgItemTextW(h: usize, id: i32, s: *const u16) -> i32 {
    SetWindowTextW(GetDlgItem(h, id), s)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SetDlgItemTextA(h: usize, id: i32, s: *const u8) -> i32 {
    SetWindowTextA(GetDlgItem(h, id), s)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetDlgItemTextW(h: usize, id: i32, s: *mut u16, n: i32) -> u32 {
    GetWindowTextW(GetDlgItem(h, id), s, n) as u32
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetDlgItemTextA(h: usize, id: i32, s: *mut u8, n: i32) -> u32 {
    GetWindowTextA(GetDlgItem(h, id), s, n) as u32
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SetWindowTextW(h: usize, s: *const u16) -> i32 {
    if win(h).is_none() {
        return 0;
    }
    send_text(h, WM_SETTEXT, 0, s as isize, true);
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SetWindowTextA(h: usize, s: *const u8) -> i32 {
    if win(h).is_none() {
        return 0;
    }
    send_text(h, WM_SETTEXT, 0, s as isize, false);
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetWindowTextW(h: usize, s: *mut u16, n: i32) -> i32 {
    let Some(w) = win(h) else { return 0 };
    put_w(&w.text.clone(), s, n.max(0) as usize) as i32
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetWindowTextA(h: usize, s: *mut u8, n: i32) -> i32 {
    let Some(w) = win(h) else { return 0 };
    put_a(&w.text.clone(), s, n.max(0) as usize) as i32
}

#[unsafe(no_mangle)]
pub extern "system" fn GetWindowTextLengthW(h: usize) -> i32 {
    win(h).map_or(0, |w| w.text.len() as i32)
}

#[unsafe(no_mangle)]
pub extern "system" fn GetWindowTextLengthA(h: usize) -> i32 {
    win(h).map_or(0, |w| to_string(&w.text).len() as i32)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetClientRect(h: usize, r: *mut i32) -> i32 {
    let Some(w) = win(h) else { return 0 };
    Rect::new(0, 0, w.w, w.h).write(r);
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetWindowRect(h: usize, r: *mut i32) -> i32 {
    let Some(w) = win(h) else { return 0 };
    let (ox, oy) = offset_in_root(h);
    Rect::new(ox, oy, ox + w.w, oy + w.h).write(r);
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn ClientToScreen(h: usize, p: *mut i32) -> i32 {
    let (ox, oy) = offset_in_root(h);
    if !p.is_null() {
        *p += ox;
        *p.add(1) += oy;
    }
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn ScreenToClient(h: usize, p: *mut i32) -> i32 {
    let (ox, oy) = offset_in_root(h);
    if !p.is_null() {
        *p -= ox;
        *p.add(1) -= oy;
    }
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn MapWindowPoints(from: usize, to: usize, p: *mut i32, n: u32) -> i32 {
    let (fx, fy) = if from == 0 { (0, 0) } else { offset_in_root(from) };
    let (tx, ty) = if to == 0 { (0, 0) } else { offset_in_root(to) };
    for i in 0..n as usize {
        *p.add(i * 2) += fx - tx;
        *p.add(i * 2 + 1) += fy - ty;
    }
    ((fx - tx) & 0xFFFF | (fy - ty) << 16) as i32
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn AdjustWindowRect(_r: *mut i32, _style: u32, _menu: i32) -> i32 {
    1 // our windows' frames are drawn by the desktop, outside the client area
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn AdjustWindowRectEx(_r: *mut i32, _style: u32, _menu: i32, _ex: u32) -> i32 {
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn AdjustWindowRectExForDpi(_r: *mut i32, _style: u32, _menu: i32, _ex: u32, _dpi: u32) -> i32 {
    1
}

/// Move/size a window. Top-level windows are placed by the desktop; their size can
/// still be asked for.
fn place(h: usize, x: i32, y: i32, w: i32, hh: i32, mv: bool, size: bool) {
    let Some(win_) = win(h) else { return };
    let old = Rect::new(win_.x, win_.y, win_.x + win_.w, win_.y + win_.h);
    let parent = win_.parent;
    if win_.surface != 0 {
        if size && (w, hh) != (win_.w, win_.h) && unsafe { LzGuiResize(win_.surface, w.max(1) as u32, hh.max(1) as u32) } != 0 {
            win_.w = w.max(1);
            win_.h = hh.max(1);
            send(h, WM_SIZE, 0, lparam(w, hh));
            invalidate(h, None, true);
        }
        return;
    }
    if mv {
        win_.x = x;
        win_.y = y;
    }
    let resized = size && (w, hh) != (win_.w, win_.h);
    if size {
        win_.w = w.max(0);
        win_.h = hh.max(0);
    }
    if resized {
        send(h, WM_SIZE, 0, lparam(w, hh));
    }
    if parent != 0 {
        invalidate(parent, Some(old), true);
    }
    invalidate(h, None, true);
}

#[unsafe(no_mangle)]
pub extern "system" fn MoveWindow(h: usize, x: i32, y: i32, w: i32, hh: i32, _repaint: i32) -> i32 {
    place(h, x, y, w, hh, true, true);
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn SetWindowPos(h: usize, _after: usize, x: i32, y: i32, w: i32, hh: i32, flags: u32) -> i32 {
    const SWP_NOSIZE: u32 = 1;
    const SWP_NOMOVE: u32 = 2;
    const SWP_SHOWWINDOW: u32 = 0x40;
    const SWP_HIDEWINDOW: u32 = 0x80;
    place(h, x, y, w, hh, flags & SWP_NOMOVE == 0, flags & SWP_NOSIZE == 0);
    if flags & SWP_SHOWWINDOW != 0 {
        unsafe { ShowWindow(h, 5) };
    }
    if flags & SWP_HIDEWINDOW != 0 {
        unsafe { ShowWindow(h, 0) };
    }
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn BringWindowToTop(h: usize) -> i32 {
    SetForegroundWindow(h)
}

#[unsafe(no_mangle)]
pub extern "system" fn SetForegroundWindow(h: usize) -> i32 {
    let r = root(h);
    if let Some(w) = win(r) {
        if w.surface != 0 && w.style & WS_VISIBLE != 0 {
            unsafe { LzGuiShow(w.surface, 1, 1) };
        }
        g().active = r;
        return 1;
    }
    0
}

#[unsafe(no_mangle)]
pub extern "system" fn GetForegroundWindow() -> usize {
    g().active
}

#[unsafe(no_mangle)]
pub extern "system" fn GetActiveWindow() -> usize {
    g().active
}

#[unsafe(no_mangle)]
pub extern "system" fn SetActiveWindow(h: usize) -> usize {
    let old = g().active;
    SetForegroundWindow(h);
    old
}

#[unsafe(no_mangle)]
pub extern "system" fn SetFocus(h: usize) -> usize {
    set_focus(h)
}

#[unsafe(no_mangle)]
pub extern "system" fn GetFocus() -> usize {
    g().focus
}

#[unsafe(no_mangle)]
pub extern "system" fn SetCapture(h: usize) -> usize {
    core::mem::replace(&mut g().capture, h)
}

#[unsafe(no_mangle)]
pub extern "system" fn ReleaseCapture() -> i32 {
    g().capture = 0;
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn GetCapture() -> usize {
    g().capture
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetCursorPos(p: *mut i32) -> i32 {
    if !p.is_null() {
        *p = g().pointer.0;
        *p.add(1) = g().pointer.1;
    }
    1
}

// ---- Window data -----------------------------------------------------------------------------------

const GWLP_WNDPROC: i32 = -4;
const GWLP_HINSTANCE: i32 = -6;
const GWLP_HWNDPARENT: i32 = -8;
const GWLP_ID: i32 = -12;
const GWL_STYLE: i32 = -16;
const GWL_EXSTYLE: i32 = -20;
const GWLP_USERDATA: i32 = -21;

fn get_long(h: usize, i: i32) -> isize {
    let Some(w) = win(h) else { return 0 };
    match i {
        GWLP_WNDPROC => w.proc_ as usize as isize,
        GWLP_HINSTANCE => 0x1_8000_0000_00,
        GWLP_HWNDPARENT => w.parent as isize,
        GWLP_ID => w.id as isize,
        GWL_STYLE => w.style as i32 as isize,
        GWL_EXSTYLE => w.exstyle as i32 as isize,
        GWLP_USERDATA => w.user as isize,
        i if i >= 0 && (i as usize + 8) <= w.extra.len() => i64::from_le_bytes(w.extra[i as usize..i as usize + 8].try_into().unwrap()) as isize,
        i if i >= 0 && (i as usize + 4) <= w.extra.len() => i32::from_le_bytes(w.extra[i as usize..i as usize + 4].try_into().unwrap()) as isize,
        _ => 0,
    }
}

fn set_long(h: usize, i: i32, v: isize, size: usize) -> isize {
    let old = get_long(h, i);
    let Some(w) = win(h) else { return 0 };
    match i {
        GWLP_WNDPROC if v != 0 => w.proc_ = unsafe { core::mem::transmute::<usize, WndProc>(v as usize) },
        GWLP_ID => w.id = v as usize,
        GWL_STYLE => {
            let vis = w.style & WS_VISIBLE;
            w.style = (v as u32 & !WS_VISIBLE) | vis;
        }
        GWL_EXSTYLE => w.exstyle = v as u32,
        GWLP_USERDATA => w.user = v as usize,
        i if i >= 0 && (i as usize + size) <= w.extra.len() => {
            let b = (v as i64).to_le_bytes();
            w.extra[i as usize..i as usize + size].copy_from_slice(&b[..size]);
        }
        _ => {}
    }
    old
}

#[unsafe(no_mangle)]
pub extern "system" fn GetWindowLongPtrW(h: usize, i: i32) -> isize {
    get_long(h, i)
}
#[unsafe(no_mangle)]
pub extern "system" fn GetWindowLongPtrA(h: usize, i: i32) -> isize {
    get_long(h, i)
}
#[unsafe(no_mangle)]
pub extern "system" fn SetWindowLongPtrW(h: usize, i: i32, v: isize) -> isize {
    set_long(h, i, v, 8)
}
#[unsafe(no_mangle)]
pub extern "system" fn SetWindowLongPtrA(h: usize, i: i32, v: isize) -> isize {
    set_long(h, i, v, 8)
}
#[unsafe(no_mangle)]
pub extern "system" fn GetWindowLongW(h: usize, i: i32) -> i32 {
    get_long(h, i) as i32
}
#[unsafe(no_mangle)]
pub extern "system" fn GetWindowLongA(h: usize, i: i32) -> i32 {
    get_long(h, i) as i32
}
#[unsafe(no_mangle)]
pub extern "system" fn SetWindowLongW(h: usize, i: i32, v: i32) -> i32 {
    set_long(h, i, v as isize, 4) as i32
}
#[unsafe(no_mangle)]
pub extern "system" fn SetWindowLongA(h: usize, i: i32, v: i32) -> i32 {
    set_long(h, i, v as isize, 4) as i32
}

// ---- Painting ------------------------------------------------------------------------------------

/// BeginPaint: a DC clipped to what needs painting; the background is erased first.
/// PAINTSTRUCT: hdc@0 fErase@8 rcPaint@12.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn BeginPaint(h: usize, ps: *mut u8) -> Handle {
    let Some(w) = win(h) else { return 0 };
    let area = w.invalid.take().unwrap_or(Rect::new(0, 0, w.w, w.h));
    let erase = core::mem::replace(&mut w.erase, false);
    let font = w.font;
    let hdc = gdi::new_dc(h);
    if let Some(d) = gdi::dc(hdc) {
        d.paint_clip = Some(area);
        d.st_font(font);
    }
    let erased = !erase || send(h, WM_ERASEBKGND, hdc, 0) != 0;
    if !ps.is_null() {
        core::ptr::write_bytes(ps, 0, 72);
        (ps as *mut u64).write_unaligned(hdc as u64);
        (ps.add(8) as *mut i32).write_unaligned(!erased as i32);
        area.write(ps.add(12) as *mut i32);
    }
    hdc
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn EndPaint(h: usize, ps: *const u8) -> i32 {
    if !ps.is_null() {
        let hdc = (ps as *const u64).read_unaligned() as usize;
        gdi::DeleteDC(hdc);
    }
    touched(h);
    present_all();
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn GetDC(h: usize) -> Handle {
    if h == 0 {
        return gdi::new_dc(0);
    }
    let font = win(h).map_or(gdi::STOCK + 17 * 4, |w| w.font);
    let hdc = gdi::new_dc(h);
    if let Some(d) = gdi::dc(hdc) {
        d.st_font(font);
    }
    hdc
}

#[unsafe(no_mangle)]
pub extern "system" fn GetWindowDC(h: usize) -> Handle {
    GetDC(h)
}

#[unsafe(no_mangle)]
pub extern "system" fn GetDCEx(h: usize, _rgn: usize, _flags: u32) -> Handle {
    GetDC(h)
}

#[unsafe(no_mangle)]
pub extern "system" fn ReleaseDC(h: usize, hdc: Handle) -> i32 {
    gdi::DeleteDC(hdc);
    touched(h);
    present_all();
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn InvalidateRect(h: usize, r: *const i32, erase: i32) -> i32 {
    let rect = if r.is_null() { None } else { Some(Rect::read(r)) };
    if h == 0 {
        let tops: Vec<usize> = g().wins.iter().filter(|(_, w)| w.style & WS_CHILD == 0).map(|(&k, _)| k).collect();
        for t in tops {
            invalidate(t, None, erase != 0);
        }
        return 1;
    }
    invalidate(h, rect, erase != 0);
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn InvalidateRgn(h: usize, _rgn: usize, erase: i32) -> i32 {
    InvalidateRect(h, core::ptr::null(), erase)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn ValidateRect(h: usize, _r: *const i32) -> i32 {
    if let Some(w) = win(h) {
        w.invalid = None;
    }
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn RedrawWindow(h: usize, r: *const i32, _rgn: usize, flags: u32) -> i32 {
    let h = if h == 0 { g().active } else { h };
    InvalidateRect(h, r, (flags & 4 != 0) as i32);
    if flags & 0x100 != 0 {
        UpdateWindow(h);
    }
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetUpdateRect(h: usize, r: *mut i32, _erase: i32) -> i32 {
    let Some(w) = win(h) else { return 0 };
    let i = w.invalid;
    if let Some(x) = i {
        x.write(r);
    }
    i.is_some() as i32
}

// ---- Timers ------------------------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "system" fn SetTimer(h: usize, id: usize, ms: u32, proc_: usize) -> usize {
    let gui = g();
    let id = if h == 0 {
        gui.next_timer += 1;
        gui.next_timer
    } else {
        id
    };
    gui.timers.retain(|t| !(t.hwnd == h && t.id == id));
    gui.timers.push(Timer { hwnd: h, id, ms: ms.max(10) as u64, next: now() + ms.max(10) as u64, proc_ });
    if id == 0 { 1 } else { id }
}

#[unsafe(no_mangle)]
pub extern "system" fn KillTimer(h: usize, id: usize) -> i32 {
    let gui = g();
    let n = gui.timers.len();
    gui.timers.retain(|t| !(t.hwnd == h && t.id == id));
    gui.queue.retain(|m| !(m.msg == WM_TIMER && m.hwnd == h && m.w == id));
    (n != gui.timers.len()) as i32
}

// ---- Bits and pieces programs ask for --------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "system" fn GetSystemMetrics(i: i32) -> i32 {
    let (w, h) = crate::screen();
    match i {
        0 | 16 | 78 => w,      // SM_CXSCREEN, SM_CXFULLSCREEN, SM_CXVIRTUALSCREEN
        1 | 17 | 79 => h,
        4 => 32,               // SM_CYCAPTION
        5 | 6 => 1,            // borders
        11 | 12 => 32,         // icons
        13 | 14 => 32,         // cursor
        15 => 0,               // SM_CYMENU
        2 | 3 => 17,           // scroll bars
        32 | 33 => 4,          // frames
        43 => 3,               // SM_CMOUSEBUTTONS
        80 => 1,               // SM_CMONITORS
        _ => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn GetSysColor(i: i32) -> u32 {
    gdi::colorref(gdi::sys_color(i as u32))
}

#[unsafe(no_mangle)]
pub extern "system" fn GetSysColorBrush(i: i32) -> Handle {
    (i + 1) as Handle
}

#[unsafe(no_mangle)]
pub extern "system" fn LoadCursorW(_i: usize, _name: usize) -> usize {
    0x6_0001
}
#[unsafe(no_mangle)]
pub extern "system" fn LoadCursorA(_i: usize, _name: usize) -> usize {
    0x6_0001
}
#[unsafe(no_mangle)]
pub extern "system" fn LoadIconW(_i: usize, _name: usize) -> usize {
    0x6_0002
}
#[unsafe(no_mangle)]
pub extern "system" fn LoadIconA(_i: usize, _name: usize) -> usize {
    0x6_0002
}
#[unsafe(no_mangle)]
pub extern "system" fn LoadImageW(_i: usize, _name: usize, _t: u32, _w: i32, _h: i32, _f: u32) -> usize {
    0x6_0003
}
#[unsafe(no_mangle)]
pub extern "system" fn LoadImageA(_i: usize, _name: usize, _t: u32, _w: i32, _h: i32, _f: u32) -> usize {
    0x6_0003
}
#[unsafe(no_mangle)]
pub extern "system" fn SetCursor(_c: usize) -> usize {
    0x6_0001
}
#[unsafe(no_mangle)]
pub extern "system" fn ShowCursor(show: i32) -> i32 {
    show
}
#[unsafe(no_mangle)]
pub extern "system" fn DestroyIcon(_i: usize) -> i32 {
    1
}
#[unsafe(no_mangle)]
pub extern "system" fn DestroyCursor(_i: usize) -> i32 {
    1
}
#[unsafe(no_mangle)]
pub extern "system" fn MessageBeep(_t: u32) -> i32 {
    1
}
#[unsafe(no_mangle)]
pub extern "system" fn GetKeyState(_k: i32) -> i16 {
    0
}
#[unsafe(no_mangle)]
pub extern "system" fn GetAsyncKeyState(_k: i32) -> i16 {
    0
}
#[unsafe(no_mangle)]
pub extern "system" fn SetProcessDPIAware() -> i32 {
    1
}
#[unsafe(no_mangle)]
pub extern "system" fn SetProcessDpiAwarenessContext(_c: isize) -> i32 {
    1
}
#[unsafe(no_mangle)]
pub extern "system" fn GetDpiForWindow(_h: usize) -> u32 {
    96
}
#[unsafe(no_mangle)]
pub extern "system" fn GetDpiForSystem() -> u32 {
    96
}
#[unsafe(no_mangle)]
pub extern "system" fn IsDialogMessageW(_h: usize, _m: *const u8) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "system" fn IsDialogMessageA(_h: usize, _m: *const u8) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "system" fn LoadAcceleratorsW(_i: usize, _n: usize) -> usize {
    0x6_0004
}
#[unsafe(no_mangle)]
pub extern "system" fn LoadAcceleratorsA(_i: usize, _n: usize) -> usize {
    0x6_0004
}
#[unsafe(no_mangle)]
pub extern "system" fn TranslateAcceleratorW(_h: usize, _a: usize, _m: *const u8) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "system" fn TranslateAcceleratorA(_h: usize, _a: usize, _m: *const u8) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "system" fn LoadStringW(_i: usize, _id: u32, buf: *mut u16, n: i32) -> i32 {
    unsafe { put_w(&[], buf, n.max(0) as usize) };
    0
}
#[unsafe(no_mangle)]
pub extern "system" fn LoadStringA(_i: usize, _id: u32, buf: *mut u8, n: i32) -> i32 {
    unsafe { put_a(&[], buf, n.max(0) as usize) };
    0
}

// Menus: accepted (not shown yet).
#[unsafe(no_mangle)]
pub extern "system" fn CreateMenu() -> usize {
    0x6_1000
}
#[unsafe(no_mangle)]
pub extern "system" fn CreatePopupMenu() -> usize {
    0x6_1001
}
#[unsafe(no_mangle)]
pub extern "system" fn AppendMenuW(_m: usize, _f: u32, _id: usize, _s: *const u16) -> i32 {
    1
}
#[unsafe(no_mangle)]
pub extern "system" fn AppendMenuA(_m: usize, _f: u32, _id: usize, _s: *const u8) -> i32 {
    1
}
#[unsafe(no_mangle)]
pub extern "system" fn SetMenu(_h: usize, _m: usize) -> i32 {
    1
}
#[unsafe(no_mangle)]
pub extern "system" fn GetMenu(_h: usize) -> usize {
    0
}
#[unsafe(no_mangle)]
pub extern "system" fn DrawMenuBar(_h: usize) -> i32 {
    1
}
#[unsafe(no_mangle)]
pub extern "system" fn DestroyMenu(_m: usize) -> i32 {
    1
}

// Rectangles.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn SetRect(r: *mut i32, l: i32, t: i32, rr: i32, b: i32) -> i32 {
    Rect::new(l, t, rr, b).write(r);
    1
}
#[unsafe(no_mangle)]
pub unsafe extern "system" fn SetRectEmpty(r: *mut i32) -> i32 {
    Rect::default().write(r);
    1
}
#[unsafe(no_mangle)]
pub unsafe extern "system" fn CopyRect(d: *mut i32, s: *const i32) -> i32 {
    if s.is_null() {
        return 0;
    }
    Rect::read(s).write(d);
    1
}
#[unsafe(no_mangle)]
pub unsafe extern "system" fn InflateRect(r: *mut i32, dx: i32, dy: i32) -> i32 {
    if r.is_null() {
        return 0;
    }
    let x = Rect::read(r);
    Rect::new(x.l - dx, x.t - dy, x.r + dx, x.b + dy).write(r);
    1
}
#[unsafe(no_mangle)]
pub unsafe extern "system" fn OffsetRect(r: *mut i32, dx: i32, dy: i32) -> i32 {
    if r.is_null() {
        return 0;
    }
    Rect::read(r).off(dx, dy).write(r);
    1
}
#[unsafe(no_mangle)]
pub unsafe extern "system" fn PtInRect(r: *const i32, p: u64) -> i32 {
    if r.is_null() {
        return 0;
    }
    let x = Rect::read(r);
    let (px, py) = (p as u32 as i32, (p >> 32) as u32 as i32);
    (px >= x.l && px < x.r && py >= x.t && py < x.b) as i32
}
#[unsafe(no_mangle)]
pub unsafe extern "system" fn IsRectEmpty(r: *const i32) -> i32 {
    (r.is_null() || Rect::read(r).empty()) as i32
}
#[unsafe(no_mangle)]
pub unsafe extern "system" fn IntersectRect(d: *mut i32, a: *const i32, b: *const i32) -> i32 {
    let x = Rect::read(a).and(Rect::read(b));
    if x.empty() {
        Rect::default().write(d);
        0
    } else {
        x.write(d);
        1
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "system" fn UnionRect(d: *mut i32, a: *const i32, b: *const i32) -> i32 {
    let x = Rect::read(a).union(Rect::read(b));
    x.write(d);
    (!x.empty()) as i32
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn EnumWindows(_f: *const c_void, _l: isize) -> i32 {
    1
}
