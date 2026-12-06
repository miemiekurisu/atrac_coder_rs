//! `ea3_container.py`: unencrypted EA3 container, encoder side.
//!
//! Structural header, explicit caller-provided content identifier, size estimate
//! and the version-1 unencrypted header-finalize session are 1:1 with the frozen
//! reference.  No original content-ID generation, protected metadata or encrypted
//! container implementation exists here.

use crate::atrac3plus::bits::CoreError;
use crate::atrac3plus::encoder::core::EncoderCore;
use crate::atrac3plus::encoder::error::{
    runtime, runtime_owned, type_error, value, EncoderError, EncoderResult,
};
use crate::atrac3plus::encoder::stream::{EncodeResult, EncoderStream, E_CODEC_INPUT, S_OK};
use crate::atrac3plus::encoder::value::{ByteInput, IntInput, ProcessFlag};
use crate::atrac3plus::stream::{estimate_oma_bytes, frame_bytes_for_rate, split_oma, Ea3Header};

/// `PCM_BYTES` as used by the container estimate.
pub const PCM_BYTES: usize = crate::atrac3plus::encoder::schedule::PCM_BYTES;

/// Forward a decoder-side domain error into the encoder error surface.
///
/// Both layers share the same verbatim reference messages, so only the concrete
/// exception class changes: the container raises `ValueError`.
fn forward(error: CoreError) -> EncoderError {
    match error {
        CoreError::Domain(message) | CoreError::Unmodelled(message) => EncoderError::Value(message),
        CoreError::Rejected(_, _, message) => EncoderError::Value(message),
        CoreError::TooLarge => {
            value("aligned PCM byte count within uint32 arithmetic range required")
        }
    }
}

/// `content_id` keyword-argument domain.
///
/// `EA3Header.minimal` requires `isinstance(content_id, bytes)` *and* a length of
/// exactly 20, so a `bytearray` is rejected exactly like a `str` would be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CidInput {
    /// The keyword was omitted / `None`.
    Absent,
    /// A real `bytes` object, whatever its length.
    Bytes(Vec<u8>),
    /// Any other Python object, including `bytearray` and `memoryview`.
    NonBytes,
}

impl CidInput {
    /// Validate as `EA3Header.minimal` does.
    pub fn validate(&self) -> EncoderResult<Option<[u8; 20]>> {
        match self {
            CidInput::Absent => Ok(None),
            CidInput::NonBytes => Err(value("content_id must be exactly 20 bytes")),
            CidInput::Bytes(payload) => {
                if payload.len() != 20 {
                    return Err(value("content_id must be exactly 20 bytes"));
                }
                let mut id = [0u8; 20];
                id.copy_from_slice(payload);
                Ok(Some(id))
            }
        }
    }
}

/// `estimate_oma_bytes(pcm_bytes, rate)` for a real Python `int`.
///
/// The supported range avoids the 32-bit overflow of the original
/// `length + block - 1` expression.  This is an estimate, not a promise for
/// arbitrary `Process` sequences.
pub fn estimate_checked(pcm_bytes: i64, rate: i64) -> EncoderResult<usize> {
    let limit = i64::from(u32::MAX) - (PCM_BYTES as i64 - 1);
    if pcm_bytes < 0 || pcm_bytes > limit || pcm_bytes % 4 != 0 {
        return Err(value(
            "aligned PCM byte count within uint32 arithmetic range required",
        ));
    }
    let rate = u32::try_from(rate).unwrap_or(u32::MAX);
    estimate_oma_bytes(pcm_bytes as u64, rate).map_err(forward)
}

/// `estimate_oma_bytes` with the Python argument-type domain.
pub fn estimate_typed(pcm_bytes: IntInput, rate: i64) -> EncoderResult<usize> {
    match pcm_bytes {
        IntInput::Int(pcm_bytes) => estimate_checked(pcm_bytes, rate),
        IntInput::Other => Err(value(
            "aligned PCM byte count within uint32 arithmetic range required",
        )),
    }
}

/// `EA3Header.minimal(rate, content_id=...)`.
///
/// The reference checks `rate` before `content_id`, so the order is observable.
pub fn minimal_header(rate: i64, content_id: CidInput) -> EncoderResult<Ea3Header> {
    let rate = match u32::try_from(rate) {
        Ok(rate) if frame_bytes_for_rate(rate).is_some() => rate,
        _ => return Err(value("unsupported stereo rate")),
    };
    let content_id = content_id.validate()?;
    Ea3Header::minimal(rate, content_id).map_err(forward)
}

