//! Port of native_gain_schedule.py: the observed mode 2 of native 0x299de0,
//! the gain candidate scheduler that sits between the detector front and the
//! envelope writer.
//!
//! The frozen module documents its own scope at native_gain_schedule.py:1-6:
//! finite float32 peaks, positive history, no per-sample reference records and
//! no recorded scan call log.  This port keeps exactly that scope and adds
//! nothing: the two scanner calls, the four scanner pointer tuples and the
//! sixteen history cells are reproduced from the frozen source, and the
//! curve-correction layer it defers to is [`super::gain_curve`].
//!
//! Two ordering rules from the frozen source are load bearing and are
//! reproduced literally rather than "simplified":
//!
//! * the 0x29aa13 extra candidate at native_gain_schedule.py:98-102 tests
//!   `if fp and fp[-1]==31`, so a *non-empty* forward position list whose last
//!   entry is not 31 falls through to the `elif`, and
//! * `history_reverse_total` is committed from `sum(rl)` at
//!   native_gain_schedule.py:113 *before* `apply_reverse_limit` rewrites the
//!   level at :116, so a capped level still charges the original value to the
//!   history total.
//!
//! This module also owns the CPython semantics helpers shared with
//! [`super::gain_curve`]: true division, `max`/`min` first-maximum tie
//! behaviour, CPython slice clamping and the float ordering used by `sorted`.

use std::sync::OnceLock;

use super::constants;
use super::gain_candidate_history::{edit_forward, BaseHistory};
use super::gain_candidates::{
    b_bits, backward, candidate_windows, cell_get, cell_put, f_bits, forward, i_cell, peak_at,
    slice_cells, BackwardPtr, Cells, ForwardPtr,
};
use super::gain_curve::{correction, CurveEdit};
use super::gain_detector_front::FrontPeak;
use super::gain_envelope::{compensated_peak, emit_records, merge_curve, CURVE_POINTS};
use super::gain_overflow::{reset_overflow, INTERNAL_STATUS};
use super::transcendental::scaled_log;
use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::error::{self, EncoderResult};
use crate::atrac3plus::encoder::tables;
use crate::atrac3plus::encoder::value::truncate_int;

/// `h=[0]*38` in `initial_history` and `next_history` (L144/L154).
pub const HISTORY_CELLS: usize = 38;
/// `[0]*22`, the fresh scan record handed to all four scanner calls
/// (native_gain_schedule.py:87, :95, :105, :110).
const SCAN_RECORD_CELLS: usize = 22;

/// `M15,M175,METRIC_LIMIT,HIST_LIMIT,MAXPCM,M16,LOG2E`, the
/// `struct.unpack('<6fd', gain_schedule_constants.bin)` block (L14).  The six
/// image words are binary32 scalars widened to the double working domain.
#[derive(Clone, Copy, Debug)]
pub struct ScheduleConstants {
    /// `M15`: forward slack and the band zero compounding factor.
    pub m15: f64,
    /// `M175`: reverse reference ratio.
    pub m175: f64,
    /// `METRIC_LIMIT`: reverse scan preconditions.
    pub metric_limit: f64,
    /// `HIST_LIMIT`: peak history trigger used twice.
    pub hist_limit: f64,
    /// `MAXPCM`: full scale numerator of the forward budget.
    pub max_pcm: f64,
    /// `M16`: reverse level cap gate multiplier.
    pub m16: f64,
    /// `LOG2E`: log2 scale factor.
    pub log2e: f64,
}

/// Read the schedule constant block once out of the embedded table blob.
pub fn schedule_constants() -> EncoderResult<ScheduleConstants> {
    static CACHE: OnceLock<EncoderResult<ScheduleConstants>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let raw = tables::blob(tables::GAIN_SCHEDULE_CONSTANTS_BIN);
            if raw.len() != 32 {
                return Err(error::value("gain schedule constant block"));
            }
            Ok(ScheduleConstants {
                m15: f64::from(constants::float_at(raw, 0)),
                m175: f64::from(constants::float_at(raw, 4)),
                metric_limit: f64::from(constants::float_at(raw, 8)),
                hist_limit: f64::from(constants::float_at(raw, 12)),
                max_pcm: f64::from(constants::float_at(raw, 16)),
                m16: f64::from(constants::float_at(raw, 20)),
                log2e: constants::double_at(raw, 24),
            })
        })
        .clone()
}

