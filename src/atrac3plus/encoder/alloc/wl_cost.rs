//! Port of `native_wl_cost.py`.
//!
//! Native 0x283010 wordlength side-information cost for the stereo frame.  The
//! reference notes that native invalid VLC lengths are the unsigned value 255
//! rather than zero, which is why the baked table keeps `255` cells and the
//! sums below are widened rather than narrowed.
//!
//! The four codebook length rows the reference loads from
//! `wl_cost_tables.json` are baked as [`WL_COST_TABLES`].

use crate::atrac3plus::encoder::error::{assertion_owned, index_owned, EncoderResult};
use crate::atrac3plus::encoder::tables::WL_COST_TABLES;

/// Rows in the codebook length table, one per wordlength codebook family.
const ROWS: usize = 4;
/// Columns in each row: the eight 3-bit differential symbols.
const COLUMNS: usize = 8;
/// Mask that keeps a wordlength difference in its 3-bit field.
const DIFFERENCE_MASK: i64 = 7;
/// Cost emitted before any per-unit wordlength field.
const HEADER_BITS: i64 = 4;
/// Bits each uncompressed wordlength field costs.
const STORED_WORDLENGTH_BITS: i64 = 6;
/// Extra bits the differential left-column encoding charges when present.
const LEFT_EXTRA: i64 = 5;
/// Extra bits the right-column encodings charge when present.
const RIGHT_EXTRA: i64 = 2;
/// Constant tail the trimmed encoding adds after its extra bits.
const TRIM_TAIL: i64 = 5;
/// Bias the differential encodings add on top of their symbol cost.
const DIFFERENTIAL_BIAS: i64 = 4;

/// `lengths`: total the differential symbols in `diffs[start..end]` for every
/// codebook row and return `(full, trimmed)`.
///
/// `full` covers the whole range plus `extra` when the range is non-empty;
/// `trimmed` covers the trimmed prefix plus `extra` when non-empty, plus the
/// constant [`TRIM_TAIL`] tail.  Both are minima over the four rows, matching
/// `min(full_cost)` and `min(trim_cost)` in the reference.
pub fn lengths(
    diffs: &[i64],
    start: usize,
    end: usize,
    trim: usize,
    extra: i64,
) -> EncoderResult<(i64, i64)> {
    let mut trimmed = [0i64; ROWS];
    let mut full = [0i64; ROWS];
    for (row, table) in WL_COST_TABLES.iter().enumerate() {
        for index in start..trim {
            trimmed[row] += i64::from(table[column(diffs, index)?]);
        }
        for index in start..end {
            full[row] += i64::from(table[column(diffs, index)?]);
        }
    }
    let full_cost = minimum(&full) + i64::from(end > 0) * extra;
    let trim_cost = minimum(&trimmed) + i64::from(trim > 0) * extra + TRIM_TAIL;
    Ok((full_cost, trim_cost))
}

/// `wordlength_cost`: bits needed to code both channels' wordlength arrays.
///
/// `left` and `right` are the per-unit wordlengths of the two channels, exactly
/// as the reference names them; `enabled` selects the differential encodings
/// instead of the fixed 6-bits-per-unit fallback.
pub fn wordlength_cost(left: &[i64], right: &[i64], enabled: bool) -> EncoderResult<i64> {
    // n=len(left);assert n==len(right)
    if left.len() != right.len() {
        return Err(assertion_owned(format!(
            "wordlength arrays differ: {} and {}",
            left.len(),
            right.len()
        )));
    }
    let n = left.len();
    // if not enabled:return 4+6*n
    if !enabled {
        return Ok(HEADER_BITS + STORED_WORDLENGTH_BITS * n as i64);
    }
    // trim_l=next((i+1 for i in range(n-1,-1,-1) if left[i]!=1),0)
    let trim_left = last_where(left, |value| value != 1);
    // ld=[0]+[(left[i]-left[i-1])&7 for i in range(1,n)] if n else []
    let mut left_diff = Vec::with_capacity(n);
    if n > 0 {
        left_diff.push(0);
        for index in 1..n {
            left_diff.push((left[index] - left[index - 1]) & DIFFERENCE_MASK);
        }
    }
    // a,b=lengths(ld,1,n,trim_l,5);l=min(3*n,min(a,b)+4)
    let (a, b) = lengths(&left_diff, 1, n, trim_left, LEFT_EXTRA)?;
    let stored = DIFFERENTIAL_BIAS + a.min(b);
    let left_cost = (3 * n as i64).min(stored);
    // trim_r=next((i+1 for i in range(n-1,-1,-1) if right[i]!=0),0)
    let trim_right = last_where(right, |value| value != 0);
    // d=[(r-l)&7 for l,r in zip(left,right)]
    let direct: Vec<i64> = left
        .iter()
        .zip(right)
        .map(|(l, r)| (r - l) & DIFFERENCE_MASK)
        .collect();
    // dd=([d[0]]+[(d[i]-d[i-1])&7 for i in range(1,n)]) if n else []
    let mut double = Vec::with_capacity(n);
    if n > 0 {
        double.push(direct[0]);
        for index in 1..n {
            double.push((direct[index] - direct[index - 1]) & DIFFERENCE_MASK);
        }
    }
    // a,b=lengths(d,0,n,trim_r,2);c,e=lengths(dd,0,n,trim_r,2)
    let (a, b) = lengths(&direct, 0, n, trim_right, RIGHT_EXTRA)?;
    let (c, e) = lengths(&double, 0, n, trim_right, RIGHT_EXTRA)?;
    // return 4+l+min(3*n,min(a,b)+2,min(c,e)+2)
    let right_cost = (3 * n as i64)
        .min(a.min(b) + RIGHT_EXTRA)
        .min(c.min(e) + RIGHT_EXTRA);
    Ok(HEADER_BITS + left_cost + right_cost)
}

/// Index of the last element matching `test`, plus one; zero when none match.
///
/// This is the reference's `next((i+1 for i in range(n-1,-1,-1) if ...),0)`
/// spelled so the empty case is explicit.
fn last_where(values: &[i64], test: impl Fn(i64) -> bool) -> usize {
    values
        .iter()
        .rposition(|value| test(*value))
        .map_or(0, |index| index + 1)
}

/// `row[diffs[i]]`: the reference indexes a length row with the raw difference.
///
/// Every caller masks with [`DIFFERENCE_MASK`], so a value outside `0..8` can
/// only come from a caller that skipped the mask; the reference would raise
/// `IndexError` there, which is what this returns.
fn column(diffs: &[i64], index: usize) -> EncoderResult<usize> {
    let raw = *diffs
        .get(index)
        .ok_or_else(|| index_owned(format!("diff index {} out of range", index)))?;
    usize::try_from(raw)
        .ok()
        .filter(|value| *value < COLUMNS)
        .ok_or_else(|| index_owned(format!("wordlength difference {} out of range", raw)))
}

/// `min(...)` over a fixed row set.
fn minimum(rows: &[i64; ROWS]) -> i64 {
    *rows.iter().min().unwrap_or(&0)
}
