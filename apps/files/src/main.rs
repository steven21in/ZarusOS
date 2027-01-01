//! FILES.EXE: the window of Files, a program of its own.
//!
//! It draws the whole inside of its window into a surface that is never shown as a window;
//! the desktop copies the parts it presents (src/filesapp.rs) and passes it fingers, keys
//! and menu commands (src/user/filescalls.rs: LzFiles* calls). The kernel keeps the open
//! folder (its src/files.rs), and copies, moves and deletes; here is what is seen of it. Until
//! 2026-12-31 this was a part of the kernel: explorer.rs and renameui.rs still use the kernel's
//! names, which desktop.rs, files.rs and kernel.rs here stand in for; some files are the
//! kernel's own, some the Gallery's.
//!
//! Build: cargo build --release   (in this folder), then copy
//! target/x86_64-pc-windows-msvc/release/files.exe to apps/bin/files.exe

#![no_std]
#![no_main]
#![allow(clippy::too_many_arguments)]

extern crate alloc;

mod desktop;
#[path = "../../../src/field.rs"]
#[allow(dead_code)]
mod field;
mod files;
#[path = "../../gallery/src/framebuffer.rs"]
#[allow(dead_code)]
mod framebuffer;
#[path = "../../../src/gesture.rs"]
#[allow(dead_code)]
mod gesture;
#[path = "../../gallery/src/heap.rs"]
mod heap;
mod host;
#[path = "../../../src/icons.rs"]
#[allow(dead_code)]
mod icons;
mod kernel;
#[path = "../../../src/lightlook.rs"]
#[allow(dead_code)]
mod lightlook;
#[path = "../../gallery/src/sched.rs"]
#[allow(dead_code)]
mod sched;
#[path = "../../gallery/src/time.rs"]
#[allow(dead_code, unused_imports)]
mod time;
use kernel::{fat, input, prefs, theme, touch, ui, xhci};

use alloc::string::String;
use core::sync::atomic::Ordering;
use host::{Event, Op};
use lzapp::calls::*;
use lzcommon::{calendar, enhance};
use touch::TouchEvent;
use xhci::Key;

lzapp::program!();

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn ExitProcess(code: u32) -> !;
}

/// The desktop's look and font.
fn look() {
    // SAFETY: system calls; a font stays where it is until we end.
    unsafe {
        theme::set(LzGuiLook() as u32);
        let f = LzGuiFont();
        if !f.is_null() {
            framebuffer::use_font(core::slice::from_raw_parts(f.add(8), (f as *const u64).read() as usize));
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn start() -> ! {
    // SAFETY: plain system calls; the surface stays mapped until we end.
    unsafe {
        let screen = LzGuiScreen();
        let (w, h) = (screen as u32, (screen >> 32) as u32);
        let title = [b'F' as u16, 0];
        let id = LzGuiCreate(w, h, title.as_ptr());
        let px = LzGuiBuffer(id);
        if id == 0 || px.is_null() {
            ExitProcess(1);
        }
        host::SURFACE.store(id, Ordering::Relaxed);
        framebuffer::init(px, (w as usize, h as usize));
        look();
        kernel::info::read();
        desktop::start();
        run(id, w as usize * h as usize)
    }
}

fn run(id: u64, room: usize) -> ! {
    let (mut told, mut kept) = (String::new(), desktop::kept());
    let mut next: Option<Event> = None;
    loop {
        if let Some(e) = next.take().or_else(|| host::event(250)) {
            handle(e, id, room, &mut next);
        }
        let now = desktop::report();
        if now != told {
            host::tell(Op::Report, &[&now]);
            told = now;
        }
        let now = desktop::kept();
        if now != kept {
            host::tell(Op::Keep, &[&now]);
            kept = now;
        }
    }
}

fn handle(e: Event, id: u64, room: usize, next: &mut Option<Event>) {
    if matches!(e.kind, host::EV_DOWN | host::EV_MOVE | host::EV_UP | host::EV_KEY) {
        xhci::MODS_HELD.store((e.b >> 8) as u8, Ordering::Relaxed);
    }
    let slot = e.slot as usize & 15;
    match e.kind {
        host::EV_SIZE => {
            let (w, h) = (e.x.max(1) as usize, e.y.max(1) as usize);
            // SAFETY: our own surface; the kernel refuses sizes that don't fit it.
            if w * h <= room && unsafe { LzGuiResize(id, w as u32, h as u32) } != 0 {
                kernel::info::read();
                desktop::resize(w, h);
            }
        }
        host::EV_LOOK => {
            look();
            desktop::redraw();
        }
        host::EV_DOWN | host::EV_MOVE | host::EV_UP => {
            // The latest of several moves that wait is enough.
            let mut e = e;
            while e.kind == host::EV_MOVE {
                match host::event(0) {
                    Some(n) if n.kind == host::EV_MOVE && n.slot == e.slot => {
                        gesture::set_stamp(e.t * 1000);
                        gesture::track(TouchEvent::Move { slot, x: e.x, y: e.y });
                        e = n;
                    }
                    n => {
                        *next = n;
                        break;
                    }
                }
            }
            gesture::set_stamp(e.t * 1000);
            desktop::touch(
                match e.kind {
                    host::EV_DOWN => TouchEvent::Down { slot, x: e.x, y: e.y },
                    host::EV_MOVE => TouchEvent::Move { slot, x: e.x, y: e.y },
                    _ => TouchEvent::Up { slot },
                },
                e.a,
                e.t,
            );
            gesture::set_stamp(0);
        }
        host::EV_CANCEL => desktop::cancel(),
        // (Not with Ctrl, and not sideways.)
        host::EV_WHEEL if e.b == 0 => desktop::wheel(e.x, e.y, e.a),
        host::EV_KEY if e.b & 1 << 16 != 0 => desktop::key(Key::Shortcut((e.b >> 8) as u8, e.b as u8)),
        host::EV_KEY => {
            let Some(c) = char::from_u32(e.a as u32) else { return };
            desktop::key(match c {
                '\r' => Key::Enter,
                '\u{1b}' => Key::Escape,
                '\u{8}' => Key::Backspace,
                '\t' => Key::Tab,
                '\u{2190}' => Key::Left,
                '\u{2191}' => Key::Up,
                '\u{2192}' => Key::Right,
                '\u{2193}' => Key::Down,
                c => Key::Char(c),
            });
        }
        // (One after another, right here: the next may be about what this one picks. What takes
        // time gets a thread of its own there.)
        host::EV_COMMAND => {
            if let Ok(l) = host::text(Op::Command, &[]) {
                desktop::command(&l);
            }
        }
        host::EV_GIVEN => {
            if let Ok(t) = host::text(Op::Asked, &[]) {
                host::tell(Op::Reply, &[&desktop::shell(&t)]);
            }
        }
        host::EV_FRONT => desktop::to_front(e.a != 0),
        host::EV_CHANGED => desktop::changed(),
        host::EV_PICKED => desktop::picked(e.a as usize),
        host::EV_ANSWERED => desktop::answered(),
        _ => {}
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    host::tell(Op::Log, &[&alloc::format!("stopped: {info}")]);
    // SAFETY: ends the program.
    unsafe { ExitProcess(255) }
}
