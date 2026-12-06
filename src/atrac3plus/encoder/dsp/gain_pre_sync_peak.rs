//! Port of native_gain_pre_sync_peak.py: the prior gain peak normalization that
//! runs at native 0x299a1e..0x299a8e before the right-hand scheduler.
//!
//! The frozen module fixes its own domain at native_gain_pre_sync_peak.py:1-4:
//! a finite, nonnegative binary32 peak domain, an average taken over the *coded*
//! geometry's bands (0x2965d3..0x296611) rather than the correlation analysis
//! extent, and a native write confined to `previous` right record cell 18
//! (byte offset 0x48).  Only the three packed constants are therefore read, and
//! they come from the byte arena.
//!
//! Python semantics reproduced exactly:
//!
//! * `correlation_average` validates `n` *before* summing
//!   (native_gain_pre_sync_peak.py:13), sums the clamped `correlation[:n]`
//!   prefix in binary64, divides by `n`, and only then narrows through
//!   `F(B(...))`, so the divide is a true binary64 divide and not an
//!   intermediate binary32 rounding;
//! * `copy_peak` narrows both raw peak cells with `F` first
//!   (native_gain_pre_sync_peak.py:19-20) and keeps the five conjuncts in
//!   reference order so the short-circuit stays observable;
//! * `synchronize` walks the bands *downwards* from 15 (line 25) for a fixed 16
//!   iterations regardless of `n`, and the `n` guard only applies to the
//!   average, matching the comment about the coded band count.

use std::sync::OnceLock;

use super::constants;
use super::gain_candidates::{b_bits, cell_get, f_bits, Cells};
use crate::atrac3plus::encoder::error::{value, EncoderResult};
use crate::atrac3plus::encoder::tables;

/// Fixed scan width of `synchronize`: `range(15,-1,-1)`.
pub const BANDS: usize = 16;
/// Two channels: `previous` is `(left, right)`.
pub const CHANNELS: usize = 2;
/// The single record cell native writes, `q[18]` at byte offset 0x48.
pub const PEAK_CELL: i64 = 18;

/// One channel row of gain records; the scheduler keeps one per channel.
pub type Records = Vec<Cells>;
/// `(left, right)` as Python passes it.
pub type StereoRecords = (Records, Records);

/// `TH, LO, HI`, native_gain_pre_sync_peak.py:9: `struct.unpack("<3f",
/// gain_pre_sync_peak_constants.bin)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreSyncConstants {
    /// `TH`: both the correlation and the average threshold.
    pub threshold: f64,
    /// `LO`: lower bound of the accepted left/right peak ratio.
    pub low: f64,
    /// `HI`: upper bound of the accepted left/right peak ratio.
    pub high: f64,
}

/// The three packed constants, decoded once from the byte arena.
pub fn pre_sync_constants() -> PreSyncConstants {
    static CACHE: OnceLock<PreSyncConstants> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let raw = tables::blob(tables::GAIN_PRE_SYNC_PEAK_CONSTANTS_BIN);
            PreSyncConstants {
                threshold: f64::from(constants::float_at(raw, 0)),
                low: f64::from(constants::float_at(raw, 4)),
                high: f64::from(constants::float_at(raw, 8)),
            }
        })
        .clone()
}

/// `correlation_average`, native_gain_pre_sync_peak.py:11-14.
///
/// `correlation` holds the binary32 correlation words widened to binary64 the
/// way Python stores them.
pub fn correlation_average(correlation: &[f64], n: i64) -> EncoderResult<f64> {
    if !(1 <= n && n <= 16) {
        return Err(value("band count"));
    }
    let terms = core::cmp::min(correlation.len(), n as usize);
    let mut total = 0.0f64;
    for term in &correlation[..terms] {
        total += term;
    }
    let quotient = total / n as f64;
    f_bits(b_bits(quotient)?)
}

/// `copy_peak`, native_gain_pre_sync_peak.py:16-20.
///
/// Both inputs are raw uint32 cells; the comparison happens after the `F`
/// narrowing, and `LO`/`HI` are powers of two so the products stay exact over
/// the finite binary32 domain the frozen module admits.
pub fn copy_peak(left: i64, right: i64, correlation: f64, average: f64) -> EncoderResult<bool> {
    let constants = pre_sync_constants();
    let l = f_bits(left)?;
    let r = f_bits(right)?;
    Ok(correlation > constants.threshold
        && average > constants.threshold
        && r > 0.0
        && l > constants.low * r
        && l < constants.high * r)
}

/// `synchronize`, native_gain_pre_sync_peak.py:22-28.
///
/// The left row is returned unchanged; only right record cell 18 is rewritten.
/// The reference walks the bands downwards (line 25), so `copied` comes back in
/// descending band order.
pub fn synchronize(
    previous: &StereoRecords,
    correlation: &[f64],
    n: i64,
) -> EncoderResult<(StereoRecords, Vec<i64>, f64)> {
    let average = correlation_average(correlation, n)?;
    let (left, right) = previous;
    let mut result = right.clone();
    let mut copied = Vec::new();
    for band in (0..BANDS).rev() {
        let source = cell_get(&left[band], PEAK_CELL)?;
        let target = cell_get(&right[band], PEAK_CELL)?;
        let correlated = correlation[band];
        if copy_peak(source, target, correlated, average)? {
            cell_put(&mut result[band], PEAK_CELL, source)?;
            copied.push(band as i64);
        }
    }
    Ok(((left.clone(), result), copied, average))
}

/// `q=list(r[b]);q[18]=...`: list assignment never grows the record, so the
/// reference raises `IndexError` for a short record.
fn cell_put(record: &mut Cells, index: i64, value: i64) -> EncoderResult<()> {
    let position = usize::try_from(index)
        .ok()
        .filter(|position| *position < record.len())
        .ok_or_else(|| {
            crate::atrac3plus::encoder::error::index_owned(
                "list assignment index out of range".to_owned(),
            )
        })?;
    record[position] = value;
    Ok(())
}
