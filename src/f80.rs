//! IEEE 80-bit extended precision (x87 / numpy `longdouble`) emulation in pure Rust.
//!
//! Layout: value = (-1)^neg * sig * 2^(exp - 63), with bit 63 of `sig` set for
//! finite non-zero numbers.  Every arithmetic operation performs a single
//! round-to-nearest-even reduction, matching the x87 architected behaviour.

use core::cmp::Ordering;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Zero,
    Norm,
    Inf,
    Nan,
}

#[derive(Copy, Clone, Debug)]
pub struct F80 {
    pub kind: Kind,
    pub neg: bool,
    pub exp: i32,
    pub sig: u64,
}

/// Fraction `num / den` that is known to be attached to a raw significand
/// window, or merely known to be non-zero.
#[derive(Copy, Clone, Debug)]
enum Frac {
    Zero,
    Exact { num: u128, den: u128 },
    Nonzero,
}

impl Frac {
    fn nonzero(self) -> bool {
        match self {
            Frac::Zero => false,
            Frac::Nonzero => true,
            Frac::Exact { num, .. } => num != 0,
        }
    }
}

fn round_up_from(ord: Ordering, tie_kept_odd: bool, frac: Frac) -> bool {
    match ord {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => match frac {
            Frac::Zero => tie_kept_odd,
            Frac::Nonzero => true,
            Frac::Exact { num, .. } => {
                if num != 0 {
                    true
                } else {
                    tie_kept_odd
                }
            }
        },
    }
}

impl F80 {
    pub const ZERO: F80 = F80 {
        kind: Kind::Zero,
        neg: false,
        exp: 0,
        sig: 0,
    };

    pub fn zero(neg: bool) -> F80 {
        F80 {
            kind: Kind::Zero,
            neg,
            exp: 0,
            sig: 0,
        }
    }
    pub fn inf(neg: bool) -> F80 {
        F80 {
            kind: Kind::Inf,
            neg,
            exp: 0,
            sig: 0,
        }
    }
    /// x87 default QNaN returned by invalid operations.  Real x87 sets
    /// the sign bit: raw mantissa 0xC000000000000000, exponent field 0x7FFF.
    pub fn nan() -> F80 {
        F80 {
            kind: Kind::Nan,
            neg: true,
            exp: 0,
            sig: 0xC000_0000_0000_0000,
        }
    }
    pub fn nan_signed(neg: bool) -> F80 {
        F80 {
            kind: Kind::Nan,
            neg,
            exp: 0,
            sig: 0xC000_0000_0000_0000,
        }
    }
    /// NaN carrying a raw x87 mantissa payload (integer bit set).
    pub fn nan_payload(neg: bool, sig: u64) -> F80 {
        F80 {
            kind: Kind::Nan,
            neg,
            exp: 0,
            sig,
        }
    }
    pub fn normalized(neg: bool, exp: i32, sig: u64) -> F80 {
        debug_assert!(sig >> 63 == 1);
        F80 {
            kind: Kind::Norm,
            neg,
            exp,
            sig,
        }
    }

    pub fn is_zero(self) -> bool {
        self.kind == Kind::Zero
    }
    pub fn is_nan(self) -> bool {
        self.kind == Kind::Nan
    }
    pub fn is_inf(self) -> bool {
        self.kind == Kind::Inf
    }
    pub fn is_finite(self) -> bool {
        matches!(self.kind, Kind::Zero | Kind::Norm)
    }

