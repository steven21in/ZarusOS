//! A small neural-network runner for Face ID's two models (face finder and face
//! vector), on the CPU with no outside libraries.
//!
//! Networks come as LZNN files (made from ONNX by tools/nnconv.py, see the layout
//! there): a list of convolution / pooling / upsampling / add / fully-connected steps
//! over CHW float tensors, with batch norms already folded in. Weights are stored as
//! 16-bit floats and widened to f32 when the file is read.
//!
//! Speed: all the heavy loops (multiply-adds, activations) are SSE instructions written by
//! hand (`sse` below). They date from when this was a part of the kernel, which does floats
//! in software; the results are the same to the last bit, so saved faces stay valid.

use crate::floats::sigmoid;
use alloc::vec;
use alloc::vec::Vec;

const CONV: u32 = 1;
const MAXPOOL2: u32 = 2;
const UP2: u32 = 3;
const ADD: u32 = 4;
const FC: u32 = 5;

/// A C x H x W tensor.
#[derive(Clone)]
pub struct Tensor {
    pub c: usize,
    pub h: usize,
    pub w: usize,
    pub d: Vec<f32>,
}

impl Tensor {
    pub fn new(c: usize, h: usize, w: usize) -> Tensor {
        Tensor { c, h, w, d: vec![0.0; c * h * w] }
    }
}

struct Op {
    kind: u32,
    a: usize,
    b: usize,
    out: usize,
    cin: usize,
    cout: usize,
    k: usize,
    stride: usize,
    pad: usize,
    group: usize,
    act: u32,
    w: Vec<f32>,
    /// Fully-connected weights stay 16-bit (SFace's last step alone is 6.4 million
    /// weights: 12.8 MB instead of 25.6 MB); widened as they are used.
    wh: Vec<u16>,
    bias: Vec<f32>,
    slope: Vec<f32>,
}

pub struct Net {
    ops: Vec<Op>,
    tensors: usize,
    /// (tensor, apply sigmoid)
    outputs: Vec<(usize, bool)>,
    mean: f32,
    scale: f32,
}

/// IEEE half -> single.
fn f16(h: u16) -> f32 {
    let s = ((h >> 15) as u32) << 31;
    let e = ((h >> 10) & 0x1F) as u32;
    let m = (h & 0x3FF) as u32;
    let bits = if e == 0 {
        if m == 0 {
            s
        } else {
            // Subnormal: normalise.
            let mut e = 127 - 15 + 1;
            let mut m = m;
            while m & 0x400 == 0 {
                m <<= 1;
                e -= 1;
            }
            s | (e << 23) | ((m & 0x3FF) << 13)
        }
    } else if e == 31 {
        s | 0x7F80_0000 | (m << 13)
    } else {
        s | ((e + 127 - 15) << 23) | (m << 13)
    };
    f32::from_bits(bits)
}

/// A network file, read a piece at a time: the whole of it beside what is made of it would
/// take twice the memory.
pub struct File<R: Fn(usize, &mut [u8]) -> bool> {
    /// Fills a buffer from a place in the file on (false: there isn't that much).
    read: R,
    len: usize,
    /// Where the next bytes come from.
    at: usize,
    /// Bytes read ahead, and where in the file they are from.
    ahead: Vec<u8>,
    from: usize,
}

const AHEAD: usize = 2 << 20;
const SHORT: &str = "network file cut short";

impl<R: Fn(usize, &mut [u8]) -> bool> File<R> {
    pub fn new(len: usize, read: R) -> Self {
        File { read, len, at: 0, ahead: Vec::new(), from: 0 }
    }

