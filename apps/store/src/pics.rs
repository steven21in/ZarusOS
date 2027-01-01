//! The pictures of apps' pages.

use crate::canvas::{Canvas, Rect, mix};

pub struct Pic {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
}

/// A picture may be this wide and high.
const MOST: usize = 4096;

/// The pixels of a JPEG or PNG file.
pub fn read(d: &[u8]) -> Option<Pic> {
    let rgb = |r: u8, g: u8, b: u8| (r as u32) << 16 | (g as u32) << 8 | b as u32;
    let (w, h, n, b) = if d.starts_with(&[0x89, b'P', b'N', b'G']) {
        let opt = zune_png::zune_core::options::DecoderOptions::default().set_max_width(MOST).set_max_height(MOST).png_set_strip_to_8bit(true);
        let mut p = zune_png::PngDecoder::new_with_options(d, opt);
        let b = p.decode().ok()?.u8()?;
        let (w, h) = p.get_dimensions()?;
        (w, h, p.get_colorspace()?.num_components(), b)
    } else {
        let opt = zune_jpeg::zune_core::options::DecoderOptions::default().set_max_width(MOST).set_max_height(MOST).jpeg_set_out_colorspace(zune_jpeg::zune_core::colorspace::ColorSpace::RGB);
        let mut p = zune_jpeg::JpegDecoder::new_with_options(d, opt);
        let b = p.decode().ok()?;
        let (w, h) = p.dimensions()?;
        (w, h, 3, b)
    };
    if w == 0 || h == 0 || n == 0 || b.len() < w * h * n {
        return None;
    }
    let px = b.chunks_exact(n).take(w * h).map(|c| match n {
        1 | 2 => rgb(c[0], c[0], c[0]),
        3 => rgb(c[0], c[1], c[2]),
        _ => mix(0, rgb(c[0], c[1], c[2]), c[3] as u32 + 1),
    });
    Some(Pic { w, h, px: px.collect() })
}

/// The middle of `p` that has the shape of `w` x `h`, at that size: each new pixel is the
/// average of those it covers.
pub fn fit(p: &Pic, w: usize, h: usize) -> Pic {
    let (w, h) = (w.max(1), h.max(1));
    let (cw, ch) = if p.w * h > p.h * w { ((p.h * w / h).max(1), p.h) } else { (p.w, (p.w * h / w).max(1)) };
    let (x0, y0) = ((p.w - cw) / 2, (p.h - ch) / 2);
    let span = |i: usize, from: usize, to: usize| {
        let a = i * from / to;
        a..((i + 1) * from / to).max(a + 1)
    };
    let mut px = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let (mut sum, mut n) = ([0u32; 3], 0);
            for yy in span(y, ch, h) {
                for xx in span(x, cw, w) {
                    let v = p.px[(y0 + yy) * p.w + x0 + xx];
                    sum = [sum[0] + (v >> 16 & 0xFF), sum[1] + (v >> 8 & 0xFF), sum[2] + (v & 0xFF)];
                    n += 1;
                }
            }
            px.push((sum[0] / n) << 16 | (sum[1] / n) << 8 | sum[2] / n);
        }
    }
    Pic { w, h, px }
}

/// Draw `p` at the top left of `r`. `fade`: from nothing at its left edge to all of it after
/// that many pixels.
pub fn draw(c: &mut Canvas, p: &Pic, r: Rect, fade: i32) {
    let seen = Rect { x: r.x, y: r.y, w: p.w as i32, h: p.h as i32 }.and(c.clip);
    for y in seen.y..seen.bottom() {
        for x in seen.x..seen.right() {
            let v = p.px[(y - r.y) as usize * p.w + (x - r.x) as usize];
            let at = (y * c.w + x) as usize;
            let k = if fade > 0 { ((x - r.x) * 256 / fade).clamp(0, 256) } else { 256 };
            c.px[at] = if k == 256 { v } else { mix(c.px[at], v, k as u32) };
        }
    }
}

/// An icon with how solid each pixel is in the top byte.
pub fn icon(c: &mut Canvas, px: &[u32], side: i32, x0: i32, y0: i32) {
    for y in 0..side {
        for x in 0..side {
            let v = px[(y * side + x) as usize];
            if v >> 24 != 0 && c.clip.has(x0 + x, y0 + y) {
                let at = ((y0 + y) * c.w + x0 + x) as usize;
                c.px[at] = mix(c.px[at], v & 0xFF_FFFF, (v >> 24) + (v >> 31));
            }
        }
    }
}
