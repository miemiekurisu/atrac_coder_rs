//! Port of native_gain_overflow.py: the native gain overflow state mutation at
//! 29b849..29b90d.
//!
//! The frozen module states at native_gain_overflow.py:1-5 that isolated
//! condition-injection was verified and integrated into the mode 2 scheduler,
//! that the secondary detector mode stays outside the integrated scope, and
//! that no captured state or reference output is read.  The band threshold row
//! is therefore the only constant, decoded from the byte arena.
//!
//! Python semantics reproduced exactly:
//!
//! * the five references `a, b, scale, c, d` are read *before* any cell is
//!   cleared, and every later `r[...]` read still sees an untouched cell because
//!   0x48/0x4c/0x54/0x7c/0x80 fall outside both the `r[:15]` wipe and the eight
//!   offsets (native_gain_overflow.py:20-28);
//! * the offset tuple order `(0x44, 0x40, 0x58, 0x60, 0x5c, 0x78, 0x8c, 0x88)`
//!   is preserved even though every write stores zero;
//! * the two conditional cells use `and` on the pair test, so the factor only
//!   matters once the strict ordering already holds;
//! * `tail` replaces the three common epilogue words *after* the conditional
//!   writes, and its own geometry check is a separate `ValueError`.

use std::sync::OnceLock;

use super::constants;
use super::gain_candidates::f_bits;
use crate::atrac3plus::encoder::error::{value, EncoderResult};
use crate::atrac3plus::encoder::tables;

/// `len(THRESHOLDS)`: one reference threshold per band.
pub const BANDS: usize = 16;
/// Smallest accepted record length; the branch accepts the 0x90 byte prefix and
/// keeps any extra cells (native_gain_overflow.py:17).
pub const RECORD_CELLS: usize = 36;
/// The internal status the native branch always reports.
pub const INTERNAL_STATUS: i64 = 0x8e;
/// `THRESHOLDS`, native_gain_overflow.py:9: `struct.unpack("<16f",
/// gain_reference_thresholds.bin)`.
pub fn thresholds() -> EncoderResult<Vec<f64>> {
    static CACHE: OnceLock<EncoderResult<Vec<f64>>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let raw = tables::blob(tables::GAIN_REFERENCE_THRESHOLDS_BIN);
            let mut values = Vec::with_capacity(BANDS);
            for index in 0..BANDS {
                values.push(f64::from(constants::float_at(raw, index * 4)));
            }
            Ok(values)
        })
        .clone()
}

/// A raw uint32 cell as the reference expects: an `int` in `0..=0xffffffff`.
fn raw_cell(value: i64) -> bool {
    (0..=0xffff_ffff).contains(&value)
}

/// Byte offset to cell index, the reference `off // 4`.
fn cell(offset: i64) -> usize {
    (offset / 4) as usize
}

/// `reset_overflow`, native_gain_overflow.py:11-32: return the new raw uint32
/// state plus the native internal status 0x8e.
///
/// `tail` carries the three common epilogue words committed at 29b820
/// (0x50, 0x68, 0x6c) when the caller has them.
pub fn reset_overflow(
    record: &[i64],
    band: i64,
    tail: Option<&[i64]>,
) -> EncoderResult<(Vec<i64>, i64)> {
    if record.len() < RECORD_CELLS
        || !(0 <= band && band < BANDS as i64)
        || !record.iter().all(|value| raw_cell(*value))
    {
        return Err(value("gain overflow record geometry"));
    }
    let mut state = record.to_vec();
    let a = f_bits(state[cell(0x48)])?;
    let b = f_bits(state[cell(0x4c)])?;
    let scale = f_bits(state[cell(0x54)])?;
    let c = f_bits(state[cell(0x7c)])?;
    let d = f_bits(state[cell(0x80)])?;
    if !(a.is_finite() && b.is_finite() && scale.is_finite() && c.is_finite() && d.is_finite()) {
        return Err(value("finite gain references required"));
    }
    let factor = thresholds()?[band as usize] * scale;
    for entry in state.iter_mut().take(15) {
        *entry = 0;
    }
    for offset in [0x44, 0x40, 0x58, 0x60, 0x5c, 0x78, 0x8c, 0x88] {
        state[cell(offset)] = 0;
    }
    state[cell(0x70)] = state[cell(0x48)];
    state[cell(0x74)] = if b < a && factor * b > a {
        state[cell(0x4c)]
    } else {
        state[cell(0x48)]
    };
    state[cell(0x84)] = if d < c && factor * d > c {
        state[cell(0x80)]
    } else {
        state[cell(0x7c)]
    };
    if let Some(words) = tail {
        if words.len() != 3 || !words.iter().all(|value| raw_cell(*value)) {
            return Err(value("epilogue words"));
        }
        for (offset, value) in [0x50, 0x68, 0x6c].into_iter().zip(words) {
            state[cell(offset)] = *value;
        }
    }
    Ok((state, INTERNAL_STATUS))
}