    fn take(&mut self, to: &mut [u8]) -> Result<(), &'static str> {
        let end = self.at.checked_add(to.len()).filter(|e| *e <= self.len).ok_or(SHORT)?;
        if to.len() >= AHEAD {
            if !(self.read)(self.at, to) {
                return Err(SHORT);
            }
        } else {
            if self.at < self.from || end > self.from + self.ahead.len() {
                self.ahead.resize(AHEAD.min(self.len - self.at), 0);
                self.from = self.at;
                if !(self.read)(self.at, &mut self.ahead) {
                    self.ahead.clear();
                    return Err(SHORT);
                }
            }
            to.copy_from_slice(&self.ahead[self.at - self.from..end - self.from]);
        }
        self.at = end;
        Ok(())
    }

    fn u32(&mut self) -> Result<u32, &'static str> {
        let mut b = [0; 4];
        self.take(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    /// `n` 16-bit floats, as they are.
    fn halves(&mut self, n: usize) -> Result<Vec<u16>, &'static str> {
        if n > (self.len - self.at) / 2 {
            return Err(SHORT);
        }
        let mut v = vec![0u16; n];
        // SAFETY: the same memory as bytes; any bytes are a u16 (little-endian, as the file).
        self.take(unsafe { core::slice::from_raw_parts_mut(v.as_mut_ptr() as *mut u8, 2 * n) })?;
        Ok(v)
    }

    /// The same, widened to f32.
    fn wide(&mut self, n: usize) -> Result<Vec<f32>, &'static str> {
        if n > (self.len - self.at) / 2 {
            return Err(SHORT);
        }
        let mut v = Vec::with_capacity(n);
        while v.len() < n {
            v.extend(self.halves((n - v.len()).min(32 << 10))?.into_iter().map(f16));
        }
        Ok(v)
    }
}

impl Net {
    pub fn parse<R: Fn(usize, &mut [u8]) -> bool>(b: &mut File<R>) -> Result<Net, &'static str> {
        let mut magic = [0; 8];
        b.take(&mut magic)?;
        if &magic != b"LZNN0001" {
            return Err("not a Zarus OS network file");
        }
        let n_ops = b.u32()? as usize;
        let tensors = b.u32()? as usize;
        let n_out = b.u32()? as usize;
        let mean = f32::from_bits(b.u32()?);
        let scale = f32::from_bits(b.u32()?);
        // The input's channel count (the caller makes the input).
        b.u32()?;
        let mut outputs = Vec::new();
        for _ in 0..n_out {
            outputs.push((b.u32()? as usize, b.u32()? & 1 != 0));
        }
        let mut ops = Vec::new();
        for _ in 0..n_ops {
            let mut p = [0usize; 11];
            for v in p.iter_mut() {
                *v = b.u32()? as usize;
            }
            let [kind, a, bb, out, cin, cout, k, stride, pad, group, act] = p;
            let (nw, nb, ns) = match kind as u32 {
                CONV => {
                    if group == 0 || cin % group != 0 || cout % group != 0 || stride == 0 || k == 0 {
                        return Err("bad convolution in network file");
                    }
                    (cout * (cin / group) * k * k, cout, if act == 2 { cout } else { 0 })
                }
                FC => (cin * cout, cout, 0),
                MAXPOOL2 | UP2 | ADD => (0, 0, 0),
                _ => return Err("unknown step in network file"),
            };
            if a >= tensors || bb >= tensors || out >= tensors {
                return Err("bad tensor number in network file");
            }
            let (w, wh) = if kind as u32 == FC { (Vec::new(), b.halves(nw)?) } else { (b.wide(nw)?, Vec::new()) };
            let bias = b.wide(nb)?;
            let slope = b.wide(ns)?;
            ops.push(Op { kind: kind as u32, a, b: bb, out, cin, cout, k, stride, pad, group, act: act as u32, w, wh, bias, slope });
        }
        for &(t, _) in &outputs {
            if t >= tensors {
                return Err("bad output in network file");
            }
        }
        Ok(Net { ops, tensors, outputs, mean, scale })
    }

    /// Run the network on `input` (raw pixel values, C x H x W); returns
    /// the outputs in the model's order (sigmoid applied where the model had one).
    pub fn run(&self, mut input: Tensor) -> Vec<Tensor> {
        if self.mean != 0.0 || self.scale != 1.0 {
            let shift = -self.mean * self.scale;
            sse::scale_shift(&mut input.d, self.scale, shift);
        }
        // How many steps still read each tensor, so memory goes back early.
        let mut reads = vec![0usize; self.tensors];
        for op in &self.ops {
            reads[op.a] += 1;
            if op.kind == ADD {
                reads[op.b] += 1;
            }
        }
        for &(t, _) in &self.outputs {
            reads[t] += 1;
        }
        let mut ts: Vec<Option<Tensor>> = (0..self.tensors).map(|_| None).collect();
        ts[0] = Some(input);
        for op in &self.ops {
            let x = ts[op.a].as_ref().expect("network step before its input");
            let y = match op.kind {
                CONV => conv(x, op),
                MAXPOOL2 => maxpool2(x),
                UP2 => up2(x),
                ADD => {
                    let z = ts[op.b].as_ref().expect("network add before its input");
                    let mut y = x.clone();
                    sse::add(&mut y.d, &z.d);
                    y
                }
                _ => fc(x, op),
            };
            for t in [op.a, if op.kind == ADD { op.b } else { usize::MAX }] {
                if t != usize::MAX {
                    reads[t] -= 1;
                    if reads[t] == 0 {
                        ts[t] = None;
                    }
                }
            }
            ts[op.out] = Some(y);
        }
        self.outputs
            .iter()
            .map(|&(t, sig)| {
                let mut o = ts[t].clone().unwrap_or(Tensor::new(0, 0, 0));
                if sig {
                    for v in o.d.iter_mut() {
                        *v = sigmoid(*v);
                    }
                }
                o
            })
            .collect()
    }
}

