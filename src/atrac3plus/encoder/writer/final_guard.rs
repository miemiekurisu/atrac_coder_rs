//! Final side-information guard, 1:1 with native_final_guard.py.
//!
//! Native 0x2810d0 guard plus the 0x2814f0 recovery.  Natural stereo and all
//! twelve distinct error exits are reproduced; the predicate set is exactly the
//! one the reference validates dynamically, not a proof of every combination.
//!
//! The quantised bridge connect_quantized_guard consumes the allocation
//! backend and is therefore part of the DSP stage, not of this writer layer.

use super::bits::{i32 as wrap32, index_error, list_assign_index_error, s16, span};
use super::state::FrameState;
use crate::atrac3plus::encoder::error::EncoderResult;

/// Read one budget DWORD, reproducing the plain read IndexError.
fn read_slot(values: &[i64], index: usize) -> EncoderResult<i64> {
    values.get(index).copied().ok_or_else(index_error)
}

/// Write one budget DWORD, reproducing the assignment IndexError.
fn write_slot(values: &mut [i64], index: usize, value: i64) -> EncoderResult<()> {
    let slot = values.get_mut(index).ok_or_else(list_assign_index_error)?;
    *slot = value;
    Ok(())
}

/// error_condition: the twelve native error exits, as (channel, code).
pub fn error_condition(state: &FrameState) -> Option<(i64, i64)> {
    let units = wrap32(state.side_units);
    let active = wrap32(state.active_units);
    if units == 29 || units == 30 || units == 31 {
        return Some((0, 0x82));
    }
    for (channel, record) in state.channels.iter().enumerate() {
        let index = channel as i64;
        if record
            .wl
            .iter()
            .any(|word| !(0..8).contains(&wrap32(*word)))
        {
            return Some((index, 0x83));
        }
        let mode = wrap32(record.wl_record[0]);
        let split = wrap32(record.wl_record[1]);
        let submode = wrap32(record.wl_record[2]);
        let count = wrap32(record.wl_record[3]);
        let tail = wrap32(record.wl_record[4]);
        if mode == 0 {
            continue;
        }
        if channel == 0 && mode == 1 && count > 0 && !(0..=count).contains(&split) {
            return Some((index, 0x85));
        }
        if submode == 0 {
            continue;
        }
        if count > units {
            return Some((index, 0x87));
        }
        if submode != 3 {
            continue;
        }
        if channel == 0 && (count > wrap32(units - tail) || wrap32(units - tail) >= units) {
            return Some((index, 0x84));
        }
        if channel != 0 && (count >= wrap32(count + tail) || wrap32(count + tail) > units) {
            return Some((index, 0x86));
        }
    }
    for (channel, record) in state.channels.iter().enumerate() {
        let index = channel as i64;
        if record
            .sf
            .iter()
            .any(|word| !(0..64).contains(&wrap32(*word)))
        {
            return Some((index, 0x88));
        }
        let mode = wrap32(record.sf_record[0]);
        let count = wrap32(record.sf_record[1]);
        let width = wrap32(record.sf_record[2]);
        let submode = wrap32(record.sf_record[3]);
        if channel == 0 && mode == 1 {
            if !(0..=active).contains(&count) {
                return Some((index, if submode == 3 { 0x8b } else { 0x8a }));
            }
            if submode != 3 && width > 6 {
                return Some((index, 0x89));
            }
        }
    }
    let limit = if state.index_extended != 0 { 8 } else { 4 };
    for (channel, record) in state.channels.iter().enumerate() {
        let index = channel as i64;
        if record
            .indices
            .iter()
            .any(|word| !(0..limit).contains(&wrap32(*word)))
        {
            return Some((index, 0x8c));
        }
        let mode = wrap32(record.index_record[0]);
        let count = wrap32(record.index_record[1]);
        let marker = wrap32(record.index_record[2]);
        let guarded = (channel == 0 && mode < 3) || channel == 1;
        if guarded && marker != 0 && !(0..=active).contains(&count) {
            return Some((index, 0x8d));
        }
    }
    None
}
/// flag_cost: the two-bit flag preamble cost for an all-zero or all-set record.
///
/// Returns the rebuilt record (a two-bit preamble followed by the original
/// payload from index 2 on) plus the bits it costs.
pub fn flag_cost(record: &[i64], n: i64) -> (Vec<i64>, i64) {
    let window = span(record, 2, 2i64.saturating_add(n.max(0)));
    let total = wrap32(
        window
            .iter()
            .fold(0i64, |sum, value| sum.wrapping_add(*value)),
    );
    let payload = span(record, 2, i64::MAX);
    if total == 0 {
        let mut rebuilt = vec![0, 0];
        rebuilt.extend_from_slice(payload);
        return (rebuilt, 1);
    }
    if total == n {
        let mut rebuilt = vec![1, 0];
        rebuilt.extend_from_slice(payload);
        return (rebuilt, 2);
    }
    let mut rebuilt = vec![1, 1];
    rebuilt.extend_from_slice(payload);
    (rebuilt, n.wrapping_add(2))
}

