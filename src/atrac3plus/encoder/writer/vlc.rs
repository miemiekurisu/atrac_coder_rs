//! Shared VLC code resolution for the writer side.
//!
//! The reference derives a codeword by scanning a book lookup for the symbol
//! and demanding exactly one distinct prefix (`native_wl_modes._write_vlc` and
//! `native_frame_tail._code`).  Both error texts are reproduced verbatim.

use super::bits::{
    assert_failed, python_slot, tuple_index_error, tuple_value, value, value_owned, write_u32,
};
use crate::atrac3plus::encoder::error::EncoderResult;
use crate::atrac3plus::tables::Vlc;

/// Distinct prefixes that select `symbol`, ascending (the order the reference
/// set renders in the `ambiguous VLC` message).
fn prefixes(table: &Vlc, symbol: i64, length: u32) -> Vec<u32> {
    let mut codes: Vec<u32> = Vec::new();
    let shift = table.width - length;
    for (index, entry) in table.lookup.iter().enumerate() {
        if i64::from(*entry) != symbol {
            continue;
        }
        let code = (index as u32) >> shift;
        if !codes.contains(&code) {
            codes.push(code);
        }
    }
    codes.sort_unstable();
    codes
}

/// `native_wl_modes._write_vlc`, reused verbatim by `native_sf_writer.vlc`.
pub fn write_vlc(
    buffer: &mut [u8],
    position: usize,
    value: i64,
    table: &Vlc,
) -> EncoderResult<usize> {
    // `table.lengths[value]`: Python tuple indexing, so a negative symbol
    // wraps and anything else out of range is the bare IndexError.
    let slot = python_slot(table.lengths.len(), value).ok_or_else(tuple_index_error)?;
    let length = u32::from(table.lengths[slot]);
    if !(1..=table.width).contains(&length) {
        return Err(value_owned("invalid WL VLC symbol".to_string()));
    }
    let codes = prefixes(table, value, length);
    if codes.len() != 1 {
        return Err(value_owned("nonunique WL VLC code".to_string()));
    }
    write_u32(buffer, position, codes[0], length)
}

/// `native_frame_tail._code`: `assert n > 0` then a unique prefix.
pub fn vlc_code(table: &Vlc, symbol: i64) -> EncoderResult<(u32, u32)> {
    let slot = python_slot(table.lengths.len(), symbol).ok_or_else(tuple_index_error)?;
    let length = u32::from(table.lengths[slot]);
    if length == 0 {
        return Err(assert_failed());
    }
    if length > table.width {
        return Err(value("negative shift count"));
    }
    let codes = prefixes(table, symbol, length);
    if codes.len() != 1 {
        let rendered: Vec<String> = codes.iter().map(|code| code.to_string()).collect();
        return Err(tuple_value(&[
            "'ambiguous VLC'".to_string(),
            symbol.to_string(),
            format!("{{{}}}", rendered.join(", ")),
        ]));
    }
    Ok((codes[0], length))
}

/// `native_frame_tail.vlc`: resolve the code, then `put(code, length)`.
pub fn put_vlc(
    buffer: &mut [u8],
    position: usize,
    table: &Vlc,
    value: i64,
) -> EncoderResult<usize> {
    let (code, length) = vlc_code(table, value)?;
    super::bits::write_bits(buffer, position, i64::from(code), i64::from(length))
}
