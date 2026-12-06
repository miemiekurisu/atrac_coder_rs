//! Merged verbatim from the frozen reference crate `atrac_decoder` 0.1.1
//! (GPL-3.0-or-later, <https://github.com/miemiekurisu/atracdecoderrt>).
//! Only `crate::` module paths were rewritten to `crate::decoder::`; the
//! numeric code is untouched so it stays auditable against that reference.
//! Final float32 -> interleaved signed-16 PCM conversion (clip + magic bias).

/// Convert two 1024-sample channels to interleaved little-endian PCM16.
pub fn pcm16_stereo(left: &[f32], right: &[f32], lower: f32, upper: f32, bias: f64) -> Vec<u8> {
    let chans = [left, right];
    let mut out = Vec::with_capacity(1024 * 2 * 2);
    for k in 0..1024 {
        for ch in 0..2 {
            let a = chans[ch][k];
            let clipped = if a < lower {
                lower
            } else if a > upper {
                upper
            } else {
                a
            };
            let v = ((clipped as f64) + bias) as f32;
            let s16 = (v.to_bits() & 0xFFFF) as u16 as i16;
            out.extend_from_slice(&s16.to_le_bytes());
        }
    }
    out
}
