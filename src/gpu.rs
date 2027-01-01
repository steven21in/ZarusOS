//! The Surface Go's GPU: Intel HD Graphics 615 (Gen9.5, "Kaby Lake" GT2) inside the
//! Pentium Gold 4415Y. Stage 1 uses its blitter (the copy engine, "BCS") to move the
//! big rectangles of the screen picture from the back buffer onto the screen, instead
//! of the processor copying every pixel.
//!
//! Software drawing stays the fallback: no Intel GPU (QEMU), a failed self-test, or a
//! GPU that stops answering all send the work back to the processor, and `gpu off`
//! does it by hand.
//!
//! How it works: the engine runs "execlists" (the only submission mode Gen9 really
//! supports). We give it one context: a page of registers (where our command ring is,
//! and the GPU page tables), a 16 KiB ring of commands, and a status page the GPU
//! writes a sequence number to when it is done. Blitter commands address memory through
//! a small per-context GPU page table (PPGTT, 4 GiB "legacy" layout) in which we map
//! the screen and the back buffer; the ring, context and status page live in the global
//! GPU table (GGTT) the firmware set up, in a few slots at its top that it doesn't use.
//!
//! Register offsets and command encodings: Intel's public Kaby Lake Programmer's
//! Reference Manuals, with the Linux i915 driver (MIT licence) as a cross-check. The
//! context register list (GEN9_XCS_REGS) follows i915's gen9_xcs_offsets; see NOTICE.
//!
//! Lock order: console -> FRAMES -> ENGINE -> RENDER -> ctx's SCHED (the render
//! engine's scheduler, gpu_ctx.rs; innermost, never held across a sleep).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use spin::Mutex;

#[path = "gpu_eu.rs"]
mod eu;
#[path = "gpu_render.rs"]
mod render;
#[path = "gpu_layers.rs"]
pub mod layers;
#[path = "gpu_progpic.rs"]
pub mod progpic;
#[path = "gpu_uses.rs"]
pub mod uses;
#[path = "gpu_vm.rs"]
pub mod vm;
#[path = "gpu_drm.rs"]
pub mod drm;
pub use render::ctx;
pub use render::{compose_ok, compose_setup, frost, frost_bench, frost_ok, frost_setup, frost_times, rtest, FROST_TOP_CLOCK, L3_CACHED};

// ---- Registers (offsets in BAR 0) ----

/// Blitter engine register block.
const BCS: u64 = 0x22000;
const RING_TAIL: u64 = 0x30;
const RING_HEAD: u64 = 0x34;
const RING_START: u64 = 0x38;
const RING_CTL: u64 = 0x3C;
const RING_IPEHR: u64 = 0x68;
const RING_INSTDONE: u64 = 0x6C;
const RING_ACTHD: u64 = 0x74;
const RING_HWS_PGA: u64 = 0x80;
const RING_HWSTAM: u64 = 0x98;
const RING_MI_MODE: u64 = 0x9C;
const RING_IMR: u64 = 0xA8;
const RING_EIR: u64 = 0xB0;
const RING_ESR: u64 = 0xB8;
const RING_RESET_CTL: u64 = 0xD0;
const RING_ELSP: u64 = 0x230;
const RING_EXECLIST_STATUS: u64 = 0x234;
const RING_MODE: u64 = 0x29C;
const RING_CSB_PTR: u64 = 0x3A0;
const GFX_RUN_LIST_ENABLE: u32 = 1 << 15;
const STOP_RING: u32 = 1 << 8;

/// Forcewake: keeps the GT (graphics core) power well up while we touch its registers.
const FORCEWAKE_GT: u64 = 0xA188;
const FORCEWAKE_ACK_GT: u64 = 0x13_0044;
const FORCEWAKE_RENDER: u64 = 0xA278;
const FORCEWAKE_ACK_RENDER: u64 = 0xD84;
/// GPU-side page attribute table (8 cache types the page table entries pick from).
const PPAT_LO: u64 = 0x40E0;
const PPAT_HI: u64 = 0x40E4;
/// Write 1 to make the GPU drop cached global page table entries.
const GFX_FLSH_CNTL: u64 = 0x10_1008;
const GDRST: u64 = 0x941C;
const GRDOM_BLT: u32 = 1 << 3;

/// Display: pipe A primary plane, and the cursor/plane buffer split (read for `gpu info`).
const PLANE_CTL_A: u64 = 0x70180;
const PLANE_STRIDE_A: u64 = 0x70188;
const PLANE_SIZE_A: u64 = 0x70190;
const PLANE_SURF_A: u64 = 0x7019C;
const PLANE_BUF_CFG_A: u64 = 0x7027C;
const CUR_CTL_A: u64 = 0x70080;
const CUR_BUF_CFG_A: u64 = 0x7017C;

// ---- Commands ----

const MI_NOOP: u32 = 0;
const fn mi(op: u32, len: u32) -> u32 {
    op << 23 | len
}
const MI_FLUSH_DW: u32 = mi(0x26, 2); // 4 dwords with a 64-bit address
const FLUSH_STOREDW: u32 = 1 << 14;
const FLUSH_INVALIDATE_TLB: u32 = 1 << 18;
const FLUSH_ADDR_GGTT: u32 = 1 << 2;
const XY_COLOR_BLT: u32 = 2 << 29 | 0x50 << 22 | 3 << 20 | (7 - 2);
const XY_SRC_COPY_BLT: u32 = 2 << 29 | 0x53 << 22 | 3 << 20 | (10 - 2);
const BLT_32BPP: u32 = 3 << 24;
const ROP_COPY: u32 = 0xCC << 16;
const ROP_FILL: u32 = 0xF0 << 16;

// ---- Our memory layout ----

/// Pages we put into the global GPU table, counted back from its top.
const HWSP_PAGES: u64 = 1;
const RING_PAGES: u64 = 4;
const CTX_PAGES: u64 = 4;
const OUR_GGTT_PAGES: u64 = 16;
const RING_BYTES: u32 = (RING_PAGES * 4096) as u32;
/// Dword in the status page our sequence number lands in.
const SEQ_DW: usize = 0x100 / 4;

/// GPU addresses (in our PPGTT).
const VA_TEST: u64 = 0x0010_0000;
const VA_SCREEN: u64 = 0x1000_0000;
const VA_BACK: u64 = 0x2000_0000;
const TEST_W: usize = 256;
const TEST_H: usize = 256;

/// Page table entry bits: present, writable; cache type by PPAT index (bit 7, 4, 3).
const PTE_RW: u64 = 0b11;
const PTE_UNCACHED: u64 = 1 << 3 | 1 << 4; // PPAT 3: uncached (the display doesn't snoop)
const PTE_CACHED: u64 = 1 << 7; // PPAT 4: write-back in the LLC (coherent with the CPU)

/// Context image: page 1 holds the register state; slots (dword index of the value).
const CTX_CONTROL: usize = 0x03;
const CTX_RING_HEAD: usize = 0x05;
const CTX_RING_TAIL: usize = 0x07;
const CTX_RING_START: usize = 0x09;
const CTX_RING_CTL: usize = 0x0B;
const CTX_PDP: [(usize, usize); 4] = [(0x33, 0x31), (0x2F, 0x2D), (0x2B, 0x29), (0x27, 0x25)]; // (low, high)
const CTX_MI_MODE: usize = 0x55;

/// The blitter's context register list on Gen9 (which registers the context image
/// loads, in order): groups of (skip dwords, registers). From i915's gen9_xcs_offsets
/// (MIT licence, Copyright Intel Corporation).
const GEN9_XCS_REGS: &[(usize, &[u16])] = &[
    (1, &[0x244, 0x034, 0x030, 0x038, 0x03C, 0x168, 0x140, 0x110, 0x11C, 0x114, 0x118, 0x1C0, 0x1C4, 0x1C8]),
    (3, &[0x3A8, 0x28C, 0x288, 0x284, 0x280, 0x27C, 0x278, 0x274, 0x270]),
    (13, &[0x200]),
    (
        13,
        &[
            0x028, 0x09C, 0x0C0, 0x178, 0x17C, 0x358, 0x170, 0x150, 0x154, 0x158, 0x41C, 0x600, 0x604, 0x608, 0x60C, 0x610,
            0x614, 0x618, 0x61C, 0x620, 0x624, 0x628, 0x62C, 0x630, 0x634, 0x638, 0x63C, 0x640, 0x644, 0x648, 0x64C, 0x650,
            0x654, 0x658, 0x65C, 0x660, 0x664, 0x668, 0x66C, 0x670, 0x674, 0x678, 0x67C, 0x068,
        ],
    ),
];

// ---- State ----

/// GPU registers (BAR 0), 0 = no Intel GPU found.
static MMIO: AtomicU64 = AtomicU64::new(0);
/// Copy the screen with the GPU (`gpu on`); only after a passed self-test.
static ENABLED: AtomicBool = AtomicBool::new(false);
/// The fast copy command passed the self-test (it has stricter alignment rules).
/// The copy engine changed the shared page tables (the render engine flushes its TLB).
static PT_CHANGED: AtomicBool = AtomicBool::new(false);
static FAST_OK: AtomicBool = AtomicBool::new(false);
/// Smallest rectangle (pixels) worth sending to the GPU.
static MIN_PIXELS: AtomicU32 = AtomicU32::new(160 * 160);
static STATS: Mutex<Stats> = Mutex::new(Stats { gpu_rects: 0, gpu_pixels: 0, gpu_us: 0, failures: 0 });
static ENGINE: Mutex<Option<Engine>> = Mutex::new(None);
static LAST_ERROR: Mutex<String> = Mutex::new(String::new());

struct Stats {
    gpu_rects: u64,
    gpu_pixels: u64,
    gpu_us: u64,
    failures: u64,
}

struct Engine {
    mmio: u64,
    /// Where we put our pages in the global GPU table (GPU addresses).
    hwsp_g: u32,
    ring_g: u32,
    ctx_g: u32,
    hwsp: u64,
    ring: u64,
    ctx: u64,
    /// Page directories for the four 1 GiB quarters of our PPGTT.
    pd: [u64; 4],
    tail: u32,
    seqno: u32,
    first: bool,
    tlb_dirty: bool,
    /// Screen and back buffer as mapped: (row length in bytes, width, height).
    pitch: u32,
    width: u32,
    height: u32,
    test_buf: u64,
    /// Back buffer start within its first page.
    back_off: u64,
    /// Physical pages of the screen, for re-mapping with another cache type.
    screen_pages: Vec<u64>,
    mapped: bool,
}

fn rd(mmio: u64, off: u64) -> u32 {
    // SAFETY: inside the GPU's register BAR, mapped uncached by pci::Device::bar.
    let note = crate::blackbox::about_to(crate::blackbox::Kind::Read, off, 0);
    let v = unsafe { ((mmio + off) as *const u32).read_volatile() };
    crate::blackbox::done(note, v);
    v
}

fn wr(mmio: u64, off: u64, v: u32) {
    // SAFETY: as above.
    let note = crate::blackbox::about_to(crate::blackbox::Kind::Write, off, v);
    unsafe { ((mmio + off) as *mut u32).write_volatile(v) };
    crate::blackbox::done(note, v);
}

const fn masked_on(bits: u32) -> u32 {
    bits << 16 | bits
}
const fn masked_off(bits: u32) -> u32 {
    bits << 16
}

fn wait_for(mmio: u64, off: u64, mask: u32, want: u32, us: u64) -> bool {
    let end = crate::time::uptime_ms() * 1000 + us;
    loop {
        if rd(mmio, off) & mask == want {
            return true;
        }
        if crate::time::uptime_ms() * 1000 > end {
            return false;
        }
        crate::time::busy_wait_us(5);
    }
}

