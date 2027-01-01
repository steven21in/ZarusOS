//! The start-up, shutdown and restart screens ("Horizon"). Start-up: a line of light
//! opens on black, a sun rises over it and the name Zarus OS appears; the line fills as
//! the system loads, then the glow spreads and becomes the desktop. Shutdown and restart
//! play the same thing backwards.
//!
//! Everything but the words is drawn here. The kernel is built without SSE, so every
//! `f32` operation is a slow library call: anything done per pixel must use integers.
//! The words are alpha masks in \ZARUS\ANIM.BIN (tools/bootanim/mkwords.py).
//!
//! Frames go straight to the screen (`Console::present`): the back buffer, where the
//! desktop gets ready meanwhile, is only read, for the fade into it.

use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};

use crate::framebuffer;
use crate::icons::sqrt;
use crate::time;

/// 0 = nothing, 1 = start-up playing, 2 = desktop ready (play the end), 3 = finished.
static BOOT: AtomicU8 = AtomicU8::new(0);
static BOOT_T0: AtomicU64 = AtomicU64::new(0);

// ---- the words ----

/// An alpha mask (text), drawn for a 1200-pixel-high screen.
struct Mask {
    w: usize,
    h: usize,
    a: Vec<u8>,
}

fn mask(name: &str) -> Option<Mask> {
    let data = crate::sysfiles::bytes(crate::sysfiles::ANIM);
    if data.get(..4)? != b"LZA1" {
        return None;
    }
    let n = u16::from_le_bytes([data[4], *data.get(5)?]);
    let mut at = 6;
    for _ in 0..n {
        let e = data.get(at..at + 21)?;
        let rd16 = |o: usize| u16::from_le_bytes([e[o], e[o + 1]]) as usize;
        let len = u32::from_le_bytes([e[17], e[18], e[19], e[20]]) as usize;
        let end = e[..8].iter().position(|&b| b == 0).unwrap_or(8);
        if &e[..end] == name.as_bytes() {
            let (w, h) = (rd16(9), rd16(11));
            let a = miniz_oxide::inflate::decompress_to_vec_zlib(data.get(at + 21..at + 21 + len)?).ok()?;
            return (e[8] == 1 && a.len() == w * h).then_some(Mask { w, h, a });
        }
        at += 21 + len;
    }
    None
}

// ---- helpers ----

/// Mix two 0x00RRGGBB colours, `w` = 0..=256 of `b`.
#[inline]
fn mix(a: u32, b: u32, w: u32) -> u32 {
    let iw = 256 - w;
    let rb = (((a & 0xff00ff) * iw + (b & 0xff00ff) * w) >> 8) & 0xff00ff;
    let g = (((a & 0xff00) * iw + (b & 0xff00) * w) >> 8) & 0xff00;
    rb | g
}

/// 0..=256 for an opacity of 0..1.
fn a256(v: f32) -> u32 {
    (v.clamp(0.0, 1.0) * 256.0) as u32
}

/// `v` times `one`, as an integer (fixed point).
fn fixed(v: f32, one: f32) -> i64 {
    (v * one) as i64
}

fn sin(a: f32) -> f32 {
    let pi = core::f32::consts::PI;
    let mut x = a % (2.0 * pi);
    if x > pi {
        x -= 2.0 * pi;
    } else if x < -pi {
        x += 2.0 * pi;
    }
    let x2 = x * x;
    x * (1.0 - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0 * (1.0 - x2 / 72.0))))
}

/// How far `t` is from `a` to `b`, 0..1.
fn seg(t: f32, a: f32, b: f32) -> f32 {
    ((t - a) / (b - a)).clamp(0.0, 1.0)
}

/// Smooth start and end.
fn ease(v: f32) -> f32 {
    v * v * (3.0 - 2.0 * v)
}

/// Fast start, soft landing.
fn ease_out(v: f32) -> f32 {
    let r = 1.0 - v;
    1.0 - r * r * r
}

