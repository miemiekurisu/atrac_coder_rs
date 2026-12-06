//! ATRAC3plus spectral coefficient syntax (native 293880 / 293b90 / 2939e0).
//!
//! Literal port of `native_spectrum.py`.  Descriptor constants and the
//! coefficient VLC books are baked into [`tables`]; nothing is read from the
//! reference project at runtime.

use crate::atrac3plus::bits::{CoreResult, Frame};
use crate::atrac3plus::common::{domain, rejected};
use crate::atrac3plus::parser::SideInfo;
use crate::atrac3plus::tables;

/// Native RVA of the first spectral coefficient book.
pub const SPECTRAL_TABLE_BASE: u32 = 0x2a9c10;

/// `SpectralDescriptor` from the 24-byte descriptor constant records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Descriptor {
    pub width: u32,
    pub lanes: usize,
    pub group: usize,
    pub shift: u32,
    pub separate_sign: u32,
    pub bits: u32,
    pub mask: i64,
}

impl Descriptor {
    /// `SpectralDescriptor(*descriptors[addr - 0x2a9c10 + 16 .. + 23])`.
    fn at(record: usize) -> Self {
        let raw = tables::blob(tables::DESCRIPTOR_CONSTANTS_BIN);
        let base = record * 24 + 16;
        if base + 7 > raw.len() {
            panic!("descriptor constant record out of range");
        }
        Self {
            width: raw[base] as u32,
            lanes: raw[base + 1] as usize,
            group: raw[base + 2] as usize,
            shift: raw[base + 3] as u32,
            separate_sign: raw[base + 4] as u32,
            bits: raw[base + 5] as u32,
            mask: raw[base + 6] as i64,
        }
    }
}

fn geometry() -> &'static [u8] {
    tables::blob(tables::GEOMETRY_BIN)
}

/// `struct.unpack_from('<33H', geometry, 32)`.
pub fn unit_offsets() -> [usize; 33] {
    let raw = geometry();
    let mut out = [0usize; 33];
    for (slot, item) in out.iter_mut().enumerate() {
        *item = u16::from_le_bytes([raw[32 + slot * 2], raw[32 + slot * 2 + 1]]) as usize;
    }
    out
}

/// `read_small`: `read_logical_bits` restricted to widths 1..=4.
pub fn read_small(frame: &Frame, pos: usize, width: u32) -> CoreResult<(i64, usize)> {
    if !(1..=4).contains(&width) {
        return Err(domain("unverified bit domain"));
    }
    let (value, next) = frame.read_logical(pos, width)?;
    Ok((value as i64, next))
}

/// `decode_quantized_unit`: grouped packed coefficients with optional signs.
///
/// `rva` selects the native VLC book, exactly as `tables[addr]` does.
pub fn decode_quantized_unit(
    frame: &Frame,
    position: usize,
    count: usize,
    desc: Descriptor,
    rva: u32,
) -> CoreResult<(Vec<i64>, usize)> {
    let d = desc;
    let table = tables::vlc(rva);
    let geometry_ok = d.lanes == 1 << d.shift
        && matches!(d.group, 1 | 2 | 4)
        && matches!(d.separate_sign, 0 | 1)
        && d.mask == (1i64 << d.bits) - 1
        && d.width == table.width
        && matches!(count, 16 | 32 | 64 | 128)
        && count % (d.lanes * d.group) == 0;
    if !geometry_ok {
        return Err(domain("unverified descriptor geometry"));
    }
    let mut pos = position;
    let mut out: Vec<i64> = Vec::with_capacity(count);
    for _ in 0..count / (d.lanes * d.group) {
        if d.group != 1 {
            let (present, next) = read_small(frame, pos, 1)?;
            pos = next;
            if present == 0 {
                out.extend(std::iter::repeat(0).take(d.group * d.lanes));
                continue;
            }
        }
        for _ in 0..d.group {
            let (packed, next) = frame.read_vlc(pos, &table)?;
            pos = next;
            let packed = packed as i64;
            let mut lanes: Vec<i64> = (0..d.lanes)
                .map(|i| (packed >> (d.bits * (d.lanes as u32 - 1 - i as u32))) & d.mask)
                .collect();
            if d.separate_sign != 0 {
                let mut n = lanes.iter().filter(|v| **v != 0).count();
                if n != 0 {
                    let (signs, next) = read_small(frame, pos, n as u32)?;
                    pos = next;
                    for i in 0..lanes.len() {
                        if lanes[i] != 0 {
                            n -= 1;
                            if (signs >> n) & 1 != 0 {
                                lanes[i] = -lanes[i];
                            }
                        }
                    }
                }
            } else {
                for value in lanes.iter_mut() {
                    if *value & (1 << (d.bits - 1)) != 0 {
                        *value -= 1 << d.bits;
                    }
                }
            }
            out.extend(lanes);
        }
    }
    Ok((out, pos))
}

