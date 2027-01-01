//! Text console drawn directly onto the UEFI GOP framebuffer.
//!
//! The firmware leaves the display in a linear framebuffer mode that stays usable
//! after ExitBootServices, so this is all we need until we write a real i915 driver.

use crate::lightlook;
use core::fmt;
pub use noto_sans_mono_bitmap::RasterHeight;
use noto_sans_mono_bitmap::{FontWeight, get_raster, get_raster_width};
use spin::Mutex;

#[derive(Clone, Copy, Debug)]
pub enum PixelOrder {
    Rgb,
    Bgr,
}

/// Everything we need to remember about the framebuffer from boot time.
#[derive(Clone, Copy, Debug)]
pub struct FrameBufferInfo {
    pub base: *mut u32,
    pub width: usize,
    pub height: usize,
    /// Pixels per scanline (may be larger than `width`).
    pub stride: usize,
    pub order: PixelOrder,
}

// SAFETY: the framebuffer is a fixed physical region that we own exclusively.
unsafe impl Send for FrameBufferInfo {}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Color(pub u8, pub u8, pub u8);

pub mod colors {
    use super::Color;
    pub const BACKGROUND: Color = Color(0x10, 0x14, 0x1C);
    pub const TEXT: Color = Color(0xE6, 0xE9, 0xEF);
    pub const DIM: Color = Color(0x8A, 0x93, 0xA6);
    pub const ACCENT: Color = Color(0x5C, 0xC8, 0xFF);
    pub const OK: Color = Color(0x6B, 0xD9, 0x8A);
    pub const WARN: Color = Color(0xF2, 0xC1, 0x4E);
    pub const RED: Color = Color(0xF0, 0x7A, 0x7A);
    pub const CRASH_BG: Color = Color(0x6E, 0x10, 0x18);
    pub const PANEL_BG: Color = Color(0x1A, 0x20, 0x2B);
}

pub struct Console {
    fb: FrameBufferInfo,
    size: RasterHeight,
    char_width: usize,
    line_height: usize,
    margin: usize,
    x: usize,
    y: usize,
    fg: Color,
    bg: Color,
    bold: bool,
    /// Copy of the screen in normal RAM. Reading the real framebuffer is very slow, so
    /// with a back buffer scrolling only ever writes to it.
    shadow: Option<&'static mut [u32]>,
    /// Pixels at the bottom kept for the status panel; text scrolls above it.
    reserved_bottom: usize,
    /// Mouse pointer position. The pointer is drawn on the screen only, never into the
    /// back buffer, so the back buffer always holds the picture underneath it.
    pointer: Option<(usize, usize)>,
    /// Screen off (sleep): drawing goes to the back buffer only.
    asleep: bool,
    /// The terminal's own picture. Text always lands here; it reaches the screen only
    /// while the terminal is the app on screen, so other apps can cover it and the
    /// terminal comes back unchanged.
    term: Option<&'static mut [u32]>,
    term_visible: bool,
    /// Set while drawing terminal text (as opposed to app drawing).
    text_op: bool,
    /// Who draws, where that isn't the caller (`drawn_from`; lightlook.rs asks).
    from: Option<&'static core::panic::Location<'static>>,
    /// Pixels at the top kept for the status bar; text starts below it.
    reserved_top: usize,
    /// Pixels at the right edge kept for the dock; terminal text wraps before it.
    reserved_right: usize,
    /// The Terminal's window on the desktop (x, y, w, h): its text grid lives there.
    /// None: the whole screen (boot, crash screens).
    twin: Option<(usize, usize, usize, usize)>,
    /// The keyboard's top edge inside the Terminal's window, while it is shown there.
    tkeys: Option<usize>,
    /// The least kept free at the bottom (the dock), keyboard or not.
    reserved_floor: usize,
    /// Screen rotation in quarter turns clockwise (0 = the panel's own landscape).
    /// Everything above this layer draws in logical coordinates: `w` x `h`, and the
    /// back buffers hold the logical picture with row length `ls`.
    rot: u8,
    /// Drawing a rectangle on a turned screen: write the back buffer only, then copy the
    /// rectangle to the screen in the screen's own row order (much faster than writing
    /// pixel by pixel down the panel's columns).
    defer: bool,
    /// Boot: the screen keeps the firmware's picture or the splash while everything
    /// else draws into the back buffer; the desktop shows in one go when ready.
    /// A count: every `freeze` is matched by a `thaw` (nested screen changes and
    /// overlays can't leave it stuck the way a saved true/false could).
    frozen: u32,
    /// When it last became frozen (ms since boot), for the stuck-freeze check.
    frozen_since: u64,
    w: usize,
    h: usize,
    ls: usize,
    /// Frame mode (`gpu frames`): nothing writes the screen directly; whatever would
    /// have reached it marks 16x16 tiles here, and the frame clock (gpu.rs) shows the
    /// marked tiles once per display refresh. 0 = off, 1 = the processor copies them
    /// to the one screen picture, 2 = the GPU copies them into the hidden one of two
    /// screen pictures and swaps them at the refresh (no tearing). Upright screen only.
    frame: u8,
    /// The GPU's cursor plane shows the pointer (gpu.rs `cursor`): nothing to draw.
    hw_cursor: bool,
    /// Frame mode: what the screen would show if we drew straight onto it (same layout
    /// as the screen, physical pages of our own, kept once made). The frame clock copies
    /// from here, never from the back buffer, which can hold drawing not shown yet
    /// (frozen or hidden drawing that spans several console calls).
    mirror: u64,
    dirty: alloc::vec::Vec<u64>,
    /// Tiles per row.
    tw: usize,
    /// The dock's floating island (x0, y0, x1, y1): it stays on top of everything
    /// below it (windows slide behind it). What lower layers draw there goes to
    /// `under`; `top` is what the island area shows (the island, or a menu over it).
    island: Option<(usize, usize, usize, usize)>,
    under: alloc::vec::Vec<u32>,
    top: alloc::vec::Vec<u32>,
    /// Drawing on top of the island (the dock itself, menus, overlays).
    over: bool,
    /// The name shown beside the icon under the pointer. Like the pointer it is on the
    /// screen only, so whatever is drawn or saved beneath it never holds a piece of it.
    tip: Option<Tip>,
    /// The bar of suggested words (wordbar.rs), on the screen only as well.
    words: Option<Tip>,
    /// The film in the small window over everything (pip.rs), on the screen only too; and
    /// how much its rim covers each pixel.
    pip: Option<(Tip, alloc::vec::Vec<u8>)>,
    pip_hidden: bool,
}

/// A small picture over everything but the pointer (see `Console::set_tip`).
struct Tip {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    /// Pixels in the screen's byte order, and how much each covers (0..=255).
    px: alloc::vec::Vec<u32>,
    cover: alloc::vec::Vec<u8>,
}

/// One word of the bar `Console::set_words` shows: where it begins, how wide it is, and the
/// number in front of it.
pub struct WordCell {
    pub x: usize,
    pub w: usize,
    pub number: Option<char>,
    pub text: alloc::string::String,
}

/// Copy pixels, with as much of the rim's `ink` over each as `rim` says.
fn with_rim(to: &mut [u32], from: &[u32], rim: &[u8], ink: u32) {
    for ((to, &v), &c) in to.iter_mut().zip(from).zip(rim) {
        *to = if c == 0 { v } else { mix_px(ink, v, c) };
    }
}

impl Tip {
    /// A box with corners `round`, and an edge.
    fn pill((x, y, w, h): (usize, usize, usize, usize), round: f32, fill: u32, edge: u32) -> Tip {
        let (mut px, mut cover) = (alloc::vec![fill; w * h], alloc::vec![0u8; w * h]);
        let (hw, hh) = (w as f32 / 2.0, h as f32 / 2.0);
        for row in 0..h {
            for col in 0..w {
                let d = crate::icons::rrect_px(col as f32 + 0.5, row as f32 + 0.5, hw, hh, hw, hh, round);
                let i = row * w + col;
                cover[i] = ((0.5 - d).clamp(0.0, 1.0) * 255.0) as u8;
                px[i] = mix_px(edge, fill, ((d + 2.0).clamp(0.0, 1.0) * 255.0) as u8);
            }
        }
        Tip { x, y, w, h, px, cover }
    }

    /// Letters in the middle of its height, from `x`. Returns where they end.
    fn write(&mut self, mut x: usize, text: &str, size: RasterHeight, bold: bool, ink: u32) -> usize {
        let top = self.h.saturating_sub(size.val()) / 2;
        for g in text.chars().filter_map(|c| glyph(c, size, bold)) {
            for row in 0..g.h.min(self.h - top) {
                for col in 0..g.w {
                    let at = x as isize + g.xoff as isize + col as isize;
                    if (0..self.w as isize).contains(&at) {
                        let i = (top + row) * self.w + at as usize;
                        self.px[i] = mix_px(ink, self.px[i], g.alpha[row * g.w + col]);
                    }
                }
            }
            x += g.adv;
        }
        x
    }

    fn over(&self, x: usize, y: usize, under: u32) -> u32 {
        if x < self.x || y < self.y || x >= self.x + self.w || y >= self.y + self.h {
            return under;
        }
        let i = (y - self.y) * self.w + (x - self.x);
        mix_px(self.px[i], under, self.cover[i])
    }
}

/// `a` over `b`, covering it `c` of 255 (the byte order doesn't matter).
fn mix_px(a: u32, b: u32, c: u8) -> u32 {
    let one = |s: u32| ((a >> s & 0xFF) * c as u32 + (b >> s & 0xFF) * (255 - c as u32)) / 255;
    one(16) << 16 | one(8) << 8 | one(0)
}

/// Something was drawn beneath the dock's island: its see-through parts (between
/// the icons, the corners, its shadow) need drawing again.
pub static ISLAND_DIRTY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Frame-mode tile size (pixels, a power of two).
const TILE_SHIFT: usize = 4;

/// Mouse pointer: '#' outline, '.' fill (drawn at 2x on big screens).
const POINTER: [&str; 17] = [
    "#",
    "##",
    "#.#",
    "#..#",
    "#...#",
    "#....#",
    "#.....#",
    "#......#",
    "#.......#",
    "#........#",
    "#.....#####",
    "#..#..#",
    "#.# #..#",
    "##  #..#",
    "#    #..#",
    "     #..#",
    "      ##",
];

/// How many pixels a round corner (`r`) takes off row `row` of a window.
pub fn corner_cut(r: usize, row: usize) -> usize {
    let up = (r - row) as f32 - 0.5;
    r - crate::floats::sqrt((r * r) as f32 - up * up) as usize
}

impl Console {
    pub fn new(fb: FrameBufferInfo) -> Self {
        // The Surface Go panel is 1800x1200 at ~217 DPI, so use a larger font there.
        let size = if fb.height >= 1000 { RasterHeight::Size24 } else { RasterHeight::Size16 };
        let margin = if fb.height >= 1000 { 36 } else { 24 };
        let mut console = Self {
            fb,
            size,
            char_width: get_raster_width(FontWeight::Regular, size),
            line_height: size.val() + size.val() / 4,
            margin,
            x: margin,
            y: margin,
            fg: colors::TEXT,
            bg: colors::BACKGROUND,
            bold: false,
            shadow: None,
            reserved_bottom: 0,
            pointer: None,
            asleep: false,
            term: None,
            term_visible: true,
            text_op: false,
            from: None,
            reserved_top: 0,
            reserved_right: 0,
            twin: None,
            tkeys: None,
            reserved_floor: 0,
            rot: 0,
            defer: false,
            frozen: 1,
            frozen_since: 0,
            w: fb.width,
            h: fb.height,
            ls: fb.stride,
            frame: 0,
            hw_cursor: false,
            mirror: 0,
            dirty: alloc::vec::Vec::new(),
            tw: 0,
            island: None,
            under: alloc::vec::Vec::new(),
            top: alloc::vec::Vec::new(),
            over: false,
            tip: None,
            words: None,
            pip: None,
            pip_hidden: false,
        };
        console.clear(colors::BACKGROUND);
        console
    }

    /// A 0x00RRGGBB pixel in the screen's own byte order.
    pub fn encode_rgb(&self, v: u32) -> u32 {
        self.encode(Color((v >> 16) as u8, (v >> 8) as u8, v as u8))
    }

