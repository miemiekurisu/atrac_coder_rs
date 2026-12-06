//! Restricted reference ATRAC3plus PCM16LE stereo decode stream plus the
//! unencrypted EA3 container helpers (`decoder_stream.py`, `ea3_container.py`).
//!
//! Scope is the audited single stereo unit, the ten supported frame sizes and
//! the observed input/Finalize/position semantics of `Decode8`.

use crate::atrac3plus::bits::CoreResult;
use crate::atrac3plus::common::domain;
use crate::atrac3plus::decoder::{Decoder, NO_CORE_CODE};

/// `S_OK`.
pub const S_OK: u32 = 0;
/// `E_INVALIDARG`.
pub const E_INVALIDARG: u32 = 0x8007_0057;
/// `E_FRAME`.
pub const E_FRAME: u32 = 0x8004_0402;
/// `UNKNOWN_CONTEXT`.
pub const UNKNOWN_CONTEXT: u32 = 0xffff_ffff;

/// 0x61969EF8, original little-endian binary64 bits.  Never replace with a
/// rounded decimal constant or a derived `1000 / sample_rate` expression.
const NATIVE_CONTEXT_MULTIPLIER: f64 = f64::from_bits(u64::from_le_bytes([
    0xce, 0x05, 0xa6, 0xf2, 0x4e, 0x38, 0x97, 0x3f,
]));

/// `DecodeStream.STARTUP_SAMPLES`.
pub const STARTUP_SAMPLES: usize = 368;
/// `DecodeStream.BYTES_PER_SAMPLE_PAIR`.
pub const BYTES_PER_SAMPLE_PAIR: usize = 4;

/// `_native_ms`: nonnegative sample position -> truncated millisecond context.
///
/// The intermediate binary64 product is preserved before truncation; native
/// 6195534c performs a float-to-integer truncation.
pub fn native_ms(samples: i64) -> u32 {
    (samples as f64 * NATIVE_CONTEXT_MULTIPLIER) as i64 as u32
}

/// `DecodeBatchResult`.
pub struct DecodeResult {
    pub status: u32,
    pub pcm: Vec<u8>,
    pub context: u32,
    /// Observed COM output allocation; `None` means unestablished ownership.
    pub native_buffer_transferred: Option<bool>,
    /// Verified native terminal-dispatch diagnostic (`None` when unmodelled).
    pub core_error_code: Option<u32>,
    pub core_error_position: Option<usize>,
}

impl DecodeResult {
    fn rejected_frame(core: Option<(u32, usize)>) -> DecodeResult {
        let (code, position) = match core {
            Some((code, position)) if code != NO_CORE_CODE => (Some(code), Some(position)),
            _ => (None, None),
        };
        DecodeResult {
            status: E_FRAME,
            pcm: Vec::new(),
            context: UNKNOWN_CONTEXT,
            native_buffer_transferred: Some(false),
            core_error_code: code,
            core_error_position: position,
        }
    }
}

/// Counterpart of `DecodeStream`.
pub struct DecodeStream {
    frame_bytes: usize,
    decoder: Option<Decoder>,
    closed: bool,
    core_suppressed: bool,
    output_frames: u64,
    position_samples: i64,
}

impl DecodeStream {
    /// `DecodeStream.__init__`.
    pub fn new(frame_bytes: usize) -> CoreResult<DecodeStream> {
        let decoder = Decoder::new(Some(frame_bytes)).map_err(|_| {
            crate::atrac3plus::bits::CoreError::Unmodelled("unsupported native stereo frame size")
        })?;
        let mut stream = DecodeStream {
            frame_bytes,
            decoder: Some(decoder),
            closed: false,
            core_suppressed: true,
            output_frames: 0,
            position_samples: 0,
        };
        stream.reset()?;
        Ok(stream)
    }

    pub fn frame_bytes(&self) -> usize {
        self.frame_bytes
    }

    /// `DecodeStream.reset`.
    pub fn reset(&mut self) -> CoreResult<()> {
        if self.closed {
            return Err(domain("decoder stream is closed"));
        }
        if let Some(decoder) = self.decoder.as_mut() {
            decoder.reset();
        }
        self.core_suppressed = true;
        self.output_frames = 0;
        self.position_samples = 0;
        Ok(())
    }

