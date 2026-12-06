//! Port of native_seed_sharing.py: the 27ee40 stereo sharing decision.
//!
//! The reference reads one frozen table blob (native_seed_sharing.py:9-10) and
//! exposes two entry points: [`sharing`], the seven-stage flag decision the
//! audit snapshots, and [`state_filter`], the state-1 flag clear that runs
//! inside it.  Both take module-boundary data, exactly like the reference: this
//! is not a PCM entry point.
//!
//! Table provenance.  `BOUND` and `GEO` are *derived*, not baked: the blob
//! prefix `D[:17]` is the same 128-sample superband ladder as
//! [`BOUND`](crate::atrac3plus::encoder::dsp::spectral::seed_wl::BOUND), and `GEO` is
//! [`sf::geometry`].  The remaining four
//! fields (`T`, `Q`, `C`, `TINY`) carry values no other module produces and
//! come straight from [`tables::SEED_SHARING_CONSTANTS_BIN`], whose bytes are
//! pinned by the digest test in tests/plus_encoder_tables.rs.
//!
//! Semantics reproduced verbatim:
//!
//! * Every scalar from `struct.unpack` is a CPython `float`, i.e. binary64, so
//!   all threshold comparisons happen in [`f64`] after widening the binary32
//!   slot, and `int(...)` is [`truncate_int`].
//! * The frozen `T`/`Q` are tuples and `BOUND`/`GEO` are tuples too, so an
//!   out-of-range subscript is `IndexError('tuple index out of range')`, while
//!   the per-frame vectors are lists: reads raise `list index out of range` and
//!   stores raise `list assignment index out of range`.  Which subscript the
//!   reference evaluates first therefore decides the error, and every read
//!   below happens in source order.
//! * `band` is `band=[0]*16` and `threshold` is `threshold=[0]*32`, independent
//!   of the frame geometry, so a band count past those cells is a store error
//!   the reference really has.
//! * `state_filter` returns the flag list it mutated; the Rust form mutates the
//!   caller's vector and yields `()`, which is the same observable list.
//! * `stages` is an audit dict keyed by native address.  Nothing in the frozen
//!   backend reads it, so a snapshot vector in insertion order reproduces the
//!   reference's keys and values; the addresses are already ascending.
//! * Python integers are unbounded, so the `abs(sf[0][j] - sf[1][j])`
//!   differences use [`i128`]: widening keeps a difference exact instead of
//!   inventing an overflow error the reference cannot raise.
//!
//! Reference:
//! `ATRAC3plus_R179_Metadata_M1/R179_final_audit/candidate/native_seed_sharing.py`.

use crate::atrac3plus::encoder::dsp::gain_schedule::{max_slice, min_slice, py_max, py_min};
use crate::atrac3plus::encoder::dsp::spectral::seed_wl::{BOUND, SUPERBANDS};
use crate::atrac3plus::encoder::dsp::spectral::sf;
use crate::atrac3plus::encoder::error::{
    self, list_assignment, list_index, tuple_index, unported, EncoderResult,
};
use crate::atrac3plus::encoder::tables;
use crate::atrac3plus::encoder::value::truncate_int;

/// `D`: the single frozen blob the reference reads (native_seed_sharing.py:9).
const BLOB: tables::Blob = tables::SEED_SHARING_CONSTANTS_BIN;
/// Bytes in one little-endian binary32 slot.
const FLOAT_SIZE: usize = 4;
/// Bytes in one little-endian binary32 integer slot of `Q`.
const INT_SIZE: usize = 4;
/// Byte offset of `T`, `struct.unpack_from('<64f',D,83)` (native_seed_sharing.py:10).
const GATE_OFFSET: usize = 83;
/// Byte offset of `Q`, `struct.unpack_from('<128i',D,339)` (native_seed_sharing.py:10).
const FLOOR_OFFSET: usize = 339;
/// Byte offset of `C`, `struct.unpack_from('<10f',D,851)` (native_seed_sharing.py:10).
const SCALAR_OFFSET: usize = 851;
/// Byte offset of `TINY`, `struct.unpack_from('<d',D,891)[0]` (native_seed_sharing.py:10).
const TINY_OFFSET: usize = 891;
/// Cells in `T`: four tiers of sixteen subbands.
const GATE_CELLS: usize = 64;
/// Cells in `Q`: four tiers of thirty-two units.
const FLOOR_CELLS: usize = 128;
/// Cells in `C`: the ten scalars of `struct.unpack_from('<10f',D,851)`.
const SCALAR_CELLS: usize = 10;
/// Cells in `band=[0]*16` (native_seed_sharing.py:32).
const BAND_CELLS: usize = 16;
/// Cells in `threshold=[0]*32` (native_seed_sharing.py:44).
const THRESHOLD_CELLS: usize = 32;
/// Upper bound `state_filter` accepts for `analysis_nb` (native_seed_sharing.py:21).
const ANALYSIS_CELLS: usize = 16;
/// The sign bit `spectrum[i]^=0x80000000` flips (native_seed_sharing.py:65).
const SIGN_BIT: u32 = 0x8000_0000;