    pub fn encode(&self, c: Color) -> u32 {
        let Color(r, g, b) = c;
        match self.fb.order {
            // Byte order in memory is R,G,B,reserved -> little-endian u32 is 0x00BBGGRR.
            PixelOrder::Rgb => (b as u32) << 16 | (g as u32) << 8 | r as u32,
            // Byte order in memory is B,G,R,reserved -> little-endian u32 is 0x00RRGGBB.
            PixelOrder::Bgr => (r as u32) << 16 | (g as u32) << 8 | b as u32,
        }
    }

    /// Screen (physical) pixel index of logical pixel (x, y).
    #[inline]
    fn phys(&self, x: usize, y: usize) -> usize {
        let (pw, ph, st) = (self.fb.width, self.fb.height, self.fb.stride);
        match self.rot {
            0 => y * st + x,
            1 => x * st + (pw - 1 - y),
            2 => (ph - 1 - y) * st + (pw - 1 - x),
            _ => (ph - 1 - x) * st + y,
        }
    }

    /// Show `text` in a pill with its top left corner at (x, y), `h` high, over whatever
    /// is on the screen; None takes it away.
    pub fn set_tip(&mut self, tip: Option<(&str, usize, usize, usize, RasterHeight)>) {
        if self.shadow.is_none() {
            return;
        }
        if let Some(t) = self.tip.take() {
            self.blit(t.x, t.y, t.x + t.w, t.y + t.h);
        }
        let Some((text, x, y, h, size)) = tip else { return };
        let w = tip_width(text, h, size);
        let (fill, edge, ink) = (self.encode(Color(0x2E, 0x32, 0x3E)), self.encode(Color(0x5A, 0x60, 0x70)), self.encode(Color(0xFF, 0xFF, 0xFF)));
        let mut t = Tip::pill((x, y, w, h), h as f32 / 2.0, fill, edge);
        t.write((w - text_width(text, size, true)) / 2, text, size, true, ink);
        self.tip = Some(t);
        self.blit(x, y, x + w, y + h);
    }

