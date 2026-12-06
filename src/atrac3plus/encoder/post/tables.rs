//! Table access for the post-budget stage.
//!
//! The reference reaches its constants two ways.  `native_post_budget.py:10`
//! `post_tables` unpacks eighteen fields straight out of the mapped image, and
//! `native_post_budget.py:93` `load_post_tables` reads the same eighteen names
//! out of `post_budget_tables.json`.  This port bakes the values as typed statics
//! in [`crate::atrac3plus::encoder::tables`] and never reads either file.
//!
//! The two sources are *not* interchangeable to index.  `post_tables` yields
//! Python tuples, while `load_post_tables` yields JSON **lists**, and the frozen
//! code subscripts them with values that can go negative: `t['sf_scale'][ss]`
//! after a descent loop, `t['group']`/`t['band']` per unit, and the `offsets[g]`
//! row.  A tuple and a list wrap a negative index the same way but the frozen
//! `sf_energy_candidate` accepts an `ss` that has been decremented below zero, so
//! the wrapping behaviour is load bearing and every table read here goes through
//! [`subscript`] rather than a Rust slice index.

use crate::atrac3plus::encoder::error::{list_index, EncoderResult};
use crate::atrac3plus::encoder::tables::POST_ENERGY_SCALES;

/// Cells in one channel's gate row: `out=[[15]*5 for _ in range(2)]` (`:17`).
pub const GROUPS: usize = 5;
/// Rows accumulated per channel: metric, threshold, wordlength (`:27`).
pub(crate) const SUM_ROWS: usize = 3;
/// `seed` and `off` in `sf_energy_candidate` are masked into a 10 bit window (`:65`).
pub(crate) const WAVE_MASK: i64 = 0x3fc;
/// Half of that window, the per-band stride into the noise wave (`:75`).
pub(crate) const WAVE_BAND_STRIDE: i64 = 128;

/// `geometry[j]:geometry[j + 1]` as the frozen pair, both sides subscripted the
/// way the reference subscripts them.
///
/// Deliberately *not* the allocation layer's helper of the same shape: that one
/// keeps `end >= start`, while `fixed_vlc_cost` (`native_post_budget.py:48`)
/// shifts the raw difference and `quantize_channels` (`:52`) lets an inverted
/// span collapse to the empty slice Python would produce.
pub(crate) fn geometry_span(geometry: &[usize], unit: usize) -> EncoderResult<(usize, usize)> {
    let start = *geometry.get(unit).ok_or_else(list_index)?;
    let end = *geometry.get(unit + 1).ok_or_else(list_index)?;
    Ok((start, end))
}

/// Widen a geometry boundary into the integer domain the frozen shift runs in.
pub(crate) fn wide(value: usize) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// `scaleup,scaledown,hi,lo=t['energy_scales']` (`:64`).
///
/// Python unpacks a fixed arity here, so the arity is carried in the Rust type
/// instead of being rechecked at every call.
pub(crate) fn energy_scales() -> [f64; 4] {
    POST_ENERGY_SCALES.map(f64::from)
}
