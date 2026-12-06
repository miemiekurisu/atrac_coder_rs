//! Semantic frame state consumed by the writer layers.
//!
//! Field names mirror the reference dictionaries one to one
//! (`native_frame_prefix.write_frame_prefix`, `native_frame_tail.write_gain`,
//! `native_final_guard.finish_guard`) so a captured Python state maps onto this
//! structure without renames.

use super::tone_modes::ToneModesRecord;

/// One channel side record group: `state['channels'][k]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelState {
    /// `wl`: 32 word-length words, only `side_units` of them are effective.
    pub wl: Vec<i64>,
    /// `sf`: scale factors, `active_units` effective per channel.
    pub sf: Vec<i64>,
    /// `indices`: unit index words.
    pub indices: Vec<i64>,
    /// `coeff`: 2048 quantised coefficients in subband order.
    pub coeff: Vec<i64>,
    /// `index_record`: (mode, count, flag).
    pub index_record: [i64; 3],
    /// `wl_record`: (mode, split, submode, count, tail).
    pub wl_record: [i64; 5],
    /// `sf_record`: (mode, count, width, submode).
    pub sf_record: [i64; 4],
    /// `band_flags`: (active, individual, per-band flags).
    pub band_flags: Vec<i64>,
    /// `error`: guard code stamped by `finish_guard`.
    pub error: Option<i64>,
}

impl Default for ChannelState {
    fn default() -> Self {
        Self {
            wl: vec![0; 32],
            sf: Vec::new(),
            indices: Vec::new(),
            coeff: vec![0; 2048],
            index_record: [0; 3],
            wl_record: [0; 5],
            sf_record: [0; 4],
            band_flags: Vec::new(),
            error: None,
        }
    }
}

impl ChannelState {
    /// A channel whose scale factors and indices are zero-filled for `units`.
    pub fn with_capacity(units: usize) -> Self {
        Self {
            sf: vec![0; units],
            indices: vec![0; units],
            ..Self::default()
        }
    }
}

/// `state`: the whole side-information record set of one stereo frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrameState {
    /// `side_units`.
    pub side_units: i64,
    /// `side_bands`.
    pub side_bands: i64,
    /// `active_units`.
    pub active_units: i64,
    /// `active_bands`.
    pub active_bands: i64,
    /// `empty`.
    pub empty: i64,
    /// `index_extended`.
    pub index_extended: i64,
    /// `channels`.
    pub channels: [ChannelState; 2],
    /// `stereo_flags`.
    pub stereo_flags: Vec<Vec<i64>>,
    /// `budget_fields`: the twelve native budget DWORDs.
    pub budget_fields: Vec<i64>,
}

/// Keyword arguments of `write_frame_prefix(..., *, wl_compressed, ...)`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrefixParams {
    /// `wl_compressed`.
    pub wl_compressed: bool,
    /// `sf_compressed`.
    pub sf_compressed: bool,
    /// `sf_groups`.
    pub sf_groups: usize,
    /// `families`.
    pub families: [i64; 2],
    /// `band`: per-channel 4-bit auxiliary band words.
    pub band: [Vec<i64>; 2],
}

/// One gain side record: `tail['gain'][ch]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GainRecord {
    /// `active`.
    pub active: i64,
    /// `n`: number of band groups.
    pub n: i64,
    /// `rep`.
    pub rep: i64,
    /// `total`.
    pub total: i64,
    /// `modes`: (count mode, level mode, location mode).
    pub modes: (i64, i64, i64),
    /// `counts`.
    pub counts: Vec<i64>,
    /// `levels`: per group, per position.
    pub levels: Vec<Vec<i64>>,
    /// `locations`: per group, per position.
    pub locations: Vec<Vec<i64>>,
    /// `count_params`: (width, offset).
    pub count_params: (i64, i64),
    /// `level_params`: (width, offset).
    pub level_params: (i64, i64),
    /// `location_params`: (width, offset).
    pub location_params: (i64, i64),
    /// `level_flags`.
    pub level_flags: Vec<i64>,
    /// `location_flags`.
    pub location_flags: Vec<i64>,
    /// `location_copy_tail`.
    pub location_copy_tail: Vec<i64>,
}

impl Default for GainRecord {
    fn default() -> Self {
        Self {
            active: 0,
            n: 0,
            rep: 0,
            total: 0,
            modes: (0, 0, 0),
            counts: Vec::new(),
            levels: Vec::new(),
            locations: Vec::new(),
            count_params: (0, 0),
            level_params: (0, 0),
            location_params: (0, 0),
            level_flags: Vec::new(),
            location_flags: Vec::new(),
            location_copy_tail: Vec::new(),
        }
    }
}

impl GainRecord {
    /// An inactive record: `write_gain` spends exactly one bit on it.
    pub fn inactive() -> Self {
        Self::default()
    }
}

/// `tail['tone']`: the reference supports the inactive literal and a semantic
/// record dictionary.
///
/// `write_tone` tests the value with `isinstance(active, dict)` and then with
/// plain truthiness, so all three shapes are reachable: a false non-dict writes
/// one bit, a true non-dict raises, and a dict is a semantic record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToneInput {
    /// Falsy non-dict: `write_bits(buf, pos, 0, 1)`.
    Inactive,
    /// Truthy non-dict: `NotImplementedError`.
    Active,
    /// `native_tone_modes.write_tone_modes(record)`.
    Record(ToneModesRecord),
}

impl Default for ToneInput {
    fn default() -> Self {
        Self::Inactive
    }
}

/// `tail`: everything written after the frame prefix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameTail {
    /// `frame_start`: the single leading bit.
    pub frame_start: i64,
    /// `unit_type`: two-bit unit type field.
    pub unit_type: i64,
    /// `channel_flags`.
    pub channel_flags: Vec<Vec<i64>>,
    /// `side_bands`: band count for the channel flag records.
    pub side_bands: i64,
    /// `gain`.
    pub gain: Vec<GainRecord>,
    /// `tone`.
    pub tone: ToneInput,
    /// `noise`: the (active, exponent, index) extra-noise record.
    pub noise: (i64, i64, i64),
}

impl Default for FrameTail {
    fn default() -> Self {
        Self {
            frame_start: 0,
            unit_type: 0,
            channel_flags: Vec::new(),
            side_bands: 0,
            gain: Vec::new(),
            tone: ToneInput::Inactive,
            noise: (0, 0, 0),
        }
    }
}

/// Cursor boundaries returned by `write_full_frame`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrameEnds {
    /// `header`.
    pub header: usize,
    /// `wl`.
    pub wl: usize,
    /// `sf`.
    pub sf: usize,
    /// `ct`.
    pub ct: usize,
    /// `spectrum`.
    pub spectrum: usize,
    /// `stereo_flags`.
    pub stereo_flags: usize,
    /// `channel_flags`.
    pub channel_flags: usize,
    /// `gain`.
    pub gain: usize,
    /// `tone`.
    pub tone: usize,
    /// `noise`.
    pub noise: usize,
    /// `finish_cursor`.
    pub finish_cursor: usize,
}
