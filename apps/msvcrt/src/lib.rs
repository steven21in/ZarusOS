//! Zarus OS's own msvcrt.dll: the classic Microsoft C runtime that MinGW-built (and
//! older MSVC-built) programs import, written from scratch in Rust.
//!
//! It runs in user mode inside each program, like the real one, and only talks to the
//! OS through kernel32 (our kernel32, in the kernel). That means functions that call
//! back into the program (qsort, atexit, _initterm) just work.
//!
//! Build: cargo build --release (in this folder), then copy
//! target/x86_64-pc-windows-msvc/release/msvcrt.dll to apps/bin/msvcrt.dll.

#![no_std]
#![allow(unsafe_op_in_unsafe_fn, unknown_lints, suspicious_runtime_symbol_definitions)]
#![allow(non_upper_case_globals, non_camel_case_types, static_mut_refs, clippy::missing_safety_doc)]

mod fmt;
mod stdio;
mod string;
mod ucrt;
mod math;
mod seh;

use core::ffi::c_void;

pub type Handle = *mut c_void;

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    pub fn GetStdHandle(which: u32) -> Handle;
    pub fn WriteFile(h: Handle, buf: *const u8, len: u32, written: *mut u32, ov: *mut c_void) -> i32;
    pub fn ReadFile(h: Handle, buf: *mut u8, len: u32, read: *mut u32, ov: *mut c_void) -> i32;
    pub fn CreateFileA(name: *const u8, access: u32, share: u32, sa: *mut c_void, disp: u32, flags: u32, tmpl: Handle) -> Handle;
    pub fn CloseHandle(h: Handle) -> i32;
    pub fn SetFilePointer(h: Handle, dist: i32, high: *mut i32, method: u32) -> u32;
    pub fn DeleteFileA(name: *const u8) -> i32;
    pub fn GetProcessHeap() -> Handle;
    pub fn HeapAlloc(heap: Handle, flags: u32, size: usize) -> *mut u8;
    pub fn HeapFree(heap: Handle, flags: u32, mem: *mut u8) -> i32;
    pub fn HeapReAlloc(heap: Handle, flags: u32, mem: *mut u8, size: usize) -> *mut u8;
    pub fn GetCommandLineA() -> *const u8;
    pub fn GetLastError() -> u32;
    pub fn GetTickCount64() -> u64;
    pub fn GetSystemTimeAsFileTime(ft: *mut u64);
    pub fn ExitProcess(code: u32) -> !;
    pub fn CreateThread(sa: *mut c_void, stack: usize, start: *mut c_void, arg: *mut c_void, flags: u32, tid: *mut u32) -> Handle;
    pub fn ExitThread(code: u32) -> !;
    pub fn GetFileType(h: Handle) -> u32;
    pub fn GetFileSizeEx(h: Handle, size: *mut i64) -> i32;
    pub fn GetFileAttributesA(name: *const u8) -> u32;
    pub fn GetFullPathNameA(name: *const u8, len: u32, buf: *mut u8, part: *mut *mut u8) -> u32;
    pub fn CreateFileW(name: *const u16, access: u32, share: u32, sa: *mut c_void, disp: u32, flags: u32, tmpl: Handle) -> Handle;
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    stdio::write_console(b"msvcrt: internal error\n");
    unsafe { ExitProcess(255) }
}

/// Needed by the linker whenever floating point is used.
#[unsafe(no_mangle)]
pub static _fltused: i32 = 0;

// ---- Program start-up and shutdown (what MinGW's and MSVC's start code calls) ---------

#[unsafe(no_mangle)]
pub static mut _fmode: i32 = 0;
#[unsafe(no_mangle)]
pub static mut _commode: i32 = 0;
static mut ENV: [*mut u8; 1] = [core::ptr::null_mut()];
#[unsafe(no_mangle)]
pub static mut __initenv: *mut *mut u8 = core::ptr::null_mut();
#[unsafe(no_mangle)]
pub static mut _environ: *mut *mut u8 = core::ptr::null_mut();
static mut ERRNO: i32 = 0;
static mut ARGC: i32 = 0;
static mut ARGV: *mut *mut u8 = core::ptr::null_mut();
#[unsafe(no_mangle)]
pub static mut __argc: i32 = 0;
#[unsafe(no_mangle)]
pub static mut __argv: *mut *mut u8 = core::ptr::null_mut();

const MAX_EXIT_FUNCS: usize = 64;
static mut EXIT_FUNCS: [Option<extern "C" fn()>; MAX_EXIT_FUNCS] = [None; MAX_EXIT_FUNCS];
static mut EXIT_COUNT: usize = 0;