/// Hold the GT (and render) power wells awake while `f` touches engine registers.
/// How many callers hold the GT and render power wells awake (forcewake). The
/// compositor's clock, the copy engine, the render scheduler and the 3D device all
/// touch engine registers, often at once on different processors: each "awake" must
/// last until the last of them is done, as i915 counts it (intel_uncore fw_domains
/// wake_count). Before, one caller's release put the wells to sleep under another's
/// register writes.
static FW_USERS: Mutex<u32> = Mutex::new(0);

fn forcewake<R>(mmio: u64, f: impl FnOnce() -> R) -> Result<R, String> {
    {
        // Interrupts off while held: a holder switched out would leave the others
        // spinning (and the wait for the acknowledgement is short).
        let woke = x86_64::instructions::interrupts::without_interrupts(|| {
            let mut n = FW_USERS.lock();
            if *n == 0 {
                wr(mmio, FORCEWAKE_GT, masked_on(1));
                wr(mmio, FORCEWAKE_RENDER, masked_on(1));
                let ok = wait_for(mmio, FORCEWAKE_ACK_GT, 1, 1, 50_000) && wait_for(mmio, FORCEWAKE_ACK_RENDER, 1, 1, 50_000);
                if !ok {
                    let e = format!("forcewake not acknowledged (gt {:#x}, render {:#x})", rd(mmio, FORCEWAKE_ACK_GT), rd(mmio, FORCEWAKE_ACK_RENDER));
                    wr(mmio, FORCEWAKE_GT, masked_off(1));
                    wr(mmio, FORCEWAKE_RENDER, masked_off(1));
                    return Err(e);
                }
            }
            *n += 1;
            Ok(())
        });
        woke?;
    }
    let r = f();
    x86_64::instructions::interrupts::without_interrupts(|| {
        let mut n = FW_USERS.lock();
        *n = n.saturating_sub(1);
        if *n == 0 {
            wr(mmio, FORCEWAKE_GT, masked_off(1));
            wr(mmio, FORCEWAKE_RENDER, masked_off(1));
        }
    });
    Ok(r)
}

struct Pci {
    dev: crate::pci::Device,
}

fn find() -> Option<Pci> {
    let dev = crate::pci::scan().into_iter().find(|d| d.vendor == 0x8086 && d.class == 0x03 && d.bus == 0 && d.dev == 2)?;
    Some(Pci { dev })
}

/// Look for the GPU and map its registers (first `gpu` command). Nothing is switched on.
fn init() {
    if MMIO.load(Ordering::Relaxed) != 0 {
        return;
    }
    let Some(p) = find() else { return };
    // Read the address only: sizing the BAR again (as pci::Device::bar does) switches the
    // GPU's memory decoding off for a moment while power.rs may be using its registers.
    // power.rs has already mapped it.
    let low = p.dev.read(0x10);
    let bar = (low & !0xF) as u64 | if (low >> 1) & 3 == 2 { (p.dev.read(0x14) as u64) << 32 } else { 0 };
    if bar != 0 {
        crate::memory::paging::map_mmio(bar, 16 << 20);
        MMIO.store(bar, Ordering::Relaxed);
    }
}

#[allow(dead_code)]
pub fn present_name() -> &'static str {
    if MMIO.load(Ordering::Relaxed) == 0 { "none (software drawing)" } else if ENABLED.load(Ordering::Relaxed) { "Intel HD 615, copy engine on" } else { "Intel HD 615, software drawing" }
}

/// Global GPU table (GGTT): where its entries are (BAR 0 + 8 MiB) and how many.
fn ggtt(p: &Pci, mmio: u64) -> (*mut u64, u64) {
    let gmch = p.dev.read(0x50) & 0xFFFF;
    let ggms = (gmch >> 6) & 3;
    let bytes = if ggms == 0 { 0 } else { 1u64 << (20 + ggms) };
    ((mmio + (8 << 20)) as *mut u64, bytes / 8)
}

fn gtt_read(gtt: *mut u64, i: u64) -> u64 {
    // SAFETY: i is below the entry count read from the GMCH control register.
    unsafe { gtt.add(i as usize).read_volatile() }
}

/// `gpu info`: what the firmware left us (read only).
pub fn info() -> String {
    init();
    let Some(p) = find() else { return String::from("gpu: no Intel GPU (software drawing)") };
    let mmio = MMIO.load(Ordering::Relaxed);
    if mmio == 0 {
        return String::from("gpu: found but registers not mapped");
    }
    let d = &p.dev;
    let rev = d.read(0x08) & 0xFF;
    let bar2 = (d.read(0x18) & !0xF) as u64 | (d.read(0x1C) as u64) << 32;
    let gmch = d.read(0x50) & 0xFFFF;
    let bdsm = d.read(0x5C) & !0xFFFFF;
    let (gtt, entries) = ggtt(&p, mmio);
    let fb = crate::framebuffer::with_console(|c| c.gpu_surfaces()).flatten();
    let mut s = format!(
        "gpu: {:04x}:{:04x} rev {:#x}; registers {:#x}, aperture {:#x}; GMCH {:#06x} (global table {} entries = {} MiB of GPU space), stolen memory at {:#x}",
        d.vendor, d.device, rev, mmio, bar2, gmch, entries, entries * 4096 >> 20, bdsm
    );
    let surf = rd(mmio, PLANE_SURF_A);
    s += &format!(
        "\nplane A: ctl {:#010x} stride {:#x} size {:#x} surface {:#x}; buffer {:#x}; cursor ctl {:#x} buffer {:#x}",
        rd(mmio, PLANE_CTL_A), rd(mmio, PLANE_STRIDE_A), rd(mmio, PLANE_SIZE_A), surf, rd(mmio, PLANE_BUF_CFG_A), rd(mmio, CUR_CTL_A), rd(mmio, CUR_BUF_CFG_A)
    );
    if let Some((_, _, fbase, stride, w, h)) = fb {
        s += &format!("\nscreen: {}x{} row {} px at {:#x}", w, h, stride, fbase);
        if fbase >= bar2 && entries > 0 {
            let i = (fbase - bar2) / 4096;
            s += &format!(" = aperture + {:#x}, table entry {:#x}", fbase - bar2, gtt_read(gtt, i));
        }
    }
    if entries > 0 {
        let i = (surf as u64 & !0xFFF) / 4096;
        if i < entries {
            s += &format!("\nsurface entry {:#x}: {:#x}", i, gtt_read(gtt, i));
        }
        let top = entries - OUR_GGTT_PAGES;
        s += &format!("\nour slots {:#x}..: {:#x} {:#x} {:#x}; last {:#x}", top, gtt_read(gtt, top), gtt_read(gtt, top + 1), gtt_read(gtt, top + 8), gtt_read(gtt, entries - 1));
    }
    match forcewake(mmio, || {
        format!(
            "\nblitter: mode {:#x} mi_mode {:#x} head {:#x} tail {:#x} start {:#x} ctl {:#x} hws {:#x} execlist {:#x} csb {:#x}; PPAT {:#010x}{:08x}",
            rd(mmio, BCS + RING_MODE),
            rd(mmio, BCS + RING_MI_MODE),
            rd(mmio, BCS + RING_HEAD),
            rd(mmio, BCS + RING_TAIL),
            rd(mmio, BCS + RING_START),
            rd(mmio, BCS + RING_CTL),
            rd(mmio, BCS + RING_HWS_PGA),
            rd(mmio, BCS + RING_EXECLIST_STATUS),
            rd(mmio, BCS + RING_CSB_PTR),
            rd(mmio, PPAT_HI),
            rd(mmio, PPAT_LO),
        )
    }) {
        Ok(t) => s += &t,
        Err(e) => s += &format!("\nblitter: {e}"),
    }
    let st = STATS.lock();
    s += &format!(
        "\nscreen copies: {}; GPU did {} rectangles, {} Mpixels in {} ms; {} failures; min size {} px",
        if ENABLED.load(Ordering::Relaxed) { "GPU" } else { "processor" },
        st.gpu_rects,
        st.gpu_pixels / 1_000_000,
        st.gpu_us / 1000,
        st.failures,
        MIN_PIXELS.load(Ordering::Relaxed)
    );
    let e = LAST_ERROR.lock();
    if !e.is_empty() {
        s += &format!("\nlast error: {e}");
    }
    s
}

fn alloc_pages(n: u64) -> Option<u64> {
    crate::memory::frames::alloc_contiguous(n, u64::MAX)
}

impl Engine {
    fn new(p: &Pci, mmio: u64) -> Result<Engine, String> {
        let (gtt, entries) = ggtt(p, mmio);
        if entries < 4096 {
            return Err(format!("global GPU table too small ({entries} entries)"));
        }
        let top = entries - OUR_GGTT_PAGES;
        // Only take the slots if the firmware left them unused. On the Surface they hold
        // uninitialised garbage; a real entry is the present bit, a page address below
        // 64 GiB and nothing else (bits 1..11 clear), and not the same scratch page as
        // the slot below.
        let below = gtt_read(gtt, top - 1);
        let real = |v: u64| v & 1 != 0 && v & 0xFFE == 0 && v >> 36 == 0;
        // Our own entries from before a warm restart (the table survives it): status
        // page, 4 ring pages in a row, 4 context pages in a row.
        let run = |a: u64, n: u64| (1..n).all(|k| gtt_read(gtt, a + k) == gtt_read(gtt, a) + k * 4096);
        let ours = real(gtt_read(gtt, top)) && real(gtt_read(gtt, top + 1)) && run(top + 1, RING_PAGES) && real(gtt_read(gtt, top + 1 + RING_PAGES)) && run(top + 1 + RING_PAGES, CTX_PAGES);
        if !ours && (top..entries).any(|i| {
            let v = gtt_read(gtt, i);
            real(v) && v != below
        }) {
            return Err(format!("the top of the global GPU table is in use (entry {:#x} = {:#x}); not touching it", top, gtt_read(gtt, top)));
        }
        let hwsp = alloc_pages(HWSP_PAGES).ok_or("out of memory")?;
        let ring = alloc_pages(RING_PAGES).ok_or("out of memory")?;
        let ctx = alloc_pages(CTX_PAGES).ok_or("out of memory")?;
        let mut pd = [0u64; 4];
        for d in pd.iter_mut() {
            *d = crate::memory::frames::alloc_frame().ok_or("out of memory")?;
        }
        let test_buf = alloc_pages((2 * TEST_W * TEST_H * 4 / 4096) as u64).ok_or("out of memory")?;
        // Our pages into the top of the global table.
        let mut slot = top;
        let mut put = |phys: u64, pages: u64| -> u32 {
            let g = slot * 4096;
            for k in 0..pages {
                // SAFETY: slot is below `entries`; the firmware uses none of the top slots
                // (`gpu info` shows them).
                unsafe { gtt.add((slot + k) as usize).write_volatile((phys + k * 4096) | 1) };
            }
            slot += pages;
            g as u32
        };
        let hwsp_g = put(hwsp, HWSP_PAGES);
        let ring_g = put(ring, RING_PAGES);
        let ctx_g = put(ctx, CTX_PAGES);
        wr(mmio, GFX_FLSH_CNTL, 1);
        let _ = rd(mmio, GFX_FLSH_CNTL);
        let mut e = Engine { mmio, hwsp_g, ring_g, ctx_g, hwsp, ring, ctx, pd, tail: 0, seqno: 0, first: true, tlb_dirty: true, pitch: 0, width: 0, height: 0, test_buf, back_off: 0, screen_pages: Vec::new(), mapped: false };
        // Test buffers: two 256x256 pictures, cached.
        let pages = (2 * TEST_W * TEST_H * 4 / 4096) as u64;
        for k in 0..pages {
            e.map(VA_TEST + k * 4096, test_buf + k * 4096, PTE_CACHED)?;
        }
        e.write_context();
        Ok(e)
    }

