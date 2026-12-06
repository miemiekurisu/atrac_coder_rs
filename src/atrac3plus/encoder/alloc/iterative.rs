//! Port of `native_initial_iterative.py`.
//!
//! Native `0x2796b0` -> `0x279ab0`: the weighted, history-driven wordlength
//! search the frame compressor runs before the connected budget reduction.  The
//! reference validated the stereo 44100 Hz domain only, and this port keeps that
//! as an error shape rather than widening the domain.
//!
//! Two tables the reference reads from disk are baked in [`super::super::tables`]
//! and reached through [`history_constants`] and [`iterative_tables`], both
//! SHA-verified by `tests/plus_encoder_tables.rs`.  Neither table has a
//! generation rule in the reference, so they are read as-is; nothing here
//! reconstructs a table from a numeric formula.
//!
//! # Float model
//!
//! `adj`, `step` and `upper` start as plain binary64 (`float(direction)`, `1.`,
//! `7.`) and only pass through `f32(...)` at the four sites the reference
//! rounds: the score ladder elements (line 35), the halved `step` (lines 50-51)
//! and the accumulated `adj` (line 52).  Rounding anywhere earlier would move
//! the search trajectory.

use crate::atrac3plus::encoder::error::{index_owned, unported, EncoderResult};
use crate::atrac3plus::encoder::narrow::{pack_f32, round_f32};
use crate::atrac3plus::encoder::tables::{
    blob, HISTORY_ITERATIVE_CONSTANTS_BIN, ITERATIVE_TABLES_BIN,
};
use crate::atrac3plus::encoder::value::truncate_int;
use crate::atrac3plus::encoder::writer::bits::s16;

use super::{
    estimate_channel, initial_cost, initial_threshold, round32, wordlength_from_score, Cache,
};

/// Sample rate the reference validated (line 22).
const VERIFIED_RATE: i64 = 44_100;
/// Search iterations before the ladder gives up (line 31, `range(8)`).
const ITERATIONS: usize = 8;
/// Cells in one score-ladder table row (line 66, `unpack_from('<32f', ...)`).
const TABLE_CELLS: usize = 32;
/// Rows in the iterative table set (line 66, `range(3)`).
const TABLE_ROWS: usize = 3;
/// Wordlength ceiling applied when the seed is too cheap (line 64, `max(x, 7)`).
const RAISED_LIMIT: i64 = 7;
/// Ratio the acceptance window uses without history (line 29, `f32(.95)`).
const PLAIN_RATIO: f64 = 0.95;
/// Seed-cheap test multiplier (line 64, `f32(.9)`).
const SEED_CHEAP_RATIO: f64 = 0.9;
/// Ladder row used while `adj` is positive (line 34, `tables[2]`).
const UPWARD_TABLE: usize = 2;
/// Ladder row selected by `int(mode>13)` (line 34).
const DOWNWARD_MODE: i64 = 13;
/// First mode that applies the early-unit floor (line 37, `mode>=13`).
const FLOOR_MODE: i64 = 13;
/// Floor ceiling (line 38, `min(3, ...)`).
const FLOOR_CEILING: i64 = 3;
/// Early units the floor is applied to (line 38, `min(8, units)`).
const FLOOR_UNITS: usize = 8;
/// Upper bound the ladder shrinks against (line 30, `upper=7.`).
const UPPER_START: f64 = 7.0;
/// Ladder value that forces a stop (line 45, `adj>=5`).
const ADJUST_HIGH: f64 = 5.0;
/// Ladder value that forces a stop (line 46, `adj<=-6`).
const ADJUST_FLOOR: f64 = -6.0;
/// Iteration index from which an in-budget frame is accepted (line 47, `it>=5`).
const LATE_ITERATION: usize = 5;

