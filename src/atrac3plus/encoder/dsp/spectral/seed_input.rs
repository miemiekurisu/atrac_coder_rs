//! Port of native_seed_spectral_input.py: native 273a30 normal stereo SIMD
//! path.  Difference peak and scale factors plus the quantizer multipliers a
//! seed allocation needs.
//!
//! Semantics reproduced verbatim:
//!
//! * the unit count guard runs before anything else and carries its own
//!   message, distinct from the `invalid unit count` the SF analysis raises for
//!   a spectrum that is too short for the count;
//! * the difference row is the elementwise `f32(a - b)` over the shorter of the
//!   two channels, and its analysis runs before the two channel analyses;
//! * both channel analyses are complete before any multiplier is built, because
//!   the reference materialises the generator before zipping it;
//! * a multiplier is truncated at `min(len(peaks), len(levels))`, matching the
//!   reference `zip`, and narrows once on the divide.

use super::sf;
use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::error::{value, EncoderResult};

/// Highest unit count the seed stage accepts.
pub const MAX_UNITS: i64 = 32;

/// Everything the seed stage derives from one spectral frame pair.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SeedInput {
    /// `diff_peaks`: per unit peak of the mid/side difference row.
    pub diff_peaks: Vec<f32>,
    /// `diff_sf`: scale factor indexes of the difference row.
    pub diff_sf: Vec<i64>,
    /// `peaks`: per unit peak of each channel row.
    pub peaks: [Vec<f32>; 2],
    /// `sfs`: scale factor indexes of each channel row.
    pub scale_factors: [Vec<i64>; 2],
    /// `multipliers`: peak divided by its scale magnitude.
    pub multipliers: [Vec<f32>; 2],
    /// `norm`: normalized and top level saturated rows.
    pub normalized: [Vec<f32>; 2],
}

/// `seed_spectral_input`: spectral rows to the seed stage input bundle.
///
/// The reference rejects an operand that is not a pair; the array parameter
/// makes that shape unrepresentable here, so only the unit count guard remains.
pub fn seed_spectral_input(raw: [&[f32]; 2], count: i64) -> EncoderResult<SeedInput> {
    if count < 0 || count > MAX_UNITS {
        return Err(value("stereo spectral input required"));
    }
    let shared = raw[0].len().min(raw[1].len());
    let delta: Vec<f32> = raw[0][..shared]
        .iter()
        .zip(raw[1][..shared].iter())
        .map(|(left, right)| f32r(f64::from(*left) - f64::from(*right)))
        .collect();
    let (diff_peaks, diff_sf) = sf::analyze_sf(&delta, count)?;
    let mut peaks = [Vec::new(), Vec::new()];
    let mut scale_factors = [Vec::new(), Vec::new()];
    for row in 0..2 {
        let (row_peaks, row_levels) = sf::analyze_sf(raw[row], count)?;
        peaks[row] = row_peaks;
        scale_factors[row] = row_levels;
    }
    let mut multipliers = [Vec::new(), Vec::new()];
    for row in 0..2 {
        let levels = &scale_factors[row];
        let window = peaks[row].len().min(levels.len());
        let mut row_multipliers = Vec::with_capacity(window);
        for slot in 0..window {
            let magnitude = f64::from(sf::scale(scale_factors[row][slot] as usize));
            row_multipliers.push(f32r(f64::from(peaks[row][slot]) / magnitude));
        }
        multipliers[row] = row_multipliers;
    }
    let mut normalized = [Vec::new(), Vec::new()];
    for row in 0..2 {
        let levels = &scale_factors[row];
        let scaled = sf::normalize(raw[row], levels)?;
        normalized[row] = sf::clip_top_sf(&scaled, levels)?;
    }
    Ok(SeedInput {
        diff_peaks,
        diff_sf,
        peaks,
        scale_factors,
        multipliers,
        normalized,
    })
}
