//! ATRAC3plus encoder PQF analysis filter bank, 1:1 with the frozen R179
//! reference module native_analysis.py (native 26e540/26be80 and
//! 2a164d..2a21b2).
//!
//! The reference keeps every stored value round-once-to binary32 through the
//! f32() pack/unpack helper while intermediate arithmetic runs on Python
//! floats (binary64).  This port stores f32 and promotes explicitly, which is
//! the same machine operation: a binary64 op on values that are exactly
//! representable in binary32, rounded once back to binary32.

use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::error::{value, EncoderResult};
use crate::atrac3plus::encoder::tables;
use std::sync::OnceLock;

/// Samples per analysis block, one channel of one encoder frame.
pub const BLOCK_SAMPLES: usize = 2048;
/// Samples carried between blocks; native 2a1667..2a169c concatenates them.
pub const HISTORY_SAMPLES: usize = 368;
/// PQF band count.
pub const BAND_COUNT: usize = 16;
/// Samples per band.
pub const BAND_SAMPLES: usize = 128;
/// Interleaved stereo PCM16 bytes per encoder frame.
pub const FRAME_PCM_BYTES: usize = 8192;

/// Sixteen 128-sample subband blocks, the native band-major layout.
pub type Bands = [[f32; BAND_SAMPLES]; BAND_COUNT];
/// Persistent analysis history, the tail of the previous concatenated block.
pub type History = [f32; HISTORY_SAMPLES];

/// COEF, TWIDDLE and ORDER read from the baked pqf_coeff.bin blob.
struct Coefficients {
    coef: [f32; 384],
    twiddle: [f32; 16],
    order: [usize; 16],
}

/// PQF coefficient block layout: 0x000 384 f32, 0x600 16 f32, 0x640 16 u32.
fn coefficients() -> &'static Coefficients {
    static TABLE: OnceLock<Coefficients> = OnceLock::new();
    TABLE.get_or_init(|| {
        let name = "pqf_coeff.bin";
        let blob = tables::blob_by_name(name).expect("pqf_coeff.bin is baked in");
        let raw = tables::blob(blob);
        assert!(raw.len() >= 0x680, "pqf_coeff.bin is shorter than 0x680");
        let mut coef = [0f32; 384];
        for (index, slot) in coef.iter_mut().enumerate() {
            *slot = f32::from_le_bytes([
                raw[index * 4],
                raw[index * 4 + 1],
                raw[index * 4 + 2],
                raw[index * 4 + 3],
            ]);
        }
        let mut twiddle = [0f32; 16];
        for (index, slot) in twiddle.iter_mut().enumerate() {
            let at = 0x600 + index * 4;
            *slot = f32::from_le_bytes([raw[at], raw[at + 1], raw[at + 2], raw[at + 3]]);
        }
        let mut order = [0usize; 16];
        for (index, slot) in order.iter_mut().enumerate() {
            let at = 0x640 + index * 4;
            let word = u32::from_le_bytes([raw[at], raw[at + 1], raw[at + 2], raw[at + 3]]);
            let slot_index = usize::try_from(word).expect("ORDER entry fits a usize");
            assert!(slot_index < BAND_COUNT, "ORDER entry outside the band axis");
            *slot = slot_index;
        }
        Coefficients {
            coef,
            twiddle,
            order,
        }
    })
}

/// struct.unpack('<2048h'): 4096 little-endian bytes as exact integer floats.
pub fn pcm16_to_float(pcm: &[u8]) -> EncoderResult<[f32; BLOCK_SAMPLES]> {
    if pcm.len() != BLOCK_SAMPLES * 2 {
        return Err(value("native 2048-sample planar block required"));
    }
    let mut out = [0f32; BLOCK_SAMPLES];
    for (index, slot) in out.iter_mut().enumerate() {
        *slot = i16::from_le_bytes([pcm[index * 2], pcm[index * 2 + 1]]) as f32;
    }
    Ok(out)
}

