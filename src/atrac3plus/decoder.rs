//! R25 independent ATRAC3plus PCM decoder (`decoder.py`).
//!
//! Stereo, multiband tone, outer-dispatch modes and extra noise.  One coded
//! frame yields 2048 interleaved PCM samples per channel.  Unsupported syntax
//! is rejected rather than silently skipped, and decoder state is rolled back
//! whenever a frame fails (`Decoder.decode_frame` `except BaseException`).

use crate::atrac3plus::bits::{pcm16_from_f32, CoreError, CoreResult, Frame};
use crate::atrac3plus::common::{domain, rejected};
use crate::atrac3plus::extra::add_stereo_extra_noise;
use crate::atrac3plus::extra::parse_extra_noise;
use crate::atrac3plus::frontend::{Frontend, Parsed};
use crate::atrac3plus::synthesis::{synthesize, BLOCK_SAMPLES, HISTORY_LEN};
use crate::atrac3plus::tone::{
    add_stereo_tone, parse_tone_direct, DerivedEnvelope, TimeBands, Tone, EMPTY_DERIVED,
};

/// Ten previously verified 44.1 kHz stereo mode sizes.
pub const SUPPORTED_FRAME_BYTES: [usize; 10] =
    [192, 280, 376, 560, 744, 936, 1120, 1488, 1864, 2048];

/// Sentinel for a `NativeFrameRejected` that carries no core error code.
pub const NO_CORE_CODE: u32 = u32::MAX;

const ZERO_FILTER_HISTORY: [f64; HISTORY_LEN] = [0.0; HISTORY_LEN];

/// One decoded frame.
pub struct Decoded {
    /// 8192 bytes of signed 16-bit little-endian interleaved stereo PCM.
    pub pcm: Vec<u8>,
    /// Cursor after the final unit header was parsed.
    pub position: usize,
    /// Parsed tonal record for this frame (`None` when inactive).
    pub tone: Option<Tone>,
    /// Parsed extra-noise `(exponent, index)` pair.
    pub extra_noise: Option<(i64, i64)>,
    /// Subband time blocks straight from the frontend (pre_gain_time).
    pub pre_gain_time: TimeBands,
    /// Subband time blocks after tonal synthesis (post_tone_time).
    pub post_tone_time: TimeBands,
    /// Subband time blocks handed to the synthesis bank (`post_extra_time`).
    pub post_extra_time: TimeBands,
    /// Filter-bank history committed for the next frame.
    pub history: [[f64; HISTORY_LEN]; 2],
    /// Synthesis phase committed for the next frame.
    pub phase: [i64; 2],
}

/// Counterpart of `decoder.Decoder`.
pub struct Decoder {
    frame_bytes: Option<usize>,
    frontend: Frontend,
    history: [[f64; HISTORY_LEN]; 2],
    phase: [i64; 2],
    frames: u64,
    previous_tone: Option<Tone>,
    tone_env: [DerivedEnvelope; 2],
    tone_env_bands: [[DerivedEnvelope; 16]; 2],
}

/// Rollback snapshot of the decoder-owned state (`self.__dict__.copy()`).
struct Snapshot {
    history: [[f64; HISTORY_LEN]; 2],
    phase: [i64; 2],
    frames: u64,
    previous_tone: Option<Tone>,
    tone_env: [DerivedEnvelope; 2],
    tone_env_bands: [[DerivedEnvelope; 16]; 2],
}

impl Decoder {
    /// `Decoder.__init__`.
    pub fn new(frame_bytes: Option<usize>) -> CoreResult<Decoder> {
        if let Some(size) = frame_bytes {
            if !SUPPORTED_FRAME_BYTES.contains(&size) {
                return Err(domain("unsupported configured frame size"));
            }
        }
        let mut decoder = Decoder {
            frame_bytes,
            frontend: Frontend::new(),
            history: [ZERO_FILTER_HISTORY; 2],
            phase: [0; 2],
            frames: 0,
            previous_tone: None,
            tone_env: [EMPTY_DERIVED; 2],
            tone_env_bands: [[EMPTY_DERIVED; 16]; 2],
        };
        decoder.reset();
        Ok(decoder)
    }

