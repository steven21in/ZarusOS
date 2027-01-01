//! Windows for apps: the kernel side of user32/gdi32.
//!
//! Each top-level window of a Windows program is a surface: the pixels of its client
//! area (0x00RRGGBB), kept in the app's own memory so its user32/gdi32 (our
//! user-mode user32.dll, apps/user32) draws straight into it. The desktop shows a
//! surface by reading those pages through the identity map of physical memory, and
//! hands the app touches, keys and close requests as events.
//!
//! System calls (imported by user32.dll from "lzgui.dll"):
//!   LzGuiCreate(w, h, title16) -> id      LzGuiBuffer(id) -> pixel address
//!   LzGuiResize(id, w, h)                 LzGuiPresent(id)
//!   LzGuiTitle(id, title16)               LzGuiShow(id, visible)
//!   LzGuiDestroy(id)                      LzGuiEvent(*event, timeout ms) -> 0/1
//!   LzGuiFont() -> address of the font    LzGuiScreen() -> width | height << 32
//!   LzGuiPlace(id, x, y): where the window is on the program's screen (Wine's
//!   driver; the desktop places menus and other popups by it)
//!   LzGuiStrip(id, on, x0, x1): the top rows of the window are drawn in its title bar,
//!   beside the lights (tabs in a browser); its columns x0..x1 take touches, the rest
//!   still drags the window -> rows | width of the lights << 32 (0: full screen)
//!   LzGuiKeyboard() -> 1 while a real keyboard is in use
//!   LzGuiTips(id, text, length): the names of the icons in the window, shown while the
//!   pointer rests on one: a line "x y w h name" each, in the window's pixels

use lzapp::gui::*;
use super::win32::{Func, arg};
use super::{Frame, current_pid, end_if_killed, read_user, with_process, write_user};
use crate::memory::paging;
use crate::{sched, time};
use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use spin::Mutex;
use x86_64::instructions::interrupts;

/// Where surfaces go in an app's address space: one 64 MiB slot each.
const GUI_BASE: u64 = 0x130_0000_0000;
const SLOT: u64 = 64 << 20;
const MAX_SLOTS: u64 = 64;
/// The desktop font, copied into each app that asks for it.
const FONT_ADDR: u64 = GUI_BASE - (4 << 20);
const FONT_ROOM: u64 = 512 << 10;
/// Where a program finds the word list (`LzWords`), below the fonts.
const WORDS_ADDR: u64 = FONT_ADDR - WORDS_ROOM;
const WORDS_ROOM: u64 = 8 << 20;

#[derive(Clone)]
pub struct WinInfo {
    pub id: u64,
    pub pid: u64,
    pub title: String,
    pub w: usize,
    pub h: usize,
    /// Where the program put it on its screen (None: it never said).
    pub pos: Option<(i32, i32)>,
    /// It draws its own title bar, and uses these columns of it (see LzGuiStrip).
    pub strip: Option<(i32, i32)>,
    /// It wants the whole screen (see LzGuiFull).
    pub full: bool,
}

struct Surface {
    pid: u64,
    pml4: u64,
    title: String,
    w: usize,
    h: usize,
    /// Largest size the buffer was mapped for (pixels).
    cap: usize,
    va: u64,
    visible: bool,
    pos: Option<(i32, i32)>,
    strip: Option<(i32, i32)>,
    full: bool,
    /// Names of the icons in it, a line each (see LzGuiTips).
    tips: String,
    /// The last size and place the desktop asked for (asked once), and when (uptime ms).
    asked: (usize, usize, i32, i32),
    asked_at: u64,
    /// The size changed and the program hasn't shown a picture of the new one yet: its
    /// last whole picture. The buffer holds rows of the old width till then, and read at
    /// the new width they show the window several times side by side.
    held: Option<Arc<Picture>>,
    /// The program has shown a picture. (The surfaces of our own programs, such as Draw,
    /// never become visible windows.)
    drawn: bool,
}

/// A window's picture: width, height, pixels.
pub struct Picture {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
}

/// How long a program may take to accept a size (ms) before it counts as refused.
pub const ACCEPT_MS: u64 = 700;

/// What the desktop tells an app.
#[derive(Clone, Copy)]
pub enum Pointer {
    Down,
    Move,
    Up,
}

