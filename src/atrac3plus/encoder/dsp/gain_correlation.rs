//! Port of native_gain_correlation.py: the 0x272350 correlation score producer.
//!
//! One instance is per-stream state.  Every frame scores the active subbands of
//! the inter-channel difference metric, folds the previous frame energy into
//! the sums that go into the ratio, and rotates two score histories that the
//! later gain stages read as `correlation` and `correlation2`.
//!
//! Reference semantics reproduced bit for bit:
//!
//! * sums are `f32(prior + current)` with a binary64 add then one rounding;
//! * `max(a, b)` keeps `a` on ties, matching the reference `max()`;
//! * the score is `f32(min(CAP, -scaled_log(ratio, LOG_MULTIPLIER)))` and keeps
//!   the sign of negative zero when the ratio is exactly one;
//! * inactive bands keep their stored energy, and both histories rotate even
//!   when the average raises `ZeroDivisionError`.

use super::activation::{metric, BandEnergies};
use super::analysis::Bands;
use super::constants;
use super::geometry::band_table;
use super::transcendental::scaled_log;
use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::error::{index_owned, key_owned, zero_owned, EncoderResult};
use crate::atrac3plus::encoder::stream::RATE_CONFIG;
use crate::atrac3plus::encoder::tables;

/// Energy cells the reference keeps, one per analysis subband.
pub const ENERGY_CELLS: usize = 16;

/// Seed for both score histories and for bands a frame does not score.
pub fn initial() -> f32 {
    let bytes = tables::blob(tables::CORRELATION_INITIAL_BIN);
    f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// Configuration index for a bitrate; `None` is the reference `KeyError`.
pub(crate) fn rate_config(rate: i64) -> Option<u32> {
    RATE_CONFIG
        .iter()
        .find(|(candidate, _)| i64::from(*candidate) == rate)
        .map(|(_, config)| *config)
}

/// `UNIT_COUNT`: coded unit count for a configuration index.
pub fn unit_count(config: u32) -> Option<usize> {
    Some(match config {
        11 => 22,
        13 => 26,
        15 | 19 | 23 => 27,
        24 => 28,
        25 => 29,
        27 | 29 | 30 => 32,
        _ => return None,
    })
}

/// Subbands the correlation stage scores for a bitrate.
pub fn band_count(rate: i64) -> EncoderResult<usize> {
    let config = rate_config(rate).ok_or_else(|| key_owned(rate))?;
    let units = unit_count(config).ok_or_else(|| key_owned(i64::from(config)))?;
    let raw = band_table()
        .get(units)
        .ok_or_else(|| index_owned("index out of range".to_owned()))?;
    Ok(usize::from(*raw) + 1)
}

/// One scored band: fresh energies, folded sums, ratio and capped score.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Evaluation {
    /// Energies measured this frame.
    pub current: BandEnergies,
    /// Stored energies plus this frame, the native ratio input.
    pub sums: BandEnergies,
    /// Difference ratio the score comes from.
    pub ratio: f32,
    /// Score before the activation threshold.
    pub score: f32,
}

/// Score one subband pair against the stored energy of the previous frame.
pub fn evaluate(left: &[f32], right: &[f32], prior: BandEnergies) -> EncoderResult<Evaluation> {
    let current = metric(left, right)?.0;
    let sums = BandEnergies {
        left: f32r(f64::from(prior.left) + f64::from(current.left)),
        right: f32r(f64::from(prior.right) + f64::from(current.right)),
        difference: f32r(f64::from(prior.difference) + f64::from(current.difference)),
    };
    let (a, b, d) = (sums.left, sums.right, sums.difference);
    let ratio = if (a == 0.0 && b == 0.0) || d == 0.0 {
        constants::small_ratio()
    } else if a == 0.0 || b == 0.0 {
        1.0
    } else {
        let larger = if b > a { b } else { a };
        f32r(f64::from(d) / f64::from(larger))
    };
    let measured = if ratio > 0.0 {
        -scaled_log(f64::from(ratio), constants::log_multiplier())?
    } else {
        -constants::log_zero()
    };
    let cap = constants::activation_cap();
    Ok(Evaluation {
        current,
        sums,
        ratio,
        score: f32r(if measured < cap { measured } else { cap }),
    })
}

/// One correlation frame: the two score histories and the band detail.
#[derive(Clone, Debug, PartialEq)]
pub struct GainFrame {
    /// Scores written for this frame.
    pub current: [f32; ENERGY_CELLS],
    /// History the consumer at 0x2965f1 reads.
    pub correlation: [f32; ENERGY_CELLS],
    /// History the consumer at 0x299d84 reads.
    pub correlation2: [f32; ENERGY_CELLS],
    /// Mean of `correlation` over the scored bands.
    pub average: f32,
    /// Per-band detail, one entry per scored band.
    pub details: Vec<Evaluation>,
}

/// Per-stream correlation state.
#[derive(Clone, Debug, PartialEq)]
pub struct GainCorrelation {
    bands: usize,
    energy: [BandEnergies; ENERGY_CELLS],
    recent: [f32; ENERGY_CELLS],
    older: [f32; ENERGY_CELLS],
}

impl GainCorrelation {
    /// State for a bitrate; an unsupported bitrate is the reference `KeyError`.
    pub fn new(rate: i64) -> EncoderResult<Self> {
        Ok(Self {
            bands: band_count(rate)?,
            energy: [BandEnergies::default(); ENERGY_CELLS],
            recent: [initial(); ENERGY_CELLS],
            older: [initial(); ENERGY_CELLS],
        })
    }

    /// Bands scored when a frame does not override the count.
    pub fn bands(&self) -> usize {
        self.bands
    }

    /// Stored per-band energies, the ratio input for the next frame.
    pub fn energy(&self) -> &[BandEnergies; ENERGY_CELLS] {
        &self.energy
    }

    /// Newest score history.
    pub fn recent(&self) -> &[f32; ENERGY_CELLS] {
        &self.recent
    }

    /// Second newest score history.
    pub fn older(&self) -> &[f32; ENERGY_CELLS] {
        &self.older
    }

    /// Score one residual frame, `None` using the bitrate band count.
    ///
    /// The reference guards a residual that is not two channels of sixteen
    /// bands with `ValueError('stereo bands')`; that shape is a type here.  A
    /// band count above the sixteen cells raises `IndexError` after the cells
    /// before it were updated, and a zero count raises `ZeroDivisionError`
    /// after the histories rotated, both exactly like the reference.
    pub fn process(&mut self, residual: &[Bands; 2], n: Option<usize>) -> EncoderResult<GainFrame> {
        let count = n.unwrap_or(self.bands);
        let older = self.older;
        let recent = self.recent;
        let mut scores = [initial(); ENERGY_CELLS];
        let mut details = Vec::with_capacity(count.min(ENERGY_CELLS));
        for band in 0..count {
            let prior = *self
                .energy
                .get(band)
                .ok_or_else(|| index_owned("list index out of range".to_owned()))?;
            let evaluation = evaluate(&residual[0][band], &residual[1][band], prior)?;
            self.energy[band] = evaluation.current;
            scores[band] = evaluation.score;
            details.push(evaluation);
        }
        self.older = recent;
        self.recent = scores;
        let mut total = 0.0f64;
        for band in 0..count {
            total += f64::from(recent[band]);
        }
        if count == 0 {
            return Err(zero_owned("division by zero".to_owned()));
        }
        Ok(GainFrame {
            current: scores,
            correlation: recent,
            correlation2: older,
            average: f32r(total / count as f64),
            details,
        })
    }
}
