//! What the camera has learnt: which settings suit which light, and this person's taste.
//!
//! Two parts work together:
//!
//! - The *tuner* looks at the live picture a few times a second, tries small changes of
//!   brightness, contrast and saturation on a sample of its pixels, and keeps what
//!   `campic::badness` scores better. It also holds back the exposure when highlights
//!   are lost.
//! - The *memory* keeps lessons: the scene (how light, how much range, how warm, how
//!   backlit) with what was chosen there. Each photo or video teaches how far the person's
//!   choice was from the tuner's. In a new scene, the lessons from similar scenes are
//!   averaged, the more alike the more they count (kernel regression). Where the tuner
//!   settled is remembered too, so it starts from there next time.
//!
//! A few photos are enough to make a difference, nothing has to be trained in advance,
//! and every lesson can be taken back (deleting a photo removes its own). Only these
//! few numbers are kept (CAMLEARN.BIN), never pictures, and nothing leaves the device.
//!
//! Only `core` + `alloc`, so the same file is compiled on a PC for its tests.

use lzcommon::campic::{badness, Adjust, FrameStats, Levels};
use alloc::vec::Vec;

/// What a scene is like, for comparing scenes.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Scene {
    /// How light it is: 1/16 stops (doublings).
    pub light: i16,
    /// Brightest against average, 1/16 stops.
    pub range: i16,
    /// Red against blue light, 1/16 stops.
    pub warm: i16,
    /// The middle against the whole picture, 1/16 stops (negative: backlit).
    pub back: i16,
}

/// log2(v) in 1/16 steps.
fn log2_16(v: u64) -> i16 {
    let v = v.max(1);
    let e = v.ilog2();
    // The four bits after the leading one: straight-line between doublings.
    let frac = if e >= 4 { v >> (e - 4) } else { v << (4 - e) } & 15;
    (e * 16) as i16 + frac as i16
}

impl Scene {
    /// `total`: exposure lines x gain the frame was taken with.
    pub fn of(s: &FrameStats, l: &Levels, total: u32) -> Scene {
        let mean = s.all.max(1) as u64;
        Scene {
            light: log2_16(mean * 65536 / total.max(1) as u64),
            range: log2_16(l.hi.max(1)) - log2_16(mean << 6),
            warm: log2_16(l.gb.max(1)) - log2_16(l.gr.max(1)),
            back: log2_16(s.mean.max(1) as u64) - log2_16(mean),
        }
    }

    /// 0 in daylight and lit rooms .. 100 in a dark one.
    pub fn night(&self) -> i64 {
        // A lit room gives light ~ 13 stops, a dim one 11, a dark one below 9.
        ((190 - self.light as i64) * 100 / 48).clamp(0, 100)
    }

    /// How unlike two scenes are (1.0: a step that starts to matter), squared.
    pub fn unlike(&self, o: &Scene) -> f32 {
        let d = |a: i16, b: i16, step: f32| {
            let d = (a - b) as f32 / step;
            d * d
        };
        d(self.light, o.light, 24.0) + d(self.range, o.range, 16.0) + d(self.warm, o.warm, 10.0) + d(self.back, o.back, 12.0)
    }
}

/// Brightness, contrast, saturation, and exposure in 1/8 stops.
pub type Four = [i8; 4];
pub const EV: usize = 3;
/// Exposure is steered at most this far from the plain automatic one.
const EV_MAX: i32 = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Where the tuner settled (`v`: its settings).
    Tuned,
    /// A photo or video taken with the settings as they came (`v`: those settings less
    /// the tuner's).
    Kept,
    /// The same after the person changed something by hand.
    Chosen,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Lesson {
    pub kind: Kind,
    /// 0 front, 2 back (as `camera::SOURCE`).
    pub cam: u8,
    pub video: bool,
    pub scene: Scene,
    pub v: Four,
    /// White balance chosen (0 auto).
    pub wb: u8,
    pub enhance: bool,
    /// The number in the file's name (0: none), to take the lesson back.
    pub photo: u16,
}

/// The memory's opinion of a scene.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Taste {
    pub v: Four,
    pub wb: u8,
    /// Enhance was mostly on in scenes like this.
    pub enhance: bool,
    /// Photos and videos this rests on (similar ones, weighted, rounded).
    pub seen: u32,
}

#[derive(Default)]
pub struct Memory {
    /// Oldest first.
    pub lessons: Vec<Lesson>,
}

/// Lessons kept: from the person, and from the tuner.
const KEEP: usize = 240;
const KEEP_TUNED: usize = 48;
const MAGIC: &[u8; 8] = b"LZCAM001";
const RECORD: usize = 18;

