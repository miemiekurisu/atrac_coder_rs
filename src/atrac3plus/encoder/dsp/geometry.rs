//! Port of native_geometry.py: quant unit count to subband and group counts.
//!
//! The reference reads two 33 byte native tables (correlation_band_table.bin
//! and sf_group_table.bin).  Both are baked into the constant arena, so the
//! lookups below are plain array indexes and no fixed-parameter file is opened
//! at run time.
//!
//! Semantics reproduced verbatim:
//!
//! * `n = 32 if flags and config >= 13 else default_units`
//! * `bands = BANDS[n] + 1`
//! * `corr_bands = 16 if bands < 16 and flags & 1 else bands`
//! * `groups = GROUP[n] + 1 if n else 0`
//!
//! Python tolerates a negative `default_units` through negative list
//! indexing; the port takes `usize` because no native caller can supply one
//! (the value comes from a unit-count byte).  An out-of-domain index raises
//! `IndexError('index out of range')` exactly like the reference.

use crate::atrac3plus::encoder::error::{index_owned, EncoderResult};
use crate::atrac3plus::encoder::tables;

/// Entries in both packed geometry tables.
pub const TABLE_ENTRIES: usize = 33;
/// Unit count forced on by the history flag at wide configurations.
pub const EXTENDED_UNITS: usize = 32;
/// Lowest configuration the flag override applies to.
pub const EXTENDED_CONFIG: i64 = 13;
/// History bit that widens the analysis band count.
pub const HISTORY_FLAG: i64 = 1;
/// Subband ceiling used when the history flag widens the analysis.
pub const MAX_ANALYSIS_BANDS: usize = 16;

/// Coded unit count plus the derived band and scale-factor group counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Geometry {
    /// Coded quant units.
    pub units: usize,
    /// Analysis subbands.
    pub bands: usize,
    /// Scale factor groups.
    pub groups: usize,
    /// Bands the correlation stage scores.
    pub corr_bands: usize,
}

/// `BANDS`: subband index minus one for every unit count.
pub fn band_table() -> &'static [u8] {
    tables::blob(tables::CORRELATION_BAND_TABLE_BIN)
}

/// `GROUP`: scale factor group index minus one for every unit count.
pub fn group_table() -> &'static [u8] {
    tables::blob(tables::SF_GROUP_TABLE_BIN)
}

fn lookup(table: &'static [u8], index: usize) -> EncoderResult<usize> {
    table
        .get(index)
        .map(|value| usize::from(*value))
        .ok_or_else(|| index_owned("index out of range".to_owned()))
}

/// Geometry for a default unit count, configuration index and flag word.
pub fn geometry(default_units: usize, config: i64, flags: i64) -> EncoderResult<Geometry> {
    let units = if flags != 0 && config >= EXTENDED_CONFIG {
        EXTENDED_UNITS
    } else {
        default_units
    };
    let bands = lookup(band_table(), units)? + 1;
    let corr_bands = if bands < MAX_ANALYSIS_BANDS && (flags & HISTORY_FLAG) != 0 {
        MAX_ANALYSIS_BANDS
    } else {
        bands
    };
    let groups = if units == 0 {
        0
    } else {
        lookup(group_table(), units)? + 1
    };
    Ok(Geometry {
        units,
        bands,
        groups,
        corr_bands,
    })
}
