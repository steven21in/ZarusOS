//! The notification sounds to choose from (Settings > Notifications): struck notes that
//! fade, made here from their pitches, so there are no sound files and no licences.
//!
//! A fading note comes from its two samples before (a damped resonator), which takes two
//! multiplications of whole numbers a sample: a tune is ready within a few milliseconds
//! though the kernel is built without SSE.

use alloc::vec;
use alloc::vec::Vec;

pub struct Tune {
    /// In PREFS.TXT, and for the shell.
    pub key: &'static str,
    pub name: &'static str,
    /// Pitch in Hz, when it is struck (ms), how hard (percent).
    notes: &'static [(u32, u32, i32)],
    /// How long a note takes to fade to a third (ms).
    fade: u32,
    /// A higher note in each, which gives the instrument its colour: how many times the
    /// pitch, how loud (percent), and how many times faster it fades.
    over: (u32, i32, u32),
}

/// The first is the usual one.
pub const TUNES: [Tune; 8] = [
    Tune { key: "bell", name: "Bell", notes: &[(1319, 0, 100), (1760, 90, 100)], fade: 80, over: (2, 20, 1) },
    Tune { key: "chime", name: "Chime", notes: &[(784, 0, 80), (1047, 130, 80), (1319, 260, 90)], fade: 260, over: (3, 14, 2) },
    Tune { key: "ping", name: "Ping", notes: &[(1976, 0, 90)], fade: 220, over: (2, 10, 2) },
    Tune { key: "drops", name: "Drops", notes: &[(880, 0, 100), (1319, 70, 90), (988, 210, 80), (1480, 280, 70)], fade: 32, over: (2, 8, 1) },
    Tune { key: "wood", name: "Wood", notes: &[(587, 0, 100), (880, 110, 100), (740, 220, 100)], fade: 60, over: (4, 35, 4) },
    Tune { key: "harp", name: "Harp", notes: &[(523, 0, 50), (659, 65, 50), (784, 130, 50), (1047, 195, 55), (1319, 260, 60)], fade: 230, over: (2, 30, 2) },
    Tune { key: "echo", name: "Echo", notes: &[(1047, 0, 100), (1047, 200, 55), (1047, 400, 30)], fade: 70, over: (3, 20, 2) },
    Tune { key: "alert", name: "Alert", notes: &[(988, 0, 100), (1480, 110, 100), (988, 220, 100), (1480, 330, 100)], fade: 90, over: (3, 30, 1) },
];

/// How loud a note struck with 100 percent is, of 32767.
const LOUD: f64 = 7000.0;
/// Bits after the point.
const FINE: u32 = 28;

/// Sine and cosine of a small angle (up to 1; at 48 kHz that is 7.6 kHz).
fn sin_cos(w: f64) -> (f64, f64) {
    let (mut sin, mut cos, mut term) = (0.0, 0.0, 1.0);
    for k in 0..14 {
        let sign = if k & 2 == 0 { term } else { -term };
        if k & 1 == 0 {
            cos += sign;
        } else {
            sin += sign;
        }
        term *= w / (k + 1) as f64;
    }
    (sin, cos)
}

/// Add one fading sine to `out`.
fn strike(out: &mut [i32], rate: u32, hz: u32, fade_ms: u32, loud: f64) {
    let one = (1i64 << FINE) as f64;
    let (sin, cos) = sin_cos(core::f64::consts::TAU * hz as f64 / rate as f64);
    let keep = 1.0 - 1000.0 / (rate as f64 * fade_ms as f64);
    let (a, b) = ((2.0 * keep * cos * one) as i64, (keep * keep * one) as i64);
    // Samples with 8 more bits.
    let (mut before, mut now) = (0i64, (loud * 256.0 * keep * sin) as i64);
    // Struck within 4 ms, so it doesn't click, and gone in the last 10.
    let (up, down) = ((rate / 250) as i64, (rate / 100) as i64);
    let n = out.len() as i64;
    for (i, o) in out.iter_mut().enumerate() {
        let i = i as i64;
        let v = before * i.min(up) / up * (n - i).min(down) / down;
        *o += (v >> 8) as i32;
        (before, now) = (now, (a * now - b * before) >> FINE);
    }
}

impl Tune {
    /// Its samples, one channel.
    pub fn samples(&self, rate: u32) -> Vec<i16> {
        let last = self.notes.iter().map(|n| n.1).max().unwrap_or(0);
        let long = |ms: u32| (rate * ms / 1000) as usize;
        // After 4.5 times its fade 1 percent of a note is left.
        let mut sum = vec![0i32; long(last + self.fade * 9 / 2)];
        for &(hz, at, hard) in self.notes {
            let loud = LOUD * hard as f64 / 100.0;
            let (times, part, faster) = self.over;
            let out = &mut sum[long(at)..];
            strike(out, rate, hz, self.fade, loud);
            strike(out, rate, hz * times, self.fade / faster, loud * part as f64 / 100.0);
        }
        sum.into_iter().map(|v| v.clamp(i16::MIN as i32, i16::MAX as i32) as i16).collect()
    }
}
