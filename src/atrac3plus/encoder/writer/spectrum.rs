//! Quantized spectral coefficient writer, 1:1 with the encoder half of
//! native_spectrum.py (native 293160).
//!
//! Descriptor geometry comes from the baked encoder books instead of
//! encoder_books.json, so the writer performs no file IO.

use super::bits::{python_slot, tuple_index_error, write_bits};
use crate::atrac3plus::encoder::error::{value, value_owned, EncoderResult};
use crate::atrac3plus::spectrum::Descriptor;

/// encode_quantized_unit: pack lanes into a codebook symbol, emit the group
/// presence bit, the codeword and the separate sign bits.
pub fn encode_quantized_unit(
    buffer: &mut [u8],
    position: usize,
    values: &[i64],
    descriptor: &Descriptor,
    codebook: &[i64],
) -> EncoderResult<usize> {
    let lanes = i64::try_from(descriptor.lanes).unwrap_or(i64::MAX);
    let group = i64::try_from(descriptor.group).unwrap_or(i64::MAX);
    let bits = i64::from(descriptor.bits);
    let lane_domain = 1i64 << descriptor.shift.min(62);
    let separate = descriptor.separate_sign;
    let mask = descriptor.mask;
    let length_domain = i64::try_from(values.len()).unwrap_or(i64::MAX);
    if lanes != lane_domain
        || !matches!(group, 1 | 2 | 4)
        || !matches!(separate, 0 | 1)
        || mask != (1i64 << bits.min(62)) - 1
        || !matches!(length_domain, 16 | 32 | 64 | 128)
        || length_domain % (lanes * group) != 0
    {
        return Err(value("unverified descriptor geometry"));
    }
    let half = 1i64
        .checked_shl((bits - 1) as u32)
        .ok_or_else(|| value("negative shift count"))?;
    let signed_low = -half;
    let signed_high = half;
    let step = lanes as usize * group as usize;
    let lane_width = lanes as usize;
    let mut pos = position;
    for start in (0..values.len()).step_by(step) {
        let mut packed: Vec<(i64, i64, i64)> = Vec::with_capacity(group as usize);
        for lane in 0..group {
            let offset = start + lane as usize * lane_width;
            let window = &values[offset..offset + lane_width];
            let mut symbol = 0i64;
            let mut sign = 0i64;
            let mut counted = 0i64;
            for value in window {
                let magnitude = if separate != 0 {
                    let magnitude = value.abs();
                    if magnitude > mask {
                        return Err(value_owned("unverified magnitude".to_string()));
                    }
                    if magnitude != 0 {
                        sign = (sign << 1) | i64::from(*value < 0);
                        counted += 1;
                    }
                    magnitude
                } else {
                    if !(signed_low..signed_high).contains(value) {
                        return Err(value_owned("unverified signed lane".to_string()));
                    }
                    value & mask
                };
                symbol = (symbol << bits) | magnitude;
            }
            packed.push((symbol, sign, counted));
        }
        if group != 1 {
            let present = packed.iter().any(|(symbol, ..)| *symbol != 0);
            pos = write_bits(buffer, pos, i64::from(present), 1)?;
            if !present {
                continue;
            }
        }
        for (symbol, sign, counted) in packed {
            let slot = python_slot(codebook.len(), symbol).ok_or_else(tuple_index_error)?;
            let entry = codebook[slot];
            let width = (entry >> 16) & 255;
            let code = entry & 65_535;
            if !(1..=12).contains(&width) {
                return Err(value("unverified native codeword length"));
            }
            pos = write_bits(buffer, pos, code, width)?;
            if separate != 0 && counted != 0 {
                pos = write_bits(buffer, pos, sign, counted)?;
            }
        }
    }
    Ok(pos)
}
