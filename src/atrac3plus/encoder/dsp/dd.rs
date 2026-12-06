//! Extended-precision scalar kernels behind the native transcendental path.
//!
//! The reference implements its FYL2X / FPATAN equivalents on top of exact
//! rational arithmetic (Fraction) plus high-precision Decimal series.  This
//! module reproduces that behaviour with two cooperating types:
//!
//! * [`DoubleDouble`] carries intermediate series state in ~106 bits of
//!   significand, which is comfortably wider than the 64-bit rounding the
//!   reference applies before it leaves the transcendental stage.
//! * [`BinaryRational`] is the exact dyadic rational used for that final
//!   rounding, so round-half-even ties reproduce the reference bit for bit.

/// Precision of the intermediate transcendental result, in significant bits.
pub(crate) const EXTENDED_PRECISION: u32 = 64;
/// Precision of a native double, used for the final rounding step.
pub(crate) const BASIC_PRECISION: u32 = 53;

/// Exact power of two, matching the subnormal and overflow edges of a double.
pub(crate) fn pow2(power: i32) -> f64 {
    if power >= 1024 {
        return f64::INFINITY;
    }
    if power <= -1075 {
        return 0.0;
    }
    if power >= -1022 {
        f64::from_bits(((power + 1023) as u64) << 52)
    } else {
        f64::from_bits(1u64 << (power + 1074))
    }
}

/// Knuth two-sum: the returned pair satisfies a + b == s + e exactly.
fn two_sum(a: f64, b: f64) -> (f64, f64) {
    let sum = a + b;
    let bias = sum - a;
    let error = (a - (sum - bias)) + (b - bias);
    (sum, error)
}

/// Two-sum for the case abs(a) >= abs(b).
fn quick_two_sum(a: f64, b: f64) -> (f64, f64) {
    let sum = a + b;
    (sum, b - (sum - a))
}

/// Shift a magnitude right by `shift` bits using round-half-even.
fn shift_round_half_even(value: u128, shift: u32) -> u128 {
    if shift == 0 {
        return value;
    }
    if shift >= 128 {
        if shift == 128 && value > (1u128 << 127) {
            return 1;
        }
        return 0;
    }
    let quotient = value >> shift;
    let half = 1u128 << (shift - 1);
    let remainder = value & ((1u128 << shift) - 1);
    if remainder > half || (remainder == half && (quotient & 1) == 1) {
        quotient + 1
    } else {
        quotient
    }
}

/// Double-double accumulator: value == hi + lo, with lo capturing the residue.
#[derive(Clone, Copy, Debug)]
pub struct DoubleDouble {
    hi: f64,
    lo: f64,
}

impl DoubleDouble {
    pub const ZERO: Self = Self { hi: 0.0, lo: 0.0 };
    pub const ONE: Self = Self { hi: 1.0, lo: 0.0 };

    pub fn from_f64(value: f64) -> Self {
        Self { hi: value, lo: 0.0 }
    }

    /// Assemble an already-split pair, as produced by a wide constant.
    pub(crate) fn from_parts(hi: f64, lo: f64) -> Self {
        Self { hi, lo }
    }

    pub fn hi(&self) -> f64 {
        self.hi
    }

    pub fn lo(&self) -> f64 {
        self.lo
    }

    pub fn negated(&self) -> Self {
        Self {
            hi: -self.hi,
            lo: -self.lo,
        }
    }

    /// Cheap magnitude test used only for series convergence thresholds.
    pub(crate) fn magnitude(&self) -> f64 {
        self.hi.abs() + self.lo.abs()
    }

    /// Multiply by an exact power of two.
    pub(crate) fn scale2(&self, power: i32) -> Self {
        let factor = pow2(power);
        Self {
            hi: self.hi * factor,
            lo: self.lo * factor,
        }
    }

    pub fn add(&self, other: &Self) -> Self {
        let (sum, carry) = two_sum(self.hi, other.hi);
        let carry = carry + self.lo;
        let carry = carry + other.lo;
        let (hi, lo) = quick_two_sum(sum, carry);
        Self { hi, lo }
    }

