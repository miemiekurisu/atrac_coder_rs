//! Port of native_gain_stereo_post.py: the direct translation of observed
//! native 0x299ad0 stereo gain postprocessing.
//!
//! The frozen module fixes its own scope at native_gain_stereo_post.py:1-4:
//! every scalar threshold comes from the original mapped image, only finite
//! inputs are modelled, and since R85 the second stage at 0x299c6f..0x299cb3
//! reads the *preceding* equality-flag array rather than a fresh one, so the
//! caller keeps `prior_flags` per stream.  All 21 packed values therefore come
//! from the byte arena and nothing else is read.
//!
//! Python semantics reproduced exactly:
//!
//! * `record` (line 10-11) compares only the length cell plus two *slices*, so
//!   two records that agree on `a[0]`, `a[1:1+n]` and `a[8:8+n]` are equal even
//!   when other cells differ; the slices use full CPython clamp rules, which is
//!   why `py_slice` is spelled out rather than replaced by an indexed loop;
//! * `gate` (line 16-18) reads cell 8 and subtracts six only when cell 0 is
//!   nonzero, otherwise the value is the plain integer `0`, and the whole
//!   predicate is negated into a 0/1 integer;
//! * `copy` (line 19-22) moves the *whole* record, not just the peak cell, and
//!   the strict `r[b][0] < l[b][0]` leaves both rows untouched-but-reassigned to
//!   the same value on a tie, taking the `else` arm;
//! * stage one (line 24-29) uses `prior_flags` with Python negative indexing, so
//!   band zero inspects the *last* flag entry, and `all(...)` short-circuits in
//!   tuple order `(b-1, b, b+1)`;
//! * `flags` (line 30) is snapshotted from the stage-one rows *before* stage two
//!   runs, and stage two both copies and raises the flag in the same statement.

use std::sync::OnceLock;

use super::constants;
use super::gain_candidates::{slice_cells as py_slice, Cells};
use super::gain_pre_sync_peak::{Records, StereoRecords};
use crate::atrac3plus::encoder::error::{assertion_owned, index_owned, EncoderResult};
use crate::atrac3plus::encoder::tables;

/// `len(BAND)`: one per band, and the widest row the assert admits.
pub const BANDS: usize = 16;
/// The record cell the gate reads, `l[b][8]`.
pub const LEVEL_CELL: i64 = 8;
/// The `- 6` the gate applies to a flagged record's level cell.
pub const LEVEL_BIAS: i64 = 6;
/// `config>=23` selects `T_HI` (line 23).
pub const CONFIG_HIGH: i64 = 23;
/// `config>=19` selects `T_MID` (line 23).
pub const CONFIG_MID: i64 = 19;

/// `(stage, band, source)`: `source` is 1 when the left row adopted the right
/// record and 0 when the right row adopted the left one (line 19-22).
pub type CopyEvent = (i64, i64, i64);

/// `T_HI, T_MID, T_LOW, PEAK_LIMIT, RELAX, *BAND`,
/// native_gain_stereo_post.py:9: `struct.unpack("<21f",
/// gain_stereo_post_constants.bin)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StereoPostConstants {
    /// `T_HI`: threshold for `config>=23`.
    pub high: f64,
    /// `T_MID`: threshold for `config>=19`.
    pub mid: f64,
    /// `T_LOW`: threshold below that.
    pub low: f64,
    /// `PEAK_LIMIT`: old right peak at or above it opens the gate.
    pub peak_limit: f64,
    /// `RELAX`: stage two multiplier for the threshold.
    pub relax: f64,
    /// `BAND`: per-band floor for the relaxed stage one rule.
    pub band: [f64; BANDS],
}

/// The 21 packed values, decoded once from the byte arena.
pub fn stereo_post_constants() -> StereoPostConstants {
    static CACHE: OnceLock<StereoPostConstants> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let raw = tables::blob(tables::GAIN_STEREO_POST_CONSTANTS_BIN);
            let mut band = [0.0f64; BANDS];
            for (index, value) in band.iter_mut().enumerate() {
                *value = f64::from(constants::float_at(raw, (5 + index) * 4));
            }
            StereoPostConstants {
                high: f64::from(constants::float_at(raw, 0)),
                mid: f64::from(constants::float_at(raw, 4)),
                low: f64::from(constants::float_at(raw, 8)),
                peak_limit: f64::from(constants::float_at(raw, 12)),
                relax: f64::from(constants::float_at(raw, 16)),
                band,
            }
        })
        .clone()
}

/// `record(a)`, native_gain_stereo_post.py:10-11.
///
/// The identity actually compared by `record(a)==record(z)`, i.e. the length
/// cell plus the two clamped slices.
pub fn record_identity(record: &Cells) -> EncoderResult<(i64, Vec<i64>, Vec<i64>)> {
    if record.is_empty() {
        return Err(index_owned("list index out of range".to_owned()));
    }
    let n = record[0];
    Ok((n, py_slice(record, 1, 1 + n), py_slice(record, 8, 8 + n)))
}

/// `prior_flags[j]` with Python's wrapping negative index.
fn negative_index(row: &[i64], index: i64) -> EncoderResult<i64> {
    if row.is_empty() {
        return Err(index_owned("list index out of range".to_owned()));
    }
    let length = row.len() as i64;
    let shifted = if index < 0 { index + length } else { index };
    if !(0..length).contains(&shifted) {
        return Err(index_owned("list index out of range".to_owned()));
    }
    Ok(row[shifted as usize])
}

