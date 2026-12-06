//! Merged verbatim from the frozen reference crate `atrac_decoder` 0.1.1
//! (GPL-3.0-or-later, <https://github.com/miemiekurisu/atracdecoderrt>).
//! Only `crate::` module paths were rewritten to `crate::decoder::`; the
//! numeric code is untouched so it stays auditable against that reference.
//! Big-endian bit-window readers for the ATRAC3 frame bitstream.
//!
//! Both windows zero-pad past the end of the buffer, matching the reference's
//! zero-extended reads. Inputs always carry a four-byte zero suffix so the
//! look-ahead windows stay in range for well-formed frames.

/// Read `n` bits (1..=9) MSB-first starting at absolute bit `pos`.
#[inline]
pub fn peek(data: &[u8], pos: u32, n: u32) -> u32 {
    let i = (pos / 8) as usize;
    let b0 = *data.get(i).unwrap_or(&0) as u32;
    let b1 = *data.get(i + 1).unwrap_or(&0) as u32;
    let w = (b0 << 8) | b1;
    (w >> (16 - (pos & 7) - n)) & ((1 << n) - 1)
}

/// Read a gain-field value: `16 - shift` bits at absolute bit `bit`.
#[inline]
pub fn read_native(data: &[u8], bit: u32, shift: u32) -> u32 {
    let off = (bit / 8) as usize;
    let b0 = *data.get(off).unwrap_or(&0) as u32;
    let b1 = *data.get(off + 1).unwrap_or(&0) as u32;
    let word = (b0 << 8) | b1;
    (word >> (shift - (bit & 7))) & (0xffff >> shift)
}
