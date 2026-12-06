//! ATRAC3plus 16-point synthesis transform.
//!
//! 1:1 port of `native_synth_dct.py` from the frozen R179 audit reference
//! (live instructions 0x2a0727..0x2a0b1b).  The reference is a transcribed
//! instruction stream: `xmm` operands are SSE binary32 lanes whose every ALU
//! operation rounds once, while the `s` operand stack and the `m` memory image
//! hold Python floats (binary64).  Scalar traffic therefore only rounds at the
//! `m[addr] = f32(s.pop(0))` stores, which is reproduced literally below.

use crate::atrac3plus::bits::CoreResult;
use crate::atrac3plus::common::{domain, f32r};
use crate::atrac3plus::tables::{SYNTH_COEFF, SYNTH_HALF};

/// Words in the emulated memory image (highest addressed slot is 0x16c).
const WORDS: usize = 92;

/// `C[i]`: one synthesis coefficient widened to binary64.
#[inline(always)]
fn cf(index: usize) -> f64 {
    f64::from(SYNTH_COEFF[index])
}

/// `load4`: four consecutive words from the memory image.
#[inline(always)]
fn load4(m: &[f64; WORDS], addr: usize) -> [f64; 4] {
    let base = addr >> 2;
    [m[base], m[base + 1], m[base + 2], m[base + 3]]
}

/// `store4`: write four words back into the memory image.
#[inline(always)]
fn store4(m: &mut [f64; WORDS], addr: usize, value: &[f64; 4]) {
    let base = addr >> 2;
    m[base] = value[0];
    m[base + 1] = value[1];
    m[base + 2] = value[2];
    m[base + 3] = value[3];
}

/// `xmm[::-1]`: lane reversal.
#[inline(always)]
pub(crate) fn rev(value: &[f64; 4]) -> [f64; 4] {
    [value[3], value[2], value[1], value[0]]
}

/// `tuple(f32(x + y) ...)`: lane-wise binary32 add.
#[inline(always)]
pub(crate) fn addf(left: &[f64; 4], right: &[f64; 4]) -> [f64; 4] {
    [
        f64::from(f32r(left[0] + right[0])),
        f64::from(f32r(left[1] + right[1])),
        f64::from(f32r(left[2] + right[2])),
        f64::from(f32r(left[3] + right[3])),
    ]
}

/// `tuple(f32(x - y) ...)`: lane-wise binary32 subtract.
#[inline(always)]
pub(crate) fn subf(left: &[f64; 4], right: &[f64; 4]) -> [f64; 4] {
    [
        f64::from(f32r(left[0] - right[0])),
        f64::from(f32r(left[1] - right[1])),
        f64::from(f32r(left[2] - right[2])),
        f64::from(f32r(left[3] - right[3])),
    ]
}

/// `tuple(f32(x * y) ...)`: lane-wise binary32 multiply.
#[inline(always)]
pub(crate) fn mulf(left: &[f64; 4], right: &[f64; 4]) -> [f64; 4] {
    [
        f64::from(f32r(left[0] * right[0])),
        f64::from(f32r(left[1] * right[1])),
        f64::from(f32r(left[2] * right[2])),
        f64::from(f32r(left[3] * right[3])),
    ]
}

/// `scale_input`: synthesis scaling of one time sample across 16 subbands.
pub fn scale_input(bands: &[[f32; 128]; 16], sample: usize) -> CoreResult<[f64; 16]> {
    if sample >= 128 {
        return Err(domain("synthesis sample"));
    }
    let mut out = [0.0f64; 16];
    for (index, band) in bands.iter().enumerate() {
        out[index] = f64::from(f32r(f64::from(band[sample]) * cf(index)));
    }
    Ok(out)
}

