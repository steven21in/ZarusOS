//! The wallpaper: eight pictures made here (sky, sun, hills), plain colours, or a photo of
//! the person's own. The desktop and the lock screen draw it (desktop.rs `fill_wall`,
//! `wall_color`); Settings > Wallpaper chooses it.
//!
//! The first one, a gradient that moves a little with the tilt of the Surface, stays
//! desktop.rs's own; every other one is a picture as large as the screen, made again when
//! the screen turns.

use crate::framebuffer::{self, Color};
use crate::{floats, prefs};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering::Relaxed, Ordering::SeqCst};
use spin::Mutex;

/// Which one: 0.. a picture of ours, PLAIN.. a plain colour, PHOTO the person's photo.
pub static CHOICE: AtomicU8 = AtomicU8::new(0);
pub const PLAIN: u8 = 20;
pub const PHOTO: u8 = 40;
/// How many numbers a choice can be (prefs.rs).
pub const CHOICES: u8 = PHOTO + 1;
/// How a photo meets the screen: 0 fills it, 1 all of it shows, 2 its own size.
pub static FIT: AtomicU8 = AtomicU8::new(0);
/// The lock screen shows it too.
pub static LOCK: AtomicU8 = AtomicU8::new(1);
/// Another one of ours every day.
pub static DAILY: AtomicU8 = AtomicU8::new(0);

pub const NAMES: [&str; 8] = ["Dusk", "Mountain", "Aurora", "Lagoon", "Meadow", "Dunes", "Blossom", "Graphite"];
pub const COLORS: [(&str, Color); 6] = [
    ("Night", Color(0x10, 0x14, 0x1C)),
    ("Blue", Color(0x1D, 0x35, 0x57)),
    ("Green", Color(0x2D, 0x6A, 0x4F)),
    ("Plum", Color(0x7A, 0x3B, 0x69)),
    ("Rust", Color(0xB5, 0x53, 0x3C)),
    ("Silver", Color(0xC9, 0xCC, 0xD6)),
];

/// The person's photo, made small enough to read quickly.
const FILE: &str = "ZARUS\\WALLPAPR.JPG";
/// The short side it is kept at: enough to fill the screen upright and on its side.
const KEEP: usize = 1800;

/// A wallpaper ready for the screen.
pub struct Pic {
    pub w: usize,
    pub h: usize,
    /// Rows of pixels in the screen's own order.
    pub px: Vec<u32>,
    /// The colour of each row, averaged with the rows around it (glass over it).
    soft: Vec<Color>,
    /// Too bright for white writing.
    pub bright: bool,
}

impl Pic {
    fn new(w: usize, h: usize, rgb: Vec<u32>) -> Pic {
        let rows: Vec<[u32; 3]> = rgb
            .chunks_exact(w)
            .map(|r| {
                let s = r.iter().fold([0u32; 3], |a, p| [a[0] + (p >> 16 & 0xFF), a[1] + (p >> 8 & 0xFF), a[2] + (p & 0xFF)]);
                s.map(|v| v / w as u32)
            })
            .collect();
        let around = (h / 40).max(1);
        let soft: Vec<Color> = (0..h)
            .map(|y| {
                let part = &rows[y.saturating_sub(around)..(y + around + 1).min(h)];
                let s = part.iter().fold([0u32; 3], |a, r| [a[0] + r[0], a[1] + r[1], a[2] + r[2]]);
                let c = s.map(|v| (v / part.len() as u32) as u8);
                Color(c[0], c[1], c[2])
            })
            .collect();
        let light = rows.iter().map(|r| r[0] * 3 + r[1] * 6 + r[2]).sum::<u32>() / 10 / h.max(1) as u32;
        let px = framebuffer::with_console(|c| rgb.iter().map(|&p| c.encode_rgb(p)).collect()).unwrap_or(rgb);
        Pic { w, h, px, soft, bright: light > 110 }
    }

    pub fn row_color(&self, y: usize) -> Color {
        self.soft[y.min(self.h - 1)]
    }

