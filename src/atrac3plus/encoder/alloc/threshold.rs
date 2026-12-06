//! Port of `native_budget_reduce.py`.
//!
//! Native `0x27a0e0`: when the frame is still over budget, walk the spectral
//! threshold up one step at a time, highest quant unit first, and re-estimate
//! only the unit that just changed -- the reference does that by handing
//! [`estimate_channel`] a flag array with a single set bit.  The ladder runs at
//! most `limit` passes and stops the instant the frame fits.
//!
//! Like the reference module, every input is explicit upstream state; nothing
//! here is derived from a captured native return value.

use crate::atrac3plus::encoder::error::{EncoderError, EncoderResult};
use crate::atrac3plus::encoder::writer::bits::s16;

use super::{estimate_channel, int_assign, int_at, Cache, FLAG_CELLS, MAX_UNITS};

/// Threshold a quant unit saturates at, `min(old + 1, 15)`.
const THRESHOLD_CEILING: i64 = 15;

/// One threshold increment, with the cache state it produced.
#[derive(Clone, Debug, PartialEq)]
pub struct ThresholdStep {
    /// Channel the increment was charged to.
    pub channel: usize,
    /// Quant unit whose threshold was raised.
    pub unit: usize,
    /// Threshold the unit holds after the increment.
    pub threshold: i64,
    /// Re-estimated channel cost.
    pub total: i64,
    /// Channel cost cache after the re-estimate.
    pub cache: Cache,
}

/// `reduce_thresholds` return value.
#[derive(Clone, Debug, PartialEq)]
pub struct ThresholdPass {
    /// Threshold arrays after the ladder.
    pub thresholds: [Vec<i64>; 2],
    /// Per-channel cost caches.
    pub cache: [Cache; 2],
    /// Per-channel dirty flags, set for every unit the ladder touched.
    pub flags: [Vec<i64>; 2],
    /// Frame cost as last recomputed from `base` and the channel costs.
    pub used: i64,
    /// Per-channel frame cost.
    pub channel_cost: [i64; 2],
    /// One entry per threshold increment, in the order they were applied.
    pub steps: Vec<ThresholdStep>,
}

/// `reduce_thresholds`: raise thresholds until the frame fits or the ladder runs
/// out of passes.
///
/// The reference validates a "verified stereo geometry" -- exactly two channels
/// and no more than 32 quant units -- and raises `NotImplementedError`
/// otherwise; the two-channel part is type-level here.  `used` is recomputed at
/// the top of every channel scan, so the value the pass reports is the last one
/// the loop saw, including the early `break`.
#[allow(clippy::too_many_arguments)]
pub fn reduce_thresholds(
    wordlengths: &[Vec<i64>; 2],
    thresholds: &[Vec<i64>; 2],
    multipliers: &[Vec<f64>; 2],
    families: &[i64; 2],
    spectrum: &[Vec<f64>; 2],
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
) -> EncoderResult<ThresholdPass> {
    // if len(wl)!=2 or not 0<=begin<=32 or not 0<=units<=32:raise NotImplementedError(...)
    if begin > MAX_UNITS || units > MAX_UNITS {
        return Err(EncoderError::Unported("verified stereo geometry"));
    }
    // th=[list(x) for x in th];cache=[list(x) for x in cache];flags=[list(x) for x in flags]
    let mut thresholds = [thresholds[0].clone(), thresholds[1].clone()];
    let mut cache = [cache[0].clone(), cache[1].clone()];
    let mut flags = [flags[0].clone(), flags[1].clone()];
    // channel_cost=list(channel_cost);steps=[]
    let mut channel_cost = [channel_cost[0], channel_cost[1]];
    let mut steps = Vec::new();
    let mut used = used;
    // if used>budget and limit>0:
    if used > budget && limit > 0 {
        // for _ in range(limit):
        for _pass in 0..limit {
            // for j in range(units-1,begin-1,-1):
            for unit in (begin..units).rev() {
                // for k in range(2):
                for channel in 0..2usize {
                    // used=s16(base+sum(channel_cost))
                    used = s16(base + channel_cost[0] + channel_cost[1]);
                    // if used<=budget:break
                    if used <= budget {
                        break;
                    }
                    // if wl[k][j]>0 and th[k][j]<limit:
                    let wordlength = int_at(&wordlengths[channel], unit, "wordlength")?;
                    let threshold = int_at(&thresholds[channel], unit, "threshold")?;
                    if wordlength > 0 && threshold < limit {
                        // old=th[k][j];th[k][j]=min(old+1,15);f=[0]*32
                        let old = threshold;
                        int_assign(
                            &mut thresholds[channel],
                            i64::try_from(unit).unwrap_or(i64::MAX),
                            (old + 1).min(THRESHOLD_CEILING),
                            "threshold",
                        )?;
                        let mut unit_flags = vec![0i64; FLAG_CELLS];
                        // if old<15:f[j]=1;flags[k][j]=1
                        if old < THRESHOLD_CEILING {
                            unit_flags[unit] = 1;
                            int_assign(
                                &mut flags[channel],
                                i64::try_from(unit).unwrap_or(i64::MAX),
                                1,
                                "flag",
                            )?;
                        }
                        // total,c,_=estimate_channel(spec[k],f,wl[k],th[k],mul[k],fam[k],units,cache[k],geometry)
                        let (total, next, _) = estimate_channel(
                            &spectrum[channel],
                            &unit_flags,
                            &wordlengths[channel],
                            &thresholds[channel],
                            &multipliers[channel],
                            families[channel],
                            units,
                            &cache[channel],
                            geometry,
                        )?;
                        // cache[k]=list(c);channel_cost[k]=total
                        channel_cost[channel] = total;
                        // steps.append((k,j,th[k][j],total,tuple(c)))
                        steps.push(ThresholdStep {
                            channel,
                            unit,
                            threshold: int_at(&thresholds[channel], unit, "threshold")?,
                            total,
                            cache: next.clone(),
                        });
                        cache[channel] = next;
                    }
                }
            }
            // if used<=budget:break
            if used <= budget {
                break;
            }
        }
    }
    Ok(ThresholdPass {
        thresholds,
        cache,
        flags,
        used,
        channel_cost,
        steps,
    })
}