/// `history_constants`: the four binary32 cells of the history constants blob.
///
/// `native_initial_iterative.py:13` unpacks them as `zero, one, ten, ratio`;
/// only the first three are used by [`history_scores`], the fourth is read
/// separately at line 29 as the history acceptance ratio.
pub fn history_constants() -> [f64; 4] {
    let raw = blob(HISTORY_ITERATIVE_CONSTANTS_BIN);
    [
        super::f32_at(raw, 0),
        super::f32_at(raw, 1),
        super::f32_at(raw, 2),
        super::f32_at(raw, 3),
    ]
}

/// `initialize_iterative` line 66: the three 32-cell score ladder rows.
pub fn iterative_tables() -> [[f64; TABLE_CELLS]; TABLE_ROWS] {
    let raw = blob(ITERATIVE_TABLES_BIN);
    let mut rows = [[0.0; TABLE_CELLS]; TABLE_ROWS];
    for (row, slot) in rows.iter_mut().enumerate() {
        for (cell, value) in slot.iter_mut().enumerate() {
            *value = super::f32_at(raw, TABLE_CELLS * row + cell);
        }
    }
    rows
}

/// `history_scores` (lines 11-19): square each channel's scores and scale the
/// row into `ten` when it peaks above `one`.
///
/// Both `f32(...)` sites here are the partial CPython narrowing, and golden row
/// 133 proves the squaring at line 16 is reached with an argument whose square
/// exceeds the binary32 range (`(2**80)**2`), where `struct.pack` raises
/// `OverflowError` instead of producing an infinity.  Row 130 proves the other
/// side of the same edge: a squaring that legitimately reaches infinity packs
/// fine, and the follow-up `inf*(ten/inf)` is the NaN the reference carries on.
/// [`round_f32`] reproduces both; the total `round32` used by the rounding sites
/// the golden proves bounded would swallow the raise.
pub fn history_scores(score: &[Vec<f64>; 2]) -> EncoderResult<[Vec<f64>; 2]> {
    // zero,one,ten,ratio=struct.unpack('<4f',...read_bytes())
    let [zero, one, ten, _ratio] = history_constants();
    let mut out = Vec::with_capacity(2);
    // for ch in score:
    for channel in score {
        // a=[f32(x*x) for x in ch];peak=max(zero,*a)
        let mut squared = Vec::with_capacity(channel.len());
        for value in channel {
            squared.push(round_f32(value * value)?);
        }
        let mut peak = zero;
        for value in &squared {
            if *value > peak {
                peak = *value;
            }
        }
        // if peak>one:a=[f32(x*(ten/peak)) for x in a]
        if peak > one {
            let scale = ten / peak;
            let mut scaled = Vec::with_capacity(squared.len());
            for value in &squared {
                scaled.push(round_f32(value * scale)?);
            }
            out.push(scaled);
        } else {
            out.push(squared);
        }
    }
    Ok([out.remove(0), out.remove(0)])
}

/// `iterate` line 26-27: the frame cost, per-channel costs, and both caches the
/// search starts from.  The reference returns this as a 3-cell tuple.
#[derive(Clone, Debug, PartialEq)]
pub struct InitialSnapshot {
    /// `s16(base + sum(costs))`.
    pub used: i64,
    /// Per-channel cost.
    pub costs: [i64; 2],
    /// Per-channel cost caches, `tuple(cache)` in the reference.
    pub cache: [Cache; 2],
}

/// One ladder iteration as recorded by `iterate` line 42.
#[derive(Clone, Debug, PartialEq)]
pub struct Iteration {
    /// Ladder value applied to the scores.
    pub adj: f64,
    /// Ladder step, halved on a direction change or an upper-bound collision.
    pub step: f64,
    /// Highest `adj` that overshot the budget.
    pub upper: f64,
    /// Frame cost after both channels were re-estimated.
    pub used: i64,
    /// Adjusted score rows.
    pub scores: [Vec<f64>; 2],
    /// Wordlengths derived from the scores, before the floor and the mask.
    pub raw: [Vec<i64>; 2],
    /// Both channels' wordlengths after this iteration.
    pub wl: [Vec<i64>; 2],
    /// Per-channel cost.
    pub costs: [i64; 2],
    /// Per-channel cost caches.
    pub cache: [Cache; 2],
    /// Wordlength cells that changed in this iteration.
    pub flags: [Vec<i64>; 2],
}

