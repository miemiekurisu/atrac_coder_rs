//! Shared small helpers for the ATRAC3plus (R179) port.
//!
//! The error shapes mirror `candidate/native_core_error.py`, which defines
//! `NativeFrameRejected(ValueError)` and `NativeCoreFrameError(NativeFrameRejected)`
//! carrying `.code` and `.position` alongside the message.

use crate::atrac3plus::bits::CoreError;

/// Round-to-nearest-even single rounding to binary32.
///
/// The reference wraps every stored value in `f32()` (`struct.pack('<f', x)`)
/// while intermediate arithmetic stays in Python floats (binary64).  Rust
/// reproduces that by computing in `f64` and rounding at the same boundaries.
#[inline(always)]
pub fn f32r(value: f64) -> f32 {
    value as f32
}

/// `2.**(-exponent)` as an exact binary64 power of two.
#[inline(always)]
pub fn pow2_neg(exponent: i32) -> f64 {
    let biased = (1023 - exponent) as i64;
    if biased <= 0 {
        0.0
    } else if biased >= 0x7ff {
        f64::INFINITY
    } else {
        f64::from_bits((biased as u64) << 52)
    }
}

/// Domain error shorthand for the `ValueError`/`NotImplementedError` raised by
/// the frozen candidate modules, and for plain `NativeFrameRejected`.
#[inline]
pub fn domain(message: &'static str) -> CoreError {
    CoreError::Domain(message)
}

/// Native core rejection: `NativeCoreFrameError(code, position, message)`
/// (`candidate/native_core_error.py`), a `NativeFrameRejected` subclass.
#[inline]
pub fn rejected(code: u32, position: usize, message: &'static str) -> CoreError {
    CoreError::Rejected(code, position, message)
}
