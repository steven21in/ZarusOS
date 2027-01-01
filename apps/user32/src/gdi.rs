//! gdi32: device contexts, pens, brushes, fonts, bitmaps and drawing.
//!
//! Everything draws into a `Canvas`: a window's surface (via its top-level window)
//! or a bitmap selected into a memory DC. Colours inside are 0x00RRGGBB; Windows
//! COLORREFs (0x00BBGGRR) are converted at the edges.

use crate::{glyph, text_width, wstr, astr, SIZES};
use crate::win;
use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::ffi::c_void;

pub type Handle = usize;

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Rect {
    pub l: i32,
    pub t: i32,
    pub r: i32,
    pub b: i32,
}

impl Rect {
    pub fn new(l: i32, t: i32, r: i32, b: i32) -> Rect {
        Rect { l, t, r, b }
    }
    pub fn and(self, o: Rect) -> Rect {
        Rect { l: self.l.max(o.l), t: self.t.max(o.t), r: self.r.min(o.r), b: self.b.min(o.b) }
    }
    pub fn empty(&self) -> bool {
        self.r <= self.l || self.b <= self.t
    }
    pub fn off(self, dx: i32, dy: i32) -> Rect {
        Rect { l: self.l + dx, t: self.t + dy, r: self.r + dx, b: self.b + dy }
    }
    pub fn union(self, o: Rect) -> Rect {
        if self.empty() {
            return o;
        }
        if o.empty() {
            return self;
        }
        Rect { l: self.l.min(o.l), t: self.t.min(o.t), r: self.r.max(o.r), b: self.b.max(o.b) }
    }
    pub unsafe fn read(p: *const i32) -> Rect {
        Rect { l: *p, t: *p.add(1), r: *p.add(2), b: *p.add(3) }
    }
    pub unsafe fn write(self, p: *mut i32) {
        if !p.is_null() {
            *p = self.l;
            *p.add(1) = self.t;
            *p.add(2) = self.r;
            *p.add(3) = self.b;
        }
    }
}

pub fn rgb(colorref: u32) -> u32 {
    ((colorref & 0xFF) << 16) | (colorref & 0xFF00) | ((colorref >> 16) & 0xFF)
}
pub fn colorref(rgb: u32) -> u32 {
    ((rgb & 0xFF) << 16) | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF)
}

/// Windows' system colours (COLOR_*), in a light theme.
pub fn sys_color(i: u32) -> u32 {
    match i {
        1 => 0x0F6CBD,          // COLOR_BACKGROUND (desktop)
        5 | 20 => 0xFFFFFF,     // COLOR_WINDOW, COLOR_BTNHIGHLIGHT
        8 | 9 | 18 => 0x1C1C1C, // COLOR_WINDOWTEXT, COLOR_CAPTIONTEXT, COLOR_BTNTEXT
        13 => 0x0F6CBD,         // COLOR_HIGHLIGHT
        14 => 0xFFFFFF,         // COLOR_HIGHLIGHTTEXT
        16 => 0xA0A0A0,         // COLOR_BTNSHADOW
        17 => 0x6D6D6D,         // COLOR_GRAYTEXT
        21 => 0x696969,         // COLOR_3DDKSHADOW
        22 => 0xE3E3E3,         // COLOR_3DLIGHT
        26 => 0x0067C0,         // COLOR_HOTLIGHT
        _ => 0xF0F0F0,          // COLOR_BTNFACE / 3DFACE and the rest
    }
}

pub struct Bitmap {
    pub w: i32,
    pub h: i32,
    pub bpp: u16,
    pub stride: usize,
    pub bits: *mut u8,
    pub bottom_up: bool,
    _store: Vec<u8>,
}

impl Bitmap {
    pub fn new(w: i32, h: i32, bpp: u16, bottom_up: bool) -> Bitmap {
        let (w, h) = (w.max(1), h.max(1));
        let bpp = if bpp == 24 { 24 } else { 32 };
        let stride = ((w as usize * bpp as usize / 8) + 3) & !3;
        let mut store = vec![0u8; stride * h as usize];
        let bits = store.as_mut_ptr();
        Bitmap { w, h, bpp, stride, bits, bottom_up, _store: store }
    }
    fn canvas(&self) -> Canvas {
        Canvas { ptr: self.bits, stride: self.stride, w: self.w, h: self.h, bpp: self.bpp, bottom_up: self.bottom_up }
    }
}

#[derive(Clone, Copy)]
pub struct Font {
    pub size: usize,
    pub bold: bool,
    pub underline: bool,
}

pub enum Obj {
    Brush(Option<u32>),
    Pen { color: u32, width: i32, null: bool },
    Font(Font),
    Bitmap(Bitmap),
    Dc(Dc),
}

#[derive(Clone)]
pub struct DcState {
    pen: Handle,
    brush: Handle,
    font: Handle,
    text: u32,
    bk: u32,
    bk_mode: i32,
    pos: (i32, i32),
}

pub struct Dc {
    /// Window DC: the window (0 = memory DC).
    pub hwnd: usize,
    /// Memory DC: the bitmap selected into it.
    pub bitmap: Handle,
    pub st: DcState,
    pub dc_brush: u32,
    pub dc_pen: u32,
    /// Extra clip (window coordinates) while painting.
    pub paint_clip: Option<Rect>,
    saved: Vec<DcState>,
}

impl Dc {
    pub fn st_font(&mut self, f: Handle) {
        if f != 0 {
            self.st.font = f;
        }
    }
}

static mut OBJS: Option<BTreeMap<Handle, Obj>> = None;
static mut NEXT: Handle = 0x2_0000;

pub const STOCK: Handle = 0x1F_0000;
pub const DEFAULT_BITMAP: Handle = STOCK + 0x100;

