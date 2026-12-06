//! Shared reference DSP kernels: SIMD-order QMF analysis and the 4-lane MDCT.
//!
//! Every arithmetic operation is a lane-wise `f32` operation, matching the
//! Reference NumPy code which mimics the original SSE instruction order.

use crate::tables::{MDCT_BASE, MDCT_IMAGE, QMF_A_BITS, QMF_B_BITS};

type L = [f32; 4];

#[inline]
fn mul(a: L, b: L) -> L {
    [a[0] * b[0], a[1] * b[1], a[2] * b[2], a[3] * b[3]]
}

#[inline]
fn add(a: L, b: L) -> L {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2], a[3] + b[3]]
}

#[inline]
fn sub(a: L, b: L) -> L {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2], a[3] - b[3]]
}

/// Byte offset of a virtual address inside the dumped constant image.
#[inline]
fn off(va: i64) -> usize {
    (va - i64::from(MDCT_BASE)) as usize
}

/// Four consecutive image words viewed as float32 lanes.
#[inline]
fn img_lane(byte_off: usize) -> L {
    assert_eq!(byte_off % 4, 0);
    let w = byte_off / 4;
    [
        f32::from_bits(MDCT_IMAGE[w]),
        f32::from_bits(MDCT_IMAGE[w + 1]),
        f32::from_bits(MDCT_IMAGE[w + 2]),
        f32::from_bits(MDCT_IMAGE[w + 3]),
    ]
}

/// Float32 values rebuilt from stored bit patterns.
fn f32s<const N: usize>(bits: &[u32; N]) -> [f32; N] {
    bits.map(f32::from_bits)
}

fn lane_rows<const N: usize>(src: &[f32]) -> [L; N] {
    let mut out = [[0.0f32; 4]; N];
    for (i, row) in out.iter_mut().enumerate() {
        row.copy_from_slice(&src[i * 4..i * 4 + 4]);
    }
    out
}

#[inline]
fn rd(work: &[f32], at: usize) -> L {
    [work[at], work[at + 1], work[at + 2], work[at + 3]]
}

#[inline]
fn wr(work: &mut [f32], at: usize, v: L) {
    work[at] = v[0];
    work[at + 1] = v[1];
    work[at + 2] = v[2];
    work[at + 3] = v[3];
}
/// One row of a reshaped (N, 4) view, addressed by the NumPy row index.
#[inline]
fn rd_row(work: &[f32], row: usize) -> L {
    rd(work, row * 4)
}

#[inline]
fn wr_row(work: &mut [f32], row: usize, v: L) {
    wr(work, row * 4, v)
}

#[inline]
fn lane_f32(at: &[u8], index: usize) -> f32 {
    f32::from_bits(u32::from_le_bytes([
        at[index * 4],
        at[index * 4 + 1],
        at[index * 4 + 2],
        at[index * 4 + 3],
    ]))
}

#[inline]
fn lane_u32(at: &[u8], byte_off: usize) -> u32 {
    u32::from_le_bytes([
        at[byte_off],
        at[byte_off + 1],
        at[byte_off + 2],
        at[byte_off + 3],
    ])
}

/// Quad mirror filter analysis bank, preserving the reference SSE operation order.
pub fn qmf_1024(samples: &[f32; 1024], history: &[f32; 138]) -> ([f32; 1024], [f32; 138]) {
    let a: [L; 12] = lane_rows(&f32s(&QMF_A_BITS));
    let b: [L; 24] = lane_rows(&f32s(&QMF_B_BITS));
    let mut work = [0.0f32; 1162];
    work[..138].copy_from_slice(history);
    let mut out = [0.0f32; 1024];
    for i in 0..256usize {
        let p = 132 + 4 * i;
        work[p + 6..p + 10].copy_from_slice(&samples[i * 4..i * 4 + 4]);
        let mut s0 = mul(a[11], rd(&work, p + 4));
        let mut s1 = mul(a[11], rd(&work, p + 6));
        for j in 0..11 {
            s0 = add(s0, mul(a[j], rd(&work, p - 40 + 4 * j)));
            s1 = add(s1, mul(a[j], rd(&work, p - 38 + 4 * j)));
        }
        let t = [s0[2] + s0[0], s1[2] + s1[0], s0[3] + s0[1], s1[3] + s1[1]];
        let z = [t[2] + t[0], t[3] + t[1], t[2] - t[0], t[3] - t[1]];
        wr(&mut work, p - 40, z);
        let mut v = mul(b[23], z);
        for j in 0..23 {
            v = add(v, mul(b[j], rd(&work, p - 132 + 4 * j)));
        }
        let u = [v[1] - v[0], v[0] + v[1], v[3] - v[2], v[2] + v[3]];
        out[i * 4] = u[1];
        out[i * 4 + 1] = u[0];
        out[i * 4 + 2] = u[2];
        out[i * 4 + 3] = u[3];
    }
    let mut tail = [0.0f32; 138];
    tail.copy_from_slice(&work[1024..1162]);
    (out, tail)
}

