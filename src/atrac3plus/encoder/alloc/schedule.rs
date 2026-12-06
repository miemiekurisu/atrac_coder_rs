//! Port of `native_budget_schedule.py`.
//!
//! Native `0x27a600` stereo greedy wordlength increments: take the QU priority
//! order, try to raise one wordlength at a time, and keep the increment only if
//! both the spectral cost and the re-encoded wordlength side information still
//! fit the frame.  The scheduler is bounded -- seven passes over the order and
//! twenty recorded attempts -- and it never invents entry state: the caches,
//! thresholds, multipliers and normalized spectrum all come from upstream, which
//! is exactly what the reference module docstring insists on.

use crate::atrac3plus::encoder::error::{index_owned, value, zero_owned, EncoderResult};
use crate::atrac3plus::encoder::writer::bits::s16;

use super::{
    clipped, incremental_cost, int_assign, int_at, priorities, sort_priority, unit_span,
    wordlength_cost, Cache, COST_CANDIDATES, COST_ROW_BASE,
};

/// Passes over the priority order before the scheduler stops.
const PASSES: usize = 7;
/// Attempts the scheduler records before it stops.
const MAX_ATTEMPTS: usize = 20;
/// Cache cells per quant unit candidate row.
const ROW_STRIDE: i64 = 8;
/// Threshold value that closes a quant unit to further increments.
const THRESHOLD_CEILING: i64 = 15;

/// One greedy increment and the decision it produced.
#[derive(Clone, Debug, PartialEq)]
pub struct Attempt {
    /// Channel the increment was tried on.
    pub channel: usize,
    /// Quant unit the increment was tried on.
    pub unit: usize,
    /// Wordlength that was tried, `w + 1`, even when the attempt was reverted.
    pub wordlength: i64,
    /// Spectral cost delta the increment would add.
    pub delta: i64,
    /// Re-encoded wordlength cost, or `None` when the spectral test already failed.
    pub side_bits: Option<i64>,
    /// Whether the increment was kept.
    pub accepted: bool,
    /// Frame cost after the decision.
    pub used: i64,
    /// Wordlength cost after the decision.
    pub side: i64,
    /// Candidate index the re-estimate chose.
    pub index: i64,
    /// Candidate costs the re-estimate produced.
    pub costs: [i64; COST_CANDIDATES],
}

/// `allocate_from_state` return value.
#[derive(Clone, Debug, PartialEq)]
pub struct Allocation {
    /// Wordlengths after the scheduler, with every failed increment reverted.
    pub wordlengths: [Vec<i64>; 2],
    /// Frame cost as last recomputed.
    pub used: i64,
    /// Wordlength side-information cost as last recomputed.
    pub side_bits: i64,
    /// Recorded attempts, at most [`MAX_ATTEMPTS`].
    pub attempts: Vec<Attempt>,
    /// Per-channel cost caches, with accepted rows written back.
    pub cache: [Cache; 2],
    /// Per-channel chosen candidate indices.
    pub indices: [Vec<i64>; 2],
}

/// The four cached candidate costs for one quant unit row.
///
/// `off = 64 + 8 * unit` never gets within four cells of the end of a 320 cell
/// cache for a unit below 32, so the reference slice always yields four values.
fn cache_row(cache: &Cache, row: i64) -> EncoderResult<[i64; COST_CANDIDATES]> {
    let start =
        usize::try_from(row).map_err(|_| index_owned("cost cache row out of range".to_string()))?;
    let cells = cache
        .get(start..start + COST_CANDIDATES)
        .ok_or_else(|| index_owned("cost cache row out of range".to_string()))?;
    cells
        .try_into()
        .map_err(|_| index_owned("cost cache row out of range".to_string()))
}

/// Write an accepted candidate row back over the cached costs.
fn write_cache_row(
    cache: &mut Cache,
    row: i64,
    costs: &[i64; COST_CANDIDATES],
) -> EncoderResult<()> {
    let start =
        usize::try_from(row).map_err(|_| index_owned("cost cache row out of range".to_string()))?;
    cache
        .get_mut(start..start + COST_CANDIDATES)
        .ok_or_else(|| index_owned("cost cache row out of range".to_string()))?
        .copy_from_slice(costs);
    Ok(())
}

