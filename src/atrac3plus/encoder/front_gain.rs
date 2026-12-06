//! Port of front_gain_r79.py and front_gain_r80.py.
//!
//! The R79 front runs one interleaved PCM block through the stateful stereo
//! front end, one group deep of tone/residual band history, and the gain
//! preanalysis gate for both channels.  The R80 subclass adds the autonomous
//! two frame gain correlation stage.  There are no trace inputs, and the rate
//! index plus joint-mode mapping come from the frozen native caller.
//!
//! Reference semantics reproduced bit for bit:
//!
//! * [`stereo_config`] mirrors the observed 26ee95 control mode: every rate
//!   except 320 and 352 keeps joint stereo, the first analysis band is the exact
//!   native cutoff word for the configuration, and only configurations below 19
//!   additionally drive the low mix decision;
//! * the tone counts handed to the gate are counted from the *previous* frame
//!   analysis, so the first frame reports zeros for all sixteen bands;
//! * the gate always sees a cleared prior, mirroring the 29666a..29667b dword
//!   zeroing rather than any persistent scheduler state;
//! * [`FrontGainR80`] extends the units when `flags_out` is set exactly as
//!   [`geometry`] does, and scores the residual with the correlation band count.
//!
//! The reference `process()` returns a dictionary; the port returns a typed
//! frame with the same keys as fields, and R80 appends the two keys the
//! subclass adds instead of mutating the R79 dictionary.

use std::sync::OnceLock;

use super::config::target_stereo_config;
use super::dsp::analysis::BAND_COUNT;
use super::dsp::band_history::{BandHistoryFrame, BandHistoryPipeline, Block};
use super::dsp::gain_correlation::{unit_count, GainCorrelation, GainFrame};
use super::dsp::gain_pipeline::analyze_gain_windows;
use super::dsp::gain_preanalysis::{cleared_prior, GainBand};
use super::dsp::geometry::{geometry, Geometry};
use super::dsp::stereo_front::{StereoFrontend, MAX_FIRST_BAND};
use super::dsp::tone::activation::PowerFn;
use super::dsp::tone::pipeline::short_power;
use super::dsp::tone::pipeline::ToneAnalysis;
use super::dsp::tone::residual_pipeline::{records, ShortBands};
use super::error::{index_owned, key_owned, EncoderResult};
use super::schedule::iter_pcm_blocks;
use super::stream::rate_mode;
use super::tables;

/// Width of `START_TABLE`: `struct.unpack('<32I', ..)`.
pub const START_TABLE_LEN: usize = 32;
/// Rates that skip the joint stereo search: `rate not in (320, 352)`.
pub const NON_JOINT_RATES: [i64; 2] = [320, 352];
/// Configurations at or above this leave the low mix mode unset.
pub const LOW_MIX_CONFIG_LIMIT: u32 = 19;
/// Channels one normal stereo frame carries.
pub const CHANNEL_COUNT: usize = 2;

/// `short_power`, the reference default `power_fn` of `TonePipeline.analyze`.
static POWER_SHORT: fn(&[f32]) -> EncoderResult<Vec<f32>> = short_power;

/// `START_TABLE`: the exact native 44.1 kHz cutoff words, one per configuration.
pub fn start_table() -> &'static [u32; START_TABLE_LEN] {
    static CACHE: OnceLock<[u32; START_TABLE_LEN]> = OnceLock::new();
    CACHE.get_or_init(|| {
        let raw = tables::blob(tables::STEREO_START_44100_BIN);
        let mut words = [0u32; START_TABLE_LEN];
        for (index, word) in words.iter_mut().enumerate() {
            let at = index * 4;
            *word = u32::from_le_bytes(raw[at..at + 4].try_into().expect("128 packed table bytes"));
        }
        words
    })
}

/// `RATE_CONFIG[rate]`; an unlisted rate is the reference `KeyError`.
fn config_for(rate: i64) -> EncoderResult<u32> {
    u32::try_from(rate)
        .ok()
        .and_then(rate_mode)
        .ok_or_else(|| key_owned(rate))
}

