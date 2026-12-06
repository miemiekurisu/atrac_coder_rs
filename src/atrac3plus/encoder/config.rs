//! ATRAC3plus encoder codec configuration, 1:1 with native_codec_config.py.
//!
//! Group state field selection at native RVA 26c130..26c20e.  Only the
//! group-state write/reject semantics are modelled here, exactly as in the
//! reference; the two native follow-up setup calls are not generalised to other
//! codec configurations.  The public encoder stays limited to 44.1 kHz stereo,
//! requested state 2.
//!
//! The two native uint32 tables this module reads are baked bytes, borrowed
//! through [`tables`] rather than opened at run time, and both are pinned byte
//! for byte against the reference `.bin` files by tests/plus_encoder_tables.rs.

use std::sync::OnceLock;

use crate::atrac3plus::encoder::error::{runtime, value, EncoderError, EncoderResult};
use crate::atrac3plus::encoder::tables;
use crate::atrac3plus::encoder::writer::noise::initialize_extra_noise;

/// `target_stereo_config` / `target_stereo_group_state` default rate argument.
pub const DEFAULT_TARGET_RATE: i64 = 352;

/// DWORDs in one copied native registration table.
const TABLE_WORDS: usize = 21;
/// Native uint32 tables at 0x2634f8, 0x263588 and 0x263730.
const TABLE_COUNT: usize = 3;
/// Public stereo profiles the reference registers.
const PROFILE_COUNT: usize = 10;
/// DWORDs in the fixed source descriptor prefix.
const PROFILE_WORDS: usize = 13;

/// `GroupStateResult`: the group-state write/reject outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupStateResult {
    pub status: i64,
    pub internal_error: i64,
    pub group_states: Vec<i64>,
}

/// select_group_state: native 26c130..26c20e write/reject semantics.
///
/// `previous_error` carries the reference default of 0; `previous` is the state
/// tuple the caller carries in, which the rejection path returns untouched.
pub fn select_group_state(
    sample_rate: i64,
    layout: i64,
    requested: i64,
    previous: &[i64],
    previous_error: i64,
) -> GroupStateResult {
    let states: Vec<i64> = previous.to_vec();
    let allowed = requested == 0
        || (requested == 1 && layout == 2 && sample_rate == 48000)
        || (requested == 2 && (layout == 1 || layout == 2));
    if !allowed {
        return GroupStateResult {
            status: 0x8000_4005,
            internal_error: 0x217,
            group_states: states,
        };
    }
    GroupStateResult {
        status: 0,
        internal_error: previous_error,
        group_states: vec![requested; states.len()],
    }
}

/// group_state_from_lower_selector: native 2210a4..2210eb, after lower
/// configuration at 220b23.
///
/// Selection only, not the entire alternative codec profile; the target raw
/// ATRAC3plus profiles all use selector 0.
pub fn group_state_from_lower_selector(selector: i64) -> EncoderResult<i64> {
    if selector == 0 {
        return Ok(2);
    }
    if selector == 1 {
        return Ok(0);
    }
    Err(value("native lower selector outside 0..1 (internal 0x117)"))
}

/// `CodecControls`: the four control fields native 299e4e..299e67 writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodecControls {
    pub group_state: i64,
    pub gain_feedback: i64,
    pub extended_ct: i64,
    pub reserve: i64,
}

impl CodecControls {
    /// CodecControls.alternate_gain_scheduler: native 26c210..26c2b5, final
    /// target group initialization at 26c247, then the same owner +0xcc consumed
    /// at 29670c.
    ///
    /// The alternative depends on further layout and rate controls, so the
    /// reference refuses it; it is NOT equivalent to changing the x87 math
    /// implementation.
    pub fn alternate_gain_scheduler(&self) -> EncoderResult<i64> {
        if self.group_state != 2 {
            return Err(EncoderError::Unported(
                "alternate native gain scheduler configuration",
            ));
        }
        Ok(0)
    }

    /// CodecControls.noise: compatibility view; the actual shared side record is
    /// reset per unit.
    pub fn noise(&self) -> (i64, i64, i64) {
        initialize_extra_noise()
    }
}

/// group_controls: native 299e4e..299e67 and 272d23..272d6c.
///
/// Alternative values are exposed for auditing, not an assertion that the
/// alternative encoder algorithms are implemented.
pub fn group_controls(state: i64) -> CodecControls {
    let non_direct = i64::from(state != 2);
    CodecControls {
        group_state: state,
        gain_feedback: non_direct,
        extended_ct: non_direct,
        reserve: if non_direct != 0 { 4 } else { 16 },
    }
}

/// `NativeStereoProfile`: fixed source descriptor prefix, live native
/// 227260/2272ba, 13 DWORDs.
///
/// Only the observed configuration fields are named, and no PCM derived value or
/// native pointer enters the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeStereoProfile {
    pub words: [i64; PROFILE_WORDS],
}

impl NativeStereoProfile {
    pub fn rate(&self) -> i64 {
        self.words[4]
    }

    pub fn sample_rate(&self) -> i64 {
        self.words[6]
    }

    pub fn layout(&self) -> i64 {
        self.words[7]
    }

    pub fn frame_bytes(&self) -> i64 {
        self.words[5]
    }

    pub fn lower_selector(&self) -> i64 {
        self.words[11]
    }
}

/// One copied native uint32 registration table.
type RegistrationTables = [[i64; TABLE_WORDS]; TABLE_COUNT];

