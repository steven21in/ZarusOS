//! SETTINGS.EXE: the window of Settings, a program of its own.
//!
//! It draws the whole inside of its window into a surface that is never shown as a window;
//! the desktop copies the parts it presents (src/progwin.rs) and passes it fingers. Everything
//! it shows it asks the kernel for (facts.rs), and what is tapped it tells the kernel, which
//! decides and does it (src/settings.rs): this program can change nothing by itself. The
//! sheets for PINs, passwords and people are the kernel's own, over this window. Until
//! 2026-12-31 the pages were a part of the kernel, and they still use the kernel's names, which
//! kernel.rs, also.rs and desktop.rs here stand in for; some files are the kernel's own, some
//! the Gallery's.
//!
//! Build: cargo build --release   (in this folder), then copy
//! target/x86_64-pc-windows-msvc/release/settings.exe to apps/bin/settings.exe

#![no_std]
#![no_main]
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

extern crate alloc;

mod also;
mod codes;
mod desktop;
#[path = "../../../src/field.rs"]
#[allow(dead_code)]
mod field;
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
mod photos;
#[path = "../../gallery/src/sched.rs"]
#[allow(dead_code)]
mod sched;
mod time;
mod wire;
use also::input;
use kernel::*;
/// (The mouse is this finger: src/ui.rs.)
mod ui {
    pub const POINTER_SLOT: usize = 15;
}
use lzcommon::{calendar, enhance};

const OS_NAME: &str = "Zarus OS";

use core::sync::atomic::Ordering;
use host::{Event, Op};
use lzapp::calls::*;
use touch::TouchEvent;

lzapp::program!();

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn ExitProcess(code: u32) -> !;
}

/// The desktop's look, icons and font.
fn look() {
    // SAFETY: system calls; a font stays where it is until we end.
    unsafe {
        theme::set(LzGuiLook() as u32);
        let f = LzGuiFont();
        if !f.is_null() {
            framebuffer::use_font(core::slice::from_raw_parts(f.add(8), (f as *const u64).read() as usize));
        }
    }
    kernel::follow();
    icons::set_style(theme::ICONS.load(Ordering::Relaxed));
}

#[unsafe(no_mangle)]
pub extern "C" fn start() -> ! {
    // SAFETY: plain system calls; the surface stays mapped until we end.
    unsafe {
        let screen = LzGuiScreen();
        let (w, h) = (screen as u32, (screen >> 32) as u32);
        let title = [b'S' as u16, 0];
        let id = LzGuiCreate(w, h, title.as_ptr());
        let px = LzGuiBuffer(id);
        if id == 0 || px.is_null() {
            ExitProcess(1);
        }
        host::SURFACE.store(id, Ordering::Relaxed);
        framebuffer::init(px, (w as usize, h as usize));
        look();
        run(id, w as usize * h as usize)
    }
}

fn run(id: u64, room: usize) -> ! {
    let mut next: Option<Event> = None;
    let mut looked = 0;
    loop {
        if let Some(e) = next.take().or_else(|| host::event(desktop::rest_ms())) {
            handle(e, id, room, &mut next);
        }
        let now = time::uptime_ms();
        if now - looked >= desktop::rest_ms() as u64 && next.is_none() {
            looked = now;
            desktop::tick();
        }
        desktop::tell_report();
    }
}

fn handle(e: Event, id: u64, room: usize, next: &mut Option<Event>) {
    let slot = e.slot as usize & 15;
    match e.kind {
        host::EV_SIZE => {
            let (w, h) = (e.x.max(1) as usize, e.y.max(1) as usize);
            // SAFETY: our own surface; the kernel refuses sizes that don't fit it.
            if w * h <= room && unsafe { LzGuiResize(id, w as u32, h as u32) } != 0 {
                desktop::resize(w, h);
            }
        }
        host::EV_LOOK => {
            look();
            desktop::changed();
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
            );
            gesture::set_stamp(0);
        }
        host::EV_CANCEL => desktop::cancel(),
        host::EV_WHEEL if e.b == 0 => desktop::wheel(e.x, e.y, e.a),
        host::EV_FRONT => desktop::to_front(e.a != 0),
        host::EV_CHANGED => desktop::changed(),
        _ => {}
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    host::tell(Op::Log, alloc::format!("stopped: {info}"));
    // SAFETY: ends the program.
    unsafe { ExitProcess(255) }
}
