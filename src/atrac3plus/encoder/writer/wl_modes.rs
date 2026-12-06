//! Stereo word-length mode selection and emission, 1:1 with
//! `native_wl_modes.py` (reference 0x283010 selector, 0x2789dc record handoff).
//!
//! `wordlength_modes` searches the four cost rows of `wl_cost_tables.json`
//! (baked as [`WL_COST_TABLES`]) for each of the three differential shapes and
//! keeps the cheapest of direct / right-delta / right-delta-delta / left-delta.
//! `write_wordlengths` then re-derives the same numbers while emitting them and
//! asserts the cursor distance, exactly like the reference.

use super::bits::{assert_tuple, at, extent, head, index_error, number, write_bits};
use super::state::FrameState;
use super::vlc::write_vlc;
use crate::atrac3plus::encoder::error::{value, EncoderResult};
use crate::atrac3plus::encoder::tables::WL_COST_TABLES;
use crate::atrac3plus::tables::vlc;

/// One `wordlength_modes` tuple: `(cost, mode, sub, book, count)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WlRecord {
    /// Bits spent by the mode.
    pub cost: i64,
    /// `0` direct, `1`/`2` right differential, `3` left differential.
    pub mode: i64,
    /// Trim sub-mode: `0` full extent, else the mode that trimmed.
    pub sub: i64,
    /// VLC book index `0..4`.
    pub book: i64,
    /// Number of emitted words.
    pub count: i64,
}

impl WlRecord {
    /// `direct=(3*n,0,0,0,0)`.
    fn direct(n: i64) -> Self {
        Self {
            cost: 3 * n,
            mode: 0,
            sub: 0,
            book: 0,
            count: 0,
        }
    }

    /// Python `repr` of the tuple, used by the writer self-check message.
    pub fn tuple_repr(&self) -> String {
        format!(
            "({}, {}, {}, {}, {})",
            self.cost, self.mode, self.sub, self.book, self.count
        )
    }
}

/// `_candidate.best`: cheapest cost row over `diffs[start..end]`.
fn cheapest(diffs: &[i64], start: usize, end: usize) -> (i64, i64) {
    let mut costs = [0i64; 4];
    for (row, table) in WL_COST_TABLES.iter().enumerate() {
        let mut total = 0i64;
        for index in start..end {
            total += i64::from(table[diffs[index] as usize]);
        }
        costs[row] = total;
    }
    let mut pick = 0usize;
    for row in 1..4 {
        if costs[row] < costs[pick] {
            pick = row;
        }
    }
    (costs[pick], pick as i64)
}

/// `_candidate`: full extent versus trimmed tail, cheaper one wins.
fn candidate(
    diffs: &[i64],
    start: usize,
    n: usize,
    trim: usize,
    extra: i64,
    trim_mode: i64,
    overhead: i64,
) -> (i64, i64, i64, i64) {
    let (mut full, bf) = cheapest(diffs, start, n);
    let (mut short, bs) = cheapest(diffs, start, trim);
    if n > 0 {
        full += extra;
    }
    if trim > 0 {
        short += extra;
    }
    short += 5;
    if short < full {
        return (short + overhead, trim_mode, bs, trim as i64);
    }
    (full + overhead, 0, bf, n as i64)
}

