//! Zarus OS's own user32.dll and gdi32.dll (one DLL serves both names): windows,
//! messages, painting, text and bitmaps for Windows programs, written from scratch
//! in Rust.
//!
//! It runs in user mode inside each program, like the real ones, so window
//! procedures are simply called. It talks to the OS through kernel32 and a few
//! "lzgui" system calls: each top-level window is a surface the kernel shows on the
//! desktop; this DLL draws straight into the surface's pixels, and gets touches and
//! keys back as events.
//!
//! Build: cargo build --release (in this folder), then copy
//! target/x86_64-pc-windows-msvc/release/user32.dll to apps/bin/user32.dll.

#![no_std]
#![allow(unsafe_op_in_unsafe_fn, static_mut_refs, non_snake_case, dead_code, clashing_extern_declarations, invalid_runtime_symbol_definitions, clippy::missing_safety_doc)]

extern crate alloc;

mod ctl;
mod gdi;
mod win;

use alloc::string::String;
use alloc::vec::Vec;
use core::ffi::c_void;

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn VirtualAlloc(addr: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut u8;
    fn GetTickCount64() -> u64;
    fn ExitProcess(code: u32) -> !;
    fn GetStdHandle(which: u32) -> *mut c_void;
    fn WriteFile(h: *mut c_void, buf: *const u8, len: u32, written: *mut u32, ov: *mut c_void) -> i32;
}

#[link(name = "lzgui", kind = "raw-dylib")]
unsafe extern "system" {
    fn LzGuiCreate(w: u32, h: u32, title: *const u16) -> u64;
    fn LzGuiBuffer(id: u64) -> *mut u32;
    fn LzGuiResize(id: u64, w: u32, h: u32) -> u64;
    fn LzGuiPresent(id: u64) -> u64;
    fn LzGuiTitle(id: u64, title: *const u16) -> u64;
    fn LzGuiShow(id: u64, visible: u64, activate: u64) -> u64;
    fn LzGuiDestroy(id: u64) -> u64;
    fn LzGuiEvent(event: *mut u8, timeout_ms: u32) -> u64;
    fn LzGuiFont() -> *const u8;
    fn LzGuiScreen() -> u64;
}

// ---- Memory ------------------------------------------------------------------------------

struct Heap(linked_list_allocator::LockedHeap);

const ARENA: usize = 64 << 20;

unsafe impl core::alloc::GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: core::alloc::Layout) -> *mut u8 {
        let mut h = self.0.lock();
        if h.size() == 0 {
            // MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE
            let p = VirtualAlloc(core::ptr::null_mut(), ARENA, 0x3000, 4);
            if p.is_null() {
                return p;
            }
            h.init(p, ARENA);
        }
        h.allocate_first_fit(layout).map_or(core::ptr::null_mut(), |p| p.as_ptr())
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: core::alloc::Layout) {
        self.0.lock().deallocate(core::ptr::NonNull::new_unchecked(ptr), layout);
    }
}

#[global_allocator]
static HEAP: Heap = Heap(linked_list_allocator::LockedHeap::empty());

