//! Port of `native_tone_modes.py`.
//!
//! The tonal side-information layer between the detector and the bit writer: it
//! turns the per band wave pools into the four per stage mode choices the frame
//! carries, picks the cheapest mode per stage for each channel, and serialises
//! the result.  Every mode cost is measured over exactly the field list the
//! writer emits, so the cost a record claims is the number of bits
//! `write_tone_modes` spends on it, which the writer asserts.
//!
//! Reference:
//! `ATRAC3plus_R179_Metadata_M1/R179_final_audit/candidate/native_tone_modes.py`.

use crate::atrac3plus::encoder::dsp::tone::{allocation, pipeline, residual};
use crate::atrac3plus::encoder::error::{self, EncoderError, EncoderResult};
use crate::atrac3plus::encoder::seed::ToneBudget;
use crate::atrac3plus::encoder::writer::bits::write_bits;
use crate::atrac3plus::encoder::writer::final_guard::flag_cost;
use crate::atrac3plus::encoder::writer::tone_prefix::write_tone_prefix;
use crate::atrac3plus::tone::{self, BandRecord, Wave, EMPTY_RAW};

/// `INVALID`: the penalty a mode pays for every band it cannot encode (`:10`).
///
/// Exposed so the transcript test can answer its `CONST` rows from the port's
/// own constant rather than restating the number.
pub const INVALID: i64 = 16_384;
/// Band extent `from_detector` accepts (`:112`).
pub const DETECTOR_BANDS: i64 = 16;

/// One emitted bit field, `(value, width)` (`_v`, `_d`, `_fixed`).
pub type Field = (i64, i64);

/// Flag placeholder for the inactive record `from_detector` falls back to (`:103`).
const NO_FLAGS: [&[i64]; 3] = [&[], &[], &[]];
/// Band placeholder for the inactive record `from_detector` falls back to (`:103`).
const NO_CHANNELS: [&[BandRecord]; 2] = [&[], &[]];

/// `_v` (`:12-16`): fetch a code book entry that has to carry a codeword.
fn vlc(book: &[(u32, u32)], index: i64) -> EncoderResult<Field> {
    if !(0..book.len() as i64).contains(&index) {
        return Err(error::value("VLC domain"));
    }
    let (code, width) = book[index as usize];
    if width == 0 {
        return Err(error::value("VLC absent"));
    }
    Ok((i64::from(code), i64::from(width)))
}

/// `_d` (`:18-20`): delta code a value against a power-of-two sized book.
fn delta(book: &[(u32, u32)], value: i64, low: i64, high: i64) -> EncoderResult<Field> {
    if !(low..high).contains(&value) {
        return Err(error::value("delta domain"));
    }
    // `v & (len(book) - 1)`: two's complement masking folds negatives the same
    // way Python's arbitrary precision integers do, including the empty book
    // case where the mask is all ones and the lookup then fails the domain test.
    vlc(book, value & (book.len() as i64 - 1))
}

/// `_fixed` (`:22-24`): an unsigned fixed width field.
fn fixed(value: i64, width: i64) -> EncoderResult<Field> {
    // Python evaluates `1 << width`, which rejects a negative shift outright.
    if width < 0 {
        return Err(error::value("negative shift count"));
    }
    // Once `width >= 63` the bound clears every `i64`, so only the sign is left.
    if value < 0 || (width < 63 && value >= 1i64 << width) {
        return Err(error::value("field domain"));
    }
    Ok((value, width))
}

/// The `sum(w for _, w in fields)` idiom the cost model uses throughout.
fn width_total(fields: &[Field]) -> i64 {
    fields.iter().map(|field| field.1).sum()
}