/// Transform stage 1: returns (scratch 512 floats, first butterfly stack
/// 128x8 floats, per-lane output gains).
pub fn stage1(before: &[u8]) -> (Vec<f32>, Vec<f32>, [f32; 4]) {
    assert!(before.len() >= 0x2d70, "work structure truncated");
    let perm = &MDCT_IMAGE[off(0x018A_BF48) / 4..off(0x018A_BF48) / 4 + 128];
    let coeff_base = off(0x018A_CA70);
    let scale_base = off(0x018A_F328) / 4;
    let scales = &MDCT_IMAGE[scale_base..scale_base + 16];

    let mut data = vec![0.0f32; 512 * 4];
    for (i, v) in data.iter_mut().enumerate() {
        *v = lane_f32(before, i);
    }
    let data = data;
    let mut scratch = vec![0.0f32; 128 * 4];
    for (i, v) in scratch.iter_mut().enumerate() {
        *v = lane_f32(&before[0x2000..], i);
    }
    let gain: [f32; 4] = [0x2a48, 0x2b14, 0x2be0, 0x2cac]
        .map(|o| f32::from_bits(scales[lane_u32(before, o) as usize]));
    let mut stack = vec![0.0f32; 128 * 8];

    for i in 0..128usize {
        let j = perm[i] as usize;
        assert!(j < 128, "transform permutation out of range");
        let cj = [
            img_lane(coeff_base + j * 64),
            img_lane(coeff_base + j * 64 + 16),
            img_lane(coeff_base + j * 64 + 32),
            img_lane(coeff_base + j * 64 + 48),
        ];
        let v1 = rd_row(&data, j + 0x180);
        let v0 = rd_row(&data, 0x17f - j);
        let old_scaled = mul(rd_row(&scratch, i), gain);
        let x0 = sub(mul(v1, cj[0]), v0);
        let x1 = mul(x0, cj[1]);
        wr_row(&mut scratch, i, x1);
        let y = add(mul(v0, cj[0]), v1);
        let p = mul(y, cj[2]);
        let a = add(p, old_scaled);
        let b = sub(p, old_scaled);
        let c = mul(cj[3], b);
        let a = add(a, c);
        stack[i * 8..i * 8 + 4].copy_from_slice(&a);
        stack[i * 8 + 4..i * 8 + 8].copy_from_slice(&c);
    }
    (scratch, stack, gain)
}

/// Transform stage 2: first 4-vector butterfly stage.
pub fn stage2(before: &[u8]) -> Vec<f32> {
    let raw = stage1(before).1;
    let mut arr = raw;
    let coef_base = off(0x018A_C280);
    for i in 0..64usize {
        let x0 = rd_row(&arr, i * 4);
        let x1 = rd_row(&arr, i * 4 + 1);
        let x2 = rd_row(&arr, i * 4 + 2);
        let x3 = rd_row(&arr, i * 4 + 3);
        let t = img_lane(coef_base + i * 32);
        let d1 = sub(x1, x3);
        let c1 = mul(t, d1);
        let d0 = sub(x0, x2);
        let a = add(x0, x2);
        let b = add(x1, x3);
        let p = mul(t, d0);
        wr_row(&mut arr, i * 4, add(a, c1));
        wr_row(&mut arr, i * 4 + 1, add(b, p));
        wr_row(&mut arr, i * 4 + 2, p);
        wr_row(&mut arr, i * 4 + 3, c1);
    }
    arr
}

