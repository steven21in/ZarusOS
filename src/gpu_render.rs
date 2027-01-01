//! The render engine (RCS): the part of the GPU that can blend and blur (the copy
//! engine in gpu.rs can only copy and fill). Step 1: bring it up the same way as the
//! copy engine (execlists, one context, our page tables) and prove it runs commands.
//! Step 2: the compute pipeline ("GPGPU"): the engine starts many copies of a small
//! program of ours (gpu_eu.rs assembles it) on the GPU's execution units.
//! Register lists and programming order follow i915 (MIT licence, Copyright Intel
//! Corporation; see NOTICE): gen9_rcs_offsets, gen8_emit_flush_rcs, the MOCS table.
//! The compute command sequence follows Mesa's executor/anv (MIT, see NOTICE).

use super::*;
use super::eu::{self, g, ud, v, Kernel, Op, T, N, W as ALL};

#[path = "gpu_frost.rs"]
mod frost;
#[path = "gpu_ctx.rs"]
pub mod ctx;
pub use frost::{frost, frost_bench, frost_ok, frost_setup, frost_times, FROST_TOP_CLOCK};

const RCS: u64 = 0x2000;
const GRDOM_RENDER: u32 = 1 << 1;
/// i915 gives a Gen9 render context 22 pages (status page, registers, render state).
const R_CTX_PAGES: u64 = 24;
const R_ALL_PAGES: u64 = HWSP_PAGES + RING_PAGES + R_CTX_PAGES;
/// Where in the global table we look for room (below the cursor's and picture B's).
const R_GGTT_FROM: u64 = 0x3200_0000;

/// PIPE_CONTROL (6 dwords on Gen8+) and its flags.
const PIPE_CONTROL: u32 = 3 << 29 | 3 << 27 | 2 << 24 | (6 - 2);
const PC_CS_STALL: u32 = 1 << 20;
const PC_TLB_INVALIDATE: u32 = 1 << 18;
const PC_QW_WRITE: u32 = 1 << 14;
const PC_GLOBAL_GTT: u32 = 1 << 24;
const PC_FLUSH_ENABLE: u32 = 1 << 7;
const PC_DC_FLUSH: u32 = 1 << 5;
const PC_RT_FLUSH: u32 = 1 << 12;
const PC_DEPTH_FLUSH: u32 = 1 << 0;
const PC_INVALIDATE: u32 = 1 << 2 | 1 << 3 | 1 << 10 | 1 << 11; // state, constant, texture, instruction caches

/// Compute pipeline commands (Gen9 encodings, Mesa genxml gen80/gen90).
const PIPELINE_SELECT_GPGPU: u32 = 3 << 29 | 1 << 27 | 1 << 24 | 4 << 16 | 0x3 << 8 | 2;
const STATE_BASE_ADDRESS: u32 = 3 << 29 | 1 << 24 | 1 << 16 | (19 - 2);
const MEDIA_VFE_STATE: u32 = 3 << 29 | 2 << 27 | (9 - 2);
const MEDIA_CURBE_LOAD: u32 = 3 << 29 | 2 << 27 | 1 << 16 | (4 - 2);
const MEDIA_IDD_LOAD: u32 = 3 << 29 | 2 << 27 | 2 << 16 | (4 - 2);
const GPGPU_WALKER: u32 = 3 << 29 | 2 << 27 | 1 << 24 | 5 << 16 | (15 - 2);
const MEDIA_STATE_FLUSH: u32 = 3 << 29 | 2 << 27 | 4 << 16;
/// Memory-cache settings table (MOCS) entry 0 for the render engine, and its L3 half:
/// "caching as the page table says", write-back L3 (i915's I915_MOCS_PTE).
const GFX_MOCS_0: u32 = 0xC800;
const LNCFCMOCS_0: u32 = 0xB020;
const MOCS_PTE: u32 = 3 << 4;
const L3_WB: u32 = 3 << 4;
const L3_UC: u32 = 1 << 4;
/// Our programs' reads and writes kept in the GPU's own L3 cache (`gpu l3 on`). Off: the
/// L3 isn't kept in step with what the processor writes, so a picture written again at
/// the same place (a window animation's layer) could be read as old lines for a few
/// frames, which showed as stripes when a window opened.
pub static L3_CACHED: AtomicBool = AtomicBool::new(false);
/// Hardware threads: Kaby Lake GT2 has 3 subslices x 56 (Mesa's max_cs_threads).
const MAX_THREADS: u32 = 3 * 56;

/// Where our kernels and their tables sit in the GPU's view (the shared page tables).
const VA_WORK: u64 = 0x6000_0000;
const WORK_PAGES: u64 = 16;
const W_KERNEL: u64 = 0;
const W_KBLEND: u64 = 0x800;
const W_KBLEND4: u64 = 0x1000;
const W_IDD: u64 = 0x1C00;
const W_CURBE: u64 = 0x1C40;
const W_OUT: u64 = 0x2000;
/// Blend test pictures: 64 x 8 pixels each, rows 256 bytes apart.
const W_BA: u64 = 0x4000;
const W_BB: u64 = 0x6000;
const W_BO: u64 = 0x8000;
/// Speed test: three full-screen pictures from here.
const VA_BENCH: u64 = 0x7000_0000;

/// MI_STORE_DATA_IMM, global table address, one dword.
const MI_STORE_DATA_IMM_GGTT: u32 = mi(0x20, 2) | 1 << 22;

/// The render context's register list on Gen9 (i915's gen9_rcs_offsets): the same as
/// the copy engine's except the third group (R_PWR_CLK_STATE, not posted).
const GEN9_RCS_REGS: &[(usize, &[u16], bool)] = &[
    (1, &[0x244, 0x034, 0x030, 0x038, 0x03C, 0x168, 0x140, 0x110, 0x11C, 0x114, 0x118, 0x1C0, 0x1C4, 0x1C8], true),
    (3, &[0x3A8, 0x28C, 0x288, 0x284, 0x280, 0x27C, 0x278, 0x274, 0x270], true),
    (13, &[0x0C8], false),
    (
        13,
        &[
            0x028, 0x09C, 0x0C0, 0x178, 0x17C, 0x358, 0x170, 0x150, 0x154, 0x158, 0x41C, 0x600, 0x604, 0x608, 0x60C, 0x610,
            0x614, 0x618, 0x61C, 0x620, 0x624, 0x628, 0x62C, 0x630, 0x634, 0x638, 0x63C, 0x640, 0x644, 0x648, 0x64C, 0x650,
            0x654, 0x658, 0x65C, 0x660, 0x664, 0x668, 0x66C, 0x670, 0x674, 0x678, 0x67C, 0x068,
        ],
        true,
    ),
];

