//! The SBC encoder: how sound travels to Bluetooth speakers and headphones, which all take
//! it. 48 kHz, eight bands, 16 blocks, stereo: a frame holds 128 samples of each side.
//!
//! Whole numbers only: the kernel has no floating point.
//! Its tests: `rustc --edition 2024 --test src/bluetooth/sbc.rs -o /tmp/sbc && /tmp/sbc`.

/// Samples of each side in a frame.
pub const FRAMES: usize = 128;
/// The longest frame: 250 is the largest bitpool there is.
pub const LONGEST: usize = 12 + (16 * 250 + 8) / 8;

const BANDS: usize = 8;
const BLOCKS: usize = 16;
/// Band samples carry this many bits after the point.
const FINE: u32 = 15;

/// The filter of the specification (its table "Proto_8_80"), times 10^11. Its second half
/// mirrors the first: `filter`.
const PROTO: [i64; 41] = [
    0, 15657540, 34325643, 55462020, 82391951, 113992507, 147640169, 178371725, //
    201182542, 210371989, 199454554, 161656283, 90215450, -17880536, -164973098, -349717454, //
    565949473, 802941163, 1045844430, 1274723350, 1465252630, 1590456030, 1622084710, 1531841060, //
    1293718060, 885757540, 292408442, -491578024, -1464040760, -2610987520, -3907513810, -5318730320, //
    6799894310, 8298475780, 9757539180, 11119668900, 12326454800, 13326441500, 14075350500, 14538984700, //
    14695506800,
];

/// The filter, with 30 bits after the point.
const fn filter() -> [i64; 80] {
    let mut c = [0; 80];
    let mut i = 0;
    while i < 80 {
        let v = if i <= 40 { PROTO[i] } else { PROTO[80 - i] };
        // The mirrored half has the other sign in every second stretch of 16.
        let v = if i > 40 && (i / 16) % 2 != (80 - i) / 16 % 2 { -v } else { v };
        c[i] = ((v as i128 * (1 << 30)) / 100_000_000_000) as i64;
        i += 1;
    }
    c
}
const FILTER: [i64; 80] = filter();

/// cos(n * pi / 16) for n = 0 to 8, with 30 bits after the point.
const COS: [i64; 9] = [1073741824, 1053110176, 992008094, 892783698, 759250125, 596538995, 410903207, 209476638, 0];

/// cos((band + 1/2) * (k - 4) * pi / 8).
const fn turns() -> [[i64; 16]; BANDS] {
    let mut m = [[0; 16]; BANDS];
    let mut band = 0;
    while band < BANDS {
        let mut k = 0;
        while k < 16 {
            let n = ((2 * band as i32 + 1) * (k as i32 - 4)).rem_euclid(32) as usize;
            let n = if n > 16 { 32 - n } else { n };
            m[band][k] = if n > 8 { -COS[16 - n] } else { COS[n] };
            k += 1;
        }
        band += 1;
    }
    m
}
const TURNS: [[i64; 16]; BANDS] = turns();

/// How the ear weighs the bands at 48 kHz.
const LOUD: [i32; BANDS] = [-4, 0, 0, 0, 0, 0, 1, 2];

pub struct Encoder {
    /// Bits for each block, both sides together: the quality.
    pool: usize,
    /// Both sides may share what they have in common.
    joint: bool,
    /// The newest 80 samples of each side, newest first.
    heard: [[i64; 80]; 2],
}

