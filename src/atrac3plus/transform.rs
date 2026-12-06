//! ATRAC3plus inverse transform chain.
//!
//! 1:1 port of `native_transform.py`, `native_butterfly.py` and
//! `native_rotation.py` from the frozen R179 audit reference (native leaves
//! 29fc4d..2a0674).
//!
//! The reference keeps every value binary32-rounded through `f32()` while the
//! intermediate arithmetic stays in Python floats (binary64), so each native
//! operation below is evaluated in `f64` and rounded at the same boundary.

use crate::atrac3plus::bits::CoreResult;
use crate::atrac3plus::common::{domain, f32r, pow2_neg};
use crate::atrac3plus::gain::gain_table_live;
use crate::atrac3plus::tables::{
    BUTTERFLY_COEFF, GAIN_INTERP, ROTATION_COEFF, ROTATION_ORDER, ROTATION_SCALE, ROTATION_WINDOWS,
};

/// One 128-sample subband block.
pub type Band128 = [f32; 128];
/// One subband's overlap history.
pub type History64 = [f32; 64];

/// Empty history, `decoder_frontend.ZERO_HISTORY`.
pub const ZERO_HISTORY: History64 = [0.0; 64];
/// Zero-filled inactive time band, `decoder_frontend.ZERO_TIME`.
pub const ZERO_TIME: Band128 = [0.0; 128];

/// `native_transform.inverse_preprocess`: SSE shuffle/subtraction stage.
pub fn inverse_preprocess(values: &[f32], odd: bool) -> CoreResult<Band128> {
    if values.len() != 128 {
        return Err(domain("128 floats required"));
    }
    let mut b = [0.0f32; 128];
    b.copy_from_slice(values);
    for i in 0..64 {
        b[i] = if odd {
            f32r(f64::from(values[127 - i]) - f64::from(values[i]))
        } else {
            f32r(f64::from(values[i]) - f64::from(values[127 - i]))
        };
        if odd {
            b[127 - i] = values[i];
        }
    }
    Ok(b)
}

/// `native_butterfly.butterfly_first` (native 29fcce..).
pub fn butterfly_first(preprocessed: &Band128) -> Band128 {
    let mut a = *preprocessed;
    for i in 0..64 {
        let v = f32r(f64::from(a[64 + i]) * f64::from(BUTTERFLY_COEFF[0]));
        let x = f64::from(a[i]);
        a[i] = f32r(x + f64::from(v));
        a[i + 64] = f32r(x - f64::from(v));
    }
    a
}

/// `native_butterfly.butterfly_middle`.
pub fn butterfly_middle(first: &Band128) -> Band128 {
    let mut a = *first;
    let mut k = 1usize;
    for half in [32usize, 16, 8, 4] {
        let mut j = 0usize;
        while j < 128 {
            // The differences are snapshotted before any store happens.
            let mut d = [0.0f32; 32];
            for i in 0..half {
                d[i] = f32r(f64::from(a[j + i]) - f64::from(a[j + 2 * half - 1 - i]));
            }
            for i in 0..half {
                let x = f64::from(d[i]);
                let v = f32r(f64::from(a[j + half + i]) * f64::from(BUTTERFLY_COEFF[k]));
                a[j + i] = f32r(x + f64::from(v));
                a[j + half + i] = f32r(x - f64::from(v));
            }
            k += 1;
            j += 2 * half;
        }
    }
    debug_assert_eq!(k, 31);
    a
}

/// `native_butterfly.butterfly_final` (native ..2a0184).
pub fn butterfly_final(middle: &Band128) -> Band128 {
    let mut a = *middle;
    for j in 0..32 {
        let x2 = f64::from(a[4 * j + 2]);
        let x3 = f64::from(a[4 * j + 3]);
        let c = f64::from(BUTTERFLY_COEFF[32 + j]);
        let d0 = f32r(f64::from(a[4 * j]) - x3);
        let d1 = f32r(f64::from(a[4 * j + 1]) - x2);
        a[4 * j] = f32r(f64::from(d0) + x2 * c);
        a[4 * j + 1] = f32r(f64::from(d1) + x3 * c);
        a[4 * j + 2] = f32r(f64::from(d0) - x2 * c);
        a[4 * j + 3] = f32r(f64::from(d1) - x3 * c);
    }
    a
}