struct Render {
    mmio: u64,
    hwsp_g: u32,
    ring_g: u32,
    ctx_g: u32,
    hwsp: u64,
    ring: u64,
    ctx: u64,
    /// The copy engine's page directories: both engines see the same GPU addresses.
    pd: [u64; 4],
    tail: u32,
    seqno: u32,
    tlb_dirty: bool,
    /// Kernel + tables + test output pages (physical), mapped at VA_WORK.
    work: u64,
    /// Speed-test pictures (physical, contiguous, 3 x bench_bytes), mapped at VA_BENCH.
    bench: u64,
    bench_bytes: u64,
}

static RENDER: Mutex<Option<Render>> = Mutex::new(None);

impl Render {
    fn new(p: &Pci, mmio: u64, pd: [u64; 4]) -> Result<Render, String> {
        let (gtt, entries) = ggtt(p, mmio);
        // One physically contiguous block (status page, ring, context), so our own
        // window from before a warm restart is recognisable as one run.
        let scratch = scratch_entry(gtt, entries);
        let real = |v: u64| v & 1 != 0 && v & 0xFFE == 0 && v >> 36 == 0 && Some(v) != scratch;
        let ours = |a: u64| real(gtt_read(gtt, a)) && (1..R_ALL_PAGES).all(|k| gtt_read(gtt, a + k) == gtt_read(gtt, a) + k * 4096);
        let mut first = R_GGTT_FROM / 4096;
        loop {
            if first + R_ALL_PAGES > B_GGTT / 4096 {
                return Err(String::from("no free room in the global GPU table"));
            }
            if ours(first) {
                break;
            }
            match (first..first + R_ALL_PAGES).rev().find(|&i| real(gtt_read(gtt, i))) {
                None => break,
                Some(i) => first = (i + 1).next_multiple_of(64),
            }
        }
        let base = alloc_pages(R_ALL_PAGES).ok_or("out of memory")?;
        // SAFETY: our new, identity-mapped pages.
        unsafe { core::ptr::write_bytes(base as *mut u8, 0, (R_ALL_PAGES * 4096) as usize) };
        for k in 0..R_ALL_PAGES {
            // SAFETY: inside the table; checked unused above.
            unsafe { gtt.add((first + k) as usize).write_volatile((base + k * 4096) | 1) };
        }
        wr(mmio, GFX_FLSH_CNTL, 1);
        let _ = rd(mmio, GFX_FLSH_CNTL);
        let g = (first * 4096) as u32;
        let mut r = Render {
            mmio,
            hwsp_g: g,
            ring_g: g + (HWSP_PAGES * 4096) as u32,
            ctx_g: g + ((HWSP_PAGES + RING_PAGES) * 4096) as u32,
            hwsp: base,
            ring: base + HWSP_PAGES * 4096,
            ctx: base + (HWSP_PAGES + RING_PAGES) * 4096,
            pd,
            tail: 0,
            seqno: 0,
            tlb_dirty: true,
            work: 0,
            bench: 0,
            bench_bytes: 0,
        };
        // Context id 2 (the CSB names contexts by it); 32-bit legacy addressing.
        let desc: u64 = r.ctx_g as u64 | 1 << 8 | 1 << 3 | 1 | 2u64 << 32;
        ctx::register_comp(mmio, desc, r.ctx + 4096, r.hwsp + SEQ_DW as u64 * 4);
        r.write_context();
        Ok(r)
    }

    /// A fresh context image (after the scheduler has let go of the old one).
    fn write_context(&mut self) {
        ctx::comp_forget();
        ctx::fill_image(self.ctx, self.ring_g, self.pd);
        self.tail = 0;
    }

    /// Execlists on, our status page (through the shared scheduler: while programs'
    /// contexts run, the engine is left as it is).
    fn start(&mut self) -> Result<(), String> {
        ctx::start_engine(self.mmio, self.hwsp_g)
    }

    fn seq_done(&self) -> u32 {
        // SAFETY: our status page; the GPU writes it.
        unsafe { ((self.hwsp as *const u32).add(SEQ_DW)).read_volatile() }
    }

    /// Run `cmds` and wait until the render engine has finished them.
    fn run(&mut self, cmds: &[u32], timeout_us: u64) -> Result<u64, String> {
        // The copy engine mapped pages since (layers): the shared tables changed.
        if PT_CHANGED.swap(false, Ordering::AcqRel) {
            self.tlb_dirty = true;
        }
        self.seqno = self.seqno.wrapping_add(1);
        let seq_addr = self.hwsp_g + SEQ_DW as u32 * 4;
        let mut all: Vec<u32> = Vec::with_capacity(cmds.len() + 16);
        if self.tlb_dirty {
            // As i915 invalidates: a stall plus a write to the status page's scratch.
            all.extend_from_slice(&[PIPE_CONTROL, PC_CS_STALL | PC_TLB_INVALIDATE | PC_QW_WRITE | PC_GLOBAL_GTT, self.hwsp_g + 0x80 * 4, 0, 0, 0]);
            self.tlb_dirty = false;
        }
        all.extend_from_slice(cmds);
        all.extend_from_slice(&[PIPE_CONTROL, PC_CS_STALL | PC_FLUSH_ENABLE | PC_QW_WRITE | PC_GLOBAL_GTT, seq_addr, 0, self.seqno, 0]);
        if all.len() % 2 == 1 {
            all.push(MI_NOOP);
        }
        let bytes = all.len() as u32 * 4;
        if bytes > RING_BYTES / 2 {
            return Err(String::from("command list too long"));
        }
        if self.tail + bytes > RING_BYTES {
            // Fill the rest with no-ops; the engine wraps to the start by itself.
            // SAFETY: inside our ring.
            unsafe { core::ptr::write_bytes((self.ring + self.tail as u64) as *mut u8, 0, (RING_BYTES - self.tail) as usize) };
            self.tail = 0;
        }
        // SAFETY: inside our ring.
        unsafe { core::ptr::copy_nonoverlapping(all.as_ptr(), (self.ring + self.tail as u64) as *mut u32, all.len()) };
        self.tail = (self.tail + bytes) % RING_BYTES;
        // The shared scheduler sends it (first in line) when the engine is free.
        ctx::comp_submit(self.tail, self.seqno, timeout_us)?;
        let t0 = crate::time::rdtsc();
        let per_us = (crate::time::tsc_per_ms() / 1000).max(1);
        let mut looked = 0;
        loop {
            let us = (crate::time::rdtsc() - t0) / per_us;
            if self.seq_done() == self.seqno {
                return Ok(us);
            }
            // Every 10 us: still waiting behind a program's work (poll the scheduler),
            // or running too long ourselves (the timeout counts from when we started).
            if us >= looked + 10 {
                looked = us;
                // Read the engine's switch events each time: our earlier work may
                // still sit in the port (its "done" event not seen yet), and ours
                // can only be sent once it is out.
                ctx::poll();
                match ctx::comp_on_engine_us() {
                    Some(on) if on > timeout_us => return Err(self.hang_report()),
                    Some(_) => {}
                    None if us > timeout_us + 2 * ctx::HANG_US => return Err(format!("render engine busy with programs' work for {} ms", us / 1000)),
                    None => {}
                }
            }
            if us > 150 && GENTLE.load(Ordering::Relaxed) {
                crate::sched::sleep_ms(1);
                continue;
            }
            core::hint::spin_loop();
        }
    }

