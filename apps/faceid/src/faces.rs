//! Face ID's picture work around the two networks (nn.rs):
//! - finding faces anywhere in a picture with YuNet (OpenCV Zoo, MIT licence): a box,
//!   a confidence and 5 landmarks (eyes, nose tip, mouth corners) per face;
//! - straightening a face onto the 112x112 layout SFace was trained on (a similarity
//!   transform from its 5 landmarks), its brightness evened out;
//! - turning it into a 128-number face vector with SFace (OpenCV Zoo, Apache-2.0).

use crate::facenet::{Det, VEC, overlap};
use crate::floats;
use crate::nn::{Net, Tensor};
use alloc::vec::Vec;

/// Where SFace expects the 5 landmarks in its 112x112 input (the ArcFace layout).
const TEMPLATE: [(f32, f32); 5] = [(38.2946, 51.6963), (73.5318, 51.5014), (56.0252, 71.7366), (41.5493, 92.3655), (70.7299, 92.2041)];
pub const FACE: usize = 112;

/// A grey picture, 8 bits per pixel.
pub struct Gray<'a> {
    pub w: usize,
    pub h: usize,
    pub px: &'a [u8],
}

/// Find faces in `g`, shrunk by `shrink` (1, 2, ...) first for speed; boxes and
/// landmarks come back in `g`'s pixels, best first.
pub fn detect(net: &Net, g: &Gray, shrink: usize, min_score: f32) -> Vec<Det> {
    let shrink = shrink.max(1);
    let (sw, sh) = (g.w / shrink, g.h / shrink);
    // YuNet needs sides that are multiples of 32; the rest is black.
    let (pw, ph) = (sw.div_ceil(32) * 32, sh.div_ceil(32) * 32);
    let mut t = Tensor::new(3, ph, pw);
    let n = shrink * shrink;
    for y in 0..sh {
        for x in 0..sw {
            let mut s = 0u32;
            for dy in 0..shrink {
                let row = &g.px[(y * shrink + dy) * g.w + x * shrink..];
                for dx in 0..shrink {
                    s += row[dx] as u32;
                }
            }
            let v = (s / n as u32) as f32;
            for c in 0..3 {
                t.d[(c * ph + y) * pw + x] = v;
            }
        }
    }
    let outs = net.run(t);
    let mut found = decode(&outs, pw, ph, min_score);
    for d in found.iter_mut() {
        let k = shrink as f32;
        d.x *= k;
        d.y *= k;
        d.w *= k;
        d.h *= k;
        for p in d.pts.iter_mut() {
            p.0 *= k;
            p.1 *= k;
        }
    }
    found
}

/// YuNet's outputs (cls, obj, bbox, kps at strides 8, 16, 32) to faces, after
/// non-maximum suppression.
fn decode(outs: &[Tensor], w: usize, h: usize, min_score: f32) -> Vec<Det> {
    let mut all = Vec::new();
    if outs.len() < 12 {
        return all;
    }
    for (k, stride) in [8usize, 16, 32].into_iter().enumerate() {
        let (cls, obj, bb, kp) = (&outs[k], &outs[3 + k], &outs[6 + k], &outs[9 + k]);
        let (gw, gh) = (w / stride, h / stride);
        let hw = gw * gh;
        if cls.d.len() < hw || bb.d.len() < 4 * hw || kp.d.len() < 10 * hw {
            continue;
        }
        let s = stride as f32;
        for r in 0..gh {
            for c in 0..gw {
                let i = r * gw + c;
                let score = floats::sqrt(cls.d[i].clamp(0.0, 1.0) * obj.d[i].clamp(0.0, 1.0));
                if score < min_score {
                    continue;
                }
                let cx = (c as f32 + bb.d[i]) * s;
                let cy = (r as f32 + bb.d[hw + i]) * s;
                let bw = floats::exp(bb.d[2 * hw + i]) * s;
                let bh = floats::exp(bb.d[3 * hw + i]) * s;
                let mut pts = [(0.0, 0.0); 5];
                for (j, p) in pts.iter_mut().enumerate() {
                    *p = ((kp.d[2 * j * hw + i] + c as f32) * s, (kp.d[(2 * j + 1) * hw + i] + r as f32) * s);
                }
                all.push(Det { x: cx - bw / 2.0, y: cy - bh / 2.0, w: bw, h: bh, score, pts });
            }
        }
    }
    all.sort_unstable_by(|a, b| b.score.total_cmp(&a.score));
    let mut keep: Vec<Det> = Vec::new();
    for d in all {
        if keep.iter().all(|k| overlap(k, &d) < 0.3) {
            keep.push(d);
        }
    }
    keep
}

