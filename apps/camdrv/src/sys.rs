// SPDX-License-Identifier: GPL-2.0-only
//
//! What the driver asks of the system: the chips' I2C buses, the receiver's registers,
//! memory the receiver can write to, time, and a line in the log.

use crate::camlink;
use core::ffi::c_void;
use core::fmt::{self, Write};

#[repr(C)]
#[derive(Default)]
pub struct Job {
    pub id: u64,
    pub kind: u64,
    pub len: u64,
    pub now: i64,
}

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    pub fn ExitProcess(code: u32) -> !;
    fn Sleep(ms: u32);
    fn QueryPerformanceCounter(at: *mut u64) -> i32;
    fn QueryPerformanceFrequency(a_second: *mut u64) -> i32;
}

#[link(name = "lzgui", kind = "raw-dylib")]
unsafe extern "system" {
    /// The next job, waiting for one. 0: none is coming, end.
    pub fn LzJobTake(job: *mut Job) -> u64;
    pub fn LzJobRead(what: u64, at: u64, to: *mut u8, len: u64) -> u64;
    pub fn LzJobDone(id: u64, answer: *const u8, len: u64) -> u64;
    fn LzJobLog(text: *const u8, len: u64) -> u64;
    fn LzDevMap(len: u64) -> u64;
    fn LzDevMemory(k: u64, len: u64, physical: *mut u64) -> u64;
    fn LzDevI2c(device: u64, out: *const u8, out_len: u64, into: *mut u8, into_len: u64) -> u64;
}

/// A short text (what doesn't fit is left out): the driver needs no heap.
pub struct Text {
    b: [u8; 400],
    n: usize,
}

impl Text {
    pub fn of(args: fmt::Arguments) -> Text {
        let mut t = Text { b: [0; 400], n: 0 };
        let _ = t.write_fmt(args);
        t
    }

    /// Bytes that are no text (an answer).
    pub fn raw(b: &[u8]) -> Text {
        let mut t = Text { b: [0; 400], n: b.len().min(400) };
        t.b[..t.n].copy_from_slice(&b[..t.n]);
        t
    }

    pub fn bytes(&self) -> &[u8] {
        &self.b[..self.n]
    }
}

impl Write for Text {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for c in s.chars() {
            if self.n + c.len_utf8() > self.b.len() {
                break;
            }
            self.n += c.encode_utf8(&mut self.b[self.n..]).len();
        }
        Ok(())
    }
}

impl fmt::Display for Text {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(core::str::from_utf8(self.bytes()).unwrap_or("?"))
    }
}

macro_rules! text {
    ($($t:tt)*) => { $crate::sys::Text::of(format_args!($($t)*)) };
}
pub(crate) use text;

pub fn log(t: Text) {
    // SAFETY: a text of our own.
    unsafe { LzJobLog(t.b.as_ptr(), t.n as u64) };
}

/// Microseconds since some moment.
pub fn now_us() -> u64 {
    let (mut at, mut a_second) = (0, 0);
    // SAFETY: two numbers of our own.
    unsafe {
        QueryPerformanceCounter(&mut at);
        QueryPerformanceFrequency(&mut a_second);
    }
    (at as u128 * 1_000_000 / a_second.max(1) as u128) as u64
}

/// Wait for at least `us` microseconds.
pub fn pause(us: u64) {
    let until = now_us() + us;
    loop {
        let left = until.saturating_sub(now_us());
        if left == 0 {
            return;
        }
        if left > 1500 {
            // SAFETY: only waits.
            unsafe { Sleep((left / 1000) as u32) };
        } else {
            core::hint::spin_loop();
        }
    }
}

/// Rest for a moment, about `ms`.
pub fn rest(ms: u32) {
    // SAFETY: only waits.
    unsafe { Sleep(ms) };
}

/// Send `out` to a chip, then read what it has to say into `into`.
pub fn i2c(bus: u8, address: u8, out: &[u8], into: &mut [u8]) -> Result<(), &'static str> {
    let device = (bus as u64) << 8 | address as u64;
    // SAFETY: both are ours, with their lengths.
    match unsafe { LzDevI2c(device, out.as_ptr(), out.len() as u64, into.as_mut_ptr(), into.len() as u64) } {
        0 => Ok(()),
        camlink::I2C_NO_ANSWER => Err("no answer"),
        camlink::I2C_TIMEOUT => Err("timeout"),
        camlink::I2C_TOO_LONG => Err("transfer too long"),
        camlink::I2C_NOT_YOURS => Err("not available"),
        _ => Err("refused"),
    }
}

/// The first `len` bytes of the receiver's registers.
pub fn registers(len: usize) -> Result<u64, Text> {
    // SAFETY: gives an address, or 0.
    match unsafe { LzDevMap(len as u64) } {
        0 => Err(text!("no camera receiver")),
        at => Ok(at),
    }
}

/// Memory that the receiver can write to.
#[derive(Clone, Copy)]
pub struct Piece {
    pub k: usize,
    /// Where it is for us, and for the receiver.
    pub at: u64,
    pub physical: u64,
}

/// Piece `k`, `len` bytes in one stretch (always the same one, also for the next run of the
/// driver, with what is in it).
pub fn memory(k: usize, len: usize) -> Result<Piece, Text> {
    let mut physical = 0;
    // SAFETY: `physical` is ours; gives an address, or 0.
    match unsafe { LzDevMemory(k as u64, len as u64, &mut physical) } {
        0 => Err(text!("out of memory for camera buffers")),
        at => Ok(Piece { k, at, physical }),
    }
}

// ---- what the compiler expects to find ----

#[unsafe(no_mangle)]
pub static _fltused: i32 = 0;

/// Named by the unwinding tables of Rust's ready-built core; a panic ends the program.
#[unsafe(no_mangle)]
pub extern "C" fn __CxxFrameHandler3() {}

/// The whole stack is there from the start.
#[unsafe(no_mangle)]
pub extern "C" fn __chkstk() {}

/// # Safety
/// As C's.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memcpy(to: *mut c_void, from: *const c_void, n: usize) -> *mut c_void {
    // SAFETY: the caller's.
    unsafe { core::arch::asm!("rep movsb", inout("rcx") n => _, inout("rdi") to => _, inout("rsi") from => _, options(nostack, preserves_flags)) };
    to
}

/// # Safety
/// As C's.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memset(to: *mut c_void, v: i32, n: usize) -> *mut c_void {
    // SAFETY: the caller's.
    unsafe { core::arch::asm!("rep stosb", inout("rcx") n => _, inout("rdi") to => _, in("al") v as u8, options(nostack, preserves_flags)) };
    to
}

/// # Safety
/// As C's.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memmove(to: *mut c_void, from: *const c_void, n: usize) -> *mut c_void {
    // SAFETY: the caller's; from the end if the start would be written over first.
    unsafe {
        if (to as usize).wrapping_sub(from as usize) >= n {
            return memcpy(to, from, n);
        }
        for i in (0..n).rev() {
            (to as *mut u8).add(i).write_volatile((from as *const u8).add(i).read_volatile());
        }
    }
    to
}

/// # Safety
/// As C's.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memcmp(a: *const c_void, b: *const c_void, n: usize) -> i32 {
    for i in 0..n {
        // SAFETY: the caller's.
        let (x, y) = unsafe { ((a as *const u8).add(i).read_volatile(), (b as *const u8).add(i).read_volatile()) };
        if x != y {
            return x as i32 - y as i32;
        }
    }
    0
}