    fn hang_report(&self) -> String {
        let m = self.mmio;
        let seq = self.seq_done();
        forcewake(m, || {
            format!(
                "render engine did not finish (seq {} want {}): head {:#x} tail {:#x} acthd {:#x} ctl {:#x} start {:#x} execlist {:#x} {:#x} csb {:#x} ipehr {:#x} instdone {:#x} eir {:#x} esr {:#x} mode {:#x}",
                seq,
                self.seqno,
                rd(m, RCS + RING_HEAD),
                rd(m, RCS + RING_TAIL),
                rd(m, RCS + RING_ACTHD),
                rd(m, RCS + RING_CTL),
                rd(m, RCS + RING_START),
                rd(m, RCS + RING_EXECLIST_STATUS),
                rd(m, RCS + RING_EXECLIST_STATUS + 4),
                rd(m, RCS + RING_CSB_PTR),
                rd(m, RCS + RING_IPEHR),
                rd(m, RCS + RING_INSTDONE),
                rd(m, RCS + RING_EIR),
                rd(m, RCS + RING_ESR),
                rd(m, RCS + RING_MODE),
            )
        })
        .unwrap_or_else(|e| format!("render engine did not finish (seq {seq} want {}); {e}", self.seqno))
    }

    /// Our work pages: allocated once, mapped into the shared page tables at VA_WORK.
    fn work_pages(&mut self, e: &mut Engine) -> Result<(), String> {
        if self.work == 0 {
            self.work = alloc_pages(WORK_PAGES).ok_or("out of memory")?;
            // SAFETY: our new, identity-mapped pages.
            unsafe { core::ptr::write_bytes(self.work as *mut u8, 0, (WORK_PAGES * 4096) as usize) };
        }
        for k in 0..WORK_PAGES {
            e.map(VA_WORK + k * 4096, self.work + k * 4096, PTE_CACHED)?;
        }
        self.tlb_dirty = true;
        Ok(())
    }

    fn work_put(&self, at: u64, words: &[u32]) {
        // SAFETY: inside our work pages (callers keep `at` + len below WORK_PAGES pages).
        unsafe { core::ptr::copy_nonoverlapping(words.as_ptr(), (self.work + at) as *mut u32, words.len()) };
    }

    /// Start `groups` x `groups_y` copies of the SIMD8 kernel at W_KERNEL, one hardware
    /// thread each; every thread gets `curbe` (one register, 8 dwords) in r1.
    /// `right` = lanes used in the last column of groups (a picture width that isn't a
    /// multiple of 8).
    fn dispatch(&mut self, kernel: u64, curbe: &[u32], groups: u32, groups_y: u32, right: u32, timeout_us: u64) -> Result<u64, String> {
        // Constants: r1, or r1 and r2 (16 dwords).
        let regs = if curbe.len() > 8 { 2 } else { 1 };
        let idd = [(VA_WORK + kernel) as u32, 0, 0, 0, 0, regs << 16, 1, 0];
        self.work_put(W_IDD, &idd);
        let mut cb = [0u32; 16];
        cb[..curbe.len().min(16)].copy_from_slice(&curbe[..curbe.len().min(16)]);
        self.work_put(W_CURBE, &cb);
        let pc = |flags: u32| [PIPE_CONTROL, flags, 0, 0, 0, 0];
        let mut c: Vec<u32> = Vec::with_capacity(128);
        // Flush the 3D side, then switch to the compute pipeline (Mesa's order for Gen9).
        c.extend_from_slice(&pc(PC_CS_STALL | PC_RT_FLUSH | PC_DEPTH_FLUSH | PC_DC_FLUSH));
        c.extend_from_slice(&pc(PC_INVALIDATE));
        c.push(PIPELINE_SELECT_GPGPU);
        c.extend_from_slice(&pc(PC_CS_STALL));
        let l3 = if L3_CACHED.load(Ordering::Relaxed) { L3_WB } else { L3_UC };
        c.extend_from_slice(&[mi(0x22, 3), GFX_MOCS_0, MOCS_PTE, LNCFCMOCS_0, l3 | l3 << 16]);
        // Every base address 0: kernel, tables and data use plain GPU addresses.
        let size = 0xF_FFFF << 12 | 1;
        c.extend_from_slice(&[STATE_BASE_ADDRESS, 1, 0, 0, 1, 0, 1, 0, 1, 0, 1, 0, size, size, size, size, 0, 0, 0]);
        c.extend_from_slice(&pc(PC_CS_STALL | PC_INVALIDATE));
        c.extend_from_slice(&[MEDIA_VFE_STATE, 0, 0, (MAX_THREADS - 1) << 16 | 2 << 8, 0, 2 << 16 | 2, 0, 0, 0]);
        c.extend_from_slice(&pc(PC_CS_STALL));
        c.extend_from_slice(&[MEDIA_CURBE_LOAD, 0, 64, (VA_WORK + W_CURBE) as u32]);
        c.extend_from_slice(&[MEDIA_IDD_LOAD, 0, 32, (VA_WORK + W_IDD) as u32]);
        // The right execution mask applies to the last thread of EVERY group (here the
        // only one), so a partial last column gets a walker of its own.
        let full = if right >= 8 { groups } else { groups - 1 };
        if full > 0 {
            c.extend_from_slice(&[GPGPU_WALKER, 0, 0, 0, 0, 0, 0, full, 0, 0, groups_y, 0, 1, 0xFF, !0]);
        }
        if full < groups {
            c.extend_from_slice(&[GPGPU_WALKER, 0, 0, 0, 0, full, 0, groups, 0, 0, groups_y, 0, 1, (1u32 << right.clamp(1, 8)) - 1, !0]);
        }
        c.extend_from_slice(&[MEDIA_STATE_FLUSH, 0]);
        c.extend_from_slice(&pc(PC_CS_STALL | PC_DC_FLUSH));
        self.run(&c, timeout_us)
    }

