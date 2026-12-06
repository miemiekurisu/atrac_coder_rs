//! ATRAC3plus IPQF synthesis filterbank.
//!
//! 1:1 port of `native_synthesis.py` from the frozen R179 audit reference
//! (native SIMD path 0x2a06ad..0x2a0ee0).  The bank keeps a 576-word delay
//! line plus the native phase counter (0..3, not normalised on store); every
//! filter tap rounds once to binary32 while the delay line itself stays a
//! Python float (binary64) holding binary32 values.

use crate::atrac3plus::bits::CoreResult;
use crate::atrac3plus::common::domain;
use crate::atrac3plus::synth_dct::{addf, mulf, rev, scale_input, subf, transform_scaled};
use crate::atrac3plus::tables;
use std::sync::OnceLock;

/// Delay-line length, `native_synthesis.synthesize` history.
pub const HISTORY_LEN: usize = 576;
/// Samples produced per 16 x 128 block.
pub const BLOCK_SAMPLES: usize = 2048;

/// Empty synthesis history, `decoder.reset()` history entry.
pub const ZERO_HISTORY: [f64; HISTORY_LEN] = [0.0; HISTORY_LEN];

/// Base of the coefficient table used by `coeff(offset)`.
const COEFF_BASE: usize = 0x2e7_aa0;

/// `synth_filter.bin`: 192 binary32 taps followed by 21 bank index words.
struct Filter {
    taps: [f64; 192],
    index: [u32; 21],
}

fn filter() -> &'static Filter {
    static FILTER: OnceLock<Filter> = OnceLock::new();
    FILTER.get_or_init(|| {
        let raw = tables::blob(tables::SYNTH_FILTER_BIN);
        let mut taps = [0.0f64; 192];
        for (slot, word) in taps.iter_mut().enumerate() {
            let at = slot * 4;
            *word = f64::from(f32::from_le_bytes(raw[at..at + 4].try_into().unwrap()));
        }
        let mut index = [0u32; 21];
        for (slot, word) in index.iter_mut().enumerate() {
            let at = 0x300 + slot * 4;
            *word = u32::from_le_bytes(raw[at..at + 4].try_into().unwrap());
        }
        Filter { taps, index }
    })
}

/// `coeff`: four consecutive taps addressed by their native absolute offset.
fn coeff(offset: usize) -> [f64; 4] {
    let taps = &filter().taps;
    let at = (offset - COEFF_BASE) / 4;
    [taps[at], taps[at + 1], taps[at + 2], taps[at + 3]]
}

/// `v(i)`: one four-word window of the delay line.
#[inline(always)]
fn window(h: &[f64; HISTORY_LEN], at: usize) -> [f64; 4] {
    [h[at], h[at + 1], h[at + 2], h[at + 3]]
}

/// `put(i, x)`: write one four-word window back into the delay line.
#[inline(always)]
fn put(h: &mut [f64; HISTORY_LEN], at: usize, value: &[f64; 4]) {
    h[at] = value[0];
    h[at + 1] = value[1];
    h[at + 2] = value[2];
    h[at + 3] = value[3];
}

/// `synthesize`: 16 x 128 time bands -> 2048 samples plus next state.
///
/// Returns `(samples, history, phase)`; `phase` is the native 0..3 counter.
pub fn synthesize(
    bands: &[[f32; 128]; 16],
    history: &[f64; HISTORY_LEN],
    phase: i64,
) -> CoreResult<(Vec<f64>, [f64; HISTORY_LEN], i64)> {
    if !(0..4).contains(&phase) {
        return Err(domain("IPQF state"));
    }
    let mut h = *history;
    let mut out: Vec<f64> = Vec::with_capacity(BLOCK_SAMPLES);
    for t in 0..128usize {
        let p = ((phase + t as i64) % 3) as usize;
        let index = &filter().index;
        let (a, b, c, d, e, f, g) = (
            index[p] as usize,
            index[3 + p] as usize,
            index[6 + p] as usize,
            index[9 + p] as usize,
            index[12 + p] as usize,
            index[15 + p] as usize,
            index[18 + p] as usize,
        );
        let q = transform_scaled(&scale_input(bands, t)?);
        for k in 0..16usize {
            h[f - 15 + k] = q[15 - k];
        }
        let (k0, k1, k2, k3) = (
            coeff(0x2e_7c20),
            coeff(0x2e_7aa0),
            coeff(0x2e_7c30),
            coeff(0x2e_7ab0),
        );
        let value = addf(
            &mulf(&k1, &window(&h, b)),
            &mulf(&k0, &rev(&window(&h, g + 4))),
        );
        put(&mut h, a + 48, &value);
        let value = subf(
            &mulf(&rev(&k2), &rev(&window(&h, f - 3))),
            &mulf(&rev(&k3), &window(&h, g)),
        );
        put(&mut h, b + 48, &value);
        let value = addf(
            &mulf(&k3, &window(&h, b + 4)),
            &mulf(&k2, &rev(&window(&h, g))),
        );
        put(&mut h, a + 52, &value);
        let value = subf(
            &mulf(&rev(&k0), &rev(&window(&h, f - 7))),
            &mulf(&rev(&k1), &window(&h, g + 4)),
        );
        put(&mut h, b + 52, &value);

        for j in 0..10usize {
            let i = 48 * j;
            let k0 = coeff(0x2e_7c40 + 32 * j);
            let k1 = coeff(0x2e_7c50 + 32 * j);
            let value = addf(
                &window(&h, a + 48 + i),
                &mulf(&k0, &rev(&window(&h, e + 45 + i))),
            );
            put(&mut h, a + 96 + i, &value);
            let value = subf(
                &mulf(&rev(&k1), &rev(&window(&h, d + 45 + i))),
                &window(&h, c + 48 + i),
            );
            put(&mut h, b + 96 + i, &value);
            let value = addf(
                &window(&h, a + 52 + i),
                &mulf(&k1, &rev(&window(&h, e + 41 + i))),
            );
            put(&mut h, a + 100 + i, &value);
            let value = subf(
                &mulf(&rev(&k0), &rev(&window(&h, d + 41 + i))),
                &window(&h, c + 52 + i),
            );
            put(&mut h, b + 100 + i, &value);
        }

        let k0 = coeff(0x2e_7d80);
        let k1 = coeff(0x2e_7d90);
        let y0 = addf(&window(&h, a + 528), &mulf(&k0, &rev(&window(&h, e + 525))));
        let y2 = subf(
            &mulf(&rev(&k1), &rev(&window(&h, d + 525))),
            &window(&h, c + 528),
        );
        let y1 = addf(&window(&h, a + 532), &mulf(&k1, &rev(&window(&h, e + 521))));
        let y3 = subf(
            &mulf(&rev(&k0), &rev(&window(&h, d + 521))),
            &window(&h, c + 532),
        );
        out.extend_from_slice(&y0);
        out.extend_from_slice(&y1);
        out.extend_from_slice(&y2);
        out.extend_from_slice(&y3);
    }
    Ok((out, h, (phase + 127) % 3 + 1))
}
