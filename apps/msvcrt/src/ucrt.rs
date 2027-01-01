//! The Universal C Runtime (ucrtbase.dll / api-ms-win-crt-*) additions on top of the
//! classic msvcrt: what newer MinGW (UCRT) and Microsoft-compiled programs import.
//! Start-up, the __stdio_common_* printf family, POSIX-style file descriptors, stat,
//! time and strftime, threads, setjmp/longjmp and random numbers.

use crate::stdio::{self, File};
use crate::string::{memcpy, strlen};
use crate::*;
use core::ffi::c_void;

// ---- Start-up -----------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _configure_narrow_argv(_mode: i32) -> i32 {
    build_args();
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _configure_wide_argv(_mode: i32) -> i32 {
    build_wargs();
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _initialize_narrow_environment() -> i32 {
    build_args();
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _initialize_wide_environment() -> i32 {
    build_wargs();
    0
}

static mut WENVIRON: *mut *mut u16 = core::ptr::null_mut();

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __p__wenviron() -> *mut *mut *mut u16 {
    WENVIRON = WENV.as_mut_ptr();
    &raw mut WENVIRON
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _get_initial_narrow_environment() -> *mut *mut u8 {
    build_args();
    _environ
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _get_initial_wide_environment() -> *mut *mut u16 {
    WENV.as_mut_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn _set_app_type(_t: i32) {}

static mut NEW_MODE: i32 = 0;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _set_new_mode(m: i32) -> i32 {
    let old = NEW_MODE;
    NEW_MODE = m;
    old
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _query_new_mode() -> i32 {
    NEW_MODE
}

static mut INVALID_PARAM: usize = 0;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _set_invalid_parameter_handler(h: usize) -> usize {
    let old = INVALID_PARAM;
    INVALID_PARAM = h;
    old
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _set_thread_local_invalid_parameter_handler(h: usize) -> usize {
    _set_invalid_parameter_handler(h)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _crt_atexit(f: Option<extern "C" fn()>) -> i32 {
    atexit(f)
}

#[unsafe(no_mangle)]
pub extern "C" fn _crt_at_quick_exit(_f: Option<extern "C" fn()>) -> i32 {
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _register_onexit_function(_table: *mut c_void, f: Option<extern "C" fn()>) -> i32 {
    atexit(f)
}

#[unsafe(no_mangle)]
pub extern "C" fn _initialize_onexit_table(_table: *mut c_void) -> i32 {
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn _execute_onexit_table(_table: *mut c_void) -> i32 {
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn _register_thread_local_exe_atexit_callback(_f: usize) {}

#[unsafe(no_mangle)]
pub extern "C" fn _seh_filter_exe(_code: u32, _info: *mut c_void) -> i32 {
    0 // EXCEPTION_CONTINUE_SEARCH
}

#[unsafe(no_mangle)]
pub extern "C" fn _set_fmode(m: i32) -> i32 {
    unsafe { _fmode = m };
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn __p___mb_cur_max() -> *mut i32 {
    static mut ONE: i32 = 1;
    &raw mut ONE
}

#[unsafe(no_mangle)]
pub extern "C" fn _configthreadlocale(_f: i32) -> i32 {
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn quick_exit(code: i32) -> ! {
    _exit(code)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _wassert(msg: *const u16, file: *const u16, line: u32) -> ! {
    let w = |s: *const u16| {
        let mut n = 0;
        while !s.is_null() && *s.add(n) != 0 && n < 400 {
            n += 1;
        }
        let mut b = [0u8; 400];
        for i in 0..n {
            let c = *s.add(i);
            b[i] = if c < 0x80 { c as u8 } else { b'?' };
        }
        stdio::write_console(&b[..n]);
    };
    stdio::write_console(b"Assertion failed: ");
    w(msg);
    stdio::write_console(b", file ");
    w(file);
    let mut buf = [0u8; 20];
    stdio::write_console(b", line ");
    stdio::write_console(crate::fmt::utoa(line as u64, 10, false, &mut buf));
    stdio::write_console(b"\n");
    abort()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _assert(msg: *const u8, file: *const u8, line: u32) -> ! {
    stdio::write_console(b"Assertion failed: ");
    stdio::write_console(core::slice::from_raw_parts(msg, strlen(msg)));
    stdio::write_console(b", file ");
    stdio::write_console(core::slice::from_raw_parts(file, strlen(file)));
    let mut buf = [0u8; 20];
    stdio::write_console(b", line ");
    stdio::write_console(crate::fmt::utoa(line as u64, 10, false, &mut buf));
    stdio::write_console(b"\n");
    abort()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn perror(s: *const u8) {
    let err = stdio::__acrt_iob_func(2);
    if !s.is_null() && *s != 0 {
        stdio::fputs(s, err);
        stdio::fputs(b": \0".as_ptr(), err);
    }
    stdio::fputs(strerror(*_errno()), err);
    stdio::fputs(b"\n\0".as_ptr(), err);
}

// ---- printf family (ucrt) -----------------------------------------------------------------

/// _CRT_INTERNAL_PRINTF_STANDARD_SNPRINTF_BEHAVIOR
const STANDARD_SNPRINTF: u64 = 2;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __stdio_common_vfprintf(_options: u64, f: *mut File, format: *const u8, _locale: *mut c_void, va: *const u64) -> i32 {
    stdio::vfprintf(f, format, va)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __stdio_common_vfprintf_s(options: u64, f: *mut File, format: *const u8, locale: *mut c_void, va: *const u64) -> i32 {
    __stdio_common_vfprintf(options, f, format, locale, va)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __stdio_common_vfwprintf(_options: u64, f: *mut File, format: *const u16, _locale: *mut c_void, va: *const u64) -> i32 {
    stdio::vfwprintf(f, format, va)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __stdio_common_vsprintf(options: u64, buf: *mut u8, count: usize, format: *const u8, _locale: *mut c_void, va: *const u64) -> i32 {
    if buf.is_null() || count == 0 {
        return stdio::vsnprintf(core::ptr::null_mut(), 0, format, va);
    }
    if options & STANDARD_SNPRINTF != 0 {
        stdio::vsnprintf(buf, count, format, va)
    } else {
        // Legacy: -1 when it doesn't fit (the buffer holds what fits).
        let n = stdio::vsnprintf(buf, count, format, va);
        if n as usize >= count { -1 } else { n }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __stdio_common_vsprintf_s(options: u64, buf: *mut u8, count: usize, format: *const u8, locale: *mut c_void, va: *const u64) -> i32 {
    __stdio_common_vsprintf(options | STANDARD_SNPRINTF, buf, count, format, locale, va)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __stdio_common_vsnprintf_s(options: u64, buf: *mut u8, count: usize, _max: usize, format: *const u8, locale: *mut c_void, va: *const u64) -> i32 {
    __stdio_common_vsprintf(options, buf, count, format, locale, va)
}

// ---- File descriptors ---------------------------------------------------------------------

const MAX_FDS: usize = 64;
/// fd -> handle (+1, so 0 = free). 0, 1, 2 are the console.
static mut FDS: [u64; MAX_FDS] = [0; MAX_FDS];
/// fd -> text mode (0x4000) or binary (0x8000).
static mut FD_MODE: [i32; MAX_FDS] = [0x4000; MAX_FDS];

unsafe fn fd_handle(fd: i32) -> Option<Handle> {
    match fd {
        0 => Some(GetStdHandle(-10i32 as u32)),
        1 => Some(GetStdHandle(-11i32 as u32)),
        2 => Some(GetStdHandle(-12i32 as u32)),
        3..64 if FDS[fd as usize] != 0 => Some((FDS[fd as usize] - 1) as Handle),
        _ => {
            set_errno(9); // EBADF
            None
        }
    }
}

unsafe fn new_fd(h: Handle) -> i32 {
    match (3..MAX_FDS).find(|&i| FDS[i] == 0) {
        Some(i) => {
            FDS[i] = h as u64 + 1;
            i as i32
        }
        None => {
            CloseHandle(h);
            set_errno(24);
            -1
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _open(name: *const u8, flags: i32, _pmode: i32) -> i32 {
    let access = match flags & 3 {
        0 => 0x8000_0000u32,
        1 => 0x4000_0000,
        _ => 0xC000_0000,
    };
    let (creat, trunc, excl) = (flags & 0x100 != 0, flags & 0x200 != 0, flags & 0x400 != 0);
    let disp = match (creat, trunc, excl) {
        (true, _, true) => 1, // CREATE_NEW
        (true, true, _) => 2, // CREATE_ALWAYS
        (true, false, _) => 4, // OPEN_ALWAYS
        (false, true, _) => 5, // TRUNCATE_EXISTING
        _ => 3,               // OPEN_EXISTING
    };
    let h = CreateFileA(name, access, 3, core::ptr::null_mut(), disp, 0x80, core::ptr::null_mut());
    if h as isize == -1 {
        set_errno(match GetLastError() {
            2 | 3 => 2,
            80 | 183 => 17,
            _ => 13,
        });
        return -1;
    }
    if flags & 8 != 0 {
        SetFilePointer(h, 0, core::ptr::null_mut(), 2);
    }
    let fd = new_fd(h);
    if fd >= 0 {
        FD_MODE[fd as usize] = if flags & 0x8000 != 0 { 0x8000 } else { 0x4000 };
    }
    fd
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _wopen(name: *const u16, flags: i32, pmode: i32) -> i32 {
    let mut b = [0u8; 1024];
    narrow(name, &mut b);
    _open(b.as_ptr(), flags, pmode)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _sopen_s(fd: *mut i32, name: *const u8, flags: i32, _share: i32, pmode: i32) -> i32 {
    *fd = _open(name, flags, pmode);
    if *fd < 0 { *_errno() } else { 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _close(fd: i32) -> i32 {
    if (3..MAX_FDS as i32).contains(&fd) && FDS[fd as usize] != 0 {
        CloseHandle((FDS[fd as usize] - 1) as Handle);
        FDS[fd as usize] = 0;
        0
    } else if (0..3).contains(&fd) {
        0
    } else {
        set_errno(9);
        -1
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _write(fd: i32, buf: *const u8, n: u32) -> i32 {
    let Some(h) = fd_handle(fd) else { return -1 };
    let mut w = 0;
    if WriteFile(h, buf, n, &mut w, core::ptr::null_mut()) == 0 {
        set_errno(5);
        return -1;
    }
    w as i32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _read(fd: i32, buf: *mut u8, n: u32) -> i32 {
    let Some(h) = fd_handle(fd) else { return -1 };
    let mut r = 0;
    if ReadFile(h, buf, n, &mut r, core::ptr::null_mut()) == 0 {
        set_errno(5);
        return -1;
    }
    r as i32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _lseek(fd: i32, off: i32, whence: i32) -> i32 {
    let Some(h) = fd_handle(fd) else { return -1 };
    SetFilePointer(h, off, core::ptr::null_mut(), whence as u32) as i32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _lseeki64(fd: i32, off: i64, whence: i32) -> i64 {
    _lseek(fd, off as i32, whence) as i64
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _isatty(fd: i32) -> i32 {
    match fd_handle(fd) {
        Some(h) => (GetFileType(h) == 2) as i32,
        None => 0,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _setmode(fd: i32, mode: i32) -> i32 {
    if !(0..MAX_FDS as i32).contains(&fd) {
        set_errno(9);
        return -1;
    }
    let old = FD_MODE[fd as usize];
    FD_MODE[fd as usize] = mode;
    old
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _get_osfhandle(fd: i32) -> isize {
    fd_handle(fd).map_or(-1, |h| h as isize)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _open_osfhandle(h: isize, _flags: i32) -> i32 {
    new_fd(h as Handle)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _dup(fd: i32) -> i32 {
    match fd_handle(fd) {
        Some(h) => new_fd(h),
        None => -1,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _fdopen(fd: i32, mode: *const u8) -> *mut File {
    let Some(h) = fd_handle(fd) else { return core::ptr::null_mut() };
    let m = core::slice::from_raw_parts(mode, strlen(mode));
    stdio::open_handle(h as u64, !m.contains(&b'b'), m.first() == Some(&b'a'))
}

/// UTF-16 -> bytes (UTF-8 subset: ASCII kept, others '?'), NUL-terminated.
unsafe fn narrow(s: *const u16, out: &mut [u8; 1024]) {
    let mut n = 0;
    while !s.is_null() && *s.add(n) != 0 && n < out.len() - 1 {
        let c = *s.add(n);
        out[n] = if c < 0x80 { c as u8 } else { b'_' };
        n += 1;
    }
    out[n] = 0;
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _wfopen(name: *const u16, mode: *const u16) -> *mut File {
    let (mut n, mut m) = ([0u8; 1024], [0u8; 1024]);
    narrow(name, &mut n);
    narrow(mode, &mut m);
    stdio::fopen(n.as_ptr(), m.as_ptr())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fopen_s(out: *mut *mut File, name: *const u8, mode: *const u8) -> i32 {
    *out = stdio::fopen(name, mode);
    if (*out).is_null() { *_errno() } else { 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _wfopen_s(out: *mut *mut File, name: *const u16, mode: *const u16) -> i32 {
    *out = _wfopen(name, mode);
    if (*out).is_null() { *_errno() } else { 0 }
}

#[unsafe(no_mangle)]
pub extern "C" fn _lock_file(_f: *mut File) {}

#[unsafe(no_mangle)]
pub extern "C" fn _unlock_file(_f: *mut File) {}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _fseeki64(f: *mut File, off: i64, whence: i32) -> i32 {
    stdio::fseek(f, off as i32, whence)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _ftelli64(f: *mut File) -> i64 {
    stdio::ftell(f) as i64
}

// ---- stat ---------------------------------------------------------------------------------

/// struct _stat64: dev 0, ino 4, mode 6, nlink 8, uid 10, gid 12, rdev 16, size 24,
/// atime 32, mtime 40, ctime 48 (56 bytes).
unsafe fn fill_stat(st: *mut u8, mode: u16, size: i64) {
    core::ptr::write_bytes(st, 0, 56);
    (st.add(6) as *mut u16).write_unaligned(mode);
    (st.add(8) as *mut i16).write_unaligned(1);
    (st.add(24) as *mut i64).write_unaligned(size);
    let now = time(core::ptr::null_mut());
    for o in [32, 40, 48] {
        (st.add(o) as *mut i64).write_unaligned(now);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _fstat64(fd: i32, st: *mut u8) -> i32 {
    let Some(h) = fd_handle(fd) else { return -1 };
    if GetFileType(h) == 2 {
        fill_stat(st, 0x2000 | 0o666, 0); // character device
        return 0;
    }
    let mut size = 0i64;
    GetFileSizeEx(h, &mut size);
    fill_stat(st, 0x8000 | 0o666, size);
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _stat64(name: *const u8, st: *mut u8) -> i32 {
    let a = GetFileAttributesA(name);
    if a == u32::MAX {
        set_errno(2);
        return -1;
    }
    if a & 0x10 != 0 {
        fill_stat(st, 0x4000 | 0o777, 0);
        return 0;
    }
    let h = CreateFileA(name, 0x8000_0000, 3, core::ptr::null_mut(), 3, 0x80, core::ptr::null_mut());
    let mut size = 0i64;
    if h as isize != -1 {
        GetFileSizeEx(h, &mut size);
        CloseHandle(h);
    }
    let ro = if a & 1 != 0 { 0o444 } else { 0o666 };
    fill_stat(st, 0x8000 | ro, size);
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _wstat64(name: *const u16, st: *mut u8) -> i32 {
    let mut b = [0u8; 1024];
    narrow(name, &mut b);
    _stat64(b.as_ptr(), st)
}

/// 32-bit time variants (_stat64i32 layout is the same up to size, which is 32-bit).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn _stat64i32(name: *const u8, st: *mut u8) -> i32 {
    let mut full = [0u8; 56];
    let r = _stat64(name, full.as_mut_ptr());
    // dev..rdev (20 bytes), size i32 at 20, atime 24, mtime 32, ctime 40 (48 bytes)
    core::ptr::copy_nonoverlapping(full.as_ptr(), st, 20);
    (st.add(20) as *mut i32).write_unaligned((full.as_ptr().add(24) as *const i64).read_unaligned() as i32);
    core::ptr::copy_nonoverlapping(full.as_ptr().add(32), st.add(24), 24);
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _access(name: *const u8, mode: i32) -> i32 {
    let a = GetFileAttributesA(name);
    if a == u32::MAX {
        set_errno(2);
        return -1;
    }
    if mode & 2 != 0 && a & 1 != 0 {
        set_errno(13);
        return -1;
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _fullpath(buf: *mut u8, name: *const u8, max: usize) -> *mut u8 {
    let (buf, max) = if buf.is_null() { (malloc(1024), 1024) } else { (buf, max) };
    let n = GetFullPathNameA(name, max as u32, buf, core::ptr::null_mut());
    if n == 0 || n as usize >= max {
        set_errno(34);
        return core::ptr::null_mut();
    }
    buf
}

// ---- Conversions --------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _ultoa(v: u32, buf: *mut u8, radix: i32) -> *mut u8 {
    let mut t = [0u8; 40];
    let d = crate::fmt::utoa(v as u64, radix.clamp(2, 36) as u64, false, &mut t);
    memcpy(buf, d.as_ptr(), d.len());
    *buf.add(d.len()) = 0;
    buf
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _ui64toa(v: u64, buf: *mut u8, radix: i32) -> *mut u8 {
    let mut t = [0u8; 70];
    let d = crate::fmt::utoa(v, radix.clamp(2, 36) as u64, false, &mut t);
    memcpy(buf, d.as_ptr(), d.len());
    *buf.add(d.len()) = 0;
    buf
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _itoa(v: i32, buf: *mut u8, radix: i32) -> *mut u8 {
    if v < 0 && radix == 10 {
        *buf = b'-';
        _ultoa(v.unsigned_abs(), buf.add(1), radix);
        buf
    } else {
        _ultoa(v as u32, buf, radix)
    }
}

/// The "C" locale: one byte is one character.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mbrtowc(wc: *mut u16, s: *const u8, n: usize, _st: *mut c_void) -> usize {
    if s.is_null() {
        return 0;
    }
    if n == 0 {
        return usize::MAX - 1; // (size_t)-2: incomplete
    }
    if !wc.is_null() {
        *wc = *s as u16;
    }
    (*s != 0) as usize
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mbtowc(wc: *mut u16, s: *const u8, n: usize) -> i32 {
    if s.is_null() {
        return 0;
    }
    mbrtowc(wc, s, n, core::ptr::null_mut()) as i32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcrtomb(s: *mut u8, wc: u16, _st: *mut c_void) -> usize {
    if s.is_null() {
        return 1;
    }
    if wc < 0x100 {
        *s = wc as u8;
        1
    } else {
        set_errno(42); // EILSEQ
        usize::MAX
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mbrlen(s: *const u8, n: usize, st: *mut c_void) -> usize {
    mbrtowc(core::ptr::null_mut(), s, n, st)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mbstowcs(out: *mut u16, s: *const u8, n: usize) -> usize {
    let len = strlen(s);
    if out.is_null() {
        return len;
    }
    let k = len.min(n);
    for i in 0..k {
        *out.add(i) = *s.add(i) as u16;
    }
    if k < n {
        *out.add(k) = 0;
    }
    k
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcstombs(out: *mut u8, s: *const u16, n: usize) -> usize {
    let mut len = 0;
    while *s.add(len) != 0 {
        len += 1;
    }
    if out.is_null() {
        return len;
    }
    let k = len.min(n);
    for i in 0..k {
        let c = *s.add(i);
        *out.add(i) = if c < 0x100 { c as u8 } else { b'?' };
    }
    if k < n {
        *out.add(k) = 0;
    }
    k
}

// ---- Time ---------------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Tm {
    sec: i32,
    min: i32,
    hour: i32,
    mday: i32,
    mon: i32,
    year: i32,
    wday: i32,
    yday: i32,
    isdst: i32,
}

static mut TM: Tm = Tm { sec: 0, min: 0, hour: 0, mday: 0, mon: 0, year: 0, wday: 0, yday: 0, isdst: 0 };

/// Days since 1970-01-01 -> (year, month 1-12, day). (Howard Hinnant's algorithm.)
fn civil(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn to_tm(t: i64) -> Tm {
    let days = t.div_euclid(86_400);
    let secs = t.rem_euclid(86_400);
    let (y, m, d) = civil(days);
    let yday = days - days_from_civil(y, 1, 1);
    Tm {
        sec: (secs % 60) as i32,
        min: (secs / 60 % 60) as i32,
        hour: (secs / 3600) as i32,
        mday: d as i32,
        mon: m as i32 - 1,
        year: y as i32 - 1900,
        wday: (days + 4).rem_euclid(7) as i32,
        yday: yday as i32,
        isdst: 0,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _gmtime64(t: *const i64) -> *mut Tm {
    TM = to_tm(*t);
    &raw mut TM
}

/// Local time = UTC here (no time zones yet).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn _localtime64(t: *const i64) -> *mut Tm {
    _gmtime64(t)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _gmtime64_s(out: *mut Tm, t: *const i64) -> i32 {
    *out = to_tm(*t);
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _localtime64_s(out: *mut Tm, t: *const i64) -> i32 {
    _gmtime64_s(out, t)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _gmtime32(t: *const i32) -> *mut Tm {
    TM = to_tm(*t as i64);
    &raw mut TM
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _localtime32(t: *const i32) -> *mut Tm {
    _gmtime32(t)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _mkgmtime64(tm: *mut Tm) -> i64 {
    let tmv = &mut *tm;
    // Normalise month overflow, then count.
    let y = tmv.year as i64 + 1900 + (tmv.mon as i64).div_euclid(12);
    let m = (tmv.mon as i64).rem_euclid(12) + 1;
    let days = days_from_civil(y, m, 1) + tmv.mday as i64 - 1;
    let t = days * 86_400 + tmv.hour as i64 * 3600 + tmv.min as i64 * 60 + tmv.sec as i64;
    *tm = to_tm(t);
    t
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _mktime64(tm: *mut Tm) -> i64 {
    _mkgmtime64(tm)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mktime(tm: *mut Tm) -> i64 {
    _mkgmtime64(tm)
}

#[unsafe(no_mangle)]
pub extern "C" fn _tzset() {}

static mut DAYLIGHT: i32 = 0;
static mut TIMEZONE: i32 = 0;
static mut TZNAME: [*const u8; 2] = [b"UTC\0".as_ptr(), b"UTC\0".as_ptr()];

#[unsafe(no_mangle)]
pub extern "C" fn __daylight() -> *mut i32 {
    &raw mut DAYLIGHT
}

#[unsafe(no_mangle)]
pub extern "C" fn __timezone() -> *mut i32 {
    &raw mut TIMEZONE
}

#[unsafe(no_mangle)]
pub extern "C" fn __tzname() -> *mut [*const u8; 2] {
    &raw mut TZNAME
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _get_timezone(s: *mut i32) -> i32 {
    *s = 0;
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _get_daylight(h: *mut i32) -> i32 {
    *h = 0;
    0
}

const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strftime(buf: *mut u8, max: usize, format: *const u8, tm: *const Tm) -> usize {
    let tm = &*tm;
    let f = core::slice::from_raw_parts(format, strlen(format));
    let mut out = 0usize;
    let mut ok = true;
    let mut put = |b: &[u8]| {
        for &c in b {
            if out + 1 < max {
                *buf.add(out) = c;
                out += 1;
            } else {
                ok = false;
            }
        }
    };
    let num = |v: i64, w: usize, pad: u8| {
        let mut t = [pad; 24];
        let mut s = [0u8; 24];
        let neg = v < 0;
        let d = crate::fmt::utoa(v.unsigned_abs(), 10, false, &mut s);
        let mut n = 0;
        if neg {
            t[0] = b'-';
            n = 1;
        }
        for _ in d.len()..w.saturating_sub(n) {
            t[n] = pad;
            n += 1;
        }
        t[n..n + d.len()].copy_from_slice(d);
        (t, n + d.len())
    };
    let mut i = 0;
    while i < f.len() {
        if f[i] != b'%' || i + 1 >= f.len() {
            put(&f[i..i + 1]);
            i += 1;
            continue;
        }
        i += 1;
        // Microsoft's '#' flag and C99 E/O modifiers: ignore.
        while i < f.len() && matches!(f[i], b'#' | b'E' | b'O') {
            i += 1;
        }
        let year = tm.year as i64 + 1900;
        let h12 = if tm.hour % 12 == 0 { 12 } else { tm.hour % 12 };
        macro_rules! n {
            ($v:expr, $w:expr) => {{
                let (t, k) = num($v, $w, b'0');
                put(&t[..k]);
            }};
        }
        match f.get(i).copied().unwrap_or(b'%') {
            b'a' => put(&DAYS[tm.wday.rem_euclid(7) as usize].as_bytes()[..3]),
            b'A' => put(DAYS[tm.wday.rem_euclid(7) as usize].as_bytes()),
            b'b' | b'h' => put(&MONTHS[tm.mon.rem_euclid(12) as usize].as_bytes()[..3]),
            b'B' => put(MONTHS[tm.mon.rem_euclid(12) as usize].as_bytes()),
            b'C' => n!(year / 100, 2),
            b'd' => n!(tm.mday as i64, 2),
            b'e' => {
                let (t, k) = num(tm.mday as i64, 2, b' ');
                put(&t[..k]);
            }
            b'H' => n!(tm.hour as i64, 2),
            b'I' => n!(h12 as i64, 2),
            b'j' => n!(tm.yday as i64 + 1, 3),
            b'm' => n!(tm.mon as i64 + 1, 2),
            b'M' => n!(tm.min as i64, 2),
            b'n' => put(b"\n"),
            b'p' => put(if tm.hour < 12 { b"AM" } else { b"PM" }),
            b'S' => n!(tm.sec as i64, 2),
            b't' => put(b"\t"),
            b'u' => n!(if tm.wday == 0 { 7 } else { tm.wday as i64 }, 1),
            b'w' => n!(tm.wday as i64, 1),
            b'y' => n!(year % 100, 2),
            b'Y' | b'G' => n!(year, 1),
            b'g' => n!(year % 100, 2),
            b'z' => put(b"+0000"),
            b'Z' => put(b"UTC"),
            b'%' => put(b"%"),
            b's' => n!(_mkgmtime64(&mut { *tm }), 1),
            b'U' => n!((tm.yday as i64 + 7 - tm.wday as i64) / 7, 2),
            b'W' => n!((tm.yday as i64 + 7 - (tm.wday as i64 + 6) % 7) / 7, 2),
            b'V' => n!(((tm.yday as i64 + 7 - (tm.wday as i64 + 6) % 7) / 7).max(1), 2),
            b'D' | b'x' => {
                n!(tm.mon as i64 + 1, 2);
                put(b"/");
                n!(tm.mday as i64, 2);
                put(b"/");
                n!(year % 100, 2);
            }
            b'F' => {
                n!(year, 4);
                put(b"-");
                n!(tm.mon as i64 + 1, 2);
                put(b"-");
                n!(tm.mday as i64, 2);
            }
            b'T' | b'X' => {
                n!(tm.hour as i64, 2);
                put(b":");
                n!(tm.min as i64, 2);
                put(b":");
                n!(tm.sec as i64, 2);
            }
            b'R' => {
                n!(tm.hour as i64, 2);
                put(b":");
                n!(tm.min as i64, 2);
            }
            b'r' => {
                n!(h12 as i64, 2);
                put(b":");
                n!(tm.min as i64, 2);
                put(b":");
                n!(tm.sec as i64, 2);
                put(if tm.hour < 12 { b" AM" } else { b" PM" });
            }
            b'c' => {
                put(&DAYS[tm.wday.rem_euclid(7) as usize].as_bytes()[..3]);
                put(b" ");
                put(&MONTHS[tm.mon.rem_euclid(12) as usize].as_bytes()[..3]);
                put(b" ");
                let (t, k) = num(tm.mday as i64, 2, b' ');
                put(&t[..k]);
                put(b" ");
                n!(tm.hour as i64, 2);
                put(b":");
                n!(tm.min as i64, 2);
                put(b":");
                n!(tm.sec as i64, 2);
                put(b" ");
                n!(year, 4);
            }
            other => put(&[b'%', other]),
        }
        i += 1;
    }
    if max > 0 {
        *buf.add(out) = 0;
    }
    if ok { out } else { 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _strftime_l(buf: *mut u8, max: usize, format: *const u8, tm: *const Tm, _l: *mut c_void) -> usize {
    strftime(buf, max, format, tm)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _time32(out: *mut i32) -> i32 {
    let t = time(core::ptr::null_mut()) as i32;
    if !out.is_null() {
        *out = t;
    }
    t
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _difftime64(a: i64, b: i64) -> f64 {
    (a - b) as f64
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn timespec_get(ts: *mut i64, base: i32) -> i32 {
    let mut ft = 0u64;
    GetSystemTimeAsFileTime(&mut ft);
    let t = ft - 116_444_736_000_000_000;
    *ts = (t / 10_000_000) as i64;
    *(ts.add(1) as *mut i32) = ((t % 10_000_000) * 100) as i32;
    base
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _timespec64_get(ts: *mut i64, base: i32) -> i32 {
    timespec_get(ts, base)
}

// ---- Threads ------------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _beginthreadex(sa: *mut c_void, stack: u32, start: *mut c_void, arg: *mut c_void, flags: u32, tid: *mut u32) -> usize {
    let h = CreateThread(sa, stack as usize, start, arg, flags, tid);
    if h.is_null() {
        set_errno(11); // EAGAIN
    }
    h as usize
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _endthreadex(code: u32) -> ! {
    ExitThread(code)
}

// ---- Random numbers -----------------------------------------------------------------------

/// rand_s: the CPU's hardware random number generator.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rand_s(out: *mut u32) -> i32 {
    // Not every CPU (or QEMU's default one) has RDRAND: check CPUID.1:ECX bit 30 first.
    let has_rdrand = core::arch::x86_64::__cpuid(1).ecx & (1 << 30) != 0;
    for _ in 0..if has_rdrand { 32 } else { 0 } {
        let v: u32;
        let ok: u8;
        core::arch::asm!("rdrand {v:e}", "setc {ok}", v = out(reg) v, ok = out(reg_byte) ok, options(nomem, nostack));
        if ok != 0 {
            *out = v;
            return 0;
        }
    }
    // Fallback: mix the clock, the time-stamp counter and a running counter (splitmix64).
    static mut STATE: u64 = 0;
    let mut ft = 0u64;
    GetSystemTimeAsFileTime(&mut ft);
    STATE = STATE.wrapping_add(0x9E37_79B9_7F4A_7C15 ^ ft ^ core::arch::x86_64::_rdtsc() ^ GetTickCount64().rotate_left(17));
    let mut z = STATE;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    *out = (z ^ (z >> 31)) as u32;
    0
}

// ---- setjmp / longjmp (Microsoft x64 _JUMP_BUFFER) ----------------------------------------
//
// Frame 0, Rbx 8, Rsp 0x10, Rbp 0x18, Rsi 0x20, Rdi 0x28, R12-R15 0x30-0x48, Rip 0x50,
// MxCsr 0x58, FpCsr 0x5C, Xmm6-Xmm15 0x60-0xF0. longjmp doesn't run unwind handlers.

core::arch::global_asm!(
    ".globl __intrinsic_setjmpex",
    ".globl __intrinsic_setjmp",
    ".globl _setjmp",
    ".globl _setjmpex",
    ".globl setjmp",
    "__intrinsic_setjmpex:",
    "__intrinsic_setjmp:",
    "_setjmp:",
    "_setjmpex:",
    "setjmp:",
    "mov [rcx], rdx",
    "mov [rcx + 0x08], rbx",
    "lea rax, [rsp + 8]",
    "mov [rcx + 0x10], rax",
    "mov [rcx + 0x18], rbp",
    "mov [rcx + 0x20], rsi",
    "mov [rcx + 0x28], rdi",
    "mov [rcx + 0x30], r12",
    "mov [rcx + 0x38], r13",
    "mov [rcx + 0x40], r14",
    "mov [rcx + 0x48], r15",
    "mov rax, [rsp]",
    "mov [rcx + 0x50], rax",
    "stmxcsr [rcx + 0x58]",
    "fnstcw [rcx + 0x5C]",
    "movdqu [rcx + 0x60], xmm6",
    "movdqu [rcx + 0x70], xmm7",
    "movdqu [rcx + 0x80], xmm8",
    "movdqu [rcx + 0x90], xmm9",
    "movdqu [rcx + 0xA0], xmm10",
    "movdqu [rcx + 0xB0], xmm11",
    "movdqu [rcx + 0xC0], xmm12",
    "movdqu [rcx + 0xD0], xmm13",
    "movdqu [rcx + 0xE0], xmm14",
    "movdqu [rcx + 0xF0], xmm15",
    "xor eax, eax",
    "ret",
    ".globl longjmp",
    "longjmp:",
    "mov eax, edx",
    "test eax, eax",
    "jnz 2f",
    "mov eax, 1",
    "2:",
    "mov rbx, [rcx + 0x08]",
    "mov rbp, [rcx + 0x18]",
    "mov rsi, [rcx + 0x20]",
    "mov rdi, [rcx + 0x28]",
    "mov r12, [rcx + 0x30]",
    "mov r13, [rcx + 0x38]",
    "mov r14, [rcx + 0x40]",
    "mov r15, [rcx + 0x48]",
    "ldmxcsr [rcx + 0x58]",
    "fnclex",
    "fldcw [rcx + 0x5C]",
    "movdqu xmm6, [rcx + 0x60]",
    "movdqu xmm7, [rcx + 0x70]",
    "movdqu xmm8, [rcx + 0x80]",
    "movdqu xmm9, [rcx + 0x90]",
    "movdqu xmm10, [rcx + 0xA0]",
    "movdqu xmm11, [rcx + 0xB0]",
    "movdqu xmm12, [rcx + 0xC0]",
    "movdqu xmm13, [rcx + 0xD0]",
    "movdqu xmm14, [rcx + 0xE0]",
    "movdqu xmm15, [rcx + 0xF0]",
    "mov rsp, [rcx + 0x10]",
    "jmp qword ptr [rcx + 0x50]",
);
