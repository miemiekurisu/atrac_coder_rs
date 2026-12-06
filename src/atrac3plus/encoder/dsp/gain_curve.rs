//! Port of native_gain_curve_r85.py: the candidate port of native 0x29bdd0 and
//! its helpers, finite mode-2 only, with every constant taken from the live
//! image blob rather than a recorded reference.
//!
//! The frozen module header (native_gain_curve_r85.py:1-2) states its own
//! scope: no reference data in production, independent numerical verification
//! required.  This port mirrors that scope exactly.  The two extra reference
//! parameters `flag` and `other` (native_gain_curve_r85.py:12, defaulting to 0)
//! are never read in the function body, so the Rust signature omits them and
//! this comment records the omission instead of inventing uses for them.
//!
//! The three nested Python functions (`segments`, `check`, `scan`) become plain
//! module-private functions with an explicit [`Working`] state struct, which is
//! what their `nonlocal n` declaration makes them at the bytecode level.

use std::sync::OnceLock;

use super::constants;
use super::gain_candidates::{b_bits, cell_get, cell_put, f_bits, peak_at, Cells};
use super::gain_envelope::normalize_clip;
use super::gain_schedule::{
    max_slice, py_cmp, py_div, py_max, py_min, py_window, reference_peak, transitions,
};
use super::transcendental::{ldexp, scaled_log};
use crate::atrac3plus::encoder::error::{self, EncoderResult};
use crate::atrac3plus::encoder::tables;
use crate::atrac3plus::encoder::value::truncate_int;

/// `LENGTH`, the `struct.unpack_from('<11i', C)` word count at L10.
pub const LENGTH_CELLS: usize = 11;

/// The `gain_curve_constants.bin` block (L9-10).  The eleven `LENGTH` entries
/// are binary32-free int32 words; the six scalars are binary32 widened into the
/// double working domain, and `LOG2E` is the one true double.
#[derive(Clone, Copy, Debug)]
pub struct CurveConstants {
    /// `LENGTH`: per-segment-class minimum span, indexed by `cat = x*4 + y`.
    pub length: [i64; LENGTH_CELLS],
    /// `ZERO`: unpacked by the frozen module but never referenced.  It is kept
    /// so the 76-byte layout stays auditable in one place.
    #[allow(dead_code)]
    pub zero: f64,
    /// `ONE_OVER32`: the mean window divisor.
    pub one_over_32: f64,
    /// `RELAX`: the phase-one threshold multiplier for a closed segment end.
    pub relax: f64,
    /// `FIVE`: the low-peak guard on the level-one rejection.
    pub five: f64,
    /// `PEAK100`: the primary peak guard on the level-one rejection.
    pub peak100: f64,
    /// `FLOOR`: the scan running-maximum seed.
    pub floor: f64,
    /// `LOG2E`: log2 scale factor.
    pub log2e: f64,
}

/// Read the curve constant block once out of the embedded table blob.
pub fn curve_constants() -> EncoderResult<CurveConstants> {
    static CACHE: OnceLock<EncoderResult<CurveConstants>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let raw = tables::blob(tables::GAIN_CURVE_CONSTANTS_BIN);
            if raw.len() != 76 {
                return Err(error::value("gain curve constant block"));
            }
            let mut length = [0i64; LENGTH_CELLS];
            for (slot, item) in length.iter_mut().enumerate() {
                *item = i64::from(constants::int_at(raw, slot * 4));
            }
            Ok(CurveConstants {
                length,
                zero: f64::from(constants::float_at(raw, 44)),
                one_over_32: f64::from(constants::float_at(raw, 48)),
                relax: f64::from(constants::float_at(raw, 52)),
                five: f64::from(constants::float_at(raw, 56)),
                peak100: f64::from(constants::float_at(raw, 60)),
                floor: f64::from(constants::float_at(raw, 64)),
                log2e: constants::double_at(raw, 68),
            })
        })
        .clone()
}

