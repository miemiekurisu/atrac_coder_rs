//! Port of `native_seed_budget.py`.
//!
//! The seed-stage side-information budget: the direct-CT cost the frame prefix
//! will carry, the cost of every other syntax field the frame tail writes, the
//! resulting signed 16-bit base budget, and the frame capacity helper the
//! backend sizes its allocation against.
//!
//! Semantics reproduced verbatim:
//!
//! * `CT` and `STEREO` are byte slices of `seed_budget_constants.bin`
//!   (`native_seed_budget.py:11-12`), so `STEREO[active_bands]` keeps Python's
//!   negative-index wrap and its `IndexError` past the 17 entries;
//! * `initial_ct` (`:14-18`) returns early for a zero `active`, validates
//!   `extended` before reading the wordlength rows, clamps `a[:active]` but
//!   indexes `b[j]`/`a[j]` strictly, and pads each type row by `32 - active`
//!   zeros, which *adds* cells when `active` is negative and none past 32;
//! * `initial_budget` (`:20-37`) evaluates its keyword arguments in source
//!   order: direct CT, scale-factor cost, stereo cost (the `STEREO` lookup
//!   before any `flag_cost`), channel flags, gain records, the tone record
//!   consistency checks, then the noise record;
//! * `costs` keeps the reference tuple arity and `base` narrows the sum with
//!   `s16` exactly like the reference `sum`.
//!
//! Reference:
//! `ATRAC3plus_R179_Metadata_M1/R179_final_audit/candidate/native_seed_budget.py`.

use std::sync::OnceLock;

use crate::atrac3plus::encoder::dsp::gain_candidates::Cells;
use crate::atrac3plus::encoder::dsp::{encode_records, GainHeader, GainRecordEntry};
use crate::atrac3plus::encoder::error::{unported_owned, value, EncoderResult};
use crate::atrac3plus::encoder::tables;
use crate::atrac3plus::encoder::writer::bits::{head, index_error, python_slot, s16};
use crate::atrac3plus::encoder::writer::final_guard::flag_cost;
use crate::atrac3plus::encoder::writer::noise::extra_noise_cost;
use crate::atrac3plus::encoder::writer::sf_modes::sf_select;

/// Rows of the `seed_budget_constants.bin` CT family table (`:12`).
const CT_ROWS: usize = 2;
/// Entries of the `seed_budget_constants.bin` stereo band table (`:12`).
const STEREO_ENTRIES: usize = 17;
/// Type cells every CT type row is padded to (`:18`).
const CT_TYPE_CELLS: i64 = 32;
/// Cost added before the per-cell CT costs (`:18`).
const CT_BASE: i64 = 9;
/// Frame start field cost (`native_seed_budget.py:36`).
const FRAME_START_COST: i64 = 6;
/// Default `channel_units` argument of `frame_capacity` (`:39`).
const DEFAULT_CHANNEL_UNITS: i64 = 1;
/// Stereo side information bits each band costs (`:23`).
const STEREO_BAND_BITS: i64 = 8;
/// Fields the reference budget tuple holds (`:36`).
const COST_FIELDS: usize = 9;

/// The `native_tone_modes` record fields `initial_budget` reads (`:27-29`).
///
/// The tone mode record is ported separately; the budget layer only ever sees
/// these two integers, so it stays agnostic of the record behind them.
pub trait ToneBudget {
    /// `record['active']`, tested for truthiness.
    fn active(&self) -> i64;
    /// `record['cost']`, the value `int(tone_cost)` keeps as an integer.
    fn cost(&self) -> i64;
}

/// A standalone [`ToneBudget`] pair for callers without a mode record yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToneFields {
    /// `active`.
    pub active: i64,
    /// `cost`.
    pub cost: i64,
}

impl ToneBudget for ToneFields {
    fn active(&self) -> i64 {
        self.active
    }

    fn cost(&self) -> i64 {
        self.cost
    }
}

/// `CT=T[:2]` (`native_seed_budget.py:12`).
fn ct_table() -> &'static [u8; CT_ROWS] {
    static TABLE: OnceLock<[u8; CT_ROWS]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let raw = tables::blob(tables::SEED_BUDGET_CONSTANTS_BIN);
        [raw[0], raw[1]]
    })
}

/// `STEREO=T[2:19]` (`native_seed_budget.py:12`).
fn stereo_table() -> &'static [u8; STEREO_ENTRIES] {
    static TABLE: OnceLock<[u8; STEREO_ENTRIES]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let raw = tables::blob(tables::SEED_BUDGET_CONSTANTS_BIN);
        let mut table = [0u8; STEREO_ENTRIES];
        table.copy_from_slice(&raw[CT_ROWS..CT_ROWS + STEREO_ENTRIES]);
        table
    })
}

