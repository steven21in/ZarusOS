//! The last step of the mixer: keeps the sum of everything that plays inside what the sound
//! chip can take, also when the volume booster makes it up to four times as large.
//!
//! What is too loud is turned down, not cut off: the sound waits here for one block (5 ms),
//! so the gain can go down smoothly before a loud moment comes, and it comes back up slowly
//! after it. With the booster at work the tops of the waves are rounded a little as well,
//! which makes music that is loud already sound louder still.
//!
//! Whole numbers only: the kernel has no floating point.

/// Frames in a block: 5 ms.
pub const BLOCK: usize = 240;
/// Samples come with this many extra bits.
pub const FINE: u32 = 8;
/// A gain of 1.
pub const UNIT: i32 = 1 << 16;
/// The largest gain the booster asks for.
pub const MOST: i32 = 4 * UNIT;

/// The largest value that goes to the chip.
const TOP: i64 = (i16::MAX as i64) << FINE;
/// The gain is worked out for a quarter of a block at a time.
const PARTS: usize = 4;
const PART: usize = BLOCK / PARTS;
/// The gain goes this part of the way back up in each of them: most of it within 60 ms.
const RELEASE: i32 = 48;
/// How far above the top a wave may come at full boost before it is turned down (the
/// rounding brings it back under the top), less 1.
const ROUND: i64 = (UNIT as i64) * 2 / 5;

pub struct Limiter {
    /// The block that waits, with the volume's gain in it.
    held: [[i64; 2]; BLOCK],
    /// The most gain each quarter of it can take.
    need: [i32; PARTS],
    /// How much its waves are rounded, at its start and its end (`bend`).
    bends: (i64, i64),
    gain: i32,
}

/// The room above the top (`UNIT`: none) for a volume gain, and the bend that goes with it:
/// a wave of height `room` comes out just at the top.
fn rounding(gain: i32) -> (i64, i64) {
    let over = (gain.clamp(UNIT, MOST) - UNIT) as i64;
    let more = ROUND * over / (MOST - UNIT) as i64;
    let room = UNIT as i64 + more;
    // more / room^3
    (room, (((more << 32) / room << 16) / room) / room)
}

impl Limiter {
    pub const fn new() -> Limiter {
        Limiter { held: [[0; 2]; BLOCK], need: [UNIT; PARTS], bends: (0, 0), gain: UNIT }
    }

    /// Take the next block, whose volume goes from gain `from` to `to`, and give the one before it.
    pub fn run(&mut self, sum: &[[i32; 2]; BLOCK], from: i32, to: i32, out: &mut [i16; BLOCK * 2]) {
        let ((room_a, bend_a), (room_b, bend_b)) = (rounding(from), rounding(to));
        let most = TOP * room_a.min(room_b) / UNIT as i64;
        let mut next = [[0i64; 2]; BLOCK];
        let mut need = [UNIT; PARTS];
        for (p, need) in need.iter_mut().enumerate() {
            let mut peak = 0;
            for i in p * PART..(p + 1) * PART {
                let g = (from + (to - from) * i as i32 / BLOCK as i32) as i64;
                for (n, &s) in next[i].iter_mut().zip(&sum[i]) {
                    *n = (s as i64 * g) >> 16;
                    peak = peak.max(n.abs());
                }
            }
            if peak > most {
                *need = (most * UNIT as i64 / peak) as i32;
            }
        }
        for p in 0..PARTS {
            let start = self.gain;
            let mut end = start + (UNIT - start + RELEASE - 1) / RELEASE;
            // Down in a straight line to what each of the next four quarters needs.
            for ahead in 1..=PARTS {
                let k = p + ahead;
                let need = if k < PARTS { self.need[k] } else { need[k - PARTS] };
                if need < end {
                    end = end.min(start + (need - start) / ahead as i32);
                }
            }
            end = end.min(self.need[p]);
            for i in 0..PART {
                let g = (start + (end - start) * i as i32 / PART as i32) as i64;
                let at = p * PART + i;
                let bend = self.bends.0 + (self.bends.1 - self.bends.0) * at as i64 / BLOCK as i64;
                for (k, &s) in self.held[at].iter().enumerate() {
                    let mut x = (s * g) >> 16;
                    if bend != 0 {
                        // x - bend * x^3, with the top as 1.
                        let square = (x * x) >> (15 + FINE);
                        let cube = (square * x) >> (15 + FINE);
                        x -= (cube * bend) >> 16;
                    }
                    let x = (x + (1 << (FINE - 1))) >> FINE;
                    out[at * 2 + k] = x.clamp(i16::MIN as i64, i16::MAX as i64) as i16;
                }
            }
            self.gain = end;
        }
        (self.held, self.need, self.bends) = (next, need, (bend_a, bend_b));
    }
}

