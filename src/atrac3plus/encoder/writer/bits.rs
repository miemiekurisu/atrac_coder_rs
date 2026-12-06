//! Frame bit writer leaves, 1:1 with `native_dsp.write_bits` (294fc0..295040).
//!
//! The reference OR-inserts bits into zeroed memory, so the writer never
//! clears a destination bit.  Every domain check is reproduced verbatim
//! because the golden oracle records `ValueError` messages.

pub use crate::atrac3plus::encoder::error::{unported_owned, value, value_owned};
use crate::atrac3plus::encoder::error::{EncoderError, EncoderResult};

/// 294fc0..295040: `write_bits(buffer, position, value, width)`.
pub fn write_bits(
    buffer: &mut [u8],
    position: usize,
    value: i64,
    width: i64,
) -> EncoderResult<usize> {
    if !(1..=12).contains(&width)
        || position as i64 + width > buffer.len() as i64 * 8
        || !(0..=0xffff_ffff).contains(&value)
    {
        return Err(value_owned("unverified writer domain".to_string()));
    }
    let width = width as u32;
    for index in 0..width {
        let slot = position + index as usize;
        let bit = (value >> (width - 1 - index)) as u8 & 1;
        buffer[slot / 8] |= bit << (7 - slot % 8);
    }
    Ok(position + width as usize)
}

/// `write_bits` for a literal value known to fit `width` bits.
pub fn write_u32(
    buffer: &mut [u8],
    position: usize,
    value: u32,
    width: u32,
) -> EncoderResult<usize> {
    write_bits(buffer, position, value as i64, width as i64)
}

/// `native_initial.i32`.
#[inline]
pub fn i32(value: i64) -> i64 {
    (value as u32) as i32 as i64
}

/// `native_initial.s16`.
#[inline]
pub fn s16(value: i64) -> i64 {
    (value as u16) as i16 as i64
}

/// Python renders a tuple exception argument with `repr`, e.g.
/// `ValueError(('CT value', 1, 3, 4, 2))` stringifies to the tuple source.
pub fn tuple_value(parts: &[String]) -> EncoderError {
    value_owned(format!("({})", parts.join(", ")))
}

/// `NotImplementedError` carrying a run-time tuple message.
pub fn unported_tuple(parts: &[String]) -> EncoderError {
    unported_owned(format!("({})", parts.join(", ")))
}

/// `int` decimal rendering shared by the tuple messages.
pub fn number(value: i64) -> String {
    value.to_string()
}
/// `ValueError` whose tuple argument starts with a literal name, e.g.
/// `ValueError(('SF width', v, w))` stringifies with the name quoted.
pub fn named_value(name: &str, parts: &[String]) -> EncoderError {
    let mut fields = Vec::with_capacity(parts.len() + 1);
    fields.push(format!("'{name}'"));
    fields.extend_from_slice(parts);
    tuple_value(&fields)
}

/// `IndexError: list index out of range`, the domain violation the reference
/// reaches only through a table lookup the syntax checks should have caught.
pub fn index_error() -> EncoderError {
    crate::atrac3plus::encoder::error::index_owned("list index out of range".to_string())
}

/// `AssertionError` whose argument is a run-time tuple.
pub fn assert_tuple(parts: &[String]) -> EncoderError {
    crate::atrac3plus::encoder::error::assertion_owned(format!("({})", parts.join(", ")))
}

/// Bare `AssertionError` with an empty message, e.g. `assert n>0`.
pub fn assert_failed() -> EncoderError {
    crate::atrac3plus::encoder::error::assertion_owned(String::new())
}

/// `IndexError: tuple index out of range` from `VLCTable.lengths[symbol]`.
pub fn tuple_index_error() -> EncoderError {
    crate::atrac3plus::encoder::error::index_owned("tuple index out of range".to_string())
}

/// `IndexError: index out of range` from a `bytes` table lookup.
pub fn bytes_index_error() -> EncoderError {
    crate::atrac3plus::encoder::error::index_owned("index out of range".to_string())
}

/// Python `values[:n]`, including the negative-extent form the reference
/// reaches through `state['side_units']`.
pub fn head<T>(values: &[T], n: i64) -> &[T] {
    let end = if n >= 0 {
        usize::try_from(n).unwrap_or(values.len()).min(values.len())
    } else {
        values
            .len()
            .saturating_sub(usize::try_from(n.unsigned_abs()).unwrap_or(usize::MAX))
    };
    &values[..end]
}

/// Python `values[start:end]` with either bound negative or out of range.
pub fn span<T>(values: &[T], start: i64, end: i64) -> &[T] {
    let length = values.len();
    let bound = |value: i64| {
        if value >= 0 {
            usize::try_from(value).unwrap_or(length).min(length)
        } else {
            length.saturating_sub(usize::try_from(value.unsigned_abs()).unwrap_or(usize::MAX))
        }
    };
    let first = bound(start);
    let last = bound(end).max(first);
    &values[first..last]
}

/// `values[index]` where the reference would raise `IndexError`.
pub fn at(values: &[i64], index: usize) -> EncoderResult<i64> {
    values.get(index).copied().ok_or_else(index_error)
}

/// Python sequence indexing with negative wrap; None means `IndexError`.
pub fn python_slot(length: usize, index: i64) -> Option<usize> {
    let resolved = if index >= 0 {
        Some(index)
    } else {
        (length as i64).checked_add(index)
    }?;
    usize::try_from(resolved)
        .ok()
        .filter(|value| *value < length)
}

/// `IndexError: list assignment index out of range`, the guard failure mode
/// for a state whose budget DWORD list is too short.
pub fn list_assign_index_error() -> EncoderError {
    crate::atrac3plus::encoder::error::index_owned("list assignment index out of range".to_string())
}

/// Non-negative Python loop bound as a Rust `usize`.
pub fn extent(value: i64) -> EncoderResult<usize> {
    usize::try_from(value).map_err(|_| index_error())
}

/// Python `int(x < y)` for the VLC table selectors.
#[inline]
pub fn flag(condition: bool) -> i64 {
    i64::from(condition)
}
