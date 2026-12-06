//! Port of gain_scheduler_r80.py.
//!
//! `GainSchedulerR80` is the normal stereo mode-2 gain pipeline: the R80 front
//! (L26 `out=super().process(raw)`), the hysteretic window swap, the optional
//! window synchroniser, the peak detector, one backward-then-forward
//! [`schedule`] pass per channel over the sixteen bands in reverse band order,
//! the optional stereo post stage, and finally the per-channel gain header
//! summary.  There is no trace input; the only rate dependent choices come from
//! the frozen configuration mapping already modelled by [`FrontGainR80`].
//!
//! Reference semantics reproduced bit for bit:
//!
//! * the constructor keeps the frozen statement order, and refuses the
//!   alternative scheduler exactly where L22-L23 raises
//!   `NotImplementedError('alternate gain scheduler 0x297d10')`;
//! * `sync_enabled` is `rate not in (320, 352)` (L24), the same rate set the
//!   joint stereo search skips, so [`NON_JOINT_RATES`] is the reference table;
//! * the band loop runs `for b in reversed(range(16))` (L34) because band 0
//!   reads `records[1]` as the cross-band history (L36);
//! * `flag` for [`schedule`] is `GainBand.scale` and `metric` is
//!   `GainBand.ratio` -- the tuple unpacking at L35
//!   `preflag,scale,metric=out['gain'][ch][b]` names them `scale`/`metric`, not
//!   the argument names the callee uses;
//! * for `b != 0` the cross history is the eight field literal
//!   `(scale,metric,0,0,0,0,0.,0.)`, so the flag and metric fields stay live
//!   while the six counters are zero (L36);
//! * `prev` is the *synchronised* history: L28 stores `self.previous`, L30
//!   rebinds `prev` to the [`synchronize`] result, and every later read,
//!   including `gain_previous` and the [`header`] second argument, sees that
//!   rebound value;
//! * `self.gain_internal_status` is cleared at L29, i.e. after the detector ran
//!   and before the scan, and the last nonzero band status wins (L39).
//!
//! The reference subclasses `FrontGainR80` and mutates its result dictionary;
//! the port holds one as a field and returns a typed frame carrying the same
//! keys, so `out.update(..)` at L31 and L47 becomes named fields.

use super::config::{target_stereo_config, CodecControls};
use super::dsp::gain_candidate_history::BaseHistory;
use super::dsp::gain_candidates::{cell_get, f_bits, Cells};
use super::dsp::gain_detector_front::GainDetectorFrontState;
use super::dsp::gain_modes::{header, GainHeader};
use super::dsp::gain_pre_sync_peak::{synchronize, Records, StereoRecords};
use super::dsp::gain_schedule::{current_base_history, initial_history, next_history, schedule};
use super::dsp::gain_stereo_post::{stereo_post, StereoPost};
use super::dsp::gain_window_sync::sync_windows;
use super::dsp::spectral::post::{SwapBand, SwapState};
use super::error::{type_error, EncoderResult};
use super::front_gain::{stereo_config, FrontGainR80, FrontGainR80Frame, NON_JOINT_RATES};

/// Sixteen analysis bands: `range(16)` at L19, L33-L34 and L43.
const BANDS: usize = 16;
/// Two channels: `range(2)` at L32 and L47.
const CHANNELS: usize = 2;
/// `h[18]`, the stored peak cell the stereo post stage compares (L43).
const PEAK_CELL: i64 = 18;
/// `self.post_flags=(0,)*16` (L24).
const FLAG_CELLS: usize = 16;

/// One `GainSchedulerR80.process` result: the R80 frame plus the keys L31 and
/// L47 add.
#[derive(Clone, Debug)]
pub struct GainSchedulerFrame {
    /// Everything `super().process(raw)` reported, with `gain` possibly
    /// replaced by `sync_windows` (L27).
    pub front: FrontGainR80Frame,
    /// `codec_controls` (L47): the group controls captured in the constructor.
    pub codec_controls: CodecControls,
    /// `gain_internal_status` (L47): last nonzero band scan status this frame.
    pub gain_internal_status: i64,
    /// `gain_pre_sync` (L47): `cur`, the scheduled records before the stereo
    /// post stage.
    pub gain_pre_sync: StereoRecords,
    /// `gain_records` (L47): `final`, the records the header comes from.
    pub gain_records: StereoRecords,
    /// `gain_previous` (L47): `prev` after `synchronize`.
    pub gain_previous: StereoRecords,
    /// `gain_post` (L47): the stereo post report, or `None` when the sync stage
    /// is disabled for this rate (L45 `post=None`).
    pub gain_post: Option<StereoPost>,
    /// `gain_headers` (L47): `header(final[ch],prev[ch],bands)` per channel.
    pub gain_headers: [GainHeader; CHANNELS],
    /// `gain_peak_copies` (L31): every peak copy `synchronize` made.
    pub gain_peak_copies: Vec<i64>,
    /// `gain_peak_average` (L31): the correlation average it gated on.
    pub gain_peak_average: f64,
}

