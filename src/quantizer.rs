//! Reference LP2 native group quantizer helpers.
//!
//! 1:1 Rust port of the frozen pure-Python reference modules
//! `ref_x87_group_quantizer`, `ref_x87_residual_accumulator`,
//! `ref_x87_scale_selector` (+0x16E00 / +0x17010) and
//! `ref_simd_quantizer` (+0x142A0).
//!
//! Every 80-bit intermediate is carried in [`F80`] so that rounding matches
//! the x87 extended-precision arithmetic the reference models with
//! `np.longdouble`.  float32 narrowing happens exactly where the reference
//! writes an `np.float32`.

use crate::f80::F80;
use crate::tables;
use crate::tables2;

/// 12582912.0 widened to x87 (reference `MAGIC`).
fn magic() -> F80 {
    F80::from_f32_bits(tables2::MAGIC_F32_BITS)
}

/// float32 1e10 widened to x87 (reference `INITIAL_BEST`).
fn initial_best() -> F80 {
    F80::from_f32_bits(tables2::INITIAL_BEST_F32_BITS)
}

/// Reference `_i16`: low 16 bits of a float32 word, sign extended.
fn i16(low_word: u32) -> i32 {
    let v = low_word & 0xffff;
    if v < 32768 {
        v as i32
    } else {
        v as i32 - 65536
    }
}

/// Shared body of `raw_scale_word` / `scale_factor_raw`; the two reference
/// entry points differ only in the text of their range errors.
fn scale_word(tier: usize, level: i32, simd: bool) -> Result<u32, String> {
    let tier_ok = (1..=7).contains(&tier);
    let level_ok = (0..=63).contains(&level);
    if !(tier_ok && level_ok) {
        return Err(if simd {
            "tier must be 1..7, level 0..63".to_string()
        } else {
            "scale factor tier 1..7, level 0..63".to_string()
        });
    }
    let t = ((level as i64 * 43) << 16) as u32;
    let ix = 3 * ((t >> 23) as i32 + tier as i32) - level;
    let raw = if ix < 0 || ix as usize >= tables::RAW_SCALE.len() {
        return Err(if simd {
            format!("scale LUT index out of range: {ix}")
        } else {
            format!("original scale table out of range: {ix}")
        });
    } else {
        tables::RAW_SCALE[ix as usize]
    };
    Ok(raw.wrapping_sub(t & 0x7F80_0000))
}

/// `ref_x87_residual_accumulator.raw_scale_word`.
pub fn raw_scale_word(tier: usize, level: i32) -> Result<u32, String> {
    scale_word(tier, level, false)
}

/// `ref_simd_quantizer.scale_factor_raw` (same arithmetic, own errors).
pub fn scale_factor_raw(tier: usize, level: i32) -> Result<u32, String> {
    scale_word(tier, level, true)
}

/// Reference `_scale_index`: native +0x169B0 peak word -> scale level.
pub fn scale_index(words: &[u32; 4]) -> i32 {
    let peak = words.iter().map(|v| v.wrapping_mul(2)).max().unwrap_or(0);
    let low = peak & 0x00FF_FFFF;
    let high = peak >> 24;
    let mut n = (i64::from(high) * 3 - 0x16c) as u32;
    if low >= 0x0096_5fea {
        n = n.wrapping_add(1);
    }
    if low < 0x0042_8a30 {
        n = n.wrapping_sub(1);
    }
    if n <= 63 {
        n as i32
    } else {
        0
    }
}