    /// Reset the engine (through the scheduler: programs' contexts not to blame
    /// carry on) and start our context afresh.
    fn reset(&mut self) -> String {
        let r = ctx::reset_engine(ctx::COMP);
        self.write_context();
        r
    }
}


/// The first kernel: each thread (SIMD8) writes 8 dwords, lane i of group x writes
/// `value + (x * 8 + i)` to `base + (x * 8 + i) * 4`. r1 = [base lo, base hi, value].
fn fill_kernel() -> Vec<u32> {
    let mut k = Kernel::new();
    k.mov(8, ALL, g(2).t(T::UW), v(0x7654_3210)) // lane numbers 0..7
        .op(Op::Shl, 1, ALL, g(3), g(0).e(1).s(), ud(3)) // group x * 8
        .op(Op::Add, 8, N, g(4), g(2).t(T::UW), g(3).s()) // index
        .op(Op::Add, 8, N, g(5), g(4), g(1).e(2).s()) // value + index
        .op(Op::Shl, 8, N, g(4), g(4), ud(2)) // byte offset
        .op(Op::Add, 8, N, g(10).st(2), g(4), g(1).s()) // 64-bit addresses: low halves
        .mov(8, N, g(10).e(1).st(2), g(1).e(1).s()) // high halves
        .mov(8, N, g(12), g(5))
        .put(eu::send(8, N, eu::SFID_HDC1, eu::null(), g(10), eu::msg_desc(3, 0, false) | eu::a64_untyped(8, 1, true), false))
        .end();
    k.0
}

/// The fade kernel: out = (A * a + B * (256 - a)) / 256 for each colour byte. Each
/// thread does one row of 8 lanes; each lane `chans` neighbouring pixels (1, or 4 for
/// whole pictures: 32 pixels a thread, so far fewer threads to start).
/// r1 = [A, B, out (GPU addresses), a | (256 - a) << 16, pitch A | pitch B << 16,
/// pitch out]. Every pixel is split into two halves with 8 spare bits per byte
/// (0x00RR00BB and 0x00AA00GG) so one 32x16-bit multiply weighs two bytes at once.
/// A 4-pixel read returns one register per pixel position (r20 = pixel 0 of every
/// lane, r21 = pixel 1...); the write takes the same layout back.
fn blend_kernel(chans: u32) -> Vec<u32> {
    let uwr = |n: u32, i: u32| g(n).t(T::UW).e(i).s();
    let lane_shift = if chans == 4 { 4 } else { 2 };
    let col_shift = lane_shift + 3;
    let mut k = Kernel::new();
    k.mov(8, ALL, g(2).t(T::UW), v(0x7654_3210))
        .op(Op::Shl, 8, ALL, g(4), g(2).t(T::UW), ud(lane_shift)) // lane byte offsets
        .op(Op::Shl, 1, ALL, g(3), g(0).e(1).s(), ud(col_shift)) // column of threads
        .op(Op::Mul, 1, ALL, g(3).e(1), g(0).e(6).s(), uwr(1, 8)) // row * pitch A
        .op(Op::Mul, 1, ALL, g(3).e(2), g(0).e(6).s(), uwr(1, 9)) // row * pitch B
        .op(Op::Mul, 1, ALL, g(3).e(3), g(0).e(6).s(), uwr(1, 10)) // row * pitch out
        .op(Op::Add, 1, ALL, g(3).e(1), g(3).e(1).s(), g(1).e(0).s())
        .op(Op::Add, 1, ALL, g(3).e(2), g(3).e(2).s(), g(1).e(1).s())
        .op(Op::Add, 1, ALL, g(3).e(3), g(3).e(3).s(), g(1).e(2).s())
        .op(Op::Add, 1, ALL, g(3).e(1), g(3).e(1).s(), g(3).s())
        .op(Op::Add, 1, ALL, g(3).e(2), g(3).e(2).s(), g(3).s())
        .op(Op::Add, 1, ALL, g(3).e(3), g(3).e(3).s(), g(3).s())
        // 64-bit addresses per lane (high halves 0: our GPU addresses are below 4 GiB).
        .op(Op::Add, 8, N, g(10).st(2), g(4), g(3).e(1).s())
        .mov(8, N, g(10).e(1).st(2), ud(0))
        .op(Op::Add, 8, N, g(12).st(2), g(4), g(3).e(2).s())
        .mov(8, N, g(12).e(1).st(2), ud(0))
        .op(Op::Add, 8, N, g(14).st(2), g(4), g(3).e(3).s())
        .mov(8, N, g(14).e(1).st(2), ud(0))
        .put(eu::send(8, N, eu::SFID_HDC1, g(20), g(10), eu::msg_desc(2, chans, false) | eu::a64_untyped(8, chans, false), false))
        .put(eu::send(8, N, eu::SFID_HDC1, g(24), g(12), eu::msg_desc(2, chans, false) | eu::a64_untyped(8, chans, false), false));
    for c in 0..chans {
        let (a, b, o) = (g(20 + c), g(24 + c), g(16 + c));
        let (t1, t2, t3, t4) = (g(30 + c), g(34 + c), g(38 + c), g(42 + c));
        k.op(Op::And, 8, N, t1, a, ud(0x00FF_00FF))
            .op(Op::Shr, 8, N, t2, a, ud(8))
            .op(Op::And, 8, N, t2, t2, ud(0x00FF_00FF))
            .op(Op::And, 8, N, t3, b, ud(0x00FF_00FF))
            .op(Op::Shr, 8, N, t4, b, ud(8))
            .op(Op::And, 8, N, t4, t4, ud(0x00FF_00FF))
            .op(Op::Mul, 8, N, t1, t1, uwr(1, 6))
            .op(Op::Mul, 8, N, t2, t2, uwr(1, 6))
            .op(Op::Mul, 8, N, t3, t3, uwr(1, 7))
            .op(Op::Mul, 8, N, t4, t4, uwr(1, 7))
            .op(Op::Add, 8, N, t1, t1, t3)
            .op(Op::Add, 8, N, t2, t2, t4)
            .op(Op::Shr, 8, N, t1, t1, ud(8))
            .op(Op::And, 8, N, t1, t1, ud(0x00FF_00FF))
            .op(Op::And, 8, N, t2, t2, ud(0xFF00_FF00))
            .op(Op::Or, 8, N, o, t1, t2);
    }
    k.put(eu::send(8, N, eu::SFID_HDC1, eu::null(), g(14), eu::msg_desc(2 + chans, 0, false) | eu::a64_untyped(8, chans, true), false))
        .end();
    k.0
}

