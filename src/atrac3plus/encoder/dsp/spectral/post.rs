//! Port of native_spectral_post.py: native 277eb0 hysteretic band swap plus the
//! 272f69/273038/2731e9/27322f/2732ab secondary row build that feeds the bit
//! allocation backend.
//!
//! `post_constants.bin` holds exactly the five binary32 thresholds, so the blob
//! stays a baked constant read through [`super::constant`] and no geometry comes
//! out of it.
//!
//! Semantics reproduced verbatim:
//!
//! * the swap test is an x87 double precision product compare with no
//!   intermediate binary32 rounding, and a negative correlation clears the
//!   decision through the `score >= CORR_MIN` conjunct;
//! * the swap history is a fixed 16 slot tuple, and band 16 of a longer detail
//!   list raises the tuple `IndexError` before the new history is assigned, so a
//!   failed frame leaves the previous history in place; the pad is
//!   `(0,) * (16 - n)`, which is empty once `n` exceeds 16 and lets the history
//!   grow;
//! * the geometry override replaces the unit and band counts but not the codec
//! * configuration the scale and cut rules key off;
//! * a row is padded to 2048 samples with `[0.0] * (2048 - nb * 128)`, a
//!   negative count producing no pad at all;
//! * the low rate scale applies to every main cell and only to the first 256
//!   secondary cells; the tonal scale needs a configuration at or above 13 and a
//!   history flag that is neither clear nor fully set;
//! * the narrow window cut uses slice assignment semantics, so a row shorter
//!   than the cut point grows by the pad instead of staying put;
//! * the band swap copies both slices out of the rows before writing either, and
//!   assigns through clamped slice ranges, which is what Python does when the
//!   two channels have unequal row lengths;
//! * `swap` in the record is the full operand the caller passed, not the part
//!   the band loop consumed.

use super::constant;
use super::seed_input::seed_spectral_input;
use super::sf;
use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::dsp::gain_correlation::{band_count, rate_config, unit_count};
use crate::atrac3plus::encoder::dsp::geometry::Geometry;
use crate::atrac3plus::encoder::error::{index_owned, key_owned, EncoderError, EncoderResult};
use crate::atrac3plus::encoder::tables;

/// Samples in a full spectral row.
pub const ROW_SAMPLES: usize = 2048;
/// Samples in one 128 sample subband.
pub const BAND_SAMPLES: usize = 128;
/// Slots the hysteretic swap history holds.
pub const SWAP_HISTORY: usize = 16;
/// Secondary cells whose scale differs from the rest of the row.
pub const SECONDARY_CELLS: usize = 256;
/// Unit cap on the secondary scale factor analysis.
pub const AUX_UNIT_LIMIT: usize = 12;
/// Unit count below which the narrow window cut can apply.
pub const FULL_UNITS: usize = 32;
/// History flag bits the tonal scale looks at.
pub const TONAL_FLAG_MASK: i64 = 0x1e;
/// Configuration the low rate scale applies to.
pub const LOW_SCALE_CONFIG: u32 = 11;
/// Lowest configuration the tonal scale applies to.
pub const TONAL_MIN_CONFIG: u32 = 13;
/// Configuration of the narrow narrow-band cut.
pub const CUT_CONFIG_NARROW: u32 = 13;
/// Configuration of the wide narrow-band cut.
pub const CUT_CONFIG_WIDE: u32 = 15;
/// Cut sample for [`CUT_CONFIG_NARROW`], native `0x12e0 // 4`.
pub const CUT_NARROW: usize = 0x12e0 / 4;
/// Cut sample for [`CUT_CONFIG_WIDE`], native `0x15c8 // 4`.
pub const CUT_WIDE: usize = 0x15c8 / 4;
/// Leading bands the secondary rows also swap.
pub const SECONDARY_SWAP_BANDS: usize = 2;

/// `TH_NEW`: threshold against a band that was not swapped last frame.
pub fn new_threshold() -> f32 {
    constant(tables::POST_CONSTANTS_BIN, 0)
}

/// `TH_OLD`: threshold against a band that was swapped last frame.
pub fn old_threshold() -> f32 {
    constant(tables::POST_CONSTANTS_BIN, 4)
}

/// `CORR_MIN`: correlation floor a swap needs.
pub fn correlation_floor() -> f32 {
    constant(tables::POST_CONSTANTS_BIN, 8)
}

/// `LOW_SCALE`: main and secondary scale for the lowest configuration.
pub fn low_scale() -> f32 {
    constant(tables::POST_CONSTANTS_BIN, 12)
}

