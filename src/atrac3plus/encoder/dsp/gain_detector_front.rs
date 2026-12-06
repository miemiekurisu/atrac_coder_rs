//! Port of native_gain_detector_front.py: the literal finite PCM path of
//! native 0x299f18..0x29a042 and 0x29a15c..0x29a1d5, plus the 0x29bd20 change
//! counter.
//!
//! The frozen module says at native_gain_detector_front.py:1-4 that the
//! constants are original mapped-image bytes, that the only inputs are the
//! signal and the prior peak state, and that the remainder of the detector is
//! not implemented there.  The two constants therefore come from the byte arena
//! and nothing else is read.
//!
//! Python semantics reproduced exactly:
//!
//! * `peaks` takes `max(FLOOR, *abs(...))` over each group of four samples, so a
//!   silent quad reports the floor and the value stays a binary32 image
//!   (native_gain_detector_front.py:33);
//! * `window` is the 32 cell prior history, the 32 new peaks, then one extra
//!   copy of the newest peak, i.e. 65 cells, and every pair index below reads it
//!   unshifted (native_gain_detector_front.py:34);
//! * `total` accumulates in binary64 from `ZERO` and only rounds once at the
//!   `f32()` boundary (native_gain_detector_front.py:35-36, 44);
//! * `idx` follows every new high while `early` only follows highs found at
//!   `i < 32`, so `early_index` can legitimately lag `peak_index`
//!   (native_gain_detector_front.py:41-43);
//! * `change_count` takes `ref` from `max(previous, peaks[0])` with the scalar
//!   prior peak, starts `elapsed` at three, and its `elif` arm re-tests
//!   `ref >= FLOOR*val` against the *unchanged* reference
//!   (native_gain_detector_front.py:13-26);
//! * `first_max` is `max(previous[-2:])`, which keeps the *earlier* cell on a
//!   tie.

use std::sync::OnceLock;

use super::constants;
use super::tone::residual_pipeline::ShortBands;
use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::error::{value, EncoderError, EncoderResult};
use crate::atrac3plus::encoder::tables;

/// `len(previous)`: the stored peak history cells.
pub const PEAK_CELLS: usize = 32;
/// `tuple(previous) + peaks + (peaks[-1],)`.
pub const WINDOW_CELLS: usize = 65;
/// `len(pairs)` after eighteen `extend((v, v))` steps.
pub const PAIR_CELLS: usize = 36;
/// `len(samples)` accepted by `front`.
pub const SAMPLES: usize = 128;
/// Samples folded into one peak cell.
pub const SAMPLES_PER_PEAK: usize = 4;
/// Bands per channel.
pub const BANDS: usize = 16;
/// Channels.
pub const CHANNELS: usize = 2;
/// The only observed detector mode.
pub const OBSERVED_MODE: i64 = 2;
/// `elapsed = 3` and the `elapsed >= 3` rise test
/// (native_gain_detector_front.py:13, 17).
pub const RISE_SILENCE: i64 = 3;
/// Pair indices below this also refresh `early_index`.
pub const EARLY_PAIR_LIMIT: i64 = 32;

/// `ZERO, FLOOR`, native_gain_detector_front.py:7: `struct.unpack("<2f",
/// gain_detector_constants.bin)`.
pub fn detector_constants() -> (f64, f64) {
    static CACHE: OnceLock<(f64, f64)> = OnceLock::new();
    *CACHE.get_or_init(|| {
        let raw = tables::blob(tables::GAIN_DETECTOR_CONSTANTS_BIN);
        (
            f64::from(constants::float_at(raw, 0)),
            f64::from(constants::float_at(raw, 4)),
        )
    })
}

/// `ZERO`: the additive identity the peak sum starts from.
pub fn zero() -> f64 {
    detector_constants().0
}

/// `FLOOR`: the silent quad floor and the rise/decay ratio.
pub fn floor() -> f64 {
    detector_constants().1
}

/// `change_count`: 0x29bd20 over finite nonnegative values and 32 peak cells.
pub fn change_count(previous: f64, peaks: &[f64]) -> EncoderResult<i64> {
    if peaks.len() != PEAK_CELLS {
        return Err(value("32 cells required"));
    }
    let floor = floor();
    let mut reference = if previous >= peaks[0] {
        previous
    } else {
        peaks[0]
    };
    let mut count = 0i64;
    let mut direction = 0i64;
    let mut last = 0i64;
    let mut elapsed = RISE_SILENCE;
    for index in 1..peaks.len() {
        let value = peaks[index];
        if reference <= value {
            if floor * reference <= value {
                if direction != 1 && last != 1 && elapsed >= RISE_SILENCE {
                    count += 1;
                    last = 1;
                }
                direction = 1;
                elapsed = 0;
            }
            reference = value;
        } else if reference >= floor * value {
            if direction != 2 {
                if last != 2 {
                    count += 1;
                    last = 2;
                }
                direction = 2;
                elapsed = 0;
            }
            reference = value;
        }
        elapsed += 1;
    }
    Ok(count)
}