    /// Show words side by side in a bar with its top left corner at (x, y), `w` x `h`, over
    /// whatever is on the screen (`pad`: the room at both ends of each); None takes it away.
    #[allow(clippy::type_complexity)]
    pub fn set_words(&mut self, bar: Option<(&[WordCell], usize, usize, usize, usize, usize, RasterHeight)>) {
        if self.shadow.is_none() {
            return;
        }
        let was = self.words.take().map(|t| (t.x, t.y, t.w, t.h));
        if let Some((cells, x, y, w, h, pad, size)) = bar {
            let (fill, edge) = (self.encode(Color(0x2E, 0x32, 0x3E)), self.encode(Color(0x5A, 0x60, 0x70)));
            let (ink, dim) = (self.encode(Color(0xFF, 0xFF, 0xFF)), self.encode(Color(0x9A, 0xA2, 0xB4)));
            let mut t = Tip::pill((x, y, w, h), h as f32 / 3.0, fill, edge);
            for (k, c) in cells.iter().enumerate() {
                for row in h / 4..h - h / 4 {
                    if k > 0 {
                        t.px[row * w + c.x] = edge;
                    }
                }
                let mut at = c.x + pad;
                if let Some(n) = c.number {
                    at = t.write(at, n.encode_utf8(&mut [0; 4]), size, false, dim) + pad / 2;
                }
                t.write(at, &c.text, size, false, ink);
            }
            self.words = Some(t);
        }
        // (Where the old bar was and the new one is goes to the screen once.)
        let now = self.words.as_ref().map(|t| (t.x, t.y, t.w, t.h));
        let both = [was, now].into_iter().flatten().map(|(x, y, w, h)| (x, y, x + w, y + h));
        if let Some((x0, y0, x1, y1)) = both.reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))) {
            self.blit(x0, y0, x1, y1);
        }
    }

    // ---- the small window over everything ----

    /// The small window as it is to be seen.
    fn pip_seen(&self) -> Option<&Tip> {
        self.pip.as_ref().filter(|_| !self.pip_hidden).map(|p| &p.0)
    }

    /// Where the small window is, seen or not: x, y, w, h.
    pub fn pip(&self) -> Option<(usize, usize, usize, usize)> {
        self.pip.as_ref().map(|(t, _)| (t.x, t.y, t.w, t.h))
    }

    /// The small window: x, y, w, h, its pixels in the screen's byte order, and how round
    /// its corners are. None takes it away.
    #[allow(clippy::type_complexity)]
    pub fn set_pip(&mut self, pip: Option<(usize, usize, usize, usize, alloc::vec::Vec<u32>, usize)>) {
        if self.shadow.is_none() {
            return;
        }
        let was = self.pip();
        self.pip = pip.filter(|p| p.4.len() == p.2 * p.3).map(|(x, y, w, h, px, r)| {
            let (mut cover, mut rim) = (alloc::vec![255u8; w * h], alloc::vec![0u8; w * h]);
            let (hw, hh) = (w as f32 / 2.0, h as f32 / 2.0);
            for row in 0..h {
                let edge = row <= r || row + r >= h;
                for col in 0..w {
                    if !edge && col > 2 && col + 3 < w {
                        continue;
                    }
                    let d = crate::icons::rrect_px(col as f32 + 0.5, row as f32 + 0.5, hw, hh, hw, hh, r as f32);
                    cover[row * w + col] = ((0.5 - d).clamp(0.0, 1.0) * 255.0) as u8;
                    rim[row * w + col] = ((d + 2.0).clamp(0.0, 1.0) * 255.0) as u8;
                }
            }
            let mut t = Tip { x, y, w, h, px: alloc::vec![0; w * h], cover };
            with_rim(&mut t.px, &px, &rim, self.encode(Color(0x5A, 0x60, 0x70)));
            (t, rim)
        });
        for (x, y, w, h) in [was, self.pip()].into_iter().flatten() {
            self.blit(x, y, x + w, y + h);
        }
    }

    /// New pixels for part (x, y, w, h) of it.
    pub fn pip_part(&mut self, part: &[u32], x: usize, y: usize, w: usize, h: usize) {
        let ink = self.encode(Color(0x5A, 0x60, 0x70));
        let Some((t, rim)) = self.pip.as_mut() else { return };
        if x + w > t.w || y + h > t.h || part.len() < w * h {
            return;
        }
        for (row, from) in part.chunks_exact(w).take(h).enumerate() {
            let at = (y + row) * t.w + x;
            with_rim(&mut t.px[at..at + w], from, &rim[at..at + w], ink);
        }
        let (x0, y0) = (t.x + x, t.y + y);
        // (Only itself: what is beneath would shine through for a moment.)
        if self.pip_hidden || self.asleep || self.frozen > 0 {
            return;
        }
        self.blit_tip(x0, y0, x0 + w, y0 + h);
        if self.frame != 0 {
            self.mark(x0, y0, x0 + w, y0 + h);
        }
    }

    pub fn move_pip(&mut self, x: usize, y: usize) {
        let Some((t, _)) = self.pip.as_mut() else { return };
        let (ox, oy) = (t.x, t.y);
        if (ox, oy) == (x, y) {
            return;
        }
        (t.x, t.y) = (x, y);
        let (w, h) = (t.w, t.h);
        // Both places at once where they touch.
        if ox.abs_diff(x) < w && oy.abs_diff(y) < h {
            self.blit(ox.min(x), oy.min(y), ox.max(x) + w, oy.max(y) + h);
        } else {
            self.blit(ox, oy, ox + w, oy + h);
            self.blit(x, y, x + w, y + h);
        }
    }

    /// Out of sight for now, or back.
    pub fn hide_pip(&mut self, hidden: bool) {
        self.pip_hidden = hidden;
        if let Some((x, y, w, h)) = self.pip() {
            self.blit(x, y, x + w, y + h);
        }
    }

    /// `v` with what is over everything on top of it.
    fn over_all(&self, x: usize, y: usize, v: u32) -> u32 {
        self.pip_seen().into_iter().chain(&self.words).chain(&self.tip).fold(v, |v, t| t.over(x, y, v))
    }

    /// Copy the logical rectangle from the back buffer to the screen.
    fn blit(&mut self, x0: usize, y0: usize, x1: usize, y1: usize) {
        self.blit_picture(x0, y0, x1, y1);
        self.blit_tip(x0, y0, x1, y1);
    }

    /// The part of the small window and of the tip in a rectangle that was just copied to
    /// the screen.
    fn blit_tip(&mut self, x0: usize, y0: usize, x1: usize, y1: usize) {
        let Some(shadow) = self.shadow.as_ref() else { return };
        if self.asleep || self.frozen > 0 {
            return;
        }
        let base = if self.frame != 0 { self.mirror as *mut u32 } else { self.fb.base };
        if let Some(t) = self.pip_seen() {
            for y in y0.max(t.y)..y1.min(t.y + t.h).min(self.h) {
                for x in x0.max(t.x)..x1.min(t.x + t.w).min(self.w) {
                    // SAFETY: as below.
                    unsafe { base.add(self.phys(x, y)).write_volatile(t.over(x, y, shadow[y * self.ls + x])) };
                }
            }
        }
        for t in self.words.iter().chain(&self.tip) {
            for y in y0.max(t.y)..y1.min(t.y + t.h).min(self.h) {
                for x in x0.max(t.x)..x1.min(t.x + t.w).min(self.w) {
                    // SAFETY: inside the screen, which the mirror is as large as.
                    unsafe { base.add(self.phys(x, y)).write_volatile(self.over_all(x, y, shadow[y * self.ls + x])) };
                }
            }
        }
    }

    fn blit_picture(&mut self, x0: usize, y0: usize, x1: usize, y1: usize) {
        let (x1, y1) = (x1.min(self.w), y1.min(self.h));
        if self.asleep || self.frozen > 0 || x0 >= x1 || y0 >= y1 {
            return;
        }
        if self.frame != 0 {
            if let Some(shadow) = self.shadow.as_ref() {
                let (st, ls, m) = (self.fb.stride, self.ls, self.mirror as *mut u32);
                for y in y0..y1 {
                    // SAFETY: inside both (frame mode is upright: logical = physical).
                    unsafe { core::ptr::copy_nonoverlapping(shadow.as_ptr().add(y * ls + x0), m.add(y * st + x0), x1 - x0) };
                }
            }
            self.mark(x0, y0, x1, y1);
            return;
        }
        let Some(shadow) = self.shadow.as_ref() else { return };
        let (pw, ph, st, ls) = (self.fb.width, self.fb.height, self.fb.stride, self.ls);
        let base = self.fb.base;
        // SAFETY (all writes below): indices are inside the physical mode's pixels.
        match self.rot {
            0 => {
                // Big rectangles: the GPU's copy engine, when it is on and working.
                // (Not under a tip, which goes on top right away.)
                let tip = self.tip.iter().chain(&self.words).chain(self.pip_seen()).any(|t| x0 < t.x + t.w && t.x < x1 && y0 < t.y + t.h && t.y < y1);
                if ls == st && !tip && crate::gpu::present(x0, y0, x1, y1) {
                    return;
                }
                for y in y0..y1 {
                    unsafe { core::ptr::copy_nonoverlapping(shadow.as_ptr().add(y * ls + x0), base.add(y * st + x0), x1 - x0) };
                }
            }
            1 => {
                // Logical (x, y) is at physical (pw-1-y, x): walk the screen in its own order.
                for py in x0..x1 {
                    for px in (pw - y1)..(pw - y0) {
                        let (x, y) = (py, pw - 1 - px);
                        unsafe { base.add(py * st + px).write_volatile(shadow[y * ls + x]) };
                    }
                }
            }
            2 => {
                for py in (ph - y1)..(ph - y0) {
                    for px in (pw - x1)..(pw - x0) {
                        let (x, y) = (pw - 1 - px, ph - 1 - py);
                        unsafe { base.add(py * st + px).write_volatile(shadow[y * ls + x]) };
                    }
                }
            }
            _ => {
                for py in (ph - x1)..(ph - x0) {
                    for px in y0..y1 {
                        let (x, y) = (ph - 1 - py, px);
                        unsafe { base.add(py * st + px).write_volatile(shadow[y * ls + x]) };
                    }
                }
            }
        }
    }

    /// Mark tiles covering logical rectangle x0..x1, y0..y1 (frame mode).
    fn mark(&mut self, x0: usize, y0: usize, x1: usize, y1: usize) {
        let (x1, y1) = (x1.min(self.w), y1.min(self.h));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        for ty in (y0 >> TILE_SHIFT)..=((y1 - 1) >> TILE_SHIFT) {
            for tx in (x0 >> TILE_SHIFT)..=((x1 - 1) >> TILE_SHIFT) {
                let i = ty * self.tw + tx;
                self.dirty[i / 64] |= 1 << (i % 64);
            }
        }
    }

    /// Frame mode now (0 off, 1 processor, 2 GPU).
    pub fn frame_mode(&self) -> u8 {
        self.frame
    }

    /// Start frame mode `mode` (1 or 2). Upright screen with a back buffer only.
    pub fn enter_frames(&mut self, mode: u8) -> bool {
        if self.shadow.is_none() || self.rot != 0 || self.ls != self.fb.stride || !(1..=2).contains(&mode) || self.frozen > 0 {
            return false;
        }
        let Some(m) = self.frame_mirror() else { return false };
        // Start as the back buffer (what the screen shows now, as nothing is frozen),
        // and send all of it in the first frames.
        if let Some(shadow) = self.shadow.as_ref() {
            // SAFETY: same size (stride x height).
            unsafe { core::ptr::copy_nonoverlapping(shadow.as_ptr(), m as *mut u32, self.fb.stride * self.fb.height) };
        }
        self.tw = self.w.div_ceil(1 << TILE_SHIFT);
        let tiles = self.tw * self.h.div_ceil(1 << TILE_SHIFT);
        self.dirty = alloc::vec![!0; tiles.div_ceil(64)];
        self.frame = mode;
        if let Some((x, y, w, h)) = self.pip() {
            self.blit(x, y, x + w, y + h);
        }
        true
    }

    /// The frame mirror's address (made on first use; physical = virtual), or None if
    /// there is no memory for it.
    pub fn frame_mirror(&mut self) -> Option<u64> {
        if self.mirror == 0 {
            let pages = ((self.fb.stride * self.fb.height * 4) as u64).div_ceil(4096);
            self.mirror = crate::memory::frames::alloc_contiguous(pages, u64::MAX)?;
        }
        Some(self.mirror)
    }

    /// Back to drawing straight onto the firmware's screen picture (which the GPU
    /// frame clock shows again first), with the whole picture copied there.
    pub fn leave_frames(&mut self) {
        if self.frame == 0 {
            return;
        }
        if self.frame == 2 {
            crate::gpu::show_primary();
        }
        self.frame = 0;
        self.dirty.clear();
        // The screen gets what frame mode was showing (the mirror), not the back buffer,
        // which may hold hidden drawing still in progress.
        // SAFETY: same layout and size.
        unsafe { core::ptr::copy_nonoverlapping(self.mirror as *const u32, self.fb.base, self.fb.stride * self.fb.height) };
        self.draw_pointer();
    }

    /// The system has stopped: from now on everything drawn goes straight to the screen,
    /// without the frame clock (which may not run any more) or any other thread's help.
    pub fn crash_screen(&mut self) {
        if self.frame == 2 {
            crate::gpu::show_primary_now();
        }
        self.frame = 0;
        self.frozen = 0;
        self.defer = false;
        self.over = false;
        self.tip = None;
        self.words = None;
    }

    /// Frame clock: the marked areas as rectangles (rows of marked tiles joined
    /// sideways, then rows with the same span joined downwards), and clear the marks.
    /// Also where the pointer is and how big it is.
    pub fn take_frame(&mut self) -> (alloc::vec::Vec<(usize, usize, usize, usize)>, Option<(usize, usize, usize, usize)>) {
        let mut rects: alloc::vec::Vec<(usize, usize, usize, usize)> = alloc::vec::Vec::new();
        if self.frame != 0 && !self.asleep {
            let t = 1 << TILE_SHIFT;
            let rows = self.h.div_ceil(t);
            let mut open: alloc::vec::Vec<(usize, usize, usize, usize)> = alloc::vec::Vec::new();
            for ty in 0..rows {
                let mut spans = alloc::vec::Vec::new();
                let mut tx = 0;
                while tx < self.tw {
                    let i = ty * self.tw + tx;
                    if self.dirty[i / 64] & (1 << (i % 64)) != 0 {
                        let s = tx;
                        while tx < self.tw && self.dirty[(ty * self.tw + tx) / 64] & (1 << ((ty * self.tw + tx) % 64)) != 0 {
                            tx += 1;
                        }
                        spans.push((s * t, (tx * t).min(self.w)));
                    } else {
                        tx += 1;
                    }
                }
                let (y0, y1) = (ty * t, ((ty + 1) * t).min(self.h));
                let mut next = alloc::vec::Vec::new();
                for (a, b) in spans {
                    if let Some(k) = open.iter().position(|r| r.0 == a && r.2 == b && r.3 == y0) {
                        let mut r = open.swap_remove(k);
                        r.3 = y1;
                        next.push(r);
                    } else {
                        next.push((a, y0, b, y1));
                    }
                }
                rects.append(&mut open);
                open = next;
            }
            rects.append(&mut open);
            self.dirty.iter_mut().for_each(|d| *d = 0);
        }
        let k = self.pointer_scale();
        let ptr = self.pointer.filter(|_| !self.hw_cursor).map(|(x, y)| (x, y, (x + 11 * k).min(self.w), (y + 17 * k).min(self.h)));
        (rects, ptr)
    }

    /// Frame clock, processor mode: copy rectangles from the back buffer to the screen,
    /// then the pointer over them.
    pub fn show_rects(&mut self, rects: &[(usize, usize, usize, usize)]) {
        let (st, base, m) = (self.fb.stride, self.fb.base, self.mirror as *const u32);
        for &(x0, y0, x1, y1) in rects {
            for y in y0..y1 {
                // SAFETY: inside both pictures (rectangles are clipped to the screen).
                unsafe { core::ptr::copy_nonoverlapping(m.add(y * st + x0), base.add(y * st + x0), x1 - x0) };
            }
        }
        if !rects.is_empty() {
            self.pointer_into(base, false);
        }
    }

    /// Frame clock, GPU mode: draw the pointer into a screen picture in normal RAM.
    pub fn pointer_into_ram(&self, base: *mut u32) {
        self.pointer_into(base, true);
    }

    /// For the GPU: (back buffer address, its row length in pixels, screen address,
    /// screen row length in pixels, width, height of the physical mode).
    pub fn gpu_surfaces(&self) -> Option<(u64, usize, u64, usize, usize, usize)> {
        let s = self.shadow.as_ref()?;
        Some((s.as_ptr() as u64, self.fb.stride, self.fb.base as u64, self.fb.stride, self.fb.width, self.fb.height))
    }

    /// Turn the screen: quarter turns clockwise. The terminal keeps its text (its newest
    /// lines when the screen gets shorter); everything else must be redrawn by its owner.
    pub fn set_rotation(&mut self, rot: u8) -> bool {
        let rot = rot % 4;
        if self.shadow.is_none() || self.term.is_none() {
            return false;
        }
        // The dock is laid out again for the new shape.
        self.tip = None;
        self.words = None;
        self.pip = None;
        self.island = None;
        self.under.clear();
        self.top.clear();
        if rot == self.rot {
            return true;
        }
        self.leave_frames();
        self.leave_hw_cursor();
        self.hide_pointer();
        self.pointer = None;
        let (ow, oh, ols) = (self.w, self.h, self.ls);
        let (nw, nh) = if rot % 2 == 1 { (self.fb.height, self.fb.width) } else { (self.fb.width, self.fb.height) };
        let nls = if rot == 0 { self.fb.stride } else { nw };
        let lh = self.line_height;
        // Keep the cursor's line on screen: drop whole lines from the top if needed.
        let new_bottom = nh - self.margin - self.reserved_bottom;
        let off = if self.y + lh > new_bottom { (self.y + lh - new_bottom).div_ceil(lh) * lh } else { 0 };
        let bg = self.encode(self.bg);
        if let Some(term) = self.term.as_mut() {
            let old: alloc::vec::Vec<u32> = term[..ols * oh].to_vec();
            term.fill(bg);
            let top = self.reserved_top;
            for y in top..nh.min(oh - off) {
                let n = ow.min(nw);
                let src = (y + off) * ols;
                if y + off < oh {
                    term[y * nls..y * nls + n].copy_from_slice(&old[src..src + n]);
                }
            }
        }
        if let Some(shadow) = self.shadow.as_mut() {
            shadow.fill(bg);
        }
        (self.rot, self.w, self.h, self.ls) = (rot, nw, nh, nls);
        ROT.store(rot, core::sync::atomic::Ordering::Relaxed);
        self.y -= off;
        if self.x + self.char_width > self.w - self.reserved_right - self.margin {
            self.x = self.margin;
        }
        if !self.asleep {
            let n = self.fb.stride * self.fb.height;
            for i in 0..n {
                // SAFETY: inside the framebuffer.
                unsafe { self.fb.base.add(i).write_volatile(bg) };
            }
        }
        let h = self.h;
        self.sync_rows(0, h);
        if rot == 0 {
            // Back in landscape: the GPU pointer comes back if it was on.
            if let Some((image, side)) = crate::gpu::cursor_image() {
                self.enter_hw_cursor(image, side);
            }
        }
        true
    }

    pub fn terminal_shown(&self) -> bool {
        self.term_visible
    }

    pub fn rotation(&self) -> u8 {
        self.rot
    }

    #[inline]
    fn put_pixel(&mut self, x: usize, y: usize, value: u32) {
        if x < self.w && y < self.h {
            let i = y * self.ls + x;
            if self.text_op {
                if x >= self.w - self.reserved_right {
                    return;
                }
                if let Some(term) = self.term.as_mut() {
                    term[i] = value;
                }
                if !self.term_visible {
                    return;
                }
            }
            if let Some((ix0, iy0, ix1, iy1)) = self.island
                && x >= ix0
                && x < ix1
                && y >= iy0
                && y < iy1
            {
                let j = (y - iy0) * (ix1 - ix0) + (x - ix0);
                if !self.over {
                    // Beneath the island: kept for when it shows through.
                    if let Some(u) = self.under.get_mut(j) {
                        *u = value;
                    }
                    ISLAND_DIRTY.store(true, core::sync::atomic::Ordering::Relaxed);
                    return;
                }
                if let Some(t) = self.top.get_mut(j) {
                    *t = value;
                }
            }
            if !self.asleep && !self.defer && self.frozen == 0 {
                let seen = self.over_all(x, y, value);
                if self.frame != 0 {
                    let i = (y >> TILE_SHIFT) * self.tw + (x >> TILE_SHIFT);
                    self.dirty[i / 64] |= 1 << (i % 64);
                    // SAFETY: the mirror has the screen's layout; (x, y) bounds checked.
                    unsafe { (self.mirror as *mut u32).add(y * self.fb.stride + x).write(seen) };
                    if let Some(shadow) = self.shadow.as_mut() {
                        shadow[y * self.ls + x] = value;
                    }
                    return;
                }
                let p = self.phys(x, y);
                // SAFETY: bounds checked against the mode the firmware reported.
                unsafe { self.fb.base.add(p).write_volatile(seen) };
            }
            if let Some(shadow) = self.shadow.as_mut() {
                shadow[i] = value;
            }
        }
    }

    /// Start keeping a copy of the screen in RAM. The screen must currently be a
    /// single colour (just cleared), since we cannot cheaply read it back.
    pub fn enable_back_buffer(&mut self, buffer: &'static mut [u32], term: &'static mut [u32]) {
        assert!(buffer.len() >= self.fb.stride * self.fb.height);
        assert!(term.len() >= self.fb.stride * self.fb.height);
        buffer.fill(self.encode(self.bg));
        term.fill(self.encode(self.bg));
        self.shadow = Some(buffer);
        self.term = Some(term);
    }

    /// Run `f` as terminal text drawing (see `term`).
    fn text<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let prev = self.text_op;
        self.text_op = true;
        let r = f(self);
        self.text_op = prev;
        r
    }

    /// Copy rows `y0..y1` of the terminal's picture to the screen, if it is shown.
    fn sync_rows(&mut self, y0: usize, y1: usize) {
        let (Some(term), true) = (self.term.as_ref(), self.term_visible) else { return };
        let (x0, x1, y0, y1) = match self.twin {
            Some((x, y, w, h)) => (x.min(self.w), (x + w).min(self.w), y0.max(y), y1.min(y + h).min(self.h)),
            None => (0, self.w - self.reserved_right, y0, y1.min(self.h)),
        };
        if y0 >= y1 || x0 >= x1 {
            return;
        }
        let ls = self.ls;
        if let Some(shadow) = self.shadow.as_mut() {
            for y in y0..y1 {
                shadow[y * ls + x0..y * ls + x1].copy_from_slice(&term[y * ls + x0..y * ls + x1]);
            }
        }
        // Inside the dock's island: under it (the island stays on top).
        self.island_fix(x0, y0, x1, y1);
        self.blit(x0, y0, x1, y1);
    }

    /// Show the terminal (copies its picture below the status bar onto the screen) or
    /// hide it (text keeps landing in its own buffer only).
    pub fn set_terminal_visible(&mut self, visible: bool) {
        if visible == self.term_visible {
            return;
        }
        self.term_visible = visible;
        if visible {
            let (top, h) = (self.reserved_top, self.h);
            self.sync_rows(top, h);
        }
    }

    /// Keep `px` pixels at the top for the status bar. Text already on screen moves
    /// down below it. Returns the bar's height.
    pub fn reserve_top(&mut self, px: usize) -> usize {
        let old = self.text_top();
        let new = if px == 0 { self.margin } else { px + self.margin / 2 };
        if new > old {
            let delta = new - old;
            // Make room at the bottom first (scrolling the old area), then move down.
            let bottom = self.text_bottom();
            self.text(|c| {
                while c.y + delta + c.line_height > bottom && c.y > c.text_top() {
                    c.scroll();
                }
            });
            self.reserved_top = px;
            let stride = self.ls;
            if let Some(term) = self.term.as_mut() {
                term.copy_within(old * stride..(bottom - delta) * stride, new * stride);
            }
            self.y += delta;
            let (w, bg) = (self.w, self.bg);
            self.text(|c| c.fill_as_is(0, px, w, new - px, bg));
            self.sync_rows(px, self.h);
        } else {
            self.reserved_top = px;
        }
        px
    }

    /// Keep `px` pixels at the right edge for the dock (terminal text wraps before it).
    #[allow(dead_code)]
    pub fn reserve_right(&mut self, px: usize) {
        self.reserved_right = px.min(self.w / 2);
        if self.x + self.char_width > self.w - self.reserved_right - self.margin {
            self.text(|c| c.newline());
        }
    }

    /// Keep `px` pixels at the bottom for the dock (terminal text ends above it).
    pub fn reserve_dock(&mut self, px: usize) {
        self.reserved_floor = px;
        if self.reserved_bottom < px {
            self.reserve_bottom(0);
        }
    }

    /// Width of the area left of the dock.
    pub fn content_width(&self) -> usize {
        self.w - self.reserved_right
    }

    /// Copy the terminal's picture to the screen again (after something covered it).
    pub fn redraw_terminal(&mut self) {
        let (top, bottom) = match self.twin {
            Some((_, y, _, h)) => (y, y + h),
            None => (self.reserved_top, self.text_bottom()),
        };
        self.sync_rows(top, bottom);
    }

    /// Put the Terminal's text grid in a window (x, y, w, h) on the desktop, or back
    /// on the whole screen. Returns whether it changed: then the window is emptied and
    /// the Terminal must draw all its rows again (`term::repaint`).
    pub fn set_term_window(&mut self, r: Option<(usize, usize, usize, usize)>) -> bool {
        if self.twin == r {
            return false;
        }
        self.twin = r;
        if let Some((x, y, w, h)) = r {
            let bg = self.bg;
            let shown = core::mem::replace(&mut self.term_visible, false);
            self.text(|c| c.fill_as_is(x, y, w, h, bg));
            self.term_visible = shown;
        }
        true
    }

    /// The keyboard's top inside the Terminal's window (None: no keys there).
    pub fn set_term_keys(&mut self, top: Option<usize>) {
        self.tkeys = top;
    }

    /// The Terminal's text area: left, right (exclusive), top, bottom.
    fn term_area(&self) -> (usize, usize, usize, usize) {
        let m = self.margin / 2;
        match self.twin {
            Some((x, y, w, h)) => {
                let bottom = (y + h).saturating_sub(m).min(self.text_bottom());
                let bottom = self.tkeys.map_or(bottom, |k| bottom.min(k.saturating_sub(m)));
                (x + m, (x + w).saturating_sub(m), y + m, bottom)
            }
            None => (self.margin, self.w - self.reserved_right - self.margin, self.text_top(), self.text_bottom()),
        }
    }

    /// The right edge of what the Terminal owns (its window, or left of the dock).
    fn term_right(&self) -> usize {
        match self.twin {
            Some((x, _, w, _)) => (x + w).min(self.w),
            None => self.w - self.reserved_right,
        }
    }

    fn text_top(&self) -> usize {
        if self.reserved_top == 0 { self.margin } else { self.reserved_top + self.margin / 2 }
    }

    /// Draw text in another font size (app drawing, not terminal text).
    #[track_caller]
    pub fn draw_text_sized(&mut self, x: usize, y: usize, text: &str, fg: Color, bg: Color, size: RasterHeight, bold: bool) {
        self.draw_text_scaled(x, y, text, fg, bg, size, bold, 1);
    }

    /// Like `draw_text_sized`, each font pixel drawn as a `scale` x `scale` block (big clock).
    #[allow(clippy::too_many_arguments)]
    #[track_caller]
    pub fn draw_text_scaled(&mut self, x: usize, y: usize, text: &str, fg: Color, bg: Color, size: RasterHeight, bold: bool, scale: usize) {
        self.inter_text(x, y, text, fg, Some(bg), None, size, bold, scale);
    }

    /// Text in the terminal's monospaced font (tables, command output).
    #[track_caller]
    pub fn draw_text_mono(&mut self, x: usize, y: usize, text: &str, fg: Color, bg: Color, size: RasterHeight, bold: bool) {
        let (fg, bg) = if lightlook::on(self.from.unwrap_or(core::panic::Location::caller())) { (lightlook::ink(fg, lightlook::fill(bg)), lightlook::fill(bg)) } else { (fg, bg) };
        self.mono_text(x, y, text, fg, bg, size, bold, 1);
    }

    /// Desktop text in Inter: proportional and anti-aliased. With `bg`, the text's box
    /// is filled with it first; without, letters blend into what is there. With `split`,
    /// the letters are its colour from that column on.
    #[allow(clippy::too_many_arguments)]
    #[track_caller]
    fn inter_text(&mut self, x: usize, y: usize, text: &str, fg: Color, bg: Option<Color>, split: Option<(usize, Color)>, size: RasterHeight, bold: bool, scale: usize) {
        let scale = scale.max(1);
        let wid = text_width(text, size, bold) * scale;
        let (fg, bg, split) = if lightlook::on(self.from.unwrap_or(core::panic::Location::caller())) {
            let bg = bg.map(lightlook::fill);
            // (Without a colour of its own, the ground is what is on the screen there.)
            let under = bg.unwrap_or_else(|| self.read_rect(x, y + size.val() / 2, 1, 1)[0]);
            let right = |s: (usize, Color)| (s.0, lightlook::ink(s.1, self.read_rect(s.0 + 1, y + size.val() / 2, 1, 1)[0]));
            (lightlook::ink(fg, under), bg, split.map(right))
        } else {
            (fg, bg, split)
        };
        let hide = !self.defer && self.shadow.is_some();
        self.defer = self.defer || self.shadow.is_some();
        let prev = self.text_op;
        self.text_op = false;
        let hgt = size.val() * scale;
        if let Some(b) = bg {
            let v = self.encode(b);
            for row in y..y + hgt {
                for col in x..(x + wid).min(self.w) {
                    self.put_pixel(col, row, v);
                }
            }
        }
        let mix = |f: u8, b: u8, i: u8| -> u8 { ((f as u16 * i as u16 + b as u16 * (255 - i as u16)) / 255) as u8 };
        let mut cx = x as isize;
        for ch in text.chars() {
            let Some(g) = glyph(ch, size, bold) else { continue };
            let gx = cx + (g.xoff as isize) * scale as isize;
            for row in 0..g.h {
                for col in 0..g.w {
                    let a = g.alpha[row * g.w + col];
                    if a == 0 {
                        continue;
                    }
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let px = gx + (col * scale + sx) as isize;
                            let py = y + row * scale + sy;
                            if px < 0 || px as usize >= self.w || py >= self.h {
                                continue;
                            }
                            let px = px as usize;
                            let under = match self.shadow.as_ref() {
                                Some(s) => self.decode(s[py * self.ls + px]),
                                None => bg.unwrap_or(self.bg),
                            };
                            let fg = split.filter(|s| px >= s.0).map_or(fg, |s| s.1);
                            let v = self.encode(Color(mix(fg.0, under.0, a), mix(fg.1, under.1, a), mix(fg.2, under.2, a)));
                            self.put_pixel(px, py, v);
                        }
                    }
                }
            }
            cx += (g.adv * scale) as isize;
        }
        self.text_op = prev;
        if hide {
            self.defer = false;
            let x0 = x.saturating_sub(4 * scale);
            self.blit(x0, y, (cx.max(0) as usize).max(x + wid) + 4 * scale, y + hgt);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn mono_text(&mut self, x: usize, y: usize, text: &str, fg: Color, bg: Color, size: RasterHeight, bold: bool, scale: usize) {
        if self.rot != 0 && self.shadow.is_some() && !self.defer {
            self.defer = true;
            self.mono_text(x, y, text, fg, bg, size, bold, scale);
            self.defer = false;
            let w = text.chars().count() * get_raster_width(FontWeight::Regular, size) * scale;
            self.blit(x, y, x + w, y + size.val() * scale);
            return;
        }
        let weight = if bold { FontWeight::Bold } else { FontWeight::Regular };
        let prev = self.text_op;
        self.text_op = false;
        let mix = |f: u8, b: u8, i: u8| -> u8 { ((f as u16 * i as u16 + b as u16 * (255 - i as u16)) / 255) as u8 };
        let mut cx = x;
        for ch in text.chars() {
            let Some(r) = get_raster(ch, weight, size).or_else(|| get_raster('?', weight, size)) else { continue };
            if cx + r.width() * scale > self.w {
                break;
            }
            for (dy, row) in r.rows().enumerate() {
                for (dx, &i) in row.iter().enumerate() {
                    let v = self.encode(Color(mix(fg.0, bg.0, i), mix(fg.1, bg.1, i), mix(fg.2, bg.2, i)));
                    for sy in 0..scale {
                        for sx in 0..scale {
                            self.put_pixel(cx + dx * scale + sx, y + dy * scale + sy, v);
                        }
                    }
                }
            }
            cx += r.width() * scale;
        }
        self.text_op = prev;
    }

    fn pointer_scale(&self) -> usize {
        if self.fb.height >= 1000 { 2 } else { 1 }
    }

    /// Put the screen back to the back buffer's picture where the pointer is.
    fn hide_pointer(&mut self) {
        if self.hw_cursor {
            return;
        }
        let (Some((px, py)), true) = (self.pointer, self.shadow.is_some()) else { return };
        let k = self.pointer_scale();
        // Even while the screen is frozen (screenshot editor, snip): the pointer is
        // drawn regardless, so rubbing it out must be too, or it leaves a trail.
        let was = core::mem::replace(&mut self.frozen, 0);
        self.blit(px, py, px + 11 * k, py + 17 * k);
        self.frozen = was;
    }

    /// Draw the pointer onto the screen (only; see `pointer`).
    pub fn draw_pointer(&mut self) {
        if self.pointer.is_none() || self.hw_cursor {
            return;
        }
        if self.shadow.is_none() || self.asleep {
            return;
        }
        if self.frame != 0 {
            // The frame clock draws the pointer into each picture it shows (and
            // `hide_pointer` already marked the old spot). Marking here would make
            // every console call dirty a frame: a swap at every refresh, forever.
            return;
        }
        let base = self.fb.base;
        self.pointer_into(base, false);
    }

    /// Hand the pointer to the GPU's cursor plane (landscape only: the plane isn't
    /// rotated with our drawing). `image` gets the pointer as 32-bit ARGB, `side` px
    /// square. False if the screen is rotated.
    pub fn enter_hw_cursor(&mut self, image: *mut u32, side: usize) -> bool {
        if self.rot != 0 || self.shadow.is_none() {
            return false;
        }
        let k = self.pointer_scale();
        for (r, row) in POINTER.iter().enumerate() {
            for (c, ch) in row.bytes().enumerate() {
                let v = match ch {
                    b'#' => 0xFF00_0000u32,
                    b'.' => 0xFFFF_FFFF,
                    _ => 0,
                };
                for dy in 0..k {
                    for dx in 0..k {
                        let (x, y) = (c * k + dx, r * k + dy);
                        if x < side && y < side {
                            // SAFETY: inside the side x side image.
                            unsafe { image.add(y * side + x).write(v) };
                        }
                    }
                }
            }
        }
        let mut l = image as usize;
        while l < image as usize + side * side * 4 {
            // SAFETY: lines of the image just written; the display reads memory.
            unsafe { core::arch::x86_64::_mm_clflush(l as *const u8) };
            l += 64;
        }
        self.hide_pointer();
        self.hw_cursor = true;
        crate::gpu::cursor_move(self.pointer);
        true
    }

    /// Back to drawing the pointer ourselves (rotation, `gpu cursor off`).
    pub fn leave_hw_cursor(&mut self) {
        if !self.hw_cursor {
            return;
        }
        crate::gpu::cursor_move(None);
        self.hw_cursor = false;
        self.draw_pointer();
    }

    /// Draw the pointer into a screen picture at `base` (same layout as the screen;
    /// `flush`: written through the CPU cache, so push the lines out for the display).
    fn pointer_into(&self, base: *mut u32, flush: bool) {
        if self.hw_cursor {
            return;
        }
        let Some((px, py)) = self.pointer else { return };
        let k = self.pointer_scale();
        let (black, white) = (self.encode(Color(0, 0, 0)), self.encode(Color(0xFF, 0xFF, 0xFF)));
        for (r, row) in POINTER.iter().enumerate() {
            for (c, ch) in row.bytes().enumerate() {
                let v = match ch {
                    b'#' => black,
                    b'.' => white,
                    _ => continue,
                };
                for dy in 0..k {
                    for dx in 0..k {
                        let (x, y) = (px + c * k + dx, py + r * k + dy);
                        if x < self.w && y < self.h {
                            let p = self.phys(x, y);
                            // SAFETY: bounds checked.
                            unsafe { base.add(p).write_volatile(v) };
                        }
                    }
                }
            }
            if flush {
                for dy in 0..k {
                    let y = py + r * k + dy;
                    if y < self.h {
                        let a = base as usize + self.phys(px.min(self.w - 1), y) * 4;
                        let e = base as usize + self.phys((px + 11 * k).min(self.w - 1), y) * 4;
                        let mut l = a & !63;
                        while l <= e {
                            // SAFETY: lines of the picture we just wrote.
                            unsafe { core::arch::x86_64::_mm_clflush(l as *const u8) };
                            l += 64;
                        }
                    }
                }
            }
        }
    }

    /// Screen off: paint it black and keep drawing into the back buffer only.
    /// Screen on: copy the back buffer's picture back. Needs a back buffer.
    pub fn set_asleep(&mut self, asleep: bool) -> bool {
        if self.shadow.is_none() {
            return false;
        }
        if asleep == self.asleep {
            return true;
        }
        let n = self.fb.stride * self.fb.height;
        if asleep {
            self.hide_pointer();
            self.asleep = true;
            for i in (0..n).filter(|_| self.frame == 0) {
                // SAFETY: inside the framebuffer.
                unsafe { self.fb.base.add(i).write_volatile(0) };
            }
        } else {
            self.asleep = false;
            // The whole picture goes back even if a screen change was half-way
            // (frozen) when the Surface went to sleep: otherwise it stayed black.
            let was = core::mem::replace(&mut self.frozen, 0);
            let (w, h) = (self.w, self.h);
            self.blit(0, 0, w, h);
            self.frozen = was;
            self.draw_pointer();
        }
        true
    }

    /// For the wake log: flags, and how many of 64 sample pixels are not black in the
    /// back buffer and on the screen.
    pub fn picture_report(&self) -> alloc::string::String {
        let Some(shadow) = self.shadow.as_ref() else { return alloc::string::String::from("no back buffer") };
        let (mut back, mut screen) = (0, 0);
        for k in 0..64 {
            let (x, y) = (self.w * (k % 8 * 2 + 1) / 16, self.h * (k / 8 * 2 + 1) / 16);
            if shadow[y * self.ls + x] & 0xFFFFFF != 0 {
                back += 1;
            }
            // SAFETY: phys() maps inside the framebuffer.
            if unsafe { self.fb.base.add(self.phys(x, y)).read_volatile() } & 0xFFFFFF != 0 {
                screen += 1;
            }
        }
        alloc::format!("frozen {} ({} ms) defer {} asleep {} rot {}, not-black samples: back buffer {back}/64, screen {screen}/64", self.frozen, self.frozen_ms(), self.defer, self.asleep, self.rot)
    }

    /// Where the mouse pointer is (None while hidden).
    pub fn pointer_at(&self) -> Option<(usize, usize)> {
        self.pointer
    }

    /// Move (or hide, with None) the mouse pointer.
    pub fn set_pointer(&mut self, at: Option<(usize, usize)>) {
        if at == self.pointer {
            return;
        }
        if self.hw_cursor {
            self.pointer = at;
            crate::gpu::cursor_move(at);
            return;
        }
        self.hide_pointer();
        self.pointer = at;
        self.draw_pointer();
    }

    pub fn width(&self) -> usize {
        self.w
    }

    pub fn height(&self) -> usize {
        self.h
    }

    pub fn line_height(&self) -> usize {
        self.line_height
    }

    #[allow(dead_code)]
    pub fn char_width(&self) -> usize {
        self.char_width
    }

    pub fn background(&self) -> Color {
        self.bg
    }

    pub fn margin(&self) -> usize {
        self.margin
    }

    /// Keep `lines` text lines at the bottom for a status panel. Returns its top edge.
    pub fn reserve_bottom(&mut self, lines: usize) -> usize {
        let reserved = (lines * self.line_height + self.margin / 2).max(self.reserved_floor);
        let new_bottom = self.h - self.margin - reserved;
        self.text(|c| {
            // Scroll inside the old area, so lines below the new edge move up whole
            // instead of being cut.
            while c.y + c.line_height > new_bottom && c.y > c.text_top() {
                c.scroll();
            }
            c.reserved_bottom = reserved;
            while c.y + c.line_height > c.text_bottom() {
                c.scroll();
            }
            // Wipe text that was below the new bottom edge.
            let (w, bottom, h, bg) = (c.w, c.text_bottom(), c.h, c.bg);
            c.fill_as_is(0, bottom, w, h - bottom, bg);
        });
        self.text_bottom() + self.margin / 2
    }

    /// `reserve_bottom(0)` without moving or wiping anything: the Terminal is a
    /// window (it draws its own rows), and the wipe painted a dark strip across the
    /// screen above the dock.
    pub fn unreserve_quiet(&mut self) {
        self.reserved_bottom = (self.margin / 2).max(self.reserved_floor);
    }

    /// Where `reserve_bottom(lines)` would put the panel's top edge (no change made).
    pub fn bottom_panel_top(&self, lines: usize) -> usize {
        self.h - self.margin - lines * self.line_height
    }

    fn text_bottom(&self) -> usize {
        self.h - self.margin - self.reserved_bottom
    }

    /// Draw text at a fixed pixel position without moving the cursor.
    #[allow(dead_code)]
    pub fn draw_text_at(&mut self, x: usize, y: usize, text: &str, fg: Color, bg: Color) {
        let saved_op = core::mem::replace(&mut self.text_op, false);
        let saved = (self.x, self.y, self.fg, self.bg);
        (self.x, self.y, self.fg, self.bg) = (x, y, fg, bg);
        for c in text.chars() {
            if self.x + self.char_width > self.w - self.margin {
                break;
            }
            self.draw_glyph(c);
        }
        (self.x, self.y, self.fg, self.bg) = saved;
        self.text_op = saved_op;
    }

    /// Turn a raw pixel (as `grab` gives them) into a colour.
    pub fn decode(&self, v: u32) -> Color {
        let (a, g, b) = ((v >> 16) as u8, (v >> 8) as u8, v as u8);
        match self.fb.order {
            PixelOrder::Rgb => Color(b, g, a),
            PixelOrder::Bgr => Color(a, g, b),
        }
    }

    /// The picture in a rectangle (from the back buffer), row by row.
    pub fn read_rect(&self, x: usize, y: usize, w: usize, h: usize) -> alloc::vec::Vec<Color> {
        let mut out = alloc::vec::Vec::with_capacity(w * h);
        for row in y..y + h {
            let there = match self.shadow.as_ref() {
                Some(s) if row < self.h => &s[row * self.ls..][x.min(self.w)..(x + w).min(self.w)],
                _ => &[],
            };
            out.extend(there.iter().map(|&v| self.decode(v)));
            // (Past the edge: the background.)
            out.resize(out.len() + w - there.len(), self.bg);
        }
        out
    }

    /// Put a picture into a rectangle. `show` false: only into the back buffer (the
    /// screen keeps what it has until a later `write_rect` or blit).
    pub fn write_rect(&mut self, x: usize, y: usize, w: usize, h: usize, px: &[Color], show: bool) {
        let prev = (self.defer, self.text_op);
        self.text_op = false;
        self.defer = self.shadow.is_some();
        for row in 0..h {
            for col in 0..w {
                let v = self.encode(px[row * w + col]);
                self.put_pixel(x + col, y + row, v);
            }
        }
        (self.defer, self.text_op) = prev;
        if show && self.shadow.is_some() && !self.defer {
            self.blit(x, y, x + w, y + h);
        }
    }

    /// Lay a picture with coverage over what is in the back buffer (not shown until a
    /// later blit): `mix(face, cover, there)` gives each pixel whose cover isn't 0;
    /// cover 255 takes the face as it is. Pixels with no cover are not touched, so
    /// an icon's empty corners cost nothing (the dock zoom draws a dozen icons a frame).
    pub fn blend_over(&mut self, x: usize, y: usize, w: usize, h: usize, px: &[(Color, u8)], mix: impl Fn(Color, u8, Color) -> Color) {
        if px.len() < w * h {
            return;
        }
        let prev = (self.defer, self.text_op);
        self.text_op = false;
        self.defer = self.shadow.is_some();
        for row in 0..h.min(self.h.saturating_sub(y)) {
            for col in 0..w.min(self.w.saturating_sub(x)) {
                let (face, a) = px[row * w + col];
                if a == 0 {
                    continue;
                }
                let (sx, sy) = (x + col, y + row);
                let c = if a == 255 {
                    face
                } else {
                    let there = match self.shadow.as_ref() {
                        Some(s) => self.decode(s[sy * self.ls + sx]),
                        None => self.bg,
                    };
                    mix(face, a, there)
                };
                let v = self.encode(c);
                self.put_pixel(sx, sy, v);
            }
        }
        (self.defer, self.text_op) = prev;
    }

    /// Like `write_rect`, but a pixel only changes where the back buffer still holds
    /// `expect` there (what the caller drew last). Anything drawn there since by someone
    /// else is left alone. `expect` becomes what is now there for the pixels written.
    /// Returns how many pixels were left alone.
    pub fn write_rect_where(&mut self, x: usize, y: usize, w: usize, h: usize, px: &[Color], expect: &mut [Color], show: bool) -> usize {
        if self.shadow.is_none() || px.len() < w * h || expect.len() < w * h {
            self.write_rect(x, y, w, h, px, show);
            return 0;
        }
        let prev = (self.defer, self.text_op);
        self.text_op = false;
        self.defer = true;
        let mut kept = 0;
        for row in 0..h {
            let sy = y + row;
            if sy >= self.h {
                break;
            }
            for col in 0..w {
                let sx = x + col;
                if sx >= self.w {
                    break;
                }
                let i = row * w + col;
                let now = self.shadow.as_ref().map_or(0, |s| s[sy * self.ls + sx]);
                if now != self.encode(expect[i]) {
                    kept += 1;
                    continue;
                }
                let v = self.encode(px[i]);
                if v != now {
                    self.put_pixel(sx, sy, v);
                }
                expect[i] = px[i];
            }
        }
        (self.defer, self.text_op) = prev;
        if show && !self.defer {
            self.blit(x, y, x + w, y + h);
        }
        kept
    }

    /// A rectangle of the back buffer as raw pixels (for window animations).
    /// What is drawn there in the layer being drawn on now: outside menus and the
    /// dock (`over` off) that is what lies UNDER the dock's island, so a picture an app
    /// takes of its own window and puts back later never has the island baked in.
    pub fn grab(&self, x: usize, y: usize, w: usize, h: usize) -> alloc::vec::Vec<u32> {
        if self.over {
            self.grab_all(x, y, w, h)
        } else {
            self.grab_lower(x, y, w, h)
        }
    }

    /// Exactly what the screen shows (island included): for screenshots.
    pub fn grab_all(&self, x: usize, y: usize, w: usize, h: usize) -> alloc::vec::Vec<u32> {
        let mut out = alloc::vec![self.encode(self.bg); w * h];
        if let Some(s) = self.shadow.as_ref() {
            for row in 0..h.min(self.h.saturating_sub(y)) {
                let n = w.min(self.w.saturating_sub(x));
                let src = (y + row) * self.ls + x;
                out[row * w..row * w + n].copy_from_slice(&s[src..src + n]);
            }
        }
        out
    }

    /// Back buffer only: copy columns x0..x1, rows y0..y1 of a raw picture (`src`,
    /// `sw` wide, its top left on the screen at (ax, ay)) back into place.
    #[allow(clippy::too_many_arguments)]
    pub fn put_part(&mut self, src: &[u32], sw: usize, ax: usize, ay: usize, x0: usize, y0: usize, x1: usize, y1: usize) {
        let (x1, y1) = (x1.min(self.w).min(ax + sw), y1.min(self.h));
        let ls = self.ls;
        let Some(s) = self.shadow.as_mut() else { return };
        if x0 >= x1 || x0 < ax || y0 < ay {
            return;
        }
        for y in y0..y1 {
            let from = (y - ay) * sw + (x0 - ax);
            if from + (x1 - x0) > src.len() {
                break;
            }
            s[y * ls + x0..y * ls + x1].copy_from_slice(&src[from..from + (x1 - x0)]);
        }
        self.island_fix(x0, y0, x1, y1);
    }

    /// Back buffer only: a raw picture (`sw` x `sh`, unscaled) with its top left at
    /// (x, y), which may be off the screen, clipped to columns cx0..cx1, rows cy0..cy1.
    #[allow(clippy::too_many_arguments)]
    pub fn put_clipped(&mut self, src: &[u32], sw: usize, sh: usize, x: i32, y: i32, clip: (usize, usize, usize, usize)) {
        let (cx0, cy0, cx1, cy1) = (clip.0 as i32, clip.1 as i32, clip.2.min(self.w) as i32, clip.3.min(self.h) as i32);
        let (xa, xb) = (x.max(cx0), (x + sw as i32).min(cx1));
        let (ya, yb) = (y.max(cy0), (y + sh as i32).min(cy1));
        if xa >= xb || ya >= yb || src.len() < sw * sh {
            return;
        }
        let ls = self.ls;
        let Some(s) = self.shadow.as_mut() else { return };
        let (n, sx) = ((xb - xa) as usize, (xa - x) as usize);
        for py in ya..yb {
            let from = (py - y) as usize * sw + sx;
            let to = py as usize * ls + xa as usize;
            s[to..to + n].copy_from_slice(&src[from..from + n]);
        }
        self.island_fix(xa as usize, ya as usize, xb as usize, yb as usize);
    }

    /// `put_clipped` for a window with round top corners (`r`): what is behind them stays.
    #[allow(clippy::too_many_arguments)]
    pub fn put_window(&mut self, src: &[u32], sw: usize, sh: usize, x: i32, y: i32, clip: (usize, usize, usize, usize), r: usize) {
        let r = r.min(sw / 2).min(sh);
        for row in 0..r {
            let cut = corner_cut(r, row);
            let part = (clip.0.max((x + cut as i32).max(0) as usize), clip.1.max((y + row as i32).max(0) as usize), clip.2.min((x + (sw - cut) as i32).max(0) as usize), clip.3.min((y + row as i32 + 1).max(0) as usize));
            self.put_clipped(src, sw, sh, x, y, part);
        }
        self.put_clipped(src, sw, sh, x, y, (clip.0, clip.1.max((y + r as i32).max(0) as usize), clip.2, clip.3));
    }

    /// Back buffer only: a raw picture (`sw` x `sh`) scaled to fill (x, y, w, h),
    /// nearest pixel, clipped to columns cx0..cx1 and rows cy0..cy1.
    #[allow(clippy::too_many_arguments)]
    pub fn put_scaled(&mut self, src: &[u32], sw: usize, sh: usize, x: i32, y: i32, w: usize, h: usize, clip: (usize, usize, usize, usize)) {
        if w == 0 || h == 0 || sw == 0 || sh == 0 {
            return;
        }
        let (cx0, cy0, cx1, cy1) = (clip.0, clip.1, clip.2.min(self.w), clip.3.min(self.h));
        let ls = self.ls;
        let Some(s) = self.shadow.as_mut() else { return };
        let xa = (x.max(cx0 as i32)) as usize;
        let xb = ((x + w as i32).min(cx1 as i32)).max(0) as usize;
        if xa >= xb {
            return;
        }
        let cols: alloc::vec::Vec<usize> = (xa..xb).map(|px| ((px as i32 - x) as usize * sw / w).min(sw - 1)).collect();
        let ya = (y.max(cy0 as i32)) as usize;
        let yb = ((y + h as i32).min(cy1 as i32)).max(0) as usize;
        for py in ya..yb {
            let sy = ((py as i32 - y) as usize * sh / h).min(sh - 1);
            let row = &src[sy * sw..sy * sw + sw];
            let dst = &mut s[py * ls + xa..py * ls + xb];
            for (d, &c) in dst.iter_mut().zip(cols.iter()) {
                *d = row[c];
            }
        }
        self.island_fix(xa, ya, xb, yb);
    }

    /// After a bulk copy into the back buffer (columns x0..x1, rows y0..y1): the part
    /// over the island goes beneath it (or, drawing on top, becomes what it shows).
    fn island_fix(&mut self, x0: usize, y0: usize, x1: usize, y1: usize) {
        let Some((ix0, iy0, ix1, iy1)) = self.island else { return };
        let (ax, bx, ay, by) = (x0.max(ix0), x1.min(ix1), y0.max(iy0), y1.min(iy1));
        if ax >= bx || ay >= by {
            return;
        }
        let (ls, iw, over) = (self.ls, ix1 - ix0, self.over);
        let Some(s) = self.shadow.as_mut() else { return };
        if self.top.len() < iw * (iy1 - iy0) || self.under.len() < iw * (iy1 - iy0) {
            return;
        }
        for y in ay..by {
            let row = &mut s[y * ls + ax..y * ls + bx];
            let j = (y - iy0) * iw + (ax - ix0);
            let n = bx - ax;
            if over {
                self.top[j..j + n].copy_from_slice(row);
            } else {
                self.under[j..j + n].copy_from_slice(row);
                row.copy_from_slice(&self.top[j..j + n]);
            }
        }
        if !over {
            ISLAND_DIRTY.store(true, core::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Where the dock's island is (x, y, w, h), or None when it isn't shown: what
    /// was beneath the old place shows again, the new place keeps what is there now.
    pub fn set_island(&mut self, r: Option<(usize, usize, usize, usize)>) {
        let new = r.map(|(x, y, w, h)| (x.min(self.w), y.min(self.h), (x + w).min(self.w), (y + h).min(self.h)));
        if new == self.island {
            return;
        }
        let ls = self.ls;
        if let (Some((x0, y0, x1, y1)), Some(s)) = (self.island, self.shadow.as_mut()) {
            let iw = x1 - x0;
            if self.under.len() >= iw * (y1 - y0) {
                for y in y0..y1 {
                    s[y * ls + x0..y * ls + x1].copy_from_slice(&self.under[(y - y0) * iw..(y - y0 + 1) * iw]);
                }
            }
        }
        self.island = None;
        self.under.clear();
        self.top.clear();
        if let (Some((x0, y0, x1, y1)), Some(s)) = (new, self.shadow.as_ref()) {
            if x0 < x1 && y0 < y1 {
                for y in y0..y1 {
                    self.under.extend_from_slice(&s[y * ls + x0..y * ls + x1]);
                }
                self.top = self.under.clone();
                self.island = new;
            }
        }
    }

    /// The island's area shows what is beneath it (before the island is drawn again).
    pub fn island_lower(&mut self) {
        let Some((x0, y0, x1, y1)) = self.island else { return };
        let (ls, iw) = (self.ls, x1 - x0);
        let Some(s) = self.shadow.as_mut() else { return };
        if self.under.len() < iw * (y1 - y0) {
            return;
        }
        for y in y0..y1 {
            s[y * ls + x0..y * ls + x1].copy_from_slice(&self.under[(y - y0) * iw..(y - y0 + 1) * iw]);
        }
        self.top.clone_from(&self.under);
    }

    /// Draw on top of the island (true) or beneath it (false). Returns the setting before.
    pub fn set_over(&mut self, over: bool) -> bool {
        core::mem::replace(&mut self.over, over)
    }

    /// The island's area (x, y, w, h), if shown.
    pub fn island(&self) -> Option<(usize, usize, usize, usize)> {
        self.island.map(|(x0, y0, x1, y1)| (x0, y0, x1 - x0, y1 - y0))
    }

    /// Like `grab`, but what is beneath the dock's island where it covers (a window
    /// partly behind it).
    pub fn grab_lower(&self, x: usize, y: usize, w: usize, h: usize) -> alloc::vec::Vec<u32> {
        let mut out = self.grab_all(x, y, w, h);
        let Some((x0, y0, x1, y1)) = self.island else { return out };
        let iw = x1 - x0;
        if self.under.len() < iw * (y1 - y0) {
            return out;
        }
        let (ax, bx, ay, by) = (x.max(x0), (x + w).min(x1), y.max(y0), (y + h).min(y1));
        for py in ay..by {
            for px in ax..bx {
                out[(py - y) * w + (px - x)] = self.under[(py - y0) * iw + (px - x0)];
            }
        }
        out
    }

    /// Freeze or unfreeze the screen (see `frozen`). Unfreezing does not copy the back
    /// buffer out: call `show_rect` for that.
    #[track_caller]
    pub fn set_frozen(&mut self, frozen: bool) -> bool {
        if frozen {
            let l = core::panic::Location::caller();
            *LAST_FREEZE.lock() = (l.file(), l.line());
        }
        if frozen && self.frozen == 0 {
            self.frozen_since = crate::time::uptime_ms();
        }
        core::mem::replace(&mut self.frozen, frozen as u32) > 0
    }

    /// Freeze the screen (one more level; see `frozen`).
    #[track_caller]
    pub fn freeze(&mut self) {
        let l = core::panic::Location::caller();
        *LAST_FREEZE.lock() = (l.file(), l.line());
        if self.frozen == 0 {
            self.frozen_since = crate::time::uptime_ms();
        }
        self.frozen += 1;
    }

    /// Undo one `freeze`. Does not copy the back buffer out: call `show_rect` for that.
    pub fn thaw(&mut self) {
        self.frozen = self.frozen.saturating_sub(1);
    }

    /// Who froze the screen last (file, line), for the stuck-freeze message.
    pub fn last_freeze(&self) -> (&'static str, u32) {
        *LAST_FREEZE.lock()
    }

    /// How long the screen has been frozen (0 if it isn't), in ms.
    pub fn frozen_ms(&self) -> u64 {
        if self.frozen == 0 { 0 } else { crate::time::uptime_ms().saturating_sub(self.frozen_since) }
    }

    /// Show a rectangle of the back buffer even while the screen is frozen (an
    /// overlay that owns the whole screen, like the screenshot editor).
    pub fn show_rect_always(&mut self, x: usize, y: usize, w: usize, h: usize) {
        if self.shadow.is_some() {
            let was = core::mem::replace(&mut self.frozen, 0);
            self.blit(x, y, x + w, y + h);
            self.frozen = was;
        }
    }

    /// May the GPU put a program's picture into columns x0..x1, rows y0..y1 of both the
    /// back buffer and the frame mirror (gpu::progpic)? Plain upright GPU frames, nothing
    /// held back, the island not in it, a program's pixel order.
    pub fn gpu_put_ok(&self, x0: usize, y0: usize, x1: usize, y1: usize) -> bool {
        let island = self.island.is_some_and(|(ix0, iy0, ix1, iy1)| x0 < ix1 && ix0 < x1 && y0 < iy1 && iy0 < y1);
        self.frame == 2 && self.rot == 0 && self.ls == self.fb.stride && self.shadow.is_some() && !self.asleep && self.frozen == 0 && !self.defer && !self.over && !island && x1 <= self.w && y1 <= self.h && x0 < x1 && y0 < y1 && self.encode_rgb(0xFF0000) == 0xFF0000
    }

    /// After the GPU put a program's picture there (`gpu_put_ok` still true): what goes
    /// over it on the screen only (tip, small window) and the frame mark, as `show_rect`.
    pub fn gpu_put_done(&mut self, x0: usize, y0: usize, x1: usize, y1: usize) {
        self.blit_tip(x0, y0, x1, y1);
        self.mark(x0, y0, x1, y1);
    }

    /// Show a rectangle of the back buffer on the screen (after hidden drawing).
    pub fn show_rect(&mut self, x: usize, y: usize, w: usize, h: usize) {
        if self.shadow.is_some() {
            self.blit(x, y, x + w, y + h);
        }
    }

    /// A whole-screen picture (0x00RRGGBB, `width` x `height`) straight onto the screen,
    /// leaving the back buffer alone (start-up and shutdown pictures). Only upright
    /// and awake; false otherwise.
    pub fn present(&mut self, src: &[u32]) -> bool {
        self.leave_frames();
        if self.rot != 0 || self.asleep || src.len() < self.w * self.h || self.w > self.fb.width || self.h > self.fb.height {
            return false;
        }
        let (st, base, w) = (self.fb.stride, self.fb.base, self.w);
        for y in 0..self.h {
            let row = &src[y * w..y * w + w];
            match self.fb.order {
                // SAFETY: rows inside the physical mode's pixels.
                PixelOrder::Bgr => unsafe { core::ptr::copy_nonoverlapping(row.as_ptr(), base.add(y * st), w) },
                PixelOrder::Rgb => {
                    for (x, &v) in row.iter().enumerate() {
                        let v = (v & 0xff00) | (v >> 16 & 0xff) | (v & 0xff) << 16;
                        // SAFETY: as above.
                        unsafe { base.add(y * st + x).write_volatile(v) };
                    }
                }
            }
        }
        true
    }

    /// Copy the back buffer out as a whole-screen picture (0x00RRGGBB, `width` x
    /// `height`), the kind `present` shows. Only upright; false otherwise.
    pub fn copy_back(&self, dst: &mut [u32]) -> bool {
        let Some(s) = self.shadow.as_ref() else { return false };
        if self.rot != 0 || dst.len() < self.w * self.h {
            return false;
        }
        for (y, row) in dst.chunks_exact_mut(self.w).take(self.h).enumerate() {
            row.copy_from_slice(&s[y * self.ls..y * self.ls + self.w]);
            if let PixelOrder::Rgb = self.fb.order {
                for v in row {
                    *v = (*v & 0xff00) | (*v >> 16 & 0xff) | (*v & 0xff) << 16;
                }
            }
        }
        true
    }

    /// Hold drawing back from the screen (it still lands in the back buffer). Returns
    /// the previous setting.
    pub fn set_hidden(&mut self, hidden: bool) -> bool {
        let prev = self.defer;
        self.defer = hidden && self.shadow.is_some();
        prev
    }

    /// Text straight over what is already there (anti-aliased against each pixel).
    /// The lock screen's big clock (digits, ':' and space only), blended over what is there.
    /// `half`: at half its size (each pixel the middle of four).
    pub fn draw_clock(&mut self, x: usize, y: usize, text: &str, fg: Color, half: bool) {
        let hide = !self.defer && self.shadow.is_some();
        self.defer = self.defer || self.shadow.is_some();
        let prev = self.text_op;
        self.text_op = false;
        let mix = |f: u8, b: u8, i: u8| -> u8 { ((f as u16 * i as u16 + b as u16 * (255 - i as u16)) / 255) as u8 };
        let mut cx = x as isize;
        let s = if half { 2 } else { 1 };
        let h = clock_height() / s;
        for ch in text.chars() {
            let Some((adv, xoff, full, alpha)) = clock_glyph(ch) else { continue };
            let (adv, xoff, w) = (adv / s, xoff / s as i16, full / s);
            let gx = cx + xoff as isize;
            for row in 0..h {
                for col in 0..w {
                    let a = if half {
                        let at = 2 * row * full + 2 * col;
                        ((alpha[at] as u16 + alpha[at + 1] as u16 + alpha[at + full] as u16 + alpha[at + full + 1] as u16) / 4) as u8
                    } else {
                        alpha[row * w + col]
                    };
                    let px = gx + col as isize;
                    let py = y + row;
                    if a == 0 || px < 0 || px as usize >= self.w || py >= self.h {
                        continue;
                    }
                    let px = px as usize;
                    let under = match self.shadow.as_ref() {
                        Some(s) => self.decode(s[py * self.ls + px]),
                        None => self.bg,
                    };
                    let v = self.encode(Color(mix(fg.0, under.0, a), mix(fg.1, under.1, a), mix(fg.2, under.2, a)));
                    self.put_pixel(px, py, v);
                }
            }
            cx += adv as isize;
        }
        self.text_op = prev;
        if hide {
            self.defer = false;
            self.blit(x, y, (cx.max(0) as usize).max(x), y + h);
        }
    }

    #[track_caller]
    pub fn draw_text_over(&mut self, x: usize, y: usize, text: &str, fg: Color, size: RasterHeight, bold: bool) {
        self.inter_text(x, y, text, fg, None, None, size, bold, 1);
    }

    /// Like `draw_text_over` where the ground changes under the text: `left` up to column
    /// `at`, `right` from there on (a slider's label, half on its filled part).
    #[allow(clippy::too_many_arguments)]
    #[track_caller]
    pub fn draw_text_split(&mut self, x: usize, y: usize, text: &str, at: usize, left: Color, right: Color, size: RasterHeight, bold: bool) {
        self.inter_text(x, y, text, left, None, Some((at, right)), size, bold, 1);
    }

    /// Draw one pixel (for pictures such as camera frames).
    pub fn put_rgb(&mut self, x: usize, y: usize, c: Color) {
        let v = self.encode(c);
        self.put_pixel(x, y, v);
    }

    #[track_caller]
    pub fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, color: Color) {
        let light = !self.text_op && lightlook::on(self.from.unwrap_or(core::panic::Location::caller()));
        let color = match light {
            true if w.min(h) <= 4 => lightlook::line(color),
            true => lightlook::fill(color),
            false => color,
        };
        self.fill_as_is(x, y, w, h, color);
    }

    /// What `f` draws, `at` draws: for helpers that draw for other files.
    pub fn drawn_from(&mut self, at: &'static core::panic::Location<'static>, f: impl FnOnce(&mut Console)) {
        let before = self.from.replace(at);
        f(self);
        self.from = before;
    }

    /// `fill_rect` with a colour that is the same in the light look.
    pub fn fill_as_is(&mut self, x: usize, y: usize, w: usize, h: usize, color: Color) {
        if self.rot != 0 && self.shadow.is_some() && !self.defer {
            self.defer = true;
            self.fill_as_is(x, y, w, h, color);
            self.defer = false;
            if !self.text_op || self.term_visible {
                self.blit(x, y, x + w, y + h);
            }
            return;
        }
        let value = self.encode(color);
        for row in y..(y + h).min(self.h) {
            for col in x..(x + w).min(self.w) {
                self.put_pixel(col, row, value);
            }
        }
    }

    /// Clear the whole screen and show the terminal full-screen (boot, crash screens).
    pub fn clear(&mut self, color: Color) {
        self.bg = color;
        self.term_visible = true;
        self.reserved_top = 0;
        self.reserved_right = 0;
        self.twin = None;
        self.reserved_bottom = 0;
        self.reserved_floor = 0;
        let (w, h) = (self.w, self.h);
        self.text(|c| c.fill_as_is(0, 0, w, h, color));
        self.x = self.margin;
        self.y = self.margin;
    }

    /// Clear the scrolling text area (not the reserved bottom part).
    pub fn clear_text_area(&mut self) {
        let (w, bottom, bg) = (self.w, self.text_bottom(), self.bg);
        let top = (self.h / 120).max(4).max(self.reserved_top);
        self.text(|c| c.fill_as_is(0, top, w, bottom - top, bg));
        self.x = self.margin;
        self.y = self.text_top();
    }

    // ---- the Terminal's text grid (term.rs) ----

    /// Columns and rows of text that fit in the text area now.
    pub fn term_grid(&self) -> (usize, usize) {
        let (l, r, t, b) = self.term_area();
        let cols = r.saturating_sub(l) / self.char_width;
        let rows = b.saturating_sub(t) / self.line_height;
        (cols.max(8), rows.max(1))
    }

    /// Draw text row `k` of the Terminal (the rest of the row is emptied), then show it.
    pub fn term_row(&mut self, k: usize, cells: &[crate::term::Cell]) {
        let (left, _, top, bottom) = self.term_area();
        let (y, w, lh, bg) = (top + k * self.line_height, self.term_right(), self.line_height, self.bg);
        if y + lh > bottom {
            return;
        }
        let saved = (self.x, self.y, self.fg);
        // Into the Terminal's own picture first, so the row changes in one go.
        let shown = core::mem::replace(&mut self.term_visible, false);
        self.text(|c| {
            (c.x, c.y) = (left, y);
            for cell in cells {
                c.fg = if cell.inv { bg } else { cell.fg };
                c.bg = if cell.inv { cell.fg } else { bg };
                // The space between two rows of text belongs to the cursor block too.
                if cell.inv {
                    let (x, cw) = (c.x, c.char_width);
                    c.fill_as_is(x, y, cw, lh, cell.fg);
                }
                c.draw_glyph(cell.ch);
            }
            c.bg = bg;
            let (x, size) = (c.x, c.size.val());
            c.fill_as_is(x, y, w.saturating_sub(x), lh, bg);
            // Under the letters (an old cursor block reached there).
            for cell in cells.iter().enumerate().filter(|(_, cell)| !cell.inv).map(|(i, _)| i) {
                c.fill_as_is(left + cell * c.char_width, y + size, c.char_width, lh - size, bg);
            }
        });
        (self.x, self.y, self.fg) = saved;
        self.term_visible = shown;
        self.sync_rows(y, y + lh);
    }

    /// The Terminal's scroll bar at the right edge: its thumb from..to in thousandths
    /// of the height, or none.
    pub fn term_bar(&mut self, thumb: Option<(usize, usize)>) {
        let (_, _, top, bottom) = self.term_area();
        let bg = self.bg;
        let h = bottom.saturating_sub(top);
        let bw = (self.margin / 5).max(4);
        let x = self.term_right() - bw * 2;
        let lh = self.line_height;
        self.text(|c| {
            c.fill_as_is(x, top, bw, h, bg);
            if let Some((a, b)) = thumb {
                let th = (h * (b - a) / 1000).max(lh);
                c.fill_as_is(x, (top + h * a / 1000).min(bottom - th), bw, th, colors::DIM);
            }
        });
    }

    pub fn set_color(&mut self, fg: Color) {
        self.fg = fg;
    }

    pub fn set_bold(&mut self, bold: bool) {
        self.bold = bold;
    }

    fn blend(&self, intensity: u8) -> u32 {
        let mix = |f: u8, b: u8| -> u8 {
            ((f as u16 * intensity as u16 + b as u16 * (255 - intensity as u16)) / 255) as u8
        };
        let (f, b) = (self.fg, self.bg);
        self.encode(Color(mix(f.0, b.0), mix(f.1, b.1), mix(f.2, b.2)))
    }

    fn newline(&mut self) {
        self.x = self.margin;
        self.y += self.line_height;
        if self.y + self.line_height > self.text_bottom() {
            self.scroll();
        }
    }

    /// Move the text area up by one line.
    fn scroll(&mut self) {
        let lh = self.line_height;
        let stride = self.ls;
        let top = self.text_top();
        let bottom = self.text_bottom();
        let count = (bottom - top - lh) * stride;
        let (src, dst) = ((top + lh) * stride, top * stride);
        if let Some(term) = self.term.as_mut() {
            term.copy_within(src..src + count, dst);
            self.sync_rows(top, bottom - lh);
            let (w, bg) = (self.w, self.bg);
            self.text(|c| c.fill_as_is(0, bottom - lh, w, lh, bg));
            self.y -= lh;
            return;
        }
        match self.shadow.as_mut() {
            Some(shadow) => {
                shadow.copy_within(src..src + count, dst);
                // Write-only copy to the screen: fast, especially as write-combining.
                // SAFETY: both ranges are inside the framebuffer and the back buffer.
                if self.frame != 0 {
                    // SAFETY: same layout (upright), inside both.
                    unsafe { core::ptr::copy_nonoverlapping(shadow.as_ptr().add(dst), (self.mirror as *mut u32).add(dst), count) };
                    let (w, rows) = (self.w, count / stride);
                    self.mark(0, top, w, top + rows);
                } else if !self.asleep {
                    unsafe { core::ptr::copy_nonoverlapping(shadow.as_ptr().add(dst), self.fb.base.add(dst), count) };
                }
            }
            // SAFETY: both ranges are inside the framebuffer; `copy` handles the overlap.
            None => unsafe { core::ptr::copy(self.fb.base.add(src), self.fb.base.add(dst), count) },
        }
        let (w, bg) = (self.w, self.bg);
        self.fill_as_is(0, bottom - lh, w, lh, bg);
        self.y -= lh;
    }

    pub fn write_char(&mut self, c: char) {
        self.text(|con| con.write_char_inner(c));
    }

    fn write_char_inner(&mut self, c: char) {
        match c {
            '\n' => return self.newline(),
            '\r' => {
                self.x = self.margin;
                return;
            }
            '\x08' => {
                // Backspace: step back one character on this line and erase it.
                if self.x >= self.margin + self.char_width {
                    self.x -= self.char_width;
                    let (x, y, w, h, bg) = (self.x, self.y, self.char_width, self.line_height, self.bg);
                    self.fill_as_is(x, y, w, h, bg);
                }
                return;
            }
            _ => {}
        }
        if self.x + self.char_width > self.w - self.reserved_right - self.margin {
            self.newline();
        }
        self.draw_glyph(c);
    }

    fn draw_glyph(&mut self, c: char) {
        let weight = if self.bold { FontWeight::Bold } else { FontWeight::Regular };
        let raster = get_raster(c, weight, self.size)
            .or_else(|| get_raster('?', weight, self.size))
            .expect("font always contains '?'");
        for (dy, row) in raster.rows().enumerate() {
            for (dx, &intensity) in row.iter().enumerate() {
                let value = self.blend(intensity);
                self.put_pixel(self.x + dx, self.y + dy, value);
            }
        }
        self.x += raster.width();
    }
}

impl fmt::Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        s.chars().for_each(|c| self.write_char(c));
        Ok(())
    }
}

