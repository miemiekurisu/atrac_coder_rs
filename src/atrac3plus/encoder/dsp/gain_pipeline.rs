//! Port of native_gain_pipeline.py: R62 normal stereo gain preanalysis.
//!
//! 0x29cfc1..29cfce selects the window start at `+0x100` bytes with a stride of
//! one or two floats, so the input here is the 128 float window starting at that
//! offset and never PCM.  The caller owns gain history, tone counts and the
//! configuration index; the point detector is not implemented.
//!
//! Reference semantics reproduced bit for bit:
//!
//! * the decimation stride is one below band two and two from band two up, which
//!   is what makes the power lists 65 and 33 bins long;
//! * every bin squares in binary64 and rounds once, and a bin pair sums in
//!   binary64 before its single rounding;
//! * a frame whose history bit is clear only pays for band zero.

use super::gain_fft::scalar_fft;
use super::gain_preanalysis::{self, GainBand, PriorRecord, EXPANDED_FLAG};
use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::error::{value, EncoderResult};

/// Bands in one channel gain window.
pub const WINDOWS: usize = 16;
/// Floats in one gain window, the native `+0x100` offset block.
pub const WINDOW_SAMPLES: usize = 128;
/// Bands decimated by one instead of two.
pub const FULL_RATE_BANDS: usize = 2;

/// One channel of 128 float gain windows, the shape `analyze_gain_windows` takes.
pub type GainWindows = [[f32; WINDOW_SAMPLES]; WINDOWS];

/// `gain_power`: packed real FFT power for one band window.
pub fn gain_power(window: &[f32], band: usize) -> EncoderResult<Vec<f32>> {
    if window.len() != WINDOW_SAMPLES || band >= WINDOWS {
        return Err(value("expected 128-point window and band 0..15"));
    }
    let stride = if band < FULL_RATE_BANDS { 1 } else { 2 };
    let mut packed: Vec<f32> = window.iter().copied().step_by(stride).collect();
    if !scalar_fft(&mut packed) {
        return Err(value("64 or 128 samples required"));
    }
    let square = |value: f32| f32r(f64::from(value) * f64::from(value));
    let mut power = Vec::with_capacity(packed.len() / 2 + 1);
    power.push(square(packed[0]));
    let mut index = 2;
    while index < packed.len() {
        let even = f64::from(packed[index]);
        let odd = f64::from(packed[index + 1]);
        power.push(f32r(even * even + odd * odd));
        index += 2;
    }
    power.push(square(packed[1]));
    Ok(power)
}

/// `analyze_gain_windows`: the twelve band powers one frame of gain analysis needs.
pub fn analyze_gain_windows(
    windows: &GainWindows,
    config: i64,
    history_flags: i64,
    tone_counts: &[i64],
    prior: &[PriorRecord],
) -> EncoderResult<Vec<GainBand>> {
    if windows.len() != WINDOWS || windows.iter().any(|window| window.len() != WINDOW_SAMPLES) {
        return Err(value("expected 16x128 windows"));
    }
    let last = if (history_flags & EXPANDED_FLAG) != 0 {
        WINDOWS
    } else {
        1
    };
    let powers: Vec<Vec<f32>> = (0..last)
        .map(|band| gain_power(&windows[band], band))
        .collect::<EncoderResult<Vec<Vec<f32>>>>()?;
    gain_preanalysis::gain_preanalysis(&powers, config, history_flags, tone_counts, prior)
}
/// `analyze_gain_windows` for a caller owned window list.
///
/// The reference validates the shape at run time -- `len(windows) != 16 or
/// any(len(w) != 128)` raises `ValueError('expected 16x128 windows')` -- so the
/// dynamic list below is the shape it actually accepts, and this entry point is
/// what reproduces that rejection.  The typed entry point above is the fast path
/// that already proves the same shape in the type system and therefore can only
/// return `Ok`.
pub fn analyze_gain_windows_shape(
    windows: &[Vec<f32>],
    config: i64,
    history_flags: i64,
    tone_counts: &[i64],
    prior: &[PriorRecord],
) -> EncoderResult<Vec<GainBand>> {
    if windows.len() != WINDOWS || windows.iter().any(|window| window.len() != WINDOW_SAMPLES) {
        return Err(value("expected 16x128 windows"));
    }
    let typed: Vec<[f32; WINDOW_SAMPLES]> = windows
        .iter()
        .map(|window| {
            window
                .as_slice()
                .try_into()
                .expect("validated 128 sample window")
        })
        .collect();
    analyze_gain_windows(
        typed.as_slice().try_into().expect("validated 16 windows"),
        config,
        history_flags,
        tone_counts,
        prior,
    )
}