    /// Build from an arbitrarily positioned significand window.
    ///
    /// value = (w + frac) * 2^k, normalised and rounded once to 64 bits.
    fn from_window(w: u128, k: i32, frac: Frac, neg: bool) -> F80 {
        if w == 0 {
            // Anything below one window unit cannot be represented; x87 would
            // only see this for values far below its exponent range.
            return F80::zero(neg);
        }
        let p = 127 - w.leading_zeros() as i32;
        let s = p - 63;
        if s > 0 {
            let su = s as u32;
            let kept = (w >> su) as u64;
            let known = w & (((1u128 << su) - 1) as u128);
            let half = 1u128 << (su - 1);
            let ord = known.cmp(&half);
            let mut sig = kept;
            let mut exp = k + p;
            if round_up_from(ord, kept & 1 == 1, frac) {
                match kept.checked_add(1) {
                    Some(v) => sig = v,
                    None => {
                        sig = 1u64 << 63;
                        exp += 1;
                    }
                }
            }
            F80::normalized(neg, exp, sig)
        } else if s == 0 {
            // Nothing to drop from the window itself; the fraction alone
            // decides the rounding, so it has to be an exact comparison.
            let kept = w as u64;
            let exp = k + p;
            let mut sig = kept;
            let mut exp = exp;
            let up = match frac {
                Frac::Zero => false,
                Frac::Nonzero => true,
                Frac::Exact { num, den } => {
                    let lhs = num.checked_mul(2).unwrap_or(u128::MAX);
                    match lhs.cmp(&den) {
                        Ordering::Greater => true,
                        Ordering::Less => false,
                        Ordering::Equal => kept & 1 == 1,
                    }
                }
            };
            if up {
                match kept.checked_add(1) {
                    Some(v) => sig = v,
                    None => {
                        sig = 1u64 << 63;
                        exp += 1;
                    }
                }
            }
            F80::normalized(neg, exp, sig)
        } else {
            // -63 <= s < 0: exact left shift, every window bit is kept.
            let sig = (w << (-s as u32)) as u64;
            let exp = k + p;
            debug_assert!(!frac.nonzero());
            F80::normalized(neg, exp, sig)
        }
    }

    /// Shared add/subtract core.  `flip` inverts `b`'s sign (subtraction).
    fn combine(self, b: F80, flip: bool) -> F80 {
        if self.is_nan() {
            return self;
        }
        if b.is_nan() {
            return b;
        }
        let nb = b.neg ^ flip;
        if self.is_inf() || b.is_inf() {
            if self.is_inf() && b.is_inf() && self.neg != nb {
                return F80::nan();
            }
            return if self.is_inf() {
                F80::inf(self.neg)
            } else {
                F80::inf(nb)
            };
        }
        if self.is_zero() {
            return if b.is_zero() {
                F80::zero(self.neg && nb)
            } else {
                F80 {
                    kind: Kind::Norm,
                    neg: nb,
                    exp: b.exp,
                    sig: b.sig,
                }
            };
        }
        if b.is_zero() {
            return self;
        }
        let (mut na, mut nbb, mut ea, mut eb, mut sa, mut sb) =
            (self.neg, nb, self.exp, b.exp, self.sig, b.sig);
        if ea < eb {
            std::mem::swap(&mut ea, &mut eb);
            std::mem::swap(&mut sa, &mut sb);
            std::mem::swap(&mut na, &mut nbb);
        }
        let k = ea - 126;
        let a = (sa as u128) << 63;
        let d = ea - eb;
        let (bwin, frac) = if d <= 63 {
            (((sb as u128) << (63 - d)), Frac::Zero)
        } else {
            let sh = (d - 63) as u32;
            if sh >= 64 {
                (0u128, Frac::Nonzero)
            } else {
                let mask = ((1u64 << sh) - 1) as u128;
                (
                    (sb >> sh) as u128,
                    Frac::Exact {
                        num: (sb as u128) & mask,
                        den: 1u128 << sh,
                    },
                )
            }
        };
        if na == nbb {
            return F80::from_window(a + bwin, k, frac, na);
        }
        if d == 0 {
            return match sa.cmp(&sb) {
                Ordering::Equal => F80::zero(false),
                Ordering::Greater => F80::from_window(((sa - sb) as u128) << 63, k, Frac::Zero, na),
                Ordering::Less => F80::from_window(((sb - sa) as u128) << 63, k, Frac::Zero, nbb),
            };
        }
        let m = a - bwin;
        if frac.nonzero() {
            let nf = match frac {
                Frac::Exact { num, den } => Frac::Exact {
                    num: den - num,
                    den,
                },
                _ => Frac::Nonzero,
            };
            F80::from_window(m - 1, k, nf, na)
        } else {
            F80::from_window(m, k, Frac::Zero, na)
        }
    }

