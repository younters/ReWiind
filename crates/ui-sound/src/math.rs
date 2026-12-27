//! Sine, exponential and pseudo-random numbers from basic arithmetic only. The platform math
//! libraries round differently, and every platform must render the same samples.

use std::f64::consts::{FRAC_PI_2, LN_2, PI};

/// Sine and cosine of an angle in radians.
pub fn sin_cos(angle: f64) -> (f64, f64) {
    let quarter = (angle / FRAC_PI_2).round();
    let x = angle - quarter * FRAC_PI_2;
    let xx = x * x;
    let sin = x
        * (1.0
            - xx / 6.0
                * (1.0 - xx / 20.0 * (1.0 - xx / 42.0 * (1.0 - xx / 72.0 * (1.0 - xx / 110.0)))));
    let cos = 1.0
        - xx / 2.0 * (1.0 - xx / 12.0 * (1.0 - xx / 30.0 * (1.0 - xx / 56.0 * (1.0 - xx / 90.0))));
    match (quarter as i64).rem_euclid(4) {
        0 => (sin, cos),
        1 => (cos, -sin),
        2 => (-sin, -cos),
        _ => (-cos, sin),
    }
}

/// Two to the power `x`.
pub fn exp2(x: f64) -> f64 {
    let whole = x.round().clamp(-1000.0, 1000.0);
    let y = (x - whole) * LN_2;
    let mut sum = 1.0;
    for n in (1..=14).rev() {
        sum = 1.0 + sum * y / f64::from(n);
    }
    sum * f64::from_bits(((1023 + whole as i64) as u64) << 52)
}

/// The per-sample factor that decays to 1/e in `seconds`.
pub fn decay(seconds: f64) -> f64 {
    exp2(-1.0 / (LN_2 * seconds * f64::from(crate::RATE)))
}

/// The amplitude of a level in decibels.
pub fn db(level: f64) -> f32 {
    exp2(level * std::f64::consts::LOG2_10 / 20.0) as f32
}

/// The frequency of a MIDI key number.
pub fn hertz(key: f64) -> f64 {
    440.0 * exp2((key - 69.0) / 12.0)
}

/// Left and right gains for a position from -1 to 1, at constant power.
pub fn pan(at: f32) -> (f32, f32) {
    let (r, l) = sin_cos((f64::from(at) + 1.0) * PI / 4.0);
    (l as f32, r as f32)
}

/// A small xorshift generator.
#[derive(Clone)]
pub struct Rng(u32);

impl Rng {
    pub fn new(seed: u32) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9) | 1)
    }

    /// The next value, from -1 to 1.
    pub fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as i32 as f32 / 2_147_483_648.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_platform_functions() {
        for i in -4000..4000 {
            let x = f64::from(i) * 0.01;
            let (sin, cos) = sin_cos(x);
            assert!((sin - x.sin()).abs() < 1e-6, "{x}");
            assert!((cos - x.cos()).abs() < 1e-6, "{x}");
            assert!(
                (exp2(x * 0.5) / (x * 0.5).exp2() - 1.0).abs() < 1e-12,
                "{x}"
            );
        }
    }
}
