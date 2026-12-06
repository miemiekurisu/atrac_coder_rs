//! Port of `native_quantizer.py`.
//!
//! Native 2a21bd SIMD spectral quantizer.  The reference records the two
//! observed regions: 2a21cc..2a21ff rounds the x87 product to binary32 and
//! fetches the scale from a table, and 2a2217..2a2240 applies the sign mask,
//! the threshold gate, the nearest-even SSE conversion and the signed 16-bit
//! saturation.  Both regions are reproduced below at the same boundaries.
//!
//! The scales and thresholds the reference reads from `quant_scale.bin` and
//! `quant_threshold.bin` are baked as [`QUANT_SCALE_BIN`] and
//! [`QUANT_THRESHOLD_BIN`].

use crate::atrac3plus::encoder::error::{value, EncoderResult};
use crate::atrac3plus::encoder::tables::{blob, QUANT_SCALE_BIN, QUANT_THRESHOLD_BIN};

use super::{f32_at, round32};

/// Number of quantizer scales, `struct.unpack('<8f', quant_scale.bin)`.
const SCALES: usize = 8;
/// Thresholds per wordlength: `thresholds[16 * wordlength + threshold_index]`.
const THRESHOLDS_PER_WORDLENGTH: usize = 16;
/// Wordlength floor the reference validates.
const MIN_WORDLENGTH: i64 = 1;
/// Wordlength ceiling the reference validates.
const MAX_WORDLENGTH: i64 = 7;
/// Largest threshold index the reference validates.
const MAX_THRESHOLD_INDEX: i64 = 15;
/// Signed 16-bit saturation bounds of a quantized coefficient.
const COEFFICIENT_MIN: i64 = -32_768;
/// Upper saturation bound, `32767`.
const COEFFICIENT_MAX: i64 = 32_767;
/// Low edge of the range the SSE conversion accepts.
const CONVERT_MIN: f64 = -2_147_483_648.0;
/// Exclusive high edge of the range the SSE conversion accepts.
const CONVERT_MAX: f64 = 2_147_483_648.0;

/// `load_quant_tables()[0]`: the eight per-wordlength scales.
fn scales() -> [f64; SCALES] {
    let raw = blob(QUANT_SCALE_BIN);
    let mut out = [0.0f64; SCALES];
    for (index, slot) in out.iter_mut().enumerate() {
        *slot = f32_at(raw, index);
    }
    out
}

/// `load_quant_tables()[1]`: the 128 threshold values.
fn thresholds() -> [f64; SCALES * THRESHOLDS_PER_WORDLENGTH] {
    let raw = blob(QUANT_THRESHOLD_BIN);
    let mut out = [0.0f64; SCALES * THRESHOLDS_PER_WORDLENGTH];
    for (index, slot) in out.iter_mut().enumerate() {
        *slot = f32_at(raw, index);
    }
    out
}

/// `quantize_unit`: quantize one normalized spectral unit.
///
/// `values` is already-normalized spectrum, not raw MDCT output or PCM, which is
/// what the reference docstring requires of its caller.  Each value is rounded
/// to binary32, gated against the threshold `cut`, scaled, converted with
/// round-half-to-even, and saturated to a signed 16-bit coefficient.
///
/// The reference raises `ValueError` for an unvalidated geometry, a
/// non-finite or negative threshold multiplier, and a non-finite input value;
/// all three shapes are preserved.
pub fn quantize_unit(
    values: &[f64],
    wordlength: i64,
    threshold_index: i64,
    threshold_multiplier: f64,
) -> EncoderResult<Vec<i64>> {
    // if not 1<=wordlength<=7 or not 0<=threshold_index<=15 or len(values) not in (16,32,64,128):
    //     raise ValueError('unverified geometry')
    if !(MIN_WORDLENGTH..=MAX_WORDLENGTH).contains(&wordlength)
        || !(0..=MAX_THRESHOLD_INDEX).contains(&threshold_index)
        || !matches!(values.len(), 16 | 32 | 64 | 128)
    {
        return Err(value("unverified geometry"));
    }
    // if not math.isfinite(threshold_multiplier) or threshold_multiplier<0
    if !threshold_multiplier.is_finite() || threshold_multiplier < 0.0 {
        return Err(value("unverified threshold multiplier"));
    }
    let scales = scales();
    let thresholds = thresholds();
    // cut=f32(f32(threshold_multiplier)*thresholds[16*wordlength+threshold_index])
    let row = usize::try_from(wordlength).map_err(|_| value("unverified geometry"))?
        * THRESHOLDS_PER_WORDLENGTH
        + usize::try_from(threshold_index).map_err(|_| value("unverified geometry"))?;
    let cut = round32(round32(threshold_multiplier) * thresholds[row]);
    let scale = scales[usize::try_from(wordlength).map_err(|_| value("unverified geometry"))?];
    let mut out = Vec::with_capacity(values.len());
    for item in values {
        // if not math.isfinite(v):raise ValueError('nonfinite input not verified')
        if !item.is_finite() {
            return Err(value("nonfinite input not verified"));
        }
        let sample = round32(*item);
        // n=f32(v*scale) if abs(v)>=cut else 0.0
        let product = if sample.abs() >= cut {
            round32(sample * scale)
        } else {
            0.0
        };
        // if not -2147483648<=n<2147483648:raise ValueError('unverified conversion overflow')
        if !(CONVERT_MIN..CONVERT_MAX).contains(&product) {
            return Err(value("unverified conversion overflow"));
        }
        // out.append(max(-32768,min(32767,round(n))))
        out.push(COEFFICIENT_MIN.max(COEFFICIENT_MAX.min(product.round_ties_even() as i64)));
    }
    Ok(out)
}