/// Turn a touchscreen position (in the panel's own pixels) into screen coordinates
/// for the current rotation.
pub fn to_logical(x: i32, y: i32) -> (i32, i32) {
    use core::sync::atomic::Ordering::Relaxed;
    let (pw, ph) = (PANEL.0.load(Relaxed) as i32, PANEL.1.load(Relaxed) as i32);
    match ROT.load(Relaxed) {
        1 => (y, pw - 1 - x),
        2 => (pw - 1 - x, ph - 1 - y),
        3 => (ph - 1 - y, x),
        _ => (x, y),
    }
}

/// Current rotation and the panel's own size, readable without the console lock.
static ROT: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
static PANEL: (core::sync::atomic::AtomicUsize, core::sync::atomic::AtomicUsize) =
    (core::sync::atomic::AtomicUsize::new(0), core::sync::atomic::AtomicUsize::new(0));

/// Width of one character in a font size (the font is monospaced).
/// One letter of the desktop font.
struct Glyph {
    adv: usize,
    xoff: i8,
    w: usize,
    h: usize,
    alpha: &'static [u8],
}

/// A font of the desktop: its letters (tools/mkfont.py) and the lock screen's digits
/// (tools/mkclock.py).
struct Font {
    text: &'static [u8],
    /// (line height, where each glyph starts) per size and weight.
    index: alloc::vec::Vec<(usize, alloc::vec::Vec<usize>)>,
    clock: &'static [u8],
    /// Where each of CLOCK_CHARS starts.
    digits: alloc::vec::Vec<usize>,
    /// Its outlines, for programs (see tools/mkthemefonts.py); nothing for Inter, which
    /// they have themselves.
    lines: &'static [u8],
}

