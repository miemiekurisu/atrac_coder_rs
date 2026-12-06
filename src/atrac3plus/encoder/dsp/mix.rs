//! ATRAC3plus encoder stereo cross-mix, 1:1 with the frozen R179 reference
//! module native_stereo_mix.py (native 26fba2..26ff05 SIMD crossmix).
//!
//! The target and the ramp increment normally come from native_mix_decision;
//! this leaf only applies them.

use crate::atrac3plus::common::f32r;

/// Samples whose weight follows the linear ramp instead of the target.
pub const RAMP_SAMPLES: usize = 64;

/// Apply one cross-mix decision to a band pair.  zip() truncation is kept, so
/// the output length is the shorter input.
pub fn crossmix(
    left: &[f32],
    right: &[f32],
    old: f32,
    step: f32,
    target: f32,
) -> (Vec<f32>, Vec<f32>) {
    let count = left.len().min(right.len());
    let mut mixed_left = Vec::with_capacity(count);
    let mut mixed_right = Vec::with_capacity(count);
    for index in 0..count {
        let weight = if index < RAMP_SAMPLES {
            f32r(f64::from(old) + (index as f64) * f64::from(step))
        } else {
            target
        };
        let inverse = f32r(1.0 - f64::from(weight));
        let a = f64::from(left[index]);
        let b = f64::from(right[index]);
        let straight_left = f32r(a * f64::from(inverse));
        let crossed_left = f32r(b * f64::from(weight));
        mixed_left.push(f32r(f64::from(straight_left) + f64::from(crossed_left)));
        let straight_right = f32r(b * f64::from(inverse));
        let crossed_right = f32r(a * f64::from(weight));
        mixed_right.push(f32r(f64::from(straight_right) + f64::from(crossed_right)));
    }
    (mixed_left, mixed_right)
}