    /// One 4 KiB page into our PPGTT.
    fn map(&mut self, va: u64, phys: u64, cache: u64) -> Result<(), String> {
        let pd = self.pd[(va >> 30) as usize & 3] as *mut u64;
        let pde = (va >> 21) as usize & 511;
        // SAFETY: pd and page tables are our own zeroed, identity-mapped frames.
        unsafe {
            let mut e = pd.add(pde).read_volatile();
            if e & 1 == 0 {
                let pt = crate::memory::frames::alloc_frame().ok_or("out of memory")?;
                e = pt | PTE_RW;
                pd.add(pde).write_volatile(e);
            }
            let pt = (e & 0x7F_FFFF_F000) as *mut u64;
            pt.add((va >> 12) as usize & 511).write_volatile(phys | PTE_RW | cache);
        }
        self.tlb_dirty = true;
        PT_CHANGED.store(true, Ordering::Release);
        Ok(())
    }

    fn regs(&self) -> *mut u32 {
        (self.ctx + 4096) as *mut u32
    }

    /// The context's register page, as for its first run (nothing to restore yet).
    fn write_context(&mut self) {
        let r = self.regs();
        // SAFETY: page 1 of our context, identity mapped.
        unsafe {
            core::ptr::write_bytes(self.ctx as *mut u8, 0, (CTX_PAGES * 4096) as usize);
            let mut i = 0usize;
            for (skip, list) in GEN9_XCS_REGS {
                i += skip;
                // MI_LOAD_REGISTER_IMM, posted, with n (register, value) pairs.
                r.add(i).write(mi(0x22, 2 * list.len() as u32 - 1) | 1 << 12);
                i += 1;
                for reg in list.iter() {
                    r.add(i).write((BCS + *reg as u64) as u32);
                    i += 2;
                }
            }
            r.add(CTX_CONTROL).write(masked_on(1 << 3) | masked_on(1) | masked_off(1 << 2 | 1 << 1));
            r.add(CTX_RING_HEAD).write(0);
            r.add(CTX_RING_TAIL).write(0);
            r.add(CTX_RING_START).write(self.ring_g);
            r.add(CTX_RING_CTL).write((RING_BYTES - 4096) & 0x1F_F000 | 1);
            for (k, (lo, hi)) in CTX_PDP.iter().enumerate() {
                r.add(*lo).write(self.pd[k] as u32);
                r.add(*hi).write((self.pd[k] >> 32) as u32);
            }
            r.add(CTX_MI_MODE).write(masked_off(STOP_RING));
        }
        self.tail = 0;
        self.first = true;
    }

    /// Switch the blitter to execlists, point it at our status page.
    fn start(&mut self) -> Result<(), String> {
        let m = self.mmio;
        forcewake(m, || {
            // GPU page attribute table, as i915 sets it on Gen9: 0 WB/LLC, 1 WC, 2 WB/eLLC,
            // 3 uncached, 4..7 WB/LLC+eLLC with ages 0..3.
            let pat: u64 = 0x07 | 0x09 << 8 | 0x03 << 16 | 0x00 << 24 | 0x0B << 32 | 0x1B << 40 | 0x2B << 48 | 0x3B << 56;
            wr(m, PPAT_LO, pat as u32);
            wr(m, PPAT_HI, (pat >> 32) as u32);
            wr(m, BCS + RING_HWSTAM, !0);
            wr(m, BCS + RING_IMR, !0);
            wr(m, BCS + RING_MODE, masked_on(GFX_RUN_LIST_ENABLE));
            wr(m, BCS + RING_MI_MODE, masked_off(STOP_RING));
            wr(m, BCS + RING_HWS_PGA, self.hwsp_g);
            let _ = rd(m, BCS + RING_HWS_PGA);
        })
    }

    fn seq_done(&self) -> u32 {
        // SAFETY: our status page; the GPU writes it.
        unsafe { ((self.hwsp as *const u32).add(SEQ_DW)).read_volatile() }
    }

    /// Run `cmds` and wait (up to `timeout_us`) until the GPU has finished them.
    fn run(&mut self, cmds: &[u32], timeout_us: u64) -> Result<(), String> {
        self.seqno = self.seqno.wrapping_add(1);
        let mut all: Vec<u32> = Vec::with_capacity(cmds.len() + 12);
        if self.tlb_dirty {
            all.extend_from_slice(&[MI_FLUSH_DW | FLUSH_INVALIDATE_TLB, 0, 0, 0]);
            self.tlb_dirty = false;
        }
        all.extend_from_slice(cmds);
        all.extend_from_slice(&[MI_FLUSH_DW | FLUSH_STOREDW, (self.hwsp_g + SEQ_DW as u32 * 4) | FLUSH_ADDR_GGTT, 0, self.seqno]);
        if all.len() % 2 == 1 {
            all.push(MI_NOOP);
        }
        let bytes = all.len() as u32 * 4;
        if bytes > RING_BYTES / 2 {
            return Err(String::from("command list too long"));
        }
        // The ring is empty (we always wait), so wrap early instead of splitting.
        if self.tail + bytes > RING_BYTES {
            // SAFETY: inside our ring.
            unsafe { core::ptr::write_bytes((self.ring + self.tail as u64) as *mut u8, 0, (RING_BYTES - self.tail) as usize) };
            self.tail = 0;
            // The context's head must follow; it was saved at the old tail.
            // SAFETY: our context page.
            unsafe { self.regs().add(CTX_RING_HEAD).write(0) };
        }
        let r = self.regs();
        // SAFETY: inside our ring and context page.
        unsafe {
            core::ptr::copy_nonoverlapping(all.as_ptr(), (self.ring + self.tail as u64) as *mut u32, all.len());
            self.tail = (self.tail + bytes) % RING_BYTES;
            r.add(CTX_RING_TAIL).write(self.tail);
            if !self.first {
                // Later runs restore what the GPU saved; only keep it from skipping that.
                r.add(CTX_CONTROL).write(masked_on(1 << 3) | masked_off(1 | 1 << 2 | 1 << 1));
            }
        }
        core::sync::atomic::fence(Ordering::SeqCst);
        // SAFETY: drain write-combining buffers (screen writes) before the GPU reads.
        unsafe { core::arch::x86_64::_mm_sfence() };
        let desc: u64 = self.ctx_g as u64 | 1 << 8 | 1 << 3 | 1 | 1u64 << 32;
        let m = self.mmio;
        forcewake(m, || {
            wr(m, BCS + RING_ELSP, 0);
            wr(m, BCS + RING_ELSP, 0);
            wr(m, BCS + RING_ELSP, (desc >> 32) as u32);
            wr(m, BCS + RING_ELSP, desc as u32);
        })?;
        self.first = false;
        let t0 = crate::time::rdtsc();
        let per_us = (crate::time::tsc_per_ms() / 1000).max(1);
        loop {
            if self.seq_done() == self.seqno {
                return Ok(());
            }
            if (crate::time::rdtsc() - t0) / per_us > timeout_us {
                return Err(self.hang_report());
            }
            core::hint::spin_loop();
        }
    }

    fn hang_report(&self) -> String {
        let m = self.mmio;
        let seq = self.seq_done();
        forcewake(m, || {
            format!(
                "GPU did not finish (seq {} want {}): head {:#x} tail {:#x} acthd {:#x} ctl {:#x} start {:#x} execlist {:#x} {:#x} csb {:#x} ipehr {:#x} instdone {:#x} eir {:#x} esr {:#x} mode {:#x}",
                seq,
                self.seqno,
                rd(m, BCS + RING_HEAD),
                rd(m, BCS + RING_TAIL),
                rd(m, BCS + RING_ACTHD),
                rd(m, BCS + RING_CTL),
                rd(m, BCS + RING_START),
                rd(m, BCS + RING_EXECLIST_STATUS),
                rd(m, BCS + RING_EXECLIST_STATUS + 4),
                rd(m, BCS + RING_CSB_PTR),
                rd(m, BCS + RING_IPEHR),
                rd(m, BCS + RING_INSTDONE),
                rd(m, BCS + RING_EIR),
                rd(m, BCS + RING_ESR),
                rd(m, BCS + RING_MODE),
            )
        })
        .unwrap_or_else(|e| format!("GPU did not finish (seq {seq} want {}); {e}", self.seqno))
    }

    /// Reset the blitter after a hang (it forgets our context; `gpu test` starts again).
    fn reset(&mut self) -> String {
        let m = self.mmio;
        let r = forcewake(m, || {
            wr(m, BCS + RING_RESET_CTL, masked_on(1));
            let ready = wait_for(m, BCS + RING_RESET_CTL, 2, 2, 20_000);
            wr(m, GDRST, GRDOM_BLT);
            let done = wait_for(m, GDRST, GRDOM_BLT, 0, 50_000);
            wr(m, BCS + RING_RESET_CTL, masked_off(1));
            format!("blitter reset: ready {ready}, done {done}")
        });
        self.write_context();
        r.unwrap_or_else(|e| e)
    }

    /// Map the screen (uncached: the display reads memory directly) and the back buffer.
    fn map_screen(&mut self, back: u64, back_row: usize, screen: u64, row: usize, w: usize, h: usize, aperture: u64, gtt: *mut u64, entries: u64) -> Result<(), String> {
        let bytes = (row * h * 4) as u64;
        self.screen_pages.clear();
        for off in (0..bytes).step_by(4096) {
            // The screen as the firmware gave it is in the aperture: its global table
            // entry has the physical page.
            let phys = if screen >= aperture && (screen - aperture) / 4096 < entries {
                gtt_read(gtt, (screen + off - aperture) / 4096) & 0x7F_FFFF_F000
            } else {
                screen + off
            };
            if phys == 0 {
                return Err(format!("screen page {off:#x} has no memory behind it"));
            }
            self.map(VA_SCREEN + off, phys, PTE_UNCACHED)?;
            self.screen_pages.push(phys);
        }
        let bbytes = (back_row * h * 4) as u64;
        let start = back & !0xFFF;
        for off in (0..(back + bbytes - start)).step_by(4096) {
            let phys = crate::memory::paging::translate(start + off).ok_or("back buffer page not mapped")?;
            self.map(VA_BACK + off, phys & !0xFFF, PTE_CACHED)?;
        }
        self.pitch = (row * 4) as u32;
        self.width = w as u32;
        self.height = h as u32;
        self.back_off = back - start;
        self.mapped = true;
        Ok(())
    }

    fn copy_cmd(&self, src_va: u64, src_pitch: u32, dst_va: u64, dst_pitch: u32, x0: u32, y0: u32, x1: u32, y1: u32, sx: u32, sy: u32) -> [u32; 10] {
        [
            XY_SRC_COPY_BLT,
            BLT_32BPP | ROP_COPY | dst_pitch,
            y0 << 16 | x0,
            y1 << 16 | x1,
            dst_va as u32,
            (dst_va >> 32) as u32,
            sy << 16 | sx,
            src_pitch,
            src_va as u32,
            (src_va >> 32) as u32,
        ]
    }

    /// Gen9's newer copy command (linear to linear here).
    fn fast_copy_cmd(&self, src_va: u64, src_pitch: u32, dst_va: u64, dst_pitch: u32, x0: u32, y0: u32, x1: u32, y1: u32) -> [u32; 10] {
        [
            2 << 29 | 0x42 << 22 | (10 - 2),
            3 << 24 | dst_pitch,
            y0 << 16 | x0,
            y1 << 16 | x1,
            dst_va as u32,
            (dst_va >> 32) as u32,
            y0 << 16 | x0,
            src_pitch,
            src_va as u32,
            (src_va >> 32) as u32,
        ]
    }

