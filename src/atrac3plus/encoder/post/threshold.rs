//! Port of `native_post_budget.py:14` `band_thresholds`.
//!
//! Native `0x27ea00` derives a per-channel, per-group gate from the statistics
//! of the units that fall in each group.  Two details of the frozen expression
//! drive the shape of this port:
//!
//! * the running sums are written back through `f32` (`:33`), so each group
//!   accumulator is a *binary32* running sum, not a binary64 one;
//! * `x[g]>0` (`:36`) is a truthiness test on a float, so a NaN total takes the
//!   `else` branch and stays NaN instead of being divided.
//!
//! The reference rejects a non-stereo wordlength list with
//! `NotImplementedError('stereo path only')` (`:15`); here the arity is carried
//! by the `[Vec<i64>; 2]` parameter type, exactly as the shipped
//! [`crate::atrac3plus::encoder::alloc::connected`] port does for the same guard.

use crate::atrac3plus::encoder::error::{
    list_assignment, list_index, value, zero_owned, EncoderResult,
};
use crate::atrac3plus::encoder::narrow::{int_of_float, round_f32};
use crate::atrac3plus::encoder::tables::{
    POST_BAND, POST_GROUP, POST_GROUP_COUNT, POST_OFFSET_HI, POST_OFFSET_LO, POST_SCALE_HI,
    POST_SCALE_LO, POST_THRESHOLD, POST_WL_CUT,
};

use crate::atrac3plus::encoder::sequence::subscript;

use super::tables::{GROUPS, SUM_ROWS};

/// Gate value a group keeps when the derivation is skipped (`:17`).
const DEFAULT_GATE: i64 = 15;
/// Highest mode the gate derivation runs for (`:21`).
const MODE_LIMIT: i64 = 23;
/// Mode at and above which the wide offsets, scale and minimum apply (`:24`).
const HI_MODE: i64 = 15;
/// Mode at and above which the minimum is three (`:24`).
const LOW_MODE: i64 = 13;
/// At and below this mode the wordlength cut can lower the gate (`:40`).
const CUT_MODE: i64 = 13;
/// Most groups the output row can hold (`:23`).
const GROUP_LIMIT: i64 = 5;
/// Top of the descending threshold scan (`:37`).
const THRESHOLD_SCAN_TOP: i64 = 15;

/// Everything `band_thresholds` reads besides the connected budget result.
#[derive(Clone, Copy, Debug)]
pub struct BandInput<'a> {
    /// Per-channel wordlengths, the frozen `wl`.
    pub wordlengths: &'a [Vec<i64>; 2],
    /// Per-channel chosen candidate indices, the frozen `indices`.
    pub indices: &'a [Vec<i64>; 2],
    /// Per-channel unit metrics, the frozen `metrics`.
    pub metrics: &'a [Vec<f64>; 2],
    /// Per-channel threshold indices, the frozen `th`.
    pub thresholds: &'a [Vec<i64>; 2],
    /// Quant units to fold into the group statistics.
    pub units: usize,
    /// Codec mode.
    pub mode: i64,
    /// Band count the mode resolves to, subscripted into the group count table.
    pub band_count: i64,
    /// Per-band link flags.
    pub band_link: &'a [i64],
    /// The `direct` argument, folded into the history gate.
    pub direct: bool,
    /// The `history_flag` argument.
    pub history_flag: i64,
}

