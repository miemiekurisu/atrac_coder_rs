//! Stereo scale-factor cost search, 1:1 with native_sf_modes.py (native
//! 27d850..27e598).
//!
//! The reference keeps the mode tables in sf_mode_tables.json; every table is
//! baked into encoder::tables instead, so the port reads no files at run time.
//! A mode record is modelled as SfField because the reference tuples are
//! heterogeneous: the left mode 1 record ends in a (k, w, off) triple while
//! the other modes end in a plain integer.

use super::bits::{head, index_error, python_slot, s16, span};
use crate::atrac3plus::encoder::error::{value, EncoderResult};
use crate::atrac3plus::encoder::tables::{
    SF_MODE_AVG, SF_MODE_GROUPS, SF_MODE_LENGTHS_LONG, SF_MODE_LENGTHS_SHORT, SF_MODE_OFFSETS,
    SF_MODE_SHAPES,
};

/// Unreachable-mode sentinel, verbatim from the reference.
pub const SF_BAD: i64 = 0x4000;

/// One element of a scale-factor mode tuple.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SfField {
    /// Python integer field.
    Int(i64),
    /// The (k, w, off) triple of the left shape mode.
    Triple(i64, i64, i64),
}

impl SfField {
    /// Python repr of the field.
    pub fn repr(&self) -> String {
        match self {
            SfField::Int(value) => value.to_string(),
            SfField::Triple(first, second, third) => {
                format!("({}, {}, {})", first, second, third)
            }
        }
    }

    /// Integer view; None for the triple form.
    pub fn int(&self) -> Option<i64> {
        match self {
            SfField::Int(value) => Some(*value),
            SfField::Triple(..) => None,
        }
    }

    /// Triple view; None for the integer form.
    pub fn triple(&self) -> Option<(i64, i64, i64)> {
        match self {
            SfField::Triple(first, second, third) => Some((*first, *second, *third)),
            SfField::Int(_) => None,
        }
    }
}

/// One record of the modes pair returned by sf_select.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SfRecord(Vec<SfField>);

impl SfRecord {
    /// A record from its tuple fields.
    pub fn new(fields: &[SfField]) -> Self {
        Self(fields.to_vec())
    }

    /// Record field, Python tuple indexing.
    pub fn field(&self, index: usize) -> Option<SfField> {
        self.0.get(index).copied()
    }

    /// Integer record field; the tuple-index error the reference raises when
    /// the slot holds a triple or is missing.
    pub fn int(&self, index: usize) -> Option<i64> {
        self.field(index).and_then(|field| field.int())
    }

    /// Triple record field.
    pub fn triple(&self, index: usize) -> Option<(i64, i64, i64)> {
        self.field(index).and_then(|field| field.triple())
    }

    /// The selected mode, record slot zero.
    pub fn mode(&self) -> i64 {
        self.int(0).unwrap_or_default()
    }

    /// Python repr of the tuple.
    pub fn repr(&self) -> String {
        let parts: Vec<String> = self.0.iter().map(SfField::repr).collect();
        format!("({})", parts.join(", "))
    }
}

/// Python repr of the modes value that the writer assertion reports.
pub fn modes_repr(modes: &Option<[SfRecord; 2]>) -> String {
    match modes {
        None => "None".to_string(),
        Some(records) => format!("[{}, {}]", records[0].repr(), records[1].repr()),
    }
}

/// Python int.bit_length for a non-negative value.
fn bit_length(value: i64) -> i64 {
    i64::BITS as i64 - value.leading_zeros() as i64
}

/// min over a key function, keeping the first minimum like Python.
fn first_min<T, F: Fn(&T) -> i64>(values: &[T], key: F) -> Option<&T> {
    let mut best: Option<&T> = None;
    for candidate in values {
        match best {
            Some(current) if key(current) <= key(candidate) => {}
            _ => best = Some(candidate),
        }
    }
    best
}

/// Python min() on an empty sequence.
fn empty_sequence() -> crate::atrac3plus::encoder::error::EncoderError {
    value("min() arg is an empty sequence")
}

/// vlc cost search over the four mode tables: sum of per-symbol lengths plus
/// the mode overhead.
fn vlc_cost(values: &[i64], long: bool, mask: i64, overhead: i64) -> EncoderResult<(i64, i64)> {
    let mut costs = [0i64; 4];
    for row in 0..4 {
        let table: &[u8] = if long {
            &SF_MODE_LENGTHS_LONG[row]
        } else {
            &SF_MODE_LENGTHS_SHORT[row]
        };
        let mut total = 0i64;
        for value in values {
            let index = python_slot(table.len(), value & mask).ok_or_else(index_error)?;
            total += i64::from(table[index]);
        }
        costs[row] = total;
    }
    // min(range(4), key=costs.__getitem__) keeps the first minimum.
    let pick = costs.iter().min().copied().unwrap_or(0);
    let index = costs.iter().position(|total| *total == pick).unwrap_or(0) as i64;
    Ok((pick + overhead, index))
}

