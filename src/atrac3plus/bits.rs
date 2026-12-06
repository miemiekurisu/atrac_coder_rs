//! ATRAC3plus (R179 reference) decoder side: native bit reader.
//!
//! Mirrors `native_bitreader.py` / `native_dsp.py` of the frozen reference.
//! Decode-core mode always runs with `defer_core_boundary = true`, so every
//! fixed-width peek reads the zero-initialised physical scratch rather than the
//! logical payload; only callers that compare against `frame.len()` see the
//! logical length.

use crate::atrac3plus::tables::Vlc;

/// Native private decode scratch: configured length 0x2002 plus eight bytes.
pub const SCRATCH_BYTES: usize = 0x200A;

/// Errors raised by the native core for a single frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreError {
    /// Frame payload larger than the observed native scratch capacity.
    TooLarge,
    /// Reader asked for a width/cursor outside the verified domain.
    Domain(&'static str),
    /// A native leaf rejected the frame; `code` is the core error code.
    Rejected(u32, usize, &'static str),
    /// The reference implementation refuses to model this state at all.
    Unmodelled(&'static str),
}

impl CoreError {
    /// HRESULT the public decoder surfaces for a rejected frame.
    pub fn hresult(&self) -> u32 {
        match self {
            CoreError::Rejected(0x209, _, _) => 0x8004_0402,
            _ => 0x8007_0057,
        }
    }

    /// User-facing wording for a core failure, shared by the CLI and the decode front end.
    pub fn message(&self) -> String {
        match self {
            CoreError::TooLarge => "帧长度超出原生 scratch 容量".to_string(),
            CoreError::Domain(text) | CoreError::Unmodelled(text) => (*text).to_string(),
            CoreError::Rejected(code, position, reason) => {
                format!("原生解码器拒绝该帧: code=0x{code:08x} position={position} ({reason})")
            }
        }
    }
}

pub type CoreResult<T> = Result<T, CoreError>;

/// A logical ATRAC3plus frame plus its zero-initialised physical backing.
pub struct Frame {
    logical: usize,
    physical: [u8; SCRATCH_BYTES],
}

impl Frame {
    pub fn new(payload: &[u8]) -> CoreResult<Frame> {
        if payload.len() > SCRATCH_BYTES - 8 {
            return Err(CoreError::TooLarge);
        }
        let mut physical = [0u8; SCRATCH_BYTES];
        physical[..payload.len()].copy_from_slice(payload);
        Ok(Frame {
            logical: payload.len(),
            physical,
        })
    }

    /// `len(frame)` in the reference: the logical payload length in bytes.
    pub fn len(&self) -> usize {
        self.logical
    }

    pub fn is_empty(&self) -> bool {
        self.logical == 0
    }

    pub fn physical(&self) -> &[u8; SCRATCH_BYTES] {
        &self.physical
    }

    /// 295050 leaf: three-byte big-endian window shifted out of the scratch.
    pub fn read_physical(&self, position: usize, width: u32) -> CoreResult<(u32, usize)> {
        if !(1..=12).contains(&width) {
            return Err(CoreError::Domain(
                "outside verified physical reader input domain",
            ));
        }
        if position > 0x7fff_ffff_usize.wrapping_sub(width as usize) {
            return Err(CoreError::Domain("negative or unbounded cursor"));
        }
        if position >= 0x10000 {
            return Ok((0, position + width as usize));
        }
        let offset = position >> 3;
        if offset + 3 > SCRATCH_BYTES {
            return Err(CoreError::Domain("physical backing bytes not supplied"));
        }
        let window = ((self.physical[offset] as u32) << 16)
            | ((self.physical[offset + 1] as u32) << 8)
            | self.physical[offset + 2] as u32;
        let value = ((window << (position & 7)) & 0x00ff_ffff) >> (24 - width);
        Ok((value, position + width as usize))
    }

    /// `read_small`: 1..=4 bit fields on the physical window.
    #[inline]
    pub fn read_small(&self, position: usize, width: u32) -> CoreResult<(u32, usize)> {
        if !(1..=4).contains(&width) {
            return Err(CoreError::Domain("read_small width"));
        }
        self.read_physical(position, width)
    }

    /// `read_bits`: strict parser width domain {1,2,3,5,6,8,9}.
    #[inline]
    pub fn read_bits(&self, position: usize, width: u32) -> CoreResult<(u32, usize)> {
        if !matches!(width, 1 | 2 | 3 | 5 | 6 | 8 | 9) {
            return Err(CoreError::Domain(
                "outside dynamically verified width domain",
            ));
        }
        self.read_physical(position, width)
    }

    /// `read4`: four-bit literal with the strict full-window policy.
    #[inline]
    pub fn read4(&self, position: usize) -> CoreResult<(u32, usize)> {
        self.read_physical(position, 4)
    }

    /// `read_tone_bits` and the other tone/extra-noise fields go through
    /// `read_logical_bits`, which is the physical window in core mode.
    #[inline]
    pub fn read_logical(&self, position: usize, width: u32) -> CoreResult<(u32, usize)> {
        if !(1..=12).contains(&width) {
            return Err(CoreError::Domain("outside verified logical reader domain"));
        }
        self.read_physical(position, width)
    }

    /// 293c60 leaf. With `defer_core_boundary` the truncated-VLC check is
    /// deferred to the unit boundary, so it never fires here.
    pub fn read_vlc(&self, position: usize, table: &Vlc) -> CoreResult<(u32, usize)> {
        let (prefix, _) = self.read_physical(position, table.width)?;
        let symbol = *table
            .lookup
            .get(prefix as usize)
            .ok_or(CoreError::Domain("vlc prefix outside book"))?;
        let length = *table
            .lengths
            .get(symbol as usize)
            .ok_or(CoreError::Domain("vlc symbol outside book"))?;
        if !(1..=table.width).contains(&(length as u32)) {
            return Err(CoreError::Domain("unverified code length"));
        }
        Ok((symbol as u32, position + length as usize))
    }

    /// 294fc0..295040: OR-insertion writer used by the reference bit packer.
    pub fn write_bits(
        buffer: &mut [u8],
        position: usize,
        value: u32,
        width: u32,
    ) -> CoreResult<usize> {
        if !(1..=12).contains(&width) || position + width as usize > buffer.len() * 8 {
            return Err(CoreError::Domain("unverified writer domain"));
        }
        for i in 0..width {
            let p = position + i as usize;
            let bit = (value >> (width - 1 - i)) & 1;
            buffer[p / 8] |= ((bit & 1) as u8) << (7 - p % 8);
        }
        Ok(position + width as usize)
    }
}

/// Signed byte as the reference reads it (`int.from_bytes(..., signed=True)`).
#[inline]
pub fn signed_byte(value: u8) -> i32 {
    value as i8 as i32
}

/// `round()` on a value that is already exactly binary32: banker's rounding.
pub fn pcm16_from_f32(value: f32) -> CoreResult<i16> {
    if !value.is_finite() {
        return Err(CoreError::Domain("exceptional pcm operand"));
    }
    let rounded = value.round_ties_even();
    Ok(rounded.clamp(-32768.0, 32767.0) as i16)
}
