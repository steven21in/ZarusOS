//! Frosted glass on the GPU's execution units: the picture under a menu shrunk to a
//! quarter each way (4 x 4 averages), blurred softly along rows and then columns
//! (a triangle of taps, the same as a box blur done twice), and enlarged back
//! (bilinear) with the menu tint mixed in. The processor only copies the picture in
//! and the glass out, and draws the thin edge band (rim, shadow) itself.
//!
//! Four runs of the render engine, each a kernel of ours (one pixel a lane). Channels
//! are added two at a time in the halves of a dword (0x00FF00FF masks), as the blend
//! kernel does. `frost_setup` checks the whole chain against the same sums on the
//! processor before anything uses it.

use super::*;
use super::eu::{g, ud, uw, Kernel, GE, LT};

/// Our PPGTT address of the frost memory (16 MiB: kernels, picture, two small
/// pictures, the glass).
const VA_FROST: u64 = 0x9000_0000;
const FROST_BYTES: u64 = 16 << 20;
/// `dispatch` takes kernel addresses as offsets from VA_WORK.
const K_BASE: u64 = VA_FROST - VA_WORK;
const F_KDOWN: u64 = 0;
const F_KUP: u64 = 0x2000;
const F_KH: u64 = 0x4000;
const F_KV: u64 = 0x8000;
const F_SRC: u64 = 0x1_0000;
const F_SA: u64 = 0x61_0000;
const F_SB: u64 = 0x71_0000;
const F_OUT: u64 = 0x81_0000;
/// Widest blur (taps each side = 2 x radius): the weighted sums must fit 16 bits.
const MAX_RAD: usize = 7;
const M: u32 = 0x00FF_00FF;

/// The frost memory (physical; 0 before `frost_setup`).
static FROST_MEM: AtomicU64 = AtomicU64::new(0);
/// The radius the blur kernels in place were made for (0: none yet).
static FROST_RAD: AtomicU32 = AtomicU32::new(0);
static FROST_OK: AtomicBool = AtomicBool::new(false);
/// Ask the GPU for its top clock while it frosts (`gpu frost clock on|off`).
pub static FROST_TOP_CLOCK: AtomicBool = AtomicBool::new(true);
/// The last frost's times (us): picture in, shrink, blur across, blur down, enlarge,
/// glass out.
static FROST_TIMES: Mutex<[u64; 6]> = Mutex::new([0; 6]);

fn uwr(n: u32, i: u32) -> eu::R {
    g(n).t(T::UW).e(i).s()
}

/// r3 = lane numbers, r4 = this lane's x (group x * 8 + lane).
fn lanes(k: &mut Kernel) {
    k.mov(8, ALL, g(3).t(T::UW), v(0x7654_3210))
        .op(Op::Shl, 1, ALL, g(5), g(0).e(1).s(), ud(3))
        .mov(8, ALL, g(4), g(3).t(T::UW))
        .op(Op::Add, 8, ALL, g(4), g(4), g(5).s());
}

/// A 64-bit address per lane in `at`, `at + 1` (high halves 0): `lo` + `plus`.
fn addr(k: &mut Kernel, at: u32, lo: eu::R, plus: eu::R) {
    k.op(Op::Add, 8, N, g(at).st(2), lo, plus).mov(8, N, g(at).e(1).st(2), ud(0));
}

fn read1(k: &mut Kernel, to: u32, at: u32) {
    k.put(eu::send(8, N, eu::SFID_HDC1, g(to), g(at), eu::msg_desc(2, 1, false) | eu::a64_untyped(8, 1, false), false));
}

/// Write r50 (one dword a lane) to the addresses in r48, r49; then the end.
fn write_out(k: &mut Kernel) {
    k.put(eu::send(8, N, eu::SFID_HDC1, eu::null(), g(48), eu::msg_desc(3, 0, false) | eu::a64_untyped(8, 1, true), false)).end();
}

/// Split `s` into its channel pairs: `lo` = bytes 0 and 2, `hi` = bytes 1 and 3.
fn halves(k: &mut Kernel, s: u32, lo: u32, hi: u32) {
    k.op(Op::And, 8, N, g(lo), g(s), ud(M)).op(Op::Shr, 8, N, g(hi), g(s), ud(8)).op(Op::And, 8, N, g(hi), g(hi), ud(M));
}

