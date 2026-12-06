//! `encoder_stream.py`: the audited encoder `Process` adapter.
//!
//! Buffering, the lower output-frame count, the capacity gate, empty finalize and
//! the persistent DSP/FIFO state are 1:1 with the frozen reference.  Unlike the
//! one-shot `encode()`, `flag = 0` does not process fewer than
//! [`PROCESS_BUFFER_BYTES`] buffered bytes.

use crate::atrac3plus::encoder::core::{drain_one, feed_block, EncoderCore};
use crate::atrac3plus::encoder::error::{runtime, type_error, value, EncoderError, EncoderResult};
use crate::atrac3plus::encoder::schedule::{
    padded_block, FULL_BLOCK_DRAIN_COUNT, PCM_BYTES, STARTUP_COUNT,
};
use crate::atrac3plus::encoder::value::{ByteInput, ProcessFlag};
use crate::atrac3plus::stream::frame_bytes_for_rate;

/// 61948e15..61948e69: buffer limit / fill, live `+0x94 = 0x40000`.
pub const PROCESS_BUFFER_BYTES: usize = 0x40000;

/// 2239e9..2239f5: lower `+0x58 = 8194` (observed stereo mode 2).
pub const LOWER_FRAME_CAPACITY: i64 = 8194;

/// 2239e9..2239f5: lower `+0x28 = 8` (observed stereo mode 2).
pub const LOWER_CAPACITY_OVERHEAD: i64 = 8;

/// `S_OK`.
pub const S_OK: u32 = 0;

/// `E_CODEC_INPUT`.
pub const E_CODEC_INPUT: u32 = 0x8004_0402;

/// `E_INVALIDARG`.
pub const E_INVALIDARG: u32 = 0x8007_0057;

/// `native_tone_pipeline.RATE_CONFIG`: kbps -> codec configuration index.
pub const RATE_CONFIG: [(u32, u32); 10] = [
    (32, 11),
    (48, 13),
    (64, 15),
    (96, 19),
    (128, 23),
    (160, 24),
    (192, 25),
    (256, 27),
    (320, 29),
    (352, 30),
];

/// `rate in RATE_CONFIG` for an arbitrary Python `int`.
pub fn is_supported_rate(rate: i64) -> bool {
    u32::try_from(rate)
        .ok()
        .and_then(|rate| {
            RATE_CONFIG
                .iter()
                .find(|(candidate, _)| *candidate == rate)
                .map(|_| ())
        })
        .is_some()
}

/// `RATE_CONFIG[rate]`, the codec configuration index.
pub fn rate_mode(rate: u32) -> Option<u32> {
    RATE_CONFIG
        .iter()
        .find(|(candidate, _)| *candidate == rate)
        .map(|(_, mode)| *mode)
}

/// `EncodeResult`: status plus raw payload.
///
/// `native_buffer_transferred` is an ABI observation only: Python owns immutable
/// bytes, not a COM pointer.  `None` means ownership was never established, e.g. a
/// partial multi-group error.
#[derive(Clone, Debug)]
pub struct EncodeResult {
    /// COM status.
    pub status: u32,
    /// Raw payload for this call.
    pub payload: Vec<u8>,
    /// `native_buffer_transferred`; the dataclass default is `Some(false)`.
    pub native_buffer_transferred: Option<bool>,
}

impl EncodeResult {
    /// `EncodeResult(status, payload)`.
    pub fn new(status: u32, payload: Vec<u8>) -> EncodeResult {
        EncodeResult {
            status,
            payload,
            native_buffer_transferred: Some(false),
        }
    }

    /// `EncodeResult(status, payload, native_buffer_transferred)`.
    pub fn transferred(
        status: u32,
        payload: Vec<u8>,
        native_buffer_transferred: Option<bool>,
    ) -> EncodeResult {
        EncodeResult {
            status,
            payload,
            native_buffer_transferred,
        }
    }

    /// `EncodeResult.size`.
    pub fn size(&self) -> usize {
        self.payload.len()
    }
}

/// `EncoderStream`: stateful raw output adapter.
///
/// Empty final calls do not force a core drain even if the core still holds drain
/// frames (native empty dispatch).  There is no EOF latch.
#[derive(Clone, Debug)]
pub struct EncoderStream<C: EncoderCore> {
    /// `EncoderStream.core`; `None` after [`EncoderStream::close`].
    pub core: Option<C>,
    /// `EncoderStream.pending`.
    pub pending: Vec<u8>,
    /// `EncoderStream.flag1_calls`.
    pub flag1_calls: u32,
    /// `EncoderStream.output_bytes`.
    pub output_bytes: usize,
    /// `EncoderStream.lower_frames`: counts actual lower output frames, including
    /// frames produced in a call rejected after analysis (22396a/223c0f/223d45).
    pub lower_frames: u32,
    /// `EncoderStream.post_capacity_error`.
    pub post_capacity_error: bool,
    /// `EncoderStream.closed`.
    pub closed: bool,
    /// `EncoderStream.header_finalized`.
    pub header_finalized: bool,
}