/// `allocate_from_state`: greedy stereo wordlength increments against an
/// explicit encoder state.
///
/// The reference only implements the stereo path; that shape is type-level here.
/// A unit is retired (`enabled[ch][j] = False`) as soon as one increment fails
/// for it, so each unit is tried at most once per channel.
#[allow(clippy::too_many_arguments)]
pub fn allocate_from_state(
    scalefactors: &[Vec<f64>; 2],
    metrics: &[Vec<f64>; 2],
    direct: bool,
    wordlengths: &[Vec<i64>; 2],
    thresholds: &[Vec<i64>; 2],
    limits: &[i64; 2],
    used: i64,
    budget: i64,
    reserve: i64,
    side_bits: i64,
    side_units: usize,
    side_enabled: bool,
    families: &[i64; 2],
    multipliers: &[Vec<f64>; 2],
    spectrum: &[Vec<f64>; 2],
    cache: &[Cache; 2],
    indices: &[Vec<i64>; 2],
    geometry: &[usize],
    history_flag: bool,
) -> EncoderResult<Allocation> {
    // history_flag=history_flag or direct
    let history_flag = history_flag || direct;
    // wl=[list(v) for v in wordlengths];n=len(sf[0]);enabled=[[True]*n for _ in wl]
    let mut wl = [wordlengths[0].clone(), wordlengths[1].clone()];
    let units = scalefactors[0].len();
    let mut enabled = [vec![true; units], vec![true; units]];
    // if not 0<=side_units<=len(wl[0]) or any(len(x)<n for x in wl):raise ValueError('geometry')
    if side_units > wl[0].len() || wl.iter().any(|row| row.len() < units) {
        return Err(value("geometry"));
    }
    // cache=[list(v) for v in cache];indices=[list(v) for v in indices];attempts=[]
    let mut cache = [cache[0].clone(), cache[1].clone()];
    let mut indices = [indices[0].clone(), indices[1].clone()];
    let mut attempts: Vec<Attempt> = Vec::new();
    let mut used = used;
    let mut side_bits = side_bits;
    // order=sort_priority([v for f,t in zip(sf,metrics) for v in priorities(f,t,history_flag)])[1]
    let mut pool = Vec::new();
    for (row, metric) in scalefactors.iter().zip(metrics.iter()) {
        pool.extend(priorities(row, metric, history_flag)?);
    }
    let order = sort_priority(&pool).indices;
    // for _ in range(7):
    for _pass in 0..PASSES {
        // for idx in order:
        for &index in &order {
            // if len(attempts)==20:break
            if attempts.len() == MAX_ATTEMPTS {
                break;
            }
            // ch,j=divmod(idx,n);w=wl[ch][j]
            let (channel, unit) = match (index.checked_div(units), index.checked_rem(units)) {
                (Some(channel), Some(unit)) => (channel, unit),
                (None, _) | (_, None) => {
                    return Err(zero_owned("integer division or modulo by zero".to_string()))
                }
            };
            let slot = i64::try_from(unit).unwrap_or(i64::MAX);
            let wordlength = int_at(&wl[channel], unit, "wordlength")?;
            // if used>budget-reserve or not enabled[ch][j] or not 0<w<limits[ch] or
            //    thresholds[ch][j]>=15:continue
            let live = enabled[channel]
                .get(unit)
                .copied()
                .ok_or_else(|| index_owned(format!("unit index {unit} out of range")))?;
            if used > budget - reserve
                || !live
                || !(wordlength > 0 && wordlength < limits[channel])
                || int_at(&thresholds[channel], unit, "threshold")? >= THRESHOLD_CEILING
            {
                continue;
            }
            // wl[ch][j]=w+1;off=64+8*j
            int_assign(&mut wl[channel], slot, wordlength + 1, "wordlength")?;
            let row = COST_ROW_BASE as i64 + ROW_STRIDE * slot;
            // delta,newidx,costs=incremental_cost(
            //     spectrum[ch][geometry[j]:geometry[j+1]],w+1,thresholds[ch][j],
            //     multipliers[ch][j],families[ch],cache[ch][off:off+4],indices[ch][j])
            let old_costs = cache_row(&cache[channel], row)?;
            let (delta, new_index, costs) = incremental_cost(
                clipped(&spectrum[channel], &unit_span(geometry, unit)?),
                wordlength + 1,
                int_at(&thresholds[channel], unit, "threshold")?,
                *multipliers[channel]
                    .get(unit)
                    .ok_or_else(|| index_owned(format!("multiplier index {unit} out of range")))?,
                families[channel],
                &old_costs,
                int_at(&indices[channel], unit, "candidate index")?,
            )?;
            // accept=False;new_side=None
            let mut accepted = false;
            let mut new_side = None;
            // if used+delta<=budget:
            if used + delta <= budget {
                // new_side=wordlength_cost(wl[0][:side_units],wl[1][:side_units],side_enabled)
                let side =
                    wordlength_cost(&wl[0][..side_units], &wl[1][..side_units], side_enabled)?;
                new_side = Some(side);
                // if used+delta+new_side-side_bits<=budget:
                if used + delta + side - side_bits <= budget {
                    // used=s16(used+delta+new_side-side_bits);side_bits=new_side;accept=True
                    used = s16(used + delta + side - side_bits);
                    side_bits = side;
                    accepted = true;
                    // cache[ch][off:off+4]=costs;indices[ch][j]=newidx
                    write_cache_row(&mut cache[channel], row, &costs)?;
                    int_assign(&mut indices[channel], slot, new_index, "candidate index")?;
                }
            }
            // if not accept:wl[ch][j]=w;enabled[ch][j]=False
            if !accepted {
                int_assign(&mut wl[channel], slot, wordlength, "wordlength")?;
                enabled[channel][unit] = false;
            }
            // attempts.append((ch,j,w+1,delta,new_side,accept,used,side_bits,newidx,costs))
            attempts.push(Attempt {
                channel,
                unit,
                wordlength: wordlength + 1,
                delta,
                side_bits: new_side,
                accepted,
                used,
                side: side_bits,
                index: new_index,
                costs,
            });
        }
        // if len(attempts)==20:break
        if attempts.len() == MAX_ATTEMPTS {
            break;
        }
    }
    Ok(Allocation {
        wordlengths: wl,
        used,
        side_bits,
        attempts,
        cache,
        indices,
    })
}
