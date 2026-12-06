//! Stereo scale-factor bit writer, 1:1 with native_sf_writer.py (native
//! 291a10 / 291b40 plus the R43 mode search).
//!
//! The reference resolves the four big and four small SF codebooks out of the
//! loaded table image; here they come from the baked codebook table, so no
//! file is read at run time.  The SF width guard is checked before the write,
//! exactly like the nested bits helper, so a zero width never validates its
//! value and a negative width reports the shift error instead.

use super::bits::{
    assert_tuple, at, index_error, named_value, number, span, tuple_index_error, write_bits,
};
use super::sf_modes::{modes_repr, sf_select, shape_residual, SfRecord};
use super::vlc::write_vlc;
use crate::atrac3plus::encoder::error::{type_error, value, value_owned, EncoderResult};
use crate::atrac3plus::encoder::tables::SF_MODE_OFFSETS;
use crate::atrac3plus::tables::vlc;

/// Base addresses of the big and small scale-factor codebook families.
const SF_BOOKS_BIG: u32 = 0x2a9b68;
const SF_BOOKS_SMALL: u32 = 0x2a9bc8;

/// The nested bits helper: the width guard runs first, so width zero consumes
/// nothing and width below zero reports the Python shift failure.
fn sf_bits(buffer: &mut [u8], position: &mut usize, value: i64, width: i64) -> EncoderResult<()> {
    if width == 0 {
        return Ok(());
    }
    if width < 0 {
        return Err(value_owned("negative shift count".to_string()));
    }
    let bound = if width >= i64::from(i32::BITS) {
        i64::MAX
    } else {
        1i64 << width
    };
    if !(0..bound).contains(&value) {
        return Err(named_value("SF width", &[number(value), number(width)]));
    }
    *position = write_bits(buffer, *position, value, width)?;
    Ok(())
}

/// The nested vlc helper: mask the symbol, then reuse the WL VLC writer.
fn sf_vlc(
    buffer: &mut [u8],
    position: &mut usize,
    value: i64,
    book: i64,
    small: bool,
) -> EncoderResult<()> {
    let mask = if small { 15 } else { 63 };
    let address = if small { SF_BOOKS_SMALL } else { SF_BOOKS_BIG };
    let index = u32::try_from(book).map_err(|_| tuple_index_error())?;
    let table = vlc(address + 24 * index);
    *position = write_vlc(buffer, *position, value & mask, &table)?;
    Ok(())
}

/// Left variant: variant zero is verbatim, the others add the baked offset
/// slice starting at 32 * (variant - 1) with the open upper bound the
/// reference relies on zip to truncate.
fn offset_variant(left: &[i64], variant: i64) -> Vec<i64> {
    if variant == 0 {
        return left.to_vec();
    }
    let offsets = span(&SF_MODE_OFFSETS, 32 * (variant - 1), i64::MAX);
    left.iter()
        .zip(offsets.iter())
        .map(|(value, offset)| value + i64::from(*offset))
        .collect()
}