/// The similarity transform (scale, rotation, shift) that best maps `src` onto `dst`
/// (least squares, Umeyama): returns [a, -b, tx, b, a, ty] for x' = a x - b y + tx,
/// y' = b x + a y + ty.
fn similarity(src: &[(f32, f32); 5], dst: &[(f32, f32); 5]) -> [f32; 6] {
    let n = 5.0;
    let (mut sx, mut sy, mut dx, mut dy) = (0.0, 0.0, 0.0, 0.0);
    for i in 0..5 {
        sx += src[i].0;
        sy += src[i].1;
        dx += dst[i].0;
        dy += dst[i].1;
    }
    let (sx, sy, dx, dy) = (sx / n, sy / n, dx / n, dy / n);
    let (mut num_a, mut num_b, mut den) = (0.0f32, 0.0f32, 0.0f32);
    for i in 0..5 {
        let (px, py) = (src[i].0 - sx, src[i].1 - sy);
        let (qx, qy) = (dst[i].0 - dx, dst[i].1 - dy);
        num_a += px * qx + py * qy;
        num_b += px * qy - py * qx;
        den += px * px + py * py;
    }
    let den = den.max(1e-6);
    let (a, b) = (num_a / den, num_b / den);
    [a, -b, dx - (a * sx - b * sy), b, a, dy - (b * sx + a * sy)]
}

/// Straighten the face onto SFace's 112x112 layout (bilinear sampling of `g`).
pub fn align(g: &Gray, d: &Det) -> Tensor {
    // Map from the 112x112 face back into the picture: the inverse of src -> template.
    let m = similarity(&TEMPLATE, &d.pts);
    let mut t = Tensor::new(3, FACE, FACE);
    for v in 0..FACE {
        for u in 0..FACE {
            let (fu, fv) = (u as f32, v as f32);
            let x = m[0] * fu + m[1] * fv + m[2];
            let y = m[3] * fu + m[4] * fv + m[5];
            let val = sample(g, x, y);
            for c in 0..3 {
                t.d[(c * FACE + v) * FACE + u] = val;
            }
        }
    }
    t
}

fn sample(g: &Gray, x: f32, y: f32) -> f32 {
    if x < 0.0 || y < 0.0 || x > (g.w - 1) as f32 || y > (g.h - 1) as f32 {
        return 0.0;
    }
    let (x0, y0) = (x as usize, y as usize);
    let (x1, y1) = ((x0 + 1).min(g.w - 1), (y0 + 1).min(g.h - 1));
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let p = |xx: usize, yy: usize| g.px[yy * g.w + xx] as f32;
    let top = p(x0, y0) * (1.0 - fx) + p(x1, y0) * fx;
    let bot = p(x0, y1) * (1.0 - fx) + p(x1, y1) * fx;
    top * (1.0 - fy) + bot * fy
}

/// The face's 128-number vector, scaled to length 1.
pub fn embed(net: &Net, face: Tensor) -> [f32; VEC] {
    let out = net.run(face);
    let mut v = [0f32; VEC];
    if let Some(o) = out.first() {
        for (a, b) in v.iter_mut().zip(&o.d) {
            *a = *b;
        }
    }
    let len = floats::sqrt(v.iter().map(|x| x * x).sum::<f32>()).max(1e-6);
    v.iter_mut().for_each(|x| *x /= len);
    v
}

/// The straightened face's brightness evened out (same mean and contrast every time),
/// so a darker or brighter IR picture gives the same vector. Works on all 3 channels.
pub fn even_light(d: &mut [f32]) {
    let n = FACE * FACE;
    let ch = &d[..n];
    let mean = ch.iter().sum::<f32>() / n as f32;
    let var = ch.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / n as f32;
    let k = 52.0 / floats::sqrt(var).max(4.0);
    for v in d.iter_mut() {
        *v = ((*v - mean) * k + 128.0).clamp(0.0, 255.0);
    }
}