/// Parsed code-table index section (native 28c770 / 28c960 / 296490 / 28d040).
#[derive(Clone, Debug)]
pub struct CtInfo {
    pub position: usize,
    pub flag: bool,
    pub families: [usize; 2],
    pub modes: [u32; 2],
    pub indices: [[i64; 32]; 2],
}

/// `parse_code_table_indices`.
pub fn parse_code_table_indices(frame: &Frame, side: &SideInfo) -> CoreResult<CtInfo> {
    let mut pos = side.position;
    let used = side.used;
    if used == 0 {
        // 28c785 -> 28c84e: no code table fields consumed.  Native fields may
        // contain stale previous-frame values; do not invent new values.
        return Ok(CtInfo {
            position: pos,
            flag: false,
            families: [0, 0],
            modes: [0, 0],
            indices: [[0i64; 32]; 2],
        });
    }
    let (flag, next) = read_small(frame, pos, 1)?;
    pos = next;
    let flag = flag != 0;
    let mut ct: [[i64; 32]; 2] = [[0i64; 32]; 2];
    let mut families = [0usize; 2];
    let mut modes = [0u32; 2];
    for ch in 0..2 {
        let (fam, next) = read_small(frame, pos, 1)?;
        pos = next;
        let (mode, next) = read_small(frame, pos, 2)?;
        pos = next;
        let mode = mode as u32;
        let mut arr = [0i64; 32];
        // 28ce00: left mode 3 consumes no count or index symbols.
        if !(ch == 0 && mode == 3) {
            let (partial, next) = read_small(frame, pos, 1)?;
            pos = next;
            let mut n = used;
            if partial != 0 {
                let (value, next) = frame.read_bits(pos, 5)?;
                pos = next;
                n = value as usize;
            }
            if !(0..=used).contains(&n) {
                return Err(rejected(0x20b, pos, "native CT count error 0x114"));
            }
            let mut prev = 0i64;
            for i in 0..n {
                if side.wordlength[ch][i] != 0 {
                    if mode == 0 {
                        let (value, next) = read_small(frame, pos, 2 + flag as u32)?;
                        pos = next;
                        arr[i] = value;
                    } else {
                        let addr: u32 = if !flag {
                            0x2a9910
                        } else if mode == 3 {
                            0x2a9958
                        } else if mode == 2 && i != 0 {
                            0x2a9940
                        } else {
                            0x2a9928
                        };
                        let table = tables::vlc(addr);
                        let (value, next) = frame.read_vlc(pos, &table)?;
                        pos = next;
                        let v = value as i64;
                        match mode {
                            1 => arr[i] = v,
                            2 => {
                                prev = (prev + v) & (3 + 4 * flag as i64);
                                arr[i] = prev;
                            }
                            _ => arr[i] = (ct[0][i] + v) & (3 + 4 * flag as i64),
                        }
                    }
                } else if ch != 0 && side.wordlength[0][i] != 0 {
                    let (value, next) = read_small(frame, pos, 1)?;
                    pos = next;
                    arr[i] = value;
                }
            }
        }
        ct[ch] = arr;
        families[ch] = fam as usize;
        modes[ch] = mode;
    }
    validate_ct_indices(&ct, flag, pos)?;
    Ok(CtInfo {
        position: pos,
        flag,
        families,
        modes,
        indices: ct,
    })
}

