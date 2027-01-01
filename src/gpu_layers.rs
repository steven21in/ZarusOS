//! GPU layers: pictures the frame clock lays over the console's mirror as it builds
//! each tear-free frame, so moving one costs the processor nothing.
//!
//! A layer is a picture in its own GPU-visible memory (one slot each, as big as the
//! screen, mapped write-back so the processor's copy needs no flush) with a place on
//! the screen, a clip and optionally a hole (an area left to the mirror, such as the
//! dock's island, which the desktop keeps drawing over the layer on the processor).
//! Each frame the clock copies the mirror's changes into the hidden screen picture,
//! then the layers on top (blitter fast copies, in slot order). Where a layer was in
//! that picture before and isn't any more, the mirror is copied back.
//!
//! The first user is the window drag: the window's picture becomes layer 0, the
//! mirror holds what is behind it, and each move only changes the layer's place.

use super::{Frames, Rect, ENGINE, FRAMES, PTE_CACHED};
use alloc::vec::Vec;
use spin::Mutex;

/// Our PPGTT addresses of the slots (16 MiB apart: a 1920x1200 picture is 9 MiB).
const VA_LAYER: u64 = 0x8000_0000;
const LAYER_SPAN: u64 = 0x0100_0000;
pub(super) const SLOTS: usize = 2;

#[derive(Clone, Copy)]
struct Layer {
    x: i32,
    y: i32,
    w: usize,
    h: usize,
    /// Only this part of the screen (x0, y0, x1, y1).
    clip: Rect,
    /// Left to the mirror (x0, y0, x1, y1).
    hole: Option<Rect>,
    /// How round its top corners are: outside them the mirror shows.
    round: usize,
    /// Bumped when the picture changes (every screen picture needs it again).
    version: u32,
    /// Shown this big (scaled by the render engine when not `w` x `h`), and
    /// blended at `alpha` / 256 over what is beneath (256: opaque).
    dw: usize,
    dh: usize,
    alpha: u32,
}

/// Each slot's memory once allocated (physical address; kept for the next layer).
static STORE: Mutex<[u64; SLOTS]> = Mutex::new([0; SLOTS]);
static LAYERS: Mutex<[Option<Layer>; SLOTS]> = Mutex::new([None; SLOTS]);

/// What a screen picture holds of a layer: where (the layer's whole visible rect) and
/// which picture generation.
pub(super) type Drawn = [Option<(Rect, u32, Option<Rect>, (usize, usize, u32))>; SLOTS];

/// One copy from a layer slot into a screen picture: the screen rect, and the
/// layer as it was then.
#[derive(Clone, Copy)]
pub(super) struct Piece {
    slot: usize,
    l: Layer,
    r: Rect,
}

impl Piece {
    /// Needs the render engine (scaled or blended), not the blitter.
    pub(super) fn composed(&self) -> bool {
        self.l.dw != self.l.w || self.l.dh != self.l.h || self.l.alpha < 256
    }
}

/// Layers can be used: GPU frames are on (the clock lays them over the mirror).
pub fn ready() -> bool {
    // (A layer would lie over the film in the small window, which is over everything.)
    !crate::desktop::pip::shown() && FRAMES.lock().as_ref().is_some_and(|f| f.gpu) && ENGINE.lock().as_ref().is_some_and(|e| e.mapped)
}

/// Put a picture (`w` x `h`, rows of `w`) on the screen at (x, y) as layer `slot`,
/// over everything the console draws, within `clip` (x0, y0, x1, y1) and leaving
/// `hole` to the console, as well as what is outside its top corners (`round`). False
/// (nothing changed) without GPU frames or memory.
#[allow(clippy::too_many_arguments)]
pub fn put(slot: usize, pic: &[u32], w: usize, h: usize, x: i32, y: i32, clip: Rect, hole: Option<Rect>, round: usize) -> bool {
    if slot >= SLOTS || pic.len() < w * h || !ready() {
        return false;
    }
    let (phys, pitch) = {
        let mut g = ENGINE.lock();
        let Some(e) = g.as_mut().filter(|e| e.mapped) else { return false };
        if w > e.width as usize || h > e.height as usize {
            return false;
        }
        let pitch = e.pitch as usize;
        let mut store = STORE.lock();
        if store[slot] == 0 {
            let pages = (pitch * e.height as usize).div_ceil(4096) as u64;
            let Some(phys) = crate::memory::frames::alloc_contiguous(pages, u64::MAX) else { return false };
            for k in 0..pages {
                if e.map(VA_LAYER + slot as u64 * LAYER_SPAN + k * 4096, phys + k * 4096, PTE_CACHED).is_err() {
                    return false; // the pages stay ours, unused
                }
            }
            store[slot] = phys;
        }
        (store[slot], pitch)
    };
    for row in 0..h {
        // SAFETY: our slot's pages, `pitch` bytes a row, as tall as the screen (h checked).
        unsafe { core::ptr::copy_nonoverlapping(pic.as_ptr().add(row * w), (phys as usize + row * pitch) as *mut u32, w) };
    }
    let mut l = LAYERS.lock();
    let version = l[slot].map_or(0, |o| o.version.wrapping_add(1));
    l[slot] = Some(Layer { x, y, w, h, clip, hole, round: round.min(w / 2).min(h), version, dw: w, dh: h, alpha: 256 });
    true
}

