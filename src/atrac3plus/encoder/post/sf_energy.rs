//! Port of `native_post_budget.py:60` `sf_energy_candidate` and of the
//! `native_post_budget.py:54` `_sse_sum` leaf it calls.
//!
//! Native `0x27e5xx` re-decides every scale-factor index by comparing the energy
//! the *quantized* coefficients actually carry against the energy of the raw
//! spectral span, then nudges the index up or down.  Four details of the frozen
//! expression decide the bit pattern and none of them are the obvious reading:
//!
//! * every `_sse_sum` lane is a binary32 running sum, but the outer product
//!   `e*=scaledown` / `e*=scaleup` in the two descent loops is a *plain* binary64
//!   multiply of a value that merely happens to have come from `f32`.  Rounding
//!   those multiplies changes the loop trip count, so only the sites written as
//!   `f32(...)` in the reference get [`round_f32`].
//! * `zip(q,wave[off:off+n])` truncates to the shorter operand, so the injected
//!   noise row can be *shorter* than `n`; the later `_sse_sum(q)` sees that
//!   shortened row while `n` keeps the original length.  The port keeps both.
//! * `sft[ss]` is a JSON list subscript taken *after* `ss` may have been
//!   decremented below zero, so the wrap in [`subscript`] is load bearing -- a
//!   Rust slice index would panic where Python silently reads from the end.
//! * `if m and abs_sum` is truthiness on two floats: `0.0` and `-0.0` are false,
//!   NaN is true, and a NaN therefore takes the division path -- where a zero
//!   `m*fac` divisor raises `ZeroDivisionError` in the reference and has to here.
//!
//! The reference also folds a per-band noise row into the coefficients when
//! `mode<=23 and j>=2`.  The scale is `lev/(1<<shift)`: Python builds `1<<shift`
//! as an arbitrary precision integer and only *then* converts it for the
//! division, which is what turns `shift<0` into `ValueError('negative shift
//! count')` and `shift>1023` into `OverflowError('int too large to convert to
//! float')`.  [`shifted_one`] reproduces both edges instead of clamping them.

use crate::atrac3plus::encoder::error::{key_owned, overflow, value, zero_owned, EncoderResult};
use crate::atrac3plus::encoder::narrow::round_f32;
use crate::atrac3plus::encoder::sequence::{assign, clipped, subscript};
use crate::atrac3plus::encoder::tables::{
    POST_NOISE_LEVELS, POST_NOISE_WAVE, POST_SF_BAND, POST_SF_GROUP, POST_SF_SCALE, POST_SF_START,
    POST_WL_SCALE,
};

use super::coeff::UnitMap;
use super::tables::{energy_scales, geometry_span, WAVE_BAND_STRIDE, WAVE_MASK};

/// `_sse_sum` accumulator lanes.
const LANES: usize = 4;
/// Highest mode that still folds the per-band noise row (`:73`).
const NOISE_MODE_LIMIT: i64 = 23;
/// First quant unit that folds the noise row (`:73`).
const NOISE_UNIT_FLOOR: usize = 2;
/// Top of the scale-factor index (`:82`).
const SCALE_CEILING: i64 = 63;
/// Most scale-factor indices one unit may gain (`:87`).
const GAIN_LIMIT: i64 = 5;
/// Metric at or above which a rising unit is left alone (`:79`).
const RISE_METRIC: f64 = 6.0;
/// Ratio at or above which a rising unit is left alone (`:79`).
const RISE_RATIO: f64 = 0.5;
/// Metric above which the wide ratio band applies (`:86`).
const WIDE_METRIC: f64 = 3.0;
/// Upper edge of the wide ratio band (`:86`).
const WIDE_HIGH: f64 = 1.5;
/// Lower edge of the wide ratio band (`:86`).
const WIDE_LOW: f64 = 0.75;
/// Ratio above which a low-metric unit is nudged down (`:86`).
const NARROW_RATIO: f64 = 3.0;
/// Bias of an IEEE-754 binary64 exponent field.
const EXPONENT_BIAS: u64 = 1023;
/// Width of an IEEE-754 binary64 exponent field.
const EXPONENT_BITS: u32 = 52;
/// Largest `1 << shift` that still converts to a float (`:76`).
const MAX_SHIFT: i64 = 1023;