/// `initialize_iterative` return value (line 68).
#[derive(Clone, Debug, PartialEq)]
pub struct Iterative {
    /// Seed table row chosen by the mode.
    pub category: usize,
    /// Threshold reduction ceiling.
    pub limit: i64,
    /// First quant unit the reduction may touch.
    pub begin: usize,
    /// Per-channel threshold seeds, `th` in the reference.
    pub thresholds: [Vec<i64>; 2],
    /// Limits after the seed-cheap raise, the *modified* list line 64 produced.
    pub limits: [i64; 2],
    /// State the ladder starts from.
    pub initial: InitialSnapshot,
    /// Every iteration the ladder ran, in order.
    pub trace: Vec<Iteration>,
}

impl Iterative {
    /// `final`: the reference's `trace[-1]`, the same row, not a copy.
    pub fn final_iteration(&self) -> Option<&Iteration> {
        self.trace.last()
    }
}

/// `iterate` keyword arguments (line 21).
pub struct IterateInput<'a> {
    /// Rate category of the frame.
    pub mode: i64,
    /// Sample rate; only [`VERIFIED_RATE`] is implemented.
    pub rate: i64,
    /// Quant units in the frame.
    pub units: usize,
    /// Wordlengths to start from.
    pub seed_wl: &'a [Vec<i64>; 2],
    /// Per-channel thresholds.
    pub thresholds: &'a [Vec<i64>; 2],
    /// Per-channel score rows the ladder is added to.
    pub score: &'a [Vec<f64>; 2],
    /// Per-channel mask: a zero cell forces the unit's wordlength to zero.
    pub mask: &'a [Vec<i64>; 2],
    /// Per-channel wordlength ceilings.
    pub limits: &'a [i64; 2],
    /// Per-channel early-unit floors.
    pub floors: &'a [i64; 2],
    /// Normalized spectrum as binary64 values.
    pub spectrum: &'a [Vec<f64>; 2],
    /// Per-channel masking thresholds scaled into the cost domain.
    pub multipliers: &'a [Vec<f64>; 2],
    /// Per-channel cost family.
    pub families: &'a [i64; 2],
    /// Quant unit boundaries.
    pub geometry: &'a [usize],
    /// Frame capacity in bits.
    pub budget: i64,
    /// Fixed frame overhead in bits.
    pub base: i64,
    /// Ladder tables; the reference requires it, `initialize_iterative` line 66
    /// derives it from the baked blob.
    pub tables: &'a [[f64; TABLE_CELLS]; TABLE_ROWS],
    /// Starting caches; `None` is the reference's `[0]*320` default.
    pub cache: Option<[Cache; 2]>,
    /// The native `+0x1dc` history gate.
    pub history_flag: bool,
}

/// `initialize_iterative` keyword arguments (line 57).
pub struct InitializeInput<'a> {
    /// Rate category of the frame.
    pub mode: i64,
    /// Sample rate; only [`VERIFIED_RATE`] is implemented.
    pub rate: i64,
    /// Quant units in the frame.
    pub units: usize,
    /// Wordlengths to start from.
    pub seed_wl: &'a [Vec<i64>; 2],
    /// Score seed scalefactors.
    pub seed_sf: &'a [Vec<i64>; 2],
    /// Per-channel score rows.
    pub score: &'a [Vec<f64>; 2],
    /// Per-channel mask.
    pub mask: &'a [Vec<i64>; 2],
    /// Per-channel wordlength ceilings, raised in place when the seed is cheap.
    pub limits: [i64; 2],
    /// Per-channel early-unit floors.
    pub floors: &'a [i64; 2],
    /// Normalized spectrum as binary64 values.
    pub spectrum: &'a [Vec<f64>; 2],
    /// Per-channel masking thresholds scaled into the cost domain.
    pub multipliers: &'a [Vec<f64>; 2],
    /// Per-channel cost family.
    pub families: &'a [i64; 2],
    /// Quant unit boundaries.
    pub geometry: &'a [usize],
    /// Frame capacity in bits.
    pub budget: i64,
    /// Fixed frame overhead in bits.
    pub base: i64,
    /// Legacy alias of `history_flag`, resolved at line 60.
    pub direct: bool,
    /// The native `+0x1dc` history gate.
    pub history_flag: bool,
}

