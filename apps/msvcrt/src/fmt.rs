//! The printf engine: %d %i %u %x %X %o %c %s %S %p %f %F %e %E %g %G %a? %n %%, with
//! flags (- + space 0 #), width and precision (also *), and the length prefixes
//! hh h l ll L z j t I I32 I64 w.
//!
//! Variadic arguments arrive as a pointer to 8-byte slots (the Windows x64 va_list):
//! integers and pointers one per slot, doubles as their bits.

use core::fmt::Write;

pub struct Args {
    pub p: *const u64,
}

impl Args {
    unsafe fn next(&mut self) -> u64 {
        let v = self.p.read_unaligned();
        self.p = self.p.add(1);
        v
    }
}

/// Digits of `v` in `base` into the end of `buf`; returns the digits.
pub fn utoa(mut v: u64, base: u64, upper: bool, buf: &mut [u8]) -> &[u8] {
    let digits = if upper { b"0123456789ABCDEF" } else { b"0123456789abcdef" };
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = digits[(v % base) as usize];
        v /= base;
        if v == 0 || i == 0 {
            break;
        }
    }
    &buf[i..]
}

/// A fixed buffer that core::fmt can write into (for floating point).
struct Buf {
    b: [u8; 384],
    n: usize,
}

impl Write for Buf {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for &c in s.as_bytes() {
            if self.n < self.b.len() {
                self.b[self.n] = c;
                self.n += 1;
            }
        }
        Ok(())
    }
}

impl Buf {
    fn new() -> Buf {
        Buf { b: [0; 384], n: 0 }
    }
    fn bytes(&self) -> &[u8] {
        &self.b[..self.n]
    }
}

#[derive(Default, Clone, Copy)]
struct Spec {
    left: bool,
    plus: bool,
    space: bool,
    zero: bool,
    alt: bool,
    width: usize,
    prec: Option<usize>,
}

/// Write `body` with sign/prefix, padded to the width.
fn emit(out: &mut dyn FnMut(&[u8]), s: &Spec, prefix: &[u8], body: &[u8], numeric: bool) {
    let len = prefix.len() + body.len();
    let pad = s.width.saturating_sub(len);
    if !s.left && !(s.zero && numeric) {
        for _ in 0..pad {
            out(b" ");
        }
    }
    out(prefix);
    if !s.left && s.zero && numeric {
        for _ in 0..pad {
            out(b"0");
        }
    }
    out(body);
    if s.left {
        for _ in 0..pad {
            out(b" ");
        }
    }
}

/// Rust writes 1.5e5 / 1.5e-7; C wants 1.5e+05 / 1.5e-07.
fn c_exponent(src: &[u8], upper: bool, dst: &mut Buf) {
    let e = src.iter().position(|&c| c == b'e').unwrap_or(src.len());
    dst.b[..e].copy_from_slice(&src[..e]);
    dst.n = e;
    if e == src.len() {
        return;
    }
    let mut exp = &src[e + 1..];
    let neg = exp.first() == Some(&b'-');
    if neg {
        exp = &exp[1..];
    }
    let _ = dst.write_str(if upper { "E" } else { "e" });
    let _ = dst.write_str(if neg { "-" } else { "+" });
    if exp.len() < 2 {
        let _ = dst.write_str("0");
    }
    for &c in exp {
        let _ = dst.write_char(c as char);
    }
}