/// Ordered dither, 0..64: without it the dark glow shows bands.
const BAYER: [[u8; 8]; 8] = [
    [0, 32, 8, 40, 2, 34, 10, 42],
    [48, 16, 56, 24, 50, 18, 58, 26],
    [12, 44, 4, 36, 14, 46, 6, 38],
    [60, 28, 52, 20, 62, 30, 54, 22],
    [3, 35, 11, 43, 1, 33, 9, 41],
    [51, 19, 59, 27, 49, 17, 57, 25],
    [15, 47, 7, 39, 13, 45, 5, 37],
    [63, 31, 55, 23, 61, 29, 53, 21],
];

/// The glow's colour by distance from the sun: (distance 0..1, red, green, blue, opacity).
const GLOW: [(f32, [f32; 3], f32); 4] = [
    (0.0, [214.0, 104.0, 96.0], 0.62),
    (0.3, [136.0, 66.0, 122.0], 0.36),
    (0.65, [58.0, 46.0, 120.0], 0.16),
    (1.0, [20.0, 20.0, 60.0], 0.0),
];
/// Steps of the glow's colour table (by the square of the distance).
const LUT: usize = 4096;

/// Seconds the opening takes, and the end (the glow becoming the desktop).
const FULL: f32 = 1.7;
const OUT: f32 = 0.8;

/// What to draw: `intro` 0..FULL seconds, `hold` seconds since then (the glow breathes),
/// `load` 0..1 (the line), `out` 0..1 (the end), `label` 0..1 (the shutdown words).
struct Pose {
    intro: f32,
    hold: f32,
    load: f32,
    out: f32,
    label: f32,
}

struct Player {
    w: usize,
    h: usize,
    /// Screen pixels per design pixel (the design is 1200 high).
    s: f32,
    px: Vec<u32>,
    /// The glow's colours at full strength: red, green, blue as 8.6 fixed point.
    glow_base: Vec<[u32; 3]>,
    /// The same at this frame's strength, 20 bits apart in one number.
    lut: Vec<u64>,
    /// The light under the line (`refl_w` pixels a row): opacity 0..=256 and colour.
    refl: Vec<(u32, u32)>,
    refl_w: usize,
    name: Mask,
    label: Option<Mask>,
    /// The desktop to fade to or from.
    desk: Option<Vec<u32>>,
}

/// The glow's colours by the square of the distance, at full strength.
fn glow_base() -> Vec<[u32; 3]> {
    let mut stop = 0;
    (0..=LUT)
        .map(|i| {
            let r = sqrt(i as f32 / LUT as f32);
            while stop + 2 < GLOW.len() && r > GLOW[stop + 1].0 {
                stop += 1;
            }
            let ((r0, c0, a0), (r1, c1, a1)) = (GLOW[stop], GLOW[stop + 1]);
            let f = seg(r, r0, r1);
            let a = (a0 + (a1 - a0) * f) * 64.0;
            [0, 1, 2].map(|j| ((c0[j] + (c1[j] - c0[j]) * f) * a) as u32)
        })
        .collect()
}

/// The light the sun throws just under the line, and the width of its rows.
fn reflection(s: f32) -> (Vec<(u32, u32)>, usize) {
    let (w, h) = ((660.0 * s) as usize, (36.0 * s) as usize);
    let mut v = Vec::with_capacity(w * h);
    for y in 0..h {
        let dy = (y as f32 + 0.5) / h as f32;
        for x in 0..w {
            let dx = (x as f32 + 0.5) * 2.0 / w as f32 - 1.0;
            let r = sqrt(dx * dx + dy * dy).min(1.0);
            v.push((a256(0.5 * (1.0 - r)), mix(0xff9678, 0x783c78, a256(r))));
        }
    }
    (v, w)
}

impl Player {
    fn new(label: Option<&str>) -> Option<Self> {
        let (w, h) = framebuffer::with_console(|c| (c.width(), c.height()))?;
        if w < 320 || h < 240 {
            return None;
        }
        let name = mask("NAME")?;
        let s = h as f32 / 1200.0;
        let (refl, refl_w) = reflection(s);
        Some(Player {
            w,
            h,
            s,
            px: vec![0; w * h],
            glow_base: glow_base(),
            lut: vec![0; LUT + 1],
            refl,
            refl_w,
            name,
            label: label.and_then(mask),
            desk: None,
        })
    }

