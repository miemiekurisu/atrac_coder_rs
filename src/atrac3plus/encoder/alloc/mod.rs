//! ATRAC3plus encoder bit-allocation layer.
//!
//! This subtree owns the native cost-model half of the encoder: the spectral
//! quantizer, the four-candidate VLC cost estimator, the wordlength side
//! information cost, the QU priority order, the initial score/threshold seeds,
//! and the three budget reducers that trade spectral resolution against the
//! frame capacity.  It is the Rust home of the `native_cost.py` /
//! `native_initial.py` / `native_budget_*.py` family described in
//! `docs/atrac3plus_encoder_plan.md`.
//!
//! Every public routine here is a direct port of one reference function and its
//! module header names the reference file.  Nothing in this layer reads a file:
//! the constants the reference loads from `.bin`/`.json` are baked in
//! [`super::tables`] and reached through the accessors there.
//!
//! # Float model
//!
//! The reference keeps intermediates in Python floats (binary64) and rounds to
//! binary32 only where the native code stores an `f32`, written as `f32(x)`.
//! [`round32`] reproduces exactly that rounding and is used at the same
//! boundaries as the reference.

mod connected;
mod cost;
mod initial;
mod iterative;
mod pipeline;
mod priority;
mod quantizer;
mod schedule;
mod score;
mod threshold;
mod wl_cost;
mod zero;

pub use connected::{connected_budget, ConnectedBudget, ConnectedInitial, ConnectedInput};
pub use cost::{candidate_cost, estimate, estimate_channel, select, CostEstimate, COST_CANDIDATES};
pub use initial::{
    incremental_cost, initial_cost, initial_threshold, wordlength_from_score, InitialThreshold,
};
pub use iterative::{
    history_constants, history_scores, initialize_iterative, iterate, iterative_tables,
    InitialSnapshot, InitializeInput, IterateInput, Iteration, Iterative,
};
pub(crate) use pipeline::as_floats;
pub use pipeline::{prepare_greedy_stereo, reduce_pipeline, GreedyStereo, ReducePass};
pub use priority::{priorities, sort_priority, PriorityOrder};
pub use quantizer::quantize_unit;
pub use schedule::{allocate_from_state, Allocation, Attempt};
pub use score::initial_score;
pub use threshold::{reduce_thresholds, ThresholdPass, ThresholdStep};
pub use wl_cost::{lengths, wordlength_cost};
pub use zero::{reduce_zero, zero_cost, ZeroPass, ZeroStep};

use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::error::{index_owned, EncoderResult};
use crate::atrac3plus::encoder::sequence::{assign_with, subscript_with};

/// Round-to-nearest-even binary32 rounding of a binary64 value.
///
/// Python's `f32(x)` repacks the value through `struct.pack('<f', x)`, which
/// yields a binary64 that holds a binary32 exactly.  Computing in `f64` and
/// applying this helper at the same points as the reference reproduces the
/// native rounding.
///
/// # Total, and where the frozen leaf is not
///
/// `struct.pack` is a *partial* function: it raises `OverflowError` when a
/// finite argument rounds onto an infinity, while an infinite or NaN argument
/// packs fine.  [`super::narrow::pack_f32`] (and [`super::narrow::round_f32`],
/// the same narrowing widened back out) is the faithful version and every
/// `f32(...)` site whose operand depends on the input goes through it, so the
/// raise is reproduced wherever the reference can raise.  `tests/plus_alloc.rs`
/// row 133 is exactly such a site: the squaring in
/// [`iterative::history_scores`] gets `(2**80)**2` from the golden and the
/// frozen `f32(x*x)` raises there, which the total cast would have turned into
/// a silent infinity.
///
/// What stays on this helper is only the `f32(...)` sites whose operand is a
/// compile time literal -- `f32(.95)` and `f32(.9)` -- where an overflow is not
/// arithmetically possible, so the raise edge does not exist to thread.
/// `tests/plus_encoder_tables.rs` pins the literal values independently.
#[inline(always)]
pub(crate) fn round32(value: f64) -> f64 {
    f64::from(f32r(value))
}

/// Read one little-endian binary32 from a baked blob as a binary64 value.
///
/// The blobs this layer uses are fixed-size and fully validated by
/// `tests/plus_encoder_tables.rs`, so `index` is in range by construction.
pub(crate) fn f32_at(raw: &[u8], index: usize) -> f64 {
    let at = index * 4;
    f64::from(f32::from_le_bytes([
        raw[at],
        raw[at + 1],
        raw[at + 2],
        raw[at + 3],
    ]))
}

/// Read one little-endian binary32 array element, as `struct.unpack_from`.
pub(crate) fn u32_at(raw: &[u8], index: usize) -> u32 {
    let at = index * 4;
    u32::from_le_bytes([raw[at], raw[at + 1], raw[at + 2], raw[at + 3]])
}

/// The native per-channel cost cache: 320 signed shorts.
///
/// `native_cost.estimate_channel` documents the layout this layer depends on:
/// the first 64 cells hold 32 chosen-index dwords as short pairs, and the next
/// 256 cells hold the four candidate costs for each of the 32 quant units.
pub type Cache = Vec<i64>;

/// Number of cells in [`Cache`].
pub const CACHE_CELLS: usize = 320;
/// First cell of the candidate-cost row for quant unit `i`, scaled by 8.
pub const COST_ROW_BASE: usize = 64;
/// Widest quantizer geometry the reference validates.
pub const MAX_UNITS: usize = 32;
/// Quant units the reference sizes its per-channel lists with.
pub const FLAG_CELLS: usize = 32;

/// Index one cell of a native integer list, reporting the reference `IndexError`.
pub(crate) fn int_at(values: &[i64], index: usize, what: &str) -> EncoderResult<i64> {
    values
        .get(index)
        .copied()
        .ok_or_else(|| index_owned(format!("{what} index {index} out of range")))
}

/// Python subscript semantics on a native integer list: a negative index counts
/// from the end, anything else outside the list is an `IndexError`.
pub(crate) fn int_subscript(values: &[i64], index: i64, what: &str) -> EncoderResult<i64> {
    subscript_with(values, index, || {
        index_owned(format!("{what} index {index} out of range"))
    })
}

/// `geometry[i]:geometry[i + 1]` as a start/end pair.
pub(crate) fn unit_span(geometry: &[usize], unit: usize) -> EncoderResult<(usize, usize)> {
    let start = *geometry
        .get(unit)
        .ok_or_else(|| index_owned(format!("unit geometry index {unit} out of range")))?;
    let end = *geometry
        .get(unit + 1)
        .ok_or_else(|| index_owned(format!("unit geometry index {} out of range", unit + 1)))?;
    Ok((start, end.max(start)))
}

/// Python list subscript on the left of an assignment: negatives wrap, anything
/// else must already be inside the list.
pub(crate) fn int_assign(
    values: &mut Vec<i64>,
    index: i64,
    value: i64,
    what: &str,
) -> EncoderResult<()> {
    assign_with(values, index, value, || {
        index_owned(format!("{what} assignment index {index} out of range"))
    })
}

/// Python slice semantics, shared with the post-budget stage.
pub(crate) use crate::atrac3plus::encoder::sequence::{clipped, clipped_mut};
