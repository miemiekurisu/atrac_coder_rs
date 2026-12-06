//! `encoder_candidate.py`: the persistent mode-2 encoder core.
//!
//! Every scheduling, buffering, FIFO and lifetime decision here is 1:1 with the
//! frozen reference.  The DSP leaf is abstracted behind [`EncoderCore`] so the
//! audited control flow stays exact while the analysis/bit-allocation kernels are
//! still unported (see `docs/atrac3plus_encoder_plan.md`).

use crate::atrac3plus::encoder::error::{runtime, type_error, value, EncoderError, EncoderResult};
use crate::atrac3plus::encoder::schedule::{
    drain_count, padded_block, Mode2Output, INITIAL_DRAIN_COUNT, PCM_BYTES,
};
use crate::atrac3plus::encoder::value::ByteInput;

/// `EncoderCore.hist` keeps the three most recent tone analyses.
pub const HISTORY_LIMIT: usize = 3;

/// `NativeRecoveryRequired`-free DSP gap marker surfaced by [`UnavailableCore`].
pub const DSP_UNPORTED_MESSAGE: &str = "ATRAC3plus encoder DSP kernels (front-end analysis and bit allocation) are not ported; the framing layers are 1:1 ready";

/// The audited, DSP-independent part of `EncoderCore`.
#[derive(Clone, Debug)]
pub struct CoreSchedule<A> {
    /// `EncoderCore.input_blocks`.
    pub input_blocks: u64,
    /// `EncoderCore.analysis_blocks`.
    pub analysis_blocks: u64,
    /// `EncoderCore.remaining` drain counter.
    pub remaining: i64,
    /// `EncoderCore.closed`.
    pub closed: bool,
    /// `EncoderCore.output`.  Inert once [`CoreSchedule::closed`] is set, matching
    /// the reference replacing it with `None`.
    pub output: Mode2Output,
    /// `EncoderCore.hist`: the trailing [`HISTORY_LIMIT`] analyses
    /// (encoder_candidate.py:42).  The reference stores `o['tone']`; this stores
    /// the owning analysis and projects its tone where the reference reads it,
    /// so the window holds the same three consecutive blocks either way.
    pub history: Vec<A>,
}

impl<A> CoreSchedule<A> {
    /// `EncoderCore.__init__` counter initialisation.
    pub fn new() -> CoreSchedule<A> {
        CoreSchedule {
            input_blocks: 0,
            analysis_blocks: 0,
            remaining: INITIAL_DRAIN_COUNT,
            closed: false,
            output: Mode2Output::new(),
            history: Vec::new(),
        }
    }
}

impl<A> Default for CoreSchedule<A> {
    fn default() -> CoreSchedule<A> {
        CoreSchedule::new()
    }
}

/// The DSP leaf the audited core drives: front-end analysis plus frame
/// serialization.
///
/// `analyze_block` corresponds to `self.front.process(raw)` and must report how
/// many times it ran through [`EncoderCore::front_calls`], because the reference
/// consumes a front-end call even for an empty (zero-input) block.
/// The history window a core carries out of [`EncoderCore::analyze_block`] is
/// an associated type, not a fixed token: `encoder_candidate.py:42` keeps the
/// last three tone analyses and `:45` hands the *whole* current analysis to the
/// backend, so a placeholder integer cannot express what a real kernel moves.
pub trait EncoderCore {
    /// One `front.process` result, as the reference's `o`.  It must be
    /// cloneable because [`CoreSchedule::history`] and the frame being
    /// serialized own it at the same time; the reference shares one object.
    type Analysis: Clone;

    /// Borrow the audited schedule state.
    fn sched(&self) -> &CoreSchedule<Self::Analysis>;

    /// Mutably borrow the audited schedule state.
    fn sched_mut(&mut self) -> &mut CoreSchedule<Self::Analysis>;

    /// Number of `front.process` calls issued so far.
    fn front_calls(&self) -> u64;

    /// `self.front.process(raw)`: consume one padded PCM block, return its tone
    /// analysis (`o['tone']`) as an opaque token.
    fn analyze_block(&mut self, raw: &[u8]) -> EncoderResult<Self::Analysis>;

    /// `backend(o, from_detector(self.hist[0]), controls(o, rate), rate=rate)
    /// ['frame']`.
    ///
    /// The reference serializes the *current* analysis `o`.  `hist[0]` is only
    /// the oldest retained tone and feeds `from_detector`, so both are needed.
    fn serialize_frame(
        &mut self,
        current: &Self::Analysis,
        oldest: &Self::Analysis,
    ) -> EncoderResult<Vec<u8>>;
}

/// [`EncoderCore`] placeholder that models everything except the unported DSP.
#[derive(Clone, Debug, Default)]
pub struct UnavailableCore {
    sched: CoreSchedule<u32>,
    front_calls: u64,
}

impl UnavailableCore {
    /// A fresh, open core.
    pub fn new() -> UnavailableCore {
        UnavailableCore {
            sched: CoreSchedule::new(),
            front_calls: 0,
        }
    }
}

impl EncoderCore for UnavailableCore {
    type Analysis = u32;

    fn sched(&self) -> &CoreSchedule<u32> {
        &self.sched
    }

    fn sched_mut(&mut self) -> &mut CoreSchedule<u32> {
        &mut self.sched
    }

    fn front_calls(&self) -> u64 {
        self.front_calls
    }

    fn analyze_block(&mut self, _raw: &[u8]) -> EncoderResult<u32> {
        self.front_calls += 1;
        Err(EncoderError::Unported(DSP_UNPORTED_MESSAGE))
    }

    fn serialize_frame(&mut self, _current: &u32, _oldest: &u32) -> EncoderResult<Vec<u8>> {
        Err(EncoderError::Unported(DSP_UNPORTED_MESSAGE))
    }
}