/// Transform stage 3: iterative SSE radix butterflies.
pub fn stage3(before: &[u8]) -> Vec<f32> {
    let mut arr = stage2(before);
    let mut si = 4usize;
    while si < 128 {
        let di = si * 16;
        let mut ecx = 0isize;
        let mut coeff_offset = ((si / 2) as isize - 128) * 16;
        let mut remainder = (si / 2) as isize - 128;
        loop {
            for _ in 0..si / 2 {
                let w = img_lane((off(0x018A_CA70) as isize + coeff_offset) as usize);
                let vi = (ecx / 16) as usize;
                let a = rd_row(&arr, vi);
                let b = rd_row(&arr, vi + 1);
                let c = rd_row(&arr, vi + si);
                let d = rd_row(&arr, vi + si + 1);
                wr_row(&mut arr, vi + si, mul(w, sub(a, c)));
                wr_row(&mut arr, vi + si + 1, mul(w, sub(b, d)));
                wr_row(&mut arr, vi, add(a, c));
                wr_row(&mut arr, vi + 1, add(b, d));
                ecx += 32;
            }
            ecx -= di as isize;
            let mut sub_i = (2 * si - 1) as isize;
            let mut delta = (sub_i * 16) as isize;
            while sub_i > 0 {
                let vi = (ecx / 16) as usize;
                let d16 = (delta / 16) as usize;
                let a = rd_row(&arr, vi + d16 - 1);
                let b = rd_row(&arr, vi + 1);
                let c = rd_row(&arr, vi + 2);
                let d = rd_row(&arr, vi + 3);
                let e = rd_row(&arr, vi + d16);
                let old_b = rd_row(&arr, vi + d16 - 2);
                let old_c = rd_row(&arr, vi + d16 - 3);
                let old_a = rd_row(&arr, vi);
                wr_row(&mut arr, vi, add(e, old_a));
                wr_row(&mut arr, vi + 1, add(a, b));
                wr_row(&mut arr, vi + 2, add(old_b, c));
                wr_row(&mut arr, vi + 3, add(old_c, d));
                ecx += 64;
                delta -= 128;
                sub_i -= 8;
            }
            ecx += di as isize;
            coeff_offset += di as isize;
            remainder += si as isize;
            if remainder > 0 {
                break;
            }
        }
        si *= 2;
    }
    arr
}

/// Full 4-lane transform: 1024 float32 spectral coefficients in reference order.
pub fn transform_native_4lane(work: &[u8]) -> [f32; 1024] {
    let raw = stage3(work);
    let mut arr = raw;
    let c = img_lane(off(0x018A_F480));
    for i in 0..128usize {
        let a = rd_row(&arr, i);
        let b = rd_row(&arr, i + 128);
        wr_row(&mut arr, i, add(a, b));
        wr_row(&mut arr, i + 128, mul(c, sub(a, b)));
    }
    let mut result = [0.0f32; 1024];
    for i in 0..128usize {
        let a = rd_row(&arr, i);
        let b = rd_row(&arr, 255 - i);
        let summed = add(a, b);
        result[i] = summed[0];
        result[i + 256] = b[1];
        result[i + 512] = summed[2];
        result[i + 768] = b[3];
        result[255 - i] = b[0];
        result[511 - i] = summed[1];
        result[767 - i] = b[2];
        result[1023 - i] = summed[3];
    }
    result
}

/// Complete reference MDCT input/output work structure (0x2D70 bytes).
pub fn transform_native_working_state(work: &[u8]) -> Vec<u8> {
    assert!(work.len() == 0x2d70, "unexpected working state size");
    let result = transform_native_4lane(work);
    let scratch = stage1(work).0;
    let mut state = work.to_vec();
    for (i, v) in result.iter().enumerate() {
        state[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    state[0x1000..0x2000].copy_from_slice(&work[0..0x1000]);
    for (i, v) in scratch.iter().enumerate() {
        state[0x2000 + i * 4..0x2000 + i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    state
}

/// Mode-major peak bytes for one 4096 byte spectrum (4 x 128 bytes).
pub fn extract_four_lane_peak_bytes(spectrum: &[u8]) -> Vec<u8> {
    assert_eq!(spectrum.len(), 4096);
    let mut result = [0u32; 128];
    for g in 0..32usize {
        let base = g * 32;
        for m in 0..4usize {
            let mut peak = 0u32;
            for j in 0..8usize {
                let w = lane_u32(spectrum, (base + 4 * j + m) * 4) & 0x7fff_ffff;
                assert!(w <= 0x7f80_0000, "non-finite spectral coefficient");
                if w > peak {
                    peak = w;
                }
            }
            result[m * 32 + g] = peak;
        }
    }
    let mut out = Vec::with_capacity(512);
    for v in result {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// Peak bytes for a single analysis mode inside the root workspace.
pub fn extract_mode_peak_from_root(root: &[u8], unit_offset: usize, mode: usize) -> Vec<u8> {
    let all = extract_four_lane_peak_bytes(&root[unit_offset..unit_offset + 4096]);
    all[128 * mode..128 * (mode + 1)].to_vec()
}