/// `snap(0x27ef49)`: flags after the zero-energy gate (native_seed_sharing.py:36).
const SNAP_ENERGY: u32 = 0x27ef49;
/// `snap(0x27eff4)`: flags after the correlation gate (native_seed_sharing.py:43).
const SNAP_GATE: u32 = 0x27eff4;
/// `snap(0x27f0d4)`: flags once the per-unit floor is built (native_seed_sharing.py:48).
const SNAP_FLOOR: u32 = 0x27f0d4;
/// `snap(0x27f18d)`: flags after the analysis lift (native_seed_sharing.py:53).
const SNAP_ANALYSIS: u32 = 0x27f18d;
/// `snap(0x27f223)`: flags after the metric clear (native_seed_sharing.py:58).
const SNAP_METRIC: u32 = 0x27f223;
/// `snap(0x27f41e)`: flags after the inverted-band pass (native_seed_sharing.py:66).
const SNAP_INVERT: u32 = 0x27f41e;
/// `snap(0x27f4d4)`: flags after the shared level merge (native_seed_sharing.py:71).
const SNAP_MERGE: u32 = 0x27f4d4;

/// Read one binary32 slot of the frozen blob at a byte offset.
///
/// The offsets are constants inside a digest-pinned blob and every caller adds
/// a slot index the tuple length provably admits, so the slice cannot run off
/// the end.  The result is widened: CPython keeps an unpacked float as a
/// binary64 `float` (native_seed_sharing.py:10).
fn float_at(at: usize) -> f64 {
    let bytes = tables::blob(BLOB);
    let slot = &bytes[at..at + FLOAT_SIZE];
    f64::from(f32::from_le_bytes([slot[0], slot[1], slot[2], slot[3]]))
}

/// Read one binary32 element of `T` (native_seed_sharing.py:10).
fn gate_cell(index: usize) -> f64 {
    float_at(GATE_OFFSET + index * FLOAT_SIZE)
}

/// Read one signed 32-bit element of `Q` (native_seed_sharing.py:10).
fn floor_cell(index: usize) -> i64 {
    let bytes = tables::blob(BLOB);
    let at = FLOOR_OFFSET + index * INT_SIZE;
    let slot = &bytes[at..at + FLOAT_SIZE];
    i64::from(i32::from_le_bytes([slot[0], slot[1], slot[2], slot[3]]))
}

/// One element of `C`, the ten sharing scalars (native_seed_sharing.py:11).
fn scalar(index: usize) -> f64 {
    float_at(SCALAR_OFFSET + index * FLOAT_SIZE)
}

/// `SCALE`: correlation scale of the per-unit floor offset (native_seed_sharing.py:46).
fn scale() -> f64 {
    scalar(0)
}

/// `MSCALE`: metric scale subtracted from the floor (native_seed_sharing.py:47).
fn mscale() -> f64 {
    scalar(1)
}

/// `METLIMIT`: correlation below which the metric clear runs (native_seed_sharing.py:55).
fn metlimit() -> f64 {
    scalar(2)
}

/// `ANTI`: the mirror/inversion threshold, used three ways (native_seed_sharing.py:61,
/// :74).
fn anti() -> f64 {
    scalar(3)
}

