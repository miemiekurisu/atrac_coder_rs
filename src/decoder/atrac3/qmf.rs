//! Merged verbatim from the frozen reference crate `atrac_decoder` 0.1.1
//! (GPL-3.0-or-later, <https://github.com/miemiekurisu/atracdecoderrt>).
//! Only `crate::` module paths were rewritten to `crate::decoder::`; the
//! numeric code is untouched so it stays auditable against that reference.
//! ATRAC3 synthesis filter bank over a persistent per-channel work area.

/// One channel's synthesis pass over a 1162-sample work area.
///
/// Stage one reads the original work, writes the rotated block into
/// `w[46..1070]`; stage two then reads that updated region (the second stage's
/// reads deliberately overlap the first stage's writes) and writes `w[0..1024]`.
/// Every multiply/accumulate rounds in f32.
fn synth_channel(w: &mut [f32], coeff: &[[f32; 4]; 72], shuffle: &[[f32; 4]; 3]) {
    let mut a = [[0f32; 4]; 256];
    let mut b = [[0f32; 4]; 256];
    for r in 0..256 {
        for l in 0..4 {
            let mut av = 0f32;
            let mut bv = 0f32;
            for j in 0..24 {
                let wv = w[46 + 4 * (j + r) + l];
                av += wv * coeff[48 + j][l];
                bv += wv * coeff[24 + j][l];
            }
            a[r][l] = av;
            b[r][l] = bv;
        }
    }

    let mut q = [[0f32; 4]; 256];
    for r in 0..256 {
        for l in 0..4 {
            let bc = |jj: usize| if l < 2 { a[r][jj] } else { b[r][jj] };
            let left = bc(0) + bc(1) * shuffle[0][l];
            let right = bc(2) * shuffle[1][l] + bc(3) * shuffle[2][l];
            q[r][l] = left + right;
        }
    }
    for r in 0..256 {
        for l in 0..4 {
            w[46 + 4 * r + l] = q[r][l];
        }
    }

    let mut c = [[0f32; 4]; 256];
    for r in 0..256 {
        for l in 0..4 {
            let mut cv = 0f32;
            for j in 0..24 {
                cv += w[2 * j + 4 * r + l] * coeff[j][l];
            }
            c[r][l] = cv;
        }
    }
    for r in 0..256 {
        for l in 0..4 {
            w[4 * r + l] = c[r][l];
        }
    }
}

/// Persistent synthesis state: two channels of 1162-sample work areas.
pub struct SynthesisState {
    pub work: [[f32; 1162]; 2],
}

impl SynthesisState {
    pub fn new() -> SynthesisState {
        SynthesisState {
            work: [[0f32; 1162]; 2],
        }
    }

    /// Shift the 138-sample history forward and install the new subbands.
    pub fn prepare(&mut self, ch: usize, cleared: &[f32]) {
        self.work[ch].copy_within(1024..1162, 0);
        self.work[ch][138..1162].copy_from_slice(cleared);
    }

    /// Run both channels' synthesis in place; output is `work[ch][..1024]`.
    pub fn finish(&mut self, coeff: &[[f32; 4]; 72], shuffle: &[[f32; 4]; 3]) {
        for ch in 0..2 {
            synth_channel(&mut self.work[ch], coeff, shuffle);
        }
    }
}

impl Default for SynthesisState {
    fn default() -> Self {
        Self::new()
    }
}