/// CPython true division.  `/` raises `ZeroDivisionError` before the value is
/// ever used, so a zero denominator is an error rather than an infinity.  The
/// frozen sources divide by image-derived peaks at
/// native_gain_schedule.py:25, native_gain_schedule.py:99 and
/// native_gain_curve_r85.py:32-33, which makes the failure reachable.
pub(crate) fn py_div(numerator: f64, denominator: f64) -> EncoderResult<f64> {
    if denominator == 0.0 {
        return Err(error::zero_owned("division by zero".to_owned()));
    }
    Ok(numerator / denominator)
}

/// `max(sequence)` over a numeric window: the empty window raises with the
/// verbatim CPython message, and a tie keeps the *first* maximal element
/// (native_gain_schedule.py:22, :33, :134, native_seed_sharing.py:61).
pub(crate) fn max_slice<T: PartialOrd + Copy>(values: &[T]) -> EncoderResult<T> {
    let mut remaining = values.iter();
    let Some(&first) = remaining.next() else {
        return Err(error::value_owned(
            "max() arg is an empty sequence".to_owned(),
        ));
    };
    Ok(remaining.fold(
        first,
        |best, &value| {
            if value > best {
                value
            } else {
                best
            }
        },
    ))
}

/// `min(sequence)` over a numeric window; see [`max_slice`] for the fold and
/// the empty-window message (native_seed_sharing.py:61).
pub(crate) fn min_slice<T: PartialOrd + Copy>(values: &[T]) -> EncoderResult<T> {
    let mut remaining = values.iter();
    let Some(&first) = remaining.next() else {
        return Err(error::value_owned(
            "min() arg is an empty sequence".to_owned(),
        ));
    };
    Ok(remaining.fold(
        first,
        |best, &value| {
            if value < best {
                value
            } else {
                best
            }
        },
    ))
}

/// CPython list slicing clamped to `[0, len]`: both bounds clamp, and an
/// inverted range yields the empty window.  Used for every `raw[a:b]` and
/// `pair[a:b]` read so a data-driven bound behaves like the reference.
pub(crate) fn py_window(values: &[f64], start: i64, stop: i64) -> &[f64] {
    let length = i64::try_from(values.len()).unwrap_or(i64::MAX);
    let clamp = |index: i64| {
        let index = if index < 0 { index + length } else { index };
        index.clamp(0, length)
    };
    let first = clamp(start);
    let last = clamp(stop).max(first);
    &values[first as usize..last as usize]
}

/// CPython `min(a, b)`: the fold compares `item < best`, so a NaN operand
/// keeps the *first* argument.  `f64::min` does the opposite.  Numeric types
/// share one shape because the frozen sources call it on floats
/// (native_gain_schedule.py:103) and on scale factor integers
/// (native_seed_sharing.py:70) alike.
pub(crate) fn py_min<T: PartialOrd>(left: T, right: T) -> T {
    if right < left {
        right
    } else {
        left
    }
}

/// CPython `max(a, b)`; see [`py_min`] for the NaN rationale.  The frozen
/// sources call it on floats (native_seed_sharing.py:47, :52, :57) and on
/// integers (native_seed_sharing.py:47) under the same shape.
pub(crate) fn py_max<T: PartialOrd>(left: T, right: T) -> T {
    if right > left {
        right
    } else {
        left
    }
}

/// The ordering used by `sorted(...)`: CPython compares with `<` and never
/// with a total order, so NaN compares equal to everything and the sort stays
/// stable.  `f64::total_cmp` would reorder the curve edits at
/// native_gain_curve_r85.py:71.
pub(crate) fn py_cmp(left: f64, right: f64) -> std::cmp::Ordering {
    if left < right {
        std::cmp::Ordering::Less
    } else if right < left {
        std::cmp::Ordering::Greater
    } else {
        std::cmp::Ordering::Equal
    }
}

/// `sum(a!=b for a,b in zip(curve,curve[1:]))`, the transition count used by
/// the emission gate (native_gain_schedule.py:74,
/// native_gain_curve_r85.py:74).
pub(crate) fn transitions(curve: &[i64]) -> i64 {
    curve
        .windows(2)
        .map(|pair| i64::from(pair[0] != pair[1]))
        .sum()
}

/// Indexed read of a float tuple.  `REFERENCE_THRESHOLDS` is a `tuple`, so a
/// negative index wraps but an out-of-range read raises
/// `tuple index out of range` rather than clamping (native_gain_schedule.py:135).
fn tuple_at_f64(values: &[f64], index: i64) -> EncoderResult<f64> {
    let length = i64::try_from(values.len()).unwrap_or(i64::MAX);
    let slot = if index < 0 { index + length } else { index };
    usize::try_from(slot)
        .ok()
        .and_then(|slot| values.get(slot))
        .copied()
        .ok_or_else(|| error::index_owned("tuple index out of range".to_owned()))
}