impl Memory {
    pub fn learn(&mut self, l: Lesson) {
        if l.kind == Kind::Tuned {
            // One per kind of scene: a newer one replaces the one it resembles.
            self.lessons.retain(|o| !(o.kind == Kind::Tuned && o.cam == l.cam && o.scene.unlike(&l.scene) < 0.25));
        }
        self.lessons.push(l);
        for (tuned, keep) in [(true, KEEP_TUNED), (false, KEEP)] {
            let of = |x: &Lesson| (x.kind == Kind::Tuned) == tuned;
            if self.lessons.iter().filter(|x| of(x)).count() > keep {
                if let Some(k) = self.lessons.iter().position(of) {
                    self.lessons.remove(k);
                }
            }
        }
    }

    /// The photo or video with this number was deleted: so is what it taught.
    pub fn unlearn(&mut self, photo: u16) -> bool {
        let n = self.lessons.len();
        self.lessons.retain(|l| photo == 0 || l.photo != photo);
        self.lessons.len() != n
    }

    /// Photos and videos learnt from.
    pub fn taken(&self) -> usize {
        self.lessons.iter().filter(|l| l.kind != Kind::Tuned).count()
    }

    /// What this person tends to change in scenes like this one.
    pub fn taste(&self, cam: u8, video: bool, scene: &Scene) -> Taste {
        let mut sum = [0f32; 4];
        let mut wb = [0f32; 4];
        let (mut enhance, mut seen) = (0f32, 0f32);
        let mut age = 0f32;
        for l in self.lessons.iter().rev().filter(|l| l.kind != Kind::Tuned) {
            age += 1.0;
            if l.cam != cam {
                continue;
            }
            // A video tells a little less about photos, and the other way round.
            let like = like(l.scene.unlike(scene) + if l.video != video { 1.0 } else { 0.0 });
            // Something changed by hand says more than something left alone; newer
            // choices say more than old ones.
            let w = like * if l.kind == Kind::Chosen { 3.0 } else { 1.0 } * 40.0 / (40.0 + age);
            for (s, &v) in sum.iter_mut().zip(&l.v) {
                *s += w * v as f32;
            }
            wb[(l.wb & 3) as usize] += w;
            if l.enhance {
                enhance += w;
            }
            seen += like;
        }
        let all: f32 = wb.iter().sum();
        // As if one photo had been left alone: a single lesson counts 3/4.
        let round = |v: f32| (v / (all + 1.0) + if v < 0.0 { -0.5 } else { 0.5 }) as i8;
        let best = (1..4).max_by(|&a, &b| wb[a].total_cmp(&wb[b])).unwrap_or(1);
        Taste {
            v: sum.map(round),
            wb: if wb[best] > 2.0 && wb[best] > 0.6 * all { best as u8 } else { 0 },
            enhance: enhance > 0.6 * all && seen >= 2.5,
            seen: (seen + 0.5) as u32,
        }
    }

    /// Where the tuner settled in the most similar scene so far, if any is similar.
    pub fn start(&self, cam: u8, scene: &Scene) -> Option<Four> {
        let of = self.lessons.iter().filter(|l| l.kind == Kind::Tuned && l.cam == cam);
        let (d, v) = of.map(|l| (l.scene.unlike(scene), l.v)).min_by(|a, b| a.0.total_cmp(&b.0))?;
        (d < 3.0).then_some(v)
    }

    pub fn to_bytes(&self, on: bool) -> Vec<u8> {
        let mut o = MAGIC.to_vec();
        o.push(on as u8);
        o.extend((self.lessons.len() as u16).to_le_bytes());
        for l in &self.lessons {
            o.push(match l.kind {
                Kind::Tuned => 0,
                Kind::Kept => 1,
                Kind::Chosen => 2,
            });
            o.push(l.cam);
            o.push(l.video as u8 | (l.enhance as u8) << 1);
            for v in [l.scene.light, l.scene.range, l.scene.warm, l.scene.back] {
                o.extend(v.to_le_bytes());
            }
            o.extend(l.v.map(|v| v as u8));
            o.push(l.wb);
            o.extend(l.photo.to_le_bytes());
        }
        o
    }

