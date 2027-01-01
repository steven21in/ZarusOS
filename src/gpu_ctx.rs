//! Many GPU contexts on the render engine: our compositor's (gpu_render.rs) and one
//! per program (the 3D driver's, each with its own 48-bit GPU address space).
//!
//! One scheduler feeds the engine. It writes up to two contexts at a time into the
//! execlist port (ELSP) and reads the engine's context status buffer (CSB) to learn
//! when a context has finished and been saved, and only then sends the next pair.
//! It never sends a context that is already in the port (no "lite restore"), and never
//! interrupts one that runs (no preemption): a program's batch runs to its end, or
//! until the hang limit, when the engine is reset, that context is banned (its later
//! submits fail with EIO) and everyone else's work is sent again.
//! Our compositor's work goes first whenever the port is free.
//!
//! Nothing here uses GPU interrupts: whoever waits (the compositor, `HwContext::wait`,
//! and a small "gpu-ctx" thread while programs' work is queued) polls the scheduler.
//!
//! Locks: ENGINE -> RENDER -> SCHED (innermost). Nothing sleeps holding SCHED.
//!
//! Context descriptor, CSB events, the context image and the per-batch command
//! sequence follow i915 (MIT licence, Copyright Intel Corporation; see NOTICE):
//! lrc_descriptor, process_csb, gen8_emit_bb_start, gen8_emit_flush_rcs,
//! gen8_emit_fini_breadcrumb_rcs, __lrc_init_regs (ASSIGN_CTX_PML4).

use super::*;
use alloc::collections::VecDeque;

/// Programs' contexts at once (slots 1..=MAX_CLIENTS; slot 0 is the compositor).
pub const MAX_CLIENTS: usize = 64;
pub(super) const COMP: usize = 0;
/// A program's batch that runs longer than this is a hang.
pub const HANG_US: u64 = 2_000_000;

/// Global GPU table window for programs' contexts: one block of 32 pages per slot.
/// Block 0 is shared (engine status page, done counters, scratch), blocks 1..=64 one
/// context each (ring + context image). Searched from here, below picture B's.
const POOL_GGTT_FROM: u64 = 0x3800_0000;
const SLOT_PAGES: u64 = 32;
const POOL_PAGES: u64 = (MAX_CLIENTS as u64 + 1) * SLOT_PAGES;
/// In each block, pages 0 and 1 are spare and swapped in the table, so other users'
/// "is this my old window?" check (one even run of pages) never matches ours.
const P_RING: u64 = 2;
const P_CTX: u64 = P_RING + RING_PAGES;
/// Block 0: engine status page (when no compositor set one), done counters, scratch.
const H_HWSP: u64 = 2;
const H_SEQ: u64 = 3;
const H_SCRATCH: u64 = 4;

/// Context status buffer: 6 entries of (status, context id) in registers.
const CSB_BUF: u64 = 0x370;
const CSB_ENTRIES: u32 = 6;
const CSB_PREEMPTED: u32 = 1 << 1;
const CSB_COMPLETE: u32 = 1 << 4;
/// Port contexts all done but no CSB event for this long: take them as switched out.
const CSB_GRACE_US: u64 = 2000;

/// R_PWR_CLK_STATE's value in the context image.
const CTX_PWR_CLK: usize = 0x43;
/// Context descriptor bits (Gen8+): valid, addressing mode, privileged ring.
const DESC_VALID: u64 = 1;
const DESC_LEGACY_64B: u64 = 3 << 3;
const DESC_PRIVILEGE: u64 = 1 << 8;
const DESC_FORCE_RESTORE: u64 = 1 << 2;
/// RING_MI_MODE: the command streamer has stopped (after STOP_RING).
const MODE_IDLE: u32 = 1 << 9;
/// Programs' context ids (descriptor bits 32+, and what the CSB reports).
const CLIENT_ID_BASE: u64 = 0x100;

const MI_BATCH_BUFFER_START_PPGTT: u32 = mi(0x31, 1) | 1 << 8;
const MI_BATCH_BUFFER_END: u32 = mi(0x0A, 0);
const MI_STORE_DATA_IMM: u32 = mi(0x20, 2);
const PC_VF_INVALIDATE: u32 = 1 << 4;

/// Why a wait ended without the work done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hang {
    /// The time given ran out; the work may still finish.
    TimedOut,
    /// The GPU hung on this context's work: the engine was reset, the context banned.
    Reset,
}

impl Hang {
    /// The Linux errno an ioctl returns for it (ETIME, EIO).
    pub fn errno(self) -> i32 {
        match self {
            Hang::TimedOut => 62,
            Hang::Reset => 5,
        }
    }
}

/// The Linux errno for an error from `HwContext::new`/`submit` (its "EXXX:" prefix).
pub fn errno_of(msg: &str) -> i32 {
    match msg.split(':').next().unwrap_or("") {
        "EAGAIN" => 11,
        "EINVAL" => 22,
        "ENOMEM" => 12,
        "ENOSPC" => 28,
        "ENODEV" => 19,
        _ => 5,
    }
}

struct Slot {
    desc: u64,
    /// CPU address of the context's register page (page 1 of the image).
    regs: u64,
    /// CPU address of its done counter: u64 for programs, u32 for the compositor.
    seq_at: u64,
    wide: bool,
    /// Where its commands end; commands added since it was last sent.
    tail: u32,
    dirty: bool,
    /// Programs: where the oldest unfinished work starts in the ring.
    head_mark: u32,
    /// Last sequence number given out.
    want: u64,
    /// The counter value its last send to the engine finishes at.
    sent: u64,
    /// Never run yet: the engine must not load the (empty) render state.
    first: bool,
    queued: bool,
    banned: bool,
    /// The last number that really finished before the ban.
    ban_seq: u64,
    limit_us: u64,
    /// Programs: (number, ring end) of work not yet seen done, for ring room.
    pending: VecDeque<(u64, u32)>,
    /// Programs: CPU address of the ring.
    ring: u64,
}

impl Slot {
    fn done_value(&self) -> u64 {
        // SAFETY: the slot's done counter (our status memory; the GPU writes it).
        unsafe {
            if self.wide {
                (self.seq_at as *const u64).read_volatile()
            } else {
                (self.seq_at as *const u32).read_volatile() as u64
            }
        }
    }

    fn done(&self) -> bool {
        self.reached(self.want)
    }

    /// Has the work sent to the engine so far finished? (Commands queued since then
    /// may still wait their turn.)
    fn sent_done(&self) -> bool {
        self.reached(self.sent)
    }