    pub fn mul_ld(self, b: F80) -> F80 {
        if self.is_nan() {
            return self;
        }
        if b.is_nan() {
            return b;
        }
        let neg = self.neg ^ b.neg;
        let (sz, bz) = (self.is_zero(), b.is_zero());
        let (si, bi) = (self.is_inf(), b.is_inf());
        if (sz && bi) || (si && bz) {
            return F80::nan();
        }
        if si || bi {
            return F80::inf(neg);
        }
        if sz || bz {
            return F80::zero(neg);
        }
        let w = (self.sig as u128) * (b.sig as u128);
        F80::from_window(w, self.exp + b.exp - 126, Frac::Zero, neg)
    }

    pub fn div_ld(self, b: F80) -> F80 {
        if self.is_nan() {
            return self;
        }
        if b.is_nan() {
            return b;
        }
        let neg = self.neg ^ b.neg;
        let (si, bi) = (self.is_inf(), b.is_inf());
        let (sz, bz) = (self.is_zero(), b.is_zero());
        if si && bi {
            return F80::nan();
        }
        if si {
            return F80::inf(neg);
        }
        if bi {
            return F80::zero(neg);
        }
        if sz && bz {
            return F80::nan();
        }
        if sz {
            return F80::zero(neg);
        }
        if bz {
            return F80::inf(neg);
        }
        let sb = b.sig as u128;
        let num = (self.sig as u128) << 64;
        let q = num / sb;
        let r = num - q * sb;
        F80::from_window(
            q,
            self.exp - b.exp - 64,
            Frac::Exact { num: r, den: sb },
            neg,
        )
    }

    pub fn abs(self) -> F80 {
        F80 { neg: false, ..self }
    }

    pub fn negated(self) -> F80 {
        F80 {
            neg: !self.neg,
            ..self
        }
    }

    pub fn is_negative(self) -> bool {
        self.neg
    }

    /// (class, exponent, significand) triple ordered by magnitude.
    fn mag(self) -> (u8, i32, u64) {
        match self.kind {
            Kind::Zero => (0, 0, 0),
            Kind::Norm => (1, self.exp, self.sig),
            Kind::Inf => (2, 0, 0),
            Kind::Nan => (3, 0, 0),
        }
    }

    pub fn cmp_ld(self, b: F80) -> Option<Ordering> {
        if self.is_nan() || b.is_nan() {
            return None;
        }
        let (am, bm) = (self.mag(), b.mag());
        if am == bm {
            return Some(Ordering::Equal);
        }
        if am.0 == 0 && bm.0 == 0 {
            return Some(Ordering::Equal);
        }
        if self.neg != b.neg {
            return Some(if self.neg {
                Ordering::Less
            } else {
                Ordering::Greater
            });
        }
        Some(if self.neg {
            am.cmp(&bm).reverse()
        } else {
            am.cmp(&bm)
        })
    }

    pub fn min(self, b: F80) -> F80 {
        match self.cmp_ld(b) {
            Some(Ordering::Less) | Some(Ordering::Equal) => self,
            Some(_) => b,
            None => {
                if self.is_nan() {
                    b
                } else {
                    self
                }
            }
        }
    }

    pub fn max(self, b: F80) -> F80 {
        match self.cmp_ld(b) {
            Some(Ordering::Greater) | Some(Ordering::Equal) => self,
            Some(_) => b,
            None => {
                if self.is_nan() {
                    b
                } else {
                    self
                }
            }
        }
    }

    /// x87 `FTST`/`FCOM` condition-code word.
    pub fn compare_status(a: F80, b: F80) -> u16 {
        match a.cmp_ld(b) {
            None => 0x4500,
            Some(Ordering::Less) => 0x0100,
            Some(Ordering::Equal) => 0x4000,
            Some(Ordering::Greater) => 0,
        }
    }
}

impl core::ops::Add for F80 {
    type Output = F80;
    fn add(self, b: F80) -> F80 {
        F80::combine(self, b, false)
    }
}
impl core::ops::Sub for F80 {
    type Output = F80;
    fn sub(self, b: F80) -> F80 {
        F80::combine(self, b, true)
    }
}
impl core::ops::Mul for F80 {
    type Output = F80;
    fn mul(self, b: F80) -> F80 {
        self.mul_ld(b)
    }
}
impl core::ops::Div for F80 {
    type Output = F80;
    fn div(self, b: F80) -> F80 {
        self.div_ld(b)
    }
}

impl PartialOrd for F80 {
    fn partial_cmp(&self, b: &F80) -> Option<Ordering> {
        self.cmp_ld(*b)
    }
}

