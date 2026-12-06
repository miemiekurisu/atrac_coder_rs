//! Port of native_tone_activation.py (observed 0x288524..0x288738 late gate,
//! 0x28af80 peak index and 0x28adc0 concentration).
//!
//! The native late gate does not own the 128 point scalar FFT: the caller hands
//! over a function that turns one short window half into 65 power bins, which is
//! why this module takes a [`PowerFn`] trait object instead of reaching for
//! [`super::short_fft`] directly.  The golden pins both shapes the reference is
//! called with, the bare packed tail and the FFT followed by the same tail.
//!
//! Concentration is the one place the reference accumulates in binary64 without
//! narrowing, so `total` stays an f64 chain here while the band weight total
//! deliberately stays an f32 chain: the native code narrows that one every step,
//! and a NaN total therefore falls through the `total <= 1` silence test rather
//! than tripping it.

use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::error::{self, EncoderResult};

use super::front::{self, energy128, rank_desc, validate_bands};
use super::stereo;
use super::{ToneBands, BAND_COUNT, POWER_BINS, SHORT_SAMPLES};

/// Caller supplied 128 window samples in, 65 power bins out.
pub type PowerFn<'a> = &'a dyn Fn(&[f32]) -> EncoderResult<Vec<f32>>;

/// 0x288949..0x2889de: expand a packed real FFT output (DC, Nyquist, then
/// complex pairs) into the 65 power bins the concentration test consumes.
///
/// Every product and pair sum is formed in binary64 and narrowed once, matching
/// the reference f32() wrapping each emitted bin.
pub fn short_power_tail(packed: &[f32]) -> EncoderResult<Vec<f32>> {
    if packed.len() != SHORT_SAMPLES {
        return Err(error::value("128 packed floats required"));
    }
    let square = |value: f32| f64::from(value) * f64::from(value);
    let mut power = vec![0.0f32; POWER_BINS];
    power[0] = f32r(square(packed[0]));
    for bin in 1..POWER_BINS - 1 {
        let pair = 2 * bin;
        power[bin] = f32r(square(packed[pair]) + square(packed[pair + 1]));
    }
    power[POWER_BINS - 1] = f32r(square(packed[1]));
    Ok(power)
}

/// 0x28af80 peak index and 0x28adc0 concentration over 65 power bins.
///
/// The maximum starts at zero with a strict comparison, so an all negative or
/// all zero spectrum keeps the sentinel peak of -1.
pub fn spectrum_features(power: &[f32]) -> EncoderResult<(i64, f32)> {
    if power.len() != POWER_BINS {
        return Err(error::value("65 power bins required"));
    }
    let mut peak = -1i64;
    let mut maximum = 0.0f64;
    let mut total = 0.0f64;
    for (index, bin) in power.iter().enumerate() {
        let value = f64::from(*bin);
        total += value;
        if value > maximum {
            maximum = value;
            peak = index as i64;
        }
    }
    Ok((
        peak,
        if total != 0.0 {
            f32r(maximum / total * 65.0)
        } else {
            f32r(0.0)
        },
    ))
}

