//! Port of native_seed_wl.py: native 278d30 score-to-wordlength gating, the
//! 294f40 superbands, stereo elimination and the floor control range.
//!
//! `seed_wl_constants.bin` is the 33 byte `BANDS` table, the 17 byte `BOUND`
//! table and four binary32 scalars.  Both tables are unit/sample boundary
//! tables that the spectral geometry implies, so [`BANDS`] and [`BOUND`] are
//! generated from [`sf::band_index`] and [`sf::band_limit`] instead of read out
//! of the arena; tests/plus_dsp_spectral.rs pins them against the reference
//! bytes.
//!
//! Semantics reproduced verbatim:
//!
//! * a channel row holds `min(len(scores[row]), units)` entries, and the
//!   `limits[row]` operand is only read when that row is non-empty, because a
//!   list comprehension never evaluates its body for an empty iterable;
//! * below mode 27 the SF gate is per unit, at or above it the superbands are
//!   walked and the `band_values[1]` read is skipped whenever the matching
//!   `band_values[0]` cell already failed the epsilon test, exactly as the
//!   short-circuited Python `or` does;
//! * stereo elimination keeps the distinction between reading and writing the
//!   sharing flags: a short `sharing` operand raises `list index out of range`
//!   on the truth test and `list assignment index out of range` on the store;
//! * the active unit scan reads `wl[1]` only when `wl[0]` was zero, so a short
//!   second row is not an error while the first row still holds energy;
//! * `floor_control` collapses to a two entry list of its own maximum, not to
//!   the full length, and `codebook_family` is a comparison, so a `NaN` mean
//!   selects family zero.

use super::constant;
use super::score;
use super::sf;
use crate::atrac3plus::encoder::alloc::wordlength_from_score;
use crate::atrac3plus::encoder::error::{list_assignment, list_index, tuple_index, EncoderResult};
use crate::atrac3plus::encoder::tables;

/// First mode that gates on superbands rather than on single units.
pub const BAND_GATE_MODE: i64 = 27;
/// Lowest unit count that switches the side information to the wide layout.
pub const SIDECAR_LO_UNITS: usize = 29;
/// Highest unit count that switches the side information to the wide layout.
pub const SIDECAR_HI_UNITS: usize = 31;
/// Unit count the wide side information layout uses.
pub const SIDECAR_UNITS: usize = sf::UNITS;
/// Band count the wide side information layout uses.
pub const SIDECAR_BANDS: usize = 16;
/// 128 sample superbands, shared with the score ladder.
pub const SUPERBANDS: usize = score::SUPERBANDS;
/// `BANDS` byte prefix, after which `BOUND` sits.
const BOUND_OFFSET: usize = sf::GEOMETRY_ENTRIES;
/// `BOUND` byte prefix, after which the four scalars sit.
const SCALAR_OFFSET: usize = BOUND_OFFSET + SUPERBANDS;

/// `BANDS`: superband a quant unit falls in, one entry per unit plus the tail.
pub const BANDS: [u8; sf::GEOMETRY_ENTRIES] = {
    let mut table = [0; sf::GEOMETRY_ENTRIES];
    let mut unit = 0;
    while unit < sf::GEOMETRY_ENTRIES {
        table[unit] = sf::band_index(unit);
        unit += 1;
    }
    table
};

/// `BOUND`: first unit of each 128 sample superband.
pub const BOUND: [usize; SUPERBANDS] = {
    let mut table = [0; SUPERBANDS];
    let mut band = 0;
    while band < SUPERBANDS {
        table[band] = sf::band_limit(band);
        band += 1;
    }
    table
};

/// `EPS`: band energy below which a superband gates its units out.
pub fn eps() -> f32 {
    constant(tables::SEED_WL_CONSTANTS_BIN, SCALAR_OFFSET)
}

/// `FOUR`: metric above which the floor control widens, and the codebook family
/// boundary.
pub fn four() -> f32 {
    constant(tables::SEED_WL_CONSTANTS_BIN, SCALAR_OFFSET + 4)
}

/// `EIGHT`: metric above which the floor control widens twice.
pub fn eight() -> f32 {
    constant(tables::SEED_WL_CONSTANTS_BIN, SCALAR_OFFSET + 8)
}

/// `ONE`: metric below which the floor control floor does not apply.
pub fn one() -> f32 {
    constant(tables::SEED_WL_CONSTANTS_BIN, SCALAR_OFFSET + 12)
}

/// Aggregate the seed stage hands to the bit allocation backend.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SeedWordlengths {
    /// `wl`: per channel seed wordlengths, one entry per scored unit.
    pub wordlengths: [Vec<i64>; 2],
    /// `f`: sharing flags after the stereo elimination pass.
    pub sharing: Vec<i64>,
    /// `extra`: units the reference track in the second channel only.
    pub extra: Vec<i64>,
    /// Highest unit that still carries a nonzero seed wordlength.
    pub active: usize,
    /// `BANDS[active] + 1`: superbands the active units cover.
    pub bands: usize,
    /// Unit count the side information is written with.
    pub side_units: usize,
    /// Band count the side information is written with.
    pub side_bands: usize,
}

