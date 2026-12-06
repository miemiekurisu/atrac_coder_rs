//! Bit allocation backend, 1:1 with the frozen R179 `backend.py`.
//!
//! Reference:
//! `ATRAC3plus_R179_Metadata_M1/R179_final_audit/candidate/backend.py` together
//! with the `Controls` factory of `encoder_candidate.py`.  Everything the
//! reference computes is handed to the already ported native leaves: the
//! budget seed ([`crate::atrac3plus::encoder::seed`]), the iterative threshold
//! ladder and connected greedy reducer
//! ([`crate::atrac3plus::encoder::alloc`]), the post-greedy quantizer and
//! scalefactor buyer ([`crate::atrac3plus::encoder::post`]) and the side
//! information writer ([`crate::atrac3plus::encoder::writer`]).
//!
//! No allocation policy, cost table or bit layout is re-derived here: the only
//! arithmetic in this module is the literal expression of the reference body.

use crate::atrac3plus::bits::CoreError;
use crate::atrac3plus::encoder::alloc::{
    connected_budget, initialize_iterative, u32_at, wordlength_cost, ConnectedBudget,
    ConnectedInput, InitializeInput, Iterative,
};
use crate::atrac3plus::encoder::dsp::gain_modes::arrays;
use crate::atrac3plus::encoder::dsp::gain_pre_sync_peak::{Records, StereoRecords};
use crate::atrac3plus::encoder::dsp::geometry::group_table;
use crate::atrac3plus::encoder::error::{
    key_owned, list_index, tuple_index, type_error, unported, value, EncoderError, EncoderResult,
};
use crate::atrac3plus::encoder::post::{finish_post_budget, PostConnectedInput, PostConnection};
use crate::atrac3plus::encoder::seed::{
    frame_capacity_default, geometry_table, initial_budget, BudgetInputs, InitialBudget, SeedFrame,
    ToneBudget,
};
use crate::atrac3plus::encoder::sequence::{slice_assign, subscript};
use crate::atrac3plus::encoder::stream::rate_mode;
use crate::atrac3plus::encoder::tables::{blob, COST_INDEX_BIN};
use crate::atrac3plus::encoder::writer::bits::{at, head, s16, tuple_index_error};
use crate::atrac3plus::encoder::writer::{
    connect_wl_records, finish_guard, flag_cost, initialize_extra_noise, write_full_frame,
    ChannelState, FrameEnds, FrameState, FrameTail, PrefixParams, ToneInput, ToneModesRecord,
};
use crate::atrac3plus::gain::gain_exponent;
use crate::atrac3plus::stream::frame_bytes_for_rate;

/// Spectrum cells of a full-band frame; the reference pads every normalized
/// row to this width (`backend.py:32`).
const SPECTRUM_CELLS: usize = 2048;

/// Side information words stored per channel (`backend.py:52-54`).
const STORED_WORDS: usize = 32;

/// Words packed by `struct.unpack('<30I', cost_index.bin)` (`backend.py:31`).
const COST_WORDS: usize = 30;

/// `backend.py:36` hands `initialize_iterative` the literal `rate=44100`
/// whatever the frame rate is: the threshold ladder is seeded from the 44.1 kHz
/// normalization geometry only.
const RATE_LITERAL: i64 = 44_100;

/// `Controls` (`backend.py:19-24`): the frozen side-information control set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Controls {
    /// `groups`: scale factor group count.
    pub groups: usize,
    /// `wl_compressed`: differential wordlength syntax, as an int control.
    pub wl_compressed: i64,
    /// `sf_compressed`: compressed scale factor syntax, as an int control.
    pub sf_compressed: i64,
    /// `reserve`: bits the greedy scheduler keeps unused.
    pub reserve: i64,
    /// `extended`: CT family selector.
    pub extended: i64,
    /// `noise`: the `(active, exponent, index)` extra-noise record.
    pub noise: (i64, i64, i64),
    /// `stereo_flags`: one flag record per stereo unit.
    pub stereo_flags: Vec<Vec<i64>>,
    /// `channel_flags`: one flag record per channel.
    pub channel_flags: Vec<Vec<i64>>,
    /// `linked`: per-unit stereo linking flags.
    pub linked: Vec<i64>,
    /// `side_flags`: per-unit joint-stereo flags.
    pub side_flags: Vec<i64>,
    /// `band_link`: per-band stereo link flags.
    pub band_link: Vec<i64>,
    /// `frame_start`, default `0`.
    pub frame_start: i64,
    /// `unit_type`, default `1`.
    pub unit_type: i64,
    /// `empty`, default `0`.
    pub empty: i64,
}