/// One 8-lane accumulator: 12 coefficient products, each rounded once before
/// the running sum takes it, exactly as the four movaps accumulators do.
#[inline]
fn accumulate(x: &[f32], base: usize, lane: usize, first: usize, coef: &[f32; 384]) -> f32 {
    let mut sum = f32r(f64::from(x[base + lane]) * f64::from(coef[first]));
    for tap in 1..12 {
        let product =
            f32r(f64::from(x[base + lane + 32 * tap]) * f64::from(coef[first + 32 * tap]));
        sum = f32r(f64::from(sum) + f64::from(product));
    }
    sum
}

/// native 2a16a9..2a1e59: first analysis stage plus the persistent history.
pub fn filter_first(samples: &[f32], history: &[f32]) -> EncoderResult<(Bands, History)> {
    if samples.len() != BLOCK_SAMPLES || history.len() != HISTORY_SAMPLES {
        return Err(value("native analysis geometry"));
    }
    let table = coefficients();
    let mut x = [0f32; HISTORY_SAMPLES + BLOCK_SAMPLES];
    x[..HISTORY_SAMPLES].copy_from_slice(history);
    x[HISTORY_SAMPLES..].copy_from_slice(samples);

    let mut bands = [[0f32; BAND_SAMPLES]; BAND_COUNT];
    for slot in 0..BAND_SAMPLES {
        let base = slot * 16;
        let mut a = [0f32; 8];
        let mut b = [0f32; 8];
        let mut c = [0f32; 8];
        let mut d = [0f32; 8];
        for lane in 0..8 {
            a[lane] = accumulate(&x, base, 8 + lane, 16 + lane, &table.coef);
            b[lane] = accumulate(&x, base, lane, lane, &table.coef);
            c[lane] = accumulate(&x, base, 16 + lane, 8 + lane, &table.coef);
            d[lane] = accumulate(&x, base, 24 + lane, 24 + lane, &table.coef);
        }
        let mut y = [0f32; BAND_COUNT];
        for lane in 0..8 {
            y[lane] = f32r(f64::from(a[lane]) + f64::from(b[7 - lane]));
            y[8 + lane] = f32r(f64::from(c[lane]) + f64::from(d[7 - lane]));
        }
        for (band, index) in table.order.iter().enumerate() {
            bands[band][slot] = y[*index];
        }
    }

    let mut next = [0f32; HISTORY_SAMPLES];
    next.copy_from_slice(&x[BLOCK_SAMPLES..]);
    Ok((bands, next))
}

/// native 2a1e70..2a21b2: butterflies across the band axis, in place.
pub fn analysis_transform(bands: &Bands) -> Bands {
    let twiddle = coefficients().twiddle;
    let mut z = *bands;
    for span in [1usize, 2, 4, 8] {
        let mut start = 0usize;
        while start < BAND_COUNT {
            let w = twiddle[span - 1 + start];
            for lane in 0..span {
                let mut sum = [0f32; BAND_SAMPLES];
                let mut diff = [0f32; BAND_SAMPLES];
                for index in 0..BAND_SAMPLES {
                    let u = f64::from(z[start + lane][index]);
                    let v = f64::from(z[start + span + lane][index]);
                    sum[index] = f32r(u + v);
                    diff[index] = f32r(f32r(u - v) as f64 * f64::from(w));
                }
                z[start + lane] = sum;
                z[start + span + lane] = diff;
            }
            for lane in 0..span {
                for index in 0..BAND_SAMPLES {
                    let u = f64::from(z[start + lane][index]);
                    let v = f64::from(z[start + 2 * span - 1 - lane][index]);
                    z[start + lane][index] = f32r(u + v);
                }
            }
            start += 2 * span;
        }
    }
    z
}

/// filter_first followed by analysis_transform.
pub fn analyze(samples: &[f32], history: &[f32]) -> EncoderResult<(Bands, History)> {
    let (middle, next) = filter_first(samples, history)?;
    Ok((analysis_transform(&middle), next))
}
