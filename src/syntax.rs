//! ATRAC3 syntax layer: Huffman/CLC symbol serialization plus the
//! SSE "magic number" spectral requantizer.
//!
//! Mirrors `atrac3_independent/reencode.py` (`Huff`, `coefficients`) and
//! `r46_integration/ref_sound_unit_writer_r46.py`
//! (`quantize_spectral`, `encode_symbols`).

use crate::bits::BitSink;
use crate::quantizer::scale_factor_raw;
use crate::tables::{BAND_EDGES, CLC_LEN, HUFF_PAIRS, MANTISSA_CLC, MANTISSA_VLC};

/// Real entry count of every `HUFF_PAIRS` row (the table is padded to 63).
pub const HUFF_COUNTS: [usize; 7] = [9, 5, 7, 9, 15, 31, 63];

/// `np.float32(12582912.0)`: the SSE addps integer-rounding magic.
pub const MAGIC_F32: f32 = 12_582_912.0;

/// `MASK = {1:3, 2:7, 3:7, 4:15, 5:15, 6:31, 7:63}`.
pub const SYMBOL_MASK: [u32; 8] = [0, 3, 7, 7, 15, 15, 31, 63];

/// Canonical Huffman codebook (`reencode.Huff`).
#[derive(Clone, Debug)]
pub struct Huff {
    base: i32,
    codes: Vec<Option<(u32, u32)>>,
    maxlen: u32,
}

impl Huff {
    /// Build the incremental code table exactly like `Huff.__init__`.
    pub fn new(pairs: &[(i32, u32)]) -> Result<Self, String> {
        if pairs.is_empty() {
            return Err("unordered codebook".to_string());
        }
        let mut code: u32 = 0;
        let mut prev = pairs[0].1;
        let mut base = i32::MAX;
        let mut top = i32::MIN;
        let mut entries = Vec::with_capacity(pairs.len());
        for &(symbol, n) in pairs {
            if n < prev {
                return Err("unordered codebook".to_string());
            }
            code <<= n - prev;
            let sym = symbol - 31;
            entries.push((sym, code, n));
            if sym < base {
                base = sym;
            }
            if sym > top {
                top = sym;
            }
            code += 1;
            prev = n;
        }
        let len = (top - base + 1) as usize;
        let mut codes = vec![None; len];
        for (sym, c, n) in entries {
            let slot = (sym - base) as usize;
            if codes[slot].is_some() {
                return Err("duplicate codebook symbol".to_string());
            }
            codes[slot] = Some((c, n));
        }
        Ok(Self {
            base,
            codes,
            maxlen: prev,
        })
    }

    fn lookup(&self, sym: i32) -> Option<(u32, u32)> {
        let delta = sym.checked_sub(self.base)?;
        if delta < 0 || delta as usize >= self.codes.len() {
            return None;
        }
        self.codes[delta as usize]
    }

    /// `Huff.put`: write the codeword for `sym`.
    pub fn put(&self, b: &mut BitSink, sym: i32) -> Result<(), String> {
        let (code, n) = match self.lookup(sym) {
            Some(entry) => entry,
            None => return Err(format!("unrecognized Huffman symbol {sym}")),
        };
        b.write(u64::from(code), n);
        Ok(())
    }

    /// `Huff.get`: decode one symbol.
    pub fn get(&self, r: &mut crate::bits::BitCursor<'_>) -> Result<i32, String> {
        let mut code = 0u32;
        for size in 1..=self.maxlen {
            code = (code << 1) | (r.read(1) as u32);
            for (idx, slot) in self.codes.iter().enumerate() {
                if let Some((c, n)) = slot {
                    if *n == size && *c == code {
                        return Ok(self.base + idx as i32);
                    }
                }
            }
        }
        Err("Unrecognized Huffman code".to_string())
    }

    /// \Huff.get\ that reports bitstream exhaustion instead of panicking.
    pub fn try_get(&self, r: &mut crate::bits::BitCursor<'_>) -> Option<i32> {
        let mut code = 0u32;
        for size in 1..=self.maxlen {
            code = (code << 1) | (r.try_read(1)? as u32);
            for (idx, slot) in self.codes.iter().enumerate() {
                if let Some((c, n)) = slot {
                    if *n == size && *c == code {
                        return Some(self.base + idx as i32);
                    }
                }
            }
        }
        None
    }
}

