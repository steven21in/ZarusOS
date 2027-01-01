//! stdio.h: FILE streams over kernel32 handles (console, and files on the USB stick).
//!
//! No buffering: every write goes straight to the OS (the kernel keeps open files in
//! memory and saves them on close). Text-mode files get \n <-> \r\n translation, like on
//! Windows.

use crate::fmt::{self, Args};
use crate::string::{memcpy, strlen};
use crate::*;

/// Same size as Microsoft's FILE (48 bytes), so programs that index _iob still work.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct File {
    handle: u64,
    flags: u32, // 1 = in use, 2 = text mode, 4 = append
    unget: i32, // -1 = none
    eof: u32,
    err: u32,
    pending_cr: u32,
    _pad: [u8; 20],
}

const EMPTY_FILE: File = File { handle: 0, flags: 0, unget: -1, eof: 0, err: 0, pending_cr: 0, _pad: [0; 20] };
const MAX_FILES: usize = 32;
const EOF: i32 = -1;

#[unsafe(no_mangle)]
pub static mut _iob: [File; MAX_FILES] = [EMPTY_FILE; MAX_FILES];

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __iob_func() -> *mut File {
    init_std();
    _iob.as_mut_ptr()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __acrt_iob_func(i: u32) -> *mut File {
    init_std();
    _iob.as_mut_ptr().add(i as usize)
}

unsafe fn init_std() {
    if _iob[1].flags != 0 {
        return;
    }
    for (i, which) in [(0usize, -10i32), (1, -11), (2, -12)] {
        _iob[i] = EMPTY_FILE;
        _iob[i].handle = GetStdHandle(which as u32) as u64;
        _iob[i].flags = 1 | 2;
    }
}

unsafe fn stdout() -> *mut File {
    init_std();
    &raw mut _iob[1]
}

pub fn write_console(b: &[u8]) {
    unsafe {
        let mut w = 0;
        WriteFile(GetStdHandle(-11i32 as u32), b.as_ptr(), b.len() as u32, &mut w, core::ptr::null_mut());
    }
}

pub fn flush_all() {}

unsafe fn raw_write(f: *mut File, b: &[u8]) -> bool {
    let mut w = 0;
    let ok = WriteFile((*f).handle as Handle, b.as_ptr(), b.len() as u32, &mut w, core::ptr::null_mut()) != 0;
    if !ok {
        (*f).err = 1;
    }
    ok
}

/// Write bytes to a stream (with \n -> \r\n in text mode). Returns false on error.
unsafe fn put(f: *mut File, b: &[u8]) -> bool {
    if f.is_null() || (*f).flags == 0 {
        return false;
    }
    if (*f).flags & 2 == 0 {
        return raw_write(f, b);
    }
    let mut start = 0;
    for i in 0..b.len() {
        if b[i] == b'\n' {
            if !raw_write(f, &b[start..i]) || !raw_write(f, b"\r\n") {
                return false;
            }
            start = i + 1;
        }
    }
    start == b.len() || raw_write(f, &b[start..])
}

/// Read one byte (with \r\n -> \n in text mode), or EOF.
unsafe fn get(f: *mut File) -> i32 {
    if f.is_null() || (*f).flags == 0 {
        return EOF;
    }
    if (*f).unget >= 0 {
        let c = (*f).unget;
        (*f).unget = -1;
        return c;
    }
    loop {
        let mut c = 0u8;
        let mut n = 0u32;
        if ReadFile((*f).handle as Handle, &mut c, 1, &mut n, core::ptr::null_mut()) == 0 {
            (*f).err = 1;
            return EOF;
        }
        if n == 0 {
            (*f).eof = 1;
            return EOF;
        }
        if c == b'\r' && (*f).flags & 2 != 0 {
            continue;
        }
        return c as i32;
    }
}

/// A FILE over an already open handle (_fdopen, _wfopen).
pub unsafe fn open_handle(h: u64, text: bool, append: bool) -> *mut File {
    init_std();
    let Some(slot) = (3..MAX_FILES).find(|&i| _iob[i].flags == 0) else {
        set_errno(24);
        return core::ptr::null_mut();
    };
    _iob[slot] = EMPTY_FILE;
    _iob[slot].handle = h;
    _iob[slot].flags = 1 | if text { 2 } else { 0 } | if append { 4 } else { 0 };
    &raw mut _iob[slot]
}

pub unsafe fn handle_of(f: *mut File) -> u64 {
    if f.is_null() { u64::MAX } else { (*f).handle }
}

// ---- Opening and closing --------------------------------------------------------------

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fopen(name: *const u8, mode: *const u8) -> *mut File {
    init_std();
    let m = core::slice::from_raw_parts(mode, strlen(mode));
    let plus = m.contains(&b'+');
    let (access, disposition, append) = match m.first() {
        Some(b'r') => (if plus { 0xC000_0000 } else { 0x8000_0000 }, 3u32, false), // OPEN_EXISTING
        Some(b'w') => (if plus { 0xC000_0000 } else { 0x4000_0000 }, 2, false),    // CREATE_ALWAYS
        Some(b'a') => (if plus { 0xC000_0000 } else { 0x4000_0000 }, 4, true),     // OPEN_ALWAYS
        _ => {
            set_errno(22); // EINVAL
            return core::ptr::null_mut();
        }
    };
    let Some(slot) = (3..MAX_FILES).find(|&i| _iob[i].flags == 0) else {
        set_errno(24); // EMFILE
        return core::ptr::null_mut();
    };
    let h = CreateFileA(name, access, 1, core::ptr::null_mut(), disposition, 0x80, core::ptr::null_mut());
    if h as isize == -1 {
        set_errno(if GetLastError() == 2 { 2 } else { 13 }); // ENOENT / EACCES
        return core::ptr::null_mut();
    }
    if append {
        SetFilePointer(h, 0, core::ptr::null_mut(), 2);
    }
    let text = !m.contains(&b'b') && _fmode & 0x8000 == 0; // _O_BINARY
    _iob[slot] = EMPTY_FILE;
    _iob[slot].handle = h as u64;
    _iob[slot].flags = 1 | if text { 2 } else { 0 } | if append { 4 } else { 0 };
    &raw mut _iob[slot]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fclose(f: *mut File) -> i32 {
    if f.is_null() || (*f).flags == 0 {
        return EOF;
    }
    let ok = CloseHandle((*f).handle as Handle) != 0;
    *f = EMPTY_FILE;
    if ok { 0 } else { EOF }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remove(name: *const u8) -> i32 {
    if DeleteFileA(name) != 0 { 0 } else { -1 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fflush(_f: *mut File) -> i32 {
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn setvbuf(_f: *mut File, _buf: *mut u8, _mode: i32, _size: usize) -> i32 {
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn setbuf(_f: *mut File, _buf: *mut u8) {}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn feof(f: *mut File) -> i32 {
    (*f).eof as i32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ferror(f: *mut File) -> i32 {
    (*f).err as i32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn clearerr(f: *mut File) {
    (*f).eof = 0;
    (*f).err = 0;
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _fileno(f: *mut File) -> i32 {
    f.offset_from(_iob.as_ptr()) as i32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fseek(f: *mut File, off: i32, whence: i32) -> i32 {
    (*f).unget = -1;
    (*f).eof = 0;
    if SetFilePointer((*f).handle as Handle, off, core::ptr::null_mut(), whence as u32) == u32::MAX { -1 } else { 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ftell(f: *mut File) -> i32 {
    SetFilePointer((*f).handle as Handle, 0, core::ptr::null_mut(), 1) as i32 - ((*f).unget >= 0) as i32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rewind(f: *mut File) {
    fseek(f, 0, 0);
    (*f).err = 0;
}

// ---- Reading and writing --------------------------------------------------------------

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fwrite(p: *const u8, size: usize, n: usize, f: *mut File) -> usize {
    let total = size * n;
    if total == 0 {
        return 0;
    }
    if put(f, core::slice::from_raw_parts(p, total)) { n } else { 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fread(p: *mut u8, size: usize, n: usize, f: *mut File) -> usize {
    let total = size * n;
    if total == 0 || f.is_null() {
        return 0;
    }
    let mut got = 0;
    if (*f).flags & 2 == 0 && (*f).unget < 0 {
        let mut r = 0u32;
        if ReadFile((*f).handle as Handle, p, total as u32, &mut r, core::ptr::null_mut()) == 0 {
            (*f).err = 1;
        }
        got = r as usize;
    } else {
        while got < total {
            let c = get(f);
            if c == EOF {
                break;
            }
            *p.add(got) = c as u8;
            got += 1;
        }
    }
    if got < total {
        (*f).eof = 1;
    }
    got / size
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fputc(c: i32, f: *mut File) -> i32 {
    if put(f, &[c as u8]) { c & 0xFF } else { EOF }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn putc(c: i32, f: *mut File) -> i32 {
    fputc(c, f)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn putchar(c: i32) -> i32 {
    fputc(c, stdout())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _flsbuf(c: i32, f: *mut File) -> i32 {
    fputc(c, f)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fputs(s: *const u8, f: *mut File) -> i32 {
    if put(f, core::slice::from_raw_parts(s, strlen(s))) { 0 } else { EOF }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn puts(s: *const u8) -> i32 {
    let f = stdout();
    if put(f, core::slice::from_raw_parts(s, strlen(s))) && put(f, b"\n") { 0 } else { EOF }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fgetc(f: *mut File) -> i32 {
    get(f)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getc(f: *mut File) -> i32 {
    get(f)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _filbuf(f: *mut File) -> i32 {
    get(f)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getchar() -> i32 {
    init_std();
    get(&raw mut _iob[0])
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ungetc(c: i32, f: *mut File) -> i32 {
    if c == EOF || f.is_null() {
        return EOF;
    }
    (*f).unget = c & 0xFF;
    (*f).eof = 0;
    c
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fgets(buf: *mut u8, n: i32, f: *mut File) -> *mut u8 {
    if n <= 0 {
        return core::ptr::null_mut();
    }
    let mut i = 0usize;
    while (i as i32) < n - 1 {
        let c = get(f);
        if c == EOF {
            break;
        }
        *buf.add(i) = c as u8;
        i += 1;
        if c == b'\n' as i32 {
            break;
        }
    }
    if i == 0 {
        return core::ptr::null_mut();
    }
    *buf.add(i) = 0;
    buf
}

// ---- printf family --------------------------------------------------------------------

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vfprintf(f: *mut File, format: *const u8, va: *const u64) -> i32 {
    let mut ok = true;
    let n = fmt::format(format, &mut Args { p: va }, &mut |b| ok &= put(f, b));
    if ok { n as i32 } else { -1 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vprintf(format: *const u8, va: *const u64) -> i32 {
    vfprintf(stdout(), format, va)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vsprintf(buf: *mut u8, format: *const u8, va: *const u64) -> i32 {
    let mut at = 0usize;
    let n = fmt::format(format, &mut Args { p: va }, &mut |b| {
        memcpy(buf.add(at), b.as_ptr(), b.len());
        at += b.len();
    });
    *buf.add(at) = 0;
    n as i32
}

/// C99: always NUL-terminates (if size > 0), returns the full length.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vsnprintf(buf: *mut u8, size: usize, format: *const u8, va: *const u64) -> i32 {
    let mut at = 0usize;
    let room = size.saturating_sub(1);
    let n = fmt::format(format, &mut Args { p: va }, &mut |b| {
        let k = b.len().min(room.saturating_sub(at));
        if k > 0 {
            memcpy(buf.add(at), b.as_ptr(), k);
        }
        at += k;
    });
    if size > 0 {
        *buf.add(at) = 0;
    }
    n as i32
}

/// Microsoft's: -1 if it didn't fit, and then no NUL terminator.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn _vsnprintf(buf: *mut u8, size: usize, format: *const u8, va: *const u64) -> i32 {
    let mut at = 0usize;
    let n = fmt::format(format, &mut Args { p: va }, &mut |b| {
        let k = b.len().min(size.saturating_sub(at));
        if k > 0 {
            memcpy(buf.add(at), b.as_ptr(), k);
        }
        at += k;
    });
    if n < size {
        *buf.add(n) = 0;
        n as i32
    } else if n == size {
        n as i32
    } else {
        -1
    }
}

/// Wide printf to a stream: the format made narrow (where %s and %S swap meaning:
/// in wide printf %s is a wide string), then the narrow engine.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vfwprintf(f: *mut File, format: *const u16, va: *const u64) -> i32 {
    let mut n = 0;
    while *format.add(n) != 0 {
        n += 1;
    }
    let narrow = HeapAlloc(crate::heap(), 0, n * 4 + 1);
    let mut o = 0;
    let mut pct = false;
    for c in char::decode_utf16(core::slice::from_raw_parts(format, n).iter().copied()) {
        let c = c.unwrap_or('?');
        let c = match c {
            's' if pct => 'S',
            'S' if pct => 's',
            'c' if pct => 'C',
            'C' if pct => 'c',
            _ => c,
        };
        if c == '%' {
            pct = !pct;
        } else if pct && (c.is_ascii_alphabetic() && !"hlLwIjzt".contains(c)) {
            pct = false;
        }
        let mut b = [0u8; 4];
        for &x in c.encode_utf8(&mut b).as_bytes() {
            *narrow.add(o) = x;
            o += 1;
        }
    }
    *narrow.add(o) = 0;
    let r = vfprintf(f, narrow, va);
    HeapFree(crate::heap(), 0, narrow);
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vwprintf(format: *const u16, va: *const u64) -> i32 {
    vfwprintf(stdout(), format, va)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fputwc(c: u16, f: *mut File) -> u16 {
    let ch = char::from_u32(c as u32).unwrap_or('?');
    let mut b = [0u8; 4];
    let s = ch.encode_utf8(&mut b);
    if fwrite(s.as_ptr(), 1, s.len(), f) == s.len() { c } else { 0xFFFF }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn putwchar(c: u16) -> u16 {
    fputwc(c, stdout())
}

// printf(fmt, ...) and friends: spill the register arguments into the caller's shadow
// space, so all arguments sit in a row on the stack, and pass a pointer to them on.
core::arch::global_asm!(
    ".globl printf",
    "printf:",
    "mov [rsp+8], rcx", "mov [rsp+16], rdx", "mov [rsp+24], r8", "mov [rsp+32], r9",
    "lea rdx, [rsp+16]",
    "jmp vprintf",
    ".globl fprintf",
    "fprintf:",
    "mov [rsp+8], rcx", "mov [rsp+16], rdx", "mov [rsp+24], r8", "mov [rsp+32], r9",
    "lea r8, [rsp+24]",
    "jmp vfprintf",
    ".globl sprintf",
    "sprintf:",
    "mov [rsp+8], rcx", "mov [rsp+16], rdx", "mov [rsp+24], r8", "mov [rsp+32], r9",
    "lea r8, [rsp+24]",
    "jmp vsprintf",
    ".globl snprintf",
    "snprintf:",
    "mov [rsp+8], rcx", "mov [rsp+16], rdx", "mov [rsp+24], r8", "mov [rsp+32], r9",
    "lea r9, [rsp+32]",
    "jmp vsnprintf",
    ".globl _snprintf",
    "_snprintf:",
    "mov [rsp+8], rcx", "mov [rsp+16], rdx", "mov [rsp+24], r8", "mov [rsp+32], r9",
    "lea r9, [rsp+32]",
    "jmp _vsnprintf",
    ".globl fwprintf",
    "fwprintf:",
    "mov [rsp+8], rcx", "mov [rsp+16], rdx", "mov [rsp+24], r8", "mov [rsp+32], r9",
    "lea r8, [rsp+24]",
    "jmp vfwprintf",
    ".globl wprintf",
    "wprintf:",
    "mov [rsp+8], rcx", "mov [rsp+16], rdx", "mov [rsp+24], r8", "mov [rsp+32], r9",
    "lea rdx, [rsp+16]",
    "jmp vwprintf",
);