fn activate(d: &mut [f32], act: u32, slope: f32) {
    match act {
        1 => sse::relu(d),
        2 => sse::prelu(d, slope),
        _ => {}
    }
}

fn conv(x: &Tensor, op: &Op) -> Tensor {
    let (k, s, p) = (op.k, op.stride, op.pad);
    let oh = (x.h + 2 * p - k) / s + 1;
    let ow = (x.w + 2 * p - k) / s + 1;
    let mut y = Tensor::new(op.cout, oh, ow);
    if k == 1 && s == 1 && p == 0 && op.group == 1 {
        pointwise(x, op, &mut y);
    } else {
        grouped(x, op, &mut y);
    }
    let n = oh * ow;
    for o in 0..op.cout {
        let sl = if op.act == 2 { op.slope[o] } else { 0.0 };
        activate(&mut y.d[o * n..(o + 1) * n], op.act, sl);
    }
    y
}

/// 1x1 convolution: a matrix product, done in pixel tiles that stay in the cache.
fn pointwise(x: &Tensor, op: &Op, y: &mut Tensor) {
    const TILE: usize = 512;
    let n = x.h * x.w;
    let cin = op.cin;
    let mut t0 = 0;
    while t0 < n {
        let len = TILE.min(n - t0);
        for o in 0..op.cout {
            let acc = &mut y.d[o * n + t0..o * n + t0 + len];
            acc.fill(op.bias[o]);
            let wrow = &op.w[o * cin..(o + 1) * cin];
            for (i, w) in wrow.iter().enumerate() {
                sse::axpy(acc, &x.d[i * n + t0..i * n + t0 + len], w);
            }
        }
        t0 += len;
    }
}

/// Any other convolution (k x k, any stride, grouped or depthwise): for each weight,
/// one multiply-add along every output row. Strided rows are first gathered into a
/// contiguous line, so the multiply-add always runs over neighbouring values.
fn grouped(x: &Tensor, op: &Op, y: &mut Tensor) {
    let (k, s, p) = (op.k, op.stride, op.pad as isize);
    let (oh, ow) = (y.h, y.w);
    let cin_g = op.cin / op.group;
    let cout_g = op.cout / op.group;
    let mut line = vec![0f32; ow];
    for o in 0..op.cout {
        let g = o / cout_g;
        let dst = &mut y.d[o * oh * ow..(o + 1) * oh * ow];
        dst.fill(op.bias[o]);
        for ci in 0..cin_g {
            let i = g * cin_g + ci;
            let src = &x.d[i * x.h * x.w..(i + 1) * x.h * x.w];
            for ky in 0..k {
                for kx in 0..k {
                    let w = &op.w[((o * cin_g + ci) * k + ky) * k + kx];
                    let off = kx as isize - p;
                    // Output columns whose input column is inside the picture.
                    let lo = if off < 0 { ((-off) as usize).div_ceil(s) } else { 0 };
                    let last = x.w as isize - 1 - off;
                    if last < 0 {
                        continue;
                    }
                    let hi = ((last as usize) / s + 1).min(ow);
                    if lo >= hi {
                        continue;
                    }
                    for oy in 0..oh {
                        let iy = (oy * s) as isize + ky as isize - p;
                        if iy < 0 || iy >= x.h as isize {
                            continue;
                        }
                        let row = &src[iy as usize * x.w..(iy as usize + 1) * x.w];
                        let drow = &mut dst[oy * ow + lo..oy * ow + hi];
                        let start = (lo as isize * s as isize + off) as usize;
                        if s == 1 {
                            sse::axpy(drow, &row[start..start + (hi - lo)], w);
                        } else {
                            // Bit copies only: no float maths.
                            for (j, v) in line[..hi - lo].iter_mut().enumerate() {
                                *v = row[start + j * s];
                            }
                            sse::axpy(drow, &line[..hi - lo], w);
                        }
                    }
                }
            }
        }
    }
}