/// One CT type row: `[1 if b[j]>0 else 2 if a[j]>0 else 0 for j in range(active)]`
/// (`native_seed_budget.py:17`).
///
/// `primary` and `secondary` are the reference `a` and `b`. `range(active)` is
/// empty for a negative `active`, and every element is indexed strictly, so a
/// row shorter than `active` raises `IndexError` instead of yielding a type.
fn type_row(primary: &[i64], secondary: &[i64], active: i64) -> EncoderResult<Vec<i64>> {
    let mut row = Vec::new();
    for slot in 0..active {
        let index = python_slot(secondary.len(), slot).ok_or_else(index_error)?;
        row.push(if secondary[index] > 0 {
            1
        } else {
            let index = python_slot(primary.len(), slot).ok_or_else(index_error)?;
            if primary[index] > 0 {
                2
            } else {
                0
            }
        });
    }
    Ok(row)
}

/// `initial_ct` (`native_seed_budget.py:14-18`).
///
/// Returns the direct-CT bit cost together with the padded type rows the frame
/// prefix consumes. `active` is tested for truthiness, `extended` selects the
/// CT family before either row is read, the first row slices `a[:active]`
/// (which clamps) while the second indexes strictly, and the `32 - active`
/// zero pad grows past 32 cells for a negative `active` and vanishes past 32.
pub fn initial_ct(
    wl: &[Vec<i64>; 2],
    active: i64,
    extended: i64,
) -> EncoderResult<(i64, [Vec<i64>; 2])> {
    if active == 0 {
        let empty = vec![0i64; CT_TYPE_CELLS as usize];
        return Ok((0, [empty.clone(), empty]));
    }
    if extended != 0 && extended != 1 {
        return Err(value("CT family"));
    }
    let rows = [
        head(&wl[0], active)
            .iter()
            .map(|value| i64::from(*value > 0))
            .collect(),
        type_row(&wl[0], &wl[1], active)?,
    ];
    let direct = i64::from(ct_table()[extended as usize]);
    let cost = CT_BASE.wrapping_add(rows.iter().flatten().fold(
        0i64,
        |total, value| match *value {
            1 => total.wrapping_add(direct),
            2 => total.wrapping_add(1),
            _ => total,
        },
    ));
    let padding = usize::try_from(CT_TYPE_CELLS.wrapping_sub(active)).unwrap_or(usize::MAX);
    Ok((
        cost,
        rows.map(|mut row| {
            row.resize(row.len().saturating_add(padding), 0);
            row
        }),
    ))
}

/// Keyword arguments `initial_budget` needs before the tone and noise options.
#[derive(Clone)]
pub struct BudgetInputs<'a> {
    /// `wl`: the `(a, b)` wordlength rows.
    pub wl: &'a [Vec<i64>; 2],
    /// `sf`: the per-channel scale factor rows.
    pub sf: [&'a [i64]; 2],
    /// `active`: coded unit count, tested for truthiness by `initial_ct`.
    pub active: i64,
    /// `groups`: scale factor group count.
    pub groups: usize,
    /// `active_bands`: stereo band count, indexes `STEREO`.
    pub active_bands: i64,
    /// `side_units`: coded units the side information cost is derived from.
    pub side_units: i64,
    /// `side_bands`: band count the channel flags are costed with.
    pub side_bands: i64,
    /// `extended`: CT family selector.
    pub extended: i64,
    /// `sf_compressed`: compressed scale factor syntax.
    pub sf_compressed: bool,
    /// `stereo_flags`: one flag record per stereo unit.
    pub stereo_flags: &'a [Vec<i64>],
    /// `channel_flags`: one flag record per channel.
    pub channel_flags: &'a [Vec<i64>],
    /// `gain_states`: per-channel gain candidate state grid.
    pub gain_states: &'a [Vec<Cells>],
    /// `gain_headers`: per-channel gain header records.
    pub gain_headers: &'a [GainHeader],
    /// `tone_active`: tone field activity, tested for truthiness.
    pub tone_active: i64,
    /// `tone_cost`: standalone tone cost, mutually exclusive with a record.
    pub tone_cost: Option<i64>,
    /// `noise_active`: standalone noise activity selector.
    pub noise_active: Option<i64>,
    /// `tone_record`: validated tone mode record.
    pub tone_record: Option<&'a dyn ToneBudget>,
    /// `noise_record`: `(active, exponent, index)` noise record.
    pub noise_record: Option<(i64, i64, i64)>,
}

impl<'a> BudgetInputs<'a> {
    /// Inputs with the four optional keyword arguments left unset.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        wl: &'a [Vec<i64>; 2],
        sf: [&'a [i64]; 2],
        active: i64,
        groups: usize,
        active_bands: i64,
        side_units: i64,
        side_bands: i64,
        extended: i64,
        sf_compressed: bool,
        stereo_flags: &'a [Vec<i64>],
        channel_flags: &'a [Vec<i64>],
        gain_states: &'a [Vec<Cells>],
        gain_headers: &'a [GainHeader],
        tone_active: i64,
    ) -> Self {
        Self {
            wl,
            sf,
            active,
            groups,
            active_bands,
            side_units,
            side_bands,
            extended,
            sf_compressed,
            stereo_flags,
            channel_flags,
            gain_states,
            gain_headers,
            tone_active,
            tone_cost: None,
            noise_active: None,
            tone_record: None,
            noise_record: None,
        }
    }
}

