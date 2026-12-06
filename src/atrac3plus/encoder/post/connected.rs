//! Port of `native_post_connected.py`.
//!
//! This is the caller the native `278cb3` tail turns into when the budget stage
//! returns: `native_post_budget.py` exposes three seams — `post_greedy`,
//! `sf_energy_candidate` and `second_quantization` — and this module is the only
//! place that knows how to thread a settled [`ConnectedBudget`] through them.
//! Nothing here re-derives a cost; it orders the three calls, carries the two
//! wordlength/scalefactor side costs across them, and decides once whether the
//! frame still needs a second reduction.
//!
//! Four details decide fidelity:
//!
//! * the scalefactor energy pass reads the *post-reducer* spectral buffer
//!   `r['spec']`, never the `raw` keyword the frozen signature still accepts and
//!   never reads — see [`PostConnectedInput::raw`];
//! * the base cost is rebased by the *change* in wordlength side information,
//!   `s16(base_before_greedy + g['side_bits'] - side_before_greedy)`, so a
//!   scheduler that renamed wordlengths without changing their total cost leaves
//!   the base untouched;
//! * the overflow guard is `commit['used'] > budget`, which compares the
//!   16-bit-wrapped usage the scalefactor commit produced, not a raw sum;
//! * the second reduction re-seeds the cost cache from the greedy scheduler's
//!   chosen candidate indices, one 16-bit pair per unit, with Python slice
//!   assignment rather than a subscript.
//!
//! Reference: `ATRAC3plus_R179_Metadata_M1/R179_final_audit/candidate/native_post_connected.py`.

use crate::atrac3plus::encoder::alloc::{as_floats, ConnectedBudget, COST_ROW_BASE, FLAG_CELLS};
use crate::atrac3plus::encoder::error::EncoderResult;
use crate::atrac3plus::encoder::sequence::{slice_assign, subscript};
use crate::atrac3plus::encoder::writer::bits::s16;
use crate::atrac3plus::encoder::writer::sf_modes::{left_modes, sf_commit, SfCommit};

use super::coeff::UnitMap;
use super::greedy::{
    post_greedy, second_quantization, GreedyInput, PostGreedy, SecondInput, SecondQuantization,
};
use super::sf_energy::{sf_energy_candidate, SfEnergyInput};

/// The candidate pair a unit's greedy index resolves to, as the reference writes
/// it back into the cost cache (`native_post_connected.py:25`).
const INDEX_CELLS: usize = 2;

/// `shape`: the residual-template description of the accepted left scalefactors
/// (`native_post_connected.py:19-20`).
///
/// The reference only builds it when the frame has active units *and* the
/// scalefactor side information is compressed, which is exactly when the writer
/// reaches for a template instead of a literal row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShapeRecord {
    /// Literal head cells, the frozen `base`.
    pub base: i64,
    /// Selected residual template, the frozen `template`.
    pub template: i64,
    /// Per-group residuals against that template.
    pub residual: Vec<i64>,
}

/// `finish_post_budget` return value (`native_post_connected.py:29`).
#[derive(Clone, Debug, PartialEq)]
pub struct PostConnection {
    /// Quantized coefficients and fixed cost of the settled chain.
    pub post: PostGreedy,
    /// Scalefactors the energy pass proposed, before the budget gate.
    pub candidate: [Vec<i64>; 2],
    /// Scalefactors that survived the gate, with the record pair.
    pub commit: SfCommit,
    /// Residual-template description, when one was affordable.
    pub shape: Option<ShapeRecord>,
    /// Second reduction, only present when the frame was still over budget.
    pub second: Option<SecondQuantization>,
    /// Bits the scalefactor stage was allowed to spend.
    pub remaining: i64,
    /// Coefficients of the final state, the frozen `coeff`.
    pub coeff: [UnitMap; 2],
    /// Frame cost of the final state, the frozen `used`.
    pub used: i64,
    /// Thresholds of the final state, the frozen `thresholds`.
    pub thresholds: [Vec<i64>; 2],
    /// Wordlengths of the settled chain, the frozen `wl`.
    pub wl: [Vec<i64>; 2],
}

