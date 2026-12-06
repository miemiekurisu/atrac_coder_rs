//! Python sequence semantics: subscripts, item assignment and slices.
//!
//! The frozen reference is written against Python containers, and three of their
//! behaviours decide whether a ported routine is bit *and* error exact:
//!
//! * `values[i]` wraps a negative `i` around the end of the sequence and only
//!   raises `IndexError` once the wrapped index leaves it;
//! * `values[i] = x` wraps the same way, but the wrapped index must already
//!   point inside the sequence -- Python never grows a list by subscript;
//! * `values[a:b]` clamps both ends instead of raising, so a span built from two
//!   raising subscripts still yields a non-raising slice.
//!
//! The allocation layer started these three rules as private helpers over its
//! own `i64` rows.  The post-budget stage needs the same rules over `f32`, `f64`,
//! `u8` and `i8` tables as well, so they live here once and stay generic.  The
//! reference does not use one message for all of it -- a JSON list says `list
//! index out of range` while the reference's own named lists say `<name> index N
//! out of range` -- which is why the shared entry points take an error factory
//! and callers keep their own wording.
//!
//! Reference: `ATRAC3plus_R179_Metadata_M1/R179_final_audit/candidate/`.

use crate::atrac3plus::encoder::error::{list_assignment, list_index, EncoderError, EncoderResult};

/// Resolve a Python subscript against a sequence length.
///
/// The wrapped slot is `length + index` for a negative index and `index`
/// otherwise, and it has to land inside the sequence for any of the callers to
/// read or write it.
pub fn slot(length: usize, index: i64) -> Option<usize> {
    let length = i64::try_from(length).unwrap_or(i64::MAX);
    let wrapped = if index < 0 {
        length.checked_add(index)
    } else {
        Some(index)
    };
    wrapped
        .filter(|slot| (0..length).contains(slot))
        .and_then(|slot| usize::try_from(slot).ok())
}

/// Read one cell the way a Python subscript reads it, with a caller-built error.
pub fn subscript_with<T: Copy>(
    values: &[T],
    index: i64,
    error: impl FnOnce() -> EncoderError,
) -> EncoderResult<T> {
    slot(values.len(), index)
        .and_then(|slot| values.get(slot).copied())
        .ok_or_else(error)
}

/// Read one cell of a JSON list: `IndexError('list index out of range')`.
pub fn subscript<T: Copy>(values: &[T], index: i64) -> EncoderResult<T> {
    subscript_with(values, index, list_index)
}

/// Store one cell the way a Python subscript assignment stores it, with a
/// caller-built error.
pub fn assign_with<T: Copy>(
    values: &mut [T],
    index: i64,
    value: T,
    error: impl FnOnce() -> EncoderError,
) -> EncoderResult<()> {
    match slot(values.len(), index) {
        Some(slot) => {
            values[slot] = value;
            Ok(())
        }
        None => Err(error()),
    }
}

/// Store one cell of a JSON list: `IndexError('list assignment index out of
/// range')`.
pub fn assign<T: Copy>(values: &mut [T], index: i64, value: T) -> EncoderResult<()> {
    assign_with(values, index, value, list_assignment)
}

/// Python slice semantics: a sequence slice clamps rather than raising.
pub fn clipped<'a, T>(values: &'a [T], span: &(usize, usize)) -> &'a [T] {
    let start = span.0.min(values.len());
    let end = span.1.min(values.len()).max(start);
    &values[start..end]
}

/// Python slice-assignment semantics: `values[a:b] = ...` clamps the same way.
pub fn clipped_mut<'a, T>(values: &'a mut [T], span: &(usize, usize)) -> &'a mut [T] {
    let start = span.0.min(values.len());
    let end = span.1.min(values.len()).max(start);
    &mut values[start..end]
}

/// Python list slice-assignment semantics: `values[a:b] = replacement`.
///
/// A slice *read* clamps, and a slice *assignment* clamps identically before it
/// replaces the span, growing or shrinking the list when the clamped span does
/// not hold as many cells as the replacement.  That is why a slice assignment
/// never raises where a subscript assignment would.  `native_post_connected.py:25`
/// writes a two cell candidate pair back into the cost cache with exactly this
/// statement, so the pair lands at `2 * unit` whenever those cells exist and
/// appends when they do not.
pub fn slice_assign<T>(
    values: &mut Vec<T>,
    span: (usize, usize),
    replacement: impl IntoIterator<Item = T>,
) {
    let start = span.0.min(values.len());
    let end = span.1.min(values.len()).max(start);
    values.splice(start..end, replacement);
}

#[cfg(test)]
mod tests {
    use super::{assign, assign_with, clipped, slice_assign, slot, subscript};

    #[test]
    fn a_negative_subscript_counts_from_the_end() {
        assert_eq!(slot(3, -1), Some(2));
        assert_eq!(slot(3, -3), Some(0));
        assert_eq!(slot(3, -4), None);
        assert_eq!(slot(3, 2), Some(2));
        assert_eq!(slot(3, 3), None);
    }

    #[test]
    fn a_list_subscript_and_assignment_keep_their_own_python_error() {
        let values = [1.5_f64, 2.5];
        assert_eq!(subscript(&values, -1).unwrap(), 2.5);
        assert_eq!(
            subscript(&values, 2).unwrap_err().message(),
            "list index out of range"
        );
        let mut row = vec![1_i64, 2, 3];
        assign(&mut row, -1, 9).unwrap();
        assert_eq!(row, [1, 2, 9]);
        assert_eq!(
            assign(&mut row, 3, 0).unwrap_err().message(),
            "list assignment index out of range"
        );
        assert_eq!(
            assign_with(&mut row, 3, 0, || super::super::error::index_owned(
                "named index 3 out of range".to_owned()
            ))
            .unwrap_err()
            .message(),
            "named index 3 out of range"
        );
    }

    #[test]
    fn a_slice_clamps_without_asking() {
        let values = [1_i64, 2, 3];
        assert_eq!(clipped(&values, &(1, 99)), [2, 3]);
        assert_eq!(clipped(&values, &(9, 99)), [] as [i64; 0]);
        assert_eq!(clipped(&values, &(2, 1)), [] as [i64; 0]);
    }

    #[test]
    fn a_slice_assignment_replaces_the_clamped_span() {
        let mut row = vec![0_i64; 4];
        slice_assign(&mut row, (2, 4), [7, 8]);
        assert_eq!(row, [0, 0, 7, 8]);
        // A span past the end is empty, so the pair appends instead of raising.
        slice_assign(&mut row, (6, 8), [9, 10]);
        assert_eq!(row, [0, 0, 7, 8, 9, 10]);
    }
}
