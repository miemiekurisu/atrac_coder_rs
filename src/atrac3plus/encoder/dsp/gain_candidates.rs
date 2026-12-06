//! Port of native_gain_candidates.py: the 0x29b950 and 0x29bb30 gain
//! candidate scans over a finite nonnegative peak window.
//!
//! The reference states its own provenance at native_gain_candidates.py:1-5:
//! original constant bits, x87 PC=53, the logarithm coming from the libm
//! candidate port, the `flag=1` feedback path following 29ba40/29bbd1, and a
//! candidate record that stays raw uint32 cells *including the cells the scan
//! leaves untouched*.  Everything below mirrors that file line for line.
//!
//! Python semantics reproduced exactly:
//!
//! * `ref` and `late_ref` are loop-carried locals, so an update in one
//!   iteration feeds the next (`forward`, native_gain_candidates.py:29-32);
//! * `first` is cleared only inside the `elif first:` arm
//!   (native_gain_candidates.py:37-38), never on the feedback or rounding arm;
//! * `int(...)` truncates toward zero, so the rounding arm adds the binary64
//!   `HALF64` word rather than the binary32 `HALF` word;
//! * `feedback_level` reports its residual before any budget clipping
//!   (native_gain_candidates.py:22, matching 29ba6a/29bbfb);
//! * out-of-range peak or cell reads surface as the reference `IndexError`
//!   instead of being clamped.

use std::sync::OnceLock;

use super::constants;
use super::transcendental::scaled_log;
use crate::atrac3plus::encoder::error::{self, EncoderResult};
use crate::atrac3plus::encoder::narrow::pack_f32_cell;
use crate::atrac3plus::encoder::tables;
use crate::atrac3plus::encoder::value::truncate_int;

/// Raw uint32 candidate record cells; the reference keeps `list(record)`.
pub type Cells = Vec<i64>;

/// `ZERO, FLOOR, QUARTER, HALF, HALF64, LOG2E` unpacked `<4f2d` from
/// `gain_candidate_constants.bin` (native_gain_candidates.py:9) plus the
/// separate `FEEDBACK_LIMIT` word (native_gain_candidates.py:19).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CandidateConstants {
    /// `ZERO`: binary32 word at byte 0.
    pub zero: f64,
    /// `FLOOR`: binary32 word at byte 4.
    pub floor: f64,
    /// `QUARTER`: binary32 word at byte 8.
    pub quarter: f64,
    /// `HALF`: binary32 word at byte 12.
    pub half: f64,
    /// `HALF64`: binary64 word at byte 16.
    pub half64: f64,
    /// `LOG2E`: binary64 word at byte 24.
    pub log2e: f64,
    /// `FEEDBACK_LIMIT`: raw constant at native RVA 2e905c.
    pub feedback_limit: f64,
}

/// The unpacked constant block, read from the embedded table blob.
pub fn candidate_constants() -> EncoderResult<CandidateConstants> {
    static CACHE: OnceLock<EncoderResult<CandidateConstants>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let raw = tables::blob(tables::GAIN_CANDIDATE_CONSTANTS_BIN);
            if raw.len() != 32 {
                return Err(error::value("gain candidate constant block"));
            }
            let feedback = tables::blob(tables::GAIN_FEEDBACK_LIMIT_BIN);
            if feedback.len() != 4 {
                return Err(error::value("gain feedback limit word"));
            }
            Ok(CandidateConstants {
                zero: f64::from(constants::float_at(raw, 0)),
                floor: f64::from(constants::float_at(raw, 4)),
                quarter: f64::from(constants::float_at(raw, 8)),
                half: f64::from(constants::float_at(raw, 12)),
                half64: constants::double_at(raw, 16),
                log2e: constants::double_at(raw, 24),
                feedback_limit: f64::from(constants::float_at(feedback, 0)),
            })
        })
        .clone()
}

/// `F`: reinterpret one raw uint32 cell as binary32 and widen it.
pub fn f_bits(cell: i64) -> EncoderResult<f64> {
    let word = u32::try_from(cell).map_err(|_| {
        error::value_owned("uint format requires 0 <= number <= 4294967295".to_owned())
    })?;
    Ok(f64::from(f32::from_bits(word)))
}

/// `B` (`native_gain_candidates.py:11`): narrow to binary32 and return the raw
/// uint32 cell `struct.pack` writes.
///
/// The `OverflowError` for an out of range argument comes from the shared
/// [`pack_f32`] helper, the same `f32` leaf the reference re-declares at
/// `native_analysis.py:10`.
pub fn b_bits(value: f64) -> EncoderResult<i64> {
    pack_f32_cell(value)
}