impl Default for Controls {
    fn default() -> Self {
        Self {
            groups: 0,
            wl_compressed: 0,
            sf_compressed: 0,
            reserve: 0,
            extended: 0,
            noise: (0, 0, 0),
            stereo_flags: Vec::new(),
            channel_flags: Vec::new(),
            linked: Vec::new(),
            side_flags: Vec::new(),
            band_link: Vec::new(),
            frame_start: 0,
            unit_type: 1,
            empty: 0,
        }
    }
}

/// Forward a decoder-side domain error into the encoder error surface.
///
/// `native_gain.gain_exponent` raises `ValueError('invalid native gain
/// record')`, the same verbatim message the encoder error surface uses.
fn forward(error: CoreError) -> EncoderError {
    match error {
        CoreError::Domain(message) | CoreError::Unmodelled(message) => EncoderError::Value(message),
        CoreError::Rejected(_, _, message) => EncoderError::Value(message),
        CoreError::TooLarge => {
            value("aligned PCM byte count within uint32 arithmetic range required")
        }
    }
}

/// `encoder_candidate.py:23` `rec(a, n)`: `flag_cost([0, 0] + list(a), n)[0]`.
fn flag_record(cells: &[i64], bands: i64) -> Vec<i64> {
    let mut row = vec![0, 0];
    row.extend_from_slice(cells);
    flag_cost(&row, bands).0
}

/// `encoder_candidate.py:15-25` `controls`.
pub fn controls(o: &SeedFrame, rate: u32) -> EncoderResult<Controls> {
    // mode = RATE_CONFIG[rate]
    let mode = rate_mode(rate).ok_or_else(|| key_owned(i64::from(rate)))?;
    let s = &o.frame.spectral;
    let z = &o.seed;
    let w = &z.wordlengths;
    // ab, su, sb from the seed wordlength tuple (encoder_candidate.py:22)
    let active_bands = w.bands as i64;
    let side_bands = w.side_bands as i64;
    let codec = o.frame.mdct.gain.codec_controls;
    let flags = o.frame.mdct.gain.front.front.flags;
    // groups = GROUP[s['units']] + 1
    let groups = usize::from(subscript(group_table(), s.record.units as i64)?) + 1;
    Ok(Controls {
        groups,
        // int(mode < 27 and not o['flags'])
        wl_compressed: i64::from(mode < 27 && flags == 0),
        // int(mode < 27)
        sf_compressed: i64::from(mode < 27),
        reserve: codec.reserve,
        extended: codec.extended_ct,
        noise: initialize_extra_noise(),
        stereo_flags: vec![
            flag_record(&z.sharing.band, active_bands),
            flag_record(&s.record.swap, active_bands),
        ],
        channel_flags: o
            .frame
            .mdct
            .mdct_window_flags
            .iter()
            .map(|row| flag_record(row, side_bands))
            .collect(),
        linked: w.sharing.clone(),
        side_flags: w.extra.clone(),
        band_link: s.record.swap.clone(),
        ..Controls::default()
    })
}
/// `list(a) + [0]*(width-len(a))`: the reference zero fill never truncates, so
/// a row longer than `width` is kept whole (`backend.py:30,54`).
fn zero_pad(row: &[i64], width: usize) -> Vec<i64> {
    let mut padded = row.to_vec();
    padded.resize(padded.len().max(width), 0);
    padded
}

/// `list(a[:keep]) + [0.0]*(cells-keep)` (`backend.py:32`).
fn clip_row(row: &[f32], keep: usize, cells: usize) -> Vec<f32> {
    let mut clipped: Vec<f32> = row.iter().copied().take(keep).collect();
    clipped.append(&mut vec![0.0f32; cells.saturating_sub(keep)]);
    clipped
}

/// Python indexes a two element sequence positionally; a missing row is the
/// same `IndexError('list index out of range')` the reference reports.
fn two<T: Clone>(rows: &[T]) -> EncoderResult<[T; 2]> {
    Ok([
        rows.first().cloned().ok_or_else(list_index)?,
        rows.get(1).cloned().ok_or_else(list_index)?,
    ])
}

/// The stereo pair of gain states, indexed the way Python indexes its tuple
/// (`backend.py:34`).
fn pair_rows(states: &StereoRecords) -> [&Records; 2] {
    [&states.0, &states.1]
}

/// Python hands binary32 spectral rows to the native leaves, which read them as
/// doubles; binary64 widening is exact (`backend.py:36,38,39`).
fn widen(rows: &[Vec<f32>; 2]) -> [Vec<f64>; 2] {
    [
        rows[0].iter().map(|v| f64::from(*v)).collect(),
        rows[1].iter().map(|v| f64::from(*v)).collect(),
    ]
}

