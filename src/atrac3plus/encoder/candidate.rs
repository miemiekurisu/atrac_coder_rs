//! `encoder_candidate.py`: the callable ATRAC3plus encoder core.
//!
//! [`core`](crate::atrac3plus::encoder::core) already ports the audited
//! scheduling, FIFO and lifetime behaviour of the reference `EncoderCore` class
//! 1:1 and deliberately leaves its DSP leaf abstract.  This module supplies
//! that leaf: `self.front.process` is the
//! [`FrontSeedR82`] pipeline and the serialization branch of `_step` is the
//! [`backend`] port of `backend.py`.
//!
//! No policy is added here.  The reference body is
//! `backend(o, from_detector(self.hist[0]), controls(o, self.rate),
//! rate=self.rate)["frame"]`, so each of those four arguments maps to exactly
//! one line below.

use crate::atrac3plus::encoder::backend::{backend, controls};
use crate::atrac3plus::encoder::core::{CoreSchedule, EncoderCore};
use crate::atrac3plus::encoder::error::EncoderResult;
use crate::atrac3plus::encoder::seed::{FrontSeedR82, SeedFrame};
use crate::atrac3plus::encoder::writer::tone_modes::{from_detector, DETECTOR_BANDS};

/// `EncoderCore`: the persistent mode-2 core with the ported DSP attached.
///
/// The scheduling fields live in [`CoreSchedule`] so the audited control flow
/// of `feed_block`, `feed_samples`, `drain_one` and `close` is shared with
/// every other core implementation instead of being restated here.
#[derive(Clone, Debug)]
pub struct CandidateCore {
    /// `EncoderCore.rate`.
    rate: u32,
    /// `EncoderCore.front`: `FrontSeedR82(rate)`.
    front: FrontSeedR82,
    /// `EncoderCore.output`, `remaining`, `hist` and the block counters.
    sched: CoreSchedule<SeedFrame>,
    /// Number of `self.front.process` calls issued so far.
    front_calls: u64,
}

impl CandidateCore {
    /// `EncoderCore.__init__`: build the front-end for the target rate.
    pub fn new(rate: u32) -> EncoderResult<Self> {
        Ok(CandidateCore {
            rate,
            front: FrontSeedR82::new(i64::from(rate))?,
            sched: CoreSchedule::new(),
            front_calls: 0,
        })
    }

    /// `self.rate`.
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// `self.front.sharing_state`.
    pub fn sharing_state(&self) -> i64 {
        self.front.sharing_state()
    }
}

impl EncoderCore for CandidateCore {
    /// `front_seed_r82.process` returns the whole `o` mapping.  The backend
    /// reads `o["spectral"]`, `o["seed"]`, `o["codec_controls"]`,
    /// `o["mdct_window_flags"]` and `o["tone"]` out of that same object, so the
    /// analysis type is the full frame rather than a tone token.
    type Analysis = SeedFrame;

    fn sched(&self) -> &CoreSchedule<Self::Analysis> {
        &self.sched
    }

    fn sched_mut(&mut self) -> &mut CoreSchedule<Self::Analysis> {
        &mut self.sched
    }

    fn front_calls(&self) -> u64 {
        self.front_calls
    }

    /// `o = self.front.process(raw)`.
    fn analyze_block(&mut self, raw: &[u8]) -> EncoderResult<SeedFrame> {
        // The reference increments the analysis counters around the call, and a
        // zero-input drain block still runs the full front-end
        // (encoder_candidate.py:41-48), so the count moves with the call.
        self.front_calls += 1;
        self.front.process(raw)
    }

    /// `backend(o, from_detector(self.hist[0]), controls(o, rate),
    /// rate=rate)["frame"]`.
    fn serialize_frame(
        &mut self,
        current: &SeedFrame,
        oldest: &SeedFrame,
    ) -> EncoderResult<Vec<u8>> {
        // `o["tone"]` of the oldest retained block.  `_step` appends before it
        // consults the FIFO, so the window is never empty at this point and
        // `from_detector` never sees the reference's `None` branch.
        let tone = from_detector(
            Some(&oldest.frame.mdct.gain.front.front.tone),
            DETECTOR_BANDS,
            None,
            true,
        )?;
        let ctrl = controls(current, self.rate)?;
        Ok(backend(current, &tone, &ctrl, self.rate)?.frame)
    }
}
