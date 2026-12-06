//! Gain syntax costs, port of native_gain_modes.py (native 27b2c0..27c46b).
//!
//! The four cost tables come from the frozen gain_mode_constants.bin image
//! (native_gain_modes.py:8-9) and the VLC code-length tables C, L and P of
//! native_gain_modes.py:10 are the `lengths` books of the decoder-side
//! count/level/location descriptors, so the encoder reads the same frozen
//! bytes the record writer of native_gain_count.py and friends decodes from.
//! Every routine of the reference is here: the arrays/header view the gain
//! scheduler of gain_scheduler_r80.py:47 consumes, the chain/lc/direct cost
//! primitives, the fifteen-way mode comparison of costs, and encode_records
//! which turns the semantic inputs into the writer's gain side records.

use std::sync::OnceLock;

use super::constants::short_at;
use super::gain_candidates::{slice_cells, Cells};
use crate::atrac3plus::encoder::error::{index_owned, value_owned, EncoderResult};
use crate::atrac3plus::encoder::tables;
use crate::atrac3plus::encoder::writer::state::GainRecord;
use crate::atrac3plus::gain::{count_tables, level_tables, location_tables};

/// BAD, native_gain_modes.py:10: the prohibit cost of an impossible mode.
pub const BAD: i64 = 16_384;

/// Grade for "no shared gain mode grade", native_gain_modes.py:17.
pub const GRADE_NONE: i64 = 65_535;

/// The fixed cost bytes of native_gain_modes.py:9, read once.
#[derive(Clone, Debug, PartialEq)]
pub struct ModeConstants {
    /// CW, struct.unpack_from at offset 0 (count width by band count).
    pub cw: Vec<i64>,
    /// LW, struct.unpack_from at offset 8 (level width by level delta).
    pub lw: Vec<i64>,
    /// PW, struct.unpack_from at offset 40 (location width by position delta).
    pub pw: Vec<i64>,
    /// DW, struct.unpack_from at offset 104 (direct location cost).
    pub dw: Vec<i64>,
}

/// The unpacked fixed tables of native_gain_modes.py:9, kept for callers that
/// want an owned copy.
pub fn mode_constants() -> ModeConstants {
    constants().clone()
}

/// The same fixed tables without the clone, for the cost primitives that touch
/// them once per band.
fn constants() -> &'static ModeConstants {
    static CACHE: OnceLock<ModeConstants> = OnceLock::new();
    CACHE.get_or_init(|| {
        let raw = tables::blob(tables::GAIN_MODE_CONSTANTS_BIN);
        let signed = |at: usize| -> i64 { i64::from(raw[at] as i8) };
        ModeConstants {
            cw: (0..8).map(|index| signed(index)).collect(),
            lw: (0..16)
                .map(|index| i64::from(short_at(raw, 8 + 2 * index)))
                .collect(),
            pw: (0..32)
                .map(|index| i64::from(short_at(raw, 40 + 2 * index)))
                .collect(),
            dw: (0..32).map(|index| signed(104 + index)).collect(),
        }
    })
}

/// Read with the wrapping negative index the reference relies on, including
/// the out-of-domain IndexError text.
fn py_index(table: &[i64], index: i64) -> EncoderResult<i64> {
    if table.is_empty() {
        return Err(index_owned("tuple index out of range".to_owned()));
    }
    let length = table.len() as i64;
    let shifted = if index < 0 { index + length } else { index };
    if !(0..length).contains(&shifted) {
        return Err(index_owned("tuple index out of range".to_owned()));
    }
    Ok(table[shifted as usize])
}

/// arrays, native_gain_modes.py:12-13: the level run at 8.. and the position
/// run at 1.. of every band record, in that order.
pub fn arrays(states: &[Cells]) -> (Vec<Cells>, Vec<Cells>) {
    let levels = states
        .iter()
        .map(|row| {
            let count = row.first().copied().unwrap_or(0);
            slice_cells(row, 8, 8 + count)
        })
        .collect();
    let positions = states
        .iter()
        .map(|row| {
            let count = row.first().copied().unwrap_or(0);
            slice_cells(row, 1, 1 + count)
        })
        .collect();
    (levels, positions)
}