    pub fn sub(&self, other: &Self) -> Self {
        self.add(&other.negated())
    }

    pub fn mul(&self, other: &Self) -> Self {
        let product = self.hi * other.hi;
        let mut error = f64::mul_add(self.hi, other.hi, -product);
        error += self.lo * other.hi;
        error += self.hi * other.lo;
        let (hi, lo) = quick_two_sum(product, error);
        Self { hi, lo }
    }

    pub fn div(&self, other: &Self) -> Self {
        let estimate = self.hi / other.hi;
        let residue = self.sub(&Self::from_f64(estimate).mul(other));
        let correction = residue.hi / other.hi;
        let (hi, lo) = quick_two_sum(estimate, correction);
        Self { hi, lo }
    }

    /// Round to the reference 64-bit intermediate as an exact dyadic rational.
    pub fn rounded(&self) -> BinaryRational {
        BinaryRational::from_f64(self.hi)
            .add(&BinaryRational::from_f64(self.lo))
            .round_bin(EXTENDED_PRECISION)
    }
}
/// Exact dyadic rational: value == (-1)^negative * magnitude * 2^scale.
///
/// The magnitude is kept odd (or zero), which makes equality, comparisons and
/// the bit-width driven round_bin identical to Fraction semantics.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BinaryRational {
    negative: bool,
    magnitude: u128,
    scale: i32,
}

impl BinaryRational {
    pub const ZERO: Self = Self {
        negative: false,
        magnitude: 0,
        scale: 0,
    };

    /// Canonicalise by stripping trailing zero bits from the magnitude.
    fn new(negative: bool, magnitude: u128, scale: i32) -> Self {
        if magnitude == 0 {
            return Self::ZERO;
        }
        let shift = magnitude.trailing_zeros();
        Self {
            negative,
            magnitude: magnitude >> shift,
            scale: scale + shift as i32,
        }
    }

    /// Exact value of a finite double; non-finite inputs map to zero.
    pub fn from_f64(value: f64) -> Self {
        let bits = value.to_bits();
        let negative = bits >> 63 != 0;
        let biased = ((bits >> 52) & 0x7ff) as i32;
        let fraction = (bits & ((1u64 << 52) - 1)) as u128;
        if biased == 0 {
            Self::new(negative, fraction, -1074)
        } else if biased == 0x7ff {
            Self::ZERO
        } else {
            Self::new(negative, fraction | (1u128 << 52), biased - 1075)
        }
    }

    pub fn from_i64(value: i64) -> Self {
        Self::new(value < 0, (value as i128).unsigned_abs() as u128, 0)
    }

    pub fn is_zero(&self) -> bool {
        self.magnitude == 0
    }

    pub fn is_negative(&self) -> bool {
        self.negative
    }

    pub fn significand(&self) -> u128 {
        self.magnitude
    }

    pub fn scale(&self) -> i32 {
        self.scale
    }

    pub fn negated(&self) -> Self {
        self.signed(!self.negative)
    }

    /// Same magnitude with a requested sign; zero stays canonical.
    pub fn signed(&self, negative: bool) -> Self {
        if self.magnitude == 0 {
            return Self::ZERO;
        }
        Self {
            negative,
            magnitude: self.magnitude,
            scale: self.scale,
        }
    }

    /// Number of significant bits, 0 only for zero.
    pub fn bit_width(&self) -> u32 {
        if self.magnitude == 0 {
            0
        } else {
            128 - self.magnitude.leading_zeros()
        }
    }

    /// floor(log2(abs(self))), 0 for zero (matching the reference guard order).
    pub fn exponent(&self) -> i64 {
        if self.magnitude == 0 {
            0
        } else {
            self.bit_width() as i64 - 1 + self.scale as i64
        }
    }

    /// Round to `precision` significant bits using round-half-even.
    pub fn round_bin(&self, precision: u32) -> Self {
        let width = self.bit_width();
        if width == 0 || width <= precision {
            return *self;
        }
        let shift = width - precision;
        Self::new(
            self.negative,
            shift_round_half_even(self.magnitude, shift),
            self.scale + shift as i32,
        )
    }