    /// Take the picture in the back buffer to fade to or from.
    fn take_desk(&mut self) {
        let mut d = vec![0; self.w * self.h];
        if framebuffer::with_console(|c| c.copy_back(&mut d)) == Some(true) {
            self.desk = Some(d);
        }
    }

    /// The line's row.
    fn horizon(&self) -> usize {
        (610.0 * self.s) as usize
    }

    #[inline]
    fn blend(&mut self, x: i32, y: i32, c: u32, a: u32) {
        if a > 0 && x >= 0 && y >= 0 && (x as usize) < self.w && (y as usize) < self.h {
            let i = y as usize * self.w + x as usize;
            self.px[i] = mix(self.px[i], c, a.min(256));
        }
    }

    /// Colour table for a glow of opacity `k`.
    fn glow_table(&mut self, k: f32) {
        let k = fixed(k, 65536.0) as u64;
        for (v, b) in self.lut.iter_mut().zip(self.glow_base.iter()) {
            let ch = |j: usize| (b[j] as u64 * k) >> 16;
            *v = ch(0) << 40 | ch(1) << 20 | ch(2);
        }
    }

    /// Fill rows `y0..y1` with the glow, `radius` high (half as wide again).
    fn glow(&mut self, y0: usize, y1: usize, radius: f32) {
        // Distances are in half pixels, their squares in 1/256 table steps: `ky` and `kx`
        // (with 20 more bits) turn one into the other.
        let end = (LUT as u64) << 8;
        let ky = fixed(end as f32 / (4.0 * radius * radius), 1048576.0) as u64;
        let kx = ky * 4 / 9;
        let (w, hy) = (self.w, self.horizon());
        let xs: Vec<u32> = (0..w)
            .map(|x| {
                let dx = (2 * x + 1).abs_diff(w) as u64;
                ((dx * dx * kx) >> 20).min(end) as u32
            })
            .collect();
        for y in y0..y1 {
            let dy = (2 * y + 1).abs_diff(2 * hy) as u64;
            let yy = ((dy * dy * ky) >> 20).min(end) as u32;
            let row = &mut self.px[y * w..(y + 1) * w];
            if yy as u64 >= end {
                row.fill(0);
                continue;
            }
            let bayer = BAYER[y & 7].map(|b| (b as u64) << 40 | (b as u64) << 20 | b as u64);
            for (x, (d, &xx)) in row.iter_mut().zip(xs.iter()).enumerate() {
                let v = self.lut[(((xx + yy) >> 8) as usize).min(LUT)] + bayer[x & 7];
                *d = (v >> 30) as u32 & 0xff0000 | (v >> 18) as u32 & 0xff00 | (v >> 6) as u32 & 0xff;
            }
        }
    }

    /// The sun: a disc around row `cy`, only the part above the line.
    fn sun(&mut self, cy: f32, r: f32, alpha: f32) {
        let cx = self.w as f32 / 2.0;
        let full = a256(alpha);
        for y in ((cy - r - 1.0).max(0.0) as usize)..self.horizon() {
            let dy = y as f32 + 0.5 - cy;
            let f = seg(dy, -r, 0.0);
            let col = if f < 0.5 { mix(0xffe3bf, 0xffab7c, a256(f * 2.0)) } else { mix(0xffab7c, 0xe0657a, a256(f * 2.0 - 1.0)) };
            // Whole pixels between the soft edges, which alone need their distance.
            let reach = |r: f32| sqrt((r * r - dy * dy).max(0.0));
            let (outer, inner) = (reach(r + 1.0), reach((r - 1.0).max(0.0)));
            let (l0, r1) = ((cx - outer) as i32, (cx + outer) as i32 + 1);
            let (l1, r0) = ((cx - inner) as i32 + 1, (cx + inner) as i32);
            for x in l1..r0 {
                self.blend(x, y as i32, col, full);
            }
            for x in (l0..l1.min(r1)).chain(r0.max(l1)..r1) {
                let dx = x as f32 + 0.5 - cx;
                let edge = r - sqrt(dx * dx + dy * dy) + 0.5;
                self.blend(x, y as i32, col, a256(edge.clamp(0.0, 1.0) * alpha));
            }
        }
    }

