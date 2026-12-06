//! ATRAC3plus word-length / scale-factor syntax.
//!
//! Literal port of `native_parser.py` (native leaves 293de0 / 291b60 / 2929a0
//! and the 28c620 stereo side-information entry point).

use crate::atrac3plus::bits::{signed_byte, CoreResult, Frame};
use crate::atrac3plus::common::{domain, rejected};
use crate::atrac3plus::tables;

/// Native 293de0 dispatch table, index `4*channel + mode`.
pub const WL_TARGETS: [u32; 8] = [
    0x293e50, 0x293fc0, 0x294360, 0x294680, 0x293e50, 0x294850, 0x294a40, 0x294680,
];

/// Native 291b60 dispatch table, index `4*channel + mode`.
pub const SF_TARGETS: [u32; 8] = [
    0x291bd0, 0x291e40, 0x292250, 0x292480, 0x291bd0, 0x2926f0, 0x292870, 0x292960,
];

/// A 32-slot word-length or scale-factor row, kept in the reference's Python
/// integer domain so deferred range checks see the untruncated values.
pub type UnitRow = Vec<i32>;

fn wl_offsets() -> &'static [u8] {
    tables::blob(tables::WL_OFFSETS_BIN)
}

/// mode == 0 leaves: `count` fixed-width literals padded to 32 slots.
fn direct_read(
    frame: &Frame,
    position: usize,
    count: usize,
    width: u32,
) -> CoreResult<(UnitRow, usize)> {
    if !(0..=32).contains(&count) || !matches!(width, 3 | 6) {
        return Err(domain("unverified direct branch"));
    }
    let mut values = vec![0i32; 32];
    let mut pos = position;
    for slot in values.iter_mut().take(count) {
        let (value, next) = frame.read_bits(pos, width)?;
        *slot = value as i32;
        pos = next;
    }
    Ok((values, pos))
}