/// `POS`: correlation at which a band merges levels without being inverted
/// (native_seed_sharing.py:68).
fn pos() -> f64 {
    scalar(4)
}

/// `LO`: state-1 filter limit for the lowest tier (native_seed_sharing.py:23).
fn lo() -> f64 {
    scalar(5)
}

/// `MID`: state-1 filter limit for tier 1 (native_seed_sharing.py:23).
fn mid() -> f64 {
    scalar(6)
}

/// `HIGH`: state-1 filter limit for tier 2 (native_seed_sharing.py:23).
fn high() -> f64 {
    scalar(7)
}

/// `TOP`: state-1 filter limit for the top tier (native_seed_sharing.py:23).
fn top() -> f64 {
    scalar(8)
}

/// `EPS`: unit energy below which the sharing flag is forced (native_seed_sharing.py:35).
fn eps() -> f64 {
    scalar(9)
}

/// `TINY`: the current-metric difference counted as zero (native_seed_sharing.py:64).
pub fn tiny() -> f64 {
    let bytes = tables::blob(BLOB);
    let slot = &bytes[TINY_OFFSET..TINY_OFFSET + 8];
    f64::from_le_bytes([
        slot[0], slot[1], slot[2], slot[3], slot[4], slot[5], slot[6], slot[7],
    ])
}

// ------------------------------------------ reference constant views ------
//
// The frozen module exposes six module level views of `D`
// (native_seed_sharing.py:10).  The transcript replays them as `CONST` rows, so
// the port has to say what each one *is*, not merely read the slot a call
// happens to need.  `BOUND` and `GEO` are derived here from the spectral
// geometry; the other four are slots of the digest pinned blob.

/// `BOUND`: the superband ladder of the reference tuple
/// (native_seed_sharing.py:10).
pub fn bound_table() -> [usize; SUPERBANDS] {
    BOUND
}

/// `GEO`: the quant unit ladder of the reference tuple
/// (native_seed_sharing.py:10), rebuilt from [`sf::geometry`].
pub fn geometry_table() -> [usize; sf::GEOMETRY_ENTRIES] {
    let mut ladder = [0; sf::GEOMETRY_ENTRIES];
    let mut index = 0;
    while index < sf::GEOMETRY_ENTRIES {
        ladder[index] = sf::geometry(index);
        index += 1;
    }
    ladder
}

/// `T`: the four correlation gate tiers (native_seed_sharing.py:10).
pub fn gate_table() -> [f64; GATE_CELLS] {
    let mut row = [0.0; GATE_CELLS];
    let mut index = 0;
    while index < GATE_CELLS {
        row[index] = gate_cell(index);
        index += 1;
    }
    row
}

/// `Q`: the four unit floor tiers (native_seed_sharing.py:10).
pub fn floor_table() -> [i64; FLOOR_CELLS] {
    let mut row = [0; FLOOR_CELLS];
    let mut index = 0;
    while index < FLOOR_CELLS {
        row[index] = floor_cell(index);
        index += 1;
    }
    row
}

/// `C`: the ten sharing scalars in reference order (native_seed_sharing.py:11).
pub fn scalar_table() -> [f64; SCALAR_CELLS] {
    let mut row = [0.0; SCALAR_CELLS];
    let mut index = 0;
    while index < SCALAR_CELLS {
        row[index] = scalar(index);
        index += 1;
    }
    row
}

/// `BOUND[index]`: first unit of a superband.
///
/// `BOUND` is a 17 entry tuple in the reference, so a band past the last
/// superband raises instead of clamping (native_seed_sharing.py:26, :42, :47,
/// :52, :57, :60, :63, :69, :75).
fn bound(index: usize) -> EncoderResult<usize> {
    BOUND.get(index).copied().ok_or_else(tuple_index)
}

/// `T[tier*16+band]`: the correlation gate of one tier row
/// (native_seed_sharing.py:40).
///
/// The row arithmetic is checked because `analysis_nb` is only bounded by the
/// caller on this path: `sharing` does not re-run the `state_filter` bound, so
/// an oversized band count does reach cell 64 and raise.
fn gate_row(tier: usize, band_index: usize) -> EncoderResult<f64> {
    let index = tier
        .checked_mul(16)
        .and_then(|row| row.checked_add(band_index))
        .filter(|index| *index < GATE_CELLS)
        .ok_or_else(tuple_index)?;
    Ok(gate_cell(index))
}

