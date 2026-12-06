//! ATRAC3plus gain syntax.
//!
//! 1:1 port of `native_gain.py`, `native_gain_count.py`,
//! `native_gain_levels.py`, `native_gain_locations.py` and
//! `native_gain_complete.py` from the frozen R179 audit reference.
//!
//! The four decoders are the native leaves 28d6e0/28d790/28d880/28d980/
//! 28dab0/28db20 (counts), 28dbd0..28e540 (levels) and 28e700..28f370
//! (locations); `parse_gain` is dispatcher 28d210..28d3c3.

use std::sync::OnceLock;

use crate::atrac3plus::bits::{CoreResult, Frame};
use crate::atrac3plus::common::{domain, rejected};
use crate::atrac3plus::inverse;
use crate::atrac3plus::parser::SideInfo;
use crate::atrac3plus::spectrum::{self, CtInfo, Spectrum};
use crate::atrac3plus::tables::{self, Vlc};

/// Native dispatcher tables for the three gain leaves.
const COUNT_TARGETS: [u32; 8] = [
    0x28d6_e0, 0x28d7_90, 0x28d8_80, 0x28d9_80, 0x28d6_e0, 0x28d7_90, 0x28da_b0, 0x28db_20,
];
const LEVEL_TARGETS: [u32; 8] = [
    0x28db_d0, 0x28dd_10, 0x28df_00, 0x28e0_e0, 0x28db_d0, 0x28e2_a0, 0x28e4_20, 0x28e5_40,
];
const LOCATION_TARGETS: [u32; 8] = [
    0x28e7_00, 0x28e9_40, 0x28eb_70, 0x28ed_90, 0x28e7_00, 0x28ef_f0, 0x28f2_20, 0x28f3_70,
];

/// One band's gain record; the reference stores these as tuples.
pub type GainRow = Vec<i32>;
/// Per-channel gain records for all 16 subbands (unused tail rows are empty).
pub type GainBands = Vec<GainRow>;
/// Stereo gain state: `[channel][subband]`.
pub type GainState = [GainBands; 2];

/// `native_gain.EMPTY_GAIN`.
pub fn empty_gain() -> GainState {
    [empty_bands(), empty_bands()]
}

/// `native_gain_complete.EMPTY_CHANNEL`.
pub fn empty_bands() -> GainBands {
    (0..16).map(|_| Vec::new()).collect()
}

fn i16_array(blob: tables::Blob) -> [i16; 16] {
    let raw = tables::blob(blob);
    let mut out = [0i16; 16];
    for (index, slot) in out.iter_mut().enumerate() {
        *slot = i16::from_le_bytes([raw[index * 2], raw[index * 2 + 1]]);
    }
    out
}

/// `struct.unpack('<16h', gain_table.bin)`: the 295f50 gain exponent table.
pub fn gain_table() -> &'static [i16; 16] {
    static TABLE: OnceLock<[i16; 16]> = OnceLock::new();
    TABLE.get_or_init(|| i16_array(tables::GAIN_TABLE_BIN))
}

/// `gain_table_live.bin`, the copy the decoder frontend applies in the time domain.
pub fn gain_table_live() -> &'static [i16; 16] {
    static TABLE: OnceLock<[i16; 16]> = OnceLock::new();
    TABLE.get_or_init(|| i16_array(tables::GAIN_TABLE_LIVE_BIN))
}

/// `VLCTable(len(lookup).bit_length() - 1, ...)`.
fn book_width(len: usize) -> u32 {
    assert!(len.is_power_of_two(), "vlc book must be a dense table");
    len.trailing_zeros()
}

/// `native_gain_count.count_tables`.
pub fn count_tables() -> [Vlc; 2] {
    [
        Vlc {
            width: 7,
            lookup: tables::blob(tables::COUNT_LOOKUP0_BIN),
            lengths: tables::blob(tables::COUNT_LENGTHS0_BIN),
        },
        Vlc {
            width: 7,
            lookup: tables::blob(tables::COUNT_LOOKUP1_BIN),
            lengths: tables::blob(tables::COUNT_LENGTHS1_BIN),
        },
    ]
}

