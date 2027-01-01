//! Program pictures to the screen by the graphics chip.
//!
//! A program (a Windows program's window, the browser, Video) draws its picture in its
//! own memory. Putting a new part of it on the screen took two copies by the processor:
//! into the console's back buffer, then into the frame mirror the frame clock sends to
//! the screen (about 2.5 ms a picture for the browser on the Surface). Here the render
//! engine makes both copies straight from the program's pages, mapped into the GPU's
//! view (`VA_PROG`), and the processor only marks the part for the next frame.
//!
//! Only where the console is plain: GPU frames on, upright, nothing frozen or held back,
//! the dock's island not in the part (its pixels need sorting), same pixel order. The
//! caller checks that again under the console lock after the copy and falls back to the
//! processor's copy, so what the screen shows is right either way.
//! `gpu progpic on|off` (on by default once the start-up check passed).

use super::*;

/// Where a program's picture is mapped in the GPU's view: 64 MiB, as a picture slot.
const VA_PROG: u64 = 0xA000_0000;
const PROG_PAGES: usize = (64 << 20) / 4096;

/// Wanted (`gpu progpic`), and the start-up check passed.
pub static ON: AtomicBool = AtomicBool::new(true);
static CHECKED: AtomicBool = AtomicBool::new(false);

/// The physical page behind each page of `VA_PROG` now (0: none yet).
static PAGES: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// Pictures, pixels and processor microseconds since the last report.
static STATS: Mutex<(u64, u64, u64, u64)> = Mutex::new((0, 0, 0, 0));

/// May a program's picture go the GPU's way at all now?
pub fn usable() -> bool {
    ON.load(Ordering::Relaxed) && CHECKED.load(Ordering::Relaxed) && layers::ready() && compose_ok()
}

/// Map the pages behind `len` bytes at `va` (page `phys(va)` gives each) to `VA_PROG`,
/// where they aren't already. The address in the GPU's view of `va`, or None.
fn map(va: u64, len: u64, phys: impl Fn(u64) -> Option<u64>) -> Option<u64> {
    let first = va & !0xFFF;
    let n = ((va + len - first).div_ceil(4096)) as usize;
    if n == 0 || n > PROG_PAGES {
        return None;
    }
    let mut want = Vec::with_capacity(n);
    for k in 0..n {
        want.push(phys(first + k as u64 * 4096)? & !0xFFF);
    }
    let mut pages = PAGES.lock();
    if pages.len() < PROG_PAGES {
        pages.resize(PROG_PAGES, 0);
    }
    let mut g = ENGINE.lock();
    let e = g.as_mut().filter(|e| e.mapped)?;
    for (k, &p) in want.iter().enumerate() {
        if pages[k] != p {
            e.map(VA_PROG + k as u64 * 4096, p, PTE_CACHED).ok()?;
            pages[k] = p;
        }
    }
    Some(VA_PROG + (va - first))
}

/// Copy part (x, y, w, h) of a program's picture (`sw` pixels a row at `va` in address
/// space `pml4`, the caller's own) to the screen's (dx, dy), into the console's back
/// buffer and frame mirror. True if the GPU did it; the caller then lets the console
/// mark it (`Console::gpu_put_done`).
#[allow(clippy::too_many_arguments)]
pub fn put(pml4: u64, va: u64, sw: usize, x: usize, y: usize, w: usize, h: usize, dx: usize, dy: usize) -> bool {
    if !usable() || w == 0 || h == 0 {
        return false;
    }
    let t0 = crate::time::tsc_us();
    let from = va + ((y * sw + x) * 4) as u64;
    let len = (((h - 1) * sw + w) * 4) as u64;
    let Some(src) = map(from, len, |a| crate::memory::paging::user_phys(pml4, a)) else { return false };
    let ok = copy_to_screen(src, (sw * 4) as u32, w, h, dx, dy);
    if ok {
        let mut s = STATS.lock();
        s.0 += 1;
        s.1 += (w * h) as u64;
        let us = crate::time::tsc_us() - t0;
        s.2 += us;
        s.3 = s.3.max(us);
    }
    ok
}