/// The `dict` `initial_budget` returns (`native_seed_budget.py:37`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitialBudget {
    /// `costs`: the nine syntax field costs in reference tuple order.
    pub costs: [i64; COST_FIELDS],
    /// `base`: `s16` of the summed costs.
    pub base: i64,
    /// `gain`: encoded gain records.
    pub gain: Vec<GainRecordEntry>,
    /// `ct_types`: padded CT type rows.
    pub ct_types: [Vec<i64>; 2],
    /// `tone_cost_assisted`: tone cost taken from an unvalidated activity flag.
    pub tone_cost_assisted: bool,
}

/// `initial_budget` (`native_seed_budget.py:20-37`).
///
/// Field costs are evaluated in reference source order so the first failing
/// input is the one the reference reports: direct CT, scale factors, stereo
/// side information (the `STEREO` lookup precedes every stereo `flag_cost`),
/// channel flags, gain records, the tone record checks, then the noise record.
/// The reference casts `tone_cost` with `int()`; the ported tone modes only
/// ever produce integer costs, so the cast is the identity here.
pub fn initial_budget(inputs: &BudgetInputs<'_>) -> EncoderResult<InitialBudget> {
    let (ct, ct_types) = initial_ct(inputs.wl, inputs.active, inputs.extended)?;
    let (sf_bits, _) = sf_select(
        &inputs.sf,
        inputs.active,
        inputs.groups,
        inputs.sf_compressed,
    )?;
    let mut stereo = 0i64;
    if inputs.active > 2 {
        let slot = python_slot(STEREO_ENTRIES, inputs.active_bands).ok_or_else(index_error)?;
        stereo = stereo.wrapping_add(STEREO_BAND_BITS * (i64::from(stereo_table()[slot]) + 1));
    }
    for record in inputs.stereo_flags {
        stereo = stereo.wrapping_add(flag_cost(record, inputs.active_bands).1);
    }
    let flags = inputs.channel_flags.iter().fold(0i64, |total, record| {
        total.wrapping_add(flag_cost(record, inputs.side_bands).1)
    });
    let (gain, gain_bits) = encode_records(inputs.gain_states, inputs.gain_headers, true)?;
    let mut tone_cost = inputs.tone_cost;
    if let Some(record) = inputs.tone_record {
        if (record.active() != 0) != (inputs.tone_active != 0) {
            return Err(value("tone activity mismatch"));
        }
        if tone_cost.is_some() {
            return Err(value("ambiguous tone budget input"));
        }
        tone_cost = Some(record.cost());
    }
    let tone_field = if inputs.tone_active != 0 {
        match tone_cost {
            Some(cost) => cost,
            None => {
                return Err(unported_owned(
                    "nonzero tone budget needs validated input".to_string(),
                ))
            }
        }
    } else {
        1
    };
    let noise = match inputs.noise_record {
        None => (inputs.noise_active.unwrap_or(0), 0, 0),
        Some(record) => {
            if let Some(active) = inputs.noise_active {
                if active != record.0 {
                    return Err(value("noise activity mismatch"));
                }
            }
            record
        }
    };
    let noise_bits = extra_noise_cost(noise)?;
    let costs = [
        FRAME_START_COST,
        2 * (3 * inputs.side_units + 2),
        sf_bits,
        ct,
        stereo,
        flags,
        gain_bits,
        tone_field,
        noise_bits,
    ];
    Ok(InitialBudget {
        costs,
        base: s16(costs
            .iter()
            .fold(0i64, |total, cost| total.wrapping_add(*cost))),
        gain,
        ct_types,
        tone_cost_assisted: inputs.tone_active != 0 && inputs.tone_record.is_none(),
    })
}

/// `frame_capacity` (`native_seed_budget.py:39-42`).
///
/// Bits a frame carries once the frame start and one cost per coded unit are
/// subtracted: frame bytes times 8 minus 3 and 2 per coded unit.
pub fn frame_capacity(frame_bytes: i64, channel_units: i64) -> EncoderResult<i64> {
    if frame_bytes <= 0 || channel_units <= 0 {
        return Err(value("frame capacity inputs"));
    }
    Ok(4i64
        .wrapping_mul(frame_bytes)
        .wrapping_sub(channel_units)
        .wrapping_mul(2)
        .wrapping_sub(3))
}

/// `frame_capacity(size)` with the reference default of one coded unit.
pub fn frame_capacity_default(frame_bytes: i64) -> EncoderResult<i64> {
    frame_capacity(frame_bytes, DEFAULT_CHANNEL_UNITS)
}