/// `stereo_config`: the `(first_band, low_mix_mode)` pair 26ee95 hands over.
pub fn stereo_config(rate: i64) -> EncoderResult<(usize, Option<usize>)> {
    let config = config_for(rate)?;
    let joint = !NON_JOINT_RATES.contains(&rate);
    let first_band = if joint {
        usize::try_from(
            *start_table()
                .get(config as usize)
                .ok_or_else(|| index_owned("tuple index out of range".to_owned()))?,
        )
        .unwrap_or(MAX_FIRST_BAND)
    } else {
        MAX_FIRST_BAND
    };
    let low_mix_mode = if joint && config < LOW_MIX_CONFIG_LIMIT {
        Some(config as usize)
    } else {
        None
    };
    Ok((first_band, low_mix_mode))
}

/// One `FrontGain.process` result dictionary.
#[derive(Clone, Debug)]
pub struct FrontGainFrame {
    /// Stereo shaped block handed to the band history, `2 x 16 x 128`.
    pub block: Box<Block>,
    /// Per-band inter-channel difference scores.
    pub scores: [f32; BAND_COUNT],
    /// Tone detector result for the windows this group built.
    pub tone: ToneAnalysis,
    /// Residual block after the overlap synthesis was subtracted.
    pub residual: Box<ShortBands>,
    /// Residual block the previous group produced, the gate input.
    pub gain_window: Box<ShortBands>,
    /// `tone['flags_out']`, the history flags the next group inherits.
    pub flags: i64,
    /// Tone record counts of the previous analysis, channel outer, band inner.
    pub counts: [[i64; BAND_COUNT]; CHANNEL_COUNT],
    /// Gate output per channel: `(flag, scale, ratio)` for all sixteen bands.
    pub gain: [Vec<GainBand>; CHANNEL_COUNT],
}

/// `FrontGain`: PCM block through stereo shaping to the gain preanalysis gate.
#[derive(Clone, Debug)]
pub struct FrontGain {
    rate: i64,
    config: u32,
    stereo: StereoFrontend,
    bands: BandHistoryPipeline,
    prev_tone: Option<ToneAnalysis>,
}

impl FrontGain {
    /// `FrontGain.__init__`, keeping the reference order of lookups.
    pub fn new(rate: i64) -> EncoderResult<Self> {
        let config = config_for(rate)?;
        let (first_band, low_mix_mode) = stereo_config(rate)?;
        let group_state = target_stereo_config(rate)?.group_state;
        Ok(FrontGain {
            rate,
            config,
            stereo: StereoFrontend::with_group_state(first_band, low_mix_mode, group_state)?,
            bands: BandHistoryPipeline::new(rate)?,
            prev_tone: None,
        })
    }

    /// kbps target rate.
    pub fn rate(&self) -> i64 {
        self.rate
    }

    /// `RATE_CONFIG[rate]`, the native configuration index.
    pub fn config(&self) -> u32 {
        self.config
    }

    /// Stereo front end state.
    pub fn stereo(&self) -> &StereoFrontend {
        &self.stereo
    }

    /// Band history state.
    pub fn bands(&self) -> &BandHistoryPipeline {
        &self.bands
    }

    /// The analysis the next frame counts tone records from.
    pub fn previous_tone(&self) -> Option<&ToneAnalysis> {
        self.prev_tone.as_ref()
    }

    /// `process()` with the reference default power producer.
    pub fn process(&mut self, raw: &[u8]) -> EncoderResult<FrontGainFrame> {
        let power: PowerFn<'_> = &POWER_SHORT;
        self.process_with(raw, power)
    }