/// `native_gain_levels.level_tables`.
pub fn level_tables() -> [Vlc; 4] {
    let books: [(tables::Blob, tables::Blob); 4] = [
        (tables::LEVEL0_LOOKUP_BIN, tables::LEVEL0_LENGTHS_BIN),
        (tables::LEVEL1_LOOKUP_BIN, tables::LEVEL1_LENGTHS_BIN),
        (tables::LEVEL2_LOOKUP_BIN, tables::LEVEL2_LENGTHS_BIN),
        (tables::LEVEL3_LOOKUP_BIN, tables::LEVEL3_LENGTHS_BIN),
    ];
    let mut out = [const {
        Vlc {
            width: 0,
            lookup: &[],
            lengths: &[],
        }
    }; 4];
    for (index, (lookup, lengths)) in books.into_iter().enumerate() {
        out[index] = Vlc {
            width: book_width(lookup.len),
            lookup: tables::blob(lookup),
            lengths: tables::blob(lengths),
        };
    }
    out
}

/// `native_gain_locations.location_tables`.
pub fn location_tables() -> [Vlc; 5] {
    let books: [(tables::Blob, tables::Blob); 5] = [
        (tables::LOCATION0_LOOKUP_BIN, tables::LOCATION0_LENGTHS_BIN),
        (tables::LOCATION1_LOOKUP_BIN, tables::LOCATION1_LENGTHS_BIN),
        (tables::LOCATION2_LOOKUP_BIN, tables::LOCATION2_LENGTHS_BIN),
        (tables::LOCATION3_LOOKUP_BIN, tables::LOCATION3_LENGTHS_BIN),
        (tables::LOCATION4_LOOKUP_BIN, tables::LOCATION4_LENGTHS_BIN),
    ];
    let mut out = [const {
        Vlc {
            width: 0,
            lookup: &[],
            lengths: &[],
        }
    }; 5];
    for (index, (lookup, lengths)) in books.into_iter().enumerate() {
        out[index] = Vlc {
            width: book_width(lookup.len),
            lookup: tables::blob(lookup),
            lengths: tables::blob(lengths),
        };
    }
    out
}

/// Cursor helper reproducing the reference `nonlocal pos` closures.
struct Reader<'a> {
    frame: &'a Frame,
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(frame: &'a Frame, pos: usize) -> Reader<'a> {
        Reader { frame, pos }
    }

    /// `native_spectrum.read_small`.
    fn small(&mut self, width: u32) -> CoreResult<i64> {
        let (value, next) = spectrum::read_small(self.frame, self.pos, width)?;
        self.pos = next;
        Ok(value)
    }

    /// `native_bitreader.read_logical_bits` with the location reader width gate.
    fn location_bits(&mut self, width: u32) -> CoreResult<i64> {
        if !(1..=5).contains(&width) {
            return Err(domain("unverified location width"));
        }
        let (value, next) = self.frame.read_logical(self.pos, width)?;
        self.pos = next;
        Ok(i64::from(value))
    }

    /// `native_dsp.read_vlc(..., tail='unique')`; the tail policy never fires
    /// in core mode because `defer_core_boundary` is set.
    fn vlc(&mut self, table: &Vlc) -> CoreResult<i64> {
        let (value, next) = self.frame.read_vlc(self.pos, table)?;
        self.pos = next;
        Ok(i64::from(value))
    }
}

/// 295f50: the gain exponent shared by the previous and current records.
pub fn gain_exponent(previous: &[i32], current: &[i32]) -> CoreResult<i32> {
    let table = gain_table();
    for row in [previous, current] {
        if row.len() > 7 || row.iter().any(|value| !(0..16).contains(value)) {
            return Err(domain("invalid native gain record"));
        }
    }
    let head = match current.first() {
        Some(first) => i32::from(table[*first as usize]),
        None => 0,
    };
    let mut best = 0;
    for value in previous {
        best = best.max(-i32::from(table[*value as usize]) - head);
    }
    for value in current {
        best = best.max(-i32::from(table[*value as usize]));
    }
    Ok(best)
}

/// Per-channel individual window flags, 293110 -> 292cc0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowFlags {
    pub active: bool,
    pub individual: bool,
    pub bands: [u8; 16],
}