    fn reached(&self, v: u64) -> bool {
        if self.wide {
            self.done_value() >= v
        } else {
            (self.done_value() as u32).wrapping_sub(v as u32) as i32 >= 0
        }
    }
}

struct Sched {
    mmio: u64,
    started: bool,
    hwsp_g: u32,
    /// Last CSB entry we read (0..5).
    csb_head: u32,
    ports: [Option<usize>; 2],
    /// When ports[0] started (as far as we know), and when all port work was first
    /// seen done (0: not yet).
    since: u64,
    done_at: u64,
    queue: VecDeque<usize>,
    slots: Vec<Option<Slot>>,
    /// Programs' window: memory (physical) and GPU address; 0 = not set up.
    pool: u64,
    pool_g: u32,
    resets: u32,
    bans: u32,
    csb_missed: u32,
    csb_odd: u32,
    /// Last trouble (a program's hang), for `gpu ctx`. Not `record_failure`: that
    /// turns the copy engine off, and a program's bad batch is no reason to.
    last: String,
}

static SCHED: Mutex<Option<Sched>> = Mutex::new(None);
/// The poll thread runs (programs' work queued or on the engine).
static POLLER: AtomicBool = AtomicBool::new(false);

fn us_since(t: u64) -> u64 {
    crate::time::rdtsc().saturating_sub(t) / (crate::time::tsc_per_ms() / 1000).max(1)
}

fn state(g: &mut Option<Sched>, mmio: u64) -> &mut Sched {
    g.get_or_insert_with(|| Sched {
        mmio,
        started: false,
        hwsp_g: 0,
        csb_head: CSB_ENTRIES - 1,
        ports: [None, None],
        since: 0,
        done_at: 0,
        queue: VecDeque::new(),
        slots: (0..=MAX_CLIENTS).map(|_| None).collect(),
        pool: 0,
        pool_g: 0,
        resets: 0,
        bans: 0,
        csb_missed: 0,
        csb_odd: 0,
        last: String::new(),
    })
}

/// Write a fresh render context image at `ctx` (R_CTX_PAGES pages; page 1 holds the
/// registers): ring at `ring_g`, page directories `pdp` (48-bit: [PML4, 0, 0, 0]).
pub(super) fn fill_image(ctx: u64, ring_g: u32, pdp: [u64; 4]) {
    let r = (ctx + 4096) as *mut u32;
    // SAFETY: the caller's context pages, identity mapped, not on the engine.
    unsafe {
        core::ptr::write_bytes(ctx as *mut u8, 0, (R_CTX_PAGES * 4096) as usize);
        let mut i = 0usize;
        for (skip, list, posted) in GEN9_RCS_REGS {
            i += skip;
            r.add(i).write(mi(0x22, 2 * list.len() as u32 - 1) | if *posted { 1 << 12 } else { 0 });
            i += 1;
            for reg in list.iter() {
                r.add(i).write((RCS + *reg as u64) as u32);
                i += 2;
            }
        }
        r.add(CTX_CONTROL).write(masked_on(1 << 3) | masked_on(1) | masked_off(1 << 2 | 1 << 1));
        r.add(CTX_RING_HEAD).write(0);
        r.add(CTX_RING_TAIL).write(0);
        r.add(CTX_RING_START).write(ring_g);
        r.add(CTX_RING_CTL).write((RING_BYTES - 4096) & 0x1F_F000 | 1);
        for (k, (lo, hi)) in CTX_PDP.iter().enumerate() {
            r.add(*lo).write(pdp[k] as u32);
            r.add(*hi).write((pdp[k] >> 32) as u32);
        }
        r.add(CTX_MI_MODE).write(masked_off(STOP_RING));
        // All 8 execution units of each subslice, always: render power gating can leave
        // them partly on otherwise (i915 intel_sseu_make_rpcs).
        r.add(CTX_PWR_CLK).write(1 << 31 | 8 << 4 | 8);
    }
}

/// Gen9 / Kaby Lake global workarounds, as i915 applies them (MIT; intel_workarounds.c
/// gen9_gt_workarounds_init, kbl_gt_workarounds_init, rcs_engine_wa_init). Kept out:
/// the compressed-surface hash bits (0x7014 bit 13, 0xE194 bit 8, 0x4DDC), which must
/// match the display engine, stepping-specific ones and L3 tuning (0xB008/B118/B11C). Inside forcewake; called again
/// after each reset.
fn gt_workarounds(m: u64) {
    let set = |r: u64, on: u32, off: u32| wr(m, r, (rd(m, r) & !off) | on);
    set(0x4090, 1 << 8 | 1 << 25, 0); // GAM_ECOCHK: WaEnableGapsTsvCreditFix, HSW_ECOCHK_ARB_PRIO_SOL
    set(0x940C, 1 << 14, 0); // GEN8_UCGCTL4 (WaDisableGafsUnitClkGating)
    set(0x4AB0, 1 << 18, 0); // GAMT_ECO_REG_RW_IA (WaInPlaceDecompressionHang)
    wr(m, 0x20D4, masked_on(1 << 2)); // GEN9_CSFE_CHICKEN1_RCS (WaContextSwitchWithConcurrentTLBInvalidate)
}

/// The context workarounds i915 writes at the start of each new context
/// (gen9_ctx_workarounds_init + kbl_ctx_workarounds_init): masked registers saved in
/// the context image. (register, bits to set, bits to clear)
const CTX_WA: [(u32, u32, u32); 8] = [
    (0x7300, 1 << 15 | 1 << 5 | 1 << 4, 0), // HDC_CHICKEN0: non-coherent, no fetch when masked
    (0xE4F0, 1 << 15 | 1 << 8, 0),          // GEN8_ROW_CHICKEN
    (0x7004, 1 << 6 | 1 << 1, 0),           // CACHE_MODE_1
    (0xE188, 0, 1 << 3),                    // GEN9_HALF_SLICE_CHICKEN5 (WaCcsTlbPrefetchDisable)
    (0xE184, 1 << 1, 0),                    // HALF_SLICE_CHICKEN3
    (0xE180, 1 << 13, 0),                   // HALF_SLICE_CHICKEN2
    (0xE100, 1 << 4, 0),                    // HALF_SLICE_CHICKEN1
    (0xE194, 1 << 4 | 1 << 2, 0),           // GEN9_HALF_SLICE_CHICKEN7
];