/// `Q[tier*32+unit]`: the floor of one unit in one tier
/// (native_seed_sharing.py:47).
fn floor_row(tier: usize, unit: usize) -> EncoderResult<i64> {
    let index = tier
        .checked_mul(32)
        .and_then(|row| row.checked_add(unit))
        .filter(|index| *index < FLOOR_CELLS)
        .ok_or_else(tuple_index)?;
    Ok(floor_cell(index))
}

/// `row[index]` on a Python list (native_seed_sharing.py:25-27, :35, :40-42,
/// :46-47, :51-52, :55-57, :60-64, :68-70, :74).
fn list_get<T: Copy>(row: &[T], index: usize) -> EncoderResult<T> {
    row.get(index).copied().ok_or_else(list_index)
}

/// `row[index] = value` on a Python list (native_seed_sharing.py:27, :35, :42,
/// :47, :52, :57, :62-64, :70, :75).
fn list_put<T>(row: &mut Vec<T>, index: usize, value: T) -> EncoderResult<()> {
    let slot = row.get_mut(index).ok_or_else(list_assignment)?;
    *slot = value;
    Ok(())
}

/// `rows[row][column]` on a Python list of lists: the row subscript is bounds
/// checked before the cell, so a single row table raises exactly where the
/// reference reads its second row (native_seed_sharing.py:27, :42, :52, :57,
/// :60, :64, :69).
fn grid_peek<T: Copy>(rows: &[&[T]], row: usize, column: usize) -> EncoderResult<T> {
    list_get(rows.get(row).ok_or_else(list_index)?, column)
}

/// `grid_peek` for the private copy `sharing` keeps of `sf`
/// (native_seed_sharing.py:32).
fn grid_get<T: Copy>(rows: &[Vec<T>], row: usize, column: usize) -> EncoderResult<T> {
    list_get(rows.get(row).ok_or_else(list_index)?, column)
}

/// `rows[row][column] = value`, row subscript first, cell second
/// (native_seed_sharing.py:70).
fn grid_put<T: Copy>(
    rows: &mut [Vec<T>],
    row: usize,
    column: usize,
    value: T,
) -> EncoderResult<()> {
    let slot = rows.get_mut(row).ok_or_else(list_index)?;
    list_put(slot, column, value)
}

/// One `snap(address)` audit entry: the flag list as it stood at that native
/// address (native_seed_sharing.py:33).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageSnapshot {
    /// Native code address the snapshot was taken at.
    pub address: u32,
    /// `tuple(flags)` at that point.
    pub flags: Vec<i64>,
}

/// `stages`, the audit dict, in insertion order.
pub type SharingStages = Vec<StageSnapshot>;

/// `snap(a)`: record the current flags under one native address
/// (native_seed_sharing.py:33).
fn snap(stages: &mut SharingStages, address: u32, flags: &[i64]) {
    stages.push(StageSnapshot {
        address,
        flags: flags.to_vec(),
    });
}

/// Everything `sharing` returns (native_seed_sharing.py:37, :76).
#[derive(Clone, Debug, PartialEq)]
pub struct Sharing {
    /// `flags`: the shared-unit flags, `sh[0]`.
    pub flags: Vec<i64>,
    /// `sf`: the merged scale factor rows, `sh[1]`.
    pub scale_factors: Vec<Vec<i64>>,
    /// `band`: the inverted superband marks, `sh[2]`.
    pub band: Vec<i64>,
    /// `spectrum`: the sign-flipped spectrum words, `sh[3]`.
    pub spectrum: Vec<u32>,
    /// `stages`: the audit snapshots, `sh[4]`.
    pub stages: SharingStages,
    /// `threshold`: the per-unit floor, `sh[5]`; `None` on the direct-2 return.
    pub threshold: Option<Vec<i64>>,
}

