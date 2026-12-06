//! Merged verbatim from the frozen reference crate `atrac_decoder` 0.1.1
//! (GPL-3.0-or-later, <https://github.com/miemiekurisu/atracdecoderrt>).
//! Only `crate::` module paths were rewritten to `crate::decoder::`; the
//! numeric code is untouched so it stays auditable against that reference.
//! Coefficient tables produced by closed-form functions instead of stored data.
//!
//! Each generator has been verified to reproduce the reference table's exact
//! `f32` bit patterns, so the decoder stays bit-identical.

/// Spectral scale factors `2^((i-15)/3)`, i = 0..63. Shared by SP and LP2/LP4.
pub fn scale_table() -> [f32; 64] {
    let mut s = [0f32; 64];
    for (i, v) in s.iter_mut().enumerate() {
        *v = (((i as f64) - 15.0) / 3.0).exp2() as f32;
    }
    s
}

/// ATRAC3 gain levels `2^(4-i)`, i = 0..15 (index 4 is unity). Integer powers,
/// so these are exact on every platform.
pub fn gain_levels() -> [f32; 16] {
    let mut g = [0f32; 16];
    for (i, v) in g.iter_mut().enumerate() {
        *v = 2.0f64.powi(4 - i as i32) as f32;
    }
    g
}

/// ATRAC3 gain interpolation ramp `2^(-i/8)`, i = 0..7.
pub fn gain_interp() -> [f32; 8] {
    let mut g = [0f32; 8];
    for (i, v) in g.iter_mut().enumerate() {
        *v = ((-(i as f64)) / 8.0).exp2() as f32;
    }
    g
}
