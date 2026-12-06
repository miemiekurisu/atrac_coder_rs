//! Merged verbatim from the frozen reference crate `atrac_decoder` 0.1.1
//! (GPL-3.0-or-later, <https://github.com/miemiekurisu/atracdecoderrt>).
//! Only `crate::` module paths were rewritten to `crate::decoder::`; the
//! numeric code is untouched so it stays auditable against that reference.
//! EA3/OMA container framing for the LP2/LP4 profiles.
//!
//! Only the exact non-encrypted 96-byte header subset used by the reference is
//! accepted; anything else fails closed rather than guessing a codec.

use crate::decoder::DecodeError;

pub struct Ea3Info {
    pub lp4: bool,
    pub header_bytes: usize,
    pub frame_bytes: usize,
    pub frame_count: usize,
}

fn err(m: &str) -> DecodeError {
    DecodeError::Container(m.to_string())
}

pub fn parse_ea3_header(data: &[u8], total: usize) -> Result<Ea3Info, DecodeError> {
    if data.len() < 96 || &data[0..4] != b"EA3\x01" {
        return Err(err("missing verified EA3 version 1 header"));
    }
    let header_bytes = u16::from_be_bytes([data[4], data[5]]) as usize;
    if header_bytes != 96 {
        return Err(err("unsupported EA3 header length"));
    }
    if data[6] != 0xff || data[7] != 0xff {
        return Err(err("only the non-encrypted EA3 subset is supported"));
    }
    if data[0x20] != 0 || data[0x22] != 0x20 {
        return Err(err("unverified EA3 codec discriminator"));
    }
    let frame_bytes = data[0x23] as usize * 8;
    let lp4 = match frame_bytes {
        384 => false,
        192 => true,
        _ => return Err(err("unsupported frame size")),
    };
    let expected_flags = if frame_bytes == 384 { 0x00 } else { 0x02 };
    if data[0x21] != expected_flags {
        return Err(err("unexpected mode flags"));
    }
    let payload_len = total
        .checked_sub(header_bytes)
        .ok_or_else(|| err("truncated EA3 header"))?;
    if payload_len % frame_bytes != 0 {
        return Err(err("truncated frame sequence"));
    }
    Ok(Ea3Info {
        lp4,
        header_bytes,
        frame_bytes,
        frame_count: payload_len / frame_bytes,
    })
}