/// The same sum on the processor (to check the GPU, and to compare speed).
fn blend_px(a: u32, b: u32, w: u32) -> u32 {
    let iw = 256 - w;
    let rb = ((a & 0x00FF_00FF) * w + (b & 0x00FF_00FF) * iw) >> 8 & 0x00FF_00FF;
    let ag = ((a >> 8 & 0x00FF_00FF) * w + (b >> 8 & 0x00FF_00FF) * iw) & 0xFF00_FF00;
    rb | ag
}

impl Render {
    /// Blend two pictures on the GPU (GPU addresses, byte pitches; 1 <= alpha <= 255).
    fn blend(&mut self, a: u64, pa: u32, b: u64, pb: u32, o: u64, po: u32, w: u32, h: u32, alpha: u32, timeout_us: u64) -> Result<u64, String> {
        let curbe = [a as u32, b as u32, o as u32, alpha | (256 - alpha) << 16, pa | pb << 16, po, 0, 0];
        if w % 4 == 0 && w >= 32 {
            // 32 pixels a thread (4 per lane).
            let rest = w % 32;
            let right = if rest == 0 { 8 } else { rest / 4 };
            return self.dispatch(W_KBLEND4, &curbe, w.div_ceil(32), h, right, timeout_us);
        }
        let right = if w % 8 == 0 { 8 } else { w % 8 };
        self.dispatch(W_KBLEND, &curbe, w.div_ceil(8), h, right, timeout_us)
    }
}

