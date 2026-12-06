//! Port of `native_post_budget.py:97` `post_greedy` and `:104` `second_quantization`.
//!
//! These two are the thin outer seams of the post-budget stage: they take a
//! budget chain that has already been reduced, project the surviving binary32
//! spectrum back into floats, and hand the same three questions to the helpers
//! in this package.
//!
//! * [`post_greedy`] answers "what does the connected allocation look like once
//!   it is actually quantized" — per-band gates, per-unit coefficients, and the
//!   fixed VLC charge the frame pays regardless of scalefactors.
//! * [`second_quantization`] answers the same question one pass later, after the
//!   scalefactor stage has rebuilt the entry state, by re-running the reduction
//!   pipeline instead of reusing a chain.
//!
//! Both spell the spectrum projection as
//! `struct.unpack('<2048f', struct.pack('<2048I', *x))`.  That literal arity is a
//! documentation artefact of the reference, not a runtime check: the frozen
//! expression packs whatever length `x` has, exactly like
//! [`crate::atrac3plus::encoder::alloc`]'s already-shipped
//! [`as_floats`], so the port reuses that helper instead of adding a guard the
//! reference does not have.
//!
//! Neither function reads a table file.  `tables=None` in the frozen signature
//! falls back to `load_post_tables` (`:93`), whose eighteen JSON fields are
//! baked as statics in [`crate::atrac3plus::encoder::tables`].

use crate::atrac3plus::encoder::alloc::{
    as_floats, reduce_pipeline, Cache, ConnectedBudget, ReducePass, ThresholdPass, ZeroPass,
};
use crate::atrac3plus::encoder::error::EncoderResult;
use crate::atrac3plus::encoder::tables::POST_COST;
use crate::atrac3plus::encoder::writer::bits::s16;

use super::coeff::{quantize_channels, UnitMap};
use super::cost::fixed_vlc_cost;
use super::tables::GROUPS;
use super::threshold::{band_thresholds, BandInput};

/// `post_greedy` return value (line 101).
#[derive(Clone, Debug, PartialEq)]
pub struct PostGreedy {
    /// Per-band gate rows, the reference's `band`.
    pub band: [[i64; GROUPS]; 2],
    /// Per-channel quantized coefficients for the surviving units.
    pub coeff: [UnitMap; 2],
    /// Fixed VLC charge of the nonzero wordlengths, in bits.
    pub fixed: i64,
}

/// `post_greedy` keyword arguments (line 97).
///
/// `tables` is absent by design: the reference default resolves to
/// `load_post_tables`, which this port bakes.
pub struct GreedyInput<'a> {
    /// Per-channel band metrics.
    pub metrics: &'a [Vec<f64>; 2],
    /// Per-channel masking thresholds scaled into the cost domain.
    pub multipliers: &'a [Vec<f64>; 2],
    /// Per-channel cost family.
    pub families: &'a [i64; 2],
    /// Quant unit boundaries.
    pub geometry: &'a [usize],
    /// Quant units in the frame, used for coefficients and fixed cost.
    pub units: usize,
    /// Units covered by the wordlength side information, used for the gates.
    pub active_units: usize,
    /// Rate mode selector.
    pub mode: i64,
    /// Number of scalefactor bands.
    pub band_count: i64,
    /// Per-band stereo link flags.
    pub band_link: &'a [i64],
    /// Gate carry-over switch, resolved at `native_post_budget.py:15`.
    pub history_flag: i64,
}

/// `post_greedy`: quantize and cost a connected budget chain.
///
/// The two unit counts are not interchangeable and the frozen call keeps them
/// apart: `band_thresholds` receives `active_units` while `quantize_channels`
/// and `fixed_vlc_cost` receive `units`.
pub fn post_greedy(chain: &ConnectedBudget, input: &GreedyInput<'_>) -> EncoderResult<PostGreedy> {
    let greedy = &chain.greedy;
    let second = &chain.second;
    let spectrum = [
        as_floats(&second.spectrum[0]),
        as_floats(&second.spectrum[1]),
    ];
    Ok(PostGreedy {
        band: band_thresholds(&BandInput {
            wordlengths: &greedy.wordlengths,
            indices: &greedy.indices,
            metrics: input.metrics,
            thresholds: &second.thresholds,
            units: input.active_units,
            mode: input.mode,
            band_count: input.band_count,
            band_link: input.band_link,
            direct: false,
            history_flag: input.history_flag,
        })?,
        coeff: quantize_channels(
            &greedy.wordlengths,
            &second.thresholds,
            input.multipliers,
            &spectrum,
            input.geometry,
            input.units,
        )?,
        fixed: fixed_vlc_cost(
            &greedy.wordlengths,
            input.families,
            input.geometry,
            &POST_COST,
            input.units,
        )?,
    })
}