/// One `front()` result: peak history update, 65 cell window, sum and event
/// count (native_gain_detector_front.py:44).
#[derive(Clone, Debug, PartialEq)]
pub struct FrontPeak {
    /// `history`: the 32 new peak cells that replace the stored history.
    pub history: [f64; PEAK_CELLS],
    /// `window`: prior history, new peaks, and one trailing copy.
    pub window: [f64; WINDOW_CELLS],
    /// `total`: the binary32 rounded peak sum.
    pub total: f64,
    /// `count`: the 0x29bd20 change count.
    pub count: i64,
    /// `first_max`: `max(previous[-2:])`.
    pub first_max: f64,
    /// `pairs`: each pair high duplicated.
    pub pairs: [f64; PAIR_CELLS],
    /// `peak_index`: window index of the highest pair value.
    pub peak_index: i64,
    /// `early_index`: same, restricted to `i < 32`.
    pub early_index: i64,
}

impl Default for FrontPeak {
    /// Zeroed slot used to build the result array before every band is filled.
    fn default() -> Self {
        Self {
            history: [0.0; PEAK_CELLS],
            window: [0.0; WINDOW_CELLS],
            total: 0.0,
            count: 0,
            first_max: 0.0,
            pairs: [0.0; PAIR_CELLS],
            peak_index: 0,
            early_index: 0,
        }
    }
}
/// `front(samples, previous)` with the default `mode=2`.
pub fn front(samples: &[f32], previous: &[f64]) -> EncoderResult<FrontPeak> {
    front_mode(samples, previous, OBSERVED_MODE)
}

/// `front`, native_gain_detector_front.py:29-44, keeping the reference guard
/// that only the observed mode and 128 samples are supported.
pub fn front_mode(samples: &[f32], previous: &[f64], mode: i64) -> EncoderResult<FrontPeak> {
    if mode != OBSERVED_MODE || previous.len() != PEAK_CELLS || samples.len() != SAMPLES {
        return Err(EncoderError::Unported("only observed mode 2 / 128 samples"));
    }
    let floor = floor();
    let mut history = [0.0f64; PEAK_CELLS];
    for (index, cell) in history.iter_mut().enumerate() {
        let mut peak = floor;
        for sample in
            &samples[index * SAMPLES_PER_PEAK..index * SAMPLES_PER_PEAK + SAMPLES_PER_PEAK]
        {
            let magnitude = f64::from(sample.abs());
            if magnitude > peak {
                peak = magnitude;
            }
        }
        *cell = peak;
    }
    let mut window = [0.0f64; WINDOW_CELLS];
    window[..PEAK_CELLS].copy_from_slice(previous);
    window[PEAK_CELLS..WINDOW_CELLS - 1].copy_from_slice(&history);
    window[WINDOW_CELLS - 1] = history[history.len() - 1];

    let mut total = zero();
    for value in history.iter() {
        total += *value;
    }

    let mut pairs = [0.0f64; PAIR_CELLS];
    let mut high = zero();
    let mut peak_index = 0i64;
    let mut early_index = 0i64;
    for step in 0..PAIR_CELLS / 2 {
        let i = (step * 2) as i64;
        let j = if window[(i + 1) as usize] > window[i as usize] {
            i + 1
        } else {
            i
        };
        let value = window[j as usize];
        pairs[step * 2] = value;
        pairs[step * 2 + 1] = value;
        if value > high {
            high = value;
            peak_index = j;
            if i < EARLY_PAIR_LIMIT {
                early_index = j;
            }
        }
    }

    Ok(FrontPeak {
        history,
        window,
        total: f64::from(f32r(total)),
        count: change_count(previous[previous.len() - 1], &history)?,
        first_max: if previous[previous.len() - 2] >= previous[previous.len() - 1] {
            previous[previous.len() - 2]
        } else {
            previous[previous.len() - 1]
        },
        pairs,
        peak_index,
        early_index,
    })
}

/// `GainDetectorFrontState`: the 2 channel 16 band per-stream peak history,
/// initialised to the native floor (native_gain_detector_front.py:46-58).
#[derive(Clone, Debug, PartialEq)]
pub struct GainDetectorFrontState {
    history: [[[f64; PEAK_CELLS]; BANDS]; CHANNELS],
}

impl Default for GainDetectorFrontState {
    fn default() -> Self {
        Self::new()
    }
}

impl GainDetectorFrontState {
    /// `GainDetectorFrontState()`: every stored peak starts at `FLOOR`.
    pub fn new() -> Self {
        let floor = floor();
        Self {
            history: [[[floor; PEAK_CELLS]; BANDS]; CHANNELS],
        }
    }

    /// `GainDetectorFrontState.process`.
    ///
    /// The reference `expected 2x16x128` guard at
    /// native_gain_detector_front.py:51 is a runtime `ValueError` over loose
    /// Python lists; here the same shape is carried by the [`ShortBands`] type,
    /// and each `front` call re-checks its own row.
    pub fn process(&mut self, block: &ShortBands) -> EncoderResult<[[FrontPeak; BANDS]; CHANNELS]> {
        let mut rows = core::array::from_fn(|_| core::array::from_fn(|_| FrontPeak::default()));
        for channel in 0..CHANNELS {
            for band in 0..BANDS {
                let peak = front(&block[channel][band], &self.history[channel][band])?;
                self.history[channel][band] = peak.history;
                rows[channel][band] = peak;
            }
        }
        Ok(rows)
    }
}