/// Shrink: small (x, y) = the average of the 4 x 4 block at (4x, 4y).
/// Constants: [src, dst, src pitch, dst pitch, 4 * src pitch].
fn down_kernel() -> Vec<u32> {
    let mut k = Kernel::new();
    lanes(&mut k);
    k.op(Op::Mul, 1, ALL, g(5).e(1), g(1).e(4).s(), uwr(0, 12))
        .op(Op::Add, 1, ALL, g(5).e(1), g(5).e(1).s(), g(1).e(0).s())
        .op(Op::Mul, 1, ALL, g(5).e(2), g(1).e(3).s(), uwr(0, 12))
        .op(Op::Add, 1, ALL, g(5).e(2), g(5).e(2).s(), g(1).e(1).s())
        .op(Op::Shl, 8, ALL, g(6), g(4), ud(4))
        .op(Op::Add, 8, ALL, g(6), g(6), g(5).e(1).s());
    // Four rows of four pixels: one read of 4 dwords a lane each.
    for j in 0..4 {
        k.mov(8, N, g(10 + 2 * j).st(2), g(6)).mov(8, N, g(10 + 2 * j).e(1).st(2), ud(0));
        k.put(eu::send(8, N, eu::SFID_HDC1, g(20 + 4 * j), g(10 + 2 * j), eu::msg_desc(2, 4, false) | eu::a64_untyped(8, 4, false), false));
        if j < 3 {
            k.op(Op::Add, 8, ALL, g(6), g(6), g(1).e(2).s());
        }
    }
    for i in 0..16 {
        if i == 0 {
            halves(&mut k, 20, 40, 41);
        } else {
            halves(&mut k, 20 + i, 42, 43);
            k.op(Op::Add, 8, N, g(40), g(40), g(42)).op(Op::Add, 8, N, g(41), g(41), g(43));
        }
    }
    k.op(Op::Shr, 8, N, g(40), g(40), ud(4))
        .op(Op::And, 8, N, g(40), g(40), ud(M))
        .op(Op::Shr, 8, N, g(41), g(41), ud(4))
        .op(Op::And, 8, N, g(41), g(41), ud(M))
        .op(Op::Shl, 8, N, g(41), g(41), ud(8))
        .op(Op::Or, 8, N, g(50), g(40), g(41))
        .op(Op::Shl, 8, N, g(7), g(4), ud(2));
    addr(&mut k, 48, g(7), g(5).e(2).s());
    write_out(&mut k);
    k.0
}

/// The blur's weights: taps -2r..=2r, weight 2r + 1 - |t| (two box blurs of radius r).
/// Returns the taps and the multiplier that divides by their sum (x m >> 16).
fn tri_taps(rad: usize) -> (Vec<(i32, u32)>, u32) {
    let r = rad as i32;
    let taps: Vec<(i32, u32)> = (-2 * r..=2 * r).map(|t| (t, (2 * r + 1 - t.abs()) as u32)).collect();
    let sum = ((2 * r + 1) * (2 * r + 1)) as u32;
    (taps, 65536u32.div_ceil(sum))
}