/// How many fonts there can be (theme.rs names them); 0 is Inter, built in.
pub const FONTS: usize = 6;
/// Inter (SIL OFL 1.1, fonts/inter/LICENSE.txt), pre-rendered by tools/mkfont.py.
static INTER: &[u8] = include_bytes!("../fonts/inter/inter.bin");
/// Its digits (Inter Display, OFL), from tools/mkclock.py.
static CLOCK: &[u8] = include_bytes!("../fonts/inter/clock.bin");
const CLOCK_CHARS: &str = "0123456789: ";

static LOADED: [spin::Once<Font>; FONTS] = [const { spin::Once::new() }; FONTS];
/// The one in use.
static FONT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

impl Font {
    /// None if the data isn't a whole font (it can come from a damaged file).
    fn new(text: &'static [u8], clock: &'static [u8]) -> Option<Font> {
        let mut index = alloc::vec::Vec::new();
        let mut at = 4;
        while at < text.len() {
            let h = text[at] as usize;
            at += 1;
            let mut offs = alloc::vec::Vec::with_capacity(95);
            for _ in 32..127 {
                offs.push(at);
                at += 3 + *text.get(at + 2)? as usize * h;
            }
            index.push((h, offs));
        }
        let u16_at = |at: usize| Some(u16::from_le_bytes([*clock.get(at)?, *clock.get(at + 1)?]) as usize);
        let h = u16_at(4)?;
        let mut digits = alloc::vec::Vec::new();
        let mut end = 6;
        for _ in CLOCK_CHARS.chars() {
            digits.push(end);
            end += 6 + u16_at(end + 4)? * h;
        }
        (at == text.len() && end <= clock.len() && index.len() == 6).then(|| Font { text, index, clock, digits, lines: &clock[end..] })
    }

