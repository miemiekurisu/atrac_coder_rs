//! Frame tail writer, 1:1 with native_frame_tail.py.
//!
//! Native 28c4d0, 2930b0, 28d140, 28f410, 292b70, 28c500.  The gain side
//! records arrive with their count, level and location modes already chosen by
//! the bit allocation stage; this layer only serialises them, so no mode search
//! lives here.
//!
//! The tone side record is the semantic record of native_tone_modes: the mode
//! search happens upstream and this layer only serialises what it decided.  A
//! truthy non-dict tone value keeps the frozen NotImplementedError.

use super::bits::{
    at, flag, head, index_error, named_value, number, python_slot, unported_tuple, value,
    value_owned, write_bits,
};
use super::frame_prefix::{write_flag_record, write_frame_prefix};
use super::noise::write_extra_noise;
use super::state::{FrameEnds, FrameState, FrameTail, GainRecord, PrefixParams, ToneInput};
use super::tone_modes::write_tone_modes;
use super::vlc::vlc_code;
use crate::atrac3plus::encoder::error::{EncoderError, EncoderResult};
use crate::atrac3plus::gain::{count_tables, level_tables, location_tables};
use crate::atrac3plus::tables::Vlc;

/// put: the range check comes first, so a negative width surfaces as the
/// negative shift count error of the shift that computes its bound.
fn gain_put(buffer: &mut [u8], position: &mut usize, value: i64, width: i64) -> EncoderResult<()> {
    if value < 0 {
        return Err(named_value("gain range", &[number(value), number(width)]));
    }
    if width < 0 {
        return Err(value_owned("negative shift count".to_string()));
    }
    if width < 63 && value >= (1i64 << width) {
        return Err(named_value("gain range", &[number(value), number(width)]));
    }
    if width != 0 {
        *position = write_bits(buffer, *position, value, width)?;
    }
    Ok(())
}

/// vlc: resolve the codeword, then feed it through put unchanged.
fn gain_vlc(buffer: &mut [u8], position: &mut usize, table: &Vlc, value: i64) -> EncoderResult<()> {
    let (code, length) = vlc_code(table, value)?;
    gain_put(buffer, position, i64::from(code), i64::from(length))
}

/// direct: five literal bits, or a delta against a saturated predecessor.
fn direct_gain(
    buffer: &mut [u8],
    position: &mut usize,
    values: &[i64],
    index: usize,
) -> EncoderResult<()> {
    let word = at(values, index)?;
    if index == 0 {
        return gain_put(buffer, position, word, 5);
    }
    let previous = at(values, index - 1)?;
    if previous < 15 {
        return gain_put(buffer, position, word, 5);
    }
    let width = if previous < 23 {
        4
    } else if previous < 27 {
        3
    } else if previous < 29 {
        2
    } else if previous == 29 {
        1
    } else {
        0
    };
    gain_put(buffer, position, word - previous - 1, width)
}

/// chain: first level literal, then four-bit wrapped deltas.
fn chain_gain(
    buffer: &mut [u8],
    position: &mut usize,
    tables: &[Vlc; 4],
    values: &[i64],
) -> EncoderResult<()> {
    for (index, word) in values.iter().enumerate() {
        if index == 0 {
            gain_vlc(buffer, position, &tables[0], *word)?;
        } else {
            let delta = (word - at(values, index - 1)?) & 15;
            gain_vlc(buffer, position, &tables[1], delta)?;
        }
    }
    Ok(())
}

