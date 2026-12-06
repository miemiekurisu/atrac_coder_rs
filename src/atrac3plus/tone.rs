//! ATRAC3plus (R179 reference) decoder side: tonal syntax and tone synthesis.
//!
//! 1:1 port of `native_tone_direct.py` plus `native_tone_synthesis.py`.  The
//! native codeword books are expanded offline into the baked-in arena bytes;
//! nothing is read from the reference project at runtime.

use std::sync::OnceLock;

use crate::atrac3plus::bits::{CoreError, CoreResult, Frame};
use crate::atrac3plus::common::{domain, f32r, rejected};
use crate::atrac3plus::tables::{self, Vlc};
use crate::atrac3plus::transform::{Band128, ZERO_TIME};

/// Number of spectral bands the tonal syntax addresses.
pub const TONE_BANDS: usize = 16;

/// `(code, width)` pairs from a native `<HH` codeword book.
fn code_book(bytes: &[u8]) -> Vec<(u32, u32)> {
    bytes
        .chunks_exact(4)
        .map(|c| {
            (
                u16::from_le_bytes([c[0], c[1]]) as u32,
                u16::from_le_bytes([c[2], c[3]]) as u32,
            )
        })
        .collect()
}

fn bit_length(value: usize) -> u32 {
    if value == 0 {
        0
    } else {
        usize::BITS - value.leading_zeros()
    }
}

/// Python `int.bit_length()` including its negative/zero behaviour.
pub(crate) fn bit_length_i64(value: i64) -> u32 {
    if value == 0 {
        0
    } else {
        64 - value.unsigned_abs().leading_zeros()
    }
}

/// A native codeword book expanded into a full prefix lookup.
struct Built {
    width: u32,
    lookup: Vec<u8>,
    lengths: Vec<u8>,
    ok: bool,
}

/// `native_tone_direct.prefix_table`.
fn prefix_table(book: &[(u32, u32)]) -> Built {
    let width = book.iter().map(|&(_, n)| n).max().unwrap_or(0);
    let size = 1usize << width;
    let mut lookup = vec![0u8; size];
    let mut filled = vec![false; size];
    let mut ok = true;
    for (symbol, (code, n)) in book.iter().enumerate() {
        let lo = (*code as usize) << (width - n);
        let hi = (*code as usize + 1) << (width - n);
        for slot in lo..hi {
            if filled[slot] {
                ok = false;
            }
            filled[slot] = true;
            lookup[slot] = symbol as u8;
        }
    }
    if filled.iter().any(|slot| !slot) {
        ok = false;
    }
    Built {
        width,
        lookup,
        lengths: book.iter().map(|&(_, n)| n as u8).collect(),
        ok,
    }
}

/// Runtime descriptors already ship an expanded lookup (`VLCTable` direct).
fn expanded(lookup: &[u8], book: &[(u32, u32)]) -> Built {
    Built {
        width: bit_length(lookup.len()) - 1,
        lookup: lookup.to_vec(),
        lengths: book.iter().map(|&(_, n)| n as u8).collect(),
        ok: true,
    }
}

fn publish(built: &'static Built) -> CoreResult<Vlc> {
    if !built.ok {
        return Err(domain("overlapping or incomplete vlc book"));
    }
    Ok(Vlc {
        width: built.width,
        lookup: &built.lookup,
        lengths: &built.lengths,
    })
}

/// `native_tone_direct.BOOK`: the band count codeword book.
///
/// The encoder writes the same `(code, width)` pairs the decoder reads, so the
/// baked `tone_vlc_code.bin` slot is expanded once for both directions.
pub fn band_book() -> &'static [(u32, u32)] {
    static BOOK: OnceLock<Vec<(u32, u32)>> = OnceLock::new();
    BOOK.get_or_init(|| code_book(tables::blob(tables::TONE_VLC_CODE_BIN)))
}

/// `native_tone_direct.COUNT_BOOKS`: the tone-count codeword books.
///
/// Indexing the returned slice mirrors the frozen `COUNT_BOOKS[i]` subscript.
pub fn count_books() -> &'static [Vec<(u32, u32)>] {
    static BOOKS: OnceLock<[Vec<(u32, u32)>; 2]> = OnceLock::new();
    BOOKS.get_or_init(|| {
        [
            code_book(tables::blob(tables::TONE_COUNT_CODE0_BIN)),
            code_book(tables::blob(tables::TONE_COUNT_CODE1_BIN)),
        ]
    })
}

