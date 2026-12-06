//! Port of native_encoder_sf.py: native 29f41d/29f33d peak levels, 2961a0 scale
//! factor index, 29deed unit analysis, 29de6d normalization and 27f7a0 top
//! level saturation.
//!
//! The reference reads three fixed-parameter blobs.  Two of them are pure
//! structure and are regenerated here from the unit widths, so the geometry and
//! the scale table are functions rather than baked data:
//!
//! * `sf_geometry.bin` holds the 32 unit widths and the 33 entry prefix sum
//!   they imply; [`unit_width`] and [`geometry`] reproduce both from the rule
//!   `16 x 8, 32 x 8, 64 x 6, 128 x 10`.
//! * `sf_scale_table.bin` is `SCALE[i] = base[i % 3] * 2**(i / 3)` with the
//!   three mantissa words `[642a00, 0fbc00, 351800]`; [`scale`] rebuilds the
//!   binary32 word with an exponent field add.
//! * `sf_constants.bin` stays opaque and is read slot by slot.
//!
//! tests/plus_dsp_spectral.rs asserts every generated table equals the frozen
//! blob byte for byte.
//!
//! Semantics reproduced verbatim:
//!
//! * a grouped peak is the MAXPS/MINPS fold, which returns the negated minimum
//!   on ties, so an all positive zero unit peaks at negative zero;
//! * a tail unit peak is `max(abs(v))`, first maximum wins;
//! * the scale index inspects the exponent and mantissa of one binary32 product
//!   and never a logarithm;
//! * `clip_top_sf` and `zero_unit` are unguarded or growing exactly as the
//!   reference is, including the tuple and list `IndexError` split.

use super::constant;
use super::FLOAT_SIZE;
use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::error::{index_owned, value, EncoderResult};
use crate::atrac3plus::encoder::tables;

/// Quant units the spectral geometry addresses.
pub const UNITS: usize = 32;
/// Entries in the unit start table.
pub const GEOMETRY_ENTRIES: usize = UNITS + 1;
/// Samples in one full spectral row.
pub const ROW_SAMPLES: usize = 2048;
/// Largest scale factor index.
pub const MAX_SF: usize = 63;
/// Scale table entries.
pub const SCALE_ENTRIES: usize = MAX_SF + 1;
/// Samples per 128 sample subband, the granularity the band limits round to.
pub const SUBBAND_SAMPLES: usize = 128;
/// Samples in the narrowest units.
const NARROW_SAMPLES: usize = 16;
/// Samples in the second unit group.
const MEDIUM_SAMPLES: usize = 32;
/// Samples in the third unit group.
const WIDE_SAMPLES: usize = 64;
/// First unit of each width group.
const MEDIUM_FIRST: usize = 8;
/// First unit of the medium group.
const WIDE_FIRST: usize = 16;
/// First unit of the wide group.
const BROAD_FIRST: usize = 22;
/// Mantissa words of the three scale magnitudes, as binary32 bit patterns.
const SCALE_BASE: [u32; 3] = [0x3ce4_2a00, 0x3d0f_bc00, 0x3d35_1800];
/// Mantissa split between scale groups 0 and 1.
const MANTISSA_HIGH: u32 = 0x0064_2a00;
/// Mantissa split between scale groups 1 and 2.
const MANTISSA_MID: u32 = 0x0035_1800;
/// Mantissa split between scale groups 2 and 3.
const MANTISSA_LOW: u32 = 0x000f_bc00;
/// Exponent bias for the group 0 mantissa band.
const SHIFT_HIGH: i64 = 0x16a;
/// Exponent bias for the group 1 mantissa band.
const SHIFT_MID: i64 = 0x16b;
/// Exponent bias for the group 2 mantissa band.
const SHIFT_LOW: i64 = 0x16c;
/// Exponent bias for the group 3 mantissa band.
const SHIFT_BASE: i64 = 0x16d;

/// Samples in quant unit `unit`.
pub const fn unit_width(unit: usize) -> usize {
    if unit < MEDIUM_FIRST {
        NARROW_SAMPLES
    } else if unit < WIDE_FIRST {
        MEDIUM_SAMPLES
    } else if unit < BROAD_FIRST {
        WIDE_SAMPLES
    } else {
        SUBBAND_SAMPLES
    }
}

