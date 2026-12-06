//! Port of `native_post_budget.py:46` `fixed_vlc_cost`.
//!
//! Native `0x27abe0` charges the *minimum/group* cost of every nonzero word
//! length, which the reference docstring is careful to say is not the spectral
//! bit count.  The frozen expression is one generator:
//!
//! ```text
//! sum(table[7*f+w]*((geometry[j+1]-geometry[j])>>4)
//!     for row,f in zip(wl,family) for j,w in enumerate(row[:units]) if w>0)
//! ```
//!
//! Both operators are Python integer operators and stay in `i64` here: `>>4` is
//! a floor shift, so a non-monotonic `geometry` would contribute a negative span
//! exactly as it would in the reference.  Nothing here clamps that span, because
//! the frozen code does not, and the cost table subscript keeps the wrapping and
//! `IndexError` behaviour of a JSON list.

use crate::atrac3plus::encoder::error::EncoderResult;

use crate::atrac3plus::encoder::sequence::subscript;

use super::tables::{geometry_span, wide};

/// Stride between wordlength codebook families in the cost table (`7*f+w`).
const FAMILY_STRIDE: i64 = 7;
/// Right shift applied to a unit span (`>>4`).
const SPAN_SHIFT: u32 = 4;

/// `fixed_vlc_cost`: fixed VLC charge of the nonzero wordlengths.
pub fn fixed_vlc_cost(
    wordlengths: &[Vec<i64>; 2],
    family: &[i64; 2],
    geometry: &[usize],
    table: &[u32],
    units: usize,
) -> EncoderResult<i64> {
    let mut total = 0_i64;
    // zip(wl, family): the shorter side wins, which both types fix at two.
    for (row, &family) in wordlengths.iter().zip(family) {
        for (unit, &word) in row.iter().take(units).enumerate() {
            if word <= 0 {
                continue;
            }
            let cost = i64::from(subscript(table, FAMILY_STRIDE * family + word)?);
            let (start, end) = geometry_span(geometry, unit)?;
            total += cost * ((wide(end) - wide(start)) >> SPAN_SHIFT);
        }
    }
    Ok(total)
}