/// `native_tone_direct.FREQ_AMP_BOOKS`: the frequency/amplitude books.
pub fn freq_amp_books() -> &'static [Vec<(u32, u32)>] {
    static BOOKS: OnceLock<[Vec<(u32, u32)>; 3]> = OnceLock::new();
    BOOKS.get_or_init(|| {
        [
            code_book(tables::blob(tables::FREQ_AMP_CODE0_BIN)),
            code_book(tables::blob(tables::FREQ_AMP_CODE1_BIN)),
            code_book(tables::blob(tables::FREQ_AMP_CODE2_BIN)),
        ]
    })
}

/// `native_tone_direct.EXTRA_BOOKS`: the R25 delta books.
pub fn extra_books() -> &'static [Vec<(u32, u32)>] {
    static BOOKS: OnceLock<[Vec<(u32, u32)>; 4]> = OnceLock::new();
    BOOKS.get_or_init(|| {
        [
            code_book(tables::blob(tables::R25_BOOK0_BIN)),
            code_book(tables::blob(tables::R25_BOOK1_BIN)),
            code_book(tables::blob(tables::R25_BOOK2_BIN)),
            code_book(tables::blob(tables::R25_BOOK3_BIN)),
        ]
    })
}

/// `BAND_TABLE`.
fn band_table() -> CoreResult<Vlc> {
    static TABLE: OnceLock<Built> = OnceLock::new();
    publish(TABLE.get_or_init(|| prefix_table(band_book())))
}

/// `COUNT_TABLES`.
fn count_table(index: usize) -> CoreResult<Vlc> {
    static TABLES: [OnceLock<Built>; 2] = [OnceLock::new(), OnceLock::new()];
    let book = count_books()
        .get(index)
        .ok_or_else(|| domain("tone count table index"))?;
    publish(TABLES[index].get_or_init(|| prefix_table(book)))
}

/// `FREQ_AMP_TABLES`.
fn freq_amp_table(index: usize) -> CoreResult<Vlc> {
    static TABLES: [OnceLock<Built>; 3] = [OnceLock::new(), OnceLock::new(), OnceLock::new()];
    let book = freq_amp_books()
        .get(index)
        .ok_or_else(|| domain("freq amp table index"))?;
    let lookup = match index {
        0 => tables::FREQ_AMP_LOOKUP0_BIN,
        1 => tables::FREQ_AMP_LOOKUP1_BIN,
        2 => tables::FREQ_AMP_LOOKUP2_BIN,
        _ => return Err(domain("freq amp table index")),
    };
    publish(TABLES[index].get_or_init(|| expanded(tables::blob(lookup), book)))
}

/// `EXTRA_TABLES` (R25 runtime descriptors).
fn extra_table(index: usize) -> CoreResult<Vlc> {
    static TABLES: [OnceLock<Built>; 4] = [
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
    ];
    let book = extra_books()
        .get(index)
        .ok_or_else(|| domain("r25 table index"))?;
    let lookup = match index {
        0 => tables::R25_LKUP0_BIN,
        1 => tables::R25_LKUP1_BIN,
        2 => tables::R25_LKUP2_BIN,
        3 => tables::R25_LKUP3_BIN,
        _ => return Err(domain("r25 table index")),
    };
    publish(TABLES[index].get_or_init(|| expanded(tables::blob(lookup), book)))
}
/// Cursor helper for `parse_tone_direct`'s `get`/VLC closures.
struct Reader<'a> {
    frame: &'a Frame,
    pos: usize,
}

impl<'a> Reader<'a> {
    /// `read_tone_bits`.
    fn get(&mut self, width: u32) -> CoreResult<i64> {
        if !(1..=10).contains(&width) {
            return Err(domain("tone bit width"));
        }
        let (value, next) = self.frame.read_logical(self.pos, width)?;
        self.pos = next;
        Ok(i64::from(value))
    }

    fn vlc(&mut self, table: &Vlc) -> CoreResult<i64> {
        let (value, next) = self.frame.read_vlc(self.pos, table)?;
        self.pos = next;
        Ok(i64::from(value))
    }
}

