//! Merged verbatim from the frozen reference crate `atrac_decoder` 0.1.1
//! (GPL-3.0-or-later, <https://github.com/miemiekurisu/atracdecoderrt>).
//! Only `crate::` module paths were rewritten to `crate::decoder::`; the
//! numeric code is untouched so it stays auditable against that reference.
//! Pre-IMDCT FFT: one initial butterfly stage plus six radix-2 levels.
//!
//! Translated from the SSE lane order of the reference; every value is `f32`.
//! Operates on a single 1024-point channel (the reference's four SSE lanes map
//! to four consecutive array elements).

/// Initial rearrangement and butterfly stage.
fn first_butterfly(input: &[f32], coef: f32) -> Vec<f32> {
    let mut w = vec![0f32; 1024];
    for i in 0..256 {
        w[4 * i] = input[i];
        w[4 * i + 2] = input[512 + i];
        w[1021 - 4 * i] = input[256 + i];
        w[1023 - 4 * i] = input[768 + i];
    }
    for it in 0..64 {
        let ea = 508 - 4 * it;
        let ec = 512 + 4 * it;
        let mut a0 = [0f32; 4];
        let mut b0 = [0f32; 4];
        let mut c0 = [0f32; 4];
        let mut d0 = [0f32; 4];
        for l in 0..4 {
            a0[l] = w[ea + l];
            b0[l] = w[ec - 512 + l];
            c0[l] = w[ec + l];
            d0[l] = w[ea + 512 + l];
        }
        for l in 0..4 {
            let amc = a0[l] - c0[l];
            let bmd = b0[l] - d0[l];
            let cs = c0[l] * coef;
            let ds = d0[l] * coef;
            w[ea + l] = amc + ds;
            w[ec - 512 + l] = bmd + cs;
            w[ec + l] = bmd - cs;
            w[ea + 512 + l] = amc - ds;
        }
    }
    w
}

/// The remaining six radix-2 butterfly levels.
fn six_levels(w: &mut [f32], fft_coeff: &[f32; 128]) {
    for &d in &[64usize, 32, 16, 8, 4, 2] {
        let mut offset = 0usize;
        let mut coeff_index = d / 2;
        while coeff_index < 128 {
            let coefficient = fft_coeff[128 - coeff_index];
            for j in 0..d / 2 {
                let p = offset + 8 * j;
                let si = 8 * d - 16 * j;
                let mut u0 = [0f32; 4];
                let mut u1 = [0f32; 4];
                let mut v0 = [0f32; 4];
                let mut v1 = [0f32; 4];
                for l in 0..4 {
                    u0[l] = w[p + l];
                    u1[l] = w[p + 4 + l];
                    v0[l] = w[p + si - 4 + l];
                    v1[l] = w[p + si - 8 + l];
                }
                for l in 0..4 {
                    w[p + l] = u0[l] - v0[l];
                    w[p + 4 + l] = u1[l] - v1[l];
                }
            }
            for j in 0..d / 2 {
                let p = offset + 8 * j;
                let r0 = p + 4 * d;
                let r1 = r0 + 4;
                for l in 0..4 {
                    let v0 = w[r0 + l] * coefficient;
                    let v1 = w[r1 + l] * coefficient;
                    let u0 = w[p + l];
                    let u1 = w[p + 4 + l];
                    w[r0 + l] = u0 - v0;
                    w[r1 + l] = u1 - v1;
                    w[p + l] = u0 + v0;
                    w[p + 4 + l] = u1 + v1;
                }
            }
            offset += 8 * d;
            coeff_index += d;
        }
    }
}

/// Full pre-IMDCT transform of a 1024-point spectrum.
pub fn first_fft_transform(spectrum: &[f32], butterfly: f32, fft_coeff: &[f32; 128]) -> Vec<f32> {
    let mut w = first_butterfly(spectrum, butterfly);
    six_levels(&mut w, fft_coeff);
    w
}
