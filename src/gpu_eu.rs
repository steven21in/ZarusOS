//! A tiny assembler for the GPU's own processors (the "execution units", EUs) on Gen9
//! (Skylake / Kaby Lake). The render engine's compute pipeline runs small programs
//! ("kernels") on them; this file turns the handful of instructions our kernels need
//! into the 16-byte machine words the EUs read.
//!
//! Bit layout: Intel's public Skylake/Kaby Lake Programmer's Reference Manual (Vol 2d,
//! "EU Instruction"), cross-checked against Mesa's instruction description
//! (src/intel/compiler/gen/pre_xe.json, MIT licence, see NOTICE) and checked in the
//! tests below against Mesa's own Skylake test encodings.

/// Data types (Gen9 encoding, register operands).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum T {
    UD = 0,
    D = 1,
    UW = 2,
    W = 3,
    UB = 4,
    B = 5,
    F = 7,
}

/// Immediate-only type: 8 signed 4-bit values packed in one dword (`0x76543210:v`).
const TYPE_V: u32 = 6;

const FILE_ARF: u32 = 0;
const FILE_GRF: u32 = 1;
const FILE_IMM: u32 = 3;

/// One operand: a register region, or an immediate.
#[derive(Clone, Copy, Debug)]
pub struct R {
    file: u32,
    nr: u32,
    /// Byte offset inside the register.
    sub: u32,
    ty: u32,
    /// Encoded region: vertical stride, width, horizontal stride.
    vs: u32,
    w: u32,
    hs: u32,
    imm: u32,
}

const fn stride_code(s: u32) -> u32 {
    match s {
        0 => 0,
        1 => 1,
        2 => 2,
        4 => 3,
        8 => 4,
        16 => 5,
        _ => 6, // 32
    }
}

const fn width_code(w: u32) -> u32 {
    match w {
        1 => 0,
        2 => 1,
        4 => 2,
        8 => 3,
        _ => 4, // 16
    }
}

const fn type_size(ty: u32) -> u32 {
    match ty {
        0 | 1 | 7 => 4,
        2 | 3 => 2,
        _ => 1,
    }
}

/// General register `nr`, unsigned dwords, the usual `<8;8,1>` region.
pub const fn g(nr: u32) -> R {
    R { file: FILE_GRF, nr, sub: 0, ty: T::UD as u32, vs: 4, w: 3, hs: 1, imm: 0 }
}

/// The null register (for sends that return nothing).
pub const fn null() -> R {
    R { file: FILE_ARF, nr: 0, sub: 0, ty: T::UD as u32, vs: 0, w: 0, hs: 0, imm: 0 }
}

/// An unsigned dword immediate.
pub const fn ud(v: u32) -> R {
    R { file: FILE_IMM, nr: 0, sub: 0, ty: T::UD as u32, vs: 0, w: 0, hs: 0, imm: v }
}

/// An unsigned word immediate (repeated in both halves, as the hardware wants).
pub const fn uw(v: u16) -> R {
    R { file: FILE_IMM, nr: 0, sub: 0, ty: T::UW as u32, vs: 0, w: 0, hs: 0, imm: v as u32 | (v as u32) << 16 }
}

/// Eight signed 4-bit values as words, lane i gets nibble i (`0x76543210` = 0..7).
pub const fn v(packed: u32) -> R {
    R { file: FILE_IMM, nr: 0, sub: 0, ty: TYPE_V, vs: 0, w: 0, hs: 0, imm: packed }
}

impl R {
    /// Same register, another type (element offsets keep their byte position).
    pub const fn t(self, ty: T) -> R {
        R { ty: ty as u32, ..self }
    }
    /// Element `i` of the register (in units of the current type).
    pub const fn e(self, i: u32) -> R {
        R { sub: i * type_size(self.ty), ..self }
    }
    /// Source region `<vs;w,hs>`.
    pub const fn rg(self, vs: u32, w: u32, hs: u32) -> R {
        R { vs: stride_code(vs), w: width_code(w), hs: stride_code(hs), ..self }
    }
    /// One value for every lane: `<0;1,0>`.
    pub const fn s(self) -> R {
        self.rg(0, 1, 0)
    }
    /// Destination stride (elements between lanes).
    pub const fn st(self, hs: u32) -> R {
        R { hs: stride_code(hs), ..self }
    }
}

/// Instruction opcodes we use.
#[derive(Clone, Copy)]
pub enum Op {
    Mov = 0x01,
    Sel = 0x02,
    And = 0x05,
    Or = 0x06,
    Xor = 0x07,
    Shr = 0x08,
    Shl = 0x09,
    Cmp = 0x10,
    Add = 0x40,
    Mul = 0x41,
    Avg = 0x42,
    Mad = 0x5B,
    Send = 0x31,
}

/// Shared function ids for `send`.
pub const SFID_TS: u32 = 7; // thread spawner (end of thread)
pub const SFID_HDC1: u32 = 12; // data port 1 (untyped / A64 / media block)

const fn exec_code(n: u32) -> u32 {
    match n {
        1 => 0,
        2 => 1,
        4 => 2,
        8 => 3,
        16 => 4,
        _ => 5,
    }
}