/// Raw `(scaleflag, endflag, start, stop)` record.
pub type RawEnvelope = (i64, i64, i64, i64);
/// Derived `(startflag, endflag, start, end)` envelope.
pub type DerivedEnvelope = (i64, i64, i64, i64);

/// `EMPTY_RAW`.
pub const EMPTY_RAW: RawEnvelope = (0, 0, 0, 32);
/// `EMPTY_DERIVED`.
pub const EMPTY_DERIVED: DerivedEnvelope = (0, 0, 0, 0);
/// `DEFAULT_DERIVED`.
pub const DEFAULT_DERIVED: DerivedEnvelope = (0, 0, 0, 256);

/// One wave record: `(amplitude, fine index, phase, frequency)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wave {
    pub amp: i64,
    pub index: i64,
    pub phase: i64,
    pub freq: i64,
}

/// A band record: raw envelope plus its wave pool slice.
#[derive(Debug, Clone)]
pub struct BandRecord {
    pub envelope: RawEnvelope,
    pub waves: Vec<Wave>,
}

impl BandRecord {
    fn empty() -> BandRecord {
        BandRecord {
            envelope: EMPTY_RAW,
            waves: Vec::new(),
        }
    }
}

/// Parsed tonal side information for one stereo frame.
#[derive(Debug, Clone)]
pub struct Tone {
    pub amp_mode: i64,
    pub bands: usize,
    pub flags: (bool, bool, bool),
    pub band_channels: [[BandRecord; TONE_BANDS]; 2],
    pub band_flags: [[bool; TONE_BANDS]; 3],
}

/// `16 x 128` time bands for both channels.
pub type TimeBands = [[Band128; TONE_BANDS]; 2];
/// Derived envelope history for both channels and all bands.
pub type ToneEnvelopes = [[DerivedEnvelope; TONE_BANDS]; 2];

/// Pad a parsed band list out to the fixed 16-band array.
fn fill(records: Vec<BandRecord>) -> [BandRecord; TONE_BANDS] {
    let mut padded = records;
    padded.resize(TONE_BANDS, BandRecord::empty());
    <[BandRecord; TONE_BANDS]>::try_from(padded).expect("tone band length")
}

/// `native_tone_direct.match_tones`: nearest absolute frequency, first on ties.
pub fn match_tones(left: &[i64], right: &[i64]) -> Vec<i64> {
    let mut out = Vec::with_capacity(right.len());
    for (j, f) in right.iter().enumerate() {
        let k: i64 = if left.is_empty() {
            -1
        } else {
            let mut best = 0usize;
            let mut best_distance = (f - left[0]).abs();
            for i in 1..left.len() {
                let distance = (f - left[i]).abs();
                if distance < best_distance {
                    best_distance = distance;
                    best = i;
                }
            }
            best as i64
        };
        out.push(if k >= 0 && (f - left[k as usize]).abs() < 8 {
            k
        } else if (j as i64) < left.len() as i64 {
            j as i64
        } else {
            -1
        });
    }
    out
}

impl<'a> Reader<'a> {
    /// `read_frequencies`: 290580 forward / 290740 reverse.
    fn read_frequencies(&mut self, count: usize, direction: i64) -> CoreResult<Vec<i64>> {
        if count > 15 || !(direction == 0 || direction == 1) {
            return Err(domain("tone frequency geometry"));
        }
        if count == 0 {
            return Ok(Vec::new());
        }
        let mut freq = Vec::with_capacity(count);
        freq.push(self.get(10)?);
        for _ in 1..count {
            let prev = *freq.last().unwrap_or(&0);
            let basis = if direction != 0 { prev } else { 1023 - prev };
            let width = std::cmp::max(1, bit_length_i64(basis));
            let value = self.get(width)?;
            freq.push(if direction != 0 {
                value
            } else {
                value + 1024 - (1i64 << width)
            });
        }
        if direction != 0 {
            freq.reverse();
        }
        Ok(freq)
    }
}

/// 292cc0: absent, all-set, or individual bits.
fn flag_block(reader: &mut Reader<'_>, band: usize) -> CoreResult<[bool; TONE_BANDS]> {
    let mut flags = [false; TONE_BANDS];
    if reader.get(1)? == 0 {
        return Ok(flags);
    }
    if reader.get(1)? == 0 {
        for slot in flags.iter_mut().take(band) {
            *slot = true;
        }
        return Ok(flags);
    }
    for slot in flags.iter_mut().take(band) {
        *slot = reader.get(1)? != 0;
    }
    Ok(flags)
}