/// rows[:2] with the Python slice clamping of native_gain_modes.py:17.
fn head(rows: &[Cells]) -> &[Cells] {
    let stop = 2usize.min(rows.len());
    &rows[..stop]
}

/// large, native_gain_modes.py:16: the run spans four levels or more once it
/// is clamped against the neutral level 6.
fn large(run: &[i64]) -> bool {
    let high = run.iter().fold(
        6i64,
        |best, value| if *value > best { *value } else { best },
    );
    let low = run.iter().fold(
        6i64,
        |best, value| if *value < best { *value } else { best },
    );
    high - low >= 4
}

/// header, native_gain_modes.py:14-20: the shared grade plus the
/// (active, rep, total, n) gain header row of one channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GainHeader {
    /// grade: 0, 1 or GRADE_NONE.
    pub grade: i64,
    /// int(total > 0).
    pub active: i64,
    /// int(n != total): the trailing run replication flag.
    pub rep: i64,
    /// Highest band index with a non-empty level run, plus one.
    pub total: i64,
    /// total after the trailing duplicate runs were folded away.
    pub n: i64,
}

/// header, native_gain_modes.py:14-20.
pub fn header(cur: &[Cells], prev: &[Cells], bands: i64) -> EncoderResult<GainHeader> {
    let (levels, positions) = arrays(cur);
    let (old, _) = arrays(prev);
    let grade = if head(levels.as_slice()).iter().any(|row| large(row)) {
        0
    } else if head(old.as_slice()).iter().any(|row| large(row)) {
        1
    } else {
        GRADE_NONE
    };
    let mut total = 0i64;
    for index in 0..bands {
        let slot = levels
            .get(usize::try_from(index).unwrap_or(usize::MAX))
            .ok_or_else(|| index_owned("tuple index out of range".to_owned()))?;
        if !slot.is_empty() {
            total = index + 1;
        }
    }
    let mut n = total;
    while n > 1 {
        let last_level = cell_row(&levels, n - 1)?;
        let prior_level = cell_row(&levels, n - 2)?;
        let last_position = cell_row(&positions, n - 1)?;
        let prior_position = cell_row(&positions, n - 2)?;
        if last_level != prior_level || last_position != prior_position {
            break;
        }
        n -= 1;
    }
    Ok(GainHeader {
        grade,
        active: i64::from(total > 0),
        rep: i64::from(n != total),
        total,
        n,
    })
}

/// One row of the arrays result with the reference tuple index domain.
fn cell_row(rows: &[Cells], index: i64) -> EncoderResult<&Cells> {
    rows.get(usize::try_from(index).unwrap_or(usize::MAX))
        .ok_or_else(|| index_owned("tuple index out of range".to_owned()))
}

/// direct with the reference default start, native_gain_modes.py:22.
pub fn direct(a: &[i64]) -> EncoderResult<i64> {
    direct_from(a, 0)
}

/// direct, native_gain_modes.py:22: the first location costs five bits, every
/// later one the DW width of the previous location cell.
pub fn direct_from(a: &[i64], start: i64) -> EncoderResult<i64> {
    let dw = &constants().dw;
    let mut total = 0i64;
    let length = a.len() as i64;
    let mut index = start;
    while index < length {
        if index == 0 {
            total += 5;
        } else {
            total += py_index(&dw, py_index(a, index - 1)?)?;
        }
        index += 1;
    }
    Ok(total)
}

/// The code-length books C, L and P of native_gain_modes.py:10.
///
/// The reference reads `t.lengths` off the very VLC descriptors the gain
/// record writer decodes with, so the encoder reuses the frozen lookup blobs
/// of `crate::atrac3plus::gain` instead of a second copy of the same bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GainVlc {
    /// C, the two count books.
    pub count: [Vec<i64>; 2],
    /// L, the four level books.
    pub level: [Vec<i64>; 4],
    /// P, the five location books.
    pub location: [Vec<i64>; 5],
}

/// `tuple(t.lengths for t in tables)`: the code length of every symbol.
fn code_lengths(lengths: &[u8]) -> Vec<i64> {
    lengths.iter().map(|value| i64::from(*value)).collect()
}