    /// `process()`: one raw interleaved block, gate decision per channel out.
    ///
    /// 287E61/287E66 copies the shared descriptor and 29D129 consumes the
    /// effective count, so the counts come from the previous analysis only.
    pub fn process_with(
        &mut self,
        raw: &[u8],
        power: PowerFn<'_>,
    ) -> EncoderResult<FrontGainFrame> {
        let frame = self.stereo.process(raw)?;
        let block = frame.bands;
        let scores = frame.scores;
        let BandHistoryFrame {
            result: tone,
            residual,
            gain_window,
            ..
        } = self.bands.process(&block, power)?;
        let mut counts = [[0i64; BAND_COUNT]; CHANNEL_COUNT];
        if let Some(previous) = self.prev_tone.as_ref() {
            for channel in 0..CHANNEL_COUNT {
                for band in 0..BAND_COUNT {
                    counts[channel][band] =
                        i64::try_from(records(Some(previous), channel, band)?.len())
                            .unwrap_or(i64::MAX);
                }
            }
        }
        let flags = tone.flags_out;
        let prior = cleared_prior();
        let mut gain = [Vec::new(), Vec::new()];
        for channel in 0..CHANNEL_COUNT {
            gain[channel] = analyze_gain_windows(
                &gain_window[channel],
                i64::from(self.config),
                flags,
                &counts[channel],
                &prior,
            )?;
        }
        self.prev_tone = Some(tone.clone());
        Ok(FrontGainFrame {
            block,
            scores,
            tone,
            residual,
            gain_window,
            flags,
            counts,
            gain,
        })
    }

    /// `stream()`: every scheduled block of one PCM buffer, in order.
    pub fn stream(&mut self, pcm: &[u8]) -> EncoderResult<Vec<FrontGainFrame>> {
        let mut out = Vec::new();
        for raw in iter_pcm_blocks(pcm)? {
            out.push(self.process(&raw)?);
        }
        Ok(out)
    }
}

/// One `FrontGainR80.process` result: the R79 keys plus the two the subclass adds.
#[derive(Clone, Debug)]
pub struct FrontGainR80Frame {
    /// Everything the R79 front reported.
    pub front: FrontGainFrame,
    /// `geometry(UNIT_COUNT[config], config, flags)`.
    pub geometry: Geometry,
    /// Two frame gain correlation scored over `geometry.corr_bands`.
    pub correlation: GainFrame,
}

/// `FrontGainR80`: R79 front plus the autonomous two frame gain correlation.
#[derive(Clone, Debug)]
pub struct FrontGainR80 {
    front: FrontGain,
    correlation: GainCorrelation,
}

impl FrontGainR80 {
    /// Build both stages for a target rate.
    pub fn new(rate: i64) -> EncoderResult<Self> {
        Ok(FrontGainR80 {
            front: FrontGain::new(rate)?,
            correlation: GainCorrelation::new(rate)?,
        })
    }

    /// The wrapped R79 front.
    pub fn front(&self) -> &FrontGain {
        &self.front
    }

    /// Mutable access to the wrapped R79 front.
    pub fn front_mut(&mut self) -> &mut FrontGain {
        &mut self.front
    }

    /// Correlation state.
    pub fn correlation(&self) -> &GainCorrelation {
        &self.correlation
    }

    /// `process()` with the reference default power producer.
    pub fn process(&mut self, raw: &[u8]) -> EncoderResult<FrontGainR80Frame> {
        let power: PowerFn<'_> = &POWER_SHORT;
        self.process_with(raw, power)
    }

    /// `process()`: R79 output, then the geometry and correlation stage.
    pub fn process_with(
        &mut self,
        raw: &[u8],
        power: PowerFn<'_>,
    ) -> EncoderResult<FrontGainR80Frame> {
        let out = self.front.process_with(raw, power)?;
        let config = self.front.config();
        let units = unit_count(config).ok_or_else(|| key_owned(i64::from(config)))?;
        let shape = geometry(units, i64::from(config), out.flags)?;
        let correlation = self
            .correlation
            .process(&out.residual, Some(shape.corr_bands))?;
        Ok(FrontGainR80Frame {
            front: out,
            geometry: shape,
            correlation,
        })
    }
}