/// `encoder_candidate.oma_header(rate)`: minimal unencrypted header bytes.
pub fn oma_header(rate: i64) -> EncoderResult<Vec<u8>> {
    Ok(minimal_header(rate, CidInput::Absent)?.raw)
}

/// `EA3Header.parse(raw)`: bare unencrypted 96-byte header validation only.
///
/// Split out of [`split_checked`] because the reference exposes header parsing on
/// its own, and the exact `ValueError` for each malformed shape (wrong magic,
/// wrong codec ID, wrong length, unsupported parameter byte) is observable there
/// without any payload present.
pub fn parse_header(raw: &[u8]) -> EncoderResult<Ea3Header> {
    Ea3Header::parse(raw).map_err(forward)
}

/// `split_oma(data)`: validated header plus raw payload.
pub fn split_checked(data: &[u8]) -> EncoderResult<(Ea3Header, Vec<u8>)> {
    let (header, payload) = split_oma(data).map_err(forward)?;
    Ok((header, payload.to_vec()))
}

/// `split_oma` with the Python argument-type domain.
pub fn split_typed(data: ByteInput<'_>) -> EncoderResult<(Ea3Header, Vec<u8>)> {
    if data.bytes().is_none() {
        return Err(type_error("OMA bytes required"));
    }
    split_checked(data.bytes().unwrap_or(&[]))
}

/// `iter_oma_frames(data)`, collected.
pub fn oma_frames(data: &[u8]) -> EncoderResult<Vec<Vec<u8>>> {
    let (header, payload) = split_checked(data)?;
    let width = header.frame_bytes().max(1);
    Ok(payload.chunks(width).map(<[u8]>::to_vec).collect())
}

/// `iter_oma_frames` with the Python argument-type domain.
pub fn oma_frames_typed(data: ByteInput<'_>) -> EncoderResult<Vec<Vec<u8>>> {
    if data.bytes().is_none() {
        return Err(type_error("OMA bytes required"));
    }
    oma_frames(data.bytes().unwrap_or(&[]))
}

/// `EA3EncoderSession`: plain EA3 v1 Setup / Process / header Finalize.
///
/// The caller supplies optional 20-byte opaque metadata.  PCM finalize is
/// `process(..., 2)`; header finalize is separate and does not implicitly encode
/// buffered PCM.  The supported metadata session is single-use, like the observed
/// native unencrypted Setup/Finalize path.
#[derive(Clone, Debug)]
pub struct Ea3EncoderSession<C: EncoderCore> {
    /// `EA3EncoderSession.estimate`.
    pub estimate: usize,
    /// `EA3EncoderSession.header`.
    pub header: Ea3Header,
    /// `EA3EncoderSession.stream`.
    pub stream: EncoderStream<C>,
}

impl<C: EncoderCore> Ea3EncoderSession<C> {
    /// `EA3EncoderSession.__init__`: estimate, then header, then stream.
    pub fn new(
        pcm_bytes: i64,
        rate: i64,
        content_id: CidInput,
        core: C,
    ) -> EncoderResult<Ea3EncoderSession<C>> {
        let estimate = estimate_checked(pcm_bytes, rate)?;
        let header = minimal_header(rate, content_id)?;
        let stream = EncoderStream::new(rate, core)?;
        Ok(Ea3EncoderSession {
            estimate,
            header,
            stream,
        })
    }

    /// `EA3EncoderSession.process`.
    pub fn process(&mut self, pcm: &[u8], flag: i64) -> Result<EncodeResult, EncoderError> {
        self.stream.process(pcm, flag)
    }

    /// `EA3EncoderSession.process` with the Python input/flag domains.
    pub fn process_typed(
        &mut self,
        pcm: ByteInput<'_>,
        flag: ProcessFlag,
    ) -> Result<EncodeResult, EncoderError> {
        self.stream.process_input(pcm, flag)
    }