/// `LENGTH[cat]`: a tuple index, so an out-of-domain class raises rather than
/// defaulting.  With `x, y` in `{0, 1, 2}` the product `x*4 + y` stays inside
/// the eleven entries, which is what lets `scan` hoist this read.
fn length_of(block: &CurveConstants, category: i64) -> EncoderResult<i64> {
    u64::try_from(category)
        .ok()
        .and_then(|slot| {
            block
                .length
                .get(usize::try_from(slot).unwrap_or(usize::MAX))
        })
        .copied()
        .ok_or_else(|| error::index_owned("tuple index out of range".to_owned()))
}

/// One accepted segment edit, the `(s, e, k, m, ratio)` tuple the reference
/// appends to `edits` (L39) and returns at L77.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CurveEdit {
    /// `s`: inclusive curve start.
    pub start: i64,
    /// `e`: exclusive curve end.
    pub end: i64,
    /// `k`: the accepted exponent level.
    pub level: i64,
    /// `m`: the segment peak the level was measured against.
    pub peak: f64,
    /// `ratio`: the compensated ratio that produced the level.
    pub ratio: f64,
}

/// `F(B(x))`: round a double through the binary32 image domain.
fn round_binary32(value: f64) -> EncoderResult<f64> {
    f_bits(b_bits(value)?)
}

/// `max(FLOOR, *sequence)`: the fold seeds with `FLOOR` and keeps the first
/// maximum, which also makes an empty slice return `FLOOR` instead of raising.
fn max_from(first: f64, rest: &[f64]) -> f64 {
    rest.iter().fold(
        first,
        |best, &value| {
            if value > best {
                value
            } else {
                best
            }
        },
    )
}

/// The mutable closure state of the reference body: `c`, `delta`, the `nonlocal
/// n` counter, and the two lists the closures append to.
struct Working {
    /// `c`: the working copy of the merged curve.
    curve: Vec<i64>,
    /// `delta`: 33 adjacent differences, the last pinned to zero.
    delta: Cells,
    /// `n`: the live transition count.
    transitions: i64,
    /// `edits`: accepted edits in discovery order.
    edits: Vec<CurveEdit>,
    /// `revisit`: the (start, end, peak, class) regions queued for phase two.
    revisit: Vec<(i64, i64, f64, i64)>,
}
/// `segments()` (native_gain_curve_r85.py:21-27): one segment's boundaries,
/// class and boundary reference.  The reference yields lazily and the driver
/// interleaves its own budget test with each item, so this port materialises
/// exactly one segment per call and lets the caller decide when to stop.
///
/// `edges` and `types` are the L15 vectors and `index` is the `enumerate`
/// counter, so `end` is `edges[index + 1]`: the `zip(edges, edges[1:])` the
/// reference walks never yields an index whose successor is missing.
fn segment(
    edges: &[i64],
    types: &[i64],
    raw: &[f64],
    reverse_ref: f64,
    first_ref: f64,
    block: &CurveConstants,
    index: i64,
) -> EncoderResult<(i64, i64, i64, f64, i64)> {
    let slot = usize::try_from(index).ok();
    let missing = || error::index_owned("list index out of range".to_owned());
    let start = *slot.and_then(|slot| edges.get(slot)).ok_or_else(missing)?;
    let end = *slot
        .and_then(|slot| slot.checked_add(1))
        .and_then(|slot| edges.get(slot))
        .ok_or_else(missing)?;
    // `x,y=types[i:i+2]`: slice and then unpack, so a short tail is an unpack
    // error rather than an index error.
    let unpacked = || error::value_owned("not enough values to unpack".to_owned());
    let class = *slot.and_then(|slot| types.get(slot)).ok_or_else(unpacked)?;
    let end_type = *slot
        .and_then(|slot| slot.checked_add(1))
        .and_then(|slot| types.get(slot))
        .ok_or_else(unpacked)?;
    let category = class * 4 + end_type;
    let reference = if class == 1 {
        if end_type == 2 {
            py_min(peak_at(raw, start)?, peak_at(raw, end - 1)?)
        } else {
            peak_at(raw, start)?
        }
    } else if class == 2 {
        if end_type == 2 {
            peak_at(raw, end - 1)?
        } else if end_type == 0 {
            reverse_ref
        } else {
            max_from(block.floor, py_window(raw, start, end.min(32)))
        }
    } else if end_type == 1 {
        first_ref
    } else if end_type == 2 {
        peak_at(raw, end - 1)?
    } else {
        max_from(block.floor, py_window(raw, start, end.min(32)))
    };
    Ok((start, end, category, reference, end_type))
}