    fn glyph(&self, ch: char, size: RasterHeight, bold: bool) -> Option<Glyph> {
        let font = self.index.iter().filter(|(h, _)| *h == size.val()).nth(bold as usize)?;
        let code = ch as usize;
        let code = if (32..127).contains(&code) { code } else { '?' as usize };
        let (at, t) = (font.1[code - 32], self.text);
        let w = t[at + 2] as usize;
        Some(Glyph { adv: t[at] as usize, xoff: t[at + 1] as i8, w, h: font.0, alpha: &t[at + 3..at + 3 + w * font.0] })
    }
}

fn inter() -> &'static Font {
    LOADED[0].call_once(|| Font::new(INTER, CLOCK).expect("the built-in font"))
}

fn font() -> &'static Font {
    LOADED[FONT.load(core::sync::atomic::Ordering::Relaxed)].get().unwrap_or_else(inter)
}

pub fn has_font(k: usize) -> bool {
    k == 0 || LOADED[k].get().is_some()
}

/// Font `k` from a file of tools/mkthemefonts.py, kept from now on. False: damaged.
pub fn add_font(k: usize, data: alloc::vec::Vec<u8>) -> bool {
    if has_font(k) {
        return true;
    }
    let n = data.get(4..8).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    if !data.starts_with(b"LZT1") || n > data.len() - 8 {
        return false;
    }
    let data: &'static [u8] = alloc::boxed::Box::leak(data.into_boxed_slice());
    // (Another size of digits would not fit the lock screen.)
    let new = Font::new(&data[8..8 + n], &data[8 + n..]).filter(|f| f.clock[4..6] == CLOCK[4..6]);
    new.map(|f| LOADED[k].call_once(|| f)).is_some()
}