/// `wordlength_modes`: stereo WL mode search.
pub fn wordlength_modes(
    left: &[i64],
    right: &[i64],
    enabled: bool,
) -> EncoderResult<(i64, [WlRecord; 2])> {
    let n = left.len();
    if right.len() != n || left.iter().chain(right).any(|word| !(0..=7).contains(word)) {
        return Err(value("stereo WL domain"));
    }
    let direct = WlRecord::direct(n as i64);
    if !enabled {
        return Ok((4 + 6 * n as i64, [direct, direct]));
    }
    let tl = left
        .iter()
        .rposition(|word| *word != 1)
        .map_or(0, |index| index + 1);
    let tr = right
        .iter()
        .rposition(|word| *word != 0)
        .map_or(0, |index| index + 1);
    let diffs: Vec<i64> = left.iter().zip(right).map(|(l, r)| (r - l) & 7).collect();
    let mut ld: Vec<i64> = Vec::new();
    let mut dd: Vec<i64> = Vec::new();
    if n > 0 {
        ld.push(0);
        dd.push(diffs[0]);
        for index in 1..n {
            ld.push((left[index] - left[index - 1]) & 7);
            dd.push((diffs[index] - diffs[index - 1]) & 7);
        }
    }
    let lc = candidate(&ld, 1, n, tl, 5, 2, 4);
    let rc1 = candidate(&diffs, 0, n, tr, 2, 1, 2);
    let rc2 = candidate(&dd, 0, n, tr, 2, 1, 2);
    let compressed = WlRecord {
        cost: lc.0,
        mode: 3,
        sub: lc.1,
        book: lc.2,
        count: lc.3,
    };
    let left_record = if compressed.cost < direct.cost {
        compressed
    } else {
        direct
    };
    let right_one = WlRecord {
        cost: rc1.0,
        mode: 1,
        sub: rc1.1,
        book: rc1.2,
        count: rc1.3,
    };
    let right_two = WlRecord {
        cost: rc2.0,
        mode: 2,
        sub: rc2.1,
        book: rc2.2,
        count: rc2.3,
    };
    let mut right_record = direct;
    if right_one.cost < right_record.cost {
        right_record = right_one;
    }
    if right_two.cost < right_record.cost {
        right_record = right_two;
    }
    Ok((
        4 + left_record.cost + right_record.cost,
        [left_record, right_record],
    ))
}
/// `write_wordlengths`: emit both channel WL mode fields and their bodies into
/// zeroed memory.  Header and remaining frame are independent caller
/// responsibilities; the cursor distance is asserted against the search cost.
pub fn write_wordlengths(
    buffer: &mut [u8],
    position: usize,
    left: &[i64],
    right: &[i64],
    enabled: bool,
) -> EncoderResult<(usize, [WlRecord; 2])> {
    let (cost, modes) = wordlength_modes(left, right, enabled)?;
    let start = position;
    let mut pos = position;
    let sides = [(left, modes[0]), (right, modes[1])];
    for (channel, (values, record)) in sides.into_iter().enumerate() {
        pos = write_bits(buffer, pos, record.mode, 2)?;
        if record.mode == 0 {
            for word in values {
                pos = write_bits(buffer, pos, *word, 3)?;
            }
            continue;
        }
        if channel == 0 {
            pos = write_bits(buffer, pos, 0, 2)?;
        }
        pos = write_bits(buffer, pos, record.sub, 2)?;
        if record.sub != 0 {
            pos = write_bits(buffer, pos, record.count, 5)?;
        }
        if record.count != 0 {
            let count = extent(record.count)?;
            pos = write_bits(buffer, pos, record.book, 2)?;
            let book = u32::try_from(record.book).map_err(|_| index_error())?;
            let table = vlc(0x2aa6a8 + 24 * book);
            if channel == 0 {
                pos = write_bits(buffer, pos, at(values, 0)?, 3)?;
            }
            for index in (if channel == 0 { 1 } else { 0 })..count {
                let reference = if channel == 0 {
                    at(values, index - 1)?
                } else if record.mode == 2 && index != 0 {
                    at(values, index - 1)? + at(left, index)? - at(left, index - 1)?
                } else {
                    at(left, index)?
                };
                let symbol = (at(values, index)? - reference) & 7;
                pos = write_vlc(buffer, pos, symbol, &table)?;
            }
        }
    }
    let spent = i64::try_from(pos - start).unwrap_or(i64::MAX);
    if spent != cost {
        return Err(assert_tuple(&[number(spent), number(cost)]));
    }
    Ok((pos, modes))
}

/// `connect_wl_records`: populate the effective WL fields and return the
/// semantic mode records separately from the guard layout.
///
/// Only effective fields are written; inactive record storage stays
/// caller-owned, exactly as in the reference.
pub fn connect_wl_records(
    state: &mut FrameState,
    enabled: bool,
) -> EncoderResult<(i64, [WlRecord; 2])> {
    let units = state.side_units;
    let left = head(&state.channels[0].wl, units).to_vec();
    let right = head(&state.channels[1].wl, units).to_vec();
    let (cost, modes) = wordlength_modes(&left, &right, enabled)?;
    for (channel, record) in state.channels.iter_mut().zip(modes) {
        channel.wl_record[0] = record.mode;
        if record.mode != 0 {
            channel.wl_record[2] = record.sub;
            channel.wl_record[3] = record.count;
        }
    }
    Ok((cost, modes))
}