/// `native_gain.parse_window_flags`.
pub fn parse_window_flags(
    frame: &Frame,
    position: usize,
    count: usize,
) -> CoreResult<([WindowFlags; 2], usize)> {
    let declared = tables::blob(tables::SUBBANDS_BIN);
    let bands = declared
        .get(count)
        .ok_or_else(|| domain("invalid declared band count"))?;
    let declared_width = usize::from(*bands) + 1;
    if !(1..=16).contains(&declared_width) {
        return Err(domain("invalid declared bands"));
    }
    let mut cursor = Reader::new(frame, position);
    let mut flags = [WindowFlags {
        active: false,
        individual: false,
        bands: [0; 16],
    }; 2];
    for slot in &mut flags {
        let active = cursor.small(1)? != 0;
        let mut individual = false;
        let mut arr = [0u8; 16];
        if active {
            individual = cursor.small(1)? != 0;
            if individual {
                for item in arr.iter_mut().take(declared_width) {
                    *item = cursor.small(1)? as u8;
                }
            } else {
                for item in arr.iter_mut().take(declared_width) {
                    *item = 1;
                }
            }
        }
        slot.active = active;
        slot.individual = individual;
        slot.bands = arr;
    }
    Ok((flags, cursor.pos))
}

/// `native_gain.reconstruct_from_gain`: continuous spectrum plus gain exponent.
pub fn reconstruct_from_gain(
    side: &SideInfo,
    ct: &CtInfo,
    sp: &Spectrum,
    previous: &GainState,
    current: &GainState,
) -> CoreResult<[[f32; 2048]; 2]> {
    let t = inverse::constants();
    let mut g = inverse::no_gain_exponents();
    for ch in 0..2 {
        for band in 0..sp.subbands {
            let src = if sp.flags[0].2[band] != 0 { 1 - ch } else { ch };
            let slot = *t
                .noise_map
                .get(band)
                .ok_or_else(|| domain("subband outside noise map"))?;
            let slot = usize::from(slot);
            if slot >= 5 {
                return Err(domain("noise map index outside extra field domain"));
            }
            let level = sp.extras[src][slot];
            if !(0..16).contains(&level) {
                return Err(domain("invalid noise level index"));
            }
            if t.noise_levels[level as usize] != 0.0 {
                let previous_row = previous
                    .get(src)
                    .and_then(|rows| rows.get(band))
                    .ok_or_else(|| domain("previous gain record missing"))?;
                let current_row = current
                    .get(src)
                    .and_then(|rows| rows.get(band))
                    .ok_or_else(|| domain("current gain record missing"))?;
                g[ch][band] = Some(gain_exponent(previous_row, current_row)?);
            }
        }
    }
    inverse::reconstruct_float(&t, side, ct, sp, &g)
}

/// 28d420: gain point counts plus the dispatcher mode bits.
pub fn decode_gain_counts(
    frame: &Frame,
    position: usize,
    n: usize,
    channel: usize,
    previous: Option<&[usize; 16]>,
) -> CoreResult<([usize; 16], usize, u32)> {
    if !(1..=16).contains(&n) || channel > 1 {
        return Err(domain("invalid gain count geometry"));
    }
    let mut cursor = Reader::new(frame, position);
    let mode = cursor.small(2)? as u32;
    let target = COUNT_TARGETS[channel * 4 + mode as usize];
    let tables = count_tables();
    let mut a: Vec<i64> = Vec::new();
    match target {
        0x28d6_e0 => {
            for _ in 0..n {
                let value = cursor.small(3)?;
                a.push(value);
            }
        }
        0x28d7_90 => {
            for _ in 0..n {
                let value = cursor.vlc(&tables[0])?;
                a.push(value);
            }
        }
        0x28d8_80 => {
            let value = cursor.vlc(&tables[0])?;
            a.push(value);
            while a.len() < n {
                let value = cursor.vlc(&tables[1])?;
                a.push((a[a.len() - 1] + value) & 7);
            }
        }
        0x28d9_80 => {
            let width = cursor.small(2)?;
            let offset = cursor.small(3)?;
            for _ in 0..n {
                let mut value = 0;
                if width != 0 {
                    value = cursor.small(width as u32)?;
                }
                a.push(value + offset);
            }
        }
        0x28da_b0 | 0x28db_20 => {
            let previous = previous.filter(|row| row.len() == 16);
            let previous = match previous {
                Some(row) => row,
                None => return Err(domain("previous channel counts required")),
            };
            for slot in 0..n {
                let mut value = 0;
                if target == 0x28da_b0 {
                    value = cursor.vlc(&tables[1])?;
                }
                let base = previous[slot] as i64;
                a.push(if target == 0x28da_b0 {
                    (base + value) & 7
                } else {
                    base
                });
            }
        }
        _ => return Err(domain("unreachable count dispatch")),
    }
    if a.iter().any(|value| !(0..=7).contains(value)) {
        return Err(rejected(0x20b, cursor.pos, "native gain count error"));
    }
    let mut counts = [0usize; 16];
    for (slot, value) in counts.iter_mut().zip(a.iter()) {
        *slot = *value as usize;
    }
    Ok((counts, cursor.pos, mode))
}