/// First sample of quant unit `unit`: the `sf_geometry.bin` prefix sum.
pub const fn geometry(unit: usize) -> usize {
    let mut total = 0;
    let mut index = 0;
    while index < unit && index < UNITS {
        total += unit_width(index);
        index += 1;
    }
    total
}

/// 128 sample subband limit: the first unit whose end reaches `band * 128`.
///
/// `seed_wl.BOUND` and `score_control.LIMITS` are the same table read out of two
/// different blobs; both derive from here.
pub const fn band_limit(band: usize) -> usize {
    let target = SUBBAND_SAMPLES * band;
    let mut unit = 0;
    let mut found = UNITS;
    let mut settled = false;
    while unit <= UNITS {
        if !settled && geometry(unit) >= target {
            found = unit;
            settled = true;
        }
        unit += 1;
    }
    found
}

/// Subband index minus one for a unit count: the correlation band table.
pub const fn band_index(unit: usize) -> u8 {
    if unit == 0 {
        0
    } else {
        ((geometry(unit) - 1) / SUBBAND_SAMPLES) as u8
    }
}

const fn scale_bits(index: usize) -> u32 {
    SCALE_BASE[index % 3] + (((index / 3) as u32) << 23)
}

const fn scale_words() -> [u32; SCALE_ENTRIES] {
    let mut table = [0; SCALE_ENTRIES];
    let mut index = 0;
    while index < SCALE_ENTRIES {
        table[index] = scale_bits(index);
        index += 1;
    }
    table
}

/// `SCALE`: the 64 scale magnitudes as binary32 bit patterns.
pub const SCALE_WORDS: [u32; SCALE_ENTRIES] = scale_words();

/// `SCALE[s]`: magnitude a scale factor index stands for.
#[inline]
pub fn scale(index: usize) -> f32 {
    f32::from_bits(SCALE_WORDS[index])
}

/// `C[0]`: normalization numerator.
#[inline]
pub fn scale_numerator() -> f32 {
    constant(tables::SF_CONSTANTS_BIN, 0)
}

/// `C[13]`: factor applied to a peak before the exponent/mantissa test.
#[inline]
pub fn peak_factor() -> f32 {
    constant(tables::SF_CONSTANTS_BIN, 13 * FLOAT_SIZE)
}

/// `C[43]`: lower saturation limit.
#[inline]
pub fn clip_low() -> f32 {
    constant(tables::SF_CONSTANTS_BIN, 43 * FLOAT_SIZE)
}

/// `C[44]`: upper saturation limit.
#[inline]
pub fn clip_high() -> f32 {
    constant(tables::SF_CONSTANTS_BIN, 44 * FLOAT_SIZE)
}

/// `GEOMETRY[j]`, with the reference `IndexError('tuple index out of range')`.
pub fn tuple_slot(index: usize) -> EncoderResult<usize> {
    if index >= GEOMETRY_ENTRIES {
        return Err(index_owned("tuple index out of range".to_owned()));
    }
    Ok(geometry(index))
}

/// `peak_level`: one unit peak.
///
/// `grouped` selects the MAXPS/MINPS fold the SIMD block uses for the first
/// `count & !3` units; a tail unit takes `max(abs(v))` instead.
pub fn peak_level(values: &[f32], grouped: bool) -> EncoderResult<f32> {
    if values.is_empty() || values.iter().any(|value| !value.is_finite()) {
        return Err(value("finite nonempty unit required"));
    }
    if !grouped {
        let mut peak = values[0].abs();
        for value in &values[1..] {
            let magnitude = value.abs();
            if magnitude > peak {
                peak = magnitude;
            }
        }
        return Ok(peak);
    }
    let mut high = 0.0;
    let mut low = 0.0;
    for value in values {
        if *value >= high {
            high = *value;
        }
        if *value <= low {
            low = *value;
        }
    }
    let negated = -low;
    Ok(if high > negated { high } else { negated })
}

/// `scale_index`: exponent and mantissa test of one binary32 product.
pub fn scale_index(peak: f32) -> EncoderResult<i64> {
    if !peak.is_finite() || peak < 0.0 {
        return Err(value("finite nonnegative peak required"));
    }
    let product = f32r(f64::from(peak) * f64::from(peak_factor()));
    let word = product.to_bits();
    let exponent = i64::from((word >> 23) & 0xff);
    let mantissa = word & 0x007f_ffff;
    let shift = if mantissa >= MANTISSA_HIGH {
        SHIFT_HIGH
    } else if mantissa >= MANTISSA_MID {
        SHIFT_MID
    } else if mantissa >= MANTISSA_LOW {
        SHIFT_LOW
    } else {
        SHIFT_BASE
    };
    Ok((3 * exponent - shift).clamp(0, i64::try_from(MAX_SF).unwrap_or(i64::MAX)))
}

