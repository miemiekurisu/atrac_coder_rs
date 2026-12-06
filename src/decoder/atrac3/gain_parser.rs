//! Merged verbatim from the frozen reference crate `atrac_decoder` 0.1.1
//! (GPL-3.0-or-later, <https://github.com/miemiekurisu/atracdecoderrt>).
//! Only `crate::` module paths were rewritten to `crate::decoder::`; the
//! numeric code is untouched so it stays auditable against that reference.
//! Gain-envelope and sound-unit header parsing for LP2/LP4 frames.

use crate::decoder::atrac3::bits::read_native;
use crate::decoder::DecodeError;

/// Decoded per-band gain points plus header metadata for one channel.
pub struct GainFields {
    /// Four bands x (8 point pairs): `[loc0, lev0, loc1, lev1, ...]`, closed
    /// by a `(255, 4)` sentinel after the last real pair.
    pub metadata: [[u32; 16]; 4],
    pub cursor: u32,
    pub gain_extent: usize,
    pub band_header: u32,
    pub js_header: Option<[u8; 2]>,
}

/// Last retained byte (exclusive index) after stripping trailing `0xF8` pad.
pub fn lp4_retained_bytes(frame: &[u8]) -> usize {
    let mut j = frame.len() - 1;
    while j > 0 && frame[j] == 0xf8 {
        j -= 1;
    }
    j + 1
}

struct SourceWindow {
    data: Vec<u8>,
    bit: u32,
    band: u32,
    header: Option<[u8; 2]>,
}

/// Build the per-channel bit source: the LP4 right channel reverses the
/// retained prefix in place; everything else reads the frame directly. A
/// four-byte zero suffix is always appended for look-ahead safety.
fn source_window(frame: &[u8], lp4: bool, channel: usize) -> Result<SourceWindow, DecodeError> {
    if lp4 && channel == 1 {
        let retained = lp4_retained_bytes(frame);
        let mut data: Vec<u8> = frame[..retained].iter().rev().copied().collect();
        data.extend_from_slice(&frame[retained..]);
        if data.len() < 2 || data[1] & 12 != 12 {
            return Err(DecodeError::InvalidHeader);
        }
        let band = (data[1] & 3) as u32;
        let header = [data[0], data[1]];
        data.extend_from_slice(&[0, 0, 0, 0]);
        Ok(SourceWindow {
            data,
            bit: 16,
            band,
            header: Some(header),
        })
    } else {
        let offset = if lp4 { 0 } else { channel * 192 };
        let head = frame[offset];
        if head & 0xfc != 0xa0 {
            return Err(DecodeError::InvalidHeader);
        }
        let mut data = frame.to_vec();
        data.extend_from_slice(&[0, 0, 0, 0]);
        Ok(SourceWindow {
            data,
            bit: (offset as u32) * 8 + 8,
            band: (head & 3) as u32,
            header: None,
        })
    }
}

/// The zero-padded bit source for one channel (frame bytes plus suffix).
pub fn channel_data(frame: &[u8], lp4: bool, channel: usize) -> Result<Vec<u8>, DecodeError> {
    Ok(source_window(frame, lp4, channel)?.data)
}

pub fn parse_gain_fields(
    frame: &[u8],
    lp4: bool,
    channel: usize,
) -> Result<GainFields, DecodeError> {
    let sw = source_window(frame, lp4, channel)?;
    let data = &sw.data;
    let mut bit = sw.bit;
    let band = sw.band;
    let mut meta = [[0u32; 16]; 4];
    let mut extent = 0usize;
    for b in 0..4 {
        let mut n = 0u32;
        if (b as u32) <= band {
            n = read_native(data, bit, 13);
            bit += 3;
            if n != 0 {
                extent = (b + 1) * 256;
            }
            let mut previous: i64 = -1;
            for k in 0..n as usize {
                let lev = read_native(data, bit, 12);
                let pos = read_native(data, bit + 4, 8) & 0xf8;
                if (pos as i64) <= previous {
                    return Err(DecodeError::InvalidHeader);
                }
                meta[b][2 * k] = pos;
                meta[b][2 * k + 1] = lev;
                previous = pos as i64;
                bit += 9;
            }
        }
        let n = n as usize;
        meta[b][2 * n] = 255;
        meta[b][2 * n + 1] = 4;
    }
    Ok(GainFields {
        metadata: meta,
        cursor: bit,
        gain_extent: extent,
        band_header: band,
        js_header: sw.header,
    })
}

/// Current band count (ceil(used/256)) and the max against the previous frame.
pub fn active_bands(used: usize, previous: usize) -> (usize, usize) {
    let current = (used + 255) >> 8;
    (current, current.max(previous))
}