fn ctx_wa_cmds() -> Vec<u32> {
    let mut v = alloc::vec![mi(0x22, 2 * CTX_WA.len() as u32 - 1)];
    for (r, on, off) in CTX_WA {
        v.push(r);
        v.push((on | off) << 16 | on);
    }
    // MOCS (i915 GEN9 table, MIT): 0 uncached, 1 as the page table says, 2 cached in
    // LLC/eLLC and L3; unused entries as 1. anv uses 1 and 2. The render engine's
    // GFX_MOCS are saved in the context; the L3 ones are global (written the same).
    const UC: u32 = 1 | 2 << 2;
    const PTE: u32 = 3 << 4;
    const WB: u32 = 3 | 2 << 2 | 3 << 4;
    const L3_UC: u32 = 1 << 4;
    const L3_WB: u32 = 3 << 4;
    let ctl = |i: u32| match i { 0 => UC, 2 => WB, _ => PTE };
    let l3 = |i: u32| if i == 0 { L3_UC } else { L3_WB };
    v.push(mi(0x22, 2 * MOCS_ENTRIES - 1));
    for i in 0..MOCS_ENTRIES {
        v.push(0xC800 + i * 4);
        v.push(ctl(i));
    }
    v.push(mi(0x22, 2 * (MOCS_ENTRIES / 2) - 1));
    for i in 0..MOCS_ENTRIES / 2 {
        v.push(0xB020 + i * 4);
        v.push(l3(2 * i) | l3(2 * i + 1) << 16);
    }
    if v.len() % 2 == 1 {
        v.push(MI_NOOP);
    }
    v
}

/// Gen9 MOCS table size (i915 GEN9_NUM_MOCS_ENTRIES).
const MOCS_ENTRIES: u32 = 62;

/// The GT's automatic RC6 and power gating, on since start-up (power.rs), go off for good
/// at the first program's context. i915 allows none on Gen9 while there is work, and
/// enters RC6 by hand only (its RC6 context corruption workaround). On 2026-12-30 the
/// Surface stopped dead within 19 s of their coming back on after a program had ended.
/// `gpu rc6 on|off` switches them, to test that.
static RC6_OFF: AtomicBool = AtomicBool::new(false);
const GEN6_RC_CONTROL: u64 = 0xA090;
const GEN9_PG_ENABLE: u64 = 0xA210;

/// What the chip says about its power saving: control, power gating, the saved state's
/// health (0: corrupted, i915 pctx_corrupted) and place, the reserved memory it lies in.
fn rc6_state(m: u64) -> String {
    let regs = [("control", GEN6_RC_CONTROL), ("power gating", GEN9_PG_ENABLE), ("saved state", 0x8504), ("at", 0xD48), ("reserved memory", 0x10_82C0)];
    forcewake(m, || regs.iter().map(|(n, r)| format!("{n} {:#x}", rd(m, *r))).collect::<Vec<_>>().join(", ")).unwrap_or_else(|e| e)
}

fn rc6_off(m: u64) {
    if !RC6_OFF.swap(true, Ordering::AcqRel) {
        crate::println!("[gpu] power saving before: {}", rc6_state(m));
        let _ = forcewake(m, || {
            wr(m, GEN9_PG_ENABLE, 0);
            wr(m, GEN6_RC_CONTROL, 0);
        });
        crate::println!("[gpu] graphics power saving (RC6) off until the next start: a program uses the chip");
    }
}

/// `gpu rc6 [on|nopg|off]` (nopg: on, but without the finer power gating).
pub fn rc6_command(what: &str) -> String {
    init();
    let m = MMIO.load(Ordering::Relaxed);
    if m == 0 {
        return String::from("no Intel GPU");
    }
    match what {
        "on" | "nopg" => {
            RC6_OFF.store(false, Ordering::Release);
            let _ = forcewake(m, || {
                // As power.rs sets it: HW control | EI mode 1 | RC6, render+media gating.
                wr(m, GEN6_RC_CONTROL, 1 << 31 | 1 << 27 | 1 << 18);
                wr(m, GEN9_PG_ENABLE, if what == "on" { 0b11 } else { 0 });
            });
        }
        "off" => rc6_off(m),
        _ => {}
    }
    format!("graphics power saving (RC6): {}", rc6_state(m))
}

/// Engine registers for execlists (as Render::start did), and the CSB pointers back to
/// "nothing read" (the engine writes entry 0 next after a reset).
fn engine_regs(s: &mut Sched) -> Result<(), String> {
    let m = s.mmio;
    let hwsp = s.hwsp_g;
    let head = forcewake(m, || {
        wr(m, RCS + RING_HWSTAM, !0);
        wr(m, RCS + RING_IMR, !0);
        wr(m, RCS + RING_MODE, masked_on(GFX_RUN_LIST_ENABLE));
        wr(m, RCS + RING_MI_MODE, masked_off(STOP_RING));
        wr(m, RCS + RING_HWS_PGA, hwsp);
        let _ = rd(m, RCS + RING_HWS_PGA);
        gt_workarounds(m);
        let last = CSB_ENTRIES - 1;
        wr(m, RCS + RING_CSB_PTR, (0x0707 << 16) | last << 8 | last);
        let wp = rd(m, RCS + RING_CSB_PTR) & 7;
        if wp < CSB_ENTRIES { wp } else { last }
    })?;
    s.csb_head = head;
    s.started = true;
    Ok(())
}

/// Set up the engine for execlists with `hwsp_g` as its status page. While contexts
/// are on the engine or queued this changes nothing (it is already running).
pub(super) fn start_engine(mmio: u64, hwsp_g: u32) -> Result<(), String> {
    let mut g = SCHED.lock();
    let s = state(&mut g, mmio);
    if s.started && (s.ports[0].is_some() || !s.queue.is_empty()) {
        return Ok(());
    }
    s.hwsp_g = hwsp_g;
    engine_regs(s)
}

/// The compositor's context: its descriptor, register page and done counter (u32).
pub(super) fn register_comp(mmio: u64, desc: u64, regs: u64, seq_at: u64) {
    let mut g = SCHED.lock();
    let s = state(&mut g, mmio);
    s.slots[COMP] = Some(Slot {
        desc,
        regs,
        seq_at,
        wide: false,
        tail: 0,
        dirty: false,
        head_mark: 0,
        want: 0,
        sent: 0,
        first: true,
        queued: false,
        banned: false,
        ban_seq: 0,
        limit_us: 100_000,
        pending: VecDeque::new(),
        ring: 0,
    });
}

