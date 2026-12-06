//! Port of native_gain_preanalysis.py: the 29cf5d..29d174 gain band gate.
//!
//! The reference derives every band straight from its power spectrum with no
//! native DLL or trace reads, and keeps the FFT producer and the outer
//! gain-record detector deliberately separate interfaces.  Precision mirrors
//! the frozen module exactly: the power list holds binary32 values, every
//! intermediate stays binary64 the way a Python float does, and each `f32()`
//! boundary reappears as an [`f32r`] call at the same place.
//!
//! Reference semantics reproduced bit for bit:
//!
//! * `peak=max(range(n), key=mag.__getitem__)` keeps the *first* maximal index;
//! * `sum()` accumulates in binary64 from `0` in list order, and `total` rounds
//!   the low half once before it joins the high half;
//! * `ratio` short-circuits to `1.0` unless the peak magnitude is positive;
//! * `int(old_flag or ratio < table[band])` keeps a non-zero prior flag
//!   unchanged instead of collapsing it to one;
//! * [`high_rate_post`] snapshots the flag *before* the forced reset, so a band
//!   the threshold re-enables reports `1` while a band it does not keeps the
//!   flag the caller handed in.

use std::sync::OnceLock;

use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::error::{value, EncoderResult};
use crate::atrac3plus::encoder::tables;

/// `len(out)` the normal stereo gate insists on.
pub const BANDS: usize = 16;
/// Spectrum points for bands below two: `n=64 if band<2 else 32`.
pub const WIDE_POINTS: usize = 64;
/// Spectrum points for bands two and above.
pub const NARROW_POINTS: usize = 32;
/// Configurations below this keep the low threshold table.
pub const HIGH_THRESHOLD_CONFIG: i64 = 19;
/// Configurations at or above this take the high-rate post pass.
pub const POST_CONFIG: i64 = 27;
/// Enabled-band count that selects the first post bias slot.
pub const POST_BIAS_HIGH: usize = 12;
/// Enabled-band count that selects the second post bias slot.
pub const POST_BIAS_MID: usize = 8;
/// Enabled-band count the post pass needs before it rewrites anything.
pub const POST_MIN_ENABLED: usize = 4;
/// Scale overrides for band zero, indexed by peak.
pub const BAND_ZERO_SCALES: [f32; 4] = [8.0, 4.0, 2.0, 1.5];
/// Peak limit for the band zero scale override.
pub const BAND_ZERO_PEAK: usize = 4;
/// Ratio cap a widened band adopts.
pub const RATIO_CAP: f32 = 8.0;
/// Bit set in `history_flags` that widens the analysis to every band.
pub const EXPANDED_FLAG: i64 = 4;

/// `LOW, HIGH`: exact native float32 table words, live image RVA 2b2c60/2b2ca0.
pub fn thresholds() -> EncoderResult<([f32; BANDS], [f32; BANDS])> {
    static CACHE: OnceLock<EncoderResult<([f32; BANDS], [f32; BANDS])>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let raw = tables::blob(tables::GAIN_PREANALYSIS_THRESHOLDS_BIN);
            if raw.len() != 2 * BANDS * 4 {
                return Err(value("invalid gain preanalysis threshold table"));
            }
            let halves = [0, raw.len() / 2].map(|start| {
                let mut words = [0.0f32; BANDS];
                for (index, word) in words.iter_mut().enumerate() {
                    let at = start + index * 4;
                    *word = f32::from_le_bytes([raw[at], raw[at + 1], raw[at + 2], raw[at + 3]]);
                }
                words
            });
            Ok((halves[0], halves[1]))
        })
        .clone()
}

/// `POST_BIAS`: native 29d214/29d24f/29d291, RVA 2e9040/2e905c/2e8ff0.
pub fn post_bias() -> EncoderResult<[f32; 3]> {
    static CACHE: OnceLock<EncoderResult<[f32; 3]>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let raw = tables::blob(tables::GAIN_POST_BIAS_BIN);
            if raw.len() != 3 * 4 {
                return Err(value("invalid gain post bias table"));
            }
            let mut words = [0.0f32; 3];
            for (index, word) in words.iter_mut().enumerate() {
                let at = index * 4;
                *word = f32::from_le_bytes([raw[at], raw[at + 1], raw[at + 2], raw[at + 3]]);
            }
            Ok(words)
        })
        .clone()
}

/// One entry of the `out` list: `(flag, scale, ratio)` at 0x3c, 0x54 and 0x64.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GainBand {
    /// Band enable flag.
    pub flag: i64,
    /// Band scale at 0x54.
    pub scale: f32,
    /// Spectral ratio at 0x64.
    pub ratio: f32,
}

/// One entry of the caller supplied `prior` list.
///
/// `prior[b] = (old_flag, old_scale, old_ratio, field_28, field_0)`.  The gate
/// reads `old_flag` and never infers the other four fields.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PriorRecord {
    /// Previous frame flag for the band.
    pub old_flag: i64,
    /// Previous frame scale for the band.
    pub old_scale: f32,
    /// Previous frame ratio for the band.
    pub old_ratio: f32,
    /// Native record field at offset 0x28.
    pub field_28: f32,
    /// Native record field at offset 0x00.
    pub field_0: f32,
}

/// `cleared_prior()` in front_gain_r79.py: sixteen zeroed prior records.
///
/// 29666a..29667b zeroes 0x260 dwords for the current 16 x 0x98 records; this
/// is *not* the previous frame's persistent scheduler state.
pub fn cleared_prior() -> [PriorRecord; BANDS] {
    [PriorRecord::default(); BANDS]
}

