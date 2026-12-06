//! Merged verbatim from the frozen reference crate `atrac_decoder` 0.1.1
//! (GPL-3.0-or-later, <https://github.com/miemiekurisu/atracdecoderrt>).
//! Only `crate::` module paths were rewritten to `crate::decoder::`; the
//! numeric code is untouched so it stays auditable against that reference.
//! SP (ATRAC1-family) streaming decoder.

pub(crate) mod data;
mod imdct;
mod pcm;
mod qmf;
mod spectrum;

pub use pcm::f32_to_s16;

use crate::decoder::tables::At1Tables;
use crate::decoder::DecodeError;

/// Streaming SP decoder with persistent per-channel transform state.
///
/// Mirrors the reference contract: the very first decoded frame primes the
/// filter history and emits no PCM; every later frame emits 512 samples per
/// output channel.
pub struct Atrac1 {
    tabs: At1Tables,
    in_ch: usize,
    out_ch: usize,
    frame_bytes: usize,
    hist: Vec<Vec<f32>>,
    qmf: Vec<Vec<f32>>,
    frames: u64,
}

impl Atrac1 {
    pub fn new(in_ch: usize, out_ch: usize) -> Atrac1 {
        assert!((1..=2).contains(&in_ch) && (1..=2).contains(&out_ch));
        Atrac1 {
            tabs: At1Tables::load(),
            in_ch,
            out_ch,
            frame_bytes: 212 * in_ch,
            hist: vec![vec![0f32; 512]; in_ch],
            qmf: vec![vec![0f32; 0x11d4 / 4]; in_ch],
            frames: 0,
        }
    }

    pub fn frame_bytes(&self) -> usize {
        self.frame_bytes
    }

    /// Decode one sound-unit frame, returning interleaved little-endian PCM16.
    pub fn frame(&mut self, raw: &[u8]) -> Result<Vec<u8>, DecodeError> {
        if raw.len() != self.frame_bytes {
            return Err(DecodeError::FrameLength);
        }
        let mut outs: Vec<Vec<f32>> = Vec::with_capacity(self.in_ch);
        for c in 0..self.in_ch {
            let chan = &raw[c * 212..(c + 1) * 212];
            let ls = ((c + 1) * 212).min(raw.len());
            let le = (ls + 2).min(raw.len());
            let look = &raw[ls..le];
            let spec = spectrum::decode_spectrum(chan, look, &self.tabs)?;
            let bands = imdct::inverse_bands(&spec.out, spec.modes, &mut self.hist[c], &self.tabs);
            outs.push(qmf::synthesis(
                &bands,
                &mut self.qmf[c],
                &self.tabs.qmf0,
                &self.tabs.qmf1,
            ));
        }

        if self.in_ch == 1 && self.out_ch == 2 {
            let dup = outs[0].clone();
            outs.push(dup);
        } else if self.in_ch == 2 && self.out_ch == 1 {
            let n = outs[0].len();
            let mut avg = vec![0f32; n];
            for i in 0..n {
                avg[i] = ((outs[1][i] as f64 + outs[0][i] as f64) * 0.5) as f32;
            }
            outs = vec![avg];
        }

        self.frames += 1;
        if self.frames == 1 {
            return Ok(Vec::new());
        }

        let nch = self.out_ch;
        let n = outs[0].len();
        let mut out = Vec::with_capacity(n * nch * 2);
        for i in 0..n {
            for ch in 0..nch {
                out.extend_from_slice(&pcm::f32_to_s16(outs[ch][i]).to_le_bytes());
            }
        }
        Ok(out)
    }

    /// Decode a whole payload of concatenated frames, optionally flushing with
    /// one trailing zero frame (the reference's explicit tail policy).
    pub fn decode(
        &mut self,
        payload: &[u8],
        append_zero_tail: bool,
    ) -> Result<Vec<u8>, DecodeError> {
        if payload.len() % self.frame_bytes != 0 {
            return Err(DecodeError::FrameLength);
        }
        let mut out = Vec::new();
        for chunk in payload.chunks(self.frame_bytes) {
            out.extend_from_slice(&self.frame(chunk)?);
        }
        if append_zero_tail {
            let zero = vec![0u8; self.frame_bytes];
            out.extend_from_slice(&self.frame(&zero)?);
        }
        Ok(out)
    }
}