/// `seed_wordlengths`: scores plus scale factors to the seed wordlength pair.
///
/// `units` and the band count are the caller's geometry, so the reference
/// `IndexError` shapes for a short row, a short sharing vector or a band past
/// the 17 entry table stay observable through the fallible indexing below.
#[allow(clippy::too_many_arguments)]
pub fn seed_wordlengths(
    mode: i64,
    units: usize,
    bands: usize,
    scores: [&[f32]; 2],
    scale_factors: [&[i64]; 2],
    limits: &[i64],
    sharing: &[i64],
    band_values: [&[f32]; 2],
) -> EncoderResult<SeedWordlengths> {
    let mut rows: [Vec<i64>; 2] = [Vec::new(), Vec::new()];
    for row in 0..2 {
        let limit = if scores[row].is_empty() {
            0
        } else {
            *limits.get(row).ok_or_else(list_index)?
        };
        let window = scores[row].len().min(units);
        let mut words = Vec::with_capacity(window);
        for score in &scores[row][..window] {
            words.push(wordlength_from_score(*score, limit)?);
        }
        if mode < BAND_GATE_MODE {
            for (unit, word) in words.iter_mut().enumerate() {
                let level = *scale_factors[row].get(unit).ok_or_else(list_index)?;
                if level == 0 {
                    *word = 0;
                }
            }
        } else {
            for band in 0..bands {
                let first = band_values[0].get(band).ok_or_else(list_index)?;
                let gated = if *first < eps() {
                    true
                } else {
                    *band_values[1].get(band).ok_or_else(list_index)? < eps()
                };
                if !gated {
                    continue;
                }
                let begin = *BOUND.get(band).ok_or_else(tuple_index)?;
                let stop = *BOUND.get(band + 1).ok_or_else(tuple_index)?.min(&units);
                for unit in begin..stop {
                    let level = *scale_factors[row].get(unit).ok_or_else(list_index)?;
                    if level == 0 {
                        *words.get_mut(unit).ok_or_else(list_assignment)? = 0;
                    }
                }
            }
        }
        rows[row] = words;
    }
    let mut shared: Vec<i64> = sharing.iter().take(units).copied().collect();
    let mut extra = vec![0i64; units];
    for unit in 0..units {
        let secondary = *rows[1].get(unit).ok_or_else(list_index)?;
        if secondary == 0 {
            let primary = *rows[0].get(unit).ok_or_else(list_index)?;
            if primary != 0 {
                *extra.get_mut(unit).ok_or_else(list_assignment)? = 1;
            }
            *shared.get_mut(unit).ok_or_else(list_assignment)? = 0;
        } else {
            let primary = *rows[0].get(unit).ok_or_else(list_index)?;
            if primary == 0 {
                *shared.get_mut(unit).ok_or_else(list_assignment)? = 0;
            } else if *shared.get(unit).ok_or_else(list_index)? != 0 {
                *rows[1].get_mut(unit).ok_or_else(list_assignment)? = 0;
            }
        }
    }
    let mut active = units;
    while active > 0 {
        let primary = *rows[0].get(active - 1).ok_or_else(list_index)?;
        if primary != 0 {
            break;
        }
        let secondary = *rows[1].get(active - 1).ok_or_else(list_index)?;
        if secondary != 0 {
            break;
        }
        active -= 1;
    }
    let sidecar = (SIDECAR_LO_UNITS..=SIDECAR_HI_UNITS).contains(&units);
    Ok(SeedWordlengths {
        wordlengths: rows,
        sharing: shared,
        extra,
        active,
        bands: usize::from(*BANDS.get(active).ok_or_else(tuple_index)?) + 1,
        side_units: if sidecar { SIDECAR_UNITS } else { units },
        side_bands: if sidecar { SIDECAR_BANDS } else { bands },
    })
}

/// `floor_control`: per band floor width from the two metric rows and the joint
/// stereo flags, truncated to the shortest operand like the reference `zip`.
pub fn floor_control(metric_a: &[f32], metric_b: &[f32], flag: &[i64]) -> EncoderResult<Vec<i64>> {
    let count = metric_a.len().min(metric_b.len()).min(flag.len());
    let mut widths = Vec::with_capacity(count);
    for slot in 0..count {
        let leading = metric_a[slot];
        let trailing = metric_b[slot];
        let mut width = if leading > four() { 2 } else { 1 };
        if flag[slot] == 0 {
            width += 1;
        }
        if trailing > eight() {
            width += 2;
        } else if trailing > four() {
            width += 1;
        }
        if width < 2 && trailing > one() {
            width = 2;
        }
        widths.push(width);
    }
    let first = *widths.get(0).ok_or_else(list_index)?;
    let second = *widths.get(1).ok_or_else(list_index)?;
    if first - second == 1 || second - first == 1 {
        let top = *widths.iter().max().ok_or_else(list_index)?;
        return Ok(vec![top; 2]);
    }
    Ok(widths)
}

/// `codebook_family`: codebook family selector, zero for a `NaN` mean.
pub fn codebook_family(mean: f32) -> i64 {
    i64::from(mean > four())
}