/// `GainSchedulerR80`: the R80 front plus the stateful gain scheduling chain.
#[derive(Clone, Debug)]
pub struct GainSchedulerR80 {
    /// The `super()` object: R79 front and autonomous gain correlation.
    front: FrontGainR80,
    /// `codec_controls` (L19).
    codec_controls: CodecControls,
    /// `detector` (L19).
    detector: Box<GainDetectorFrontState>,
    /// `previous` (L19 then L46): the last frame's committed records.
    previous: StereoRecords,
    /// `cutoff` (L24): `stereo_config(rate)[0]`.
    cutoff: usize,
    /// `sync_enabled` (L24): `rate not in (320,352)`.
    sync_enabled: bool,
    /// `groups` (L24, L46): frames processed so far.
    groups: i64,
    /// `post_flags` (L24, L44): record equality flags the post stage carries.
    post_flags: Vec<i64>,
    /// `window_swap` (L24).
    window_swap: SwapState,
    /// `gain_internal_status` (L24, L29, L39).
    gain_internal_status: i64,
}

impl GainSchedulerR80 {
    /// `self.codec_controls` (L19): the group controls the constructor captured.
    ///
    /// The seed stage reads it the same way `front_seed_r82.py:14` does, through
    /// the `super()` chain, so every stage between publishes the same value.
    pub fn codec_controls(&self) -> CodecControls {
        self.codec_controls
    }

    /// `__init__`, in the frozen statement order of L19-L24.
    pub fn new(rate: i64) -> EncoderResult<Self> {
        // super().__init__(rate)
        let front = FrontGainR80::new(rate)?;
        let codec_controls = target_stereo_config(rate)?;
        let detector = Box::new(GainDetectorFrontState::new());
        // ((initial_history(),)*16,)*2.  The frozen tuple shares one row object
        // across both channels, but no stage rewrites a history row in place --
        // next_history, synchronize and stereo_post all publish fresh rows --
        // so independent copies behave identically.
        let seed = initial_history()?;
        let previous = (vec![seed.clone(); BANDS], vec![seed; BANDS]);
        // 29670c/296714 selects the 297d10 alternative only for a nonzero
        // alternate_gain_scheduler; target Group State 2 clears that field, and
        // the accessor raises for anything else, mirroring L23.
        codec_controls.alternate_gain_scheduler()?;
        let cutoff = stereo_config(rate)?.0;
        let sync_enabled = !NON_JOINT_RATES.contains(&rate);
        let window_swap = SwapState::new(rate)?;
        Ok(GainSchedulerR80 {
            front,
            codec_controls,
            detector,
            previous,
            cutoff,
            sync_enabled,
            groups: 0,
            post_flags: vec![0; FLAG_CELLS],
            window_swap,
            gain_internal_status: 0,
        })
    }

    /// The wrapped R80 front.
    pub fn front(&self) -> &FrontGainR80 {
        &self.front
    }

    /// `self.groups`: frames processed so far.
    pub fn groups(&self) -> i64 {
        self.groups
    }

    /// `self.previous`: the last frame's committed records.
    pub fn previous(&self) -> &StereoRecords {
        &self.previous
    }
}