    /// The light the sun throws just under the line.
    fn reflect(&mut self, alpha: f32) {
        let k = a256(alpha);
        let (x0, y0) = ((self.w - self.refl_w) / 2, self.horizon());
        for (y, row) in self.refl.chunks_exact(self.refl_w).enumerate() {
            let at = (y0 + y) * self.w + x0;
            for (d, &(a, c)) in self.px[at..at + self.refl_w].iter_mut().zip(row) {
                *d = mix(*d, c, a * k >> 8);
            }
        }
    }

    /// The line of light, `half` to each side of the middle, its ends fading out.
    fn line(&mut self, half: f32, alpha: f32, col: u32) {
        // Half pixels, like the distances below.
        let half = (half * 2.0) as i32;
        if half < 2 {
            return;
        }
        let (w, full) = (self.w as i32, a256(alpha) as i32);
        let th = ((3.0 * self.s) as i32).max(1);
        let y0 = self.horizon() as i32 - th / 2;
        for x in ((w - half) / 2).max(0)..((w + half) / 2).min(w) {
            let d = (2 * x + 1 - w).abs();
            let a = (full * 2 * (half - d) / half).clamp(0, full) as u32;
            for y in y0..y0 + th {
                self.blend(x, y, col, a);
            }
        }
    }

    /// A mask in the middle of the screen, its top at `top` (screen pixels).
    fn text(&mut self, m: &Mask, top: f32, col: u32, alpha: f32) {
        let a8 = a256(alpha);
        if a8 == 0 {
            return;
        }
        // Mask positions in 1/65536 pixel; `step` is one screen pixel.
        let s = self.s;
        let step = fixed(1.0 / s, 65536.0);
        let left = (self.w as f32 - m.w as f32 * s) / 2.0;
        let start = |edge: f32| -> (i32, i64) {
            let first = edge as i32;
            (first, fixed((first as f32 + 0.5 - edge) / s - 0.5, 65536.0))
        };
        let at = |x: i64, y: i64| -> u32 {
            if x < 0 || y < 0 || x as usize >= m.w || y as usize >= m.h { 0 } else { m.a[y as usize * m.w + x as usize] as u32 }
        };
        let ((x0, mx0), (y0, mut my)) = (start(left), start(top));
        let (wide, high) = ((m.w as i64) << 16, (m.h as i64) << 16);
        let mut y = y0;
        while my < high {
            let (iy, fy) = (my >> 16, (my >> 8 & 255) as u32);
            let (mut x, mut mx) = (x0, mx0);
            while mx < wide {
                let (ix, fx) = (mx >> 16, (mx >> 8 & 255) as u32);
                let up = at(ix, iy) * (256 - fx) + at(ix + 1, iy) * fx;
                let dn = at(ix, iy + 1) * (256 - fx) + at(ix + 1, iy + 1) * fx;
                let a = (up * (256 - fy) + dn * fy + 32768) >> 16;
                if a > 0 {
                    self.blend(x, y, col, (a + 1) * a8 / 256);
                }
                x += 1;
                mx += step;
            }
            y += 1;
            my += step;
        }
    }