/// The C, L and P books of native_gain_modes.py:10, read once.
pub fn gain_vlc() -> &'static GainVlc {
    static CACHE: OnceLock<GainVlc> = OnceLock::new();
    CACHE.get_or_init(|| GainVlc {
        count: count_tables().map(|book| code_lengths(book.lengths)),
        level: level_tables().map(|book| code_lengths(book.lengths)),
        location: location_tables().map(|book| code_lengths(book.lengths)),
    })
}

/// chain, native_gain_modes.py:21: a level run costs the L[0] code of its
/// first entry plus the L[1] code of every delta from the previous entry.
pub fn chain(a: &[i64]) -> EncoderResult<i64> {
    if a.is_empty() {
        return Ok(0);
    }
    let vlc = gain_vlc();
    let mut total = py_index(&vlc.level[0], a[0])?;
    for pair in a.windows(2) {
        total += py_index(&vlc.level[1], (pair[1] - pair[0]) & 15)?;
    }
    Ok(total)
}

/// lc, native_gain_modes.py:23: a location run that rises from the previous
/// band costs five header bits plus one position code per entry.
pub fn lc(a: &[i64], v: &[i64]) -> EncoderResult<i64> {
    if a.is_empty() {
        return Ok(0);
    }
    let vlc = gain_vlc();
    let mut total = 5i64;
    for index in 1..a.len() as i64 {
        let higher = i64::from(py_index(v, index)? > py_index(v, index - 1)?);
        let delta = a[index as usize] - a[index as usize - 1];
        total += py_index(&vlc.location[higher as usize], delta)?;
    }
    Ok(total)
}

/// min() over the reference sequence, including the empty-sequence ValueError.
fn py_min(values: &[i64]) -> EncoderResult<i64> {
    values
        .iter()
        .copied()
        .min()
        .ok_or_else(|| value_owned("min() arg is an empty sequence".to_owned()))
}

/// max() over the reference sequence, including the empty-sequence ValueError.
fn py_max(values: &[i64]) -> EncoderResult<i64> {
    values
        .iter()
        .copied()
        .max()
        .ok_or_else(|| value_owned("max() arg is an empty sequence".to_owned()))
}

/// `min(range(4), key=row.__getitem__)`: the lowest mode index wins a tie.
fn min4(row: &[i64; 4]) -> i64 {
    let mut best = 0usize;
    for index in 1..4 {
        if row[index] < row[best] {
            best = index;
        }
    }
    best as i64
}

/// rows[:n] with the clamping of the reference slices.
fn take_rows(rows: &[Cells], n: i64) -> &[Cells] {
    if n <= 0 {
        return &rows[..0];
    }
    let stop = usize::try_from(n).unwrap_or(rows.len()).min(rows.len());
    &rows[..stop]
}

/// The four mode costs plus (cw, co) of native_gain_modes.py:27-29.
struct CountRow {
    row: [i64; 4],
    params: (i64, i64),
}

/// One row of the costs table with its two syntax parameters.
struct SyntaxRow {
    row: [i64; 4],
    params: (i64, i64),
    flags: Vec<i64>,
    copy_tail: Vec<i64>,
}

/// The count row: literal count, plain VLC, differential VLC and the copy of
/// the partner channel, native_gain_modes.py:27-29.
fn count_row(
    vlc: &GainVlc,
    constants: &ModeConstants,
    cnt: &[i64],
    oc: &[i64],
    n: i64,
    linked: bool,
) -> EncoderResult<CountRow> {
    let c0 = 3 * n;
    let mut c1 = 0i64;
    for value in cnt {
        c1 += py_index(&vlc.count[0], *value)?;
    }
    let outcome = if linked {
        let mut c2 = 0i64;
        for (current, prior) in cnt.iter().zip(oc.iter()) {
            c2 += py_index(&vlc.count[1], (current - prior) & 7)?;
        }
        (c2, i64::from(cnt != oc) * BAD, (0, 0))
    } else {
        let first = cnt
            .first()
            .copied()
            .ok_or_else(|| index_owned("tuple index out of range".to_owned()))?;
        let mut c2 = py_index(&vlc.count[0], first)?;
        for pair in cnt.windows(2) {
            c2 += py_index(&vlc.count[1], (pair[1] - pair[0]) & 7)?;
        }
        let co = py_min(cnt)?;
        let cw = py_index(&constants.cw, py_max(cnt)? - co)?;
        (c2, 5 + n * cw, (cw, co))
    };
    Ok(CountRow {
        row: [c0, c1, outcome.0, outcome.1],
        params: outcome.2,
    })
}