/// `gpu rtest [N]`: bring up the render engine. Needs a passed `gpu test` (it shares
/// the copy engine's page tables). Steps: 1 memory + global table, 2 engine
/// registers, 3 an empty run, 4 (all) a run that writes a value the CPU checks.
pub fn rtest(stop: u8) -> String {
    init();
    let mmio = MMIO.load(Ordering::Relaxed);
    let Some(p) = find().filter(|_| mmio != 0) else { return String::from("gpu: no Intel GPU") };
    let mut eng = ENGINE.lock();
    let Some(e) = eng.as_mut() else { return String::from("render: run `gpu test` first (the render engine uses its page tables)") };
    let pd = e.pd;
    let mut rg = RENDER.lock();
    let mut out = String::new();
    match rg.as_mut() {
        None => match Render::new(&p, mmio, pd) {
            Ok(r) => {
                out += &format!("set up at {:#x} (context {:#x}); ", r.hwsp_g, r.ctx_g);
                *rg = Some(r);
            }
            Err(e) => return format!("render: set-up failed: {e}"),
        },
        Some(r) => r.write_context(),
    }
    let r = rg.as_mut().unwrap();
    if stop == 1 {
        return format!("render: {out}stopped after step 1 (memory and global table only)");
    }
    if let Err(e) = r.start() {
        return format!("render: {e}");
    }
    if stop == 2 {
        return format!("render: {out}stopped after step 2 (engine registers set, nothing run)");
    }
    match r.run(&[MI_NOOP, MI_NOOP], 100_000) {
        Ok(us) => out += &format!("empty run {us} us; "),
        Err(e) => {
            let rs = r.reset();
            return format!("render: {out}FAILED on the empty run: {e}; {rs}");
        }
    }
    if stop == 3 {
        return format!("render: {out}stopped after step 3");
    }
    let want = 0x5EED_0000 | (r.seqno & 0xFFFF);
    let at = r.hwsp_g + 0x90 * 4;
    match r.run(&[MI_STORE_DATA_IMM_GGTT, at, 0, want], 100_000) {
        Ok(us) => {
            // SAFETY: our status page.
            let got = unsafe { ((r.hwsp as *const u32).add(0x90)).read_volatile() };
            if got != want {
                return format!("render: {out}store run finished but wrote {got:#x}, wanted {want:#x}");
            }
            out += &format!("store run {us} us, value ok; ");
        }
        Err(e) => {
            let rs = r.reset();
            return format!("render: {out}FAILED on the store run: {e}; {rs}");
        }
    }
    if stop == 4 {
        return format!("render: {out}PASSED: the render engine runs our commands");
    }
    // Step 5: our own program on the execution units.
    if let Err(x) = r.work_pages(e) {
        return format!("render: {out}work pages: {x}");
    }
    drop(eng);
    let k = fill_kernel();
    r.work_put(W_KERNEL, &k);
    const GROUPS: u32 = 16;
    let n = (GROUPS * 8) as usize;
    let outp = (r.work + W_OUT) as *mut u32;
    // SAFETY: our output page (n dwords fit in 4 KiB).
    unsafe { core::ptr::write_bytes(outp, 0, n) };
    let base = VA_WORK + W_OUT;
    let value = 0x4000_0000 | (r.seqno & 0xFFF) << 12;
    match r.dispatch(W_KERNEL, &[base as u32, (base >> 32) as u32, value, 0, 0, 0, 0, 0], GROUPS, 1, 8, 200_000) {
        Ok(us) => {
            // SAFETY: as above; the GPU wrote it (cached, coherent pages).
            let got: Vec<u32> = (0..n).map(|i| unsafe { outp.add(i).read_volatile() }).collect();
            let bad = (0..n).filter(|&i| got[i] != value + i as u32).count();
            if bad != 0 {
                return format!("render: {out}program run {us} us but {bad} of {n} values wrong (first: {:#x} {:#x} {:#x} {:#x}, want {value:#x}+i)", got[0], got[1], got[8], got[n - 1]);
            }
            out += &format!("program run {us} us ({GROUPS} threads), {n} values ok; ");
        }
        Err(e) => {
            let rs = r.reset();
            return format!("render: {out}FAILED on the program run: {e}; {rs}");
        }
    }
    if stop == 5 {
        return format!("render: {out}PASSED: our own GPU programs run");
    }
    // Step 6: the fade program on small pictures, checked pixel by pixel. 60 pixels
    // wide (not a multiple of 8) so the last column of threads runs only 4 lanes.
    r.work_put(W_KBLEND, &blend_kernel(1));
    r.work_put(W_KBLEND4, &blend_kernel(4));
    let (bh, pitch) = (8usize, 256usize);
    let work = r.work;
    let at = move |off: u64| (work + off) as *mut u32;
    let pa = |x: usize, y: usize| (0x10203040u32.wrapping_mul(x as u32 + 1) ^ (y as u32 * 0x01F3_A5C7)) | 0x8000_0000;
    let pb = |x: usize, y: usize| 0x7F00_FF00u32.wrapping_add((x * 0x0103_0507 + y * 0x00F0_0F0F) as u32);
    for y in 0..bh {
        for x in 0..pitch / 4 {
            // SAFETY: 8 rows of 256 bytes inside each 8 KiB test area.
            unsafe {
                at(W_BA).add(y * pitch / 4 + x).write(pa(x, y));
                at(W_BB).add(y * pitch / 4 + x).write(pb(x, y));
                at(W_BO).add(y * pitch / 4 + x).write(0x5A5A_5A5A);
            }
        }
    }
    let alpha = 77;
    let (a, b, o) = (VA_WORK + W_BA, VA_WORK + W_BB, VA_WORK + W_BO);
    // 60 wide: the 32-pixel program with a 7-lane last column; 59: the 8-pixel one.
    for bw in [60usize, 59] {
        for y in 0..bh {
            for x in 0..pitch / 4 {
                // SAFETY: as above.
                unsafe { at(W_BO).add(y * pitch / 4 + x).write(0x5A5A_5A5A) };
            }
        }
        match r.blend(a, pitch as u32, b, pitch as u32, o, pitch as u32, bw as u32, bh as u32, alpha, 200_000) {
            Ok(us) => {
                let mut bad = 0;
                let mut first = None;
                for y in 0..bh {
                    for x in 0..pitch / 4 {
                        // SAFETY: as above.
                        let got = unsafe { at(W_BO).add(y * pitch / 4 + x).read_volatile() };
                        let want = if x < bw { blend_px(pa(x, y), pb(x, y), alpha) } else { 0x5A5A_5A5A };
                        if got != want {
                            bad += 1;
                            first.get_or_insert((x, y, got, want));
                        }
                    }
                }
                if let Some((x, y, got, want)) = first {
                    return format!("render: {out}fade ({bw} wide) run {us} us but {bad} pixels wrong (first at {x},{y}: {got:#x}, want {want:#x})");
                }
                out += &format!("fade ({bw} wide) {us} us, {} pixels ok; ", bw * bh);
            }
            Err(e) => {
                let rs = r.reset();
                return format!("render: {out}FAILED on the fade run ({bw} wide): {e}; {rs}");
            }
        }
    }
    if stop == 6 {
        return format!("render: {out}PASSED: the GPU blends pictures");
    }
    // Step 7: speed. Fade two screen-sized pictures on the GPU and on the processor.
    let (sw, sh) = crate::framebuffer::with_console(|c| (c.width(), c.height())).unwrap_or((1800, 1200));
    let bytes = (sw * sh * 4) as u64;
    if r.bench == 0 || r.bench_bytes != bytes {
        let pages = (3 * bytes).div_ceil(4096);
        let Some(mem) = alloc_pages(pages) else { return format!("render: {out}no memory for the speed test") };
        let mut eng = ENGINE.lock();
        let Some(e) = eng.as_mut() else { return format!("render: {out}copy engine gone") };
        for k in 0..pages {
            if let Err(x) = e.map(VA_BENCH + k * 4096, mem + k * 4096, PTE_CACHED) {
                return format!("render: {out}speed test map: {x}");
            }
        }
        r.tlb_dirty = true;
        r.bench = mem;
        r.bench_bytes = bytes;
        let px = (3 * bytes / 4) as usize;
        // SAFETY: our new pages.
        unsafe {
            let p = mem as *mut u32;
            for i in 0..px {
                p.add(i).write((i as u32).wrapping_mul(0x9E37_79B9));
            }
        }
    }
    let (a, b, o) = (VA_BENCH, VA_BENCH + bytes, VA_BENCH + 2 * bytes);
    let pitch = (sw * 4) as u32;
    let gpu = match r.blend(a, pitch, b, pitch, o, pitch, sw as u32, sh as u32, 128, 500_000) {
        Ok(us) => us,
        Err(e) => {
            let rs = r.reset();
            return format!("render: {out}FAILED on the speed run: {e}; {rs}");
        }
    };
    // The same with the GPU asked for its top clock (as `gpu bench` does), then back.
    let m = r.mmio;
    let old = forcewake(m, || {
        let old = rd(m, 0xA008);
        wr(m, 0xA008, 54 << 23);
        old
    })
    .unwrap_or(0);
    crate::time::busy_wait_us(2000);
    let fast = r.blend(a, pitch, b, pitch, o, pitch, sw as u32, sh as u32, 128, 500_000).unwrap_or(0);
    let fast2 = r.blend(a, pitch, b, pitch, o, pitch, sw as u32, sh as u32, 128, 500_000).unwrap_or(0);
    let _ = forcewake(m, || wr(m, 0xA008, old));
    let t0 = crate::time::rdtsc();
    let n = sw * sh;
    let (pa, pb, po) = (r.bench as *const u32, (r.bench + bytes) as *const u32, (r.bench + 2 * bytes) as *mut u32);
    // SAFETY: our speed-test pages.
    unsafe {
        for i in 0..n {
            po.add(i).write(blend_px(pa.add(i).read(), pb.add(i).read(), 128));
        }
    }
    let cpu = (crate::time::rdtsc() - t0) / (crate::time::tsc_per_ms() / 1000).max(1);
    let ms = |us: u64| format!("{}.{} ms", us / 1000, us % 1000 / 100);
    format!("render: {out}full-screen fade {sw}x{sh}: GPU {} (top clock {}, again {}), processor {}", ms(gpu), ms(fast), ms(fast2), ms(cpu))
}


// ---- composing: pictures scaled and faded onto the screen (GPU layers) ----

/// The compose kernels in the work pages: 4 pixels a lane (32 a thread) for the
/// part of a row on 4-pixel bounds, 1 a lane for the ragged ends; opaque, or blended
/// with what is there.
const W_KCOMP4: u64 = 0xA000;
const W_KCOMP1: u64 = 0xA400;
const W_KCOMP1A: u64 = 0xA800;
const W_KCOMP4A: u64 = 0xB000; // the biggest (2 KiB), room up to 0xC000
/// Self-check pictures: source 64x32 (pitch 256), destination 100x50 (pitch 400).
const W_CS: u64 = 0xC000;
const W_CD: u64 = 0x4000;

/// The compose kernels are in place and passed their check.
static COMPOSE_OK: AtomicBool = AtomicBool::new(false);