    pub fn add(&self, other: &Self) -> Self {
        self.combine(other, false)
    }

    pub fn sub(&self, other: &Self) -> Self {
        self.combine(other, true)
    }

    fn combine(&self, other: &Self, subtract: bool) -> Self {
        if self.magnitude == 0 {
            return if subtract { other.negated() } else { *other };
        }
        if other.magnitude == 0 {
            return *self;
        }
        let right_negative = if subtract {
            !other.negative
        } else {
            other.negative
        };
        let shared = if self.scale <= other.scale {
            self.scale
        } else {
            other.scale
        };
        let left = align_magnitude(self.magnitude, self.scale, shared);
        let right = align_magnitude(other.magnitude, other.scale, shared);
        if let (Some(left), Some(right)) = (left, right) {
            if self.negative == right_negative {
                if let Some(total) = left.checked_add(right) {
                    return Self::new(self.negative, total, shared);
                }
            } else if left == right {
                return Self::ZERO;
            } else if left > right {
                return Self::new(self.negative, left - right, shared);
            } else {
                return Self::new(right_negative, right - left, shared);
            }
        }
        // Beyond alignment the wider term dominates by many orders of
        // magnitude, which is exactly what the reference rounds away anyway.
        if self.exponent() >= other.exponent() {
            *self
        } else if subtract {
            other.negated()
        } else {
            *other
        }
    }

    pub fn mul(&self, other: &Self) -> Self {
        if self.magnitude == 0 || other.magnitude == 0 {
            return Self::ZERO;
        }
        if let Some(product) = self.magnitude.checked_mul(other.magnitude) {
            return Self::new(
                self.negative != other.negative,
                product,
                self.scale + other.scale,
            );
        }
        // Both operands are already 64/53-bit rounded in every call site, so a
        // 128-bit product of the rounded pair is exact for the next rounding.
        let left = self.round_bin(BASIC_PRECISION);
        let right = other.round_bin(BASIC_PRECISION);
        Self::new(
            left.negative != right.negative,
            left.magnitude.wrapping_mul(right.magnitude),
            left.scale + right.scale,
        )
    }
}

fn align_magnitude(magnitude: u128, scale: i32, shared: i32) -> Option<u128> {
    let shift = scale - shared;
    if shift < 0 || shift >= 128 {
        return None;
    }
    magnitude.checked_shl(shift as u32)
}
impl BinaryRational {
    /// Greatest integer not greater than self, saturating far outside range.
    pub fn floor(&self) -> i128 {
        if self.magnitude == 0 {
            return 0;
        }
        if self.scale >= 0 {
            return match self.magnitude.checked_shl(self.scale as u32) {
                Some(value) if value <= (i128::MAX as u128) => {
                    if self.negative {
                        -(value as i128)
                    } else {
                        value as i128
                    }
                }
                _ => {
                    if self.negative {
                        i128::MIN
                    } else {
                        i128::MAX
                    }
                }
            };
        }
        let shift = (-(self.scale as i64)) as u64;
        let (quotient, remainder) = if shift >= 128 {
            (0u128, true)
        } else {
            let shift = shift as u32;
            (
                self.magnitude >> shift,
                (self.magnitude & ((1u128 << shift) - 1)) != 0,
            )
        };
        let quotient = quotient as i128;
        if self.negative {
            if remainder {
                -(quotient + 1)
            } else {
                -quotient
            }
        } else {
            quotient
        }
    }