/// The level row of native_gain_modes.py:30-37 plus its (lw, lo) pair and the
/// per-band "differs from the partner" flags the writer replays.
fn level_row(
    vlc: &GainVlc,
    constants: &ModeConstants,
    levels: &[Cells],
    other_levels: &[Cells],
    n: i64,
    linked: bool,
    units: i64,
) -> EncoderResult<SyntaxRow> {
    let l0 = 4 * units;
    let window = take_rows(levels, n);
    let values: Vec<i64> = window.iter().flatten().copied().collect();
    let mut flags = vec![1i64; 16];
    let outcome = if linked {
        let mut l1 = 0i64;
        for (index, run) in window.iter().enumerate() {
            let prior = cell_row(other_levels, index as i64)?;
            for (slot, value) in run.iter().enumerate() {
                let base = prior.get(slot).copied().unwrap_or(7);
                l1 += py_index(&vlc.level[3], (*value - base) & 15)?;
            }
        }
        for (index, run) in window.iter().enumerate() {
            if run.is_empty() {
                continue;
            }
            let prior = cell_row(other_levels, index as i64)?;
            let differs = run
                .iter()
                .enumerate()
                .any(|(slot, value)| *value != prior.get(slot).copied().unwrap_or(7));
            let slot = flags
                .get_mut(index)
                .ok_or_else(|| index_owned("list assignment index out of range".to_owned()))?;
            *slot = i64::from(differs);
        }
        let mut l2 = 0i64;
        for (index, run) in window.iter().enumerate() {
            if run.is_empty() {
                continue;
            }
            let flag = *flags
                .get(index)
                .ok_or_else(|| index_owned("tuple index out of range".to_owned()))?;
            l2 += 1 + chain(run)? * flag;
        }
        let mut shared = false;
        for (index, run) in window.iter().enumerate() {
            if run.is_empty() {
                continue;
            }
            let flag = *flags
                .get(index)
                .ok_or_else(|| index_owned("tuple index out of range".to_owned()))?;
            if flag != 0 {
                shared = true;
                break;
            }
        }
        ([l0, l1, l2, if shared { BAD } else { 0 }], (0, 0))
    } else {
        let mut l1 = 0i64;
        for run in window {
            l1 += chain(run)?;
        }
        let mut l2 = chain(cell_row(levels, 0)?)?;
        for index in 1..n {
            let run = cell_row(levels, index)?;
            let prior = cell_row(levels, index - 1)?;
            for (slot, value) in run.iter().enumerate() {
                let base = prior.get(slot).copied().unwrap_or(7);
                l2 += py_index(&vlc.level[2], (*value - base) & 15)?;
            }
        }
        let lo = py_min(&values)?;
        let lw = py_index(&constants.lw, py_max(&values)? - lo)?;
        ([l0, l1, l2, 6 + units * lw], (lw, lo))
    };
    Ok(SyntaxRow {
        row: outcome.0,
        params: outcome.1,
        flags,
        copy_tail: Vec::new(),
    })
}

