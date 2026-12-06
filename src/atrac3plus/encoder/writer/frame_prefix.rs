//! Frame prefix writer, 1:1 with native_frame_prefix.py.
//!
//! Covers the 28c6e0 / 28c8e0 / 28cfe0 direct CT block, the 292d40 / 293160
//! spectrum block with its per-channel 4-bit auxiliary bands, the 292c50 flag
//! record, the reversed stereo flag stream and the prefix assembly that
//! returns the individual cursor boundaries.
//!
//! Descriptor constants, the index mapping, the unit offset table and the
//! coefficient books all come from the baked tables, so the writer performs no
//! file IO.  Restricted CT mode 0 with family flag 0 is enforced up front
//! exactly like the reference NotImplementedError guard.

use super::bits::{
    at, bytes_index_error, head, number, python_slot, span, tuple_index_error, tuple_value, value,
    value_owned, write_bits,
};
use super::sf_writer::write_scalefactors;
use super::spectrum::encode_quantized_unit;
use super::state::{FrameEnds, FrameState, PrefixParams};
use super::wl_modes::write_wordlengths;
use crate::atrac3plus::encoder::error::{key_owned, EncoderError, EncoderResult};
use crate::atrac3plus::encoder::tables::encoder_book;
use crate::atrac3plus::spectrum::{unit_offsets, SPECTRAL_TABLE_BASE};
use crate::atrac3plus::tables::{blob, EXTRA_COUNTS_BIN, MAPPING_BIN};

/// 28c6e0 / 28c8e0 / 28cfe0: full active extent, restricted indices.
pub fn write_direct_ct(
    buffer: &mut [u8],
    position: usize,
    wl: &[&[i64]; 2],
    indices: &[&[i64]; 2],
    families: [i64; 2],
    used: i64,
) -> EncoderResult<usize> {
    if used == 0 {
        return Ok(position);
    }
    let mut pos = write_bits(buffer, position, 0, 1)?;
    for channel in 0..2usize {
        let family = families[channel];
        if family != 0 && family != 1 {
            return Err(value("CT family"));
        }
        pos = write_bits(buffer, pos, family, 1)?;
        pos = write_bits(buffer, pos, 0, 2)?;
        pos = write_bits(buffer, pos, 0, 1)?;
        for index in 0..used.max(0) {
            let slot = usize::try_from(index).unwrap_or(usize::MAX);
            let present = at(wl[channel], slot)? != 0;
            let copied = channel != 0 && at(wl[0], slot)? != 0;
            let width = if present {
                2
            } else if copied {
                1
            } else {
                0
            };
            if width == 0 {
                continue;
            }
            let word = at(indices[channel], slot)?;
            if word < 0 || word >= (1i64 << width) {
                return Err(tuple_value(&[
                    "'CT value'".to_string(),
                    number(channel as i64),
                    number(index),
                    number(word),
                    number(width),
                ]));
            }
            pos = write_bits(buffer, pos, word, width)?;
        }
    }
    Ok(pos)
}

/// 292d40 / 293160, including the per-channel 4-bit auxiliary bands.
#[allow(clippy::too_many_arguments)]
pub fn write_spectra(
    buffer: &mut [u8],
    position: usize,
    wl: &[&[i64]; 2],
    indices: &[&[i64]; 2],
    families: [i64; 2],
    used: i64,
    active_bands: i64,
    coeff: &[&[i64]; 2],
    band: &[Vec<i64>; 2],
) -> EncoderResult<usize> {
    let mapping = blob(MAPPING_BIN);
    let counts = blob(EXTRA_COUNTS_BIN);
    let offsets = unit_offsets();
    let mut pos = position;
    for channel in 0..2usize {
        let family = families[channel];
        for index in 0..used.max(0) {
            let slot = usize::try_from(index).unwrap_or(usize::MAX);
            let width = at(wl[channel], slot)?;
            if width == 0 {
                continue;
            }
            let symbol = at(indices[channel], slot)?;
            let lookup = 4 * (7 * family + width) + symbol;
            let mapped = i64::from(
                python_slot(mapping.len(), lookup)
                    .and_then(|place| mapping.get(place).copied())
                    .ok_or_else(bytes_index_error)?,
            );
            let addr = SPECTRAL_TABLE_BASE as i64 + 24 * (7 * (mapped + 8 * family) + width);
            let book = u32::try_from(addr)
                .ok()
                .and_then(encoder_book)
                .ok_or_else(|| key_owned(addr))?;
            let first = i64::try_from(*offsets.get(slot).ok_or_else(tuple_index_error)?).unwrap();
            let last = i64::try_from(
                *offsets
                    .get(slot.wrapping_add(1))
                    .ok_or_else(tuple_index_error)?,
            )
            .unwrap();
            pos = encode_quantized_unit(
                buffer,
                pos,
                span(coeff[channel], first, last),
                &book.descriptor,
                book.codewords,
            )?;
        }
        if used > 2 {
            let place = python_slot(counts.len(), active_bands).ok_or_else(bytes_index_error)?;
            for word in head(&band[channel], i64::from(counts[place]) + 1) {
                if !(0..=15).contains(word) {
                    return Err(value("aux band"));
                }
                pos = write_bits(buffer, pos, *word, 4)?;
            }
        }
    }
    Ok(pos)
}
/// Python tuple unpacking of record[:2] for a two field flag header.
fn unpack_two(record: &[i64]) -> EncoderResult<(i64, i64)> {
    if record.len() < 2 {
        return Err(value_owned(format!(
            "not enough values to unpack (expected 2, got {})",
            record.len()
        )));
    }
    Ok((record[0], record[1]))
}