impl<C: EncoderCore> EncoderStream<C> {
    /// `EncoderStream.__init__`.
    pub fn new(rate: i64, core: C) -> EncoderResult<EncoderStream<C>> {
        if !is_supported_rate(rate) {
            return Err(value("unsupported rate"));
        }
        if frame_bytes_for_rate(rate as u32).is_none() {
            return Err(value("unsupported rate"));
        }
        Ok(EncoderStream {
            core: Some(core),
            pending: Vec::new(),
            flag1_calls: 0,
            output_bytes: 0,
            lower_frames: 0,
            post_capacity_error: false,
            closed: false,
            header_finalized: false,
        })
    }

    /// `EncoderStream.process`.
    pub fn process(&mut self, pcm: &[u8], flag: i64) -> Result<EncodeResult, EncoderError> {
        self.process_input(ByteInput::Bytes(pcm), ProcessFlag::from(flag))
    }

    /// `EncoderStream.process` with the Python input/flag domains.
    pub fn process_input(
        &mut self,
        pcm: ByteInput<'_>,
        flag: ProcessFlag,
    ) -> Result<EncodeResult, EncoderError> {
        if self.closed {
            return Err(runtime("encoder stream is closed"));
        }
        let flag = match flag {
            ProcessFlag::Valid(flag) => flag,
            ProcessFlag::Other => return Ok(EncodeResult::new(E_INVALIDARG, Vec::new())),
        };
        let payload = match pcm.bytes() {
            Some(payload) => payload.to_vec(),
            None => return Err(type_error("PCM bytes required")),
        };
        if payload.is_empty() && flag == 0 {
            return Ok(EncodeResult::new(S_OK, Vec::new()));
        }
        let total = self.pending.len() + payload.len();
        if flag == 2 && total % 4 != 0 {
            return Err(value("final PCM not sample aligned"));
        }
        // Safe API: an unsupported follow-up dispatch must not mutate the retained
        // input or counters merely because it raises.
        let would_dispatch = total > PROCESS_BUFFER_BYTES
            || (flag != 2 && total == PROCESS_BUFFER_BYTES)
            || (flag == 1 && total >= PCM_BYTES)
            || (flag == 2 && total > 0);
        if self.post_capacity_error && would_dispatch && !self.header_finalized {
            return Err(EncoderError::Recovery);
        }
        // Once a dispatch can mutate DSP history, an unexpected exception cannot be
        // safely retried on that instance.
        let outcome = self.process_validated(&payload, flag);
        if outcome.is_err() {
            self.close();
        }
        outcome
    }

    fn process_validated(&mut self, pcm: &[u8], flag: i64) -> Result<EncodeResult, EncoderError> {
        if flag == 1 {
            self.flag1_calls = self.flag1_calls.wrapping_add(1);
        }
        self.pending.extend_from_slice(pcm);
        let mut parts: Vec<Vec<u8>> = Vec::new();
        loop {
            let buffered = self.pending.len();
            let dispatchable =
                buffered > PROCESS_BUFFER_BYTES || (flag != 2 && buffered == PROCESS_BUFFER_BYTES);
            if !dispatchable {
                break;
            }
            let status = self.dispatch(PROCESS_BUFFER_BYTES, false, &mut parts)?;
            if status != 0 {
                return Ok(partial(status, &parts));
            }
        }
        let buffered = self.pending.len();
        let count = if flag == 1 {
            buffered / PCM_BYTES * PCM_BYTES
        } else if flag == 2 {
            buffered
        } else {
            0
        };
        if self.header_finalized && flag == 2 && count == 0 {
            return Ok(EncodeResult::new(E_CODEC_INPUT, Vec::new()));
        }
        if count != 0 {
            let status = self.dispatch(count, flag == 2, &mut parts)?;
            if status != 0 {
                return Ok(partial(status, &parts));
            }
        }
        // R116: ordinary buffering and a flag=1 partial remainder return NULL.
        // A successful group or empty terminal call may transfer an allocation of
        // size zero (native 6194947c/61949511).
        let allocated = !parts.is_empty() || flag == 2 || (flag == 1 && self.pending.is_empty());
        Ok(EncodeResult::transferred(
            S_OK,
            concat(&parts),
            Some(allocated),
        ))
    }

    fn dispatch(
        &mut self,
        count: usize,
        final_input: bool,
        parts: &mut Vec<Vec<u8>>,
    ) -> Result<u32, EncoderError> {
        let data = self.pending[..count].to_vec();
        let result = self.group(&data, final_input)?;
        let status = result.status;
        if status == 0 {
            self.pending.drain(..count);
            parts.push(result.payload);
        }
        Ok(status)
    }

