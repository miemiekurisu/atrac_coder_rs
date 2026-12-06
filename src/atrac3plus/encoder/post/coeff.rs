//! Port of `native_post_budget.py:50` `quantize_channels`.
//!
//! Native `0x278ac4` quantizes *only* the units whose wordlength survived the
//! budget, which the reference spells as a dict comprehension keyed by unit
//! index.  Inactive slots are left unspecified, so the port keeps a map keyed by
//! unit rather than a dense row: a later stage that reaches for a dropped unit
//! has to fail the way `coeff[k][j]` fails in `sf_energy_candidate` (`:71`), not
//! silently read a zero.
//!
//! The unit slice `spectrum[k][geometry[j]:geometry[j+1]]` (`:52`) is a Python
//! sequence slice, so it clamps instead of raising; the two *subscripts* that
//! build the slice bounds do raise.  That split is what
//! [`crate::atrac3plus::encoder::alloc`] already models with [`clipped`] and
//! [`geometry_span`], and this module reuses both.

use std::collections::BTreeMap;

use crate::atrac3plus::encoder::alloc::{clipped, quantize_unit};
use crate::atrac3plus::encoder::error::EncoderResult;

use crate::atrac3plus::encoder::sequence::subscript;

use super::tables::geometry_span;

/// The frozen `dict` from unit index to quantized coefficients.
///
/// `BTreeMap` keeps ascending key order, which is the order the reference dict
/// is built in and the order a replayed golden compares against.
pub type UnitMap = BTreeMap<usize, Vec<i64>>;

/// `quantize_channels`: per-channel coefficients for the active units only.
pub fn quantize_channels(
    wordlengths: &[Vec<i64>; 2],
    thresholds: &[Vec<i64>; 2],
    multipliers: &[Vec<f64>; 2],
    spectrum: &[Vec<f64>; 2],
    geometry: &[usize],
    units: usize,
) -> EncoderResult<[UnitMap; 2]> {
    let mut channels = [UnitMap::new(), UnitMap::new()];
    for (channel, row) in wordlengths.iter().enumerate() {
        let slots = &mut channels[channel];
        for (unit, &word) in row.iter().take(units).enumerate() {
            if word <= 0 {
                continue;
            }
            let index = i64::try_from(unit).unwrap_or(i64::MAX);
            let (start, end) = geometry_span(geometry, unit)?;
            let coefficients = quantize_unit(
                clipped(&spectrum[channel], &(start, end)),
                word,
                subscript(&thresholds[channel], index)?,
                subscript(&multipliers[channel], index)?,
            )?;
            slots.insert(unit, coefficients);
        }
    }
    Ok(channels)
}
