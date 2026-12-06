//! Merged verbatim from the frozen reference crate `atrac_decoder` 0.1.1
//! (GPL-3.0-or-later, <https://github.com/miemiekurisu/atracdecoderrt>).
//! Only `crate::` module paths were rewritten to `crate::decoder::`; the
//! numeric code is untouched so it stays auditable against that reference.
//! Per-band time-domain gain envelope (constant segments plus interpolation).

use crate::decoder::DecodeError;

/// Apply the previous frame's gain envelope to the interleaved lanes.
///
/// `interleaved` is 256 time samples x 4 lanes; `metadata` is four bands of up
/// to eight `(loc, lev)` point pairs closed by a `(255, 4)` sentinel. All
/// products use an f64 intermediate with a final f32 store.
pub fn apply_gain_native(
    interleaved: &[f32; 1024],
    metadata: &[[u32; 16]; 4],
    levels: &[f32; 16],
    interp: &[f32; 8],
) -> Result<[f32; 1024], DecodeError> {
    let mut x = *interleaved;
    for b in 0..4 {
        let mut current = 0usize;
        let mut terminated = false;
        for jp in 0..8 {
            let loc = metadata[b][2 * jp] as usize;
            let lev = metadata[b][2 * jp + 1] as usize;
            if loc == 255 && lev == 4 && current >= 256 {
                terminated = true;
                break;
            }
            if loc > 255 || lev > 15 || loc < current {
                return Err(DecodeError::InvalidHeader);
            }
            if lev != 4 {
                let g = levels[lev] as f64;
                for k in current..=loc {
                    let idx = 4 * k + b;
                    x[idx] = (g * x[idx] as f64) as f32;
                }
            }
            if loc == 255 {
                terminated = true;
                break;
            }
            let nxt = metadata[b][2 * jp + 3] as usize;
            if nxt > 15 {
                return Err(DecodeError::InvalidHeader);
            }
            for t in 1..8usize {
                let value = lev * (8 - t) + nxt * t;
                let q = value / 8;
                let r = value % 8;
                if q > 15 {
                    return Err(DecodeError::InvalidHeader);
                }
                let idx = 4 * (loc + t) + b;
                if idx >= 1024 {
                    return Err(DecodeError::InvalidHeader);
                }
                x[idx] = ((levels[q] as f64 * interp[r] as f64) * x[idx] as f64) as f32;
            }
            current = loc + 8;
        }
        if !terminated {
            return Err(DecodeError::InvalidHeader);
        }
    }
    Ok(x)
}
