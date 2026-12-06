//! Port of native_encoder_tone_fft.py (0x29e54d reorder, 0x29e74d first radix-4,
//! 0x29ec4d the two native radix-4 stages, 0x29e718 final butterfly,
//! 0x286220 real post-process, 0x29e62c power spectrum, 0x2896b0 detector loop).
//!
//! Every stage keeps the reference evaluation order.  The tables come from the
//! baked [`crate::atrac3plus::encoder::tables::TONE_FFT_SWAP_A`] arena rather than
//! `tone_fft_tables.json`, narrowing to binary32 happens exactly where the
//! reference calls `f32()`, and the terms the reference leaves in binary64
//! (`real_post` rotations and the `power_spectrum` Nyquist term) stay binary64
//! here as well.

use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::error::{self, EncoderResult};
use crate::atrac3plus::encoder::tables;

use super::accept;
use super::estimate;
use super::quant::{self, Record};
use super::{Band, BAND_SAMPLES};

/// Bins the packed real power spectrum produces, matching [`quant::PEAK_BINS`].
pub type Spectrum = [f32; quant::PEAK_BINS];

/// Largest number of tones one detector run may keep.
pub const MAX_DETECTED: i64 = 15;

/// Twiddle slot as the reference sees it: a binary64 holding a binary32 value.
#[inline]
fn twiddle(index: usize) -> f64 {
    f64::from(tables::TONE_FFT_TWIDDLE[index])
}

/// Native `_pair`: the four narrowed sum/difference terms of two sample pairs.
fn pair(window: &[f32]) -> [f64; 4] {
    [
        narrowed_sum(f64::from(window[0]), f64::from(window[2])),
        narrowed_sum(f64::from(window[1]), f64::from(window[3])),
        narrowed_difference(f64::from(window[0]), f64::from(window[2])),
        narrowed_difference(f64::from(window[1]), f64::from(window[3])),
    ]
}

/// Narrowed `f32(x + y)`, still held in binary64 the way Python holds it.
#[inline]
fn narrowed_sum(first: f64, second: f64) -> f64 {
    f64::from(f32r(first + second))
}

/// Narrowed `f32(x - y)`.
#[inline]
fn narrowed_difference(first: f64, second: f64) -> f64 {
    f64::from(f32r(first - second))
}

/// Narrowed `f32(x * y)`.
#[inline]
fn narrowed_product(first: f64, second: f64) -> f64 {
    f64::from(f32r(first * second))
}

/// Native `_rot`: one complex rotation with narrowed products.
fn rotate(first: f64, second: f64, cosine: f64, sine: f64) -> (f64, f64) {
    (
        narrowed_difference(
            narrowed_product(first, cosine),
            narrowed_product(second, sine),
        ),
        narrowed_sum(
            narrowed_product(second, cosine),
            narrowed_product(first, sine),
        ),
    )
}

/// 0x29e54d..0x29e609: zero padding plus the native pair swaps.
///
/// The reference copies both slices of a swap before writing either side, so
/// the two blocks really exchange contents even when the pair indices sit in
/// the same sixteen sample group.
pub fn reorder(signal: &[f32]) -> EncoderResult<Band> {
    if signal.len() > BAND_SAMPLES {
        return Err(error::value("FFT input length"));
    }
    let mut a = [0.0f32; BAND_SAMPLES];
    a[..signal.len()].copy_from_slice(signal);
    for (left, right) in tables::TONE_FFT_SWAP_A.iter().zip(tables::TONE_FFT_SWAP_B) {
        for offset in [0usize, 16] {
            let x = usize::from(*left) + offset;
            let y = usize::from(right) + offset;
            let head = [a[y], a[y + 1]];
            let tail = [a[x], a[x + 1]];
            a[x] = head[0];
            a[x + 1] = head[1];
            a[y] = tail[0];
            a[y + 1] = tail[1];
        }
    }
    Ok(a)
}

