//! Port of native_encoder_tone_accept.py (native 29daf0 SSE branch).
//!
//! The reference models the residual-energy gate that follows tone subtraction
//! at 28ab00: every accepted candidate lowers the residual energy, and the
//! first candidate that raises it ends the run at 28986d.  Inputs are the 256
//! residual samples, never the original PCM, and the legacy CPU-only scalar
//! target 271e30 is outside the supported SSE reference.
//!
//! The four-lane accumulator is the same one the stereo ramp leaf already
//! reproduces, so [`residual_energy`] delegates to [`super::super::ramp::energy`]
//! after the domain check rather than carrying a second copy.

use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::dsp::ramp;
use crate::atrac3plus::encoder::error::{self, EncoderResult};

use super::quant::{self, Record};
use super::{Band, BAND_SAMPLES};

/// 28a2e0 four-lane energy over a full tone window.
///
/// The reference rejects a wrong length and any non-finite sample with the same
/// message, so both conditions stay merged here as well.
pub fn residual_energy(samples: &[f32]) -> EncoderResult<f32> {
    if samples.len() != BAND_SAMPLES || !samples.iter().all(|value| value.is_finite()) {
        return Err(error::value("256 finite binary32 samples required"));
    }
    Ok(ramp::energy(samples))
}

/// 29daf0 gate: residual energy, the accept flag, and the below-tenth flag.
///
/// The ratio test runs in binary64 on the binary32 operands, exactly as the
/// reference divides two f32() values; the comparison against the tenth is the
/// binary32 literal 0.10000000149011612, not decimal 0.1.
pub fn gate(
    samples: &[f32],
    original_energy: f32,
    previous_energy: f32,
    flag: i64,
) -> EncoderResult<(f32, i64, i64)> {
    let energy = residual_energy(samples)?;
    if original_energy <= 0.0 || !original_energy.is_finite() || !previous_energy.is_finite() {
        return Err(error::value(
            "positive finite original energy and finite previous energy required",
        ));
    }
    let below_tenth = f64::from(energy) / f64::from(original_energy) < f64::from(0.1f32);
    Ok((
        energy,
        if energy > previous_energy { 0 } else { flag },
        i64::from(below_tenth),
    ))
}

/// 28ab00, SIMD 256 sample path over the full window [0, 256).
///
/// Only the direct amplitude form is observed: fine index zero, amplitude
/// inside the 64 entry table, phase inside the 32 slots and frequency inside
/// the 1024 code domain.  The phase accumulator wraps at 2048 table slots, and
/// a bitwise and reproduces the reference modulo for the negative half of the
/// window exactly because both operands are two's complement.
pub fn subtract_candidate(samples: &[f32], record: &Record) -> EncoderResult<Band> {
    if samples.len() != BAND_SAMPLES {
        return Err(error::value("256 samples required"));
    }
    let Record {
        amplitude,
        fine,
        phase,
        frequency,
    } = *record;
    if !(0..quant::AMP_CODES as i64).contains(&amplitude)
        || fine != 0
        || !(0..quant::PHASE_CODES as i64).contains(&phase)
        || !(0..quant::FREQUENCY_CODES as i64).contains(&frequency)
    {
        return Err(error::value("direct amplitude record required"));
    }
    let amplitude = quant::amp()[amplitude as usize];
    let mut window = [0.0f32; BAND_SAMPLES];
    for (index, value) in samples.iter().enumerate() {
        let slot = (phase * 64 + (index as i64 - 128) * frequency) & 2047;
        let tone = f32r(f64::from(amplitude) * f64::from(super::sine_slot(slot)));
        window[index] = f32r(f64::from(*value) - f64::from(tone));
    }
    Ok(window)
}

/// Externally supplied candidate loop: quantize first, then gate on the
/// post-subtraction residual the caller already computed.
///
/// Candidate estimation and subtraction stay separate stages in the reference,
/// which is why the residual arrives as part of each candidate here.
pub fn quantize_and_filter(
    candidates: &[(f64, i64, i64, &[f32])],
    original_energy: f32,
    previous_energy: f32,
    flag: i64,
) -> EncoderResult<Vec<Record>> {
    let mut accepted = Vec::new();
    let mut previous = previous_energy;
    let mut flag = flag;
    for (amplitude, phase, frequency, residual) in candidates {
        let record = quant::quantize_candidate(*amplitude, *phase, *frequency)?;
        let (energy, next_flag, _) = gate(residual, original_energy, previous, flag)?;
        previous = energy;
        flag = next_flag;
        if flag == 0 {
            break;
        }
        accepted.push(record);
    }
    quant::sort_records(&accepted, 1)
}

/// Connected candidate loop: an initial signal plus externally estimated tones.
///
/// Quantization, subtraction, energy update, acceptance and ordering all run
/// per estimate; the estimator itself stays outside this leaf, and no native
/// state is read here.
pub fn filter_estimates(
    samples: &[f32],
    estimates: &[(f64, i64, i64)],
) -> EncoderResult<Vec<Record>> {
    let original = residual_energy(samples)?;
    let mut current = samples.to_vec();
    let mut previous = original;
    let mut flag: i64 = 1;
    let mut accepted = Vec::new();
    for (amplitude, phase, frequency) in estimates {
        let record = quant::quantize_candidate(*amplitude, *phase, *frequency)?;
        current = subtract_candidate(&current, &record)?.to_vec();
        let (energy, next_flag, _) = gate(&current, original, previous, flag)?;
        previous = energy;
        flag = next_flag;
        if flag == 0 {
            break;
        }
        accepted.push(record);
    }
    quant::sort_records(&accepted, 1)
}
