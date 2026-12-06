//! Little-endian word access plus the reference integer coercions.
//!
//! The frozen Python reference reads its native work buffer through NumPy
//! `<u4` / `<i4` views and a handful of `signed32` helpers.  These functions
//! reproduce exactly those coercions so every ported stage reads and writes
//! the same values.

/// Read four bytes at `off` as a little-endian uint32.
pub fn le_u32(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

/// Write `value` as a little-endian uint32 at `off`.
pub fn put_le_u32(bytes: &mut [u8], off: usize, value: u32) {
    bytes[off..off + 4].copy_from_slice(&value.to_le_bytes());
}

/// Read `count` little-endian uint32 values starting at byte `off`.
pub fn le_u32_vec(bytes: &[u8], off: usize, count: usize) -> Vec<u32> {
    (0..count)
        .map(|index| le_u32(bytes, off + index * 4))
        .collect()
}

/// Write `values` as little-endian uint32 values starting at byte `off`.
pub fn put_le_u32_slice(bytes: &mut [u8], off: usize, values: &[u32]) {
    for (index, value) in values.iter().enumerate() {
        put_le_u32(bytes, off + index * 4, *value);
    }
}

/// Mask to 32 bits then reinterpret, matching the reference `i32()` helper.
pub fn as_i32(value: i64) -> i32 {
    (value as u64 & 0xffff_ffff) as u32 as i32
}

/// Mask to 32 bits, matching the reference `int(x) & 0xffffffff`.
pub fn as_u32(value: i64) -> u32 {
    (value as u64 & 0xffff_ffff) as u32
}