/// `records(k,rec)` (L16): the position and level cells of a scan record.
pub fn records(count: i64, record: &[i64]) -> (Cells, Cells) {
    (
        slice_cells(record, 1, 1 + count),
        slice_cells(record, 8, 8 + count),
    )
}

/// `log_gain(r)` (L18): the log2-domain gain through the x87 `scaled_log` port.
pub fn log_gain(ratio: f64) -> EncoderResult<f64> {
    scaled_log(ratio, schedule_constants()?.log2e)
}

/// `REFERENCE_THRESHOLDS` (L130): the `struct.unpack('<16f',
/// gain_reference_thresholds.bin)` tuple, read from the embedded blob.
pub fn reference_thresholds() -> EncoderResult<Vec<f64>> {
    static CACHE: OnceLock<EncoderResult<Vec<f64>>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let raw = tables::blob(tables::GAIN_REFERENCE_THRESHOLDS_BIN);
            if raw.len() != 64 {
                return Err(error::value("gain reference threshold block"));
            }
            Ok((0..16)
                .map(|index| f64::from(constants::float_at(raw, index * 4)))
                .collect())
        })
        .clone()
}
/// `first_controls` (L20-29): the forward scanner arguments.
///
/// Returns the `(n, ref, late, threshold, cap, total)` the caller unpacks at
/// native_gain_schedule.py:85.
#[allow(clippy::too_many_arguments)]
pub fn first_controls(
    detector: &FrontPeak,
    history: &[i64],
    flag: f64,
    band: i64,
    config: i64,
    base: &BaseHistory,
) -> EncoderResult<(i64, f64, f64, f64, i64, i64)> {
    let constants = schedule_constants()?;
    // L21 rebuilds all three peak views even though only `pair` is read here;
    // the call is reproduced literally, IndexError surface included.
    let views = candidate_windows(&detector.window, &detector.pairs)?;
    let p1 = max_slice(py_window(&views.pair, 0, 16))?;
    let p2 = max_slice(py_window(&views.pair, 16, 32))?;
    let prior = f_bits(cell_get(history, 29)?)?;
    let late = if prior > constants.m15 * p1 || (prior > p1 && constants.m15 * p1 < p2) {
        p1
    } else {
        prior
    };
    let reference = if cell_get(history, 0)? > 0 {
        prior
    } else {
        late
    };
    let cap = truncate_int(log_gain(py_div(
        constants.max_pcm,
        f_bits(cell_get(history, 28)?)?,
    )?)?);
    // L26: max([6,*h[8:8+h[0]]])-6 stays in the integer domain and keeps the
    // first maximum, which is what the CPython fold does.
    let stored = slice_cells(history, 8, 8 + cell_get(history, 0)?);
    let total = stored
        .iter()
        .fold(6i64, |best, &value| if value > best { value } else { best })
        - 6;
    let mut threshold = f64::from(f32r(flag * constants.m15));
    if config < 27 && band == 0 && base.metric >= constants.hist_limit {
        threshold = f64::from(f32r(threshold * constants.m15));
    }
    Ok((
        detector.peak_index.min(32),
        reference,
        late,
        threshold,
        cap,
        total,
    ))
}

/// `reverse_controls` (L31-37): the backward scanner start index, reference and
/// initial-candidate skip flag.
pub fn reverse_controls(detector: &FrontPeak) -> EncoderResult<(i64, f64, i64)> {
    let constants = schedule_constants()?;
    let views = candidate_windows(&detector.window, &detector.pairs)?;
    let lower = max_slice(py_window(&views.raw, 32, 48))?;
    let upper = max_slice(py_window(&views.raw, 48, 64))?;
    let prior = max_slice(py_window(&views.pair, 16, 32))?;
    let mut reference = if upper >= lower && upper <= constants.m175 * lower {
        upper
    } else {
        lower
    };
    let skip = reference > constants.m175 * prior;
    if skip {
        reference = prior;
    }
    Ok((detector.early_index, reference, i64::from(skip)))
}

/// `reverse_cap` (L39): the remaining level budget handed to the backward scan.
pub fn reverse_cap(forward_levels: &[i64], history: &[i64]) -> EncoderResult<i64> {
    Ok(6 + i64::min(
        0,
        forward_levels.iter().sum::<i64>() + i_cell(cell_get(history, 16)?)
            - i_cell(cell_get(history, 17)?),
    ))
}