/// One composing kernel: each lane takes `px` neighbouring pixels of a row of the
/// destination rect; pixel (dx, dy) comes from the source at
/// ((sx0 + dx * stepx) >> 16, (sy0 + dy * stepy) >> 16) (nearest, 16.16 steps), and
/// with `alpha` is blended with what the destination holds.
/// r1 = [src, dst (rect origin), src pitch, dst pitch, stepx, stepy, sx0, sy0]
/// r2 = [a | (256 - a) << 16]. Group x = 8 * px pixels, group y = a row.
fn compose_kernel(px: u32, alpha: bool) -> Vec<u32> {
    let uwr = |n: u32, i: u32| g(n).t(T::UW).e(i).s();
    let lp = if px == 4 { 2 } else { 0 }; // log2(px)
    let mut k = Kernel::new();
    k.mov(8, ALL, g(3).t(T::UW), v(0x7654_3210)) // lane numbers
        .op(Op::Shl, 8, ALL, g(4), g(3).t(T::UW), ud(lp)) // lane * px
        .op(Op::Shl, 1, ALL, g(5), g(0).e(1).s(), ud(3 + lp)) // group x * 8 px
        .op(Op::Add, 8, ALL, g(4), g(4), g(5).s()) // dx of each lane's first pixel
        // Source row: sy = (sy0 + y * stepy) >> 16, base + sy * pitch.
        .op(Op::Mul, 1, ALL, g(5).e(1), g(1).e(5).s(), uwr(0, 12))
        .op(Op::Add, 1, ALL, g(5).e(1), g(5).e(1).s(), g(1).e(7).s())
        .op(Op::Shr, 1, ALL, g(5).e(1), g(5).e(1).s(), ud(16))
        .op(Op::Mul, 1, ALL, g(5).e(2), g(1).e(2).s(), uwr(5, 2))
        .op(Op::Add, 1, ALL, g(5).e(2), g(5).e(2).s(), g(1).e(0).s())
        // Destination: origin + y * pitch + group x * 8 px * 4 bytes, + lane * px * 4.
        .op(Op::Mul, 1, ALL, g(5).e(3), g(1).e(3).s(), uwr(0, 12))
        .op(Op::Add, 1, ALL, g(5).e(3), g(5).e(3).s(), g(1).e(1).s())
        .op(Op::Shl, 1, ALL, g(5).e(4), g(0).e(1).s(), ud(5 + lp))
        .op(Op::Add, 1, ALL, g(5).e(3), g(5).e(3).s(), g(5).e(4).s())
        .op(Op::Shl, 8, ALL, g(6), g(3).t(T::UW), ud(lp + 2))
        .op(Op::Add, 8, N, g(14).st(2), g(6), g(5).e(3).s())
        .mov(8, N, g(14).e(1).st(2), ud(0));
    // The source pixels, gathered one per lane at a time.
    for c in 0..px {
        let to = if alpha { g(20 + c) } else { g(16 + c) };
        k.op(Op::Add, 8, N, g(7), g(4), ud(c))
            .mov(8, N, g(8).t(T::UW), g(7))
            .op(Op::Mul, 8, N, g(9), g(1).e(4).s(), g(8).t(T::UW))
            .op(Op::Add, 8, N, g(9), g(9), g(1).e(6).s())
            .op(Op::Shr, 8, N, g(9), g(9), ud(16))
            .op(Op::Shl, 8, N, g(9), g(9), ud(2))
            .op(Op::Add, 8, N, g(10).st(2), g(9), g(5).e(2).s())
            .mov(8, N, g(10).e(1).st(2), ud(0))
            .put(eu::send(8, N, eu::SFID_HDC1, to, g(10), eu::msg_desc(2, 1, false) | eu::a64_untyped(8, 1, false), false));
    }
    if alpha {
        // What is there now, then source * a + there * (256 - a), two bytes at a time.
        k.put(eu::send(8, N, eu::SFID_HDC1, g(24), g(14), eu::msg_desc(2, px, false) | eu::a64_untyped(8, px, false), false));
        for c in 0..px {
            let (a, b, o) = (g(20 + c), g(24 + c), g(16 + c));
            let (t1, t2, t3, t4) = (g(30 + c), g(34 + c), g(38 + c), g(42 + c));
            k.op(Op::And, 8, N, t1, a, ud(0x00FF_00FF))
                .op(Op::Shr, 8, N, t2, a, ud(8))
                .op(Op::And, 8, N, t2, t2, ud(0x00FF_00FF))
                .op(Op::And, 8, N, t3, b, ud(0x00FF_00FF))
                .op(Op::Shr, 8, N, t4, b, ud(8))
                .op(Op::And, 8, N, t4, t4, ud(0x00FF_00FF))
                .op(Op::Mul, 8, N, t1, t1, uwr(2, 0))
                .op(Op::Mul, 8, N, t2, t2, uwr(2, 0))
                .op(Op::Mul, 8, N, t3, t3, uwr(2, 1))
                .op(Op::Mul, 8, N, t4, t4, uwr(2, 1))
                .op(Op::Add, 8, N, t1, t1, t3)
                .op(Op::Add, 8, N, t2, t2, t4)
                .op(Op::Shr, 8, N, t1, t1, ud(8))
                .op(Op::And, 8, N, t1, t1, ud(0x00FF_00FF))
                .op(Op::And, 8, N, t2, t2, ud(0xFF00_FF00))
                .op(Op::Or, 8, N, o, t1, t2);
        }
    }
    k.put(eu::send(8, N, eu::SFID_HDC1, eu::null(), g(14), eu::msg_desc(2 + px, 0, false) | eu::a64_untyped(8, px, true), false))
        .end();
    k.0
}

/// The same on the processor, for one destination pixel (the self-check).
fn compose_px(src: &[u32], spitch: usize, there: u32, dx: u32, dy: u32, c: [u32; 8], alpha: u32) -> u32 {
    let sx = ((c[6] + dx * c[4]) >> 16) as usize;
    let sy = ((c[7] + dy * c[5]) >> 16) as usize;
    let s = src[sy * spitch / 4 + sx];
    if alpha >= 256 { s } else { blend_px(s, there, alpha) }
}

