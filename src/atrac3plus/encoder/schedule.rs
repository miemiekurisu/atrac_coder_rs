//! `native_stream_schedule.py`: reference 44.1 kHz stereo mode-2 padded PCM schedule.
//!
//! 1:1 with the frozen reference, including the codec delay, the five-slot output
//! FIFO and the drain counter that a nonzero valid sample count reloads.

use std::collections::VecDeque;

use crate::atrac3plus::encoder::error::{runtime, value, EncoderResult};

/// `native_stream_schedule.BLOCK_SAMPLES`.
pub const BLOCK_SAMPLES: usize = 2048;

/// `native_stream_schedule.PCM_BYTES`: `4 * BLOCK_SAMPLES`.
pub const PCM_BYTES: usize = 4 * BLOCK_SAMPLES;

/// `native_stream_schedule.CODEC_DELAY_SAMPLES` (26c010: `mov eax,0x3800; ret`).
pub const CODEC_DELAY_SAMPLES: i64 = 0x3800;

/// `native_stream_schedule.FIFO_DELAY` (26e830, 26e912, 26e933).
pub const FIFO_DELAY: usize = 5;

/// `native_stream_schedule.STARTUP_COUNT`: `CODEC_DELAY_SAMPLES // BLOCK_SAMPLES`.
pub const STARTUP_COUNT: i64 = CODEC_DELAY_SAMPLES / BLOCK_SAMPLES as i64;

/// `native_stream_schedule.INITIAL_DRAIN_COUNT` (26db21..26db3b).
pub const INITIAL_DRAIN_COUNT: i64 = (CODEC_DELAY_SAMPLES + 0x96f) / BLOCK_SAMPLES as i64 + 1;

/// `drain_count(BLOCK_SAMPLES)` as a constant, so the schedule helpers that use a
/// full block stay infallible.
pub const FULL_BLOCK_DRAIN_COUNT: i64 =
    (CODEC_DELAY_SAMPLES + BLOCK_SAMPLES as i64 + 0x16f) / BLOCK_SAMPLES as i64 + 1;

/// 26e627..26e644: a nonzero valid sample count reloads the drain counter.
pub fn drain_count(valid_samples: i64) -> EncoderResult<i64> {
    if !(1..=BLOCK_SAMPLES as i64).contains(&valid_samples) {
        return Err(value("nonzero core sample count required"));
    }
    Ok((CODEC_DELAY_SAMPLES + valid_samples + 0x16f) / BLOCK_SAMPLES as i64 + 1)
}

/// `Schedule`: the one-shot block and frame counts for a PCM length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Schedule {
    /// `Schedule.samples`: interleaved stereo sample count.
    pub samples: i64,
}

impl Schedule {
    /// `Schedule.input_blocks`.
    pub fn input_blocks(&self) -> i64 {
        (self.samples + BLOCK_SAMPLES as i64 - 1) / BLOCK_SAMPLES as i64
    }

    /// `Schedule.pq_blocks`.
    pub fn pq_blocks(&self) -> i64 {
        self.input_blocks() + FULL_BLOCK_DRAIN_COUNT
    }

    /// `Schedule.output_frames`.
    pub fn output_frames(&self) -> i64 {
        self.pq_blocks() - STARTUP_COUNT
    }
}

/// `schedule()`: derive a [`Schedule`] from interleaved PCM16LE stereo bytes.
pub fn schedule(pcm: &[u8]) -> EncoderResult<Schedule> {
    if pcm.is_empty() || pcm.len() % 4 != 0 {
        return Err(value("nonempty interleaved PCM16LE stereo required"));
    }
    Ok(Schedule {
        samples: pcm.len() as i64 / 4,
    })
}

/// 26e825..26e996: early skip, five-frame delay, output count gate.
///
/// Empty slots represent the original suppressed initial FIFO contents; they are
/// never exposed by the successful mode-2 stream API.
#[derive(Clone, Debug)]
pub struct Mode2Output {
    /// `Mode2Output.startup`.
    pub startup: i64,
    /// `Mode2Output.fifo`; `None` is a suppressed native slot.
    pub fifo: VecDeque<Option<Vec<u8>>>,
}

impl Mode2Output {
    /// `Mode2Output()`.
    pub fn new() -> Mode2Output {
        Mode2Output {
            startup: STARTUP_COUNT,
            fifo: (0..FIFO_DELAY).map(|_| None).collect(),
        }
    }

    /// `Mode2Output.needs_serialization`.
    pub fn needs_serialization(&self) -> bool {
        self.startup <= FIFO_DELAY as i64
    }

    /// How many FIFO slots already hold a frame.
    pub fn fifo_occupied(&self) -> usize {
        self.fifo.iter().filter(|slot| slot.is_some()).count()
    }

    /// `Mode2Output.commit`.
    pub fn commit(&mut self, frame: Option<Vec<u8>>) -> EncoderResult<Option<Vec<u8>>> {
        if !self.needs_serialization() {
            if frame.is_some() {
                return Err(value("early frame must not be serialized"));
            }
            self.startup -= 1;
            return Ok(None);
        }
        let frame = frame.ok_or_else(|| value("serialized frame required"))?;
        let out = self.fifo.pop_front().flatten();
        self.fifo.push_back(Some(frame));
        if self.startup > 0 {
            self.startup -= 1;
            return Ok(None);
        }
        match out {
            Some(frame) => Ok(Some(frame)),
            None => Err(runtime("unexpected empty native FIFO slot")),
        }
    }
}

impl Default for Mode2Output {
    fn default() -> Mode2Output {
        Mode2Output::new()
    }
}

/// `iter_pcm_blocks()`: COM one-shot blocks, then the zero-input drain tail.
///
/// The reference yields; Rust materialises the same sequence so the parity oracle
/// can hash the whole block stream at once.
pub fn iter_pcm_blocks(pcm: &[u8]) -> EncoderResult<Vec<Vec<u8>>> {
    let plan = schedule(pcm)?;
    let mut remaining = INITIAL_DRAIN_COUNT;
    let mut blocks = Vec::new();
    for index in 0..plan.input_blocks() {
        remaining = FULL_BLOCK_DRAIN_COUNT;
        blocks.push(padded_block(pcm, index as usize * PCM_BYTES));
    }
    // 27097e/27097f: decrement before each zero-input core call.
    // 26e629: valid_samples == 0 leaves the counter unchanged.
    while remaining > 0 {
        remaining -= 1;
        blocks.push(vec![0u8; PCM_BYTES]);
    }
    Ok(blocks)
}

/// `pcm[start..start + PCM_BYTES].ljust(PCM_BYTES, b'\0')`.
pub(crate) fn padded_block(pcm: &[u8], start: usize) -> Vec<u8> {
    let mut block = vec![0u8; PCM_BYTES];
    if start < pcm.len() {
        let end = (start + PCM_BYTES).min(pcm.len());
        block[..end - start].copy_from_slice(&pcm[start..end]);
    }
    block
}