/// right_modes: the four right-channel scale-factor cost tuples.
pub fn right_modes(left: &[i64], right: &[i64], n: i64) -> EncoderResult<[(i64, i64); 4]> {
    let left = head(left, n);
    let right = head(right, n);
    let delta: Vec<i64> = left
        .iter()
        .zip(right.iter())
        .map(|(first, second)| second - first)
        .collect();
    let first = vlc_cost(&delta, true, 63, 2)?;
    let mut differential: Vec<i64> = delta.first().copied().into_iter().collect();
    differential.extend(delta.windows(2).map(|pair| pair[1] - pair[0]));
    let second = vlc_cost(&differential, true, 63, 2)?;
    let copy = if delta.iter().any(|value| *value != 0) {
        SF_BAD
    } else {
        0
    };
    Ok([(6 * n, 0), first, second, (copy, 0)])
}
/// native_sf_modes.shape_residual: shape-quantise the left scale factors.
///
/// Returns the (residual, shape index, base) triple; the residual entries are
/// the sign-magnitude 6-bit deltas the writer emits verbatim.
pub fn shape_residual(sf: &[i64], n: i64, groups: usize) -> EncoderResult<(Vec<i64>, i64, i64)> {
    let group_index = n
        .checked_sub(1)
        .and_then(|index| python_slot(SF_MODE_GROUPS.len(), index))
        .ok_or_else(index_error)?;
    let count = i64::from(SF_MODE_GROUPS[group_index]) + 1;
    let mut average = Vec::with_capacity(groups);
    for group in 0..groups {
        let start = 3 * group as i64;
        let total: i64 = span(sf, start, start + 3).iter().sum();
        let slot = python_slot(SF_MODE_AVG.len(), total).ok_or_else(index_error)?;
        average.push(i64::from(SF_MODE_AVG[slot]));
    }
    if groups == 10 {
        // The tenth group of the wide geometry uses the native shift ladder.
        let total: i64 = span(sf, 27, 32).iter().sum();
        average[9] = (total >> 6) + (total >> 4) + (total >> 3) + 1;
    }
    let base_value = *average.first().ok_or_else(index_error)?;
    let mut deviations: Vec<i64> = vec![0];
    deviations.extend(average[1..].iter().map(|value| base_value - *value));
    while deviations.len() < 10 {
        deviations.push(0);
    }
    let mut best_shape = 0i64;
    let mut best_score: Option<i64> = None;
    for shape in 0..64i64 {
        let mut score = 0i64;
        for index in 1..count {
            let slot = python_slot(deviations.len(), index).ok_or_else(index_error)?;
            let deviation = deviations[slot];
            let slot =
                python_slot(SF_MODE_SHAPES.len(), 9 * shape + index - 1).ok_or_else(index_error)?;
            let delta = deviation - i64::from(SF_MODE_SHAPES[slot]);
            score += delta * delta;
        }
        if best_score.map_or(true, |current| score < current) {
            best_score = Some(score);
            best_shape = shape;
        }
    }
    let mut base = vec![base_value];
    for group in 1..groups {
        let slot = python_slot(SF_MODE_SHAPES.len(), 9 * best_shape + group as i64 - 1)
            .ok_or_else(index_error)?;
        base.push(base_value - i64::from(SF_MODE_SHAPES[slot]));
    }
    let units = usize::try_from(n).unwrap_or(0);
    let mut residual = Vec::with_capacity(units);
    for unit in 0..units as i64 {
        let value = *span(sf, unit, unit + 1).first().ok_or_else(index_error)?;
        let slot = python_slot(base.len(), (unit / 3).min(9)).ok_or_else(index_error)?;
        residual.push(((value - base[slot] + 32) & 63) - 32);
    }
    Ok((residual, best_shape, base_value))
}

/// native_sf_modes.suffix_plain: fixed-width tail with a 6-bit prefix.
///
/// Returns the (cost, prefix length, tail width, tail offset) quadruple.
pub fn suffix_plain(values: &[i64]) -> (i64, i64, i64, i64) {
    let n = values.len() as i64;
    let mut best = (6 * n, n, 6, 0);
    for width in 0..6i64 {
        let mut prefix = n;
        let mut offset = 0i64;
        let mut tail = n - 1;
        while tail >= 0 {
            let window = &values[tail as usize..];
            let low = window.iter().min().copied().unwrap_or(0);
            let high = window.iter().max().copied().unwrap_or(0);
            if high - low >= 1 << width {
                break;
            }
            prefix = tail;
            offset = low;
            tail -= 1;
        }
        let cost = 6 * prefix + (n - prefix) * width;
        if cost < best.0 {
            best = (cost, prefix, width, offset);
        }
    }
    best
}