    fn draw(&mut self, p: &Pose) {
        let s = self.s;
        let hy = self.horizon();
        let rise = ease_out(seg(p.intro, 0.35, 1.45));
        let open = ease_out(seg(p.intro, 0.0, 0.6));
        let away = ease(p.out);
        let fade = 1.0 - seg(p.out, 0.0, 0.55);

        // The glow, only above the line until the end, when it spreads below too.
        self.px[hy * self.w..].fill(0);
        if rise > 0.0 {
            let radius = ((420.0 + 260.0 * rise) * (1.0 + 0.05 * sin(p.hold * 2.2)) + 1500.0 * away) * s;
            let k = rise * (1.0 - seg(p.out, 0.55, 1.0));
            if p.out > 0.0 {
                self.glow_table(k * ease(seg(p.out, 0.0, 0.45)));
                self.glow(hy, self.h, radius);
            }
            self.glow_table(k);
            self.glow(0, hy, radius);
            let r = 128.0 * s;
            self.sun(hy as f32 + r * 1.15 * (1.0 - rise), r + 40.0 * s * away, fade);
            self.reflect(rise * fade);
        } else {
            self.px[..hy * self.w].fill(0);
        }

        // The line: dim over its whole length, bright as far as the system has loaded.
        let wide = 900.0 * s * away;
        self.line(400.0 * s * open + wide, 0.34 * fade, 0xffd6c4);
        self.line((90.0 + 310.0 * p.load) * s * open + wide, fade, 0xfff0e4);

        let name = core::mem::replace(&mut self.name, Mask { w: 0, h: 0, a: Vec::new() });
        let top = hy as f32 + (78.0 + 18.0 * (1.0 - ease_out(seg(p.intro, 0.85, 1.6)))) * s;
        self.text(&name, top, 0xffffff, ease(seg(p.intro, 0.85, 1.5)) * fade);
        self.name = name;
        if let Some(l) = self.label.take() {
            self.text(&l, hy as f32 + 367.0 * s, 0xa9a6b8, p.label);
            self.label = Some(l);
        }

        // The desktop over it.
        let w = a256(ease(seg(p.out, 0.25, 1.0)));
        if let (Some(d), true) = (self.desk.as_ref(), w > 0) {
            for (a, &b) in self.px.iter_mut().zip(d.iter()) {
                *a = mix(*a, b, w);
            }
        }
    }

    fn present(&self) -> bool {
        framebuffer::with_console(|c| c.present(&self.px)) == Some(true)
    }
}

// ---- start-up ----

/// Clear the screen for the start-up animation (before threads run). False: it can't
/// play (the plain splash is used).
pub fn splash() -> bool {
    let Some(p) = Player::new(None) else { return false };
    if !p.present() {
        return false;
    }
    BOOT_T0.store(time::uptime_ms(), Ordering::Relaxed);
    BOOT.store(1, Ordering::Relaxed);
    true
}

/// Play the start-up animation on its own thread (once threads can run).
pub fn start() {
    if BOOT.load(Ordering::Relaxed) == 1 {
        crate::sched::spawn(|| {
            let (ms, n) = play_boot(BOOT_T0.load(Ordering::Relaxed), None);
            BOOT.store(3, Ordering::Relaxed);
            crate::println!("Start-up animation: {n} frames, {ms:.1} ms each");
        });
    }
}

