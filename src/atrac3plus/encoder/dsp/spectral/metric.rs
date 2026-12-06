//! Port of native_spectral_metric.py: native 29dd7d per unit peak over four
//! accumulator lanes and the 2736fc temporal average.
//!
//! `spectral_metric_constants.bin` is geometry plus three scalars.  Its first
//! 32 bytes are the unit widths and the 33 little-endian u16 that follow are
//! the unit offsets, i.e. exactly the tables [`sf`] regenerates from the unit
//! widths, so both come from [`sf::unit_width`] / [`sf::geometry`] here and only
//! the three trailing scalars are read out of the constant arena.
//!
//! Semantics reproduced verbatim:
//!
//! * a unit whose peak does not exceed `ZERO` scores `ONE` and its lanes are
//!   never touched, so an all negative-zero unit never divides by zero;
//! * the four lanes fold `abs(sample)` in strict lane order `j & 3`, the pairs
//!   `(0,1)` and `(2,3)` fold first and the last add rounds last;
//! * `WIDTH[u] * peak / total` keeps the multiply and the divide as separate
//!   binary64 steps and rounds to binary32 once, at the end;
//! * [`SpectralMetricState`] pads the current frame up to 32 cells with `ONE`
//!   but returns and averages only the first `n`, and stores the padded frame.

use super::constant;
use super::sf;
use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::error::{index_owned, EncoderResult};
use crate::atrac3plus::encoder::tables;

/// Quant cells one metric frame covers.
pub const CELLS: usize = sf::UNITS;
/// Accumulator lanes the native fold keeps live in parallel.
pub const LANES: usize = 4;
/// Mask that maps a sample index onto its lane.
const LANE_MASK: usize = LANES - 1;
/// Bytes the generated geometry occupies ahead of the scalars: the 32 widths
/// plus the 33 unit offsets.
const SCALAR_OFFSET: usize = CELLS + sf::GEOMETRY_ENTRIES * 2;

/// `ZERO`: peak floor below which a unit scores one.
pub fn zero() -> f32 {
    constant(tables::SPECTRAL_METRIC_CONSTANTS_BIN, SCALAR_OFFSET)
}

/// `ONE`: score of a silent unit and the pad value past `n`.
pub fn one() -> f32 {
    constant(tables::SPECTRAL_METRIC_CONSTANTS_BIN, SCALAR_OFFSET + 4)
}

/// `HALF`: temporal average weight.
pub fn half() -> f32 {
    constant(tables::SPECTRAL_METRIC_CONSTANTS_BIN, SCALAR_OFFSET + 8)
}

/// `spectral_metric`: per unit peak over the lane mean.
///
/// The lane sums reproduce the native accumulator order exactly, so a unit with
/// many small samples does not round the same way a pairwise sum would.
pub fn spectral_metric(spectrum: &[f32], count: i64) -> EncoderResult<Vec<f32>> {
    let (peaks, _) = sf::analyze_sf(spectrum, count)?;
    let floor = zero();
    let silent = one();
    let mut result = Vec::with_capacity(peaks.len());
    for (unit, peak) in peaks.iter().enumerate() {
        if *peak <= floor {
            result.push(silent);
            continue;
        }
        let width = sf::unit_width(unit);
        let offset = sf::geometry(unit);
        let mut lane = [floor; LANES];
        for index in 0..width {
            let sample = spectrum
                .get(offset + index)
                .ok_or_else(|| index_owned("list index out of range".to_owned()))?
                .abs();
            let slot = &mut lane[index & LANE_MASK];
            *slot = f32r(f64::from(*slot) + f64::from(sample));
        }
        let low = f32r(f64::from(lane[0]) + f64::from(lane[1]));
        let high = f32r(f64::from(lane[2]) + f64::from(lane[3]));
        let total = f32r(f64::from(low) + f64::from(high));
        let scaled = f64::from(width as u32) * f64::from(*peak);
        result.push(f32r(scaled / f64::from(total)));
    }
    Ok(result)
}

/// Two frame metric history behind [`spectral_metric`].
#[derive(Clone, Debug, PartialEq)]
pub struct SpectralMetricState {
    units: usize,
    previous: [Vec<f32>; 2],
}

impl SpectralMetricState {
    /// `SpectralMetricState(n)`: both channels start at `ZERO` for 32 cells.
    pub fn new(units: usize) -> Self {
        let pad = zero();
        Self {
            units,
            previous: [vec![pad; CELLS], vec![pad; CELLS]],
        }
    }

    /// Cells the state scores per channel.
    pub fn units(&self) -> usize {
        self.units
    }

    /// Stored frame, padded to [`CELLS`].
    pub fn previous(&self) -> &[Vec<f32>; 2] {
        &self.previous
    }

    /// `process`: current padded frame, its average with the stored one, and
    /// the stored frame replaced by the current one.
    ///
    /// The returned current rows are truncated to `units` while the stored rows
    /// keep the `ONE` padding, exactly as the reference does.
    pub fn process(
        &mut self,
        spectra: [&[f32]; 2],
    ) -> EncoderResult<([Vec<f32>; 2], [Vec<f32>; 2])> {
        self.process_with(spectra, self.units)
    }

    /// `process(spectra,n)`: the same fold scored over an explicit cell count.
    ///
    /// The reference default is `n=self.n if n is None else n`
    /// (native_spectral_metric.py:25), which lets a caller keep the
    /// `SpectralMetricState(32)` history width while scoring only the unit
    /// count the frame actually coded, as front_spectral_r81.py:18 does.
    pub fn process_with(
        &mut self,
        spectra: [&[f32]; 2],
        n: usize,
    ) -> EncoderResult<([Vec<f32>; 2], [Vec<f32>; 2])> {
        let count = i64::try_from(n).unwrap_or(i64::MAX);
        let pad = one();
        let mut current = [Vec::new(), Vec::new()];
        for channel in 0..2 {
            let mut row = spectral_metric(spectra[channel], count)?;
            row.resize(CELLS.max(row.len()), pad);
            current[channel] = row;
        }
        let weight = f64::from(half());
        let mut averaged = [Vec::new(), Vec::new()];
        for channel in 0..2 {
            let stored = &self.previous[channel];
            let reach = n.min(current[channel].len()).min(stored.len());
            let mut row = Vec::with_capacity(reach);
            for cell in 0..reach {
                let sum = f64::from(current[channel][cell]) + f64::from(stored[cell]);
                row.push(f32r(sum * weight));
            }
            averaged[channel] = row;
        }
        let mut now = [Vec::new(), Vec::new()];
        for channel in 0..2 {
            let reach = n.min(current[channel].len());
            now[channel] = current[channel][..reach].to_vec();
        }
        self.previous = current;
        Ok((now, averaged))
    }
}
