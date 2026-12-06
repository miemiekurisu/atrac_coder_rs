//! Port of `native_zero_reduce.py`.
//!
//! Native `0x27a360` / `0x27a5a0`: when the frame is still over budget after the
//! threshold ladder, drop whole quant units, highest band first, and pay only the
//! group-presence bits the zeroed unit still costs.  The reference keeps the
//! spectrum as raw float words so the bit patterns survive the reduction
//! untouched, and this port keeps that: [`ZeroPass::spectrum`] holds `f32` bit
//! words, exactly the `spectrum_words` the caller passes in.
//!
//! The two fifteen-entry rows the caller extracts from `cost_index.bin` are
//! passed in as `cost_table` and `index_table`; nothing here reads a file.

use crate::atrac3plus::encoder::error::{assertion_owned, index_owned, EncoderResult};
use crate::atrac3plus::encoder::writer::bits::s16;

use super::{
    clipped_mut, int_assign, int_at, int_subscript, unit_span, Cache, COST_ROW_BASE, MAX_UNITS,
};

/// Wordlengths per family in the cost table slot, `i=7*family+wl`.
const FAMILY_STRIDE: i64 = 7;
/// Cache cells per quant unit candidate row.
const ROW_STRIDE: usize = 8;
/// Cache cells the chosen-index dword occupies.
const INDEX_STRIDE: usize = 2;
/// Shift that turns a spectral length into sixteen-sample blocks, `length>>4`.
const BLOCK_SHIFT: u32 = 4;
/// Threshold value a dropped unit reports.
const DROPPED_THRESHOLD: i64 = 15;
/// Linkage flag value that zeroes both channels together.
const LINKED: i64 = 1;
/// Mask that keeps one cache cell in its 16-bit field.
const SHORT_MASK: i64 = 65_535;
/// Shift of the high half of a chosen-index dword.
const INDEX_HIGH_SHIFT: u32 = 16;

/// `zero_cost`: bits saved by dropping one quant unit, updating the cache.
///
/// The reference reads the previously cached cost through the previously cached
/// candidate index *before* it rewrites either, so the delta is measured against
/// the state the unit actually had.  That ordering is reproduced literally.
pub fn zero_cost(
    cache: &mut Cache,
    unit: usize,
    wordlength: i64,
    family: i64,
    length: usize,
    cost_table: &[i64],
    index_table: &[i64],
) -> EncoderResult<i64> {
    // i=7*family+wl
    let slot = usize::try_from(FAMILY_STRIDE * family + wordlength)
        .map_err(|_| index_owned("cost table slot out of range".to_string()))?;
    // idx=index_table[i]
    let chosen = int_at(index_table, slot, "index table")?;
    // bits=(length>>4)*cost_table[i]
    let bits = i64::try_from(length >> BLOCK_SHIFT)
        .map_err(|_| index_owned("unit length out of range".to_string()))?
        * int_at(cost_table, slot, "cost table")?;
    // old=cache[64+8*unit+cache[2*unit]]
    let row = COST_ROW_BASE + ROW_STRIDE * unit;
    let previous = int_at(cache, INDEX_STRIDE * unit, "cached index")?;
    let old = int_subscript(
        cache,
        i64::try_from(row).unwrap_or(i64::MAX) + previous,
        "cached cost",
    )?;
    // cache[2*unit:2*unit+2]=[idx&65535,idx>>16]
    let low = INDEX_STRIDE * unit;
    int_assign(cache, low as i64, chosen & SHORT_MASK, "cache")?;
    int_assign(cache, (low + 1) as i64, chosen >> INDEX_HIGH_SHIFT, "cache")?;
    // cache[64+8*unit+idx]=s16(bits)
    int_assign(
        cache,
        i64::try_from(row).unwrap_or(i64::MAX) + chosen,
        s16(bits),
        "cached cost",
    )?;
    // return old-bits
    Ok(old - bits)
}

/// One unit drop, with the cache and spectrum state it produced.
#[derive(Clone, Debug, PartialEq)]
pub struct ZeroStep {
    /// Channel the drop was charged to.
    pub channel: usize,
    /// Quant unit that was dropped.
    pub unit: usize,
    /// Bits the drop saved.
    pub delta: i64,
    /// Cache of the charged channel after the drop.
    pub cache: Cache,
    /// Both channels' raw spectrum words after the drop.
    pub spectrum: [Vec<u32>; 2],
}

