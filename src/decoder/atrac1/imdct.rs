//! Merged verbatim from the frozen reference crate `atrac_decoder` 0.1.1
//! (GPL-3.0-or-later, <https://github.com/miemiekurisu/atracdecoderrt>).
//! Only `crate::` module paths were rewritten to `crate::decoder::`; the
//! numeric code is untouched so it stays auditable against that reference.
//! SP inverse transform: per-band radix-2 DIF kernel plus overlap-add.

use crate::decoder::tables::At1Tables;

/// One windowed inverse transform of `n` points, returning `2*n` samples.
fn transform(x: &[f32], flag: u32, n: usize, t: &At1Tables) -> Vec<f32> {
    let half = n / 2;
    let tab = t.imdct(n);
    let a = &tab.a;
    let b = &tab.b;
    let r = &tab.r;
    let w = &tab.w;

    // Pre-rotation: pair even/reversed-odd inputs through the A/B coefficients.
    let mut v = vec![0f32; n];
    for j in 0..half {
        let even = x[2 * j] as f64;
        let odd = x[n - 1 - 2 * j] as f64;
        let aa = a[half - 1 + j];
        let bb = b[half - 1 + j];
        if flag != 0 {
            v[2 * j] = (odd * bb + even * aa) as f32;
            v[2 * j + 1] = (odd * aa - even * bb) as f32;
        } else {
            v[2 * j] = (odd * aa + even * bb) as f32;
            v[2 * j + 1] = (even * aa - odd * bb) as f32;
        }
    }

    // Decreasing radix-2 DIF butterfly stages, each stored back as f32.
    let mut off: isize = half as isize - 1;
    let mut k = n / 4;
    while k > 0 {
        for g in 0..(n / (4 * k)) {
            for j in 0..k {
                let d = 4 * k * g + 2 * j;
                let s = d + 2 * k;
                let tt = (off as usize) - k + j;
                let vd = v[d] as f64;
                let vs = v[s] as f64;
                let vd1 = v[d + 1] as f64;
                let vs1 = v[s + 1] as f64;
                let dr = vd - vs;
                let di = vd1 - vs1;
                v[d] = (vs + vd) as f32;
                v[d + 1] = (vs1 + vd1) as f32;
                v[s] = (dr * b[tt] + di * a[tt]) as f32;
                v[s + 1] = (dr * a[tt] - di * b[tt]) as f32;
            }
        }
        off -= k as isize;
        k /= 2;
    }

    // Bit-reversed gather, then indexed window into four output quadrants.
    let mut z = vec![0f64; n];
    for i in 0..n {
        z[i] = v[r[i] as usize] as f64;
    }
    let mut y = vec![0f32; 2 * n];
    for i in 0..half {
        y[i] = (z[half + i] * w[i]) as f32;
        y[half + i] = (-z[n - 1 - i] * w[half + i]) as f32;
        y[n + i] = (-z[half - 1 - i] * w[n + i]) as f32;
        y[n + half + i] = (-z[i] * w[n + half + i]) as f32;
    }
    y
}

/// Inverse-transform all three bands, overlap-adding the saved tails.
///
/// `history` holds the previous frame's 512-sample overlap state (mutated).
pub fn inverse_bands(
    spectrum: &[f32; 512],
    modes: [u32; 3],
    history: &mut [f32],
    t: &At1Tables,
) -> [Vec<f32>; 3] {
    let mut result: Vec<Vec<f32>> = Vec::with_capacity(3);
    let mut off = 0usize;
    for band in 0..3 {
        let big_n = t.band_n[band];
        let mode = modes[band] as usize;
        let flag = t.band_flag[band];
        let n = big_n >> mode;
        let mut buf = vec![0f32; 2 * big_n];
        let start = (big_n - n) / 2;
        for i in 0..(1usize << mode) {
            let y = transform(&spectrum[off + i * n..off + (i + 1) * n], flag, n, t);
            let s = start + i * n;
            for j in 0..(2 * n) {
                buf[s + j] = (buf[s + j] as f64 + y[j] as f64) as f32;
            }
        }
        let mut band_out = vec![0f32; big_n];
        for k in 0..big_n {
            band_out[k] = (buf[k] as f64 + history[off + k] as f64) as f32;
        }
        history[off..off + big_n].copy_from_slice(&buf[big_n..2 * big_n]);
        result.push(band_out);
        off += big_n;
    }
    [
        std::mem::take(&mut result[0]),
        std::mem::take(&mut result[1]),
        std::mem::take(&mut result[2]),
    ]
}