/// `TONAL_SCALE`: main and secondary scale for a partial history flag.
pub fn tonal_scale() -> f32 {
    constant(tables::POST_CONSTANTS_BIN, 16)
}

/// `IndexError('tuple index out of range')`.
fn tuple_index() -> EncoderError {
    index_owned("tuple index out of range".to_owned())
}

/// One correlation detail entry, reduced to what the swap test reads.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SwapBand {
    /// `sums[0]`: left channel correlation sum.
    pub left: f32,
    /// `sums[1]`: right channel correlation sum.
    pub right: f32,
    /// Correlation score for the band.
    pub score: f32,
}

/// `swap_decision`: hysteretic swap test for one band.
///
/// The product stays in double precision, matching the x87 compare the native
/// code performs; only the inputs are binary32.
pub fn swap_decision(score: f32, left: f32, right: f32, previous: i64) -> i64 {
    let threshold = if previous != 0 {
        old_threshold()
    } else {
        new_threshold()
    };
    let skewed = f64::from(left) * f64::from(threshold);
    i64::from(skewed < f64::from(right) && f64::from(score) >= f64::from(correlation_floor()))
}

/// Hysteretic swap state: the previous frame decisions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SwapState {
    /// `n`: band count the rate implies, kept for the caller's geometry check.
    pub bands: usize,
    /// `previous`: last frame decisions, `SWAP_HISTORY` slots or longer.
    previous: Vec<i64>,
}

impl SwapState {
    /// `SwapState(rate)`, rejecting a rate outside the configuration table.
    pub fn new(rate: i64) -> EncoderResult<Self> {
        Ok(Self {
            bands: band_count(rate)?,
            previous: vec![0; SWAP_HISTORY],
        })
    }

    /// Current history.
    pub fn previous(&self) -> &[i64] {
        &self.previous
    }

    /// One frame of correlation details: returns the history it replaced and the
    /// new one.
    ///
    /// The reference builds the whole tuple before storing it, so a band past the
    /// history leaves the previous frame untouched.
    pub fn process(&mut self, details: &[SwapBand]) -> EncoderResult<(Vec<i64>, Vec<i64>)> {
        let old = self.previous.clone();
        let mut next = Vec::with_capacity(details.len());
        for (band, entry) in details.iter().enumerate() {
            let previous = *old.get(band).ok_or_else(tuple_index)?;
            next.push(swap_decision(
                entry.score,
                entry.left,
                entry.right,
                previous,
            ));
        }
        next.resize(next.len().max(SWAP_HISTORY), 0);
        self.previous = next.clone();
        Ok((old, next))
    }
}

/// `x[begin:end]` clamped the way a Python slice is.
fn clipped(row: &[f32], begin: usize, end: usize) -> &[f32] {
    let start = begin.min(row.len());
    let stop = end.min(row.len()).max(start);
    &row[start..stop]
}

/// `x[begin:end] = values` with Python slice assignment length semantics.
fn assign(row: &mut Vec<f32>, begin: usize, end: usize, values: &[f32]) {
    let start = begin.min(row.len());
    let stop = end.min(row.len()).max(start);
    row.splice(start..stop, values.iter().copied());
}

/// Exchange `left[i:j]` and `right[i:j]`, evaluating both sides first.
fn swap_cells(left: &mut Vec<f32>, right: &mut Vec<f32>, begin: usize, end: usize) {
    let from_left: Vec<f32> = clipped(left, begin, end).to_vec();
    let from_right: Vec<f32> = clipped(right, begin, end).to_vec();
    assign(left, begin, end, &from_right);
    assign(right, begin, end, &from_left);
}

/// The aggregate record the allocation backend consumes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Record {
    /// `raw`: main rows, padded to a full spectral row.
    pub raw: [Vec<f32>; 2],
    /// `aux`: secondary rows.
    pub aux: [Vec<f32>; 2],
    /// `aux_levels`: secondary scale factors over `min(units, 12)` units.
    pub aux_levels: [Vec<i64>; 2],
    /// `sf`: main scale factors.
    pub scale_factors: [Vec<i64>; 2],
    /// `normalized`: normalized and saturated main rows.
    pub normalized: [Vec<f32>; 2],
    /// `peaks`: main unit peaks.
    pub peaks: [Vec<f32>; 2],
    /// `diff_peaks`: difference row unit peaks.
    pub diff_peaks: Vec<f32>,
    /// `diff_sf`: difference row scale factors.
    pub diff_sf: Vec<i64>,
    /// `multipliers`: main peaks over their scale magnitudes.
    pub multipliers: [Vec<f32>; 2],
    /// `units`: unit count the frame used.
    pub units: usize,
    /// `swap`: the full swap vector the caller passed.
    pub swap: Vec<i64>,
    /// `scale`: row scale applied, when any was.
    pub scale: Option<f32>,
}