/// `reverse_limit_level` (L41-49): the 0x29b485..0x29b525 scalar gate.
///
/// The frozen `isinstance(band_limit,int)` test is a Python type guard; with an
/// `i64` parameter it is structural here, so only the observable `0..=16` range
/// check remains.
#[allow(clippy::too_many_arguments)]
pub fn reverse_limit_level(
    band: i64,
    band_limit: i64,
    forward_count: i64,
    reverse_count: i64,
    level: i64,
    first_quarter: f64,
    second_quarter: f64,
    prior: f64,
    scan_max: f64,
) -> EncoderResult<i64> {
    let constants = schedule_constants()?;
    if !(0..=16).contains(&band_limit) {
        return Err(error::value("native gain band cutoff required"));
    }
    if band >= band_limit || forward_count != 0 || reverse_count != 1 || level <= 4 {
        return Ok(level);
    }
    if prior > constants.m16 * first_quarter
        && prior > constants.m16 * second_quarter
        && scan_max >= constants.hist_limit
    {
        return Ok(4);
    }
    Ok(level)
}

/// `apply_reverse_limit` (L51-65): the gated reverse level writeback, applied
/// after the history total has already been committed.
#[allow(clippy::too_many_arguments)]
pub fn apply_reverse_limit(
    forward_positions: &[i64],
    reverse_positions: &[i64],
    reverse_levels: &[i64],
    raw: &[f64],
    pair: &[f64],
    band: i64,
    band_limit: i64,
) -> EncoderResult<Cells> {
    if !(0..=16).contains(&band_limit) {
        return Err(error::value("native gain band cutoff required"));
    }
    // L59 is one short-circuit `or` chain: rl[0] is only read when every
    // preceding test is false, so an empty level record is legal there.
    if band >= band_limit
        || !forward_positions.is_empty()
        || reverse_positions.len() != 1
        || cell_get(reverse_levels, 0)? <= 4
    {
        return Ok(reverse_levels.to_vec());
    }
    let position = cell_get(reverse_positions, 0)?;
    if !(1..=32).contains(&position) {
        return Err(error::value(
            "reverse candidate position outside scanner domain",
        ));
    }
    let first_quarter = max_slice(py_window(raw, 32, 48))?;
    let second_quarter = max_slice(py_window(raw, 48, 64))?;
    let prior = peak_at(pair, position - 1)?;
    let scan_max = max_slice(py_window(raw, position + 1, position + 32))?;
    Ok(vec![reverse_limit_level(
        band,
        band_limit,
        forward_positions.len() as i64,
        reverse_positions.len() as i64,
        cell_get(reverse_levels, 0)?,
        first_quarter,
        second_quarter,
        prior,
        scan_max,
    )?])
}

/// `finish_curve` (L67-77) plus the `result['final']` quadruple that
/// `next_history` unpacks at L151.
#[derive(Clone, Debug, PartialEq)]
pub struct EmittedCurve {
    /// `out`/`corrected`: the 33-point gain curve, or the all-zero recovery
    /// curve when the transition gate trips.
    pub curve: Vec<i64>,
    /// `pos` from `emit_records`.
    pub positions: Vec<i64>,
    /// `lev` from `emit_records`.
    pub levels: Vec<i64>,
    /// `compensated_peak(raw[:32], curve)`, committed to history cell 28.
    pub peak: f64,
}

/// `finish_curve` (L67-77): final curve emission, including the >7 transition
/// fallback that reports the native internal status 0x8e.
pub fn finish_curve(corrected: &[i64], window: &[f64]) -> EncoderResult<(EmittedCurve, i64)> {
    if corrected.len() != CURVE_POINTS {
        return Err(error::value("curve geometry"));
    }
    if transitions(corrected) > 7 {
        return Ok((
            EmittedCurve {
                curve: vec![0i64; CURVE_POINTS],
                positions: Vec::new(),
                levels: Vec::new(),
                peak: max_slice(py_window(window, 0, 32))?,
            },
            INTERNAL_STATUS,
        ));
    }
    let (positions, levels) = emit_records(corrected)?;
    Ok((
        EmittedCurve {
            curve: corrected.to_vec(),
            positions,
            levels,
            peak: compensated_peak(py_window(window, 0, 32), corrected)?,
        },
        0,
    ))
}