impl GainSchedulerR80 {
    /// `process`: one interleaved PCM block through the whole gain chain.
    pub fn process(&mut self, raw: &[u8]) -> EncoderResult<GainSchedulerFrame> {
        // out=super().process(raw)  (L26)
        let mut out = self.front.process(raw)?;
        // swap,_=self.window_swap.process(out['gain_correlation'])  (L26).  The
        // reference reads correlation['details'] entries as
        // (_,sums,_,score) (native_spectral_post.py:24), so the swap test needs
        // the folded sums and the score only.
        let details: Vec<SwapBand> = out
            .correlation
            .details
            .iter()
            .map(|entry| SwapBand {
                left: entry.sums.left,
                right: entry.sums.right,
                score: entry.score,
            })
            .collect();
        let (swap, _) = self.window_swap.process(&details)?;
        // Both correlation histories are binary32 values in the reference
        // dictionaries and every consumer here takes doubles, so widen once.
        let correlation: Vec<f64> = out
            .correlation
            .correlation
            .iter()
            .map(|value| f64::from(*value))
            .collect();
        let correlation2: Vec<f64> = out
            .correlation
            .correlation2
            .iter()
            .map(|value| f64::from(*value))
            .collect();
        // if self.sync_enabled:out['gain']=sync_windows(out['gain'],..,swap,self.cutoff)
        if self.sync_enabled {
            let synced = sync_windows(&out.front.gain, &correlation, &swap, self.cutoff);
            out.front.gain = synced;
        }
        // fronts=self.detector.process(out['residual']);prev=self.previous (L28)
        let fronts = self.detector.process(&out.front.residual)?;
        // self.gain_internal_status=0  (L29)
        self.gain_internal_status = 0;
        // prev,peak_copies,peak_average=synchronize(prev,..,out['geometry'].bands)
        // (L30): the rebound history is what every later read sees.
        let unsynced = self.previous.clone();
        let (prev, gain_peak_copies, gain_peak_average) =
            synchronize(&unsynced, &correlation, out.geometry.bands as i64)?;
        // cur=[]  (L28), appended per channel and turned into the two row sets
        // by `cur=tuple(cur)` (L41) just before the stereo post stage.
        let previous_rows: [&Records; CHANNELS] = [&prev.0, &prev.1];
        let mut cur_rows: [Records; CHANNELS] = [Vec::new(), Vec::new()];
        for ch in 0..CHANNELS {
            // records=[None]*16  (L33)
            let mut records: Vec<Option<Cells>> = vec![None; BANDS];
            // for b in reversed(range(16))  (L34)
            for b in (0..BANDS).rev() {
                let g = &fronts[ch][b];
                // preflag,scale,metric=out['gain'][ch][b]  (L35)
                let gate = out.front.gain[ch][b];
                let (preflag, scale, metric) =
                    (gate.flag, f64::from(gate.scale), f64::from(gate.ratio));
                // cross=.. if b==0 else (scale,metric,0,0,0,0,0.,0.)  (L36)
                let cross = if b == 0 {
                    let band1 = records[1]
                        .as_ref()
                        .ok_or_else(|| type_error("'NoneType' object is not subscriptable"))?;
                    current_base_history(g, scale, metric, band1)?
                } else {
                    BaseHistory {
                        flag: scale,
                        metric,
                        count: 0,
                        events: 0,
                        p0: 0,
                        p1: 0,
                        peak: 0.0,
                        reference: 0.0,
                    }
                };
                let res = schedule(
                    g,
                    &previous_rows[ch][b],
                    scale,
                    metric,
                    b as i64,
                    i64::from(self.front.front().config()),
                    &cross,
                    self.cutoff as i64,
                    out.geometry.bands as i64,
                    self.codec_controls.gain_feedback,
                )?;
                // records[b]=next_history(g,res,scale,metric,b,preflag=preflag) (L38)
                records[b] = Some(next_history(g, &res, scale, metric, b as i64, preflag)?);
                if res.internal_status != 0 {
                    self.gain_internal_status = res.internal_status;
                }
            }
            // cur.append(tuple(records))  (L40)
            cur_rows[ch] = records
                .into_iter()
                .map(|row| row.ok_or_else(|| type_error("'NoneType' object is not iterable")))
                .collect::<EncoderResult<Vec<Cells>>>()?;
        }
        let cur: StereoRecords = (cur_rows[0].clone(), cur_rows[1].clone());
        // if self.sync_enabled:..else:post=None;final=cur  (L42-L45)
        let mut post = None;
        let gain_records;
        if self.sync_enabled {
            // old=tuple(tuple(F(h[18]) for h in p) for p in prev)  (L43)
            let old = (
                prev.0
                    .iter()
                    .map(|row| f_bits(cell_get(row, PEAK_CELL)?))
                    .collect::<EncoderResult<Vec<f64>>>()?,
                prev.1
                    .iter()
                    .map(|row| f_bits(cell_get(row, PEAK_CELL)?))
                    .collect::<EncoderResult<Vec<f64>>>()?,
            );
            let report = stereo_post(
                &cur.0,
                &cur.1,
                &old.0,
                &old.1,
                &correlation,
                &correlation2,
                i64::from(self.front.front().config()),
                self.cutoff as i64,
                &self.post_flags,
            )?;
            gain_records = report.final_records.clone();
            // self.post_flags=post['flags']  (L44)
            self.post_flags = report.flags.clone();
            post = Some(report);
        } else {
            gain_records = cur.clone();
        }
        // self.previous=final;self.groups+=1  (L46)
        self.previous = gain_records.clone();
        self.groups += 1;
        // gain_headers=tuple(header(final[ch],prev[ch],bands) ..)  (L47)
        let bands = out.geometry.bands as i64;
        let gain_headers = [
            header(&gain_records.0, &prev.0, bands)?,
            header(&gain_records.1, &prev.1, bands)?,
        ];
        Ok(GainSchedulerFrame {
            front: out,
            codec_controls: self.codec_controls,
            gain_internal_status: self.gain_internal_status,
            gain_pre_sync: cur,
            gain_records,
            gain_previous: prev,
            gain_post: post,
            gain_headers,
            gain_peak_copies,
            gain_peak_average,
        })
    }
}