/// Flatten the band rows of one channel and pad to a full spectral row.
fn flatten(channel: &[&[f32]], bands: usize) -> Vec<f32> {
    let mut row: Vec<f32> = Vec::new();
    for band in channel {
        row.extend_from_slice(band);
    }
    let pad = ROW_SAMPLES.saturating_sub(bands * BAND_SAMPLES);
    row.resize(row.len() + pad, 0.0);
    row
}

/// `spectral_post`: normal stereo type 2 frame assembly.
///
/// `primary` and `secondary` are the per channel band rows; every row of all
/// four channel lists must hold exactly `bands` of them, matching the reference
/// guard order.
#[allow(clippy::too_many_arguments)]
pub fn spectral_post(
    primary: [&[&[f32]]; 2],
    secondary: [&[&[f32]]; 2],
    rate: i64,
    swap: &[i64],
    flags: i64,
    override_geometry: Option<Geometry>,
) -> EncoderResult<Record> {
    let config = rate_config(rate).ok_or_else(|| key_owned(rate))?;
    let mut units = unit_count(config).ok_or_else(|| key_owned(rate))?;
    let mut bands = band_count(rate)?;
    if let Some(shape) = override_geometry {
        units = shape.units;
        bands = shape.bands;
    }
    for channel in primary.iter().chain(secondary.iter()) {
        if channel.len() != bands {
            return Err(crate::atrac3plus::encoder::error::value("band geometry"));
        }
    }
    let mut main: [Vec<f32>; 2] = [flatten(primary[0], bands), flatten(primary[1], bands)];
    let mut aux: [Vec<f32>; 2] = [flatten(secondary[0], bands), flatten(secondary[1], bands)];
    let scale = if config <= LOW_SCALE_CONFIG {
        Some(low_scale())
    } else if config >= TONAL_MIN_CONFIG && !matches!(flags & TONAL_FLAG_MASK, 0 | TONAL_FLAG_MASK)
    {
        Some(tonal_scale())
    } else {
        None
    };
    if let Some(factor) = scale {
        for row in main.iter_mut() {
            for cell in row.iter_mut() {
                *cell = f32r(f64::from(*cell) * f64::from(factor));
            }
        }
        for row in aux.iter_mut() {
            for (slot, cell) in row.iter_mut().enumerate() {
                if slot < SECONDARY_CELLS {
                    *cell = f32r(f64::from(*cell) * f64::from(factor));
                }
            }
        }
    }
    if units < FULL_UNITS && (config == CUT_CONFIG_NARROW || config == CUT_CONFIG_WIDE) {
        let cut = if config == CUT_CONFIG_NARROW {
            CUT_NARROW
        } else {
            CUT_WIDE
        };
        for row in main.iter_mut() {
            let keep = cut.min(row.len());
            row.truncate(keep);
            row.resize(keep + (ROW_SAMPLES - cut), 0.0);
        }
    }
    for (band, decision) in swap.iter().take(bands).enumerate() {
        if *decision == 0 {
            continue;
        }
        let begin = band * BAND_SAMPLES;
        let end = begin + BAND_SAMPLES;
        let [first, second] = &mut main;
        swap_cells(first, second, begin, end);
        if band < SECONDARY_SWAP_BANDS {
            let [first, second] = &mut aux;
            swap_cells(first, second, begin, end);
        }
    }
    let seed = seed_spectral_input([&main[0], &main[1]], units as i64)?;
    let aux_limit = (units.min(AUX_UNIT_LIMIT)) as i64;
    let mut aux_levels = [Vec::new(), Vec::new()];
    for row in 0..2 {
        aux_levels[row] = sf::analyze_sf(&aux[row], aux_limit)?.1;
    }
    Ok(Record {
        raw: main,
        aux,
        aux_levels,
        scale_factors: seed.scale_factors,
        normalized: seed.normalized,
        peaks: seed.peaks,
        diff_peaks: seed.diff_peaks,
        diff_sf: seed.diff_sf,
        multipliers: seed.multipliers,
        units,
        swap: swap.to_vec(),
        scale,
    })
}