/// `check` (native_gain_curve_r85.py:28-43): measure one candidate run in the
/// exponent-compensated domain and commit it while the budget allows.
#[allow(clippy::too_many_arguments)]
fn check(
    block: &CurveConstants,
    raw: &[f64],
    record: &[i64],
    mean: f64,
    flagval: f64,
    work: &mut Working,
    start: i64,
    end: i64,
    peak: f64,
    category: i64,
) -> EncoderResult<()> {
    if !(0 < start && start <= 32 && end > start && work.transitions < 7) {
        return Ok(());
    }
    // 29c430: both boundary ratios in exponent-compensated domain.  The left
    // ratio and its division are the first statement in the reference, so the
    // right ratio is only measured once the left one is a number.
    let left = py_div(
        round_binary32(ldexp(
            peak_at(raw, start - 1)?,
            cell_get(&work.curve, start - 1)?,
        )?)?,
        ldexp(peak, cell_get(&work.curve, start)?)?,
    )?;
    let right = if end <= 32 {
        py_div(
            round_binary32(ldexp(peak_at(raw, end)?, cell_get(&work.curve, end)?)?)?,
            ldexp(peak, cell_get(&work.curve, end - 1)?)?,
        )?
    } else {
        py_div(peak_at(raw, end)?, peak)?
    };
    let ratio = round_binary32(py_div(py_min(round_binary32(left)?, right), flagval)?)?;
    let mut level = truncate_int(scaled_log(ratio, block.log2e)?);
    if category == 0 && 2.0 * peak > mean {
        level = 0;
    }
    if level == 1 && peak < block.five && f_bits(cell_get(record, 18)?)? > block.peak100 {
        level = 0;
    }
    if level > 0 {
        let flat_left = i64::from(cell_get(&work.delta, start - 1)? == 0);
        let flat_right = i64::from(end <= 32 && cell_get(&work.delta, end - 1)? == 0);
        let count = work.transitions + flat_left + flat_right;
        if count <= 7 {
            work.edits.push(CurveEdit {
                start,
                end,
                level,
                peak,
                ratio,
            });
            work.transitions = count;
            let stop = end.min(33);
            let mut slot = start;
            while slot < stop {
                let current = cell_get(&work.curve, slot)?;
                cell_put(&mut work.curve, slot, current + level)?;
                slot += 1;
            }
            let step_left = cell_get(&work.curve, start - 1)? - cell_get(&work.curve, start)?;
            cell_put(&mut work.delta, start - 1, step_left)?;
            if end <= 32 {
                let step_right = cell_get(&work.curve, end - 1)? - cell_get(&work.curve, end)?;
                cell_put(&mut work.delta, end - 1, step_right)?;
            }
        }
    }
    // L43 sits one indent level out of `if k > 0`, so a run whose level was
    // rejected is still queued for phase two whenever it is long enough.
    if work.transitions < 7 && start < 32 && end - start > 7 {
        work.revisit
            .push((start, end, peak, if level > 0 { 9 } else { category }));
    }
    Ok(())
}