/// `v = v * n` for a zero- or one-element row.
fn broadcast(row: Vec<i64>, n: usize) -> Vec<i64> {
    match row.first().copied() {
        Some(value) => vec![value; n],
        None => Vec::new(),
    }
}
/// `matches[b]` is only populated for channel 1, mirroring the reference.
fn matched<'a>(matches: &'a [Vec<i64>], channel: usize, band: usize) -> &'a [i64] {
    if channel == 0 {
        &[]
    } else {
        &matches[band]
    }
}

/// `native_tone_direct.parse_tone_direct`: 28f4e0 tonal grammar.
pub fn parse_tone_direct(frame: &Frame, position: usize) -> CoreResult<(Option<Tone>, usize)> {
    let mut reader = Reader {
        frame,
        pos: position,
    };
    if reader.get(1)? == 0 {
        return Ok((None, reader.pos));
    }
    let amp_mode = reader.get(1)?;
    let band = (reader.vlc(&band_table()?)? + 1) as usize;
    if !(1..=TONE_BANDS).contains(&band) {
        return Err(CoreError::Unmodelled("unverified tonal syntax branch"));
    }
    let mut blocks = [[false; TONE_BANDS]; 3];
    for block in blocks.iter_mut() {
        *block = flag_block(&mut reader, band)?;
    }
    let (share, swap, invert) = (blocks[0], blocks[1], blocks[2]);

    let mut channels: [Vec<BandRecord>; 2] = [Vec::new(), Vec::new()];
    let mut total = 0usize;
    for channel in 0..2usize {
        let mut active = [false; TONE_BANDS];

        for band_index in 0..band {
            active[band_index] = !(channel == 1 && share[band_index]);
        }
        let env_mode = if channel == 0 { 0 } else { reader.get(1)? };
        let mut envelopes: Vec<RawEnvelope> = Vec::with_capacity(band);
        for band_index in 0..band {
            if active[band_index] && env_mode != 0 {
                let source = envelopes.len();
                envelopes.push(channels[0][source].envelope);
            } else if active[band_index] {
                let scale_flag = reader.get(1)?;
                let start = if scale_flag != 0 { reader.get(5)? } else { -1 };
                let end_flag = reader.get(1)?;
                let stop = if end_flag != 0 { reader.get(5)? } else { 32 };
                envelopes.push((scale_flag, end_flag, start, stop));
            } else {
                envelopes.push(EMPTY_RAW);
            }
        }
        let count_mode = reader.get((channel + 1) as u32)?;
        let mut counts: Vec<usize> = Vec::with_capacity(band);
        for band_index in 0..band {
            let count = if !active[band_index] {
                0
            } else if count_mode == 0 {
                reader.get(4)?
            } else if count_mode == 1 {
                reader.vlc(&count_table(0)?)?
            } else if count_mode == 2 {
                let delta = reader.vlc(&count_table(1)?)?;
                (channels[0][band_index].waves.len() as i64
                    + if delta < 4 { delta } else { delta - 8 })
                    & 15
            } else {
                channels[0][band_index].waves.len() as i64
            };
            counts.push(count as usize);
        }
        total += counts.iter().sum::<usize>();
        if total > 48 {
            return Err(rejected(
                0x20b,
                reader.pos,
                "native tone pool overflow 0x11a",
            ));
        }
        let freq_mode = if channel == 0 { 0 } else { reader.get(1)? };
        let mut frequencies: Vec<Vec<i64>> = Vec::with_capacity(band);
        for band_index in 0..band {
            let count = counts[band_index];
            let row = if freq_mode != 0 {
                let left = &channels[0][band_index].waves;
                let mut row = Vec::with_capacity(count);
                for index in 0..count {
                    let delta = reader.vlc(&freq_amp_table(0)?)?;
                    let reference = if left.is_empty() {
                        0
                    } else {
                        left[std::cmp::min(index, left.len() - 1)].freq
                    };
                    row.push((reference + if delta < 128 { delta } else { delta - 256 }) & 1023);
                }
                row
            } else {
                let direction = if active[band_index] && count > 1 {
                    reader.get(1)?
                } else {
                    0
                };
                reader.read_frequencies(count, direction)?
            };
            frequencies.push(row);
        }
        let level_mode = reader.get((channel + 1) as u32)?;
        let matches: Vec<Vec<i64>> = if channel == 0 {
            Vec::new()
        } else {
            (0..band)
                .map(|band_index| {
                    let left: Vec<i64> = channels[0][band_index]
                        .waves
                        .iter()
                        .map(|wave| wave.freq)
                        .collect();
                    match_tones(&left, &frequencies[band_index])
                })
                .collect()
        };
        let mut amplitudes: Vec<Vec<i64>> = Vec::with_capacity(band);
        for band_index in 0..band {
            let count = counts[band_index];
            let iterations = if amp_mode != 0 {
                count
            } else {
                usize::from(count > 0)
            };
            let row = if level_mode >= 2 {
                let left = &channels[0][band_index].waves;
                let best = matched(&matches, channel, band_index);
                let mut row = Vec::new();
                for index in 0..iterations {
                    let reference_index = if amp_mode != 0 {
                        best[index]
                    } else if left.is_empty() {
                        -1
                    } else {
                        0
                    };
                    if level_mode == 2 {
                        let code = reader.vlc(&extra_table(0)?)?;
                        let delta = if code < 16 { code } else { code - 32 };
                        let reference = if reference_index >= 0 {
                            left[reference_index as usize].amp
                        } else if amp_mode != 0 {
                            34
                        } else {
                            44
                        };
                        row.push((reference + delta) & 63);
                    } else {
                        row.push(if reference_index >= 0 {
                            left[reference_index as usize].amp
                        } else if amp_mode != 0 {
                            32
                        } else {
                            49
                        });
                    }
                }
                if amp_mode != 0 {
                    row
                } else {
                    broadcast(row, count)
                }
            } else if level_mode != 0 {
                let mut row = Vec::new();
                for _ in 0..iterations {
                    let code = reader.vlc(&freq_amp_table(if amp_mode != 0 { 2 } else { 1 })?)?;
                    row.push(code + if amp_mode != 0 { 20 } else { 24 });
                }
                if amp_mode != 0 {
                    row
                } else {
                    broadcast(row, count)
                }
            } else if amp_mode != 0 {
                let mut row = Vec::with_capacity(count);
                for _ in 0..count {
                    row.push(reader.get(6)?);
                }
                row
            } else if count > 0 {
                let value = reader.get(6)?;
                vec![value; count]
            } else {
                Vec::new()
            };
            amplitudes.push(row);
        }
        let mut indexes: Vec<Vec<i64>> = Vec::with_capacity(band);
        if amp_mode == 0 {
            let fine_mode = reader.get((channel + 1) as u32)?;
            for band_index in 0..band {
                let count = counts[band_index];
                let mut row = Vec::with_capacity(count);
                for index in 0..count {
                    let value = if fine_mode == 0 {
                        reader.get(4)?
                    } else if fine_mode == 1 {
                        reader.vlc(&extra_table(if count == 1 { 1 } else { 2 })?)?
                    } else {
                        let best = matched(&matches, channel, band_index);
                        let reference_index = best[index];
                        let left = &channels[0][band_index].waves;
                        if fine_mode == 2 {
                            let code = reader.vlc(&extra_table(3)?)?;
                            let delta = if code < 4 { code } else { code - 8 };
                            ((if reference_index >= 0 {
                                left[reference_index as usize].index
                            } else {
                                -4
                            }) + delta)
                                & 15
                        } else if reference_index >= 0 {
                            left[reference_index as usize].index
                        } else {
                            14
                        }
                    };
                    row.push(value);
                }
                indexes.push(row);
            }
        } else {
            for band_index in 0..band {
                indexes.push(vec![0; counts[band_index]]);
            }
        }
        let mut phases: Vec<Vec<i64>> = Vec::with_capacity(band);
        for band_index in 0..band {
            let mut row = Vec::with_capacity(counts[band_index]);
            for _ in 0..counts[band_index] {
                row.push(reader.get(5)?);
            }
            phases.push(row);
        }
        let mut records: Vec<BandRecord> = Vec::with_capacity(band);
        for band_index in 0..band {
            let waves = (0..counts[band_index])
                .map(|index| Wave {
                    amp: amplitudes[band_index][index],
                    index: indexes[band_index][index],
                    phase: phases[band_index][index],
                    freq: frequencies[band_index][index],
                })
                .collect();
            records.push(BandRecord {
                envelope: envelopes[band_index],
                waves,
            });
        }
        channels[channel] = records;
    }
    // 28f680: copy shared records first, then swap complete band records.
    let mut left = std::mem::take(&mut channels[0]);
    let mut right = std::mem::take(&mut channels[1]);
    for band_index in 0..band {
        if share[band_index] {
            right[band_index] = left[band_index].clone();
        }
        if swap[band_index] {
            std::mem::swap(&mut left[band_index], &mut right[band_index]);
        }
    }
    Ok((
        Some(Tone {
            amp_mode,
            bands: band,
            flags: (share[0], swap[0], invert[0]),
            band_channels: [fill(left), fill(right)],
            band_flags: [share, swap, invert],
        }),
        reader.pos,
    ))
}
/// `native_tone_synthesis.wave_half`: 28b927..28ba2e direct/fine amplitude SIMD.
pub fn wave_half(waves: &[Wave], offset: usize, amp_mode: i64) -> CoreResult<[f32; 128]> {
    if offset != 0 && offset != 128 {
        return Err(domain("tone offset"));
    }
    let mut result = [0.0f32; 128];
    for wave in waves {
        let (amp, index, phase, freq) = (wave.amp, wave.index, wave.phase, wave.freq);
        if (amp_mode != 0 && amp_mode != 1)
            || !(0 <= index
                && index < 16
                && 0 <= amp
                && amp < 64
                && 0 <= phase
                && phase < 32
                && 0 <= freq
                && freq < 1024)
        {
            return Err(CoreError::Unmodelled("unverified wave"));
        }
        let amplitude = if amp_mode != 0 {
            f64::from(tables::TONE_AMP[amp as usize])
        } else {
            f64::from(f32r(
                f64::from(tables::TONE_AMP[amp as usize])
                    * f64::from(tables::TONE_AMP[64 + index as usize]),
            ))
        };
        for i in 0..128usize {
            let k = (((phase & 31) * 64 + (offset as i64 - 128 + i as i64) * freq) & 2047) as usize;
            let partial = f32r(amplitude * f64::from(tables::TONE_SINE[k]));
            result[i] = f32r(f64::from(result[i]) + f64::from(partial));
        }
    }
    Ok(result)
}