/// The compositor is about to rewrite its context: wait (briefly) until the engine
/// has let go of it, then forget it was ever run.
pub(super) fn comp_forget() {
    for _ in 0..1000 {
        {
            let mut g = SCHED.lock();
            let Some(s) = g.as_mut() else { return };
            kick(s);
            if !s.ports.contains(&Some(COMP)) {
                s.queue.retain(|&k| k != COMP);
                if let Some(c) = s.slots[COMP].as_mut() {
                    (c.first, c.queued, c.tail, c.dirty) = (true, false, 0, false);
                }
                return;
            }
        }
        crate::time::busy_wait_us(50);
    }
    // Still in the port after 50 ms: the engine is stuck. Take it out anyway; the
    // caller resets or rewrites.
    let mut g = SCHED.lock();
    if let Some(s) = g.as_mut() {
        for p in s.ports.iter_mut() {
            if *p == Some(COMP) {
                *p = None;
            }
        }
        if s.ports[0].is_none() {
            s.ports = [s.ports[1], None];
        }
        if let Some(c) = s.slots[COMP].as_mut() {
            (c.first, c.queued, c.tail, c.dirty) = (true, false, 0, false);
        }
    }
}

/// Queue the compositor's commands (ring end `tail`, done when its counter reads
/// `seq`), first in line, and send them if the engine is free.
pub(super) fn comp_submit(tail: u32, seq: u32, limit_us: u64) -> Result<(), String> {
    let mut g = SCHED.lock();
    let s = g.as_mut().ok_or("render scheduler not set up")?;
    if !s.started {
        return Err(String::from("render engine not started"));
    }
    let c = s.slots[COMP].as_mut().ok_or("compositor context not registered")?;
    c.tail = tail;
    c.dirty = true;
    c.want = seq as u64;
    c.limit_us = limit_us;
    if !c.queued && !s.ports.contains(&Some(COMP)) {
        c.queued = true;
        s.queue.push_front(COMP);
    }
    kick(s);
    Ok(())
}

/// How long the compositor's context has been running on the engine (first in the
/// port), in microseconds; None while it waits its turn.
pub(super) fn comp_on_engine_us() -> Option<u64> {
    let g = SCHED.lock();
    let s = g.as_ref()?;
    if s.ports[0] == Some(COMP) {
        return Some(us_since(s.since));
    }
    let queued = s.ports[1] == Some(COMP) || s.slots[COMP].as_ref().is_some_and(|c| c.queued);
    // Neither queued nor in the port, yet not done: lost (counts as running).
    if queued { None } else { Some(us_since(s.since)) }
}

/// Read new CSB events, take switched-out contexts out of the port, send more work,
/// and catch programs' hangs.
pub(super) fn poll() {
    let mut g = SCHED.lock();
    if let Some(s) = g.as_mut() {
        kick(s);
    }
}

fn kick(s: &mut Sched) {
    if !s.started || (s.ports[0].is_none() && s.queue.is_empty()) {
        return;
    }
    let m = s.mmio;
    let _ = forcewake(m, || {
        if s.ports[0].is_some() {
            read_csb(s);
        }
        if s.ports[0].is_none() {
            send(s);
        }
    });
    let Some(k) = s.ports[0] else { return };
    // Everything in the port finished but the engine said nothing: after a grace
    // period take them out anyway (the context save is long over).
    // (What was sent, not what has been queued since: new commands for a context still
    // in the port mustn't hide that its sent work is over.)
    let all_done = s.ports.iter().flatten().all(|&p| s.slots[p].as_ref().is_none_or(|c| c.sent_done()));
    if all_done {
        if s.done_at == 0 {
            s.done_at = crate::time::rdtsc();
        } else if us_since(s.done_at) > CSB_GRACE_US {
            s.csb_missed += 1;
            while s.ports[0].is_some() {
                retire_port0(s);
            }
            let _ = forcewake(m, || send(s));
        }
        return;
    }
    s.done_at = 0;
    // A program's batch running too long: reset the engine, ban the context.
    if k != COMP {
        let over = s.slots[k].as_ref().is_some_and(|c| !c.done() && us_since(s.since) > c.limit_us);
        if over {
            let why = reset_locked(s, k);
            s.last = format!("program context {k} hung; {why}");
            let _ = forcewake(m, || send(s));
        }
    }
}

/// Take the context in port 0 out (it switched out); queue it again if it has more.
fn retire_port0(s: &mut Sched) {
    let Some(k) = s.ports[0] else { return };
    s.ports = [s.ports[1], None];
    s.since = crate::time::rdtsc();
    s.done_at = 0;
    if let Some(c) = s.slots[k].as_mut() {
        c.first = false;
        if c.dirty && !c.banned && !c.queued {
            c.queued = true;
            if k == COMP {
                s.queue.push_front(k);
            } else {
                s.queue.push_back(k);
            }
        }
    }
}

/// New CSB entries (inside forcewake).
fn read_csb(s: &mut Sched) {
    let m = s.mmio;
    let wp = rd(m, RCS + RING_CSB_PTR) & 7;
    if wp >= CSB_ENTRIES {
        return;
    }
    let mut head = s.csb_head.min(CSB_ENTRIES - 1);
    while head != wp {
        head = (head + 1) % CSB_ENTRIES;
        let status = rd(m, RCS + CSB_BUF + head as u64 * 8);
        let id = rd(m, RCS + CSB_BUF + head as u64 * 8 + 4);
        if status & (CSB_COMPLETE | CSB_PREEMPTED) == 0 {
            continue;
        }
        if port_id(s, 0) == Some(id) {
            retire_port0(s);
        } else if port_id(s, 1) == Some(id) {
            // Port 0's event went missing; both are out now.
            s.csb_odd += 1;
            retire_port0(s);
            retire_port0(s);
        } else {
            // An id we don't know: events come in order, so it is port 0's
            // (as i915 reads them, without comparing ids).
            s.csb_odd += 1;
            retire_port0(s);
        }
    }
    s.csb_head = head;
    wr(m, RCS + RING_CSB_PTR, (0x0700 << 16) | head << 8);
}

/// The context id (descriptor bits 32+) of what is in port `i`.
fn port_id(s: &Sched, i: usize) -> Option<u32> {
    s.ports[i].and_then(|k| s.slots[k].as_ref()).map(|c| (c.desc >> 32) as u32)
}