/// `reference_peak` (L132-140): the 0x29c230 -> 0x29cb50 reference prior to
/// index clipping.
///
/// `native_gain_curve_r85.py:16` calls it with a synthetic detector record
/// (`{'window': raw, 'pairs': ...}`), so the two peak views are explicit
/// arguments here instead of a detector borrow.
pub fn reference_peak(
    window: &[f64],
    pairs: &[f64],
    curve: &[i64],
    reverse_after: f64,
    band: i64,
    flag: f64,
) -> EncoderResult<f64> {
    let views = candidate_windows(window, pairs)?;
    let p1 = max_slice(py_window(&views.pair, 0, 16))?;
    let p2 = max_slice(py_window(&views.pair, 16, 32))?;
    let peak = py_max(p1, p2);
    let threshold = f64::from(f32r(tuple_at_f64(&reference_thresholds()?, band)? * flag));
    let deltas: Cells = curve.windows(2).map(|pair| pair[0] - pair[1]).collect();
    let positions: Vec<i64> = deltas
        .iter()
        .enumerate()
        .filter(|(_, delta)| **delta != 0)
        .map(|(index, _)| index as i64)
        .collect();
    let Some(&last) = positions.last() else {
        return Ok(if p2 < peak && threshold * p2 > peak {
            p2
        } else {
            peak
        });
    };
    let maximum = max_slice(py_window(&views.raw, last + 1, 33))?;
    let delta = cell_get(&deltas, last)?;
    if delta > 0 {
        return Ok(if last >= 16 || maximum > threshold * p2 {
            maximum
        } else {
            p2
        });
    }
    Ok(
        if last < 16 && reverse_after > threshold * p2 && maximum < threshold * p2 {
            p2
        } else {
            reverse_after
        },
    )
}

/// `initial_history` (L142-144): the verified initial subset of the previous
/// gain structure.  `B(4.0)` is evaluated once by the chained assignment.
pub fn initial_history() -> EncoderResult<Cells> {
    let mut history = vec![0i64; HISTORY_CELLS];
    let cell = b_bits(4.0)?;
    cell_put(&mut history, 18, cell)?;
    cell_put(&mut history, 28, cell)?;
    cell_put(&mut history, 29, cell)?;
    Ok(history)
}
/// The `debug` log entries pair a scanner address with whichever pointer tuple
/// that scanner returned (native_gain_schedule.py:89, :96, :106, :111).  Rust
/// needs a discriminated type for the two shapes; this adds no behaviour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanPointer {
    /// The `forward` quadruple `(first, total, cap, used)`.
    Forward(ForwardPtr),
    /// The `backward` triple `(used, cap, outref)`.
    Backward(BackwardPtr),
}

/// The `schedule` return dictionary (L128).
///
/// `final` is spelled `final_curve` because `final` is reserved; every other
/// field keeps the reference key.
#[derive(Clone, Debug, PartialEq)]
pub struct GainScheduleResult {
    /// `internal_status`: 0 or the native 0x8e overflow status.
    pub internal_status: i64,
    /// `history_reverse_total`: `sum(rl)` *before* the level writeback.
    pub history_reverse_total: i64,
    /// `reference_after`: the reverse reference published by the scanner.
    pub reference_after: f64,
    /// `forward`: the `(fp, fl)` pair after `edit_forward`.
    pub forward: (Cells, Cells),
    /// `reverse`: the `(rp, rl)` pair after `apply_reverse_limit`.
    pub reverse: (Cells, Cells),
    /// `calls`: the scanner call log, `(address, positions, levels)`.
    pub calls: Vec<(i64, Cells, Cells)>,
    /// `edited`: the `(fp, fl)` snapshot taken right after `edit_forward`.
    pub edited: (Cells, Cells),
    /// `debug`: the scanner pointer log.
    pub debug: Vec<(i64, ScanPointer)>,
    /// `final`: the emitted curve quadruple.
    pub final_curve: EmittedCurve,
    /// `corrected_history`: the curve correction reference rewrite.
    pub corrected_history: f64,
    /// `corrected_flag`: the curve correction rewrite flag.
    pub corrected_flag: i64,
    /// `curve_edits`: the accepted segment edits.
    pub curve_edits: Vec<CurveEdit>,
    /// `previous_count`: `h[27]`.
    pub previous_count: i64,
    /// `curve_bypass`: the 0x29be68 curve-edit bypass.
    pub curve_bypass: i64,
}

/// `max(a, b, c)` on three integers: CPython folds left and keeps the first
/// maximum (L125).
fn max3(first: i64, second: i64, third: i64) -> i64 {
    let mut best = first;
    if second > best {
        best = second;
    }
    if third > best {
        best = third;
    }
    best
}