/// Layers may be scaled and faded (the render engine's compose kernels passed).
pub fn can_compose() -> bool {
    ready() && super::compose_ok()
}

/// Show layer `slot` at (x, y), `dw` x `dh` big (its picture scaled to that), blended
/// at `alpha` / 256 over what is beneath. Needs `can_compose` unless at its own size
/// and opaque. (Round corners are for layers at their own size.)
pub fn place(slot: usize, x: i32, y: i32, dw: usize, dh: usize, alpha: u32) {
    if let Some(l) = LAYERS.lock().get_mut(slot).and_then(|l| l.as_mut()) {
        (l.x, l.y, l.dw, l.dh, l.alpha) = (x, y, dw.max(1), dh.max(1), alpha.min(256));
    }
}

/// Move layer `slot` (the next frame shows it there).
pub fn move_to(slot: usize, x: i32, y: i32) {
    if let Some(l) = LAYERS.lock().get_mut(slot).and_then(|l| l.as_mut()) {
        (l.x, l.y) = (x, y);
    }
}

/// Change what layer `slot` leaves to the console.
pub fn set_hole(slot: usize, hole: Option<Rect>) {
    if let Some(l) = LAYERS.lock().get_mut(slot).and_then(|l| l.as_mut()) {
        l.hole = hole;
    }
}

/// Take layer `slot` away (the next frames show the mirror there again).
pub fn drop(slot: usize) {
    if let Some(l) = LAYERS.lock().get_mut(slot) {
        *l = None;
    }
}

/// Some layer is up.
pub fn any() -> bool {
    LAYERS.lock().iter().any(|l| l.is_some())
}

fn meet(a: Rect, b: Rect) -> Option<Rect> {
    let r = (a.0.max(b.0), a.1.max(b.1), a.2.min(b.2), a.3.min(b.3));
    (r.0 < r.2 && r.1 < r.3).then_some(r)
}

/// `r` widened to 16-pixel (cache line) bounds left and right, within the screen's
/// `width`. The blitter's fast copy wants its first pixel on a 16-byte bound (Mesa's
/// i965: `can_fast_copy_blit`); from any other it can leave the end of a row as it was.
fn widened(r: Rect, width: usize) -> Rect {
    (r.0 & !15, r.1, r.2.next_multiple_of(16).min(width.max(r.2)), r.3)
}

/// `r` without `hole`: up to four rects.
fn minus(r: Rect, hole: Option<Rect>) -> Vec<Rect> {
    let Some(h) = hole.and_then(|h| meet(r, h)) else { return alloc::vec![r] };
    let mut out = Vec::new();
    if h.1 > r.1 {
        out.push((r.0, r.1, r.2, h.1));
    }
    if h.3 < r.3 {
        out.push((r.0, h.3, r.2, r.3));
    }
    if h.0 > r.0 {
        out.push((r.0, h.1, h.0, h.3));
    }
    if h.2 < r.2 {
        out.push((h.2, h.1, r.2, h.3));
    }
    out
}

/// The part `r` of layer `l` without its round top corners: rows that lose as much go
/// together.
fn rounded(l: &Layer, r: Rect) -> Vec<Rect> {
    if l.dw != l.w || l.dh != l.h {
        return alloc::vec![r];
    }
    let mut out = Vec::new();
    let mut row = 0;
    while row < l.round {
        let cut = crate::framebuffer::corner_cut(l.round, row);
        let mut end = row + 1;
        while end < l.round && crate::framebuffer::corner_cut(l.round, end) == cut {
            end += 1;
        }
        let at = |v: i32| v.max(0) as usize;
        out.extend(meet(r, (at(l.x + cut as i32), at(l.y + row as i32), at(l.x + (l.w - cut) as i32), at(l.y + end as i32))));
        row = end;
    }
    out.extend(meet(r, (r.0, (l.y + l.round as i32).max(0) as usize, r.2, r.3)));
    out
}