/// Send up to two queued contexts (inside forcewake; the port is empty).
fn send(s: &mut Sched) {
    let mut pick: [Option<usize>; 2] = [None, None];
    let mut n = 0;
    // The compositor first, then programs in order.
    if let Some(i) = s.queue.iter().position(|&k| k == COMP) {
        s.queue.remove(i);
        pick[0] = Some(COMP);
        n = 1;
    }
    while n < 2 {
        let Some(k) = s.queue.pop_front() else { break };
        let Some(c) = s.slots[k].as_mut() else { continue };
        c.queued = false;
        if c.banned || !c.dirty {
            continue;
        }
        pick[n] = Some(k);
        n += 1;
    }
    if n == 0 {
        return;
    }
    let mut desc = [0u64; 2];
    for (i, p) in pick.iter().enumerate() {
        let Some(k) = *p else { continue };
        let c = s.slots[k].as_mut().unwrap();
        c.queued = false;
        let r = c.regs as *mut u32;
        // SAFETY: the context's register page; the engine isn't using it (not in the
        // port, and its last switch-out was reported).
        unsafe {
            r.add(CTX_RING_TAIL).write(c.tail);
            let ctl = if c.first { masked_on(1 << 3) | masked_on(1) | masked_off(1 << 2 | 1 << 1) } else { masked_on(1 << 3) | masked_off(1 | 1 << 2 | 1 << 1) };
            r.add(CTX_CONTROL).write(ctl);
        }
        c.dirty = false;
        c.sent = c.want;
        // A context's first run (or a slot used again): make the engine load the image
        // from memory rather than take it for the one it may still hold (i915
        // CTX_DESC_FORCE_RESTORE).
        desc[i] = if c.first { c.desc | DESC_FORCE_RESTORE } else { c.desc };
    }
    core::sync::atomic::fence(Ordering::SeqCst);
    // SAFETY: drain write-combining buffers before the GPU reads.
    unsafe { core::arch::x86_64::_mm_sfence() };
    let m = s.mmio;
    // Element 1 first, element 0 last (the write of element 0's low half sends both).
    for d in [desc[1], desc[0]] {
        wr(m, RCS + RING_ELSP, (d >> 32) as u32);
        wr(m, RCS + RING_ELSP, d as u32);
    }
    s.ports = pick;
    s.since = crate::time::rdtsc();
    s.done_at = 0;
}

/// Reset the render engine because `suspect` (a slot) seems stuck. The context that
/// was really running unfinished is blamed: a program's is banned, the compositor's
/// just dropped (it rewrites its image). Innocent contexts go back to the queue.
fn reset_locked(s: &mut Sched, suspect: usize) -> String {
    if !s.ports.contains(&Some(suspect)) && s.ports[0].is_some() {
        // Not on the engine: don't reset others' running work for it.
        s.queue.retain(|&k| k != suspect);
        if let Some(c) = s.slots[suspect].as_mut() {
            c.queued = false;
        }
        return String::from("render engine not reset (that context was not on it)");
    }
    // Someone else unfinished in front of the suspect is what really runs.
    let front_undone = s.ports[0].and_then(|k| s.slots[k].as_ref()).is_some_and(|c| !c.done());
    let guilty = if s.ports[0].is_some() && s.ports[0] != Some(suspect) && front_undone { s.ports[0] } else { Some(suspect) };
    let m = s.mmio;
    let hw = forcewake(m, || {
        // Stop the command streamer first: Kaby Lake can hang the whole system if a
        // batch is still progressing when the reset is issued (i915 intel_engine_stop_cs,
        // gen8_engine_reset_prepare).
        wr(m, RCS + RING_MI_MODE, masked_on(STOP_RING));
        let idle = wait_for(m, RCS + RING_MI_MODE, MODE_IDLE, MODE_IDLE, 1_000);
        wr(m, RCS + RING_RESET_CTL, masked_on(1));
        let ready = wait_for(m, RCS + RING_RESET_CTL, 2, 2, 20_000);
        wr(m, GDRST, GRDOM_RENDER);
        let done = wait_for(m, GDRST, GRDOM_RENDER, 0, 50_000);
        wr(m, RCS + RING_RESET_CTL, masked_off(1));
        format!("render engine reset: stopped {idle}, ready {ready}, done {done}")
    })
    .unwrap_or_else(|e| e);
    crate::println!("[gpu] {hw} (stuck: slot {suspect})");
    let ports = s.ports;
    s.ports = [None, None];
    for p in ports.iter().rev() {
        let Some(k) = *p else { continue };
        if Some(k) == guilty {
            continue;
        }
        let Some(c) = s.slots[k].as_mut() else { continue };
        if c.done() {
            // It ran to its end; its image was saved (or holds only finished work).
            c.first = false;
        }
        if c.dirty || !c.done() {
            // Not started (or cut off): send its commands again from the saved head.
            c.dirty = true;
            if !c.queued {
                c.queued = true;
                s.queue.push_front(k);
            }
        }
    }
    let mut what = String::new();
    if let Some(k) = guilty {
        s.queue.retain(|&q| q != k);
        if let Some(c) = s.slots[k].as_mut() {
            c.queued = false;
            if k != COMP {
                c.banned = true;
                c.ban_seq = c.done_value();
                // Everything it was given counts as done (with an error): waiters wake.
                // SAFETY: its done counter.
                unsafe { (c.seq_at as *mut u64).write_volatile(c.want) };
                c.pending.clear();
                s.bans += 1;
                what = format!("; context {k} banned");
            }
        }
    }
    s.resets += 1;
    let regs = match engine_regs(s) {
        Ok(()) => String::new(),
        Err(e) => format!("; restart: {e}"),
    };
    format!("{hw}{what}{regs}")
}

/// Reset the render engine for the compositor (its command timed out). Programs'
/// contexts that weren't to blame carry on.
pub(super) fn reset_engine(suspect: usize) -> String {
    let mut g = SCHED.lock();
    match g.as_mut() {
        Some(s) => reset_locked(s, suspect),
        None => String::from("render scheduler not set up"),
    }
}

/// `gpu ctx`: the scheduler's state.
pub fn stats() -> String {
    let g = SCHED.lock();
    let Some(s) = g.as_ref() else { return String::from("gpu ctx: scheduler not set up") };
    let clients = s.slots.iter().skip(1).filter(|c| c.is_some()).count();
    // The engine's switch-event buffer as it stands (pointer register, then each
    // entry's status/context id), to see what it reports.
    let m = s.mmio;
    let csb = forcewake(m, || {
        let mut t = format!("ptr {:#x} (we read up to {}):", rd(m, RCS + RING_CSB_PTR), s.csb_head);
        for i in 0..CSB_ENTRIES as u64 {
            t += &format!(" {:#x}/{:#x}", rd(m, RCS + CSB_BUF + i * 8), rd(m, RCS + CSB_BUF + i * 8 + 4));
        }
        t
    })
    .unwrap_or_else(|e| e);
    let ids: Vec<String> = s.ports.iter().flatten().filter_map(|&k| s.slots[k].as_ref()).map(|c| format!("{:#x}", c.desc >> 32)).collect();
    format!(
        "gpu ctx: {} contexts of programs, port {:?} (ids {}), queue {}, resets {}, bans {}, CSB missed {} odd {}; CSB {}; last: {}",
        clients,
        s.ports,
        ids.join(" "),
        s.queue.len(),
        s.resets,
        s.bans,
        s.csb_missed,
        s.csb_odd,
        csb,
        if s.last.is_empty() { "none" } else { &s.last }
    )
}