/// The desktop is ready in the back buffer: fade into it, and return when that is done
/// (about a second; at most 2.5 s).
pub fn finish() {
    if BOOT.compare_exchange(1, 2, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let until = time::uptime_ms() + 2500;
    while BOOT.load(Ordering::Relaxed) != 3 && time::uptime_ms() < until {
        crate::sched::sleep_ms(10);
    }
}

/// When its first picture was shown (`time::uptime_ms`); 0 without the animation.
pub fn started_ms() -> u64 {
    BOOT_T0.load(Ordering::Relaxed)
}

/// The start-up animation has ended: the desktop is there.
pub fn over() -> bool {
    BOOT.load(Ordering::Relaxed) == 3
}

/// True while the start-up animation owns the screen.
pub fn playing() -> bool {
    matches!(BOOT.load(Ordering::Relaxed), 1 | 2)
}

/// The start-up animation, from time `t0`. `test`: play it on a running system
/// (`anim boot`) as if loading took this many seconds. Returns the average ms a frame
/// took to draw and show, and the number of frames.
fn play_boot(t0: u64, test: Option<f32>) -> (f32, u32) {
    let Some(mut p) = Player::new(None) else { return (0.0, 0) };
    let mut last = t0;
    let (mut intro, mut load) = (0.0f32, 0.0f32);
    let mut out_at: Option<u64> = None;
    let (mut busy, mut frames) = (0, 0);
    loop {
        let now = time::uptime_ms();
        let dt = (now - last) as f32 / 1000.0;
        last = now;
        let t = (now - t0) as f32 / 1000.0;
        let (ready, steps) = match test {
            Some(secs) => (t >= secs, t / secs),
            None => (BOOT.load(Ordering::Relaxed) == 2, crate::desktop::splash_progress()),
        };
        // A system that is ready early doesn't wait for the whole opening.
        intro = (intro + dt * if ready { 2.5 } else { 1.0 }).min(FULL);
        let goal = if ready { 1.0 } else { steps.min(0.95) };
        load += (goal - load).max(0.0) * (dt * 6.0).min(1.0);
        if ready && intro >= FULL && out_at.is_none() {
            p.take_desk();
            out_at = Some(now);
        }
        let out = out_at.map_or(0.0, |o| ((now - o) as f32 / 1000.0 / OUT).min(1.0));
        p.draw(&Pose { intro, hold: (t - FULL).max(0.0), load, out, label: 0.0 });
        if !p.present() {
            break;
        }
        let took = time::uptime_ms() - now;
        busy += took;
        frames += 1;
        if out >= 1.0 {
            break;
        }
        // While it only breathes, 30 frames a second are plenty: leave the CPU to the start-up.
        let frame: u64 = if intro >= FULL && out_at.is_none() { 33 } else { 16 };
        crate::sched::sleep_ms(frame.saturating_sub(took).max(1));
    }
    (busy as f32 / frames.max(1) as f32, frames)
}

// ---- shutdown and restart ----

/// The desktop fades into the horizon and the sun sets (~2.4 s). The screen stays black.
/// Returns false if it couldn't play.
pub fn farewell(restart: bool) -> bool {
    farewell_inner(restart, false)
}

fn farewell_inner(restart: bool, test: bool) -> bool {
    let Some(mut p) = Player::new(Some(if restart { "RESTART" } else { "DOWN" })) else { return false };
    // Nothing else may draw meanwhile (the clock, the terminal...).
    framebuffer::with_console(|c| c.freeze());
    p.take_desk();
    let t0 = time::uptime_ms();
    let mut shown = false;
    loop {
        let now = time::uptime_ms();
        let t = (now - t0) as f32 / 1000.0;
        p.draw(&Pose {
            intro: FULL * (1.0 - seg(t, 1.35, 2.3)),
            hold: 0.0,
            load: 1.0,
            out: 1.0 - seg(t, 0.0, 0.65),
            label: ease(seg(t, 0.5, 0.8)) * (1.0 - seg(t, 1.35, 1.7)),
        });
        if !p.present() {
            break;
        }
        shown = true;
        if t >= 2.35 {
            break;
        }
        crate::sched::sleep_ms(16u64.saturating_sub(time::uptime_ms() - now).max(1));
    }
    if test || !shown {
        unfreeze();
    }
    shown
}

/// Let the desktop draw again, and put it back on the screen.
fn unfreeze() {
    framebuffer::with_console(|c| {
        c.thaw();
        let (w, h) = (c.width(), c.height());
        c.show_rect(0, 0, w, h);
    });
}

/// `anim boot` / `anim down` / `anim restart`: play an animation now, then put the
/// screen back.
pub fn command(what: &str) {
    match what {
        "boot" => {
            framebuffer::with_console(|c| c.freeze());
            let (ms, n) = play_boot(time::uptime_ms(), Some(3.5));
            unfreeze();
            crate::println!("anim: {n} frames, {ms:.1} ms each");
        }
        "down" | "restart" => {
            if !farewell_inner(what == "restart", true) {
                crate::println!("anim: can't play");
            }
        }
        _ => crate::println!("usage: anim boot | down | restart"),
    }
}