    /// The pixel at (x, y), in the screen's order.
    pub fn raw(&self, x: usize, y: usize) -> u32 {
        self.px[y.min(self.h - 1) * self.w + x.min(self.w - 1)]
    }
}

static NOW: Mutex<Option<Arc<Pic>>> = Mutex::new(None);

/// The picture on the desktop (a plain colour is one too; None: Dusk's gradient).
pub fn now() -> Option<Arc<Pic>> {
    NOW.lock().clone()
}

/// The plain colour chosen.
fn plain() -> Option<Color> {
    let c = CHOICE.load(Relaxed);
    (c >= PLAIN).then(|| COLORS.get((c - PLAIN) as usize).map(|c| c.1)).flatten()
}

/// What the choice is called.
pub fn name() -> &'static str {
    match CHOICE.load(Relaxed) {
        PHOTO => "Your photo",
        c if c >= PLAIN => COLORS.get((c - PLAIN) as usize).map_or("", |c| c.0),
        c => NAMES.get(c as usize).copied().unwrap_or(NAMES[0]),
    }
}

// ---- our own pictures ----

/// Where on the screen (0 to 1, down) a sky colour is.
type Stop = (f32, u32);
/// Hills: their height, how far they go up and down, how many, their shape, their colour.
type Hill = (f32, f32, f32, f32, u32);

struct Scene {
    sky: &'static [Stop],
    /// Where the sun is, its size, how far it glows and how strongly, its colour.
    sun: Option<(f32, f32, f32, f32, f32, u32)>,
    hills: &'static [Hill],
    /// How much of the sky's lowest colour lies in the valleys.
    mist: f32,
    peaks: bool,
    /// Stars and northern lights.
    night: bool,
}

const SCENES: [Scene; 7] = [
    Scene {
        sky: &[(0.0, 0x16244A), (0.35, 0x46508C), (0.58, 0xD98A84), (0.72, 0xF7C59A)],
        sun: Some((0.68, 0.52, 0.035, 0.36, 0.75, 0xFFE9C8)),
        hills: &[(0.60, 0.07, 2.1, 1.0, 0xA9709A), (0.68, 0.08, 2.7, 4.0, 0x6F5688), (0.77, 0.08, 3.3, 7.0, 0x453C6E), (0.88, 0.07, 4.1, 11.0, 0x251F47)],
        mist: 0.35,
        peaks: true,
        night: false,
    },
    Scene {
        sky: &[(0.0, 0x050B1C), (0.55, 0x0A2038), (1.0, 0x103A46)],
        sun: None,
        hills: &[(0.80, 0.07, 2.4, 3.0, 0x08202B), (0.90, 0.05, 3.8, 9.0, 0x04121A)],
        mist: 0.1,
        peaks: true,
        night: true,
    },
    Scene {
        sky: &[(0.0, 0x0B3C5D), (0.4, 0x1F7A8C), (0.7, 0x7CC6C3), (1.0, 0xE8F1E4)],
        sun: None,
        hills: &[(0.74, 0.02, 2.0, 2.0, 0x4FB3B0), (0.81, 0.022, 2.6, 6.0, 0x2A8F99), (0.88, 0.024, 2.2, 9.0, 0x176D80), (0.95, 0.02, 3.0, 13.0, 0x0C4A63)],
        mist: 0.1,
        peaks: false,
        night: false,
    },
    Scene {
        sky: &[(0.0, 0x5FA8E8), (0.45, 0xA9D4F5), (0.7, 0xEAF6FB)],
        sun: Some((0.78, 0.22, 0.04, 0.35, 0.7, 0xFFFFFF)),
        hills: &[(0.62, 0.05, 1.8, 3.0, 0x9CC9B4), (0.72, 0.06, 1.5, 6.0, 0x6FB07F), (0.84, 0.06, 1.9, 10.0, 0x479560), (0.97, 0.05, 2.3, 14.0, 0x2C7049)],
        mist: 0.3,
        peaks: false,
        night: false,
    },
    Scene {
        sky: &[(0.0, 0xF0B27A), (0.4, 0xF6CFA0), (0.6, 0xFBE6C8)],
        sun: Some((0.27, 0.30, 0.045, 0.4, 0.8, 0xFFF6E0)),
        hills: &[(0.56, 0.05, 1.1, 2.0, 0xE2A36C), (0.66, 0.08, 1.4, 5.0, 0xCC8350), (0.80, 0.09, 1.2, 8.0, 0xA9603A), (0.95, 0.07, 1.7, 12.0, 0x7C4030)],
        mist: 0.25,
        peaks: false,
        night: false,
    },
    Scene {
        sky: &[(0.0, 0xF7D9E3), (0.5, 0xFBE9E7), (1.0, 0xFFF6EC)],
        sun: Some((0.30, 0.34, 0.09, 0.3, 0.5, 0xFFFFFF)),
        hills: &[(0.66, 0.06, 1.7, 5.0, 0xF0BFD0), (0.76, 0.07, 2.0, 8.0, 0xDE9DB8), (0.90, 0.06, 2.4, 12.0, 0xB97A9F)],
        mist: 0.35,
        peaks: false,
        night: false,
    },
    Scene {
        sky: &[(0.0, 0x2B2F36), (0.6, 0x1C1F25), (1.0, 0x121419)],
        sun: None,
        hills: &[(0.55, 0.12, 0.9, 4.0, 0x23272E), (0.75, 0.12, 1.1, 9.0, 0x1B1E24), (0.95, 0.10, 1.0, 15.0, 0x14161B)],
        mist: 0.0,
        peaks: false,
        night: false,
    },
];