/// `scan` (native_gain_curve_r85.py:44-53): cut one segment into the candidate
/// runs that stay at or under its boundary reference.
fn scan(
    block: &CurveConstants,
    raw: &[f64],
    first: i64,
    beyond: i64,
    category: i64,
    reference: f64,
    threshold: f64,
    partial: bool,
) -> EncoderResult<Vec<(i64, i64, f64)>> {
    // `LENGTH[cat]` is the leftmost operand of both span tests (L49, L52) and
    // L52 always evaluates it, so one up-front read keeps both the value and
    // the raise order.  `cat = x*4 + y` with x, y in {0,1,2} keeps the class
    // inside the eleven entries, so this read cannot raise at all.
    let minimum = length_of(block, category)?;
    let mut candidates = Vec::new();
    let mut start = first;
    let mut end = first;
    let mut peak = block.floor;
    let mut index = first;
    while index < beyond {
        let value = peak_at(raw, index)?;
        if threshold * value <= reference {
            end += 1;
            peak = py_max(peak, value);
        } else {
            if end - start > minimum && 0 < start && start <= 32 {
                candidates.push((start, end, peak));
            }
            start = index + 1;
            end = index + 1;
            peak = block.floor;
            if end > 32 {
                break;
            }
        }
        index += 1;
    }
    if end - start > minimum
        && 0 < start
        && start <= 32
        && (!partial || (start, end) != (first, beyond))
    {
        candidates.push((start, end, peak));
    }
    Ok(candidates)
}