/// `sf` reaches the greedy scheduler as doubles (`backend.py:38`).
#[allow(clippy::cast_precision_loss)]
fn widen_int(rows: &[Vec<i64>; 2]) -> [Vec<f64>; 2] {
    [
        rows[0].iter().map(|v| *v as f64).collect(),
        rows[1].iter().map(|v| *v as f64).collect(),
    ]
}

/// `a[8:8+a[0]]` for every band cell of one channel gain state (`backend.py:34`).
/// `gain_modes::arrays` yields exactly that window; a level outside `i32`
/// cannot be inside the `0..16` domain `gain_exponent` validates, so the
/// reference own rejection stays in charge.
fn gain_levels(states: &Records) -> Vec<Vec<i32>> {
    arrays(states)
        .0
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|level| i32::try_from(level).unwrap_or(i32::MAX))
                .collect()
        })
        .collect()
}

/// `backend.py:31`: `struct.unpack('<30I', cost_index.bin)` split into the
/// zero-unit cost and index tables, with word zero forced to zero.
fn cost_tables() -> (Vec<i64>, Vec<i64>) {
    let raw = blob(COST_INDEX_BIN);
    let words: Vec<i64> = (0..COST_WORDS)
        .map(|word| i64::from(u32_at(raw, word)))
        .collect();
    let mut cost = words[..15].to_vec();
    let mut index = words[15..].to_vec();
    cost[0] = 0;
    index[0] = 0;
    (cost, index)
}