    /// `EA3EncoderSession.finalize_header`.
    ///
    /// Native vt[6]: 61949925/6194996e bypass v2/extended updates for plain v1,
    /// 619499f6 calls 61947d71 to return the stored 96 bytes.
    pub fn finalize_header(&mut self) -> Result<EncodeResult, EncoderError> {
        if self.stream.closed {
            return Err(runtime("encoder session is closed"));
        }
        if self.stream.header_finalized {
            return Ok(EncodeResult::new(E_CODEC_INPUT, Vec::new()));
        }
        let result = EncodeResult::transferred(S_OK, self.header.raw.clone(), Some(true));
        self.stream.header_finalized = true;
        Ok(result)
    }

    /// `EA3EncoderSession.close`.
    pub fn close(&mut self) {
        self.stream.close();
    }

    /// `EA3EncoderSession.__enter__`.
    pub fn enter(&self) -> Result<(), EncoderError> {
        self.stream.enter()
    }

    /// `EA3EncoderSession.__exit__`.
    pub fn exit(&mut self) {
        self.close();
    }
}

/// `_encode_file(pcm, rate, content_id)` against a caller-supplied core.
///
/// The `with` block closes the session on every path, success or failure.
fn encode_file<C: EncoderCore>(
    pcm: ByteInput<'_>,
    rate: i64,
    content_id: CidInput,
    core: C,
) -> Result<Vec<u8>, EncoderError> {
    let payload = match pcm.bytes() {
        Some(payload) => payload.to_vec(),
        None => return Err(type_error("PCM bytes required")),
    };
    let mut session = Ea3EncoderSession::new(payload.len() as i64, rate, content_id, core)?;
    session.enter()?;
    let outcome = encode_session(&mut session, &payload);
    session.close();
    outcome
}

fn encode_session<C: EncoderCore>(
    session: &mut Ea3EncoderSession<C>,
    pcm: &[u8],
) -> Result<Vec<u8>, EncoderError> {
    let result = session.process(pcm, 2)?;
    if result.status != 0 {
        return Err(runtime_owned(format!(
            "encoder Process failed: {:#010x}",
            result.status
        )));
    }
    let header = session.finalize_header()?;
    if header.status != 0 {
        return Err(runtime_owned(format!(
            "encoder Header Finalize failed: {:#010x}",
            header.status
        )));
    }
    let mut file = header.payload;
    file.extend_from_slice(&result.payload);
    Ok(file)
}

/// `encode_oma(pcm, rate, content_id=...)`.
///
/// `content_id` is an explicit 20-byte Setup boundary input.  the upstream
/// pfcom generation is not reproduced, so this is not autonomous file parity.
/// Native: 619485b4 -> 6471149b; 619485c9 copies 20 bytes; 63903f30 copies those
/// bytes into the EA3 header.
pub fn encode_oma<C: EncoderCore>(
    pcm: &[u8],
    rate: i64,
    content_id: CidInput,
    core: C,
) -> Result<Vec<u8>, EncoderError> {
    encode_oma_typed(ByteInput::Bytes(pcm), rate, content_id, core)
}

/// `encode_oma` with the Python PCM argument-type domain.
pub fn encode_oma_typed<C: EncoderCore>(
    pcm: ByteInput<'_>,
    rate: i64,
    content_id: CidInput,
    core: C,
) -> Result<Vec<u8>, EncoderError> {
    if content_id == CidInput::Absent {
        return Err(EncoderError::ContentId);
    }
    encode_file(pcm, rate, content_id, core)
}

/// `encode_oma_minimal(pcm, rate)`: diagnostic-only zero identifier.
pub fn encode_oma_minimal<C: EncoderCore>(
    pcm: &[u8],
    rate: i64,
    core: C,
) -> Result<Vec<u8>, EncoderError> {
    encode_oma_minimal_typed(ByteInput::Bytes(pcm), rate, core)
}

/// `encode_oma_minimal` with the Python PCM argument-type domain.
pub fn encode_oma_minimal_typed<C: EncoderCore>(
    pcm: ByteInput<'_>,
    rate: i64,
    core: C,
) -> Result<Vec<u8>, EncoderError> {
    encode_file(pcm, rate, CidInput::Absent, core)
}

/// `HEADER_BYTES` re-exported for callers that only need the container.
pub use crate::atrac3plus::stream::HEADER_BYTES as ENCODER_HEADER_BYTES;