/// 28d241..28d2d1: one channel's gain header.
pub fn read_gain_header(
    frame: &Frame,
    position: usize,
) -> CoreResult<(bool, usize, bool, usize, usize)> {
    let mut cursor = Reader::new(frame, position);
    let active = cursor.small(1)? != 0;
    if !active {
        return Ok((false, 0, false, 0, cursor.pos));
    }
    let n = cursor.small(4)? as usize + 1;
    let replicate = cursor.small(1)? != 0;
    let mut total = n;
    if replicate {
        total = cursor.small(4)? as usize + 1;
    }
    Ok((active, n, replicate, total, cursor.pos))
}

fn chain_levels(cursor: &mut Reader<'_>, tables: &[Vlc; 4], count: usize) -> CoreResult<Vec<i32>> {
    let mut a: Vec<i32> = Vec::with_capacity(count);
    for j in 0..count {
        if j == 0 {
            a.push(cursor.vlc(&tables[0])? as i32);
        } else {
            let delta = cursor.vlc(&tables[1])? as i32;
            a.push((a[j - 1] + delta) & 15);
        }
    }
    Ok(a)
}

fn copy_levels(other: Option<&GainBands>, band: usize, count: usize) -> CoreResult<Vec<i32>> {
    let other = other.ok_or_else(|| domain("other-channel gain required"))?;
    let row = other
        .get(band)
        .ok_or_else(|| domain("other-channel gain required"))?;
    Ok((0..count)
        .map(|j| if j < row.len() { row[j] } else { 7 })
        .collect())
}

/// 28d4e0: gain level records for one channel.
pub fn decode_gain_levels(
    frame: &Frame,
    position: usize,
    n: usize,
    channel: usize,
    counts: &[usize; 16],
    other: Option<&GainBands>,
) -> CoreResult<(GainBands, usize, u32)> {
    if channel > 1
        || !(1..=16).contains(&n)
        || counts.len() != 16
        || counts.iter().any(|value| !(0..=7).contains(value))
    {
        return Err(domain("invalid gain geometry"));
    }
    let mut cursor = Reader::new(frame, position);
    let mode = cursor.small(2)? as u32;
    let target = LEVEL_TARGETS[channel * 4 + mode as usize];
    let tables = level_tables();
    let mut out: GainBands = Vec::new();
    let mut literal_width = 0i64;
    let mut literal_offset = 0i64;
    if target == 0x28e0_e0 {
        literal_width = cursor.small(2)?;
        literal_offset = cursor.small(4)?;
    }
    if channel != 0 && target != 0x28db_d0 {
        match other {
            Some(rows) if rows.len() == 16 => {}
            _ => return Err(domain("other-channel gain required")),
        }
    }
    for i in 0..n {
        let c = counts[i];
        let a: Vec<i32>;
        if target == 0x28db_d0 {
            let mut row = Vec::with_capacity(c);
            for _ in 0..c {
                row.push(cursor.small(4)? as i32);
            }
            a = row;
        } else if target == 0x28dd_10 || (target == 0x28df_00 && i == 0) {
            a = chain_levels(&mut cursor, &tables, c)?;
        } else if target == 0x28df_00 {
            let previous = &out[i - 1];
            let mut row = Vec::with_capacity(c);
            for j in 0..c {
                let base = if j < previous.len() { previous[j] } else { 7 };
                let delta = cursor.vlc(&tables[2])? as i32;
                row.push((base + delta) & 15);
            }
            a = row;
        } else if target == 0x28e0_e0 {
            let mut row = Vec::with_capacity(c);
            for _ in 0..c {
                let value = if literal_width != 0 {
                    cursor.small(literal_width as u32)?
                } else {
                    0
                };
                row.push((literal_offset + value) as i32);
            }
            a = row;
        } else if target == 0x28e2_a0 {
            let rows = other.ok_or_else(|| domain("other-channel gain required"))?;
            let row_other = rows
                .get(i)
                .ok_or_else(|| domain("other-channel gain required"))?;
            let mut row = Vec::with_capacity(c);
            for j in 0..c {
                let base = if j < row_other.len() { row_other[j] } else { 7 };
                let delta = cursor.vlc(&tables[3])? as i32;
                row.push((base + delta) & 15);
            }
            a = row;
        } else if target == 0x28e4_20 && c != 0 && cursor.small(1)? != 0 {
            a = chain_levels(&mut cursor, &tables, c)?;
        } else if target == 0x28e4_20 || target == 0x28e5_40 {
            a = copy_levels(other, i, c)?;
        } else {
            return Err(domain("unreachable dispatch"));
        }
        out.push(a);
    }
    // 28d518..28d562 validates the complete channel after its leaf returns.
    for row in &out {
        if row.iter().any(|value| !(0..=15).contains(value)) {
            return Err(rejected(
                0x20b,
                cursor.pos,
                "native gain level range error 0x116",
            ));
        }
        if row.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(rejected(
                0x20b,
                cursor.pos,
                "native gain adjacent level error 0x118",
            ));
        }
    }
    while out.len() < 16 {
        out.push(Vec::new());
    }
    Ok((out, cursor.pos, mode))
}