fn dst_bits(d: R) -> u32 {
    // Bits 63:48 of the instruction: hstride 62:61, register 60:53, byte 52:48.
    (d.hs & 3) << 13 | (d.nr & 0xFF) << 5 | (d.sub & 0x1F)
}

fn src_bits(s: R) -> u32 {
    (s.vs & 0xF) << 21 | (s.w & 7) << 18 | (s.hs & 3) << 16 | (s.nr & 0xFF) << 5 | (s.sub & 0x1F)
}

/// Options that change how lanes are enabled or results stored.
#[derive(Clone, Copy, Default)]
pub struct Ctl {
    /// Ignore the lane mask (write every lane): `(W)`.
    pub all: bool,
    /// Clamp results (`.sat`).
    pub sat: bool,
    /// Conditional modifier (0 none). On `sel` it picks the smaller (`LT`) or the
    /// bigger (`GE`) of the two sources; on `cmp` it is the test.
    pub cond: u32,
}

pub const W: Ctl = Ctl { all: true, sat: false, cond: 0 };
pub const N: Ctl = Ctl { all: false, sat: false, cond: 0 };
pub const SAT: Ctl = Ctl { all: false, sat: true, cond: 0 };
/// Conditional modifiers (Gen9 encoding).
pub const GE: u32 = 4;
pub const LT: u32 = 5;

impl Ctl {
    /// The same with a conditional modifier.
    pub const fn c(self, cond: u32) -> Ctl {
        Ctl { cond, ..self }
    }
}

/// A two-source (or one-source) instruction.
pub fn alu(op: Op, exec: u32, c: Ctl, dst: R, s0: R, s1: Option<R>) -> [u32; 4] {
    let d0 = op as u32 | exec_code(exec) << 21 | (c.cond & 0xF) << 24 | (c.sat as u32) << 31;
    let d1 = (c.all as u32) << 2 | (dst.file & 3) << 3 | (dst.ty & 0xF) << 5 | (s0.file & 3) << 9 | (s0.ty & 0xF) << 11 | dst_bits(dst) << 16;
    if s0.file == FILE_IMM {
        // Immediate first source: the value takes the last dword.
        return [d0, d1, (s0.ty & 0xF) << 27, s0.imm];
    }
    let mut d2 = src_bits(s0);
    let d3 = match s1 {
        None => 0,
        Some(s1) => {
            d2 |= (s1.file & 3) << 25 | (s1.ty & 0xF) << 27;
            if s1.file == FILE_IMM { s1.imm } else { src_bits(s1) }
        }
    };
    [d0, d1, d2, d3]
}

/// `send`: hand `src` (and following registers) to a shared function.
pub fn send(exec: u32, c: Ctl, sfid: u32, dst: R, src: R, desc: u32, eot: bool) -> [u32; 4] {
    let d0 = Op::Send as u32 | exec_code(exec) << 21 | (sfid & 0xF) << 24;
    let dst_reg = (dst.nr & 0xFF) << 5;
    let d1 = (c.all as u32) << 2 | (dst.file & 3) << 3 | (dst.ty & 0xF) << 5 | FILE_GRF << 9 | dst_reg << 16;
    let d2 = (src.nr & 0xFF) << 5 | FILE_IMM << 25;
    [d0, d1, d2, desc & 0x7FFF_FFFF | (eot as u32) << 31]
}

/// Message descriptor bits shared by all sends: message and reply lengths in
/// registers, and whether the first register is a header.
pub const fn msg_desc(mlen: u32, rlen: u32, header: bool) -> u32 {
    mlen << 25 | rlen << 20 | (header as u32) << 19
}

/// Data port: binding table entry 253 = plain (stateless) memory addresses.
pub const BTI_STATELESS: u32 = 253;
const A64_UNTYPED_READ: u32 = 0x11;
const A64_UNTYPED_WRITE: u32 = 0x19;

/// A64 untyped surface read/write: each lane has its own 64-bit address and moves
/// `chans` dwords (1-4) from/to it. `simd` is 8 or 16.
pub const fn a64_untyped(simd: u32, chans: u32, write: bool) -> u32 {
    let cmask = 0xF & (0xF << chans);
    let mode = if simd == 8 { 2 } else { 1 };
    let ty = if write { A64_UNTYPED_WRITE } else { A64_UNTYPED_READ };
    BTI_STATELESS | (cmask | mode << 4) << 8 | ty << 14
}

/// End the thread: send a copy of r0 (in a register from r112 up) to the thread spawner.
pub fn eot(copy: u32) -> [[u32; 4]; 2] {
    [alu(Op::Mov, 8, W, g(copy), g(0), None), send(8, W, SFID_TS, null(), g(copy), msg_desc(1, 0, false) | 0x10, true)]
}

/// A kernel being written: instructions one after another.
pub struct Kernel(pub alloc::vec::Vec<u32>);

