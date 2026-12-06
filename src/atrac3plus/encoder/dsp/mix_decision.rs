//! Port of native_mix_decision_r51.py: crossmix weight decision.
//!
//! Same lane-split absolute-sum accumulation as the native SIMD block, with the
//! arctangent branch delegating to [`super::transcendental::atan_term`].

use super::analysis::BAND_SAMPLES;
use super::constants;
use super::transcendental::atan_term;
use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::error::{self, EncoderResult};

/// Blend modes with a packed weight row.
pub const MODE_COUNT: usize = 19;

/// Which branch produced a blend target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Branch {
    /// Channels diverge too much, or everything is silent.
    Zero,
    /// Channels are near-identical, blend by the full table weight.
    Maximum,
    /// Blend target interpolated by the arctangent curve.
    Atan,
}

impl Branch {
    /// Reference branch code.
    pub fn code(&self) -> u8 {
        match self {
            Branch::Zero => 0,
            Branch::Maximum => 1,
            Branch::Atan => 2,
        }
    }
}

/// Lane-split sums behind a blend decision.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct MixStatistics {
    pub left: f32,
    pub right: f32,
    pub difference: f32,
    pub ratio: f32,
}

/// Resolved blend target plus the per-sample ramp step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MixDecision {
    pub target: f32,
    pub step: f32,
    pub statistics: MixStatistics,
    pub branch: Branch,
}

/// Four-lane absolute sum, summed in the native pair order.
pub fn absolute_sum(samples: &[f32]) -> f32 {
    let mut lanes = [0.0f32; 4];
    for (index, sample) in samples.iter().enumerate() {
        let lane = index % 4;
        lanes[lane] = f32r(f64::from(lanes[lane]) + f64::from(sample.abs()));
    }
    let low = f32r(f64::from(lanes[0]) + f64::from(lanes[1]));
    let high = f32r(f64::from(lanes[2]) + f64::from(lanes[3]));
    f32r(f64::from(low) + f64::from(high))
}

/// Blend target, ramp step and statistics for one subband pair.
pub fn mix_decision(
    left: &[f32],
    right: &[f32],
    previous: f32,
    mode: usize,
    band: usize,
) -> EncoderResult<MixDecision> {
    if left.len() != BAND_SAMPLES
        || right.len() != BAND_SAMPLES
        || band >= super::analysis::BAND_COUNT
        || mode >= MODE_COUNT
    {
        return Err(error::value("unsupported native mix input"));
    }
    let left_sum = absolute_sum(left);
    let right_sum = absolute_sum(right);
    let mut difference = [0.0f32; BAND_SAMPLES];
    for index in 0..BAND_SAMPLES {
        difference[index] = f32r(f64::from(left[index]) - f64::from(right[index]));
    }
    let difference_sum = absolute_sum(&difference);
    let denominator = f64::from(left_sum) + f64::from(right_sum);
    let ratio = if denominator != 0.0 {
        f32r(f64::from(difference_sum) / denominator)
    } else {
        0.0
    };
    let weight = constants::mix_weight(mode, band);
    let half = constants::mix_constant(constants::ADDRESS_HALF);
    let rate = constants::mix_constant(constants::ADDRESS_RATE);
    let ratio_value = f64::from(ratio);
    let silent = left_sum == 0.0 && right_sum == 0.0 && difference_sum == 0.0;
    let (target, branch) =
        if silent || ratio_value > constants::mix_constant(constants::ADDRESS_LIMIT) {
            (0.0, Branch::Zero)
        } else if ratio_value < constants::mix_constant(constants::ADDRESS_FLOOR) {
            (weight * half, Branch::Maximum)
        } else {
            let base = weight * constants::mix_constant(constants::ADDRESS_BASE);
            let argument = ratio_value * constants::mix_constant(constants::ADDRESS_SCALE)
                - constants::mix_constant(constants::ADDRESS_OFFSET);
            let correction = atan_term(
                base,
                constants::mix_constant(constants::ADDRESS_ATAN),
                argument,
            );
            let computed = if computed_gt_zero(base - correction) {
                base - correction
            } else {
                0.0
            };
            let ceiling = f64::from(f32r(weight * half));
            (
                if computed < ceiling {
                    computed
                } else {
                    ceiling
                },
                Branch::Atan,
            )
        };
    let step = f32r((target - f64::from(previous)) * rate);
    Ok(MixDecision {
        target: f32r(target),
        step,
        statistics: MixStatistics {
            left: left_sum,
            right: right_sum,
            difference: difference_sum,
            ratio,
        },
        branch,
    })
}

/// Python max(0.0, value) tie behaviour.
fn computed_gt_zero(value: f64) -> bool {
    value > 0.0
}