/// 28d5e0: gain location records for one channel.
pub fn decode_gain_locations(
    frame: &Frame,
    position: usize,
    n: usize,
    channel: usize,
    counts: &[usize; 16],
    levels: &GainBands,
    other: Option<&GainBands>,
) -> CoreResult<(GainBands, usize, u32)> {
    if channel > 1
        || !(1..=16).contains(&n)
        || counts.len() != 16
        || counts.iter().any(|value| !(0..=7).contains(value))
    {
        return Err(domain("invalid gain geometry"));
    }
    let mut cursor = Reader::new(frame, position);
    let mode = cursor.small(2)? as u32;
    let target = LOCATION_TARGETS[channel * 4 + mode as usize];
    let tables = location_tables();
    let mut literal_width = 0i64;
    let mut literal_offset = 0i64;
    if target == 0x28ed_90 {
        literal_width = cursor.location_bits(2)? + 1;
        literal_offset = cursor.location_bits(5)?;
    }
    if matches!(target, 0x28f3_70 | 0x28ef_f0 | 0x28f2_20) {
        match other {
            Some(rows) if rows.len() == 16 => {}
            _ => return Err(domain("other-channel locations required")),
        }
    }

    // 28d23d clears the channel buffer, so a predecessor >= 31 stores nothing
    // and the following slot validation rejects the record.
    fn direct(cursor: &mut Reader<'_>, a: &[i32]) -> CoreResult<i32> {
        if a.is_empty() || a[a.len() - 1] < 15 {
            return Ok(cursor.location_bits(5)? as i32);
        }
        let previous = a[a.len() - 1];
        let width = if previous < 23 {
            4
        } else if previous < 27 {
            3
        } else if previous < 29 {
            2
        } else if previous == 29 {
            1
        } else if previous == 30 {
            return Ok(31);
        } else {
            return Ok(0);
        };
        Ok(previous + 1 + cursor.location_bits(width)? as i32)
    }

    let mut out: GainBands = Vec::new();
    for i in 0..n {
        let mut a: Vec<i32> = Vec::new();
        let c = counts[i];
        let other_row = other.and_then(|rows| rows.get(i));
        let copy = target == 0x28f2_20
            && c != 0
            && other_row.map_or(false, |row| c <= row.len())
            && cursor.location_bits(1)? == 0;
        let level_row = levels
            .get(i)
            .ok_or_else(|| domain("gain levels missing for location pass"))?;
        for j in 0..c {
            let rising = j > 0 && level_row[j] > level_row[j - 1];
            let v: i32;
            if target == 0x28ed_90 {
                v = (literal_offset + j as i64 + cursor.location_bits(literal_width as u32)? as i64)
                    as i32;
            } else if target == 0x28f3_70 && other_row.map_or(false, |row| j < row.len()) {
                v = other_row.unwrap()[j];
            } else if matches!(target, 0x28e7_00 | 0x28f3_70) || (target == 0x28eb_70 && i == 0) {
                v = direct(&mut cursor, &a)?;
            } else if copy {
                v = other_row
                    .and_then(|row| row.get(j).copied())
                    .ok_or_else(|| domain("other-channel locations required"))?;
            } else if matches!(target, 0x28e9_40 | 0x28f2_20) {
                v = if j != 0 {
                    a[a.len() - 1] + cursor.vlc(&tables[usize::from(rising)])? as i32
                } else {
                    cursor.location_bits(5)? as i32
                };
            } else if target == 0x28eb_70 {
                let previous = &out[i - 1];
                let matched = j < previous.len();
                if j == 0 {
                    let base = if matched { previous[0] } else { 0 };
                    v = (base + cursor.vlc(&tables[2])? as i32) & 31;
                } else if matched {
                    let index = if rising { 3 } else { 2 };
                    v = (previous[j] + cursor.vlc(&tables[index])? as i32) & 31;
                } else {
                    v = a[a.len() - 1] + cursor.vlc(&tables[usize::from(rising)])? as i32;
                }
            } else if target == 0x28ef_f0 {
                let previous =
                    other_row.ok_or_else(|| domain("other-channel locations required"))?;
                let matched = j < previous.len();
                if j == 0 {
                    let base = if matched { previous[0] } else { 0 };
                    v = (base + cursor.vlc(&tables[4])? as i32) & 31;
                } else if matched && rising {
                    v = if cursor.location_bits(1)? != 0 {
                        direct(&mut cursor, &a)?
                    } else {
                        previous[j]
                    };
                } else if matched {
                    v = (previous[j] + cursor.vlc(&tables[4])? as i32) & 31;
                } else {
                    v = a[a.len() - 1] + cursor.vlc(&tables[usize::from(rising)])? as i32;
                }
            } else {
                return Err(domain("unreachable dispatch"));
            }
            a.push(v);
        }
        out.push(a);
    }
    // 28d623..28d662: per band, range precedes ordering; earlier bands win.
    for row in &out {
        if row.iter().any(|value| !(0..=31).contains(value)) {
            return Err(rejected(
                0x20b,
                cursor.pos,
                "native gain location range error 0x117",
            ));
        }
        if row.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(rejected(
                0x20b,
                cursor.pos,
                "native gain location order error 0x119",
            ));
        }
    }
    while out.len() < 16 {
        out.push(Vec::new());
    }
    Ok((out, cursor.pos, mode))
}