/// Reference `select_scale_level` (native +0x16E00).
///
/// `None` mirrors the reference returning `None` when no candidate level is
/// accepted; the caller (`quantize_four`) then fails just like the reference
/// does when it feeds `None` to `raw_scale_word`.
pub fn select_scale_level(tier: usize, coeff: &[f32; 4]) -> Result<Option<i32>, String> {
    if !(2..=7).contains(&tier) {
        return Err("tested tiers 2..7".to_string());
    }
    let mut words = [0u32; 4];
    for j in 0..4 {
        words[j] = coeff[j].to_bits();
    }
    let start = scale_index(&words);
    let upper = std::cmp::min(start + 3, 64);
    let mut best = initial_best();
    let mut chosen: Option<i32> = None;
    for lv in (start..=upper - 1).rev() {
        let word = raw_scale_word(tier, lv)?;
        let scale = F80::from_f32(f32::from_bits(word));
        let mut max_fract = 0f32;
        let mut orbits: i32 = 0;
        for value in coeff {
            let precise = F80::from_f32(*value) * scale;
            let magicplus = (magic() + precise).to_f32_bits();
            let q = i16(magicplus);
            orbits |= q;
            let remainder = (precise - F80::from_i32(q)).abs();
            if F80::from_f32(max_fract) < remainder {
                max_fract = remainder.to_f32();
            }
        }
        if !(scale * best > F80::from_f32(max_fract)) {
            continue;
        }
        best = F80::from_f32(max_fract) / scale;
        let mut current = lv;
        if orbits & 1 != 0 {
            chosen = Some(current);
            continue;
        }
        while current < 61 {
            orbits >>= 1;
            current += 3;
            if orbits & 1 != 0 {
                break;
            }
        }
        chosen = Some(current);
    }
    Ok(chosen)
}

/// Output of the +0x16D40 four-coefficient group quantizer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GroupQuant {
    /// Encoded bit cost, including the 12-bit scale header.
    pub bits: i32,
    /// Selected scale level.
    pub level: i32,
    /// Raw unsigned symbol words for the four coefficients.
    pub symbols: [u32; 4],
    /// Reconstruction residuals written back to the spectrum.
    pub residual: [f32; 4],
}

/// Reference `quantize_four`: quantize exactly one 4-coefficient group.
pub fn quantize_four(tier: usize, coeff: &[f32; 4]) -> Result<GroupQuant, String> {
    let lv = match select_scale_level(tier, coeff)? {
        Some(lv) => lv,
        None => return Err("no scale level accepted".to_string()),
    };
    let raw = raw_scale_word(tier, lv)?;
    let scale = f32::from_bits(raw);
    let inv_f32 = (F80::from_i32(1) / F80::from_f32(scale)).to_f32();
    let mask = tables2::code_symbol_mask(tier) as i32;
    let mut symbols = [0u32; 4];
    let mut residual = [0f32; 4];
    let mut bits = 12i32;
    for j in 0..4 {
        let v = coeff[j];
        let mult = F80::from_f32(scale) * F80::from_f32(v);
        let scratch = (mult + magic()).to_f32_bits();
        let intval = i16(scratch);
        let sym = intval & mask;
        symbols[j] = sym as u32;
        bits += tables2::code_length(tier, sym as usize) as i32;
        let restored = F80::from_i32(intval) * F80::from_f32(inv_f32);
        residual[j] = (F80::from_f32(v) - restored).to_f32();
    }
    Ok(GroupQuant {
        bits,
        level: lv,
        symbols,
        residual,
    })
}

/// Reference `update_band(..., return_bits=True)`: float32 words in, float32
/// words out.  `prior` holds the existing spectrum as raw float32 words.
pub fn update_band_words(
    tier: usize,
    level: i32,
    coeff: &[i32],
    prior: &[u32],
) -> Result<Vec<u32>, String> {
    let b = match tables2::valid_tier_bits(tier) {
        Some(b) => b,
        None => return Err("this callback tier must be 3,5,7".to_string()),
    };
    if coeff.is_empty() || coeff.len() > 4 {
        return Err("expected 1..4 quantized coefficients".to_string());
    }
    if prior.len() != coeff.len() {
        return Err("mismatched prior".to_string());
    }
    let scale_bits = raw_scale_word(tier, level)?;
    let scale = f32::from_bits(scale_bits);
    let reciprocal = F80::from_i32(1) / F80::from_f32(scale);
    let threshold = 1i32 << (b - 1);
    let wrap = 1i32 << b;
    let mut result = vec![0u32; coeff.len()];
    for (i, c) in coeff.iter().enumerate() {
        let mut v = *c;
        if v >= threshold {
            v -= wrap;
        }
        let tmp = F80::from_i32(v) * reciprocal;
        let tmp = tmp + F80::from_f32_bits(prior[i]);
        result[i] = tmp.to_f32_bits();
    }
    Ok(result)
}

/// Reference `update_band(..., return_bits=False)`.
pub fn update_band(
    tier: usize,
    level: i32,
    coeff: &[i32],
    prior: &[f32],
) -> Result<Vec<f32>, String> {
    let prior_bits: Vec<u32> = prior.iter().map(|v| v.to_bits()).collect();
    let out = update_band_words(tier, level, coeff, &prior_bits)?;
    Ok(out.iter().map(|w| f32::from_bits(*w)).collect())
}