/// `tone_modes.direction` (`:29-33`): one direction of the frequency chain.
fn direction(frequencies: &[i64], backwards: bool) -> EncoderResult<Vec<Field>> {
    let chain: Vec<i64> = if backwards {
        frequencies.iter().rev().copied().collect()
    } else {
        frequencies.to_vec()
    };
    let mut fields = vec![fixed(chain[0], 10)?];
    for pair in chain.windows(2) {
        let (previous, current) = (pair[0], pair[1]);
        let width = i64::from(
            tone::bit_length_i64(if backwards { previous } else { 1023 - previous }).max(1),
        );
        fields.push(fixed(
            if backwards {
                current
            } else {
                current - 1024 + (1i64 << width)
            },
            width,
        )?);
    }
    Ok(fields)
}

/// `_direct_freq` (`:26-35`): the stage 2 mode 0 frequency chain and its flag.
pub fn direct_freq(waves: &[Wave]) -> EncoderResult<(Vec<Field>, i64)> {
    let frequencies: Vec<i64> = waves.iter().map(|wave| wave.freq).collect();
    if frequencies.is_empty() {
        return Ok((Vec::new(), 0));
    }
    if frequencies.len() == 1 {
        return Ok((vec![fixed(frequencies[0], 10)?], 0));
    }
    let forward = direction(&frequencies, false)?;
    let backward = direction(&frequencies, true)?;
    let flag = i64::from(width_total(&forward) > width_total(&backward));
    let mut fields = vec![(flag, 1)];
    fields.extend(if flag != 0 { backward } else { forward });
    Ok((fields, flag))
}

/// `lw[k][0] if k >= 0 else default`: the matched or default amplitude.
fn matched_amplitude(pool: &[Wave], matched: i64, default: i64) -> EncoderResult<i64> {
    if matched < 0 {
        return Ok(default);
    }
    let index = usize::try_from(matched).unwrap_or(usize::MAX);
    pool.get(index)
        .map(|wave| wave.amp)
        .ok_or_else(error::list_index)
}

/// `band_fields` (`:37-61`): the fields one band costs under one stage mode.
///
/// A mode that cannot represent the band raises, which is how the caller's cost
/// model marks an option unusable rather than a local failure.
pub fn band_fields(
    stage: i64,
    mode: i64,
    row: &BandRecord,
    left: &BandRecord,
) -> EncoderResult<Vec<Field>> {
    let waves = &row.waves;
    let pool = &left.waves;
    let count = waves.len() as i64;
    match stage {
        0 => {
            if mode != 0 {
                if row.envelope != left.envelope {
                    return Err(error::value("envelope copy"));
                }
                return Ok(Vec::new());
            }
            let (start_flag, end_flag, start, stop) = row.envelope;
            let mut fields = vec![(start_flag, 1)];
            if start_flag != 0 {
                fields.push(fixed(start, 5)?);
            }
            fields.push((end_flag, 1));
            if end_flag != 0 {
                fields.push(fixed(stop, 5)?);
            }
            Ok(fields)
        }
        1 => {
            if mode == 0 {
                return Ok(vec![fixed(count, 4)?]);
            }
            if mode == 1 {
                return Ok(vec![vlc(&tone::count_books()[0], count)?]);
            }
            if mode == 2 {
                return Ok(vec![delta(
                    &tone::count_books()[1],
                    count - pool.len() as i64,
                    -4,
                    4,
                )?]);
            }
            if count != pool.len() as i64 {
                return Err(error::value("count copy"));
            }
            Ok(Vec::new())
        }
        2 => {
            if mode == 0 {
                return direct_freq(waves).map(|(fields, _)| fields);
            }
            let book = &tone::freq_amp_books()[0];
            waves
                .iter()
                .enumerate()
                .map(|(index, wave)| {
                    let reference = if pool.is_empty() {
                        0
                    } else {
                        pool[usize::min(index, pool.len() - 1)].freq
                    };
                    delta(book, wave.freq - reference, -128, 128)
                })
                .collect()
        }
        3 => {
            if mode == 0 {
                return waves.iter().map(|wave| fixed(wave.amp, 6)).collect();
            }
            if mode == 1 {
                let book = &tone::freq_amp_books()[2];
                return waves.iter().map(|wave| vlc(book, wave.amp - 20)).collect();
            }
            let pool_frequencies: Vec<i64> = pool.iter().map(|wave| wave.freq).collect();
            let frequencies: Vec<i64> = waves.iter().map(|wave| wave.freq).collect();
            let book = &tone::extra_books()[0];
            let mut fields = Vec::new();
            let matched = tone::match_tones(&pool_frequencies, &frequencies);
            for (wave, index) in waves.iter().zip(matched) {
                if mode == 2 {
                    let reference = matched_amplitude(pool, index, 34)?;
                    fields.push(delta(book, wave.amp - reference, -16, 16)?);
                } else if wave.amp != matched_amplitude(pool, index, 32)? {
                    return Err(error::value("level copy"));
                }
            }
            Ok(fields)
        }
        other => Err(error::value_owned(other.to_string())),
    }
}

