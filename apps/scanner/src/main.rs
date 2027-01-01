//! SCANNER.EXE: the part of Zarus OS's malware scanner that takes files apart, a program
//! of its own: the pattern rules (yara.rs, yarape.rs) and the check of who signed a file
//! (codesign.rs). A file made to break it ends this program, not the kernel, whose side
//! is src/user/scanner.rs. It gets the bytes of one file at a time and gives back a short text;
//! it opens no files and asks for nothing else.
//!
//! Until 2026-12-30 these files were a part of the kernel.
//!
//! Build: cargo build --release   (in this folder), then copy
//! target/x86_64-pc-windows-msvc/release/scanner.exe to apps/bin/scanner.exe

#![no_std]
#![no_main]

extern crate alloc;

#[allow(dead_code)]
mod codesign;
#[path = "../../common/src/crypto.rs"]
#[allow(dead_code)]
mod crypto;
#[path = "../../gallery/src/heap.rs"]
mod heap;
#[allow(dead_code)]
mod yara;
#[allow(dead_code)]
mod yarape;

use alloc::string::String;
use alloc::vec::Vec;
use core::ffi::c_void;
use core::sync::atomic::{AtomicPtr, AtomicU8, AtomicUsize, Ordering};

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn ExitProcess(code: u32) -> !;
    fn CreateThread(security: *const c_void, stack: usize, start: extern "system" fn(*mut c_void) -> u32, with: *mut c_void, flags: u32, id: *mut u32) -> *mut c_void;
    fn SwitchToThread() -> i32;
}

#[link(name = "lzgui", kind = "raw-dylib")]
unsafe extern "system" {
    /// The next file to look at, waiting for one. 0: none is coming, end.
    fn LzScanTake(job: *mut Job) -> u64;
    /// `len` bytes from `at` on of `what`: a job's number, or one of the lists.
    fn LzScanRead(what: u64, at: u64, to: *mut u8, len: u64) -> u64;
    /// What was found in job `id`.
    fn LzScanDone(id: u64, text: *const u8, len: u64) -> u64;
    fn LzScanLog(text: *const u8, len: u64) -> u64;
}

// Keep in step with src/user/scanner.rs.
const RULES: u64 = 1;
const ROOTS: u64 = 2;
/// The most of a file read at once.
const PIECE: usize = 1 << 20;

#[repr(C)]
#[derive(Default)]
struct Job {
    id: u64,
    /// 1: match the rules, 2: who signed it.
    kind: u64,
    len: u64,
    /// Seconds since 1970 (0: unknown).
    now: i64,
}

/// All `len` bytes of `what` (None: they aren't there).
fn read(what: u64, len: usize) -> Option<Vec<u8>> {
    let mut v = alloc::vec![0u8; len];
    let mut at = 0;
    while at < len {
        let n = PIECE.min(len - at);
        // SAFETY: room for `n` bytes there.
        if unsafe { LzScanRead(what, at as u64, v.as_mut_ptr().add(at), n as u64) } != n as u64 {
            return None;
        }
        at += n;
    }
    Some(v)
}

/// A list of the kernel's, read once and kept: the kernel starts this program again when
/// it has a new one.
struct List {
    what: u64,
    /// 0: not read yet, 1: being read, 2: read.
    state: AtomicU8,
    at: AtomicPtr<u8>,
    len: AtomicUsize,
}

static RULE_LIST: List = List::new(RULES);
static ROOT_LIST: List = List::new(ROOTS);

impl List {
    const fn new(what: u64) -> List {
        List { what, state: AtomicU8::new(0), at: AtomicPtr::new(core::ptr::null_mut()), len: AtomicUsize::new(0) }
    }

    /// Its bytes (none: the kernel has no such list).
    fn get(&self) -> &'static [u8] {
        if self.state.compare_exchange(0, 1, Ordering::Acquire, Ordering::Acquire).is_ok() {
            // SAFETY: asks only for its length.
            let len = unsafe { LzScanRead(self.what, 0, core::ptr::null_mut(), 0) } as usize;
            let v: &'static mut [u8] = read(self.what, len).unwrap_or_default().leak();
            self.at.store(v.as_mut_ptr(), Ordering::Relaxed);
            self.len.store(v.len(), Ordering::Relaxed);
            self.state.store(2, Ordering::Release);
        }
        while self.state.load(Ordering::Acquire) != 2 {
            // SAFETY: no arguments.
            unsafe { SwitchToThread() };
        }
        // SAFETY: stored above, and never freed.
        unsafe { core::slice::from_raw_parts(self.at.load(Ordering::Relaxed), self.len.load(Ordering::Relaxed)) }
    }
}

/// The rules that match, a line each.
fn rules(data: &[u8]) -> String {
    let mut out = String::new();
    if let Some((r, _)) = yara::Rules::parse(RULE_LIST.get()) {
        for k in r.scan(data) {
            out.push_str(r.label(k));
            out.push('\n');
        }
    }
    out
}

/// "V" and the publisher, "B" and what is wrong with the signature, or "U": none.
fn signer(data: &[u8], now: i64) -> String {
    let roots = ROOT_LIST.get();
    match codesign::check_with(data, (!roots.is_empty()).then_some(roots), (now != 0).then_some(now)) {
        codesign::Check::Unsigned => String::from("U"),
        codesign::Check::Verified(name) => alloc::format!("V{name}"),
        codesign::Check::Bad(why) => alloc::format!("B{why}"),
    }
}

extern "system" fn work(_: *mut c_void) -> u32 {
    loop {
        let mut job = Job::default();
        // SAFETY: the kernel fills it in.
        if unsafe { LzScanTake(&mut job) } == 0 {
            // SAFETY: ends the program (the other thread has nothing to do either).
            unsafe { ExitProcess(0) }
        }
        // (Gone already: nobody waits for it any more.)
        let Some(data) = read(job.id, job.len as usize) else { continue };
        let found = match job.kind {
            1 => rules(&data),
            _ => signer(&data, job.now),
        };
        // SAFETY: a text of our own.
        unsafe { LzScanDone(job.id, found.as_ptr(), found.len() as u64) };
    }
}

/// Room for the deepest nesting the checks allow.
const STACK: usize = 1 << 20;

#[unsafe(no_mangle)]
pub extern "C" fn start() -> ! {
    // Two at a time: a program that someone opens doesn't wait for Scan Now's file.
    // SAFETY: plain system calls; `work` uses nothing it is given.
    unsafe {
        for _ in 0..2 {
            CreateThread(core::ptr::null(), STACK, work, core::ptr::null_mut(), 0, core::ptr::null_mut());
        }
        ExitThread(0)
    }
}

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn ExitThread(code: u32) -> !;
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let t = alloc::format!("stopped: {info}");
    // SAFETY: a text of our own; ends the program.
    unsafe {
        LzScanLog(t.as_ptr(), t.len() as u64);
        ExitProcess(255)
    }
}