/// `schedule` (L79-128): the observed mode 2 of native 0x299de0.
///
/// `coded_bands` and `feedback` are the keyword-only arguments of the frozen
/// signature.  The frozen module refuses a non-zero `feedback` outright rather
/// than silently running the mode-2 scheduler with a flipped rounding flag, and
/// this port keeps that refusal.
// `reverse_used = 0` below is a dead store in the frozen reference
// (native_gain_schedule.py:107 `if fp:rcap=reverse_cap(fl,h);rused=0`; no read of
// `rused` survives past L107, the only later use at L105 precedes it), so it is
// reproduced verbatim rather than elided.
#[allow(clippy::too_many_arguments)]
#[allow(unused_assignments)]
pub fn schedule(
    detector: &FrontPeak,
    history: &[i64],
    flag: f64,
    metric: f64,
    band: i64,
    config: i64,
    base: &BaseHistory,
    band_limit: i64,
    coded_bands: i64,
    feedback: i64,
) -> EncoderResult<GainScheduleResult> {
    if feedback != 0 {
        return Err(error::unported_owned(
            "alternative gain peak/history mode outside target stereo profile".to_owned(),
        ));
    }
    let constants = schedule_constants()?;
    let views = candidate_windows(&detector.window, &detector.pairs)?;
    let (raw, pair, quad) = (views.raw, views.pair, views.quad);
    let mut calls: Vec<(i64, Cells, Cells)> = Vec::new();
    let mut debug: Vec<(i64, ScanPointer)> = Vec::new();
    let (count, reference, late, threshold, cap, total) =
        first_controls(detector, history, flag, band, config, base)?;
    // R86: 29a329 reads prior +0x78; 29ba78 consumes first rounding flag.
    let (scanned, pointer, record) = forward(
        count,
        1,
        0,
        0,
        &raw,
        reference,
        late,
        threshold,
        feedback,
        ForwardPtr {
            first: cell_get(history, 30)?,
            total,
            cap,
            used: 0,
        },
        &[0i64; SCAN_RECORD_CELLS],
    )?;
    let first = pointer.first;
    let (mut forward_positions, mut forward_levels) = records(scanned, &record);
    calls.push((0x29a4d4, forward_positions.clone(), forward_levels.clone()));
    debug.push((0x29a4d4, ScanPointer::Forward(pointer)));
    let (positions, levels) = edit_forward(
        band,
        &forward_positions,
        &forward_levels,
        cap,
        i_cell(pointer.total),
        i_cell(pointer.used),
        base,
    );
    forward_positions = positions;
    forward_levels = levels;
    let edited = (forward_positions.clone(), forward_levels.clone());
    let mut reverse_capacity = reverse_cap(&forward_levels, history)?;
    let (start, reverse_reference, skip) = reverse_controls(detector)?;
    let reverse_threshold = f64::from(f32r(flag * constants.m175));
    let mut reverse_positions = Cells::new();
    let mut reverse_levels = Cells::new();
    let mut reverse_used = 0i64;
    let mut reference_after = reverse_reference;
    if !forward_positions.is_empty() || metric <= constants.metric_limit {
        let (scanned, pointer, record) = backward(
            start,
            2,
            forward_positions.len() as i64,
            0,
            skip,
            &pair,
            &raw,
            reverse_reference,
            reverse_threshold,
            feedback,
            BackwardPtr {
                used: 0,
                cap: reverse_capacity,
                outref: b_bits(reverse_reference)?,
            },
            &[0i64; SCAN_RECORD_CELLS],
        )?;
        let (positions, levels) = records(scanned, &record);
        reverse_positions = positions;
        reverse_levels = levels;
        reverse_used = pointer.used;
        reference_after = f_bits(pointer.outref)?;
        calls.push((0x29a8a7, reverse_positions.clone(), reverse_levels.clone()));
        debug.push((0x29a8a7, ScanPointer::Backward(pointer)));
    }
    // 0x29aa13: extra last-position candidate; ordinary flag=0.
    if !reverse_positions.is_empty()
        && skip != 0
        && peak_at(&raw, 32)? > reference_after * constants.m175
    {
        let extra = truncate_int(log_gain(py_div(peak_at(&raw, 32)?, reference_after)?)? + 0.5);
        if extra > 0 {
            if !forward_positions.is_empty() && forward_positions[forward_positions.len() - 1] == 31
            {
                forward_levels.pop();
                forward_levels.push(extra);
            } else if forward_positions.len() + reverse_positions.len() < 7 {
                forward_positions.push(31);
                forward_levels.push(extra);
            }
        }
    }
    if forward_positions.is_empty() {
        let second = f64::from(f32r(flag * constants.m15));
        let second = if band == 0 {
            f64::from(f32r(second * 2.0))
        } else {
            second
        };
        let (scanned, pointer, record) = forward(
            detector.peak_index.min(30),
            2,
            0,
            reverse_positions.len() as i64,
            &pair,
            reference,
            -1.0,
            second,
            feedback,
            ForwardPtr {
                first,
                total: reverse_used,
                cap: reverse_capacity,
                used: 0,
            },
            &[0i64; SCAN_RECORD_CELLS],
        )?;
        let (positions, levels) = records(scanned, &record);
        forward_positions = positions;
        forward_levels = levels;
        calls.push((0x29ab82, forward_positions.clone(), forward_levels.clone()));
        debug.push((0x29ab82, ScanPointer::Forward(pointer)));
        if !forward_positions.is_empty() {
            reverse_capacity = reverse_cap(&forward_levels, history)?;
            reverse_used = 0;
        }
    }
    if reverse_positions.is_empty() && metric <= constants.metric_limit {
        let second = if band == 0 {
            f64::from(f32r(reverse_threshold * 2.0))
        } else {
            reverse_threshold
        };
        let (scanned, pointer, record) = backward(
            start,
            4,
            forward_positions.len() as i64,
            0,
            skip,
            &quad,
            &raw,
            reverse_reference,
            second,
            feedback,
            BackwardPtr {
                used: 0,
                cap: reverse_capacity,
                outref: b_bits(reverse_reference)?,
            },
            &[0i64; SCAN_RECORD_CELLS],
        )?;
        let (positions, levels) = records(scanned, &record);
        reverse_positions = positions;
        reverse_levels = levels;
        reference_after = f_bits(pointer.outref)?;
        calls.push((0x29accd, reverse_positions.clone(), reverse_levels.clone()));
        debug.push((0x29accd, ScanPointer::Backward(pointer)));
    }
    // 29ad13 commits reverse total before 29b525 modifies curve candidates.
    let history_reverse_total = reverse_levels.iter().sum::<i64>();
    // 29b485..29b525: gated reverse level writeback.  The history total above
    // retains the original candidate level, including when the level is capped.
    reverse_levels = apply_reverse_limit(
        &forward_positions,
        &reverse_positions,
        &reverse_levels,
        &raw,
        &pair,
        band,
        band_limit,
    )?;
    let (curve, _, _) = merge_curve(
        &forward_positions,
        &forward_levels,
        &reverse_positions,
        &reverse_levels,
    )?;
    // 0x299df7..0x299e39 reads caller-supplied dynamic coded band count.
    // Stereo (type 2), not the separate gate at 0x29b485.
    let mode = if config > 11 && config <= 15 && band < coded_bands {
        2
    } else {
        1
    };
    let mut record = vec![0i64; HISTORY_CELLS];
    cell_put(
        &mut record,
        18,
        b_bits(max_slice(py_window(&pair, 0, 32))?)?,
    )?;
    cell_put(&mut record, 21, b_bits(flag)?)?;
    // R86: 29a042..29a063; 29be68 bypasses curve edits, not reverse scan.
    let curve_bypass = i64::from(
        max3(
            cell_get(history, 26)?,
            cell_get(history, 27)?,
            detector.count,
        ) >= 4,
    );
    let (corrected, corrected_history, corrected_flag, curve_edits) = correction(
        &raw,
        &curve,
        &record,
        band,
        reference,
        reverse_reference,
        reference_after,
        mode,
        curve_bypass,
    )?;
    let (final_curve, internal_status) = finish_curve(&corrected, &raw)?;
    Ok(GainScheduleResult {
        internal_status,
        history_reverse_total,
        reference_after,
        forward: (forward_positions, forward_levels),
        reverse: (reverse_positions, reverse_levels),
        calls,
        edited,
        debug,
        final_curve,
        corrected_history,
        corrected_flag,
        curve_edits,
        previous_count: cell_get(history, 27)?,
        curve_bypass,
    })
}
/// `next_history` (L146-163): the 38-cell history record for the next frame.
///
/// The cell map the frozen line writes is the contract with `first_controls`,
/// `reverse_cap` and `current_base_history`:
/// `0` = `len(pos)`, `1..` = positions, `8..` = levels, `15` = preflag,
/// `16` = `sum(fl)`, `17` = `history_reverse_total`, `18` = `B(max(pair[:32]))`,
/// `19` = `B(max(pair[16:32]))`, `20` = `B(pair[31])`, `21` = `B(flag)`,
/// `22` = `len(fp)`, `23` = `fp[0]` or 0, `24` = `rp[-1]` or 31,
/// `25` = `B(metric)`, `26` = `previous_count`, `27` = `g['count']`,
/// `28` = `B(peak)`, `29` = `B(corrected_history)`, `30` = `corrected_flag`.
pub fn next_history(
    detector: &FrontPeak,
    result: &GainScheduleResult,
    flag: f64,
    metric: f64,
    band: i64,
    preflag: i64,
) -> EncoderResult<Cells> {
    // L150 recomputes the merge even though only the curve is consumed; the
    // frozen code keeps it, and so does the IndexError surface.
    let _curve = merge_curve(
        &result.forward.0,
        &result.forward.1,
        &result.reverse.0,
        &result.reverse.1,
    )?;
    let views = candidate_windows(&detector.window, &detector.pairs)?;
    let positions = &result.final_curve.positions;
    let levels = &result.final_curve.levels;
    let mut state = vec![0i64; HISTORY_CELLS];
    // `state[1:1+len(pos)]=pos` is a slice assignment, which would grow the
    // list in Python; emit_records caps the positions at seven, so the plain
    // cell writes below stay inside the 38-cell record.
    cell_put(&mut state, 0, positions.len() as i64)?;
    for (offset, &value) in positions.iter().enumerate() {
        cell_put(&mut state, 1 + offset as i64, value)?;
    }
    for (offset, &value) in levels.iter().enumerate() {
        cell_put(&mut state, 8 + offset as i64, value)?;
    }
    // 29a19d/29a1a4 duplicate each two-cell peak at stack +0x344;
    // 29b820/29b82e commit pair[31] (+0x3c0) to record +0x50.
    let (forward_positions, forward_levels) = (&result.forward.0, &result.forward.1);
    let (reverse_positions, _) = (&result.reverse.0, &result.reverse.1);
    cell_put(&mut state, 15, preflag)?;
    cell_put(&mut state, 16, forward_levels.iter().sum::<i64>())?;
    cell_put(&mut state, 17, result.history_reverse_total)?;
    cell_put(
        &mut state,
        18,
        b_bits(max_slice(py_window(&views.pair, 0, 32))?)?,
    )?;
    cell_put(
        &mut state,
        19,
        b_bits(max_slice(py_window(&views.pair, 16, 32))?)?,
    )?;
    cell_put(&mut state, 20, b_bits(peak_at(&views.pair, 31)?)?)?;
    cell_put(&mut state, 21, b_bits(flag)?)?;
    cell_put(&mut state, 22, forward_positions.len() as i64)?;
    cell_put(
        &mut state,
        23,
        forward_positions.first().copied().unwrap_or(0),
    )?;
    cell_put(
        &mut state,
        24,
        reverse_positions.last().copied().unwrap_or(31),
    )?;
    cell_put(&mut state, 25, b_bits(metric)?)?;
    cell_put(&mut state, 26, result.previous_count)?;
    cell_put(&mut state, 27, detector.count)?;
    cell_put(&mut state, 28, b_bits(result.final_curve.peak)?)?;
    cell_put(&mut state, 29, b_bits(result.corrected_history)?)?;
    cell_put(&mut state, 30, result.corrected_flag)?;
    if result.internal_status == INTERNAL_STATUS {
        // 29b849 resets the primary record; this is the same record which
        // normal emission writes.  Apply the common epilogue with the live
        // primary peak/count values, not zeros or captured fixture state.
        let tail = [
            cell_get(&state, 20)?,
            cell_get(&state, 26)?,
            cell_get(&state, 27)?,
        ];
        let (state, status) = reset_overflow(&state, band, Some(&tail))?;
        if status != result.internal_status {
            return Err(error::assertion_owned(
                "assert status==result['internal_status']".to_owned(),
            ));
        }
        return Ok(state);
    }
    Ok(state)
}

/// `current_base_history` (L165-170).
///
/// R73 +0x998 is the current channel base, not the previous frame: band 0 is
/// evaluated after band 1, so the cross-band cells are band 1's freshly
/// computed fields.  The struct literal below keeps the reference's left to
/// right evaluation order.
pub fn current_base_history(
    detector: &FrontPeak,
    flag: f64,
    metric: f64,
    band1: &[i64],
) -> EncoderResult<BaseHistory> {
    Ok(BaseHistory {
        flag,
        metric,
        count: cell_get(band1, 22)?,
        events: cell_get(band1, 16)?,
        p0: cell_get(band1, 23)?,
        p1: cell_get(band1, 24)?,
        peak: max_slice(py_window(&detector.pairs, 0, 32))?,
        reference: f_bits(cell_get(band1, 18)?)?,
    })
}