/// Native 293de0 and the eight word-length leaves below it.
pub fn wl_read(
    frame: &Frame,
    position: usize,
    count: usize,
    channel: usize,
    mode: usize,
    previous: Option<&UnitRow>,
    defer_validation: bool,
) -> CoreResult<(UnitRow, usize)> {
    if !(0..=32).contains(&count) {
        return Err(domain("invalid count"));
    }
    if mode == 0 {
        return direct_read(frame, position, count, 3);
    }
    if channel > 1 || !matches!(mode, 1 | 2 | 3) {
        return Err(domain("invalid word-length mode"));
    }
    let mut pos = position;
    let mut shape = 0u32;
    if mode == 3 || (channel == 0 && mode == 1) {
        let (value, next) = frame.read_bits(pos, 2)?;
        shape = value;
        pos = next;
    }
    let (fill, next) = frame.read_bits(pos, 2)?;
    pos = next;
    let mut n = count;
    let mut tail = 0usize;
    if fill != 0 {
        let (value, next) = frame.read_bits(pos, 5)?;
        n = value as usize;
        pos = next;
        if n > count {
            return Err(rejected(0x20b, pos, "native WL coded count error 0x10f"));
        }
        if fill == 3 {
            let (value, next) = frame.read_bits(pos, 2)?;
            pos = next;
            tail = value as usize + if channel == 0 { 1 } else { 3 };
        }
    }
    let mut out: Vec<i32> = Vec::new();
    if n != 0 && channel == 0 && mode == 1 {
        // 293fc0: prefix of 3-bit literals, then 2-bit width + 3-bit base.
        let (prefix, next) = frame.read_bits(pos, 5)?;
        pos = next;
        if prefix as usize > n {
            return Err(rejected(0x20b, pos, "native WL prefix error 0x10d"));
        }
        let (width, next) = frame.read_bits(pos, 2)?;
        pos = next;
        let (base, next) = frame.read_bits(pos, 3)?;
        pos = next;
        let base = base as i32;
        let prefix = prefix as usize;
        for i in 0..n {
            let value = if i < prefix {
                let (value, next) = frame.read_bits(pos, 3)?;
                pos = next;
                value as i32
            } else if width != 0 {
                let (value, next) = frame.read_bits(pos, width)?;
                pos = next;
                value as i32 + base
            } else {
                base
            };
            out.push(value);
        }
    } else if n != 0 && channel == 0 && mode == 2 {
        // 294360 -> 294e60: grouped native shape plus modular VLC residuals.
        let (paired, next) = frame.read_bits(pos, 1)?;
        pos = next;
        let (selector, next) = frame.read_bits(pos, 1)?;
        pos = next;
        let (base, next) = frame.read_bits(pos, 3)?;
        pos = next;
        let (index, next) = frame.read4(pos)?;
        pos = next;
        let groups = tables::blob(tables::WL_SHAPE_GROUPS_BIN);
        let shapes = tables::blob(tables::WL_SHAPES_BIN);
        let base = base as i32;
        for g in &groups[..n] {
            if *g == 0 {
                out.push(base);
            } else {
                let entry = (base * 16 + index as i32) * 9 + *g as i32 - 1;
                out.push(base - signed_byte(shapes[entry as usize]));
            }
        }
        let table = tables::vlc(0x2aa6a8 + 24 * selector);
        let mut i = 0usize;
        if paired != 0 {
            while i + 1 < n {
                let (skip, next) = frame.read_bits(pos, 1)?;
                pos = next;
                if skip == 0 {
                    for k in [i, i + 1] {
                        let (value, next) = frame.read_vlc(pos, &table)?;
                        pos = next;
                        out[k] += value as i32;
                    }
                }
                i += 2;
            }
        }
        while i < n {
            let (value, next) = frame.read_vlc(pos, &table)?;
            pos = next;
            out[i] += value as i32;
            i += 1;
        }
        for value in out.iter_mut() {
            *value &= 7;
        }
    } else if n != 0 {
        let (selector, next) = frame.read_bits(pos, 2)?;
        pos = next;
        let table = tables::vlc(0x2aa6a8 + 24 * selector);
        if channel == 0 || mode == 3 {
            let (value, next) = frame.read_bits(pos, 3)?;
            pos = next;
            out.push(value as i32);
        } else if previous.is_none_or(|row| row.len() < n) {
            return Err(domain("previous channel required"));
        }
        while out.len() < n {
            let (delta, next) = frame.read_vlc(pos, &table)?;
            pos = next;
            let i = out.len();
            let reference = if channel == 0 || mode == 3 {
                out[out.len() - 1]
            } else if mode == 2 && i != 0 {
                let previous = previous.expect("checked above");
                out[i - 1] + previous[i] - previous[i - 1]
            } else {
                previous.expect("checked above")[i]
            };
            out.push((reference + delta as i32) & 7);
        }
    }
    if fill == 1 {
        out.extend(std::iter::repeat(0).take(count - n));
    } else if fill == 2 {
        if channel == 0 {
            out.extend(std::iter::repeat(1).take(count - n));
        } else {
            for _ in n..count {
                let (value, next) = frame.read_bits(pos, 1)?;
                pos = next;
                out.push(value as i32);
            }
        }
    } else if fill == 3 {
        let end = if channel == 0 { count - tail } else { n + tail };
        // 294dac..294e58: both native leaf exits map to core error 0x20b.
        if !(n <= end && end <= count) {
            let message = if channel == 0 {
                "native WL fill range error 0x10c"
            } else {
                "native WL fill range error 0x10e"
            };
            return Err(rejected(0x20b, pos, message));
        }
        out.extend(std::iter::repeat(1).take(end - n));
        out.extend(std::iter::repeat(0).take(count - end));
    }
    if shape != 0 {
        // 294ef0: signed bytes at wl_offsets + 32*(3*channel + shape).
        let offsets = wl_offsets();
        let base = (3 * channel + shape as usize) * 32;
        for (i, value) in out.iter_mut().enumerate() {
            *value += signed_byte(offsets[base + i]);
        }
    }
    if out.len() != count {
        return Err(domain("invalid word-length output length"));
    }
    if !defer_validation && out.iter().any(|value| !(0..8).contains(value)) {
        return Err(domain("invalid word-length output"));
    }
    out.resize(32, 0);
    Ok((out, pos))
}