pub fn heap() -> Handle {
    unsafe { GetProcessHeap() }
}

/// Split the command line the way Windows programs expect: spaces separate arguments,
/// "double quotes" group, \" is a literal quote.
pub(crate) unsafe fn build_args() {
    if !ARGV.is_null() {
        return;
    }
    let cmd = GetCommandLineA();
    let len = string::strlen(cmd);
    // Worst case: every char its own argument. One buffer holds all the strings.
    let buf = HeapAlloc(heap(), 0, len + 1 + len / 2 + 2);
    let argv = HeapAlloc(heap(), 0, (len / 2 + 2) * 8) as *mut *mut u8;
    let (mut i, mut o, mut n) = (0usize, 0usize, 0usize);
    loop {
        while i < len && (*cmd.add(i) == b' ' || *cmd.add(i) == b'\t') {
            i += 1;
        }
        if i >= len {
            break;
        }
        *argv.add(n) = buf.add(o);
        n += 1;
        let mut quoted = false;
        while i < len {
            let c = *cmd.add(i);
            if c == b'\\' && i + 1 < len && *cmd.add(i + 1) == b'"' {
                *buf.add(o) = b'"';
                o += 1;
                i += 2;
                continue;
            }
            if c == b'"' {
                quoted = !quoted;
                i += 1;
                continue;
            }
            if !quoted && (c == b' ' || c == b'\t') {
                break;
            }
            *buf.add(o) = c;
            o += 1;
            i += 1;
        }
        *buf.add(o) = 0;
        o += 1;
    }
    *argv.add(n) = core::ptr::null_mut();
    ARGC = n as i32;
    ARGV = argv;
    __argc = ARGC;
    __argv = ARGV;
    __initenv = ENV.as_mut_ptr();
    _environ = ENV.as_mut_ptr();
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __getmainargs(argc: *mut i32, argv: *mut *mut *mut u8, env: *mut *mut *mut u8, _glob: i32, _si: *mut c_void) -> i32 {
    build_args();
    *argc = ARGC;
    *argv = ARGV;
    *env = ENV.as_mut_ptr();
    0
}

// Wide (UTF-16) start-up, for programs built with -municode (wmain / wWinMain).
pub(crate) static mut WENV: [*mut u16; 1] = [core::ptr::null_mut()];
#[unsafe(no_mangle)]
pub static mut __winitenv: *mut *mut u16 = core::ptr::null_mut();
#[unsafe(no_mangle)]
pub static mut _wenviron: *mut *mut u16 = core::ptr::null_mut();
#[unsafe(no_mangle)]
pub static mut _wcmdln: *mut u16 = core::ptr::null_mut();
#[unsafe(no_mangle)]
pub static mut __wargv: *mut *mut u16 = core::ptr::null_mut();

/// A heap copy of a narrow (UTF-8) string as UTF-16.
unsafe fn widen(s: *const u8) -> *mut u16 {
    let n = string::strlen(s);
    let text = core::str::from_utf8(core::slice::from_raw_parts(s, n)).unwrap_or("?");
    let out = HeapAlloc(heap(), 0, (text.encode_utf16().count() + 1) * 2) as *mut u16;
    let mut k = 0;
    for u in text.encode_utf16() {
        *out.add(k) = u;
        k += 1;
    }
    *out.add(k) = 0;
    out
}

pub(crate) unsafe fn build_wargs() {
    build_args();
    if !__wargv.is_null() {
        return;
    }
    let wargv = HeapAlloc(heap(), 0, (ARGC as usize + 1) * 8) as *mut *mut u16;
    for i in 0..ARGC as usize {
        *wargv.add(i) = widen(*ARGV.add(i));
    }
    *wargv.add(ARGC as usize) = core::ptr::null_mut();
    __wargv = wargv;
    // The part after the program name, as WinMain's command line.
    _wcmdln = widen(GetCommandLineA());
    __winitenv = WENV.as_mut_ptr();
    _wenviron = WENV.as_mut_ptr();
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __wgetmainargs(argc: *mut i32, argv: *mut *mut *mut u16, env: *mut *mut *mut u16, _glob: i32, _si: *mut c_void) -> i32 {
    build_wargs();
    *argc = ARGC;
    *argv = __wargv;
    *env = WENV.as_mut_ptr();
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __p___wargv() -> *mut *mut *mut u16 {
    build_wargs();
    &raw mut __wargv
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __p__wcmdln() -> *mut *mut u16 {
    build_wargs();
    &raw mut _wcmdln
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __p___argc() -> *mut i32 {
    build_args();
    &raw mut __argc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __p___argv() -> *mut *mut *mut u8 {
    build_args();
    &raw mut __argv
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __p__fmode() -> *mut i32 {
    &raw mut _fmode
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __p__commode() -> *mut i32 {
    &raw mut _commode
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __p__environ() -> *mut *mut *mut u8 {
    build_args();
    &raw mut _environ
}

#[unsafe(no_mangle)]
pub extern "C" fn __set_app_type(_t: i32) {}

#[unsafe(no_mangle)]
pub extern "C" fn __setusermatherr(_f: *mut c_void) {}

/// Call every non-null function pointer in [start, end): C/C++ initialisers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn _initterm(start: *const Option<extern "C" fn()>, end: *const Option<extern "C" fn()>) {
    let mut p = start;
    while p < end {
        if let Some(f) = *p {
            f();
        }
        p = p.add(1);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _initterm_e(start: *const Option<extern "C" fn() -> i32>, end: *const Option<extern "C" fn() -> i32>) -> i32 {
    let mut p = start;
    while p < end {
        if let Some(f) = *p {
            let r = f();
            if r != 0 {
                return r;
            }
        }
        p = p.add(1);
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _onexit(f: Option<extern "C" fn()>) -> Option<extern "C" fn()> {
    if EXIT_COUNT >= MAX_EXIT_FUNCS {
        return None;
    }
    EXIT_FUNCS[EXIT_COUNT] = f;
    EXIT_COUNT += 1;
    f
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn atexit(f: Option<extern "C" fn()>) -> i32 {
    if _onexit(f).is_some() { 0 } else { -1 }
}

unsafe fn run_exit_funcs() {
    while EXIT_COUNT > 0 {
        EXIT_COUNT -= 1;
        if let Some(f) = EXIT_FUNCS[EXIT_COUNT].take() {
            f();
        }
    }
    stdio::flush_all();
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _cexit() {
    run_exit_funcs();
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _c_exit() {}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn exit(code: i32) -> ! {
    run_exit_funcs();
    ExitProcess(code as u32)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _exit(code: i32) -> ! {
    stdio::flush_all();
    ExitProcess(code as u32)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _amsg_exit(n: i32) -> ! {
    stdio::write_console(b"runtime error ");
    let mut b = [0u8; 12];
    stdio::write_console(fmt::utoa(n as u64, 10, false, &mut b));
    stdio::write_console(b"\n");
    _exit(255)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn abort() -> ! {
    stdio::write_console(b"abnormal program termination\n");
    _exit(3)
}

#[unsafe(no_mangle)]
pub extern "C" fn _lock(_n: i32) {}

#[unsafe(no_mangle)]
pub extern "C" fn _unlock(_n: i32) {}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _errno() -> *mut i32 {
    &raw mut ERRNO
}

pub fn set_errno(e: i32) {
    unsafe { ERRNO = e };
}

#[unsafe(no_mangle)]
pub extern "C" fn ___lc_codepage_func() -> u32 {
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn ___mb_cur_max_func() -> i32 {
    1
}

#[unsafe(no_mangle)]
pub static mut __mb_cur_max: i32 = 1;

static mut EMPTY: [u8; 1] = [0];
static mut DOT: [u8; 2] = [b'.', 0];
/// struct lconv: 10 char* fields, then chars and wide pointers; all "C" locale.
static mut LCONV: [usize; 19] = [0; 19];

#[unsafe(no_mangle)]
pub unsafe extern "C" fn localeconv() -> *mut c_void {
    for i in 0..10 {
        LCONV[i] = EMPTY.as_mut_ptr() as usize;
    }
    LCONV[0] = DOT.as_mut_ptr() as usize;
    LCONV[10] = usize::MAX; // int_frac_digits etc.: CHAR_MAX ("not available")
    LCONV[11] = usize::MAX;
    LCONV.as_mut_ptr() as *mut c_void
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn setlocale(_cat: i32, _locale: *const u8) -> *const u8 {
    b"C\0".as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn signal(_sig: i32, _f: usize) -> usize {
    0 // SIG_DFL: signals aren't delivered yet
}

#[unsafe(no_mangle)]
pub extern "C" fn raise(_sig: i32) -> i32 {
    unsafe { abort() }
}

/// Only called while dispatching an exception, which this OS doesn't do yet.

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strerror(n: i32) -> *const u8 {
    match n {
        1 => b"Operation not permitted\0".as_ptr(),
        2 => b"No such file or directory\0".as_ptr(),
        5 => b"Input/output error\0".as_ptr(),
        9 => b"Bad file descriptor\0".as_ptr(),
        12 => b"Not enough memory\0".as_ptr(),
        13 => b"Permission denied\0".as_ptr(),
        17 => b"File exists\0".as_ptr(),
        20 => b"Not a directory\0".as_ptr(),
        21 => b"Is a directory\0".as_ptr(),
        22 => b"Invalid argument\0".as_ptr(),
        24 => b"Too many open files\0".as_ptr(),
        28 => b"No space left on device\0".as_ptr(),
        33 => b"Domain error\0".as_ptr(),
        34 => b"Result too large\0".as_ptr(),
        _ => b"Unknown error\0".as_ptr(),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getenv(_name: *const u8) -> *const u8 {
    core::ptr::null()
}

// ---- Memory -----------------------------------------------------------------------

#[unsafe(no_mangle)]
pub unsafe extern "C" fn malloc(size: usize) -> *mut u8 {
    let p = HeapAlloc(heap(), 0, size.max(1));
    if p.is_null() {
        set_errno(12); // ENOMEM
    }
    p
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn calloc(n: usize, size: usize) -> *mut u8 {
    let Some(total) = n.checked_mul(size) else {
        set_errno(12);
        return core::ptr::null_mut();
    };
    HeapAlloc(heap(), 8, total.max(1)) // HEAP_ZERO_MEMORY
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn realloc(p: *mut u8, size: usize) -> *mut u8 {
    if p.is_null() {
        return malloc(size);
    }
    if size == 0 {
        free(p);
        return core::ptr::null_mut();
    }
    HeapReAlloc(heap(), 0, p, size)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn free(p: *mut u8) {
    if !p.is_null() {
        HeapFree(heap(), 0, p);
    }
}

// ---- Sorting and searching ---------------------------------------------------------

type Compare = unsafe extern "C" fn(*const c_void, *const c_void) -> i32;

unsafe fn swap_bytes(a: *mut u8, b: *mut u8, n: usize) {
    for i in 0..n {
        let t = a.add(i).read_volatile();
        a.add(i).write_volatile(b.add(i).read_volatile());
        b.add(i).write_volatile(t);
    }
}

/// Heap sort: no recursion, no extra memory, O(n log n) always.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn qsort(base: *mut c_void, n: usize, size: usize, cmp: Compare) {
    let at = |i: usize| (base as *mut u8).add(i * size);
    let sift = |mut root: usize, end: usize| {
        loop {
            let mut child = 2 * root + 1;
            if child >= end {
                break;
            }
            if child + 1 < end && cmp(at(child) as _, at(child + 1) as _) < 0 {
                child += 1;
            }
            if cmp(at(root) as _, at(child) as _) >= 0 {
                break;
            }
            swap_bytes(at(root), at(child), size);
            root = child;
        }
    };
    if n < 2 || size == 0 {
        return;
    }
    for start in (0..n / 2).rev() {
        sift(start, n);
    }
    for end in (1..n).rev() {
        swap_bytes(at(0), at(end), size);
        sift(0, end);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bsearch(key: *const c_void, base: *const c_void, n: usize, size: usize, cmp: Compare) -> *mut c_void {
    let (mut lo, mut hi) = (0usize, n);
    while lo < hi {
        let mid = (lo + hi) / 2;
        let p = (base as *const u8).add(mid * size);
        let c = cmp(key, p as _);
        if c == 0 {
            return p as *mut c_void;
        }
        if c < 0 { hi = mid } else { lo = mid + 1 }
    }
    core::ptr::null_mut()
}

// ---- Time and random numbers ---------------------------------------------------------

#[unsafe(no_mangle)]
pub unsafe extern "C" fn clock() -> i32 {
    GetTickCount64() as i32 // CLOCKS_PER_SEC is 1000
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn time(out: *mut i64) -> i64 {
    let mut ft = 0u64;
    GetSystemTimeAsFileTime(&mut ft);
    let t = (ft / 10_000_000) as i64 - 11_644_473_600;
    if !out.is_null() {
        *out = t;
    }
    t
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _time64(out: *mut i64) -> i64 {
    time(out)
}

static mut SEED: u32 = 1;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn srand(seed: u32) {
    SEED = seed;
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rand() -> i32 {
    SEED = SEED.wrapping_mul(214013).wrapping_add(2531011);
    ((SEED >> 16) & 0x7FFF) as i32
}

#[unsafe(no_mangle)]
pub extern "C" fn abs(v: i32) -> i32 {
    v.wrapping_abs()
}

#[unsafe(no_mangle)]
pub extern "C" fn labs(v: i32) -> i32 {
    v.wrapping_abs()
}