/// 28d210..28d3c3: the connected stereo gain parser.
pub fn parse_gain(frame: &Frame, position: usize) -> CoreResult<(GainState, GainState, usize)> {
    let mut levels: GainState = [empty_bands(), empty_bands()];
    let mut locations: GainState = [empty_bands(), empty_bands()];
    let mut pos = position;
    for ch in 0..2 {
        let (active, n, replicate, total, next) = read_gain_header(frame, pos)?;
        pos = next;
        if !active {
            continue;
        }
        let previous_counts: Option<[usize; 16]> = if ch == 0 {
            None
        } else {
            let mut row = [0usize; 16];
            for (slot, band) in row.iter_mut().zip(levels[0].iter()) {
                *slot = band.len();
            }
            Some(row)
        };
        let (counts, next, _cm) = decode_gain_counts(frame, pos, n, ch, previous_counts.as_ref())?;
        pos = next;
        let other_levels = if ch == 0 { None } else { Some(&levels[0]) };
        let (mut lv, next, _lm) = decode_gain_levels(frame, pos, n, ch, &counts, other_levels)?;
        pos = next;
        let other_locations = if ch == 0 { None } else { Some(&locations[0]) };
        let (mut lc, next, _pm) =
            decode_gain_locations(frame, pos, n, ch, &counts, &lv, other_locations)?;
        pos = next;
        // 28d310..28d399: replicate the final coded band only when flagged.
        if replicate && total > n {
            replicate_band(&mut lv, n, total);
            replicate_band(&mut lc, n, total);
        }
        levels[ch] = lv;
        locations[ch] = lc;
    }
    Ok((levels, locations, pos))
}

fn replicate_band(rows: &mut GainBands, n: usize, total: usize) {
    if n == 0 || rows.len() < 16 || total > 16 {
        return;
    }
    let fill = rows[n - 1].clone();
    let tail: Vec<GainRow> = rows[total..].to_vec();
    rows.truncate(n);
    for _ in n..total {
        rows.push(fill.clone());
    }
    rows.extend(tail);
}
