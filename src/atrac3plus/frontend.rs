//! ATRAC3plus stateful decoder frontend (`decoder_frontend.py`).
//!
//! Parses side information and reconstructs 16 x 128 subband time blocks per
//! channel through the native SIMD inverse transform and time-gain leaves.
//! History is published only after a frame has been reconstructed completely,
//! so a failure leaves the frontend untouched.

use crate::atrac3plus::bits::{CoreError, CoreResult, Frame};
use crate::atrac3plus::common::{domain, pow2_neg};
use crate::atrac3plus::gain::{
    empty_gain, gain_table_live, parse_gain, parse_window_flags, reconstruct_from_gain, GainState,
    WindowFlags,
};
use crate::atrac3plus::spectrum::{decode_stereo_quantized, CtInfo, Spectrum};
use crate::atrac3plus::tables;
use crate::atrac3plus::tone::TimeBands;
use crate::atrac3plus::transform::{
    apply_time_gain, butterfly_final, butterfly_first, butterfly_middle, inverse_preprocess,
    rotate_overlap, History64, ZERO_HISTORY, ZERO_TIME,
};

/// `DecoderFrontend.parse` default `unit_header_position`.
pub const UNIT_HEADER_POSITION: usize = 3;

const INACTIVE_WINDOW: WindowFlags = WindowFlags {
    active: false,
    individual: false,
    bands: [0; 16],
};

const ZERO_WINDOW: [WindowFlags; 2] = [INACTIVE_WINDOW, INACTIVE_WINDOW];

/// Everything `DecoderFrontend.reconstruct` publishes.
pub struct Reconstructed {
    /// Subband time blocks before the previous-frame time gain (`pre_gain_time`).
    pub pre_gain_time: TimeBands,
    /// Subband time blocks after the previous-frame time gain (`subband_time`).
    pub subband_time: TimeBands,
    /// Declared active band count.
    pub bands: usize,
    /// Cursor reported by the gain parser.
    pub position: usize,
}

/// Everything `DecoderFrontend.parse` returns, kept as one value so that
/// `reconstruct` can be called after full unit validation.
pub struct Parsed {
    pub side: crate::atrac3plus::parser::SideInfo,
    pub ct: CtInfo,
    pub sp: Spectrum,
    pub windows: [WindowFlags; 2],
    pub current: GainState,
    pub locations: GainState,
    pub position: usize,
}

/// Counterpart of `decoder_frontend.DecoderFrontend`.
#[derive(Clone)]
pub struct Frontend {
    previous_gain: GainState,
    previous_locations: GainState,
    previous_windows: [WindowFlags; 2],
    history: [[History64; 16]; 2],
    frames: u64,
}

impl Default for Frontend {
    fn default() -> Self {
        Frontend::new()
    }
}

impl Frontend {
    pub fn new() -> Self {
        Frontend {
            previous_gain: empty_gain(),
            previous_locations: empty_gain(),
            previous_windows: ZERO_WINDOW,
            history: [[ZERO_HISTORY; 16]; 2],
            frames: 0,
        }
    }

    /// `DecoderFrontend.reset`.
    pub fn reset(&mut self) {
        *self = Frontend::new();
    }

    /// Successfully reconstructed frames.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// `DecoderFrontend.parse`: no decoder history is advanced.
    pub fn parse(&self, frame: &Frame, unit_header_position: usize) -> CoreResult<Parsed> {
        let (side, ct, sp) = decode_stereo_quantized(frame, unit_header_position)?;
        let (windows, pos) = parse_window_flags(frame, sp.position, side.count)?;
        let (current, locations, position) = parse_gain(frame, pos)?;
        Ok(Parsed {
            side,
            ct,
            sp,
            windows,
            current,
            locations,
            position,
        })
    }

    /// `DecoderFrontend.reconstruct`: returns subband time blocks plus the
    /// cursor position reported by the gain parser.
    pub fn reconstruct(&mut self, parsed: &Parsed) -> CoreResult<Reconstructed> {
        let spectrum = reconstruct_from_gain(
            &parsed.side,
            &parsed.ct,
            &parsed.sp,
            &self.previous_gain,
            &parsed.current,
        )?;
        let mut preprocessed = [[ZERO_TIME; 16]; 2];
        for channel in 0..2usize {
            for band in 0..16usize {
                let start = band * 128;
                preprocessed[channel][band] =
                    inverse_preprocess(&spectrum[channel][start..start + 128], band % 2 == 1)?;
            }
        }
        // 283960: the declared band count comes from the side information.
        let declared = tables::blob(tables::SUBBANDS_BIN);
        let bands = *declared
            .get(parsed.side.count)
            .ok_or_else(|| domain("invalid declared band count"))? as usize
            + 1;
        let mut transformed = [[ZERO_TIME; 16]; 2];
        for channel in 0..2usize {
            for band in 0..bands {
                let first = butterfly_first(&preprocessed[channel][band]);
                let middle = butterfly_middle(&first);
                transformed[channel][band] = butterfly_final(&middle);
            }
        }
        // 2839a7..283a54: current gain head, previous window, previous gain.
        let mut raw = [[ZERO_TIME; 16]; 2];
        let mut time = [[ZERO_TIME; 16]; 2];
        let mut histories = [[ZERO_HISTORY; 16]; 2];
        for channel in 0..2usize {
            for band in 0..bands {
                let levels = &parsed.current[channel][band];
                let scale = if levels.is_empty() {
                    1.0
                } else {
                    let index =
                        *levels.first().ok_or(CoreError::Domain("empty gain row"))? as usize;
                    pow2_neg(i32::from(gain_table_live()[index]))
                };
                let (samples, next_history) = rotate_overlap(
                    &transformed[channel][band],
                    &self.history[channel][band],
                    self.previous_windows[channel].bands[band] != 0,
                    scale,
                );
                let old = &self.previous_gain[channel][band];
                let gained = if old.is_empty() {
                    samples
                } else {
                    apply_time_gain(&samples, &self.previous_locations[channel][band], old)?
                };
                raw[channel][band] = samples;
                time[channel][band] = gained;
                histories[channel][band] = next_history;
            }
            // 283a77..283ab2 / 2838d1..2838e5: inactive bands are cleared.
            for band in bands..16 {
                raw[channel][band] = ZERO_TIME;
                time[channel][band] = ZERO_TIME;
                histories[channel][band] = ZERO_HISTORY;
            }
        }
        self.previous_gain = parsed.current.clone();
        self.previous_locations = parsed.locations.clone();
        self.previous_windows = parsed.windows;
        self.history = histories;
        self.frames += 1;
        Ok(Reconstructed {
            pre_gain_time: raw,
            subband_time: time,
            bands,
            position: parsed.position,
        })
    }
}
