//! Port of `native_initial.py`.
//!
//! Native `0x2796b0` initial threshold table plus the `0x27fd90` / `0x280100`
//! cost wrappers.  The reference validates the stereo 44100 Hz domain only and
//! explicitly does not generate initial wordlengths, which this port keeps as an
//! error shape rather than widening the domain.
//!
//! The 340-word table the reference reads from `initial_tables.bin` is baked as
//! [`INITIAL_TABLES_BIN`]: word `category` holds the threshold limit, word
//! `10 + category` the first unit the reduction is allowed to touch, and the 32
//! words at `20 + 32 * category` the per-unit threshold seeds.

use crate::atrac3plus::encoder::error::{index_owned, unported_owned, EncoderResult};
use crate::atrac3plus::encoder::tables::{blob, INITIAL_TABLES_BIN};
use crate::atrac3plus::encoder::writer::bits::s16;

use super::cost::{estimate, estimate_channel, COST_CANDIDATES};
use super::{int_at, int_subscript, u32_at, Cache, FLAG_CELLS, MAX_UNITS};

/// Sample rate the reference validated.
const VERIFIED_RATE: i64 = 44_100;
/// Mode edges that advance the seed table category, `sum(mode>b for b in ...)`.
const CATEGORY_EDGES: [i64; 9] = [9, 11, 13, 15, 19, 23, 24, 25, 27];
/// Words per category row of the seed table.
const SEED_WORDS: usize = 32;
/// Word offset of the threshold limit rows.
const LIMIT_WORDS: usize = 0;
/// Word offset of the reduction-begin rows, byte `40 + 4 * category`.
const BEGIN_WORDS: usize = 10;
/// Word offset of the first seed row, byte `80 + 128 * category`.
const SEED_WORDS_BASE: usize = 20;
/// Threshold ceiling the native seed clamps to.
const MAX_THRESHOLD: i64 = 15;
/// Modes above this get the seed bonus, `if mode<=15`.
const BONUS_MODE: i64 = 15;
/// First unit the score bonus applies to.
const BONUS_FIRST_UNIT: usize = 0;
/// First unit of the secondary single-step bonus.
const TILT_FIRST_UNIT: usize = 18;
/// Score level that earns the five-point bonus.
const STRONG_SCORE: i64 = 6;
/// Score levels that earn one point each in the strong bonus term.
const MILD_SCORES: [i64; 4] = [9, 12, 15, 18];
/// Score level for the tilt bonus in the earliest tilt units.
const TILT_SCORE: i64 = 12;
/// First unit where a score of 15 earns the tilt bonus.
const TILT_MID_UNIT: usize = 22;
/// Score level for the mid tilt bonus.
const TILT_MID_SCORE: i64 = 15;
/// First unit where a score of 18 earns the tilt bonus.
const TILT_LATE_UNIT: usize = 24;
/// Score level for the late tilt bonus.
const TILT_LATE_SCORE: i64 = 18;
/// Native search floor used by `incremental_cost` before any candidate improves.
const SEARCH_START: i64 = 0x4000;

/// `initial_threshold`: the seed table row plus both channels' threshold arrays.
#[derive(Clone, Debug, PartialEq)]
pub struct InitialThreshold {
    /// Seed table row selected by the mode.
    pub category: usize,
    /// Threshold limit the reduction ladder walks up to.
    pub limit: i64,
    /// First quant unit the reduction ladder may touch.
    pub begin: usize,
    /// Per-channel 32-entry threshold arrays.
    pub thresholds: [Vec<i64>; 2],
}

/// `initial_threshold`: seed both channels' threshold arrays for one mode.
///
/// The reference raises `NotImplementedError` outside the stereo 44100 Hz
/// domain it validated; that shape is preserved as an unported error.
pub fn initial_threshold(
    mode: i64,
    rate: i64,
    units: usize,
    wordlengths: &[Vec<i64>; 2],
    scalefactors: &[Vec<i64>; 2],
) -> EncoderResult<InitialThreshold> {
    // if len(wordlengths)!=2 or len(scalefactors)!=2 or rate!=44100 or not 0<=units<=32:
    //     raise NotImplementedError('unverified initialization domain')
    if rate != VERIFIED_RATE || units > MAX_UNITS {
        return Err(unported_owned(
            "unverified initialization domain".to_string(),
        ));
    }
    // category=sum(mode>b for b in (9,11,13,15,19,23,24,25,27))
    let category = CATEGORY_EDGES.iter().filter(|&&edge| mode > edge).count();
    let table = blob(INITIAL_TABLES_BIN);
    // limit=struct.unpack_from('<I',table,4*category)[0]
    let limit = i64::from(u32_at(table, LIMIT_WORDS + category));
    // begin=struct.unpack_from('<I',table,40+4*category)[0]
    let begin = usize::try_from(u32_at(table, BEGIN_WORDS + category))
        .map_err(|_| index_owned("reduction begin out of range".to_string()))?;
    // seed=struct.unpack_from('<32I',table,80+128*category)
    let mut seed = [0i64; SEED_WORDS];
    for (slot, value) in seed.iter_mut().enumerate() {
        *value = i64::from(u32_at(
            table,
            SEED_WORDS_BASE + SEED_WORDS * category + slot,
        ));
    }
    let mut thresholds = [Vec::new(), Vec::new()];
    for (channel, (wordlength, scale)) in wordlengths.iter().zip(scalefactors).enumerate() {
        // t=list(seed)
        let mut t = seed.to_vec();
        // if mode<=15:
        if mode <= BONUS_MODE {
            // for u in range(begin,units): if wl[u]==1: t[u]+=...
            for unit in BONUS_FIRST_UNIT.max(begin)..units {
                if int_at(wordlength, unit, "wordlength")? == 1 {
                    let score = int_at(scale, unit, "scalefactor")?;
                    let mut bonus = 5 * i64::from(score <= STRONG_SCORE);
                    for mild in MILD_SCORES {
                        bonus += i64::from(score <= mild);
                    }
                    t[unit] += bonus;
                }
            }
            // for u in range(18,units): if wl[u]==1 and (...): t[u]+=1
            for unit in TILT_FIRST_UNIT..units {
                let score = if int_at(wordlength, unit, "wordlength")? == 1 {
                    int_at(scale, unit, "scalefactor")?
                } else {
                    continue;
                };
                let tilted = score <= TILT_SCORE
                    || (score <= TILT_MID_SCORE && unit >= TILT_MID_UNIT)
                    || (score <= TILT_LATE_SCORE && unit >= TILT_LATE_UNIT);
                if tilted {
                    t[unit] += 1;
                }
            }
        }
        // for u in range(units):t[u]=min(t[u],15)
        for unit in 0..units {
            t[unit] = t[unit].min(MAX_THRESHOLD);
        }
        thresholds[channel] = t;
    }
    Ok(InitialThreshold {
        category,
        limit,
        begin,
        thresholds,
    })
}