/// 28c807..28c85b: after BOTH channel leaves, scan all 32 entries of each
/// zero-initialized array.
fn validate_ct_indices(indices: &[[i64; 32]; 2], flag: bool, pos: usize) -> CoreResult<()> {
    let limit = 4 * (1 + flag as i64);
    if indices
        .iter()
        .flat_map(|arr| arr.iter())
        .any(|value| !(0..limit).contains(value))
    {
        return Err(rejected(0x20b, pos, "native CT range error 0x104"));
    }
    Ok(())
}

/// Parsed integer spectrum section plus the post-spectrum flag fields.
#[derive(Clone, Debug)]
pub struct Spectrum {
    pub position: usize,
    pub subbands: usize,
    pub spectra: [Vec<i64>; 2],
    pub extras: [[i64; 5]; 2],
    /// `(active, individual, per-subband flags)` per channel.
    pub flags: [(bool, bool, [u8; 16]); 2],
}

/// `parse_spectrum`.
pub fn parse_spectrum(frame: &Frame, side: &SideInfo, ct: &CtInfo) -> CoreResult<Spectrum> {
    let raw_geometry = geometry();
    let mapping = tables::blob(tables::MAPPING_BIN);
    let subbands = tables::blob(tables::SUBBANDS_BIN);
    let extra_counts = tables::blob(tables::EXTRA_COUNTS_BIN);
    let lengths = &raw_geometry[..32];
    let offsets = unit_offsets();
    let used = side.used;
    let nb = subbands[used] as usize + 1;
    if !(1..=16).contains(&nb) {
        return Err(domain("invalid native subband count"));
    }
    let mut pos = ct.position;
    let mut spectra = [Vec::new(), Vec::new()];
    let mut extras = [[15i64; 5]; 2];
    for ch in 0..2 {
        let mut out = vec![0i64; 2048];
        for i in 0..used {
            let w = side.wordlength[ch][i] as usize;
            if w == 0 {
                continue;
            }
            let fam = ct.families[ch];
            let idx = ct.indices[ch][i];
            let mapped = if ct.flag {
                idx
            } else {
                i64::from(mapping[4 * (7 * fam + w) + idx as usize])
            };
            let record = 7 * (mapped as usize + 8 * fam) + w;
            let addr = SPECTRAL_TABLE_BASE + 24 * record as u32;
            let desc = Descriptor::at(record);
            let (values, next) =
                decode_quantized_unit(frame, pos, lengths[i] as usize, desc, addr)?;
            pos = next;
            out[offsets[i]..offsets[i + 1]].copy_from_slice(&values);
        }
        spectra[ch] = out;
        let mut extra = [15i64; 5];
        if used > 2 {
            for slot in extra.iter_mut().take(extra_counts[nb] as usize + 1) {
                let (value, next) = read_small(frame, pos, 4)?;
                pos = next;
                *slot = value;
            }
        }
        extras[ch] = extra;
    }
    let mut flags = [(false, false, [0u8; 16]); 2];
    for slot in flags.iter_mut() {
        let (active, next) = read_small(frame, pos, 1)?;
        pos = next;
        let active = active != 0;
        let mut arr = [0u8; 16];
        let mut individual = false;
        if active {
            let (value, next) = read_small(frame, pos, 1)?;
            pos = next;
            individual = value != 0;
            if individual {
                for item in arr.iter_mut().take(nb) {
                    let (value, next) = read_small(frame, pos, 1)?;
                    pos = next;
                    *item = value as u8;
                }
            } else {
                for item in arr.iter_mut().take(nb) {
                    *item = 1;
                }
            }
        }
        *slot = (active, individual, arr);
    }
    Ok(Spectrum {
        position: pos,
        subbands: nb,
        spectra,
        extras,
        flags,
    })
}

/// `decode_stereo_quantized`: verified R7 chain from the stereo unit header to
/// the end of the integer spectrum section.
pub fn decode_stereo_quantized(
    frame: &Frame,
    unit_header_position: usize,
) -> CoreResult<(SideInfo, CtInfo, Spectrum)> {
    let side = crate::atrac3plus::parser::parse_stereo_unit_sideinfo(frame, unit_header_position)?;
    let ct = parse_code_table_indices(frame, &side)?;
    let sp = parse_spectrum(frame, &side, &ct)?;
    Ok((side, ct, sp))
}