pub fn objs() -> &'static mut BTreeMap<Handle, Obj> {
    unsafe {
        if OBJS.is_none() {
            let mut m = BTreeMap::new();
            let stock: [(usize, Obj); 15] = [
                (0, Obj::Brush(Some(0xFFFFFF))),
                (1, Obj::Brush(Some(0xC0C0C0))),
                (2, Obj::Brush(Some(0x808080))),
                (3, Obj::Brush(Some(0x404040))),
                (4, Obj::Brush(Some(0x000000))),
                (5, Obj::Brush(None)),
                (6, Obj::Pen { color: 0xFFFFFF, width: 1, null: false }),
                (7, Obj::Pen { color: 0x000000, width: 1, null: false }),
                (8, Obj::Pen { color: 0, width: 1, null: true }),
                (10, Obj::Font(Font { size: 16, bold: false, underline: false })),
                (11, Obj::Font(Font { size: 16, bold: false, underline: false })),
                (12, Obj::Font(Font { size: 16, bold: false, underline: false })),
                (13, Obj::Font(Font { size: 16, bold: true, underline: false })),
                (14, Obj::Font(Font { size: 16, bold: false, underline: false })),
                (17, Obj::Font(Font { size: 16, bold: false, underline: false })),
            ];
            for (i, o) in stock {
                m.insert(STOCK + i * 4, o);
            }
            // DC_BRUSH and DC_PEN: their colour comes from the DC.
            m.insert(STOCK + 18 * 4, Obj::Brush(Some(0xFFFFFF)));
            m.insert(STOCK + 19 * 4, Obj::Pen { color: 0, width: 1, null: false });
            m.insert(DEFAULT_BITMAP, Obj::Bitmap(Bitmap::new(1, 1, 32, false)));
            OBJS = Some(m);
        }
        OBJS.as_mut().unwrap()
    }
}

pub fn add(o: Obj) -> Handle {
    objs();
    unsafe {
        NEXT += 4;
        objs().insert(NEXT, o);
        NEXT
    }
}

fn is_stock(h: Handle) -> bool {
    (STOCK..STOCK + 0x200).contains(&h)
}

pub fn new_dc(hwnd: usize) -> Handle {
    add(Obj::Dc(Dc {
        hwnd,
        bitmap: DEFAULT_BITMAP,
        st: DcState { pen: STOCK + 7 * 4, brush: STOCK, font: STOCK + 17 * 4, text: 0x000000, bk: 0xFFFFFF, bk_mode: 2, pos: (0, 0) },
        dc_brush: 0xFFFFFF,
        dc_pen: 0,
        paint_clip: None,
        saved: Vec::new(),
    }))
}

pub fn dc(h: Handle) -> Option<&'static mut Dc> {
    match objs().get_mut(&h) {
        Some(Obj::Dc(d)) => Some(d),
        _ => None,
    }
}

fn brush_color(d: &Dc) -> Option<u32> {
    if d.st.brush == STOCK + 18 * 4 {
        return Some(d.dc_brush);
    }
    match objs().get(&d.st.brush) {
        Some(Obj::Brush(c)) => *c,
        _ => None,
    }
}

fn pen(d: &Dc) -> Option<(u32, i32)> {
    if d.st.pen == STOCK + 19 * 4 {
        return Some((d.dc_pen, 1));
    }
    match objs().get(&d.st.pen) {
        Some(Obj::Pen { null: true, .. }) => None,
        Some(Obj::Pen { color, width, .. }) => Some((*color, (*width).max(1))),
        _ => Some((0, 1)),
    }
}

pub fn font_of(d: &Dc) -> Font {
    match objs().get(&d.st.font) {
        Some(Obj::Font(f)) => *f,
        _ => Font { size: 16, bold: false, underline: false },
    }
}

/// Brush handle (or COLOR_* + 1) -> colour.
pub fn brush_handle_color(h: Handle) -> Option<u32> {
    if h > 0 && h <= 31 {
        return Some(sys_color(h as u32 - 1));
    }
    match objs().get(&h) {
        Some(Obj::Brush(c)) => *c,
        _ => None,
    }
}

// ---- Canvas: pixels we can draw on -----------------------------------------------------------

#[derive(Clone, Copy)]
pub struct Canvas {
    pub ptr: *mut u8,
    pub stride: usize,
    pub w: i32,
    pub h: i32,
    pub bpp: u16,
    pub bottom_up: bool,
}

impl Canvas {
    pub fn surface(ptr: *mut u32, w: i32, h: i32) -> Canvas {
        Canvas { ptr: ptr as *mut u8, stride: w as usize * 4, w, h, bpp: 32, bottom_up: false }
    }
    #[inline]
    fn at(&self, x: i32, y: i32) -> *mut u8 {
        let row = if self.bottom_up { self.h - 1 - y } else { y } as usize;
        unsafe { self.ptr.add(row * self.stride + x as usize * (self.bpp as usize / 8)) }
    }
    #[inline]
    pub fn get(&self, x: i32, y: i32) -> u32 {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return 0;
        }
        let p = self.at(x, y);
        unsafe {
            if self.bpp == 32 {
                (p as *const u32).read_unaligned() & 0xFF_FFFF
            } else {
                (*p as u32) | (*p.add(1) as u32) << 8 | (*p.add(2) as u32) << 16
            }
        }
    }
    #[inline]
    pub fn put(&self, x: i32, y: i32, c: u32) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        let p = self.at(x, y);
        unsafe {
            if self.bpp == 32 {
                (p as *mut u32).write_unaligned(c & 0xFF_FFFF);
            } else {
                *p = c as u8;
                *p.add(1) = (c >> 8) as u8;
                *p.add(2) = (c >> 16) as u8;
            }
        }
    }
    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.w, self.h)
    }
}

/// Where a DC draws: canvas, origin of the DC's (0,0) on it, and the clip there.
pub fn target(d: &Dc) -> Option<(Canvas, i32, i32, Rect)> {
    if d.hwnd != 0 {
        let (ptr, w, h, ox, oy, clip) = win::surface_of(d.hwnd)?;
        let c = Canvas::surface(ptr, w, h);
        let mut clip = clip.and(c.bounds());
        if let Some(p) = d.paint_clip {
            clip = clip.and(p.off(ox, oy));
        }
        return Some((c, ox, oy, clip));
    }
    match objs().get(&d.bitmap) {
        Some(Obj::Bitmap(b)) => {
            let c = b.canvas();
            Some((c, 0, 0, c.bounds()))
        }
        _ => None,
    }
}

fn fill(c: &Canvas, clip: Rect, r: Rect, color: u32) {
    let r = r.and(clip);
    for y in r.t..r.b {
        for x in r.l..r.r {
            c.put(x, y, color);
        }
    }
}