/// `native_tone_synthesis.derive_envelope`: 2862b0.
pub fn derive_envelope(raw: RawEnvelope, previous_raw: RawEnvelope) -> DerivedEnvelope {
    let (scale_flag, end_flag, start, end) = raw;
    let (previous_scale, previous_end, previous_start, previous_stop) = previous_raw;
    let (start_flag, s) = if scale_flag != 0 && start < end {
        (1, 128 + 4 * start)
    } else if previous_scale != 0 {
        (1, 4 * previous_start)
    } else {
        (0, 0)
    };
    let (end_flag, e) = if previous_end != 0 && s <= 4 * previous_stop {
        (1, 4 * previous_stop)
    } else if end_flag != 0 {
        (1, 128 + 4 * end)
    } else {
        (0, 256)
    };
    (start_flag, end_flag, s, std::cmp::min(e + 4, 256))
}

/// `native_tone_synthesis.envelope_values`: 28bb20.
pub fn envelope_values(env: DerivedEnvelope) -> CoreResult<[f32; 256]> {
    let (scale_flag, end_flag, start, stop) = env;
    if !(0..=252).contains(&start) || !(0..=256).contains(&stop) {
        return Err(CoreError::Unmodelled("unverified envelope bounds"));
    }
    let mut values = [1.0f32; 256];
    if scale_flag != 0 {
        for slot in values.iter_mut().take(start as usize) {
            *slot = 0.0;
        }
        for offset in 0..4usize {
            values[start as usize + offset] = tables::TONE_AMP[80 + offset];
        }
    }
    if end_flag != 0 {
        if stop < 4 {
            return Err(CoreError::Unmodelled("invalid envelope stop"));
        }
        for offset in 0..4usize {
            values[stop as usize - 4 + offset] = tables::TONE_AMP[83 - offset];
        }
        for slot in values.iter_mut().skip(stop as usize) {
            *slot = 0.0;
        }
    }
    Ok(values)
}