/// `native_butterfly.inverse_butterfly`.
pub fn inverse_butterfly(values: &[f32], odd: bool) -> CoreResult<Band128> {
    let preprocessed = inverse_preprocess(values, odd)?;
    Ok(butterfly_final(&butterfly_middle(&butterfly_first(
        &preprocessed,
    ))))
}

/// `native_rotation.rotate_overlap`: SIMD rotation, window/overlap and
/// history update (native 2a0184..2a0674).
pub fn rotate_overlap(
    butterfly: &Band128,
    history: &History64,
    window_select: bool,
    gain: f64,
) -> (Band128, History64) {
    let mut out = [0.0f32; 128];
    let mut next_history = [0.0f32; 64];
    for j in 0..8usize {
        for k in 0..8usize {
            // Native shuffle transposes four 4-float groups into even/odd pairs.
            let slot = 16 * j + 4 * (k % 4) + 2 * (k / 4);
            let a = f64::from(butterfly[slot]);
            let b = f64::from(butterfly[slot + 1]);
            let d = f32r(a - b);
            let m = f32r(b * f64::from(ROTATION_COEFF[8 * j + k]));
            let u = f32r(f64::from(d) + f64::from(m));
            let q = f32r(
                f64::from(f32r(f64::from(d) - f64::from(m)))
                    * f64::from(ROTATION_SCALE[16 * j + k]),
            );
            let q = f32r(f64::from(q) * gain);
            let perm = ROTATION_ORDER[8 * j + if k < 4 { 2 * k } else { 2 * (k - 4) + 1 }] as usize;
            next_history[perm] = f32r(f64::from(u) * f64::from(ROTATION_SCALE[16 * j + 8 + k]));
            let old = -f64::from(history[perm]);
            let window =
                128 * usize::from(window_select) + 16 * j + if k < 4 { k } else { 8 + k - 4 };
            let w0 = f64::from(ROTATION_WINDOWS[window]);
            let w1 = f64::from(ROTATION_WINDOWS[window + 4]);
            out[63 - perm] = f32r(f64::from(f32r(old * w0)) + f64::from(f32r(f64::from(q) * w1)));
            out[64 + perm] = f32r(f64::from(f32r(old * w1)) - f64::from(f32r(f64::from(q) * w0)));
        }
    }
    (out, next_history)
}

/// `native_transform.apply_time_gain`: x87 PC=53 arithmetic with one binary32
/// store per sample.  Gain records must be ascending and inside a subband.
pub fn apply_time_gain(values: &[f32], positions: &[i32], levels: &[i32]) -> CoreResult<Band128> {
    if values.len() != 128
        || positions.len() != levels.len()
        || levels.len() > 7
        || levels.iter().any(|value| !(0..16).contains(value))
        || positions.iter().any(|value| !(0..32).contains(value))
        || positions.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(domain("invalid gain record"));
    }
    let table = gain_table_live();
    let coeff = &GAIN_INTERP[..];
    let mut y = [0.0f32; 128];
    y.copy_from_slice(values);
    let mut cursor = 0usize;
    for (index, (location, level)) in positions.iter().zip(levels.iter()).enumerate() {
        let exponent = i32::from(table[*level as usize]);
        let next = if index + 1 < levels.len() {
            i32::from(table[levels[index + 1] as usize])
        } else {
            0
        };
        let scale = pow2_neg(exponent);
        let end = (*location as usize) * 4;
        for value in y.iter_mut().take(end).skip(cursor) {
            *value = f32r(f64::from(*value) * scale);
        }
        y[end] = f32r(f64::from(y[end]) * scale);
        if exponent < next {
            let base = (3 * (next - exponent - 1)) as usize;
            for i in 1..4usize {
                y[end + i] = f32r(f64::from(coeff[base + 3 - i]) * f64::from(y[end + i]) * scale);
            }
        } else if exponent > next {
            let base = (3 * (exponent - next - 1)) as usize;
            let other = pow2_neg(next);
            for i in 1..4usize {
                y[end + i] = f32r(f64::from(coeff[base + i - 1]) * f64::from(y[end + i]) * other);
            }
        } else {
            for i in 1..4usize {
                y[end + i] = f32r(f64::from(y[end + i]) * scale);
            }
        }
        cursor = end + 4;
    }
    Ok(y)
}
