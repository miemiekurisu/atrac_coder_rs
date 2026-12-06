//! Extra noise side record writer, 1:1 with native_noise_control.py (native
//! 272d29..272d35, 27958c..2795a2, 292b70..292bd2).
//!
//! The reference also rejects non-integer fields; every field is an i64 in
//! Rust, so that guard is structurally satisfied and only the syntax domain
//! needs an explicit check.

use super::bits::write_bits;
use crate::atrac3plus::encoder::error::{value, EncoderResult};

/// initialize_extra_noise: a fresh channel unit clears all three fields.
pub fn initialize_extra_noise() -> (i64, i64, i64) {
    (0, 0, 0)
}

/// validate_noise_record: keep the record inside the native syntax domain.
pub fn validate_noise_record(record: (i64, i64, i64)) -> EncoderResult<(i64, i64, i64)> {
    let (active, exponent, index) = record;
    if !matches!(active, 0 | 1) || !(0..=15).contains(&exponent) || !(0..=15).contains(&index) {
        return Err(value("extra noise record outside syntax domain"));
    }
    Ok(record)
}

/// extra_noise_cost: nine bits when active, one bit otherwise.
pub fn extra_noise_cost(record: (i64, i64, i64)) -> EncoderResult<i64> {
    let (active, ..) = validate_noise_record(record)?;
    Ok(if active != 0 { 9 } else { 1 })
}

/// write_extra_noise: budget bound first, then the one plus four plus four
/// field layout.  The negative position guard of the reference is vacuous for
/// an unsigned Rust cursor.
pub fn write_extra_noise(
    buffer: &mut [u8],
    position: usize,
    record: (i64, i64, i64),
) -> EncoderResult<usize> {
    let (active, exponent, index) = validate_noise_record(record)?;
    let width = extra_noise_cost(record)?;
    if position as i64 + width > buffer.len() as i64 * 8 {
        return Err(value("extra noise record exceeds frame budget"));
    }
    let mut pos = write_bits(buffer, position, active, 1)?;
    if active != 0 {
        pos = write_bits(buffer, pos, exponent, 4)?;
        pos = write_bits(buffer, pos, index, 4)?;
    }
    Ok(pos)
}
