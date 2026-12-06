//! `mdct_schedule_r80.py`: the native 296874..296aac MDCT schedule.
//!
//! The main (primary) transform runs over every active subband.  The secondary
//! transform runs over the first two subbands only, and only when the current
//! or the previous gain record of that slot is nonempty -- the state the
//! reference observed for normal stereo type 2.  Where the secondary stage is
//! skipped the reference copies the primary spectrum *and* the primary history
//! instead of running a second transform, which is what keeps the second
//! window phase continuous with the first.
//!
//! Reference:
//! `ATRAC3plus_R179_Metadata_M1/R179_final_audit/candidate/mdct_schedule_r80.py`.
//! Window flags are supplied explicitly by the caller, exactly as in the
//! reference ("Window flags explicitly supplied until pre-sync proof").

use std::collections::BTreeMap;

use crate::atrac3plus::encoder::dsp::encoder_gain::gain_mdct;
use crate::atrac3plus::encoder::dsp::gain_candidates::{cell_get, Cells};
use crate::atrac3plus::encoder::dsp::gain_correlation::band_count;
use crate::atrac3plus::encoder::dsp::gain_pre_sync_peak::{Records, StereoRecords};
use crate::atrac3plus::encoder::dsp::mdct::{HISTORY, SAMPLES, SPECTRUM};
use crate::atrac3plus::encoder::dsp::tone::residual_pipeline::ShortBands;
use crate::atrac3plus::encoder::dsp::tone::SHORT_SAMPLES;
use crate::atrac3plus::encoder::error::{index_owned, value, EncoderResult};

/// `z=(0.,)*64`: the history a band slot starts from (L26).
pub const ZERO_HISTORY: [f32; HISTORY] = [0.0; HISTORY];
/// `range(2)` in `plan` and `process`: the channel count of type 2 (L17, L27).
pub const CHANNELS: usize = 2;
/// `range(2)` of the secondary loop: only the first two bands qualify (L18, L34).
pub const SECONDARY_BANDS: usize = 2;
/// `g[0]`: the gain point count that sizes both record slices (L28).
const COUNT_CELL: i64 = 0;
/// `g[1:1+cnt]`: the first gain position cell (L29).
const POSITION_BASE: i64 = 1;
/// `g[8:8+cnt]`: the first gain level cell (L29).
const LEVEL_BASE: i64 = 8;

// `history(64) + band window(128) + zeros(64)` is the whole 256 sample input.
const _: () = assert!(HISTORY + SHORT_SAMPLES + HISTORY == SAMPLES);

/// One `(channel, band, secondary)` transform: the reference event tuple
/// `(ch,b,sec,x,y,h)` (L30, L36).
#[derive(Clone, Debug)]
pub struct MdctEvent {
    /// The `ch` component.
    pub channel: usize,
    /// The `b` component.
    pub band: usize,
    /// The `sec` component: `true` for a secondary window.
    pub secondary: bool,
    /// `x`, the 256 sample overlap input actually transformed.
    pub input: [f32; SAMPLES],
    /// `y`, the 128 cell spectrum.
    pub spectrum: [f32; SPECTRUM],
    /// `h`, the 64 word history the next frame of this slot inherits.
    pub history: [f32; HISTORY],
}

/// CPython `[start:stop]` on a gain record: a negative bound adds the length,
/// both bounds clamp to `[0, len]`, and an inverted range yields the empty
/// window.  Same rule as `dsp::gain_schedule::py_window`, which is private and
/// typed for the `f64` working domain; this is the `[i64]` cell variant.
fn cells_window(values: &[i64], start: i64, stop: i64) -> &[i64] {
    let length = i64::try_from(values.len()).unwrap_or(i64::MAX);
    let clamp = |index: i64| {
        let index = if index < 0 { index + length } else { index };
        index.clamp(0, length)
    };
    let first = clamp(start);
    let last = clamp(stop).max(first);
    &values[first as usize..last as usize]
}

/// `current[0]`/`previous[0]` of one band slot.
fn band_record(side: &StereoRecords, channel: usize, band: usize) -> EncoderResult<&Cells> {
    let rows: &Records = match channel {
        0 => &side.0,
        1 => &side.1,
        _ => return Err(index_owned("mdct channel index out of range".to_owned())),
    };
    rows.get(band)
        .ok_or_else(|| index_owned("mdct band index out of range".to_owned()))
}

/// `bands[ch][b]`: the 128 sample gain window of one band slot.
fn band_window(
    bands: &ShortBands,
    channel: usize,
    band: usize,
) -> EncoderResult<&[f32; SHORT_SAMPLES]> {
    bands
        .get(channel)
        .and_then(|rows| rows.get(band))
        .ok_or_else(|| index_owned("mdct gain window index out of range".to_owned()))
}

/// `window_flags[ch][b]`: the gain window flag handed to `gain_mdct`.
fn window_flag(flags: &[Vec<i64>], channel: usize, band: usize) -> EncoderResult<i64> {
    flags
        .get(channel)
        .and_then(|row| row.get(band))
        .copied()
        .ok_or_else(|| index_owned("mdct window flag index out of range".to_owned()))
}

/// `self.<stage>.get(k,z)+bands[ch][b]+z`: history, band window and the trailing
/// zero pad concatenated into the 256 sample MDCT input (L29, L36).  Plain
/// concatenation, so no rounding happens here.
fn mdct_input(history: &[f32; HISTORY], band: &[f32; SHORT_SAMPLES]) -> [f32; SAMPLES] {
    let mut input = [0.0f32; SAMPLES];
    input[..HISTORY].copy_from_slice(history);
    input[HISTORY..HISTORY + SHORT_SAMPLES].copy_from_slice(band);
    input
}