/// 0x29e74d: radix-4 butterflies and pre-rotation, special first 16 lanes.
///
/// A reordered window is always the full 256 samples, so unlike the sibling
/// stages this entry point takes the array type and carries no length check.
pub fn first_radix4(signal: &[f32; BAND_SAMPLES]) -> Band {
    let mut out = [0.0f32; BAND_SAMPLES];
    let mut cursor = 0usize;
    for group in 0..32usize {
        let a = pair(&signal[group * 8..group * 8 + 4]);
        let raw = pair(&signal[group * 8 + 4..group * 8 + 8]);
        let b = [raw[0], raw[1], -raw[3], raw[2]];
        let p = [
            narrowed_sum(a[0], b[0]),
            narrowed_sum(a[1], b[1]),
            narrowed_sum(a[2], b[2]),
            narrowed_sum(a[3], b[3]),
        ];
        let q = [
            narrowed_difference(a[0], b[0]),
            narrowed_difference(a[1], b[1]),
            narrowed_difference(a[2], b[2]),
            narrowed_difference(a[3], b[3]),
        ];
        let (cosine_one, sine_one) = (twiddle(group * 2), twiddle(group * 2 + 1));
        let mut cosine_two = twiddle((group / 2) * 2);
        let mut sine_two = twiddle((group / 2) * 2 + 1);
        let mut cosine_three;
        let sine_three;
        if group & 1 == 1 {
            cosine_three = f64::from(f32r((2.0 * cosine_two) * sine_one - cosine_one));
            sine_three = f64::from(f32r((2.0 * cosine_two) * cosine_one - sine_one));
            let flipped = -sine_two;
            sine_two = cosine_two;
            cosine_two = flipped;
            // The third harmonic angle is obtuse for this half of the block.
            cosine_three = -cosine_three;
        } else {
            cosine_three = f64::from(f32r(cosine_one - (2.0 * sine_two) * sine_one));
            sine_three = f64::from(f32r((2.0 * cosine_one) * sine_two - sine_one));
        }
        let lanes;
        match group {
            0 => lanes = [p[0], p[1], p[2], p[3], q[0], q[1], q[2], q[3]],
            1 => {
                let w = twiddle(2);
                let raw_b = pair(&signal[12..16]);
                lanes = [
                    p[0],
                    p[1],
                    narrowed_product(narrowed_difference(p[2], p[3]), w),
                    narrowed_product(narrowed_sum(p[2], p[3]), w),
                    narrowed_sum(-a[1], raw_b[1]),
                    q[0],
                    narrowed_product(narrowed_difference(-q[3], q[2]), w),
                    narrowed_product(narrowed_sum(-q[3], q[2]), w),
                ];
            }
            _ => {
                let first = rotate(p[2], p[3], cosine_one, sine_one);
                let second = rotate(q[0], q[1], cosine_two, sine_two);
                let third = rotate(q[2], q[3], cosine_three, sine_three);
                lanes = [
                    p[0], p[1], first.0, first.1, second.0, second.1, third.0, third.1,
                ];
            }
        }
        for value in lanes {
            out[cursor] = value as f32;
            cursor += 1;
        }
    }
    out
}