/// Blur along rows (`across`) or columns of the small picture, edges repeated.
/// Constants: [src, dst, pitch, last index along the blur].
fn tri_kernel(rad: usize, across: bool) -> Vec<u32> {
    let (taps, m) = tri_taps(rad);
    let mut k = Kernel::new();
    lanes(&mut k);
    // r5.1 = y * pitch; r5.3 = the destination row.
    k.op(Op::Mul, 1, ALL, g(5).e(1), g(1).e(2).s(), uwr(0, 12))
        .op(Op::Add, 1, ALL, g(5).e(3), g(5).e(1).s(), g(1).e(1).s());
    let pos = g(9).t(T::D);
    if across {
        // Position along the blur: x. Row start: src + y * pitch.
        k.mov(8, ALL, g(9), g(4)).op(Op::Add, 1, ALL, g(5).e(2), g(5).e(1).s(), g(1).e(0).s());
    } else {
        // Position: y (the same for every lane). Column start: src + x * 4.
        k.mov(8, ALL, g(9), g(0).e(6).s()).op(Op::Shl, 8, ALL, g(6), g(4), ud(2)).op(Op::Add, 8, ALL, g(6), g(6), g(1).e(0).s());
    }
    for (i, &(t, w)) in taps.iter().enumerate() {
        let (at, to) = (10 + 2 * (i as u32 % 4), 20 + i as u32 % 4);
        k.op(Op::Add, 8, N, g(7).t(T::D), pos, ud(t as u32).t(T::D))
            .op(Op::Sel, 8, N.c(GE), g(7).t(T::D), g(7).t(T::D), ud(0).t(T::D))
            .op(Op::Sel, 8, N.c(LT), g(7).t(T::D), g(7).t(T::D), g(1).e(3).s().t(T::D));
        if across {
            k.op(Op::Shl, 8, N, g(8), g(7), ud(2));
            addr(&mut k, at, g(8), g(5).e(2).s());
        } else {
            k.op(Op::Mul, 8, N, g(8), g(7), uwr(1, 4));
            addr(&mut k, at, g(8), g(6));
        }
        read1(&mut k, to, at);
        let (lo, hi) = if i == 0 { (40, 41) } else { (42, 43) };
        halves(&mut k, to, lo, hi);
        if w != 1 {
            k.op(Op::Mul, 8, N, g(lo), g(lo), uw(w as u16)).op(Op::Mul, 8, N, g(hi), g(hi), uw(w as u16));
        }
        if i != 0 {
            k.op(Op::Add, 8, N, g(40), g(40), g(42)).op(Op::Add, 8, N, g(41), g(41), g(43));
        }
    }
    // Each channel: sum * m >> 16, back into its byte.
    k.op(Op::And, 8, N, g(42), g(40), ud(0xFFFF))
        .op(Op::Shr, 8, N, g(43), g(40), ud(16))
        .op(Op::And, 8, N, g(44), g(41), ud(0xFFFF))
        .op(Op::Shr, 8, N, g(45), g(41), ud(16));
    for c in 42..46 {
        k.op(Op::Mul, 8, N, g(c), g(c), uw(m as u16)).op(Op::Shr, 8, N, g(c), g(c), ud(16));
    }
    k.op(Op::Shl, 8, N, g(44), g(44), ud(8))
        .op(Op::Shl, 8, N, g(43), g(43), ud(16))
        .op(Op::Shl, 8, N, g(45), g(45), ud(24))
        .op(Op::Or, 8, N, g(50), g(42), g(44))
        .op(Op::Or, 8, N, g(50), g(50), g(43))
        .op(Op::Or, 8, N, g(50), g(50), g(45))
        .op(Op::Shl, 8, N, g(7), g(4), ud(2));
    addr(&mut k, 48, g(7), g(5).e(3).s());
    write_out(&mut k);
    k.0
}

/// `(a * wa + b * wb) >> 8` for channel pairs, into `o`.
fn lerp(k: &mut Kernel, o: u32, a: u32, wa: eu::R, b: u32, wb: eu::R) {
    k.op(Op::Mul, 8, N, g(46), g(a), wa)
        .op(Op::Mul, 8, N, g(47), g(b), wb)
        .op(Op::Add, 8, N, g(o), g(46), g(47))
        .op(Op::Shr, 8, N, g(o), g(o), ud(8))
        .op(Op::And, 8, N, g(o), g(o), ud(M));
}

