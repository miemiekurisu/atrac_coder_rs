//! Merged verbatim from the frozen reference crate `atrac_decoder` 0.1.1
//! (GPL-3.0-or-later, <https://github.com/miemiekurisu/atracdecoderrt>).
//! Only `crate::` module paths were rewritten to `crate::decoder::`; the
//! numeric code is untouched so it stays auditable against that reference.
//! ATRAC3 spectral entropy decode: tonal components then regular groups.
//!
//! Faithful port of the valid-frame path used by the streaming controller
//! (`recover_tonal` + zero-padded look-ahead). Coefficients are additively
//! de-quantized with the reference's f64-intermediate, f32-store rounding.

use crate::decoder::atrac3::bits::peek;
use crate::decoder::atrac3::gain_parser::{channel_data, parse_gain_fields};
use crate::decoder::atrac3::tables::{At3Tables, GROUP_BOUNDARIES};
use crate::decoder::DecodeError;

pub struct EntropyResult {
    pub out: Vec<f32>, // 1024
    pub used: usize,
    pub cursor: u32,
    pub rejected: bool,
}

/// VLC lookup plus additive de-quantization over `[start, end)`.
///
/// Returns the new bit cursor and the number of codewords consumed, or
/// `Err(count)` when the lookup selects a rejected symbol (partial writes
/// remain in `spectrum`, exactly as in the reference).
fn coefficients(
    data: &[u8],
    mut pos: u32,
    mode: u32,
    sel: usize,
    scale: f32,
    start: usize,
    end: usize,
    spectrum: &mut [f32],
    t: &At3Tables,
) -> Result<(u32, usize), usize> {
    let idx = (mode as usize) * 7 + sel;
    let width = (if sel == 0 { 32 } else { 16 }) - t.desc[idx][0];
    let mut count = 0usize;
    let mut k = start;
    while k < end {
        let sym_index = peek(data, pos, width) as usize;
        let symbol = t.values[idx * 1024 + sym_index] as usize;
        if symbol >= 128 {
            return Err(count);
        }
        let n = t.lengths[idx * 256 + symbol];
        pos += n;
        let jmax = if sel == 0 { 2 } else { 1 };
        for j in 0..jmax {
            let q = t.quant[sel * 257 + symbol + j] as f64;
            spectrum[k] = ((scale as f64) * q + (spectrum[k] as f64)) as f32;
            k += 1;
        }
        count += 1;
    }
    Ok((pos, count))
}

struct Ent<'a> {
    data: &'a [u8],
    pos: u32,
    out: Vec<f32>,
    t: &'a At3Tables,
    rejected: bool,
}

impl Ent<'_> {
    #[inline]
    fn get(&mut self, n: u32) -> u32 {
        let r = peek(self.data, self.pos, n);
        self.pos += n;
        r
    }

    fn coeff(&mut self, mode: u32, sel: usize, scale_idx: u32, lo: usize, hi: usize) {
        let scale = self.t.scale[scale_idx as usize];
        match coefficients(
            self.data,
            self.pos,
            mode,
            sel,
            scale,
            lo,
            hi,
            &mut self.out,
            self.t,
        ) {
            Ok((p, _)) => self.pos = p,
            Err(_) => self.rejected = true, // cursor not committed
        }
    }

    /// Tonal-component pass. `Err(())` marks a reserved/invalid tonal field.
    fn decode_tonal(
        &mut self,
        tones: u32,
        band_header: u32,
        mut extent: usize,
    ) -> Result<usize, ()> {
        if tones == 0 {
            return Ok(extent);
        }
        let mode = self.get(2);
        if !(mode == 0 || mode == 1 || mode == 3) {
            return Err(());
        }
        let mut components = 0usize;
        for _ in 0..tones {
            let mask = self.get(band_header + 1);
            let length = self.get(3) + 1;
            let sel = self.get(3) as i64 - 1;
            if sel <= 0 {
                return Err(());
            }
            let m = if mode == 3 { self.get(1) } else { mode };
            for b in 0..(band_header + 1) as usize {
                if mask & (1 << (band_header as usize - b)) == 0 {
                    continue;
                }
                for sub in 0..4usize {
                    let runs = self.get(3);
                    for _ in 0..runs {
                        let scale = self.get(6);
                        let lo = b * 256 + sub * 64 + self.get(6) as usize;
                        let hi = (lo + length as usize).min(1024);
                        let previous_count = components;
                        components += 1;
                        if previous_count == 0x40 {
                            return Err(());
                        }
                        if hi > extent {
                            extent = hi;
                        }
                        self.coeff(m, sel as usize, scale, lo, hi);
                    }
                }
            }
        }
        Ok(extent)
    }
}

pub fn decode_spectrum(
    frame: &[u8],
    lp4: bool,
    ch: usize,
    t: &At3Tables,
) -> Result<EntropyResult, DecodeError> {
    let fields = parse_gain_fields(frame, lp4, ch)?;
    let data = channel_data(frame, lp4, ch)?;
    let mut e = Ent {
        data: &data,
        pos: fields.cursor,
        out: vec![0f32; 1024],
        t,
        rejected: false,
    };

    let tones = e.get(5);
    let extent;
    match e.decode_tonal(tones, fields.band_header, fields.gain_extent) {
        Ok(ext) => extent = ext,
        Err(()) => {
            extent = 0;
            e.rejected = true;
        }
    }

    let groups = (e.get(5) + 1) as usize;
    let mode = e.get(1);
    let mut selectors = Vec::with_capacity(groups);
    for _ in 0..groups {
        selectors.push(e.get(3) as i64 - 1);
    }
    let mut scales = Vec::with_capacity(groups);
    for &s in &selectors {
        scales.push(if s >= 0 { Some(e.get(6)) } else { None });
    }
    for i in 0..groups {
        let s = selectors[i];
        if s >= 0 {
            e.coeff(
                mode,
                s as usize,
                scales[i].unwrap(),
                GROUP_BOUNDARIES[i],
                GROUP_BOUNDARIES[i + 1],
            );
        }
    }
    let regular_extent = GROUP_BOUNDARIES[groups];
    let used = extent.max(regular_extent);

    Ok(EntropyResult {
        out: e.out,
        used,
        cursor: e.pos,
        rejected: e.rejected,
    })
}
