//! Port of stereo_front_r78.py: stateful PCM to bands to crossmix to ramp.
//!
//! The reference drives the observed SSE stereo group state (2) through one
//! fixed band order: PQF analysis, correlation scoring, an optional low-band
//! cross-mix, then the per-channel gain ramp.  Events are recorded in the same
//! order the reference appends them so a golden transcript can replay them.

use super::activation::activation_plan;
use super::analysis::{Bands, BAND_COUNT};
use super::frontend::EncoderFrontend;
use super::mix::crossmix;
use super::mix_decision::mix_decision;
use super::ramp::{energy, ramp, stereo_gain};
use crate::atrac3plus::encoder::error::{self, EncoderError, EncoderResult};

/// Highest accepted first band; the reference allows the empty range 16.
pub const MAX_FIRST_BAND: usize = BAND_COUNT;
/// Mixing group state the port models: 26ee9e accepts nothing else.
pub const GROUP_STATE: i64 = 2;

/// One applied low-band cross-mix, in reference append order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MixEvent {
    /// Subband index.
    pub band: usize,
    /// Previous blend weight for the band.
    pub previous: f32,
    /// Per-sample ramp increment.
    pub step: f32,
    /// Blend weight the ramp converges on.
    pub target: f32,
}

/// One applied gain ramp lane, in reference append order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RampEvent {
    /// Channel index.
    pub channel: usize,
    /// Subband index.
    pub band: usize,
    /// Gain carried over from the previous frame.
    pub start: f32,
    /// Gain the ramp converges on.
    pub end: f32,
    /// Energy of the shared mid band.
    pub energy: f32,
}

/// Processed frame: shaped bands plus the two event transcripts.
#[derive(Clone, Debug)]
pub struct StereoFrame {
    /// Shaped per-channel subband samples.
    pub bands: Box<[Bands; 2]>,
    /// Per-band correlation scores.
    pub scores: [f32; BAND_COUNT],
    /// Applied cross-mix events, empty without a low mix mode.
    pub mix: Vec<MixEvent>,
    /// Applied gain ramp events, two per activated band.
    pub ramps: Vec<RampEvent>,
}

/// Stereo front end state, reset only by building a new instance.
#[derive(Clone, Debug)]
pub struct StereoFrontend {
    frontend: EncoderFrontend,
    first_band: usize,
    low_mix_mode: Option<usize>,
    mix_previous: [f32; BAND_COUNT],
    gain_previous: [[f32; BAND_COUNT]; 2],
}

impl StereoFrontend {
    /// Build a frontend for an explicit configuration.
    ///
    /// The reference rejects a group state other than 2, so this type only
    /// models that state; the other two guards are reproduced verbatim.
    pub fn new(first_band: usize, low_mix_mode: Option<usize>) -> EncoderResult<Self> {
        if first_band > MAX_FIRST_BAND {
            return Err(error::value("first band"));
        }
        if !matches!(low_mix_mode, None | Some(11) | Some(13) | Some(15)) {
            return Err(error::value("unverified low mix mode"));
        }
        Ok(StereoFrontend {
            frontend: EncoderFrontend::new(),
            first_band,
            low_mix_mode,
            mix_previous: [0.0f32; BAND_COUNT],
            gain_previous: [[0.5f32; BAND_COUNT]; 2],
        })
    }

    /// Build a frontend for an explicit configuration and mixing group state.
    ///
    /// 26ee9e compares `group_state` with 2 rather than a CPU feature mask.  A
    /// state other than 2 takes 26f0f0 instead of 26f800 and stays outside the
    /// port, so the reference `NotImplementedError` is reported here.
    pub fn with_group_state(
        first_band: usize,
        low_mix_mode: Option<usize>,
        group_state: i64,
    ) -> EncoderResult<Self> {
        if group_state != GROUP_STATE {
            return Err(EncoderError::Unported(
                "alternate stereo mixing group state",
            ));
        }
        Self::new(first_band, low_mix_mode)
    }

    /// Frames accepted so far.
    pub fn frames(&self) -> u64 {
        self.frontend.frames()
    }

    /// Previous cross-mix weight per band.
    pub fn mix_previous(&self) -> &[f32; BAND_COUNT] {
        &self.mix_previous
    }

    /// Previous gain-ramp endpoint per channel and band.
    pub fn gain_previous(&self) -> &[[f32; BAND_COUNT]; 2] {
        &self.gain_previous
    }

    /// process(): one 2048-sample interleaved stereo frame in, shaped bands out.
    pub fn process(&mut self, raw: &[u8]) -> EncoderResult<StereoFrame> {
        let mut out: Box<[Bands; 2]> = self.frontend.analyze_frame(raw)?;
        let (scores, selected) = activation_plan(&out, self.first_band)?;
        let mut mix = Vec::new();
        let mut ramps = Vec::new();
        for band in 0..BAND_COUNT {
            if let Some(mode) = self.low_mix_mode {
                let previous = self.mix_previous[band];
                let left = out[0][band];
                let right = out[1][band];
                let decision = mix_decision(&left, &right, previous, mode, band)?;
                let (mixed_left, mixed_right) =
                    crossmix(&left, &right, previous, decision.step, decision.target);
                out[0][band].copy_from_slice(&mixed_left);
                out[1][band].copy_from_slice(&mixed_right);
                self.mix_previous[band] = decision.target;
                mix.push(MixEvent {
                    band,
                    previous,
                    step: decision.step,
                    target: decision.target,
                });
            }
            if !selected.contains(&band) {
                self.gain_previous[0][band] = 0.5;
                self.gain_previous[1][band] = 0.5;
                continue;
            }
            let (summed, ends) = stereo_gain(&out[0][band], &out[1][band]);
            let measured = energy(&summed);
            for channel in 0..2 {
                let start = self.gain_previous[channel][band];
                let end = ends[channel];
                let shaped = ramp(&summed, start, end);
                out[channel][band].copy_from_slice(&shaped);
                self.gain_previous[channel][band] = end;
                ramps.push(RampEvent {
                    channel,
                    band,
                    start,
                    end,
                    energy: measured,
                });
            }
        }
        Ok(StereoFrame {
            bands: out,
            scores,
            mix,
            ramps,
        })
    }
}
