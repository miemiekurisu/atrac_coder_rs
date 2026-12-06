//! Port of `native_score.py`.
//!
//! Native 0x27b5f0 initial per-unit allocation score.  The reference picks one
//! of nine 32 entry binary32 weight rows by counting how many rate thresholds
//! the mode reaches, blends the unit scale-factor scores with those weights and
//! then applies four order-dependent adjustments: the low-band flag42 bonus, the
//! high-rate tilt, the flag44 low-band bonus and the per-unit metric bonus.
//! Every adjustment is applied through `f32`, so each unit score is a binary32
//! value held in a binary64 slot and the order of the additions matters.
//!
//! The nine weight rows the reference reads from `score_tables.bin` and the
//! single history constant from `score_history_constant.bin` are baked as
//! `SCORE_TABLES_BIN` and `SCORE_HISTORY_CONSTANT_BIN`.

use crate::atrac3plus::encoder::error::{index_owned, EncoderError, EncoderResult};
use crate::atrac3plus::encoder::tables::{blob, SCORE_HISTORY_CONSTANT_BIN, SCORE_TABLES_BIN};
use crate::atrac3plus::encoder::writer::bits::s16;

use super::{f32_at, round32};

/// Rate thresholds that select the weight row, `sum(mode>=v for v in ...)`.
const WEIGHT_THRESHOLDS: [i64; 8] = [13, 15, 19, 23, 24, 25, 27, 29];
/// Weight rows in `score_tables.bin`, nine rows of 32 binary32 values.
const WEIGHT_ROWS: usize = 9;
/// Scores per weight row.
const WEIGHTS_PER_ROW: usize = 32;
/// Sample rate the reference validates.
const SUPPORTED_RATE: i64 = 44_100;
/// Channels the reference validates.
const SUPPORTED_CHANNELS: i64 = 2;
/// Mode from which the high-rate tilt applies.
const TILT_MODE: i64 = 27;
/// Mode up to which the flag44 bonus applies.
const FLAG44_MODE: i64 = 19;
/// Mode up to which the flag44 bonus uses the larger step.
const FLAG44_STEP_MODE: i64 = 15;
/// First unit of the flag42 bonus band.
const FLAG42_FIRST: usize = 4;
/// One past the last unit of the flag42 and flag44 bonus bands.
const BONUS_END: usize = 8;
/// One past the last unit of the high-rate tilt head band.
const TILT_HEAD_END: usize = 24;
/// First unit of the high-rate tilt tail band.
const TILT_TAIL_FIRST: usize = 28;
/// First unit of the flag44 bonus band.
const FLAG44_FIRST: usize = 6;
/// flag42 values above this take the proportional bonus.
const FLAG42_PROPORTIONAL: i64 = 2;
/// Bonus for a flag42 of exactly two.
const FLAG42_TWO: f64 = 0.25;
/// Bonus for a flag42 below two.
const FLAG42_LOW: f64 = 0.125;
/// Scale applied to a proportional flag42.
const FLAG42_SCALE: f64 = 0.125;
/// Bias added to a proportional flag42.
const FLAG42_BIAS: f64 = 0.5;
/// High-rate tilt step.
const TILT_STEP: f64 = 0.25;
/// flag44 bonus for modes at or below the step mode.
const FLAG44_LOW_STEP: f64 = 1.0;
/// flag44 bonus for higher modes.
const FLAG44_HIGH_STEP: f64 = 0.5;
/// Metric ladder edges.
const METRIC_HIGH: f64 = 10.0;
const METRIC_MEDIUM: f64 = 6.0;
const METRIC_LOW: f64 = 3.5;
/// Metric ladder bonuses.
const METRIC_HIGH_BONUS: f64 = 2.0;
const METRIC_MEDIUM_BONUS: f64 = 1.0;
const METRIC_LOW_BONUS: f64 = 0.5;