/// Bits for the samples of each band, from how loud the bands are.
fn share(loud: &[[u32; BANDS]; 2], pool: usize) -> [[usize; BANDS]; 2] {
    let mut need = [[0i32; BANDS]; 2];
    let mut top = 0;
    for (need, loud) in need.iter_mut().zip(loud) {
        for (b, (need, &l)) in need.iter_mut().zip(loud).enumerate() {
            let n = l as i32 - LOUD[b];
            *need = if l == 0 { -5 } else if n > 0 { n / 2 } else { n };
            top = top.max(*need);
        }
    }
    let (mut slice, mut used) = (top + 1, 0);
    loop {
        slice -= 1;
        let more: usize = need.iter().flatten().map(|&n| if n == slice + 1 { 2 } else { (n > slice + 1 && n < slice + 16) as usize }).sum();
        if used + more > pool {
            break;
        }
        used += more;
        if used == pool {
            slice -= 1;
            break;
        }
    }
    // The last look was one slice too deep: its bits don't fit.
    let bits_for = |n: i32| if n < slice + 2 { 0 } else { ((n - slice) as usize).min(16) };
    let mut bits = need.map(|side| side.map(bits_for));
    // What is left goes to the low bands first.
    for b in 0..BANDS {
        for s in 0..2 {
            if used >= pool {
                break;
            }
            if (2..16).contains(&bits[s][b]) {
                bits[s][b] += 1;
                used += 1;
            } else if need[s][b] == slice + 1 && pool > used + 1 {
                bits[s][b] = 2;
                used += 2;
            }
        }
    }
    for b in 0..BANDS {
        for s in 0..2 {
            if used < pool && bits[s][b] < 16 {
                bits[s][b] += 1;
                used += 1;
            }
        }
    }
    bits
}

/// Bits, most significant first.
struct Bits<'a> {
    out: &'a mut [u8],
    at: usize,
}

impl Bits<'_> {
    fn put(&mut self, v: u32, n: usize) {
        for i in (0..n).rev() {
            self.out[self.at / 8] |= ((v >> i & 1) as u8) << (7 - self.at % 8);
            self.at += 1;
        }
    }
}

/// The checksum of the header, over the first `n` bits of `d`.
fn crc(d: &[u8], n: usize) -> u8 {
    (0..n).fold(0x0F, |c: u8, i| {
        let bit = d[i / 8] >> (7 - i % 8) & 1;
        c << 1 ^ if c >> 7 != bit { 0x1D } else { 0 }
    })
}

impl Encoder {
    pub fn new(pool: usize, joint: bool) -> Encoder {
        Encoder { pool: pool.clamp(2, 250), joint, heard: [[0; 80]; 2] }
    }

    /// The length of every frame.
    pub fn size(&self) -> usize {
        12 + (BLOCKS * self.pool + if self.joint { BANDS } else { 0 }).div_ceil(8)
    }