/// `state_filter` (native_seed_sharing.py:13-28): the 27f4e0..27f5c4 flag clear.
///
/// State 2 bypasses the filter.  State 1 clears a nonzero flag only in a
/// non-inverted band whose correlation is strictly below the tier limit and
/// whose two scale factor rows agree.  The reference returns the list it
/// mutated; here the caller's `flags` is what changes, and `scale_factors` and
/// `corr` are only read.
///
/// `analysis_bands` is the reference `analysis_nb`.  It is a `usize` because
/// the front end only ever supplies a count (front_seed_r82.py:23
/// `stereo_config(self.rate)[0]`), which makes the upper bound the only
/// reachable half of `0<=analysis_nb<=16`.
#[allow(clippy::too_many_arguments)]
pub fn state_filter(
    mode: i64,
    analysis_bands: usize,
    flags: &mut Vec<i64>,
    scale_factors: &[&[i64]],
    band: &[i64],
    corr: &[f32],
    state: i64,
) -> EncoderResult<()> {
    if state != 1 && state != 2 {
        return Err(error::value("unsupported sharing state"));
    }
    if analysis_bands > ANALYSIS_CELLS {
        return Err(error::value("analysis band count"));
    }
    if state == 1 {
        // limit=TOP if mode>=25 else HIGH if mode>=23 else MID if mode>=19 else LO
        let limit = if mode >= 25 {
            top()
        } else if mode >= 23 {
            high()
        } else if mode >= 19 {
            mid()
        } else {
            lo()
        };
        for band_index in 0..analysis_bands {
            // if not band[b] and limit>corr[b]:
            if list_get(band, band_index)? == 0 && limit > f64::from(list_get(corr, band_index)?) {
                let start = bound(band_index)?;
                let stop = bound(band_index + 1)?;
                let mut unit = start;
                while unit < stop {
                    // if flags[j] and sf[0][j]==sf[1][j]:flags[j]=0
                    if list_get(flags, unit)? != 0
                        && grid_peek(scale_factors, 0, unit)? == grid_peek(scale_factors, 1, unit)?
                    {
                        list_put(flags, unit, 0)?;
                    }
                    unit += 1;
                }
            }
        }
    }
    Ok(())
}

