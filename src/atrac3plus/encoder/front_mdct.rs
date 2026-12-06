//! `front_mdct_r80.py`: autonomous PCM through the raw main/secondary MDCT
//! spectra.
//!
//! R84 admits all ten rates; the exceptional pre-sync cases stay open in the
//! reference, and this is not an encoder bitstream API either.  The stage adds
//! four keys on top of the R80 gain scheduler frame: the ordered transform
//! events, the primary spectrum grid, the secondary spectrum grid (falling back
//! to the primary where no second window was scheduled) and the window flags it
//! passed down.
//!
//! Reference:
//! `ATRAC3plus_R179_Metadata_M1/R179_final_audit/candidate/front_mdct_r80.py`.

use std::collections::BTreeMap;

use crate::atrac3plus::encoder::config::CodecControls;
use crate::atrac3plus::encoder::dsp::mdct::SPECTRUM;
use crate::atrac3plus::encoder::error::{value, EncoderResult};
use crate::atrac3plus::encoder::gain_scheduler::{GainSchedulerFrame, GainSchedulerR80};
use crate::atrac3plus::encoder::mdct_schedule::{MdctEvent, MdctStage, CHANNELS};

/// `primary`/`secondary`: a 2 x `geometry.bands` grid of spectra, one row per
/// channel (`front_mdct_r80.py:18-19`).
pub type Spectra = (Vec<[f32; SPECTRUM]>, Vec<[f32; SPECTRUM]>);

/// One frame: the gain scheduler report plus the `out.update(...)` keys
/// (`front_mdct_r80.py:20`).
#[derive(Clone, Debug)]
pub struct FrontMdctFrame {
    /// Everything `super().process(raw)` reported.
    pub gain: GainSchedulerFrame,
    /// `mdct_events`: the ordered `(ch,b,sec,x,y,h)` transforms.
    pub mdct_events: Vec<MdctEvent>,
    /// `mdct_primary`: `spec[ch,b,False]`.
    pub mdct_primary: Spectra,
    /// `mdct_secondary`: `spec.get((ch,b,True), primary[ch][b])`.
    pub mdct_secondary: Spectra,
    /// `mdct_window_flags`: `g[0]` of every gain band, per channel.
    pub mdct_window_flags: [Vec<i64>; CHANNELS],
}

/// `FrontMdctR80`: front_mdct_r80.py:8.
#[derive(Clone, Debug)]
pub struct FrontMdctR80 {
    /// `super()`: the R80 gain scheduler.
    scheduler: GainSchedulerR80,
    /// `self.mdct_stage`.
    mdct_stage: MdctStage,
}

impl FrontMdctR80 {
    /// `FrontMdctR80.__init__`: front_mdct_r80.py:9.
    pub fn new(rate: i64) -> EncoderResult<Self> {
        Ok(FrontMdctR80 {
            scheduler: GainSchedulerR80::new(rate)?,
            mdct_stage: MdctStage::new(rate),
        })
    }

    /// `self.codec_controls`, inherited unchanged from the gain scheduler.
    pub fn codec_controls(&self) -> CodecControls {
        self.scheduler.codec_controls()
    }

    /// `FrontMdctR80.process`: front_mdct_r80.py:11.
    pub fn process(&mut self, raw: &[u8]) -> EncoderResult<FrontMdctFrame> {
        // out=super().process(raw)
        let out = self.scheduler.process(raw)?;
        // flags=tuple(tuple(g[0] for g in ch) for ch in out['gain'])
        let flags: [Vec<i64>; CHANNELS] = std::array::from_fn(|channel| {
            out.front.front.gain[channel]
                .iter()
                .map(|g| g.flag)
                .collect()
        });
        // events=self.mdct_stage.process(out['gain_window'],out['gain_records'],
        //     out['gain_previous'],flags,out['geometry'].bands)
        let events = self.mdct_stage.process(
            &out.front.front.gain_window,
            &out.gain_records,
            &out.gain_previous,
            &flags,
            Some(out.front.geometry.bands),
        )?;
        // spec={(ch,b,sec):y for ch,b,sec,x,y,h in events};n=out['geometry'].bands
        let mut spec: BTreeMap<(usize, usize, bool), [f32; SPECTRUM]> = BTreeMap::new();
        for event in &events {
            spec.insert((event.channel, event.band, event.secondary), event.spectrum);
        }
        let bands = out.front.geometry.bands;
        let mut primary: [Vec<[f32; SPECTRUM]>; CHANNELS] = [Vec::new(), Vec::new()];
        let mut secondary: [Vec<[f32; SPECTRUM]>; CHANNELS] = [Vec::new(), Vec::new()];
        for channel in 0..CHANNELS {
            for band in 0..bands {
                // primary[tuple]=spec[ch,b,False] -- a missing key is a KeyError.
                let main = *spec
                    .get(&(channel, band, false))
                    .ok_or_else(|| value("mdct primary spectrum missing"))?;
                primary[channel].push(main);
                // secondary[tuple]=spec.get((ch,b,True),primary[ch][b])
                let alternate = spec.get(&(channel, band, true)).copied().unwrap_or(main);
                secondary[channel].push(alternate);
            }
        }
        // out.update(mdct_events=...,mdct_primary=...,mdct_secondary=...,
        //            mdct_window_flags=flags)
        Ok(FrontMdctFrame {
            mdct_events: events,
            mdct_primary: (
                std::mem::take(&mut primary[0]),
                std::mem::take(&mut primary[1]),
            ),
            mdct_secondary: (
                std::mem::take(&mut secondary[0]),
                std::mem::take(&mut secondary[1]),
            ),
            mdct_window_flags: flags,
            gain: out,
        })
    }
}