/// `if ch and share[b]`: shared band flag lookup, `IndexError` faithful.
fn is_shared(share: &[i64], band: usize) -> EncoderResult<bool> {
    Ok(*share.get(band).ok_or_else(error::list_index)? != 0)
}

/// `[0, 0] + list(f[:bands])`: a flag list in `flag_cost` layout.
///
/// Both `:67` (the per-flag bit payloads) and `:68` (the header cost) fold the
/// same three flag lists through `flag_cost()`, so the projection is shared.
pub fn flag_record(flags: &[i64], bands: i64) -> Vec<i64> {
    let mut record = vec![0, 0];
    record.extend_from_slice(&flags[..usize::min(flags.len(), bands as usize)]);
    record
}

/// `tone_modes()` (`:63-92`): the semantic record `write_tone_modes` accepts.
///
/// The frozen inactive literal (`:64`) carries neither an `amp_mode` nor a
/// `directions` key and the writer never reads either, so both stay zeroed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToneModesRecord {
    /// `active`: zero spends one bit, one writes the full header and payload.
    pub active: i64,
    /// `amp_mode`: the reference only validates mode 1.
    pub amp_mode: i64,
    /// `bands`: band extent the header carries.
    pub bands: i64,
    /// `flags`: the three flag records in `flag_cost` word layout.
    pub flags: Vec<Vec<i64>>,
    /// `modes`: the chosen mode per stage, per channel.
    pub modes: Vec<Vec<i64>>,
    /// `candidates`: every mode cost the search compared.
    pub candidates: Vec<Vec<Vec<i64>>>,
    /// `directions`: the stage 2 mode 0 chain flag, per channel and band.
    pub directions: Vec<Vec<i64>>,
    /// `fields`: the payload fields in write order.
    pub fields: Vec<Field>,
    /// `cost`: header plus payload width, in bits.
    pub cost: i64,
}

impl ToneModesRecord {
    /// The inactive literal: one bit, no header, no payload.
    pub fn inactive() -> Self {
        ToneModesRecord {
            active: 0,
            amp_mode: 0,
            bands: 0,
            flags: Vec::new(),
            modes: Vec::new(),
            candidates: Vec::new(),
            directions: Vec::new(),
            fields: Vec::new(),
            cost: 1,
        }
    }
}

// The record doubles as the budget layer's tone contribution: `initial_budget`
// reads exactly `record['active']` and `record['cost']`
// (native_seed_budget.py:27-29), which is the whole `ToneBudget` view.
impl ToneBudget for ToneModesRecord {
    // `record['active']`.
    fn active(&self) -> i64 {
        self.active
    }

    // `record['cost']`.
    fn cost(&self) -> i64 {
        self.cost
    }
}