impl PartialEq for F80 {
    fn eq(&self, b: &F80) -> bool {
        matches!(self.cmp_ld(*b), Some(Ordering::Equal))
    }
}

impl F80 {
    // ---- exact wide conversions ---------------------------------------

    pub fn from_u64(v: u64) -> F80 {
        if v == 0 {
            return F80::zero(false);
        }
        let p = 63 - v.leading_zeros() as i32;
        F80::normalized(false, p, v << (63 - p) as u32)
    }

    pub fn from_i64(v: i64) -> F80 {
        if v < 0 {
            F80 {
                neg: true,
                ..F80::from_u64((v as i128).unsigned_abs() as u64)
            }
        } else {
            F80::from_u64(v as u64)
        }
    }

    pub fn from_u32(v: u32) -> F80 {
        F80::from_u64(u64::from(v))
    }
    pub fn from_i32(v: i32) -> F80 {
        F80::from_i64(i64::from(v))
    }

    pub fn from_f32_bits(bits: u32) -> F80 {
        let neg = bits >> 31 != 0;
        let biased = ((bits >> 23) & 0xff) as i32;
        let frac = bits & 0x7f_ffff;
        if biased == 0xff {
            return if frac == 0 {
                F80::inf(neg)
            } else {
                F80::nan_payload(neg, (1u64 << 63) | (1u64 << 62) | ((frac as u64) << 40))
            };
        }
        if biased == 0 {
            if frac == 0 {
                return F80::zero(neg);
            }
            let p = 31 - frac.leading_zeros() as i32;
            return F80 {
                kind: Kind::Norm,
                neg,
                exp: -149 + p,
                sig: (frac as u64) << (63 - p) as u32,
            };
        }
        F80 {
            kind: Kind::Norm,
            neg,
            exp: biased - 127,
            sig: ((frac as u64) << 40) | (1u64 << 63),
        }
    }

    pub fn from_f64_bits(bits: u64) -> F80 {
        let neg = bits >> 63 != 0;
        let biased = ((bits >> 52) & 0x7ff) as i32;
        let frac = bits & 0x000f_ffff_ffff_ffff;
        if biased == 0x7ff {
            return if frac == 0 {
                F80::inf(neg)
            } else {
                F80::nan_payload(neg, (1u64 << 63) | (1u64 << 62) | (frac << 11))
            };
        }
        if biased == 0 {
            if frac == 0 {
                return F80::zero(neg);
            }
            let p = 63 - frac.leading_zeros() as i32;
            return F80 {
                kind: Kind::Norm,
                neg,
                exp: -1074 + p,
                sig: frac << (63 - p) as u32,
            };
        }
        F80 {
            kind: Kind::Norm,
            neg,
            exp: biased - 1023,
            sig: (frac << 11) | (1u64 << 63),
        }
    }

    pub fn from_f32(v: f32) -> F80 {
        F80::from_f32_bits(v.to_bits())
    }
    pub fn from_f64(v: f64) -> F80 {
        F80::from_f64_bits(v.to_bits())
    }

    pub fn to_f64(self) -> f64 {
        f64::from_bits(self.to_f64_bits())
    }

    /// Truncating conversion (C `long double -> int` semantics).
    pub fn to_i64_trunc(self) -> i64 {
        match self.kind {
            Kind::Zero | Kind::Nan => 0,
            Kind::Inf => {
                if self.neg {
                    i64::MIN
                } else {
                    i64::MAX
                }
            }
            Kind::Norm => {
                let e = self.exp;
                if e < 0 {
                    return 0;
                }
                if e > 63 {
                    return if self.neg { i64::MIN } else { i64::MAX };
                }
                let v = if e >= 63 {
                    (self.sig as u128) << (e - 63)
                } else {
                    (self.sig as u128) >> (63 - e)
                };
                let r = v as i64;
                if self.neg {
                    -r
                } else {
                    r
                }
            }
        }
    }

    // ---- x87 80-bit little-endian encoding ----------------------------