    /// `gpu test`: what a fast copy that starts between 16-byte bounds does (a report
    /// only: copies of the mirror start on one, see `layers::widened`). `a` and `b` are
    /// the two test pictures.
    fn fast_copy_edges(&mut self, a: *mut u32, b: *mut u32, pitch: u32) -> String {
        let (y0, y1) = (8usize, 10usize);
        let (mut short, mut first) = (0, String::new());
        for x0 in 16..32usize {
            for x1 in [200usize, 201, 207, 215] {
                for i in y0 * TEST_W..y1 * TEST_W {
                    // SAFETY: inside the second test picture.
                    unsafe { b.add(i).write_volatile(0) };
                }
                let cmd = self.fast_copy_cmd(VA_TEST, pitch, VA_TEST + (TEST_W * TEST_H * 4) as u64, pitch, x0 as u32, y0 as u32, x1 as u32, y1 as u32);
                if let Err(err) = self.run(&cmd, 100_000) {
                    let r = self.reset();
                    return format!("uneven fast copy FAILED: {err}; {r}; ");
                }
                let wrong = |x: usize| {
                    let i = y0 * TEST_W + x;
                    // SAFETY: inside the two test pictures.
                    let (got, src) = unsafe { (b.add(i).read_volatile(), a.add(i).read_volatile()) };
                    got != if (x0..x1).contains(&x) { src } else { 0 }
                };
                let bad: Vec<usize> = (0..TEST_W).filter(|&x| wrong(x)).collect();
                if let (Some(from), Some(to)) = (bad.first(), bad.last()) {
                    if short == 0 {
                        first = format!(" (first: {x0}..{x1} wrong at {from}..={to})");
                    }
                    short += 1;
                }
            }
        }
        format!("uneven fast copies: {short} of 64 wrong{first}; ")
    }

    /// XY_FAST_COPY from (sx, sy) of the source to (x0, y0)..(x1, y1) of the destination.
    #[allow(clippy::too_many_arguments)]
    fn fast_copy_from(&self, src_va: u64, src_pitch: u32, sx: u32, sy: u32, dst_va: u64, dst_pitch: u32, x0: u32, y0: u32, x1: u32, y1: u32) -> [u32; 10] {
        let mut c = self.fast_copy_cmd(src_va, src_pitch, dst_va, dst_pitch, x0, y0, x1, y1);
        c[6] = sy << 16 | sx;
        c
    }

    /// Map the screen again with another cache type.
    fn remap_screen(&mut self, cache: u64) -> Result<(), String> {
        let pages = core::mem::take(&mut self.screen_pages);
        let mut r = Ok(());
        for (k, &p) in pages.iter().enumerate() {
            r = self.map(VA_SCREEN + k as u64 * 4096, p, cache);
            if r.is_err() {
                break;
            }
        }
        self.screen_pages = pages;
        r
    }

    /// Average time of `rounds` runs of `cmd`, in microseconds.
    fn time_runs(&mut self, cmd: &[u32], rounds: u64) -> Result<u64, String> {
        let per_us = (crate::time::tsc_per_ms() / 1000).max(1);
        self.run(&[MI_NOOP, MI_NOOP], 100_000)?; // TLB flush outside the timing
        let t = crate::time::rdtsc();
        for _ in 0..rounds {
            self.run(cmd, 200_000)?;
        }
        Ok((crate::time::rdtsc() - t) / per_us / rounds)
    }

    fn fill_cmd(&self, dst_va: u64, pitch: u32, x0: u32, y0: u32, x1: u32, y1: u32, color: u32) -> [u32; 7] {
        [XY_COLOR_BLT, BLT_32BPP | ROP_FILL | pitch, y0 << 16 | x0, y1 << 16 | x1, dst_va as u32, (dst_va >> 32) as u32, color]
    }
}

fn aperture(p: &Pci) -> u64 {
    (p.dev.read(0x18) & !0xF) as u64 | (p.dev.read(0x1C) as u64) << 32
}

fn record_failure(msg: &str) {
    ENABLED.store(false, Ordering::Relaxed);
    STATS.lock().failures += 1;
    *LAST_ERROR.lock() = String::from(msg);
}

/// Copy logical rectangle x0..x1, y0..y1 of the back buffer to the screen with the GPU.
/// Called by the console (upright screen only) with its lock held. False: not done,
/// the caller copies it itself.
pub fn present(x0: usize, y0: usize, x1: usize, y1: usize) -> bool {
    if !ENABLED.load(Ordering::Relaxed) || (x1 - x0) * (y1 - y0) < MIN_PIXELS.load(Ordering::Relaxed) as usize {
        return false;
    }
    let Some(mut g) = ENGINE.try_lock() else { return false };
    let Some(e) = g.as_mut() else { return false };
    if !e.mapped || x1 as u32 > e.width || y1 as u32 > e.height {
        return false;
    }
    let (x0, y0, x1, y1) = (x0 as u32, y0 as u32, x1 as u32, y1 as u32);
    let (src, p) = (VA_BACK + e.back_off, e.pitch);
    let cmd = if FAST_OK.load(Ordering::Relaxed) { e.fast_copy_cmd(src, p, VA_SCREEN, p, x0, y0, x1, y1) } else { e.copy_cmd(src, p, VA_SCREEN, p, x0, y0, x1, y1, x0, y0) };
    let t = crate::time::rdtsc();
    match e.run(&cmd, 50_000) {
        Ok(()) => {
            let us = (crate::time::rdtsc() - t) / (crate::time::tsc_per_ms() / 1000).max(1);
            let mut st = STATS.lock();
            st.gpu_rects += 1;
            st.gpu_pixels += ((x1 - x0) * (y1 - y0)) as u64;
            st.gpu_us += us;
            true
        }
        Err(msg) => {
            let r = e.reset();
            e.mapped = false;
            record_failure(&format!("{msg}; {r}"));
            false
        }
    }
}

/// `gpu test`: start the blitter and check it fills and copies correctly, first in
/// test buffers, then maps the screen. Leaves screen copies off (`gpu on`).
pub fn test(stop: u8) -> String {
    init();
    let mmio = MMIO.load(Ordering::Relaxed);
    let Some(p) = find().filter(|_| mmio != 0) else { return String::from("gpu: no Intel GPU (software drawing)") };
    ENABLED.store(false, Ordering::Relaxed);
    if stop == 0 {
        // Step 0: only take the same memory step 1 takes (kept, never used), nothing
        // written to the GPU. Tells memory trouble apart from global-table trouble.
        let a = alloc_pages(HWSP_PAGES);
        let b = alloc_pages(RING_PAGES);
        let c = alloc_pages(CTX_PAGES);
        let d: Vec<Option<u64>> = (0..4).map(|_| crate::memory::frames::alloc_frame()).collect();
        let t = alloc_pages((2 * TEST_W * TEST_H * 4 / 4096) as u64);
        return format!("gpu: step 0 only: took memory at {a:x?} {b:x?} {c:x?} {d:x?} {t:x?}, GPU untouched");
    }
    let surfaces = crate::framebuffer::with_console(|c| c.gpu_surfaces()).flatten();
    let mut out = String::new();
    let mut g = ENGINE.lock();
    if g.is_none() {
        match Engine::new(&p, mmio) {
            Ok(e) => *g = Some(e),
            Err(e) => return format!("gpu: set-up failed: {e}"),
        }
        out += "set up context, ring and page tables; ";
    } else if let Some(e) = g.as_mut() {
        e.write_context();
    }
    if stop <= 1 {
        let e = g.as_ref().unwrap();
        return format!(
            "gpu: {out}stopped after step 1 (memory and global table only, engine untouched); pages: status {:#x}, ring {:#x}, context {:#x}, tables {:x?}, test {:#x}",
            e.hwsp, e.ring, e.ctx, e.pd, e.test_buf
        );
    }
    let e = g.as_mut().unwrap();
    if let Err(err) = e.start() {
        return format!("gpu: {err}");
    }
    if stop == 2 {
        return format!("gpu: {out}stopped after step 2 (engine registers set, nothing run)");
    }
    let t = crate::time::rdtsc();
    if let Err(err) = e.run(&[MI_NOOP, MI_NOOP], 500_000) {
        let r = e.reset();
        record_failure(&err);
        return format!("gpu: {out}first run FAILED: {err}; {r}");
    }
    let us = (crate::time::rdtsc() - t) / (crate::time::tsc_per_ms() / 1000).max(1);
    out += &format!("engine answers ({us} us); ");
    if stop == 3 {
        return format!("gpu: {out}stopped after step 3 (one empty run)");
    }
    // Fill test.
    let (w, h, pitch) = (TEST_W as u32, TEST_H as u32, (TEST_W * 4) as u32);
    let a = e.test_buf as *mut u32;
    // SAFETY: our two test pictures, identity mapped.
    let b = unsafe { a.add(TEST_W * TEST_H) };
    let n = TEST_W * TEST_H;
    let cmd = e.fill_cmd(VA_TEST, pitch, 0, 0, w, h, 0x0033_6699);
    if let Err(err) = e.run(&cmd, 100_000) {
        let r = e.reset();
        record_failure(&err);
        return format!("gpu: {out}fill FAILED: {err}; {r}");
    }
    // SAFETY: as above.
    let bad = (0..n).filter(|&i| unsafe { a.add(i).read_volatile() } != 0x0033_6699).count();
    out += &format!("fill {}; ", if bad == 0 { String::from("ok") } else { format!("WRONG in {bad} of {n} pixels") });
    // Copy test: a pattern into A, copy a part to B at an offset.
    for i in 0..n {
        // SAFETY: as above.
        unsafe {
            a.add(i).write_volatile((i as u32).wrapping_mul(2_654_435_761));
            b.add(i).write_volatile(0);
        }
    }
    let cmd = e.copy_cmd(VA_TEST, pitch, VA_TEST + (n * 4) as u64, pitch, 16, 8, 200, 100, 10, 20);
    if let Err(err) = e.run(&cmd, 100_000) {
        let r = e.reset();
        record_failure(&err);
        return format!("gpu: {out}copy FAILED: {err}; {r}");
    }
    let mut wrong = 0;
    for y in 0..TEST_H {
        for x in 0..TEST_W {
            let want = if (16..200).contains(&x) && (8..100).contains(&y) { ((y - 8 + 20) * TEST_W + x - 16 + 10) as u32 } else { u32::MAX };
            // SAFETY: as above.
            let got = unsafe { b.add(y * TEST_W + x).read_volatile() };
            let want = if want == u32::MAX { 0 } else { want.wrapping_mul(2_654_435_761) };
            if got != want {
                wrong += 1;
            }
        }
    }
    out += &format!("copy {}; ", if wrong == 0 { String::from("ok") } else { format!("WRONG in {wrong} pixels") });
    // The newer fast copy (same place in both pictures), used for screen copies when right.
    for i in 0..n {
        // SAFETY: as above.
        unsafe { b.add(i).write_volatile(0) };
    }
    let cmd = e.fast_copy_cmd(VA_TEST, pitch, VA_TEST + (n * 4) as u64, pitch, 16, 8, 200, 100);
    if let Err(err) = e.run(&cmd, 100_000) {
        let r = e.reset();
        record_failure(&err);
        return format!("gpu: {out}fast copy FAILED: {err}; {r}");
    }
    let mut fast_wrong = 0;
    for y in 0..TEST_H {
        for x in 0..TEST_W {
            let inside = (16..200).contains(&x) && (8..100).contains(&y);
            // SAFETY: as above.
            let (got, src) = unsafe { (b.add(y * TEST_W + x).read_volatile(), a.add(y * TEST_W + x).read_volatile()) };
            if got != if inside { src } else { 0 } {
                fast_wrong += 1;
            }
        }
    }
    FAST_OK.store(fast_wrong == 0, Ordering::Relaxed);
    out += &format!("fast copy {}; ", if fast_wrong == 0 { String::from("ok") } else { format!("WRONG in {fast_wrong} pixels (screen copies use the older command)") });
    out += &e.fast_copy_edges(a, b, pitch);
    if bad != 0 || wrong != 0 {
        record_failure("self-test gave wrong pixels");
        return format!("gpu: {out}screen copies stay on the processor");
    }
    if stop == 4 {
        return format!("gpu: {out}stopped after step 4 (fill and copy in test memory)");
    }
    let Some((back, back_row, screen, row, sw, sh)) = surfaces else { return format!("gpu: {out}no back buffer") };
    if back_row != row {
        return format!("gpu: {out}back buffer layout differs from the screen");
    }
    let (gtt, entries) = ggtt(&p, mmio);
    if let Err(err) = e.map_screen(back, back_row, screen, row, sw, sh, aperture(&p), gtt, entries) {
        return format!("gpu: {out}mapping the screen failed: {err}");
    }
    LAST_ERROR.lock().clear();
    out += "screen mapped. `gpu show` draws a test square with the GPU, `gpu on` uses it for screen copies";
    format!("gpu: {out}")
}