/// Enlarge 4x (bilinear, as the processor's glass does) and tint.
/// Constants: [src, dst, src pitch, dst pitch, small w - 1, small h - 1,
/// tint bytes 0+2 x 184, tint bytes 1+3 x 184].
fn up_kernel() -> Vec<u32> {
    let mut k = Kernel::new();
    lanes(&mut k);
    // Across, per lane: f = max(64x - 96, 0); x0 = f >> 8, x1 = min(x0 + 1, w - 1).
    k.op(Op::Shl, 8, ALL, g(7), g(4), ud(6))
        .op(Op::Add, 8, ALL, g(7).t(T::D), g(7).t(T::D), ud((-96i32) as u32).t(T::D))
        .op(Op::Sel, 8, ALL.c(GE), g(7).t(T::D), g(7).t(T::D), ud(0).t(T::D))
        .op(Op::Shr, 8, ALL, g(8), g(7), ud(8))
        .op(Op::And, 8, ALL, g(9), g(7), ud(255))
        .op(Op::Add, 8, ALL, g(11), g(8), ud(1))
        .op(Op::Sel, 8, ALL.c(LT), g(11), g(11), g(1).e(4).s())
        .op(Op::Shl, 8, ALL, g(12), g(8), ud(2))
        .op(Op::Shl, 8, ALL, g(13), g(11), ud(2))
        .op(Op::Xor, 8, ALL, g(10), g(9), ud(255))
        .op(Op::Add, 8, ALL, g(10), g(10), ud(1))
        .mov(8, ALL, g(16).t(T::UW), g(9))
        .mov(8, ALL, g(17).t(T::UW), g(10));
    // Down, once: r5.3 = f, r5.4 = y0, r5.5 = ty, r5.6 = y1, r5.7 = 256 - ty.
    k.op(Op::Shl, 1, ALL, g(5).e(3), g(0).e(6).s(), ud(6))
        .op(Op::Add, 1, ALL, g(5).e(3).t(T::D), g(5).e(3).s().t(T::D), ud((-96i32) as u32).t(T::D))
        .op(Op::Sel, 1, ALL.c(GE), g(5).e(3).t(T::D), g(5).e(3).s().t(T::D), ud(0).t(T::D))
        .op(Op::Shr, 1, ALL, g(5).e(4), g(5).e(3).s(), ud(8))
        .op(Op::And, 1, ALL, g(5).e(5), g(5).e(3).s(), ud(255))
        .op(Op::Add, 1, ALL, g(5).e(6), g(5).e(4).s(), ud(1))
        .op(Op::Sel, 1, ALL.c(LT), g(5).e(6), g(5).e(6).s(), g(1).e(5).s())
        .op(Op::Xor, 1, ALL, g(5).e(7), g(5).e(5).s(), ud(255))
        .op(Op::Add, 1, ALL, g(5).e(7), g(5).e(7).s(), ud(1))
        // r6.0, r6.1 = the two source rows, r6.2 = the destination row.
        .op(Op::Mul, 1, ALL, g(6), g(1).e(2).s(), uwr(5, 8))
        .op(Op::Add, 1, ALL, g(6), g(6).s(), g(1).e(0).s())
        .op(Op::Mul, 1, ALL, g(6).e(1), g(1).e(2).s(), uwr(5, 12))
        .op(Op::Add, 1, ALL, g(6).e(1), g(6).e(1).s(), g(1).e(0).s())
        .op(Op::Mul, 1, ALL, g(6).e(2), g(1).e(3).s(), uwr(0, 12))
        .op(Op::Add, 1, ALL, g(6).e(2), g(6).e(2).s(), g(1).e(1).s());
    // The four source pixels: a (x0, y0), b (x1, y0), c (x0, y1), d (x1, y1).
    addr(&mut k, 30, g(12), g(6).s());
    addr(&mut k, 32, g(13), g(6).s());
    addr(&mut k, 34, g(12), g(6).e(1).s());
    addr(&mut k, 36, g(13), g(6).e(1).s());
    read1(&mut k, 20, 30);
    read1(&mut k, 21, 32);
    read1(&mut k, 22, 34);
    read1(&mut k, 23, 36);
    halves(&mut k, 20, 24, 25);
    halves(&mut k, 21, 26, 27);
    halves(&mut k, 22, 28, 29);
    halves(&mut k, 23, 38, 39);
    let (ity, ty) = (uwr(5, 14), uwr(5, 10));
    lerp(&mut k, 40, 24, ity, 28, ty);
    lerp(&mut k, 41, 25, ity, 29, ty);
    lerp(&mut k, 42, 26, ity, 38, ty);
    lerp(&mut k, 43, 27, ity, 39, ty);
    let (itx, tx) = (g(17).t(T::UW), g(16).t(T::UW));
    lerp(&mut k, 44, 40, itx, 42, tx);
    lerp(&mut k, 45, 41, itx, 43, tx);
    // 72% of the way to the tint.
    for (h, t) in [(44, 6), (45, 7)] {
        k.op(Op::Mul, 8, N, g(h), g(h), uw(72))
            .op(Op::Add, 8, N, g(h), g(h), g(1).e(t).s())
            .op(Op::Shr, 8, N, g(h), g(h), ud(8))
            .op(Op::And, 8, N, g(h), g(h), ud(M));
    }
    k.op(Op::Shl, 8, N, g(45), g(45), ud(8)).op(Op::Or, 8, N, g(50), g(44), g(45)).op(Op::Shl, 8, N, g(7), g(4), ud(2));
    addr(&mut k, 48, g(7), g(6).e(2).s());
    write_out(&mut k);
    k.0
}

