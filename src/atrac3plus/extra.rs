//! ATRAC3plus (R179 reference) decoder side: extra time-domain noise.
//!
//! 1:1 port of `native_extra_noise.py` and the reader half of
//! `native_noise_control.py` (native 292be0..292c45 / 283ac0..283b78).

use crate::atrac3plus::bits::{CoreResult, Frame};
use crate::atrac3plus::common::domain;
use crate::atrac3plus::common::f32r;
use crate::atrac3plus::tables::{EXTRA_INDICES, EXTRA_VALUES};
use crate::atrac3plus::tone::TimeBands;
use crate::atrac3plus::transform::Band128;

/// `native_noise_control.read_extra_noise` + `validate_noise_record`.
pub fn read_extra_noise(
    frame: &Frame,
    position: usize,
) -> CoreResult<(Option<(i64, i64, i64)>, usize)> {
    let (active, next) = frame.read_logical(position, 1)?;
    if active == 0 {
        return Ok((None, next));
    }
    let (exponent, next) = frame.read_logical(next, 4)?;
    let (index, next) = frame.read_logical(next, 4)?;
    if !(active == 1 && exponent <= 15 && index <= 15) {
        return Err(domain("extra noise record outside syntax domain"));
    }
    Ok((
        Some((i64::from(active), i64::from(exponent), i64::from(index))),
        next,
    ))
}

/// `native_extra_noise.parse_extra_noise`: drops the active bit.
pub fn parse_extra_noise(
    frame: &Frame,
    position: usize,
) -> CoreResult<(Option<(i64, i64)>, usize)> {
    let (record, next) = read_extra_noise(frame, position)?;
    Ok((record.map(|(_, exponent, index)| (exponent, index)), next))
}

/// `native_extra_noise.add_extra_noise`: x87 PC=53 scale, add, store binary32.
pub fn add_extra_noise(
    bands: &[Band128; 16],
    exponent: i64,
    index: i64,
) -> CoreResult<([Band128; 16], i64)> {
    if !(0 <= exponent && exponent <= 15) || !(0 <= index && index <= 31) {
        return Err(domain("extra noise parameters"));
    }
    if index as usize + 16 > EXTRA_INDICES.len() {
        return Err(domain("extra noise geometry"));
    }
    let scale = (1i64 << exponent) as f64;
    let mut out = [[0.0f32; 128]; 16];
    for band in 0..16usize {
        let source = EXTRA_INDICES[index as usize + band] as usize;
        if source + 128 > EXTRA_VALUES.len() {
            return Err(domain("extra noise geometry"));
        }
        for i in 0..128usize {
            out[band][i] =
                f32r(f64::from(bands[band][i]) + scale * f64::from(EXTRA_VALUES[source + i]));
        }
    }
    Ok((out, index + 16))
}

/// `native_extra_noise.add_stereo_extra_noise`: one shared index sequence.
pub fn add_stereo_extra_noise(
    stereo: &TimeBands,
    params: Option<(i64, i64)>,
) -> CoreResult<TimeBands> {
    let Some((exponent, index)) = params else {
        return Ok(*stereo);
    };
    if !(0 <= index && index <= 15) {
        return Err(domain("extra noise initial index"));
    }
    let (left, next) = add_extra_noise(&stereo[0], exponent, index)?;
    let (right, _) = add_extra_noise(&stereo[1], exponent, next)?;
    Ok([left, right])
}
