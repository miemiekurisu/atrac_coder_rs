//! Port of `native_score_seed.py`.
//!
//! Seed scoring leaf: the two floor ratios the secondary rows produce, the
//! floor-control widths they imply, the score scale factors, the codebook
//! families and the initial float score of each channel.
//!
//! Semantics reproduced verbatim:
//!
//! * `floor_constants` (`native_score_seed.py:9`) unpacks `Z, C128, C112, C16`
//!   in that file order;
//! * `abs_sum` (`:10-13`) folds into four lanes indexed `i & 3`, narrowing each
//!   accumulation through the partial `f32` leaf (`native_analysis.py:10`) so a
//!   cell that rounds to an infinity raises `OverflowError`, and the final
//!   value narrows the partial additions in the order `((l0 + l1) + (l2 + l3))`;
//! * `floor_metrics` (`:14-17`) multiplies each partial sum by its constant as
//!   a binary64 product that is never re-rounded: the `> Z` guards compare that
//!   unrounded product, `f32(a/f32(b))` narrows only the first quotient's
//!   divisor, and `f32(a/c)` narrows nothing but the result;
//! * `score_seed` (`:18-25`) builds every tuple eagerly.  `maximum` (`:19`)
//!   seeds `max` with one and only sees the clamped slice `ch[:n]`: when no
//!   history row contributes a cell the call degenerates to `max(1)`, which
//!   CPython rejects with `TypeError: 'int' object is not iterable` before the
//!   metrics of the next line are built.  The initial score call evaluates
//!   `factors[k]`, `floors[k]` and `gain_grades[k]` left to right, so a short
//!   floor list reports its `IndexError` first.
//!
//! Reference:
//! `ATRAC3plus_R179_Metadata_M1/R179_final_audit/candidate/native_score_seed.py`.

use std::sync::OnceLock;

use crate::atrac3plus::encoder::alloc::initial_score;
use crate::atrac3plus::encoder::dsp::{codebook_family, floor_control};
use crate::atrac3plus::encoder::error::{type_error, value, EncoderResult};
use crate::atrac3plus::encoder::front_spectral::SpectralReport;
use crate::atrac3plus::encoder::narrow::pack_f32;
use crate::atrac3plus::encoder::tables;
use crate::atrac3plus::encoder::writer::bits::{at, head};

/// Bins one secondary row must hold (`:15`).
const MIN_BINS: usize = 256;
/// Leading bins of the first floor metric (`:16`).
const LEADING_BINS: usize = 16;
/// Exclusive bin extent of the middle floor metric (`:16`).
const MIDDLE_BINS: usize = 128;
/// Exclusive bin extent of the trailing floor metric (`:16`).
const TRAILING_BINS: usize = 256;
/// Lanes `abs_sum` accumulates into (`:11`).
const LANES: usize = 4;
/// Score factor numerator (`:22`).
const FACTOR_NUMERATOR: i64 = 10;
/// Lower bound of the score normaliser (`:19`).
const MINIMUM_MAXIMUM: i64 = 1;
/// Rate the initial score stage is called with (`:24`).
const SAMPLE_RATE: i64 = 44_100;
/// Channel count the initial score stage is called with (`:24`).
const CHANNEL_COUNT: i64 = 2;

/// `Z, C128, C112, C16` from `floor_constants.bin` (`:9`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FloorConstants {
    /// Guard every floor metric product is compared against.
    pub zero: f32,
    /// Multiplier of the trailing bin sum.
    pub c128: f32,
    /// Multiplier of the middle bin sum.
    pub c112: f32,
    /// Multiplier of the leading bin sum.
    pub c16: f32,
}

/// The four `floor_constants.bin` scalars, baked and validated by
/// `tests/plus_encoder_tables.rs`.
pub fn floor_constants() -> FloorConstants {
    static CONSTANTS: OnceLock<FloorConstants> = OnceLock::new();
    *CONSTANTS.get_or_init(|| {
        let raw = tables::blob(tables::FLOOR_CONSTANTS_BIN);
        let word = |index: usize| {
            let offset = index * 4;
            f32::from_le_bytes([
                raw[offset],
                raw[offset + 1],
                raw[offset + 2],
                raw[offset + 3],
            ])
        };
        FloorConstants {
            zero: word(0),
            c128: word(1),
            c112: word(2),
            c16: word(3),
        }
    })
}

/// `abs_sum` (`:10-13`): lane-wise absolute sum, narrowed once per cell.
pub fn abs_sum(row: &[f32]) -> EncoderResult<f32> {
    let mut lanes = [0.0f32; LANES];
    for (index, value) in row.iter().enumerate() {
        let lane = index & (LANES - 1);
        let cell = pack_f32(f64::from(lanes[lane]) + f64::from(value.abs()))?;
        lanes[lane] = cell;
    }
    let leading = pack_f32(f64::from(lanes[0]) + f64::from(lanes[1]))?;
    let trailing = pack_f32(f64::from(lanes[2]) + f64::from(lanes[3]))?;
    Ok(pack_f32(f64::from(leading) + f64::from(trailing))?)
}