/// 0x29ec4d: the two native radix-4 stages, strides 8 and 32 floats.
///
/// Reads come from the input and writes from the copy the reference seeds with
/// `list(signal)`, so a group never sees its own output.
pub fn radix4_stage(signal: &[f32], stride: i64) -> EncoderResult<Band> {
    if signal.len() != BAND_SAMPLES || (stride != 8 && stride != 32) {
        return Err(error::value("native FFT stage shape"));
    }
    let stride = stride as usize;
    let mut out = [0.0f32; BAND_SAMPLES];
    out.copy_from_slice(signal);
    for group in 0..(BAND_SAMPLES / (4 * stride)) {
        let base = group * 4 * stride;
        let (cosine_one, sine_one) = (twiddle(group * 2), twiddle(group * 2 + 1));
        let mut cosine_two = twiddle((group / 2) * 2);
        let mut sine_two = twiddle((group / 2) * 2 + 1);
        let cosine_three;
        let sine_three;
        if group & 1 == 1 {
            cosine_three = f64::from(f32r(cosine_one - (2.0 * cosine_two) * sine_one));
            sine_three = f64::from(f32r((2.0 * cosine_two) * cosine_one - sine_one));
            let flipped = -sine_two;
            sine_two = cosine_two;
            cosine_two = flipped;
        } else {
            cosine_three = f64::from(f32r(cosine_one - (2.0 * sine_two) * sine_one));
            sine_three = f64::from(f32r((2.0 * cosine_one) * sine_two - sine_one));
        }
        let mut j = base;
        while j < base + stride {
            let u0 = f64::from(signal[j]);
            let u1 = f64::from(signal[j + 1]);
            let v0 = f64::from(signal[j + stride]);
            let v1 = f64::from(signal[j + stride + 1]);
            let w0 = f64::from(signal[j + 2 * stride]);
            let w1 = f64::from(signal[j + 2 * stride + 1]);
            let z0 = f64::from(signal[j + 3 * stride]);
            let z1 = f64::from(signal[j + 3 * stride + 1]);
            let a0 = narrowed_sum(u0, v0);
            let a1 = narrowed_sum(u1, v1);
            let b0 = narrowed_difference(u0, v0);
            let b1 = narrowed_difference(u1, v1);
            let c0 = narrowed_sum(w0, z0);
            let c1 = narrowed_sum(w1, z1);
            let d0 = narrowed_difference(w0, z0);
            let d1 = narrowed_difference(w1, z1);
            let y0 = (narrowed_sum(a0, c0), narrowed_sum(a1, c1));
            let mut y1 = (narrowed_difference(b0, d1), narrowed_sum(b1, d0));
            let mut y2 = (narrowed_difference(a0, c0), narrowed_difference(a1, c1));
            let mut y3 = (narrowed_sum(b0, d1), narrowed_difference(b1, d0));
            if group == 1 {
                let w = twiddle(2);
                y1 = (
                    narrowed_product(narrowed_difference(y1.0, y1.1), w),
                    narrowed_product(narrowed_sum(y1.0, y1.1), w),
                );
                y2 = (narrowed_difference(c1, a1), narrowed_difference(a0, c0));
                let negative_imag = narrowed_sum(-b1, d0);
                y3 = (
                    narrowed_product(narrowed_difference(negative_imag, y3.0), w),
                    narrowed_product(narrowed_sum(negative_imag, y3.0), w),
                );
            } else if group != 0 {
                y1 = rotate(y1.0, y1.1, cosine_one, sine_one);
                y2 = rotate(y2.0, y2.1, cosine_two, sine_two);
                y3 = rotate(y3.0, y3.1, cosine_three, sine_three);
            }
            out[j] = y0.0 as f32;
            out[j + 1] = y0.1 as f32;
            out[j + stride] = y1.0 as f32;
            out[j + stride + 1] = y1.1 as f32;
            out[j + 2 * stride] = y2.0 as f32;
            out[j + 2 * stride + 1] = y2.1 as f32;
            out[j + 3 * stride] = y3.0 as f32;
            out[j + 3 * stride + 1] = y3.1 as f32;
            j += 2;
        }
    }
    Ok(out)
}

/// 0x29e718..0x29e741: independent SSE add/sub lanes.
pub fn final_butterfly(signal: &[f32]) -> EncoderResult<Band> {
    if signal.len() != BAND_SAMPLES {
        return Err(error::value("FFT length"));
    }
    let half = BAND_SAMPLES / 2;
    let mut out = [0.0f32; BAND_SAMPLES];
    for index in 0..half {
        let first = f64::from(signal[index]);
        let second = f64::from(signal[index + half]);
        out[index] = f32r(first + second);
        out[index + half] = f32r(first - second);
    }
    Ok(out)
}