/// `transform_scaled`: the transcribed 16-point synthesis transform.
pub fn transform_scaled(values: &[f64; 16]) -> [f64; 16] {
    let mut m = [0.0f64; WORDS];
    for (index, value) in values.iter().enumerate() {
        m[(0x130 >> 2) + index] = *value;
    }
    let mut s: Vec<f64> = Vec::new();
    let half_value = f64::from(SYNTH_HALF);
    let mut xmm4 = load4(&m, 0x130);
    let mut xmm5 = load4(&m, 0x150);
    let mut xmm1 = xmm4;
    let mut xmm0 = load4(&m, 0x140);
    xmm0 = rev(&xmm0);
    let mut xmm2 = xmm0;
    let mut xmm3 = load4(&m, 0x160);
    xmm2 = addf(&xmm2, &xmm5);
    xmm3 = rev(&xmm3);
    xmm1 = addf(&xmm1, &xmm3);
    let mut xmm6 = xmm1;
    xmm1 = subf(&xmm1, &xmm2);
    xmm6 = addf(&xmm6, &xmm2);
    store4(&mut m, 0x30, &xmm6);
    s.insert(0, m[0x3c >> 2]);
    s[0] = s[0] + m[0x38 >> 2];
    xmm2 = xmm1;
    xmm1 = [cf(24), cf(25), cf(26), cf(27)];
    xmm6 = xmm1;
    s[0] = s[0] + m[0x34 >> 2];
    xmm6 = mulf(&xmm6, &xmm2);
    store4(&mut m, 0x40, &xmm6);
    xmm0 = subf(&xmm0, &xmm5);
    xmm2 = xmm0;
    s[0] = s[0] + m[0x30 >> 2];
    xmm0 = [cf(20), cf(21), cf(22), cf(23)];
    xmm4 = subf(&xmm4, &xmm3);
    xmm0 = rev(&xmm0);
    s[0] = s[0] * half_value;
    xmm0 = mulf(&xmm0, &xmm2);
    xmm2 = xmm0;
    xmm0 = [cf(16), cf(17), cf(18), cf(19)];
    xmm0 = mulf(&xmm0, &xmm4);
    xmm3 = xmm0;
    m[0x80 >> 2] = f64::from(f32r(s.remove(0)));
    s.insert(0, m[0x30 >> 2]);
    s[0] = s[0] - m[0x34 >> 2];
    xmm0 = subf(&xmm0, &xmm2);
    xmm3 = addf(&xmm3, &xmm2);
    xmm1 = mulf(&xmm1, &xmm0);
    store4(&mut m, 0x50, &xmm3);
    s[0] = s[0] - m[0x38 >> 2];
    store4(&mut m, 0x60, &xmm1);
    s[0] = s[0] + m[0x3c >> 2];
    s[0] = s[0] * cf(32);
    s.insert(0, m[0x30 >> 2]);
    s[0] = s[0] - m[0x3c >> 2];
    s[0] = s[0] * cf(28);
    s.insert(0, m[0x34 >> 2]);
    s[0] = s[0] - m[0x38 >> 2];
    s[0] = s[0] * cf(29);
    s.insert(0, cf(33));
    s[0] = s[0] * s[2];
    s.insert(0, cf(34));
    s[0] = s[0] * s[2];
    s[1] = s[1] - s[0];
    s.remove(0);
    m[0x120 >> 2] = f64::from(f32r(s.remove(0)));
    s.insert(0, m[0x40 >> 2]);
    s[0] = s[0] - m[0x4c >> 2];
    s[0] = s[0] * cf(30);
    s.insert(0, m[0x44 >> 2]);
    s[0] = s[0] - m[0x48 >> 2];
    s[0] = s[0] * cf(31);
    s.insert(0, m[0x48 >> 2]);
    s[0] = s[0] + m[0x44 >> 2];
    s[0] = s[0] + m[0x4c >> 2];
    s[0] = s[0] + m[0x40 >> 2];
    s[0] = s[0] * half_value;
    m[0xf8 >> 2] = f64::from(f32r(s.remove(0)));
    s.insert(0, s[0]);
    s[0] = s[0] + s[2];
    s[0] = s[0] * half_value;
    s[0] = s[0] - m[0xf8 >> 2];
    m[0x108 >> 2] = f64::from(f32r(s.remove(0)));
    s.insert(0, m[0x40 >> 2]);
    s[0] = s[0] - m[0x44 >> 2];
    s[0] = s[0] - m[0x48 >> 2];
    s[0] = s[0] + m[0x4c >> 2];
    s[0] = s[0] * cf(32);
    s[0] = s[0] - m[0x108 >> 2];
    m[0x118 >> 2] = f64::from(f32r(s.remove(0)));
    s.insert(0, cf(33));
    s[0] = s[0] * s[2];
    s.swap(0, 1);
    s[0] = s[0] * cf(34);
    s[1] = s[1] - s[0];
    s.remove(0);
    s[0] = s[0] - m[0x118 >> 2];
    m[0x128 >> 2] = f64::from(f32r(s.remove(0)));
    s.remove(0);
    s.insert(0, m[0x5c >> 2]);
    s[0] = s[0] + m[0x58 >> 2];
    s[0] = s[0] + m[0x54 >> 2];
    s[0] = s[0] + m[0x50 >> 2];
    s[0] = s[0] * half_value;
    s.insert(0, m[0x80 >> 2]);
    s[0] = s[1] - s[0];
    m[0x84 >> 2] = f64::from(f32r(s.remove(0)));
    s.insert(0, m[0xf8 >> 2]);
    s[0] = s[0] - m[0x84 >> 2];
    m[0x88 >> 2] = f64::from(f32r(s.remove(0)));
    s.insert(0, m[0x50 >> 2]);
    s[0] = s[0] - m[0x54 >> 2];
    s[0] = s[0] - m[0x58 >> 2];
    s[0] = s[0] + m[0x5c >> 2];
    s[0] = s[0] * cf(32);
    m[0xe0 >> 2] = f64::from(f32r(s.remove(0)));
    s.insert(0, m[0x50 >> 2]);
    s[0] = s[0] - m[0x5c >> 2];
    s[0] = s[0] * cf(28);
    s.insert(0, m[0x54 >> 2]);
    s[0] = s[0] - m[0x58 >> 2];
    s[0] = s[0] * cf(29);
    s.insert(0, s[1]);
    s[0] = s[0] * cf(33);
    s.insert(0, s[1]);
    s[0] = s[0] * cf(34);
    s[1] = s[1] - s[0];
    s.remove(0);
    m[0xe8 >> 2] = f64::from(f32r(s.remove(0)));
    s.insert(0, m[0x6c >> 2]);
    s[0] = s[0] + m[0x68 >> 2];
    s[0] = s[0] + m[0x64 >> 2];
    s[0] = s[0] + m[0x60 >> 2];
    s[0] = s[0] * half_value;
    s[0] = s[0] - s[3];
    s.insert(0, m[0x88 >> 2]);
    s[0] = s[1] - s[0];
    m[0x8c >> 2] = f64::from(f32r(s.remove(0)));
    s.swap(0, 1);
    s[0] = s[0] + s[2];
    s[0] = s[0] * half_value;
    s[0] = s[0] - s[1];
    m[0x104 >> 2] = f64::from(f32r(s.remove(0)));
    s.remove(0);
    s.remove(0);
    s.remove(0);
    s[0] = s[0] + s[1];
    s[0] = s[0] * half_value;
    s[0] = s[0] - m[0x8c >> 2];
    m[0x90 >> 2] = f64::from(f32r(s.remove(0)));
    s.remove(0);
    s.insert(0, m[0x60 >> 2]);
    s[0] = s[0] - m[0x6c >> 2];
    s[0] = s[0] * cf(30);
    s.insert(0, m[0x104 >> 2]);
    s[0] = s[0] - m[0x90 >> 2];
    m[0x94 >> 2] = f64::from(f32r(s.remove(0)));
    s.insert(0, m[0x64 >> 2]);
    s[0] = s[0] - m[0x68 >> 2];
    s[0] = s[0] * cf(31);
    s.insert(0, m[0x108 >> 2]);
    s[0] = s[0] - m[0x94 >> 2];
    m[0x98 >> 2] = f64::from(f32r(s.remove(0)));
    s.insert(0, s[0]);
    s[0] = s[0] + s[2];
    s[0] = s[0] - m[0x60 >> 2];
    s[0] = s[0] - m[0x64 >> 2];
    s[0] = s[0] - m[0x68 >> 2];
    s[0] = s[0] - m[0x6c >> 2];
    s[0] = s[0] * half_value;
    m[0xdc >> 2] = f64::from(f32r(s.remove(0)));
    s.insert(0, m[0x60 >> 2]);
    s[0] = s[0] - m[0x64 >> 2];
    s[0] = s[0] - m[0x68 >> 2];
    s[0] = s[0] + m[0x6c >> 2];
    s[0] = s[0] * cf(32);
    s[0] = s[0] - m[0xdc >> 2];
    m[0xe4 >> 2] = f64::from(f32r(s.remove(0)));
    s.swap(0, 1);
    s[0] = s[0] * cf(33);
    s.swap(0, 1);
    s[0] = s[0] * cf(34);
    s[1] = s[1] - s[0];
    s.remove(0);
    s[0] = s[0] - m[0xe4 >> 2];
    s.insert(0, m[0xdc >> 2]);
    s[0] = s[0] - m[0x104 >> 2];
    s.insert(0, m[0x98 >> 2]);
    s[0] = s[1] - s[0];
    m[0x9c >> 2] = f64::from(f32r(s.remove(0)));
    s.swap(0, 2);
    s[0] = s[0] - m[0x9c >> 2];
    m[0xa0 >> 2] = f64::from(f32r(s.remove(0)));
    s.insert(0, m[0xe0 >> 2]);
    s[2] = s[0] - s[2];
    s.remove(0);
    s.insert(0, m[0xa0 >> 2]);
    s[0] = s[2] - s[0];
    m[0xa4 >> 2] = f64::from(f32r(s.remove(0)));
    s.insert(0, m[0x118 >> 2]);
    s[0] = s[0] - m[0xa4 >> 2];
    m[0xa8 >> 2] = f64::from(f32r(s.remove(0)));
    s.insert(0, m[0xe4 >> 2]);
    s[2] = s[0] - s[2];
    s.remove(0);
    s.insert(0, m[0xa8 >> 2]);
    s[0] = s[2] - s[0];
    m[0xac >> 2] = f64::from(f32r(s.remove(0)));
    s.insert(0, m[0x120 >> 2]);
    s[0] = s[0] - m[0xac >> 2];
    m[0xb0 >> 2] = f64::from(f32r(s.remove(0)));
    s.insert(0, m[0xe8 >> 2]);
    s[2] = s[0] - s[2];
    s.remove(0);
    s.insert(0, m[0xb0 >> 2]);
    s[0] = s[2] - s[0];
    m[0xb4 >> 2] = f64::from(f32r(s.remove(0)));
    s.insert(0, m[0x128 >> 2]);
    s[0] = s[0] - m[0xb4 >> 2];
    m[0xb8 >> 2] = f64::from(f32r(s.remove(0)));
    s[0] = s[0] - s[1];
    s[0] = s[0] - m[0xb8 >> 2];
    m[0xbc >> 2] = f64::from(f32r(s.remove(0)));

    let base = 0x80 >> 2;
    core::array::from_fn(|i| m[base + i])
}