fn blend(under: u32, over: u32, a: u8) -> u32 {
    let m = |s: u32| -> u32 {
        let (u, o) = ((under >> s) & 0xFF, (over >> s) & 0xFF);
        ((o * a as u32 + u * (255 - a as u32)) / 255) << s
    };
    m(16) | m(8) | m(0)
}

/// Draw text at (x, y) (top of the line). Returns the width.
pub fn draw_text(c: &Canvas, clip: Rect, x: i32, y: i32, text: &[u16], f: Font, fg: u32, bg: Option<u32>) -> i32 {
    let width = text_width(text, f.size, f.bold);
    if let Some(b) = bg {
        fill(c, clip, Rect::new(x, y, x + width, y + f.size as i32), b);
    }
    let mut cx = x;
    for &ch in text {
        let Some(g) = glyph(ch, f.size, f.bold) else { continue };
        let gx = cx + g.xoff;
        for row in 0..g.h as i32 {
            let py = y + row;
            if py < clip.t || py >= clip.b {
                continue;
            }
            for col in 0..g.w as i32 {
                let px = gx + col;
                if px < clip.l || px >= clip.r {
                    continue;
                }
                let a = g.alpha[row as usize * g.w + col as usize];
                if a == 0 {
                    continue;
                }
                let v = if a == 255 { fg } else { blend(c.get(px, py), fg, a) };
                c.put(px, py, v);
            }
        }
        cx += g.adv;
    }
    if f.underline {
        let uy = y + f.size as i32 - 2;
        fill(c, clip, Rect::new(x, uy, x + width, uy + 1), fg);
    }
    width
}

fn line(c: &Canvas, clip: Rect, (x0, y0): (i32, i32), (x1, y1): (i32, i32), color: u32, width: i32) {
    let (dx, dy) = ((x1 - x0).abs(), -(y1 - y0).abs());
    let (sx, sy) = (if x0 < x1 { 1 } else { -1 }, if y0 < y1 { 1 } else { -1 });
    let (mut x, mut y, mut err) = (x0, y0, dx + dy);
    let half = (width - 1) / 2;
    // Windows doesn't draw the last point of a line.
    while x != x1 || y != y1 {
        if width <= 1 {
            if clip.l <= x && x < clip.r && clip.t <= y && y < clip.b {
                c.put(x, y, color);
            }
        } else {
            fill(c, clip, Rect::new(x - half, y - half, x - half + width, y - half + width), color);
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
    }
}

/// An ellipse inside `r`: filled with `inside`, outlined with `edge`.
fn ellipse(c: &Canvas, clip: Rect, r: Rect, inside: Option<u32>, edge: Option<(u32, i32)>) {
    let (w, h) = ((r.r - r.l) as f32, (r.b - r.t) as f32);
    if w < 1.0 || h < 1.0 {
        return;
    }
    let (cx, cy, a, b) = (r.l as f32 + w / 2.0, r.t as f32 + h / 2.0, w / 2.0, h / 2.0);
    let pw = edge.map_or(0.0, |e| e.1 as f32);
    for y in r.t..r.b {
        let dy = (y as f32 + 0.5 - cy) / b;
        let span = 1.0 - dy * dy;
        if span < 0.0 {
            continue;
        }
        let half = a * sqrt(span);
        let (x0, x1) = ((cx - half + 0.5) as i32, (cx + half + 0.5) as i32);
        let inner = if b - pw > 0.0 && a - pw > 0.0 {
            let dyi = (y as f32 + 0.5 - cy) / (b - pw);
            let si = 1.0 - dyi * dyi;
            if si > 0.0 { Some((a - pw) * sqrt(si)) } else { None }
        } else {
            None
        };
        match (edge, inner) {
            (Some((ec, _)), Some(ih)) => {
                let (i0, i1) = ((cx - ih + 0.5) as i32, (cx + ih + 0.5) as i32);
                fill(c, clip, Rect::new(x0, y, i0, y + 1), ec);
                fill(c, clip, Rect::new(i1, y, x1, y + 1), ec);
                if let Some(f) = inside {
                    fill(c, clip, Rect::new(i0, y, i1, y + 1), f);
                }
            }
            (Some((ec, _)), None) => fill(c, clip, Rect::new(x0, y, x1, y + 1), ec),
            (None, _) => {
                if let Some(f) = inside {
                    fill(c, clip, Rect::new(x0, y, x1, y + 1), f);
                }
            }
        }
    }
}

fn sqrt(v: f32) -> f32 {
    if v <= 0.0 {
        return 0.0;
    }
    let mut x = if v > 1.0 { v } else { 1.0 };
    for _ in 0..12 {
        x = 0.5 * (x + v / x);
    }
    x
}

/// Fill + outline a rectangle the way Rectangle() does.
fn rectangle(d: &Dc, r: Rect, round: Option<(i32, i32)>) {
    let Some((c, ox, oy, clip)) = target(d) else { return };
    let r = r.off(ox, oy);
    let inside = brush_color(d);
    let edge = pen(d);
    if let Some((ew, eh)) = round {
        // Rounded: an ellipse's quarters at the corners.
        let (rw, rh) = ((ew / 2).max(1).min((r.r - r.l) / 2), (eh / 2).max(1).min((r.b - r.t) / 2));
        for y in r.t..r.b {
            let dy = if y < r.t + rh { r.t + rh - y } else if y >= r.b - rh { y - (r.b - rh - 1) } else { 0 };
            let inset = if dy > 0 {
                let f = 1.0 - (dy as f32 / rh as f32).min(1.0) * (dy as f32 / rh as f32).min(1.0);
                rw - (rw as f32 * sqrt(f)) as i32
            } else {
                0
            };
            let (x0, x1) = (r.l + inset, r.r - inset);
            if let Some(f) = inside {
                fill(&c, clip, Rect::new(x0, y, x1, y + 1), f);
            }
            if let Some((ec, _)) = edge {
                if y == r.t || y == r.b - 1 {
                    fill(&c, clip, Rect::new(x0, y, x1, y + 1), ec);
                } else {
                    fill(&c, clip, Rect::new(x0, y, x0 + 1, y + 1), ec);
                    fill(&c, clip, Rect::new(x1 - 1, y, x1, y + 1), ec);
                }
            }
        }
        return;
    }
    if let Some(f) = inside {
        fill(&c, clip, r, f);
    }
    if let Some((ec, w)) = edge {
        fill(&c, clip, Rect::new(r.l, r.t, r.r, r.t + w), ec);
        fill(&c, clip, Rect::new(r.l, r.b - w, r.r, r.b), ec);
        fill(&c, clip, Rect::new(r.l, r.t, r.l + w, r.b), ec);
        fill(&c, clip, Rect::new(r.r - w, r.t, r.r, r.b), ec);
    }
}

/// Fill a rectangle (DC coordinates) with a colour.
pub fn fill_dc(d: &Dc, r: Rect, color: u32) {
    if let Some((c, ox, oy, clip)) = target(d) {
        fill(&c, clip, r.off(ox, oy), color);
    }
}

/// Text in a DC at (x, y) with its colours and font. Returns the width.
pub fn text_dc(d: &Dc, x: i32, y: i32, text: &[u16]) -> i32 {
    let f = font_of(d);
    let Some((c, ox, oy, clip)) = target(d) else { return text_width(text, f.size, f.bold) };
    let bg = (d.st.bk_mode == 2).then_some(d.st.bk);
    draw_text(&c, clip, x + ox, y + oy, text, f, d.st.text, bg)
}

// ---- Exports ---------------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "system" fn GetStockObject(i: i32) -> Handle {
    objs();
    let h = STOCK + i as usize * 4;
    if objs().contains_key(&h) { h } else { 0 }
}

