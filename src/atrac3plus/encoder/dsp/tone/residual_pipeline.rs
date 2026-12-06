//! `native_tone_residual_pipeline.py`: R60 connect the R59 detector to the
//! 128 sample overlap synthesis.
//!
//! One call per native band window, in stream order.  The caller still supplies
//! the 2x16x256 windows and PCM scheduling stays separate.  The overlap uses the
//! leading 128 samples of each window, `x[:128]`, and the reference dictionary
//! of changes is carried in a vector so the band outer / channel inner insertion
//! order stays observable.

use crate::atrac3plus::encoder::error::{EncoderError, EncoderResult};

use super::activation::PowerFn;
use super::pipeline::{self, ToneAnalysis, TonePipeline};
use super::quant;
use super::residual::{self, subtract_component, tone_component};
use super::{ToneBands, BAND_COUNT, SHORT_SAMPLES};

/// One 128 sample residual row per band, one channel.
pub type ShortChannel = [[f32; SHORT_SAMPLES]; BAND_COUNT];
/// Both channels of 128 sample residual rows: the synthesised overlap has been
/// removed from the leading half of every band window.
pub type ShortBands = [ShortChannel; 2];

/// One `(channel, band)` slot the overlap actually changed.
#[derive(Clone, Debug)]
pub struct ResidualChange {
    /// Records carried over from the previous frame.
    pub old: Vec<quant::Record>,
    /// Records detected in this frame.
    pub new: Vec<quant::Record>,
    /// Invert flag the previous frame used for this band.
    pub previous_invert: bool,
    /// Invert flag this frame uses for this band.
    pub current_invert: bool,
    /// Synthesised overlap.
    pub wave: [f32; SHORT_SAMPLES],
    /// Window minus overlap, the reference `y`.
    pub subtracted: [f32; SHORT_SAMPLES],
}

/// `ToneResidualPipeline`: detector state plus the previous frame analysis.
#[derive(Clone, Debug)]
pub struct ToneResidualPipeline {
    /// Frame to frame tone detector.
    pub detector: TonePipeline,
    /// Previous frame analysis, absent before the first window.
    pub previous: Option<ToneAnalysis>,
}

/// `ToneResidualPipeline.records`: the merged window key owns a shared band.
pub fn records(
    result: Option<&ToneAnalysis>,
    channel: usize,
    band: usize,
) -> EncoderResult<Vec<quant::Record>> {
    let Some(analysis) = result else {
        return Ok(Vec::new());
    };
    if !analysis.enabled {
        return Ok(Vec::new());
    }
    // `enabled` implies `active`, and an early reject clears both, so the stereo
    // flags are present whenever the reference would subscript them.
    let shared = analysis
        .shared
        .ok_or_else(|| EncoderError::Type("\'NoneType\' object is not subscriptable"))?;
    let key = if shared[band] != 0 { 0 } else { channel };
    Ok(pipeline::record_slot(&analysis.records, key, band)
        .map(|slot| slot.tones.clone())
        .unwrap_or_default())
}

/// `ToneResidualPipeline.invert`.
///
/// The reference also guards `result['invert'] is not None`; the activation
/// state always returns a full band row, so that test is structurally true.
pub fn invert(result: Option<&ToneAnalysis>, band: usize) -> bool {
    result.is_some_and(|analysis| analysis.invert[band] != 0)
}

impl ToneResidualPipeline {
    /// `ToneResidualPipeline.__init__`.
    pub fn new(rate: i64) -> EncoderResult<Self> {
        Ok(ToneResidualPipeline {
            detector: TonePipeline::new(rate)?,
            previous: None,
        })
    }

    /// One native band window: analyse, then subtract the overlap synthesis of
    /// every band whose tone records moved.
    pub fn process(
        &mut self,
        bands: &ToneBands,
        power: PowerFn<'_>,
    ) -> EncoderResult<(
        ToneAnalysis,
        ShortBands,
        Vec<((usize, usize), ResidualChange)>,
    )> {
        let current = self.detector.analyze(bands, power)?;
        let mut output: ShortBands = bands.map(|channel| {
            channel.map(|window| {
                let mut half = [0.0f32; SHORT_SAMPLES];
                half.copy_from_slice(&window[..SHORT_SAMPLES]);
                half
            })
        });
        let mut changes: Vec<((usize, usize), ResidualChange)> = Vec::new();
        for band in 0..BAND_COUNT {
            for channel in 0..2 {
                let old = records(self.previous.as_ref(), channel, band)?;
                let new = records(Some(&current), channel, band)?;
                if old.is_empty() && new.is_empty() {
                    continue;
                }
                let previous_invert = invert(self.previous.as_ref(), band);
                let current_invert = invert(Some(&current), band);
                let wave = tone_component(
                    &residual::waves_from_records(&old),
                    &residual::waves_from_records(&new),
                    i64::try_from(channel).unwrap_or(-1),
                    previous_invert,
                    current_invert,
                )?;
                let subtracted = subtract_component(&output[channel][band], &wave)?;
                output[channel][band] = subtracted;
                changes.push((
                    (channel, band),
                    ResidualChange {
                        old,
                        new,
                        previous_invert,
                        current_invert,
                        wave,
                        subtracted,
                    },
                ));
            }
        }
        self.previous = Some(current.clone());
        Ok((current, output, changes))
    }
}