    /// `Decoder.reset`.
    pub fn reset(&mut self) {
        self.frontend = Frontend::new();
        self.history = [ZERO_FILTER_HISTORY; 2];
        self.phase = [0; 2];
        self.frames = 0;
        self.previous_tone = None;
        self.tone_env = [EMPTY_DERIVED; 2];
        self.tone_env_bands = [[EMPTY_DERIVED; 16]; 2];
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    pub fn configured_frame_bytes(&self) -> Option<usize> {
        self.frame_bytes
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            history: self.history,
            phase: self.phase,
            frames: self.frames,
            previous_tone: self.previous_tone.clone(),
            tone_env: self.tone_env,
            tone_env_bands: self.tone_env_bands,
        }
    }

    fn restore(&mut self, saved: Snapshot) {
        self.history = saved.history;
        self.phase = saved.phase;
        self.frames = saved.frames;
        self.previous_tone = saved.previous_tone;
        self.tone_env = saved.tone_env;
        self.tone_env_bands = saved.tone_env_bands;
    }

    /// `Decoder.decode_frame`.
    pub fn decode_frame(&mut self, payload: &[u8]) -> CoreResult<Decoded> {
        if !SUPPORTED_FRAME_BYTES.contains(&payload.len())
            || self.frame_bytes.is_some_and(|size| payload.len() != size)
        {
            return Err(domain("invalid supported stereo frame length"));
        }
        let saved_frontend = self.frontend.clone();
        let saved = self.snapshot();
        let outcome = self.decode_validated(payload);
        if outcome.is_err() {
            self.restore(saved);
            self.frontend = saved_frontend;
        }
        outcome
    }

    fn decode_validated(&mut self, payload: &[u8]) -> CoreResult<Decoded> {
        // R151: isolate each logical frame from neighbouring COM input frames.
        let frame = Frame::new(payload)?;
        if frame.read_small(0, 3)?.0 != 1 {
            return Err(rejected(
                NO_CORE_CODE,
                0,
                "unsupported frame start or channel-unit type",
            ));
        }
        // Validate the whole syntax before committing state.
        let ((parsed, tone, extra), position) = self.parse_units(&frame)?;
        // 26d299..26d2b9: reconstruction only after complete unit validation.
        let reconstructed = self.frontend.reconstruct(&parsed)?;
        let pre_gain_time = reconstructed.pre_gain_time;
        let subband_time = reconstructed.subband_time;
        let (tone_time, tone_env) = add_stereo_tone(
            &subband_time,
            self.previous_tone.as_ref(),
            tone.as_ref(),
            &self.tone_env_bands,
        )?;
        let time = add_stereo_extra_noise(&tone_time, extra)?;
        let mut outputs: [Vec<f64>; 2] = [Vec::new(), Vec::new()];
        let mut histories = [ZERO_FILTER_HISTORY; 2];
        let mut phases = [0i64; 2];
        for channel in 0..2usize {
            let (samples, history, phase) =
                synthesize(&time[channel], &self.history[channel], self.phase[channel])?;
            outputs[channel] = samples;
            histories[channel] = history;
            phases[channel] = phase;
        }
        let mut pcm: Vec<u8> = Vec::with_capacity(BLOCK_SAMPLES * 4);
        for index in 0..BLOCK_SAMPLES {
            for channel in 0..2usize {
                let sample = outputs[channel][index] as f32;
                let value = pcm16_from_f32(sample)?;
                pcm.extend_from_slice(&value.to_le_bytes());
            }
        }
        self.history = histories;
        self.phase = phases;
        self.frames += 1;
        self.previous_tone = tone.clone();
        self.tone_env_bands = tone_env;
        self.tone_env = [tone_env[0][0], tone_env[1][0]];
        Ok(Decoded {
            pcm,
            position,
            pre_gain_time,
            tone,
            extra_noise: extra,
            post_tone_time: tone_time,
            post_extra_time: time,
            history: histories,
            phase: phases,
        })
    }

