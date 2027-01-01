//! Float maths that Rust's core doesn't have: exp, sine, cosine, square root. The kernel is
//! built for UEFI, whose Rust target does floats in software, so this is for drawing and
//! small sums; apps/faceid shares the file.

/// e^x (about 1e-7 relative error over the range the models need).
pub fn exp(x: f32) -> f32 {
    let x = x.clamp(-87.0, 88.0);
    let t = x * core::f32::consts::LOG2_E;
    let n = if t >= 0.0 { t as i32 } else { t as i32 - 1 };
    let f = (t - n as f32) * core::f32::consts::LN_2; // 0 <= f < ln 2
    // Taylor to the 7th power on [0, ln 2).
    let mut p = 1.0 / 5040.0;
    for c in [1.0 / 720.0, 1.0 / 120.0, 1.0 / 24.0, 1.0 / 6.0, 0.5, 1.0, 1.0] {
        p = p * f + c;
    }
    p * f32::from_bits(((n + 127) as u32) << 23)
}

pub fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + exp(-x))
}

/// Sine (Taylor series after folding into -pi..pi; plenty for drawing).
pub fn sin(a: f32) -> f32 {
    let pi = core::f32::consts::PI;
    let mut x = a % (2.0 * pi);
    if x > pi {
        x -= 2.0 * pi;
    } else if x < -pi {
        x += 2.0 * pi;
    }
    let x2 = x * x;
    x * (1.0 - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0 * (1.0 - x2 / 72.0 * (1.0 - x2 / 110.0)))))
}

pub fn cos(a: f32) -> f32 {
    sin(a + core::f32::consts::FRAC_PI_2)
}

/// Square root (Newton steps from a bit-trick guess; exact to the last bit or two).
pub fn sqrt(x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    let mut y = f32::from_bits((x.to_bits() >> 1) + 0x1FC0_0000);
    for _ in 0..4 {
        y = 0.5 * (y + x / y);
    }
    y
}