/// The frame clock's share: for screen picture `back` with mirror rects `todo` to be
/// copied, add the mirror rects where layers were and aren't any more, and return the
/// layer pieces to copy on top. Updates what that picture holds.
pub(super) fn frame_work(f: &mut Frames, back: usize, todo: &mut Vec<Rect>) -> Vec<Piece> {
    let layers = *LAYERS.lock();
    let mut cur: Drawn = [None; SLOTS];
    let width = ENGINE.lock().as_ref().map_or(0, |e| e.width as usize);
    // First where layers were and aren't (the mirror comes back there) ...
    for (slot, l) in layers.iter().enumerate() {
        cur[slot] = l.and_then(|l| {
            let at = (l.x.max(0) as usize, l.y.max(0) as usize, (l.x + l.dw as i32).max(0) as usize, (l.y + l.dh as i32).max(0) as usize);
            meet(at, l.clip).map(|r| (r, l.version, l.hole, (l.dw, l.dh, l.alpha)))
        });
        if f.layer_in[back][slot] != cur[slot]
            && let Some((r, ..)) = f.layer_in[back][slot]
        {
            todo.push(widened(r, width));
        }
        // A blended layer is blended over a fresh copy of what is beneath it.
        if let (Some(l), Some((r, ..))) = (l, cur[slot])
            && l.alpha < 256
        {
            todo.push(widened(r, width));
        }
    }
    // ... then every layer that moved, changed or had the mirror copied over it.
    // (A layer drawn again goes over the ones above it: they are drawn again too.)
    let mut pieces = Vec::new();
    let mut painted = todo.clone();
    for (slot, l) in layers.iter().enumerate() {
        let old = f.layer_in[back][slot];
        f.layer_in[back][slot] = cur[slot];
        let (Some(l), Some((r, _, hole, _))) = (l, cur[slot]) else { continue };
        if old == cur[slot] && !painted.iter().any(|&t| meet(t, r).is_some()) {
            continue; // the same as last time in this picture, nothing drawn over it
        }
        painted.push(r);
        for p in rounded(l, r).into_iter().flat_map(|r| minus(r, hole)) {
            pieces.push(Piece { slot, l: *l, r: p });
        }
    }
    pieces
}

/// Blitter commands for `pieces` into the screen picture at `dst` (row `pitch` bytes).
pub(super) fn piece_cmds(e: &super::Engine, pieces: &[Piece], dst: u64, cmds: &mut Vec<u32>) {
    for p in pieces.iter().filter(|p| !p.composed()) {
        let (slot, (lx, ly), (x0, y0, x1, y1)) = (p.slot, (p.l.x, p.l.y), p.r);
        let src = VA_LAYER + slot as u64 * LAYER_SPAN;
        let (sx, sy) = ((x0 as i32 - lx) as u32, (y0 as i32 - ly) as u32);
        cmds.extend_from_slice(&e.fast_copy_from(src, e.pitch, sx, sy, dst, e.pitch, x0 as u32, y0 as u32, x1 as u32, y1 as u32));
    }
}

/// The scaled or blended pieces, by the render engine, into the screen picture at
/// `dst` (after the blitter's copies). False if the GPU failed.
pub(super) fn compose_pieces(pieces: &[Piece], dst: u64, pitch: u32) -> bool {
    for p in pieces.iter().filter(|p| p.composed()) {
        let l = p.l;
        let (x0, y0, x1, y1) = p.r;
        let step = (((l.w as u32) << 16) / l.dw as u32, ((l.h as u32) << 16) / l.dh as u32);
        let start = ((x0 as i32 - l.x) as u32 * step.0, (y0 as i32 - l.y) as u32 * step.1);
        let src = VA_LAYER + p.slot as u64 * LAYER_SPAN;
        let at = dst + y0 as u64 * pitch as u64 + x0 as u64 * 4;
        if !super::render::compose_to(src, pitch, at, pitch, (x1 - x0) as u32, (y1 - y0) as u32, step, start, l.alpha) {
            return false;
        }
    }
    true
}

/// `gpu layers` (info).
pub fn info() -> alloc::string::String {
    let l = LAYERS.lock();
    let mut s = alloc::format!("layers: {}", if ready() { "ready (GPU frames on)" } else { "not available (needs GPU frames)" });
    for (k, l) in l.iter().enumerate() {
        if let Some(l) = l {
            s.push_str(&alloc::format!("; slot {k}: {}x{} shown {}x{} at ({}, {}), alpha {}, hole {:?}", l.w, l.h, l.dw, l.dh, l.x, l.y, l.alpha, l.hole));
        }
    }
    s
}