/// Draw text with font `k` from now on (it must be there: `has_font`).
pub fn use_font(k: usize) {
    FONT.store(k, core::sync::atomic::Ordering::Relaxed);
}

/// The number, the letters and the outlines of the desktop font (programs draw their text
/// with it: user/gui.rs).
pub fn font_data() -> (usize, &'static [u8], &'static [u8]) {
    let f = font();
    (FONT.load(core::sync::atomic::Ordering::Relaxed), f.text, f.lines)
}

fn glyph(ch: char, size: RasterHeight, bold: bool) -> Option<Glyph> {
    font().glyph(ch, size, bold)
}

pub fn clock_height() -> usize {
    u16::from_le_bytes([CLOCK[4], CLOCK[5]]) as usize
}

/// (advance, x offset, width, alpha) of a clock character.
fn clock_glyph(ch: char) -> Option<(usize, i16, usize, &'static [u8])> {
    let f = font();
    let at = f.digits[CLOCK_CHARS.find(ch)?];
    let two = |k: usize| [f.clock[at + k], f.clock[at + k + 1]];
    let w = u16::from_le_bytes(two(4)) as usize;
    Some((u16::from_le_bytes(two(0)) as usize, i16::from_le_bytes(two(2)), w, &f.clock[at + 6..at + 6 + w * clock_height()]))
}