static SURFACES: Mutex<BTreeMap<u64, Surface>> = Mutex::new(BTreeMap::new());
static EVENTS: Mutex<BTreeMap<u64, VecDeque<Event>>> = Mutex::new(BTreeMap::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
/// The DPI each process was given when it started (it draws at that DPI for good).
static PROCESS_DPI: Mutex<BTreeMap<u64, u32>> = Mutex::new(BTreeMap::new());

/// The DPI the program `pid` draws at (96 if it never asked).
pub fn process_dpi(pid: u64) -> u32 {
    interrupts::without_interrupts(|| PROCESS_DPI.lock().get(&pid).copied().unwrap_or(96))
}
static GENERATION: AtomicU64 = AtomicU64::new(1);
/// A window that wants to come to the front (just shown or activated).
static WANTS_FRONT: AtomicU64 = AtomicU64::new(0);

fn bump() {
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

pub fn screen() -> (usize, usize) {
    crate::framebuffer::with_console(|c| (c.width(), c.height())).unwrap_or((1280, 800))
}

// ---- For the desktop -------------------------------------------------------------------------

/// Windows of Windows programs that are shown, oldest first.
pub fn windows() -> Vec<WinInfo> {
    interrupts::without_interrupts(|| {
        SURFACES.lock().iter().filter(|(_, s)| s.visible).map(|(&id, s)| WinInfo { id, pid: s.pid, title: s.title.clone(), w: s.w, h: s.h, pos: s.pos, strip: s.strip, full: s.full }).collect()
    })
}

/// Changes whenever a window's pixels, title or the list of windows change.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

/// A window that was just shown or asked to be activated (taken once).
pub fn wants_front() -> Option<u64> {
    match WANTS_FRONT.swap(0, Ordering::Relaxed) {
        0 => None,
        id => Some(id),
    }
}

/// Read window `id`'s pixels: `f(row y, pixels of that row)` for each row, then
/// returns (w, h). The app may be drawing at the same time (a frame can tear; the
/// app's Present makes the desktop draw again).
pub fn with_rows(id: u64, f: impl FnMut(usize, &[u32])) -> Option<(usize, usize)> {
    with_top_rows(id, usize::MAX, f)
}

/// As `with_rows`, only the first `rows` of them.
pub fn with_top_rows(id: u64, rows: usize, mut f: impl FnMut(usize, &[u32])) -> Option<(usize, usize)> {
    let (w, h) = picture_size(id)?;
    let mut row = alloc::vec![0u32; w];
    // A piece at a time: interrupts are off while one is copied.
    for from in (0..h.min(rows)).step_by(32) {
        some_rows(id, (w, h), from..(from + 32).min(h).min(rows), &mut row, &mut f)?;
    }
    Some((w, h))
}

/// The size of the picture `with_rows` gives: the window's, or that of its last picture
/// while it hasn't drawn its new size.
fn picture_size(id: u64) -> Option<(usize, usize)> {
    interrupts::without_interrupts(|| SURFACES.lock().get(&id).map(|s| s.held.as_ref().map_or((s.w, s.h), |p| (p.w, p.h))))
}

/// Window `id`'s picture (see `with_rows`), whole and of one size even if the program
/// changes size meanwhile.
pub fn picture(id: u64) -> Option<Picture> {
    for _ in 0..4 {
        let (w, h) = picture_size(id)?;
        let mut px = Vec::with_capacity(w * h);
        if with_rows(id, |_, row| px.extend_from_slice(row)) == Some((w, h)) && px.len() == w * h {
            return Some(Picture { w, h, px });
        }
    }
    None
}

/// Has window `id` a picture of its own size to show, and is that `size`?
pub fn drawn_at(id: u64, size: (usize, usize)) -> bool {
    interrupts::without_interrupts(|| SURFACES.lock().get(&id).is_some_and(|s| (s.w, s.h) == size && s.held.is_none()))
}

/// Wait up to `ms` for that.
pub fn wait_drawn(id: u64, size: (usize, usize), ms: u64) -> bool {
    let end = time::uptime_ms() + ms;
    while !drawn_at(id, size) {
        if time::uptime_ms() >= end {
            return false;
        }
        sched::sleep_ms(2);
    }
    true
}

/// Is window `id` between two sizes: asked for one a moment ago, or not drawn at it yet?
pub fn settling(id: u64) -> bool {
    let now = time::uptime_ms();
    interrupts::without_interrupts(|| SURFACES.lock().get(&id).is_some_and(|s| s.held.is_some() || (s.asked.0 != 0 && (s.w, s.h) != (s.asked.0, s.asked.1) && now < s.asked_at + ACCEPT_MS)))
}

/// The program shows window `id` as it is now. True: the first time at a new size, so all
/// of it is new.
pub fn shown_now(id: u64) -> bool {
    let pid = current_pid();
    let old = interrupts::without_interrupts(|| SURFACES.lock().get_mut(&id).filter(|s| s.pid == pid).and_then(|s| {
        s.drawn = true;
        s.held.take()
    }));
    old.is_some() // (freed here, not with the lock held)
}

/// Rows `ys` of window `id`, if its picture still has that size (`row`: room for one).
fn some_rows(id: u64, size: (usize, usize), ys: core::ops::Range<usize>, row: &mut [u32], f: &mut impl FnMut(usize, &[u32])) -> Option<()> {
    interrupts::without_interrupts(|| {
        let s = SURFACES.lock();
        let s = s.get(&id)?;
        if let Some(p) = &s.held {
            if (p.w, p.h) != size {
                return None;
            }
            ys.for_each(|y| f(y, &p.px[y * p.w..(y + 1) * p.w]));
            return Some(());
        }
        if (s.w, s.h) != size {
            return None;
        }
        for y in ys {
            let mut x = 0;
            while x < s.w {
                let va = s.va + ((y * s.w + x) * 4) as u64;
                let in_page = ((4096 - (va & 4095)) / 4) as usize;
                let n = in_page.min(s.w - x);
                let phys = paging::user_phys(s.pml4, va)?;
                // SAFETY: a mapped app page, reached through the identity map; the
                // surface (and so the address space) can't go away while we hold the lock.
                unsafe { core::ptr::copy_nonoverlapping(phys as *const u32, row[x..].as_mut_ptr(), n) };
                x += n;
            }
            f(y, row);
        }
        Some(())
    })
}

/// Surface `id`'s size now.
pub fn size(id: u64) -> Option<(usize, usize)> {
    interrupts::without_interrupts(|| SURFACES.lock().get(&id).map(|s| (s.w, s.h)))
}

/// Add rows y..y + n of surface `id` to `out` (from any thread). False: it is gone,
/// or part of it isn't in memory now.
pub fn read_rows(id: u64, y: usize, n: usize, out: &mut Vec<u32>) -> bool {
    interrupts::without_interrupts(|| {
        let s = SURFACES.lock();
        let Some(s) = s.get(&id).filter(|s| y + n <= s.h) else { return false };
        let (mut at, end) = (y * s.w, (y + n) * s.w);
        while at < end {
            let va = s.va + at as u64 * 4;
            let len = (((4096 - (va & 4095)) / 4) as usize).min(end - at);
            let Some(phys) = paging::user_phys(s.pml4, va) else { return false };
            // SAFETY: as in `with_rows`: a mapped page of the app, read through the
            // identity map while the surface can't go away.
            out.extend_from_slice(unsafe { core::slice::from_raw_parts(phys as *const u32, len) });
            at += len;
        }
        true
    })
}

/// Part (x, y, w, h) of the calling app's own surface `id`.
pub fn own_part(id: u64, x: usize, y: usize, w: usize, h: usize) -> Option<Vec<u32>> {
    let pid = current_pid();
    let (va, sw, sh) = interrupts::without_interrupts(|| SURFACES.lock().get(&id).filter(|s| s.pid == pid).map(|s| (s.va, s.w, s.h)))?;
    if w == 0 || h == 0 || x.checked_add(w)? > sw || y.checked_add(h)? > sh {
        return None;
    }
    let pml4 = with_process(|p| p.pml4)?;
    let (from, to) = (va + ((y * sw + x) * 4) as u64, va + (((y + h - 1) * sw + x + w) * 4) as u64);
    if !paging::user_range_ok(pml4, from, to - from, false) {
        return None;
    }
    let mut out = Vec::with_capacity(w * h);
    for row in 0..h {
        // SAFETY: checked above: mapped and the app's own, in the loaded address
        // space (this is the app's thread).
        out.extend_from_slice(unsafe { core::slice::from_raw_parts((from as usize + row * sw * 4) as *const u32, w) });
    }
    Some(out)
}

/// Threads waiting in LzGuiEvent: program, thread. (Changed with EVENTS locked.)
static READERS: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

/// Program `pid` has an event: wake its thread that waits for one. (With EVENTS locked.)
fn wake_reader(pid: u64) {
    let mut r = READERS.lock();
    if let Some(i) = r.iter().position(|r| r.0 == pid) {
        sched::wake(r.swap_remove(i).1);
    }
}

fn push(id: u64, e: Event) {
    let Some(pid) = interrupts::without_interrupts(|| SURFACES.lock().get(&id).map(|s| s.pid)) else { return };
    interrupts::without_interrupts(|| {
        let mut q = EVENTS.lock();
        let q = q.entry(pid).or_default();
        wake_reader(pid);
        // Coalesce pointer moves so a slow app doesn't fall behind the finger.
        if e.kind == EV_MOVE || e.kind == EV_HOVER {
            // (Two fingers move in turns: each has its own last move, by the key.)
            let moves = q.iter_mut().rev().take_while(|l| l.kind == e.kind && l.id == id);
            if let Some(last) = moves.take(16).find(|l| l.key == e.key) {
                *last = e;
                return;
            }
        }
        if q.len() < 512 {
            q.push_back(e);
        }
    });
}

/// The browser `pid` has a message waiting.
pub fn web_event(pid: u64) {
    interrupts::without_interrupts(|| {
        let mut q = EVENTS.lock();
        let q = q.entry(pid).or_default();
        if !q.iter().any(|e| e.kind == EV_WEB) {
            q.push_back(Event { kind: EV_WEB, ..Event::default() });
            wake_reader(pid);
        }
    });
}

/// The desktop laid the window out at this client size, at (x, y) on the screen
/// (a program that tells its place gets moved there too, so its menus open where
/// they fit). True: it was asked to change its size just now.
pub fn set_size(id: u64, w: usize, h: usize, x: i32, y: i32) -> bool {
    let (changed, resized) = interrupts::without_interrupts(|| {
        let mut g = SURFACES.lock();
        let Some(s) = g.get_mut(&id) else { return (false, false) };
        let moved = s.pos.is_some_and(|p| p != (x, y));
        let want = (w, h, x, y);
        if ((s.w, s.h) == (w, h) && !moved) || s.asked == want {
            return (false, false);
        }
        s.asked = want;
        s.asked_at = time::uptime_ms();
        (true, (s.w, s.h) != (w, h))
    });
    if changed {
        push(id, Event { kind: EV_SIZE, id, x: w as i32, y: h as i32, key: x as u32, ch: y as u32, ..Default::default() });
    }
    resized
}

/// The event's key, for the browser: this is the mouse, not a finger; this lift doesn't
/// count (more fingers came down, and mean something else). From bit 8: which finger.
pub const KEY_MOUSE: u32 = 1;
pub const KEY_DROPPED: u32 = 2;
/// The right button went down.
pub const KEY_RIGHT: u32 = 4;

/// A finger or the pointer, in client coordinates.
pub fn pointer(id: u64, x: i32, y: i32, what: Pointer, key: u32) {
    let kind = match what {
        Pointer::Down => EV_DOWN,
        Pointer::Move => EV_MOVE,
        Pointer::Up => EV_UP,
    };
    push(id, Event { kind, id, x, y, key, ..Default::default() });
}

/// The mouse is at (x, y) with no button held, in client coordinates.
pub fn hover(id: u64, x: i32, y: i32) {
    push(id, Event { kind: EV_HOVER, id, x, y, ..Default::default() });
}

/// Mouse wheel: steps up (positive) or down.
pub fn wheel(id: u64, x: i32, y: i32, steps: i32) {
    // Ctrl held (Ctrl+scroll = zoom in browsers): the program sees Ctrl down with it.
    let ctrl = crate::xhci::MODS_HELD.load(core::sync::atomic::Ordering::Relaxed) & crate::xhci::MOD_CTRL != 0;
    push(id, Event { kind: EV_WHEEL, id, x, y, key: steps as u32, ch: ctrl as u32, ..Default::default() });
}

/// The same sideways (the browser only): `steps` to the right. The event's ch says 2.
pub fn pan(id: u64, x: i32, y: i32, steps: i32) {
    push(id, Event { kind: EV_WHEEL, id, x, y, key: steps as u32, ch: 2, ..Default::default() });
}

/// A key typed while the window is in front: key down/up with its Windows virtual-key
/// code, and the character it makes.
pub fn key(id: u64, key: crate::xhci::Key) {
    use crate::xhci::{Key, MOD_CTRL, MOD_SHIFT, MODS_HELD};
    let mut mods = 0;
    let (vk, ch): (u32, Option<char>) = match key {
        Key::Char(c) => {
            let vk = match c {
                'a'..='z' => c.to_ascii_uppercase() as u32,
                'A'..='Z' | '0'..='9' | ' ' => c as u32,
                _ => 0,
            };
            (vk, Some(c))
        }
        Key::Enter => (0x0D, Some('\r')),
        Key::Backspace => (0x08, Some('\u{8}')),
        Key::Tab => {
            // Shift+Tab: the box before.
            mods = MODS_HELD.load(Ordering::Relaxed) & MOD_SHIFT;
            (0x09, Some('\t'))
        }
        Key::Escape => (0x1B, Some('\u{1b}')),
        Key::Left => (0x25, None),
        Key::Up => (0x26, None),
        Key::Right => (0x27, None),
        Key::Down => (0x28, None),
        Key::Media(_) => return, // the desktop's
        Key::Shortcut(m, code) => {
            mods = m & (MOD_CTRL | MOD_SHIFT);
            match code {
                // Ctrl+letter: the control character too, like Windows (Ctrl+C = 3).
                0x04..=0x1D => {
                    let l = (b'A' + code - 4) as u32;
                    (l, char::from_u32(l - 64).filter(|_| m & MOD_CTRL != 0))
                }
                0x1E..=0x26 => ((b'1' + code - 0x1E) as u32, None),
                0x27 => (b'0' as u32, None),
                0x2A => (0x08, (m & MOD_CTRL != 0).then_some('\u{7f}')),
                // Insert, Home, Page Up, Delete, End, Page Down, Right, Left, Down, Up.
                0x49..=0x52 => ([0x2D, 0x24, 0x21, 0x2E, 0x23, 0x22, 0x27, 0x25, 0x28, 0x26][code as usize - 0x49], None),
                _ => return,
            }
        }
    };
    // Ctrl and Shift are keys of their own; the key itself carries them too (x).
    let held = [(MOD_CTRL, 0x11), (MOD_SHIFT, 0x10)].into_iter().filter(|h| mods & h.0 != 0);
    let send = |kind: u32, key: u32| push(id, Event { kind, id, key, x: mods as i32, ..Default::default() });
    held.clone().for_each(|h| send(EV_KEYDOWN, h.1));
    if vk != 0 {
        send(EV_KEYDOWN, vk);
    }
    if let Some(c) = ch {
        push(id, Event { kind: EV_CHAR, id, x: mods as i32, ch: c as u32, ..Default::default() });
    }
    if vk != 0 {
        send(EV_KEYUP, vk);
    }
    held.rev().for_each(|h| send(EV_KEYUP, h.1));
}

/// The close button (or Alt+F4): the app gets WM_CLOSE and decides.
pub fn close(id: u64) {
    push(id, Event { kind: EV_CLOSE, id, ..Default::default() });
}

/// The window came to the front (true) or went behind another (false).
pub fn focus(id: u64, on: bool) {
    push(id, Event { kind: EV_FOCUS, id, x: on as i32, ..Default::default() });
}

/// An app is ending (before its memory goes): its windows disappear.
pub fn process_ending(pid: u64) {
    super::web::process_ending(pid);
    let any = interrupts::without_interrupts(|| {
        let mut s = SURFACES.lock();
        let before = s.len();
        s.retain(|_, v| v.pid != pid);
        EVENTS.lock().remove(&pid);
        PROCESS_DPI.lock().remove(&pid);
        KEPT.lock().retain(|k| k.0 != pid);
        before != s.len()
    });
    if any {
        bump();
    }
}

// ---- System calls ----------------------------------------------------------------------------

fn read_title(ptr: u64) -> String {
    if ptr == 0 { String::new() } else { super::files::read_path(ptr, true).unwrap_or_default() }
}

/// LzGuiCreate(w, h, title): a hidden window surface.
fn gui_create(f: &mut Frame) -> u64 {
    let (sw, sh) = screen();
    let (w, h) = ((arg(f, 0) as u32 as usize).clamp(1, sw), (arg(f, 1) as u32 as usize).clamp(1, sh));
    let title = read_title(arg(f, 2));
    let pid = current_pid();
    let Some(pml4) = with_process(|p| p.pml4) else { return 0 };
    // A free slot in this app's address space.
    let used: Vec<u64> = interrupts::without_interrupts(|| SURFACES.lock().values().filter(|s| s.pid == pid).map(|s| s.va).collect());
    let Some(va) = (0..MAX_SLOTS).map(|i| GUI_BASE + i * SLOT).find(|va| !used.contains(va)) else { return 0 };
    // Room for the whole screen, so the window can grow without moving.
    let cap = sw * sh;
    if paging::map_user(pml4, va, (cap as u64 * 4).next_multiple_of(4096), true, false).is_err() {
        return 0;
    }
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    interrupts::without_interrupts(|| SURFACES.lock().insert(id, Surface { pid, pml4, title, w, h, cap, va, visible: false, pos: None, strip: None, full: false, tips: String::new(), asked: (0, 0, 0, 0), asked_at: 0, held: None, drawn: false }));
    id
}

fn gui_buffer(f: &mut Frame) -> u64 {
    let pid = current_pid();
    interrupts::without_interrupts(|| SURFACES.lock().get(&arg(f, 0)).filter(|s| s.pid == pid).map_or(0, |s| s.va))
}

/// LzGuiResize(id, w, h): the app accepts a new size (pixels stay at the same address).
/// Its last picture is kept for the desktop until the app presents one of the new size.
fn gui_resize(f: &mut Frame) -> u64 {
    let pid = current_pid();
    let (id, w, h) = (arg(f, 0), arg(f, 1) as u32 as usize, arg(f, 2) as u32 as usize);
    let hold = interrupts::without_interrupts(|| SURFACES.lock().get(&id).is_some_and(|s| s.pid == pid && s.drawn && s.held.is_none() && (s.w, s.h) != (w, h)));
    let mut old = if hold { with_own(id, |px, w, h| Arc::new(Picture { w, h, px: px.to_vec() })) } else { None };
    let ok = interrupts::without_interrupts(|| {
        let mut s = SURFACES.lock();
        let Some(s) = s.get_mut(&id).filter(|s| s.pid == pid) else { return false };
        if w == 0 || h == 0 || w * h > s.cap {
            return false;
        }
        if s.held.is_none() {
            s.held = old.take();
        }
        s.w = w;
        s.h = h;
        s.asked = (0, 0, 0, 0);
        true
    });
    if ok {
        bump();
    }
    ok as u64
}

/// LzGuiPlace(id, x, y): the window's place on the program's screen.
fn gui_place(f: &mut Frame) -> u64 {
    let pid = current_pid();
    let (id, at) = (arg(f, 0), (arg(f, 1) as i32, arg(f, 2) as i32));
    let changed = interrupts::without_interrupts(|| {
        let mut s = SURFACES.lock();
        let Some(s) = s.get_mut(&id).filter(|s| s.pid == pid) else { return None };
        let changed = s.pos.replace(at) != Some(at);
        if changed {
            s.asked = (0, 0, 0, 0); // (the program moved it: the desktop may ask again)
        }
        Some(changed)
    });
    if changed == Some(true) {
        bump();
    }
    changed.is_some() as u64
}

/// LzGuiPresentPart(window, x | y << 32, w | h << 32): only that part is new. It goes to
/// the screen here and now if nothing is over the window; else as LzGuiPresent.
fn gui_present_part(f: &mut Frame) -> u64 {
    let (id, at, size) = (arg(f, 0), arg(f, 1), arg(f, 2));
    let half = |v: u64| (v as u32 as usize, (v >> 32) as usize);
    // (The first picture of a new size: all of it, by the desktop's own look round.)
    if shown_now(id) || !crate::desktop::present_part(id, half(at), half(size)) {
        bump();
    }
    1
}

/// The calling program's own window `id`: its address space, where its pixels are in
/// it, its width and height (for the GPU, which reads them itself).
pub fn own_place(id: u64) -> Option<(u64, u64, usize, usize)> {
    let pid = current_pid();
    let (va, w, h) = interrupts::without_interrupts(|| SURFACES.lock().get(&id).filter(|s| s.pid == pid).map(|s| (s.va, s.w, s.h)))?;
    let pml4 = with_process(|p| p.pml4)?;
    paging::user_range_ok(pml4, va, (w * h * 4) as u64, false).then_some((pml4, va, w, h))
}

/// `f` with the calling program's own window `id`: its pixels, width and height.
pub fn with_own<R>(id: u64, f: impl FnOnce(&[u32], usize, usize) -> R) -> Option<R> {
    let pid = current_pid();
    let (va, w, h) = interrupts::without_interrupts(|| SURFACES.lock().get(&id).filter(|s| s.pid == pid).map(|s| (s.va, s.w, s.h)))?;
    let pml4 = with_process(|p| p.pml4)?;
    if !paging::user_range_ok(pml4, va, (w * h * 4) as u64, false) {
        return None;
    }
    // SAFETY: checked above: mapped and the program's own, in the loaded address space
    // (this is its thread). Another of its threads may draw meanwhile: a torn picture.
    Some(f(unsafe { core::slice::from_raw_parts(va as *const u32, w * h) }, w, h))
}

fn gui_present(f: &mut Frame) -> u64 {
    shown_now(arg(f, 0));
    bump();
    1
}

fn gui_title(f: &mut Frame) -> u64 {
    let pid = current_pid();
    let title = read_title(arg(f, 1));
    interrupts::without_interrupts(|| {
        if let Some(s) = SURFACES.lock().get_mut(&arg(f, 0)).filter(|s| s.pid == pid) {
            s.title = title;
        }
    });
    bump();
    1
}

fn gui_show(f: &mut Frame) -> u64 {
    let pid = current_pid();
    let (id, on) = (arg(f, 0), arg(f, 1) != 0);
    let was = interrupts::without_interrupts(|| {
        let mut s = SURFACES.lock();
        let s = s.get_mut(&id).filter(|s| s.pid == pid)?;
        let was = s.visible;
        s.visible = on;
        Some(was)
    });
    if was.is_some_and(|w| !w && on) || (on && arg(f, 2) != 0) {
        WANTS_FRONT.store(id, Ordering::Relaxed);
    }
    bump();
    was.unwrap_or(false) as u64
}

fn gui_destroy(f: &mut Frame) -> u64 {
    let pid = current_pid();
    let removed = interrupts::without_interrupts(|| {
        let mut s = SURFACES.lock();
        match s.get(&arg(f, 0)) {
            Some(v) if v.pid == pid => s.remove(&arg(f, 0)),
            _ => None,
        }
    });
    // The pages stay mapped in the app (it may reuse the slot); they go with the app.
    bump();
    removed.is_some() as u64
}

/// LzGuiEvent(*event (32 bytes), timeout ms; u32::MAX = forever) -> 1 if one came.
fn gui_event(f: &mut Frame) -> u64 {
    let (out, ms) = (arg(f, 0), arg(f, 1) as u32);
    let pid = current_pid();
    let deadline = if ms == u32::MAX { u64::MAX } else { time::uptime_ms() + ms as u64 };
    loop {
        let now = time::uptime_ms();
        let e = interrupts::without_interrupts(|| {
            let mut q = EVENTS.lock();
            let e = q.get_mut(&pid).and_then(|q| q.pop_front());
            let (mut r, me) = (READERS.lock(), sched::current_id());
            r.retain(|r| r.1 != me);
            if e.is_none() && now < deadline {
                r.push((pid, me));
            }
            e
        });
        if let Some(e) = e {
            let mut b = [0u8; 32];
            b[0..4].copy_from_slice(&e.kind.to_le_bytes());
            b[8..16].copy_from_slice(&e.id.to_le_bytes());
            b[16..20].copy_from_slice(&e.x.to_le_bytes());
            b[20..24].copy_from_slice(&e.y.to_le_bytes());
            b[24..28].copy_from_slice(&e.key.to_le_bytes());
            b[28..32].copy_from_slice(&e.ch.to_le_bytes());
            return write_user(out, &b) as u64;
        }
        if now >= deadline {
            return 0;
        }
        end_if_killed();
        // (Not for long without a look: a program being ended isn't woken.)
        if !crate::resting::doze(deadline - now) {
            sched::sleep_ms((deadline - now).min(50));
        }
    }
}

/// Programs that would lose something if they were closed now, and why (`gui_keep`).
static KEPT: Mutex<Vec<(u64, u32)>> = Mutex::new(Vec::new());

/// LzGuiKeep(why): from now on something would be lost if the program was closed (1: a page
/// that was typed in, 2: a file being saved, 3: a question; 0: nothing).
fn gui_keep(f: &mut Frame) -> u64 {
    let (why, pid) = (arg(f, 0) as u32, current_pid());
    interrupts::without_interrupts(|| {
        let mut k = KEPT.lock();
        k.retain(|k| k.0 != pid);
        if why != 0 {
            k.push((pid, why));
        }
    });
    1
}

/// What program `pid` said last to `LzGuiKeep`.
pub fn kept(pid: u64) -> u32 {
    interrupts::without_interrupts(|| KEPT.lock().iter().find(|k| k.0 == pid).map_or(0, |k| k.1))
}

/// LzGuiFont(): the desktop font (format in framebuffer.rs), copied into the app once.
/// Returns its address; the first 8 bytes hold its length. Behind it are its outlines
/// (tools/mkthemefonts.py), or a 0 for Inter.
fn gui_font(_: &mut Frame) -> u64 {
    // (Each font has a place of its own: the address changes with the theme.)
    let (k, font, lines) = crate::framebuffer::font_data();
    let lines = if lines.is_empty() { &[0; 4] } else { lines };
    let size = (font.len() + lines.len()) as u64 + 8;
    let at = FONT_ADDR + k as u64 * FONT_ROOM;
    let Some(pml4) = with_process(|p| p.pml4) else { return 0 };
    if size > FONT_ROOM {
        return 0;
    }
    if paging::user_phys(pml4, at).is_none() {
        if paging::map_user(pml4, at, size.next_multiple_of(4096), true, false).is_err() {
            return 0;
        }
        write_user(at, &(font.len() as u64).to_le_bytes());
        write_user(at + 8, font);
        write_user(at + 8 + font.len() as u64, lines);
        paging::protect_user(pml4, at, size, false, false);
    }
    at
}

/// The word list for the on-screen keyboards (src/typing.rs), copied into the program once.
pub fn lend_words(data: &[u8]) -> u64 {
    let Some(pml4) = with_process(|p| p.pml4) else { return 0 };
    let size = data.len() as u64 + 8;
    if size > WORDS_ROOM {
        return 0;
    }
    if paging::user_phys(pml4, WORDS_ADDR).is_none() {
        if paging::map_user(pml4, WORDS_ADDR, size.next_multiple_of(4096), true, false).is_err() {
            return 0;
        }
        write_user(WORDS_ADDR, &(data.len() as u64).to_le_bytes());
        write_user(WORDS_ADDR + 8, data);
        paging::protect_user(pml4, WORDS_ADDR, size, false, false);
    }
    WORDS_ADDR
}

/// The DPI Windows programs draw at (Settings > Display > Windows programs).
fn gui_dpi(_: &mut Frame) -> u64 {
    let dpi = crate::desktop::wine_dpi();
    let pid = current_pid();
    interrupts::without_interrupts(|| PROCESS_DPI.lock().insert(pid, dpi));
    dpi as u64
}

fn gui_strip(f: &mut Frame) -> u64 {
    let pid = current_pid();
    let (id, strip) = (arg(f, 0), (arg(f, 1) != 0).then_some((arg(f, 2) as i32, arg(f, 3) as i32)));
    let changed = interrupts::without_interrupts(|| {
        let mut s = SURFACES.lock();
        let s = s.get_mut(&id).filter(|s| s.pid == pid)?;
        Some(core::mem::replace(&mut s.strip, strip) != strip)
    });
    let Some(changed) = changed else { return 0 };
    if changed {
        bump();
    }
    let (rows, lights) = crate::desktop::title_strip();
    rows as u64 | (lights as u64) << 32
}

/// LzGuiFull(id, on): the whole screen for a window, without menu bar and title bar (a
/// video), or its old place again. The person can end it too: `leave_full`.
fn gui_full(f: &mut Frame) -> u64 {
    let on = arg(f, 1) != 0;
    let new = set_full(arg(f, 0), Some(current_pid()), on);
    if new && on {
        crate::desktop::full_screen_begins();
    }
    new as u64
}

/// True: that is new. (`pid`: only if the window is that program's.)
fn set_full(id: u64, pid: Option<u64>, on: bool) -> bool {
    let changed = interrupts::without_interrupts(|| {
        let mut s = SURFACES.lock();
        s.get_mut(&id).filter(|s| pid.is_none_or(|p| s.pid == p)).is_some_and(|s| core::mem::replace(&mut s.full, on) != on)
    });
    if changed {
        bump();
    }
    changed
}

/// The person took the window out of full screen: the program is told.
pub fn leave_full(id: u64) {
    if set_full(id, None, false) {
        push(id, Event { kind: EV_FULL_ENDS, id, ..Default::default() });
    }
}

/// The most a program may say with LzGuiTips.
const MAX_TIPS: u64 = 16 << 10;

fn gui_tips(f: &mut Frame) -> u64 {
    let (pid, id, len) = (current_pid(), arg(f, 0), arg(f, 2));
    let Some(t) = (len <= MAX_TIPS).then(|| read_user(arg(f, 1), len)).flatten() else { return 0 };
    let t = String::from_utf8_lossy(&t).into_owned();
    let old = interrupts::without_interrupts(|| {
        let mut s = SURFACES.lock();
        let s = s.get_mut(&id).filter(|s| s.pid == pid)?;
        Some(core::mem::replace(&mut s.tips, t))
    });
    old.is_some() as u64
}

/// The icon at (x, y) in window `id`: its place there (x, y, w, h) and name.
pub fn tip_at(id: u64, x: i32, y: i32) -> Option<([i32; 4], String)> {
    let t = interrupts::without_interrupts(|| SURFACES.lock().get(&id).map(|s| s.tips.clone()))?;
    t.lines().filter_map(tip_line).find(|([l, t, w, h], _)| x >= *l && y >= *t && x - l < *w && y - t < *h).map(|(r, n)| (r, String::from(n)))
}

/// "x y w h name", sizes that can't be left out.
pub fn tip_line(l: &str) -> Option<([i32; 4], &str)> {
    let mut p = l.splitn(5, ' ');
    let mut n = || p.next()?.parse::<i32>().ok().filter(|v| (-20_000..20_000).contains(v));
    let r = [n()?, n()?, n()?, n()?];
    Some((r, p.next()?))
}

fn gui_keyboard(_: &mut Frame) -> u64 {
    crate::ui::physical_keyboard_in_use() as u64
}

/// The accent colour, and bit 24 when windows are light (apps/common/src/look.rs).
fn gui_look(_: &mut Frame) -> u64 {
    crate::lightlook::told() as u64
}

fn gui_screen(_: &mut Frame) -> u64 {
    let (w, h) = screen();
    w as u64 | (h as u64) << 32
}

/// Text copied in the browser, in its address bar or on a page. (Other programs keep their own clipboard.)
fn gui_copy(f: &mut Frame) -> u64 {
    if super::current_name().as_deref() != Some(super::web::BROWSER) {
        return 0;
    }
    let Some(b) = super::read_user(arg(f, 0), arg(f, 1).min(64 << 10)) else { return 0 };
    crate::clipboard::set_text(&String::from_utf8_lossy(&b));
    1
}

/// LzGuiBusy(say): which threads used the processors most since the last call, into the log
/// if `say` (the engine asks when a page's pictures come slowly).
fn gui_busy(f: &mut Frame) -> u64 {
    let busy = sched::busiest();
    if arg(f, 0) != 0 {
        crate::println!("[engine] busy: {busy}");
    }
    1
}

pub static FUNCS: &[(&str, Func)] = &[
    ("LzGuiCreate", gui_create),
    ("LzGuiBuffer", gui_buffer),
    ("LzGuiResize", gui_resize),
    ("LzGuiPresent", gui_present),
    ("LzGuiTitle", gui_title),
    ("LzGuiShow", gui_show),
    ("LzGuiDestroy", gui_destroy),
    ("LzGuiEvent", gui_event),
    ("LzGuiFont", gui_font),
    ("LzGuiScreen", gui_screen),
    ("LzGuiPlace", gui_place),
    ("LzGuiDpi", gui_dpi),
    ("LzGuiStrip", gui_strip),
    ("LzGuiKeyboard", gui_keyboard),
    super::web::FUNCS[0],
    super::web::FUNCS[1],
    super::web::FUNCS[2],
    super::web::FUNCS[3],
    super::web::FUNCS[4],
    // (New ones go at the very end: win32u.dll and the engine call by number.)
    ("LzGuiCopy", gui_copy),
    ("LzGuiTips", gui_tips),
    super::web::SOUND,
    ("LzGuiPresentPart", gui_present_part),
    ("LzGuiFull", gui_full),
    ("LzGuiLook", gui_look),
    ("LzWords", crate::typing::call),
    ("LzGuiKeep", gui_keep),
    ("LzGuiBusy", gui_busy),
    super::web::MARKS,
    super::web::FILE,
    crate::vault::VAULT,
    super::web::CHIP,
];

/// The build stops here when a call moved that win32u.dll or the engine knows by number:
/// the browser's engine quits at once then, and the tests on GitHub run without it.
const _: () = {
    const NUMBERED: [(usize, &str); 9] = [(0, "LzGuiCreate"), (9, "LzGuiScreen"), (13, "LzGuiKeyboard"), (15, "LzWebSend"), (16, "LzWebNext"), (17, "LzWebPixels"), (21, "LzWebSound"), (25, "LzWords"), (31, "LzWebChip")];
    let mut k = 0;
    while k < NUMBERED.len() {
        let (a, b) = (FUNCS[NUMBERED[k].0].0.as_bytes(), NUMBERED[k].1.as_bytes());
        assert!(a.len() == b.len(), "new functions go at the end of FUNCS");
        let mut i = 0;
        while i < a.len() {
            assert!(a[i] == b[i], "new functions go at the end of FUNCS");
            i += 1;
        }
        k += 1;
    }
};