/// The gradient of `NAMES[0]`, in thousandths of the way down (desktop.rs draws it, so
/// that it can move with the tilt).
pub const DUSK: [(i64, Color); 4] = [(0, Color(0x0E, 0x1A, 0x3A)), (450, Color(0x2A, 0x26, 0x5E)), (800, Color(0x6A, 0x3A, 0x72)), (1000, Color(0xC8, 0x6A, 0x5A))];
const DUSK_SKY: [Stop; 4] = [dusk(0), dusk(1), dusk(2), dusk(3)];

const fn dusk(k: usize) -> Stop {
    let (at, c) = DUSK[k];
    (at as f32 / 1000.0, (c.0 as u32) << 16 | (c.1 as u32) << 8 | c.2 as u32)
}

/// Northern lights: how high, how tall, how strong, their colour.
const LIGHTS: [(f32, f32, f32, u32); 3] = [(0.30, 0.09, 0.75, 0x35E0A0), (0.42, 0.07, 0.45, 0x3FA8F0), (0.22, 0.08, 0.40, 0x9A6BF0)];

type Rgb = [f32; 3];

fn rgb(v: u32) -> Rgb {
    [(v >> 16 & 0xFF) as f32, (v >> 8 & 0xFF) as f32, (v & 0xFF) as f32]
}

