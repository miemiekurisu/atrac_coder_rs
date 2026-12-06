//! MSB-first bit reader / writer matching the Python reference BitSink / BitCursor.

/// Arbitrary-width MSB-first bit writer (Python `reencode.BitSink`).
#[derive(Clone, Debug, Default)]
pub struct BitSink {
    bytes: Vec<u8>,
    acc: u64,
    nbits: u32,
}

impl BitSink {
    pub fn new() -> Self {
        Self {
            bytes: Vec::new(),
            acc: 0,
            nbits: 0,
        }
    }

    pub fn pos(&self) -> usize {
        self.bytes.len() * 8 + self.nbits as usize
    }

    pub fn is_byte_aligned(&self) -> bool {
        self.nbits == 0
    }

    /// Write the low `n` bits of `value`, most significant first.
    /// Mirrors Python `write(value, n)` which asserts `0 <= value < 1 << n`.
    /// `n` may exceed 64 (the padding tail writes up to 1536 zero bits), which
    /// is emitted in <= 32-bit chunks; such wide fields must be zero here.
    pub fn write(&mut self, value: u64, n: u32) {
        let masked = if n >= 64 {
            assert_eq!(
                value, 0,
                "wide bit fields wider than 64 bits are unsupported"
            );
            value
        } else {
            let m = (1u64 << n) - 1;
            assert_eq!(value & m, value, "Invalid bits {value} width={n}");
            value
        };
        let mut low = n;
        while low > 0 {
            let chunk = if low > 32 { 32 } else { low };
            low -= chunk;
            let part = if low >= 64 {
                0
            } else {
                (masked >> low) & ((1u64 << chunk) - 1)
            };
            self.put(part, chunk);
        }
    }

    /// Emit at most 32 already-masked bits, most significant first.
    fn put(&mut self, masked: u64, n: u32) {
        self.acc = (self.acc << n) | masked;
        self.nbits += n;
        while self.nbits >= 8 {
            self.nbits -= 8;
            self.bytes.push(((self.acc >> self.nbits) & 0xff) as u8);
        }
    }

    /// Python `signed(val, n)`: write the two's complement low `n` bits.
    pub fn signed(&mut self, value: i64, n: u32) {
        let masked = if n >= 64 {
            value as u64
        } else {
            (value as u64) & ((1u64 << n) - 1)
        };
        self.write(masked, n);
    }

    /// Append every bit written so far by `other`.
    pub fn write_sink(&mut self, other: &BitSink) {
        for &b in &other.bytes {
            self.put(u64::from(b), 8);
        }
        if other.nbits != 0 {
            self.put(other.acc & ((1u64 << other.nbits) - 1), other.nbits);
        }
    }

    /// Zero pad up to the next byte boundary.
    pub fn pad_to_byte(&mut self) {
        if self.nbits != 0 {
            let pad = 8 - self.nbits;
            self.put(0, pad);
        }
    }

    /// Python `finish()`: requires byte alignment and returns big-endian bytes.
    pub fn finish(&self) -> Vec<u8> {
        assert_eq!(self.nbits, 0, "Not byte aligned");
        self.bytes.clone()
    }
}

/// MSB-first bit reader (Python `reencode.BitCursor`).
#[derive(Clone, Debug)]
pub struct BitCursor<'a> {
    data: &'a [u8],
    pos: usize,
    total: usize,
}