/// `HUFF = tuple(Huff(p) for p in HUFF_PAIRS)`; index 0..7 <-> selector 1..7.
pub fn huff_table() -> [Huff; 7] {
    std::array::from_fn(|i| {
        let row = &HUFF_PAIRS[i][..HUFF_COUNTS[i]];
        Huff::new(row).expect("static codebook")
    })
}

/// `INV_PAIRS = {pair: i for i, pair in enumerate(MANTISSA_VLC)}`.
pub fn inv_pairs(x: i32, y: i32) -> Option<usize> {
    MANTISSA_VLC.iter().position(|&pair| pair == (x, y))
}

/// `MANTISSA_CLC.index(value)`.
pub fn mantissa_clc_index(value: i32) -> Option<usize> {
    MANTISSA_CLC.iter().position(|&v| v == value)
}

/// `reencode.coefficients` write side (`ref_sound_unit_writer.encode_symbols`).
pub fn encode_symbols(
    b: &mut BitSink,
    sel: usize,
    mode: usize,
    values: &[i32],
    huff: &[Huff; 7],
) -> Result<(), String> {
    if !(1..=7).contains(&sel) {
        return Err(format!("Invalid quantizer selector {sel}"));
    }
    if sel == 1 {
        if values.len() % 2 != 0 {
            return Err("tier1 requires paired symbols".to_string());
        }
        for pair in values.chunks_exact(2) {
            let (x, y) = (pair[0], pair[1]);
            if mode != 0 {
                let ix = mantissa_clc_index(x).ok_or_else(|| format!("invalid CLC symbol {x}"))?;
                let iy = mantissa_clc_index(y).ok_or_else(|| format!("invalid CLC symbol {y}"))?;
                b.write(((ix as u64) << 2) | iy as u64, 4);
            } else {
                let index = inv_pairs(x, y).ok_or_else(|| format!("Invalid pair ({x}, {y})"))?;
                huff[0].put(b, index as i32)?;
            }
        }
    } else if mode != 0 {
        let width = CLC_LEN[sel] as u32;
        for &x in values {
            b.signed(i64::from(x), width);
        }
    } else {
        for &x in values {
            huff[sel - 1].put(b, x)?;
        }
    }
    Ok(())
}

/// `ref_sound_unit_writer.quantize_spectral`.
///
/// `spectrum` is the 1024-word u32 view of the post-allocator MDCT data.
pub fn quantize_spectral(
    spectrum: &[u32],
    tiers: &[u32],
    scales: &[u32],
) -> Result<Vec<Vec<i32>>, String> {
    if spectrum.len() != 1024 {
        return Err(format!(
            "spectral requantizer needs 1024 words, got {}",
            spectrum.len()
        ));
    }
    if tiers.len() != scales.len() || tiers.len() > 32 {
        return Err("tier/scale length mismatch".to_string());
    }
    let coeff: Vec<f32> = spectrum.iter().map(|&w| f32::from_bits(w)).collect();
    let mut out = Vec::with_capacity(tiers.len());
    for (i, &tier) in tiers.iter().enumerate() {
        let sel = tier as usize;
        if sel == 0 {
            out.push(Vec::new());
            continue;
        }
        if sel > 7 {
            return Err(format!("Invalid quantizer selector {sel}"));
        }
        let a = BAND_EDGES[i] as usize;
        let b = BAND_EDGES[i + 1] as usize;
        let sf = scales[i] as i32;
        let factor_bits = scale_factor_raw(sel, sf)?;
        let factor = f32::from_bits(factor_bits);
        let mask = SYMBOL_MASK[sel] as i32;
        let mut band = Vec::with_capacity(b - a);
        for &c in &coeff[a..b] {
            let multiplied = c * factor;
            let val = multiplied + MAGIC_F32;
            let raw = (val.to_bits() & mask as u32) as i32;
            let signed = if raw > (mask >> 1) {
                raw - (mask + 1)
            } else {
                raw
            };
            band.push(signed);
        }
        out.push(band);
    }
    Ok(out)
}