    /// `decoder.parse_supported_tail` inside the unit dispatch leaf.
    fn parse_units(
        &self,
        frame: &Frame,
    ) -> CoreResult<((Parsed, Option<Tone>, Option<(i64, i64)>), usize)> {
        parse_core_units(frame, &mut |frame, position| {
            let parsed = self.frontend.parse(frame, position)?;
            let tail = parsed.position;
            let (tone, next) = parse_tone_direct(frame, tail)?;
            let (extra, end) = parse_extra_noise(frame, next)?;
            Ok(((parsed, tone, extra), end))
        })
    }
}

/// `native_unit_dispatch.read_core_field`.
fn read_core_field(frame: &Frame, position: usize, width: u32) -> CoreResult<(u32, usize)> {
    frame.read_physical(position, width)
}

/// `native_unit_dispatch.dispatch_unit`.
fn dispatch_unit<F, R>(
    frame: &Frame,
    unit: u32,
    position: usize,
    count: i64,
    parse_audio: &mut F,
) -> CoreResult<(Option<R>, usize, i64, bool)>
where
    F: FnMut(&Frame, usize) -> CoreResult<(R, usize)>,
{
    if unit == 3 {
        if count != 1 {
            return Err(rejected(0x20d, position, "incorrect audio unit count"));
        }
        return Ok((None, position, count, true));
    }
    if position > 0x10000 {
        return Err(rejected(
            0x209,
            position,
            "unit dispatch exceeds physical cursor limit",
        ));
    }
    if unit == 2 {
        let (_, position) = read_core_field(frame, position, 5)?;
        let (size, position) = read_core_field(frame, position, 11)?;
        if size == 2047 {
            return Err(rejected(0x215, position, "invalid extension byte count"));
        }
        return Ok((None, position + 8 * size as usize, count, false));
    }
    if count >= 1 {
        return Err(rejected(
            0x20c,
            position,
            "additional audio unit exceeds configured count",
        ));
    }
    if unit != 1 {
        return Err(rejected(
            0x20a,
            position,
            "unit type differs from stereo configuration",
        ));
    }
    let (record, position) = parse_audio(frame, position)?;
    Ok((Some(record), position, count + 1, false))
}

/// `native_unit_dispatch.continue_units`.
fn continue_units<F, R>(
    frame: &Frame,
    mut unit: u32,
    mut position: usize,
    mut count: i64,
    parse_audio: &mut F,
) -> CoreResult<(R, usize)>
where
    F: FnMut(&Frame, usize) -> CoreResult<(R, usize)>,
{
    let mut record: Option<R> = None;
    loop {
        let (parsed, next, next_count, done) =
            dispatch_unit(frame, unit, position, count, parse_audio)?;
        if let Some(value) = parsed {
            record = Some(value);
        }
        position = next;
        count = next_count;
        if done {
            return match record {
                Some(value) => Ok((value, position)),
                None => Err(CoreError::Domain("core units ended without audio")),
            };
        }
        // 26d1e4: the logical boundary is checked before reading the next tag.
        if position > frame.len() * 8 - 2 {
            return Err(rejected(
                0x214,
                position,
                "terminal unit exceeds logical frame boundary",
            ));
        }
        let (next_unit, next_position) = read_core_field(frame, position, 2)?;
        unit = next_unit;
        position = next_position;
    }
}

/// `native_unit_dispatch.parse_core_units`.
pub fn parse_core_units<F, R>(frame: &Frame, parse_audio: &mut F) -> CoreResult<(R, usize)>
where
    F: FnMut(&Frame, usize) -> CoreResult<(R, usize)>,
{
    let (start, position) = read_core_field(frame, 0, 1)?;
    if start != 0 {
        return Err(rejected(0x208, position, "nonzero frame start bit"));
    }
    let (unit, position) = read_core_field(frame, position, 2)?;
    continue_units(frame, unit, position, 0, parse_audio)
}
