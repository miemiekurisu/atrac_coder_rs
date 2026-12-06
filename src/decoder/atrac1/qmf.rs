//! Merged verbatim from the frozen reference crate `atrac_decoder` 0.1.1
//! (GPL-3.0-or-later, <https://github.com/miemiekurisu/atracdecoderrt>).
//! Only `crate::` module paths were rewritten to `crate::decoder::`; the
//! numeric code is untouched so it stays auditable against that reference.
//! SP synthesis QMF: two cascaded poly-phase stages over a persistent state.

/// One poly-phase synthesis stage. `work` is a persistent state window of
/// length `2*m + 46`; `a`/`b` are the `m`-sample band inputs.
fn qmf_stage(
    a: &[f32],
    b: &[f32],
    work: &mut [f32],
    coeff0: &[f32; 24],
    coeff1: &[f32; 24],
) -> Vec<f32> {
    let m = a.len();
    debug_assert_eq!(work.len(), 2 * m + 46);

    // Shift the two delay-line heads forward by 23 samples.
    for i in 0..23 {
        work[i] = work[m + i];
    }
    let k = m + 23;
    for i in 0..23 {
        work[k + i] = work[k + m + i];
    }
    // Store difference and sum of the two bands into the two half-windows.
    for i in 0..m {
        work[23 + i] = (a[i] as f64 - b[i] as f64) as f32;
    }
    for i in 0..m {
        work[k + 23 + i] = (a[i] as f64 + b[i] as f64) as f32;
    }

    // Two independent 24-tap accumulators, oldest-to-newest, f64 precision.
    let mut result = vec![0f32; 2 * m];
    for j in 0..m {
        let mut lo = 0f64;
        let mut hi = 0f64;
        for i in 0..24 {
            lo += (work[i + j] as f64) * (coeff0[i] as f64);
            hi += (work[k + i + j] as f64) * (coeff1[i] as f64);
        }
        result[2 * j] = lo as f32;
        result[2 * j + 1] = hi as f32;
    }
    result
}

/// Two-stage synthesis: combine the three bands into 512 interleaved samples.
///
/// `state` is the persistent per-channel QMF memory (length `0x11d4/4 = 1141`).
pub fn synthesis(
    bands: &[Vec<f32>; 3],
    state: &mut [f32],
    coeff0: &[f32; 24],
    coeff1: &[f32; 24],
) -> Vec<f32> {
    let temp = {
        let work = &mut state[559..861];
        qmf_stage(&bands[0], &bands[1], work, coeff0, coeff1)
    };
    // Advance the 23-sample band history, then install the new high band.
    state.copy_within(1118..1141, 862);
    state[885..1141].copy_from_slice(&bands[2]);
    let b2: Vec<f32> = state[862..1118].to_vec();
    let work = &mut state[0..558];
    qmf_stage(&temp, &b2, work, coeff0, coeff1)
}