/// The location row of native_gain_modes.py:38-61 plus its (pw, po) pair, the
/// per-band "differs" flags and the copy-tail flags the writer replays.
fn location_row(
    vlc: &GainVlc,
    constants: &ModeConstants,
    levels: &[Cells],
    positions: &[Cells],
    other_positions: &[Cells],
    n: i64,
    linked: bool,
    units: i64,
) -> EncoderResult<SyntaxRow> {
    let window = take_rows(positions, n);
    let mut p0 = 0i64;
    for run in window {
        p0 += direct(run)?;
    }
    let mut flags = vec![1i64; 16];
    let mut tail = vec![0i64; 16];
    let outcome = if linked {
        let mut p1 = 0i64;
        let mut p2 = 0i64;
        let mut p3 = 0i64;
        for (index, run) in window.iter().enumerate() {
            let band = index as i64;
            let prior = cell_row(other_positions, band)?;
            let run_levels = cell_row(levels, band)?;
            for (slot, value) in run.iter().enumerate() {
                let position = slot as i64;
                if slot == 0 {
                    let head = if prior.is_empty() { 0 } else { prior[0] };
                    p1 += py_index(&vlc.location[4], (*value - head) & 31)?;
                } else if (slot as i64) < prior.len() as i64 {
                    if py_index(run_levels, position)? > py_index(run_levels, position - 1)? {
                        let mut edited = 0i64;
                        if *value != prior[slot] {
                            edited = direct_from(run, position)? - direct_from(run, position + 1)?;
                        }
                        p1 += 1 + edited;
                    } else {
                        p1 += py_index(&vlc.location[4], (*value - prior[slot]) & 31)?;
                    }
                } else {
                    let rise = i64::from(
                        py_index(run_levels, position)? > py_index(run_levels, position - 1)?,
                    );
                    p1 += py_index(&vlc.location[rise as usize], *value - run[slot - 1])?;
                }
            }
            if !run.is_empty() {
                if (run.len() as i64) <= prior.len() as i64 {
                    let differs = i64::from(run.as_slice() != &prior[..run.len()]);
                    let slot = flags.get_mut(index).ok_or_else(|| {
                        index_owned("list assignment index out of range".to_owned())
                    })?;
                    *slot = differs;
                    p2 += 1 + differs * lc(run, run_levels)?;
                } else {
                    p2 += lc(run, run_levels)?;
                }
            }
            let copied = run[..run.len().min(prior.len())]
                .iter()
                .enumerate()
                .any(|(slot, value)| *value != prior[slot]);
            if copied {
                p3 = BAD;
            } else if p3 != BAD {
                p3 += direct_from(run, prior.len() as i64)?;
                let slot = tail
                    .get_mut(index)
                    .ok_or_else(|| index_owned("list assignment index out of range".to_owned()))?;
                *slot = 1;
            }
        }
        ([p0, p1, p2, p3], (0, 0))
    } else {
        let level_window = take_rows(levels, n);
        let mut p1 = 0i64;
        for (run, run_levels) in window.iter().zip(level_window.iter()) {
            p1 += lc(run, run_levels)?;
        }
        let mut p2 = direct(cell_row(positions, 0)?)?;
        for band in 1..n {
            let run = cell_row(positions, band)?;
            let prior = cell_row(positions, band - 1)?;
            let run_levels = cell_row(levels, band)?;
            for (slot, value) in run.iter().enumerate() {
                let position = slot as i64;
                if slot == 0 {
                    let head = if prior.is_empty() { 0 } else { prior[0] };
                    p2 += py_index(&vlc.location[2], (*value - head) & 31)?;
                } else if (slot as i64) < prior.len() as i64 {
                    let rise = i64::from(
                        py_index(run_levels, position)? > py_index(run_levels, position - 1)?,
                    );
                    let row = 2 + rise as usize;
                    p2 += py_index(&vlc.location[row], (*value - prior[slot]) & 31)?;
                } else {
                    let rise = i64::from(
                        py_index(run_levels, position)? > py_index(run_levels, position - 1)?,
                    );
                    p2 += py_index(&vlc.location[rise as usize], *value - run[slot - 1])?;
                }
            }
        }
        let offsets: Vec<i64> = window
            .iter()
            .flat_map(|run| {
                run.iter()
                    .enumerate()
                    .map(|(slot, value)| *value - slot as i64)
            })
            .collect();
        let po = py_min(&offsets)?;
        let pw = py_index(&constants.pw, py_max(&offsets)? - po)?;
        ([p0, p1, p2, 7 + units * pw], (pw, po))
    };
    Ok(SyntaxRow {
        row: outcome.0,
        params: outcome.1,
        flags,
        copy_tail: tail,
    })
}