/// `I`: signed reinterpretation of one raw uint32 cell.
pub fn i_cell(cell: i64) -> i64 {
    if cell < 0x8000_0000 {
        cell
    } else {
        cell - 0x1_0000_0000
    }
}

/// One peak read, reporting the reference `IndexError` outside the window.
pub fn peak_at(peak: &[f64], index: i64) -> EncoderResult<f64> {
    usize::try_from(index)
        .ok()
        .and_then(|position| peak.get(position).copied())
        .ok_or_else(|| error::index_owned("list index out of range".to_owned()))
}

/// One raw cell read with the same `IndexError` domain.
pub fn cell_get(record: &[i64], index: i64) -> EncoderResult<i64> {
    usize::try_from(index)
        .ok()
        .and_then(|position| record.get(position).copied())
        .ok_or_else(|| error::index_owned("list index out of range".to_owned()))
}

/// One raw cell write; list assignment never grows the record.
pub(crate) fn cell_put(record: &mut Cells, index: i64, value: i64) -> EncoderResult<()> {
    let slot = usize::try_from(index)
        .ok()
        .and_then(|position| record.get_mut(position))
        .ok_or_else(|| error::index_owned("list assignment index out of range".to_owned()))?;
    *slot = value;
    Ok(())
}

/// `record[start:stop]` with the negative-index clamping CPython performs
/// before slicing.  Shared by every port that reads the level and position
/// runs out of a raw gain record (native_gain_schedule.py:16,
/// native_gain_modes.py:13, native_gain_stereo_post.py).
pub fn slice_cells(record: &[i64], start: i64, stop: i64) -> Cells {
    let length = record.len() as i64;
    let clamp = |index: i64| -> i64 {
        let shifted = if index < 0 { index + length } else { index };
        shifted.clamp(0, length)
    };
    let first = clamp(start);
    let last = clamp(stop).max(first);
    record[first as usize..last as usize].to_vec()
}

/// `level` (native_gain_candidates.py:14-16): log2 of the peak ratio, falling
/// back to the quarter product once the reference sits at or below the floor.
pub fn level(reference: f64, peak: f64) -> EncoderResult<f64> {
    let block = candidate_constants()?;
    let ratio = if reference > block.floor {
        peak / reference
    } else {
        peak * block.quarter
    };
    scaled_log(ratio, block.log2e)
}

/// `feedback_level` (native_gain_candidates.py:20-22): the quantized level plus
/// the residual taken before any budget clipping.
pub fn feedback_level(z: f64, count: i64, record: &[i64]) -> EncoderResult<(i64, i64)> {
    let block = candidate_constants()?;
    let offset = if count != 0 && z >= block.feedback_limit {
        f_bits(cell_get(record, count + 14)?)?
    } else {
        block.half
    };
    let k = truncate_int(z + offset);
    Ok((k, b_bits(z - k as f64)?))
}

/// The `forward` pointer quadruple `(first, total, cap, used)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForwardPtr {
    /// First-rounding flag, cleared by the `elif first:` arm.
    pub first: i64,
    /// Accumulated level total.
    pub total: i64,
    /// Signed budget cap cell.
    pub cap: i64,
    /// Signed budget consumption cell.
    pub used: i64,
}

/// `forward` (native RVA 0x29b950): ascending candidate scan.
#[allow(clippy::too_many_arguments)]
pub fn forward(
    n: i64,
    step: i64,
    count: i64,
    other: i64,
    peak: &[f64],
    reference: f64,
    late_reference: f64,
    threshold: f64,
    flag: i64,
    ptr: ForwardPtr,
    record: &[i64],
) -> EncoderResult<(i64, ForwardPtr, Cells)> {
    let block = candidate_constants()?;
    let mut rec: Cells = record.to_vec();
    let ForwardPtr {
        mut first,
        mut total,
        cap,
        mut used,
    } = ptr;
    if n <= 0 {
        return Ok((
            count,
            ForwardPtr {
                first,
                total,
                cap,
                used,
            },
            rec,
        ));
    }
    // Loop-carried state: the reference never re-reads the arguments.
    let mut reference = reference;
    let mut late_reference = late_reference;
    let mut count = count;
    let mut index = 0i64;
    while index < n {
        if count + other >= 6 {
            break;
        }
        let value = peak_at(peak, index)?;
        if value > reference {
            reference = value;
        }
        if count == 0 && late_reference >= block.zero {
            if value > late_reference {
                late_reference = value;
            }
            if index > 25 && reference > late_reference {
                reference = late_reference;
            }
        }
        let val = peak_at(peak, index + step)?;
        if val > reference * threshold {
            let z = level(reference, val)?;
            // `residual` only exists on the feedback arm, exactly as in Python.
            let (k, residual) = if flag != 0 {
                let (k, residual) = feedback_level(z, count, &rec)?;
                (k, Some(residual))
            } else if first != 0 {
                first = 0;
                (truncate_int(z), None)
            } else {
                (truncate_int(z + block.half64), None)
            };
            if k > 0 {
                let mut k = k;
                k = if i_cell(cap) - i_cell(used) < k {
                    i_cell(cap) - i_cell(used)
                } else {
                    k
                };
                if k > 0 {
                    used += k;
                    total += k;
                    cell_put(&mut rec, count + 8, k)?;
                    cell_put(&mut rec, count + 1, index + step - 1)?;
                    if flag != 0 {
                        cell_put(&mut rec, count + 15, residual.unwrap_or_default())?;
                    }
                    count += 1;
                }
            }
        }
        index += step;
    }
    Ok((
        count,
        ForwardPtr {
            first,
            total,
            cap,
            used,
        },
        rec,
    ))
}