/// `sharing` (native_seed_sharing.py:30-76): the seven-stage flag decision.
///
/// The reference parameter names differ from the Rust ones only in spelling:
/// `units` is `n`, `bands` is `nb`, `scale_factors` is `sf`, `current` is `cur`
/// and `analysis_bands` is `analysis_nb`.  `direct` 2 is the 320/352 kbit path
/// that stops after the first stage; `direct` 3 runs the whole body.
///
/// `scale_factors`, `metric` and `current` are borrowed row tables, not pairs,
/// because their length is observable: the reference copies `sf` row for row
/// and then subscripts rows 0 and 1, so a one row table raises where it always
/// did (native_seed_sharing.py:32, :42).  `sharing` never writes a caller row --
/// it works on its own copy.
///
/// Every stage below keeps the reference's statement order, its
/// short-circuit order, and its read-before-write order, because those are what
/// decide which `IndexError` a malformed input raises.
#[allow(clippy::too_many_arguments)]
pub fn sharing(
    mode: i64,
    units: usize,
    bands: usize,
    direct: i64,
    initial: &[i64],
    energy: &[f32],
    scale_factors: &[&[i64]],
    metric: &[&[f32]],
    minsf: &[i64],
    analysis_bands: usize,
    corr: &[f32],
    secondary: &[f32],
    current: &[&[f32]],
    state: i64,
    spectrum: &[u32],
    analysis_flags: &[i64],
) -> EncoderResult<Sharing> {
    if (direct != 2 && direct != 3) || (state != 1 && state != 2) {
        return Err(unported("unverified sharing configuration"));
    }
    // flags=list(initial); sf=[list(x) for x in sf]; spectrum=list(spectrum)
    let mut flags = initial.to_vec();
    let mut rows: Vec<Vec<i64>> = scale_factors.iter().map(|row| row.to_vec()).collect();
    let mut words = spectrum.to_vec();
    let mut band = vec![0; BAND_CELLS];
    let mut stages = SharingStages::new();
    // for j in range(n): if energy[j]<EPS:flags[j]=1
    for unit in 0..units {
        if f64::from(list_get(energy, unit)?) < eps() {
            list_put(&mut flags, unit, 1)?;
        }
    }
    snap(&mut stages, SNAP_ENERGY, &flags);
    if direct == 2 {
        return Ok(Sharing {
            flags,
            scale_factors: rows,
            band,
            spectrum: words,
            stages,
            threshold: None,
        });
    }
    // t=0 if mode>=27 else 1 if mode>=19 else 2 if mode>=13 else 3
    let tier = if mode >= 27 {
        0
    } else if mode >= 19 {
        1
    } else if mode >= 13 {
        2
    } else {
        3
    };
    // Correlation gate: a band already correlated enough shares every unit
    // whose two rows agree and sit at or above their minimum.
    for band_index in 1..analysis_bands {
        if f64::from(list_get(corr, band_index)?) > gate_row(tier, band_index)? {
            let start = bound(band_index)?;
            let stop = bound(band_index + 1)?;
            let mut unit = start;
            while unit < stop {
                // if sf[0][j]==sf[1][j] and minsf[j]<=sf[0][j]:flags[j]=1
                let leading = grid_get(&rows, 0, unit)?;
                if leading == grid_get(&rows, 1, unit)?
                    && list_get(minsf, unit)? <= grid_get(&rows, 0, unit)?
                {
                    list_put(&mut flags, unit, 1)?;
                }
                unit += 1;
            }
        }
    }
    snap(&mut stages, SNAP_GATE, &flags);
    // Per-unit floor: the codebook floor minus the metric, minus a correlation
    // offset, never below three.
    let mut threshold = vec![0; THRESHOLD_CELLS];
    for band_index in 0..analysis_bands {
        // a=int(corr[b]*SCALE)
        let offset = truncate_int(f64::from(list_get(corr, band_index)?) * scale());
        let start = bound(band_index)?;
        let stop = bound(band_index + 1)?;
        let mut unit = start;
        while unit < stop {
            // threshold[j]=max(3,Q[t*32+j]-int(max(metric[0][j],metric[1][j])*MSCALE)-a)
            // Q is subscripted before the metric rows: with a short metric row
            // the floor read still happens first, exactly as the reference
            // evaluates its arguments left to right.
            let floor = floor_row(tier, unit)?;
            let larger = py_max(
                f64::from(grid_peek(metric, 0, unit)?),
                f64::from(grid_peek(metric, 1, unit)?),
            );
            let measured = truncate_int(larger * mscale());
            let value = py_max(3, floor - measured - offset);
            list_put(&mut threshold, unit, value)?;
            unit += 1;
        }
    }
    snap(&mut stages, SNAP_FLOOR, &flags);
    // Analysis lift: a band the analysis stage flagged raises any unshared unit
    // whose level spread reaches the floor built above.
    for band_index in 0..analysis_bands {
        if list_get(analysis_flags, band_index)? != 0 {
            let start = bound(band_index)?;
            let stop = bound(band_index + 1)?;
            let mut unit = start;
            while unit < stop {
                // if not flags[j] and max(sf[0][j],sf[1][j])-minsf[j]>=threshold[j]:flags[j]=1
                if list_get(&flags, unit)? == 0 {
                    let larger = py_max(grid_get(&rows, 0, unit)?, grid_get(&rows, 1, unit)?);
                    if larger - list_get(minsf, unit)? >= list_get(&threshold, unit)? {
                        list_put(&mut flags, unit, 1)?;
                    }
                }
                unit += 1;
            }
        }
    }
    snap(&mut stages, SNAP_ANALYSIS, &flags);
    // Metric clear: a low-correlation band drops every unit whose metric still
    // rounds above six.
    for band_index in 0..analysis_bands {
        if f64::from(list_get(corr, band_index)?) < metlimit() {
            let start = bound(band_index)?;
            let stop = bound(band_index + 1)?;
            let mut unit = start;
            while unit < stop {
                // if int(max(metric[0][j],metric[1][j]))>6:flags[j]=0
                let larger = py_max(
                    f64::from(grid_peek(metric, 0, unit)?),
                    f64::from(grid_peek(metric, 1, unit)?),
                );
                if truncate_int(larger) > 6 {
                    list_put(&mut flags, unit, 0)?;
                }
                unit += 1;
            }
        }
    }
    snap(&mut stages, SNAP_METRIC, &flags);
    // Inverted bands.  The level difference window is built for *every* band
    // before the gate is tested, so a short row raises even for a band the gate
    // would skip.
    for band_index in 0..bands {
        let start = bound(band_index)?;
        let stop = bound(band_index + 1)?;
        // d=[abs(sf[0][j]-sf[1][j]) for j in range(BOUND[b],BOUND[b+1])]
        let mut differences = Vec::with_capacity(stop.saturating_sub(start));
        let mut unit = start;
        while unit < stop {
            let delta =
                i128::from(grid_get(&rows, 0, unit)?) - i128::from(grid_get(&rows, 1, unit)?);
            differences.push(delta.abs());
            unit += 1;
        }
        // if corr[b]<ANTI and max(d)<=1 and (secondary[b]<ANTI or max(d)==min(d)):
        if f64::from(list_get(corr, band_index)?) < anti()
            && max_slice(&differences)? <= 1
            && (f64::from(list_get(secondary, band_index)?) < anti()
                || max_slice(&differences)? == min_slice(&differences)?)
        {
            list_put(&mut band, band_index, 1)?;
            let mut unit = start;
            while unit < stop {
                // if abs(cur[0][j]-cur[1][j])<TINY:flags[j]=1
                let gap = f64::from(grid_peek(current, 0, unit)?)
                    - f64::from(grid_peek(current, 1, unit)?);
                if gap.abs() < tiny() {
                    list_put(&mut flags, unit, 1)?;
                }
                // for i in range(GEO[j],GEO[j+1]):spectrum[i]^=0x80000000
                let first = sf::tuple_slot(unit)?;
                let last = sf::tuple_slot(unit + 1)?;
                let mut sample = first;
                while sample < last {
                    let word = list_get(&words, sample)?;
                    list_put(&mut words, sample, word ^ SIGN_BIT)?;
                    sample += 1;
                }
                unit += 1;
            }
        }
    }
    snap(&mut stages, SNAP_INVERT, &flags);
    // Level merge: an inverted or well-positioned band puts both rows on the
    // lower of two levels exactly one step apart.
    for band_index in 0..bands {
        // if band[b] or corr[b]>=POS:
        if list_get(&band, band_index)? != 0 || f64::from(list_get(corr, band_index)?) >= pos() {
            let start = bound(band_index)?;
            let stop = bound(band_index + 1)?;
            let mut unit = start;
            while unit < stop {
                // if flags[j] and abs(sf[0][j]-sf[1][j])==1:sf[0][j]=sf[1][j]=min(...)
                if list_get(&flags, unit)? != 0 {
                    let delta = i128::from(grid_get(&rows, 0, unit)?)
                        - i128::from(grid_get(&rows, 1, unit)?);
                    if delta.abs() == 1 {
                        let merged = py_min(grid_get(&rows, 0, unit)?, grid_get(&rows, 1, unit)?);
                        grid_put(&mut rows, 0, unit, merged)?;
                        grid_put(&mut rows, 1, unit, merged)?;
                    }
                }
                unit += 1;
            }
        }
    }
    snap(&mut stages, SNAP_MERGE, &flags);
    let levels: Vec<&[i64]> = rows.iter().map(Vec::as_slice).collect();
    state_filter(
        mode,
        analysis_bands,
        &mut flags,
        &levels,
        &band,
        corr,
        state,
    )?;
    // Final fill above the analysis range: a stale band with a strong secondary
    // score is marked shared outright.
    for band_index in analysis_bands..bands {
        if f64::from(list_get(secondary, band_index)?) > anti() {
            let start = bound(band_index)?;
            let stop = bound(band_index + 1)?;
            let mut unit = start;
            while unit < stop {
                list_put(&mut flags, unit, 1)?;
                unit += 1;
            }
        }
    }
    Ok(Sharing {
        flags,
        scale_factors: rows,
        band,
        spectrum: words,
        stages,
        threshold: Some(threshold),
    })
}