/// `native_tone_synthesis.synthesize_direct_tone`: 28b5a0.
#[allow(clippy::too_many_arguments)]
pub fn synthesize_direct_tone(
    previous: &[Wave],
    current: &[Wave],
    old_env: DerivedEnvelope,
    new_env: DerivedEnvelope,
    old_invert: bool,
    new_invert: bool,
    old_amp_mode: i64,
    new_amp_mode: i64,
) -> CoreResult<[f32; 128]> {
    if previous.len() > 15 || current.len() > 15 {
        return Err(domain("invalid wave count"));
    }
    let mut old = wave_half(previous, 128, old_amp_mode)?;
    let mut new = wave_half(current, 0, new_amp_mode)?;
    if old_invert {
        for value in old.iter_mut() {
            *value = -*value;
        }
    }
    if new_invert {
        for value in new.iter_mut() {
            *value = -*value;
        }
    }
    if !previous.is_empty() {
        let shape = envelope_values(old_env)?;
        for i in 0..128usize {
            old[i] = f32r(f64::from(old[i]) * f64::from(shape[128 + i]));
        }
    }
    if !current.is_empty() {
        let shape = envelope_values(new_env)?;
        for i in 0..128usize {
            new[i] = f32r(f64::from(new[i]) * f64::from(shape[i]));
        }
    }
    let both = !previous.is_empty() && !current.is_empty() && old_env.3 - 128 >= new_env.2;
    if both || (!previous.is_empty() && old_env.1 == 0) {
        for i in 0..128usize {
            old[i] = f32r(f64::from(old[i]) * f64::from(tables::TONE_WINDOWS[128 + i]));
        }
    }
    if both || (!current.is_empty() && new_env.0 == 0) {
        for i in 0..128usize {
            new[i] = f32r(f64::from(new[i]) * f64::from(tables::TONE_WINDOWS[i]));
        }
    }
    let mut output = [0.0f32; 128];
    for i in 0..128usize {
        output[i] = f32r(f64::from(new[i]) + f64::from(old[i]));
    }
    Ok(output)
}