/// finish_guard: the 0x2814f0 recovery.
///
/// On a clean frame the deep copy is returned untouched with no failure.
/// Otherwise every allocation is collapsed to the empty frame, the budget
/// DWORDs are recomputed from the collapsed records, and both channels carry
/// the same error code, matching the shared error record seen in the captured
/// native context.
pub fn finish_guard(state: &FrameState) -> EncoderResult<(FrameState, Option<(i64, i64)>)> {
    let mut updated = state.clone();
    let Some(fail) = error_condition(&updated) else {
        return Ok((updated, None));
    };
    let (channel, code) = fail;
    let channels = updated.channels.len();
    if code == 0x82 {
        updated.side_units = 32;
        updated.side_bands = 16;
    }
    updated.active_units = 0;
    updated.active_bands = 0;
    updated.empty = 1;
    write_slot(
        &mut updated.budget_fields,
        1,
        s16((updated.side_units * 3 + 2) * channels as i64),
    )?;
    for slot in 2..=5 {
        write_slot(&mut updated.budget_fields, slot, 0)?;
    }
    if channels == 2 {
        for index in 0..updated.stereo_flags.len() {
            let record = updated.stereo_flags[index].clone();
            let (flags, cost) = flag_cost(&record, 0);
            let slot = updated
                .stereo_flags
                .get_mut(index)
                .ok_or_else(list_assign_index_error)?;
            *slot = flags;
            let previous = read_slot(&updated.budget_fields, 4)?;
            write_slot(&mut updated.budget_fields, 4, s16(previous + cost))?;
        }
    }
    let side_bands = updated.side_bands;
    for record in updated.channels.iter_mut() {
        record.wl_record[0] = 0;
        record.wl = vec![0; 32];
        record.coeff = vec![0; 2048];
        let previous_flags = record.band_flags.clone();
        let (flags, cost) = flag_cost(&previous_flags, side_bands);
        record.band_flags = flags;
        let previous = read_slot(&updated.budget_fields, 5)?;
        write_slot(&mut updated.budget_fields, 5, s16(previous + cost))?;
    }
    let mut base = 0i64;
    for slot in [0usize, 1, 2, 3, 5, 6, 7, 8] {
        base = base.wrapping_add(read_slot(&updated.budget_fields, slot)?);
    }
    write_slot(&mut updated.budget_fields, 9, s16(base))?;
    let used = read_slot(&updated.budget_fields, 9)? + read_slot(&updated.budget_fields, 4)?;
    write_slot(&mut updated.budget_fields, 11, s16(used))?;
    for record in updated.channels.iter_mut() {
        record.error = Some(code);
    }
    Ok((updated, Some((channel, code))))
}