/// 294f40: drop trailing units that are zero in both channels.
pub fn used_units(a: &UnitRow, b: &UnitRow, count: usize) -> CoreResult<usize> {
    if !(0..=32).contains(&count) || a.len() < count || b.len() < count {
        return Err(domain("invalid count"));
    }
    let mut used = count;
    while used != 0 && a[used - 1] == 0 && b[used - 1] == 0 {
        used -= 1;
    }
    Ok(used)
}

/// 2929a0: quantization-unit group table mapped against a 6-bit base.
pub fn sf_shape(frame: &Frame, position: usize, count: usize) -> CoreResult<(Vec<i32>, usize)> {
    let (base, next) = frame.read_bits(position, 6)?;
    let mut pos = next;
    let (shape, next) = frame.read_bits(pos, 6)?;
    pos = next;
    let groups = tables::blob(tables::UNIT_GROUPS_BIN);
    let values = tables::blob(tables::SF_SHAPES_BIN);
    let base = base as i32;
    let mut out = Vec::with_capacity(count);
    for g in &groups[..count] {
        if *g > 9 {
            return Err(domain("invalid group"));
        }
        if *g == 0 {
            out.push(base);
        } else {
            let entry = shape as usize * 9 + *g as usize - 1;
            out.push(base - signed_byte(values[entry]));
        }
    }
    Ok((out, pos))
}