// ---- The same sums on the processor (the self-check) ----

fn ref_down(src: &[u32], pitch: usize, sw: usize, sh: usize) -> Vec<u32> {
    let mut o = alloc::vec![0; sw * sh];
    for y in 0..sh {
        for x in 0..sw {
            let (mut lo, mut hi) = (0, 0);
            for j in 0..4 {
                for i in 0..4 {
                    let p = src[(4 * y + j) * pitch + 4 * x + i];
                    lo += p & M;
                    hi += p >> 8 & M;
                }
            }
            o[y * sw + x] = (lo >> 4 & M) | (hi >> 4 & M) << 8;
        }
    }
    o
}

fn ref_tri(s: &[u32], sw: usize, sh: usize, rad: usize, across: bool) -> Vec<u32> {
    let (taps, m) = tri_taps(rad);
    let mut o = alloc::vec![0; sw * sh];
    for y in 0..sh {
        for x in 0..sw {
            let (mut lo, mut hi) = (0u32, 0u32);
            for &(t, w) in &taps {
                let p = if across {
                    s[y * sw + (x as i32 + t).clamp(0, sw as i32 - 1) as usize]
                } else {
                    s[(y as i32 + t).clamp(0, sh as i32 - 1) as usize * sw + x]
                };
                lo += (p & M) * w;
                hi += (p >> 8 & M) * w;
            }
            let c = |v: u32| (v * m) >> 16;
            o[y * sw + x] = c(lo & 0xFFFF) | c(hi & 0xFFFF) << 8 | c(lo >> 16) << 16 | c(hi >> 16) << 24;
        }
    }
    o
}

fn ref_up(s: &[u32], sw: usize, sh: usize, w: usize, h: usize, tint: [u32; 2]) -> Vec<u32> {
    let mut o = alloc::vec![0; w * h];
    let lerp = |a: u32, wa: u32, b: u32, wb: u32| (a * wa + b * wb) >> 8 & M;
    for y in 0..h {
        let fy = (64 * y as i32 - 96).max(0) as usize;
        let (y0, ty) = (fy >> 8, (fy & 255) as u32);
        let y1 = (y0 + 1).min(sh - 1);
        for x in 0..w {
            let fx = (64 * x as i32 - 96).max(0) as usize;
            let (x0, tx) = (fx >> 8, (fx & 255) as u32);
            let x1 = (x0 + 1).min(sw - 1);
            let (a, b, c, d) = (s[y0 * sw + x0], s[y0 * sw + x1], s[y1 * sw + x0], s[y1 * sw + x1]);
            let v0l = lerp(a & M, 256 - ty, c & M, ty);
            let v0h = lerp(a >> 8 & M, 256 - ty, c >> 8 & M, ty);
            let v1l = lerp(b & M, 256 - ty, d & M, ty);
            let v1h = lerp(b >> 8 & M, 256 - ty, d >> 8 & M, ty);
            let hl = lerp(v0l, 256 - tx, v1l, tx);
            let hh = lerp(v0h, 256 - tx, v1h, tx);
            o[y * w + x] = ((hl * 72 + tint[0]) >> 8 & M) | ((hh * 72 + tint[1]) >> 8 & M) << 8;
        }
    }
    o
}

