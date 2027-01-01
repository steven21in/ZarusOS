//! string.h, ctype.h and the number parsers of stdlib.h.
//!
//! The memory functions use volatile accesses so the compiler can't turn their loops
//! back into calls to themselves (this DLL *is* where memcpy lives).

use core::ffi::c_void;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memcpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    let mut i = 0;
    if (dst as usize | src as usize) % 8 == 0 {
        while i + 8 <= n {
            (dst.add(i) as *mut u64).write_volatile((src.add(i) as *const u64).read_volatile());
            i += 8;
        }
    }
    while i < n {
        dst.add(i).write_volatile(src.add(i).read_volatile());
        i += 1;
    }
    dst
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memmove(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    if (dst as usize) <= (src as usize) || (dst as usize) >= (src as usize) + n {
        return memcpy(dst, src, n);
    }
    let mut i = n;
    while i > 0 {
        i -= 1;
        dst.add(i).write_volatile(src.add(i).read_volatile());
    }
    dst
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memset(dst: *mut u8, c: i32, n: usize) -> *mut u8 {
    for i in 0..n {
        dst.add(i).write_volatile(c as u8);
    }
    dst
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    for i in 0..n {
        let (x, y) = (a.add(i).read_volatile(), b.add(i).read_volatile());
        if x != y {
            return x as i32 - y as i32;
        }
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memchr(s: *const u8, c: i32, n: usize) -> *mut u8 {
    for i in 0..n {
        if *s.add(i) == c as u8 {
            return s.add(i) as *mut u8;
        }
    }
    core::ptr::null_mut()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strlen(s: *const u8) -> usize {
    let mut n = 0;
    while s.add(n).read_volatile() != 0 {
        n += 1;
    }
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strnlen(s: *const u8, max: usize) -> usize {
    let mut n = 0;
    while n < max && *s.add(n) != 0 {
        n += 1;
    }
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcslen(s: *const u16) -> usize {
    let mut n = 0;
    while s.add(n).read_volatile() != 0 {
        n += 1;
    }
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strcmp(a: *const u8, b: *const u8) -> i32 {
    strncmp(a, b, usize::MAX)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strncmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    for i in 0..n {
        let (x, y) = (*a.add(i), *b.add(i));
        if x != y || x == 0 {
            return x as i32 - y as i32;
        }
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _stricmp(a: *const u8, b: *const u8) -> i32 {
    _strnicmp(a, b, usize::MAX)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _strnicmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    for i in 0..n {
        let (x, y) = ((*a.add(i)).to_ascii_lowercase(), (*b.add(i)).to_ascii_lowercase());
        if x != y || x == 0 {
            return x as i32 - y as i32;
        }
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strcpy(dst: *mut u8, src: *const u8) -> *mut u8 {
    memcpy(dst, src, strlen(src) + 1)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strncpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    let len = strnlen(src, n);
    memcpy(dst, src, len);
    memset(dst.add(len), 0, n - len);
    dst
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strcat(dst: *mut u8, src: *const u8) -> *mut u8 {
    strcpy(dst.add(strlen(dst)), src);
    dst
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strncat(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    let end = dst.add(strlen(dst));
    let len = strnlen(src, n);
    memcpy(end, src, len);
    *end.add(len) = 0;
    dst
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strchr(s: *const u8, c: i32) -> *mut u8 {
    let mut p = s;
    loop {
        if *p == c as u8 {
            return p as *mut u8;
        }
        if *p == 0 {
            return core::ptr::null_mut();
        }
        p = p.add(1);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strrchr(s: *const u8, c: i32) -> *mut u8 {
    let mut found = core::ptr::null_mut();
    let mut p = s;
    loop {
        if *p == c as u8 {
            found = p as *mut u8;
        }
        if *p == 0 {
            return found;
        }
        p = p.add(1);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strstr(hay: *const u8, needle: *const u8) -> *mut u8 {
    let n = strlen(needle);
    let mut p = hay;
    loop {
        if strncmp(p, needle, n) == 0 {
            return p as *mut u8;
        }
        if *p == 0 {
            return core::ptr::null_mut();
        }
        p = p.add(1);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strspn(s: *const u8, accept: *const u8) -> usize {
    let mut n = 0;
    while *s.add(n) != 0 && !strchr(accept, *s.add(n) as i32).is_null() {
        n += 1;
    }
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strcspn(s: *const u8, reject: *const u8) -> usize {
    let mut n = 0;
    while *s.add(n) != 0 && strchr(reject, *s.add(n) as i32).is_null() {
        n += 1;
    }
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strpbrk(s: *const u8, accept: *const u8) -> *mut u8 {
    let n = strcspn(s, accept);
    if *s.add(n) == 0 { core::ptr::null_mut() } else { s.add(n) as *mut u8 }
}

static mut TOK: *mut u8 = core::ptr::null_mut();

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtok(s: *mut u8, delim: *const u8) -> *mut u8 {
    let mut p = if s.is_null() { TOK } else { s };
    if p.is_null() {
        return p;
    }
    p = p.add(strspn(p, delim));
    if *p == 0 {
        TOK = core::ptr::null_mut();
        return core::ptr::null_mut();
    }
    let end = p.add(strcspn(p, delim));
    if *end == 0 {
        TOK = core::ptr::null_mut();
    } else {
        *end = 0;
        TOK = end.add(1);
    }
    p
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _strdup(s: *const u8) -> *mut u8 {
    let n = strlen(s) + 1;
    let p = crate::malloc(n);
    if !p.is_null() {
        memcpy(p, s, n);
    }
    p
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strdup(s: *const u8) -> *mut u8 {
    _strdup(s)
}


// ---- Wide (UTF-16) strings ------------------------------------------------------------

fn wlower(c: u16) -> u16 {
    if (b'A' as u16..=b'Z' as u16).contains(&c) { c + 32 } else { c }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcsncmp(a: *const u16, b: *const u16, n: usize) -> i32 {
    for i in 0..n {
        let (x, y) = (a.add(i).read(), b.add(i).read());
        if x != y || x == 0 {
            return x as i32 - y as i32;
        }
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcscmp(a: *const u16, b: *const u16) -> i32 {
    wcsncmp(a, b, usize::MAX)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _wcsnicmp(a: *const u16, b: *const u16, n: usize) -> i32 {
    for i in 0..n {
        let (x, y) = (wlower(a.add(i).read()), wlower(b.add(i).read()));
        if x != y || x == 0 {
            return x as i32 - y as i32;
        }
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _wcsicmp(a: *const u16, b: *const u16) -> i32 {
    _wcsnicmp(a, b, usize::MAX)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcscpy(dst: *mut u16, src: *const u16) -> *mut u16 {
    let n = wcslen(src) + 1;
    core::ptr::copy(src, dst, n);
    dst
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcsncpy(dst: *mut u16, src: *const u16, n: usize) -> *mut u16 {
    let len = wcslen(src).min(n);
    core::ptr::copy(src, dst, len);
    for i in len..n {
        dst.add(i).write(0);
    }
    dst
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcscat(dst: *mut u16, src: *const u16) -> *mut u16 {
    wcscpy(dst.add(wcslen(dst)), src);
    dst
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcschr(s: *const u16, c: u16) -> *mut u16 {
    let mut p = s;
    loop {
        let x = p.read();
        if x == c {
            return p as *mut u16;
        }
        if x == 0 {
            return core::ptr::null_mut();
        }
        p = p.add(1);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcsrchr(s: *const u16, c: u16) -> *mut u16 {
    let mut found = core::ptr::null_mut();
    let mut p = s;
    loop {
        let x = p.read();
        if x == c {
            found = p as *mut u16;
        }
        if x == 0 {
            return found;
        }
        p = p.add(1);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcsstr(hay: *const u16, needle: *const u16) -> *mut u16 {
    let n = wcslen(needle);
    let mut p = hay;
    loop {
        if wcsncmp(p, needle, n) == 0 {
            return p as *mut u16;
        }
        if p.read() == 0 {
            return core::ptr::null_mut();
        }
        p = p.add(1);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _wcsdup(s: *const u16) -> *mut u16 {
    let n = wcslen(s) + 1;
    let p = crate::malloc(n * 2) as *mut u16;
    if !p.is_null() {
        core::ptr::copy_nonoverlapping(s, p, n);
    }
    p
}

// ---- ctype ----------------------------------------------------------------------------

macro_rules! ctype {
    ($name:ident, $test:expr) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn $name(c: i32) -> i32 {
            let f: fn(u8) -> bool = $test;
            (c >= 0 && c < 128 && f(c as u8)) as i32
        }
    };
}
ctype!(isdigit, |c| c.is_ascii_digit());
ctype!(isalpha, |c| c.is_ascii_alphabetic());
ctype!(isalnum, |c| c.is_ascii_alphanumeric());
ctype!(isspace, |c| matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C));
ctype!(isupper, |c| c.is_ascii_uppercase());
ctype!(islower, |c| c.is_ascii_lowercase());
ctype!(isxdigit, |c| c.is_ascii_hexdigit());
ctype!(ispunct, |c| c.is_ascii_punctuation());
ctype!(isprint, |c| (0x20..0x7F).contains(&c));
ctype!(isgraph, |c| c.is_ascii_graphic());
ctype!(iscntrl, |c| c.is_ascii_control());

#[unsafe(no_mangle)]
pub extern "C" fn toupper(c: i32) -> i32 {
    if (b'a' as i32..=b'z' as i32).contains(&c) { c - 32 } else { c }
}

#[unsafe(no_mangle)]
pub extern "C" fn tolower(c: i32) -> i32 {
    if (b'A' as i32..=b'Z' as i32).contains(&c) { c + 32 } else { c }
}

// ---- Numbers from text -----------------------------------------------------------------

/// Parse an integer like strtoull; returns (magnitude, negative, end pointer, overflowed).
unsafe fn parse_int(s: *const u8, base: i32) -> (u64, bool, *const u8, bool) {
    let mut p = s;
    while isspace(*p as i32) != 0 {
        p = p.add(1);
    }
    let mut neg = false;
    if *p == b'-' || *p == b'+' {
        neg = *p == b'-';
        p = p.add(1);
    }
    let mut base = base as u64;
    if (base == 0 || base == 16) && *p == b'0' && (*p.add(1) | 0x20) == b'x' && (*p.add(2) as char).is_ascii_hexdigit() {
        p = p.add(2);
        base = 16;
    } else if base == 0 && *p == b'0' {
        base = 8;
    } else if base == 0 {
        base = 10;
    }
    let start = p;
    let mut v: u64 = 0;
    let mut over = false;
    loop {
        let d = match (*p as char).to_digit(36) {
            Some(d) if (d as u64) < base => d as u64,
            _ => break,
        };
        match v.checked_mul(base).and_then(|v| v.checked_add(d)) {
            Some(n) => v = n,
            None => over = true,
        }
        p = p.add(1);
    }
    if p == start {
        return (0, false, s, false);
    }
    (v, neg, p, over)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtoll(s: *const u8, end: *mut *const u8, base: i32) -> i64 {
    let (v, neg, e, over) = parse_int(s, base);
    if !end.is_null() {
        *end = e;
    }
    let limit = if neg { 1u64 << 63 } else { i64::MAX as u64 };
    if over || v > limit {
        crate::set_errno(34); // ERANGE
        return if neg { i64::MIN } else { i64::MAX };
    }
    if neg { (v as i64).wrapping_neg() } else { v as i64 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtoull(s: *const u8, end: *mut *const u8, base: i32) -> u64 {
    let (v, neg, e, over) = parse_int(s, base);
    if !end.is_null() {
        *end = e;
    }
    if over {
        crate::set_errno(34);
        return u64::MAX;
    }
    if neg { v.wrapping_neg() } else { v }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtol(s: *const u8, end: *mut *const u8, base: i32) -> i32 {
    let v = strtoll(s, end, base);
    if v > i32::MAX as i64 {
        crate::set_errno(34);
        i32::MAX
    } else if v < i32::MIN as i64 {
        crate::set_errno(34);
        i32::MIN
    } else {
        v as i32
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtoul(s: *const u8, end: *mut *const u8, base: i32) -> u32 {
    strtoull(s, end, base) as u32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _strtoi64(s: *const u8, end: *mut *const u8, base: i32) -> i64 {
    strtoll(s, end, base)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _strtoui64(s: *const u8, end: *mut *const u8, base: i32) -> u64 {
    strtoull(s, end, base)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn atoi(s: *const u8) -> i32 {
    strtoll(s, core::ptr::null_mut(), 10) as i32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn atol(s: *const u8) -> i32 {
    atoi(s)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _atoi64(s: *const u8) -> i64 {
    strtoll(s, core::ptr::null_mut(), 10)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn atoll(s: *const u8) -> i64 {
    _atoi64(s)
}

/// Decimal floating point: digits, optional fraction and exponent (no hex floats yet).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtod(s: *const u8, end: *mut *const u8) -> f64 {
    let mut p = s;
    while isspace(*p as i32) != 0 {
        p = p.add(1);
    }
    let mut neg = false;
    if *p == b'-' || *p == b'+' {
        neg = *p == b'-';
        p = p.add(1);
    }
    let mut mant: f64 = 0.0;
    let mut digits = 0;
    let mut scale: i32 = 0;
    while (*p).is_ascii_digit() {
        mant = mant * 10.0 + (*p - b'0') as f64;
        p = p.add(1);
        digits += 1;
    }
    if *p == b'.' {
        p = p.add(1);
        while (*p).is_ascii_digit() {
            mant = mant * 10.0 + (*p - b'0') as f64;
            scale -= 1;
            p = p.add(1);
            digits += 1;
        }
    }
    if digits == 0 {
        if !end.is_null() {
            *end = s;
        }
        return 0.0;
    }
    if (*p | 0x20) == b'e' {
        let (e, eneg, after, _) = parse_int(p.add(1), 10);
        if after != p.add(1) {
            scale += if eneg { -(e.min(9999) as i32) } else { e.min(9999) as i32 };
            p = after;
        }
    }
    let mut v = mant;
    let mut k = scale;
    while k > 0 {
        v *= 10.0;
        k -= 1;
    }
    while k < 0 {
        v /= 10.0;
        k += 1;
    }
    if !end.is_null() {
        *end = p;
    }
    if neg { -v } else { v }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn atof(s: *const u8) -> f64 {
    strtod(s, core::ptr::null_mut())
}

#[allow(dead_code)]
pub fn unused(_: *mut c_void) {}
