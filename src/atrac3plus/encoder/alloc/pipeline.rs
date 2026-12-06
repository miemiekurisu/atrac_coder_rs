//! Port of `native_budget_pipeline.py`.
//!
//! The connected `0x27a0e0` -> `0x27a360` pair the native frame compressor runs
//! as a single reduction, plus the greedy-stereo index preparation the caller at
//! `0x27886c..0x278946` performs before it charges side information.
//!
//! The reference keeps the normalized spectrum as raw float words so the bit
//! patterns survive both passes untouched.  [`reduce_pipeline`] keeps that
//! contract: it takes and returns `f32` bit words and only materialises binary64
//! values where the reference repacks them for the threshold pass.  The
//! `zero_budget` override exists for diagnostic calls only, exactly as the
//! reference docstring says.

use crate::atrac3plus::encoder::error::EncoderResult;
use crate::atrac3plus::encoder::writer::bits::s16;

use super::{
    int_assign, int_at, reduce_thresholds, reduce_zero, Cache, ThresholdPass, ZeroPass, MAX_UNITS,
};

/// Mask that keeps one cache cell in its 16-bit field.
const SHORT_MASK: i64 = 65_535;
/// Cache cells the chosen-index dword occupies.
const INDEX_STRIDE: usize = 2;
/// Shift of the high half of a chosen-index dword.
const INDEX_HIGH_SHIFT: u32 = 16;

/// `reduce_pipeline` return value: both reduction passes, in run order.
#[derive(Clone, Debug, PartialEq)]
pub struct ReducePass {
    /// Threshold ladder, `0x27a0e0`.
    pub thresholds: ThresholdPass,
    /// Whole-unit drops, `0x27a360`.
    pub zeros: ZeroPass,
}

/// The chosen candidate indices and frame cost the greedy compressor starts from.
#[derive(Clone, Debug, PartialEq)]
pub struct GreedyStereo {
    /// Per-channel chosen candidate indices, one dword per quant unit slot.
    pub indices: [Vec<i64>; 2],
    /// Frame cost recomputed from `base` and the channel costs.
    pub used: i64,
}

/// `struct.unpack('<Nf', struct.pack('<NI', *words))`: reinterpret the words as
/// binary32 values without changing a bit.
pub(crate) fn as_floats(words: &[u32]) -> Vec<f64> {
    words
        .iter()
        .map(|&word| f64::from(f32::from_bits(word)))
        .collect()
}

/// `reduce_pipeline`: run the threshold ladder and then the zero-unit reduction.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn reduce_pipeline(
    wordlengths: &[Vec<i64>; 2],
    thresholds: &[Vec<i64>; 2],
    multipliers: &[Vec<f64>; 2],
    families: &[i64; 2],
    spectrum_words: &[Vec<u32>; 2],
    cache: &[Cache; 2],
    flags: &[Vec<i64>; 2],
    used: i64,
    base: i64,
    channel_cost: &[i64; 2],
    budget: i64,
    limit: i64,
    begin: usize,
    units: usize,
    geometry: &[usize],
    linked: &[i64],
    cost_table: &[i64],
    index_table: &[i64],
    zero_budget: Option<i64>,
) -> EncoderResult<ReducePass> {
    // first=reduce_thresholds(wl,th,mul,fam,[floats(x) for x in spectrum_words],...)
    let spectrum = [as_floats(&spectrum_words[0]), as_floats(&spectrum_words[1])];
    let thresholds = reduce_thresholds(
        wordlengths,
        thresholds,
        multipliers,
        families,
        &spectrum,
        cache,
        flags,
        used,
        base,
        channel_cost,
        budget,
        limit,
        begin,
        units,
        geometry,
    )?;
    // second=reduce_zero(wl,first['th'],spectrum_words,first['cache'],first['flags'],
    //                    first['used'],base,first['channel_cost'],
    //                    budget if zero_budget is None else zero_budget,...)
    let zeros = reduce_zero(
        wordlengths,
        &thresholds.thresholds,
        spectrum_words,
        &thresholds.cache,
        &thresholds.flags,
        thresholds.used,
        base,
        &thresholds.channel_cost,
        zero_budget.unwrap_or(budget),
        units,
        linked,
        families,
        geometry,
        cost_table,
        index_table,
    )?;
    Ok(ReducePass { thresholds, zeros })
}

/// `prepare_greedy_stereo`: copy the cached candidate indices out of the short
/// pairs, apply the stereo overrides, and recompute the frame total.
pub fn prepare_greedy_stereo(
    wordlengths: &[Vec<i64>; 2],
    cache: &[Cache; 2],
    side_flags: &[i64],
    units: usize,
    base: i64,
    channel_cost: &[i64; 2],
) -> EncoderResult<GreedyStereo> {
    // idx=[[c[2*j] & 65535 | ((c[2*j+1]&65535)<<16) for j in range(32)] for c in cache]
    let decode = |cells: &Cache| -> EncoderResult<Vec<i64>> {
        let mut row = Vec::with_capacity(MAX_UNITS);
        for unit in 0..MAX_UNITS {
            let low = int_at(cells, INDEX_STRIDE * unit, "cached index")?;
            let high = int_at(cells, INDEX_STRIDE * unit + 1, "cached index")?;
            row.push((low & SHORT_MASK) | ((high & SHORT_MASK) << INDEX_HIGH_SHIFT));
        }
        Ok(row)
    };
    let mut indices = [decode(&cache[0])?, decode(&cache[1])?];
    // for j in range(units):
    for unit in 0..units {
        let slot = i64::try_from(unit).unwrap_or(i64::MAX);
        // if side_flags[j]!=0:idx[1][j]=1
        if int_at(side_flags, unit, "side flag")? != 0 {
            int_assign(&mut indices[1], slot, 1, "candidate index")?;
        }
        // if wl[0][j]==0 and wl[1][j]==0:idx[0][j]=idx[1][j]=0
        if int_at(&wordlengths[0], unit, "wordlength")? == 0
            && int_at(&wordlengths[1], unit, "wordlength")? == 0
        {
            int_assign(&mut indices[0], slot, 0, "candidate index")?;
            int_assign(&mut indices[1], slot, 0, "candidate index")?;
        }
    }
    // return idx,s16(base+sum(channel_cost))
    Ok(GreedyStereo {
        indices,
        used: s16(base + channel_cost[0] + channel_cost[1]),
    })
}
