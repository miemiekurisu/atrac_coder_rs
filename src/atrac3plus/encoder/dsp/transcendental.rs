//! Port of native_x87_transcendental.py: scaled logarithm, FPATAN and phase.
//!
//! The reference builds every result from exact rationals: a Decimal series for
//! the series stages, a 64-bit round_bin on the way out and a final round_bin
//! to double width.  [`super::dd`] supplies the same two-stage rounding, with a
//! dedicated exact path for powers of two where the reference value is a tie.

use std::f64::consts::SQRT_2;
use std::sync::OnceLock;

use super::constants;
use super::dd::{
    exceeds_ratio, pow2, BinaryRational, DoubleDouble, BASIC_PRECISION, EXTENDED_PRECISION,
};
use crate::atrac3plus::encoder::error::{self, EncoderResult};

/// Series stop threshold copied from the reference loop guard.
const TERM_FLOOR: f64 = 1e-85;
/// Hard stop so a degenerate argument cannot spin forever.
const SERIES_CAP: usize = 400;
/// Numerator of the 0.4 threshold that selects the tangent-shifted series.
const SHIFT_THRESHOLD_NUMERATOR: u32 = 5;
/// Denominator of the 0.4 threshold that selects the tangent-shifted series.
const SHIFT_THRESHOLD_DENOMINATOR: u32 = 2;

/// atan(z) by odd-power series, matching the reference accumulation order.
fn atan_series(z: DoubleDouble) -> DoubleDouble {
    let square = z.mul(&z);
    let mut sum = z;
    let mut term = z;
    let mut divisor = 3.0f64;
    let mut steps = 0usize;
    while term.magnitude() > TERM_FLOOR && steps < SERIES_CAP {
        term = term.mul(&square).negated();
        sum = sum.add(&term.div(&DoubleDouble::from_f64(divisor)));
        divisor += 2.0;
        steps += 1;
    }
    sum
}

/// 2 * atanh(z) half, i.e. the ln((1+z)/(1-z)) kernel used by natural_log.
fn atanh_series(z: DoubleDouble) -> DoubleDouble {
    let square = z.mul(&z);
    let mut sum = z;
    let mut term = z;
    let mut divisor = 3.0f64;
    let mut steps = 0usize;
    loop {
        term = term.mul(&square);
        let increment = term.div(&DoubleDouble::from_f64(divisor));
        if increment.magnitude() < TERM_FLOOR || steps >= SERIES_CAP {
            break;
        }
        sum = sum.add(&increment);
        divisor += 2.0;
        steps += 1;
    }
    sum
}

static LN2: OnceLock<DoubleDouble> = OnceLock::new();
static PI: OnceLock<DoubleDouble> = OnceLock::new();
static LN2_FACTOR: OnceLock<DoubleDouble> = OnceLock::new();

/// Natural log of two, from ln 2 = 2 * atanh(1/3).
fn ln2() -> DoubleDouble {
    *LN2.get_or_init(|| {
        let third = DoubleDouble::ONE.div(&DoubleDouble::from_f64(3.0));
        atanh_series(third).scale2(1)
    })
}

/// Machin's formula, the widest constant the reference needs.
fn pi() -> DoubleDouble {
    *PI.get_or_init(|| {
        let fifth = DoubleDouble::ONE.div(&DoubleDouble::from_f64(5.0));
        let rational = DoubleDouble::ONE.div(&DoubleDouble::from_f64(239.0));
        atan_series(fifth)
            .scale2(4)
            .sub(&atan_series(rational).scale2(2))
    })
}

fn pi_over_two() -> DoubleDouble {
    pi().scale2(-1)
}

fn pi_over_four() -> DoubleDouble {
    pi().scale2(-2)
}

/// The 80-bit LN2_EXT blob split into an exact hi/lo pair.
pub fn ln2_extended() -> DoubleDouble {
    DoubleDouble::from_parts(
        ((constants::LN2_EXT_NUMERATOR >> 11) as f64) * pow2(-53),
        ((constants::LN2_EXT_NUMERATOR & 0x7ff) as f64) * pow2(-64),
    )
}

/// Exact value of LN2_EXT as a dyadic rational.
pub fn ln2_extended_rational() -> BinaryRational {
    BinaryRational::from_magnitude(
        false,
        constants::LN2_EXT_NUMERATOR as u128,
        constants::LN2_EXT_SHIFT,
    )
}

/// LN2_EXT / ln(2), the constant multiplier of FYL2X.
fn ln2_factor() -> DoubleDouble {
    *LN2_FACTOR.get_or_init(|| ln2_extended().div(&ln2()))
}

/// Exact binary exponent of a positive power of two.
fn power_of_two(value: f64) -> Option<i32> {
    let bits = value.to_bits();
    let biased = ((bits >> 52) & 0x7ff) as i32;
    if bits & ((1u64 << 52) - 1) != 0 || biased == 0 || biased == 0x7ff {
        return None;
    }
    Some(biased - 1023)
}