impl Kernel {
    pub fn new() -> Kernel {
        Kernel(alloc::vec::Vec::new())
    }
    pub fn put(&mut self, i: [u32; 4]) -> &mut Kernel {
        self.0.extend_from_slice(&i);
        self
    }
    pub fn op(&mut self, op: Op, exec: u32, c: Ctl, dst: R, s0: R, s1: R) -> &mut Kernel {
        self.put(alu(op, exec, c, dst, s0, Some(s1)))
    }
    pub fn mov(&mut self, exec: u32, c: Ctl, dst: R, s0: R) -> &mut Kernel {
        self.put(alu(Op::Mov, exec, c, dst, s0, None))
    }
    pub fn end(&mut self) -> &mut Kernel {
        for i in eot(127) {
            self.put(i);
        }
        // The hardware reads ahead: pad so the fetch never runs into the next thing.
        for _ in 0..8 {
            self.put([0x7E, 0, 0, 0]); // nop
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(s: &str) -> [u32; 4] {
        let b: alloc::vec::Vec<u8> = s.split_whitespace().map(|x| u8::from_str_radix(x, 16).unwrap()).collect();
        let mut o = [0u32; 4];
        for i in 0..4 {
            o[i] = u32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
        }
        o
    }

    // Reference encodings: Mesa src/intel/compiler/gen/tests (Skylake lines).
    #[test]
    fn matches_mesa() {
        // add (8) r5 r6<1;1,0> 0x2a
        assert_eq!(alu(Op::Add, 8, N, g(5), g(6).rg(1, 1, 0), Some(ud(0x2a))), bytes("40 00 60 00 08 02 a0 20 c0 00 20 06 2a 00 00 00"));
        // (W) and (1) r7 r5<0> 0xf0
        assert_eq!(alu(Op::And, 1, W, g(7), g(5).s(), Some(ud(0xf0))), bytes("05 00 00 00 0c 02 e0 20 a0 00 00 06 f0 00 00 00"));
        // (W) add (16) r6:uw r1.4<1;4,0>:uw 0x11001010:v
        assert_eq!(alu(Op::Add, 16, W, g(6).t(T::UW), g(1).t(T::UW).e(4).rg(1, 4, 0), Some(v(0x11001010))), bytes("40 00 80 00 4c 12 c0 20 28 00 28 36 10 10 00 11"));
        // (W) mov (8) r3:uw 0x76543210:v
        assert_eq!(alu(Op::Mov, 8, W, g(3).t(T::UW), v(0x76543210), None), bytes("01 00 60 00 4c 36 60 20 00 00 00 30 10 32 54 76"));
        // cmp (16) (ge)f0.0 r3:d r1.1<0>:d r1<0>:d
        assert_eq!(alu(Op::Cmp, 16, N.c(GE), g(3).t(T::D), g(1).t(T::D).e(1).s(), Some(g(1).t(T::D).s())), bytes("10 00 80 04 28 0a 60 20 24 00 00 0a 20 00 00 00"));
        // cmp (8) (lt)f0.0 r33:d r5<0>:d 1:d
        assert_eq!(alu(Op::Cmp, 8, N.c(LT), g(33).t(T::D), g(5).t(T::D).s(), Some(ud(1).t(T::D))), bytes("10 00 60 05 28 0a 20 24 a0 00 00 0e 01 00 00 00"));
        // mov (8) r92<2> r6.4<0>
        assert_eq!(alu(Op::Mov, 8, N, g(92).st(2), g(6).e(4).s(), None), bytes("01 00 60 00 08 02 80 4b d0 00 00 00 00 00 00 00"));
        // mov (16) r20 r0.1<0>
        assert_eq!(alu(Op::Mov, 16, N, g(20), g(0).e(1).s(), None), bytes("01 00 80 00 08 02 80 22 04 00 00 00 00 00 00 00"));
        // mov (8) r2:f r6<8;4,1>:uw
        assert_eq!(alu(Op::Mov, 8, N, g(2).t(T::F), g(6).t(T::UW).rg(8, 4, 1), None), bytes("01 00 60 00 e8 12 40 20 c0 00 89 00 00 00 00 00"));
        // (W) send.ts (16) null r127 0x02000010 {EOT}
        assert_eq!(send(16, W, SFID_TS, null(), g(127), 0x0200_0010, true), bytes("31 00 80 07 04 02 00 00 e0 0f 00 06 10 00 00 82"));
        // send.hdc1 (16) r3 r14 0x04205EFE
        assert_eq!(send(16, N, SFID_HDC1, g(3), g(14), 0x0420_5EFE, false), bytes("31 00 80 0c 08 02 60 00 c0 01 00 06 fe 5e 20 04"));
        // send.hdc1 (16) null r5 0x04008502
        assert_eq!(send(16, N, SFID_HDC1, null(), g(5), 0x0400_8502, false), bytes("31 00 80 0c 00 02 00 00 a0 00 00 06 02 85 00 04"));
        // untyped_read:x simd16 bti 254 = 0x04205EFE: our descriptor builder for A64 differs
        // only in type and binding entry; check the shared fields.
        assert_eq!(msg_desc(2, 2, false), 0x0420_0000);
    }
}
