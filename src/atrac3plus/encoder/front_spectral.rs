//! Port of front_spectral_r81.py: the PCM to spectral analysis boundary.
//!
//! R81 is the R80 MDCT front plus the three stateful spectral stages the
//! allocation backend needs: the hysteretic secondary-window swap decision, the
//! temporal metric average, and the scale factor history the seed stage reads.
//! Like the reference this is *not* a complete encoder, it emits no frame
//! payload.
//!
//! Semantics reproduced verbatim:
//!
//! * `self.swap_state` is a second, independent [`SwapState`].  The gain
//!   scheduler already keeps its own (`window_swap`), and R81's history starts
//!   from zero, so the two never share decisions.
//! * `SpectralMetricState(32)` fixes the stored history at 32 cells while the
//!   frame is scored over `s['units']`, so the metric fold uses an explicit
//!   cell count rather than the state default.
//! * `sf` splices the secondary scale factors over the head of the main ones;
//!   the row that gets written back into the history is built *before* the
//!   history is spliced, so a frame sees the previous frame's levels.
//! * `self.sf_history[k][:units] = sf[k]` is a Python slice assignment, not an
//!   overwrite: a row of a different length would resize the history, so this
//!   uses [`Vec::splice`] with the same clamping.
//! * `(x + y + 1) // 2` is floor division on the signed scale factors, done in
//!   wide arithmetic because the reference has unbounded integers.
//! * `out['flags']` is the scalar history flag from the R79 front
//!   (front_gain_r79.py:36 `flags=tone['flags_out']`), not the per-band
//!   `mdct_window_flags` grid.
//!
//! Reference:
//! `ATRAC3plus_R179_Metadata_M1/R179_final_audit/candidate/front_spectral_r81.py`.

use crate::atrac3plus::encoder::config::CodecControls;
use crate::atrac3plus::encoder::dsp::gain_correlation::rate_config;
use crate::atrac3plus::encoder::dsp::spectral::metric::SpectralMetricState;
use crate::atrac3plus::encoder::dsp::spectral::post::{spectral_post, Record, SwapBand, SwapState};
use crate::atrac3plus::encoder::dsp::spectral::score::level_from_metric;
use crate::atrac3plus::encoder::error::{key_owned, value, EncoderResult};
use crate::atrac3plus::encoder::front_gain::stereo_config;
use crate::atrac3plus::encoder::front_mdct::{FrontMdctFrame, FrontMdctR80, Spectra};

/// Cells `SpectralMetricState(32)` stores and the scale factor history keeps.
pub const METRIC_CELLS: usize = 32;

/// The `out['spectral']` value: the [`spectral_post`] record plus the six keys
/// `front_spectral_r81.py:23` adds.
#[derive(Clone, Debug)]
pub struct SpectralReport {
    /// `s` before the update: rows, scale factors, units and the swap vector.
    pub record: Record,
    /// `metric`: this frame's metric, truncated to the coded unit count.
    pub metric: [Vec<f32>; 2],
    /// `metric_average`: the metric folded with the stored frame.
    pub metric_average: [Vec<f32>; 2],
    /// `swap_next`: the swap decisions the next frame inherits.
    pub swap_next: Vec<i64>,
    /// `score_history_sf`: this frame's levels averaged with the stored ones.
    pub score_history_sf: [Vec<i64>; 2],
    /// `score_mean`: the mean metric each channel's level came from.
    pub score_mean: [f32; 2],
    /// `score_level`: the ladder level the score stage selected.
    pub score_level: [i64; 2],
}

/// One `FrontSpectralR81.process` result: the R80 MDCT frame plus `spectral`.
#[derive(Clone, Debug)]
pub struct FrontSpectralFrame {
    /// Everything `super().process(raw)` reported.
    pub mdct: FrontMdctFrame,
    /// `out['spectral']`.
    pub spectral: SpectralReport,
}

/// `spectral_post` takes band rows as slices of slices; the MDCT frame stores
/// them as fixed spectra, so borrow one pointer row per channel.
fn row_ptrs(spectra: &Spectra) -> [Vec<&[f32]>; 2] {
    [
        spectra.0.iter().map(|row| row.as_slice()).collect(),
        spectra.1.iter().map(|row| row.as_slice()).collect(),
    ]
}

/// `FrontSpectralR81`: front_spectral_r81.py:12.
#[derive(Clone, Debug)]
pub struct FrontSpectralR81 {
    /// `super()`: the R80 MDCT front.
    mdct: FrontMdctR80,
    /// `self.rate`, needed again for the score stage.
    rate: i64,
    /// `self.swap_state`: this stage's own swap history.
    swap_state: SwapState,
    /// `self.metric_state`: the temporal metric average.
    metric_state: SpectralMetricState,
    /// `self.sf_history`: levels per channel, 32 cells each.
    sf_history: [Vec<i64>; 2],
}