/// `second_quantization` keyword arguments (line 104).
///
/// The frozen function forwards `**kwargs` straight into
/// `native_budget_pipeline.py:6` `reduce_pipeline`, so these fields are exactly
/// that function's keyword parameters minus `zero_budget`, which the frozen call
/// never passes and which therefore stays `None` here.
pub struct SecondInput<'a> {
    /// Wordlengths to reduce.
    pub wl: &'a [Vec<i64>; 2],
    /// Per-channel thresholds to reduce.
    pub th: &'a [Vec<i64>; 2],
    /// Per-channel masking thresholds scaled into the cost domain.
    pub mul: &'a [Vec<f64>; 2],
    /// Per-channel cost family.
    pub fam: &'a [i64; 2],
    /// Surviving spectrum as raw binary32 words.
    pub spectrum_words: &'a [Vec<u32>; 2],
    /// Per-channel cost cache.
    pub cache: &'a [Cache; 2],
    /// Per-channel reduction flags.
    pub flags: &'a [Vec<i64>; 2],
    /// Frame cost the reduction starts from.
    pub used: i64,
    /// Fixed frame overhead in bits.
    pub base: i64,
    /// Per-channel cost before the reduction.
    pub channel_cost: &'a [i64; 2],
    /// Frame capacity in bits.
    pub budget: i64,
    /// Threshold reduction ceiling.
    pub limit: i64,
    /// First quant unit the reduction may touch.
    pub begin: usize,
    /// Quant units in the frame.
    pub units: usize,
    /// Quant unit boundaries.
    pub geometry: &'a [usize],
    /// Per-unit stereo linking flags.
    pub linked: &'a [i64],
    /// Zero-unit cost table.
    pub cost_table: &'a [i64],
    /// Zero-unit index table.
    pub index_table: &'a [i64],
}

/// `second_quantization` return value (line 111).
#[derive(Clone, Debug, PartialEq)]
pub struct SecondQuantization {
    /// Threshold ladder, the reference's `first`.
    pub first: ThresholdPass,
    /// Whole-unit drops, the reference's `second`.
    pub second: ZeroPass,
    /// Per-channel quantized coefficients for the surviving units.
    pub coeff: [UnitMap; 2],
    /// Frame cost after the second pass, wrapped to a signed 16 bit word.
    pub used: i64,
}

/// `second_quantization`: re-reduce a scalefactor-stage state and quantize it.
pub fn second_quantization(input: &SecondInput<'_>) -> EncoderResult<SecondQuantization> {
    let ReducePass { thresholds, zeros } = reduce_pipeline(
        input.wl,
        input.th,
        input.mul,
        input.fam,
        input.spectrum_words,
        input.cache,
        input.flags,
        input.used,
        input.base,
        input.channel_cost,
        input.budget,
        input.limit,
        input.begin,
        input.units,
        input.geometry,
        input.linked,
        input.cost_table,
        input.index_table,
        None,
    )?;
    let spectrum = [as_floats(&zeros.spectrum[0]), as_floats(&zeros.spectrum[1])];
    let coeff = quantize_channels(
        input.wl,
        &zeros.thresholds,
        input.mul,
        &spectrum,
        input.geometry,
        input.units,
    )?;
    // sum(second['channel_cost']): the second pass reports its own per-channel
    // cost, so the frozen expression reads the pass, not the caller's entry cost.
    let used = s16(input.base + zeros.channel_cost[0] + zeros.channel_cost[1]);
    Ok(SecondQuantization {
        first: thresholds,
        second: zeros,
        coeff,
        used,
    })
}