/// `finish_post_budget` keyword arguments (`native_post_connected.py:9`).
///
/// `chain` is the positional first argument.  The state the reference threads
/// through by name is the state the iterative and connected stages left behind:
/// the spectral geometry, the two side costs as they stood *before* the greedy
/// scheduler ran, and the two zero-reduction tables the second pass needs.
pub struct PostConnectedInput<'a> {
    /// Per-channel unit metrics.
    pub metrics: &'a [Vec<f64>; 2],
    /// Per-channel masking thresholds scaled into the cost domain.
    pub multipliers: &'a [Vec<f64>; 2],
    /// Per-channel cost family.
    pub families: &'a [i64; 2],
    /// Quant unit boundaries.
    pub geometry: &'a [usize],
    /// Quant units in the frame.
    pub units: usize,
    /// Units covered by the wordlength side information.
    pub active_units: usize,
    /// Rate mode selector.
    pub mode: i64,
    /// Number of scalefactor bands.
    pub band_count: i64,
    /// Per-band stereo link flags.
    pub band_link: &'a [i64],
    /// Pre-reduction spectral rows.
    ///
    /// The frozen signature accepts `raw` and its body never reads it: the
    /// energy target comes from the post-reducer buffer decoded from
    /// `chain.second.spectrum` at line 15.  The field exists so a caller can
    /// hand over exactly the argument the reference call names; nothing reads it.
    #[allow(dead_code)]
    pub raw: &'a [Vec<f64>; 2],
    /// Scale factors entering the stage.
    pub sf: &'a [Vec<i64>; 2],
    /// Per-unit stereo linking flags.
    pub linked: &'a [i64],
    /// Per-channel per-band gain exponents.
    pub gain_exponents: &'a [Vec<i64>; 2],
    /// Scale factor group count.
    pub sf_groups: usize,
    /// Whether the scalefactor side information is compressed, as an int control.
    pub compressed: i64,
    /// Bit cost of the incoming scalefactors.
    pub old_sf_cost: i64,
    /// Fixed frame overhead before the greedy scheduler ran.
    pub base_before_greedy: i64,
    /// Wordlength side cost before the greedy scheduler ran.
    pub side_before_greedy: i64,
    /// Frame capacity in bits.
    pub budget: i64,
    /// Threshold reduction ceiling.
    pub limit: i64,
    /// First quant unit the second reduction may touch.
    pub begin: usize,
    /// Zero-unit cost table.
    pub cost_table: &'a [i64],
    /// Zero-unit index table.
    pub index_table: &'a [i64],
    /// Gate carry-over switch, resolved at `native_post_budget.py:15`.
    pub history_flag: i64,
}