/// Everything `sf_energy_candidate` reads.
///
/// The reference takes fourteen positional parameters; grouping them keeps the
/// four `band`/`gain` lookups from being transposed at a call site, which is the
/// one mistake a positional call of that length invites.
#[derive(Clone, Copy, Debug)]
pub struct SfEnergyInput<'a> {
    /// Per-channel wordlengths, the frozen `wl`.
    pub wordlengths: &'a [Vec<i64>; 2],
    /// Scale-factor indices entering the pass, the frozen `sf`.  Copied, never
    /// mutated in place, exactly as `out=[list(x) for x in sf]` does.
    pub sf: &'a [Vec<i64>; 2],
    /// Per-channel quantized coefficients keyed by unit, the frozen `coeff`.
    pub coeff: &'a [UnitMap; 2],
    /// Raw spectral rows the target energy comes from, the frozen `raw`.
    pub raw: &'a [Vec<f64>; 2],
    /// Per-channel unit metrics, the frozen `metrics`.
    pub metrics: &'a [Vec<f64>; 2],
    /// Per-unit link flags, the frozen `linked`.
    pub linked: &'a [i64],
    /// Quant unit boundaries.
    pub geometry: &'a [usize],
    /// Codec mode.
    pub mode: i64,
    /// Last quant unit the pass visits, exclusive.
    pub units: usize,
    /// Per-channel per-band gain noise levels, the frozen `band_levels`.
    pub band_levels: &'a [Vec<i64>; 2],
    /// Per-band link flags, the frozen `band_link`.
    pub band_link: &'a [i64],
    /// Per-channel per-band gain exponents, the frozen `gain_exponents`.
    pub gain_exponents: &'a [Vec<i64>; 2],
    /// Units the seed budget left active, used only for the wave `seed`.
    pub active_units: usize,
}

/// `_sse_sum`: the four-lane binary32 sum, with or without squaring.
///
/// The squaring branch rounds the *product* (`f32(v*v)`); the absolute branch
/// takes `abs(v)` unrounded.  Both then round the lane update, and the tree fold
/// rounds each of its three additions.
pub fn sse_sum(values: &[f64], square: bool) -> EncoderResult<f64> {
    let mut lanes = [0.0_f64; LANES];
    for (offset, &value) in values.iter().enumerate() {
        let addend = if square {
            round_f32(value * value)?
        } else {
            value.abs()
        };
        let lane = offset % LANES;
        lanes[lane] = round_f32(lanes[lane] + addend)?;
    }
    let low = round_f32(lanes[0] + lanes[1])?;
    let high = round_f32(lanes[2] + lanes[3])?;
    round_f32(low + high)
}

/// `1 << shift` widened into the float the frozen division converts it to.
fn shifted_one(shift: i64) -> EncoderResult<f64> {
    if shift < 0 {
        return Err(value("negative shift count"));
    }
    if shift > MAX_SHIFT {
        return Err(overflow("int too large to convert to float"));
    }
    Ok(f64::from_bits(
        (u64::try_from(shift).unwrap_or(u64::MAX) + EXPONENT_BIAS) << EXPONENT_BITS,
    ))
}