impl<'a> BitCursor<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            total: data.len() * 8,
        }
    }

    pub fn pos(&self) -> usize {
        self.pos
    }

    /// Read at most 32 bits MSB-first, returning `None` on overrun.
    fn read_chunk(&mut self, n: u32) -> Option<u64> {
        if n == 0 || n > 32 {
            return None;
        }
        let end_bit = self.pos.checked_add(n as usize)?;
        if end_bit > self.total {
            return None;
        }
        let start = self.pos / 8;
        let bit = self.pos % 8;
        self.pos = end_bit;
        let end = (end_bit + 7) / 8;
        let mut acc: u64 = 0;
        for i in start..end {
            acc = (acc << 8) | u64::from(self.data[i]);
        }
        let total_bits = (end - start) * 8;
        let shift = (total_bits - bit - n as usize) as u32;
        Some((acc >> shift) & ((1u64 << n) - 1))
    }

    /// Non-panning wide read: `None` instead of a panic when bits run out.
    pub fn try_read(&mut self, n: u32) -> Option<u64> {
        if n > 64 {
            return None;
        }
        self.pos.checked_add(n as usize)?;
        if self.pos + n as usize > self.total {
            return None;
        }
        let mut left = n;
        let mut value: u64 = 0;
        while left > 32 {
            value = (value << 32) | self.read_chunk(32)?;
            left -= 32;
        }
        if left > 0 {
            value = (value << left) | self.read_chunk(left)?;
        }
        Some(value)
    }

    pub fn read(&mut self, n: u32) -> u64 {
        match self.try_read(n) {
            Some(value) => value,
            None => panic!("Bitstream overrun"),
        }
    }

    pub fn signed(&mut self, n: u32) -> i64 {
        match self.try_signed(n) {
            Some(value) => value,
            None => panic!("Bitstream overrun"),
        }
    }

    /// `read(n)` reinterpreted as a two's complement value, without panicking.
    pub fn try_signed(&mut self, n: u32) -> Option<i64> {
        if n == 0 || n > 64 {
            return None;
        }
        let raw = self.try_read(n)?;
        let sign = 1u64 << (n - 1);
        if n == 64 {
            return Some(raw as i64);
        }
        Some(if raw & sign != 0 {
            (raw as i64) - ((1i64 << n) - 1) - 1
        } else {
            raw as i64
        })
    }

    /// Python `sink.write(cursor.read(n), n)` for an arbitrary width `n`.
    pub fn copy_bits_to_sink(&mut self, sink: &mut BitSink, n: u32) -> Result<(), String> {
        let mut left = n;
        while left > 0 {
            let chunk = if left > 32 { 32 } else { left };
            match self.read_chunk(chunk) {
                Some(value) => sink.write(value, chunk),
                None => return Err("Bitstream overrun".to_string()),
            }
            left -= chunk;
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sink_matches_bigint_semantics() {
        let mut s = BitSink::new();
        s.write(0x28, 6);
        s.write(3, 2);
        s.write(7, 3);
        s.pad_to_byte();
        assert_eq!(s.pos() % 8, 0);
        // 11 bits: 101000 11 111 -> pad 5 -> 10100011 11100000
        assert_eq!(s.finish(), vec![0xA3, 0xE0]);
    }

    #[test]
    fn wide_zero_write_matches_python_padding() {
        // Python: w.write(0, 1536 - bits) for any bits < 1536.
        for pad in [0u32, 1, 7, 8, 31, 32, 33, 63, 64, 65, 100, 1000, 1520, 1535] {
            let mut s = BitSink::new();
            s.write(0x2a_5f, 16);
            s.write(0, pad);
            assert_eq!(s.pos(), (16 + pad) as usize);
            if pad % 8 != 0 {
                s.pad_to_byte();
            }
            let out = s.finish();
            assert_eq!(out.len(), (s.pos() + 7) / 8);
            assert_eq!(&out[..2], &[0x2a, 0x5f]);
            assert!(out[2..].iter().all(|&b| b == 0));
        }
    }

    #[test]
    fn chunked_write_equals_single_write() {
        let mut a = BitSink::new();
        a.write(0xdead_beef, 32);
        a.write(0x1_2345_6789, 33);
        a.write(7, 3);
        a.pad_to_byte();
        let mut b = BitSink::new();
        for i in (0..32).rev() {
            b.write((0xdead_beef >> i) & 1, 1);
        }
        for i in (0..33).rev() {
            b.write((0x1_2345_6789u64 >> i) & 1, 1);
        }
        b.write(7, 3);
        b.pad_to_byte();
        assert_eq!(a.pos(), b.pos());
        assert_eq!(a.finish(), b.finish());
    }

    #[test]
    fn cursor_roundtrip() {
        let mut s = BitSink::new();
        for i in 0..40u64 {
            s.write(i & 1, 1);
        }
        s.pad_to_byte();
        let bytes = s.finish();
        let mut c = BitCursor::new(&bytes);
        for i in 0..40u64 {
            assert_eq!(c.read(1), i & 1);
        }
    }

    #[test]
    fn cursor_matches_python_formula() {
        let data = [0x80u8, 0x00, 0x01];
        let mut c = BitCursor::new(&data);
        assert_eq!(c.read(3), 4);
        assert_eq!(c.read(13), 0);
        assert_eq!(c.read(8), 1);
    }
}