fn say(msg: &[u8]) {
    unsafe {
        let mut n = 0;
        WriteFile(GetStdHandle(-12i32 as u32), msg.as_ptr(), msg.len() as u32, &mut n, core::ptr::null_mut());
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    say(b"user32: internal error\n");
    unsafe { ExitProcess(255) }
}

#[unsafe(no_mangle)]
pub static _fltused: i32 = 0;

// Rust's core may call these; we have no C runtime.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memcpy(d: *mut u8, s: *const u8, n: usize) -> *mut u8 {
    for i in 0..n {
        *d.add(i) = *s.add(i);
    }
    d
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memmove(d: *mut u8, s: *const u8, n: usize) -> *mut u8 {
    if (d as usize) < (s as usize) {
        for i in 0..n {
            *d.add(i) = *s.add(i);
        }
    } else {
        for i in (0..n).rev() {
            *d.add(i) = *s.add(i);
        }
    }
    d
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memset(d: *mut u8, c: i32, n: usize) -> *mut u8 {
    for i in 0..n {
        *d.add(i) = c as u8;
    }
    d
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    for i in 0..n {
        let (x, y) = (*a.add(i), *b.add(i));
        if x != y {
            return x as i32 - y as i32;
        }
    }
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __chkstk() {}

// ---- Strings -----------------------------------------------------------------------------

/// A NUL-terminated UTF-16 string (or the first `n` units; n < 0 = up to NUL).
pub(crate) unsafe fn wstr(p: *const u16, n: isize) -> Vec<u16> {
    if p.is_null() {
        return Vec::new();
    }
    let mut v = Vec::new();
    let mut i = 0;
    loop {
        if n >= 0 && i >= n as usize {
            break;
        }
        let c = *p.add(i);
        if n < 0 && c == 0 {
            break;
        }
        v.push(c);
        i += 1;
    }
    v
}

/// A NUL-terminated ANSI (UTF-8) string as UTF-16.
pub(crate) unsafe fn astr(p: *const u8, n: isize) -> Vec<u16> {
    if p.is_null() {
        return Vec::new();
    }
    let mut b = Vec::new();
    let mut i = 0;
    loop {
        if n >= 0 && i >= n as usize {
            break;
        }
        let c = *p.add(i);
        if n < 0 && c == 0 {
            break;
        }
        b.push(c);
        i += 1;
    }
    match core::str::from_utf8(&b) {
        Ok(s) => s.encode_utf16().collect(),
        Err(_) => b.iter().map(|&c| c as u16).collect(), // Latin-1
    }
}

pub(crate) fn to_string(w: &[u16]) -> String {
    char::decode_utf16(w.iter().copied()).map(|c| c.unwrap_or('?')).collect()
}

/// Copy UTF-16 text into a buffer of `cap` units (NUL-terminated, cut to fit).
/// Returns the units copied (without the NUL).
pub(crate) unsafe fn put_w(text: &[u16], buf: *mut u16, cap: usize) -> usize {
    if buf.is_null() || cap == 0 {
        return 0;
    }
    let n = text.len().min(cap - 1);
    for (i, &c) in text[..n].iter().enumerate() {
        *buf.add(i) = c;
    }
    *buf.add(n) = 0;
    n
}

pub(crate) unsafe fn put_a(text: &[u16], buf: *mut u8, cap: usize) -> usize {
    if buf.is_null() || cap == 0 {
        return 0;
    }
    let s = to_string(text);
    let b = s.as_bytes();
    let n = b.len().min(cap - 1);
    for (i, &c) in b[..n].iter().enumerate() {
        *buf.add(i) = c;
    }
    *buf.add(n) = 0;
    n
}

pub(crate) fn now() -> u64 {
    unsafe { GetTickCount64() }
}

// ---- The font (Inter, SIL OFL 1.1), shared with the desktop ---------------------------------

pub(crate) struct Glyph {
    pub adv: i32,
    pub xoff: i32,
    pub w: usize,
    pub h: usize,
    pub alpha: &'static [u8],
}

static mut FONT: Option<(&'static [u8], Vec<(usize, Vec<usize>)>)> = None;

fn font() -> &'static (&'static [u8], Vec<(usize, Vec<usize>)>) {
    unsafe {
        if FONT.is_none() {
            let p = LzGuiFont();
            let data: &'static [u8] = if p.is_null() {
                &[]
            } else {
                let len = (p as *const u64).read_unaligned() as usize;
                core::slice::from_raw_parts(p.add(8), len)
            };
            let mut fonts = Vec::new();
            let mut at = 4;
            while at < data.len() {
                let h = data[at] as usize;
                at += 1;
                let mut offs = Vec::with_capacity(95);
                for _ in 32..127 {
                    offs.push(at);
                    at += 3 + data[at + 2] as usize * h;
                }
                fonts.push((h, offs));
            }
            FONT = Some((data, fonts));
        }
        FONT.as_ref().unwrap()
    }
}

/// Font heights we have (each in regular and bold).
pub(crate) const SIZES: [usize; 3] = [16, 24, 32];

pub(crate) fn glyph(ch: u16, size: usize, bold: bool) -> Option<Glyph> {
    let (data, fonts) = font();
    let f = fonts.iter().filter(|(h, _)| *h == size).nth(bold as usize)?;
    let code = ch as usize;
    let code = if (32..127).contains(&code) { code } else { '?' as usize };
    let at = f.1[code - 32];
    let w = data[at + 2] as usize;
    Some(Glyph { adv: data[at] as i32, xoff: data[at + 1] as i8 as i32, w, h: f.0, alpha: &data[at + 3..at + 3 + w * f.0] })
}

pub(crate) fn text_width(text: &[u16], size: usize, bold: bool) -> i32 {
    text.iter().map(|&c| glyph(c, size, bold).map_or(0, |g| g.adv)).sum()
}

pub(crate) fn screen() -> (i32, i32) {
    let v = unsafe { LzGuiScreen() };
    ((v & 0xFFFF_FFFF) as i32, (v >> 32) as i32)
}