impl FrontSpectralR81 {
    /// `FrontSpectralR81.__init__`: front_spectral_r81.py:13-14.
    pub fn new(rate: i64) -> EncoderResult<Self> {
        Ok(FrontSpectralR81 {
            // super().__init__(rate)
            mdct: FrontMdctR80::new(rate)?,
            rate,
            // self.swap_state=SwapState(rate)
            swap_state: SwapState::new(rate)?,
            // self.metric_state=SpectralMetricState(32)
            metric_state: SpectralMetricState::new(METRIC_CELLS),
            // self.sf_history=[[0]*32 for _ in range(2)]
            sf_history: [vec![0; METRIC_CELLS], vec![0; METRIC_CELLS]],
        })
    }

    /// The bitrate this stage was built for.
    pub fn rate(&self) -> i64 {
        self.rate
    }

    /// Stored scale factor levels, as the seed stage will see them.
    pub fn sf_history(&self) -> &[Vec<i64>; 2] {
        &self.sf_history
    }

    /// `self.codec_controls`: the group controls inherited from the gain
    /// scheduler through the MDCT stage.
    pub fn codec_controls(&self) -> CodecControls {
        self.mdct.codec_controls()
    }

    /// `FrontSpectralR81.process`: front_spectral_r81.py:15-24.
    pub fn process(&mut self, raw: &[u8]) -> EncoderResult<FrontSpectralFrame> {
        // out=super().process(raw)
        let out = self.mdct.process(raw)?;
        // old,new=self.swap_state.process(out['gain_correlation'])
        // The reference reads each detail as (_,sums,_,score), so only the
        // folded sums and the score reach the swap test.
        let details: Vec<SwapBand> = out
            .gain
            .front
            .correlation
            .details
            .iter()
            .map(|entry| SwapBand {
                left: entry.sums.left,
                right: entry.sums.right,
                score: entry.score,
            })
            .collect();
        let (old, new) = self.swap_state.process(&details)?;
        // s=spectral_post(out['mdct_primary'],out['mdct_secondary'],self.rate,
        //                 old,out['flags'],out['geometry'])
        let primary = row_ptrs(&out.mdct_primary);
        let secondary = row_ptrs(&out.mdct_secondary);
        let flags = out.gain.front.front.flags;
        let s = spectral_post(
            [primary[0].as_slice(), primary[1].as_slice()],
            [secondary[0].as_slice(), secondary[1].as_slice()],
            self.rate,
            &old,
            flags,
            Some(out.gain.front.geometry),
        )?;
        // current,average=self.metric_state.process(s['raw'],s['units'])
        let (current, average) = self
            .metric_state
            .process_with([s.raw[0].as_slice(), s.raw[1].as_slice()], s.units)?;
        // sf=[s['aux_levels'][k]+s['sf'][k][len(s['aux_levels'][k]):]
        //     for k in range(2)]
        let mut levels: [Vec<i64>; 2] = [Vec::new(), Vec::new()];
        for channel in 0..2 {
            let head = s.aux_levels[channel]
                .len()
                .min(s.scale_factors[channel].len());
            let mut row = s.aux_levels[channel].clone();
            row.extend_from_slice(&s.scale_factors[channel][head..]);
            levels[channel] = row;
        }
        // hist=tuple(tuple((x+y+1)//2 for x,y in zip(sf[k],self.sf_history[k]))
        //     for k in range(2))
        // The average is taken against the stored frame, before L21 replaces it.
        let mut score_history_sf: [Vec<i64>; 2] = [Vec::new(), Vec::new()];
        for channel in 0..2 {
            let reach = levels[channel].len().min(self.sf_history[channel].len());
            let mut row = Vec::with_capacity(reach);
            for cell in 0..reach {
                let total = i128::from(levels[channel][cell])
                    + i128::from(self.sf_history[channel][cell])
                    + 1;
                let floor = total.div_euclid(2);
                row.push(i64::try_from(floor).map_err(|_| value("scale factor level range"))?);
            }
            score_history_sf[channel] = row;
        }
        // for k in range(2):self.sf_history[k][:s['units']]=sf[k]
        for channel in 0..2 {
            let stop = s.units.min(self.sf_history[channel].len());
            self.sf_history[channel].splice(..stop, levels[channel].iter().copied());
        }
        // score=tuple(level_from_metric(RATE_CONFIG[self.rate],
        //     stereo_config(self.rate)[0],out['flags'],a) for a in average)
        let mode = i64::from(rate_config(self.rate).ok_or_else(|| key_owned(self.rate))?);
        let cutoff = stereo_config(self.rate)?.0;
        let mut score_mean = [0.0f32; 2];
        let mut score_level = [0i64; 2];
        for channel in 0..2 {
            let (mean, level) = level_from_metric(mode, cutoff, flags, &average[channel])?;
            score_mean[channel] = mean;
            score_level[channel] = level;
        }
        // s.update(metric=current,metric_average=average,swap_next=new,
        //     score_history_sf=hist,score_mean=...,score_level=...)
        // out['spectral']=s
        let spectral = SpectralReport {
            record: s,
            metric: current,
            metric_average: average,
            swap_next: new,
            score_history_sf,
            score_mean,
            score_level,
        };
        Ok(FrontSpectralFrame {
            mdct: out,
            spectral,
        })
    }
}