/// Accumulate in binary64 from `0.0`, exactly like the Python `sum()`.
fn sum_f64(values: &[f32]) -> f64 {
    let mut total = 0.0f64;
    for value in values {
        total += f64::from(*value);
    }
    total
}

/// `high_rate_post`: native 29d1ba..29d2b4, counting flags before the threshold.
///
/// Scale, ratio and previously enabled bands keep their values, and no captured
/// output is read.  The normal stereo caller has sixteen bands.
pub fn high_rate_post(out: &[GainBand], config: i64) -> EncoderResult<Vec<GainBand>> {
    if out.len() != BANDS {
        return Err(value("16 bands required"));
    }
    let enabled = out.iter().filter(|band| band.flag != 0).count();
    if config < POST_CONFIG || enabled < POST_MIN_ENABLED {
        return Ok(out.to_vec());
    }
    let slot = if enabled >= POST_BIAS_HIGH {
        0
    } else if enabled >= POST_BIAS_MID {
        1
    } else {
        2
    };
    let (_, high) = thresholds()?;
    let bias = post_bias()?[slot];
    Ok(out
        .iter()
        .enumerate()
        .map(|(band, record)| GainBand {
            flag: if f64::from(high[band]) + f64::from(bias) > f64::from(record.ratio) {
                1
            } else {
                record.flag
            },
            scale: record.scale,
            ratio: record.ratio,
        })
        .collect())
}

/// `gain_band_from_power`: return 0x3c, 0x54 and 0x64 for one band.
///
/// Normal stereo configuration, `CC = 0`, `type = 2`.
pub fn gain_band_from_power(
    power: &[f32],
    band: usize,
    config: i64,
    history_flags: i64,
    tone_count: i64,
    old_flag: i64,
) -> EncoderResult<GainBand> {
    let points = if band < 2 { WIDE_POINTS } else { NARROW_POINTS };
    if power.len() != points + 1 || band >= BANDS {
        return Err(value("unverified spectrum geometry"));
    }
    if power
        .iter()
        .any(|value| !(f64::from(*value)).is_finite() || *value < 0.0f32)
    {
        return Err(value("invalid power"));
    }
    let magnitude: Vec<f32> = power
        .iter()
        .map(|value| f32r(f64::from(*value).sqrt()))
        .collect();
    let mut peak = 0usize;
    for index in 1..points {
        if magnitude[index] > magnitude[peak] {
            peak = index;
        }
    }
    let low = sum_f64(&magnitude[..points / 8]);
    let high = sum_f64(&magnitude[points / 8..points]);
    let total = f32r(f64::from(f32r(low)) + high);
    let mean_low = f32r(low / f64::from((points / 8) as u32));
    let mean_high = f32r(high / f64::from((points - points / 8) as u32));
    let ratio = if magnitude[peak] > 0.0f32 {
        f32r(f64::from(magnitude[peak]) / f64::from(total) * f64::from(points as u32))
    } else {
        1.0f32
    };
    let mut scale = 1.0f32;
    if band == 0 && f64::from(mean_high) * 16.0 < f64::from(mean_low) && peak < BAND_ZERO_PEAK {
        scale = BAND_ZERO_SCALES[peak];
    }
    if band != 0 && (history_flags & EXPANDED_FLAG) != 0 && tone_count > 0 {
        // `min(ratio, 8.0)` keeps the first operand unless the second is
        // strictly smaller, so mirror the comparison rather than `min`.
        scale = if f64::from(RATIO_CAP) < f64::from(ratio) {
            RATIO_CAP
        } else {
            ratio
        };
    }
    let (low_table, high_table) = thresholds()?;
    let threshold = if config < HIGH_THRESHOLD_CONFIG {
        low_table[band]
    } else {
        high_table[band]
    };
    let flag = if old_flag != 0 {
        old_flag
    } else if ratio < threshold {
        1
    } else {
        0
    };
    Ok(GainBand { flag, scale, ratio })
}

/// `gain_preanalysis`: the full normal stereo 29cec0 gate.
///
/// Powers and the prior band state come from the caller; neither the FFT powers
/// nor `field_28` is inferred here.
pub fn gain_preanalysis(
    powers: &[Vec<f32>],
    config: i64,
    history_flags: i64,
    tone_counts: &[i64],
    prior: &[PriorRecord],
) -> EncoderResult<Vec<GainBand>> {
    let bands = prior.len();
    if bands != BANDS || tone_counts.len() != bands {
        return Err(value("16 bands required"));
    }
    let expanded = (history_flags & EXPANDED_FLAG) != 0;
    let count = if expanded { bands } else { 1 };
    if powers.len() != count {
        return Err(value("incorrect FFT count"));
    }
    let mut out: Vec<GainBand> = Vec::with_capacity(bands);
    for (band, power) in powers.iter().enumerate() {
        let record = gain_band_from_power(
            power,
            band,
            config,
            history_flags,
            tone_counts[band],
            prior[band].old_flag,
        )?;
        out.push(GainBand {
            flag: if expanded { 0 } else { record.flag },
            scale: record.scale,
            ratio: record.ratio,
        });
    }
    out.extend(std::iter::repeat_n(
        GainBand {
            flag: 0,
            scale: 1.0,
            ratio: 1.0,
        },
        bands - count,
    ));
    high_rate_post(&out, config)
}
