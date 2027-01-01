//! What Face ID works with once a face is found: where it is in the picture, how far it is
//! turned, and how alike two face vectors are. Finding faces and making their vectors is
//! apps/faceid's work (asked through user/faceprog.rs), which shares this file.

use crate::floats;

/// One face found in a picture, in that picture's pixels.
#[derive(Clone, Copy, Debug)]
pub struct Det {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub score: f32,
    /// Right eye (on the left of the picture), left eye, nose tip, mouth corners.
    pub pts: [(f32, f32); 5],
}

/// Numbers in a face vector.
pub const VEC: usize = 128;
/// Numbers `Det` is passed on as.
pub const DET: usize = 15;

impl Det {
    pub fn to_floats(self) -> [f32; DET] {
        let mut f = [self.x, self.y, self.w, self.h, self.score, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        for (o, p) in f[5..].chunks_exact_mut(2).zip(self.pts) {
            (o[0], o[1]) = p;
        }
        f
    }

    pub fn from_floats(f: &[f32; DET]) -> Det {
        let mut pts = [(0.0, 0.0); 5];
        for (p, o) in pts.iter_mut().zip(f[5..].chunks_exact(2)) {
            *p = (o[0], o[1]);
        }
        Det { x: f[0], y: f[1], w: f[2], h: f[3], score: f[4], pts }
    }
}

/// How much two boxes overlap (intersection over union, 0..1).
pub fn overlap(a: &Det, b: &Det) -> f32 {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.w).min(b.x + b.w);
    let y1 = (a.y + a.h).min(b.y + b.h);
    let i = (x1 - x0).max(0.0) * (y1 - y0).max(0.0);
    i / (a.w * a.h + b.w * b.h - i).max(1e-6)
}

/// `a` moved part of the way (`k`, 0..1) towards `b`: box and landmarks.
pub fn blend(a: &Det, b: &Det, k: f32) -> Det {
    let m = |x: f32, y: f32| x + (y - x) * k;
    let mut pts = a.pts;
    for (p, q) in pts.iter_mut().zip(&b.pts) {
        *p = (m(p.0, q.0), m(p.1, q.1));
    }
    Det { x: m(a.x, b.x), y: m(a.y, b.y), w: m(a.w, b.w), h: m(a.h, b.h), score: b.score, pts }
}

/// Cosine similarity of two unit vectors: 1 = identical, about 0 = unrelated.
pub fn cosine(a: &[f32; VEC], b: &[f32; VEC]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// How far the head is turned left/right: the nose tip's offset from the middle of
/// the eyes, in eye distances (about 0 facing the camera, 0.5 or more in profile).
pub fn yaw(d: &Det) -> f32 {
    let (l, r, nose) = (d.pts[0], d.pts[1], d.pts[2]);
    let eye = floats::sqrt((r.0 - l.0) * (r.0 - l.0) + (r.1 - l.1) * (r.1 - l.1)).max(1.0);
    // Along the eye line.
    let (ux, uy) = ((r.0 - l.0) / eye, (r.1 - l.1) / eye);
    let mid = ((l.0 + r.0) / 2.0, (l.1 + r.1) / 2.0);
    ((nose.0 - mid.0) * ux + (nose.1 - mid.1) * uy) / eye
}

/// Eye distance in pixels (how big the face is).
pub fn eye_gap(d: &Det) -> f32 {
    let (l, r) = (d.pts[0], d.pts[1]);
    floats::sqrt((r.0 - l.0) * (r.0 - l.0) + (r.1 - l.1) * (r.1 - l.1))
}