fn format_float(v: f64, conv: u8, s: &Spec, out: &mut dyn FnMut(&[u8])) {
    let upper = conv.is_ascii_uppercase();
    let neg = v.is_sign_negative() && !(v == 0.0 && !v.is_sign_negative());
    let a = if v.is_sign_negative() { -v } else { v };
    let prefix: &[u8] = if neg { b"-" } else if s.plus { b"+" } else if s.space { b" " } else { b"" };
    if a.is_nan() || a.is_infinite() {
        let t: &[u8] = match (a.is_nan(), upper) {
            (true, false) => b"nan",
            (true, true) => b"NAN",
            (false, false) => b"inf",
            (false, true) => b"INF",
        };
        let plain = Spec { zero: false, ..*s };
        emit(out, &plain, prefix, t, true);
        return;
    }
    let prec = s.prec.unwrap_or(6);
    let mut body = Buf::new();
    match conv | 0x20 {
        b'f' => {
            let _ = write!(body, "{:.*}", prec, a);
            if s.alt && prec == 0 {
                let _ = body.write_str(".");
            }
        }
        b'e' => {
            let mut raw = Buf::new();
            let _ = write!(raw, "{:.*e}", prec, a);
            c_exponent(raw.bytes(), upper, &mut body);
        }
        _ => {
            // %g: %e or %f, whichever C would pick, without trailing zeros.
            let p = if prec == 0 { 1 } else { prec };
            let mut raw = Buf::new();
            let _ = write!(raw, "{:.*e}", p - 1, a);
            let r = raw.bytes();
            let e = r.iter().position(|&c| c == b'e').unwrap_or(r.len());
            let exp: i32 = core::str::from_utf8(&r[e + 1..]).ok().and_then(|t| t.parse().ok()).unwrap_or(0);
            if exp < -4 || exp >= p as i32 {
                c_exponent(r, upper, &mut body);
            } else {
                let _ = write!(body, "{:.*}", (p as i32 - 1 - exp).max(0) as usize, a);
            }
            if !s.alt {
                // strip zeros after the decimal point (before any exponent)
                let all = body.bytes();
                let e = all.iter().position(|&c| c == b'e' || c == b'E').unwrap_or(all.len());
                if all[..e].contains(&b'.') {
                    let mut cut = e;
                    while cut > 0 && all[cut - 1] == b'0' {
                        cut -= 1;
                    }
                    if cut > 0 && all[cut - 1] == b'.' {
                        cut -= 1;
                    }
                    let mut tidy = Buf::new();
                    for &c in all[..cut].iter().chain(all[e..].iter()) {
                        let _ = tidy.write_char(c as char);
                    }
                    body = tidy;
                }
            }
        }
    }
    emit(out, s, prefix, body.bytes(), true);
}

