//! Port of native_tone_allocation.py, the observed stereo mode one of native
//! 0x286370.
//!
//! Band order, per channel weights and the shared flags are all explicit inputs
//! here; the upstream window merge and the acceptance gate stay outside this
//! leaf.  Only the nine configurations the reference was observed with are
//! reachable, which is what the reference raises NotImplementedError for.

use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::dsp::{constants, transcendental};
use crate::atrac3plus::encoder::error::{self, EncoderError, EncoderResult};
use crate::atrac3plus::encoder::narrow::int_of_float;

use super::fft;
use super::front::DetectorWindow;
use super::{quant, BAND_COUNT};

/// Tone slots the native allocator spreads over the bands.
const TOTAL_BUDGET: i64 = 48;
/// Configurations the reference admits; anything else is unverified.
const VERIFIED_CONFIGS: [i64; 9] = [13, 15, 19, 23, 24, 25, 27, 29, 30];

/// True when the slice holds each of 0..len exactly once, the reference
/// `sorted(order) == list(range(n))` test.
fn is_permutation(order: &[usize]) -> bool {
    let mut sorted = order.to_vec();
    sorted.sort_unstable();
    sorted.iter().copied().eq(0..order.len())
}

fn window_slot(windows: &[DetectorWindow], channel: usize, band: usize) -> Option<usize> {
    windows
        .iter()
        .position(|window| window.channel == channel && window.band == band)
}

/// 0x286370: spread the tone budget over the bands in descending weight order.
///
/// A band only contributes when the summed weight exceeds one, and the scaled
/// logarithm of the excess is what the budget is apportioned by.  Shared bands
/// hand the whole count to the left channel; an unshared band splits it with the
/// odd remainder going left.  Below configuration 15 only the three top ranked
/// bands keep tones, capped at eight each.
pub fn allocate_tones(
    weights: &[&[f32]],
    order: &[usize],
    shared: &[i64],
    config: i64,
    mode: i64,
) -> EncoderResult<[[i64; BAND_COUNT]; 2]> {
    let length = order.len();
    if mode != 1
        || weights.len() != 2
        || length != BAND_COUNT
        || !is_permutation(order)
        || !VERIFIED_CONFIGS.contains(&config)
    {
        return Err(EncoderError::Unported(
            "unverified allocation configuration",
        ));
    }
    if shared.len() != length || weights.iter().any(|row| row.len() != length) {
        return Err(error::value("invalid band state"));
    }
    let mut logs = Vec::with_capacity(length);
    let mut total = 0.0f32;
    for (left, right) in weights[0].iter().zip(weights[1]) {
        let value = f32r(f64::from(*left) + f64::from(*right));
        let log = if f64::from(value) > 1.0 {
            f32r(transcendental::scaled_log(
                f64::from(value),
                constants::db_scale(),
            )?)
        } else {
            0.0
        };
        logs.push(log);
        total = f32r(f64::from(total) + f64::from(log));
    }
    if total <= 0.0 {
        return Ok([[0; BAND_COUNT]; 2]);
    }
    let inverse = f32r(1.0 / f64::from(total));
    let mut counts = Vec::with_capacity(length);
    for &value in &logs {
        let scaled = (f64::from(inverse) * f64::from(value)) * TOTAL_BUDGET as f64 + 0.5;
        counts.push(int_of_float(scaled)?.max(1));
    }
    let mut allocated = [[0i64; BAND_COUNT]; 2];
    let mut remaining = TOTAL_BUDGET;
    for (rank, &band) in order.iter().enumerate() {
        let count = counts[band].min(remaining);
        let (left, right) = if shared[band] != 0 {
            (count, 0)
        } else {
            ((count + 1) / 2, count / 2)
        };
        if config < 15 {
            let cap = if rank < 3 { 8 } else { 0 };
            allocated[0][band] = if left > 1 { left.min(cap) } else { 0 };
            allocated[1][band] = if right > 1 { right.min(cap) } else { 0 };
        } else {
            allocated[0][band] = left.min(15);
            allocated[1][band] = right.min(15);
        }
        remaining -= allocated[0][band] + allocated[1][band];
    }
    Ok(allocated)
}

/// One active band the detector ran on, the reference dictionary entry.
#[derive(Clone, Debug)]
pub struct Allocation {
    /// Channel the detector window belongs to.
    pub channel: usize,
    /// Band index.
    pub band: usize,
    /// Detected tone records.
    pub tones: Vec<quant::Record>,
}

/// Allocate, then run every active band in native rank and channel order.
///
/// The reference builds the active key set and refuses the whole call when any
/// active key lacks a window, before a single detection runs.  The result keeps
/// the dictionary insertion order of the comprehension, band outer and channel
/// inner, so a vector carries it faithfully.
pub fn allocate_and_detect(
    weights: &[[f32; BAND_COUNT]; 2],
    order: &[usize],
    shared: &[i64],
    config: i64,
    windows: &[DetectorWindow],
) -> EncoderResult<Vec<Allocation>> {
    let counts = allocate_tones(&[&weights[0], &weights[1]], order, shared, config, 1)?;
    for &band in order {
        for channel in 0..2 {
            if counts[channel][band] > 0 && window_slot(windows, channel, band).is_none() {
                return Err(error::value("missing active detector windows"));
            }
        }
    }
    let mut detected = Vec::new();
    for &band in order {
        for channel in 0..2 {
            let count = counts[channel][band];
            if count > 0 {
                let slot = window_slot(windows, channel, band)
                    .ok_or_else(|| error::value("missing active detector windows"))?;
                detected.push(Allocation {
                    channel,
                    band,
                    tones: fft::detect_tones(&windows[slot].samples, count)?,
                });
            }
        }
    }
    Ok(detected)
}