/// 0x286220: x87 double precision with an explicit binary32 temporary.
///
/// The `s` term of the rotation is the one value the reference never narrows
/// before using it, so it stays binary64 here too.
pub fn real_post(signal: &[f32]) -> EncoderResult<Band> {
    if signal.len() != BAND_SAMPLES {
        return Err(error::value("FFT length"));
    }
    let mut a = [0.0f64; BAND_SAMPLES];
    for (slot, value) in a.iter_mut().zip(signal) {
        *slot = f64::from(*value);
    }
    let half = f64::from(tables::TONE_FFT_HALF);
    for k in 1..64usize {
        let i = 2 * k;
        let j = BAND_SAMPLES - i;
        let c = a[i] - a[j];
        let d = a[j + 1] + a[i + 1];
        let u = half - f64::from(tables::TONE_FFT_POST[64 - k]);
        let v = f64::from(tables::TONE_FFT_POST[k]);
        let r = f64::from(f32r(c * u - d * v));
        let s = c * v + d * u;
        a[i] = f64::from(f32r(a[i] - r));
        a[i + 1] = f64::from(f32r(a[i + 1] - s));
        a[j] = f64::from(f32r(a[j] + r));
        a[j + 1] = f64::from(f32r(a[j + 1] - s));
    }
    let mut out = [0.0f32; BAND_SAMPLES];
    for (slot, value) in out.iter_mut().zip(a) {
        *slot = value as f32;
    }
    Ok(out)
}

/// 0x29e62c..0x29e6d3: DC, 127 complex bins and the Nyquist term.
///
/// `ny` is the one accumulator the reference keeps in binary64 all the way to
/// its final `f32(ny * ny)`.
pub fn power_spectrum(post: &[f32]) -> EncoderResult<Spectrum> {
    if post.len() != BAND_SAMPLES {
        return Err(error::value("FFT length"));
    }
    let mut a = [0.0f64; BAND_SAMPLES];
    for (slot, value) in a.iter_mut().zip(post) {
        *slot = f64::from(*value);
    }
    let ny = a[0] - a[1];
    a[0] = f64::from(f32r(a[0] + a[1]));
    a[1] = 0.0;
    let mut bins = [0.0f32; quant::PEAK_BINS];
    for bin in 0..quant::PEAK_BINS - 1 {
        let i = bin * 2;
        bins[bin] = f32r(a[i] * a[i] + a[i + 1] * a[i + 1]);
    }
    bins[quant::PEAK_BINS - 1] = f32r(ny * ny);
    Ok(bins)
}

/// Final radix-4 output to power spectrum, with no native intermediate.
pub fn connected_fft_tail(signal: &[f32]) -> EncoderResult<Spectrum> {
    let butterfly = final_butterfly(signal)?;
    let post = real_post(&butterfly)?;
    power_spectrum(&post)
}

/// Native 256 point real FFT power spectrum, every stage pure Python.
pub fn tone_power_fft(signal: &[f32]) -> EncoderResult<Spectrum> {
    let reordered = reorder(signal)?;
    let first = first_radix4(&reordered);
    let stage = radix4_stage(&first, 8)?;
    let stage = radix4_stage(&stage, 32)?;
    connected_fft_tail(&stage)
}

/// 0x2896b0 mode 1: estimate, quantize, subtract and gate until the energy
/// stops falling or the tone budget runs out.
///
/// The residual energy of the untouched window is taken before the loop, so a
/// non-finite window raises even for a zero tone budget.  A candidate the gate
/// rejects is never retained.
pub fn detect_tones(signal: &[f32], max_count: i64) -> EncoderResult<Vec<Record>> {
    if signal.len() != BAND_SAMPLES || !(0..=MAX_DETECTED).contains(&max_count) {
        return Err(error::value("tone detection input shape"));
    }
    let Ok(mut current) = <Band>::try_from(signal) else {
        return Err(error::value("tone detection input shape"));
    };
    let original = accept::residual_energy(&current)?;
    let mut previous = original;
    let mut flag = 1i64;
    let mut out: Vec<Record> = Vec::new();
    for _ in 0..max_count {
        let spectrum = tone_power_fft(&current)?;
        let peak = quant::peak_index(&spectrum)?;
        if peak < 0 {
            break;
        }
        let (amplitude, phase, frequency) = estimate::estimate(&current, peak)?;
        let candidate = quant::quantize_candidate(f64::from(amplitude), phase, frequency)?;
        current = accept::subtract_candidate(&current, &candidate)?;
        let (energy, keep, _) = accept::gate(&current, original, previous, flag)?;
        previous = energy;
        flag = keep;
        if flag == 0 {
            break;
        }
        out.push(candidate);
    }
    quant::sort_records(&out, 1)
}