/// Format `fmt` with `args`, sending pieces to `out`. Returns the number of bytes.
pub unsafe fn format(fmt: *const u8, args: &mut Args, out: &mut dyn FnMut(&[u8])) -> usize {
    let count = core::cell::Cell::new(0usize);
    let mut sink = |b: &[u8]| {
        count.set(count.get() + b.len());
        out(b)
    };
    let mut p = fmt;
    loop {
        // plain text up to the next %
        let start = p;
        while *p != 0 && *p != b'%' {
            p = p.add(1);
        }
        if p > start {
            sink(core::slice::from_raw_parts(start, p.offset_from(start) as usize));
        }
        if *p == 0 {
            break;
        }
        p = p.add(1); // the %
        let mut s = Spec::default();
        loop {
            match *p {
                b'-' => s.left = true,
                b'+' => s.plus = true,
                b' ' => s.space = true,
                b'0' => s.zero = true,
                b'#' => s.alt = true,
                _ => break,
            }
            p = p.add(1);
        }
        if *p == b'*' {
            let w = args.next() as i32;
            if w < 0 {
                s.left = true;
            }
            s.width = w.unsigned_abs() as usize;
            p = p.add(1);
        } else {
            while (*p).is_ascii_digit() {
                s.width = s.width * 10 + (*p - b'0') as usize;
                p = p.add(1);
            }
        }
        if *p == b'.' {
            p = p.add(1);
            let mut prec = 0usize;
            if *p == b'*' {
                let v = args.next() as i32;
                p = p.add(1);
                s.prec = if v < 0 { None } else { Some(v as usize) };
            } else {
                while (*p).is_ascii_digit() {
                    prec = prec * 10 + (*p - b'0') as usize;
                    p = p.add(1);
                }
                s.prec = Some(prec);
            }
        }
        // length: bits of the argument (0 = default int)
        let mut bits = 32;
        let mut wide = false;
        loop {
            match *p {
                b'h' => {
                    bits = if *p.add(1) == b'h' {
                        p = p.add(1);
                        8
                    } else {
                        16
                    };
                }
                b'l' => {
                    if *p.add(1) == b'l' {
                        p = p.add(1);
                        bits = 64;
                    } else {
                        wide = true; // %ls, %lc; long is 32-bit on Windows
                    }
                }
                b'L' | b'q' | b'j' | b'z' | b't' => bits = 64,
                b'w' => wide = true,
                b'I' => {
                    if *p.add(1) == b'6' && *p.add(2) == b'4' {
                        p = p.add(2);
                        bits = 64;
                    } else if *p.add(1) == b'3' && *p.add(2) == b'2' {
                        p = p.add(2);
                        bits = 32;
                    } else {
                        bits = 64;
                    }
                }
                _ => break,
            }
            p = p.add(1);
        }
        let conv = *p;
        if conv == 0 {
            break;
        }
        p = p.add(1);
        let mut buf = [0u8; 72];
        match conv {
            b'%' => sink(b"%"),
            b'd' | b'i' => {
                let raw = args.next();
                let v: i64 = match bits {
                    8 => raw as i8 as i64,
                    16 => raw as i16 as i64,
                    32 => raw as i32 as i64,
                    _ => raw as i64,
                };
                let digits = if s.prec == Some(0) && v == 0 { &[][..] } else { utoa(v.unsigned_abs(), 10, false, &mut buf) };
                let prefix: &[u8] = if v < 0 { b"-" } else if s.plus { b"+" } else if s.space { b" " } else { b"" };
                emit_int(&mut sink, &s, prefix, digits);
            }
            b'u' | b'x' | b'X' | b'o' => {
                let raw = args.next();
                let v = match bits {
                    8 => raw as u8 as u64,
                    16 => raw as u16 as u64,
                    32 => raw as u32 as u64,
                    _ => raw,
                };
                let base = match conv {
                    b'u' => 10,
                    b'o' => 8,
                    _ => 16,
                };
                let digits = if s.prec == Some(0) && v == 0 { &[][..] } else { utoa(v, base, conv == b'X', &mut buf) };
                let prefix: &[u8] = match (s.alt && v != 0, conv) {
                    (true, b'x') => b"0x",
                    (true, b'X') => b"0X",
                    (true, b'o') => b"0",
                    _ => b"",
                };
                emit_int(&mut sink, &s, prefix, digits);
            }
            b'p' => {
                let v = args.next();
                let digits = utoa(v, 16, true, &mut buf);
                let mut padded = [b'0'; 16];
                padded[16 - digits.len()..].copy_from_slice(digits);
                emit(&mut sink, &s, b"", &padded, false);
            }
            b'c' | b'C' => {
                let c = args.next() as u32;
                let ch = char::from_u32(if wide || conv == b'C' { c & 0xFFFF } else { c & 0xFF }).unwrap_or('?');
                let mut tmp = [0u8; 4];
                emit(&mut sink, &s, b"", ch.encode_utf8(&mut tmp).as_bytes(), false);
            }
            b's' | b'S' => {
                let ptr = args.next();
                let max = s.prec.unwrap_or(usize::MAX);
                if ptr == 0 {
                    let t = b"(null)";
                    emit(&mut sink, &s, b"", &t[..t.len().min(max)], false);
                } else if wide || conv == b'S' {
                    // UTF-16 -> UTF-8, piece by piece
                    let w = ptr as *const u16;
                    let mut n = 0;
                    while n < max && *w.add(n) != 0 {
                        n += 1;
                    }
                    let units = core::slice::from_raw_parts(w, n);
                    let mut len = 0;
                    for c in char::decode_utf16(units.iter().copied()) {
                        len += c.unwrap_or('?').len_utf8();
                    }
                    let pad = s.width.saturating_sub(len);
                    if !s.left {
                        for _ in 0..pad {
                            sink(b" ");
                        }
                    }
                    for c in char::decode_utf16(units.iter().copied()) {
                        let mut tmp = [0u8; 4];
                        sink(c.unwrap_or('?').encode_utf8(&mut tmp).as_bytes());
                    }
                    if s.left {
                        for _ in 0..pad {
                            sink(b" ");
                        }
                    }
                } else {
                    let c = ptr as *const u8;
                    let n = crate::string::strnlen(c, max);
                    emit(&mut sink, &s, b"", core::slice::from_raw_parts(c, n), false);
                }
            }
            b'f' | b'F' | b'e' | b'E' | b'g' | b'G' => {
                let v = f64::from_bits(args.next());
                format_float(v, conv, &s, &mut sink);
            }
            b'n' => {
                let ptr = args.next() as *mut i32;
                if !ptr.is_null() {
                    *ptr = count.get() as i32;
                }
            }
            other => {
                sink(b"%");
                sink(&[other]);
            }
        }
    }
    count.get()
}

fn emit_int(out: &mut dyn FnMut(&[u8]), s: &Spec, prefix: &[u8], digits: &[u8]) {
    // precision = minimum digits; with a precision the 0 flag is ignored
    let zeros = [b'0'; 64];
    let extra = s.prec.map(|p| p.saturating_sub(digits.len()).min(64)).unwrap_or(0);
    let spec = Spec { zero: s.zero && s.prec.is_none() && !s.left, ..*s };
    if extra == 0 {
        emit(out, &spec, prefix, digits, true);
    } else {
        let len = prefix.len() + extra + digits.len();
        let pad = spec.width.saturating_sub(len);
        if !spec.left {
            for _ in 0..pad {
                out(b" ");
            }
        }
        out(prefix);
        out(&zeros[..extra]);
        out(digits);
        if spec.left {
            for _ in 0..pad {
                out(b" ");
            }
        }
    }
}