// ---- programs' contexts ----

/// Global table position of page `j` of the window points to memory page perm(j).
fn perm(j: u64) -> u64 {
    if j % SLOT_PAGES < 2 { j ^ 1 } else { j }
}

/// The programs' window in the global GPU table (once; kept for reuse).
fn pool_setup(s: &mut Sched) -> Result<(), String> {
    if s.pool_g != 0 {
        return Ok(());
    }
    let p = find().ok_or("ENODEV: no Intel GPU")?;
    let mmio = s.mmio;
    let (gtt, entries) = ggtt(&p, mmio);
    let scratch = scratch_entry(gtt, entries);
    let real = |v: u64| v & 1 != 0 && v & 0xFFE == 0 && v >> 36 == 0 && Some(v) != scratch;
    // Our own window from before a warm restart: one block of memory, our page order.
    let mine = |a: u64| {
        let b = gtt_read(gtt, a + 1);
        real(b) && (0..POOL_PAGES).all(|j| gtt_read(gtt, a + j) == b + perm(j) * 4096)
    };
    let limit = (B_GGTT / 4096).min(entries);
    let mut first = POOL_GGTT_FROM / 4096;
    loop {
        if first + POOL_PAGES > limit {
            return Err(String::from("ENOSPC: no free room in the global GPU table for programs' contexts"));
        }
        if mine(first) {
            break;
        }
        match (first..first + POOL_PAGES).rev().find(|&i| real(gtt_read(gtt, i))) {
            None => break,
            Some(i) => first = (i + 1).next_multiple_of(64),
        }
    }
    let base = alloc_pages(POOL_PAGES).ok_or("ENOMEM: out of memory")?;
    for j in 0..POOL_PAGES {
        // SAFETY: inside the table; checked unused (or ours) above.
        unsafe { gtt.add((first + j) as usize).write_volatile((base + perm(j) * 4096) | 1) };
    }
    wr(mmio, GFX_FLSH_CNTL, 1);
    let _ = rd(mmio, GFX_FLSH_CNTL);
    s.pool = base;
    s.pool_g = (first * 4096) as u32;
    Ok(())
}

/// A logical render context of a program: its own context image and ring, running in
/// the 48-bit GPU address space whose top table (PML4) is at `pml4_phys`.
pub struct HwContext {
    slot: usize,
    seq_at: u64,
}

impl HwContext {
    pub fn new(pml4_phys: u64) -> Result<HwContext, String> {
        if pml4_phys & 0xFFF != 0 || pml4_phys == 0 {
            return Err(String::from("EINVAL: bad page table address"));
        }
        init();
        let mmio = MMIO.load(Ordering::Relaxed);
        if mmio == 0 || find().is_none() {
            return Err(String::from("ENODEV: no Intel GPU"));
        }
        let mut g = SCHED.lock();
        let s = state(&mut g, mmio);
        pool_setup(s)?;
        if !s.started {
            s.hwsp_g = s.pool_g + (H_HWSP * 4096) as u32;
            engine_regs(s)?;
        }
        let k = (1..=MAX_CLIENTS).find(|&k| s.slots[k].is_none()).ok_or("EAGAIN: all GPU contexts in use")?;
        let blk = k as u64 * SLOT_PAGES * 4096;
        let ring = s.pool + blk + P_RING * 4096;
        let ctx = s.pool + blk + P_CTX * 4096;
        let ring_g = s.pool_g + (blk + P_RING * 4096) as u32;
        let ctx_g = s.pool_g + (blk + P_CTX * 4096) as u32;
        let seq_at = s.pool + H_SEQ * 4096 + k as u64 * 8;
        // SAFETY: the slot's ring and done counter (free slot: not on the engine).
        unsafe {
            core::ptr::write_bytes(ring as *mut u8, 0, RING_BYTES as usize);
            (seq_at as *mut u64).write_volatile(0);
        }
        fill_image(ctx, ring_g, [pml4_phys, 0, 0, 0]);
        let desc = ctx_g as u64 | DESC_PRIVILEGE | DESC_LEGACY_64B | DESC_VALID | (CLIENT_ID_BASE + k as u64) << 32;
        s.slots[k] = Some(Slot {
            desc,
            regs: ctx + 4096,
            seq_at,
            wide: true,
            tail: 0,
            dirty: false,
            head_mark: 0,
            want: 0,
        sent: 0,
            first: true,
            queued: false,
            banned: false,
            ban_seq: 0,
            limit_us: HANG_US,
            pending: VecDeque::new(),
            ring,
        });
        drop(g);
        rc6_off(mmio);
        Ok(HwContext { slot: k, seq_at })
    }