/// `gpu show`: fill a square on the screen with the GPU, wait, put the picture back
/// with a GPU copy. A visible check that GPU writes reach the display.
pub fn show() -> String {
    let mut g = ENGINE.lock();
    let Some(e) = g.as_mut().filter(|e| e.mapped) else { return String::from("gpu: run `gpu test` first") };
    let (x0, y0, x1, y1) = (300u32, 300u32, 700u32, 700u32);
    let fill = e.fill_cmd(VA_SCREEN, e.pitch, x0, y0, x1, y1, 0x00FF_3380);
    if let Err(err) = e.run(&fill, 100_000) {
        let r = e.reset();
        e.mapped = false;
        record_failure(&err);
        return format!("gpu: fill on screen FAILED: {err}; {r}");
    }
    drop(g);
    crate::sched::sleep_ms(1500);
    let mut g = ENGINE.lock();
    let Some(e) = g.as_mut().filter(|e| e.mapped) else { return String::from("gpu: lost") };
    let copy = e.copy_cmd(VA_BACK + e.back_off, e.pitch, VA_SCREEN, e.pitch, x0, y0, x1, y1, x0, y0);
    match e.run(&copy, 100_000) {
        Ok(()) => String::from("gpu: drew a pink square for 1.5 s, then copied the picture back"),
        Err(err) => {
            let r = e.reset();
            e.mapped = false;
            record_failure(&err);
            format!("gpu: copy back FAILED: {err}; {r}")
        }
    }
}

/// `gpu bench`: whole-screen copies from the back buffer, processor vs GPU.
pub fn bench() -> String {
    let cpu = crate::framebuffer::with_console(|c| {
        let Some((back, row, screen, _, w, h)) = c.gpu_surfaces() else { return String::from("gpu: no back buffer") };
        let per_us = (crate::time::tsc_per_ms() / 1000).max(1);
        let rounds = 10u64;
        let t = crate::time::rdtsc();
        for _ in 0..rounds {
            for y in 0..h {
                // SAFETY: rows of the back buffer and the screen, as Console::blit copies them.
                unsafe { core::ptr::copy_nonoverlapping((back as *const u32).add(y * row), (screen as *mut u32).add(y * row), w) };
            }
        }
        // SAFETY: drain write-combining buffers so the time counts the whole copy.
        unsafe { core::arch::x86_64::_mm_sfence() };
        let cpu = (crate::time::rdtsc() - t) / per_us / rounds;
        let mut s = format!("gpu bench: {}x{} screen copy: processor {}.{} ms", w, h, cpu / 1000, cpu % 1000 / 100);
        s
    })
    .unwrap_or_default();
    // The GPU part without the console lock (it copies the same picture onto the screen).
    let mut g = ENGINE.lock();
    let Some(e) = g.as_mut().filter(|e| e.mapped) else { return cpu + " (run `gpu test` for the GPU)" };
    let (w, h) = (e.width, e.height);
    let src = VA_BACK + e.back_off;
    let fmt = |us: u64| format!("{}.{} ms", us / 1000, us % 1000 / 100);
    let mut out = cpu;
    out += &format!("; back buffer offset {:#x}", e.back_off);
    let m = e.mmio;
    let result = (|| -> Result<String, String> {
        let mut s = String::new();
        let legacy = e.copy_cmd(src, e.pitch, VA_SCREEN, e.pitch, 0, 0, w, h, 0, 0);
        let fast = e.fast_copy_cmd(src, e.pitch, VA_SCREEN, e.pitch, 0, 0, w, h);
        let small = e.copy_cmd(src, e.pitch, VA_SCREEN, e.pitch, 0, 0, 160, 160, 0, 0);
        s += &format!("\nGPU uncached screen: copy {}, fast copy {}, 160x160 {} us", fmt(e.time_runs(&legacy, 10)?), fmt(e.time_runs(&fast, 10)?), e.time_runs(&small, 10)?);
        e.remap_screen(1 << 3)?; // PPAT 1: write-combining
        s += &format!("\nGPU write-combining screen: copy {}, fast copy {}", fmt(e.time_runs(&legacy, 10)?), fmt(e.time_runs(&fast, 10)?));
        // Top clock for a moment: software frequency request (units of 50/3 MHz).
        let rpstat = |m: u64| forcewake(m, || rd(m, 0xA01C)).unwrap_or(0);
        let before = rpstat(m);
        let old = forcewake(m, || {
            let old = rd(m, 0xA008);
            wr(m, 0xA008, 54 << 23);
            old
        })?;
        crate::time::busy_wait_us(5000);
        let during = rpstat(m);
        let r = (|| -> Result<String, String> {
            e.remap_screen(PTE_UNCACHED)?;
            let a = e.time_runs(&legacy, 10)?;
            let b = e.time_runs(&fast, 10)?;
            e.remap_screen(1 << 3)?;
            let c = e.time_runs(&legacy, 10)?;
            let d = e.time_runs(&fast, 10)?;
            Ok(format!("\nGPU at top clock: uncached copy {}, fast {}; write-combining copy {}, fast {}", fmt(a), fmt(b), fmt(c), fmt(d)))
        })();
        forcewake(m, || wr(m, 0xA008, old))?;
        s += &r?;
        s += &format!("\nclock (RPSTAT1 {:#x} -> {:#x}, about {} -> {} MHz; request was {:#x})", before, during, (before >> 23 & 0x1FF) * 50 / 3, (during >> 23 & 0x1FF) * 50 / 3, old);
        Ok(s)
    })();
    let _ = e.remap_screen(PTE_UNCACHED);
    match result {
        Ok(t) => out += &t,
        Err(x) => {
            let r = e.reset();
            e.mapped = false;
            record_failure(&x);
            out += &format!("\nGPU FAILED: {x}; {r}");
        }
    }
    out
}

/// `gpu on|off`.
pub fn set_enabled(on: bool) -> String {
    if on && !ENGINE.lock().as_ref().is_some_and(|e| e.mapped) {
        return String::from("gpu: run `gpu test` first (it has to pass)");
    }
    ENABLED.store(on, Ordering::Relaxed);
    String::from(if on { "gpu: screen copies by the GPU's copy engine" } else { "gpu: screen copies by the processor" })
}

/// `gpu min PIXELS`: smallest rectangle sent to the GPU.
pub fn set_min(px: u32) -> String {
    MIN_PIXELS.store(px.max(1), Ordering::Relaxed);
    format!("gpu: rectangles of {} pixels and more go to the GPU", px.max(1))
}

// ---- Frame clock (stage 2, step 1): tear-free screen ----
//
// With `gpu frames on`, nothing draws onto the screen directly any more (see
// Console::frame): changes are marked, and this clock shows them once per display
// refresh. GPU mode keeps two screen pictures: the firmware's (A, in stolen memory)
// and ours (B, normal RAM). The GPU copies the changed areas into the hidden one,
// the pointer is drawn on top, and the display is told to show that one from its
// next refresh on (PLANE_SURF is latched at vertical blank), so a picture is never
// seen half drawn. Processor mode (`gpu frames cpu`, also QEMU) copies the changes
// into the one picture at the same rate.

const PLANE_SURFLIVE_A: u64 = 0x701AC;
const PIPE_FRMCOUNT_A: u64 = 0x70040;
/// Where picture B lives in the global GPU table (256 KiB aligned, as linear
/// display surfaces need) and in our PPGTT.
const B_GGTT: u64 = 0x4000_0000;
const VA_SCREEN_B: u64 = 0x3000_0000;
/// The console's frame mirror (what frame mode shows), the source of every frame copy.
const VA_MIRROR: u64 = 0x5000_0000;

type Rect = (usize, usize, usize, usize);

struct Frames {
    gpu: bool,
    /// PLANE_SURF value for A (as the firmware set it) and B.
    surf: [u32; 2],
    b_phys: u64,
    b_ggtt: u64,
    /// Which picture is on screen (0 = A, 1 = B).
    front: usize,
    /// A swap asked for and not yet seen live.
    pending: bool,
    /// Last frame's rectangles: the hidden picture missed them.
    prev: Vec<Rect>,
    /// Where the pointer was drawn into each picture.
    ptr_in: [Option<Rect>; 2],
    /// What each picture holds of the GPU layers.
    layer_in: [layers::Drawn; 2],
    frames: u64,
    rects: u64,
    gpu_us: u64,
    last_count: u32,
}

static FRAMES: Mutex<Option<Frames>> = Mutex::new(None);
/// The frame clock is copying into a screen picture outside the console lock (leaving
/// frame mode waits for it, or the copy could land on the screen after the switch).
static COPYING: AtomicBool = AtomicBool::new(false);
/// Frames were asked for (start-up or `gpu frames on`): turning the screen back
/// upright brings them back.
static FRAMES_WANTED: AtomicBool = AtomicBool::new(false);
static CLOCK_RUNNING: AtomicBool = AtomicBool::new(false);

/// `gpu frames on|cpu|off|info`.
pub fn frames(cmd: &str) -> String {
    match cmd {
        "off" => {
            FRAMES_WANTED.store(false, Ordering::Relaxed);
            crate::framebuffer::with_console(|c| c.leave_frames());
            *FRAMES.lock() = None;
            String::from("frames: off (drawing goes straight to the screen again)")
        }
        "cpu" | "on" => {
            let gpu = cmd == "on";
            let mut f = Frames { gpu, surf: [0; 2], b_phys: 0, b_ggtt: 0, front: 0, pending: false, prev: Vec::new(), ptr_in: [None, None], layer_in: [[None; layers::SLOTS]; 2], frames: 0, rects: 0, gpu_us: 0, last_count: 0 };
            if gpu {
                if let Err(e) = setup_b(&mut f) {
                    return format!("frames: {e}");
                }
            }
            crate::framebuffer::with_console(|c| c.leave_frames());
            let mode = if gpu { 2 } else { 1 };
            if crate::framebuffer::with_console(|c| c.enter_frames(mode)) != Some(true) {
                return String::from("frames: needs the upright screen and a back buffer");
            }
            let b = f.b_ggtt;
            FRAMES_WANTED.store(gpu, Ordering::Relaxed);
            let mut g = FRAMES.lock();
            *g = Some(f);
            if !CLOCK_RUNNING.swap(true, Ordering::SeqCst) {
                crate::sched::spawn_named("frame clock", frame_clock);
            }
            if gpu {
                format!("frames: on, two screen pictures swapped by the display at its refresh (picture B at {b:#x} in the global table)")
            } else {
                String::from("frames: on, processor copies once per refresh")
            }
        }
        _ => {
            let g = FRAMES.lock();
            match g.as_ref() {
                None => String::from("frames: off"),
                Some(f) => format!(
                    "frames: {} mode (picture B at {:#x}); {} frames shown, {} rectangles, GPU time {} ms; picture {} on screen{}",
                    if f.gpu { "GPU" } else { "processor" },
                    f.b_ggtt,
                    f.frames,
                    f.rects,
                    f.gpu_us / 1000,
                    if f.front == 0 { "A" } else { "B" },
                    if f.pending { " (swap pending)" } else { "" }
                ),
            }
        }
    }
}

