//! Merged verbatim from the frozen reference crate `atrac_decoder` 0.1.1
//! (GPL-3.0-or-later, <https://github.com/miemiekurisu/atracdecoderrt>).
//! Only `crate::` module paths were rewritten to `crate::decoder::`; the
//! numeric code is untouched so it stays auditable against that reference.
//! LP2/LP4 (ATRAC3-family) streaming decoder.

pub mod bits;
pub mod consts;
pub(crate) mod data;
pub mod ea3;
pub mod entropy;
pub mod fft;
pub mod gain;
pub mod gain_parser;
pub mod joint_stereo;
pub mod pcm;
pub mod postrotate;
pub mod preprocess;
pub mod qmf;
pub mod spectral_chain;
pub mod tables;

use crate::decoder::DecodeError;
use entropy::decode_spectrum;
use gain_parser::{lp4_retained_bytes, parse_gain_fields};
use preprocess::preprocess;
use spectral_chain::{ChannelUnit, SpectralDecoder};
use tables::At3Tables;

/// Signed right-channel bit budget used by the LP4 boundary check.
fn right_bit_budget(frame: &[u8], left_cursor: u32) -> i64 {
    let retained = lp4_retained_bytes(frame) as i64;
    let remaining = retained - (((left_cursor as i64) + 7) >> 3);
    remaining * 8 + 16
}

/// Streaming LP2/LP4 decoder with persistent DSP state.
pub struct Atrac3 {
    lp4: bool,
    frame_bytes: usize,
    tables: At3Tables,
    dsp: SpectralDecoder,
}

impl Atrac3 {
    pub fn new(lp4: bool) -> Atrac3 {
        Atrac3 {
            lp4,
            frame_bytes: if lp4 { 192 } else { 384 },
            tables: At3Tables::load(),
            dsp: SpectralDecoder::new(lp4),
        }
    }

    pub fn frame_bytes(&self) -> usize {
        self.frame_bytes
    }

    /// Decode one frame, returning interleaved PCM16 (empty on the first).
    pub fn decode_frame(&mut self, frame: &[u8]) -> Result<Vec<u8>, DecodeError> {
        if frame.len() != self.frame_bytes {
            return Err(DecodeError::FrameLength);
        }
        let frame = preprocess(frame, self.lp4);
        self.dsp.begin_frame();

        let mut cursors = [0u32; 2];
        let mut parser_error = false;
        let mut built: Vec<ChannelUnit> = Vec::with_capacity(2);
        for ch in 0..2 {
            let unit = decode_spectrum(&frame, self.lp4, ch, &self.tables)?;
            let fields = parse_gain_fields(&frame, self.lp4, ch)?;
            cursors[ch] = unit.cursor;
            parser_error |= unit.rejected;
            built.push(ChannelUnit {
                fields,
                used: unit.used,
                spectrum: unit.out,
            });
        }
        if self.lp4 && (cursors[1] as i64) > right_bit_budget(&frame, cursors[0]) {
            parser_error = true;
        }

        let units: [ChannelUnit; 2] = built
            .try_into()
            .map_err(|_| DecodeError::UnsupportedProfile)?;
        self.dsp.decode_units(&units, parser_error, &self.tables)
    }

    /// Decode a payload of concatenated raw frames.
    pub fn decode_payload(&mut self, payload: &[u8]) -> Result<Vec<u8>, DecodeError> {
        if payload.len() % self.frame_bytes != 0 {
            return Err(DecodeError::FrameLength);
        }
        let mut out = Vec::new();
        for chunk in payload.chunks(self.frame_bytes) {
            out.extend_from_slice(&self.decode_frame(chunk)?);
        }
        Ok(out)
    }
}
