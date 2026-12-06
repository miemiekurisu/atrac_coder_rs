//! Port of native_gain_candidate_history.py: the history edit that follows the
//! first forward candidate scan, native 0x29a4e4..0x29a5d3.
//!
//! The frozen module states at native_gain_candidate_history.py:1-4 that the
//! inputs are explicit caller state rather than a full autonomous detector,
//! that only finite float32 fields appear, and that the threshold stays the
//! original image bytes.  The threshold therefore comes from the byte arena.
//!
//! Python semantics reproduced exactly:
//!
//! * the two body tests stay independent `if` statements, so an append made by
//!   the first one is visible to `len(lev) in (1, 2)` in the second
//!   (native_gain_candidate_history.py:12-16);
//! * `not lev` is an emptiness test on the *local copy*, which starts as
//!   `list(levels)` before either test runs;
//! * `pos[0] = p0` only runs when the level list has exactly one entry, i.e.
//!   the second branch alone, or the first branch appending onto an empty list.

use std::sync::OnceLock;

use super::constants;
use crate::atrac3plus::encoder::tables;

/// `LIMIT`, native_gain_candidate_history.py:7: `struct.unpack("<f",
/// gain_history_limit.bin)`, the band zero metric ceiling.
pub fn history_limit() -> f64 {
    static CACHE: OnceLock<f64> = OnceLock::new();
    *CACHE.get_or_init(|| {
        let raw = tables::blob(tables::GAIN_HISTORY_LIMIT_BIN);
        f64::from(constants::float_at(raw, 0))
    })
}

/// The eight `history` fields that `edit_forward` unpacks at
/// native_gain_candidate_history.py:9, in positional order.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BaseHistory {
    /// `flag`, compared against `1.0`.
    pub flag: f64,
    /// `metric`, compared against [`limit`].
    pub metric: f64,
    /// `n`, the stored candidate count.
    pub count: i64,
    /// `events`.
    pub events: i64,
    /// `p0`, the first stored position.
    pub p0: i64,
    /// `p1`, the second stored position.
    pub p1: i64,
    /// `peak`.
    pub peak: f64,
    /// `ref`, the reference peak.
    pub reference: f64,
}

/// `edit_forward`, native_gain_candidate_history.py:8-17.
///
/// Returns the edited `(positions, levels)`; the caller state itself is never
/// mutated, matching the `tuple(pos), tuple(lev)` tail.
pub fn edit_forward(
    band: i64,
    positions: &[i64],
    levels: &[i64],
    budget: i64,
    used_a: i64,
    used_b: i64,
    history: &BaseHistory,
) -> (Vec<i64>, Vec<i64>) {
    let mut positions = positions.to_vec();
    let mut levels = levels.to_vec();
    if band == 0 && history.flag == 1.0 && history.metric <= history_limit() {
        if history.count > 0
            && history.events >= 2
            && history.p0 < history.p1
            && used_a < budget
            && history.peak > history.reference
            && levels.is_empty()
        {
            positions.push(history.p0);
            levels.push(1);
        }
        if matches!(levels.len(), 1 | 2)
            && history.peak > history.reference
            && used_b < budget
            && levels.iter().sum::<i64>() <= 2
            && history.events >= 4
        {
            levels[0] += 1;
            if levels.len() == 1 {
                positions[0] = history.p0;
            }
        }
    }
    (positions, levels)
}