fn maxpool2(x: &Tensor) -> Tensor {
    let (oh, ow) = (x.h / 2, x.w / 2);
    let mut y = Tensor::new(x.c, oh, ow);
    let mut a = vec![0f32; ow];
    let mut b = vec![0f32; ow];
    for c in 0..x.c {
        let src = &x.d[c * x.h * x.w..];
        for oy in 0..oh {
            let dst = &mut y.d[(c * oh + oy) * ow..(c * oh + oy + 1) * ow];
            for r in 0..2 {
                let row = &src[(2 * oy + r) * x.w..];
                for ox in 0..ow {
                    a[ox] = row[2 * ox];
                    b[ox] = row[2 * ox + 1];
                }
                sse::max(&mut a, &b);
                if r == 0 {
                    dst.copy_from_slice(&a);
                } else {
                    sse::max(dst, &a);
                }
            }
        }
    }
    y
}

fn up2(x: &Tensor) -> Tensor {
    let (oh, ow) = (x.h * 2, x.w * 2);
    let mut y = Tensor::new(x.c, oh, ow);
    for c in 0..x.c {
        for oy in 0..oh {
            for ox in 0..ow {
                y.d[(c * oh + oy) * ow + ox] = x.d[(c * x.h + oy / 2) * x.w + ox / 2];
            }
        }
    }
    y
}

fn fc(x: &Tensor, op: &Op) -> Tensor {
    const CHUNK: usize = 1024;
    let mut y = Tensor::new(op.cout, 1, 1);
    let mut wide = [0f32; CHUNK];
    for o in 0..op.cout {
        let row = &op.wh[o * op.cin..(o + 1) * op.cin];
        let mut s = op.bias[o];
        for (rc, xc) in row.chunks(CHUNK).zip(x.d.chunks(CHUNK)) {
            let wide = &mut wide[..rc.len()];
            for (w, &h) in wide.iter_mut().zip(rc) {
                *w = f16(h);
            }
            s += sse::dot(wide, xc);
        }
        y.d[o] = s;
    }
    y
}

/// Hand-written SSE loops (the UEFI target's compiler doesn't use SSE itself, so the
/// XMM registers are free for these; they are saved with each thread's state). On a
/// PC build, where the compiler does use them, they are declared as overwritten.
pub mod sse {
    use core::arch::asm;

    macro_rules! sse_asm {
        (concat!($($c:tt)*), $($ops:tt)*) => {
            #[cfg(target_os = "uefi")]
            asm!(concat!($($c)*), $($ops)* options(nostack));
            #[cfg(not(target_os = "uefi"))]
            asm!(concat!($($c)*), $($ops)* out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _,
                 out("xmm4") _, out("xmm5") _, out("xmm6") _, out("xmm7") _, options(nostack));
        };
        ($tmpl:literal, $($ops:tt)*) => {
            #[cfg(target_os = "uefi")]
            asm!($tmpl, $($ops)* options(nostack));
            #[cfg(not(target_os = "uefi"))]
            asm!($tmpl, $($ops)* out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _,
                 out("xmm4") _, out("xmm5") _, out("xmm6") _, out("xmm7") _, options(nostack));
        };
    }

