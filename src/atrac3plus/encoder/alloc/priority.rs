//! Port of `native_budget_priority.py`.
//!
//! Native 0x27a600 priority initialization and the 0x283cb0 descending Shell
//! sort.  The reference scope is finite 32-bit input over mono/stereo up to 32
/// quant units, and it explicitly does not create upstream state.
use crate::atrac3plus::encoder::error::{value_owned, EncoderResult};

/// Quant units the reference validates against.
const UNIT_LIMIT: usize = 32;
/// Quant units below which the neighbour-peak bonus does not apply.
const NEIGHBOUR_SCAN_START: usize = 12;
/// Neighbour window width used by the bonus term.
const NEIGHBOUR_WINDOW: usize = 4;
/// Bonus threshold: only a spread strictly above this contributes.
const NEIGHBOUR_MIN_SPREAD: f64 = 3.0;
/// Shell gap recurrence `gap = gap * 3 + 1`.
const GAP_FACTOR: usize = 3;
/// First Shell gap before the recurrence runs.
const FIRST_GAP: usize = 1;

/// `priorities`: per-unit scheduling priority for one channel.
///
/// `sf` carries the float scores the reference computes in
/// `native_score.initial_score`, and `metrics` the two floor ratios from
/// `native_score_seed.floor_metrics`.  With `direct` set the scores are the
/// priority verbatim, which is the history/CT shortcut; otherwise the band-index
/// taper and the metric truncation combine, and units at or past
/// [`NEIGHBOUR_SCAN_START`] gain half their spread against the previous four.
pub fn priorities(sf: &[f64], metrics: &[f64], direct: bool) -> EncoderResult<Vec<f64>> {
    // if len(sf)!=len(metrics) or len(sf)>32:raise ValueError('QU geometry')
    if sf.len() != metrics.len() || sf.len() > UNIT_LIMIT {
        return Err(value_owned(format!(
            "QU geometry: {} scores, {} metrics",
            sf.len(),
            metrics.len()
        )));
    }
    // if direct:return list(sf)
    if direct {
        return Ok(sf.to_vec());
    }
    // p=[max(0,v-((j+4)//8))+math.trunc(m) for j,(v,m) in enumerate(zip(sf,metrics))]
    let mut p: Vec<f64> = Vec::with_capacity(sf.len());
    for (index, (score, metric)) in sf.iter().zip(metrics).enumerate() {
        if metric.is_nan() {
            return Err(value_owned(
                "cannot convert float NaN to integer".to_string(),
            ));
        }
        let taper = (score - f64::from(((index + 4) / 8) as i32)).max(0.0);
        p.push(taper + metric.trunc());
    }
    // for j in range(12,len(sf)): d=min(sf[j]-v for v in sf[j-4:j]); if d>3:p[j]+=d//2
    for index in NEIGHBOUR_SCAN_START..sf.len() {
        let window = &sf[index - NEIGHBOUR_WINDOW..index];
        let spread = window
            .iter()
            .fold(f64::INFINITY, |best, other| best.min(sf[index] - *other));
        if spread > NEIGHBOUR_MIN_SPREAD {
            // Python `//` on floats is floor division; `spread` is positive here.
            p[index] += (spread / 2.0).floor();
        }
    }
    Ok(p)
}

/// The sorted values plus their original positions.
#[derive(Clone, Debug, PartialEq)]
pub struct PriorityOrder {
    /// Values in descending order.
    pub values: Vec<f64>,
    /// Original index of each entry in [`Self::values`].
    pub indices: Vec<usize>,
}

/// `sort_priority`: descending Shell sort with gaps 1, 4, 13, 40, ...
///
/// The reference compares with a strict `<`, so equal keys keep whatever order
/// the gap sequence left them in; the port keeps the same swap sequence and is
/// therefore not stable in exactly the same way.
pub fn sort_priority(values: &[f64]) -> PriorityOrder {
    let mut v: Vec<f64> = values.to_vec();
    let mut idx: Vec<usize> = (0..v.len()).collect();
    // gap=1; while gap<=len(v):gap=gap*3+1; gap//=3
    let mut gap = FIRST_GAP;
    while gap <= v.len() {
        gap = gap * GAP_FACTOR + 1;
    }
    gap /= GAP_FACTOR;
    // while gap>=1: for i in range(gap,len(v)): ...; gap//=3
    while gap >= 1 {
        for start in gap..v.len() {
            let mut j = start;
            let target = v[start];
            while j >= gap && v[j - gap] < target {
                v.swap(j, j - gap);
                idx.swap(j, j - gap);
                j -= gap;
            }
        }
        gap /= GAP_FACTOR;
    }
    PriorityOrder {
        values: v,
        indices: idx,
    }
}