    /// `DecodeStream.decode_batch`.
    pub fn decode_batch(&mut self, data: &[u8], finalize: bool) -> CoreResult<DecodeResult> {
        if self.closed {
            return Err(domain("decoder stream is closed"));
        }
        // Length error precedes the flag reset and does not affect state.
        if !data.is_empty() && data.len() % self.frame_bytes != 0 {
            return Ok(DecodeResult {
                status: E_INVALIDARG,
                pcm: Vec::new(),
                context: UNKNOWN_CONTEXT,
                native_buffer_transferred: Some(false),
                core_error_code: None,
                core_error_position: None,
            });
        }
        let outcome = self.decode_validated(data, finalize);
        if outcome.is_err() {
            self.close();
        }
        outcome
    }

    fn decode_validated(&mut self, data: &[u8], final_flag: bool) -> CoreResult<DecodeResult> {
        if final_flag {
            // Lower decoder history resets at dispatch; the outer sample
            // position commits only on success (61929a2d..61929a4a).
            let position = self.position_samples;
            self.reset()?;
            self.position_samples = position;
        }
        let mut pending: Vec<Vec<u8>> = Vec::new();
        for chunk in data.chunks(self.frame_bytes) {
            let raw = match self.decoder.as_mut() {
                Some(decoder) => match decoder.decode_frame(chunk) {
                    Ok(frame) => frame.pcm,
                    Err(crate::atrac3plus::bits::CoreError::Rejected(code, position, _)) => {
                        // Only explicitly classified native frame errors map to
                        // E_FRAME; the outer call suppresses all pending PCM.
                        return Ok(DecodeResult::rejected_frame(Some((code, position))));
                    }
                    Err(other) => return Err(other),
                },
                None => return Err(domain("decoder stream is closed")),
            };
            if self.core_suppressed {
                self.core_suppressed = false;
                continue;
            }
            let mut raw = raw;
            if self.output_frames == 0 {
                raw.drain(..STARTUP_SAMPLES * BYTES_PER_SAMPLE_PAIR);
            }
            self.output_frames += 1;
            pending.push(raw);
        }
        let mut pcm: Vec<u8> = Vec::new();
        for part in &pending {
            pcm.extend_from_slice(part);
        }
        if final_flag {
            // Native 61929a43 sets +88/+8c to -1 before returning context.
            self.position_samples = -1;
            return Ok(DecodeResult {
                status: S_OK,
                pcm,
                context: UNKNOWN_CONTEXT,
                native_buffer_transferred: Some(true),
                core_error_code: None,
                core_error_position: None,
            });
        }
        let context = if self.position_samples >= 0 {
            native_ms(self.position_samples)
        } else {
            UNKNOWN_CONTEXT
        };
        if self.position_samples >= 0 {
            self.position_samples += (pcm.len() / BYTES_PER_SAMPLE_PAIR) as i64;
        }
        Ok(DecodeResult {
            status: S_OK,
            pcm,
            context,
            native_buffer_transferred: Some(true),
            core_error_code: None,
            core_error_position: None,
        })
    }

    /// `DecodeStream.close`.
    pub fn close(&mut self) {
        self.closed = true;
        self.decoder = None;
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }
}

// ---------------------------------------------------------------------------
// Unencrypted EA3 container
// ---------------------------------------------------------------------------

/// `ea3_container.HEADER_BYTES`.
pub const HEADER_BYTES: usize = 96;

/// kbps -> frame bytes for the ten audited 44.1 kHz stereo modes.
pub const RATE_FRAME_BYTES: [(u32, usize); 10] = [
    (32, 192),
    (48, 280),
    (64, 376),
    (96, 560),
    (128, 744),
    (160, 936),
    (192, 1120),
    (256, 1488),
    (320, 1864),
    (352, 2048),
];

/// `ea3_container.PCM_BYTES`.
pub const PCM_BYTES: usize = crate::atrac3plus::synthesis::BLOCK_SAMPLES * 4;

const MAGIC: [u8; 8] = [b'E', b'A', b'3', 1, 0, 0x60, 0xff, 0xff];

