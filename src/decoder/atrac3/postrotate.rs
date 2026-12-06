//! Merged verbatim from the frozen reference crate `atrac_decoder` 0.1.1
//! (GPL-3.0-or-later, <https://github.com/miemiekurisu/atracdecoderrt>).
//! Only `crate::` module paths were rewritten to `crate::decoder::`; the
//! numeric code is untouched so it stays auditable against that reference.
//! Post-rotation / windowing stage and the band overlap layout helpers.

/// Post-rotation over the 1536-sample work stack (512 overlap + 1024 FFT),
/// producing the next 512-sample overlap state and 1024 band-synthesis values.
pub fn postrotate(
    p: &[f32; 1536],
    gains: &[f32; 4],
    order: &[u32; 128],
    c: &[f32; 512],
) -> ([f32; 512], [f32; 1024]) {
    let mut new_state = [0f32; 512];
    new_state.copy_from_slice(&p[..512]);
    let mut output = [0f32; 1024];
    for i in 0..128 {
        let index = order[127 - i] as usize;
        let j = 4 * index;
        let src = 1532 - 8 * i;
        for l in 0..4 {
            let x1 = p[src + l];
            let x0 = p[src - 4 + l];
            let x0b = x0 - x1;
            let x1b = x1 * c[j + 3];
            let x2 = x0b - x1b;
            let x2b = x2 * gains[l];
            let x2c = x2b * c[j + 2];
            let x3 = new_state[j + l];
            let tmp = x2c * c[j];
            output[(127 - index) * 4 + l] = x3 - tmp;
            let x3b = x3 * c[j];
            let x0c = x0b + x1b;
            output[(index + 128) * 4 + l] = x3b + x2c;
            new_state[j + l] = x0c * c[j + 1];
        }
    }
    (new_state, output)
}

/// Band-major (4x128) overlap -> sample-interleaved (128x4) layout.
pub fn interleave_overlap(src: &[f32; 512]) -> [f32; 512] {
    let mut dst = [0f32; 512];
    for b in 0..4 {
        for s in 0..128 {
            dst[s * 4 + b] = src[b * 128 + s];
        }
    }
    dst
}

/// Sample-interleaved (128x4) -> band-major (4x128) overlap layout.
pub fn scatter_overlap(src: &[f32; 512]) -> [f32; 512] {
    let mut dst = [0f32; 512];
    for s in 0..128 {
        for l in 0..4 {
            dst[l * 128 + s] = src[s * 4 + l];
        }
    }
    dst
}

/// Zero the bands at/above `bands` in the overlap (rows) and lanes (columns).
pub fn clear_unused(
    overlap: &[f32; 512],
    lanes: &[f32; 1024],
    bands: usize,
) -> ([f32; 512], [f32; 1024]) {
    let mut o = *overlap;
    let mut x = *lanes;
    for b in bands..4 {
        for s in 0..128 {
            o[b * 128 + s] = 0.0;
        }
    }
    for r in 0..256 {
        for l in bands..4 {
            x[r * 4 + l] = 0.0;
        }
    }
    (o, x)
}
