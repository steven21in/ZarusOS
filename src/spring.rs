//! Springs for animations: a value pulled towards a target as if by a spring, with
//! friction, the way Android's SpringAnimation moves things (androidx.dynamicanimation
//! SpringForce, Apache License 2.0; see NOTICE). Unlike a fixed-length eased
//! animation, a spring keeps its speed when the target changes or a finger lets go,
//! so a window caught halfway or flicked away moves on naturally from where it is.
//!
//! The settings mean what Android's mean: `stiffness` (how hard the spring pulls,
//! per second squared) and `damping` (1 = arrives without overshooting, below 1 =
//! a little bounce). The motion is worked out in 1 ms steps (semi-implicit Euler), so
//! no exp/sin/cos are needed (the kernel's floats are done in software).

/// Android's ready-made settings.
pub const STIFFNESS_HIGH: f32 = 10_000.0;
pub const STIFFNESS_MEDIUM: f32 = 1_500.0;
pub const STIFFNESS_LOW: f32 = 200.0;
pub const DAMPING_NO_BOUNCE: f32 = 1.0;
pub const DAMPING_LOW_BOUNCE: f32 = 0.75;
pub const DAMPING_MEDIUM_BOUNCE: f32 = 0.5;

#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub pos: f32,
    /// Units per second.
    pub vel: f32,
    pub target: f32,
    stiffness: f32,
    /// Friction per unit of speed: 2 * damping * sqrt(stiffness).
    friction: f32,
    /// Close enough to rest: within this of the target, slower than 10x it a second.
    near: f32,
}

fn sqrt(v: f32) -> f32 {
    if v <= 0.0 {
        return 0.0;
    }
    let mut x = if v > 1.0 { v / 2.0 } else { 1.0 };
    for _ in 0..20 {
        x = 0.5 * (x + v / x);
    }
    x
}

impl Spring {
    /// A spring at `pos` moving at `vel` (units/s) towards `target`. `near`: how
    /// close counts as there (half a pixel for positions, 0.002 for 0..1 amounts).
    pub fn new(pos: f32, vel: f32, target: f32, stiffness: f32, damping: f32, near: f32) -> Spring {
        Spring { pos, vel, target, stiffness, friction: 2.0 * damping * sqrt(stiffness), near: near.max(1e-6) }
    }

    /// Move on by `ms` milliseconds.
    pub fn step(&mut self, ms: u64) {
        // A long stall (a slow frame) is cut short rather than leaping far past.
        for _ in 0..ms.min(100) {
            let a = -self.stiffness * (self.pos - self.target) - self.friction * self.vel;
            self.vel += a * 0.001;
            self.pos += self.vel * 0.001;
        }
        if self.settled() {
            (self.pos, self.vel) = (self.target, 0.0);
        }
    }

    /// At rest on the target.
    pub fn settled(&self) -> bool {
        let d = self.pos - self.target;
        d.abs() <= self.near && self.vel.abs() <= self.near * 10.0
    }

    /// How long until it settles from here (ms, at most `cap`): for pacing.
    pub fn settle_ms(&self, cap: u64) -> u64 {
        let mut s = *self;
        let mut ms = 0;
        while !s.settled() && ms < cap {
            s.step(4);
            ms += 4;
        }
        ms
    }
}

/// Stiffness that brings a no-bounce spring from rest to (about) its target in `ms`
/// milliseconds: the window animations keep the length they had before.
pub fn stiffness_for(ms: u64) -> f32 {
    // A critically damped spring is within 0.2% after about 8.4 / sqrt(k) seconds.
    let t = (ms.max(30) as f32) / 1000.0;
    let w = 8.4 / t;
    w * w
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reaches_target_without_bounce() {
        let mut s = Spring::new(0.0, 0.0, 100.0, STIFFNESS_MEDIUM, DAMPING_NO_BOUNCE, 0.5);
        let mut max = 0.0f32;
        for _ in 0..200 {
            s.step(16);
            max = max.max(s.pos);
        }
        assert!(s.settled() && s.pos == 100.0);
        assert!(max <= 100.0 + 0.5, "overshot to {max}");
    }

    #[test]
    fn bouncy_overshoots_then_settles() {
        let mut s = Spring::new(0.0, 0.0, 100.0, STIFFNESS_MEDIUM, DAMPING_MEDIUM_BOUNCE, 0.5);
        let mut max = 0.0f32;
        for _ in 0..300 {
            s.step(16);
            max = max.max(s.pos);
        }
        assert!(max > 110.0, "no bounce ({max})");
        assert!(s.settled());
    }

    #[test]
    fn keeps_speed_when_caught() {
        // Moving fast away from the target: it carries on a little before turning.
        let mut s = Spring::new(0.0, -2000.0, 100.0, STIFFNESS_MEDIUM, DAMPING_NO_BOUNCE, 0.5);
        s.step(16);
        assert!(s.pos < 0.0);
        while !s.settled() {
            s.step(16);
        }
        assert_eq!(s.pos, 100.0);
    }

    #[test]
    fn stiffness_matches_length() {
        for ms in [150u64, 250, 400] {
            let s = Spring::new(0.0, 0.0, 1.0, stiffness_for(ms), DAMPING_NO_BOUNCE, 0.002);
            let took = s.settle_ms(5000);
            assert!(took as f32 > ms as f32 * 0.7 && (took as f32) < ms as f32 * 1.4, "{ms} ms -> {took}");
        }
    }
}
