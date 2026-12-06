//! Port of native_encoder_tone_estimate.py, the 289e80 correlation kernel and
//! the 289cb0 candidate fit that sits on top of it.
//!
//! Every intermediate the reference wraps in f32() is narrowed here with
//! [`f32r`].  The four accumulation lanes of the dot product keep binary64
//! storage because the reference keeps them in plain Python floats and only
//! narrows on assignment, so the pairwise tail is the single narrowing that
//! produces the returned binary32 value.

use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::dsp::transcendental;
use crate::atrac3plus::encoder::error::{self, EncoderResult};

use super::accept::{self, residual_energy};
use super::{front, quant, sine_slot, BAND_SAMPLES};

/// 289e80 candidate fit: least squares sine and cosine coefficients plus the
/// residual energy of the window with the fitted tone removed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    /// Sine coefficient, the reference return value ordered first.
    pub sine: f32,
    /// Cosine coefficient.
    pub cosine: f32,
    /// Residual energy after the fit.
    pub energy: f32,
}

/// 289e80 four-lane dot product over the pairwise-zipped prefixes.
///
/// The lanes are rotated every sample, so the accumulation order follows the
/// index modulo four rather than the arrival order of one running sum.  A
/// shorter operand truncates the zip exactly as the reference does.
pub fn dot32(left: &[f32], right: &[f32]) -> f32 {
    let mut lanes = [0.0f64; 4];
    for (index, (first, second)) in left.iter().zip(right).enumerate() {
        let product = f32r(f64::from(*first) * f64::from(*second));
        let lane = index & 3;
        lanes[lane] = f64::from(f32r(lanes[lane] + f64::from(product)));
    }
    let low = f32r(lanes[0] + lanes[1]);
    let high = f32r(lanes[2] + lanes[3]);
    f32r(f64::from(low) + f64::from(high))
}

/// 28b450: atan2(cosine, sine) scaled to the 2048 phase steps of a band.
pub fn phase_estimate(sine: f64, cosine: f64, band: i64) -> i64 {
    transcendental::phase_index(sine, cosine, band)
}

/// 289e80: least squares fit of one frequency over a 256 sample window.
///
/// The normal equations degenerate for a multiple of four, where the sine and
/// cosine samples land on exact quadrature points and the sums are the plain
/// 128 entry scaling; every other frequency solves the two by two system.
pub fn correlation(signal: &[f32], frequency: i64) -> EncoderResult<Fit> {
    if signal.len() != BAND_SAMPLES || !(0..=1024).contains(&frequency) {
        return Err(error::value("256 samples and frequency 0..1024 required"));
    }
    let frequency_slots = i64::from(frequency);
    if frequency == 0 {
        let unit = [1.0f32; BAND_SAMPLES];
        let direct = dot32(signal, &unit);
        let cosine = f32r(f64::from(direct) / 256.0);
        let mut residual = [0.0f32; BAND_SAMPLES];
        for (slot, sample) in signal.iter().enumerate() {
            residual[slot] = f32r(f64::from(*sample) - f64::from(cosine));
        }
        return Ok(Fit {
            sine: 0.0,
            cosine,
            energy: residual_energy(&residual)?,
        });
    }
    let mut sine_window = [0.0f32; BAND_SAMPLES];
    let mut cosine_window = [0.0f32; BAND_SAMPLES];
    for slot in 0..BAND_SAMPLES {
        let step = slot as i64 * frequency_slots;
        sine_window[slot] = sine_slot(step & 2047);
        cosine_window[slot] = sine_slot((step + 512) & 2047);
    }
    let sine_sum = dot32(signal, &sine_window);
    let cosine_sum = dot32(signal, &cosine_window);
    let (sine, cosine);
    if frequency & 3 != 0 {
        let inverse = 1.0 / f64::from(sine_slot(frequency));
        let tail = sine_slot((frequency_slots * 256) & 2047);
        let first = f64::from(sine_slot((frequency_slots * 255 + 512) & 2047));
        let second = f64::from(sine_slot((frequency_slots * 255) & 2047));
        let left = (256.0 - ((first * f64::from(tail)) * inverse)) * 0.5;
        let middle = ((second * f64::from(tail)) * inverse) * 0.5;
        let right = 256.0 - left;
        let factor = f32r(1.0 / ((middle * middle) - (right * left)));
        cosine = f32r(
            ((middle * f64::from(sine_sum)) - (left * f64::from(cosine_sum))) * f64::from(factor),
        );
        sine = f32r(
            ((middle * f64::from(cosine_sum)) - (right * f64::from(sine_sum))) * f64::from(factor),
        );
    } else {
        cosine = f32r(f64::from(cosine_sum) / 128.0);
        sine = f32r(f64::from(sine_sum) / 128.0);
    }
    // The reference narrows the combined tone once per sample before the
    // subtraction, so the pair of products is binary32 prior to the difference.
    let mut residual = [0.0f32; BAND_SAMPLES];
    for slot in 0..BAND_SAMPLES {
        let cosine_term = f32r(f64::from(cosine) * f64::from(cosine_window[slot]));
        let sine_term = f32r(f64::from(sine) * f64::from(sine_window[slot]));
        let tone = f32r(f64::from(cosine_term) + f64::from(sine_term));
        residual[slot] = f32r(f64::from(signal[slot]) - f64::from(tone));
    }
    Ok(Fit {
        sine,
        cosine,
        energy: residual_energy(&residual)?,
    })
}