/// 0x288524..0x288738: per channel late activation decision.
///
/// Only the two loudest bands are examined.  A shared band contributes a single
/// feature that both channels read, which is why the cache key collapses to
/// channel 0 whenever the shared flag is set; the invert flag then decides
/// whether the shared window is the sum or the difference of the two halves.
///
/// With `return_states` the native ternary states come back (1 active, 3
/// active-but-rejected, 0 silence), otherwise the states collapse to the binary
/// decision pair the caller merges.
pub fn late_gate(
    bands: &ToneBands,
    shared: &[i64; BAND_COUNT],
    invert: &[i64; BAND_COUNT],
    flags: i64,
    power_fn: PowerFn<'_>,
    return_states: bool,
) -> EncoderResult<Vec<i64>> {
    validate_bands(bands)?;
    let tuned = flags & 2 != 0;
    let threshold = if tuned { f64::from(2.4f32) } else { 12.0 };
    let max_gap = if tuned { 8 } else { 4 };
    let mut features: [[Option<(i64, f32)>; BAND_COUNT]; 2] = [[None; BAND_COUNT]; 2];
    let mut decisions = Vec::with_capacity(2);
    for channel in 0..2 {
        let mut weights = [0.0f32; BAND_COUNT];
        for band in 0..BAND_COUNT {
            weights[band] =
                f32r(f64::from(energy128(&bands[channel][band][SHORT_SAMPLES..])?) / 128.0);
        }
        let mut total = 0.0f32;
        for weight in weights {
            total = f32r(f64::from(total) + f64::from(weight));
        }
        if f64::from(total) <= 1.0 {
            decisions.push(0);
            continue;
        }
        let order = rank_desc(&weights);
        let mut previous: Option<i64> = None;
        let mut active = true;
        for &band in order.iter().take(2) {
            let key = if shared[band] != 0 { 0 } else { channel };
            let feature = match features[key][band] {
                Some(feature) => feature,
                None => {
                    let mut window = [0.0f32; SHORT_SAMPLES];
                    if shared[band] != 0 {
                        let flipped = invert[band] != 0;
                        for index in 0..SHORT_SAMPLES {
                            let left = f64::from(bands[0][band][SHORT_SAMPLES + index]);
                            let right = f64::from(bands[1][band][SHORT_SAMPLES + index]);
                            let summed = if flipped { left - right } else { left + right };
                            window[index] = f32r(f64::from(f32r(summed)) * 0.5);
                        }
                    } else {
                        window.copy_from_slice(&bands[channel][band][SHORT_SAMPLES..]);
                    }
                    let feature = spectrum_features(&power_fn(&window)?)?;
                    features[key][band] = Some(feature);
                    feature
                }
            };
            let (peak, concentration) = feature;
            let mut rejected = f64::from(concentration) <= threshold;
            if !tuned {
                if let Some(previous) = previous {
                    rejected |= (peak - previous).abs() > max_gap;
                }
            }
            if rejected {
                active = false;
                break;
            }
            previous = Some(peak);
        }
        decisions.push(if active { 1 } else { 3 });
    }
    if return_states {
        return Ok(decisions);
    }
    Ok(decisions
        .into_iter()
        .map(|state| i64::from(state == 1))
        .collect())
}

/// Result of one [`ToneActivationState::analyze`] invocation, the five-tuple the
/// reference returns.
#[derive(Clone, Copy, Debug)]
pub struct ToneActivationOutcome {
    /// Whether the tone detector is active for this frame.
    pub active: bool,
    /// Shared band flags, absent on an early reject.
    pub shared: Option<[i64; BAND_COUNT]>,
    /// Invert band flags, either the carried history on an early reject or the
    /// freshly computed flags, which is also what the history bank keeps.
    pub invert: [i64; BAND_COUNT],
    /// Binary per channel decisions, absent on an early reject.
    pub decisions: Option<[i64; 2]>,
    /// Configuration flags merged with the new channel state bit.
    pub updated: i64,
}

/// Three invert history banks observed at 2881b0, reset to zero at stream start.
///
/// The bank index advances on every invocation including the early reject path,
/// so the rotation is part of the observable state machine and not of the
/// decision itself.
#[derive(Clone, Debug)]
pub struct ToneActivationState {
    bank: [[i64; BAND_COUNT]; 3],
    next: usize,
}

impl Default for ToneActivationState {
    fn default() -> Self {
        Self::new()
    }
}

impl ToneActivationState {
    /// A fresh stream: three zeroed banks, starting at bank 0.
    pub fn new() -> Self {
        ToneActivationState {
            bank: [[0; BAND_COUNT]; 3],
            next: 0,
        }
    }

    /// The three history banks, exposed for diagnostics and the golden.
    pub fn bank(&self) -> &[[i64; BAND_COUNT]; 3] {
        &self.bank
    }

    /// Index of the bank the next frame uses.
    pub fn next(&self) -> usize {
        self.next
    }

    /// 2881b0: one frame of tone activation.
    ///
    /// The caller still supplies the native configuration flags and the short
    /// FFT, exactly as in the reference; only the four bit history the pipeline
    /// keeps around is owned here.
    pub fn analyze(
        &mut self,
        bands: &ToneBands,
        flags: i64,
        power_fn: PowerFn<'_>,
    ) -> EncoderResult<ToneActivationOutcome> {
        let slot = self.next;
        self.next = (slot + 1) % 3;
        if front::early_reject(bands)? {
            return Ok(ToneActivationOutcome {
                active: false,
                shared: None,
                invert: self.bank[slot],
                decisions: None,
                updated: flags,
            });
        }
        let (shared, invert, _) = stereo::stereo_flags(bands, &self.bank[slot])?;
        self.bank[slot] = invert;
        let states = late_gate(bands, &shared, &invert, flags, power_fn, true)?;
        let decisions = [i64::from(states[0] == 1), i64::from(states[1] == 1)];
        // 2887f8..0x288814: merge the ternary channel states, accept only OR == 1.
        let updated = flags | i64::from((states[0] | states[1]) == 1);
        Ok(ToneActivationOutcome {
            active: (updated & 3) == 3,
            shared: Some(shared),
            invert,
            decisions: Some(decisions),
            updated,
        })
    }
}
