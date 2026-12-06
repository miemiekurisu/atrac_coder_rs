//! Port of `native_budget_connected.py`.
//!
//! Native R40 connected stereo budget stage: it starts from the final
//! wordlength/threshold state the `0x279ab0` iterative stage produced, runs the
//! two budget reducers as one pass, prepares the greedy-stereo candidate
//! indices, and finally charges the greedy wordlength scheduler.  No native
//! intermediate state, pointers, or return values are used.
//!
//! The reference keeps the normalized spectrum as raw float words so the bit
//! patterns survive both reduction passes untouched, and repacks them into
//! binary32 values only where a cost estimator needs numbers.  This port keeps
//! that contract: [`ConnectedInput::spectrum_words`] is words in, words out, and
//! the two float views are materialised at the same lines as the reference.

use crate::atrac3plus::encoder::error::EncoderResult;
use crate::atrac3plus::encoder::writer::bits::s16;

use super::pipeline::as_floats;
use super::{
    allocate_from_state, initial_cost, prepare_greedy_stereo, reduce_pipeline, wordlength_cost,
    Allocation, Cache, ThresholdPass, ZeroPass, FLAG_CELLS,
};
const FLAG_CELLS_USED: usize = FLAG_CELLS;

/// `connected_budget` return value `initial` sub-dictionary (lines 42-43).
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectedInitial {
    /// Per-channel cost caches seeded by `initial_cost`.
    pub cache: [Cache; 2],
    /// Dirty flags, all cells zero: nothing has been re-encoded yet.
    pub flags: [Vec<i64>; 2],
    /// Frame cost as `s16(base + sum(channel_cost))`.
    pub used: i64,
    /// Per-channel frame cost.
    pub channel_cost: [i64; 2],
    /// Wordlength side-information cost.
    pub side_bits: i64,
}

/// `connected_budget` return value (lines 42-45).
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectedBudget {
    /// State before any reduction.
    pub initial: ConnectedInitial,
    /// Threshold ladder, the reference's `first`.
    pub first: ThresholdPass,
    /// Whole-unit drops, the reference's `second`.
    pub second: ZeroPass,
    /// Greedy-stereo chosen candidate indices.
    pub indices: [Vec<i64>; 2],
    /// Frame cost the greedy scheduler starts from.
    pub greedy_used: i64,
    /// Greedy scheduler result.
    pub greedy: Allocation,
}

/// `connected_budget` keyword arguments (lines 13-16).
pub struct ConnectedInput<'a> {
    /// Wordlengths from the iterative stage.
    pub wl: &'a [Vec<i64>; 2],
    /// Per-channel thresholds from the iterative stage.
    pub th: &'a [Vec<i64>; 2],
    /// Per-channel masking thresholds scaled into the cost domain.
    pub mul: &'a [Vec<f64>; 2],
    /// Per-channel cost family.
    pub fam: &'a [i64; 2],
    /// Normalized spectrum as raw binary32 words.
    pub spectrum_words: &'a [Vec<u32>; 2],
    /// Fixed frame overhead in bits.
    pub base: i64,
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
    /// Zero-unit cost table, `cost_index.bin` words 0..15.
    pub cost_table: &'a [i64],
    /// Zero-unit index table, `cost_index.bin` words 15..30.
    pub index_table: &'a [i64],
    /// Per-unit joint-stereo flags feeding the greedy index override.
    pub side_flags: &'a [i64],
    /// Scalefactor rows for the greedy scheduler.
    pub sf: &'a [Vec<f64>; 2],
    /// Per-channel metric averages for the greedy scheduler.
    pub metrics: &'a [Vec<f64>; 2],
    /// Legacy alias of `history_flag`, resolved at line 19.
    pub direct: bool,
    /// Per-channel wordlength ceilings.
    pub limits: &'a [i64; 2],
    /// Bits the greedy scheduler keeps unused.
    pub reserve: i64,
    /// Units covered by the wordlength side information.
    pub side_units: usize,
    /// Whether the wordlength side information is differentially coded.
    pub side_enabled: bool,
    /// The native `+0x1dc` history gate.
    pub history_flag: bool,
}

/// Python `[:n]` on a wordlength row: the end index clamps to the row length.
fn head<'a>(row: &'a [i64], count: usize) -> &'a [i64] {
    &row[..count.min(row.len())]
}