/// `reduce_zero` return value.
#[derive(Clone, Debug, PartialEq)]
pub struct ZeroPass {
    /// Threshold arrays, with every dropped unit pinned at the ceiling.
    pub thresholds: [Vec<i64>; 2],
    /// Both channels' raw spectrum words, zeroed where a unit was dropped.
    pub spectrum: [Vec<u32>; 2],
    /// Per-channel cost caches.
    pub cache: [Cache; 2],
    /// Per-channel dirty flags, set for every dropped unit.
    pub flags: [Vec<i64>; 2],
    /// Frame cost as last recomputed from `base` and the channel costs.
    pub used: i64,
    /// Per-channel frame cost.
    pub channel_cost: [i64; 2],
    /// One entry per dropped unit, in drop order.
    pub steps: Vec<ZeroStep>,
    /// `(unit, used)` at the top of every descending scan, for auditing.
    pub checks: Vec<(usize, i64)>,
}

/// `reduce_zero`: drop whole quant units, descending, until the frame fits.
///
/// A unit whose two channels are linked is zeroed in both and charged to the
/// channel being scanned, matching the reference's `(0,1) if linked[j]==1 else
/// (k,)` target list.  `used` is only recomputed at the top of each descending
/// scan, so the returned value is the last one the loop saw.
pub fn reduce_zero(
    wordlengths: &[Vec<i64>; 2],
    thresholds: &[Vec<i64>; 2],
    spectrum: &[Vec<u32>; 2],
    cache: &[Cache; 2],
    flags: &[Vec<i64>; 2],
    used: i64,
    base: i64,
    channel_cost: &[i64; 2],
    budget: i64,
    units: usize,
    linked: &[i64],
    families: &[i64; 2],
    geometry: &[usize],
    cost_table: &[i64],
    index_table: &[i64],
) -> EncoderResult<ZeroPass> {
    // assert len(wl)==2 and 0<=units<=32
    if units > MAX_UNITS {
        return Err(assertion_owned(format!(
            "quant unit count {units} exceeds {MAX_UNITS}"
        )));
    }
    // th=[list(x) for x in th];spec=[...];cache=[...];flags=[...];channel_cost=list(channel_cost)
    let mut thresholds = [thresholds[0].clone(), thresholds[1].clone()];
    let mut spectrum = [spectrum[0].clone(), spectrum[1].clone()];
    let mut cache = [cache[0].clone(), cache[1].clone()];
    let mut flags = [flags[0].clone(), flags[1].clone()];
    let mut channel_cost = [channel_cost[0], channel_cost[1]];
    let mut steps = Vec::new();
    let mut checks = Vec::new();
    let mut used = used;
    // if used>budget:
    if used > budget {
        // for j in range(units-1,-1,-1):
        for unit in (0..units).rev() {
            // used=s16(base+sum(channel_cost));checks.append((j,used))
            used = s16(base + channel_cost[0] + channel_cost[1]);
            checks.push((unit, used));
            // if used<=budget:break
            if used <= budget {
                break;
            }
            // for k in range(2):
            for channel in 0..2 {
                let wordlength = int_at(&wordlengths[channel], unit, "wordlength")?;
                // if wl[k][j]<=0:continue
                if wordlength <= 0 {
                    continue;
                }
                // th[k][j]=15;lo,hi=geometry[j:j+2]
                int_assign(
                    &mut thresholds[channel],
                    unit as i64,
                    DROPPED_THRESHOLD,
                    "threshold",
                )?;
                let (low, high) = unit_span(geometry, unit)?;
                // for c in ((0,1) if linked[j]==1 else (k,)):spec[c][lo:hi]=[0]*(hi-lo)
                let both = int_at(linked, unit, "linkage")? == LINKED;
                let this = [channel];
                let pair = [0usize, 1];
                let targets: &[usize] = if both { &pair } else { &this };
                for target in targets {
                    clipped_mut(&mut spectrum[*target], &(low, high)).fill(0);
                }
                // delta=zero_cost(cache[k],j,wl[k][j],fam[k],hi-lo,cost_table,index_table)
                let delta = zero_cost(
                    &mut cache[channel],
                    unit,
                    wordlength,
                    families[channel],
                    high - low,
                    cost_table,
                    index_table,
                )?;
                // steps.append((k,j,delta,tuple(cache[k]),tuple(tuple(x) for x in spec)))
                steps.push(ZeroStep {
                    channel,
                    unit,
                    delta,
                    cache: cache[channel].clone(),
                    spectrum: [spectrum[0].clone(), spectrum[1].clone()],
                });
                // channel_cost[k]=s16(channel_cost[k]-delta);flags[k][j]=1
                channel_cost[channel] = s16(channel_cost[channel] - delta);
                int_assign(&mut flags[channel], unit as i64, 1, "flag")?;
            }
        }
    }
    Ok(ZeroPass {
        thresholds,
        spectrum,
        cache,
        flags,
        used,
        channel_cost,
        steps,
        checks,
    })
}