/// Read one little-endian native DWORD as a Python int.
fn dword(raw: &[u8], at: usize) -> i64 {
    let mut bytes = [0u8; 4];
    bytes.copy_from_slice(&raw[at..at + 4]);
    i64::from(u32::from_le_bytes(bytes))
}

/// _load_registration_tables: prefix through mode 20, the last supported stereo
/// public registration.  Copied bit for bit, never derived from reference audio.
fn load_registration_tables() -> EncoderResult<RegistrationTables> {
    let raw = tables::blob(tables::REGISTRATION_TABLES_BIN);
    if raw.len() != TABLE_COUNT * TABLE_WORDS * 4 {
        return Err(value("invalid registration table length"));
    }
    let mut tables: RegistrationTables = [[0; TABLE_WORDS]; TABLE_COUNT];
    for (row, chunk) in tables.iter_mut().zip(raw.chunks_exact(TABLE_WORDS * 4)) {
        for (index, word) in row.iter_mut().enumerate() {
            *word = dword(chunk, index * 4);
        }
    }
    Ok(tables)
}

/// _REGISTRATION_TABLES, resolved once.
fn registration_tables() -> EncoderResult<&'static RegistrationTables> {
    static CACHE: OnceLock<EncoderResult<RegistrationTables>> = OnceLock::new();
    CACHE
        .get_or_init(load_registration_tables)
        .as_ref()
        .map_err(Clone::clone)
}

/// construct_stereo_profile: target branch of native 227b70 / 227bf0..227fcf.
///
/// The three unboxed registration arguments precede Setup and PCM input.  Other
/// format families and private alternate DSP selectors are not public target
/// profiles, and this is not their encoder implementation.
pub fn construct_stereo_profile(
    mode: i64,
    registration_word: i64,
    selector: i64,
) -> EncoderResult<NativeStereoProfile> {
    if !matches!(mode, 10 | 11 | 12 | 13 | 14 | 15 | 17 | 18 | 19 | 20) {
        return Err(value("unsupported public stereo registration mode"));
    }
    if registration_word != 8 || selector != 0 {
        return Err(value("outside observed target registration arguments"));
    }
    let tables = registration_tables()?;
    let mode = mode as usize;
    let rate = tables[0][mode];
    let frame = tables[1][mode];
    let layout = tables[2][mode];
    // 227d14..227d26: ((layout | 0x4008) << 10) | (frame/8 - 1).
    if layout != 2 || frame % 8 != 0 || rate == 0 || frame == 0 {
        return Err(value("invalid target registration geometry"));
    }
    let format_word = ((layout | 0x4008) << 10) | ((frame >> 3) - 1);
    Ok(NativeStereoProfile {
        words: [
            1,
            mode as i64,
            mode as i64,
            layout,
            rate,
            frame,
            44100,
            2,
            format_word,
            0,
            registration_word,
            selector,
            2048,
        ],
    })
}

/// _load_profiles: the ten public registration argument triples, kept in
/// registration order so the reference dictionary iteration order is visible.
fn load_profiles() -> EncoderResult<Box<[NativeStereoProfile]>> {
    let raw = tables::blob(tables::REGISTRATION_ARGS_BIN);
    if raw.len() != PROFILE_COUNT * 12 {
        return Err(value("invalid public registration argument table"));
    }
    let mut records: Vec<NativeStereoProfile> = Vec::with_capacity(PROFILE_COUNT);
    for args in raw.chunks_exact(12) {
        records.push(construct_stereo_profile(
            dword(args, 0),
            dword(args, 4),
            dword(args, 8),
        )?);
    }
    let mut distinct: Vec<i64> = Vec::with_capacity(PROFILE_COUNT);
    for profile in &records {
        if !distinct.contains(&profile.rate()) {
            distinct.push(profile.rate());
        }
    }
    if distinct.len() != PROFILE_COUNT {
        return Err(value("duplicate public stereo profile"));
    }
    Ok(records.into_boxed_slice())
}

/// _PROFILES, resolved once.
fn profiles() -> EncoderResult<&'static [NativeStereoProfile]> {
    static CACHE: OnceLock<EncoderResult<Box<[NativeStereoProfile]>>> = OnceLock::new();
    CACHE
        .get_or_init(load_profiles)
        .as_ref()
        .map(Box::as_ref)
        .map_err(Clone::clone)
}

/// target_stereo_profile: the dictionary lookup plus the target geometry guard.
pub fn target_stereo_profile(rate: i64) -> EncoderResult<&'static NativeStereoProfile> {
    let profile = profiles()?
        .iter()
        .find(|profile| profile.rate() == rate)
        .ok_or_else(|| value("unsupported native stereo rate"))?;
    if profile.sample_rate() != 44100 || profile.layout() != 2 {
        return Err(value("profile outside target stereo configuration"));
    }
    Ok(profile)
}

/// target_stereo_config: profile, requested state, selection, controls.
pub fn target_stereo_config(rate: i64) -> EncoderResult<CodecControls> {
    let profile = target_stereo_profile(rate)?;
    let requested = group_state_from_lower_selector(profile.lower_selector())?;
    let result = select_group_state(profile.sample_rate(), profile.layout(), requested, &[0], 0);
    if result.status != 0 {
        return Err(runtime("invalid target codec configuration"));
    }
    // The reference indexes its own literal one element (0,) tuple, so the
    // selected state is always present.
    Ok(group_controls(result.group_states[0]))
}

/// target_stereo_group_state.
pub fn target_stereo_group_state(rate: i64) -> EncoderResult<i64> {
    Ok(target_stereo_config(rate)?.group_state)
}