pub fn rate_for_frame_bytes(frame_bytes: usize) -> Option<u32> {
    RATE_FRAME_BYTES
        .iter()
        .find(|(_, size)| *size == frame_bytes)
        .map(|(rate, _)| *rate)
}

pub fn frame_bytes_for_rate(rate: u32) -> Option<usize> {
    RATE_FRAME_BYTES
        .iter()
        .find(|(candidate, _)| *candidate == rate)
        .map(|(_, size)| *size)
}

/// `estimate_oma_bytes`: reference Setup estimate for one unencrypted stereo stream.
pub fn estimate_oma_bytes(pcm_bytes: u64, rate: u32) -> CoreResult<usize> {
    if pcm_bytes > u64::from(u32::MAX) - (PCM_BYTES as u64 - 1) || pcm_bytes % 4 != 0 {
        return Err(domain(
            "aligned PCM byte count within uint32 arithmetic range required",
        ));
    }
    let size = frame_bytes_for_rate(rate).ok_or_else(|| domain("unsupported stereo rate"))?;
    let frames = if pcm_bytes == 0 {
        0
    } else {
        (pcm_bytes + PCM_BYTES as u64 - 1) / PCM_BYTES as u64 + 2
    };
    Ok(HEADER_BYTES + frames as usize * size)
}

/// `EA3Header`: read-only validated header.
#[derive(Clone, Debug)]
pub struct Ea3Header {
    pub rate: u32,
    pub raw: Vec<u8>,
}

impl Ea3Header {
    pub fn frame_bytes(&self) -> usize {
        frame_bytes_for_rate(self.rate).unwrap_or(0)
    }

    /// 20 opaque metadata bytes.
    pub fn content_id(&self) -> &[u8] {
        &self.raw[12..32]
    }

    /// `EA3Header.parse`.
    pub fn parse(header: &[u8]) -> CoreResult<Ea3Header> {
        if header.len() != HEADER_BYTES || header[..8] != MAGIC {
            return Err(domain("expected bare unencrypted 96-byte EA3 header"));
        }
        if header[32] != 1 {
            return Err(domain("expected ATRAC3plus codec ID"));
        }
        let params = u32::from_be_bytes([0, header[33], header[34], header[35]]);
        let n = (params & 0x3ff) + 1;
        let frame_bytes = usize::try_from(n * 8).unwrap_or(usize::MAX);
        if (params >> 10) != 10 || rate_for_frame_bytes(frame_bytes).is_none() {
            return Err(domain("unsupported EA3 stereo 44.1 kHz parameters"));
        }
        Ok(Ea3Header {
            rate: rate_for_frame_bytes(frame_bytes).unwrap_or(0),
            raw: header.to_vec(),
        })
    }

    /// `EA3Header.minimal`.
    pub fn minimal(rate: u32, content_id: Option<[u8; 20]>) -> CoreResult<Ea3Header> {
        let size = frame_bytes_for_rate(rate).ok_or_else(|| domain("unsupported stereo rate"))?;
        let mut header = vec![0u8; HEADER_BYTES];
        header[..8].copy_from_slice(&MAGIC);
        // OMGUtils RVA 0x3f30..0x3f5c clears +8 and copies 20 bytes to +12.
        if let Some(id) = content_id {
            header[12..32].copy_from_slice(&id);
        }
        header[32] = 1;
        let params = (1u32 << 13) | (2u32 << 10) | (size as u32 / 8 - 1);
        let encoded = params.to_be_bytes();
        header[33..36].copy_from_slice(&encoded[1..]);
        Ea3Header::parse(&header)
    }
}

/// `split_oma`: validated header plus raw payload.
pub fn split_oma(data: &[u8]) -> CoreResult<(Ea3Header, &[u8])> {
    let prefix = if data.len() >= HEADER_BYTES {
        &data[..HEADER_BYTES]
    } else {
        data
    };
    let header = Ea3Header::parse(prefix)?;
    let payload = &data[HEADER_BYTES..];
    if payload.len() % header.frame_bytes() != 0 {
        return Err(domain("incomplete final compressed frame"));
    }
    Ok((header, payload))
}