/// Native 291b60 and the eight scale-factor leaves below it.
pub fn sf_read(
    frame: &Frame,
    position: usize,
    count: usize,
    channel: usize,
    mode: usize,
    previous: Option<&UnitRow>,
    defer_validation: bool,
) -> CoreResult<(UnitRow, usize)> {
    if !(0..=32).contains(&count) {
        return Err(domain("invalid count"));
    }
    if mode == 0 {
        return direct_read(frame, position, count, 6);
    }
    let mut pos = position;
    let mut out: Vec<i32> = Vec::new();
    if channel == 0 && mode == 3 {
        let (shape, next) = frame.read_bits(pos, 2)?;
        pos = next;
        let (selector, next) = frame.read_bits(pos, 2)?;
        pos = next;
        if shape == 3 {
            // 292574..292631: native shape plus a signed differential residual.
            let (mut values, next) = sf_shape(frame, pos, count)?;
            pos = next;
            let (residual, next) = frame.read4(pos)?;
            pos = next;
            let mut residual = ((residual as i32) - 8) & 63;
            let table = tables::vlc(0x2a9bc8 + 24 * selector);
            for i in 0..count {
                if i != 0 {
                    let (delta, next) = frame.read_vlc(pos, &table)?;
                    pos = next;
                    let delta = delta as i32;
                    residual = (residual
                        + if delta & 8 != 0 {
                            (delta & 15) - 16
                        } else {
                            delta & 15
                        })
                        & 63;
                }
                values[i] = (values[i] + residual) & 63;
            }
            values.resize(32, 0);
            return Ok((values, pos));
        }
        let table = tables::vlc(0x2a9b68 + 24 * selector);
        if count != 0 {
            let (value, next) = frame.read_bits(pos, 6)?;
            pos = next;
            out.push(value as i32);
        }
        while out.len() < count {
            let (delta, next) = frame.read_vlc(pos, &table)?;
            pos = next;
            let last = out[out.len() - 1];
            out.push((last + delta as i32) & 63);
        }
        if shape != 0 {
            out = sf_offset_apply(shape as usize, &out);
        }
    } else if channel == 1 && (mode == 1 || mode == 2) {
        if previous.is_none_or(|row| row.len() < count) {
            return Err(domain("previous scale-factor branch unavailable"));
        }
        let (selector, next) = frame.read_bits(pos, 2)?;
        pos = next;
        let table = tables::vlc(0x2a9b68 + 24 * selector);
        let previous = previous.expect("checked above");
        for i in 0..count {
            let (delta, next) = frame.read_vlc(pos, &table)?;
            pos = next;
            let reference = if mode == 2 && i != 0 {
                out[i - 1] + previous[i] - previous[i - 1]
            } else {
                previous[i]
            };
            out.push((reference + delta as i32) & 63);
        }
    } else if channel == 0 && mode == 1 {
        let (shape, next) = frame.read_bits(pos, 2)?;
        pos = next;
        if shape == 3 {
            let (mut values, next) = sf_shape(frame, pos, count)?;
            pos = next;
            let (prefix, next) = frame.read_bits(pos, 5)?;
            pos = next;
            if prefix as usize > count {
                return Err(rejected(0x20b, pos, "native SF prefix error 0x113"));
            }
            let (width, next) = frame.read_bits(pos, 2)?;
            pos = next;
            let (offset, next) = frame.read4(pos)?;
            pos = next;
            let offset = offset as i32 - 7;
            for i in 0..prefix as usize {
                let (value, next) = frame.read4(pos)?;
                pos = next;
                values[i] += value as i32 - 7;
            }
            for i in prefix as usize..count {
                if width != 0 {
                    let (value, next) = frame.read_bits(pos, width)?;
                    pos = next;
                    values[i] += value as i32;
                }
                values[i] = (values[i] + offset) & 63;
            }
            for value in values.iter_mut() {
                *value &= 63;
            }
            return Ok({
                values.resize(32, 0);
                (values, pos)
            });
        } else {
            let (prefix, next) = frame.read_bits(pos, 5)?;
            pos = next;
            if prefix as usize > count {
                return Err(rejected(0x20b, pos, "native SF prefix error 0x112"));
            }
            let (width, next) = frame.read_bits(pos, 3)?;
            pos = next;
            if width > 6 {
                return Err(rejected(0x20b, pos, "native SF width error 0x111"));
            }
            let (offset, next) = frame.read_bits(pos, 6)?;
            pos = next;
            let offset = offset as i32;
            for i in 0..count {
                let value = if i < prefix as usize {
                    let (value, next) = frame.read_bits(pos, 6)?;
                    pos = next;
                    value as i32
                } else if width != 0 {
                    let raw = if width == 4 {
                        let (value, next) = frame.read4(pos)?;
                        pos = next;
                        value
                    } else {
                        let (value, next) = frame.read_bits(pos, width)?;
                        pos = next;
                        value
                    };
                    raw as i32 + offset
                } else {
                    offset
                };
                out.push(value);
            }
            if shape != 0 {
                out = sf_offset_apply(shape as usize, &out);
            }
        }
    } else if channel == 0 && mode == 2 {
        let (selector, next) = frame.read_bits(pos, 2)?;
        pos = next;
        let (mut values, next) = sf_shape(frame, pos, count)?;
        pos = next;
        let table = tables::vlc(0x2a9bc8 + 24 * selector);
        for value in values.iter_mut().take(count) {
            let (delta, next) = frame.read_vlc(pos, &table)?;
            pos = next;
            let delta = delta as i32;
            let delta = if delta & 8 != 0 {
                (delta & 15) - 16
            } else {
                delta & 15
            };
            *value = (*value + delta) & 63;
        }
        out = values;
    } else if channel == 1 && mode == 3 {
        // 292960..292997 copies the other channel's used scale factors.
        if previous.is_none_or(|row| row.len() < count) {
            return Err(domain("previous scale factors required"));
        }
        out.extend_from_slice(&previous.expect("checked above")[..count]);
    } else {
        return Err(domain("unverified scale-factor mode"));
    }
    if !defer_validation && out.iter().any(|value| !(0..64).contains(value)) {
        return Err(domain("invalid scale factor"));
    }
    out.resize(32, 0);
    Ok((out, pos))
}