/// Start-up: the GPU self-test, then tear-free frames if it passed (the processor
/// keeps drawing straight to the screen otherwise). A frozen screen (boot animation,
/// lock screen fade) makes frames wait: tried again a few times.
pub fn frames_at_start() -> String {
    init();
    if MMIO.load(Ordering::Relaxed) == 0 {
        return String::from("frames: no Intel GPU, drawing straight to the screen");
    }
    // The start-up animation puts whole pictures straight on the screen, which leaves
    // frame mode: start only once it is over (a slow start, e.g. reopening apps after
    // a restart, can keep it going well past our 3 s).
    for _ in 0..120 {
        if !crate::bootanim::playing() {
            break;
        }
        crate::sched::sleep_ms(500);
    }
    let t = test(5);
    if !FAST_OK.load(Ordering::Relaxed) || !ENGINE.lock().as_ref().is_some_and(|e| e.mapped) {
        return format!("frames: not started, self-test: {t}");
    }
    if !uses::wanted(uses::FRAMES_USE) {
        // Menu glass doesn't need frames.
        return format!("frames: off in Settings (self-test: {t}); {}", if uses::wanted(uses::GLASS) { frost_setup() } else { String::from("frost: off in Settings") });
    }
    let mut r = String::new();
    for _ in 0..20 {
        if crate::bootanim::playing() {
            crate::sched::sleep_ms(1000);
            continue;
        }
        r = frames("on");
        if r.starts_with("frames: on") {
            // Still on a moment later (nothing at start-up took the screen back)?
            crate::sched::sleep_ms(2000);
            if FRAMES.lock().is_some() {
                // Scaled and faded layers (animations) need the render engine's kernels.
                // Frosted glass too, once those passed.
                let c = compose_setup();
                return format!("{r}; {c}; {}; {}", frost_setup(), progpic::check());
            }
            if !FRAMES_WANTED.load(Ordering::Relaxed) {
                return String::from("frames: turned off during start-up");
            }
            r = String::from("frames: left again right after start");
        }
        crate::sched::sleep_ms(1000);
    }
    format!("frames: not started: {r}")
}

/// GPU frames are on now (the clock flips the screen pictures).
pub fn frames_gpu() -> bool {
    FRAMES.lock().as_ref().is_some_and(|f| f.gpu)
}

/// The display's cursor plane draws the pointer now.
pub fn cursor_shown() -> bool {
    CUR_ON.load(Ordering::Relaxed)
}

/// The start-up self-test (with the fast copy) passed, so frames can be switched on.
pub fn tested() -> bool {
    FAST_OK.load(Ordering::Relaxed)
}

/// The screen is upright again (after a turn, which leaves frame mode): GPU frames
/// come back if they were on. Call without the console locked.
pub fn frames_resume() -> String {
    if !FRAMES_WANTED.load(Ordering::Relaxed) || FRAMES.lock().is_some() {
        return String::new();
    }
    frames("on")
}

/// Picture B: memory, global table entries, PPGTT mapping. Needs a passed `gpu test`.
fn setup_b(f: &mut Frames) -> Result<(), String> {
    let mmio = MMIO.load(Ordering::Relaxed);
    let p = find().ok_or("no Intel GPU")?;
    if !FAST_OK.load(Ordering::Relaxed) {
        return Err(String::from("run `gpu test` first (it has to pass, including the fast copy)"));
    }
    // Before the engine lock (the frame clock takes the console first, then the engine).
    let mirror = crate::framebuffer::with_console(|c| c.frame_mirror()).flatten().ok_or("no memory for the frame mirror")?;
    let mut g = ENGINE.lock();
    let e = g.as_mut().filter(|e| e.mapped).ok_or("run `gpu test` first")?;
    let bytes = e.pitch as u64 * e.height as u64;
    let pages = bytes.div_ceil(4096);
    let (gtt, entries) = ggtt(&p, mmio);
    // A free 256 KiB-aligned window: garbage entries (or our own picture from before a
    // warm restart: one physically contiguous run). Search up from 1 GiB, below our
    // own top slots.
    let scratch = scratch_entry(gtt, entries);
    let real = |v: u64| v & 1 != 0 && v & 0xFFE == 0 && v >> 36 == 0 && Some(v) != scratch;
    let ours = |a: u64| real(gtt_read(gtt, a)) && (1..pages).all(|k| gtt_read(gtt, a + k) == gtt_read(gtt, a) + k * 4096);
    let mut first = B_GGTT / 4096;
    let limit = entries - OUR_GGTT_PAGES;
    let mut skipped = 0;
    loop {
        if first + pages > limit {
            return Err(format!("no free room in the global GPU table for a second picture ({skipped} windows in use)"));
        }
        if ours(first) {
            break;
        }
        match (first..first + pages).rev().find(|&i| real(gtt_read(gtt, i))) {
            None => break,
            Some(i) => {
                skipped += 1;
                first = (i + 1).next_multiple_of(64);
            }
        }
    }
    let phys = crate::memory::frames::alloc_contiguous(pages, u64::MAX).ok_or("out of memory for a second screen picture")?;
    // Contents don't matter: the first frames send the whole mirror. Black, pushed out
    // of the cache (the display reads memory).
    // SAFETY: our new, identity-mapped pages.
    unsafe { core::ptr::write_bytes(phys as *mut u8, 0, bytes as usize) };
    let mut l = phys;
    while l < phys + bytes {
        // SAFETY: our pages.
        unsafe { core::arch::x86_64::_mm_clflush(l as *const u8) };
        l += 64;
    }
    for k in 0..pages {
        // SAFETY: inside the table; checked unused above.
        unsafe { gtt.add((first + k) as usize).write_volatile((phys + k * 4096) | 1) };
        e.map(VA_SCREEN_B + k * 4096, phys + k * 4096, PTE_UNCACHED)?;
        e.map(VA_MIRROR + k * 4096, mirror + k * 4096, PTE_CACHED)?;
    }
    wr(mmio, GFX_FLSH_CNTL, 1);
    let _ = rd(mmio, GFX_FLSH_CNTL);
    let a = rd(mmio, PLANE_SURF_A);
    f.surf = [a, (a & 0xFFF) | (first * 4096) as u32];
    PICTURE_A.store(a, Ordering::Relaxed);
    f.b_ggtt = first * 4096;
    f.b_phys = phys;
    f.front = if rd(mmio, PLANE_SURF_A) & !0xFFF == f.surf[1] & !0xFFF { 1 } else { 0 };
    Ok(())
}

/// Show the firmware's picture again (leaving GPU frame mode). Called with the console
/// locked; waits for the swap.
pub fn show_primary() {
    // Let a copy in flight finish first (bounded: it never needs the console).
    for _ in 0..400 {
        if !COPYING.load(Ordering::Acquire) {
            break;
        }
        crate::time::busy_wait_us(250);
    }
    let mut g = FRAMES.lock();
    let Some(f) = g.as_mut().filter(|f| f.gpu) else { return };
    let mmio = MMIO.load(Ordering::Relaxed);
    if f.front != 0 || f.pending {
        wr(mmio, PLANE_SURF_A, f.surf[0]);
        f.front = 0;
        f.pending = false;
        wait_live(mmio, f.surf[0], 50);
    }
    *g = None;
}

/// The firmware's picture's address, for `show_primary_now`.
static PICTURE_A: AtomicU32 = AtomicU32::new(0);

/// Show the firmware's picture again from a crash: no waiting, for a lock or the display.
pub fn show_primary_now() {
    let (mmio, a) = (MMIO.load(Ordering::Relaxed), PICTURE_A.load(Ordering::Relaxed));
    if let Some(mut g) = FRAMES.try_lock() {
        *g = None;
    }
    if mmio != 0 && a != 0 {
        wr(mmio, PLANE_SURF_A, a);
    }
}

fn wait_live(mmio: u64, surf: u32, ms: u64) -> bool {
    for _ in 0..ms * 4 {
        if rd(mmio, PLANE_SURFLIVE_A) & !0xFFF == surf & !0xFFF {
            return true;
        }
        crate::time::busy_wait_us(250);
    }
    false
}

fn frame_clock() {
    loop {
        let mmio = MMIO.load(Ordering::Relaxed);
        let (active, gpu, pending, last) = match FRAMES.lock().as_ref() {
            None => (false, false, false, 0),
            Some(f) => (true, f.gpu, f.pending, f.last_count),
        };
        if !active {
            // A later `gpu frames` starts a new clock (checked under the same lock).
            let g = FRAMES.lock();
            if g.is_none() {
                CLOCK_RUNNING.store(false, Ordering::SeqCst);
                return;
            }
            continue;
        }
        if gpu {
            // Once per refresh: wait for the display's frame counter to move, and for
            // the last swap to have happened.
            if rd(mmio, PIPE_FRMCOUNT_A) == last && !pending {
                crate::sched::sleep_lazy(2, 32);
                continue;
            }
            if pending {
                let want = FRAMES.lock().as_ref().map_or(0, |f| f.surf[f.front]);
                if rd(mmio, PLANE_SURFLIVE_A) & !0xFFF != want & !0xFFF {
                    crate::sched::sleep_ms(1);
                    continue;
                }
                if let Some(f) = FRAMES.lock().as_mut() {
                    f.pending = false;
                }
            }
        } else {
            crate::sched::sleep_lazy(16, 32);
        }
        // Under the console lock only to take the marked areas (and, in processor
        // mode, to copy them): the GPU copy runs with interrupts on and the console
        // free, so touch and drawing never wait for it. Drawing that lands in the
        // mirror meanwhile is marked again and sent next frame.
        let job = crate::framebuffer::with_console(|c| {
            if c.frame_mode() == 0 {
                return None;
            }
            let (rects, ptr) = c.take_frame();
            let mut g = FRAMES.lock();
            let f = g.as_mut()?;
            f.last_count = if f.gpu { rd(mmio, PIPE_FRMCOUNT_A) } else { 0 };
            if !f.gpu {
                if !rects.is_empty() {
                    c.show_rects(&rects);
                    f.frames += 1;
                    f.rects += rects.len() as u64;
                }
                return None;
            }
            let back = 1 - f.front;
            // The hidden picture missed last frame's changes and has an old pointer.
            let mut todo = rects.clone();
            todo.extend(f.prev.iter().copied());
            if let Some(r) = f.ptr_in[back] {
                if rects.is_empty() && f.prev.is_empty() && Some(r) == ptr && !layers::any() && f.layer_in[back].iter().all(|l| l.is_none()) {
                    return None; // nothing changed at all
                }
                todo.push(r);
            }
            // Layers on top: where one was and isn't, the mirror comes back.
            let pieces = layers::frame_work(f, back, &mut todo);
            if todo.is_empty() && pieces.is_empty() {
                return None;
            }
            COPYING.store(true, Ordering::Release);
            Some((todo, rects, ptr, back, pieces))
        })
        .flatten();
        let Some((todo, rects, ptr, back, pieces)) = job else { continue };
        let ok = copy_rects(&todo, back, &pieces);
        if ok.is_some() && pieces.iter().any(|p| p.composed()) {
            let pitch = ENGINE.lock().as_ref().map_or(0, |e| e.pitch);
            if !layers::compose_pieces(&pieces, if back == 0 { VA_SCREEN } else { VA_SCREEN_B }, pitch) {
                // The render engine failed: its layers go (the mirror shows what is right).
                for s in 0..layers::SLOTS {
                    layers::drop(s);
                }
            }
        }
        COPYING.store(false, Ordering::Release);
        if ok.is_none() {
            // GPU trouble: fall back to the processor on picture A (for good).
            FRAMES_WANTED.store(false, Ordering::Relaxed);
            crate::framebuffer::with_console(|c| c.leave_frames());
            *FRAMES.lock() = None;
            continue;
        }
        if ptr.is_some() {
            let b = FRAMES.lock().as_ref().map_or(0, |f| f.b_phys);
            crate::framebuffer::with_console(|c| {
                if c.frame_mode() == 0 {
                    return; // left frame mode meanwhile: picture A is the screen now
                }
                if back == 1 {
                    c.pointer_into_ram(b as *mut u32);
                } else if let Some((_, _, base, _, _, _)) = c.gpu_surfaces() {
                    c.pointer_into_ram(base as *mut u32);
                }
            });
        }
        let mut g = FRAMES.lock();
        let Some(f) = g.as_mut() else { continue };
        if let Some(us) = ok {
            f.gpu_us += us;
        }
        // SAFETY: drain write-combining buffers before the swap.
        unsafe { core::arch::x86_64::_mm_sfence() };
        wr(mmio, PLANE_SURF_A, f.surf[back]);
        f.front = back;
        f.pending = true;
        f.ptr_in[back] = ptr;
        f.prev = rects;
        f.frames += 1;
        f.rects += todo.len() as u64;
    }
}