/// `finish_post_budget`: quantize, buy scalefactors, and re-reduce if needed.
pub fn finish_post_budget(
    chain: &ConnectedBudget,
    input: &PostConnectedInput<'_>,
) -> EncoderResult<PostConnection> {
    let greedy = &chain.greedy;
    let second = &chain.second;
    let post = post_greedy(
        chain,
        &GreedyInput {
            metrics: input.metrics,
            multipliers: input.multipliers,
            families: input.families,
            geometry: input.geometry,
            units: input.units,
            active_units: input.active_units,
            mode: input.mode,
            band_count: input.band_count,
            band_link: input.band_link,
            history_flag: input.history_flag,
        },
    )?;

    let wl = [greedy.wordlengths[0].clone(), greedy.wordlengths[1].clone()];
    let active_units = i64::try_from(input.active_units).unwrap_or(i64::MAX);
    let base = s16(input.base_before_greedy + greedy.side_bits - input.side_before_greedy);
    let remaining = input.budget - base - post.fixed;

    // Line 15: the energy target comes out of the buffer the zero-reducer wrote
    // in place, so it is the surviving spectrum and not the pre-budget input.
    let post_raw = [
        as_floats(&second.spectrum[0]),
        as_floats(&second.spectrum[1]),
    ];
    let band_levels = [post.band[0].to_vec(), post.band[1].to_vec()];
    let candidate = sf_energy_candidate(&SfEnergyInput {
        wordlengths: &wl,
        sf: input.sf,
        coeff: &post.coeff,
        raw: &post_raw,
        metrics: input.metrics,
        linked: input.linked,
        geometry: input.geometry,
        mode: input.mode,
        units: input.units,
        band_levels: &band_levels,
        band_link: input.band_link,
        gain_exponents: input.gain_exponents,
        active_units: input.active_units,
    })?;
    let commit = sf_commit(
        &[&candidate[0], &candidate[1]],
        &[&input.sf[0], &input.sf[1]],
        active_units,
        input.sf_groups,
        remaining,
        input.old_sf_cost,
        base,
        greedy.used,
        input.compressed != 0,
    )?;

    let shape = if input.active_units != 0 && input.compressed != 0 {
        let (_costs, (base, template, residual)) =
            left_modes(&commit.sf[0], active_units, input.sf_groups)?;
        Some(ShapeRecord {
            base,
            template,
            residual,
        })
    } else {
        None
    };

    let mut coeff = post.coeff.clone();
    let mut used = commit.used;
    let mut thresholds = [second.thresholds[0].clone(), second.thresholds[1].clone()];
    let mut second_pass = None;
    if used > input.budget {
        // Lines 25-26: the reduction starts from the greedy scheduler's own
        // chosen candidates, so the cache is re-seeded with the 16-bit index
        // pair of every unit before the per-channel costs are recomputed.
        let mut cache = [greedy.cache[0].clone(), greedy.cache[1].clone()];
        let mut channel_cost = [0_i64; 2];
        for (channel, cache) in cache.iter_mut().enumerate() {
            let indices = &greedy.indices[channel];
            let wordlengths = &wl[channel];
            for unit in 0..input.units {
                let index = i64::try_from(unit).unwrap_or(i64::MAX);
                let chosen = subscript(indices, index)?;
                slice_assign(
                    cache,
                    (unit * INDEX_CELLS, unit * INDEX_CELLS + INDEX_CELLS),
                    [chosen & 0xffff, chosen >> 16],
                );
            }
            // The reference `costs.append(...)`, once per channel.
            let mut total = 0_i64;
            for unit in 0..input.units {
                let index = i64::try_from(unit).unwrap_or(i64::MAX);
                if subscript(wordlengths, index)? == 0 {
                    continue;
                }
                let cell = COST_ROW_BASE as i64 + 8 * index + subscript(cache, 2 * index)?;
                total += subscript(cache, cell)? & 0xffff;
            }
            channel_cost[channel] = s16(total);
        }
        let flags = [vec![0_i64; FLAG_CELLS], vec![0_i64; FLAG_CELLS]];
        let pass = second_quantization(&SecondInput {
            wl: &wl,
            th: &thresholds,
            mul: input.multipliers,
            fam: input.families,
            spectrum_words: &second.spectrum,
            cache: &cache,
            flags: &flags,
            used,
            base: commit.base,
            channel_cost: &channel_cost,
            budget: input.budget,
            limit: input.limit,
            begin: input.begin,
            units: input.units,
            geometry: input.geometry,
            linked: input.linked,
            cost_table: input.cost_table,
            index_table: input.index_table,
        })?;
        coeff = pass.coeff.clone();
        used = pass.used;
        thresholds = [
            pass.second.thresholds[0].clone(),
            pass.second.thresholds[1].clone(),
        ];
        second_pass = Some(pass);
    }

    Ok(PostConnection {
        post,
        candidate,
        commit,
        shape,
        second: second_pass,
        remaining,
        coeff,
        used,
        thresholds,
        wl,
    })
}
