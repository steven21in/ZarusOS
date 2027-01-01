//! STORE.EXE: zStore's window (its workings are in lib.rs).
//!
//! It draws the whole inside of its window into a surface that is never shown as a window;
//! the desktop copies the parts it presents (src/progwin.rs) and passes it fingers, keys and
//! menu commands (src/storeapp.rs, src/user/storecalls.rs: LzStore* calls).
//!
//! Build: cargo build --release   (in this folder), then copy
//! target/x86_64-pc-windows-msvc/release/store.exe to apps/bin/store.exe
//! Test:  cargo test --lib --target x86_64-unknown-linux-gnu   (or your PC's own)

#![no_main]

// (Memory as in the system's other programs, and what Rust's library asks of Windows.)
#[path = "../../draw/src/heap.rs"]
mod heap;
#[path = "../../common/src/rt.rs"]
mod rt;

use lzapp::calls::*;
use lzapp::event::*;
use lzapp::{PIECE, store as op};
use storecore::canvas::{self, Rect};
use storecore::ui::{App, Cmd};
use storecore::{Host, Link, look};

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn GetTickCount64() -> u64;
    fn ExitProcess(code: u32) -> !;
}

lzapp::program!();

fn host(op: u32, a: u64, b: u64, c: u64) -> u64 {
    // SAFETY: the kernel checks every address it is given.
    unsafe { LzStoreHost(op, a, b, c) }
}

fn give(op: u32, d: &[u8]) -> u64 {
    host(op, d.as_ptr() as u64, d.len() as u64, 0)
}

/// What the kernel has for us.
fn answer() -> Vec<u8> {
    let n = host(op::ANSWER_LEN, 0, 0, 0) as usize;
    let mut v = vec![0u8; n];
    let mut at = 0;
    while at < n {
        match host(op::ANSWER, v[at..].as_mut_ptr() as u64, (n - at) as u64, at as u64) as usize {
            0 => break,
            k => at += k,
        }
    }
    v.truncate(at);
    v
}

fn text() -> String {
    String::from_utf8(answer()).unwrap_or_default()
}

/// The answer to a call that ended well or not.
fn told(ok: u64) -> Result<String, String> {
    if ok != 0 { Ok(text()) } else { Err(text()) }
}

struct Zarus {
    surface: u64,
    px: *mut u32,
    size: usize,
}

impl Host for Zarus {
    fn apps(&mut self) -> String {
        host(op::APPS, 0, 0, 0);
        text()
    }

    fn list_url(&mut self) -> String {
        host(op::LIST_URL, 0, 0, 0);
        text()
    }

    fn offer(&mut self, list: &[u8]) -> Result<(), String> {
        if list.is_empty() {
            return Err("The list of apps came empty.".into());
        }
        told(give(op::OFFER, list)).map(|_| ())
    }

    fn begin(&mut self, id: &str) -> Result<String, String> {
        told(give(op::BEGIN, id.as_bytes()))
    }

    fn piece(&mut self, d: &[u8]) -> bool {
        d.chunks(PIECE).all(|p| give(op::PIECE, p) != 0)
    }

    fn finish(&mut self) -> Result<(), String> {
        told(host(op::FINISH, 0, 0, 0)).map(|_| ())
    }

    fn stop(&mut self, throw: bool) {
        host(op::STOP, throw as u64, 0, 0);
    }

    fn back(&mut self, id: &str) -> Result<(), String> {
        told(give(op::BACK, id.as_bytes())).map(|_| ())
    }

    fn remove(&mut self, id: &str) -> Result<(), String> {
        told(give(op::REMOVE, id.as_bytes())).map(|_| ())
    }

    fn page(&mut self) -> String {
        host(op::PAGE, 0, 0, 0);
        text()
    }

    fn open(&mut self, id: &str) {
        give(op::OPEN, id.as_bytes());
    }