    /// y += w * x
    pub fn axpy(y: &mut [f32], x: &[f32], w: &f32) {
        let n = y.len().min(x.len());
        // SAFETY: reads n floats from x and *w, reads/writes n floats of y.
        unsafe {
            sse_asm!(
                "movss xmm7, [{w}]",
                "shufps xmm7, xmm7, 0",
                "2:",
                "cmp {n}, 8",
                "jb 3f",
                "movups xmm0, [{x}]",
                "movups xmm1, [{x} + 16]",
                "mulps xmm0, xmm7",
                "mulps xmm1, xmm7",
                "movups xmm2, [{y}]",
                "movups xmm3, [{y} + 16]",
                "addps xmm2, xmm0",
                "addps xmm3, xmm1",
                "movups [{y}], xmm2",
                "movups [{y} + 16], xmm3",
                "add {x}, 32",
                "add {y}, 32",
                "sub {n}, 8",
                "jmp 2b",
                "3:",
                "test {n}, {n}",
                "jz 4f",
                "movss xmm0, [{x}]",
                "mulss xmm0, xmm7",
                "movss xmm1, [{y}]",
                "addss xmm1, xmm0",
                "movss [{y}], xmm1",
                "add {x}, 4",
                "add {y}, 4",
                "dec {n}",
                "jmp 3b",
                "4:",
                w = in(reg) w as *const f32,
                x = inout(reg) x.as_ptr() => _,
                y = inout(reg) y.as_mut_ptr() => _,
                n = inout(reg) n => _,
            );
        }
    }

    /// sum of a[i] * b[i]
    pub fn dot(a: &[f32], b: &[f32]) -> f32 {
        let n = a.len().min(b.len());
        let mut out = 0f32;
        // SAFETY: reads n floats of a and b, writes `out`.
        unsafe {
            sse_asm!(
                "xorps xmm0, xmm0",
                "xorps xmm1, xmm1",
                "2:",
                "cmp {n}, 8",
                "jb 3f",
                "movups xmm2, [{a}]",
                "movups xmm3, [{a} + 16]",
                "movups xmm4, [{b}]",
                "movups xmm5, [{b} + 16]",
                "mulps xmm2, xmm4",
                "mulps xmm3, xmm5",
                "addps xmm0, xmm2",
                "addps xmm1, xmm3",
                "add {a}, 32",
                "add {b}, 32",
                "sub {n}, 8",
                "jmp 2b",
                "3:",
                "addps xmm0, xmm1",
                "movhlps xmm1, xmm0",
                "addps xmm0, xmm1",
                "movaps xmm1, xmm0",
                "shufps xmm1, xmm1, 0x55",
                "addss xmm0, xmm1",
                "4:",
                "test {n}, {n}",
                "jz 5f",
                "movss xmm2, [{a}]",
                "mulss xmm2, [{b}]",
                "addss xmm0, xmm2",
                "add {a}, 4",
                "add {b}, 4",
                "dec {n}",
                "jmp 4b",
                "5:",
                "movss [{out}], xmm0",
                a = inout(reg) a.as_ptr() => _,
                b = inout(reg) b.as_ptr() => _,
                n = inout(reg) n => _,
                out = in(reg) &mut out as *mut f32,
            );
        }
        out
    }

    /// One elementwise loop: `op` is applied with xmm7 (broadcast `k`) and xmm6 (0).
    macro_rules! each {
        ($name:ident, $doc:literal, [$($body:literal),*], [$($tail:literal),*]) => {
            #[doc = $doc]
            pub fn $name(y: &mut [f32], k: f32) {
                let n = y.len();
                // SAFETY: reads/writes the n floats of y; reads k.
                unsafe {
                    sse_asm!(
                        concat!(
                            "movss xmm7, [{k}]\n",
                            "shufps xmm7, xmm7, 0\n",
                            "xorps xmm6, xmm6\n",
                            "2:\n",
                            "cmp {n}, 4\n",
                            "jb 3f\n",
                            "movups xmm0, [{y}]\n",
                            $($body, "\n",)*
                            "movups [{y}], xmm0\n",
                            "add {y}, 16\n",
                            "sub {n}, 4\n",
                            "jmp 2b\n",
                            "3:\n",
                            "test {n}, {n}\n",
                            "jz 4f\n",
                            "movss xmm0, [{y}]\n",
                            $($tail, "\n",)*
                            "movss [{y}], xmm0\n",
                            "add {y}, 4\n",
                            "dec {n}\n",
                            "jmp 3b\n",
                            "4:"
                        ),
                        k = in(reg) &k as *const f32,
                        y = inout(reg) y.as_mut_ptr() => _,
                        n = inout(reg) n => _,
                    );
                }
            }
        };
    }