/// `band_thresholds`: the per-channel group gates, still `15` where skipped.
pub fn band_thresholds(input: &BandInput<'_>) -> EncoderResult<[[i64; GROUPS]; 2]> {
    let mut out = [[DEFAULT_GATE; GROUPS]; 2];
    // history_flag=history_flag or direct (:16) is a truthiness or.
    if input.history_flag != 0 || input.direct || input.mode > MODE_LIMIT {
        return Ok(out);
    }
    let groups = i64::from(subscript(&POST_GROUP_COUNT, input.band_count)?) + 1;
    if groups > GROUP_LIMIT {
        return Err(value("group geometry"));
    }
    let hi_mode = input.mode >= HI_MODE;
    let scale = f64::from(if hi_mode {
        POST_SCALE_HI
    } else {
        POST_SCALE_LO
    });
    let minimum = if hi_mode {
        5
    } else if input.mode >= LOW_MODE {
        3
    } else {
        0
    };
    let offsets: &[i8; GROUPS] = if hi_mode {
        &POST_OFFSET_HI
    } else {
        &POST_OFFSET_LO
    };

    for channel in 0..2 {
        let mut sums = [[0.0_f64; GROUPS]; SUM_ROWS];
        let mut counts = [0_i64; GROUPS];
        for unit in 0..input.units {
            let slot = i64::try_from(unit).unwrap_or(i64::MAX);
            let group = usize::from(subscript(&POST_GROUP, slot)?);
            let band = i64::from(subscript(&POST_BAND, slot)?);
            let linked = subscript(input.band_link, band)? != 0;
            let source = if linked { 1 - channel } else { channel };
            // s=k, downgraded to the far channel for a silent right unit (:31-:32).
            let mut stat_source = source;
            if source == 1
                && subscript(&input.wordlengths[1], slot)? == 0
                && subscript(&input.wordlengths[0], slot)? > 0
                && subscript(&input.indices[1], slot)? == 0
            {
                stat_source = 0;
            }
            // The three statistics are evaluated as a tuple before any sum is
            // written, so a failing subscript never leaves a half updated row.
            // Both widened values are in range: a threshold index is 0..=15 and a
            // wordlength is 0..=7, so the widening is exact and needs no cast guard.
            let added = [
                subscript(&input.metrics[source], slot)?,
                subscript(&input.thresholds[stat_source], slot)? as f64,
                subscript(&input.wordlengths[stat_source], slot)? as f64,
            ];
            for (row, value) in added.into_iter().enumerate() {
                let total = sums[row].get_mut(group).ok_or_else(list_assignment)?;
                *total = round_f32(*total + value)?;
            }
            *counts.get_mut(group).ok_or_else(list_assignment)? += 1;
        }

        for group in 1..groups as usize {
            let mut means = [0.0_f64; SUM_ROWS];
            for (row, totals) in sums.iter().enumerate() {
                let total = totals.get(group).copied().ok_or_else(list_index)?;
                // x[g]>0 is false for a NaN total, which then stays NaN.
                means[row] = if total > 0.0 {
                    let count = counts.get(group).copied().unwrap_or(0);
                    if count == 0 {
                        return Err(zero_owned("float division by zero".to_owned()));
                    }
                    round_f32(total / count as f64)?
                } else {
                    total
                };
            }
            let (mean, threshold_mean, word_mean) = (means[0], means[1], means[2]);
            let mut gate = threshold_scan(mean)?;
            if gate < DEFAULT_GATE {
                gate -= int_of_float(scale * threshold_mean)?;
                if input.mode <= CUT_MODE
                    && word_mean < f64::from(subscript(&POST_WL_CUT, group as i64)?)
                {
                    gate -= 1;
                }
                gate = gate.max(minimum);
            }
            if gate < DEFAULT_GATE {
                gate = (gate + i64::from(subscript(offsets, group as i64)?)).clamp(0, DEFAULT_GATE);
            }
            out[channel][group] = gate;
        }
    }
    Ok(out)
}

/// `next((i for i in range(15,-1,-1) if a>t['threshold'][i]),15)` (`:37`).
///
/// A NaN metric compares false against every row, so the scan falls through to
/// the default exactly as the generator expression does.
fn threshold_scan(mean: f64) -> EncoderResult<i64> {
    for index in (0..=THRESHOLD_SCAN_TOP).rev() {
        if mean > f64::from(subscript(&POST_THRESHOLD, index)?) {
            return Ok(index);
        }
    }
    Ok(DEFAULT_GATE)
}
