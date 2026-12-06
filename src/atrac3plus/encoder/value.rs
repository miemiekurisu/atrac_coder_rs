//! Python value-domain shims used by the encoder framing layers.
//!
//! The frozen reference validates its arguments with Python idioms that have no
//! direct Rust equivalent: `isinstance(x, (bytes, bytearray, memoryview))` and
//! `type(flag) is int and flag in (0, 1, 2)`.  Both distinguish a subclass or a
//! look-alike type from a real `int`, and the parity oracle records the exact
//! exception each shape produces, so the shapes are modelled explicitly instead
//! of being smeared into Rust's type system.

/// `isinstance(x, (bytes, bytearray, memoryview))` versus anything else.
///
/// `str`, `int`, `None` and friends land in [`ByteInput::Other`], which makes the
/// reference raise `TypeError('PCM bytes required')` /
/// `TypeError('OMA bytes required')`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ByteInput<'a> {
    /// A real buffer-protocol object; `bytes(bytearray)` / `bytes(memoryview)`
    /// normalisation is a plain borrow in Rust.
    Bytes(&'a [u8]),
    /// Any other Python object.
    Other,
}

impl<'a> ByteInput<'a> {
    /// The normalised `bytes(pcm)` view, when the input was a buffer.
    pub fn bytes(&self) -> Option<&'a [u8]> {
        match self {
            ByteInput::Bytes(payload) => Some(payload),
            ByteInput::Other => None,
        }
    }
}

impl<'a> From<&'a [u8]> for ByteInput<'a> {
    fn from(payload: &'a [u8]) -> Self {
        ByteInput::Bytes(payload)
    }
}

/// `type(x) is int` versus `bool` / `float` / `str` / `None`.
///
/// Python's `type(pcm_bytes) is not int` guard rejects `True` and `8192.0`
/// outright, so they must not be silently widened into the numeric path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntInput {
    /// A real `int`.
    Int(i64),
    /// Any other Python object.
    Other,
}

impl IntInput {
    /// The numeric value, when the input was a real `int`.
    pub fn value(&self) -> Option<i64> {
        match self {
            IntInput::Int(value) => Some(*value),
            IntInput::Other => None,
        }
    }
}

impl From<i64> for IntInput {
    fn from(value: i64) -> Self {
        IntInput::Int(value)
    }
}

/// `int(x)` for a finite `float`: truncate toward zero.
///
/// The reference turns a fractional float into an `int` in exactly two shapes,
/// and both are plain truncation because the value is always finite there:
/// `native_gain_candidates.py:21,38,39,59` and `native_seed_sharing.py:46,57`.
pub fn truncate_int(value: f64) -> i64 {
    value as i64
}

/// `type(flag) is int and flag in (0, 1, 2)`.
///
/// Anything else returns `E_INVALIDARG` immediately, without consuming buffered
/// input or touching a counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessFlag {
    /// One of the three audited flags.
    Valid(i64),
    /// A non-`int` or an out-of-domain `int`.
    Other,
}

impl ProcessFlag {
    /// The flag value, when it is a real in-domain `int`.
    pub fn value(&self) -> Option<i64> {
        match self {
            ProcessFlag::Valid(value) => Some(*value),
            ProcessFlag::Other => None,
        }
    }
}

impl From<i64> for ProcessFlag {
    fn from(value: i64) -> Self {
        if value == 0 || value == 1 || value == 2 {
            ProcessFlag::Valid(value)
        } else {
            ProcessFlag::Other
        }
    }
}