/// Python `list[:stop] = replacement` on a prefix slice: the stop index clamps
/// to the list length, and the list takes the replacement's length.
fn assign_prefix(values: &mut Vec<i64>, stop: usize, replacement: &[i64]) {
    let stop = stop.min(values.len());
    values.splice(0..stop, replacement.iter().copied());
}

/// `iterate` (lines 21-54): the weighted wordlength ladder.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn iterate(input: &IterateInput<'_>) -> EncoderResult<(InitialSnapshot, Vec<Iteration>)> {
    // if rate!=44100 or len(seed_wl)!=2:raise NotImplementedError
    if input.rate != VERIFIED_RATE {
        return Err(unported("iterate is verified for stereo 44100 Hz only"));
    }
    // wl=[list(x) for x in seed_wl]
    let mut wl = [input.seed_wl[0].clone(), input.seed_wl[1].clone()];
    // if cache is None:cache=[[0]*320 for _ in range(2)]
    let mut cache = input.cache.clone().unwrap_or_else(|| {
        [
            vec![0i64; super::CACHE_CELLS],
            vec![0i64; super::CACHE_CELLS],
        ]
    });
    // pairs=[initial_cost(spectrum[k],wl[k],thresholds[k],multipliers[k],families[k],units,cache[k],geometry) for k in range(2)]
    // costs=[x[0] for x in pairs];cache=[x[1] for x in pairs];used=s16(base+sum(costs))
    let mut costs = [0i64; 2];
    let mut seed_caches = [Cache::new(), Cache::new()];
    for channel in 0..2 {
        let (cost, next, _) = initial_cost(
            &input.spectrum[channel],
            &wl[channel],
            &input.thresholds[channel],
            &input.multipliers[channel],
            input.families[channel],
            input.units,
            &cache[channel],
            input.geometry,
        )?;
        costs[channel] = cost;
        seed_caches[channel] = next;
    }
    let mut used = s16(input.base + costs[0] + costs[1]);
    cache = seed_caches;
    // initial=(used,tuple(costs),tuple(cache))
    let initial = InitialSnapshot {
        used,
        costs,
        cache: cache.clone(),
    };
    // if history_flag:score=history_scores(score)
    let score = if input.history_flag {
        history_scores(input.score)?
    } else {
        [input.score[0].clone(), input.score[1].clone()]
    };
    // ratio=struct.unpack_from('<f',...,12)[0] if history_flag else f32(.95)
    // Both branches are constants, so `round32` is exact here: `f32(.95)` cannot
    // overflow and the history ratio comes out of the blob already binary32.
    let ratio = if input.history_flag {
        history_constants()[3]
    } else {
        round32(PLAIN_RATIO)
    };
    // direction=1 if used<budget else -1;adj=float(direction);step=1.;upper=7.;trace=[]
    let mut direction: i64 = i64::from(used < input.budget);
    if direction == 0 {
        direction = -1;
    }
    let mut adj = direction as f64;
    let mut step = 1.0f64;
    let mut upper = UPPER_START;
    let mut trace: Vec<Iteration> = Vec::with_capacity(ITERATIONS);
    // for it in range(8):
    for iteration in 0..ITERATIONS {
        let mut scores = [Vec::new(), Vec::new()];
        let mut newflags = [Vec::new(), Vec::new()];
        let mut raw = [Vec::new(), Vec::new()];
        // for k in range(2):
        for channel in 0..2 {
            // tab=tables[2] if adj>0 else tables[int(mode>13)]
            let ladder = if adj > 0.0 {
                UPWARD_TABLE
            } else {
                usize::try_from(i64::from(input.mode > DOWNWARD_MODE)).unwrap_or(0)
            };
            let tab = &input.tables[ladder];
            // sc=[f32(score[k][j]+(adj if history_flag else adj*tab[j])) for j in range(units)]
            // The narrowed cell feeds both line 36 and the trace, so it is
            // packed once here; `wordlength_from_score` takes `f32` precisely
            // because every caller hands it such a cell.
            let mut sc = Vec::with_capacity(input.units);
            let mut cells = Vec::with_capacity(input.units);
            for cell in 0..input.units {
                let base = score[channel].get(cell).copied().ok_or_else(|| {
                    index_owned(format!("score row {channel} has no cell {cell}"))
                })?;
                let weight = *tab.get(cell).ok_or_else(|| {
                    index_owned(format!("ladder row {ladder} has no cell {cell}"))
                })?;
                let delta = if input.history_flag {
                    adj
                } else {
                    adj * weight
                };
                let narrowed = pack_f32(base + delta)?;
                cells.push(narrowed);
                sc.push(f64::from(narrowed));
            }
            // before=wl[k][:];w=[wordlength_from_score(v,limits[k]) for v in sc]
            let before = wl[channel].clone();
            let limit = super::int_at(input.limits, channel, "wordlength limit")?;
            let mut w = Vec::with_capacity(cells.len());
            for value in &cells {
                w.push(wordlength_from_score(*value, limit)?);
            }
            // raw.append(w[:])
            raw[channel] = w.clone();
            // if mode>=13 and not history_flag:
            if input.mode >= FLOOR_MODE && !input.history_flag {
                // floor=min(3,floors[k],limits[k])
                let floor = *[
                    FLOOR_CEILING,
                    super::int_at(input.floors, channel, "floor")?,
                    limit,
                ]
                .iter()
                .min()
                .unwrap_or(&FLOOR_CEILING);
                // w[:min(8,units)]=[max(floor,x) for x in w[:min(8,units)]]
                let edge = FLOOR_UNITS.min(input.units).min(w.len());
                for cell in 0..edge {
                    w[cell] = floor.max(w[cell]);
                }
            }
            // w=[v if mask[k][j] else 0 for j,v in enumerate(w)]
            for (cell, value) in w.iter_mut().enumerate() {
                let keep = super::int_at(&input.mask[channel], cell, "mask")? != 0;
                if !keep {
                    *value = 0;
                }
            }
            // wl[k][:units]=w
            assign_prefix(&mut wl[channel], input.units, &w);
            // flags=[int(a!=b) for a,b in zip(before,w)]
            let flags: Vec<i64> = before
                .iter()
                .zip(w.iter())
                .map(|(was, now)| i64::from(was != now))
                .collect();
            // costs[k],cache[k],_=estimate_channel(spectrum[k],flags,wl[k],thresholds[k],
            //                                       multipliers[k],families[k],units,cache[k],geometry)
            let (cost, next, _) = estimate_channel(
                &input.spectrum[channel],
                &flags,
                &wl[channel],
                &input.thresholds[channel],
                &input.multipliers[channel],
                input.families[channel],
                input.units,
                &cache[channel],
                input.geometry,
            )?;
            costs[channel] = cost;
            cache[channel] = next;
            scores[channel] = sc;
            newflags[channel] = flags;
        }
        // used=s16(base+sum(costs))
        used = s16(input.base + costs[0] + costs[1]);
        // trace.append(dict(adj=adj,step=step,upper=upper,used=used,scores=scores,raw=raw,
        //                   wl=[x[:] for x in wl],costs=costs[:],cache=cache[:],flags=newflags))
        trace.push(Iteration {
            adj,
            step,
            upper,
            used,
            scores,
            raw,
            wl: [wl[0].clone(), wl[1].clone()],
            costs,
            cache: [cache[0].clone(), cache[1].clone()],
            flags: newflags,
        });
        // if used>budget and adj<upper:upper=adj
        if used > input.budget && adj < upper {
            upper = adj;
        }
        // if used<=budget and used>int(budget*ratio):break
        if used <= input.budget && used > truncate_int(input.budget as f64 * ratio) {
            break;
        }
        // if adj>=5 and used<=budget:break
        if adj >= ADJUST_HIGH && used <= input.budget {
            break;
        }
        // if adj<=-6:break
        if adj <= ADJUST_FLOOR {
            break;
        }
        // if used<=budget and it>=5:break
        if used <= input.budget && iteration >= LATE_ITERATION {
            break;
        }
        // nd=1 if used<budget else -1
        let mut nd: i64 = i64::from(used < input.budget);
        if nd == 0 {
            nd = -1;
        }
        // if it<7:
        if iteration + 1 < ITERATIONS {
            // if nd!=direction:step=f32(step*.5)
            if nd != direction {
                step = round_f32(step * 0.5)?;
            }
            // if adj+step*nd>=upper:step=f32(step*.5)
            if adj + step * nd as f64 >= upper {
                step = round_f32(step * 0.5)?;
            }
            // adj=f32(adj+step*nd)
            adj = round_f32(adj + step * nd as f64)?;
        }
        // direction=nd
        direction = nd;
    }
    Ok((initial, trace))
}

