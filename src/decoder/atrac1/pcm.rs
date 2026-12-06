//! Merged verbatim from the frozen reference crate `atrac_decoder` 0.1.1
//! (GPL-3.0-or-later, <https://github.com/miemiekurisu/atracdecoderrt>).
//! Only `crate::` module paths were rewritten to `crate::decoder::`; the
//! numeric code is untouched so it stays auditable against that reference.
//! Shared float32 -> signed 16-bit PCM conversion (magic-bias rounding).
//!
//! Adds a power-of-two bias so the mantissa's low bits hold the rounded
//! integer, then clamps against the saturation bit-patterns. Reproduces the
//! reference's fixed-point store exactly for the finite audio range.

const BIAS: f64 = 12582912.0; // 1.5 * 2^23
const LOW_CLAMP: i32 = 0x4B3F_8000u32 as i32; // -> -32768
const HIGH_CLAMP: i32 = 0x4B40_7FFFu32 as i32; // -> +32767

#[inline]
pub fn f32_to_s16(x: f32) -> i16 {
    let y = ((x as f64 + BIAS) as f32).to_bits() as i32;
    let clamped = y.clamp(LOW_CLAMP, HIGH_CLAMP);
    ((clamped & 0xFFFF) as u16) as i16
}
