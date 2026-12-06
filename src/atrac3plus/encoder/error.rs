//! Python-shaped error surface for the ATRAC3plus encoder framing layers.
//!
//! The reference raises concrete exception classes; the golden parity oracle
//! records `type(e).__name__` plus `str(e)`, so every variant keeps both.
//! All messages are static literals taken verbatim from the frozen reference.

use std::fmt;

/// `ValueError` / `RuntimeError` / `TypeError` / `IndexError` /
/// `AssertionError` / `KeyError` / `ZeroDivisionError` / `OverflowError` /
/// `NativeRecoveryRequired` / `ContentIDRequired` raised by the encoder
/// framing layers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EncoderError {
    /// `ValueError`.
    Value(&'static str),
    /// `RuntimeError`.
    Runtime(&'static str),
    /// `TypeError`.
    Type(&'static str),
    /// `NativeRecoveryRequired(NotImplementedError)`.
    Recovery,
    /// `ContentIDRequired(ValueError)`.
    ContentId,
    /// `RuntimeError` whose message is formatted at run time, e.g. the
    /// container `f'encoder Process failed: {status:#010x}'`.
    RuntimeOwned(Box<str>),
    /// Capability the frozen reference models but this port has not ported
    /// yet (the DSP leaf).  Reported as `NotImplementedError`.
    Unported(&'static str),
    /// `ValueError` whose message is built at run time, e.g. the writer
    /// `ValueError((CT value, ch, j, v, w))` tuple records.
    ValueOwned(Box<str>),
    /// `NotImplementedError` whose message is built at run time.
    UnportedOwned(Box<str>),
    /// `IndexError` raised by an out-of-domain table lookup on the writer
    /// side, e.g. a scale-factor average index outside the 190 entry table.
    IndexOwned(Box<str>),
    /// `AssertionError` raised by a writer self-check such as
    /// `assert pos-start==cost,(pos-start,cost)`.
    AssertOwned(Box<str>),
    /// `ZeroDivisionError` raised by a native mean over an empty range, e.g.
    /// `ZeroDivisionError('division by zero')` from a zero band count.
    ZeroOwned(Box<str>),
    /// `KeyError` raised when an encoder code-book address is absent from the
    /// spectral table, e.g. KeyError: 2795544.
    KeyOwned(Box<str>),
    /// `OverflowError` raised by `int()` on an infinite score, the shape
    /// `native_initial.wordlength_from_score` takes from `int(score + 0.5)`.
    /// `NaN` stays a `ValueError`, exactly like the reference.
    Overflow(&'static str),
}

/// `NativeRecoveryRequired` message, verbatim.
pub const RECOVERY_MESSAGE: &str = "native allocator state after output capacity \
error is not modeled; close and start a new stream";

/// `ContentIDRequired` message, verbatim.
pub const CONTENT_ID_MESSAGE: &str = "native Content ID generation is unimplemented; \
provide an explicit Setup ID or use encode_oma_minimal for diagnostics";

impl EncoderError {
    /// `type(e).__name__`.
    pub fn kind(&self) -> &'static str {
        match self {
            EncoderError::Value(_) => "ValueError",
            EncoderError::Runtime(_) => "RuntimeError",
            EncoderError::Type(_) => "TypeError",
            EncoderError::Recovery => "NativeRecoveryRequired",
            EncoderError::ContentId => "ContentIDRequired",
            EncoderError::RuntimeOwned(_) => "RuntimeError",
            EncoderError::Unported(_) => "NotImplementedError",
            EncoderError::ValueOwned(_) => "ValueError",
            EncoderError::UnportedOwned(_) => "NotImplementedError",
            EncoderError::IndexOwned(_) => "IndexError",
            EncoderError::AssertOwned(_) => "AssertionError",
            EncoderError::KeyOwned(_) => "KeyError",
            EncoderError::ZeroOwned(_) => "ZeroDivisionError",
            EncoderError::Overflow(_) => "OverflowError",
        }
    }

    /// `str(e)`.
    pub fn message(&self) -> &str {
        match self {
            EncoderError::Value(message)
            | EncoderError::Runtime(message)
            | EncoderError::Type(message)
            | EncoderError::Unported(message)
            | EncoderError::Overflow(message) => message,
            EncoderError::RuntimeOwned(message)
            | EncoderError::ValueOwned(message)
            | EncoderError::UnportedOwned(message)
            | EncoderError::IndexOwned(message)
            | EncoderError::AssertOwned(message)
            | EncoderError::KeyOwned(message)
            | EncoderError::ZeroOwned(message) => &**message,
            EncoderError::Recovery => RECOVERY_MESSAGE,
            EncoderError::ContentId => CONTENT_ID_MESSAGE,
        }
    }
}

impl fmt::Display for EncoderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind(), self.message())
    }
}

impl std::error::Error for EncoderError {}

/// `ValueError` shorthand.
pub fn value(message: &'static str) -> EncoderError {
    EncoderError::Value(message)
}

/// `OverflowError` shorthand.
pub fn overflow(message: &'static str) -> EncoderError {
    EncoderError::Overflow(message)
}

/// `RuntimeError` shorthand.
pub fn runtime(message: &'static str) -> EncoderError {
    EncoderError::Runtime(message)
}

/// `TypeError` shorthand.
pub fn type_error(message: &'static str) -> EncoderError {
    EncoderError::Type(message)
}

/// `NotImplementedError` shorthand.
pub fn unported(message: &'static str) -> EncoderError {
    EncoderError::Unported(message)
}

/// `RuntimeError` carrying a message built at run time.
pub fn runtime_owned(message: String) -> EncoderError {
    EncoderError::RuntimeOwned(message.into_boxed_str())
}

/// `ValueError` carrying a message built at run time.
pub fn value_owned(message: String) -> EncoderError {
    EncoderError::ValueOwned(message.into_boxed_str())
}

/// `NotImplementedError` carrying a message built at run time.
pub fn unported_owned(message: String) -> EncoderError {
    EncoderError::UnportedOwned(message.into_boxed_str())
}

/// `IndexError` carrying a message built at run time.
pub fn index_owned(message: String) -> EncoderError {
    EncoderError::IndexOwned(message.into_boxed_str())
}

/// `IndexError('list index out of range')`: a read past the end of a list.
pub fn list_index() -> EncoderError {
    index_owned("list index out of range".to_owned())
}

/// `IndexError('list assignment index out of range')`: a store past the end.
pub fn list_assignment() -> EncoderError {
    index_owned("list assignment index out of range".to_owned())
}

/// `IndexError('tuple index out of range')`: any subscript on a frozen tuple.
pub fn tuple_index() -> EncoderError {
    index_owned("tuple index out of range".to_owned())
}

/// `AssertionError` carrying a message built at run time.
pub fn assertion_owned(message: String) -> EncoderError {
    EncoderError::AssertOwned(message.into_boxed_str())
}

/// `KeyError` whose argument is a code-book address; `str(KeyError(5))` is
/// the plain decimal rendering of the key.
pub fn key_owned(value: i64) -> EncoderError {
    EncoderError::KeyOwned(value.to_string().into_boxed_str())
}

/// `ZeroDivisionError` carrying a message built at run time.
pub fn zero_owned(message: String) -> EncoderError {
    EncoderError::ZeroOwned(message.into_boxed_str())
}

/// Result alias for the encoder framing layers.
pub type EncoderResult<T> = Result<T, EncoderError>;
