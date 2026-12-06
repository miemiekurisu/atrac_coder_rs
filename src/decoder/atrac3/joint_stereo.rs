//! Merged verbatim from the frozen reference crate `atrac_decoder` 0.1.1
//! (GPL-3.0-or-later, <https://github.com/miemiekurisu/atracdecoderrt>).
//! Only `crate::` module paths were rewritten to `crate::decoder::`; the
//! numeric code is untouched so it stays auditable against that reference.
//! Inter-channel (joint stereo) matrixing for LP4, with per-band ramping.

use crate::decoder::atrac3::tables::At3Tables;

/// Core matrix: mixes two 256x4 band arrays using old/new weights and scales,
/// ramping across the first eight samples when the weights change.
#[allow(clippy::too_many_arguments)]
fn joint_stereo(
    left: &[f32],
    right: &[f32],
    old_weights: &[[f64; 2]; 4],
    new_weights: &[[f64; 2]; 4],
    old_scale: [f64; 2],
    new_scale: [f64; 2],
    old_limit: usize,
    new_limit: usize,
    same_ptr: [bool; 4],
    default_scale: f64,
    step: f64,
) -> (Vec<f32>, Vec<f32>) {
    let mut l = left.to_vec();
    let mut r = right.to_vec();
    for b in 0..4 {
        let (a, c) = (old_weights[b][0], old_weights[b][1]);
        let (w, z) = (new_weights[b][0], new_weights[b][1]);
        let (ol, orr) = if b > old_limit {
            (old_scale[0], old_scale[1])
        } else {
            (2.0, 2.0)
        };
        let (nl, nr) = if b > new_limit {
            (new_scale[0], new_scale[1])
        } else {
            (default_scale, 2.0)
        };
        let mut i = 0usize;
        if ol != nl || !same_ptr[b] {
            let dl = (w - a) * step;
            let dr = (z - c) * step;
            let dsl = (((nl - ol) * step) as f32) as f64;
            let dsr = (((nr - orr) * step) as f32) as f64;
            for s in 0..8 {
                let tt = (s as f64) - 8.0;
                let x = l[s * 4 + b] as f64;
                let y = r[s * 4 + b] as f64;
                let v = (tt * dr + z) * y + (tt * dl + w) * x;
                r[s * 4 + b] = ((x - v) * (tt * dsr + nr)) as f32;
                l[s * 4 + b] = (v * (tt * dsl + nl)) as f32;
            }
            i = 8;
        }
        for s in i..256 {
            let x = l[s * 4 + b] as f64;
            let y = r[s * 4 + b] as f64;
            let v = y * z + x * w;
            l[s * 4 + b] = (v * nl) as f32;
            r[s * 4 + b] = ((x - v) * nr) as f32;
        }
    }
    (l, r)
}

fn from_modes(
    left: &[f32],
    right: &[f32],
    old_modes: [u32; 4],
    new_modes: [u32; 4],
    old_index: u32,
    new_index: u32,
    old_limit: usize,
    new_limit: usize,
    t: &At3Tables,
) -> (Vec<f32>, Vec<f32>) {
    let weights = |modes: [u32; 4]| -> [[f64; 2]; 4] {
        let mut out = [[0f64; 2]; 4];
        for b in 0..4 {
            let m = modes[b] as usize;
            out[b] = [t.js_matrix[m] as f64, t.js_matrix[m + 1] as f64];
        }
        out
    };
    let old_w = weights(old_modes);
    let new_w = weights(new_modes);
    let old_s = [
        t.js_scale[old_index as usize][0] as f64,
        t.js_scale[old_index as usize][1] as f64,
    ];
    let new_s = [
        t.js_scale[new_index as usize][0] as f64,
        t.js_scale[new_index as usize][1] as f64,
    ];
    let mut same = [false; 4];
    for b in 0..4 {
        same[b] = old_modes[b] == new_modes[b];
    }
    joint_stereo(
        left, right, &old_w, &new_w, old_s, new_s, old_limit, new_limit, same, 2.0, 0.125,
    )
}

/// Persistent joint-stereo state: the prior and current matrix selection.
pub struct JointStereoState {
    old: ([u32; 4], Option<u32>, usize),
    current: ([u32; 4], Option<u32>, usize),
}

impl JointStereoState {
    pub fn new() -> JointStereoState {
        let init = ([3, 3, 3, 3], None, 4);
        JointStereoState {
            old: init,
            current: init,
        }
    }

    /// Render the current frame using the stored old/current selections.
    pub fn render(&self, left: &[f32], right: &[f32], t: &At3Tables) -> (Vec<f32>, Vec<f32>) {
        let (om, oi, ol) = self.old;
        let (nm, ni, nl) = self.current;
        from_modes(
            left,
            right,
            om,
            nm,
            oi.unwrap_or(7),
            ni.unwrap_or(7),
            ol,
            nl,
            t,
        )
    }

    /// Advance to the next selection from the two header bytes. Returns `false`
    /// for a reserved matrix mode (preserving all preceding writes).
    pub fn advance_native(&mut self, header: [u8; 2], limit: usize) -> bool {
        let a = header[0] as u32;
        let b = header[1] as u32;
        let mut word = ((a & 15) << 4) | (b >> 4);
        self.old = self.current;
        let mut modes = self.current.0;
        for lane in (0..4).rev() {
            let mode = word & 3;
            if mode == 2 {
                self.current = (modes, Some(a >> 4), limit);
                return false;
            }
            modes[lane] = mode;
            word >>= 2;
        }
        self.current = (modes, Some(a >> 4), limit);
        true
    }
}

impl Default for JointStereoState {
    fn default() -> Self {
        Self::new()
    }
}