/// The tint as the up kernel adds it (channel pairs x 184).
fn tint_parts(tint: u32) -> [u32; 2] {
    [(tint & M) * 184, (tint >> 8 & M) * 184]
}

fn frost_put(mem: u64, at: u64, words: &[u32]) {
    // SAFETY: our frost memory (callers keep at + len inside FROST_BYTES).
    unsafe { core::ptr::copy_nonoverlapping(words.as_ptr(), (mem + at) as *mut u32, words.len()) };
}

fn frost_slice(mem: u64, at: u64, len: usize) -> &'static mut [u32] {
    // SAFETY: our frost memory, used only while RENDER is held.
    unsafe { core::slice::from_raw_parts_mut((mem + at) as *mut u32, len) }
}

fn groups(n: usize) -> (u32, u32) {
    let rest = (n % 8) as u32;
    (n.div_ceil(8) as u32, if rest == 0 { 8 } else { rest })
}

impl Render {
    /// The four runs for a `w` x `h` picture already at F_SRC (rows `w4` apart, padded
    /// to 4 x 4 blocks); the glass ends up at F_OUT (rows `w` apart).
    fn frost_run(&mut self, mem: u64, w: usize, h: usize, rad: usize, tint: u32) -> Result<[u64; 4], String> {
        if FROST_RAD.load(Ordering::Relaxed) != rad as u32 {
            let (kh, kv) = (tri_kernel(rad, true), tri_kernel(rad, false));
            if kh.len() * 4 > (F_KV - F_KH) as usize || kv.len() * 4 > (F_SRC - F_KV) as usize {
                return Err(format!("blur kernel too big ({} bytes)", kv.len() * 4));
            }
            frost_put(mem, F_KH, &kh);
            frost_put(mem, F_KV, &kv);
            FROST_RAD.store(rad as u32, Ordering::Relaxed);
        }
        let (w4, h4) = (w.div_ceil(4) * 4, h.div_ceil(4) * 4);
        let (sw, sh) = (w4 / 4, h4 / 4);
        let a = |o: u64| (VA_FROST + o) as u32;
        let t = tint_parts(tint);
        let (gs, rs) = groups(sw);
        let (gw, rw) = groups(w);
        let d = self.dispatch(K_BASE + F_KDOWN, &[a(F_SRC), a(F_SA), (w4 * 4) as u32, (sw * 4) as u32, (w4 * 16) as u32], gs, sh as u32, rs, 100_000)?;
        let bh = self.dispatch(K_BASE + F_KH, &[a(F_SA), a(F_SB), (sw * 4) as u32, sw as u32 - 1], gs, sh as u32, rs, 100_000)?;
        let bv = self.dispatch(K_BASE + F_KV, &[a(F_SB), a(F_SA), (sw * 4) as u32, sh as u32 - 1], gs, sh as u32, rs, 100_000)?;
        let c = [a(F_SA), a(F_OUT), (sw * 4) as u32, (w * 4) as u32, sw as u32 - 1, sh as u32 - 1, t[0], t[1]];
        let up = self.dispatch(K_BASE + F_KUP, &c, gw, h as u32, rw, 100_000)?;
        Ok([d, bh, bv, up])
    }

    /// The GPU's requested clock: the top one (true) or back to `old`. Returns the
    /// request before.
    fn frost_clock(&self, top: bool, old: u32) -> u32 {
        let m = self.mmio;
        forcewake(m, || {
            let was = rd(m, 0xA008);
            wr(m, 0xA008, if top { 54 << 23 } else { old });
            was
        })
        .unwrap_or(old)
    }
}

/// Whether a `w` x `h` picture fits the frost memory.
fn fits(w: usize, h: usize) -> bool {
    let (w4, h4) = (w.div_ceil(4) * 4, h.div_ceil(4) * 4);
    w > 0 && h > 0 && (w4 * h4 * 4) as u64 <= F_SA - F_SRC && (w4 * h4 / 4) as u64 <= F_SB - F_SA && (w * h * 4) as u64 <= FROST_BYTES - F_OUT
}