/// native_sf_modes.suffix_shape: shape-coded tail with a 4-bit prefix.
pub fn suffix_shape(values: &[i64]) -> (i64, i64, i64, i64) {
    let length = values.len() as i64;
    let mut best = (SF_BAD, 0, 0, 0);
    for prefix in 0..length {
        if values[..prefix as usize]
            .iter()
            .any(|value| !(-7..=8).contains(value))
        {
            break;
        }
        let window = &values[prefix as usize..];
        let low = window.iter().min().copied().unwrap_or(0);
        let high = window.iter().max().copied().unwrap_or(0);
        let width = bit_length(high - low);
        if (-7..=8).contains(&low) && width <= 3 {
            let cost = 4 * prefix + (length - prefix) * width;
            if cost < best.0 {
                best = (cost, prefix, width, low);
            }
        }
    }
    best
}

/// One cost tuple of the left-channel search: cost plus the two heterogeneous
/// trailing fields the writer consumes.
pub type LeftCost = (i64, SfField, SfField);

/// native_sf_modes.select: min(range(4), key=...) keeping the first minimum.
fn select4<T, F: Fn(&T) -> i64>(costs: &[T; 4], key: F) -> usize {
    let mut best = 0usize;
    let mut current = i64::MAX;
    for (index, item) in costs.iter().enumerate() {
        let value = key(item);
        if value < current {
            current = value;
            best = index;
        }
    }
    best
}

/// native_sf_modes.left_modes: the four left-channel cost tuples plus the
/// (base, shape, residual) triple the writer needs to emit the selected body.
///
/// Variant zero is the verbatim slice, variants one and two add the two
/// baked-in offset tables, and the shape candidate rides on the residual.
pub fn left_modes(
    sf: &[i64],
    n: i64,
    groups: usize,
) -> EncoderResult<([LeftCost; 4], (i64, i64, Vec<i64>))> {
    let base = head(sf, n).to_vec();
    let mut variants: [Vec<i64>; 3] = [base.clone(), Vec::new(), Vec::new()];
    for variant in 1..3usize {
        let start = 32 * (i64::try_from(variant).unwrap_or(0) - 1);
        let offsets = span(&SF_MODE_OFFSETS, start, start + n);
        variants[variant] = base
            .iter()
            .zip(offsets.iter())
            .map(|(value, offset)| value + i64::from(*offset))
            .collect();
    }
    let valid = [
        true,
        variants[1].iter().all(|value| *value < 64),
        variants[2].iter().all(|value| *value < 64),
    ];
    let unusable = (SF_BAD, 0, 0, 0);
    let plain: [(i64, i64, i64, i64); 3] = [
        if valid[0] {
            suffix_plain(&variants[0])
        } else {
            unusable
        },
        if valid[1] {
            suffix_plain(&variants[1])
        } else {
            unusable
        },
        if valid[2] {
            suffix_plain(&variants[2])
        } else {
            unusable
        },
    ];
    let (residual, shape, base_value) = shape_residual(sf, n, groups)?;
    let mut ranked: Vec<(i64, i64, (i64, i64, i64))> = Vec::new();
    for variant in 0..3usize {
        if valid[variant] {
            let item = plain[variant];
            ranked.push((
                item.0 + 16,
                i64::try_from(variant).unwrap_or(0),
                (item.1, item.2, item.3),
            ));
        }
    }
    let shaped = suffix_shape(&residual);
    if shaped.0 != SF_BAD {
        ranked.push((shaped.0 + 25, 3, (shaped.1, shaped.2, shaped.3)));
    }
    let one = *first_min(&ranked, |item| item.0).ok_or_else(empty_sequence)?;
    let two = if residual.iter().all(|value| (-7..=7).contains(value)) {
        let (cost, book) = vlc_cost(&residual, false, 15, 14)?;
        (cost, book, 3)
    } else {
        (SF_BAD, 0, 3)
    };
    let mut differential: Vec<(i64, i64, i64)> = Vec::new();
    for variant in 0..3usize {
        if !valid[variant] {
            continue;
        }
        let deltas: Vec<i64> = variants[variant]
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .collect();
        let (cost, book) = vlc_cost(&deltas, true, 63, 10)?;
        differential.push((cost, book, i64::try_from(variant).unwrap_or(0)));
    }
    let rolling: Vec<i64> = residual
        .windows(2)
        .map(|pair| (pair[1] - pair[0]) & 63)
        .collect();
    let leading = *residual.first().ok_or_else(index_error)?;
    if (-8..=7).contains(&leading) && rolling.iter().all(|value| *value <= 7 || *value >= 57) {
        let (cost, book) = vlc_cost(&rolling, false, 15, 20)?;
        differential.push((cost, book, 3));
    } else {
        differential.push((SF_BAD, 0, 3));
    }
    let three = *first_min(&differential, |item| item.0).ok_or_else(empty_sequence)?;
    Ok((
        [
            (6 * n, SfField::Int(0), SfField::Int(0)),
            (
                one.0,
                SfField::Int(one.1),
                SfField::Triple(one.2 .0, one.2 .1, one.2 .2),
            ),
            (two.0, SfField::Int(two.1), SfField::Int(two.2)),
            (three.0, SfField::Int(three.1), SfField::Int(three.2)),
        ],
        (base_value, shape, residual),
    ))
}
/// native_sf_modes.sf_select: joint cost of the cheapest left and right mode.
///
/// Uncompressed geometry spends a flat 6 bits per factor and reports the
/// two-element (0, 6*n) records; n zero reports no records at all.
pub fn sf_select(
    sf: &[&[i64]; 2],
    n: i64,
    groups: usize,
    compressed: bool,
) -> EncoderResult<(i64, Option<[SfRecord; 2]>)> {
    if n == 0 {
        return Ok((0, None));
    }
    if !compressed {
        let record = SfRecord::new(&[SfField::Int(0), SfField::Int(6 * n)]);
        return Ok((4 + 12 * n, Some([record.clone(), record])));
    }
    let (left_costs, _) = left_modes(sf[0], n, groups)?;
    let right_costs = right_modes(sf[0], sf[1], n)?;
    let left_index = select4(&left_costs, |item| item.0);
    let right_index = select4(&right_costs, |item| item.0);
    let cost = 4 + left_costs[left_index].0 + right_costs[right_index].0;
    let left = SfRecord::new(&[
        SfField::Int(i64::try_from(left_index).unwrap_or(0)),
        SfField::Int(left_costs[left_index].0),
        left_costs[left_index].1,
        left_costs[left_index].2,
    ]);
    let right = SfRecord::new(&[
        SfField::Int(i64::try_from(right_index).unwrap_or(0)),
        SfField::Int(right_costs[right_index].0),
        SfField::Int(right_costs[right_index].1),
    ]);
    Ok((cost, Some([left, right])))
}