    /// The memory and the on/off switch (None: not such a file).
    pub fn from_bytes(b: &[u8]) -> Option<(Memory, bool)> {
        let rest = b.strip_prefix(MAGIC)?;
        let (&on, rest) = rest.split_first()?;
        let n = u16::from_le_bytes([*rest.first()?, *rest.get(1)?]) as usize;
        let mut m = Memory::default();
        for r in rest[2..].chunks_exact(RECORD).take(n.min(KEEP + KEEP_TUNED)) {
            let i = |k: usize| i16::from_le_bytes([r[k], r[k + 1]]).clamp(-1000, 1000);
            m.lessons.push(Lesson {
                kind: match r[0] {
                    0 => Kind::Tuned,
                    1 => Kind::Kept,
                    _ => Kind::Chosen,
                },
                cam: r[1],
                video: r[2] & 1 != 0,
                enhance: r[2] & 2 != 0,
                scene: Scene { light: i(3), range: i(5), warm: i(7), back: i(9) },
                v: [11, 12, 13, 14].map(|k| (r[k] as i8).clamp(-100, 100)),
                wb: r[15] & 3,
                photo: u16::from_le_bytes([r[16], r[17]]),
            });
        }
        Some((m, on != 0))
    }
}

/// exp(-d / 2) for squared unlikeness `d`.
fn like(d: f32) -> f32 {
    if d > 24.0 { 0.0 } else { crate::enhance::exp(-d / 2.0) }
}

/// Finds the best settings for the picture in view, a small step at a time.
#[derive(Default)]
pub struct Tuner {
    pub v: Four,
    /// The scene it is tuning for.
    scene: Scene,
    started: bool,
    /// Looks in a row that changed nothing.
    calm: u32,
}

impl Tuner {
    /// Looks without a change until it counts as settled.
    const SETTLED: u32 = 6;

    pub fn settled(&self) -> bool {
        self.calm >= Self::SETTLED
    }

    /// One look at the picture. Returns true when it has just settled (worth
    /// remembering).
    pub fn look(&mut self, samples: &[u64], levels: &Levels, stats: &FrameStats, noise: u32, scene: Scene, video: bool, m: &Memory, cam: u8) -> bool {
        if !self.started || self.scene.unlike(&scene) > 2.0 {
            // Another scene: from what worked in one like it.
            if let Some(v) = m.start(cam, &scene) {
                self.v = v;
            }
            self.started = true;
            self.calm = 0;
            self.scene = scene;
        }
        let before = self.v;
        // Highlights: less exposure while they are lost, back once there is room.
        if stats.clipped > 30 {
            self.v[EV] = (self.v[EV] - 1).max(-8);
        } else if stats.clipped < 4 && self.v[EV] < 0 {
            self.v[EV] += 1;
        }
        let night = scene.night();
        let score = |v: &Four| badness(samples, levels, &Adjust { brightness: v[0], contrast: v[1], saturation: v[2], ..Adjust::DEFAULT }, noise, night);
        // Small steps while recording: the change must not show.
        let step = if video { 1 } else { 3 };
        let now = score(&self.v);
        // Worth a change: 2% better; once settled 8%, or noise would keep it wandering.
        let mut best = (now - now / if self.settled() { 12 } else { 50 } - 2, self.v);
        for k in 0..3 {
            for s in [-step, step] {
                let mut v = self.v;
                v[k] = (v[k] + s).clamp(-24, 24);
                let b = score(&v);
                if b < best.0 {
                    best = (b, v);
                }
            }
        }
        self.v[..3].copy_from_slice(&best.1[..3]);
        self.calm = if self.v == before { self.calm + 1 } else { 0 };
        if self.calm == 1 {
            self.scene = scene; // drifting along with slow changes of light
        }
        self.calm == Self::SETTLED
    }
}

/// What to use: the tuner's settings with this person's taste added.
pub fn settings(tuned: &Four, t: &Taste) -> (Four, u8) {
    let mut v = [0i8; 4];
    for (k, o) in v.iter_mut().enumerate() {
        let most = if k == EV { EV_MAX } else { 50 };
        *o = (tuned[k] as i32 + t.v[k] as i32).clamp(-most, most) as i8;
    }
    (v, t.wb)
}

/// `v` x 2^(ev / 8).
pub fn scale_ev(v: u32, ev: i8) -> u32 {
    // 2^(k/8) x 1024.
    const PART: [u64; 8] = [1024, 1117, 1218, 1328, 1448, 1579, 1722, 1878];
    let k = PART[ev.rem_euclid(8) as usize];
    let e = ev.div_euclid(8) as i32;
    let x = v as u64 * k;
    (if e >= 0 { x << e >> 10 } else { x >> (10 - e) }).min(u32::MAX as u64) as u32
}

/// How far exposure `total` is from `auto`, in 1/8 stops.
pub fn ev_between(total: u32, auto: u32) -> i8 {
    ((log2_16(total as u64) as i32 - log2_16(auto as u64) as i32) / 2).clamp(-EV_MAX, EV_MAX) as i8
}