fn sf_offset_apply(shape: usize, values: &[i32]) -> Vec<i32> {
    values
        .iter()
        .enumerate()
        .map(|(i, value)| value - tables::SF_OFFSETS[(shape - 1) * 32 + i])
        .collect()
}

/// Stereo side information produced by 28c620 -> 292ad0 -> 293d10 -> 291a80.
#[derive(Debug, Clone)]
pub struct SideInfo {
    pub count: usize,
    pub flag: bool,
    pub used: usize,
    pub wordlength: [[u8; 32]; 2],
    pub scalefactor: [[u8; 32]; 2],
    pub position: usize,
    pub header_diagnostic: Option<u32>,
}

fn checked_row(
    row: &UnitRow,
    limit: i32,
    message: &'static str,
    position: usize,
) -> CoreResult<[u8; 32]> {
    if row.len() != 32 || row.iter().any(|value| !(0..limit).contains(value)) {
        return Err(rejected(0x20b, position, message));
    }
    let mut out = [0u8; 32];
    for (slot, value) in out.iter_mut().zip(row) {
        *slot = *value as u8;
    }
    Ok(out)
}

pub fn parse_stereo_unit_sideinfo(frame: &Frame, start_position: usize) -> CoreResult<SideInfo> {
    let (count, mut pos) = frame.read_bits(start_position, 5)?;
    let count = count as usize + 1;
    // 292b26 writes a leaf diagnostic but keeps reading; not a fatal error.
    let header_diagnostic = if (29..=31).contains(&count) {
        Some(0x81)
    } else {
        None
    };
    let (flag, next) = frame.read_bits(pos, 1)?;
    pos = next;
    let mut wl: Vec<UnitRow> = Vec::with_capacity(2);
    let mut sf: Vec<UnitRow> = Vec::with_capacity(2);
    for channel in 0..2 {
        let (mode, next) = frame.read_bits(pos, 2)?;
        pos = next;
        let previous = if channel == 1 { Some(&wl[0]) } else { None };
        let (row, next) = wl_read(frame, pos, count, channel, mode as usize, previous, true)?;
        pos = next;
        wl.push(row);
    }
    // 293d10 checks the complete two-channel array after both WL records.
    for row in &wl {
        if row.iter().any(|value| !(0..8).contains(value)) {
            return Err(rejected(0x20b, pos, "native WL output error 0x10b"));
        }
    }
    let used = used_units(&wl[0], &wl[1], count)?;
    if used != 0 {
        for channel in 0..2 {
            let (mode, next) = frame.read_bits(pos, 2)?;
            pos = next;
            let previous = if channel == 1 { Some(&sf[0]) } else { None };
            let (row, next) = sf_read(frame, pos, used, channel, mode as usize, previous, true)?;
            pos = next;
            sf.push(row);
        }
    }
    // 291afb..291b2f checks both complete channel records after both leaves.
    for row in &sf {
        if row.iter().any(|value| !(0..64).contains(value)) {
            return Err(rejected(0x20b, pos, "native SF output error 0x110"));
        }
    }
    let empty = vec![0i32; 32];
    let wordlength = [
        checked_row(
            wl.get(0).unwrap_or(&empty),
            8,
            "native WL output error 0x10b",
            pos,
        )?,
        checked_row(
            wl.get(1).unwrap_or(&empty),
            8,
            "native WL output error 0x10b",
            pos,
        )?,
    ];
    let scalefactor = [
        checked_row(
            sf.get(0).unwrap_or(&empty),
            64,
            "native SF output error 0x110",
            pos,
        )?,
        checked_row(
            sf.get(1).unwrap_or(&empty),
            64,
            "native SF output error 0x110",
            pos,
        )?,
    ];
    Ok(SideInfo {
        count,
        flag: flag != 0,
        used,
        wordlength,
        scalefactor,
        position: pos,
        header_diagnostic,
    })
}