impl Render {
    /// Compose a `w` x `h` destination rect (its top left at GPU address `dst`, rows
    /// `dpitch` bytes) from the picture at `src` (rows `spitch` bytes): destination
    /// pixel (dx, dy) shows source ((sx0 + dx * stepx) >> 16, (sy0 + dy * stepy) >> 16)
    /// (16.16), blended at `alpha` / 256 over what is there (256: opaque).
    #[allow(clippy::too_many_arguments)]
    fn compose(&mut self, src: u64, spitch: u32, dst: u64, dpitch: u32, w: u32, h: u32, step: (u32, u32), start: (u32, u32), alpha: u32, timeout_us: u64) -> Result<u64, String> {
        if w == 0 || h == 0 {
            return Ok(0);
        }
        let alpha = alpha.min(256);
        let (k4, k1) = if alpha < 256 { (W_KCOMP4A, W_KCOMP1A) } else { (W_KCOMP4, W_KCOMP1) };
        let mut c = [src as u32, dst as u32, spitch, dpitch, step.0, step.1, start.0, start.1, alpha | (256 - alpha) << 16, 0, 0, 0, 0, 0, 0, 0];
        // The middle on 4-pixel bounds (of the destination address) 32 a thread; the
        // ragged ends one pixel a lane.
        let lead = ((4 - (dst / 4) % 4) % 4) as u32;
        let (lead, mid) = if w >= lead + 32 { (lead, (w - lead) / 4 * 4) } else { (w, 0) };
        let tail = w - lead - mid;
        let mut us = 0;
        let mut part = |r: &mut Render, x: u32, n: u32, kernel: u64, px: u32| -> Result<(), String> {
            if n == 0 {
                return Ok(());
            }
            c[1] = (dst + x as u64 * 4) as u32;
            c[6] = start.0 + x * step.0;
            let per = 8 * px;
            let rest = n % per;
            let right = if rest == 0 { 8 } else { rest / px };
            us += r.dispatch(kernel, &c, n.div_ceil(per), h, right, timeout_us)?;
            Ok(())
        };
        part(self, 0, lead, k1, 1)?;
        part(self, lead, mid, k4, 4)?;
        part(self, lead + mid, tail, k1, 1)?;
        Ok(us)
    }
}

/// Put the compose kernels in place and check them against the processor (a 64x32
/// picture scaled to 100x50, opaque and half blended). Needs `rtest` set-up (done here).
pub fn compose_setup() -> String {
    let r = rtest(5);
    if !r.contains("program run") || r.contains("FAILED") || r.contains("wrong") {
        return format!("compose: render engine not ready: {r}");
    }
    let mut rg = RENDER.lock();
    let Some(r) = rg.as_mut() else { return String::from("compose: no render engine") };
    for (at, px, alpha, room) in [(W_KCOMP4, 4, false, 0x400), (W_KCOMP1, 1, false, 0x400), (W_KCOMP1A, 1, true, 0x800), (W_KCOMP4A, 4, true, 0x1000)] {
        let k = compose_kernel(px, alpha);
        if k.len() * 4 > room {
            return format!("compose: kernel too big ({} bytes)", k.len() * 4);
        }
        r.work_put(at, &k);
    }
    let (sw, sh, spitch) = (64usize, 32usize, 256usize);
    let src: Vec<u32> = (0..sw * sh).map(|i| ((i as u32).wrapping_mul(2_654_435_761)) & 0x00FF_FFFF).collect();
    r.work_put(W_CS, &src);
    let (w, h, dpitch) = (100u32, 50u32, 400usize);
    let step = (((sw as u32) << 16) / w, ((sh as u32) << 16) / h);
    let mut out = String::new();
    for (alpha, x0) in [(256u32, 0u32), (128, 3)] {
        let back: Vec<u32> = (0..(dpitch / 4) * h as usize).map(|i| (i as u32).wrapping_mul(40_503) & 0x00FF_FFFF).collect();
        r.work_put(W_CD, &back);
        let dst = VA_WORK + W_CD + x0 as u64 * 4;
        let us = match r.compose(VA_WORK + W_CS, spitch as u32, dst, dpitch as u32, w - x0, h, step, (0, 0), alpha, 200_000) {
            Ok(us) => us,
            Err(e) => {
                let rs = r.reset();
                return format!("compose: FAILED to run: {e}; {rs}");
            }
        };
        let got = (r.work + W_CD) as *const u32;
        let c = [0, 0, spitch as u32, dpitch as u32, step.0, step.1, 0, 0];
        let mut bad = 0;
        let mut first = String::new();
        for y in 0..h {
            for x in 0..(w - x0) {
                let i = (y as usize) * dpitch / 4 + (x0 + x) as usize;
                let want = compose_px(&src, spitch, back[i], x, y, c, alpha);
                // SAFETY: our work pages (the GPU wrote them; cached, coherent).
                let g = unsafe { got.add(i).read_volatile() };
                if g != want {
                    if bad == 0 {
                        first = format!(" (first at {x},{y}: {g:#x} want {want:#x})");
                    }
                    bad += 1;
                }
            }
        }
        if bad != 0 {
            return format!("compose: {bad} pixels wrong with alpha {alpha}{first}");
        }
        out += &format!("alpha {alpha} ok {us} us; ");
    }
    COMPOSE_OK.store(true, Ordering::Release);
    format!("compose: PASSED ({out}scaled 64x32 to 100x50)")
}

/// The compose kernels can be used (set up and checked).
/// Load our own context on the render engine (an empty run), so a program's context
/// whose page tables are about to go is no longer the one the engine holds (i915's
/// switch to its kernel context before letting a context's memory go). False if the
/// compositor's context isn't set up or didn't run.
pub(super) fn switch_to_ours() -> bool {
    let mut rg = RENDER.lock();
    let Some(r) = rg.as_mut() else { return false };
    r.run(&[MI_NOOP, MI_NOOP], 100_000).is_ok()
}

pub fn compose_ok() -> bool {
    COMPOSE_OK.load(Ordering::Acquire)
}

/// Compose for the frame clock (see `Render::compose`). False if the GPU failed
/// (composing is off from then on).
#[allow(clippy::too_many_arguments)]
pub(super) fn compose_gently(src: u64, spitch: u32, dst: u64, dpitch: u32, w: u32, h: u32, step: (u32, u32), start: (u32, u32), alpha: u32) -> bool {
    GENTLE.store(true, Ordering::Relaxed);
    let ok = compose_to(src, spitch, dst, dpitch, w, h, step, start, alpha);
    GENTLE.store(false, Ordering::Relaxed);
    ok
}

/// While set, waiting for the render engine sleeps after a short spin (a program's
/// picture: the processor is free for other work meanwhile).
static GENTLE: AtomicBool = AtomicBool::new(false);

/// `compose_to`, waiting without holding the processor (a program's picture).
#[allow(clippy::too_many_arguments)]
pub(super) fn compose_to(src: u64, spitch: u32, dst: u64, dpitch: u32, w: u32, h: u32, step: (u32, u32), start: (u32, u32), alpha: u32) -> bool {
    let mut rg = RENDER.lock();
    let Some(r) = rg.as_mut().filter(|_| compose_ok()) else { return false };
    match r.compose(src, spitch, dst, dpitch, w, h, step, start, alpha, 100_000) {
        Ok(_) => true,
        Err(e) => {
            let rs = r.reset();
            COMPOSE_OK.store(false, Ordering::Release);
            record_failure(&format!("compose: {e}; {rs}"));
            false
        }
    }
}