/// `secondary_needed`: mdct_schedule_r80.py:8.
///
/// 296989/296994: when both gain counts are zero the caller copies the primary
/// spectra and history instead of scheduling a second window.
pub fn secondary_needed(current: &Cells, previous: &Cells) -> EncoderResult<bool> {
    Ok(cell_get(current, COUNT_CELL)? != 0 || cell_get(previous, COUNT_CELL)? != 0)
}

/// `plan`: mdct_schedule_r80.py:12.
///
/// 29683e uses `band_count(rate)` for the other native types; type 2 uses two
/// secondary bands.  The tuple order (channel outer, primary band inner, then
/// the needed secondary bands) is the native scheduling order.
pub fn plan(
    rate: i64,
    current: &StereoRecords,
    previous: &StereoRecords,
) -> EncoderResult<Vec<(usize, usize, bool)>> {
    let count = band_count(rate)?;
    let mut out = Vec::new();
    for channel in 0..CHANNELS {
        for band in 0..count {
            out.push((channel, band, false));
        }
        for band in 0..SECONDARY_BANDS {
            if secondary_needed(
                band_record(current, channel, band)?,
                band_record(previous, channel, band)?,
            )? {
                out.push((channel, band, true));
            }
        }
    }
    Ok(out)
}

/// `MdctStage`: mdct_schedule_r80.py:21.
///
/// The two `dict`s keyed by `(channel, band)` become ordered maps; only
/// `get`/`insert` are used by the reference, so the map choice adds no
/// behaviour.
#[derive(Clone, Debug)]
pub struct MdctStage {
    /// `self.rate`.
    rate: i64,
    /// `self.primary`.
    primary: BTreeMap<(usize, usize), [f32; HISTORY]>,
    /// `self.secondary`.
    secondary: BTreeMap<(usize, usize), [f32; HISTORY]>,
}

impl MdctStage {
    /// `MdctStage.__init__`: mdct_schedule_r80.py:22.
    pub fn new(rate: i64) -> Self {
        MdctStage {
            rate,
            primary: BTreeMap::new(),
            secondary: BTreeMap::new(),
        }
    }

    /// The bitrate this stage was built for.
    pub fn rate(&self) -> i64 {
        self.rate
    }

    /// `MdctStage.process`: mdct_schedule_r80.py:25.
    ///
    /// `n` defaults to `band_count(self.rate)`; the R80 front passes
    /// `geometry.bands`, which is the extended-subband count.
    pub fn process(
        &mut self,
        bands: &ShortBands,
        current: &StereoRecords,
        previous: &StereoRecords,
        window_flags: &[Vec<i64>],
        n: Option<usize>,
    ) -> EncoderResult<Vec<MdctEvent>> {
        let count = n.unwrap_or(band_count(self.rate)?);
        let mut out = Vec::new();
        for channel in 0..CHANNELS {
            for band in 0..count {
                // k=ch,b;g=current[ch][b];cnt=g[0]
                let record = band_record(current, channel, band)?;
                let total = cell_get(record, COUNT_CELL)?;
                // x=self.primary.get(k,z)+bands[ch][b]+z
                let history = self
                    .primary
                    .get(&(channel, band))
                    .copied()
                    .unwrap_or(ZERO_HISTORY);
                let input = mdct_input(&history, band_window(bands, channel, band)?);
                // y,h=gain_mdct(x,g[1:1+cnt],g[8:8+cnt],window_flags[ch][b],b%2)
                let positions = cells_window(record, POSITION_BASE, POSITION_BASE + total);
                let levels = cells_window(record, LEVEL_BASE, LEVEL_BASE + total);
                let (spectrum, history) = gain_mdct(
                    &input,
                    positions,
                    levels,
                    window_flag(window_flags, channel, band)?,
                    (band % 2) as i64,
                )?;
                // self.primary[k]=h;out.append((ch,b,False,x,y,h))
                self.primary.insert((channel, band), history);
                out.push(MdctEvent {
                    channel,
                    band,
                    secondary: false,
                    input,
                    spectrum,
                    history,
                });
            }
            for band in 0..SECONDARY_BANDS {
                if !secondary_needed(
                    band_record(current, channel, band)?,
                    band_record(previous, channel, band)?,
                )? {
                    // self.secondary[k]=self.primary[k]
                    let copied = *self
                        .primary
                        .get(&(channel, band))
                        .ok_or_else(|| value("mdct primary history missing"))?;
                    self.secondary.insert((channel, band), copied);
                    continue;
                }
                let history = self
                    .secondary
                    .get(&(channel, band))
                    .copied()
                    .unwrap_or(ZERO_HISTORY);
                let input = mdct_input(&history, band_window(bands, channel, band)?);
                // y,h=gain_mdct(x,(),(),window_flags[ch][b],b%2)
                let (spectrum, history) = gain_mdct(
                    &input,
                    &[],
                    &[],
                    window_flag(window_flags, channel, band)?,
                    (band % 2) as i64,
                )?;
                self.secondary.insert((channel, band), history);
                out.push(MdctEvent {
                    channel,
                    band,
                    secondary: true,
                    input,
                    spectrum,
                    history,
                });
            }
        }
        Ok(out)
    }
}
