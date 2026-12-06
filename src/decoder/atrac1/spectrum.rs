//! Merged verbatim from the frozen reference crate `atrac_decoder` 0.1.1
//! (GPL-3.0-or-later, <https://github.com/miemiekurisu/atracdecoderrt>).
//! Only `crate::` module paths were rewritten to `crate::decoder::`; the
//! numeric code is untouched so it stays auditable against that reference.
//! SP spectral de-quantization: bit reader plus table-driven inverse quantize.

use crate::decoder::tables::At1Tables;
use crate::decoder::DecodeError;

/// MSB-first bit reader over the sound unit plus up to two look-ahead bytes.
struct Reader<'a> {
    raw: &'a [u8],
    pos: u32,
}

impl Reader<'_> {
    #[inline]
    fn get(&mut self, n: u32) -> u32 {
        let p = self.pos;
        if p >= 1696 {
            self.pos += n;
            return 0;
        }
        let i = (p / 8) as usize;
        let b0 = *self.raw.get(i).unwrap_or(&0) as u32;
        let b1 = *self.raw.get(i + 1).unwrap_or(&0) as u32;
        let b2 = *self.raw.get(i + 2).unwrap_or(&0) as u32;
        let w = (b0 << 16) | (b1 << 8) | b2;
        let v = ((w << (p % 8)) & 0x00ff_ffff) >> (24 - n);
        self.pos += n;
        v
    }
}

/// Decoded spectral coefficients plus the three per-band transform modes.
pub struct SpectrumOut {
    pub out: [f32; 512],
    pub modes: [u32; 3],
}

pub fn decode_spectrum(
    chan: &[u8],
    look: &[u8],
    t: &At1Tables,
) -> Result<SpectrumOut, DecodeError> {
    if chan.len() != 212 {
        return Err(DecodeError::FrameLength);
    }
    let mut buf = Vec::with_capacity(chan.len() + look.len());
    buf.extend_from_slice(chan);
    buf.extend_from_slice(look);
    let mut r = Reader { raw: &buf, pos: 0 };

    let h = r.get(8);
    let m = [(h >> 6) & 3, (h >> 4) & 3, (h >> 2) & 3];
    if !(m[0] == 0 || m[0] == 2) || !(m[1] == 0 || m[1] == 2) || !(m[2] == 0 || m[2] == 3) {
        return Err(DecodeError::InvalidTransformMode);
    }
    let modes = [2 - m[0], 2 - m[1], 3 - m[2]];
    let h2 = r.get(8);
    let n = t.counts[(h2 >> 5) as usize] as usize;

    let mut wl = [0u32; 52];
    for item in wl.iter_mut().take(n) {
        *item = r.get(4);
    }
    let mut sf = [0u32; 52];
    for item in sf.iter_mut().take(n) {
        *item = r.get(6);
    }

    let mut out = [0f32; 512];
    let mut offset = 0usize;
    for band in 0..3 {
        let mode = modes[band] as usize;
        let g0 = t.bounds[band] as usize;
        let g1 = t.bounds[band + 1] as usize;
        for g in g0..g1 {
            let width = t.width[wl[g] as usize];
            let size = t.sizes[g] as usize;
            for k in 0..size {
                let idx = t.reorder[(offset + k) * 4 + mode] as usize;
                if width != 0 {
                    let mut v = r.get(width) as i64;
                    if v & (1i64 << (width - 1)) != 0 {
                        v -= 1i64 << width;
                    }
                    let denom = ((1i64 << (width - 1)) - 1) as f64;
                    out[idx] = ((v as f64) * t.scale[sf[g] as usize] / denom) as f32;
                } else {
                    out[idx] = 0.0;
                }
            }
            offset += size;
        }
    }
    Ok(SpectrumOut { out, modes })
}