pub fn clock_width(text: &str) -> usize {
    text.chars().filter_map(clock_glyph).map(|g| g.0).sum()
}

/// How wide `Console::set_tip` makes the pill of `text`, `h` high.
pub fn tip_width(text: &str, h: usize, size: RasterHeight) -> usize {
    text_width(text, size, true) + h * 4 / 5
}

/// Width in pixels of `text` in the desktop font.
pub fn text_width(text: &str, size: RasterHeight, bold: bool) -> usize {
    text.chars().map(|c| glyph(c, size, bold).map_or(0, |g| g.adv)).sum()
}

/// `text_mask` in font `k` (Inter while that isn't there).
pub fn text_mask_in(k: usize, text: &str, size: RasterHeight, bold: bool) -> (usize, usize, alloc::vec::Vec<u8>) {
    mask_with(LOADED[k].get().unwrap_or_else(inter), text, size, bold)
}

fn mask_with(font: &Font, text: &str, size: RasterHeight, bold: bool) -> (usize, usize, alloc::vec::Vec<u8>) {
    let glyphs = || text.chars().filter_map(|c| font.glyph(c, size, bold));
    let (w, h) = (glyphs().map(|g| g.adv).sum::<usize>(), size.val());
    let mut out = alloc::vec![0u8; w * h];
    let mut x = 0;
    for g in glyphs() {
        for (k, &a) in g.alpha.iter().enumerate() {
            let at = x as isize + g.xoff as isize + (k % g.w) as isize;
            if (0..w as isize).contains(&at) {
                let o = &mut out[k / g.w * w + at as usize];
                *o = a.max(*o);
            }
        }
        x += g.adv;
    }
    (w, h, out)
}

pub fn char_width_of(size: RasterHeight) -> usize {
    get_raster_width(FontWeight::Regular, size)
}

pub static CONSOLE: Mutex<Option<Console>> = Mutex::new(None);

pub fn init(fb: FrameBufferInfo) {
    PANEL.0.store(fb.width, core::sync::atomic::Ordering::Relaxed);
    PANEL.1.store(fb.height, core::sync::atomic::Ordering::Relaxed);
    *CONSOLE.lock() = Some(Console::new(fb));
}

/// Run `f` with the console, if one exists. Interrupts are off meanwhile, so an
/// interrupt handler that prints can never deadlock against us.
pub fn with_console<R>(f: impl FnOnce(&mut Console) -> R) -> Option<R> {
    x86_64::instructions::interrupts::without_interrupts(|| {
        CONSOLE.lock().as_mut().map(|c| {
            let r = f(c);
            // Drawing may have painted over the pointer: put it back on top.
            c.draw_pointer();
            r
        })
    })
}

/// Used by the crash screens, where the lock might be held by the code that crashed.
pub fn force_unlock() {
    // SAFETY: only called on the way to halting the machine; nothing else runs after us.
    unsafe { CONSOLE.force_unlock() };
}

static LAST_FREEZE: spin::Mutex<(&'static str, u32)> = spin::Mutex::new(("boot", 0));