/// Repeat the last column and row into the 4 x 4 padding.
fn pad(s: &mut [u32], w: usize, h: usize) {
    let (w4, h4) = (w.div_ceil(4) * 4, h.div_ceil(4) * 4);
    for y in 0..h {
        let last = s[y * w4 + w - 1];
        s[y * w4 + w..y * w4 + w4].fill(last);
    }
    for y in h..h4 {
        s.copy_within((h - 1) * w4..h * w4, y * w4);
    }
}

/// Set up the frost memory and kernels and check them against the processor (a 70 x 45
/// picture). Needs `compose_setup` to have passed (the render engine running).
pub fn frost_setup() -> String {
    if !compose_ok() {
        return String::from("frost: render engine not checked");
    }
    let mut eng = ENGINE.lock();
    let Some(e) = eng.as_mut() else { return String::from("frost: no copy engine") };
    if FROST_MEM.load(Ordering::Relaxed) == 0 {
        let pages = FROST_BYTES / 4096;
        let Some(mem) = alloc_pages(pages) else { return String::from("frost: no memory") };
        for k in 0..pages {
            if let Err(x) = e.map(VA_FROST + k * 4096, mem + k * 4096, PTE_CACHED) {
                return format!("frost: map: {x}");
            }
        }
        FROST_MEM.store(mem, Ordering::Relaxed);
    }
    let mut rg = RENDER.lock();
    drop(eng);
    let Some(r) = rg.as_mut() else { return String::from("frost: no render engine") };
    let mem = FROST_MEM.load(Ordering::Relaxed);
    r.tlb_dirty = true;
    let (kd, ku) = (down_kernel(), up_kernel());
    if kd.len() * 4 > (F_KUP - F_KDOWN) as usize || ku.len() * 4 > (F_KH - F_KUP) as usize {
        return format!("frost: kernel too big ({} / {} bytes)", kd.len() * 4, ku.len() * 4);
    }
    frost_put(mem, F_KDOWN, &kd);
    frost_put(mem, F_KUP, &ku);
    FROST_RAD.store(0, Ordering::Relaxed);
    let (w, h, rad, tint) = (70usize, 45usize, 2usize, 0x0026_2832u32);
    let (w4, h4) = (72, 48);
    let src = frost_slice(mem, F_SRC, w4 * h4);
    for y in 0..h {
        for x in 0..w {
            src[y * w4 + x] = ((x * 3 + y * 5) as u32 * 0x0001_0307 ^ (x * y) as u32 * 0x0009_0B0D) & 0x00FF_FFFF;
        }
    }
    pad(src, w, h);
    let want = {
        let s = ref_down(src, w4, w4 / 4, h4 / 4);
        let s = ref_tri(&s, w4 / 4, h4 / 4, rad, true);
        let s = ref_tri(&s, w4 / 4, h4 / 4, rad, false);
        ref_up(&s, w4 / 4, h4 / 4, w, h, tint_parts(tint))
    };
    frost_slice(mem, F_OUT, w * h).fill(0xDEAD_BEEF);
    let us = match r.frost_run(mem, w, h, rad, tint) {
        Ok(t) => t.iter().sum::<u64>(),
        Err(x) => {
            let rs = r.reset();
            return format!("frost: FAILED to run: {x}; {rs}");
        }
    };
    let got = frost_slice(mem, F_OUT, w * h);
    let bad = (0..w * h).filter(|&i| got[i] != want[i]).count();
    if bad != 0 {
        let i = (0..w * h).find(|&i| got[i] != want[i]).unwrap_or(0);
        return format!("frost: {bad} pixels wrong (first at {},{}: {:#x} want {:#x})", i % w, i / w, got[i], want[i]);
    }
    FROST_OK.store(true, Ordering::Release);
    format!("frost: PASSED ({us} us for 70x45)")
}

/// The frost kernels can be used.
pub fn frost_ok() -> bool {
    FROST_OK.load(Ordering::Acquire)
}