/// The `backward` pointer triple `(used, cap, outref)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackwardPtr {
    /// Signed budget consumption cell.
    pub used: i64,
    /// Signed budget cap cell.
    pub cap: i64,
    /// Reference published when the first candidate lands.
    pub outref: i64,
}

/// `backward` (native RVA 0x29bb30): descending candidate scan.
#[allow(clippy::too_many_arguments)]
pub fn backward(
    start: i64,
    step: i64,
    other: i64,
    mut count: i64,
    skip_initial: i64,
    peak: &[f64],
    raw: &[f64],
    reference: f64,
    threshold: f64,
    flag: i64,
    ptr: BackwardPtr,
    record: &[i64],
) -> EncoderResult<(i64, BackwardPtr, Cells)> {
    let block = candidate_constants()?;
    let mut rec: Cells = record.to_vec();
    let BackwardPtr {
        mut used,
        cap,
        mut outref,
    } = ptr;
    if start >= 32 {
        return Ok((count, BackwardPtr { used, cap, outref }, rec));
    }
    let mut reference = reference;
    let mut index = 32i64;
    while index > start {
        let value = peak_at(peak, index)?;
        if value > reference && (index != 32 || skip_initial == 0) {
            reference = value;
        }
        let val = peak_at(peak, index - 1)?;
        if val > reference * threshold {
            let z = level(reference, val)?;
            let (k, residual) = if flag != 0 {
                let (k, residual) = feedback_level(z, count, &rec)?;
                (k, Some(residual))
            } else {
                (truncate_int(z + block.half64), None)
            };
            if k > 0 {
                let mut k = k;
                k = if i_cell(cap) - i_cell(used) < k {
                    i_cell(cap) - i_cell(used)
                } else {
                    k
                };
                if k > 0 {
                    used += k;
                    cell_put(&mut rec, count + 8, k)?;
                    cell_put(&mut rec, count + 1, index)?;
                    if flag != 0 {
                        cell_put(&mut rec, count + 15, residual.unwrap_or_default())?;
                    }
                    if count == 0 {
                        outref = b_bits(reference)?;
                    }
                    // `range(i-1, i-step, -1)`: step-1 cells, descending,
                    // stopping at the first raw peak above the current one.
                    for j in ((index - step + 1)..index).rev() {
                        if peak_at(raw, j)? > value {
                            break;
                        }
                        cell_put(&mut rec, count + 1, j)?;
                    }
                    count += 1;
                }
            }
            if other + count >= 7 {
                break;
            }
        }
        index -= step;
    }
    Ok((count, BackwardPtr { used, cap, outref }, rec))
}

/// `candidate_windows` (native_gain_candidates.py:74-81): the three peak views
/// every scheduler call rebuilds from one detector record.
#[derive(Clone, Debug, PartialEq)]
pub struct CandidateWindows {
    /// `raw`: the 65-cell detector window.
    pub raw: Vec<f64>,
    /// `pair`: the 36 duplicated-pair cells.
    pub pair: Vec<f64>,
    /// `quad`: each pair maximum repeated four times.
    pub quad: Vec<f64>,
}

/// Rebuild `raw`, `pair` and `quad` exactly as the four callers 0x29a4cf,
/// 0x29a8a2, 0x29ab7d and 0x29acc8 do.
pub fn candidate_windows(window: &[f64], pairs: &[f64]) -> EncoderResult<CandidateWindows> {
    let mut quad = Vec::with_capacity(36);
    let mut index = 0i64;
    while index < 36 {
        let first = peak_at(pairs, index)?;
        let second = peak_at(pairs, index + 2)?;
        // `max(a, b)` keeps the first operand unless the second is larger.
        let best = if second > first { second } else { first };
        for _ in 0..4 {
            quad.push(best);
        }
        index += 4;
    }
    Ok(CandidateWindows {
        raw: window.to_vec(),
        pair: pairs.to_vec(),
        quad,
    })
}