/// loc_chain: five literal bits, then deltas through the rising/falling table.
fn loc_chain(
    buffer: &mut [u8],
    position: &mut usize,
    tables: &[Vlc; 5],
    values: &[i64],
    levels: &[i64],
) -> EncoderResult<()> {
    for (index, word) in values.iter().enumerate() {
        if index == 0 {
            gain_put(buffer, position, *word, 5)?;
            continue;
        }
        let selector = flag(at(levels, index)? > at(levels, index - 1)?);
        let slot = python_slot(tables.len(), selector).ok_or_else(index_error)?;
        gain_vlc(
            buffer,
            position,
            &tables[slot],
            word - at(values, index - 1)?,
        )?;
    }
    Ok(())
}
/// Index a list of per-group lists the way Python indexing of a nested list
/// does; out of range is the bare list IndexError.
fn rows(values: &[Vec<i64>], index: usize) -> EncoderResult<&[i64]> {
    values.get(index).map(Vec::as_slice).ok_or_else(index_error)
}

/// write_gain: serialise the three gain record groups of every active channel.
pub fn write_gain(
    buffer: &mut [u8],
    position: usize,
    channels: &[GainRecord],
) -> EncoderResult<usize> {
    let counts_books = count_tables();
    let level_books = level_tables();
    let location_books = location_tables();
    let previous = channels.first().ok_or_else(index_error)?.clone();
    let mut pos = position;
    for (channel, record) in channels.iter().enumerate() {
        gain_put(buffer, &mut pos, record.active, 1)?;
        if record.active == 0 {
            continue;
        }
        let groups = record.n;
        let (cm, lm, pm) = record.modes;
        let counts = record.counts.as_slice();
        let levels = record.levels.as_slice();
        let locations = record.locations.as_slice();
        gain_put(buffer, &mut pos, groups - 1, 4)?;
        gain_put(buffer, &mut pos, record.rep, 1)?;
        if record.rep != 0 {
            gain_put(buffer, &mut pos, record.total - 1, 4)?;
        }
        gain_put(buffer, &mut pos, cm, 2)?;
        let (cw, co) = record.count_params;
        if channel == 0 && cm == 3 {
            gain_put(buffer, &mut pos, cw, 2)?;
            gain_put(buffer, &mut pos, co, 3)?;
        }
        for (index, value) in head(counts, groups).iter().enumerate() {
            let word = *value;
            if cm == 0 {
                gain_put(buffer, &mut pos, word, 3)?;
            } else if cm == 1 {
                gain_vlc(buffer, &mut pos, &counts_books[0], word)?;
            } else if channel == 0 && cm == 2 {
                if index == 0 {
                    gain_vlc(buffer, &mut pos, &counts_books[0], word)?;
                } else {
                    let delta = (word - at(counts, index - 1)?) & 7;
                    gain_vlc(buffer, &mut pos, &counts_books[1], delta)?;
                }
            } else if channel == 0 && cm == 3 {
                gain_put(buffer, &mut pos, word - co, cw)?;
            } else if cm == 2 {
                let delta = (word - at(previous.counts.as_slice(), index)?) & 7;
                gain_vlc(buffer, &mut pos, &counts_books[1], delta)?;
            } else if word != at(previous.counts.as_slice(), index)? {
                return Err(crate::atrac3plus::encoder::error::value(
                    "gain count copy mismatch",
                ));
            }
        }
        gain_put(buffer, &mut pos, lm, 2)?;
        let (lw, lo) = record.level_params;
        if channel == 0 && lm == 3 {
            gain_put(buffer, &mut pos, lw, 2)?;
            gain_put(buffer, &mut pos, lo, 4)?;
        }
        for (index, group) in head(levels, groups).iter().enumerate() {
            if lm == 0 {
                for word in group.iter().copied() {
                    gain_put(buffer, &mut pos, word, 4)?;
                }
            } else if (channel == 0 && lm == 1) || (channel == 0 && lm == 2 && index == 0) {
                chain_gain(buffer, &mut pos, &level_books, group)?;
            } else if channel == 0 && lm == 2 {
                let earlier = rows(levels, index.wrapping_sub(1))?;
                for (slot, value) in group.iter().copied().enumerate() {
                    let base = earlier.get(slot).copied().unwrap_or(7);
                    gain_vlc(buffer, &mut pos, &level_books[2], (value - base) & 15)?;
                }
            } else if channel == 0 && lm == 3 {
                for word in group.iter().copied() {
                    gain_put(buffer, &mut pos, word - lo, lw)?;
                }
            } else if channel == 1 && lm == 1 {
                let row = rows(previous.levels.as_slice(), index)?;
                for (slot, value) in group.iter().copied().enumerate() {
                    let base = row.get(slot).copied().unwrap_or(7);
                    gain_vlc(buffer, &mut pos, &level_books[3], (value - base) & 15)?;
                }
            } else if channel == 1 && lm == 2 && !group.is_empty() {
                let mark = at(record.level_flags.as_slice(), index)?;
                gain_put(buffer, &mut pos, mark, 1)?;
                if mark != 0 {
                    chain_gain(buffer, &mut pos, &level_books, group)?;
                }
            }
        }
        gain_put(buffer, &mut pos, pm, 2)?;
        let (pw, po) = record.location_params;
        if channel == 0 && pm == 3 {
            gain_put(buffer, &mut pos, pw - 1, 2)?;
            gain_put(buffer, &mut pos, po, 5)?;
        }
        for (index, group) in head(locations, groups).iter().enumerate() {
            let lv = rows(levels, index)?;
            let other: &[i64] = if channel == 1 {
                rows(previous.locations.as_slice(), index)?
            } else if index > 0 {
                locations[index - 1].as_slice()
            } else {
                &[]
            };
            if pm == 0 || (channel == 0 && pm == 2 && index == 0) {
                for slot in 0..group.len() {
                    direct_gain(buffer, &mut pos, group, slot)?;
                }
            } else if channel == 0 && pm == 1 {
                loc_chain(buffer, &mut pos, &location_books, group, lv)?;
            } else if channel == 0 && pm == 3 {
                for (slot, value) in group.iter().copied().enumerate() {
                    gain_put(buffer, &mut pos, value - po - slot as i64, pw)?;
                }
            } else if channel == 1 && pm == 2 {
                if !group.is_empty() && group.len() <= other.len() {
                    let mark = at(record.location_flags.as_slice(), index)?;
                    gain_put(buffer, &mut pos, mark, 1)?;
                    if mark == 0 {
                        continue;
                    }
                }
                loc_chain(buffer, &mut pos, &location_books, group, lv)?;
            } else if channel == 1 && pm == 3 {
                if at(record.location_copy_tail.as_slice(), index)? != 0 {
                    for slot in other.len()..group.len() {
                        direct_gain(buffer, &mut pos, group, slot)?;
                    }
                }
            } else if channel == 0 && pm == 2 {
                for (slot, value) in group.iter().copied().enumerate() {
                    if slot == 0 {
                        let base = other.first().copied().unwrap_or(0);
                        gain_vlc(buffer, &mut pos, &location_books[2], (value - base) & 31)?;
                    } else if slot < other.len() {
                        let rising = at(lv, slot)? > at(lv, slot - 1)?;
                        let table = usize::from(rising) + 2;
                        gain_vlc(
                            buffer,
                            &mut pos,
                            &location_books[table],
                            (value - other[slot]) & 31,
                        )?;
                    } else {
                        let slot2 = python_slot(
                            location_books.len(),
                            flag(at(lv, slot)? > at(lv, slot - 1)?),
                        )
                        .ok_or_else(index_error)?;
                        gain_vlc(
                            buffer,
                            &mut pos,
                            &location_books[slot2],
                            value - at(group, slot - 1)?,
                        )?;
                    }
                }
            } else if channel == 1 && pm == 1 {
                for (slot, value) in group.iter().copied().enumerate() {
                    if slot == 0 {
                        let base = other.first().copied().unwrap_or(0);
                        gain_vlc(buffer, &mut pos, &location_books[4], (value - base) & 31)?;
                    } else if slot < other.len() && at(lv, slot)? > at(lv, slot - 1)? {
                        let mark = flag(value != other[slot]);
                        gain_put(buffer, &mut pos, mark, 1)?;
                        if mark != 0 {
                            direct_gain(buffer, &mut pos, group, slot)?;
                        }
                    } else if slot < other.len() {
                        gain_vlc(
                            buffer,
                            &mut pos,
                            &location_books[4],
                            (value - other[slot]) & 31,
                        )?;
                    } else {
                        let slot2 = python_slot(
                            location_books.len(),
                            flag(at(lv, slot)? > at(lv, slot - 1)?),
                        )
                        .ok_or_else(index_error)?;
                        gain_vlc(
                            buffer,
                            &mut pos,
                            &location_books[slot2],
                            value - at(group, slot - 1)?,
                        )?;
                    }
                }
            } else {
                return Err(unported_tuple(&[number(channel as i64), number(pm)]));
            }
        }
    }
    Ok(pos)
}
/// write_channel_flags: the per-channel flag records, in list order.
pub fn write_channel_flags(
    buffer: &mut [u8],
    position: usize,
    records: &[Vec<i64>],
    n: i64,
) -> EncoderResult<usize> {
    let mut pos = position;
    for record in records {
        pos = write_flag_record(buffer, pos, record, n)?;
    }
    Ok(pos)
}