#[unsafe(no_mangle)]
pub extern "system" fn CreateSolidBrush(c: u32) -> Handle {
    add(Obj::Brush(Some(rgb(c))))
}

#[unsafe(no_mangle)]
pub extern "system" fn CreateHatchBrush(_style: i32, c: u32) -> Handle {
    add(Obj::Brush(Some(rgb(c))))
}

#[unsafe(no_mangle)]
pub extern "system" fn CreatePen(style: i32, width: i32, c: u32) -> Handle {
    add(Obj::Pen { color: rgb(c), width: width.max(1), null: style == 5 })
}

fn make_font(height: i32, weight: i32, underline: bool) -> Handle {
    // Negative: the letters' height; positive: the line's. Ours are lines of 16/24/32.
    let want = if height < 0 { -height * 4 / 3 } else if height == 0 { 16 } else { height };
    let size = *SIZES.iter().min_by_key(|&&s| (s as i32 - want).abs()).unwrap();
    add(Obj::Font(Font { size, bold: weight >= 600, underline }))
}

#[unsafe(no_mangle)]
pub extern "system" fn CreateFontW(h: i32, _w: i32, _e: i32, _o: i32, weight: i32, _i: u32, underline: u32, _s: u32, _cs: u32, _op: u32, _cp: u32, _q: u32, _pf: u32, _face: *const u16) -> Handle {
    make_font(h, weight, underline != 0)
}