/// One cell of a raw record with the reference `IndexError`.
fn cell(record: &Cells, index: i64) -> EncoderResult<i64> {
    usize::try_from(index)
        .ok()
        .and_then(|position| record.get(position).copied())
        .ok_or_else(|| index_owned("list index out of range".to_owned()))
}

/// `stereo_post`, native_gain_stereo_post.py:12-34.
pub fn stereo_post(
    left: &Records,
    right: &Records,
    old_left_peak: &[f64],
    old_right_peak: &[f64],
    correlation: &[f64],
    correlation2: &[f64],
    config: i64,
    cutoff: i64,
    prior_flags: &[i64],
) -> EncoderResult<StereoPost> {
    let constants = stereo_post_constants();
    // l=list(map(tuple,left));r=list(map(tuple,right));n=len(l)
    let mut l: Records = left.clone();
    let mut r: Records = right.clone();
    let n = l.len() as i64;
    if !(n as usize == r.len()
        && r.len() == correlation.len()
        && correlation.len() == correlation2.len()
        && correlation2.len() == prior_flags.len()
        && prior_flags.len() <= BANDS)
    {
        return Err(assertion_owned(
            "assert n==len(r)==len(correlation)==len(correlation2)==len(prior_flags)<=16"
                .to_owned(),
        ));
    }

    // gate=[];copies=[]
    let mut gate: Vec<i64> = Vec::with_capacity(n as usize);
    let mut copies: Vec<CopyEvent> = Vec::new();
    for band in 0..n as usize {
        // a=l[b][8]-6 if l[b][0] else 0;z=r[b][8]-6 if r[b][0] else 0
        let a = if cell(&l[band], 0)? != 0 {
            cell(&l[band], LEVEL_CELL)? - LEVEL_BIAS
        } else {
            0
        };
        let z = if cell(&r[band], 0)? != 0 {
            cell(&r[band], LEVEL_CELL)? - LEVEL_BIAS
        } else {
            0
        };
        let passed = a - z > 1
            && a > 0
            && (old_left_peak[band] < old_right_peak[band]
                || old_right_peak[band] >= constants.peak_limit);
        gate.push(i64::from(!passed));
    }

    // th=T_HI if config>=23 else T_MID if config>=19 else T_LOW
    let th = if config >= CONFIG_HIGH {
        constants.high
    } else if config >= CONFIG_MID {
        constants.mid
    } else {
        constants.low
    };

    for band in 0..n as usize {
        let c = correlation[band];
        if gate[band] == 0 {
            continue;
        }
        if c > th {
            copy(&mut l, &mut r, &mut copies, band as i64, 1)?;
        } else if c > constants.band[band] && (band as i64) > cutoff {
            if band as i64 != n - 1
                && all_flags(
                    prior_flags,
                    &[band as i64 - 1, band as i64, band as i64 + 1],
                )?
            {
                copy(&mut l, &mut r, &mut copies, band as i64, 1)?;
            } else if band as i64 == n - 1
                && n > 2
                && all_flags(
                    prior_flags,
                    &[band as i64 - 2, band as i64 - 1, band as i64],
                )?
            {
                copy(&mut l, &mut r, &mut copies, band as i64, 1)?;
            }
        }
    }

    // first=(tuple(l),tuple(r));flags=[int(record(a)==record(z)) ...]
    let first: StereoRecords = (l.clone(), r.clone());
    let mut flags: Vec<i64> = Vec::with_capacity(n as usize);
    for band in 0..n as usize {
        let equal = record_identity(&l[band])? == record_identity(&r[band])?;
        flags.push(i64::from(equal));
    }
    let first_flags = flags.clone();

    for band in 0..n as usize {
        let c = correlation[band];
        if flags[band] == 0
            && gate[band] != 0
            && c >= constants.relax * th
            && correlation2[band] >= constants.relax * th
        {
            copy(&mut l, &mut r, &mut copies, band as i64, 2)?;
            flags[band] = 1;
        }
    }

    Ok(StereoPost {
        gate,
        first,
        first_flags,
        final_records: (l, r),
        flags,
        copies,
    })
}

/// The `copy(b,stage)` closure, native_gain_stereo_post.py:19-22.
fn copy(
    l: &mut Records,
    r: &mut Records,
    copies: &mut Vec<CopyEvent>,
    band: i64,
    stage: i64,
) -> EncoderResult<()> {
    let index = band as usize;
    let source = if cell(&r[index], 0)? < cell(&l[index], 0)? {
        let moved = r[index].clone();
        l[index] = moved;
        1
    } else {
        let moved = l[index].clone();
        r[index] = moved;
        0
    };
    copies.push((stage, band, source));
    Ok(())
}

/// `all(prior_flags[j]!=0 for j in (...))`, which evaluates the tuple in order
/// and stops at the first zero.
fn all_flags(row: &[i64], indexes: &[i64]) -> EncoderResult<bool> {
    for index in indexes {
        if negative_index(row, *index)? == 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `stereo_post(...)`: the returned dict of native_gain_stereo_post.py:34.
#[derive(Clone, Debug, PartialEq)]
pub struct StereoPost {
    /// `gate`: the 0/1 per-band gate of line 18.
    pub gate: Vec<i64>,
    /// `first`: the two rows as they stood after stage one.
    pub first: StereoRecords,
    /// `first_flags`: `flags` snapshot taken with `first`.
    pub first_flags: Vec<i64>,
    /// `final`: the two rows after both stages.
    pub final_records: StereoRecords,
    /// `flags`: record equality flags after stage two.
    pub flags: Vec<i64>,
    /// `copies`: every `(stage, band, source)` move in execution order.
    pub copies: Vec<CopyEvent>,
}