    pub fn to_x87_bytes(self) -> [u8; 10] {
        let sign = (self.neg as u8) << 7;
        match self.kind {
            Kind::Zero => [0, 0, 0, 0, 0, 0, 0, 0, 0, sign],
            Kind::Nan => pack10(self.sig, 0x7fff, sign),
            Kind::Inf => pack10(0x8000_0000_0000_0000u64, 0x7fff, sign),
            Kind::Norm => {
                let biased = self.exp + 16383;
                if biased > 32766 {
                    return pack10(0x8000_0000_0000_0000u64, 0x7fff, sign);
                }
                let (field, sig) = if biased < 1 {
                    let sh = (1 - biased) as u32;
                    if sh >= 64 {
                        (0u16, 0u64)
                    } else {
                        let kept = self.sig >> sh;
                        let half = 1u64 << (sh - 1);
                        let low = self.sig & ((1u128 << sh) as u64 - 1);
                        let mut kept = kept;
                        let up = match low.cmp(&half) {
                            Ordering::Greater => true,
                            Ordering::Less => false,
                            Ordering::Equal => kept & 1 == 1,
                        };
                        if up {
                            kept += 1;
                        }
                        (0u16, kept)
                    }
                } else {
                    (biased as u16, self.sig)
                };
                pack10(sig, field as u16, sign)
            }
        }
    }

    pub fn from_x87_bytes(b: &[u8; 10]) -> F80 {
        let neg = b[9] >> 7 != 0;
        let biased = (((b[9] as u32 & 0x7f) << 8) | b[8] as u32) as i32;
        let sig = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
        if biased == 0x7fff {
            return if sig == 0x8000_0000_0000_0000 {
                F80::inf(neg)
            } else {
                F80::nan_payload(neg, sig)
            };
        }
        if biased == 0 && sig == 0 {
            return F80::zero(neg);
        }
        let mut exp = if biased == 0 { -16382 } else { biased - 16383 };
        let mut s = sig;
        while s >> 63 == 0 {
            s <<= 1;
            exp -= 1;
        }
        F80 {
            kind: Kind::Norm,
            neg,
            exp,
            sig: s,
        }
    }

    // ---- narrowing to binary32 / binary64 -----------------------------

    /// Single round-to-nearest-even reduction; returns (biased field, fraction).
    fn narrow_parts(&self, mb: u32, emin: i32, emax: i32, bias: i32) -> (u64, u64) {
        let w = self.sig as u128;
        let k = self.exp - 63;
        let mut e = if self.exp < emin { emin } else { self.exp };
        let r = (e - mb as i32) - k;
        let mut kept: u64 = if r >= 128 {
            0
        } else {
            (w >> (r as u32)) as u64
        };
        let ord = if r > 128 {
            Ordering::Less
        } else if r == 128 {
            w.cmp(&(1u128 << 127))
        } else {
            let ru = r as u32;
            (w & (((1u128 << ru) - 1) as u128)).cmp(&(1u128 << (ru - 1)))
        };
        if round_up_from(ord, kept & 1 == 1, Frac::Zero) {
            kept = kept.wrapping_add(1);
        }
        if self.exp >= emin {
            if kept >= (1u64 << (mb + 1)) {
                kept >>= 1;
                e += 1;
            }
            if e > emax {
                return ((2 * bias + 1) as u64, 0);
            }
            ((e + bias) as u64, kept - (1u64 << mb))
        } else if kept >= (1u64 << mb) {
            (1, 0)
        } else {
            (0, kept)
        }
    }

    pub fn to_f32_bits(self) -> u32 {
        let sign = (self.neg as u32) << 31;
        match self.kind {
            Kind::Zero => sign,
            Kind::Inf => sign | 0x7f80_0000,
            Kind::Nan => sign | 0x7f80_0000 | (((self.sig >> 40) & 0x7f_ffff) as u32),
            Kind::Norm => {
                let (b, f) = self.narrow_parts(23, -126, 127, 127);
                sign | ((b as u32) << 23) | (f as u32)
            }
        }
    }

    pub fn to_f64_bits(self) -> u64 {
        let sign = (self.neg as u64) << 63;
        match self.kind {
            Kind::Zero => sign,
            Kind::Inf => sign | 0x7ff0_0000_0000_0000,
            Kind::Nan => sign | 0x7ff0_0000_0000_0000 | ((self.sig >> 11) & 0x000f_ffff_ffff_ffff),
            Kind::Norm => {
                let (b, f) = self.narrow_parts(52, -1022, 1023, 1023);
                sign | (b << 52) | f
            }
        }
    }

