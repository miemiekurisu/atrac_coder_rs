//! The reference `f32` leaf: CPython binary32 `struct.pack` narrowing.
//!
//! Every frozen encoder module re-declares the same one-line helper, for
//! example `native_analysis.py:10`, `native_score.py:7`,
//! `native_score_control.py:8`, `native_initial_iterative.py:9`,
//! `native_spectral_metric.py:10`, `native_inverse.py:10`,
//! `native_gain_preanalysis.py:7`, `native_gain_detector_front.py:8`,
//! `native_encoder_tone_fft.py:7`, `native_encoder_tone_quant.py:12` and
//! `native_tone_allocation.py:7`:
//!
//! ```text
//! def f32(x):return struct.unpack('<f',struct.pack('<f',x))[0]
//! ```
//!
//! That helper is a *partial* function and the port has to reproduce the
//! failure: `struct.pack('<f', x)` rounds the binary64 argument to the nearest
//! binary32 and raises `OverflowError: float too large to pack with f format`
//! exactly when the rounded result is an infinity while the argument was not.
//! A finite argument that rounds down onto `f32::MAX` packs fine, an infinite
//! or NaN argument packs fine, and only a finite argument that rounds to an
//! infinity raises.  Plain Rust `as f32` saturates to infinity instead, so a
//! frozen `f32(...)` call site the golden proves reachable has to go through
//! [`pack_f32`] rather than the infinity producing `as` cast.
//!
//! Reference: `ATRAC3plus_R179_Metadata_M1/R179_final_audit/candidate/`.

use super::error::{overflow, value, EncoderResult};

/// `f32(x)`: the binary32 rounding CPython performs, or its `OverflowError`.
#[inline(always)]
pub fn pack_f32(value: f64) -> EncoderResult<f32> {
    // x=(float)v; if isinf(x) and not isinf(v): OverflowError
    let narrowed = value as f32;
    if value.is_finite() && narrowed.is_infinite() {
        return Err(overflow("float too large to pack with f format"));
    }
    Ok(narrowed)
}

/// `f32(x)` widened back out, for the frozen code that keeps the rounded value
/// in a binary64 slot (Python floats are binary64).
#[inline(always)]
pub fn round_f32(value: f64) -> EncoderResult<f64> {
    Ok(f64::from(pack_f32(value)?))
}

/// `struct.pack('<f', x)` on its own: the raw little endian uint32 cell.
#[inline(always)]
pub fn pack_f32_cell(value: f64) -> EncoderResult<i64> {
    Ok(i64::from(pack_f32(value)?.to_bits()))
}

/// Python `int(x)` on a float: truncate toward zero, refusing the two
/// non-finite forms exactly as CPython does.
///
/// The frozen modules coerce a binary64 product back to an integer count, for
/// example `native_post_budget.py:39` `q-=int(scale*b)` and the tone counts of
/// `native_tone_allocation.py`.  CPython truncates toward zero, raises
/// `ValueError` for NaN and `OverflowError` for an infinity, while a plain Rust
/// `as i64` turns both into `0`.  The `trunc() as i64` narrowing is the one the
/// shipped tone port already uses; it agrees with CPython for every value the
/// frozen call sites can produce.
#[inline(always)]
pub fn int_of_float(number: f64) -> EncoderResult<i64> {
    // int(x): ValueError for NaN, OverflowError for infinity, truncate else.
    if number.is_nan() {
        return Err(value("cannot convert float NaN to integer"));
    }
    if number.is_infinite() {
        return Err(overflow("cannot convert float infinity to integer"));
    }
    Ok(number.trunc() as i64)
}

#[cfg(test)]
mod tests {
    use super::{int_of_float, pack_f32, pack_f32_cell, round_f32};

    #[test]
    fn rounds_to_the_nearest_binary32() {
        assert_eq!(pack_f32(0.1).unwrap(), 0.1f32);
        assert_eq!(round_f32(1.0 / 3.0).unwrap(), f64::from(1.0f32 / 3.0f32));
    }

    #[test]
    fn a_finite_argument_that_reaches_infinity_raises() {
        let over = f64::from(f32::MAX) * 2.0;
        for value in [over, -over, 1e300, -1e300] {
            let error = pack_f32(value).unwrap_err();
            assert_eq!(error.kind(), "OverflowError");
            assert_eq!(error.message(), "float too large to pack with f format");
        }
    }

    #[test]
    fn the_edges_that_pack_do_not_raise() {
        // The largest binary32 packs, and so does the double just above it that
        // rounds back down onto it.
        assert_eq!(pack_f32(f64::from(f32::MAX)).unwrap(), f32::MAX);
        assert!(pack_f32(3.4028234663852886e38).unwrap().is_finite());
        for value in [f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(pack_f32(value).unwrap(), value as f32);
        }
        assert!(pack_f32(f64::NAN).unwrap().is_nan());
        // Underflow to zero is not an overflow.
        assert_eq!(pack_f32(1e-300).unwrap(), 0.0);
    }

    #[test]
    fn the_cell_is_the_packed_little_endian_word() {
        assert_eq!(pack_f32_cell(-7.5).unwrap(), i64::from((-7.5f32).to_bits()));
    }

    #[test]
    fn integer_truncation_towards_zero_matches_python() {
        for (number, want) in [(2.9, 2), (-2.9, -2), (7.0, 7), (-0.5, 0), (0.5, 0)] {
            assert_eq!(int_of_float(number).unwrap(), want);
        }
    }

    #[test]
    fn the_non_finite_forms_keep_the_python_exceptions() {
        let nan = int_of_float(f64::NAN).unwrap_err();
        assert_eq!(nan.kind(), "ValueError");
        assert_eq!(nan.message(), "cannot convert float NaN to integer");
        let infinite = int_of_float(f64::NEG_INFINITY).unwrap_err();
        assert_eq!(infinite.kind(), "OverflowError");
        assert_eq!(
            infinite.message(),
            "cannot convert float infinity to integer"
        );
    }
}
