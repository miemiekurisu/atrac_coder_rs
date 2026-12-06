//! Port of native_gain_envelope.py: gain curve construction and final record
//! emission, native 0x29b52c..0x29b65c and 0x29b7bf..0x29b81e.
//!
//! The frozen module says at native_gain_envelope.py:2-5 that the intervening
//! 0x29bdd0 curve correction and the caller candidate scheduling are separate
//! and deliberately not implemented there, and that no capture files are read.
//! Both hold: this port is pure integer curve algebra plus the one binary32
//! peak rescale, and the curve correction arrives separately as
//! [`super::gain_curve`].
//!
//! Python semantics reproduced exactly:
//!
//! * `accumulate` is a *reverse* suffix sum written in place, so element `i`
//!   ends up holding the sum of the original tail from `i` (native_gain_envelope.py:9-12);
//! * the forward walk starts at `k = 0` and the reverse walk at `k = 32`, and
//!   neither one resets between candidates, so overlapping candidates stack
//!   (native_gain_envelope.py:18-23);
//! * `offset = curve[32]` is subtracted from *every* point, which is what makes
//!   the returned curve end at zero (native_gain_envelope.py:24-25) while `f`
//!   and `r` are handed back unshifted;
//! * `emit_records` compares neighbouring points over `range(32)` only, and the
//!   overflow escape hatch stays an `AssertionError` because the reference
//!   leaves recovery to `native_gain_schedule.finish_curve`
//!   (native_gain_envelope.py:29-30);
//! * `compensated_peak` rounds the running maximum, not every candidate: `m`
//!   starts rounded and only the branch that accepts a larger raw `ldexp`
//!   result re-rounds (native_gain_envelope.py:45-49).

use super::gain_candidates::{b_bits, f_bits};
use super::gain_control::gain_level_index;
use super::transcendental::ldexp;
use crate::atrac3plus::encoder::error::{assertion_owned, value, EncoderResult};

/// `curve=[0]*33` and the three `len(curve) != 33` guards.
pub const CURVE_POINTS: usize = 33;
/// `len(peaks) != 32` and the `range(32)` transition scan.
pub const PEAK_CELLS: usize = 32;
/// `0 <= i <= 32` for a candidate position (native_gain_envelope.py:16).
pub const MAX_POSITION: i64 = 32;
/// `len(positions) > 7` in `emit_records` (native_gain_envelope.py:30).
pub const MAX_TRANSITIONS: usize = 7;
/// Clamped exponent bounds of `normalize_clip`: `min(9, max(-6, v - last))`.
pub const EXPONENT_LOW: i64 = -6;
/// Upper clamped exponent of `normalize_clip`.
pub const EXPONENT_HIGH: i64 = 9;

/// `accumulate`, native_gain_envelope.py:8-12: in place reverse suffix sum.
pub fn accumulate(values: &[i64]) -> Vec<i64> {
    let mut running = values.to_vec();
    let mut total = 0i64;
    let mut index = running.len();
    while index > 0 {
        index -= 1;
        total += running[index];
        running[index] = total;
    }
    running
}

/// `merge_curve`, native_gain_envelope.py:14-25.
///
/// Returns `(curve, forward_accumulated, reverse_accumulated)`, matching the
/// `tuple(v-offset for v in curve), tuple(f), tuple(r)` tail.
pub fn merge_curve(
    forward_positions: &[i64],
    forward_levels: &[i64],
    reverse_positions: &[i64],
    reverse_levels: &[i64],
) -> EncoderResult<(Vec<i64>, Vec<i64>, Vec<i64>)> {
    if forward_positions.len() != forward_levels.len()
        || reverse_positions.len() != reverse_levels.len()
    {
        return Err(value("candidate geometry"));
    }
    if forward_positions
        .iter()
        .chain(reverse_positions.iter())
        .any(|position| !(0..=MAX_POSITION).contains(position))
    {
        return Err(value("position"));
    }
    let forward = accumulate(forward_levels);
    let reverse = accumulate(reverse_levels);
    let mut curve = vec![0i64; CURVE_POINTS];
    let mut index = 0i64;
    for (position, value) in forward_positions.iter().zip(forward.iter()) {
        while index <= *position {
            curve[index as usize] += *value;
            index += 1;
        }
    }
    let mut index = MAX_POSITION;
    for (position, value) in reverse_positions.iter().zip(reverse.iter()) {
        while index >= *position {
            curve[index as usize] += *value;
            index -= 1;
        }
    }
    // 0x22c aliases curve[32].
    let offset = curve[32];
    Ok((
        curve.iter().map(|entry| *entry - offset).collect(),
        forward,
        reverse,
    ))
}

/// `emit_records`, native_gain_envelope.py:27-31.
///
/// `AssertionError` becomes [`EncoderError`](crate::atrac3plus::encoder::error::EncoderError)
/// with the reference message verbatim: the frozen module refuses more than
/// seven transitions rather than inventing an overflow encoding here.
pub fn emit_records(curve: &[i64]) -> EncoderResult<(Vec<i64>, Vec<i64>)> {
    if curve.len() != CURVE_POINTS {
        return Err(value("curve geometry"));
    }
    let positions: Vec<i64> = (0..PEAK_CELLS as i64)
        .filter(|index| curve[*index as usize] != curve[*index as usize + 1])
        .collect();
    if positions.len() > MAX_TRANSITIONS {
        return Err(assertion_owned(
            "gain record emission requires <=7 transitions; native_gain_schedule.finish_curve owns overflow recovery"
                .to_string(),
        ));
    }
    let levels = positions
        .iter()
        .map(|index| gain_level_index(curve[*index as usize]))
        .collect();
    Ok((positions, levels))
}

/// `normalize_clip`, native_gain_envelope.py:33-38: normalise the last point,
/// clamp the signed exponents and count the changes.
pub fn normalize_clip(curve: &[i64]) -> EncoderResult<(Vec<i64>, i64)> {
    if curve.len() != CURVE_POINTS {
        return Err(value("curve geometry"));
    }
    let last = curve[curve.len() - 1];
    let out: Vec<i64> = curve
        .iter()
        .map(|value| EXPONENT_HIGH.min(EXPONENT_LOW.max(*value - last)))
        .collect();
    let changes = out
        .iter()
        .zip(out.iter().skip(1))
        .filter(|(left, right)| left != right)
        .count() as i64;
    Ok((out, changes))
}

/// `f = lambda x: struct.unpack("<f", struct.pack("<f", x))[0]`,
/// native_gain_envelope.py:44.
fn round_binary32(value: f64) -> EncoderResult<f64> {
    f_bits(b_bits(value)?)
}

/// `compensated_peak`, native_gain_envelope.py:40-49: the maximum of 32 peaks
/// scaled by the gain exponent.
pub fn compensated_peak(peaks: &[f64], curve: &[i64]) -> EncoderResult<f64> {
    if peaks.len() != PEAK_CELLS
        || curve.len() != CURVE_POINTS
        || curve
            .iter()
            .any(|value| !(EXPONENT_LOW..=EXPONENT_HIGH).contains(value))
    {
        return Err(value("curve geometry"));
    }
    let mut maximum = round_binary32(ldexp(peaks[0], curve[0])?)?;
    for index in 1..PEAK_CELLS {
        let value = ldexp(peaks[index], curve[index])?;
        if value > maximum {
            maximum = round_binary32(value)?;
        }
    }
    Ok(maximum)
}
