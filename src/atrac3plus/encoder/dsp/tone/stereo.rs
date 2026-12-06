//! Port of native_tone_stereo.py (observed 0x284ff0 SIMD correlation and
//! 0x2883c0..0x288425 flags).
//!
//! The score is the difference energy against the louder channel pushed through
//! the same x87 scaled logarithm the gain path uses, expressed in decibels and
//! capped at 60.  A perfectly correlated pair therefore scores -0.0 rather than
//! +0.0, which the golden keeps as the sign bit, so the cap has to be the
//! reference min() and not a clamp that would erase the sign.

use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::dsp::constants::db_scale;
use crate::atrac3plus::encoder::dsp::transcendental::scaled_log;
use crate::atrac3plus::encoder::error::{self, EncoderResult};

use super::accept::residual_energy;
use super::front::validate_bands;
use super::{ToneBands, BAND_COUNT, BAND_SAMPLES};

/// Shared / mid-side band score: left, right and difference energy, the
/// difference ratio and the decibel score.
#[derive(Clone, Copy, Debug)]
pub struct StereoScore {
    /// Energy of the left window.
    pub left: f32,
    /// Energy of the right window.
    pub right: f32,
    /// Energy of the sample wise difference.
    pub difference: f32,
    /// Difference energy against the louder channel.
    pub ratio: f32,
    /// Logarithmic score in decibels, capped at 60.
    pub score: f32,
}

/// 0x284ff0: correlate one band across the two channels.
pub fn stereo_score(left: &[f32], right: &[f32]) -> EncoderResult<StereoScore> {
    if left.len() != BAND_SAMPLES || right.len() != BAND_SAMPLES {
        return Err(error::value("256 samples required"));
    }
    let left_energy = residual_energy(left)?;
    let right_energy = residual_energy(right)?;
    let difference: Vec<f32> = left
        .iter()
        .zip(right)
        .map(|(a, b)| f32r(f64::from(*a) - f64::from(*b)))
        .collect();
    let difference_energy = residual_energy(&difference)?;
    let ratio = if (left_energy == 0.0 && right_energy == 0.0) || difference_energy == 0.0 {
        f32r(0.001)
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
    let scaled = scaled_log(f64::from(ratio), db_scale())?;
    let negated = -scaled;
    Ok(StereoScore {
        left: left_energy,
        right: right_energy,
        difference: difference_energy,
        ratio,
        score: f32r(if negated < 60.0 { negated } else { 60.0 }),
    })
}

/// 0x2883c0..0x288425: shared band and invert flags, band by band.
///
/// A strongly shared band keeps the previous invert history, an anti-phase band
/// forces the inversion, and everything in between leaves both flags at zero.
/// Scores inside the +-11..20 dB dead zone therefore clear the history rather
/// than carrying it forward.
pub fn stereo_flags(
    bands: &ToneBands,
    prior_invert: &[i64],
) -> EncoderResult<([i64; BAND_COUNT], [i64; BAND_COUNT], Vec<StereoScore>)> {
    validate_bands(bands)?;
    if prior_invert.len() != BAND_COUNT
        || prior_invert.iter().any(|value| *value != 0 && *value != 1)
    {
        return Err(error::value("16 prior flags required"));
    }
    let mut scores = Vec::with_capacity(BAND_COUNT);
    let mut shared = [0i64; BAND_COUNT];
    let mut invert = [0i64; BAND_COUNT];
    for band in 0..BAND_COUNT {
        let score = stereo_score(&bands[0][band], &bands[1][band])?;
        let previous = prior_invert[band];
        let score_value = f64::from(score.score);
        if score_value >= 20.0 {
            shared[band] = 1;
            invert[band] = previous;
        } else if score_value <= -11.0 {
            shared[band] = 1;
            invert[band] = 1;
        }
        scores.push(score);
    }
    Ok((shared, invert, scores))
}