fn towards(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

fn sky_at(stops: &[Stop], y: f32) -> Rgb {
    let k = stops.iter().rposition(|s| s.0 <= y).unwrap_or(0);
    match stops.get(k + 1) {
        Some(next) => towards(rgb(stops[k].1), rgb(next.1), (y - stops[k].0) / (next.0 - stops[k].0)),
        None => rgb(stops[k].1),
    }
}

/// Picture `which` of `NAMES`, `w` x `h`, 0xRRGGBB. Any size shows the same picture.
pub fn make(which: usize, w: usize, h: usize) -> Vec<u32> {
    const DUSK_SCENE: Scene = Scene { sky: &DUSK_SKY, sun: None, hills: &[], mist: 0.0, peaks: false, night: false };
    let s = if which == 0 { &DUSK_SCENE } else { SCENES.get(which - 1).unwrap_or(&DUSK_SCENE) };
    let (wf, hf) = (w as f32, h as f32);
    let sin = floats::sin;
    let abs = |v: f32| if v < 0.0 { -v } else { v };
    // The top edge of each row of hills, in pixels down, for every column.
    let edges: Vec<Vec<f32>> = s
        .hills
        .iter()
        .map(|&(base, high, times, shape, _)| {
            (0..w)
                .map(|x| {
                    let t = x as f32 / wf * times * core::f32::consts::TAU;
                    let up = if s.peaks {
                        1.1 - 1.2 * abs(sin(t * 0.5 + shape)) - 0.45 * abs(sin(t * 1.37 + shape * 2.1)) - 0.16 * abs(sin(t * 3.3 + shape)) - 0.05 * abs(sin(t * 8.3 + shape))
                    } else {
                        0.55 * sin(t + shape) + 0.28 * sin(t * 2.17 + shape * 1.7) + 0.12 * sin(t * 4.9 + shape * 2.9)
                    };
                    (base - high * up) * hf
                })
                .collect()
        })
        .collect();
    // The lights' lower edge and strength for every column.
    let lights: Vec<Vec<(f32, f32)>> = if s.night {
        LIGHTS
            .iter()
            .map(|&(at, _, strong, _)| {
                (0..w)
                    .map(|x| {
                        let x = x as f32 / wf;
                        (at + 0.06 * sin(x * 5.1 + at * 20.0) + 0.03 * sin(x * 11.3 + at * 50.0), strong * (0.62 + 0.38 * sin(x * 37.0 + at * 9.0) * sin(x * 13.0 + 1.0)))
                    })
                    .collect()
            })
            .collect()
    } else {
        Vec::new()
    };
    let mist = rgb(s.sky[s.sky.len() - 1].1);
    // (Millions of pixels: how the glows fade is read from a table, STEP to the unit.)
    const STEP: f32 = 128.0;
    let fade: Vec<f32> = (0..=8 * STEP as usize).map(|k| floats::exp(-(k as f32) / STEP)).collect();
    let fade = |v: f32| {
        let k = v * STEP;
        fade.get(k as usize).map_or(0.0, |a| a + (fade.get(k as usize + 1).unwrap_or(&0.0) - a) * (k - k as usize as f32))
    };
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        let v = (y as f32 + 0.5) / hf;
        let sky = sky_at(s.sky, v);
        let hills: Vec<Rgb> = s.hills.iter().map(|&(base, high, .., c)| towards(rgb(c), mist, s.mist * ((v - base + high) / 0.30).clamp(0.0, 1.0))).collect();
        for x in 0..w {
            // The nearest hills that hide everything behind them, then what is in front.
            let cover = |k: usize| (y as f32 - edges[k][x] + 0.5).clamp(0.0, 1.0);
            let solid = (0..hills.len()).rev().find(|&k| cover(k) >= 1.0);
            let mut c = match solid {
                Some(k) => hills[k],
                None => {
                    let mut c = sky;
                    for (band, &(_, tall, _, color)) in lights.iter().zip(&LIGHTS) {
                        let (at, strong) = band[x];
                        let d = (v - at) / tall;
                        let a = strong * fade(d * d * if d > 0.0 { 3.0 } else { 0.35 });
                        c = towards(c, rgb(color), a);
                    }
                    if let Some((sx, sy, r, glow, strong, color)) = s.sun {
                        let (dx, dy) = ((x as f32 + 0.5 - sx * wf) / hf, v - sy);
                        let d2 = dx * dx + dy * dy;
                        // (Beyond this the glow is less than one step of colour.)
                        if d2 < glow * glow * 1.6 {
                            let disc = ((r - floats::sqrt(d2)) * hf / 2.0 + 0.5).clamp(0.0, 1.0);
                            c = towards(c, rgb(color), disc.max(0.8 * strong * fade(4.0 * d2 / (glow * glow))));
                        }
                    }
                    c
                }
            };
            for k in solid.map_or(0, |k| k + 1)..hills.len() {
                let a = cover(k);
                if a > 0.0 {
                    c = towards(c, hills[k], a);
                }
            }
            // A little unevenness instead of visible steps in the slow gradients.
            const EVEN: [f32; 16] = [0.03, 0.53, 0.16, 0.66, 0.78, 0.28, 0.91, 0.41, 0.22, 0.72, 0.09, 0.59, 0.97, 0.47, 0.84, 0.34];
            let e = EVEN[(y & 3) * 4 + (x & 3)];
            out.push(((c[0] + e) as u32).min(255) << 16 | ((c[1] + e) as u32).min(255) << 8 | ((c[2] + e) as u32).min(255));
        }
    }
    if s.night {
        stars(&mut out, w, h);
    }
    out
}