    /// `EncoderStream._group`.
    fn group(&mut self, data: &[u8], final_input: bool) -> Result<EncodeResult, EncoderError> {
        if self.header_finalized {
            // Plain EA3 metadata session closed: no lower dispatch.
            return Ok(EncodeResult::new(E_CODEC_INPUT, Vec::new()));
        }
        if self.post_capacity_error {
            // Native writes before checking capacity, and its subsequent allocator
            // integrity cannot be inferred from codec state.
            return Err(EncoderError::Recovery);
        }
        let mut core = match self.core.take() {
            Some(core) => core,
            None => return Err(runtime("encoder stream is closed")),
        };
        let outcome = group_core(
            &mut core,
            data,
            final_input,
            &mut self.lower_frames,
            &mut self.output_bytes,
            &mut self.post_capacity_error,
        );
        self.core = Some(core);
        outcome
    }

    /// `EncoderStream.finalize`.
    pub fn finalize(&mut self) -> Result<EncodeResult, EncoderError> {
        self.process(&[], 2)
    }

    /// `EncoderStream.close`.
    ///
    /// Explicit Python resource lifetime, distinct from native Finalize.  No
    /// implicit encoding or drain on close.
    pub fn close(&mut self) {
        self.closed = true;
        self.core = None;
        // Drop ownership rather than resizing a possibly exported buffer.
        self.pending = Vec::new();
    }

    /// `EncoderStream.__enter__`.
    pub fn enter(&self) -> Result<(), EncoderError> {
        if self.closed {
            return Err(runtime("encoder stream is closed"));
        }
        Ok(())
    }

    /// `EncoderStream.__exit__`.
    pub fn exit(&mut self) {
        self.close();
    }
}

/// `b''.join(out)` with an `out` list of frame payloads.
fn concat(parts: &[Vec<u8>]) -> Vec<u8> {
    parts.concat()
}

/// `EncodeResult(status, b''.join(out), None if out else False)`.
fn partial(status: u32, parts: &[Vec<u8>]) -> EncodeResult {
    let transferred = if parts.is_empty() { Some(false) } else { None };
    EncodeResult::transferred(status, concat(parts), transferred)
}

/// `EncoderStream._group` against a detached core.
///
/// Split out so the capacity gate can be exercised without owning a stream, and so
/// the reference's late capacity check keeps its exact ordering: frames are
/// produced first, then compared against the capacity.
pub fn group_core<C: EncoderCore + ?Sized>(
    core: &mut C,
    data: &[u8],
    final_input: bool,
    lower_frames: &mut u32,
    output_bytes: &mut usize,
    post_capacity_error: &mut bool,
) -> Result<EncodeResult, EncoderError> {
    let blocks = (data.len() + PCM_BYTES - 1) / PCM_BYTES;
    // 223979..223992: zero lower output count, not upper committed bytes.
    if !final_input && *lower_frames == 0 && (blocks as i64) < STARTUP_COUNT {
        return Ok(EncodeResult::new(E_CODEC_INPUT, Vec::new()));
    }
    let mut target = blocks as i64;
    if *lower_frames == 0 {
        target -= STARTUP_COUNT;
    }
    // 22399e..2239c9: upper dispatch pads to full PCM blocks, so the final
    // remainder is 2048 > 1680: add delay + 2 to target.
    if final_input {
        target += FULL_BLOCK_DRAIN_COUNT;
    }
    let capacity = LOWER_FRAME_CAPACITY * target + LOWER_CAPACITY_OVERHEAD;
    let mut out: Vec<Vec<u8>> = Vec::new();
    let commit = |frame: Option<Vec<u8>>, lower_frames: &mut u32| {
        if let Some(frame) = frame {
            *lower_frames = lower_frames.wrapping_add(1);
            Some(frame)
        } else {
            None
        }
    };
    let mut start = 0;
    while start < data.len() {
        let frame = feed_block(core, &padded_block(data, start))?;
        if let Some(frame) = commit(frame, lower_frames) {
            out.push(frame);
        }
        start = (start + PCM_BYTES).min(data.len());
    }
    // 223c68: equality with target, not the number of drain calls.
    if final_input {
        while out.len() as i64 != target {
            let (frame, done) = drain_one(core)?;
            if done {
                break;
            }
            if let Some(frame) = commit(frame, lower_frames) {
                out.push(frame);
            }
        }
    }
    let payload = out.concat();
    // 223de7..223df9: the error comes after actual frame generation; the advanced
    // lower state and the uncommitted upper PCM are preserved.
    if payload.len() as i64 > capacity {
        *post_capacity_error = true;
        return Ok(EncodeResult::new(E_CODEC_INPUT, Vec::new()));
    }
    *output_bytes += payload.len();
    Ok(EncodeResult::transferred(S_OK, payload, Some(true)))
}