/// 292c50: active flag, individual flag, then the per-band flags.
pub fn write_flag_record(
    buffer: &mut [u8],
    position: usize,
    record: &[i64],
    n: i64,
) -> EncoderResult<usize> {
    let (first, second) = unpack_two(record)?;
    if !matches!(first, 0 | 1) || !matches!(second, 0 | 1) {
        return Err(value("flag record"));
    }
    let mut pos = write_bits(buffer, position, first, 1)?;
    if first != 0 {
        pos = write_bits(buffer, pos, second, 1)?;
        if second != 0 {
            for word in span(record, 2, 2i64.saturating_add(n)) {
                if !matches!(*word, 0 | 1) {
                    return Err(value("band flag"));
                }
                pos = write_bits(buffer, pos, *word, 1)?;
            }
        }
    }
    Ok(pos)
}

/// The stereo flag records are emitted in reverse order.
pub fn write_stereo_flags(
    buffer: &mut [u8],
    position: usize,
    state: &FrameState,
) -> EncoderResult<usize> {
    let mut pos = position;
    for record in state.stereo_flags.iter().rev() {
        pos = write_flag_record(buffer, pos, record, state.active_bands)?;
    }
    Ok(pos)
}

/// Emit unit count, wordlengths, scale factors, CT words, spectra and stereo
/// flags; pos is the unit header cursor, not the start of the frame.
pub fn write_frame_prefix(
    buffer: &mut [u8],
    position: usize,
    state: &FrameState,
    params: &PrefixParams,
) -> EncoderResult<FrameEnds> {
    let units = state.side_units;
    let used = state.active_units;
    let wl = [
        state.channels[0].wl.as_slice(),
        state.channels[1].wl.as_slice(),
    ];
    let sf = [
        state.channels[0].sf.as_slice(),
        state.channels[1].sf.as_slice(),
    ];
    let indices = [
        state.channels[0].indices.as_slice(),
        state.channels[1].indices.as_slice(),
    ];
    let coeff = [
        state.channels[0].coeff.as_slice(),
        state.channels[1].coeff.as_slice(),
    ];
    let indirect = used != 0
        && state
            .channels
            .iter()
            .any(|channel| channel.index_record[0] != 0 || channel.index_record[2] != 0);
    if state.index_extended != 0 || indirect {
        return Err(EncoderError::Unported("non-direct CT mode"));
    }
    let mut pos = write_bits(buffer, position, units - 1, 5)?;
    pos = write_bits(buffer, pos, state.empty, 1)?;
    let header = pos;
    let wl_end = write_wordlengths(
        buffer,
        pos,
        head(wl[0], units),
        head(wl[1], units),
        params.wl_compressed,
    )?
    .0;
    pos = wl_end;
    let sf_end = write_scalefactors(
        buffer,
        pos,
        &sf,
        used,
        params.sf_groups,
        params.sf_compressed,
    )?
    .0;
    pos = sf_end;
    let ct_end = write_direct_ct(buffer, pos, &wl, &indices, params.families, used)?;
    pos = ct_end;
    let spectrum = write_spectra(
        buffer,
        pos,
        &wl,
        &indices,
        params.families,
        used,
        state.active_bands,
        &coeff,
        &params.band,
    )?;
    pos = spectrum;
    let stereo_flags = write_stereo_flags(buffer, pos, state)?;
    Ok(FrameEnds {
        header,
        wl: wl_end,
        sf: sf_end,
        ct: ct_end,
        spectrum,
        stereo_flags,
        ..FrameEnds::default()
    })
}