    each!(relu_k, "max(y, 0) (k unused)", ["maxps xmm0, xmm6"], ["maxss xmm0, xmm6"]);
    // PReLU: y < 0 ? y * k : y   (mask = y < 0; (mask & y*k) | (!mask & y))
    each!(
        prelu,
        "y < 0 ? y * k : y",
        ["movaps xmm1, xmm0", "mulps xmm1, xmm7", "movaps xmm2, xmm0", "cmpltps xmm2, xmm6", "andps xmm1, xmm2", "andnps xmm2, xmm0", "orps xmm1, xmm2", "movaps xmm0, xmm1"],
        ["movss xmm1, xmm0", "mulss xmm1, xmm7", "movss xmm2, xmm0", "cmpltss xmm2, xmm6", "andps xmm1, xmm2", "andnps xmm2, xmm0", "orps xmm1, xmm2", "movss xmm0, xmm1"]
    );
    each!(scale, "y * k", ["mulps xmm0, xmm7"], ["mulss xmm0, xmm7"]);
    each!(shift, "y + k", ["addps xmm0, xmm7"], ["addss xmm0, xmm7"]);

    pub fn relu(y: &mut [f32]) {
        relu_k(y, 0.0)
    }

    /// y * s + b
    pub fn scale_shift(y: &mut [f32], s: f32, b: f32) {
        scale(y, s);
        shift(y, b);
    }

    /// Two-slice elementwise loops.
    macro_rules! pair {
        ($name:ident, $doc:literal, $op4:literal, $op1:literal) => {
            #[doc = $doc]
            pub fn $name(y: &mut [f32], x: &[f32]) {
                let n = y.len().min(x.len());
                // SAFETY: reads n floats of x, reads/writes n floats of y.
                unsafe {
                    sse_asm!(
                        concat!(
                            "2:\n",
                            "cmp {n}, 4\n",
                            "jb 3f\n",
                            "movups xmm0, [{y}]\n",
                            "movups xmm1, [{x}]\n",
                            $op4, " xmm0, xmm1\n",
                            "movups [{y}], xmm0\n",
                            "add {x}, 16\n",
                            "add {y}, 16\n",
                            "sub {n}, 4\n",
                            "jmp 2b\n",
                            "3:\n",
                            "test {n}, {n}\n",
                            "jz 4f\n",
                            "movss xmm0, [{y}]\n",
                            "movss xmm1, [{x}]\n",
                            $op1, " xmm0, xmm1\n",
                            "movss [{y}], xmm0\n",
                            "add {x}, 4\n",
                            "add {y}, 4\n",
                            "dec {n}\n",
                            "jmp 3b\n",
                            "4:"
                        ),
                        x = inout(reg) x.as_ptr() => _,
                        y = inout(reg) y.as_mut_ptr() => _,
                        n = inout(reg) n => _,
                    );
                }
            }
        };
    }

    pair!(add, "y += x", "addps", "addss");
    pair!(max, "y = max(y, x)", "maxps", "maxss");

    /// Flush tiny (denormal) numbers to zero in this thread: they are ~100x slower.
    pub fn fast_denormals() {
        let mut m = 0u32;
        // SAFETY: reads and writes this thread's MXCSR only.
        unsafe {
            asm!("stmxcsr [{p}]", p = in(reg) &mut m as *mut u32, options(nostack));
            m |= 0x8040;
            asm!("ldmxcsr [{p}]", p = in(reg) &m as *const u32, options(nostack));
        }
    }
}