    pub fn to_f32(self) -> f32 {
        f32::from_bits(self.to_f32_bits())
    }
}

fn pack10(sig: u64, field: u16, sign: u8) -> [u8; 10] {
    let mut out = [0u8; 10];
    out[..8].copy_from_slice(&sig.to_le_bytes());
    let fb = field.to_le_bytes();
    out[8] = fb[0];
    out[9] = fb[1] | sign;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw10(v: F80) -> String {
        v.to_x87_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// numpy reports every invalid x87 operation as the *negative* default
    /// QNaN.  Probe (work/nan4.py): 0/0, 0/-0, -0/0, -0/-0, inf/inf, inf-inf
    /// and 0*inf all give raw 00000000000000c0ffff / f32 0xffc00000.
    #[test]
    fn invalid_operations_give_negative_default_qnan() {
        let cases = [
            (F80::ZERO, F80::ZERO, 0),
            (F80::ZERO, F80::zero(true), 0),
            (F80::zero(true), F80::ZERO, 0),
            (F80::zero(true), F80::zero(true), 0),
            (F80::inf(false), F80::inf(false), 0),
            (F80::inf(false), F80::inf(false), 1),
            (F80::inf(true), F80::inf(true), 1),
            (F80::ZERO, F80::inf(false), 2),
            (F80::inf(false), F80::ZERO, 2),
            (F80::zero(true), F80::inf(false), 2),
        ];
        for (a, b, op) in cases {
            let r = match op {
                0 => a / b,
                1 => a - b,
                _ => a * b,
            };
            assert!(r.is_nan(), "{a:?} {b:?} op{op}");
            assert_eq!(raw10(r), "00000000000000c0ffff");
            assert_eq!(r.to_f32_bits(), 0xffc0_0000);
            assert_eq!(r.to_f64_bits(), 0xfff8_0000_0000_0000);
        }
    }

    /// A NaN operand is returned unchanged, sign and payload included, and the
    /// *first* one in source order wins (probe work/nan3.py).
    #[test]
    fn nan_propagates_first_operand_in_source_order() {
        let pn = F80::from_f32_bits(0x7fc0_0000);
        let nn = F80::from_f32_bits(0xffc0_0000);
        let one = F80::from_f32_bits(0x3f80_0000);
        let two = F80::from_f32_bits(0x4000_0000);
        let checks: [(F80, F80, u32, u32); 15] = [
            (pn, one, 0, 0x7fc0_0000),
            (nn, one, 0, 0xffc0_0000),
            (one, pn, 0, 0x7fc0_0000),
            (one, nn, 0, 0xffc0_0000),
            (pn, nn, 0, 0x7fc0_0000),
            (nn, pn, 0, 0xffc0_0000),
            (pn, one, 1, 0x7fc0_0000),
            (one, nn, 1, 0xffc0_0000),
            (nn, pn, 1, 0xffc0_0000),
            (nn, two, 2, 0xffc0_0000),
            (one, pn, 2, 0x7fc0_0000),
            (pn, nn, 2, 0x7fc0_0000),
            (nn, two, 3, 0xffc0_0000),
            (one, nn, 3, 0xffc0_0000),
            (pn, nn, 3, 0x7fc0_0000),
        ];
        for (a, b, op, want) in checks {
            let r = match op {
                0 => a + b,
                1 => a - b,
                2 => a * b,
                _ => a / b,
            };
            assert_eq!(r.to_f32_bits(), want, "op{op}");
        }
        // inf - (-inf) is +inf, not an invalid operation.
        assert_eq!(
            (F80::inf(false) - F80::inf(true)).to_f32_bits(),
            0x7f80_0000
        );
    }

    /// Widening f32 -> extended and narrowing back preserves the NaN payload;
    /// a signalling NaN is quieted.  Probed in work/nan5.py.
    #[test]
    fn nan_payload_survives_widen_and_narrow() {
        let cases: [(u32, &str, u32); 8] = [
            (0xffc0_0000, "00000000000000c0ffff", 0xffc0_0000),
            (0x7fc0_0000, "00000000000000c0ff7f", 0x7fc0_0000),
            (0xfff8_0000, "00000000000000f8ffff", 0xfff8_0000),
            (0x7ff8_0000, "00000000000000f8ff7f", 0x7ff8_0000),
            (0x7fa0_0000, "00000000000000e0ff7f", 0x7fe0_0000),
            (0xffa0_0000, "00000000000000e0ffff", 0xffe0_0000),
            (0x7fff_ffff, "0000000000ffffffff7f", 0x7fff_ffff),
            (0x7fbf_ffff, "0000000000ffffffff7f", 0x7fff_ffff),
        ];
        for (bits, raw, narrowed) in cases {
            let v = F80::from_f32_bits(bits);
            assert!(v.is_nan(), "{bits:#x}");
            assert_eq!(raw10(v), raw, "widen {bits:#x}");
            assert_eq!(v.to_f32_bits(), narrowed, "narrow {bits:#x}");
            assert_eq!(
                F80::from_x87_bytes(&hexbytes(raw).try_into().unwrap()).to_f32_bits(),
                narrowed
            );
        }
    }

    /// exp field 0x7FFF with mantissa 0x8000000000000000 is infinity, not a
    /// NaN (probed: raw(INF) = 0000000000000080ff7f).
    #[test]
    fn infinity_encoding_matches_x87() {
        assert_eq!(raw10(F80::inf(false)), "0000000000000080ff7f");
        assert_eq!(raw10(F80::inf(true)), "0000000000000080ffff");
        assert_eq!(F80::inf(false).to_f32_bits(), 0x7f80_0000);
        assert_eq!(F80::inf(true).to_f32_bits(), 0xff80_0000);
        assert!(
            F80::from_x87_bytes(&hexbytes("0000000000000080ff7f").try_into().unwrap()).is_inf()
        );
        assert!(
            F80::from_x87_bytes(&hexbytes("0000000000000080ffff").try_into().unwrap()).is_inf()
        );
        assert!(
            F80::from_x87_bytes(&hexbytes("00000000000000c0ff7f").try_into().unwrap()).is_nan()
        );
        // Exponent overflow on store also yields infinity.
        let huge = F80::normalized(false, 17000, 1u64 << 63);
        assert_eq!(raw10(huge), "0000000000000080ff7f");
    }

    /// numpy scalar comparisons: only != is True for NaN.
    #[test]
    fn nan_comparisons_are_unordered() {
        let n = F80::nan();
        let z = F80::ZERO;
        assert_eq!(n.cmp_ld(z), None);
        assert_eq!(F80::compare_status(n, z), 0x4500);
        assert!(!matches!(n.cmp_ld(z), Some(Ordering::Equal)));
        assert!(!matches!(n.cmp_ld(z), Some(_)));
        assert_eq!(n.cmp_ld(n), None);
    }
    fn hexbytes(s: &str) -> Vec<u8> {
        (0..s.len() / 2)
            .map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap())
            .collect()
    }

    fn b10(s: &str) -> [u8; 10] {
        let v = hexbytes(s);
        assert_eq!(v.len(), 10);
        let mut out = [0u8; 10];
        out.copy_from_slice(&v);
        out
    }

    fn le32(s: &str) -> u32 {
        let v = hexbytes(s);
        u32::from_le_bytes([v[0], v[1], v[2], v[3]])
    }

    fn le64(s: &str) -> u64 {
        let mut a = [0u8; 8];
        a.copy_from_slice(&hexbytes(s));
        u64::from_le_bytes(a)
    }

    fn vectors(name: &str) -> Option<String> {
        // Optional high-volume corpus produced by work/f80_vectors.py from the
        // reference semantics.  It lives outside the crate, so a missing file
        // skips the vector sweep instead of failing the suite.
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("work")
            .join(name);
        match std::fs::read_to_string(&p) {
            Ok(text) => Some(text),
            Err(_) => {
                eprintln!(
                    "atrac3: skipping {name}, corpus not present at {}",
                    p.display()
                );
                None
            }
        }
    }

    #[test]
    fn single_vectors() {
        let mut n = 0usize;
        let Some(text) = vectors("f80_single.txt") else {
            return;
        };
        for line in text.lines() {
            let c: Vec<&str> = line.split(' ').collect();
            let raw = b10(c[0]);
            let v = F80::from_x87_bytes(&raw);
            assert_eq!(v.to_x87_bytes(), raw, "line {n} ld roundtrip");
            assert_eq!(v.to_f32_bits(), le32(c[1]), "line {n} f32");
            assert_eq!(v.to_f64_bits(), le64(c[2]), "line {n} f64");
            n += 1;
        }
        assert!(n > 50_000, "only {n} vectors");
    }

    #[test]
    fn pair_vectors() {
        let mut n = 0usize;
        let Some(text) = vectors("f80_pairs.txt") else {
            return;
        };
        for line in text.lines() {
            let c: Vec<&str> = line.split(' ').collect();
            let a = F80::from_x87_bytes(&b10(c[0]));
            let b = F80::from_x87_bytes(&b10(c[1]));
            let check = |got: F80, want: &str, what: &str| {
                assert_eq!(got.to_x87_bytes(), b10(want), "line {n} {what}: {got:?}");
            };
            check(a + b, c[2], "add");
            check(a - b, c[3], "sub");
            check(a * b, c[4], "mul");
            check(a / b, c[5], "div");
            n += 1;
        }
        assert!(n > 100_000, "only {n} vectors");
    }

    #[test]
    fn basic_roundtrip() {
        assert_eq!(F80::from_f32(1.0).to_f32_bits(), 0x3f80_0000);
        assert_eq!(F80::from_f32(-0.5).to_f64_bits(), (-0.5f64).to_bits());
        assert_eq!(F80::from_i32(-12345).to_i64_trunc(), -12345);
        assert_eq!(
            (F80::from_i32(1) / F80::from_i32(3)).to_f32_bits(),
            (1.0f32 / 3.0f32).to_bits()
        );
        assert_eq!(F80::from_u64(0).to_x87_bytes(), [0u8; 10]);
        assert!(F80::from_f32(1.0) > F80::from_f32(0.999_999_94));
        let b7 = F80::from_i32(7).to_x87_bytes();
        assert_eq!(u16::from_le_bytes([b7[8], b7[9] & 0x7f]), 16385);
    }

    /// Every binary32 subnormal plus a dense sweep of normals must survive
    /// x87 extended -> binary32 unchanged (no double rounding).
    #[test]
    fn f32_exhaustive_roundtrip() {
        for bits in 1u32..0x0080_0000 {
            assert_eq!(
                F80::from_f32_bits(bits).to_f32_bits(),
                bits,
                "sub {bits:#010x}"
            );
        }
        for bits in 0x007f_fff0u32..0x0080_0020 {
            assert_eq!(
                F80::from_f32_bits(bits).to_f32_bits(),
                bits,
                "edge {bits:#010x}"
            );
        }
        for biased in 0u32..0xff {
            for frac in [0u32, 1, 0x3f_ffff, 0x40_0000, 0x7f_ffff] {
                let bits = (biased << 23) | frac;
                assert_eq!(
                    F80::from_f32_bits(bits).to_f32_bits(),
                    bits,
                    "norm {bits:#010x}"
                );
                assert_eq!(
                    F80::from_f32_bits(bits).to_f64_bits(),
                    f64::from(f32::from_bits(bits)).to_bits(),
                    "wid {bits:#010x}"
                );
            }
        }
        for bits in 1u64..0x0010_0000 {
            assert_eq!(
                F80::from_f64_bits(bits).to_f64_bits(),
                bits,
                "dsub {bits:#018x}"
            );
        }
        for bits in 0x000f_ffff_ffff_fff0u64..0x0010_0000_0000_0020 {
            assert_eq!(
                F80::from_f64_bits(bits).to_f64_bits(),
                bits,
                "dedge {bits:#018x}"
            );
        }
        assert_eq!(F80::from_f32_bits(0x007f_ffff).to_f32_bits(), 0x007f_ffff);
        assert_eq!(
            F80::from_f64_bits(0x000f_ffff_ffff_ffff).to_f64_bits(),
            0x000f_ffff_ffff_ffff
        );
    }

    #[test]
    fn tiny_values_underflow() {
        let tiny = F80::from_f32_bits(0x007f_ffff) * F80::from_f32(0.5);
        assert_eq!(tiny.to_f32_bits(), 0x0040_0000);
        assert_eq!(F80::from_f32(0.0).to_f64_bits(), 0);
        assert_eq!(F80::zero(true).to_f32_bits(), 0x8000_0000);
    }
}
