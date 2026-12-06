//! Merged verbatim from the frozen reference crate `atrac_decoder` 0.1.1
//! (GPL-3.0-or-later, <https://github.com/miemiekurisu/atracdecoderrt>).
//! Only `crate::` module paths were rewritten to `crate::decoder::`; the
//! numeric code is untouched so it stays auditable against that reference.
//! ATRAC3 coefficient tables: closed-form generators, embedded DSP constants,
//! and a compact extracted codebook that the VLC lookup tables are rebuilt from.

use crate::decoder::atrac3::consts;
use crate::decoder::atrac3::data::{
    DESCRIPTORS, QUANT, VLC_CODE, VLC_LEN, VLC_NSYM, VLC_OFF, VLC_WIDTH,
};
use crate::decoder::gen;

fn f32_arr<const N: usize>(bits: &[u32; N]) -> [f32; N] {
    let mut out = [0f32; N];
    for i in 0..N {
        out[i] = f32::from_bits(bits[i]);
    }
    out
}

/// Rebuild the 14 VLC decode tables from the compact per-symbol codebook.
///
/// Returns `(values[14*1024], lengths[14*256])`. Each prefix maps to its symbol
/// (0..n-1); prefixes with no codeword get the reject marker 255; the unused
/// tail past `2^width` stays zero — exactly the reference layout.
fn build_vlc() -> (Vec<u32>, Vec<u32>) {
    let mut values = vec![0u32; 14 * 1024];
    let mut lengths = vec![0u32; 14 * 256];
    for idx in 0..14 {
        let w = VLC_WIDTH[idx] as usize;
        for p in 0..(1usize << w) {
            values[idx * 1024 + p] = 255;
        }
        let off = VLC_OFF[idx] as usize;
        for s in 0..VLC_NSYM[idx] as usize {
            let ln = VLC_LEN[off + s] as usize;
            let shift = w - ln;
            let base = (VLC_CODE[off + s] as usize) << shift;
            for x in 0..(1usize << shift) {
                values[idx * 1024 + base + x] = s as u32;
            }
            lengths[idx * 256 + s] = ln as u32;
        }
    }
    (values, lengths)
}

/// All constant tables consumed by the LP2/LP4 decode chain.
pub struct At3Tables {
    pub desc: Vec<[u32; 3]>, // 14 rows
    pub values: Vec<u32>,    // 14 * 1024
    pub lengths: Vec<u32>,   // 14 * 256
    pub quant: Vec<f32>,     // 7 * 257
    pub scale: Vec<f32>,     // 64
    pub gain_levels: [f32; 16],
    pub gain_interp: [f32; 8],
    pub qmf_coeff: [[f32; 4]; 72],
    pub qmf_shuffle: [[f32; 4]; 3],
    pub fft_coeff: [f32; 128],
    pub butterfly: f32,
    pub rot_order: [u32; 128],
    pub rot_coeff: [f32; 512],
    pub js_scale: [[f32; 2]; 16],
    pub js_matrix: [f32; 5],
    pub pcm_upper: f32,
    pub pcm_lower: f32,
    pub pcm_bias: f64,
}

impl At3Tables {
    pub fn load() -> At3Tables {
        let desc: Vec<[u32; 3]> = (0..14)
            .map(|i| {
                [
                    DESCRIPTORS[i * 5],
                    DESCRIPTORS[i * 5 + 1],
                    DESCRIPTORS[i * 5 + 2],
                ]
            })
            .collect();
        let (values, lengths) = build_vlc();

        let qmf_flat = f32_arr(&consts::QMF_COEFF_BITS);
        let mut qmf_coeff = [[0f32; 4]; 72];
        for r in 0..72 {
            qmf_coeff[r].copy_from_slice(&qmf_flat[r * 4..r * 4 + 4]);
        }
        let shuffle_flat = f32_arr(&consts::QMF_SHUFFLE_BITS);
        let mut qmf_shuffle = [[0f32; 4]; 3];
        for r in 0..3 {
            qmf_shuffle[r].copy_from_slice(&shuffle_flat[r * 4..r * 4 + 4]);
        }
        let js_scale_flat = f32_arr(&consts::JS_SCALE_BITS);
        let mut js_scale = [[0f32; 2]; 16];
        for r in 0..16 {
            js_scale[r].copy_from_slice(&js_scale_flat[r * 2..r * 2 + 2]);
        }

        At3Tables {
            desc,
            values,
            lengths,
            quant: QUANT.iter().map(|&b| f32::from_bits(b)).collect(),
            scale: gen::scale_table().to_vec(),
            gain_levels: gen::gain_levels(),
            gain_interp: gen::gain_interp(),
            qmf_coeff,
            qmf_shuffle,
            fft_coeff: f32_arr(&consts::FFT_COEFF_BITS),
            butterfly: f32::from_bits(consts::BUTTERFLY_COEF_BITS),
            rot_order: consts::ROTATION_ORDER,
            rot_coeff: f32_arr(&consts::ROTATION_COEFF_BITS),
            js_scale,
            js_matrix: f32_arr(&consts::JS_MATRIX_BITS),
            pcm_upper: f32::from_bits(consts::PCM_UPPER_BITS),
            pcm_lower: f32::from_bits(consts::PCM_LOWER_BITS),
            pcm_bias: f32::from_bits(consts::PCM_BIAS_BITS) as f64,
        }
    }
}

/// Group boundaries for the regular spectrum coefficient bands (33 entries).
pub const GROUP_BOUNDARIES: [usize; 33] = [
    0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256, 288, 320,
    352, 384, 416, 448, 480, 512, 576, 640, 704, 768, 896, 1024,
];
