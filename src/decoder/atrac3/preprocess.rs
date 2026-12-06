//! Merged verbatim from the frozen reference crate `atrac_decoder` 0.1.1
//! (GPL-3.0-or-later, <https://github.com/miemiekurisu/atracdecoderrt>).
//! Only `crate::` module paths were rewritten to `crate::decoder::`; the
//! numeric code is untouched so it stays auditable against that reference.
//! Frame header normalization applied before parsing (valid frames unchanged).

/// Repair out-of-range sound-unit headers, matching the reference byte writes.
pub fn preprocess(frame: &[u8], lp4: bool) -> Vec<u8> {
    let n = if lp4 { 192 } else { 384 };
    let mut b = frame.to_vec();
    if lp4 {
        if !(0xa0..=0xa3).contains(&b[0]) {
            for x in b.iter_mut() {
                *x = 0;
            }
            b[0] = 0xa0;
            b[n - 2] = 0xfc;
            b[n - 1] = 0x7f;
        }
    } else {
        let half = n >> 1;
        let mut offset = 0;
        while offset < n {
            if !(0xa0..=0xa3).contains(&b[offset]) {
                for x in b[offset..offset + half].iter_mut() {
                    *x = 0;
                }
                b[offset] = 0xa0;
            }
            offset += half;
        }
    }
    b
}
