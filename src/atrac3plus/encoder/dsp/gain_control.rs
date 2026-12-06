//! Port of native_gain_control.py: the fixed level quantizer at native RVA
//! 0x299100 and the stereo gain-control synchroniser at 0x29d2f0.
//!
//! The frozen module states its own scope at native_gain_control.py:1-4: a
//! fixed level quantizer plus stereo gain-control synchronization, with the
//! inputs to synchronization staying externally supplied, and no runtime
//! capture read.  Both hold here: the only constant is the 16 entry signed
//! exponent table decoded from the byte arena.
//!
//! Python semantics reproduced exactly:
//!
//! * `max((i for i, e in enumerate(LEVEL) if e <= exponent), default=-1)`
//!   keeps the *highest* matching index and reports `-1` when nothing matches
//!   (native_gain_control.py:11), so the scan never stops at the first hit;
//! * `synchronize_gain` rejects the geometry *before* copying anything
//!   (native_gain_control.py:18-20), and the two band level tests stay
//!   independent `if` statements rather than `if`/`elif`
//!   (native_gain_control.py:21-28), so a band below `cutoff` only sees the
//!   first rule while a band at or above it can be rewritten twice.

use std::sync::OnceLock;

use super::constants;
use crate::atrac3plus::encoder::error::{value, EncoderResult};
use crate::atrac3plus::encoder::tables;

/// `len(LEVEL)`: the 16 signed exponents of gain_level_live.bin.
pub const LEVELS: usize = 16;
/// Stereo: `flags`, `ratios` and `history` each hold two rows.
pub const CHANNELS: usize = 2;
/// `n <= 16` in the geometry guard at native_gain_control.py:19.
pub const MAX_BANDS: i64 = 16;
/// `1.` in the ratio gap test at native_gain_control.py:24.
pub const RATIO_GAP: f64 = 1.0;
/// `20.` in the correlation test at native_gain_control.py:24.
pub const CORRELATION_LIMIT: f64 = 20.0;

/// `LEVEL`, native_gain_control.py:7: `struct.unpack("<16h",
/// gain_level_live.bin)`.
pub fn level_table() -> [i64; LEVELS] {
    static CACHE: OnceLock<[i64; LEVELS]> = OnceLock::new();
    *CACHE.get_or_init(|| {
        let raw = tables::blob(tables::GAIN_LEVEL_LIVE_BIN);
        let mut levels = [0i64; LEVELS];
        for (index, level) in levels.iter_mut().enumerate() {
            *level = i64::from(constants::short_at(raw, index * 2));
        }
        levels
    })
}

/// `gain_level_index`: 0x299100, the highest level whose signed exponent does
/// not exceed the input.
pub fn gain_level_index(exponent: i64) -> i64 {
    let mut best = -1;
    for (index, entry) in level_table().iter().enumerate() {
        if *entry <= exponent {
            best = index as i64;
        }
    }
    best
}

/// `any(len(a) != 2 or any(len(b) != n for b in a) for a in groups)`,
/// native_gain_control.py:18.
fn bad_geometry<T>(rows: &[Vec<T>], bands: usize) -> bool {
    rows.len() != CHANNELS || rows.iter().any(|row| row.len() != bands)
}

/// `synchronize_gain`: 0x29d2f0, pairwise flag/history copy followed by the
/// high band source selection.
///
/// `ratios` carries the band ratios as binary64 the way a Python float does;
/// `history` rows are cloned cell for cell, which is what `history[dst][b] =
/// history[src][b]` does to whatever a cell happens to be.
pub fn synchronize_gain<H: Clone>(
    flags: &[Vec<i64>],
    ratios: &[Vec<f64>],
    history: &[Vec<H>],
    correlation: &[f64],
    selection: &[i64],
    cutoff: i64,
) -> EncoderResult<(Vec<Vec<i64>>, Vec<Vec<H>>)> {
    let bands = correlation.len();
    let count = bands as i64;
    if !(0 <= cutoff && cutoff <= count && count <= MAX_BANDS)
        || selection.len() != bands
        || bad_geometry(flags, bands)
        || bad_geometry(ratios, bands)
        || bad_geometry(history, bands)
    {
        return Err(value("invalid native geometry"));
    }
    let mut flags: Vec<Vec<i64>> = flags.to_vec();
    let mut history: Vec<Vec<H>> = history.to_vec();
    for band in 0..bands {
        if flags[0][band] != flags[1][band] {
            let src = usize::from(!(ratios[0][band] > ratios[1][band]));
            let dst = 1 - src;
            if ratios[src][band] - ratios[dst][band] < RATIO_GAP
                || correlation[band] > CORRELATION_LIMIT
            {
                flags[dst][band] = flags[src][band];
                history[dst][band] = history[src][band].clone();
            }
        }
        if band as i64 >= cutoff {
            let src = usize::from(selection[band] != 0);
            let dst = 1 - src;
            flags[dst][band] = flags[src][band];
            history[dst][band] = history[src][band].clone();
        }
    }
    Ok((flags, history))
}
