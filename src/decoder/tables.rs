//! Merged verbatim from the frozen reference crate `atrac_decoder` 0.1.1
//! (GPL-3.0-or-later, <https://github.com/miemiekurisu/atracdecoderrt>).
//! Only `crate::` module paths were rewritten to `crate::decoder::`; the
//! numeric code is untouched so it stays auditable against that reference.
//! ATRAC1 coefficient tables: a closed-form scale generator plus compact
//! extracted data (spectrum sub-tables, inverse-transform and QMF banks).

use crate::decoder::atrac1::data::{BOUNDS, COUNTS, IMDCT, QMF, REORDER, SIZES, WIDTH};
use crate::decoder::gen::scale_table;

/// Per-size inverse-transform coefficients (A/B rotation, bit-reversal, window).
pub struct ImdctTab {
    pub a: Vec<f64>,
    pub b: Vec<f64>,
    pub r: Vec<u32>,
    pub w: Vec<f64>,
}

/// All constant tables consumed by the SP decode chain.
pub struct At1Tables {
    pub sizes: [u32; 52],
    pub width: [u32; 16],
    pub counts: [u32; 8],
    pub scale: [f64; 64],
    pub bounds: [u32; 4],
    pub reorder: Vec<u32>, // 512 * 4, row-major
    pub band_n: [usize; 3],
    pub band_flag: [u32; 3],
    pub imdct32: ImdctTab,
    pub imdct128: ImdctTab,
    pub imdct256: ImdctTab,
    pub qmf0: [f32; 24],
    pub qmf1: [f32; 24],
}

// The inverse-transform table uses two disjoint regions in the source runtime.
fn imdct_off(addr: usize) -> usize {
    if addr < 0xbfb8 {
        addr - 0x9c80
    } else {
        addr - 0xbfb8 + 0x30
    }
}
fn imdct_f(addr: usize, n: usize) -> Vec<f64> {
    let base = imdct_off(addr) / 4;
    (0..n)
        .map(|i| f32::from_bits(IMDCT[base + i]) as f64)
        .collect()
}
fn imdct_u(addr: usize, n: usize) -> Vec<u32> {
    let base = imdct_off(addr) / 4;
    IMDCT[base..base + n].to_vec()
}

fn imdct_tab(r: usize, b: usize, a: usize, w: usize, n: usize) -> ImdctTab {
    ImdctTab {
        a: imdct_f(a, n),
        b: imdct_f(b, n),
        r: imdct_u(r, n),
        w: imdct_f(w, 2 * n),
    }
}

impl At1Tables {
    pub fn load() -> At1Tables {
        let mut scale = [0f64; 64];
        for (i, v) in scale_table().iter().enumerate() {
            scale[i] = *v as f64;
        }

        let band_n: [usize; 3] = {
            let v = imdct_u(0x9c80, 3);
            [v[0] as usize, v[1] as usize, v[2] as usize]
        };
        let band_flag: [u32; 3] = imdct_u(0xccb8, 3).try_into().unwrap();

        let imdct32 = imdct_tab(0xdec8, 0xdf48, 0xdfc8, 0xbfb8, 32);
        let imdct128 = imdct_tab(0xd8c8, 0xdac8, 0xdcc8, 0xc0b8, 128);
        let imdct256 = imdct_tab(0xccc8, 0xd0c8, 0xd4c8, 0xc4b8, 256);

        assert_eq!(QMF.len(), 49, "unexpected QMF table size");
        assert_eq!(QMF[48], 0, "unexpected QMF table sentinel");
        let qmf0: [f32; 24] = (0..24)
            .map(|i| f32::from_bits(QMF[i]))
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        let qmf1: [f32; 24] = (0..24)
            .map(|i| f32::from_bits(QMF[24 + i]))
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();

        At1Tables {
            sizes: SIZES,
            width: WIDTH,
            counts: COUNTS,
            scale,
            bounds: BOUNDS,
            reorder: REORDER.to_vec(),
            band_n,
            band_flag,
            imdct32,
            imdct128,
            imdct256,
            qmf0,
            qmf1,
        }
    }

    pub fn imdct(&self, n: usize) -> &ImdctTab {
        match n {
            32 => &self.imdct32,
            128 => &self.imdct128,
            256 => &self.imdct256,
            _ => panic!("unsupported transform size {n}"),
        }
    }
}