/// `floor_metrics` (`:14-17`): the two floor ratios of one secondary row.
pub fn floor_metrics(row: &[f32]) -> EncoderResult<(f32, f32)> {
    if row.len() < MIN_BINS {
        return Err(value("256 bins required"));
    }
    let constants = floor_constants();
    // a=abs_sum(x[:16])*C16;b=abs_sum(x[16:128])*C112;c=abs_sum(x[128:256])*C128
    let leading = f64::from(abs_sum(&row[..LEADING_BINS])?) * f64::from(constants.c16);
    let middle = f64::from(abs_sum(&row[LEADING_BINS..MIDDLE_BINS])?) * f64::from(constants.c112);
    let trailing =
        f64::from(abs_sum(&row[MIDDLE_BINS..TRAILING_BINS])?) * f64::from(constants.c128);
    let zero = f64::from(constants.zero);
    // return (f32(a/f32(b)) if b>Z else 1., f32(a/c) if c>Z else 1.)
    Ok((
        if middle > zero {
            pack_f32(leading / f64::from(pack_f32(middle)?))?
        } else {
            1.0
        },
        if trailing > zero {
            pack_f32(leading / trailing)?
        } else {
            1.0
        },
    ))
}

/// Everything `score_seed` returns (`:25`).
#[derive(Clone, Debug)]
pub struct ScoreSeed {
    /// `metrics`: the two floor ratios of each channel.
    pub metrics: [(f32, f32); 2],
    /// `floors`: the floor-control widths, one per channel.
    pub floors: Vec<i64>,
    /// `factors`: the score scale factors, one per channel.
    pub factors: [f32; 2],
    /// `families`: the codebook family selector, one per channel.
    pub families: [i64; 2],
    /// `scores`: the initial float score row of each channel.
    pub scores: [Vec<f64>; 2],
    /// `limits`: the `score_level` pair the scores were built from.
    pub limits: [i64; 2],
}

/// `score_seed` (`:18-25`): the seed scoring bundle one frame needs.
///
/// `history_flag` is the reference `history_flag` argument, kept as the
/// truthiness-tested [`initial_score`] flag the R82 front reaches through
/// `out['flags']`.
pub fn score_seed(
    spectral: &SpectralReport,
    gain_grades: &[i64],
    mode: i64,
    history_flag: bool,
) -> EncoderResult<ScoreSeed> {
    let units = spectral.record.units;
    // maximum=max(1,*(v for ch in hist for v in ch[:n]))
    //
    // With no history cell at all the star expression is empty, so CPython
    // evaluates max(1) and rejects the non-iterable seed.
    let mut largest: Option<i64> = None;
    for row in &spectral.score_history_sf {
        for value in head(row, units as i64) {
            largest = Some(match largest {
                Some(best) if best >= *value => best,
                _ => *value,
            });
        }
    }
    let cells = largest.ok_or_else(|| type_error("'int' object is not iterable"))?;
    let maximum = MINIMUM_MAXIMUM.max(cells);
    // metrics=tuple(floor_metrics(ch) for ch in spectral['aux'])
    let mut metrics = [(1.0f32, 1.0f32); 2];
    for channel in 0..2 {
        metrics[channel] = floor_metrics(&spectral.record.aux[channel])?;
    }
    let floors = floor_control(
        &[metrics[0].0, metrics[1].0],
        &[metrics[0].1, metrics[1].1],
        gain_grades,
    )?;
    // factors=tuple(f32(10*v/maximum) for v in levels)
    // families=tuple(codebook_family(m) for m in means)
    let mut factors = [0.0f32; 2];
    let mut families = [0i64; 2];
    for channel in 0..2 {
        let level = spectral.score_level[channel];
        factors[channel] = pack_f32((FACTOR_NUMERATOR * level) as f64 / maximum as f64)?;
        families[channel] = codebook_family(spectral.score_mean[channel]);
    }
    let mut scores: [Vec<f64>; 2] = [Vec::new(), Vec::new()];
    for channel in 0..2 {
        // Argument order matters: floors[k] raises before gain_grades[k].
        let floor = at(&floors, channel)?;
        let grade = at(gain_grades, channel)?;
        let history: Vec<f64> = spectral.score_history_sf[channel]
            .iter()
            .map(|value| *value as f64)
            .collect();
        let metric: Vec<f64> = spectral.metric_average[channel]
            .iter()
            .map(|value| f64::from(*value))
            .collect();
        scores[channel] = initial_score(
            mode,
            SAMPLE_RATE,
            units,
            CHANNEL_COUNT,
            history_flag,
            f64::from(factors[channel]),
            floor,
            grade,
            &history,
            &metric,
        )?;
    }
    Ok(ScoreSeed {
        metrics,
        floors,
        factors,
        families,
        scores,
        limits: spectral.score_level,
    })
}