/// `initial_score`: the per-unit allocation scores a frame starts from.
///
/// `sf` carries the unit scale-factor scores, `metric` the per-unit spectral
/// metric, `factor` the history or seed multiplier and `flag42`/`flag44` the two
/// native frame flags.  `flag` selects the history shortcut, which skips the
/// weight blend and every band adjustment and returns the scaled scores.
///
/// The reference validates stereo 44100 only, which it reports as
/// `NotImplementedError`.
pub fn initial_score(
    mode: i64,
    rate: i64,
    units: usize,
    channels: i64,
    flag: bool,
    factor: f64,
    flag42: i64,
    flag44: i64,
    sf: &[f64],
    metric: &[f64],
) -> EncoderResult<Vec<f64>> {
    // if channels!=2 or rate!=44100:raise NotImplementedError('stereo 44100 only')
    if channels != SUPPORTED_CHANNELS || rate != SUPPORTED_RATE {
        return Err(EncoderError::Unported("stereo 44100 only"));
    }
    // idx=sum(mode>=v for v in (13,15,19,23,24,25,27,29))
    let row = WEIGHT_THRESHOLDS
        .iter()
        .filter(|&&threshold| mode >= threshold)
        .count();
    let scores = head(sf, units);
    if flag {
        // factor=f32(fac*unpack('<f',score_history_constant.bin)[0])
        let constant = f32_at(blob(SCORE_HISTORY_CONSTANT_BIN), 0);
        let scaled = round32(factor * constant);
        // return tuple(f32(s*factor) for s in sf[:n])
        return Ok(scores
            .iter()
            .map(|score| round32(*score * scaled))
            .collect());
    }
    // weights=unpack_from('<32f',score_tables.bin,idx*128)
    if row >= WEIGHT_ROWS {
        return Err(index_owned(format!("score weight row {row} out of range")));
    }
    let table = blob(SCORE_TABLES_BIN);
    // out=[f32(s*fac*w) for s,w in zip(sf[:n],weights)]
    let width = scores.len().min(WEIGHTS_PER_ROW);
    let mut out: Vec<f64> = Vec::with_capacity(width);
    for index in 0..width {
        let weight = f32_at(table, WEIGHTS_PER_ROW * row + index);
        out.push(round32(scores[index] * factor * weight));
    }
    // flag42=s16(flag42)
    let flag42 = s16(flag42);
    // adj=flag42*.125+.5 if flag42>2 else .25 if flag42==2 else .125
    let adjustment = if flag42 > FLAG42_PROPORTIONAL {
        (flag42 as f64) * FLAG42_SCALE + FLAG42_BIAS
    } else if flag42 == FLAG42_PROPORTIONAL {
        FLAG42_TWO
    } else {
        FLAG42_LOW
    };
    // for u in range(4,min(8,n)):out[u]=f32(out[u]+adj)
    for unit in FLAG42_FIRST..BONUS_END.min(units) {
        add(&mut out, unit, adjustment)?;
    }
    // if mode>=27:head band +0.25, tail band -0.25
    if mode >= TILT_MODE {
        for unit in 0..TILT_HEAD_END.min(units) {
            add(&mut out, unit, TILT_STEP)?;
        }
        for unit in TILT_TAIL_FIRST..units {
            add(&mut out, unit, -TILT_STEP)?;
        }
    }
    // if flag44==0 and mode<=19:out[6:min(8,n)] += 1.0 or 0.5
    if flag44 == 0 && mode <= FLAG44_MODE {
        let bonus = if mode <= FLAG44_STEP_MODE {
            FLAG44_LOW_STEP
        } else {
            FLAG44_HIGH_STEP
        };
        for unit in FLAG44_FIRST..BONUS_END.min(units) {
            add(&mut out, unit, bonus)?;
        }
    }
    // for u,m in enumerate(metric[:n]):ladder bonus
    for (unit, value) in head(metric, units).iter().enumerate() {
        let bonus = if *value >= METRIC_HIGH {
            METRIC_HIGH_BONUS
        } else if *value >= METRIC_MEDIUM {
            METRIC_MEDIUM_BONUS
        } else if *value >= METRIC_LOW {
            METRIC_LOW_BONUS
        } else {
            continue;
        };
        add(&mut out, unit, bonus)?;
    }
    Ok(out)
}

/// Python slice `values[:n]`.
fn head<T>(values: &[T], n: usize) -> &[T] {
    &values[..n.min(values.len())]
}

/// `out[u]=f32(out[u]+adj)`, with the reference `IndexError` on a miss.
fn add(out: &mut [f64], unit: usize, adjustment: f64) -> EncoderResult<()> {
    let slot = out
        .get_mut(unit)
        .ok_or_else(|| index_owned("list assignment index out of range".to_string()))?;
    *slot = round32(*slot + adjustment);
    Ok(())
}