/// GPU-copy rectangles of the back buffer into screen picture `which` (0 A, 1 B).
fn copy_rects(rects: &[Rect], which: usize, pieces: &[layers::Piece]) -> Option<u64> {
    let mut g = ENGINE.lock();
    let e = g.as_mut().filter(|e| e.mapped)?;
    let dst = if which == 0 { VA_SCREEN } else { VA_SCREEN_B };
    let (src, p) = (VA_MIRROR, e.pitch);
    let mut cmds: Vec<u32> = Vec::new();
    if rects.len() > 100 {
        cmds.extend_from_slice(&e.fast_copy_cmd(src, p, dst, p, 0, 0, e.width, e.height));
    } else {
        for &(x0, y0, x1, y1) in rects {
            cmds.extend_from_slice(&e.fast_copy_cmd(src, p, dst, p, x0 as u32, y0 as u32, x1 as u32, y1 as u32));
        }
    }
    if !pieces.is_empty() {
        // The mirror's copies land first: the layers go over them.
        cmds.extend_from_slice(&[MI_FLUSH_DW, 0, 0, 0]);
        layers::piece_cmds(e, pieces, dst, &mut cmds);
    }
    let t = crate::time::rdtsc();
    match e.run(&cmds, 100_000) {
        Ok(()) => {
            Some((crate::time::rdtsc() - t) / (crate::time::tsc_per_ms() / 1000).max(1))
        }
        Err(msg) => {
            let r = e.reset();
            e.mapped = false;
            record_failure(&format!("frame copy: {msg}; {r}"));
            None
        }
    }
}

/// The firmware's "nothing here" entry: one value repeated across most of the global
/// table (a scratch page), found by sampling every 16th entry. None if no value is
/// clearly the most common.
fn scratch_entry(gtt: *mut u64, entries: u64) -> Option<u64> {
    let (top, _) = ggtt_histogram(gtt, entries, 16);
    top.first().filter(|&&(_, n)| n * 16 > entries / 4).map(|&(v, _)| v)
}

/// The most common values among every `step`-th entry (value, count), most first, and
/// how many distinct values there were.
fn ggtt_histogram(gtt: *mut u64, entries: u64, step: u64) -> (Vec<(u64, u64)>, usize) {
    let mut vals: Vec<u64> = (0..entries).step_by(step as usize).map(|i| gtt_read(gtt, i)).collect();
    vals.sort_unstable();
    let mut counts: Vec<(u64, u64)> = Vec::new();
    for v in vals {
        match counts.last_mut() {
            Some((lv, n)) if *lv == v => *n += 1,
            _ => counts.push((v, 1)),
        }
    }
    let distinct = counts.len();
    counts.sort_unstable_by(|a, b| b.1.cmp(&a.1));
    counts.truncate(6);
    (counts, distinct)
}

/// `gpu ggtt`: what the global GPU table holds (read only).
pub fn ggtt_report() -> String {
    init();
    let mmio = MMIO.load(Ordering::Relaxed);
    let Some(p) = find().filter(|_| mmio != 0) else { return String::from("gpu: no Intel GPU") };
    let (gtt, entries) = ggtt(&p, mmio);
    let (top, distinct) = ggtt_histogram(gtt, entries, 16);
    let mut s = format!("ggtt: {entries} entries; sample of every 16th: {distinct} distinct values; most common:");
    for (v, n) in &top {
        s += &format!(" {v:#x} x{n}");
    }
    let scratch = scratch_entry(gtt, entries);
    s += &format!("\nscratch (counted as free): {scratch:#x?}");
    // Runs of entries that look like real pages and aren't the scratch page.
    let real = |v: u64| v & 1 != 0 && v & 0xFFE == 0 && v >> 36 == 0 && Some(v) != scratch;
    let mut runs: Vec<(u64, u64, u64)> = Vec::new(); // start, length, first value
    let mut i = 0;
    while i < entries {
        let v = gtt_read(gtt, i);
        if real(v) {
            let start = i;
            while i < entries && real(gtt_read(gtt, i)) {
                i += 1;
            }
            runs.push((start, i - start, v));
        } else {
            i += 1;
        }
    }
    let total: u64 = runs.iter().map(|r| r.1).sum();
    s += &format!("\nin-use-looking entries: {} in {} runs; first runs (GPU address, pages, first page):", total, runs.len());
    for (a, n, v) in runs.iter().take(12) {
        s += &format!(" {:#x}+{} ({:#x})", a * 4096, n, v);
    }
    let mut longest = runs.clone();
    longest.sort_unstable_by(|a, b| b.1.cmp(&a.1));
    s += "\nlongest runs:";
    for (a, n, v) in longest.iter().take(6) {
        s += &format!(" {:#x}+{} ({:#x})", a * 4096, n, v);
    }
    s
}

// ---------------------------------------------------------------------------------
// Hardware pointer: the display's cursor plane draws the pointer on top of plane A,
// so a pointer move is two register writes instead of a repaint, and it never waits
// for whoever holds the console. Register layout from Intel's Skylake/Kaby Lake
// display PRM; programming order follows i915 (skl_ddb_entry_write, skl_write_*_wm).

const CUR_BASE_A: u64 = 0x70084;
const CUR_POS_A: u64 = 0x70088;
const CUR_SURFLIVE_A: u64 = 0x700AC;
const CUR_WM_A: u64 = 0x70140; // + 4 * level
const CUR_WM_TRANS_A: u64 = 0x70168;
const PLANE_WM_1_A: u64 = 0x70240; // + 4 * level
const PLANE_WM_TRANS_1_A: u64 = 0x70268;
const DE_PIPE_ISR_A: u64 = 0x44400;
const WM_ENABLE: u32 = 1 << 31;
const WM_BLOCKS: u32 = 0x3FF;
/// Display buffer (DDB) blocks on Gen9: 896, minus 4 for the bypass path.
const DDB_BLOCKS: u32 = 892;
const CURSOR_BLOCKS: u32 = 32;
const CURSOR_SIDE: usize = 64;
/// 64x64 ARGB, trickle feed off (as i915 does on every chip with DDI).
const CUR_CTL_64_ARGB: u32 = 0x27 | 1 << 14;
const CUR_GGTT_FROM: u64 = 0x3000_0000;

struct Cursor {
    ggtt: u32,
    phys: u64,
    /// What we changed, to put back on `gpu cursor off`.
    saved_plane_buf: u32,
    saved_plane_wm: [u32; 9],
    saved_cur_buf: u32,
    saved_cur_wm: [u32; 9],
}

static CURSOR: Mutex<Option<Cursor>> = Mutex::new(None);
/// The cursor plane is set up and owns the pointer (fast path, no lock).
static CUR_ON: AtomicBool = AtomicBool::new(false);
static CUR_SHOWN: AtomicBool = AtomicBool::new(false);
static CUR_BASE_VAL: AtomicU32 = AtomicU32::new(0);
static CUR_IMAGE: AtomicU64 = AtomicU64::new(0);

/// Move (or hide, None) the GPU pointer. Called with the console locked, often.
pub fn cursor_move(at: Option<(usize, usize)>) {
    if !CUR_ON.load(Ordering::Acquire) {
        return;
    }
    let mmio = MMIO.load(Ordering::Relaxed);
    let base = CUR_BASE_VAL.load(Ordering::Relaxed);
    match at {
        Some((x, y)) => {
            if !CUR_SHOWN.swap(true, Ordering::Relaxed) {
                wr(mmio, CUR_CTL_A, cur_ctl());
            }
            wr(mmio, CUR_POS_A, (y as u32 & 0x7FFF) << 16 | (x as u32 & 0x7FFF));
        }
        None => {
            if !CUR_SHOWN.swap(false, Ordering::Relaxed) {
                return;
            }
            wr(mmio, CUR_CTL_A, 0);
        }
    }
    // Position and control are latched at the next refresh once the base is written.
    wr(mmio, CUR_BASE_A, base);
}

// ---- Night light: the colours of pipe A ----

/// The 8-bit colour table (256 entries of red << 16 | green << 8 | blue), and which kind
/// of table the pipe uses (0: this one).
const LGC_PALETTE_A: u64 = 0x4A000;
const GAMMA_MODE_A: u64 = 0x4A480;
/// Send the plane, or the pointer, through the pipe's colour table.
const PLANE_GAMMA: u32 = 1 << 30;
const CUR_GAMMA: u32 = 1 << 26;
static TINTED: AtomicBool = AtomicBool::new(false);
/// The table's last entry (white), to see whether it is still ours after a sleep.
static WHITE: AtomicU32 = AtomicU32::new(0);

/// The pointer's control word: the pointer takes the screen's tint.
fn cur_ctl() -> u32 {
    CUR_CTL_64_ARGB | if TINTED.load(Ordering::Relaxed) { CUR_GAMMA } else { 0 }
}

/// Is there a display whose colours can be changed?
pub fn can_tint() -> bool {
    static FOUND: spin::Once<bool> = spin::Once::new();
    *FOUND.call_once(|| {
        init();
        let mmio = MMIO.load(Ordering::Relaxed);
        mmio != 0 && rd(mmio, PLANE_CTL_A) & 1 << 31 != 0
    })
}

/// Keep `k` (of 256) of red, green and blue on the whole screen; all 256 = as it was.
pub fn tint(k: [u32; 3]) -> bool {
    if !can_tint() {
        return false;
    }
    let mmio = MMIO.load(Ordering::Relaxed);
    let entry = |i: u32| (i * k[0] / 256) << 16 | (i * k[1] / 256) << 8 | (i * k[2] / 256);
    for i in 0..256 {
        wr(mmio, LGC_PALETTE_A + 4 * i as u64, entry(i));
    }
    WHITE.store(entry(255), Ordering::Relaxed);
    let on = k != [256; 3];
    TINTED.store(on, Ordering::Relaxed);
    wr(mmio, GAMMA_MODE_A, 0);
    let ctl = rd(mmio, PLANE_CTL_A);
    wr(mmio, PLANE_CTL_A, if on { ctl | PLANE_GAMMA } else { ctl & !PLANE_GAMMA });
    arm_plane_a(mmio);
    if CUR_ON.load(Ordering::Acquire) && CUR_SHOWN.load(Ordering::Relaxed) {
        wr(mmio, CUR_CTL_A, cur_ctl());
        wr(mmio, CUR_BASE_A, CUR_BASE_VAL.load(Ordering::Relaxed));
    }
    true
}

/// Is the tint still there? (Switching the display off can lose it.)
pub fn tint_holds() -> bool {
    if !can_tint() {
        return true;
    }
    let mmio = MMIO.load(Ordering::Relaxed);
    (rd(mmio, PLANE_CTL_A) & PLANE_GAMMA != 0) == TINTED.load(Ordering::Relaxed)
        && (!TINTED.load(Ordering::Relaxed) || rd(mmio, LGC_PALETTE_A + 4 * 255) & 0xFF_FFFF == WHITE.load(Ordering::Relaxed))
}

/// The registers behind it, for the `night` command.
pub fn tint_info() -> String {
    if !can_tint() {
        return String::from("this display's colours can't be changed");
    }
    let mmio = MMIO.load(Ordering::Relaxed);
    let e = |i: u64| rd(mmio, LGC_PALETTE_A + 4 * i);
    format!("plane {:#x} mode {:#x} table {:#x} {:#x} {:#x} pointer {:#x}", rd(mmio, PLANE_CTL_A), rd(mmio, GAMMA_MODE_A), e(0), e(128), e(255), rd(mmio, CUR_CTL_A))
}