fn stars(px: &mut [u32], w: usize, h: usize) {
    let mut seed = 0x2545_F491u32;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed >> 8) as f32 / 16_777_216.0
    };
    for _ in 0..260 {
        let (x, y, lit, large) = ((next() * w as f32) as usize, (next() * 0.72 * h as f32) as usize, 0.2 + next() * 0.7, next() > 0.85 && h > 600);
        let n = 1 + large as usize;
        for (sx, sy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            if sx < n && sy < n && x + sx < w && y + sy < h {
                let p = &mut px[(y + sy) * w + x + sx];
                let c = towards(rgb(*p), [255.0; 3], lit);
                *p = (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32;
            }
        }
    }
}

// ---- the person's photo ----

/// The photo for a `w` x `h` screen.
fn fitted(pic: (usize, usize, Vec<u32>), w: usize, h: usize, fit: u8) -> Vec<u32> {
    let (pw, ph, px) = pic;
    // How large it becomes; what the screen has no photo for stays dark.
    let (dw, dh) = match fit {
        2 => (pw, ph),
        _ if (pw * h > ph * w) == (fit == 0) => ((pw * h / ph).max(1), h),
        _ => (w, (ph * w / pw).max(1)),
    };
    let px = if (dw, dh) == (pw, ph) { px } else { crate::photos::resize(px, pw, ph, dw, dh) };
    if (dw, dh) == (w, h) {
        return px;
    }
    let mut out = alloc::vec![0x0C0F16; w * h];
    let (nw, nh) = (dw.min(w), dh.min(h));
    let (fx, fy, tx, ty) = ((dw - nw) / 2, (dh - nh) / 2, (w - nw) / 2, (h - nh) / 2);
    for y in 0..nh {
        out[(ty + y) * w + tx..][..nw].copy_from_slice(&px[(fy + y) * dw + fx..][..nw]);
    }
    out
}

fn read() -> Option<(usize, usize, Vec<u32>)> {
    let b = crate::fat::boot_volume().and_then(|(v, _)| v.read_path(FILE)).ok()??;
    crate::files::jpeg(&b)
}

/// "Use as Wallpaper" in the Gallery and in Files: `read` gives the photo (its size and
/// 0xRRGGBB pixels). On a thread of its own; what became of it is said in a notification.
pub fn use_photo(read: impl FnOnce() -> Option<(usize, usize, Vec<u32>)> + Send + 'static) {
    let _ = crate::sched::spawn_sized(512 * 1024, move || {
        let done = if crate::accounts::current_account().guest {
            Err(String::from("Guests can't change the wallpaper"))
        } else {
            read().ok_or(String::from("This picture can't be read (PNG, JPEG and BMP work)")).and_then(|(w, h, px)| set_photo(w, h, px))
        };
        let text = done.map_or_else(|e| e, |_| String::from("Your photo is the wallpaper now"));
        crate::desktop::notify(None, "Wallpaper", &text);
    });
}

/// Make a photo (0xRRGGBB) the wallpaper and keep a copy, so that it stays when the
/// photo is moved or deleted. On its own thread: it takes a moment.
pub fn set_photo(w: usize, h: usize, px: Vec<u32>) -> Result<(), String> {
    if w < 64 || h < 64 || px.len() < w * h {
        return Err(String::from("This picture is too small."));
    }
    let short = w.min(h);
    let (mut nw, mut nh, mut px) = if short > KEEP { (w * KEEP / short, h * KEEP / short, px) } else { (w, h, px) };
    if short > KEEP {
        px = crate::photos::resize(px, w, h, nw, nh);
    }
    // (The encoder takes whole blocks of 16.)
    let stride = nw;
    (nw, nh) = (nw & !15, nh & !15);
    let jpg = crate::mjpeg::Encoder::new(nw, nh, 92).encode(&px, stride);
    drop(px);
    crate::fat::boot_volume().and_then(|(v, _)| v.write_path(FILE, &jpg))?;
    HAS_PHOTO.store(true, Relaxed);
    DAILY.store(0, Relaxed);
    *THUMB.lock() = None;
    choose(PHOTO);
    Ok(())
}