/// One fitted trial, the reference tuple (frequency, sine, cosine, energy).
#[derive(Clone, Copy, Debug)]
struct Trial {
    frequency: i64,
    sine: f32,
    cosine: f32,
    energy: f32,
}

fn trial(signal: &[f32], frequency: i64) -> EncoderResult<Trial> {
    let fit = correlation(signal, frequency)?;
    Ok(Trial {
        frequency,
        sine: fit.sine,
        cosine: fit.cosine,
        energy: fit.energy,
    })
}

/// 289cb0: fit the coarse bins around one FFT peak, refine by a single bin and
/// return the (amplitude, phase slot, frequency) triple the quantizer eats.
///
/// The coarse ranking is the 283dd0 descending Shell sort, and the refinement
/// step follows the rank of the runner-up, which is what makes the extra trial
/// land one bin to the left or the right.
pub fn estimate(signal: &[f32], peak: i64) -> EncoderResult<(f32, i64, i64)> {
    if !(0..=128).contains(&peak) {
        return Err(error::value("peak bin 0..128 required"));
    }
    let start = (peak * 8 - 4).max(0);
    let stop = (peak * 8 + 4).min(1024);
    let bins: Vec<i64> = (start..stop).step_by(2).collect();
    let mut coarse = Vec::with_capacity(bins.len());
    for &frequency in &bins {
        coarse.push(trial(signal, frequency)?);
    }
    let energies: Vec<f32> = coarse.iter().map(|entry| entry.energy).collect();
    let order = front::rank_desc(&energies);
    let best = order[order.len() - 1];
    let second = order[order.len() - 2];
    let mut winner = coarse[best];
    let step = if second > best { 1 } else { -1 };
    let mut refined = trial(signal, bins[best] + step)?;
    if best == bins.len() - 1 {
        let other = trial(signal, bins[best] + 1)?;
        if other.energy < refined.energy {
            refined = other;
        }
    }
    if refined.energy < winner.energy {
        winner = refined;
    }
    let cosine = f64::from(winner.cosine);
    let sine = f64::from(winner.sine);
    let amplitude = f32r((cosine * cosine + sine * sine).sqrt());
    Ok((
        amplitude,
        phase_estimate(sine, cosine, winner.frequency),
        winner.frequency,
    ))
}

/// Externally supplied peaks over the initial 256 samples: estimate, subtract,
/// gate, repeat; the FFT peak generation stays an upstream boundary.
pub fn estimate_and_filter(signal: &[f32], peaks: &[i64]) -> EncoderResult<Vec<quant::Record>> {
    let original = residual_energy(signal)?;
    let mut current: Vec<f32> = signal.to_vec();
    let mut previous = original;
    let mut flag: i64 = 1;
    let mut accepted = Vec::new();
    for &peak in peaks {
        let (amplitude, phase, frequency) = estimate(&current, peak)?;
        let record = quant::quantize_candidate(f64::from(amplitude), phase, frequency)?;
        current = accept::subtract_candidate(&current, &record)?.to_vec();
        let (energy, next_flag, _) = accept::gate(&current, original, previous, flag)?;
        previous = energy;
        flag = next_flag;
        if flag == 0 {
            break;
        }
        accepted.push(record);
    }
    quant::sort_records(&accepted, 1)
}