/// `initialize_iterative` (lines 57-68): seed thresholds and run the ladder.
pub fn initialize_iterative(input: &InitializeInput<'_>) -> EncoderResult<Iterative> {
    // history_flag=history_flag or direct
    let history_flag = input.history_flag || input.direct;
    // category,limit,begin,th=initial_threshold(mode,rate,units,seed_wl,seed_sf)
    let seeded = initial_threshold(
        input.mode,
        input.rate,
        input.units,
        input.seed_wl,
        input.seed_sf,
    )?;
    let th = seeded.thresholds;
    // seed_cost=[initial_cost(spectrum[k],seed_wl[k],th[k],multipliers[k],families[k],units,[0]*320,geometry)[0] for k in range(2)]
    let mut seed_cost = [0i64; 2];
    for channel in 0..2 {
        let zeroed = vec![0i64; super::CACHE_CELLS];
        let (cost, _, _) = initial_cost(
            &input.spectrum[channel],
            &input.seed_wl[channel],
            &th[channel],
            &input.multipliers[channel],
            input.families[channel],
            input.units,
            &zeroed,
            input.geometry,
        )?;
        seed_cost[channel] = cost;
    }
    // seed_used=s16(base+sum(seed_cost))
    let seed_used = s16(input.base + seed_cost[0] + seed_cost[1]);
    // limits=[max(x,7) if budget*f32(.9)>seed_used else x for x in limits]
    let raise = round32(input.budget as f64 * SEED_CHEAP_RATIO) > seed_used as f64;
    let limits = if raise {
        [
            input.limits[0].max(RAISED_LIMIT),
            input.limits[1].max(RAISED_LIMIT),
        ]
    } else {
        input.limits
    };
    // t=Path(...).with_name('iterative_tables.bin').read_bytes()
    // tables=[struct.unpack_from('<32f',t,128*i) for i in range(3)]
    let tables = iterative_tables();
    // init,trace=iterate(...,thresholds=th,...,limits=limits,...,tables=tables,history_flag=history_flag)
    let (initial, trace) = iterate(&IterateInput {
        mode: input.mode,
        rate: input.rate,
        units: input.units,
        seed_wl: input.seed_wl,
        thresholds: &th,
        score: input.score,
        mask: input.mask,
        limits: &limits,
        floors: input.floors,
        spectrum: input.spectrum,
        multipliers: input.multipliers,
        families: input.families,
        geometry: input.geometry,
        budget: input.budget,
        base: input.base,
        tables: &tables,
        cache: None,
        history_flag,
    })?;
    // return dict(category=...,limit=...,begin=...,th=th,limits=limits,initial=init,trace=trace,final=trace[-1])
    Ok(Iterative {
        category: seeded.category,
        limit: seeded.limit,
        begin: seeded.begin,
        thresholds: th,
        limits,
        initial,
        trace,
    })
}