/// ln(value) for a positive finite double, via atanh range reduction.
fn natural_log(value: f64) -> DoubleDouble {
    let exact = BinaryRational::from_f64(value);
    let mut exponent = exact.exponent() as i32;
    let width = exact.bit_width() as i32;
    let mut mantissa = (exact.significand() as f64) * pow2(1 - width);
    if mantissa >= SQRT_2 {
        mantissa *= 0.5;
        exponent += 1;
    }
    let scaled = DoubleDouble::from_f64(mantissa);
    let z = scaled
        .sub(&DoubleDouble::ONE)
        .div(&scaled.add(&DoubleDouble::ONE));
    let mantissa_log = atanh_series(z).scale2(1);
    if exponent == 0 {
        return mantissa_log;
    }
    DoubleDouble::from_f64(exponent as f64)
        .mul(&ln2())
        .add(&mantissa_log)
}

/// FYL2X scaled by `scale`: log2(value) * LN2_EXT * scale.
pub fn scaled_log(argument: f64, scale: f64) -> EncoderResult<f64> {
    if !argument.is_finite() || !scale.is_finite() || argument <= 0.0 {
        return Err(error::value("positive finite logarithm argument required"));
    }
    let extended = match power_of_two(argument) {
        // log2 of a power of two is an exact integer, and the reference ties
        // that fall out of E * LN2_EXT need the rational constant verbatim.
        Some(power) => BinaryRational::from_i64(power as i64)
            .mul(&ln2_extended_rational())
            .round_bin(EXTENDED_PRECISION),
        None => natural_log(argument).mul(&ln2_factor()).rounded(),
    };
    Ok(extended
        .mul(&BinaryRational::from_f64(scale))
        .round_bin(BASIC_PRECISION)
        .to_f64())
}

/// FPATAN equivalent: angle of (cosine, sine) as an exact 64-bit rational.
pub fn fpatan(sine: f64, cosine: f64) -> BinaryRational {
    if sine == 0.0 && cosine == 0.0 {
        return BinaryRational::ZERO;
    }
    if sine == 0.0 {
        return pi_over_two().rounded().signed(!(cosine > 0.0));
    }
    let left = sine.abs();
    let right = cosine.abs();
    let (small, large, inverted) = if right > left {
        (left, right, true)
    } else {
        (right, left, false)
    };
    let ratio = DoubleDouble::from_f64(small).div(&DoubleDouble::from_f64(large));
    let mut sum = if exceeds_ratio(
        small,
        large,
        SHIFT_THRESHOLD_NUMERATOR,
        SHIFT_THRESHOLD_DENOMINATOR,
    ) {
        let shifted = ratio
            .sub(&DoubleDouble::ONE)
            .div(&ratio.add(&DoubleDouble::ONE));
        atan_series(shifted).add(&pi_over_four())
    } else {
        atan_series(ratio)
    };
    if inverted {
        sum = pi_over_two().sub(&sum);
    }
    if sine < 0.0 {
        sum = pi().sub(&sum);
    }
    if cosine < 0.0 {
        sum = sum.negated();
    }
    sum.rounded()
}

/// fpatan(1, argument) folded into `base * constant`.
pub fn atan_term(base: f64, constant: f64, argument: f64) -> f64 {
    BinaryRational::from_f64(base * constant)
        .mul(&fpatan(1.0, argument))
        .round_bin(BASIC_PRECISION)
        .to_f64()
}

/// Quantised quadrant phase index for one band offset.
pub fn phase_index(sine: f64, cosine: f64, band: i64) -> i64 {
    let angle = if cosine == 0.0 && sine.is_sign_negative() {
        pi().rounded().signed(cosine.is_sign_negative())
    } else if sine == 0.0 && cosine == 0.0 {
        BinaryRational::ZERO
    } else {
        fpatan(sine, cosine)
    };
    let quantised = angle
        .mul(&BinaryRational::from_f64(constants::phase_scale()))
        .round_bin(BASIC_PRECISION)
        .add(&BinaryRational::from_f64(constants::phase_half()))
        .round_bin(BASIC_PRECISION);
    ((quantised.floor() + ((band as i128) << 7)) & 2047) as i64
}

/// `math.ldexp(value, exponent)` as the gain curve and envelope ports call it.
///
/// Every exponent the reference reaches from `native_gain_envelope.py:45-48`
/// and `native_gain_curve_r85.py:32` is a small signed exponent applied to a
/// binary32-magnitude operand, so the loop below runs exactly one step there:
/// multiplying an exactly representable operand by an exact power of two rounds
/// once, which is what CPython's `ldexp` returns.  Wider exponents split into
/// steps that keep each intermediate representable until the final rounding.
/// Overflow reports the `OverflowError` CPython raises instead of silently
/// returning an infinity.
pub fn ldexp(value: f64, exponent: i64) -> EncoderResult<f64> {
    if value == 0.0 || !value.is_finite() || exponent == 0 {
        return Ok(value);
    }
    let mut scaled = value;
    let mut remaining = exponent;
    while remaining > 0 {
        let step = remaining.min(512);
        scaled *= f64::from_bits(((1023 + step) as u64) << 52);
        remaining -= step;
    }
    while remaining < 0 {
        let step = (-remaining).min(512);
        scaled *= f64::from_bits(((1023 - step) as u64) << 52);
        remaining += step;
    }
    if scaled.is_infinite() {
        return Err(error::overflow("math range error"));
    }
    Ok(scaled)
}