    /// Run the batch at `batch_va` (in this context's address space; `len` bytes,
    /// for checks only) after the previous ones. `flags` is reserved (0). Returns the
    /// number `wait`/`seqno_done` take. Errors start with a Linux errno name
    /// ("EIO:" banned after a hang, "EAGAIN:" ring full, "EINVAL:"); see `errno_of`.
    pub fn submit(&mut self, batch_va: u64, len: u32, flags: u32) -> Result<u64, String> {
        if batch_va & 3 != 0 || batch_va >> 48 != 0 || len == 0 || flags != 0 {
            return Err(String::from("EINVAL: bad batch address, length or flags"));
        }
        let mut g = SCHED.lock();
        let s = g.as_mut().ok_or("ENODEV: no render scheduler")?;
        let seq_g = s.pool_g + (H_SEQ * 4096) as u32 + self.slot as u32 * 8;
        let scratch_g = s.pool_g + (H_SCRATCH * 4096) as u32;
        let in_port = s.ports.contains(&Some(self.slot));
        let c = s.slots[self.slot].as_mut().ok_or("EINVAL: context gone")?;
        if c.banned {
            return Err(String::from("EIO: GPU context banned after a hang"));
        }
        let seq = c.want + 1;
        let flush = PC_CS_STALL | PC_RT_FLUSH | PC_DEPTH_FLUSH | PC_DC_FLUSH;
        let inval = PC_CS_STALL | PC_TLB_INVALIDATE | PC_INVALIDATE | PC_VF_INVALIDATE | PC_QW_WRITE | PC_GLOBAL_GTT;
        let first_cmds = if c.want == 0 { ctx_wa_cmds() } else { Vec::new() };
        let body: [u32; 34] = [
            // Gen9: an empty PIPE_CONTROL before one that invalidates the VF cache.
            PIPE_CONTROL, 0, 0, 0, 0, 0,
            PIPE_CONTROL, inval, scratch_g, 0, 0, 0,
            MI_BATCH_BUFFER_START_PPGTT, batch_va as u32, (batch_va >> 32) as u32,
            PIPE_CONTROL, flush, 0, 0, 0, 0,
            PIPE_CONTROL, PC_CS_STALL | PC_FLUSH_ENABLE | PC_DC_FLUSH | PC_QW_WRITE | PC_GLOBAL_GTT, seq_g, 0, seq as u32, (seq >> 32) as u32,
            MI_NOOP, MI_NOOP, MI_NOOP, MI_NOOP, MI_NOOP, MI_NOOP, MI_NOOP,
        ];
        let mut cmds = first_cmds;
        cmds.extend_from_slice(&body);
        let bytes = (cmds.len() * 4) as u32;
        // Room: the ring from where the oldest unfinished work starts is in use.
        while let Some(&(q, end)) = c.pending.front() {
            if c.done_value() < q {
                break;
            }
            c.head_mark = end;
            c.pending.pop_front();
        }
        let used = if c.pending.is_empty() { 0 } else { (c.tail + RING_BYTES - c.head_mark) % RING_BYTES };
        let free = (RING_BYTES - used).saturating_sub(8);
        let wrap = c.tail + bytes > RING_BYTES;
        let need = if wrap { RING_BYTES - c.tail + bytes } else { bytes };
        if free < need {
            drop(g);
            poll();
            return Err(String::from("EAGAIN: GPU ring full"));
        }
        // SAFETY: inside the slot's ring; the room was checked above.
        unsafe {
            if wrap {
                core::ptr::write_bytes((c.ring + c.tail as u64) as *mut u8, 0, (RING_BYTES - c.tail) as usize);
                c.tail = 0;
            }
            core::ptr::copy_nonoverlapping(cmds.as_ptr(), (c.ring + c.tail as u64) as *mut u32, cmds.len());
        }
        c.tail = (c.tail + bytes) % RING_BYTES;
        c.want = seq;
        c.pending.push_back((seq, c.tail));
        c.dirty = true;
        if !c.queued && !in_port {
            c.queued = true;
            s.queue.push_back(self.slot);
        }
        kick(s);
        drop(g);
        start_poller();
        Ok(seq)
    }

    /// The work numbered `s` (from `submit`) has finished (or was dropped by a ban).
    pub fn seqno_done(&self, s: u64) -> bool {
        if self.read() >= s {
            return true;
        }
        if let Some(mut g) = SCHED.try_lock() {
            if let Some(sc) = g.as_mut() {
                kick(sc);
            }
        }
        self.read() >= s
    }

    /// Wait up to `timeout_us` for work `s`. Short waits spin, longer ones sleep.
    pub fn wait(&self, s: u64, timeout_us: u64) -> Result<(), Hang> {
        let t0 = crate::time::rdtsc();
        let mut looked = 0;
        loop {
            if self.read() >= s {
                let g = SCHED.lock();
                let lost = g.as_ref().and_then(|sc| sc.slots[self.slot].as_ref()).is_some_and(|c| c.banned && s > c.ban_seq);
                return if lost { Err(Hang::Reset) } else { Ok(()) };
            }
            let us = us_since(t0);
            // Poll the scheduler every 20 us while spinning, every round once sleeping.
            if us >= looked + 20 || us >= 200 {
                looked = us;
                poll();
                if self.read() >= s {
                    continue;
                }
            }
            if us >= timeout_us {
                return Err(Hang::TimedOut);
            }
            if us < 200 {
                core::hint::spin_loop();
            } else {
                crate::sched::sleep_ms(1);
            }
        }
    }

    /// Banned after a hang (every later submit fails with EIO).
    pub fn banned(&self) -> bool {
        SCHED.lock().as_ref().and_then(|s| s.slots[self.slot].as_ref()).is_some_and(|c| c.banned)
    }

    fn read(&self) -> u64 {
        // SAFETY: our done counter in the programs' window (never freed).
        unsafe { (self.seq_at as *const u64).read_volatile() }
    }
}

impl Drop for HwContext {
    fn drop(&mut self) {
        let last = SCHED.lock().as_ref().and_then(|s| s.slots[self.slot].as_ref()).map_or(0, |c| c.want);
        // Let its work finish (a hang is caught at HANG_US and bans it).
        let _ = self.wait(last, HANG_US + 1_000_000);
        // Its finished work leaves the port at its switch-out event (or the grace
        // period after it): wait for that, since its page tables go after this.
        for _ in 0..200 {
            {
                let mut g = SCHED.lock();
                let Some(s) = g.as_mut() else { return };
                kick(s);
                if !s.ports.contains(&Some(self.slot)) {
                    break;
                }
            }
            crate::sched::sleep_ms(1);
        }
        let mut g = SCHED.lock();
        let Some(s) = g.as_mut() else { return };
        kick(s);
        let m = s.mmio;
        if s.ports.contains(&Some(self.slot)) {
            // Still on the engine: keep the slot (its pages stay in use).
            s.last = format!("context {} still on the engine at close; slot kept", self.slot);
            crate::println!("[gpu] {}", s.last);
        } else {
            s.queue.retain(|&k| k != self.slot);
            s.slots[self.slot] = None;
        }
        drop(g);
        // The engine may still hold this context (image and page tables) after its
        // switch-out: load ours before the caller lets its address space go.
        if !super::switch_to_ours() {
            crate::println!("[gpu] our context didn't load after a program's");
        }
        crate::println!("[gpu] power saving after: {}", rc6_state(m));
    }
}

/// While programs' work is queued or running, poll every millisecond (CSB, next
/// contexts, hangs) even if nobody waits.
fn start_poller() {
    if POLLER.swap(true, Ordering::AcqRel) {
        return;
    }
    crate::sched::spawn_named("gpu-ctx", || {
        let mut idle = 0;
        loop {
            crate::sched::sleep_ms(1);
            let busy = {
                let mut g = SCHED.lock();
                match g.as_mut() {
                    Some(s) => {
                        kick(s);
                        s.ports.iter().flatten().any(|&k| k != COMP) || s.queue.iter().any(|&k| k != COMP)
                    }
                    None => false,
                }
            };
            idle = if busy { 0 } else { idle + 1 };
            if idle > 100 {
                POLLER.store(false, Ordering::Release);
                return;
            }
        }
    });
}