static HAS_PHOTO: AtomicBool = AtomicBool::new(false);

pub fn has_photo() -> bool {
    HAS_PHOTO.load(Relaxed)
}

/// The photo, `w` x `h`, for its place in Settings.
static THUMB: Mutex<Option<(usize, usize, Arc<Vec<u32>>)>> = Mutex::new(None);

/// Small pictures for Settings, by number of `NAMES` or PHOTO; None: not ready (they are
/// being made, and the page is drawn again then).
pub fn small(which: u8, w: usize, h: usize) -> Option<Arc<Vec<u32>>> {
    static MADE: Mutex<Vec<(u8, usize, usize, Arc<Vec<u32>>)>> = Mutex::new(Vec::new());
    if which != PHOTO {
        let mut m = MADE.lock();
        if let Some(p) = m.iter().find(|p| (p.0, p.1, p.2) == (which, w, h)) {
            return Some(p.3.clone());
        }
        let px = Arc::new(make(which as usize, w, h));
        // (Two sizes of each: the choices, and the large one beside them.)
        if m.len() >= 2 * NAMES.len() + 2 {
            m.remove(0);
        }
        m.push((which, w, h, px.clone()));
        return Some(px);
    }
    if let Some(p) = THUMB.lock().as_ref().filter(|p| (p.0, p.1) == (w, h)) {
        return Some(p.2.clone());
    }
    static BUSY: AtomicBool = AtomicBool::new(false);
    if has_photo() && !BUSY.swap(true, SeqCst) {
        let _ = crate::sched::spawn(move || {
            if let Some(p) = read() {
                *THUMB.lock() = Some((w, h, Arc::new(fitted(p, w, h, 0))));
            } else {
                HAS_PHOTO.store(false, Relaxed);
            }
            BUSY.store(false, SeqCst);
            crate::desktop::redraw_settings();
        });
    }
    None
}

// ---- choosing ----

/// Choose wallpaper `c`: made in the background, then shown and saved.
pub fn choose(c: u8) {
    CHOICE.store(c, Relaxed);
    prefs::save();
    refresh();
}

/// What the picture in `NOW` was made for.
static MADE_FOR: Mutex<(u8, u8, usize, usize)> = Mutex::new((0, 0, 0, 0));
/// Goes up with every photo chosen: the same choice, but another picture.
static WANTED: AtomicU32 = AtomicU32::new(0);

/// Make the picture for the choice and the screen as they are now, and draw the desktop
/// again.
pub fn refresh() {
    WANTED.fetch_add(1, SeqCst);
    static BUSY: Mutex<()> = Mutex::new(());
    let _ = crate::sched::spawn_named("Wallpaper", || {
        // One at a time; those that waited find the newest already made.
        let _one = loop {
            match BUSY.try_lock() {
                Some(g) => break g,
                None => crate::sched::sleep_ms(20),
            }
        };
        static DONE: AtomicU32 = AtomicU32::new(0);
        let n = WANTED.load(SeqCst);
        if DONE.swap(n, SeqCst) == n {
            return;
        }
        build(true);
        crate::desktop::wallpaper_changed();
    });
}

/// The screen turned: the picture again if it has another shape now.
pub fn turned() {
    let size = framebuffer::with_console(|c| (c.width(), c.height())).unwrap_or((0, 0));
    let m = *MADE_FOR.lock();
    if now().is_some() && (m.2, m.3) != size {
        refresh();
    }
}