/// Reference `estimate_native_simd`: native +0x142A0 SSE bit-cost callback.
///
/// Multiplication and addition stay separate float32 operations, matching
/// `mulps`/`addps` with the default MXCSR rounding mode.
pub fn estimate_native_simd(
    tier: usize,
    level: i32,
    width: usize,
    values: &[f32],
) -> Result<i64, String> {
    if width != 8 && (width < 16 || width % 16 != 0) {
        return Err("native callback expects width 8 or a multiple of 16".to_string());
    }
    if !(1..=7).contains(&tier) {
        return Err("tier must be 1..7".to_string());
    }
    if values.len() < width {
        return Err("insufficient coefficients".to_string());
    }
    let rawscale = scale_factor_raw(tier, level)?;
    let scale = f32::from_bits(rawscale);
    let magic = tables2::MAGIC_F32;
    let mut rounded = vec![0f32; width];
    for (slot, value) in rounded.iter_mut().zip(values.iter()) {
        let scaled = *value * scale;
        *slot = scaled + magic;
    }
    if tier == 1 {
        let mut total: i64 = 6;
        let mut p = 0;
        while p < width {
            let mut bits = 0usize;
            for i in 0..4 {
                let unequal = rounded[p + i] != magic;
                bits |= (unequal as usize) << i;
            }
            total += i64::from(tables2::NONZERO_LUT[bits]);
            p += 4;
        }
        return Ok(total);
    }
    let mask = tables2::coeff_mask(tier);
    let mut total: i64 = 6;
    for word in &rounded {
        let index = (word.to_bits() & mask) as usize;
        total += i64::from(tables2::code_length(tier, index) as u32);
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_word_matches_known_levels() {
        // level 0 keeps the raw table entry untouched.
        assert_eq!(raw_scale_word(1, 0).unwrap(), tables::RAW_SCALE[3]);
        // t = 0 for level 0 so the exponent subtraction is a no-op.
        assert_eq!(raw_scale_word(7, 0).unwrap(), tables::RAW_SCALE[21]);
        assert!(raw_scale_word(0, 0).is_err());
        assert!(raw_scale_word(1, 64).is_err());
        assert_eq!(
            scale_factor_raw(0, 0).unwrap_err(),
            "tier must be 1..7, level 0..63"
        );
        assert_eq!(
            raw_scale_word(0, 0).unwrap_err(),
            "scale factor tier 1..7, level 0..63"
        );
    }

    #[test]
    fn i16_sign_extends_only_low_half() {
        assert_eq!(i16(0x4B40_0005), 5);
        assert_eq!(i16(0x4B40_FFFF), -1);
        assert_eq!(i16(0x4B40_8000), -32768);
    }

    #[test]
    fn simd_estimator_matches_tier1_lut_path() {
        // With scale 1.0 (level 0, tier 3) the rounded words are MAGIC+v, so
        // the tier-1 mask simply reports which lanes were non-zero.
        let values = [0f32, 1.0, 0f32, -3.0, 0f32, 0f32, 0f32, 0f32];
        let tier1 = estimate_native_simd(1, 0, 8, &values).unwrap();
        assert_eq!(
            tier1,
            6 + i64::from(tables2::NONZERO_LUT[0b1010]) + i64::from(tables2::NONZERO_LUT[0])
        );
    }

    #[test]
    fn group_quantizer_is_deterministic_and_bounded() {
        let group = [12.5f32, -3.25, 0.0, 44.0];
        let first = quantize_four(3, &group).unwrap();
        let second = quantize_four(3, &group).unwrap();
        assert_eq!(first, second);
        assert!(first.bits >= 12);
        for tier in 2..=7 {
            let q = quantize_four(tier, &group).unwrap();
            let mask = tables2::code_symbol_mask(tier) as u32;
            for sym in q.symbols {
                assert!(sym <= mask);
            }
        }
    }

    #[test]
    fn update_band_rejects_invalid_tiers() {
        assert_eq!(
            update_band(4, 3, &[1], &[0.0]).unwrap_err(),
            "this callback tier must be 3,5,7"
        );
        assert_eq!(
            update_band_words(3, 3, &[1, 2], &[0]).unwrap_err(),
            "mismatched prior"
        );
    }
}