/// `connected_budget` (lines 13-45): reduce the frame from the iterative state,
/// then charge the greedy wordlength scheduler.
pub fn connected_budget(input: &ConnectedInput<'_>) -> EncoderResult<ConnectedBudget> {
    // if len(wl) != 2: raise NotImplementedError('stereo path only')
    // The two-channel domain that guard protects is type-level here, exactly as
    // in the threshold and zero reducers.
    // history_flag = history_flag or direct
    let history_flag = input.history_flag || input.direct;
    // spec = [struct.unpack('<%df' % len(x), struct.pack('<%dI' % len(x), *x)) for x in spectrum_words]
    let spec = [
        as_floats(&input.spectrum_words[0]),
        as_floats(&input.spectrum_words[1]),
    ];
    // init = [initial_cost(spec[k], wl[k], th[k], mul[k], fam[k], units, [0]*320, geometry) for k in range(2)]
    // channel_cost = [x[0] for x in init]; cache = [list(x[1]) for x in init]
    let mut channel_cost = [0i64; 2];
    let mut cache = [Cache::new(), Cache::new()];
    for channel in 0..2 {
        let zeroed = vec![0i64; super::CACHE_CELLS];
        let (cost, next, _) = initial_cost(
            &spec[channel],
            &input.wl[channel],
            &input.th[channel],
            &input.mul[channel],
            input.fam[channel],
            input.units,
            &zeroed,
            input.geometry,
        )?;
        channel_cost[channel] = cost;
        cache[channel] = next;
    }
    // flags = [[0]*32 for _ in range(2)]
    let flags = [vec![0i64; FLAG_CELLS_USED], vec![0i64; FLAG_CELLS_USED]];
    // used = s16(base + sum(channel_cost))
    let used = s16(input.base + channel_cost[0] + channel_cost[1]);
    // side = wordlength_cost(wl[0][:side_units], wl[1][:side_units], side_enabled)
    let side = wordlength_cost(
        head(&input.wl[0], input.side_units),
        head(&input.wl[1], input.side_units),
        input.side_enabled,
    )?;
    // first, second = reduce_pipeline(wl=wl, th=th, ..., index_table=index_table)
    let reduced = reduce_pipeline(
        input.wl,
        input.th,
        input.mul,
        input.fam,
        input.spectrum_words,
        &cache,
        &flags,
        used,
        input.base,
        &channel_cost,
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
    let first = reduced.thresholds;
    let second = reduced.zeros;
    // ix, used2 = prepare_greedy_stereo(wl, second['cache'], side_flags, units, base, second['channel_cost'])
    let greedy_state = prepare_greedy_stereo(
        input.wl,
        &second.cache,
        input.side_flags,
        input.units,
        input.base,
        &second.channel_cost,
    )?;
    // spec2 = [struct.unpack('<%df' % len(x), struct.pack('<%dI' % len(x), *x)) for x in second['spec']]
    let spec2 = [
        as_floats(&second.spectrum[0]),
        as_floats(&second.spectrum[1]),
    ];
    // greedy = allocate_from_state(sf, metrics, 0, [list(x[:max(units, side_units)]) for x in wl],
    //     second['th'], limits, used2, budget, reserve, side, side_units, side_enabled, fam, mul,
    //     spec2, second['cache'], [x[:units] for x in ix], geometry, history_flag=history_flag)
    let reach = input.units.max(input.side_units);
    let wl = [
        head(&input.wl[0], reach).to_vec(),
        head(&input.wl[1], reach).to_vec(),
    ];
    let indices = [
        head(&greedy_state.indices[0], input.units).to_vec(),
        head(&greedy_state.indices[1], input.units).to_vec(),
    ];
    let greedy = allocate_from_state(
        input.sf,
        input.metrics,
        false,
        &wl,
        &second.thresholds,
        input.limits,
        greedy_state.used,
        input.budget,
        input.reserve,
        side,
        input.side_units,
        input.side_enabled,
        input.fam,
        input.mul,
        &spec2,
        &second.cache,
        &indices,
        input.geometry,
        history_flag,
    )?;
    // return dict(initial=dict(...), first=first, second=second, indices=ix,
    //             greedy_used=used2, greedy=greedy)
    Ok(ConnectedBudget {
        initial: ConnectedInitial {
            cache,
            flags,
            used,
            channel_cost,
            side_bits: side,
        },
        first,
        second,
        indices: greedy_state.indices,
        greedy_used: greedy_state.used,
        greedy,
    })
}
