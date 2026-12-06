//! ATRAC3plus encoder band energy, stereo gain split and gain ramp, 1:1 with
//! the frozen R179 reference module native_stereo_ramp.py (native
//! 272540/272790 and 29daf0/29db60/29f2bd SIMD path).
//!
//! Band activation stays an upstream decision in the reference; this leaf only
//! measures and shapes what it is handed.

use crate::atrac3plus::common::f32r;

/// Four-lane sum of squares, the order the SIMD accumulators use.
pub fn energy(x: &[f32]) -> f32 {
    let mut lanes = [0f32; 4];
    for (index, value) in x.iter().enumerate() {
        let square = f32r(f64::from(*value) * f64::from(*value));
        let lane = index % 4;
        lanes[lane] = f32r(f64::from(lanes[lane]) + f64::from(square));
    }
    let low = f32r(f64::from(lanes[0]) + f64::from(lanes[1]));
    let high = f32r(f64::from(lanes[2]) + f64::from(lanes[3]));
    f32r(f64::from(low) + f64::from(high))
}

/// Mid band plus the two side gains; a silent mid band yields one half.
pub fn stereo_gain(left: &[f32], right: &[f32]) -> (Vec<f32>, [f32; 2]) {
    let count = left.len().min(right.len());
    let mut summed = Vec::with_capacity(count);
    for index in 0..count {
        summed.push(f32r(f64::from(left[index]) + f64::from(right[index])));
    }
    let total = energy(&summed);
    let mut ends = [0.5f32; 2];
    if total > 0.0 {
        for (slot, source) in [left, right].into_iter().enumerate() {
            let ratio = f64::from(energy(source)) / f64::from(total);
            ends[slot] = f32r(ratio.sqrt());
        }
    }
    (summed, ends)
}

/// Linear gain ramp over the first n samples, n chosen from the start/end
/// ratio exactly as the reference selects its SIMD tail length.
pub fn ramp(x: &[f32], start: f32, end: f32) -> Vec<f32> {
    let first = f64::from(start);
    let last = f64::from(end);
    let steps = if first <= 0.0 || last <= 0.0 {
        8usize
    } else {
        let ratio = first.max(last) / first.min(last);
        if ratio > 16.0 {
            8
        } else if ratio > 8.0 {
            16
        } else if ratio > 4.0 {
            32
        } else {
            64
        }
    };
    let step = f32r((last - first) / steps as f64);
    x.iter()
        .enumerate()
        .map(|(index, value)| {
            let gain = if index < steps {
                f32r(first + (index as f64) * f64::from(step))
            } else {
                end
            };
            f32r(f64::from(*value) * f64::from(gain))
        })
        .collect()
}