// ---- self-test ----

/// Self-test address space: batch and target page far above 4 GiB (PML4 entry 32).
const T_VA: u64 = 0x1000_0020_0000;
const T_TARGET: u64 = T_VA + 0x1000;
const T_LOOP: u64 = T_VA + 0x800;

struct TestVm {
    pml4: u64,
    batch: u64,
    target: u64,
}

static TEST_VM: Mutex<Option<TestVm>> = Mutex::new(None);
static TEST_RUNS: AtomicU32 = AtomicU32::new(0);

/// Map one page in a 4-level GPU page table (entries: present, writable; PPAT 0).
fn map4(pml4: u64, va: u64, phys: u64) -> Result<(), String> {
    let mut table = pml4;
    for shift in [39u64, 30, 21] {
        let e = (table as *mut u64).wrapping_add(((va >> shift) & 511) as usize);
        // SAFETY: our own zeroed, identity-mapped table frames.
        unsafe {
            if e.read_volatile() & 1 == 0 {
                let f = crate::memory::frames::alloc_frame().ok_or("out of memory")?;
                e.write_volatile(f | PTE_RW);
            }
            table = e.read_volatile() & 0x7F_FFFF_F000;
        }
    }
    // SAFETY: as above.
    unsafe { (table as *mut u64).add(((va >> 12) & 511) as usize).write_volatile(phys | PTE_RW) };
    Ok(())
}

fn test_vm() -> Result<(u64, u64, u64), String> {
    let mut g = TEST_VM.lock();
    if g.is_none() {
        let a = || crate::memory::frames::alloc_frame().ok_or("out of memory");
        let (pml4, batch, target) = (a()?, a()?, a()?);
        map4(pml4, T_VA, batch)?;
        map4(pml4, T_TARGET, target)?;
        *g = Some(TestVm { pml4, batch, target });
    }
    let v = g.as_ref().unwrap();
    Ok((v.pml4, v.batch, v.target))
}

fn flush_line(a: u64) {
    // SAFETY: an identity-mapped page of ours.
    unsafe {
        core::arch::x86_64::_mm_mfence();
        core::arch::x86_64::_mm_clflush(a as *const u8);
        core::arch::x86_64::_mm_mfence();
    }
}

/// One store batch in context `c`: write `value` to the target page, check it.
fn store_round(c: &mut HwContext, batch: u64, target: u64, value: u32) -> Result<u64, String> {
    let words = [MI_STORE_DATA_IMM, T_TARGET as u32, (T_TARGET >> 32) as u32, value, MI_BATCH_BUFFER_END, MI_NOOP];
    // SAFETY: our test pages.
    unsafe {
        (target as *mut u32).write_volatile(0);
        core::ptr::copy_nonoverlapping(words.as_ptr(), batch as *mut u32, words.len());
    }
    flush_line(target);
    flush_line(batch);
    let t0 = crate::time::rdtsc();
    let seq = c.submit(T_VA, (words.len() * 4) as u32, 0)?;
    c.wait(seq, 500_000).map_err(|h| format!("wait for {seq}: {h:?}; {}", stats()))?;
    let us = us_since(t0);
    if !c.seqno_done(seq) {
        return Err(format!("batch {seq} waited for but not done"));
    }
    flush_line(target);
    // SAFETY: as above.
    let got = unsafe { (target as *const u32).read_volatile() };
    if got != value {
        return Err(format!("batch {seq} finished in {us} us but the page holds {got:#x}, want {value:#x}"));
    }
    Ok(us)
}

/// `gpu ctxtest [hang]`: a program-style context in its own 48-bit address space runs
/// small store batches (beside the compositor). `hang` also runs a batch that never
/// ends: the engine must be reset after HANG_US, that context banned, a new one fine.
pub fn selftest(hang: bool) -> String {
    init();
    if MMIO.load(Ordering::Relaxed) == 0 || find().is_none() {
        return String::from("gpu ctxtest: no Intel GPU");
    }
    let (pml4, batch, target) = match test_vm() {
        Ok(v) => v,
        Err(e) => return format!("gpu ctxtest: {e}"),
    };
    let mut c = match HwContext::new(pml4) {
        Ok(c) => c,
        Err(e) => return format!("gpu ctxtest: context: {e}"),
    };
    let run = TEST_RUNS.fetch_add(1, Ordering::Relaxed);
    let mut out = format!("context {} ", c.slot);
    for i in 0..3u32 {
        match store_round(&mut c, batch, target, 0xC7_0000 | (run & 0xFF) << 8 | i) {
            Ok(us) => out += &format!("store {i} {us} us; "),
            Err(e) => return format!("gpu ctxtest: {out}FAILED: {e}"),
        }
    }
    if !hang {
        return format!("gpu ctxtest: {out}PASSED; {}", stats());
    }
    // A batch that jumps to itself forever.
    let words = [MI_BATCH_BUFFER_START_PPGTT, T_LOOP as u32, (T_LOOP >> 32) as u32, MI_NOOP];
    // SAFETY: our test page.
    unsafe { core::ptr::copy_nonoverlapping(words.as_ptr(), (batch + 0x800) as *mut u32, words.len()) };
    flush_line(batch + 0x800);
    let t0 = crate::time::rdtsc();
    let seq = match c.submit(T_LOOP, 16, 0) {
        Ok(s) => s,
        Err(e) => return format!("gpu ctxtest: {out}hang batch: {e}"),
    };
    match c.wait(seq, HANG_US * 3) {
        Err(h @ Hang::Reset) if c.banned() => out += &format!("endless batch reset after {} ms (errno {}); ", us_since(t0) / 1000, h.errno()),
        r => return format!("gpu ctxtest: {out}endless batch: expected a reset, got {r:?}; {}", stats()),
    }
    match c.submit(T_VA, 24, 0) {
        Err(e) if errno_of(&e) == 5 => out += "banned (EIO); ",
        r => return format!("gpu ctxtest: {out}banned context accepted work: {r:?}"),
    }
    drop(c);
    let mut c2 = match HwContext::new(pml4) {
        Ok(c) => c,
        Err(e) => return format!("gpu ctxtest: {out}new context: {e}"),
    };
    match store_round(&mut c2, batch, target, 0xC8_0000 | (run & 0xFF) << 8) {
        Ok(us) => format!("gpu ctxtest: {out}new context {} store {us} us; PASSED; {}", c2.slot, stats()),
        Err(e) => format!("gpu ctxtest: {out}new context FAILED: {e}"),
    }
}