    fn icon(&mut self, id: &str, side: i32) -> Option<Vec<u32>> {
        if host(op::ICON, id.as_ptr() as u64, id.len() as u64, side as u64) == 0 {
            return None;
        }
        let v: Vec<u32> = answer().as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b)).collect();
        (v.len() == (side * side) as usize).then_some(v)
    }

    fn sha256(&mut self, d: &[u8]) -> [u8; 32] {
        let ok = !d.is_empty() && give(op::SHA256, d) != 0;
        ok.then(answer).and_then(|v| v.try_into().ok()).unwrap_or_default()
    }

    fn connect(&mut self, name: &str, port: u16) -> Result<u64, String> {
        let k = give(op::CONNECT, format!("{name}:{port}").as_bytes());
        if k == 0 { Err(text()) } else { Ok(k) }
    }

    fn link(&mut self, k: u64) -> Link {
        match host(op::LINK, k, 0, 0) {
            0 => Link::Waiting,
            1 => Link::Open,
            2 => Link::Ended,
            _ => Link::Failed(text()),
        }
    }

    fn send(&mut self, k: u64, d: &[u8]) -> usize {
        (host(op::SEND, d.as_ptr() as u64, d.len() as u64, k) as usize).min(d.len())
    }

    fn receive(&mut self, k: u64, d: &mut [u8]) -> usize {
        (host(op::RECEIVE, d.as_mut_ptr() as u64, d.len() as u64, k) as usize).min(d.len())
    }

    fn hang_up(&mut self, k: u64) {
        host(op::HANG_UP, k, 0, 0);
    }

    fn clock(&mut self) -> u64 {
        host(op::CLOCK, 0, 0, 0)
    }

    fn time_of_day(&mut self) -> String {
        host(op::TIME, 0, 0, 0);
        text()
    }

    fn copy(&mut self, t: &str) {
        give(op::COPY, t.as_bytes());
    }

    fn paste(&mut self) -> Option<String> {
        host(op::PASTE, 0, 0, 0);
        Some(text()).filter(|t| !t.is_empty())
    }

    fn now(&mut self) -> u64 {
        // SAFETY: no arguments.
        unsafe { GetTickCount64() }
    }

    fn px(&mut self) -> &mut [u32] {
        // SAFETY: our surface stays where it is until we end, and `size` pixels of it are
        // in use (`EV_SIZE`); nothing else in the program touches it.
        unsafe { std::slice::from_raw_parts_mut(self.px, self.size) }
    }

    fn present(&mut self, r: Rect) {
        // SAFETY: the kernel checks the numbers against the surface.
        unsafe { LzStorePresent(self.surface, r.x as u32 as u64 | (r.y as u64) << 32, r.w as u32 as u64 | (r.h as u64) << 32) };
    }
}

fn event(ms: u32) -> Option<Event> {
    let mut e = Event::default();
    // SAFETY: the kernel fills one event.
    (unsafe { LzStoreEvent(&mut e, ms) } != 0).then_some(e)
}

#[unsafe(no_mangle)]
pub extern "C" fn start() -> ! {
    std::panic::set_hook(Box::new(|info| {
        give(op::STOPPED, info.to_string().as_bytes());
        // SAFETY: ends the program.
        unsafe { ExitProcess(255) }
    }));
    // SAFETY: plain system calls; the surface stays mapped until we end.
    unsafe {
        look::set(LzGuiLook() as u32);
        canvas::lend_font(LzGuiFont());
        let screen = LzGuiScreen();
        let (w, h) = (screen as u32, (screen >> 32) as u32);
        let title = [b'z' as u16, 0];
        let id = LzGuiCreate(w, h, title.as_ptr());
        let px = LzGuiBuffer(id);
        if id == 0 || px.is_null() {
            ExitProcess(1);
        }
        run(Zarus { surface: id, px, size: 0 }, w.min(h) as i32)
    }
}

/// `short`: the screen's shorter side.
fn run(mut h: Zarus, short: i32) -> ! {
    let mut app: Option<App> = None;
    let mut said = String::new();
    loop {
        let mut next = event(app.as_ref().map_or(1000, App::wait));
        // Everything that came meanwhile, then draw once.
        for _ in 0..64 {
            let Some(e) = next else { break };
            handle(&mut app, &mut h, short, e);
            next = event(0);
        }
        if let Some(e) = next {
            handle(&mut app, &mut h, short, e);
        }
        let Some(a) = app.as_mut() else { continue };
        a.tick(&mut h);
        // What is where, when it changed.
        let now = a.report();
        if now != said {
            give(op::REPORT, now.as_bytes());
            said = now;
        }
    }
}

fn handle(app: &mut Option<App>, h: &mut Zarus, short: i32, e: Event) {
    if e.kind == EV_LOOK {
        // SAFETY: plain system calls.
        if unsafe { look::set(LzGuiLook() as u32) | canvas::lend_font(LzGuiFont()) } && let Some(a) = app {
            a.redraw();
        }
        return;
    }
    if e.kind == EV_SIZE {
        let (w, hh) = (e.x.max(1), e.y.max(1));
        // SAFETY: our own surface; the kernel refuses sizes that don't fit it.
        if unsafe { LzGuiResize(h.surface, w as u32, hh as u32) } != 0 {
            h.size = w as usize * hh as usize;
            app.get_or_insert_with(|| App::new(h, short)).resize(w, hh);
        }
        return;
    }
    let Some(a) = app else { return };
    match e.kind {
        // (a: a keyboard is there to type on.)
        EV_DOWN => a.down(h, e.slot, e.x, e.y, e.a != 0 || e.slot == POINTER),
        EV_MOVE => a.moved(h, e.slot, e.x, e.y),
        EV_UP => a.up(h, e.slot),
        // (Bit 16: a shortcut, its code in b's low byte, Ctrl and Shift above.)
        EV_KEY if e.b & 1 << 16 != 0 => a.edit_key(h, (e.b >> 8) as u8, e.b as u8),
        EV_KEY => {
            if let Some(c) = char::from_u32(e.a as u32) {
                a.key(h, c);
            }
        }
        // (b: 1 with Ctrl, 2 sideways.)
        EV_WHEEL => a.wheel(e.x, e.y, e.a, e.b == 2),
        EV_COMMAND => {
            if let Some(c) = Cmd::ALL.get(e.a as usize) {
                a.command(h, *c);
            }
        }
        EV_CANCEL => a.cancel(),
        _ => {}
    }
}