/// `analyze_sf` with an in-domain unit count.
pub fn analyze(spectrum: &[f32], count: usize) -> EncoderResult<(Vec<f32>, Vec<i64>)> {
    if count > UNITS || spectrum.len() < geometry(count) {
        return Err(value("invalid unit count"));
    }
    let grouped = count & !3;
    let mut peaks = Vec::with_capacity(count);
    for unit in 0..count {
        let band = &spectrum[geometry(unit)..geometry(unit + 1)];
        peaks.push(peak_level(band, unit < grouped)?);
    }
    let mut levels = Vec::with_capacity(count);
    for peak in &peaks {
        levels.push(scale_index(*peak)?);
    }
    Ok((peaks, levels))
}

/// `analyze_sf`: grouped peaks over `count` units plus their scale factors.
pub fn analyze_sf(spectrum: &[f32], count: i64) -> EncoderResult<(Vec<f32>, Vec<i64>)> {
    if count < 0 || count > i64::try_from(UNITS).unwrap_or(i64::MAX) {
        return Err(value("invalid unit count"));
    }
    analyze(spectrum, count as usize)
}

/// `normalize`: divide every unit through its scale magnitude.
///
/// The factor is `f32(C[0] / SCALE[s])`, so the division rounds once to
/// binary32 before the per-sample multiply rounds again.
pub fn normalize(spectrum: &[f32], levels: &[i64]) -> EncoderResult<Vec<f32>> {
    if levels.len() > UNITS
        || spectrum.len() < geometry(levels.len())
        || levels
            .iter()
            .any(|level| *level < 0 || *level > i64::try_from(MAX_SF).unwrap_or(i64::MAX))
    {
        return Err(value("invalid SF/geometry"));
    }
    let numerator = f64::from(scale_numerator());
    let mut out = spectrum.to_vec();
    for (unit, level) in levels.iter().enumerate() {
        let factor = f32r(numerator / f64::from(scale(*level as usize)));
        for slot in &mut out[geometry(unit)..geometry(unit + 1)] {
            *slot = f32r(f64::from(*slot) * f64::from(factor));
        }
    }
    Ok(out)
}

/// `clip_top_sf`: saturate the samples of every top level unit.
///
/// Unguarded like the reference: a unit index past the geometry table raises
/// `IndexError('tuple index out of range')`, and a spectrum shorter than the
/// range raises `IndexError('list index out of range')`.  Comparisons are
/// strict, so a sample exactly on a limit survives untouched.
pub fn clip_top_sf(spectrum: &[f32], levels: &[i64]) -> EncoderResult<Vec<f32>> {
    let mut out = spectrum.to_vec();
    let high = clip_high();
    let low = clip_low();
    for (unit, level) in levels.iter().enumerate() {
        if *level < i64::try_from(MAX_SF).unwrap_or(i64::MAX) {
            continue;
        }
        let begin = tuple_slot(unit)?;
        let end = tuple_slot(unit + 1)?;
        for slot in begin..end {
            let sample = *out
                .get(slot)
                .ok_or_else(|| index_owned("list index out of range".to_owned()))?;
            if sample > high {
                out[slot] = high;
            } else if sample < low {
                out[slot] = low;
            }
        }
    }
    Ok(out)
}

/// `zero_unit`: REP STOSD over one unit.
///
/// The reference assigns a fixed length slice, which grows the list when the
/// unit starts past its end; that behaviour is reproduced exactly.
pub fn zero_unit(spectrum: &[f32], unit: i64) -> EncoderResult<Vec<f32>> {
    if unit < 0 || unit >= i64::try_from(UNITS).unwrap_or(i64::MAX) {
        return Err(value("invalid unit"));
    }
    let unit = unit as usize;
    let begin = geometry(unit);
    let end = geometry(unit + 1);
    let mut out = spectrum.to_vec();
    let length = out.len();
    let start = begin.min(length);
    let stop = end.min(length);
    out.splice(start..stop, std::iter::repeat(0.0f32).take(end - begin));
    Ok(out)
}