/// `backend.py:26-68` return record: the frame plus every intermediate the
/// reference hands back to its caller.
#[derive(Clone, Debug)]
pub struct BackendReport {
    /// `frame`: the serialized frame bytes.
    pub frame: Vec<u8>,
    /// `ends`: the writer cursor boundaries.
    pub ends: FrameEnds,
    /// `budget`: the `initial_budget` result.
    pub budget: InitialBudget,
    /// `iterative`: the `initialize_iterative` result.
    pub iterative: Iterative,
    /// `chain`: the `connected_budget` result.
    pub chain: ConnectedBudget,
    /// `whole`: the `finish_post_budget` result.
    pub whole: PostConnection,
    /// `state`: the post-guard side information state.
    pub state: FrameState,
    /// `guard_failure`: the `finish_guard` error code pair, when any.
    pub guard_failure: Option<(i64, i64)>,
}
/// `backend.py:26-68`: the whole allocation and side information pipeline.
#[allow(clippy::cast_possible_wrap)]
#[allow(clippy::too_many_lines)]
pub fn backend(
    o: &SeedFrame,
    tone: &ToneModesRecord,
    ctrl: &Controls,
    rate: u32,
) -> EncoderResult<BackendReport> {
    // backend.py:27
    if ctrl.extended != 0 {
        return Err(unported("R84 weighted direct-CT high-rate only"));
    }
    // backend.py:28
    let s = &o.frame.spectral;
    let sc = &o.seed.score;
    let sh = &o.seed.sharing;
    let w = &o.seed.wordlengths;
    let units = s.record.units;
    let mode = rate_mode(rate).ok_or_else(|| key_owned(i64::from(rate)))?;
    let size = frame_bytes_for_rate(rate).ok_or_else(|| key_owned(i64::from(rate)))?;
    let budget = frame_capacity_default(size as i64)?;
    // seed tuple widths, hoisted once because Python ints carry no width
    let active = w.active as i64;
    let bands = w.bands as i64;
    let side_units = w.side_units as i64;
    let side_bands = w.side_bands as i64;
    // backend.py:30
    let wl: [Vec<i64>; 2] = [
        zero_pad(&w.wordlengths[0], w.side_units),
        zero_pad(&w.wordlengths[1], w.side_units),
    ];
    // backend.py:31
    let geo = geometry_table();
    let (cost, index) = cost_tables();
    // backend.py:32  (`sh[1]` may carry extra rows; the two leaves are rows 0, 1)
    let sf = two(&sh.scale_factors)?;
    let keep = *geo.get(units).ok_or_else(list_index)?;
    let shared: Vec<f32> = sh
        .spectrum
        .iter()
        .map(|word| f32::from_bits(*word))
        .collect();
    let norm: [Vec<f32>; 2] = [
        clip_row(
            s.record.normalized.first().ok_or_else(list_index)?,
            keep,
            SPECTRUM_CELLS,
        ),
        clip_row(&shared, keep, SPECTRUM_CELLS),
    ];
    // backend.py:33
    let specwords: [Vec<u32>; 2] = [
        norm[0].iter().map(|value| value.to_bits()).collect(),
        norm[1].iter().map(|value| value.to_bits()).collect(),
    ];
    // backend.py:36,38,39  (widening prepared ahead of the borrowed inputs)
    let norm_wide = widen(&norm);
    let multipliers = widen(&s.record.multipliers);
    let metrics = widen(&s.metric_average);
    let sf_wide = widen_int(&sf);
    // backend.py:34
    let previous = pair_rows(&o.frame.mdct.gain.gain_previous);
    let current = pair_rows(&o.frame.mdct.gain.gain_records);
    let mut gain_exponents: [Vec<i64>; 2] = [Vec::new(), Vec::new()];
    for channel in 0..2 {
        let earlier = gain_levels(previous[channel]);
        let now = gain_levels(current[channel]);
        for (before, after) in earlier.iter().zip(&now) {
            gain_exponents[channel].push(i64::from(gain_exponent(before, after).map_err(forward)?));
        }
    }
    // backend.py:35
    let gain_states = [
        o.frame.mdct.gain.gain_records.0.clone(),
        o.frame.mdct.gain.gain_records.1.clone(),
    ];
    let mut seed = BudgetInputs::new(
        &wl,
        [sf[0].as_slice(), sf[1].as_slice()],
        active,
        ctrl.groups,
        bands,
        side_units,
        side_bands,
        ctrl.extended,
        ctrl.sf_compressed != 0,
        &ctrl.stereo_flags,
        &ctrl.channel_flags,
        &gain_states,
        &o.frame.mdct.gain.gain_headers,
        tone.active(),
    );
    // `tone_cost` / `noise_active` stay unset in the reference, which passes the
    // records themselves.
    seed.tone_record = Some(tone as &dyn ToneBudget);
    seed.noise_record = Some(ctrl.noise);
    let bb = initial_budget(&seed)?;
    // backend.py:36
    let flags = o.frame.mdct.gain.front.front.flags;
    let floors = [at(&sc.floors, 0)?, at(&sc.floors, 1)?];
    let it = initialize_iterative(&InitializeInput {
        mode: i64::from(mode),
        rate: RATE_LITERAL,
        units,
        seed_wl: &wl,
        seed_sf: &s.score_history_sf,
        score: &sc.scores,
        mask: &wl,
        limits: sc.limits,
        floors: &floors,
        spectrum: &norm_wide,
        multipliers: &multipliers,
        families: &sc.families,
        geometry: &geo,
        budget,
        base: bb.base,
        direct: false,
        history_flag: flags != 0,
    })?;
    // backend.py:37
    let final_wl = it.final_iteration().ok_or_else(list_index)?.wl.clone();
    let side = wordlength_cost(
        head(&final_wl[0], side_units),
        head(&final_wl[1], side_units),
        ctrl.wl_compressed != 0,
    )?;
    let newbase = s16(bb.base - bb.costs[1] + side);
    // backend.py:38
    let chain = connected_budget(&ConnectedInput {
        wl: &final_wl,
        th: &it.thresholds,
        mul: &multipliers,
        fam: &sc.families,
        spectrum_words: &specwords,
        base: newbase,
        budget,
        limit: it.limit,
        begin: it.begin,
        units,
        geometry: &geo,
        linked: &ctrl.linked,
        cost_table: &cost,
        index_table: &index,
        side_flags: &ctrl.side_flags,
        sf: &sf_wide,
        metrics: &metrics,
        direct: false,
        limits: &it.limits,
        reserve: ctrl.reserve,
        side_units: w.side_units,
        side_enabled: ctrl.wl_compressed != 0,
        history_flag: flags != 0,
    })?;
    // backend.py:39
    let whole = finish_post_budget(
        &chain,
        &PostConnectedInput {
            metrics: &metrics,
            multipliers: &multipliers,
            families: &sc.families,
            geometry: &geo,
            units,
            active_units: w.active,
            mode: i64::from(mode),
            band_count: bands,
            band_link: &ctrl.band_link,
            raw: &norm_wide,
            sf: &sf,
            linked: &ctrl.linked,
            gain_exponents: &gain_exponents,
            sf_groups: ctrl.groups,
            compressed: ctrl.sf_compressed,
            old_sf_cost: bb.costs[2],
            base_before_greedy: newbase,
            side_before_greedy: side,
            budget,
            limit: it.limit,
            begin: it.begin,
            cost_table: &cost,
            index_table: &index,
            history_flag: flags,
        },
    )?;
    // backend.py:40-47
    let mut built = [ChannelState::default(), ChannelState::default()];
    for channel in 0..2 {
        let mut coeff = vec![0i64; SPECTRUM_CELLS];
        for (unit, values) in &whole.coeff[channel] {
            let start = *geo.get(*unit).ok_or_else(list_index)?;
            let stop = *geo.get(unit + 1).ok_or_else(list_index)?;
            slice_assign(&mut coeff, (start, stop), values.iter().copied());
        }
        let mut ids: Vec<i64> = chain.greedy.indices[channel].clone();
        if let Some(second) = &whole.second {
            // backend.py:44-45  rebuild the stored DWORDs from the zero pass cache
            let cache = &second.second.cache[channel];
            let words: Vec<i64> = (0..ids.len())
                .map(|position| -> EncoderResult<i64> {
                    let low = subscript(cache, i64::try_from(position * 2).unwrap_or(i64::MAX))?;
                    let high =
                        subscript(cache, i64::try_from(position * 2 + 1).unwrap_or(i64::MAX))?;
                    Ok((low & 0xFFFF) | ((high & 0xFFFF) << 16))
                })
                .collect::<Result<Vec<i64>, EncoderError>>()?;
            ids = words;
        }
        built[channel] = ChannelState {
            wl: whole.wl[channel].clone(),
            sf: whole.commit.sf[channel].clone(),
            indices: ids,
            coeff,
            index_record: [0, 0, 0],
            wl_record: [0; 5],
            sf_record: [0; 4],
            band_flags: flag_cost(
                ctrl.channel_flags.get(channel).ok_or_else(tuple_index)?,
                side_bands,
            )
            .0,
            error: None,
        };
    }
    // backend.py:48
    let mut state = FrameState {
        side_units,
        side_bands,
        active_units: active,
        active_bands: bands,
        empty: ctrl.empty,
        index_extended: ctrl.extended,
        channels: built,
        stereo_flags: ctrl
            .stereo_flags
            .iter()
            .map(|record| flag_cost(record, bands).0)
            .collect(),
        budget_fields: Vec::new(),
    };
    // backend.py:52-54  pad in place, never truncate
    for channel in state.channels.iter_mut() {
        for row in [&mut channel.wl, &mut channel.sf, &mut channel.indices] {
            row.resize(row.len().max(STORED_WORDS), 0);
        }
    }
    // backend.py:55  mutates the state; the returned record pair is discarded
    connect_wl_records(&mut state, ctrl.wl_compressed != 0)?;
    // backend.py:56-61
    if let Some(modes) = &whole.commit.modes {
        for (channel, record) in modes.iter().enumerate() {
            let selected = record.int(0).ok_or_else(tuple_index_error)?;
            state.channels[channel].sf_record[0] = selected;
            if channel == 0 && selected == 1 {
                let triple = record
                    .triple(3)
                    .ok_or_else(|| type_error("cannot unpack non-iterable int object"))?;
                state.channels[channel].sf_record[1] = triple.0;
                state.channels[channel].sf_record[2] = triple.1;
                state.channels[channel].sf_record[3] =
                    record.int(2).ok_or_else(tuple_index_error)?;
            }
        }
    }
    // backend.py:62
    let mut fields: Vec<i64> = bb.costs.iter().copied().chain([0, 0, 0]).collect();
    fields[1] = chain.greedy.side_bits;
    fields[2] = whole.commit.cost;
    fields[9] = whole.commit.base;
    fields[11] = whole.used;
    state.budget_fields = fields;
    // backend.py:63
    let (state, guard_failure) = finish_guard(&state)?;
    // backend.py:64
    let tail = FrameTail {
        frame_start: ctrl.frame_start,
        unit_type: ctrl.unit_type,
        channel_flags: state
            .channels
            .iter()
            .map(|channel| channel.band_flags.clone())
            .collect(),
        side_bands: state.side_bands,
        gain: bb.gain.iter().map(|entry| entry.record.clone()).collect(),
        tone: ToneInput::Record(tone.clone()),
        noise: ctrl.noise,
    };
    // backend.py:65-67  recovery resets the WL mode to zero, so serialization
    // keeps the selected mode only while the guard stayed silent.
    let params = PrefixParams {
        wl_compressed: ctrl.wl_compressed != 0 && guard_failure.is_none(),
        sf_compressed: ctrl.sf_compressed != 0,
        sf_groups: ctrl.groups,
        families: sc.families,
        band: whole.post.band.map(|row| row.to_vec()),
    };
    let (frame, ends) = write_full_frame(size, &state, &tail, &params)?;
    Ok(BackendReport {
        frame,
        ends,
        budget: bb,
        iterative: it,
        chain,
        whole,
        state,
        guard_failure,
    })
}