/// write_scalefactors: emit both channel SF bodies and return the mode
/// records the caller feeds back into the semantic state.
pub fn write_scalefactors(
    buffer: &mut [u8],
    position: usize,
    sf: &[&[i64]; 2],
    n: i64,
    groups: usize,
    compressed: bool,
) -> EncoderResult<(usize, Option<[SfRecord; 2]>)> {
    let start = position;
    if n == 0 {
        return Ok((position, None));
    }
    let (cost, modes) = sf_select(sf, n, groups, compressed)?;
    let left = super::bits::head(sf[0], n).to_vec();
    let right = super::bits::head(sf[1], n).to_vec();
    if left
        .iter()
        .chain(right.iter())
        .any(|value| !(0..64).contains(value))
    {
        return Err(value("SF range"));
    }
    let records = modes
        .as_ref()
        .ok_or_else(|| type_error("'NoneType' object is not subscriptable"))?;
    let mut pos = position;
    for channel in 0..2usize {
        let values = if channel == 0 { &left } else { &right };
        let record = &records[channel];
        let mode = record.int(0).ok_or_else(tuple_index_error)?;
        sf_bits(buffer, &mut pos, mode, 2)?;
        if mode == 0 {
            for value in values {
                sf_bits(buffer, &mut pos, *value, 6)?;
            }
            continue;
        }
        if channel == 1 {
            if mode == 3 {
                continue;
            }
            let book = record.int(2).ok_or_else(tuple_index_error)?;
            sf_bits(buffer, &mut pos, book, 2)?;
            let delta: Vec<i64> = left
                .iter()
                .zip(right.iter())
                .map(|(first, second)| second - first)
                .collect();
            for (index, item) in delta.iter().enumerate() {
                let slot = i64::try_from(index).unwrap_or(0);
                let symbol = if mode == 2 && slot != 0 {
                    item - at(&delta, index - 1)?
                } else {
                    *item
                };
                sf_vlc(buffer, &mut pos, symbol, book, false)?;
            }
            continue;
        }
        let (residual, shape, base) = shape_residual(&left, n, groups)?;
        if mode == 1 {
            let variant = record.int(2).ok_or_else(tuple_index_error)?;
            let (k, width, off) = record
                .triple(3)
                .ok_or_else(|| type_error("cannot unpack non-iterable int object"))?;
            sf_bits(buffer, &mut pos, variant, 2)?;
            if variant == 3 {
                sf_bits(buffer, &mut pos, base, 6)?;
                sf_bits(buffer, &mut pos, shape, 6)?;
                sf_bits(buffer, &mut pos, k, 5)?;
                sf_bits(buffer, &mut pos, width, 2)?;
                sf_bits(buffer, &mut pos, off + 7, 4)?;
                for value in span(&residual, 0, k) {
                    sf_bits(buffer, &mut pos, value + 7, 4)?;
                }
                for value in span(&residual, k, i64::MAX) {
                    sf_bits(buffer, &mut pos, value - off, width)?;
                }
            } else {
                let variants = offset_variant(&left, variant);
                sf_bits(buffer, &mut pos, k, 5)?;
                sf_bits(buffer, &mut pos, width, 3)?;
                sf_bits(buffer, &mut pos, off, 6)?;
                for value in span(&variants, 0, k) {
                    sf_bits(buffer, &mut pos, *value, 6)?;
                }
                for value in span(&variants, k, i64::MAX) {
                    sf_bits(buffer, &mut pos, value - off, width)?;
                }
            }
        } else if mode == 2 {
            let book = record.int(2).ok_or_else(tuple_index_error)?;
            sf_bits(buffer, &mut pos, book, 2)?;
            sf_bits(buffer, &mut pos, base, 6)?;
            sf_bits(buffer, &mut pos, shape, 6)?;
            for value in &residual {
                sf_vlc(buffer, &mut pos, *value, book, true)?;
            }
        } else if mode == 3 {
            let book = record
                .int(2)
                .ok_or_else(|| value("not enough values to unpack (expected 2, got 0)"))?;
            let variant = record
                .int(3)
                .ok_or_else(|| value("not enough values to unpack (expected 2, got 1)"))?;
            sf_bits(buffer, &mut pos, variant, 2)?;
            sf_bits(buffer, &mut pos, book, 2)?;
            if variant == 3 {
                sf_bits(buffer, &mut pos, base, 6)?;
                sf_bits(buffer, &mut pos, shape, 6)?;
                let leading = *residual.first().ok_or_else(index_error)?;
                sf_bits(buffer, &mut pos, leading + 8, 4)?;
                let tail = span(&residual, 1, i64::MAX);
                for (previous, current) in residual.iter().zip(tail.iter()) {
                    sf_vlc(buffer, &mut pos, current - previous, book, true)?;
                }
            } else {
                let variants = offset_variant(&left, variant);
                let leading = *variants.first().ok_or_else(index_error)?;
                sf_bits(buffer, &mut pos, leading, 6)?;
                let tail = span(&variants, 1, i64::MAX);
                for (previous, current) in variants.iter().zip(tail.iter()) {
                    sf_vlc(buffer, &mut pos, current - previous, book, false)?;
                }
            }
        }
    }
    let spent = i64::try_from(pos - start).unwrap_or(i64::MAX);
    if spent != cost {
        return Err(assert_tuple(&[
            number(spent),
            number(cost),
            modes_repr(&modes),
        ]));
    }
    Ok((pos, modes))
}