/// The gain mode decision of native_gain_modes.py:25-63: the three mode rows,
/// the selected mode per row and the syntax parameters of the selected rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GainModeCosts {
    /// `costs`: the (count, level, location) rows of four mode costs.
    pub costs: [[i64; 4]; 3],
    /// `modes`: cheapest mode of every row, lowest index on a tie.
    pub modes: (i64, i64, i64),
    /// `count_params`: (cw, co), both zero for a linked channel.
    pub count_params: (i64, i64),
    /// `level_params`: (lw, lo), both zero for a linked channel.
    pub level_params: (i64, i64),
    /// `location_params`: (pw, po), both zero for a linked channel.
    pub location_params: (i64, i64),
    /// `level_flags`: per band, whether the levels differ from the partner.
    pub level_flags: Vec<i64>,
    /// `location_flags`: per band, whether the positions differ from the
    /// partner.
    pub location_flags: Vec<i64>,
    /// `location_copy_tail`: per band, whether the positions extend the
    /// partner run exactly.
    pub location_copy_tail: Vec<i64>,
}

/// costs, native_gain_modes.py:25-63: the fifteen gain syntax candidates for
/// one channel.  `ch` is the reference channel index, non-zero meaning the
/// linked channel that codes against `other`.
pub fn costs(cur: &[Cells], other: &[Cells], n: i64, ch: i64) -> EncoderResult<GainModeCosts> {
    let vlc = gain_vlc();
    let constants = constants();
    let linked = ch != 0;
    let (levels, positions) = arrays(cur);
    let (other_levels, other_positions) = arrays(other);
    let window = take_rows(&levels, n);
    let other_window = take_rows(&other_levels, n);
    let counts: Vec<i64> = window.iter().map(|run| run.len() as i64).collect();
    let other_counts: Vec<i64> = other_window.iter().map(|run| run.len() as i64).collect();
    let units: i64 = counts.iter().sum();
    let count = count_row(vlc, constants, &counts, &other_counts, n, linked)?;
    let level = level_row(vlc, constants, &levels, &other_levels, n, linked, units)?;
    let location = location_row(
        vlc,
        constants,
        &levels,
        &positions,
        &other_positions,
        n,
        linked,
        units,
    )?;
    let table = [count.row, level.row, location.row];
    Ok(GainModeCosts {
        costs: table,
        modes: (min4(&table[0]), min4(&table[1]), min4(&table[2])),
        count_params: count.params,
        level_params: level.params,
        location_params: location.params,
        level_flags: level.flags,
        location_flags: location.flags,
        location_copy_tail: location.copy_tail,
    })
}

/// One entry of the encode_records result: the writer's semantic gain record
/// plus the mode table it was chosen from, which the reference keeps in the
/// same dictionary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GainRecordEntry {
    /// The record the frame writer consumes.
    pub record: GainRecord,
    /// `costs`, present only for an active channel.
    pub costs: Option<[[i64; 4]; 3]>,
}

/// encode_records, native_gain_modes.py:65-77: the per-channel gain side
/// records plus the side information bits they will cost.
pub fn encode_records(
    cur: &[Vec<Cells>],
    headers: &[GainHeader],
    compressed: bool,
) -> EncoderResult<(Vec<GainRecordEntry>, i64)> {
    let mut records = Vec::new();
    let mut total_cost = 0i64;
    for (channel, (state, row)) in cur.iter().zip(headers.iter()).enumerate() {
        let (levels, positions) = arrays(state);
        let mut record = GainRecord {
            active: row.active,
            rep: row.rep,
            total: row.total,
            n: row.n,
            counts: levels.iter().map(|run| run.len() as i64).collect(),
            levels,
            locations: positions,
            ..GainRecord::default()
        };
        total_cost += 1;
        let mut table = None;
        if row.active != 0 {
            let partner = cur
                .first()
                .ok_or_else(|| index_owned("list index out of range".to_owned()))?;
            let decision = costs(state, partner, row.n, channel as i64)?;
            let modes = if compressed {
                decision.modes
            } else {
                (0, 0, 0)
            };
            record.modes = modes;
            record.count_params = decision.count_params;
            record.level_params = decision.level_params;
            record.location_params = decision.location_params;
            record.level_flags = decision.level_flags;
            record.location_flags = decision.location_flags;
            record.location_copy_tail = decision.location_copy_tail;
            let mut bits = 11 + 4 * row.rep;
            for (index, mode) in [modes.0, modes.1, modes.2].iter().enumerate() {
                bits += py_index(&decision.costs[index], *mode)?;
            }
            total_cost += bits;
            table = Some(decision.costs);
        }
        records.push(GainRecordEntry {
            record,
            costs: table,
        });
    }
    Ok((records, total_cost))
}