/// `sf_energy_candidate`: the re-decided scale-factor indices.
pub fn sf_energy_candidate(input: &SfEnergyInput<'_>) -> EncoderResult<[Vec<i64>; 2]> {
    let start = i64::from(subscript(&POST_SF_START, input.mode)?);
    let scales = energy_scales();
    let (scale_up, scale_down, hi, lo) = (scales[0], scales[1], scales[2], scales[3]);
    let mut out = [input.sf[0].clone(), input.sf[1].clone()];
    // seed=sum(sum(row[:active_units]) for row in sf)&0x3fc (:65).  A slice
    // clamps, and the mask on a possibly negative total stays non-negative.
    let mut seed = 0_i64;
    for row in input.sf {
        seed += row.iter().take(input.active_units).sum::<i64>();
    }
    let seed = seed & WAVE_MASK;

    let units = i64::try_from(input.units).unwrap_or(i64::MAX);
    for unit in start..units.max(start) {
        let slot = usize::try_from(unit).unwrap_or(usize::MAX);
        for channel in 0..2 {
            // k=0 if ch==1 and linked[j]==1 else ch (:69)
            let source = if channel == 1 && subscript(input.linked, unit)? == 1 {
                0
            } else {
                channel
            };
            let word = subscript(&input.wordlengths[source], unit)?;
            if word <= 0 || subscript(&out[channel], unit)? <= 0 {
                continue;
            }
            // coeff[k] is a dict, so a dropped unit is a KeyError, not a zero.
            let cells = input.coeff[source]
                .get(&slot)
                .ok_or_else(|| key_owned(unit))?;
            let mut q: Vec<f64> = cells.iter().map(|&cell| cell as f64).collect();
            let count = q.len();
            let band = i64::from(subscript(&POST_SF_BAND, unit)?);
            if input.mode <= NOISE_MODE_LIMIT && slot >= NOISE_UNIT_FLOOR {
                let far = if subscript(input.band_link, band)? != 0 {
                    1 - channel
                } else {
                    channel
                };
                let level = f64::from(subscript(
                    &POST_NOISE_LEVELS,
                    subscript(
                        &input.band_levels[far],
                        i64::from(subscript(&POST_SF_GROUP, band)?),
                    )?,
                )?);
                if level > 0.0 {
                    let shift = word + subscript(&input.gain_exponents[far], band)?;
                    let factor = round_f32(level / shifted_one(shift)?)?;
                    let offset = (seed + WAVE_BAND_STRIDE * band) & WAVE_MASK;
                    let wave = clipped(
                        &POST_NOISE_WAVE,
                        &(
                            cell(offset),
                            cell(offset + i64::try_from(count).unwrap_or(i64::MAX)),
                        ),
                    );
                    // zip truncates: the new row is the shorter of the two.
                    q = q
                        .iter()
                        .zip(wave)
                        .map(|(&value, &noise)| {
                            let injected = round_f32(factor * f64::from(noise))?;
                            round_f32(value + injected)
                        })
                        .collect::<EncoderResult<Vec<f64>>>()?;
                }
            }

            let stored = subscript(&out[channel], unit)?;
            let old = stored;
            let mut index = stored;
            let factor = round_f32(
                f64::from(subscript(&POST_SF_SCALE, index)?)
                    * f64::from(subscript(&POST_WL_SCALE, word)?),
            )?;
            let span = geometry_span(input.geometry, slot)?;
            let energy = round_f32(sse_sum(&q, true)? * factor * factor)?;
            let scale = f64::from(subscript(&POST_SF_SCALE, index)?);
            let target =
                round_f32(sse_sum(clipped(&input.raw[channel], &span), true)? * scale * scale)?;
            let metric = subscript(&input.metrics[source], unit)?;
            if energy == 0.0 || target == 0.0 {
                continue;
            }
            let absolute = sse_sum(&q, false)?;
            // Truthiness: 0.0 and -0.0 are false, NaN is true.
            let ratio = if metric != 0.0 && absolute != 0.0 {
                let head = round_f32(count as f64 * scale / absolute)?;
                let divisor = metric * factor;
                if divisor == 0.0 {
                    return Err(zero_owned("float division by zero".to_owned()));
                }
                round_f32(head / divisor)?
            } else {
                f64::INFINITY
            };
            let mut running = energy;
            if energy >= target {
                if metric >= RISE_METRIC && ratio >= RISE_RATIO {
                    continue;
                }
                while running > target && index > 0 {
                    running *= scale_down;
                    index -= 1;
                }
                if running < target * lo {
                    index += 1;
                }
            } else {
                while running < target && index < SCALE_CEILING {
                    running *= scale_up;
                    index += 1;
                }
                if running > target * hi {
                    index -= 1;
                }
                let wide_band = metric > WIDE_METRIC && (ratio > WIDE_HIGH || ratio < WIDE_LOW);
                if wide_band || (metric <= WIDE_METRIC && ratio > NARROW_RATIO) {
                    index -= 1;
                }
                index = old.max((old + GAIN_LIMIT).min(index));
            }
            assign(&mut out[channel], unit, index)?;
        }
    }
    Ok(out)
}

/// Widen a non-negative masked subscript into a slice index.
fn cell(index: i64) -> usize {
    usize::try_from(index).unwrap_or(usize::MAX)
}