/// At start, before the first screen: the picture chosen the last time.
pub fn load() {
    HAS_PHOTO.store(crate::fat::boot_volume().and_then(|(v, _)| v.lookup(FILE)).is_ok_and(|(_, e)| e.is_some()), Relaxed);
    daily();
    build(false);
}

fn build(again: bool) {
    let c = CHOICE.load(Relaxed);
    let Some((w, h)) = framebuffer::with_console(|c| (c.width(), c.height())) else { return };
    let want = (c, FIT.load(Relaxed), w, h);
    if !again && *MADE_FOR.lock() == want {
        return;
    }
    let t0 = crate::time::uptime_ms();
    let px = match c {
        0 => None,
        PHOTO => match read() {
            Some(p) => Some(fitted(p, w, h, want.1)),
            None => {
                crate::println!("wallpaper: the photo can't be read, back to {}", NAMES[0]);
                HAS_PHOTO.store(false, Relaxed);
                CHOICE.store(0, Relaxed);
                None
            }
        },
        c if (c as usize) < NAMES.len() => Some(make(c as usize, w, h)),
        _ => plain().map(|c| alloc::vec![(c.0 as u32) << 16 | (c.1 as u32) << 8 | c.2 as u32; w * h]),
    };
    let pic = px.map(|px| Arc::new(Pic::new(w, h, px)));
    *MADE_FOR.lock() = want;
    crate::theme::load();
    *NOW.lock() = pic;
    crate::icons::forget();
    crate::serial_log!("wallpaper: {} {w} x {h} in {} ms", name(), crate::time::uptime_ms() - t0);
}

/// "Another one every day": the one of today, if the day changed.
pub fn daily() -> bool {
    static SHOWN: AtomicU32 = AtomicU32::new(0);
    if DAILY.load(Relaxed) == 0 {
        SHOWN.store(0, Relaxed);
        return false;
    }
    let Some(day) = crate::time::local_seconds().map(|s| (s / 86_400) as u32) else { return false };
    if SHOWN.swap(day, Relaxed) == day {
        return false;
    }
    CHOICE.store((day % NAMES.len() as u32) as u8, Relaxed);
    true
}

/// Shell: `wallpaper` (what it is), `wallpaper NAME|photo`, `wallpaper demo` (a made-up
/// photo, for tests).
pub fn command(rest: &str) {
    let rest = rest.trim();
    let known = NAMES.iter().position(|n| n.eq_ignore_ascii_case(rest)).map(|k| k as u8);
    let color = COLORS.iter().position(|n| n.0.eq_ignore_ascii_case(rest)).map(|k| PLAIN + k as u8);
    match rest {
        "" => {}
        "photo" if has_photo() => choose(PHOTO),
        "demo" => {
            let (w, h) = (1200, 800);
            let px = (0..w * h).map(|i| if (i % w / 100 + i / w / 100) % 2 == 0 { 0xF2E8D0 } else { 0x2A7F9E }).collect();
            if let Err(e) = set_photo(w, h, px) {
                crate::println!("wallpaper: {e}");
            }
        }
        "forget" => {
            // (As before any choice, for tests.)
            let _ = crate::fat::boot_volume().and_then(|(v, _)| match v.lookup(FILE)?.1 {
                Some(e) => v.delete_entry(&e),
                None => Ok(()),
            });
            HAS_PHOTO.store(false, Relaxed);
            for p in [&FIT, &DAILY] {
                p.store(0, Relaxed);
            }
            LOCK.store(1, Relaxed);
            for p in [&crate::theme::ACCENT, &crate::theme::FONT, &crate::theme::ICONS, &crate::theme::LOOK] {
                p.store(0, Relaxed);
            }
            choose(0);
        }
        _ => match known.or(color) {
            Some(c) => {
                DAILY.store(0, Relaxed);
                choose(c);
            }
            None => crate::println!("wallpaper {} | {} | photo", NAMES.join(" | "), COLORS.map(|c| c.0).join(" | ")),
        },
    }
    crate::println!("wallpaper: {}", name());
}
