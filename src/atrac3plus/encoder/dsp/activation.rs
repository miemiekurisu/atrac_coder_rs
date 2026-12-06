//! Port of stereo_activation_r78.py: inter-channel difference score.
//!
//! The metric reproduces the native SSE accumulation lane by lane, then takes
//! the FYL2X equivalent of the difference ratio through [`super::transcendental`]
//! so the activation decision matches the reference at the bit level.

use super::analysis::{Bands, BAND_COUNT, BAND_SAMPLES};
use super::constants;
use super::ramp::energy;
use super::transcendental::scaled_log;
use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::error::{self, EncoderResult};

/// Channel, partner and difference energy for one subband pair.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct BandEnergies {
    pub left: f32,
    pub right: f32,
    pub difference: f32,
}

/// Energies, difference ratio and capped correlation score for one subband.
pub fn metric(left: &[f32], right: &[f32]) -> EncoderResult<(BandEnergies, f32, f32)> {
    if left.len() != BAND_SAMPLES || right.len() != BAND_SAMPLES {
        return Err(error::value("native 128-sample subband required"));
    }
    let left_energy = energy(left);
    let right_energy = energy(right);
    let mut difference = [0.0f32; BAND_SAMPLES];
    for index in 0..BAND_SAMPLES {
        difference[index] = f32r(f64::from(left[index]) - f64::from(right[index]));
    }
    let difference_energy = energy(&difference);
    let ratio = if (left_energy == 0.0 && right_energy == 0.0) || difference_energy == 0.0 {
        constants::small_ratio()
    } else if left_energy == 0.0 || right_energy == 0.0 {
        1.0
    } else {
        let larger = if right_energy > left_energy {
            right_energy
        } else {
            left_energy
        };
        f32r(f64::from(difference_energy) / f64::from(larger))
    };
    let measured = if ratio > 0.0 {
        -scaled_log(f64::from(ratio), constants::log_multiplier())?
    } else {
        -constants::log_zero()
    };
    let cap = constants::activation_cap();
    let capped = if measured < cap { measured } else { cap };
    Ok((
        BandEnergies {
            left: left_energy,
            right: right_energy,
            difference: difference_energy,
        },
        ratio,
        f32r(capped),
    ))
}

/// Whether a subband score survives the activation threshold.
pub fn active(score: f32) -> bool {
    f64::from(score) > constants::activation_threshold()
}

/// Per-band scores plus the bands at or above `first_band` that stay active.
pub fn activation_plan(
    bands: &[Bands; 2],
    first_band: usize,
) -> EncoderResult<([f32; BAND_COUNT], Vec<usize>)> {
    if first_band > BAND_COUNT {
        return Err(error::value("two-channel native 16-band geometry"));
    }
    let mut scores = [0.0f32; BAND_COUNT];
    for band in 0..BAND_COUNT {
        scores[band] = metric(&bands[0][band], &bands[1][band])?.2;
    }
    let selected: Vec<usize> = (first_band..BAND_COUNT)
        .filter(|band| active(scores[*band]))
        .collect();
    Ok((scores, selected))
}
