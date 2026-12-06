//! ATRAC3plus encoder block-level analysis front end, 1:1 with the frozen
//! R179 reference module encoder_frontend.py.
//!
//! Interleaved PCM16LE goes in, per-channel PQF bands come out.  The reference
//! deliberately stops here: no COM scheduling, EOF padding, MDCT or bitstream
//! encoding lives in this layer.

use crate::atrac3plus::encoder::dsp::analysis::{
    analyze, Bands, History, BAND_COUNT, BAND_SAMPLES, BLOCK_SAMPLES, FRAME_PCM_BYTES,
    HISTORY_SAMPLES,
};
use crate::atrac3plus::encoder::error::{value, EncoderResult};

/// Persistent two-channel analysis state across encoder frames.
#[derive(Clone, Debug)]
pub struct EncoderFrontend {
    history: [History; 2],
    frames: u64,
}

impl Default for EncoderFrontend {
    fn default() -> Self {
        Self::new()
    }
}

impl EncoderFrontend {
    /// reset(): zeroed per-channel histories and a zero frame counter.
    pub fn new() -> Self {
        EncoderFrontend {
            history: [[0f32; HISTORY_SAMPLES]; 2],
            frames: 0,
        }
    }

    /// reset() on an existing instance.
    pub fn reset(&mut self) {
        self.history = [[0f32; HISTORY_SAMPLES]; 2];
        self.frames = 0;
    }

    /// Number of frames accepted so far.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Borrowed per-channel histories, the state a golden transcript checks.
    pub fn history(&self) -> &[History; 2] {
        &self.history
    }

    /// analyze_frame(): 2048 interleaved stereo sample times, deinterleaved
    /// with the native stride-two pattern samples[ch::2].
    pub fn analyze_frame(&mut self, pcm: &[u8]) -> EncoderResult<Box<[Bands; 2]>> {
        if pcm.len() != FRAME_PCM_BYTES {
            return Err(value("2048 interleaved stereo PCM16 sample times required"));
        }
        let mut outputs: Box<[Bands; 2]> = Box::new([[([0f32; BAND_SAMPLES]); BAND_COUNT]; 2]);
        for channel in 0..2 {
            let mut samples = [0f32; BLOCK_SAMPLES];
            for (index, slot) in samples.iter_mut().enumerate() {
                let at = 2 * (channel + 2 * index);
                *slot = i16::from_le_bytes([pcm[at], pcm[at + 1]]) as f32;
            }
            let (bands, next) = analyze(&samples, &self.history[channel])?;
            self.history[channel] = next;
            outputs[channel] = bands;
        }
        self.frames += 1;
        Ok(outputs)
    }
}