/// `initial_cost`: full-frame cost with every quant unit marked dirty.
///
/// The reference passes a literal `[1] * 32` flag vector, so all `units` rows of
/// the cache are recomputed and the returned total is the frame cost.
pub fn initial_cost(
    spectrum: &[f64],
    wordlengths: &[i64],
    thresholds: &[i64],
    multipliers: &[f64],
    family: i64,
    units: usize,
    cache: &Cache,
    geometry: &[usize],
) -> EncoderResult<(i64, Cache, Vec<(usize, [i64; COST_CANDIDATES])>)> {
    // return estimate_channel(spectrum,[1]*32,wordlengths,thresholds,multipliers,family,units,cache,geometry)
    let flags = vec![1i64; FLAG_CELLS];
    estimate_channel(
        spectrum,
        &flags,
        wordlengths,
        thresholds,
        multipliers,
        family,
        units,
        cache,
        geometry,
    )
}

/// `incremental_cost`: cost delta of raising one unit, with its new choice.
///
/// Returns `(delta, chosen candidate, new costs)`.  The native scan starts from
/// `SEARCH_START` and only replaces the cached choice on a strict improvement,
/// so when every candidate costs at least that much the old index is retained.
pub fn incremental_cost(
    values: &[f64],
    wordlength: i64,
    threshold: i64,
    multiplier: f64,
    family: i64,
    old_costs: &[i64],
    old_index: i64,
) -> EncoderResult<(i64, i64, [i64; COST_CANDIDATES])> {
    // q,addresses,cost=estimate(values,wordlength,threshold,multiplier,family)
    let estimate = estimate(values, wordlength, threshold, multiplier, family)?;
    let cost = estimate.costs;
    // idx=old_index;best=0x4000
    let mut chosen = old_index;
    let mut best = SEARCH_START;
    // for i,v in enumerate(cost): if s16(v)<best:best=s16(v);idx=i
    for (candidate, value) in cost.iter().enumerate() {
        let signed = s16(*value);
        if signed < best {
            best = signed;
            chosen = candidate as i64;
        }
    }
    // return s16(cost[idx]-old_costs[old_index]),idx,cost
    let previous = int_subscript(old_costs, old_index, "candidate cost")?;
    let index = usize::try_from(chosen)
        .map_err(|_| index_owned(format!("candidate index {chosen} out of range")))?;
    Ok((s16(cost[index] - previous), chosen, cost))
}

/// Smallest wordlength the native clamp allows.
const MIN_WORDLENGTH: i64 = 1;
/// Magnitude an `i64` cannot hold, `2**63`.
const I64_MAGNITUDE: f64 = 9_223_372_036_854_775_808.0;
/// Rounding bias added before the truncation.
const ROUND_BIAS: f64 = 0.5;

/// `wordlength_from_score`: x87 add 0.5, truncate, then native ordered clamps.
///
/// `int()` on a float truncates toward zero and is the only place this layer
/// turns a fractional score into an integer, so its two failure shapes are kept:
/// `NaN` is a `ValueError` and an infinity is an `OverflowError`.
///
/// The reference integer is unbounded, so a score beyond `i64` range saturates
/// here instead.  That is observationally identical: a saturated value still
/// compares greater than every limit a native caller can supply, and the clamp
/// returns the limit itself.
pub fn wordlength_from_score(score: f32, limit: i64) -> EncoderResult<i64> {
    use crate::atrac3plus::encoder::error::{overflow, value};

    let biased = f64::from(score) + ROUND_BIAS;
    if biased.is_nan() {
        return Err(value("cannot convert float NaN to integer"));
    }
    if biased.is_infinite() {
        return Err(overflow("cannot convert float infinity to integer"));
    }
    let truncated = biased.trunc();
    let whole = if truncated >= I64_MAGNITUDE {
        i64::MAX
    } else if truncated <= -I64_MAGNITUDE {
        i64::MIN
    } else {
        truncated as i64
    };
    Ok(if whole > limit {
        limit
    } else {
        whole.max(MIN_WORDLENGTH)
    })
}