    /// Encode the next [`FRAMES`] samples (left, right, left...) into `out`; its length.
    pub fn frame(&mut self, sound: &[i16; FRAMES * 2], out: &mut [u8]) -> usize {
        let mut band = [[[0i64; BANDS]; BLOCKS]; 2];
        for (side, (heard, band)) in self.heard.iter_mut().zip(&mut band).enumerate() {
            for (block, band) in band.iter_mut().enumerate() {
                heard.copy_within(0..72, 8);
                for i in 0..8 {
                    heard[7 - i] = sound[(block * 8 + i) * 2 + side] as i64;
                }
                let mut y = [0i64; 16];
                for (i, (x, c)) in heard.iter().zip(&FILTER).enumerate() {
                    y[i % 16] += x * c;
                }
                for (s, turn) in band.iter_mut().zip(&TURNS) {
                    let sum: i64 = y.iter().zip(turn).map(|(y, t)| (y >> (30 - FINE)) * t).sum();
                    *s = (sum + (1 << 29)) >> 30;
                }
            }
        }

        // How loud each band gets: below 2^(n + 1).
        let loudest = |b: usize, f: &dyn Fn(usize, usize) -> i64| {
            let top = (0..BLOCKS).map(|k| f(k, b).unsigned_abs()).max().unwrap_or(0) >> FINE;
            (64 - top.leading_zeros()).saturating_sub(1).min(15)
        };
        let mut loud = [[0u32; BANDS]; 2];
        let mut joined = [false; BANDS];
        for b in 0..BANDS {
            let (l, r) = (loudest(b, &|k, b| band[0][k][b]), loudest(b, &|k, b| band[1][k][b]));
            (loud[0][b], loud[1][b]) = (l, r);
            if !self.joint || b == BANDS - 1 {
                continue;
            }
            // What both sides share, and how they differ, if that takes fewer bits.
            let (m, d) = (loudest(b, &|k, b| (band[0][k][b] + band[1][k][b]) >> 1), loudest(b, &|k, b| (band[0][k][b] - band[1][k][b]) >> 1));
            if m + d < l + r {
                joined[b] = true;
                (loud[0][b], loud[1][b]) = (m, d);
                for k in 0..BLOCKS {
                    let (l, r) = (band[0][k][b], band[1][k][b]);
                    (band[0][k][b], band[1][k][b]) = ((l + r) >> 1, (l - r) >> 1);
                }
            }
        }
        let bits = share(&loud, self.pool);

        let size = self.size();
        let out = &mut out[..size];
        out.fill(0);
        out[0] = 0x9C;
        // 48 kHz, 16 blocks, stereo (joint or not), bits by loudness, 8 bands.
        out[1] = 3 << 6 | 3 << 4 | if self.joint { 3 } else { 2 } << 2 | 1;
        out[2] = self.pool as u8;
        let mut w = Bits { out, at: 32 };
        if self.joint {
            for j in joined {
                w.put(j as u32, 1);
            }
        }
        for l in loud.iter().flatten() {
            w.put(*l, 4);
        }
        // The checksum covers all of that but the first byte and itself.
        let n = w.at;
        let mut head = [0u8; 11];
        head[..2].copy_from_slice(&w.out[1..3]);
        head[2..n.div_ceil(8) - 2].copy_from_slice(&w.out[4..n.div_ceil(8)]);
        w.out[3] = crc(&head, n - 16);
        for k in 0..BLOCKS {
            for s in 0..2 {
                for b in 0..BANDS {
                    let n = bits[s][b];
                    if n == 0 {
                        continue;
                    }
                    let levels = (1i64 << n) - 1;
                    let (one, shift) = (1i64 << (FINE + loud[s][b] + 1), FINE + loud[s][b] + 2);
                    let q = ((band[s][k][b] + one) * levels) >> shift;
                    w.put(q.clamp(0, levels - 1) as u32, n);
                }
            }
        }
        size
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wave(n: usize) -> [i16; 2] {
        let t = n as f64 / 48_000.0 * core::f64::consts::TAU;
        [(t * 440.0).sin() * 12_000.0 + (t * 5000.0).sin() * 3_000.0, (t * 660.0).sin() * 15_000.0].map(|v| v as i16)
    }

    /// `SBC_OUT=x.sbc` keeps the frames, for another decoder (ffmpeg -i x.sbc x.wav).
    #[test]
    fn frames_have_their_size() {
        for (joint, pool, size) in [(true, 51, 115), (false, 53, 118), (true, 53, 119), (true, 2, 17)] {
            let mut e = Encoder::new(pool, joint);
            assert_eq!(e.size(), size);
            let mut all = Vec::new();
            for f in 0..1000 {
                let mut s = [0; FRAMES * 2];
                for (i, s) in s.chunks_exact_mut(2).enumerate() {
                    s.copy_from_slice(&wave(f * FRAMES + i));
                }
                let mut o = [0u8; LONGEST];
                let n = e.frame(&s, &mut o);
                assert_eq!((n, o[0], o[2] as usize), (size, 0x9C, pool));
                all.extend_from_slice(&o[..n]);
            }
            if let (Ok(p), 51) = (std::env::var("SBC_OUT"), pool) {
                std::fs::write(p, all).unwrap();
            }
        }
    }

    #[test]
    fn never_more_bits_than_there_are() {
        let mut x = 1u32;
        for pool in 2..=250 {
            let mut loud = [[0; BANDS]; 2];
            for l in loud.iter_mut().flatten() {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                *l = x >> 16 & 15;
            }
            let bits = share(&loud, pool);
            assert!(bits.iter().flatten().sum::<usize>() <= pool);
            assert!(bits.iter().flatten().all(|&b| b <= 16));
        }
    }

    #[test]
    fn loudest_sound_stays_inside() {
        let mut e = Encoder::new(53, true);
        let mut o = [0u8; LONGEST];
        for v in [i16::MIN, i16::MAX, 0] {
            e.frame(&[v; FRAMES * 2], &mut o);
        }
        let mut s = [i16::MAX; FRAMES * 2];
        s.iter_mut().step_by(3).for_each(|s| *s = i16::MIN);
        e.frame(&s, &mut o);
    }
}
