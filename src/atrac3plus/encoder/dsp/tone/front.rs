//! Port of native_tone_front.py (observed stereo SIMD path of 2881b0 and
//! 287dc1..287def).
//!
//! The late activation decision and the stereo flags are caller inputs here,
//! matching the reference: this leaf only measures the band windows, ranks the
//! bands and merges the detector windows.  The allocation and detection stage
//! the reference chains after these helpers lives in a later layer.
//!
//! [`validate_bands`] is the one place the reference still checks lengths; the
//! port keeps the finiteness check and lets the array types carry the shape.

use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::dsp::ramp;
use crate::atrac3plus::encoder::error::{self, EncoderResult};

use super::accept::residual_energy;
use super::{Channel, ToneBands, BAND_COUNT, BAND_SAMPLES, SHORT_SAMPLES};

/// Reference validate_bands: two channels, sixteen bands, 256 finite samples.
pub fn validate_bands(bands: &ToneBands) -> EncoderResult<()> {
    for channel in bands {
        for window in channel {
            if !window.iter().all(|value| value.is_finite()) {
                return Err(error::value(
                    "two channels, sixteen bands, 256 finite samples per band required",
                ));
            }
        }
    }
    Ok(())
}

/// 283dd0 style four-lane energy over one short window half.
///
/// Unlike [`residual_energy`] the reference performs no finiteness check here,
/// so infinities and NaNs propagate into the weight instead of raising.
pub fn energy128(samples: &[f32]) -> EncoderResult<f32> {
    if samples.len() != SHORT_SAMPLES {
        return Err(error::value("128 samples required"));
    }
    Ok(ramp::energy(samples))
}

/// 283dd0: descending Shell sort over the band weights, strict on ties so the
/// first band keeps its position.  The gap sequence starts at the largest
/// 3h+1 below the length, which is 13 for the sixteen bands.
pub fn rank_desc(values: &[f32]) -> Vec<usize> {
    let length = values.len();
    let mut order: Vec<usize> = (0..length).collect();
    let mut gap = 1usize;
    while gap <= length {
        gap = 3 * gap + 1;
    }
    gap /= 3;
    while gap > 0 {
        for index in gap..length {
            let held = order[index];
            let mut walk = index;
            while walk >= gap && f64::from(values[held]) > f64::from(values[order[walk - gap]]) {
                order[walk] = order[walk - gap];
                walk -= gap;
            }
            order[walk] = held;
        }
        gap /= 3;
    }
    order
}

fn channel_weights(channel: &Channel) -> EncoderResult<[f32; BAND_COUNT]> {
    let mut weights = [0.0f32; BAND_COUNT];
    for (band, window) in channel.iter().enumerate() {
        weights[band] = f32r(f64::from(energy128(&window[SHORT_SAMPLES..])?) / 128.0);
    }
    Ok(weights)
}

/// 288314..288347: reject the frame when one band holds almost all of the
/// channel energy.  The 0.99999 factor is the native constant 0x3f7fff58 and
/// neither the product nor the pair sum is narrowed.
pub fn early_reject(bands: &ToneBands) -> EncoderResult<bool> {
    validate_bands(bands)?;
    for channel in bands {
        let weights = channel_weights(channel)?;
        let mut total = 0.0f32;
        for weight in weights {
            total = f32r(f64::from(total) + f64::from(weight));
        }
        let order = rank_desc(&weights);
        if total > 0.0
            && f64::from(total) * f64::from(0.99999f32)
                >= f64::from(weights[order[0]]) + f64::from(weights[order[1]])
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Mean energy per band and channel plus the descending order of the summed
/// channel weights, the pair the allocation stage consumes.
pub fn band_weights(bands: &ToneBands) -> EncoderResult<([[f32; BAND_COUNT]; 2], Vec<usize>)> {
    validate_bands(bands)?;
    let mut weights = [[0.0f32; BAND_COUNT]; 2];
    for (channel, rows) in bands.iter().enumerate() {
        for (band, window) in rows.iter().enumerate() {
            weights[channel][band] = f32r(f64::from(residual_energy(window)?) / 256.0);
        }
    }
    let mut summed = [0.0f32; BAND_COUNT];
    for band in 0..BAND_COUNT {
        summed[band] = f32r(f64::from(weights[0][band]) + f64::from(weights[1][band]));
    }
    Ok((weights, rank_desc(&summed)))
}

/// One detector window with the key the reference dictionary uses.
#[derive(Clone, Copy, Debug)]
pub struct DetectorWindow {
    /// Channel the window belongs to; shared windows only produce channel 0.
    pub channel: usize,
    /// Band index.
    pub band: usize,
    /// The 256 window samples.
    pub samples: [f32; BAND_SAMPLES],
}

/// 287dc1..287def: the window set the detector sees.
///
/// A shared band collapses the two channels into one window, optionally with
/// the right channel negated, while a non-shared band keeps both windows.  The
/// reference stores these in an insertion-ordered dictionary keyed by
/// (channel, band); the vector here preserves that same iteration order.
pub fn detector_windows(
    bands: &ToneBands,
    shared: &[i64],
    invert: &[i64],
) -> EncoderResult<Vec<DetectorWindow>> {
    validate_bands(bands)?;
    if shared.len() != BAND_COUNT
        || invert.len() != BAND_COUNT
        || shared
            .iter()
            .chain(invert)
            .any(|value| *value != 0 && *value != 1)
    {
        return Err(error::value("16 binary flags each required"));
    }
    let mut windows = Vec::with_capacity(2 * BAND_COUNT);
    for band in 0..BAND_COUNT {
        let left = &bands[0][band];
        let right = &bands[1][band];
        if shared[band] != 0 {
            let flipped = invert[band] != 0;
            let mut merged = [0.0f32; BAND_SAMPLES];
            for index in 0..BAND_SAMPLES {
                let summed = if flipped {
                    f64::from(left[index]) - f64::from(right[index])
                } else {
                    f64::from(left[index]) + f64::from(right[index])
                };
                merged[index] = f32r(summed * 0.5);
            }
            windows.push(DetectorWindow {
                channel: 0,
                band,
                samples: merged,
            });
        } else {
            windows.push(DetectorWindow {
                channel: 0,
                band,
                samples: *left,
            });
            windows.push(DetectorWindow {
                channel: 1,
                band,
                samples: *right,
            });
        }
    }
    Ok(windows)
}

/// native_tone_front.py analyze_and_detect: the whole tone chain from windowed
/// bands through to the detected records.
///
/// The late activation decision and the stereo flags stay caller inputs, exactly
/// as in the reference, where late_active is keyword-only.  The reference forms
/// the merged detector windows while evaluating the arguments of the allocation
/// call, so a band set that only the merge rejects reports the merge failure
/// rather than an allocation one.
pub fn analyze_and_detect(
    bands: &ToneBands,
    shared: &[i64],
    invert: &[i64],
    config: i64,
    late_active: bool,
) -> EncoderResult<Vec<super::allocation::Allocation>> {
    if early_reject(bands)? || !late_active {
        return Ok(Vec::new());
    }
    let (weights, order) = band_weights(bands)?;
    let windows = detector_windows(bands, shared, invert)?;
    super::allocation::allocate_and_detect(&weights, &order, shared, config, &windows)
}