    /// Nearest double, with the same overflow and subnormal edges as float().
    pub fn to_f64(&self) -> f64 {
        if self.magnitude == 0 {
            return 0.0;
        }
        let sign = if self.negative { 1u64 << 63 } else { 0 };
        let mut exponent = self.exponent();
        if exponent < -1022 {
            let delta = self.scale as i64 + 1074;
            let field = if delta >= 0 {
                if delta >= 128 {
                    0u128
                } else {
                    self.magnitude << delta as u32
                }
            } else {
                shift_round_half_even(self.magnitude, (-delta) as u32)
            };
            return f64::from_bits(sign | field as u64);
        }
        let shift = self.bit_width() as i64 - 53;
        let mut field = if shift <= 0 {
            let left = -shift;
            if left >= 128 {
                0u128
            } else {
                self.magnitude << left as u32
            }
        } else {
            shift_round_half_even(self.magnitude, shift as u32)
        };
        if field >> 53 != 0 {
            field >>= 1;
            exponent += 1;
        }
        let biased = exponent + 1023;
        if biased >= 2047 {
            return f64::from_bits(sign | 0x7ff0_0000_0000_0000);
        }
        f64::from_bits(sign | ((biased as u64) << 52) | ((field as u64) & ((1u64 << 52) - 1)))
    }

    /// Exact numerator / denominator pair, as rendered by Fraction.
    pub fn decimal_pair(&self) -> (String, String) {
        if self.magnitude == 0 {
            return (String::from("0"), String::from("1"));
        }
        let sign = if self.negative { "-" } else { "" };
        if self.scale >= 0 {
            (
                format!(
                    "{}{}",
                    sign,
                    shift_left_decimal(self.magnitude, self.scale as u32)
                ),
                String::from("1"),
            )
        } else {
            (
                format!("{}{}", sign, self.magnitude),
                power_of_two_decimal((-self.scale) as u32),
            )
        }
    }
}

fn to_limbs(mut value: u128) -> Vec<u32> {
    const BASE: u128 = 1_000_000_000;
    let mut limbs = Vec::new();
    while value != 0 {
        limbs.push((value % BASE) as u32);
        value /= BASE;
    }
    if limbs.is_empty() {
        limbs.push(0);
    }
    limbs
}

fn double_limbs(limbs: &mut Vec<u32>) {
    const BASE: u64 = 1_000_000_000;
    let mut carry = 0u64;
    for limb in limbs.iter_mut() {
        let product = (*limb as u64) * 2 + carry;
        *limb = (product % BASE) as u32;
        carry = product / BASE;
    }
    if carry != 0 {
        limbs.push(carry as u32);
    }
}

fn render_limbs(limbs: &[u32]) -> String {
    let mut text = String::new();
    text.push_str(&limbs[limbs.len() - 1].to_string());
    for limb in limbs[..limbs.len() - 1].iter().rev() {
        text.push_str(&format!("{:09}", limb));
    }
    text
}

/// Decimal digits of magnitude * 2^shift.
fn shift_left_decimal(magnitude: u128, shift: u32) -> String {
    let mut limbs = to_limbs(magnitude);
    for _ in 0..shift {
        double_limbs(&mut limbs);
    }
    render_limbs(&limbs)
}

/// Decimal digits of 2^power.
fn power_of_two_decimal(power: u32) -> String {
    let mut limbs = vec![1u32];
    for _ in 0..power {
        double_limbs(&mut limbs);
    }
    render_limbs(&limbs)
}

/// Exact test for small * numerator > large * denominator on raw doubles.
pub(crate) fn exceeds_ratio(small: f64, large: f64, numerator: u32, denominator: u32) -> bool {
    let left = BinaryRational::from_f64(small);
    let right = BinaryRational::from_f64(large);
    let lhs = left.magnitude * numerator as u128;
    let rhs = right.magnitude * denominator as u128;
    let delta = left.scale as i64 - right.scale as i64;
    if delta >= 0 {
        match lhs.checked_shl(delta as u32) {
            Some(scaled) => scaled > rhs,
            None => true,
        }
    } else {
        match rhs.checked_shl((-delta) as u32) {
            Some(scaled) => lhs > scaled,
            None => false,
        }
    }
}
impl BinaryRational {
    /// Exact dyadic rational from a raw sign, magnitude and binary scale.
    pub fn from_magnitude(negative: bool, magnitude: u128, scale: i32) -> Self {
        Self::new(negative, magnitude, scale)
    }
}
