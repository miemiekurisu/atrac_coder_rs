//! `native_tone_pipeline.py`: R59 normal stereo tone analysis and detection.
//!
//! The module is autonomous from band windows: the caller supplies the
//! 2x16x256 band windows in native order, the rate configuration comes from the
//! ten observed native 0x287be0 entries that [`stream::RATE_CONFIG`] pins, and
//! no native trace or DLL is involved.  Outer PCM scheduling, tone synthesis
//! history and the bitstream stay outside, exactly as the reference docstring
//! states.
//!
//! The reference keyword-only `return_trace=False` has no modelled trace to
//! return, so this port keeps the reference default and never raises one;
//! [`front::analyze_and_detect`] carries the same decision.

use crate::atrac3plus::encoder::config;
use crate::atrac3plus::encoder::dsp::short_fft;
use crate::atrac3plus::encoder::error::{self, EncoderError, EncoderResult};
use crate::atrac3plus::encoder::stream;

use super::activation::{self, PowerFn, ToneActivationState};
use super::allocation;
use super::front;
use super::ToneBands;

/// `native_tone_pipeline.short_power`: `short_power_tail(scalar_fft128(..))`.
///
/// The length guard is the reference `scalar_fft128` one, verbatim; the 65 bin
/// expansion is the already ported [`activation::short_power_tail`].
pub fn short_power(samples: &[f32]) -> EncoderResult<Vec<f32>> {
    let packed: &[f32; short_fft::SIZE128] = samples
        .try_into()
        .map_err(|_| error::value("128 samples required"))?;
    activation::short_power_tail(&short_fft::short_fft128(packed))
}

/// Look up `records[(channel, band)]` in the insertion ordered detector result.
///
/// The reference keeps a dictionary keyed by `(channel, band)`; the port keeps
/// the same insertion order in a vector, so a lookup stays a linear search over
/// unique keys and a miss yields `None` where Python used `dict.get(.., ())`.
pub fn record_slot(
    records: &[allocation::Allocation],
    channel: usize,
    band: usize,
) -> Option<&allocation::Allocation> {
    records
        .iter()
        .find(|slot| slot.channel == channel && slot.band == band)
}

/// One `TonePipeline.analyze` result dictionary.
#[derive(Clone, Debug)]
pub struct ToneAnalysis {
    /// Whether the tone detector reached the allocation stage.
    pub active: bool,
    /// `int(active)`: the literal mode the wave synthesis has to use.
    pub amp_mode: i64,
    /// `active and self.config >= 13`: two channel encoding gate.
    pub enabled: bool,
    /// Shared band flags, absent on an early reject.
    pub shared: Option<[i64; super::BAND_COUNT]>,
    /// Invert band flags.
    pub invert: [i64; super::BAND_COUNT],
    /// Binary per channel decisions, absent on an early reject.
    pub decisions: Option<[i64; 2]>,
    /// `(history_flags & 15) << 1` handed to the activation state.
    pub flags_in: i64,
    /// Flags the activation state returned, kept as the next history.
    pub flags_out: i64,
    /// Detector records per active band window, in dictionary insertion order.
    pub records: Vec<allocation::Allocation>,
}

/// `native_tone_pipeline.TonePipeline`: four bit history plus the detector.
#[derive(Clone, Debug)]
pub struct TonePipeline {
    /// Target rate in kbps.
    pub rate: i64,
    /// `RATE_CONFIG[rate]`, the codec configuration index.
    pub config: i64,
    /// Four bit history carried between frames.
    pub history_flags: i64,
    /// Selected tonal detector group state.
    pub group_state: i64,
    /// Three bank invert history.
    pub state: ToneActivationState,
}

impl TonePipeline {
    /// `TonePipeline.__init__`.
    pub fn new(rate: i64) -> EncoderResult<Self> {
        // `rate not in RATE_CONFIG` and `RATE_CONFIG[rate]` in one lookup.
        let Some(mode) = u32::try_from(rate).ok().and_then(stream::rate_mode) else {
            return Err(error::value("unverified stereo rate"));
        };
        let group_state = config::target_stereo_config(rate)?.group_state;
        if group_state != 2 {
            return Err(EncoderError::Unported("alternate tonal detector 0x2841e0"));
        }
        Ok(TonePipeline {
            rate,
            config: i64::from(mode),
            history_flags: 0,
            group_state,
            state: ToneActivationState::new(),
        })
    }

    /// 0x26eb46..0x26eb51 plus 0x287d00..0x287d4d: one frame of tone analysis.
    ///
    /// Normal stereo uses a four bit history, two channel encoding requires a
    /// configuration of at least 13, and the history gate produces `amp_mode`.
    /// Only `active` with a stereo configuration reaches the detector
    /// allocation, in literal mode 1.
    pub fn analyze(
        &mut self,
        bands: &ToneBands,
        power_fn: PowerFn<'_>,
    ) -> EncoderResult<ToneAnalysis> {
        let flags = (self.history_flags & 15) << 1;
        let outcome = self.state.analyze(bands, flags, power_fn)?;
        self.history_flags = outcome.updated;
        let enabled = outcome.active && self.config >= 13;
        let records = if enabled {
            // An early reject clears `active`, so a live detector always owns
            // its stereo flags.  The reference would raise
            // `TypeError: NoneType object is not subscriptable` here.
            let shared = outcome
                .shared
                .ok_or_else(|| EncoderError::Type("\'NoneType\' object is not subscriptable"))?;
            front::analyze_and_detect(bands, &shared, &outcome.invert, self.config, outcome.active)?
        } else {
            Vec::new()
        };
        Ok(ToneAnalysis {
            active: outcome.active,
            amp_mode: i64::from(u8::from(outcome.active)),
            enabled,
            shared: outcome.shared,
            invert: outcome.invert,
            decisions: outcome.decisions,
            flags_in: flags,
            flags_out: outcome.updated,
            records,
        })
    }
}