/// `EncoderCore.close`.
///
/// Repeatable, and deliberately leaves `remaining`, `input_blocks` and
/// `analysis_blocks` untouched: the reference does not roll them back.
pub fn close<C: EncoderCore + ?Sized>(core: &mut C) {
    let sched = core.sched_mut();
    sched.closed = true;
    sched.history.clear();
}

/// `EncoderCore._check_open`.
fn check_open<C: EncoderCore + ?Sized>(core: &C) -> EncoderResult<()> {
    if core.sched().closed {
        return Err(runtime("encoder core is closed"));
    }
    Ok(())
}

/// `EncoderCore._step`.
fn step<C: EncoderCore + ?Sized>(core: &mut C, raw: &[u8]) -> EncoderResult<Option<Vec<u8>>> {
    let tone = core.analyze_block(raw)?;
    {
        let sched = core.sched_mut();
        sched.history.push(tone.clone());
        if sched.history.len() > HISTORY_LIMIT {
            sched.history.remove(0);
        }
    }
    let oldest = core.sched().history[0].clone();
    let frame = if core.sched().output.needs_serialization() {
        Some(core.serialize_frame(&tone, &oldest)?)
    } else {
        None
    };
    core.sched_mut().analysis_blocks += 1;
    core.sched_mut().output.commit(frame)
}

/// `EncoderCore.feed_block`.
pub fn feed_block<C: EncoderCore + ?Sized>(
    core: &mut C,
    raw: &[u8],
) -> EncoderResult<Option<Vec<u8>>> {
    feed_block_input(core, ByteInput::Bytes(raw))
}

/// `EncoderCore.feed_block` with the Python input-type domain.
pub fn feed_block_input<C: EncoderCore + ?Sized>(
    core: &mut C,
    raw: ByteInput<'_>,
) -> EncoderResult<Option<Vec<u8>>> {
    check_open(core)?;
    let payload = match raw.bytes() {
        Some(payload) => payload,
        None => return Err(type_error("PCM bytes required")),
    };
    if payload.len() != PCM_BYTES {
        return Err(value("full PCM block required"));
    }
    feed_samples(core, payload)
}

/// `EncoderCore.feed_samples`.
pub fn feed_samples<C: EncoderCore + ?Sized>(
    core: &mut C,
    raw: &[u8],
) -> EncoderResult<Option<Vec<u8>>> {
    feed_samples_input(core, ByteInput::Bytes(raw))
}

/// `EncoderCore.feed_samples` with the Python input-type domain.
///
/// Validation failures happen before the `try`, so they never close the core;
/// anything raised by the step does.
pub fn feed_samples_input<C: EncoderCore + ?Sized>(
    core: &mut C,
    raw: ByteInput<'_>,
) -> EncoderResult<Option<Vec<u8>>> {
    check_open(core)?;
    let payload = match raw.bytes() {
        Some(payload) => payload,
        None => return Err(type_error("PCM bytes required")),
    };
    // Validate and allocate the padding before changing any counters.
    if payload.len() > PCM_BYTES || payload.len() % 4 != 0 {
        return Err(value("0..2048 stereo PCM16LE samples required"));
    }
    let outcome = feed_samples_guarded(core, payload);
    if outcome.is_err() {
        close(core);
    }
    outcome
}

fn feed_samples_guarded<C: EncoderCore + ?Sized>(
    core: &mut C,
    raw: &[u8],
) -> EncoderResult<Option<Vec<u8>>> {
    if !raw.is_empty() {
        let reload = drain_count(raw.len() as i64 / 4)?;
        let sched = core.sched_mut();
        sched.remaining = reload;
        sched.input_blocks += 1;
    }
    step(core, &padded_block(raw, 0))
}

/// `EncoderCore.drain_one`.
///
/// The second element is Python's `done` flag.  Completion has no DSP/FIFO side
/// effect.
pub fn drain_one<C: EncoderCore + ?Sized>(core: &mut C) -> EncoderResult<(Option<Vec<u8>>, bool)> {
    check_open(core)?;
    if core.sched().remaining <= 0 {
        return Ok((None, true));
    }
    core.sched_mut().remaining -= 1;
    let outcome = step(core, &[0u8; PCM_BYTES]);
    if outcome.is_err() {
        close(core);
    }
    outcome.map(|frame| (frame, false))
}

/// `EncoderCore.drain`, collected.
pub fn drain<C: EncoderCore + ?Sized>(core: &mut C) -> EncoderResult<Vec<Vec<u8>>> {
    let mut frames = Vec::new();
    loop {
        let (frame, done) = drain_one(core)?;
        if done {
            return Ok(frames);
        }
        if let Some(frame) = frame {
            frames.push(frame);
        }
    }
}

/// `encode()`: one-shot PCM to frames through a caller-supplied core.
///
/// The reference builds its own `EncoderCore(rate)`; Rust takes the core by
/// argument so the framing layers stay testable without the DSP leaf.
pub fn encode<C: EncoderCore + ?Sized>(pcm: &[u8], core: &mut C) -> EncoderResult<Vec<Vec<u8>>> {
    if pcm.len() % 4 != 0 {
        return Err(value("interleaved PCM16LE stereo required"));
    }
    let mut frames = Vec::new();
    if pcm.is_empty() {
        return Ok(frames);
    }
    let mut start = 0;
    while start < pcm.len() {
        let frame = feed_block(core, &padded_block(pcm, start))?;
        if let Some(frame) = frame {
            frames.push(frame);
        }
        start = (start + PCM_BYTES).min(pcm.len());
    }
    frames.extend(drain(core)?);
    Ok(frames)
}