/// The render engine copies (`w` x `h` from `src`, `spitch` bytes a row) into the back
/// buffer and the mirror at (dx, dy). Waits for it without holding a processor.
fn copy_to_screen(src: u64, spitch: u32, w: usize, h: usize, dx: usize, dy: usize) -> bool {
    let Some((back, pitch, sw, sh)) = ENGINE.lock().as_ref().filter(|e| e.mapped).map(|e| (VA_BACK + e.back_off, e.pitch, e.width as usize, e.height as usize)) else {
        return false;
    };
    if dx + w > sw || dy + h > sh {
        return false;
    }
    let at = (dy * pitch as usize + dx * 4) as u64;
    let one = (1 << 16, 1 << 16);
    render::compose_gently(src, spitch, back + at, pitch, w as u32, h as u32, one, (0, 0), 256) && render::compose_gently(src, spitch, VA_MIRROR + at, pitch, w as u32, h as u32, one, (0, 0), 256)
}

/// Start-up check (after the compose check): a picture in pages of our own, mapped the
/// way a program's are, copied by the GPU into spare pages and compared.
pub fn check() -> String {
    CHECKED.store(false, Ordering::Relaxed);
    if !layers::ready() || !compose_ok() {
        return String::from("program pictures: not checked (needs GPU frames and the compose check)");
    }
    const W: usize = 70;
    const H: usize = 23;
    // A source with a row length that isn't a multiple of anything round, starting
    // inside a page, spread over pages that aren't next to each other.
    let sw = W + 3;
    let mut src: Vec<u32> = (0..sw * H + 1024).map(|i| (i as u32).wrapping_mul(2_654_435_761) & 0xFF_FFFF).collect();
    let base = src.as_mut_ptr() as u64 + 4 * 37;
    let Some(gsrc) = map(base, ((H - 1) * sw + W) as u64 * 4, crate::memory::paging::translate) else {
        return String::from("program pictures: FAILED (pages not mapped)");
    };
    // The destination: a buffer of ours, mapped page by page after `VA_PROG`.
    let mut out = alloc::vec![0u32; W * H + 1024];
    let obase = out.as_mut_ptr() as u64;
    let n = ((obase & 0xFFF) as usize + W * H * 4).div_ceil(4096);
    let mut ok = true;
    {
        let mut g = ENGINE.lock();
        if let Some(e) = g.as_mut() {
            for k in 0..n {
                let p = crate::memory::paging::translate((obase & !0xFFF) + k as u64 * 4096);
                ok &= p.is_some_and(|p| e.map(VA_PROG_CHECK + k as u64 * 4096, p & !0xFFF, PTE_CACHED).is_ok());
            }
        } else {
            ok = false;
        }
    }
    let gdst = VA_PROG_CHECK + (obase & 0xFFF);
    ok = ok && render::compose_gently(gsrc, (sw * 4) as u32, gdst, (W * 4) as u32, W as u32, H as u32, (1 << 16, 1 << 16), (0, 0), 256);
    let first = (base - src.as_ptr() as u64) as usize / 4;
    let wrong = (0..H).flat_map(|y| (0..W).map(move |x| (x, y))).filter(|&(x, y)| out[y * W + x] != src[first + y * sw + x]).count();
    drop(src);
    drop(out);
    // (Our check pages are gone: the next program maps its own over them.)
    PAGES.lock().iter_mut().for_each(|p| *p = 0);
    if !ok {
        return String::from("program pictures: FAILED (the GPU couldn't copy)");
    }
    if wrong > 0 {
        return format!("program pictures: FAILED ({wrong} of {} pixels wrong)", W * H);
    }
    CHECKED.store(true, Ordering::Relaxed);
    format!("program pictures: PASSED ({W}x{H}); {}", if ON.load(Ordering::Relaxed) { "on" } else { "off (gpu progpic on)" })
}

/// Where the check's destination goes in the GPU's view (after `VA_PROG`'s 64 MiB).
const VA_PROG_CHECK: u64 = VA_PROG + (64 << 20);

/// `gpu progpic [on|off]`.
pub fn command(word: Option<&str>) -> String {
    match word {
        Some("on") => ON.store(true, Ordering::Relaxed),
        Some("off") => ON.store(false, Ordering::Relaxed),
        Some("check") => return check(),
        _ => {}
    }
    let (n, px, us, max) = core::mem::take(&mut *STATS.lock());
    let state = if !ON.load(Ordering::Relaxed) {
        "off (the processor copies them)"
    } else if usable() {
        "on (the GPU copies them)"
    } else if CHECKED.load(Ordering::Relaxed) {
        "on, not usable now (needs GPU frames)"
    } else {
        "on, but its start-up check didn't pass (gpu progpic check)"
    };
    if n == 0 {
        return format!("program pictures by the GPU: {state}; none since the last report");
    }
    format!("program pictures by the GPU: {state}; {n} pictures, {} px each on average, {} us of processor each on average (longest {max} us)", px / n, us / n)
}
