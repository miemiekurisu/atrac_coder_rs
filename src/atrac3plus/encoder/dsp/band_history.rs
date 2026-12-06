//! Port of native_band_history.py: R62 block to tone/residual scheduling.
//!
//! Input is an already stereo processed 2x16x128 PQF block, one call per 2048
//! sample stereo group.  Upstream EOF handling and stereo activation stay
//! outside this type.  `gain_window` is the *older* residual block, i.e. the
//! residual the previous group synthesised, not a complete gain detector output.
//!
//! Reference semantics reproduced bit for bit:
//!
//! * a tone window is the previous block half followed by the current half, so
//!   band history is exactly one group deep;
//! * the first group sees an all zero `previous` and an all zero `gain_window`;
//! * `group` counts accepted groups and never resets.

use super::gain_pipeline::GainWindows;
use super::tone::activation::PowerFn;
use super::tone::pipeline::ToneAnalysis;
use super::tone::residual_pipeline::{ResidualChange, ShortBands, ToneResidualPipeline};
use super::tone::{ToneBands, BAND_COUNT, BAND_SAMPLES, SHORT_SAMPLES};
use crate::atrac3plus::encoder::error::EncoderResult;

/// Stereo channels in one block, the `range(2)` of the reference `ZERO`.
pub const CHANNELS: usize = 2;

/// One stereo PQF band block: `2 x 16 x 128`, the shape `process()` accepts.
pub type Block = [GainWindows; CHANNELS];

/// `ZERO`: the all zero 2x16x128 block both histories start from.
pub fn zero_block() -> Block {
    [[[0.0f32; SHORT_SAMPLES]; BAND_COUNT]; CHANNELS]
}

/// One group: the windows the detector saw plus what the overlap left behind.
#[derive(Clone, Debug)]
pub struct BandHistoryFrame {
    /// 2x16x256 tone windows, previous half then current half.
    pub windows: Box<ToneBands>,
    /// Tone detector result for these windows.
    pub result: ToneAnalysis,
    /// Residual block after the overlap synthesis was subtracted.
    pub residual: Box<ShortBands>,
    /// Bands the overlap actually changed, in band outer / channel inner order.
    pub changes: Vec<((usize, usize), ResidualChange)>,
    /// Residual block the *previous* group produced, the gain stage input.
    pub gain_window: Box<ShortBands>,
}

/// `BandHistoryPipeline`: observed block to tone/residual gain window scheduling.
#[derive(Clone, Debug)]
pub struct BandHistoryPipeline {
    /// Detector plus overlap synthesis state.
    pub tone: ToneResidualPipeline,
    previous: Box<Block>,
    pending: Box<ShortBands>,
    /// Groups accepted so far.
    pub group: i64,
}

impl BandHistoryPipeline {
    /// `BandHistoryPipeline.__init__`.
    pub fn new(rate: i64) -> EncoderResult<Self> {
        Ok(BandHistoryPipeline {
            tone: ToneResidualPipeline::new(rate)?,
            previous: Box::new(zero_block()),
            pending: Box::new(zero_block()),
            group: 0,
        })
    }

    /// `process()`: one 2048 sample stereo group.
    ///
    /// The reference validates the 2x16x128 shape at runtime; here the shapes are
    /// types, so the `expected 2x16x128 band block` rejection cannot occur.
    pub fn process(
        &mut self,
        block: &Block,
        power: PowerFn<'_>,
    ) -> EncoderResult<BandHistoryFrame> {
        let mut windows: Box<ToneBands> =
            Box::new([[([0.0f32; BAND_SAMPLES]); BAND_COUNT]; CHANNELS]);
        for (channel, (previous, current)) in self.previous.iter().zip(block).enumerate() {
            for (band, (before, now)) in previous.iter().zip(current).enumerate() {
                let window = &mut windows[channel][band];
                window[..SHORT_SAMPLES].copy_from_slice(before);
                window[SHORT_SAMPLES..].copy_from_slice(now);
            }
        }
        let (result, residual, changes) = self.tone.process(&windows, power)?;
        // `self.pending=residual` and `'residual':residual` bind the very same
        // list on both sides, so the frame and the pipeline share one heap
        // buffer; cloning the `Box` publishes that shared value without any
        // stage being able to mutate the copy the other one kept.
        let residual = Box::new(residual);
        let gain_window = std::mem::replace(&mut self.pending, residual.clone());
        self.previous = Box::new(*block);
        self.group += 1;
        Ok(BandHistoryFrame {
            windows,
            result,
            residual,
            changes,
            gain_window,
        })
    }
}