/// `tone_modes` (`:63-92`): choose the per stage modes and build the record.
///
/// `flags` is the detector's `(share, swap, invert)` triple and `channels` the
/// per channel band records.  The frozen body only reads `share`; `swap` and
/// `invert` ride along in the triple, so the arity of the array carries the
/// unpacking the reference performs.
#[allow(clippy::needless_range_loop)]
pub fn tone_modes(
    active: i64,
    amp_mode: i64,
    bands: i64,
    flags: [&[i64]; 3],
    channels: [&[BandRecord]; 2],
    compressed: bool,
) -> EncoderResult<ToneModesRecord> {
    if active == 0 {
        return Ok(ToneModesRecord::inactive());
    }
    if amp_mode != 1 {
        return Err(error::unported("tone amp mode 0 not dynamically validated"));
    }
    if !(1..=16).contains(&bands) {
        return Err(error::value("tone bands"));
    }
    let share = flags[0];
    // The reference calls `flag_cost` once per flag for the words and again for
    // the width; the call is pure, so one pass fills both projections.
    let mut flag_records = Vec::with_capacity(flags.len());
    let mut header = 2 + i64::from(tone::band_book()[bands as usize - 1].1);
    for record in flags {
        let (words, bits) = flag_cost(&flag_record(record, bands), bands);
        flag_records.push(words);
        header += bits;
    }
    let count = bands as usize;
    let mut fields: Vec<Field> = Vec::new();
    let mut modes: Vec<Vec<i64>> = Vec::new();
    let mut candidates: Vec<Vec<Vec<i64>>> = Vec::new();
    let mut directions: Vec<Vec<i64>> = Vec::new();
    for channel in 0..channels.len() {
        let limits: [i64; 4] = if channel == 0 {
            [1, 2, 1, 2]
        } else {
            [2, 4, 2, 4]
        };
        let mut chosen: Vec<i64> = Vec::new();
        let mut candidate: Vec<Vec<i64>> = Vec::new();
        let mut payload: Vec<Field> = Vec::new();
        let mut chain_flags = vec![0i64; count];
        for (stage, limit) in limits.iter().enumerate() {
            let stage = stage as i64;
            let mut options: Vec<Vec<Field>> = Vec::new();
            let mut costs: Vec<i64> = Vec::new();
            for mode in 0..*limit {
                let mut option: Vec<Field> = Vec::new();
                let mut cost = 0i64;
                for band in 0..count {
                    if channel == 1 && is_shared(share, band)? {
                        continue;
                    }
                    let row = channels[channel].get(band).ok_or_else(error::list_index)?;
                    let left = channels[0].get(band).ok_or_else(error::list_index)?;
                    match band_fields(stage, mode, row, left) {
                        Ok(record) => {
                            cost += width_total(&record);
                            option.extend(record);
                        }
                        Err(err) => {
                            // `except ValueError` only: an `IndexError` from a
                            // band list and a `NotImplementedError` escape.
                            if !matches!(err, EncoderError::Value(_) | EncoderError::ValueOwned(_))
                            {
                                return Err(err);
                            }
                            cost += INVALID;
                        }
                    }
                }
                costs.push(cost);
                options.push(option);
            }
            // `min(range(limit), key=costs.__getitem__)` keeps the first minimum;
            // the uncompressed literal always takes mode 0.
            let mut selected = 0usize;
            if compressed {
                for index in 1..costs.len() {
                    if costs[index] < costs[selected] {
                        selected = index;
                    }
                }
            }
            if costs[selected] >= INVALID {
                return Err(error::value("no valid tone mode"));
            }
            chosen.push(selected as i64);
            candidate.push(costs);
            let width = if stage == 0 || stage == 2 {
                i64::from(channel == 1)
            } else {
                channel as i64 + 1
            };
            if width != 0 {
                payload.push((selected as i64, width));
            }
            payload.extend(std::mem::take(&mut options[selected]));
        }
        for band in 0..count {
            if channel == 1 && is_shared(share, band)? {
                continue;
            }
            let row = channels[channel].get(band).ok_or_else(error::list_index)?;
            if chosen[2] == 0 {
                chain_flags[band] = direct_freq(&row.waves)?.1;
            }
            for wave in &row.waves {
                payload.push(fixed(wave.phase, 5)?);
            }
        }
        fields.extend(payload);
        modes.push(chosen);
        candidates.push(candidate);
        directions.push(chain_flags);
    }
    let cost = header + width_total(&fields);
    Ok(ToneModesRecord {
        active: 1,
        amp_mode,
        bands,
        flags: flag_records,
        modes,
        candidates,
        directions,
        fields,
        cost,
    })
}