#[unsafe(no_mangle)]
pub extern "system" fn CreateFontA(h: i32, w: i32, e: i32, o: i32, weight: i32, i: u32, u: u32, s: u32, cs: u32, op: u32, cp: u32, q: u32, pf: u32, _face: *const u8) -> Handle {
    CreateFontW(h, w, e, o, weight, i, u, s, cs, op, cp, q, pf, core::ptr::null())
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateFontIndirectW(lf: *const i32) -> Handle {
    if lf.is_null() {
        return 0;
    }
    make_font(*lf, *lf.add(4), *(lf as *const u8).add(21) != 0)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateFontIndirectA(lf: *const i32) -> Handle {
    CreateFontIndirectW(lf)
}

#[unsafe(no_mangle)]
pub extern "system" fn SelectObject(hdc: Handle, h: Handle) -> Handle {
    let kind = match objs().get(&h) {
        Some(Obj::Brush(_)) => 0,
        Some(Obj::Pen { .. }) => 1,
        Some(Obj::Font(_)) => 2,
        Some(Obj::Bitmap(_)) => 3,
        _ => return 0,
    };
    let Some(d) = dc(hdc) else { return 0 };
    let slot = match kind {
        0 => &mut d.st.brush,
        1 => &mut d.st.pen,
        2 => &mut d.st.font,
        _ => {
            if d.hwnd != 0 {
                return 0;
            }
            &mut d.bitmap
        }
    };
    core::mem::replace(slot, h)
}

#[unsafe(no_mangle)]
pub extern "system" fn DeleteObject(h: Handle) -> i32 {
    if is_stock(h) {
        return 1;
    }
    match objs().get(&h) {
        Some(Obj::Dc(_)) | None => 0,
        Some(_) => {
            objs().remove(&h);
            1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn CreateCompatibleDC(_hdc: Handle) -> Handle {
    new_dc(0)
}

#[unsafe(no_mangle)]
pub extern "system" fn DeleteDC(h: Handle) -> i32 {
    match objs().get(&h) {
        Some(Obj::Dc(_)) => {
            objs().remove(&h);
            1
        }
        _ => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn CreateCompatibleBitmap(_hdc: Handle, w: i32, h: i32) -> Handle {
    add(Obj::Bitmap(Bitmap::new(w, h, 32, false)))
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateBitmap(w: i32, h: i32, _planes: u32, bpp: u32, bits: *const u8) -> Handle {
    let b = Bitmap::new(w, h, bpp as u16, false);
    if !bits.is_null() && (bpp == 32 || bpp == 24) {
        core::ptr::copy_nonoverlapping(bits, b.bits, b.stride * b.h as usize);
    }
    add(Obj::Bitmap(b))
}

/// BITMAPINFOHEADER -> (width, height, top-down, bits per pixel).
unsafe fn bmi(p: *const u8) -> Option<(i32, i32, bool, u16)> {
    if p.is_null() {
        return None;
    }
    let w = (p.add(4) as *const i32).read_unaligned();
    let h = (p.add(8) as *const i32).read_unaligned();
    let bpp = (p.add(14) as *const u16).read_unaligned();
    Some((w, h.abs(), h < 0, bpp))
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateDIBSection(_hdc: Handle, info: *const u8, _usage: u32, bits: *mut *mut u8, _sec: *mut c_void, _off: u32) -> Handle {
    let Some((w, h, top_down, bpp)) = bmi(info) else { return 0 };
    if bpp != 32 && bpp != 24 {
        return 0;
    }
    let b = Bitmap::new(w, h, bpp, !top_down);
    if !bits.is_null() {
        *bits = b.bits;
    }
    add(Obj::Bitmap(b))
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetObjectW(h: Handle, size: i32, out: *mut u8) -> i32 {
    match objs().get(&h) {
        Some(Obj::Bitmap(b)) => {
            if out.is_null() {
                return 32;
            }
            if size < 24 {
                return 0;
            }
            let mut v = [0u8; 32];
            v[4..8].copy_from_slice(&b.w.to_le_bytes());
            v[8..12].copy_from_slice(&b.h.to_le_bytes());
            v[12..16].copy_from_slice(&(b.stride as i32).to_le_bytes());
            v[16..18].copy_from_slice(&1u16.to_le_bytes());
            v[18..20].copy_from_slice(&b.bpp.to_le_bytes());
            v[24..32].copy_from_slice(&(b.bits as u64).to_le_bytes());
            let n = (size as usize).min(32);
            core::ptr::copy_nonoverlapping(v.as_ptr(), out, n);
            n as i32
        }
        _ => 0,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetObjectA(h: Handle, size: i32, out: *mut u8) -> i32 {
    GetObjectW(h, size, out)
}

#[unsafe(no_mangle)]
pub extern "system" fn SetTextColor(hdc: Handle, c: u32) -> u32 {
    dc(hdc).map_or(0xFFFF_FFFF, |d| colorref(core::mem::replace(&mut d.st.text, rgb(c))))
}

#[unsafe(no_mangle)]
pub extern "system" fn GetTextColor(hdc: Handle) -> u32 {
    dc(hdc).map_or(0, |d| colorref(d.st.text))
}

#[unsafe(no_mangle)]
pub extern "system" fn SetBkColor(hdc: Handle, c: u32) -> u32 {
    dc(hdc).map_or(0xFFFF_FFFF, |d| colorref(core::mem::replace(&mut d.st.bk, rgb(c))))
}

#[unsafe(no_mangle)]
pub extern "system" fn GetBkColor(hdc: Handle) -> u32 {
    dc(hdc).map_or(0, |d| colorref(d.st.bk))
}

#[unsafe(no_mangle)]
pub extern "system" fn SetBkMode(hdc: Handle, mode: i32) -> i32 {
    dc(hdc).map_or(0, |d| core::mem::replace(&mut d.st.bk_mode, mode))
}

#[unsafe(no_mangle)]
pub extern "system" fn SetDCBrushColor(hdc: Handle, c: u32) -> u32 {
    dc(hdc).map_or(0xFFFF_FFFF, |d| colorref(core::mem::replace(&mut d.dc_brush, rgb(c))))
}

#[unsafe(no_mangle)]
pub extern "system" fn SetDCPenColor(hdc: Handle, c: u32) -> u32 {
    dc(hdc).map_or(0xFFFF_FFFF, |d| colorref(core::mem::replace(&mut d.dc_pen, rgb(c))))
}

#[unsafe(no_mangle)]
pub extern "system" fn SetTextAlign(_hdc: Handle, _a: u32) -> u32 {
    0
}

#[unsafe(no_mangle)]
pub extern "system" fn SaveDC(hdc: Handle) -> i32 {
    dc(hdc).map_or(0, |d| {
        d.saved.push(d.st.clone());
        d.saved.len() as i32
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn RestoreDC(hdc: Handle, n: i32) -> i32 {
    let Some(d) = dc(hdc) else { return 0 };
    let keep = if n < 0 { d.saved.len().saturating_sub((-n) as usize) } else { (n as usize).saturating_sub(1) };
    if keep >= d.saved.len() {
        return 0;
    }
    d.st = d.saved[keep].clone();
    d.saved.truncate(keep);
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn GetDeviceCaps(_hdc: Handle, i: i32) -> i32 {
    let (w, h) = crate::screen();
    match i {
        8 => w,           // HORZRES
        10 => h,          // VERTRES
        12 => 32,         // BITSPIXEL
        14 => 1,          // PLANES
        88 | 90 => 96,    // LOGPIXELSX/Y
        116 => 60,        // VREFRESH
        4 => w * 254 / 960, // HORZSIZE mm
        6 => h * 254 / 960, // VERTSIZE mm
        _ => 0,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn TextOutW(hdc: Handle, x: i32, y: i32, s: *const u16, n: i32) -> i32 {
    let Some(d) = dc(hdc) else { return 0 };
    text_dc(d, x, y, &wstr(s, n as isize));
    win::touched(d.hwnd);
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn TextOutA(hdc: Handle, x: i32, y: i32, s: *const u8, n: i32) -> i32 {
    let Some(d) = dc(hdc) else { return 0 };
    text_dc(d, x, y, &astr(s, n as isize));
    win::touched(d.hwnd);
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn ExtTextOutW(hdc: Handle, x: i32, y: i32, opts: u32, r: *const i32, s: *const u16, n: u32, _dx: *const i32) -> i32 {
    let Some(d) = dc(hdc) else { return 0 };
    if opts & 2 != 0 && !r.is_null() {
        fill_dc(d, Rect::read(r), d.st.bk);
    }
    if !s.is_null() && n > 0 {
        text_dc(d, x, y, &wstr(s, n as isize));
    }
    win::touched(d.hwnd);
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn ExtTextOutA(hdc: Handle, x: i32, y: i32, opts: u32, r: *const i32, s: *const u8, n: u32, _dx: *const i32) -> i32 {
    let w = astr(s, n as isize);
    ExtTextOutW(hdc, x, y, opts, r, w.as_ptr(), w.len() as u32, core::ptr::null())
}

unsafe fn extent(hdc: Handle, text: &[u16], size: *mut i32) -> i32 {
    let f = dc(hdc).map(|d| font_of(d)).unwrap_or(Font { size: 16, bold: false, underline: false });
    if !size.is_null() {
        *size = text_width(text, f.size, f.bold);
        *size.add(1) = f.size as i32;
    }
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetTextExtentPoint32W(hdc: Handle, s: *const u16, n: i32, size: *mut i32) -> i32 {
    extent(hdc, &wstr(s, n as isize), size)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetTextExtentPoint32A(hdc: Handle, s: *const u8, n: i32, size: *mut i32) -> i32 {
    extent(hdc, &astr(s, n as isize), size)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetTextExtentPointW(hdc: Handle, s: *const u16, n: i32, size: *mut i32) -> i32 {
    GetTextExtentPoint32W(hdc, s, n, size)
}

unsafe fn metrics(hdc: Handle, out: *mut u8, wide: bool) -> i32 {
    if out.is_null() {
        return 0;
    }
    let f = dc(hdc).map(|d| font_of(d)).unwrap_or(Font { size: 16, bold: false, underline: false });
    let h = f.size as i32;
    let avg = text_width(&[b'x' as u16], f.size, f.bold).max(1);
    let max = text_width(&[b'W' as u16], f.size, f.bold).max(1);
    let vals = [h, h * 4 / 5, h - h * 4 / 5, 0, 0, avg, max, if f.bold { 700 } else { 400 }, 0, 96, 96];
    let size = if wide { 60 } else { 56 };
    core::ptr::write_bytes(out, 0, size);
    for (i, v) in vals.iter().enumerate() {
        (out.add(i * 4) as *mut i32).write_unaligned(*v);
    }
    if wide {
        for (i, c) in [32u16, 0xFFFD, 63, 32].iter().enumerate() {
            (out.add(44 + i * 2) as *mut u16).write_unaligned(*c);
        }
        *out.add(55) = 0x22; // variable pitch, swiss
    } else {
        for (i, c) in [32u8, 255, 63, 32].iter().enumerate() {
            *out.add(44 + i) = *c;
        }
        *out.add(51) = 0x22;
    }
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetTextMetricsW(hdc: Handle, out: *mut u8) -> i32 {
    metrics(hdc, out, true)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetTextMetricsA(hdc: Handle, out: *mut u8) -> i32 {
    metrics(hdc, out, false)
}

#[unsafe(no_mangle)]
pub extern "system" fn Rectangle(hdc: Handle, l: i32, t: i32, r: i32, b: i32) -> i32 {
    let Some(d) = dc(hdc) else { return 0 };
    rectangle(d, Rect::new(l, t, r, b), None);
    win::touched(d.hwnd);
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn RoundRect(hdc: Handle, l: i32, t: i32, r: i32, b: i32, w: i32, h: i32) -> i32 {
    let Some(d) = dc(hdc) else { return 0 };
    rectangle(d, Rect::new(l, t, r, b), Some((w, h)));
    win::touched(d.hwnd);
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn Ellipse(hdc: Handle, l: i32, t: i32, r: i32, b: i32) -> i32 {
    let Some(d) = dc(hdc) else { return 0 };
    if let Some((c, ox, oy, clip)) = target(d) {
        ellipse(&c, clip, Rect::new(l, t, r, b).off(ox, oy), brush_color(d), pen(d));
    }
    win::touched(d.hwnd);
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn MoveToEx(hdc: Handle, x: i32, y: i32, old: *mut i32) -> i32 {
    let Some(d) = dc(hdc) else { return 0 };
    if !old.is_null() {
        *old = d.st.pos.0;
        *old.add(1) = d.st.pos.1;
    }
    d.st.pos = (x, y);
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn LineTo(hdc: Handle, x: i32, y: i32) -> i32 {
    let Some(d) = dc(hdc) else { return 0 };
    if let (Some((c, ox, oy, clip)), Some((pc, w))) = (target(d), pen(d)) {
        line(&c, clip, (d.st.pos.0 + ox, d.st.pos.1 + oy), (x + ox, y + oy), pc, w);
    }
    d.st.pos = (x, y);
    win::touched(d.hwnd);
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Polyline(hdc: Handle, pts: *const i32, n: i32) -> i32 {
    if n < 2 || pts.is_null() {
        return 0;
    }
    let Some(d) = dc(hdc) else { return 0 };
    let saved = d.st.pos;
    d.st.pos = (*pts, *pts.add(1));
    for i in 1..n as usize {
        LineTo(hdc, *pts.add(i * 2), *pts.add(i * 2 + 1));
    }
    if let Some(d) = dc(hdc) {
        d.st.pos = saved;
    }
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Polygon(hdc: Handle, pts: *const i32, n: i32) -> i32 {
    if n < 2 || pts.is_null() {
        return 0;
    }
    let Some(d) = dc(hdc) else { return 0 };
    let p: Vec<(i32, i32)> = (0..n as usize).map(|i| (*pts.add(i * 2), *pts.add(i * 2 + 1))).collect();
    if let (Some((c, ox, oy, clip)), Some(fc)) = (target(d), brush_color(d)) {
        // Even-odd scanline fill.
        let (y0, y1) = (p.iter().map(|q| q.1).min().unwrap(), p.iter().map(|q| q.1).max().unwrap());
        for y in y0..y1 {
            let fy = y as f32 + 0.5;
            let mut xs: Vec<i32> = Vec::new();
            for i in 0..p.len() {
                let (a, b) = (p[i], p[(i + 1) % p.len()]);
                if (a.1 as f32 <= fy) != (b.1 as f32 <= fy) {
                    let t = (fy - a.1 as f32) / (b.1 - a.1) as f32;
                    xs.push((a.0 as f32 + t * (b.0 - a.0) as f32 + 0.5) as i32);
                }
            }
            xs.sort_unstable();
            for pair in xs.chunks(2) {
                if let [a, b] = pair {
                    fill(&c, clip, Rect::new(a + ox, y + oy, b + ox, y + oy + 1), fc);
                }
            }
        }
    }
    let mut closed = p.clone();
    closed.push(p[0]);
    let flat: Vec<i32> = closed.iter().flat_map(|q| [q.0, q.1]).collect();
    Polyline(hdc, flat.as_ptr(), closed.len() as i32);
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn SetPixel(hdc: Handle, x: i32, y: i32, c: u32) -> u32 {
    let Some(d) = dc(hdc) else { return 0xFFFF_FFFF };
    if let Some((cv, ox, oy, clip)) = target(d) {
        let (px, py) = (x + ox, y + oy);
        if clip.l <= px && px < clip.r && clip.t <= py && py < clip.b {
            cv.put(px, py, rgb(c));
        }
    }
    win::touched(d.hwnd);
    c
}

#[unsafe(no_mangle)]
pub extern "system" fn SetPixelV(hdc: Handle, x: i32, y: i32, c: u32) -> i32 {
    (SetPixel(hdc, x, y, c) != 0xFFFF_FFFF) as i32
}

#[unsafe(no_mangle)]
pub extern "system" fn GetPixel(hdc: Handle, x: i32, y: i32) -> u32 {
    let Some(d) = dc(hdc) else { return 0xFFFF_FFFF };
    match target(d) {
        Some((c, ox, oy, _)) => colorref(c.get(x + ox, y + oy)),
        None => 0xFFFF_FFFF,
    }
}

const SRCCOPY: u32 = 0x00CC_0020;
const PATCOPY: u32 = 0x00F0_0021;
const BLACKNESS: u32 = 0x0000_0042;
const WHITENESS: u32 = 0x00FF_0062;
const SRCPAINT: u32 = 0x00EE_0086;
const SRCAND: u32 = 0x0088_00C6;
const SRCINVERT: u32 = 0x0066_0046;
const DSTINVERT: u32 = 0x0055_0009;

fn rop_fill(d: &Dc, r: Rect, rop: u32) -> bool {
    let color = match rop {
        BLACKNESS => 0,
        WHITENESS => 0xFFFFFF,
        PATCOPY => match brush_color(d) {
            Some(c) => c,
            None => return true,
        },
        DSTINVERT => {
            if let Some((c, ox, oy, clip)) = target(d) {
                let r = r.off(ox, oy).and(clip);
                for y in r.t..r.b {
                    for x in r.l..r.r {
                        c.put(x, y, !c.get(x, y) & 0xFF_FFFF);
                    }
                }
            }
            return true;
        }
        _ => return false,
    };
    fill_dc(d, r, color);
    true
}

/// Copy (and scale, nearest pixel) from one canvas to another with a raster op.
fn copy(dst: &Canvas, clip: Rect, dr: Rect, src: &Canvas, sx: i32, sy: i32, sw: i32, sh: i32, rop: u32) {
    let (dw, dh) = (dr.r - dr.l, dr.b - dr.t);
    if dw <= 0 || dh <= 0 || sw == 0 || sh == 0 {
        return;
    }
    let vis = dr.and(clip);
    for y in vis.t..vis.b {
        let syy = sy + ((y - dr.t) as i64 * sh as i64 / dh as i64) as i32;
        for x in vis.l..vis.r {
            let sxx = sx + ((x - dr.l) as i64 * sw as i64 / dw as i64) as i32;
            if sxx < 0 || syy < 0 || sxx >= src.w || syy >= src.h {
                continue;
            }
            let s = src.get(sxx, syy);
            let v = match rop {
                SRCPAINT => dst.get(x, y) | s,
                SRCAND => dst.get(x, y) & s,
                SRCINVERT => dst.get(x, y) ^ s,
                _ => s,
            };
            dst.put(x, y, v);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn PatBlt(hdc: Handle, x: i32, y: i32, w: i32, h: i32, rop: u32) -> i32 {
    let Some(d) = dc(hdc) else { return 0 };
    let r = Rect::new(x.min(x + w), y.min(y + h), x.max(x + w), y.max(y + h));
    rop_fill(d, r, rop);
    win::touched(d.hwnd);
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn StretchBlt(hdc: Handle, x: i32, y: i32, w: i32, h: i32, src: Handle, sx: i32, sy: i32, sw: i32, sh: i32, rop: u32) -> i32 {
    let Some(d) = dc(hdc) else { return 0 };
    let r = Rect::new(x, y, x + w, y + h);
    if rop_fill(d, r, rop) {
        win::touched(d.hwnd);
        return 1;
    }
    let Some(s) = dc(src) else { return 0 };
    let (Some((dc_, ox, oy, clip)), Some((sc, sox, soy, _))) = (target(d), target(s)) else { return 0 };
    copy(&dc_, clip, r.off(ox, oy), &sc, sx + sox, sy + soy, sw, sh, rop);
    win::touched(d.hwnd);
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn BitBlt(hdc: Handle, x: i32, y: i32, w: i32, h: i32, src: Handle, sx: i32, sy: i32, rop: u32) -> i32 {
    StretchBlt(hdc, x, y, w, h, src, sx, sy, w, h, rop)
}

/// Pixels the app passes (DIB bits + BITMAPINFO) as a canvas.
unsafe fn dib_canvas(bits: *const u8, info: *const u8) -> Option<Canvas> {
    let (w, h, top_down, bpp) = bmi(info)?;
    if bits.is_null() || (bpp != 32 && bpp != 24) || w <= 0 {
        return None;
    }
    let stride = ((w as usize * bpp as usize / 8) + 3) & !3;
    Some(Canvas { ptr: bits as *mut u8, stride, w, h, bpp, bottom_up: !top_down })
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn StretchDIBits(hdc: Handle, x: i32, y: i32, w: i32, h: i32, sx: i32, sy: i32, sw: i32, sh: i32, bits: *const u8, info: *const u8, _usage: u32, rop: u32) -> i32 {
    let Some(d) = dc(hdc) else { return 0 };
    let Some(src) = dib_canvas(bits, info) else { return 0 };
    let Some((c, ox, oy, clip)) = target(d) else { return 0 };
    // DIB source rectangles count rows from the bottom for bottom-up images.
    let sy = if src.bottom_up { src.h - sy - sh } else { sy };
    copy(&c, clip, Rect::new(x, y, x + w, y + h).off(ox, oy), &src, sx, sy, sw, sh, rop);
    win::touched(d.hwnd);
    h
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SetDIBitsToDevice(hdc: Handle, x: i32, y: i32, w: u32, h: u32, sx: i32, sy: i32, _start: u32, lines: u32, bits: *const u8, info: *const u8, usage: u32) -> i32 {
    StretchDIBits(hdc, x, y, w as i32, h as i32, sx, sy, w as i32, h as i32, bits, info, usage, SRCCOPY);
    lines as i32
}

/// FillRect / FrameRect live in user32 but are drawing: here.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FillRect(hdc: Handle, r: *const i32, brush: Handle) -> i32 {
    let Some(d) = dc(hdc) else { return 0 };
    if r.is_null() {
        return 0;
    }
    let color = if brush == STOCK + 18 * 4 { Some(d.dc_brush) } else { brush_handle_color(brush) };
    if let Some(c) = color {
        fill_dc(d, Rect::read(r), c);
    }
    win::touched(d.hwnd);
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn FrameRect(hdc: Handle, r: *const i32, brush: Handle) -> i32 {
    let Some(d) = dc(hdc) else { return 0 };
    if r.is_null() {
        return 0;
    }
    let Some(c) = brush_handle_color(brush) else { return 1 };
    let r = Rect::read(r);
    fill_dc(d, Rect::new(r.l, r.t, r.r, r.t + 1), c);
    fill_dc(d, Rect::new(r.l, r.b - 1, r.r, r.b), c);
    fill_dc(d, Rect::new(r.l, r.t, r.l + 1, r.b), c);
    fill_dc(d, Rect::new(r.r - 1, r.t, r.r, r.b), c);
    win::touched(d.hwnd);
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn InvertRect(hdc: Handle, r: *const i32) -> i32 {
    let Some(d) = dc(hdc) else { return 0 };
    if !r.is_null() {
        rop_fill(d, Rect::read(r), DSTINVERT);
    }
    win::touched(d.hwnd);
    1
}

/// Draw `text` in `r` with DT_* flags; returns the height used.
pub fn draw_text_in(hdc: Handle, text: &[u16], r: &mut Rect, fmt: u32) -> i32 {
    const DT_CENTER: u32 = 1;
    const DT_RIGHT: u32 = 2;
    const DT_VCENTER: u32 = 4;
    const DT_BOTTOM: u32 = 8;
    const DT_WORDBREAK: u32 = 0x10;
    const DT_SINGLELINE: u32 = 0x20;
    const DT_CALCRECT: u32 = 0x400;
    const DT_NOPREFIX: u32 = 0x800;
    let Some(d) = dc(hdc) else { return 0 };
    let f = font_of(d);
    let lh = f.size as i32;
    let width = r.r - r.l;
    // Lines: by '\n' (unless single line), then wrapped at spaces if asked.
    let mut lines: Vec<Vec<u16>> = Vec::new();
    let clean: Vec<u16> = if fmt & DT_NOPREFIX == 0 {
        let mut out = Vec::new();
        let mut i = 0;
        while i < text.len() {
            if text[i] == b'&' as u16 && i + 1 < text.len() {
                i += 1;
            }
            out.push(text[i]);
            i += 1;
        }
        out
    } else {
        text.to_vec()
    };
    let paras: Vec<&[u16]> = if fmt & DT_SINGLELINE != 0 { vec![&clean[..]] } else { clean.split(|&c| c == b'\n' as u16).collect() };
    for p in paras {
        let p: Vec<u16> = p.iter().copied().filter(|&c| c != b'\r' as u16).collect();
        if fmt & DT_WORDBREAK == 0 || width <= 0 {
            lines.push(p);
            continue;
        }
        let mut cur: Vec<u16> = Vec::new();
        for word in p.split(|&c| c == b' ' as u16) {
            let mut try_line = cur.clone();
            if !try_line.is_empty() {
                try_line.push(b' ' as u16);
            }
            try_line.extend_from_slice(word);
            if !cur.is_empty() && text_width(&try_line, f.size, f.bold) > width {
                lines.push(core::mem::take(&mut cur));
                cur.extend_from_slice(word);
            } else {
                cur = try_line;
            }
        }
        lines.push(cur);
    }
    let total = lh * lines.len() as i32;
    if fmt & DT_CALCRECT != 0 {
        let w = lines.iter().map(|l| text_width(l, f.size, f.bold)).max().unwrap_or(0);
        r.r = r.l + w;
        r.b = r.t + total;
        return total;
    }
    let mut y = if fmt & DT_SINGLELINE != 0 && fmt & DT_VCENTER != 0 {
        r.t + (r.b - r.t - lh) / 2
    } else if fmt & DT_SINGLELINE != 0 && fmt & DT_BOTTOM != 0 {
        r.b - lh
    } else {
        r.t
    };
    let saved = d.paint_clip;
    let clip = Rect::new(r.l, r.t, r.r, r.b);
    if d.hwnd != 0 {
        d.paint_clip = Some(saved.map_or(clip, |p| p.and(clip)));
    }
    for l in &lines {
        let w = text_width(l, f.size, f.bold);
        let x = if fmt & DT_CENTER != 0 { r.l + (width - w) / 2 } else if fmt & DT_RIGHT != 0 { r.r - w } else { r.l };
        text_dc(d, x, y, l);
        y += lh;
    }
    d.paint_clip = saved;
    win::touched(d.hwnd);
    total
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn DrawTextW(hdc: Handle, s: *const u16, n: i32, r: *mut i32, fmt: u32) -> i32 {
    if r.is_null() {
        return 0;
    }
    let mut rect = Rect::read(r);
    let h = draw_text_in(hdc, &wstr(s, n as isize), &mut rect, fmt);
    if fmt & 0x400 != 0 {
        rect.write(r);
    }
    h
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn DrawTextA(hdc: Handle, s: *const u8, n: i32, r: *mut i32, fmt: u32) -> i32 {
    if r.is_null() {
        return 0;
    }
    let mut rect = Rect::read(r);
    let h = draw_text_in(hdc, &astr(s, n as isize), &mut rect, fmt);
    if fmt & 0x400 != 0 {
        rect.write(r);
    }
    h
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn DrawTextExW(hdc: Handle, s: *const u16, n: i32, r: *mut i32, fmt: u32, _p: *mut c_void) -> i32 {
    DrawTextW(hdc, s, n, r, fmt)
}

#[unsafe(no_mangle)]
pub extern "system" fn GdiFlush() -> i32 {
    1
}