// Run with: rustc --edition 2024 --test src/limiter.rs -o /tmp/limiter && /tmp/limiter
#[cfg(test)]
mod tests {
    use super::*;

    /// `sound` (sample at a frame, both sides) through the limiter, without its delay.
    fn play(frames: usize, gain: impl Fn(usize) -> i32, sound: impl Fn(usize) -> f64) -> Vec<f64> {
        let mut l = Limiter::new();
        let mut all = vec![];
        for b in 0..=frames / BLOCK {
            let mut sum = [[0; 2]; BLOCK];
            for (i, s) in sum.iter_mut().enumerate() {
                let v = (sound(b * BLOCK + i) * 32767.0 * 256.0) as i32;
                *s = [v, -v / 2];
            }
            let mut out = [0; BLOCK * 2];
            l.run(&sum, gain(b), gain(b + 1), &mut out);
            all.extend(out.chunks(2).map(|o| o[0] as f64));
        }
        all.split_off(BLOCK)
    }

    fn wave(hz: f64, high: f64) -> impl Fn(usize) -> f64 {
        move |i| (i as f64 * hz * std::f64::consts::TAU / 48000.0).sin() * high
    }

    /// How strong `hz` is in `x`.
    fn strength(x: &[f64], hz: f64) -> f64 {
        let (mut a, mut b) = (0.0, 0.0);
        for (i, v) in x.iter().enumerate() {
            let (s, c) = (i as f64 * hz * std::f64::consts::TAU / 48000.0).sin_cos();
            (a, b) = (a + v * s, b + v * c);
        }
        2.0 * a.hypot(b) / x.len() as f64
    }

    fn peak(x: &[f64]) -> f64 {
        x.iter().fold(0.0, |a, v| a.max(v.abs()))
    }

    #[test]
    fn up_to_the_top_nothing_changes() {
        for (gain, high) in [(UNIT, 1.0), (UNIT / 4, 1.0), (UNIT, 0.01)] {
            let s = wave(440.0, high);
            let got = play(9600, |_| gain, &s);
            for (i, v) in got.iter().enumerate() {
                assert!((v - s(i) * 32767.0 * gain as f64 / UNIT as f64).abs() <= 1.0, "{i}: {v}");
            }
        }
    }

    #[test]
    fn quiet_sound_gets_four_times_as_large() {
        let got = play(48000, |_| MOST, wave(440.0, 0.1));
        let s = strength(&got, 440.0) / 32767.0;
        assert!((0.39..0.401).contains(&s), "{s}");
    }

    #[test]
    fn loud_sound_stays_under_the_top_and_clean() {
        for hz in [100.0, 440.0, 1000.0, 5000.0] {
            let got = play(48000, |_| MOST, wave(hz, 1.0));
            let x = &got[24000..];
            assert!(peak(x) <= 32768.0 && peak(x) > 32000.0, "{hz}: {}", peak(x));
            // Rounding makes the third harmonic; cutting off would make many more.
            let (one, three, five) = (strength(x, hz), strength(x, 3.0 * hz), strength(x, 5.0 * hz));
            assert!(one > 32767.0 * 1.05 && three < one * 0.11 && five < one * 0.01, "{hz}: {one} {three} {five}");
        }
    }

    #[test]
    fn several_sounds_at_full_volume_without_the_booster_are_turned_down_not_cut_off() {
        let (a, b) = (wave(500.0, 1.0), wave(700.0, 1.0));
        let got = play(48000, |_| UNIT, |i| a(i) + b(i));
        let x = &got[24000..];
        assert!(peak(x) <= 32768.0);
        let (one, other) = (strength(x, 500.0), strength(x, 900.0));
        assert!(one > 15000.0 && other < one * 0.03, "{one} {other}");
    }

    #[test]
    fn a_sudden_loud_moment_and_a_moving_slider_make_no_click() {
        // Quiet, then full, and the volume from 100% to 200% on the way.
        let s = wave(300.0, 1.0);
        let got = play(48000, |b| (UNIT + (b as i32 - 100).clamp(0, 12) * UNIT / 4).min(MOST), |i| if i < 9600 { s(i) * 0.05 } else { s(i) });
        // The steepest step of a 300 Hz wave at the top, and a little more for the rounding.
        let steep = 32767.0 * 300.0 * std::f64::consts::TAU / 48000.0;
        let jump = got.windows(2).fold(0.0f64, |a, w| a.max((w[1] - w[0]).abs()));
        assert!(jump < steep * 1.6, "{jump} against {steep}");
    }
}