/// The pointer image, if the GPU pointer is on (for coming back from portrait).
pub fn cursor_image() -> Option<(*mut u32, usize)> {
    if !CUR_ON.load(Ordering::Acquire) {
        return None;
    }
    Some((CUR_IMAGE.load(Ordering::Relaxed) as *mut u32, CURSOR_SIDE))
}

fn wm_text(mmio: u64, base: u64) -> String {
    let mut s = String::new();
    for l in 0..8 {
        let v = rd(mmio, base + 4 * l);
        if v & WM_ENABLE != 0 {
            s += &format!(" L{}:{}b/{}l", l, v & WM_BLOCKS, (v >> 14) & 0x1F);
        } else {
            s += &format!(" L{l}:off");
        }
    }
    s
}

fn buf_text(v: u32) -> String {
    if v == 0 { String::from("none") } else { format!("{}..{}", v & 0x3FF, (v >> 16) & 0x3FF) }
}

/// Wait for the display to start `n` new frames (so double-buffered writes have landed).
fn wait_frames(mmio: u64, n: u32) {
    let start = rd(mmio, PIPE_FRMCOUNT_A);
    for _ in 0..200 {
        if rd(mmio, PIPE_FRMCOUNT_A).wrapping_sub(start) >= n {
            return;
        }
        crate::sched::sleep_ms(1);
    }
}

/// Re-arm plane A's double-buffered registers (buffer split, watermarks): writing its
/// surface address does that. Under the frame clock's lock so we can't undo a swap.
fn arm_plane_a(mmio: u64) {
    let _g = FRAMES.lock();
    wr(mmio, PLANE_SURF_A, rd(mmio, PLANE_SURF_A));
}

/// `gpu cursor on|off|(info)`.
pub fn cursor(cmd: &str) -> String {
    init();
    let mmio = MMIO.load(Ordering::Relaxed);
    let Some(p) = find().filter(|_| mmio != 0) else { return String::from("gpu: no Intel GPU (pointer drawn by the processor)") };
    match cmd {
        "on" => match cursor_on(&p, mmio) {
            Ok(s) => s,
            Err(e) => format!("cursor: not switched on: {e}"),
        },
        "off" => cursor_off(mmio),
        _ => format!(
            "cursor: {}; plane A buffer {} wm{} trans {:#x}; cursor buffer {} wm{} trans {:#x}; ctl {:#x} base {:#x} live {:#x} pos {:#x}; pipe A status {:#x}",
            if CUR_ON.load(Ordering::Relaxed) { "GPU draws the pointer" } else { "processor draws the pointer" },
            buf_text(rd(mmio, PLANE_BUF_CFG_A)),
            wm_text(mmio, PLANE_WM_1_A),
            rd(mmio, PLANE_WM_TRANS_1_A),
            buf_text(rd(mmio, CUR_BUF_CFG_A)),
            wm_text(mmio, CUR_WM_A),
            rd(mmio, CUR_WM_TRANS_A),
            rd(mmio, CUR_CTL_A),
            rd(mmio, CUR_BASE_A),
            rd(mmio, CUR_SURFLIVE_A),
            rd(mmio, CUR_POS_A),
            rd(mmio, DE_PIPE_ISR_A),
        ),
    }
}

fn cursor_on(p: &Pci, mmio: u64) -> Result<String, String> {
    if CUR_ON.load(Ordering::Acquire) {
        return Ok(String::from("cursor: already on"));
    }
    if rd(mmio, PLANE_CTL_A) & 1 << 31 == 0 {
        return Err(String::from("plane A is off"));
    }
    let base = rd(mmio, CUR_BASE_A) as u64;
    if rd(mmio, CUR_CTL_A) & 0x27 != 0 && (CUR_GGTT_FROM..B_GGTT).contains(&base) {
        // Ours, still on from before a warm restart: switch it off and start over.
        wr(mmio, CUR_CTL_A, 0);
        wr(mmio, CUR_BASE_A, base as u32);
        wait_frames(mmio, 2);
    }
    if rd(mmio, CUR_CTL_A) & 0x27 != 0 {
        return Err(format!("the firmware is already using the cursor plane (ctl {:#x})", rd(mmio, CUR_CTL_A)));
    }
    let mut guard = CURSOR.lock();
    // Image memory + global table window (a few pages, 256 KiB aligned).
    let (gtt, entries) = ggtt(p, mmio);
    let pages = (CURSOR_SIDE * CURSOR_SIDE * 4).div_ceil(4096) as u64;
    let scratch = scratch_entry(gtt, entries);
    let real = |v: u64| v & 1 != 0 && v & 0xFFE == 0 && v >> 36 == 0 && Some(v) != scratch;
    let ours = |a: u64| real(gtt_read(gtt, a)) && (1..pages).all(|k| gtt_read(gtt, a + k) == gtt_read(gtt, a) + k * 4096);
    let mut first = CUR_GGTT_FROM / 4096;
    loop {
        if first + pages > B_GGTT / 4096 {
            return Err(String::from("no free room in the global GPU table"));
        }
        if ours(first) {
            break;
        }
        match (first..first + pages).rev().find(|&i| real(gtt_read(gtt, i))) {
            None => break,
            Some(i) => first = (i + 1).next_multiple_of(64),
        }
    }
    let phys = alloc_pages(pages).ok_or("out of memory")?;
    // SAFETY: our new, identity-mapped pages.
    unsafe { core::ptr::write_bytes(phys as *mut u8, 0, (pages * 4096) as usize) };
    for k in 0..pages {
        // SAFETY: inside the table; checked unused above.
        unsafe { gtt.add((first + k) as usize).write_volatile((phys + k * 4096) | 1) };
    }
    wr(mmio, GFX_FLSH_CNTL, 1);
    let _ = rd(mmio, GFX_FLSH_CNTL);

    // Display buffer: the cursor needs its own slice. Take free blocks at the end if
    // the firmware left any, otherwise the last 32 of plane A's.
    let plane_buf = rd(mmio, PLANE_BUF_CFG_A);
    let mut c = Cursor {
        ggtt: (first * 4096) as u32,
        phys,
        saved_plane_buf: plane_buf,
        saved_plane_wm: [0; 9],
        saved_cur_buf: rd(mmio, CUR_BUF_CFG_A),
        saved_cur_wm: [0; 9],
    };
    for l in 0..8 {
        c.saved_plane_wm[l] = rd(mmio, PLANE_WM_1_A + 4 * l as u64);
        c.saved_cur_wm[l] = rd(mmio, CUR_WM_A + 4 * l as u64);
    }
    c.saved_plane_wm[8] = rd(mmio, PLANE_WM_TRANS_1_A);
    c.saved_cur_wm[8] = rd(mmio, CUR_WM_TRANS_A);
    let (pstart, pend) = (plane_buf & 0x3FF, (plane_buf >> 16) & 0x3FF); // end inclusive
    if plane_buf == 0 || pend < pstart + 2 * CURSOR_BLOCKS {
        return Err(format!("plane A's display buffer is odd ({})", buf_text(plane_buf)));
    }
    let mut note = String::new();
    let (cstart, cend) = if DDB_BLOCKS - 1 - pend >= CURSOR_BLOCKS {
        note += "free blocks after plane A";
        (DDB_BLOCKS - CURSOR_BLOCKS, DDB_BLOCKS - 1)
    } else {
        // Shrink plane A first (and drop any of its watermark levels that no longer
        // fit), let that land, then give the freed blocks to the cursor.
        let new_end = pend - CURSOR_BLOCKS;
        let size = new_end - pstart + 1;
        let mut dropped = 0;
        for l in 0..9u64 {
            let reg = if l == 8 { PLANE_WM_TRANS_1_A } else { PLANE_WM_1_A + 4 * l };
            let v = rd(mmio, reg);
            if v & WM_ENABLE != 0 && v & WM_BLOCKS >= size {
                wr(mmio, reg, v & !WM_ENABLE);
                dropped += 1;
            }
        }
        wr(mmio, PLANE_BUF_CFG_A, new_end << 16 | pstart);
        arm_plane_a(mmio);
        wait_frames(mmio, 2);
        note += &format!("plane A buffer {} -> {}, {} watermark levels dropped", buf_text(plane_buf), buf_text(new_end << 16 | pstart), dropped);
        (new_end + 1, pend)
    };
    // Cursor watermarks: on for each level plane A has on (a level only counts when
    // every plane has it), generous but inside its 32 blocks.
    for l in 0..8u64 {
        let on = rd(mmio, PLANE_WM_1_A + 4 * l) & WM_ENABLE != 0;
        wr(mmio, CUR_WM_A + 4 * l, if on { WM_ENABLE | 8 << 14 | (CURSOR_BLOCKS - 1) } else { 0 });
    }
    wr(mmio, CUR_WM_TRANS_A, 0);
    wr(mmio, CUR_BUF_CFG_A, cend << 16 | cstart);
    wr(mmio, CUR_CTL_A, 0);
    wr(mmio, CUR_POS_A, 0);
    wr(mmio, CUR_BASE_A, c.ggtt);
    wait_frames(mmio, 2);
    CUR_BASE_VAL.store(c.ggtt, Ordering::Relaxed);
    CUR_IMAGE.store(phys, Ordering::Relaxed);
    CUR_SHOWN.store(false, Ordering::Relaxed);
    CUR_ON.store(true, Ordering::Release);
    let entered = crate::framebuffer::with_console(|con| con.enter_hw_cursor(phys as *mut u32, CURSOR_SIDE)).unwrap_or(false);
    let ggtt_addr = c.ggtt;
    *guard = Some(c);
    drop(guard);
    if !entered {
        // Portrait: the plane stays ready; the pointer moves over when we're back.
        return Ok(format!("cursor: ready ({note}); the screen is rotated, so the processor keeps drawing the pointer until landscape"));
    }
    wait_frames(mmio, 2);
    let live = rd(mmio, CUR_SURFLIVE_A);
    Ok(format!(
        "cursor: on, the display draws the pointer (image at {:#x}, buffer {}, {note}); live {:#x}{}",
        ggtt_addr,
        buf_text(rd(mmio, CUR_BUF_CFG_A)),
        live,
        if live & !0xFFF == ggtt_addr { "" } else { " (not latched yet)" }
    ))
}

fn cursor_off(mmio: u64) -> String {
    let mut g = CURSOR.lock();
    let Some(c) = g.take() else { return String::from("cursor: already off") };
    crate::framebuffer::with_console(|con| con.leave_hw_cursor());
    CUR_ON.store(false, Ordering::Release);
    CUR_SHOWN.store(false, Ordering::Relaxed);
    wr(mmio, CUR_CTL_A, 0);
    wr(mmio, CUR_BASE_A, c.ggtt);
    wait_frames(mmio, 2);
    // Give the blocks back: cursor first, then plane A's old split and watermarks.
    for l in 0..8 {
        wr(mmio, CUR_WM_A + 4 * l as u64, c.saved_cur_wm[l]);
    }
    wr(mmio, CUR_WM_TRANS_A, c.saved_cur_wm[8]);
    wr(mmio, CUR_BUF_CFG_A, c.saved_cur_buf);
    wr(mmio, CUR_BASE_A, 0);
    wait_frames(mmio, 2);
    for l in 0..8 {
        wr(mmio, PLANE_WM_1_A + 4 * l as u64, c.saved_plane_wm[l]);
    }
    wr(mmio, PLANE_WM_TRANS_1_A, c.saved_plane_wm[8]);
    wr(mmio, PLANE_BUF_CFG_A, c.saved_plane_buf);
    arm_plane_a(mmio);
    let _ = c.phys; // pages stay allocated (a later `on` takes new ones; tiny)
    String::from("cursor: off, the processor draws the pointer again")
}