/// write_tone: dispatch the tone side record.
pub fn write_tone(buffer: &mut [u8], position: usize, tone: &ToneInput) -> EncoderResult<usize> {
    match tone {
        ToneInput::Inactive => write_bits(buffer, position, 0, 1),
        ToneInput::Active => Err(EncoderError::Unported(
            "active tone writer requires semantic record",
        )),
        ToneInput::Record(record) => write_tone_modes(buffer, position, record),
    }
}

/// write_noise: the extra noise side record.
pub fn write_noise(
    buffer: &mut [u8],
    position: usize,
    record: (i64, i64, i64),
) -> EncoderResult<usize> {
    write_extra_noise(buffer, position, record)
}

/// finish_frame: the 2-bit terminator, zero pad to a byte boundary and the
/// 0xff fill words up to the frame budget.
pub fn finish_frame(buffer: &mut [u8], position: usize, target: i64) -> EncoderResult<usize> {
    let mut pos = write_bits(buffer, position, 3, 2)?;
    let aligned = (i64::try_from(pos).unwrap_or(i64::MAX) + 7) / 8 * 8;
    if aligned > target || target.rem_euclid(8) != 0 {
        return Err(value("frame budget"));
    }
    if aligned > pos as i64 {
        pos = write_bits(buffer, pos, 0, aligned - pos as i64)?;
    }
    while (pos as i64) < target {
        pos = write_bits(buffer, pos, 1, 8)?;
    }
    Ok(pos)
}

/// write_full_frame: assemble one complete EA3 frame of the given byte size.
pub fn write_full_frame(
    size: usize,
    state: &FrameState,
    tail: &FrameTail,
    params: &PrefixParams,
) -> EncoderResult<(Vec<u8>, FrameEnds)> {
    let mut buffer = vec![0u8; size];
    let start = write_bits(&mut buffer, 0, tail.frame_start, 1)?;
    let cursor = write_bits(&mut buffer, start, tail.unit_type, 2)?;
    let mut ends = write_frame_prefix(&mut buffer, cursor, state, params)?;
    let mut pos = ends.stereo_flags;
    pos = write_channel_flags(&mut buffer, pos, &tail.channel_flags, tail.side_bands)?;
    ends.channel_flags = pos;
    pos = write_gain(&mut buffer, pos, &tail.gain)?;
    ends.gain = pos;
    pos = write_tone(&mut buffer, pos, &tail.tone)?;
    ends.tone = pos;
    pos = write_noise(&mut buffer, pos, tail.noise)?;
    ends.noise = pos;
    ends.finish_cursor = finish_frame(&mut buffer, pos, size as i64 * 8)?;
    Ok((buffer, ends))
}