/// Frosted glass for a `w` x `h` picture: `fill(buf, pitch)` writes the picture into
/// `buf` (rows `pitch` apart, pixels 0x00RRGGBB in any channel order), `take(glass)`
/// gets the glass (rows `w` apart, the same order). Blur radius `rad` on the quarter
/// picture, tint mixed 72%. False (neither called after `fill`, or nothing at all)
/// when the GPU can't.
pub fn frost(w: usize, h: usize, rad: usize, tint: u32, fill: impl FnOnce(&mut [u32], usize), take: impl FnOnce(&[u32])) -> bool {
    if !frost_ok() || !fits(w, h) {
        return false;
    }
    let mut rg = RENDER.lock();
    let Some(r) = rg.as_mut() else { return false };
    let mem = FROST_MEM.load(Ordering::Relaxed);
    let (w4, h4) = (w.div_ceil(4) * 4, h.div_ceil(4) * 4);
    let t0 = crate::time::uptime_us();
    let top = FROST_TOP_CLOCK.load(Ordering::Relaxed);
    // Asked first: the clock climbs while the processor copies the picture in.
    let old = if top { r.frost_clock(true, 0) } else { 0 };
    let src = frost_slice(mem, F_SRC, w4 * h4);
    fill(src, w4);
    pad(src, w, h);
    let t1 = crate::time::uptime_us();
    let run = r.frost_run(mem, w, h, rad.clamp(1, MAX_RAD), tint);
    if top {
        r.frost_clock(false, old);
    }
    match run {
        Ok(t) => {
            let t2 = crate::time::uptime_us();
            take(frost_slice(mem, F_OUT, w * h));
            *FROST_TIMES.lock() = [t1 - t0, t[0], t[1], t[2], t[3], crate::time::uptime_us() - t2];
            true
        }
        Err(x) => {
            let rs = r.reset();
            FROST_OK.store(false, Ordering::Release);
            record_failure(&format!("frost: {x}; {rs}"));
            false
        }
    }
}

/// The last frost's times, for the menu timing line.
pub fn frost_times() -> String {
    let t = *FROST_TIMES.lock();
    format!("in {} + shrink {} + blur {}/{} + enlarge {} + out {} us", t[0], t[1], t[2], t[3], t[4], t[5])
}

/// `gpu frost bench`: a menu-sized glass (682 x 551) on the GPU, at its usual and its
/// top clock, against the same sums on the processor.
pub fn frost_bench() -> String {
    if !frost_ok() {
        return frost_setup();
    }
    let (w, h, rad, tint) = (682usize, 551usize, 3usize, 0x0026_2832u32);
    let pic: Vec<u32> = (0..w * h).map(|i| ((i % w) as u32 * 0x0001_0307 ^ (i / w) as u32 * 0x0009_0B0D) & 0x00FF_FFFF).collect();
    let fill = |b: &mut [u32], pitch: usize| {
        for y in 0..h {
            b[y * pitch..y * pitch + w].copy_from_slice(&pic[y * w..y * w + w]);
        }
    };
    let mut out = String::new();
    let was = FROST_TOP_CLOCK.load(Ordering::Relaxed);
    for top in [false, true, true] {
        FROST_TOP_CLOCK.store(top, Ordering::Relaxed);
        let t0 = crate::time::uptime_us();
        let ok = frost(w, h, rad, tint, fill, |_| {});
        let all = crate::time::uptime_us() - t0;
        out += &format!("{}: {} us ({}); ", if top { "top clock" } else { "usual clock" }, all, if ok { frost_times() } else { String::from("FAILED") });
    }
    FROST_TOP_CLOCK.store(was, Ordering::Relaxed);
    let t0 = crate::time::uptime_us();
    let (w4, h4) = (w.div_ceil(4) * 4, h.div_ceil(4) * 4);
    let mut src = alloc::vec![0u32; w4 * h4];
    fill(&mut src, w4);
    pad(&mut src, w, h);
    let s = ref_down(&src, w4, w4 / 4, h4 / 4);
    let s = ref_tri(&s, w4 / 4, h4 / 4, rad, true);
    let s = ref_tri(&s, w4 / 4, h4 / 4, rad, false);
    let _ = ref_up(&s, w4 / 4, h4 / 4, w, h, tint_parts(tint));
    format!("frost bench {w}x{h}: {out}processor {} us", crate::time::uptime_us() - t0)
}
