//! Port of native_score_control.py: native 273731 mean spectral metric to the
//! seven step allocation level ladder.
//!
//! `score_control_constants.bin` is the 17 byte `LIMITS` prefix followed by two
//! binary32 scalars.  `LIMITS` is the 128 sample subband limit table, the same
//! table `seed_wl.BOUND` and the spectral geometry imply, so [`LIMITS`] is
//! generated from [`sf::band_limit`] instead of read out of the arena.
//!
//! Semantics reproduced verbatim:
//!
//! * the mean runs over `min(len(metrics), LIMITS[index])` leading values, and
//!   the accumulator is narrowed to binary32 on every add;
//! * an empty window means zero and never divides;
//! * the level ladder is `7/6/5/4/3/2` on the mode, one promotion above `FOUR`,
//!   a forced seven at or below mode 13 above `SIX`, and a forced seven whenever
//!   the history flag is set;
//! * an index at or past the 17 entry table raises the tuple `IndexError`, which
//!   is why `index` is unsigned here: a negative index would take Python's
//!   negative list indexing path, and no native caller can supply one.

use super::constant;
use super::sf;
use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::error::{index_owned, EncoderResult};
use crate::atrac3plus::encoder::tables;

/// 128 sample superbands the ladder distinguishes.
pub const SUPERBANDS: usize = 17;
/// First mode that reaches level six.
pub const LEVEL_SIX_MODE: i64 = 15;
/// First mode that reaches level seven.
pub const LEVEL_SEVEN_MODE: i64 = 19;
/// Highest mode the `SIX` promotion applies to.
pub const FORCED_MODE_LIMIT: i64 = 13;
/// Top of the ladder.
pub const MAX_LEVEL: i64 = 7;
/// `LIMITS` byte prefix, after which the two scalars sit.
const SCALAR_OFFSET: usize = SUPERBANDS;

const fn limits() -> [usize; SUPERBANDS] {
    let mut table = [0; SUPERBANDS];
    let mut band = 0;
    while band < SUPERBANDS {
        table[band] = sf::band_limit(band);
        band += 1;
    }
    table
}

/// `LIMITS`: coded units contributing to the mean of each superband.
pub const LIMITS: [usize; SUPERBANDS] = limits();

/// `FOUR`: mean above which the level is promoted once.
pub fn four() -> f32 {
    constant(tables::SCORE_CONTROL_CONSTANTS_BIN, SCALAR_OFFSET)
}

/// `SIX`: mean above which the level is forced to the top at low modes.
pub fn six() -> f32 {
    constant(tables::SCORE_CONTROL_CONSTANTS_BIN, SCALAR_OFFSET + 4)
}

/// Mode to ladder level, before the mean based adjustments.
fn base_level(mode: i64) -> i64 {
    if mode >= LEVEL_SEVEN_MODE {
        MAX_LEVEL
    } else if mode >= LEVEL_SIX_MODE {
        6
    } else if mode >= 11 {
        5
    } else if mode >= 5 {
        4
    } else if mode >= 4 {
        3
    } else {
        2
    }
}

/// `level_from_metric`: mean metric over the superband window and the level it
/// selects for a mode and history flag.
pub fn level_from_metric(
    mode: i64,
    index: usize,
    history: i64,
    metrics: &[f32],
) -> EncoderResult<(f32, i64)> {
    let window = *LIMITS
        .get(index)
        .ok_or_else(|| index_owned("tuple index out of range".to_owned()))?;
    let count = metrics.len().min(window);
    let mut total = 0.0f32;
    for value in &metrics[..count] {
        total = f32r(f64::from(total) + f64::from(*value));
    }
    let mean = if count == 0 {
        0.0
    } else {
        f32r(f64::from(total) / f64::from(count as u32))
    };
    let mut level = base_level(mode);
    if level < MAX_LEVEL && mean > four() {
        level += 1;
    }
    if mode <= FORCED_MODE_LIMIT && level < MAX_LEVEL && mean > six() {
        level = MAX_LEVEL;
    }
    if history != 0 {
        level = MAX_LEVEL;
    }
    Ok((mean, level))
}