/// `write_tone_modes` (`:94-100`): serialise a record and assert its cost.
pub fn write_tone_modes(
    buffer: &mut [u8],
    position: usize,
    record: &ToneModesRecord,
) -> EncoderResult<usize> {
    if record.active == 0 {
        return write_bits(buffer, position, 0, 1);
    }
    let mut cursor = write_tone_prefix(
        buffer,
        position,
        1,
        record.amp_mode,
        record.bands,
        &record.flags,
    )?;
    for &(value, width) in &record.fields {
        cursor = write_bits(buffer, cursor, value, width)?;
    }
    if cursor as i64 - position as i64 != record.cost {
        return Err(error::assertion_owned("tone cost mismatch".to_owned()));
    }
    Ok(cursor)
}

/// `result['records'].get((channel, band), ())`: the band waves, or nothing.
fn detected(
    records: &[allocation::Allocation],
    channel: usize,
    band: usize,
) -> Vec<crate::atrac3plus::tone::Wave> {
    pipeline::record_slot(records, channel, band)
        .map(|slot| residual::waves_from_records(&slot.tones))
        .unwrap_or_default()
}

/// `from_detector` (`:102-119`): adapt a detector result to a writer record.
pub fn from_detector(
    result: Option<&pipeline::ToneAnalysis>,
    bands: i64,
    amp_mode: Option<i64>,
    compressed: bool,
) -> EncoderResult<ToneModesRecord> {
    let Some(analysis) = result else {
        return tone_modes(0, 0, 0, NO_FLAGS, NO_CHANNELS, compressed);
    };
    if !analysis.enabled || !analysis.records.iter().any(|slot| !slot.tones.is_empty()) {
        return tone_modes(0, 0, 0, NO_FLAGS, NO_CHANNELS, compressed);
    }
    let selected = analysis.amp_mode;
    if let Some(requested) = amp_mode {
        if requested != selected {
            return Err(error::value("tonal amplitude mode contradicts detector"));
        }
    }
    if bands != DETECTOR_BANDS || selected != 1 {
        return Err(error::unported("detector extent/amplitude mode"));
    }
    // `tuple(result['shared'])`.  The pipeline only omits the shared flags on an
    // early reject, which `enabled` already turned into the inactive literal
    // above, so this reproduces the frozen `TypeError` without guarding it.
    let share = analysis
        .shared
        .ok_or_else(|| error::type_error("'NoneType' object is not iterable"))?;
    let extent = bands as usize;
    let mut swap: Vec<i64> = Vec::with_capacity(extent);
    let mut left: Vec<BandRecord> = Vec::with_capacity(extent);
    let mut right: Vec<BandRecord> = Vec::with_capacity(extent);
    for band in 0..extent {
        let mut left_waves = detected(&analysis.records, 0, band);
        let mut right_waves = detected(&analysis.records, 1, band);
        let flag = i64::from(left_waves.is_empty() && !right_waves.is_empty());
        swap.push(flag);
        if flag != 0 {
            std::mem::swap(&mut left_waves, &mut right_waves);
        }
        if *share.get(band).ok_or_else(error::list_index)? != 0 {
            right_waves = Vec::new();
        }
        left.push(BandRecord {
            envelope: EMPTY_RAW,
            waves: left_waves,
        });
        right.push(BandRecord {
            envelope: EMPTY_RAW,
            waves: right_waves,
        });
    }
    tone_modes(
        1,
        selected,
        bands,
        [&share[..], &swap[..], &analysis.invert[..]],
        [&left[..], &right[..]],
        compressed,
    )
}