/// `correction` (native_gain_curve_r85.py:12-77): the native 0x29bdd0 mode-2
/// gain-curve correction.  Returns the `(curve, hist, histflag, edits)` tuple.
#[allow(clippy::too_many_arguments)]
pub fn correction(
    raw: &[f64],
    curve: &[i64],
    record: &[i64],
    band: i64,
    first_ref: f64,
    reverse_ref: f64,
    reverse_after: f64,
    mode: i64,
    skip: i64,
) -> EncoderResult<(Vec<i64>, f64, i64, Vec<CurveEdit>)> {
    let block = curve_constants()?;
    // 29c230: construct segments, delta and rightmost transition.
    let mut delta: Cells = curve.windows(2).map(|pair| pair[0] - pair[1]).collect();
    delta.push(0);
    let cuts: Vec<i64> = delta
        .iter()
        .take(32)
        .enumerate()
        .filter(|(_, difference)| **difference != 0)
        .map(|(index, _)| i64::try_from(index).unwrap_or(i64::MAX) + 1)
        .collect();
    let mut edges = Vec::with_capacity(cuts.len() + 2);
    edges.push(0);
    edges.extend_from_slice(&cuts);
    edges.push(64);
    let mut types = Vec::with_capacity(cuts.len() + 2);
    types.push(0);
    for cut in &cuts {
        types.push(if cell_get(&delta, cut - 1)? > 0 { 1 } else { 2 });
    }
    types.push(0);
    let mut last = if cuts.is_empty() {
        0
    } else {
        cuts[cuts.len() - 1] - 1
    };
    let mut work = Working {
        curve: curve.to_vec(),
        delta,
        transitions: i64::try_from(cuts.len()).unwrap_or(i64::MAX),
        edits: Vec::new(),
        revisit: Vec::new(),
    };
    let flagval = f_bits(cell_get(record, 21)?)?;
    let total = py_window(raw, 0, 32)
        .iter()
        .fold(0.0_f64, |total, value| total + value);
    let mean = round_binary32(total * block.one_over_32)?;
    // `tuple(max(raw[i:i+2]) for i in range(0,36,2) for _ in (0,1))`: the slice
    // clamps instead of raising, and `max` over one iterable keeps the first
    // maximum, which is exactly the fold `max_slice` performs.
    let mut pairs: Vec<f64> = Vec::with_capacity(36);
    let mut index = 0_i64;
    while index < 36 {
        let best = max_slice(py_window(raw, index, index + 2))?;
        pairs.push(best);
        pairs.push(best);
        index += 2;
    }
    let mut history_peak = reference_peak(raw, &pairs, &work.curve, reverse_after, band, flagval)?;
    let mut history_flag = 0_i64;
    // skip is the curve-edit bypass argument at 29be68, distinct from reverse skip.
    if mode < 2 || skip != 0 || work.transitions >= 7 {
        return Ok((
            normalize_clip(&work.curve)?.0,
            history_peak,
            history_flag,
            Vec::new(),
        ));
    }
    let edge_count = i64::try_from(edges.len()).unwrap_or(i64::MAX);
    let mut position = 0_i64;
    while position + 1 < edge_count {
        let (start_edge, end_edge, category, reference, end_type) = segment(
            &edges,
            &types,
            raw,
            reverse_ref,
            first_ref,
            &block,
            position,
        )?;
        if work.transitions >= 7 {
            break;
        }
        position += 1;
        if end_edge - start_edge <= length_of(&block, category)? {
            continue;
        }
        let threshold = round_binary32(flagval * if end_type != 0 { block.relax } else { 2.0 })?;
        let found = scan(
            &block, raw, start_edge, end_edge, category, reference, threshold, false,
        )?;
        for (start, end, peak) in found {
            check(
                &block, raw, record, mean, flagval, &mut work, start, end, peak, category,
            )?;
        }
    }
    // 29c870: revisit longest subinterval up to 3 times per initially found
    // region.  `range(min(3,7-n))` is built once per outer region, so the levels
    // accepted inside a round never shorten the remaining rounds of that region.
    let initial = std::mem::take(&mut work.revisit);
    for (mut start_edge, mut end_edge, mut reference, mut category) in initial {
        let rounds = (3_i64).min(7 - work.transitions);
        let mut round = 0_i64;
        while round < rounds {
            work.revisit.clear();
            let threshold = round_binary32(2.0 * flagval)?;
            let found = scan(
                &block, raw, start_edge, end_edge, category, reference, threshold, true,
            )?;
            for (start, end, peak) in found {
                check(
                    &block, raw, record, mean, flagval, &mut work, start, end, peak, category,
                )?;
            }
            if work.revisit.is_empty() {
                break;
            }
            // `max(revisit,key=lambda t:t[1]-t[0])` keeps the first longest run.
            let mut widest = (0_usize, i64::MIN);
            for (position, entry) in work.revisit.iter().enumerate() {
                let span = entry.1 - entry.0;
                if span > widest.1 {
                    widest = (position, span);
                }
            }
            let entry = work.revisit[widest.0];
            start_edge = entry.0;
            end_edge = entry.1;
            reference = entry.2;
            category = entry.3;
            round += 1;
        }
    }
    for entry in &work.edits {
        if entry.end > 32 && entry.start - 1 >= last && entry.peak < history_peak {
            history_peak = entry.peak;
            last = entry.start - 1;
            history_flag = 1;
        }
    }
    let (mut out, mut count) = normalize_clip(&work.curve)?;
    if count > 7 {
        // `sorted(edits,key=lambda t:t[1]-t[0]+t[4])`: Python's sort is stable
        // and a NaN key compares unordered, so the ordering uses the CPython
        // comparison primitive rather than `total_cmp`.
        let mut ordered = work.edits.clone();
        ordered.sort_by(|left, right| {
            py_cmp(
                (left.end - left.start) as f64 + left.ratio,
                (right.end - right.start) as f64 + right.ratio,
            )
        });
        for entry in &ordered {
            let mut reverted = out.clone();
            let stop = entry.end.min(33);
            let mut slot = entry.start;
            while slot < stop {
                let current = cell_get(&reverted, slot)?;
                cell_put(&mut reverted, slot, current - entry.level)?;
                slot += 1;
            }
            out = reverted;
            count = transitions(&out);
            if count <= 7 {
                break;
            }
        }
        out = normalize_clip(&out)?.0;
    }
    Ok((out, history_peak, history_flag, work.edits))
}