/// `native_tone_synthesis.add_stereo_tone`.
pub fn add_stereo_tone(
    time: &TimeBands,
    previous: Option<&Tone>,
    current: Option<&Tone>,
    previous_env: &ToneEnvelopes,
) -> CoreResult<(TimeBands, ToneEnvelopes)> {
    let empty = BandRecord::empty();
    let mut out = [[ZERO_TIME; TONE_BANDS]; 2];
    let mut envs = [[EMPTY_DERIVED; TONE_BANDS]; 2];
    for channel in 0..2usize {
        for band in 0..TONE_BANDS {
            let prior = previous.filter(|tone| band < tone.bands);
            let present = current.filter(|tone| band < tone.bands);
            let p = prior
                .map(|tone| &tone.band_channels[channel][band])
                .unwrap_or(&empty);
            let q = present
                .map(|tone| &tone.band_channels[channel][band])
                .unwrap_or(&empty);
            // 28f696..28f6ad: sharing copies the previous LEFT raw envelope.
            let mut prior_raw = p.envelope;
            if channel == 1 && present.map_or(false, |tone| tone.band_flags[0][band]) {
                prior_raw = match prior {
                    Some(tone) => tone.band_channels[0][band].envelope,
                    None => EMPTY_RAW,
                };
            }
            let new_env = derive_envelope(q.envelope, prior_raw);
            envs[channel][band] = new_env;
            if !p.waves.is_empty() || !q.waves.is_empty() {
                let prior_invert =
                    channel == 1 && prior.map_or(false, |tone| tone.band_flags[2][band]);
                let current_invert =
                    channel == 1 && present.map_or(false, |tone| tone.band_flags[2][band]);
                let wave = synthesize_direct_tone(
                    &p.waves,
                    &q.waves,
                    previous_env[channel][band],
                    new_env,
                    prior_invert,
                    current_invert,
                    previous.map_or(1, |tone| tone.amp_mode),
                    current.map_or(1, |tone| tone.amp_mode),
                )?;
                for i in 0..128usize {
                    out[channel][band][i] =
                        f32r(f64::from(time[channel][band][i]) + f64::from(wave[i]));
                }
            } else {
                out[channel][band] = time[channel][band];
            }
        }
    }
    Ok((out, envs))
}