/// native_sf_modes.sf_commit: the accept-or-rollback gate result.
#[derive(Clone, Debug, PartialEq)]
pub struct SfCommit {
    /// Scale factors that survived the gate.
    pub sf: [Vec<i64>; 2],
    /// Bit cost of the surviving record pair.
    pub cost: i64,
    /// Updated cumulative SF cost field.
    pub base: i64,
    /// Updated bit usage field.
    pub used: i64,
    /// Whether the candidate fit the remaining budget.
    pub accepted: bool,
    /// Records of the surviving candidate.
    pub modes: Option<[SfRecord; 2]>,
    /// Cost of the rejected candidate, kept for the audit trail.
    pub candidate_cost: i64,
    /// Cost of the rollback re-selection; None once accepted.
    pub rollback_cost: Option<i64>,
}

/// native_sf_modes.sf_commit: keep the candidate only when its delta fits the
/// remaining budget, otherwise re-select the previous scale factors.
pub fn sf_commit(
    candidate: &[&[i64]; 2],
    old_sf: &[&[i64]; 2],
    active_units: i64,
    groups: usize,
    remaining: i64,
    old_cost: i64,
    base: i64,
    used: i64,
    compressed: bool,
) -> EncoderResult<SfCommit> {
    let (cost, modes) = sf_select(candidate, active_units, groups, compressed)?;
    if cost - old_cost > remaining {
        let (rollback_cost, rollback) = sf_select(old_sf, active_units, groups, compressed)?;
        return Ok(SfCommit {
            sf: [old_sf[0].to_vec(), old_sf[1].to_vec()],
            cost: old_cost,
            base,
            used,
            accepted: false,
            modes: rollback,
            candidate_cost: cost,
            rollback_cost: Some(rollback_cost),
        });
    }
    Ok(SfCommit {
        sf: [candidate[0].to_vec(), candidate[1].to_vec()],
        cost,
        base: s16(base + cost - old_cost),
        used: s16(used + cost - old_cost),
        accepted: true,
        modes,
        candidate_cost: cost,
        rollback_cost: None,
    })
}
