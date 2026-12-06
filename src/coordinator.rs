//! Reference +0x170B0..+0x175A1 frequency coordinator.
//!
//! 1:1 port of the frozen reference chain: tables/prelude (+0x170C6),
//! node helpers (+0x175B0/+0x17650/+0x17790/+0x17820), the first-quantizer
//! dispatcher boundary, the initial candidate collector (+0x170B0..+0x1741A),
//! the bounded post-collection exit (+0x17420) and the integer rate feedback
//! (+0x17465..+0x175A1).
//!
//! All workspace indices below keep the reference byte offsets and divide by
//! four explicitly, so every address stays traceable to the disassembly notes.

use crate::quantizer::{quantize_four, update_band_words};
use crate::tables2::{ADJUSTMENTS, BAND_BOUNDARIES, BAND_WIDTHS, SCALE_COEFF_BITS};

pub type Result<T> = std::result::Result<T, String>;

pub const WORK_BYTES: usize = 0xc80;
pub const WORK_WORDS: usize = WORK_BYTES / 4;
pub const NODE_BASE: usize = 0x540;
pub const NODE_BYTES: usize = 24;
pub const NODE_SLOTS: usize = 6;
pub const MAX_NODES: usize = 64;
pub const SCRATCH_SOURCE: usize = 0x110;
pub const SCRATCH_BACKUP: usize = 0x328;
pub const SCRATCH_WORDS: usize = 0x86;
pub const ACTIVE_GROUP_OFFSET: usize = 0x128;
/// Native root-workspace virtual address used for emitted node pointers.
pub const WORK_BASE: u32 = 0x2000_0000;
/// Coefficient DWORDs behind the two native pointer tables (index 3).
pub const TABLE_A: i64 = 1;
pub const TABLE_B: i64 = 3;

const NODE_WORD: usize = NODE_BASE / 4;
const SCALE_WORD: usize = 0x80 / 4;
const FIRST_STOP: u32 = 0x017e_7420;

#[inline]
fn wi(byte: usize) -> usize {
    byte / 4
}

#[inline]
fn s32(x: i64) -> i64 {
    i64::from((x as u32) as i32)
}

#[inline]
fn iadd(xs: &[i64]) -> i64 {
    s32(xs.iter().sum::<i64>())
}

#[inline]
fn imul(x: i64, y: i64) -> i64 {
    s32(x * y)
}

/// Exact +0x170B0 prologue writes (+0x170C6..+0x170E0).
pub fn coordinator_prelude(work: &mut [u32]) -> Result<()> {
    let end = (SCRATCH_SOURCE + SCRATCH_WORDS * 4) / 4;
    if work.len() < end {
        return Err(format!(
            "insufficient coordinator work space: {}",
            work.len()
        ));
    }
    for slot in &mut work[SCRATCH_SOURCE / 4..end] {
        *slot = 0;
    }
    work[0x120 / 4] = 3;
    work[0x124 / 4] = 3;
    Ok(())
}

/// +0x17790: advance a five-DWORD candidate window, mutating it in place.
///
/// -1 crosses `BAND_BOUNDARIES[band+1]`, 0 would pass position 1020; both
/// failure exits leave all five DWORDs untouched.  Success returns 1..=4 and,
/// for step 4, promotes the previous position exactly like the original MOV.
pub fn candidate_window_step(node: &mut [u32], band: usize) -> Result<i64> {
    if node.len() < 5 {
        return Err("node must be a five-DWORD candidate window".to_string());
    }
    if band >= 32 {
        return Err(format!("band out of range: {band}"));
    }
    let mut step: i64 = 4;
    for i in 1..4usize {
        if node[i] != 0 {
            step = i as i64;
            break;
        }
    }
    let new_pos = node[4].wrapping_add(step as u32);
    let signed_pos = new_pos as i32;
    if signed_pos >= BAND_BOUNDARIES[band + 1] {
        return Ok(-1);
    }
    if signed_pos > 1020 {
        return Ok(0);
    }
    let old = [node[0], node[1], node[2], node[3], node[4]];
    let remaining = (4 - step) as usize;
    if remaining != 0 {
        for (dst, src) in (0..remaining).zip(step as usize..4) {
            node[dst] = old[src];
        }
    } else {
        node[0] = old[4];
    }
    if remaining < 4 {
        let start = if remaining > 1 { remaining } else { 1 };
        for slot in &mut node[start..4] {
            *slot = 0;
        }
    }
    node[4] = new_pos;
    Ok(step)
}

/// +0x175B0: consume candidate columns backward, shift slots and count the
/// rounds needed until a terminating column appears.
pub fn compact_candidate_columns(work: &mut [u32], count: usize) -> Result<i64> {
    if work.len() < WORK_WORDS {
        return Err("need 0xC80 work bytes".to_string());
    }
    if !(1..=MAX_NODES).contains(&count) {
        return Err("need 1..64 candidate nodes for compact".to_string());
    }
    let mut limit = i64::from(work[wi(0x124)]);
    if !(1..=3).contains(&limit) {
        return Err("expected original 1..3 candidate column index".to_string());
    }
    loop {
        let mut any_termination = false;
        let mut j = count;
        while j > 0 {
            j -= 1;
            let p = wi(NODE_BASE + NODE_BYTES * j);
            if work[p + limit as usize] != 0 {
                work[p + 4] = work[p + 4].wrapping_add(1);
                for k in 0..limit as usize {
                    work[p + k] = work[p + k + 1];
                }
            }
            if work[p + limit as usize - 1] != 0 && (work[p] != 0 || (work[p + 4] & 0x3f) == 0x3f) {
                any_termination = true;
            }
        }
        limit -= 1;
        work[wi(0x124)] = limit as u32;
        if any_termination {
            return Ok(3 - limit);
        }
        if limit == 0 {
            return Err("native compact would read an invalid candidate column".to_string());
        }
    }
}

/// Outcome of the +0x17650 scratch clone / node expansion helper.
#[derive(Debug, Clone)]
pub struct CandidateExpansion {
    pub count: usize,
    pub added: usize,
    pub success: bool,
    pub reason: String,
}

fn expansion(count: usize, added: usize, success: bool, reason: &str) -> CandidateExpansion {
    CandidateExpansion {
        count,
        added,
        success,
        reason: reason.to_string(),
    }
}

/// +0x17650: scratch clone, evaluate node +2 advancement, append nodes.
pub fn duplicate_active_candidates(
    work: &mut [u32],
    count: usize,
    address_base: u32,
) -> Result<CandidateExpansion> {
    if work.len() < WORK_WORDS {
        return Err("expected one-dimensional uint32 workspace".to_string());
    }
    if count > MAX_NODES {
        return Err("candidate count must be 0..64".to_string());
    }
    let src = wi(SCRATCH_SOURCE);
    let dst = wi(SCRATCH_BACKUP);
    for k in 0..SCRATCH_WORDS {
        let v = work[src + k];
        work[dst + k] = v;
    }
    let mut added = 0usize;
    for j in 0..count {
        let p = wi(NODE_BASE + NODE_BYTES * j);
        if work[p + 3] == 0 {
            continue;
        }
        let pos = work[p + 4].wrapping_add(2);
        let mask_index = dst + (pos >> 8) as usize;
        if mask_index >= work.len() || work[mask_index] == 0 {
            return Ok(expansion(0, added, false, "inactive_256_coefficient_group"));
        }
        let group = (pos >> 6) as usize;
        let tier_idx = wi(0x340 + 32 * group);
        if tier_idx >= work.len() || work[tier_idx] >= 7 {
            return Ok(expansion(0, added, false, "tier_limit_7"));
        }
        if count + added == MAX_NODES {
            return Ok(expansion(0, added, false, "candidate_limit_64"));
        }
        if pos > 1021 {
            return Ok(expansion(0, added, false, "position_limit_1021"));
        }
        work[tier_idx] += 1;
        added += 1;
    }
    let mut new_count = count;
    for j in 0..count {
        let p = wi(NODE_BASE + NODE_BYTES * j);
        if work[p + 3] == 0 {
            continue;
        }
        let q = wi(NODE_BASE + NODE_BYTES * new_count);
        let (o2, o3, o4, o5) = (work[p + 2], work[p + 3], work[p + 4], work[p + 5]);
        let new_position = o4.wrapping_add(2);
        work[q] = o2;
        work[q + 1] = o3;
        work[q + 2] = 0;
        work[q + 3] = 0;
        work[q + 4] = new_position;
        work[q + 5] = o5;
        work[p + 2] = 0;
        work[p + 3] = 0;
        let group = (new_position >> 6) as usize;
        let count_idx = wi(ACTIVE_GROUP_OFFSET + 32 * group);
        let group_num = work[count_idx] as usize;
        if group_num >= 7 {
            return Err("original bucket queue capacity exceeded".to_string());
        }
        let address = u64::from(address_base) + NODE_BASE as u64 + (NODE_BYTES * new_count) as u64;
        if address > 0xffff_ffff {
            return Err("32-bit candidate pointer overflow".to_string());
        }
        work[count_idx + 1 + group_num] = address as u32;
        work[count_idx] = (group_num + 1) as u32;
        new_count += 1;
    }
    Ok(expansion(new_count, added, true, "ok"))
}

/// +0x17820..+0x17876 magnitude-bit threshold scan over the unit spectrum.
pub fn scan_coordinator_candidates(
    spectrum: &[u32],
    scale_index: usize,
    start: usize,
    stop: usize,
    capacity: usize,
) -> Result<(i64, Vec<usize>)> {
    if spectrum.len() != 1024 {
        return Err("expected a 1024-element spectrum".to_string());
    }
    if scale_index >= 64 {
        return Err("scale index out of original table range".to_string());
    }
    if start > stop || stop > 1024 {
        return Err("invalid scan window".to_string());
    }
    if capacity > 1024 {
        return Err("invalid candidate count capacity".to_string());
    }
    let threshold = SCALE_COEFF_BITS[scale_index].wrapping_mul(2);
    let mut output: Vec<usize> = Vec::new();
    let mut i = start;
    while i < stop {
        let bits = spectrum[i].wrapping_mul(2);
        if bits >= threshold {
            if output.len() == capacity {
                return Ok((-1, output));
            }
            output.push(i);
            i += 4;
        } else {
            i += 1;
        }
    }
    Ok((output.len() as i64, output))
}

/// One recorded invocation of the +0x17820 candidate scanner.
#[derive(Debug, Clone)]
pub struct NativeScanCall {
    pub band: usize,
    pub scale_index: i32,
    pub start: usize,
    pub stop: usize,
    pub capacity: usize,
    pub scan_return: i64,
    pub candidates: Vec<usize>,
    pub adjustment: i32,
    pub group_class: usize,
    pub source_gate: bool,
}

/// Boundary reached by the +0x170B0 dispatcher before its first quantizer call.
#[derive(Debug, Clone)]
pub struct FirstQuantizerBoundary {
    pub outcome: String,
    pub first_band: Option<usize>,
    pub first_position: Option<usize>,
    pub work: Vec<u32>,
    pub scans: Vec<NativeScanCall>,
    pub reason: String,
}

#[allow(clippy::too_many_arguments)]
fn first_boundary(
    outcome: &str,
    first_band: Option<usize>,
    first_position: Option<usize>,
    work: Vec<u32>,
    scans: Vec<NativeScanCall>,
    reason: &str,
) -> FirstQuantizerBoundary {
    FirstQuantizerBoundary {
        outcome: outcome.to_string(),
        first_band,
        first_position,
        work,
        scans,
        reason: reason.to_string(),
    }
}

/// +0x170E5..+0x17200: walk the active bands until the first band whose
/// candidate scan is positive, recording every scanner invocation.
pub fn until_first_quantizer(
    budget: u32,
    root_work: &[u32],
    source_words: &[u32],
    unit_spectrum: &[u32],
) -> Result<FirstQuantizerBoundary> {
    if root_work.len() != WORK_WORDS {
        return Err(format!("expected {WORK_WORDS} root workspace words"));
    }
    if source_words.len() != 32 {
        return Err("expected 32 source band score words".to_string());
    }
    if unit_spectrum.len() != 1024 {
        return Err("expected a 1024-word unit spectrum".to_string());
    }
    let mut work = root_work.to_vec();
    coordinator_prelude(&mut work)?;
    let active_bands = work[wi(0x100)] as usize;
    if active_bands > 32 {
        return Err(format!("active band count out of range: {active_bands}"));
    }
    let first_band = if budget < 0x44c { 8 } else { 0 };
    let mut scans: Vec<NativeScanCall> = Vec::new();
    for band in first_band..active_bands {
        let width = BAND_WIDTHS[band] as usize;
        let start = BAND_BOUNDARIES[band] as usize;
        let stop = BAND_BOUNDARIES[band + 1] as usize;
        if budget < 0x258 + 8 {
            return Ok(first_boundary(
                "budget_stop",
                None,
                None,
                work,
                scans,
                "native candidate-reserve budget guard",
            ));
        }
        if work[band] == 0 {
            continue;
        }
        let mut activity = work[band];
        let source_gate = (source_words[band] as i32) >= 0x500;
        if !source_gate {
            activity = 0;
        }
        let mut group_class = start >> 8;
        if width == 0x20 {
            group_class = 1;
        }
        let adjust_index = group_class * 8 + activity as usize;
        if adjust_index >= 32 {
            return Err(format!("adjustment index out of range: {adjust_index}"));
        }
        let adjustment = ADJUSTMENTS[adjust_index];
        let initial = work[SCALE_WORD + band] as i32;
        let scale_index = (initial - adjustment).max(0);
        if scale_index >= 64 {
            return Err(format!("scale index out of range: {scale_index}"));
        }
        let capacity = (width + 8) >> 4;
        let (scan_return, candidates) = scan_coordinator_candidates(
            unit_spectrum,
            scale_index as usize,
            start,
            stop,
            capacity,
        )?;
        scans.push(NativeScanCall {
            band,
            scale_index,
            start,
            stop,
            capacity,
            scan_return,
            candidates: candidates.clone(),
            adjustment,
            group_class,
            source_gate,
        });
        if scan_return <= 0 {
            continue;
        }
        let pos = candidates[0].min(1020);
        let offset = SCALE_WORD + band;
        if (work[offset] as i32) >= 0 {
            work[offset] = (-(work[offset] as i32)) as u32;
            work[band] = 0;
        }
        let bucket = wi(ACTIVE_GROUP_OFFSET + 32 * (pos >> 6));
        if (work[bucket] as i32) >= 7 {
            return Ok(first_boundary(
                "bucket_full",
                Some(band),
                Some(pos),
                work,
                scans,
                "native group bucket >= 7; scanner advances without quantizer",
            ));
        }
        work[wi(NODE_BASE + 0x10)] = pos as u32;
        return Ok(first_boundary(
            "quantizer_call",
            Some(band),
            Some(candidates[0].min(1020)),
            work,
            scans,
            "native +0x16D40 first call boundary",
        ));
    }
    Ok(first_boundary(
        "no_candidate",
        None,
        None,
        work,
        scans,
        "no positive candidate scan in active bands",
    ))
}

/// +0x17288..+0x172B7: retract a candidate group while the trailing magnitude
/// does not exceed the preceding one, shrinking the covered coefficient count.
fn f32_abs_retract(spectrum: &[u32], position: usize, previous_position: usize) -> (usize, i64) {
    let mut pos = position;
    let mut covered: i64 = 4;
    if previous_position + 4 != pos {
        return (pos, 4);
    }
    for _ in 0..3 {
        if pos == 0 || pos + 3 > 1023 {
            break;
        }
        let high = f32::from_bits(spectrum[pos + 3]);
        let low = f32::from_bits(spectrum[pos - 1]);
        if high.is_nan() || low.is_nan() || high.abs() <= low.abs() {
            pos -= 1;
            covered -= 1;
        } else {
            break;
        }
    }
    (pos, covered)
}

/// One quantization decision recorded by the +0x17205..+0x1741A collector.
#[derive(Debug, Clone)]
pub struct CollectedEvent {
    pub band: usize,
    pub candidate_pos: usize,
    pub effective_pos: usize,
    pub action: String,
    pub node_index: Option<usize>,
    pub bit_cost: i64,
    pub scale: Option<i64>,
    pub window_step: Option<i64>,
    pub covered: i64,
}

/// Result of the initial candidate collection (+0x170B0..+0x1741A).
#[derive(Debug, Clone)]
pub struct CandidateCollection {
    pub outcome: String,
    pub stop_address: u32,
    pub reason: String,
    pub work: Vec<u32>,
    pub spectrum: Vec<u32>,
    pub node_count: usize,
    pub quant_cost: i64,
    pub framing_overhead: i64,
    pub zero_tail_count: usize,
    pub scans: Vec<NativeScanCall>,
    pub events: Vec<CollectedEvent>,
}

fn event(
    band: usize,
    candidate_pos: usize,
    effective_pos: usize,
    action: &str,
    node_index: Option<usize>,
    bit_cost: i64,
    scale: Option<i64>,
    window_step: Option<i64>,
    covered: i64,
) -> CollectedEvent {
    CollectedEvent {
        band,
        candidate_pos,
        effective_pos,
        action: action.to_string(),
        node_index,
        bit_cost,
        scale,
        window_step,
        covered,
    }
}

/// +0x170B0..+0x1741A: collect candidate tone nodes for one sound unit.
pub fn collect_initial_candidates(
    budget: u32,
    root_work: &[u32],
    source_words: &[u32],
    unit_spectrum: &[u32],
    address_base: u32,
) -> Result<CandidateCollection> {
    if address_base > 0xffff_ffff - WORK_BYTES as u32 {
        return Err("workspace pointer base would overflow 32 bits".to_string());
    }
    let mut first = until_first_quantizer(budget, root_work, source_words, unit_spectrum)?;
    let mut spectrum = unit_spectrum.to_vec();
    let mut work = std::mem::take(&mut first.work);
    if source_words.len() != 32 {
        return Err("expected 32 source band score words".to_string());
    }
    let mut scans = std::mem::take(&mut first.scans);
    let mut events: Vec<CollectedEvent> = Vec::new();
    let mut node_count: usize = 0;
    let mut quant_cost: i64 = 0;
    let mut framing_overhead: i64 = 8;
    let mut zero_tail_count: usize = 0;

    if first.outcome != "quantizer_call" {
        let reason = match first.outcome.as_str() {
            "budget_stop" => "budget_reserve".to_string(),
            "no_candidate" => "no_candidates".to_string(),
            other => format!("first_boundary_{other}"),
        };
        return Ok(CandidateCollection {
            outcome: "empty_or_pending".to_string(),
            stop_address: FIRST_STOP,
            reason,
            work,
            spectrum,
            node_count,
            quant_cost,
            framing_overhead,
            zero_tail_count,
            scans,
            events,
        });
    }

    let current_band = first
        .first_band
        .ok_or_else(|| "missing first band".to_string())?;
    let active_bands = work[wi(0x100)] as usize;
    let mut stop_reason = "all_bands_visited".to_string();
    let stop_address = FIRST_STOP;
    let mut band = current_band;
    'bands: while band < active_bands {
        let width = BAND_WIDTHS[band] as usize;
        let start = BAND_BOUNDARIES[band] as usize;
        let end = BAND_BOUNDARIES[band + 1] as usize;
        if node_count > MAX_NODES - (width >> 4) {
            stop_reason = "candidate_limit_band_width".to_string();
            break;
        }
        if (node_count * NODE_BYTES) as i64 + framing_overhead > i64::from(budget) - 600 {
            stop_reason = "budget_reserve".to_string();
            break;
        }
        let candidate_positions: Vec<usize> = if band == current_band {
            scans.last().expect("first scan").candidates.clone()
        } else {
            if work[band] == 0 {
                band += 1;
                continue;
            }
            let mut activity = work[band];
            let mut group_class = start >> 8;
            if width == 32 {
                group_class = 1;
            }
            let source_gate = (source_words[band] as i32) >= 0x500;
            if !source_gate {
                activity = 0;
            }
            let adjustment_index = group_class * 8 + activity as usize;
            if adjustment_index >= 32 {
                return Err(format!("adjustment index out of range: {adjustment_index}"));
            }
            let level = ((work[SCALE_WORD + band] as i32) - ADJUSTMENTS[adjustment_index]).max(0);
            if level >= 64 {
                return Err(format!("scale index out of range: {level}"));
            }
            let mut scan_start = start;
            if node_count != 0 {
                let last_pos = work[NODE_WORD + (node_count - 1) * 6 + 4] as usize;
                if last_pos + 4 > start {
                    let old_level = work[SCALE_WORD + band] as i32;
                    work[SCALE_WORD + band] = (-old_level) as u32;
                    work[band] = (last_pos + 4 - start) as u32;
                    work[band - 1] =
                        (i64::from(work[band - 1]) + last_pos as i64 - start as i64) as u32;
                    scan_start = last_pos + 4;
                }
            }
            let capacity = (width + 8) >> 4;
            let (scan_return, positions) =
                scan_coordinator_candidates(&spectrum, level as usize, scan_start, end, capacity)?;
            scans.push(NativeScanCall {
                band,
                scale_index: level,
                start: scan_start,
                stop: end,
                capacity,
                scan_return,
                candidates: positions.clone(),
                adjustment: ADJUSTMENTS[adjustment_index],
                group_class,
                source_gate,
            });
            if scan_return <= 0 {
                band += 1;
                continue;
            }
            let offset = SCALE_WORD + band;
            if (work[offset] as i32) >= 0 {
                work[offset] = (-(work[offset] as i32)) as u32;
                work[band] = 0;
            }
            positions
        };

        for requested in candidate_positions {
            let mut pos = requested.min(1020);
            let mut covered: i64 = 4;
            if node_count != 0 {
                let previous = work[NODE_WORD + 6 * (node_count - 1) + 4] as usize;
                let (retracted, shrink) = f32_abs_retract(&spectrum, pos, previous);
                pos = retracted;
                covered = shrink;
            }
            let bucket_index = wi(ACTIVE_GROUP_OFFSET + 32 * (pos >> 6));
            if (work[bucket_index] as i32) >= 7 {
                events.push(event(
                    band,
                    requested,
                    pos,
                    "bucket_capacity_skip",
                    None,
                    0,
                    None,
                    None,
                    0,
                ));
                continue;
            }
            if node_count >= MAX_NODES {
                stop_reason = "64_nodes_capacity".to_string();
                break;
            }
            let slot = NODE_WORD + 6 * node_count;
            let nodes_before = node_count;
            node_count += 1;
            let group = [
                f32::from_bits(spectrum[pos]),
                f32::from_bits(spectrum[pos + 1]),
                f32::from_bits(spectrum[pos + 2]),
                f32::from_bits(spectrum[pos + 3]),
            ];
            let quantized = quantize_four(3, &group)?;
            let symbols = quantized.symbols;
            work[slot..slot + 4].copy_from_slice(&symbols);
            work[slot + 4] = pos as u32;
            work[slot + 5] = quantized.level as u32;
            for offset in 0..4usize {
                spectrum[pos + offset] = quantized.residual[offset].to_bits();
            }
            let mut window_step: Option<i64> = None;
            if symbols[0] == 0 {
                let mut node5 = [
                    work[slot],
                    work[slot + 1],
                    work[slot + 2],
                    work[slot + 3],
                    work[slot + 4],
                ];
                let step = candidate_window_step(&mut node5, band)?;
                if step < 0 {
                    let coeff: Vec<i32> = symbols.iter().map(|value| *value as i32).collect();
                    let prior = [
                        spectrum[pos],
                        spectrum[pos + 1],
                        spectrum[pos + 2],
                        spectrum[pos + 3],
                    ];
                    let restored = update_band_words(3, quantized.level, &coeff, &prior)?;
                    spectrum[pos..pos + 4].copy_from_slice(&restored);
                    node_count -= 1;
                    events.push(event(
                        band,
                        requested,
                        pos,
                        "window_reject_restore",
                        None,
                        i64::from(quantized.bits),
                        Some(i64::from(quantized.level)),
                        Some(step),
                        0,
                    ));
                    break;
                }
                work[slot..slot + 5].copy_from_slice(&node5);
                window_step = Some(step);
            }
            quant_cost += i64::from(quantized.bits);
            work[band] = (i64::from(work[band]) + covered) as u32;
            let actual_pos = work[slot + 4] as usize;
            let group = actual_pos >> 6;
            let marker = wi(SCRATCH_SOURCE + 4 * (group >> 2));
            if work[marker] == 0 {
                work[marker] = 1;
                framing_overhead += 12;
            }
            let bucket_index = wi(ACTIVE_GROUP_OFFSET + 32 * group);
            let used = work[bucket_index] as usize;
            if used >= 7 {
                return Err("shifted candidate entered a full bucket".to_string());
            }
            let pointer =
                u64::from(address_base) + NODE_BASE as u64 + (NODE_BYTES * nodes_before) as u64;
            if pointer > 0xffff_ffff {
                return Err("32-bit candidate pointer overflow".to_string());
            }
            work[bucket_index + 1 + used] = pointer as u32;
            work[bucket_index] = (used + 1) as u32;
            if work[slot + 3] == 0 {
                zero_tail_count += 1;
            }
            let action = if window_step.is_none() {
                "kept"
            } else {
                "window_shift_kept"
            };
            events.push(event(
                band,
                requested,
                actual_pos,
                action,
                Some(nodes_before),
                i64::from(quantized.bits),
                Some(i64::from(quantized.level)),
                window_step,
                covered,
            ));
        }
        if stop_reason == "64_nodes_capacity" {
            break 'bands;
        }
        band += 1;
    }

    let outcome = if node_count != 0 {
        "candidate_collection_complete"
    } else {
        "empty_or_pending"
    };
    Ok(CandidateCollection {
        outcome: outcome.to_string(),
        stop_address,
        reason: stop_reason,
        work,
        spectrum,
        node_count,
        quant_cost,
        framing_overhead,
        zero_tail_count,
        scans,
        events,
    })
}

/// Bounded post-collection exit (+0x17420..+0x17465).
#[derive(Debug, Clone)]
pub struct CoordinatorTail {
    pub outcome: String,
    pub stop_address: u32,
    pub return_code: Option<i64>,
    pub reason: String,
    pub work: Vec<u32>,
    pub spectrum: Vec<u32>,
    pub spectrum_recovery_executed: bool,
}

#[allow(clippy::too_many_arguments)]
fn tail(
    outcome: &str,
    stop_address: u32,
    return_code: Option<i64>,
    reason: &str,
    work: Vec<u32>,
    spectrum: Vec<u32>,
    spectrum_recovery_executed: bool,
) -> CoordinatorTail {
    CoordinatorTail {
        outcome: outcome.to_string(),
        stop_address,
        return_code,
        reason: reason.to_string(),
        work,
        spectrum,
        spectrum_recovery_executed,
    }
}

/// +0x17420..+0x17465: single-node rollback and the zero-node early return.
pub fn process_post_collection(
    budget: u32,
    collected: &CandidateCollection,
) -> Result<CoordinatorTail> {
    let work = collected.work.clone();
    let mut spectrum = collected.spectrum.clone();
    if work.len() != WORK_WORDS {
        return Err(format!("expected {WORK_WORDS} workspace words"));
    }
    if spectrum.len() != 1024 {
        return Err("expected a 1024-word unit spectrum".to_string());
    }
    let node_count = collected.node_count;
    if node_count > MAX_NODES {
        return Err("candidate node count exceeds 64".to_string());
    }
    if node_count == 0 {
        return Ok(tail(
            "returned_zero",
            0x017e_7424,
            Some(0),
            "no candidate nodes",
            work,
            spectrum,
            false,
        ));
    }
    if node_count == 1 {
        let base = wi(NODE_BASE);
        let node: [u32; 6] = [
            work[base],
            work[base + 1],
            work[base + 2],
            work[base + 3],
            work[base + 4],
            work[base + 5],
        ];
        let position = node[4];
        let scale = node[5];
        if (position as i32) < 0x80 || i64::from(budget) < 0x44c {
            if position > 1020 || scale > 63 {
                return Err("single candidate node is out of range".to_string());
            }
            let coeff: Vec<i32> = node[..4].iter().map(|value| *value as i32).collect();
            let prior = [
                spectrum[position as usize],
                spectrum[position as usize + 1],
                spectrum[position as usize + 2],
                spectrum[position as usize + 3],
            ];
            let restored = update_band_words(3, scale as i32, &coeff, &prior)?;
            spectrum[position as usize..position as usize + 4].copy_from_slice(&restored);
            return Ok(tail(
                "returned_zero_after_recovery",
                0x017e_745b,
                Some(0),
                "single candidate rollback at +0x17447",
                work,
                spectrum,
                true,
            ));
        }
    }
    Ok(tail(
        "pending_scheduler",
        0x017e_7465,
        None,
        "native +0x17465..+0x175a1 feedback and queue scheduling not yet reconstructed",
        work,
        spectrum,
        false,
    ))
}

/// Integer rate feedback result (+0x17465..+0x175A1).
#[derive(Debug, Clone)]
pub struct RateFeedback {
    pub outcome: String,
    pub stop_address: u32,
    pub return_code: i64,
    pub reason: String,
    pub work: Vec<u32>,
    pub spectrum: Vec<u32>,
    pub node_count: usize,
    pub quant_cost: i64,
    pub framed_cost: i64,
    pub zero_tail_or_new_count: i64,
    pub compact_rounds: i64,
    pub duplication_attempted: bool,
    pub duplicated_nodes: i64,
    pub duplication_reason: String,
    pub choice_flag: i64,
}

/// +0x17465..+0x175A1: candidate duplication, column compaction and the
/// two-table integer cost comparison that produces the unit return code.
pub fn finish_coordinator(
    budget: u32,
    collected: &CandidateCollection,
    address_base: u32,
    corrected_stack_offset: bool,
) -> Result<RateFeedback> {
    if address_base > 0xffff_ffff - WORK_BYTES as u32 {
        return Err("workspace pointer base would overflow 32 bits".to_string());
    }
    let node_count = collected.node_count;
    let zero_tail = collected.zero_tail_count;
    if zero_tail > node_count || node_count > MAX_NODES {
        return Err("invalid candidate/zero-tail node counts".to_string());
    }
    let original = process_post_collection(budget, collected)?;
    if let Some(return_code) = original.return_code {
        return Ok(RateFeedback {
            outcome: original.outcome.clone(),
            stop_address: original.stop_address,
            return_code,
            reason: original.reason.clone(),
            work: original.work.clone(),
            spectrum: original.spectrum.clone(),
            node_count,
            quant_cost: collected.quant_cost,
            framed_cost: collected.framing_overhead,
            zero_tail_or_new_count: zero_tail as i64,
            compact_rounds: 0,
            duplication_attempted: false,
            duplicated_nodes: 0,
            duplication_reason: "not_called".to_string(),
            choice_flag: 0,
        });
    }
    let mut work = original.work.clone();
    let spectrum = original.spectrum.clone();
    if work[wi(0x120)] != 3 {
        return Err("Only actual initialized table-index 3 is recovered".to_string());
    }
    if work.len() != WORK_WORDS {
        return Err(format!("expected {WORK_WORDS} workspace words"));
    }

    let table_a = TABLE_A;
    let table_b = TABLE_B;
    let mut quant = s32(collected.quant_cost);
    let framed = iadd(&[
        s32(collected.framing_overhead),
        s32(i64::from(work[wi(0x104)])),
    ]);
    work[wi(0x10c)] = 1;
    let mut node_bytes = imul(24, node_count as i64);
    let mut stack_18 = zero_tail as i64;
    let mut compact_rounds: i64 = 0;
    let mut duplication_attempted = false;
    let mut duplication_reason = "not_called".to_string();
    let mut duplicated_nodes: i64 = 0;
    let mut current_nodes = node_count;

    let do_compact;
    if zero_tail != node_count {
        let live = iadd(&[node_count as i64, -(zero_tail as i64)]);
        let ebp = iadd(&[imul(node_count as i64, 2), -imul(zero_tail as i64, 3)]);
        let overhead_add = imul(live, 12);
        let edi = iadd(&[imul(table_a, ebp), overhead_add, quant]);
        let ebp2 = iadd(&[imul(table_b, ebp), overhead_add, node_bytes]);
        if quant.min(node_bytes) > edi.min(ebp2) {
            duplication_attempted = true;
            let expansion = duplicate_active_candidates(&mut work, node_count, address_base)?;
            stack_18 = expansion.count as i64;
            duplication_reason = expansion.reason.clone();
            duplicated_nodes = expansion.added as i64;
            if expansion.success && expansion.count > 0 {
                current_nodes = expansion.count;
                quant = iadd(&[edi, imul(table_a, current_nodes as i64)]);
                node_bytes = iadd(&[ebp2, imul(table_b, current_nodes as i64)]);
                do_compact = true;
            } else {
                do_compact = false;
            }
        } else {
            do_compact = false;
        }
    } else {
        do_compact = true;
    }

    if do_compact {
        compact_rounds = compact_candidate_columns(&mut work, current_nodes)?;
        let reduction = imul(compact_rounds, current_nodes as i64);
        quant = iadd(&[
            if corrected_stack_offset {
                quant
            } else {
                stack_18
            },
            -imul(table_a, reduction),
        ]);
        node_bytes = iadd(&[node_bytes, -imul(table_b, reduction)]);
    }

    let choice = i64::from(quant > node_bytes);
    work[wi(0x108)] = choice as u32;
    let final_quant = quant.min(node_bytes);
    Ok(RateFeedback {
        outcome: "returned_rate_feedback".to_string(),
        stop_address: 0x017e_75a1,
        return_code: iadd(&[framed, final_quant]),
        reason: "original +0x17465..+0x175A1 integer feedback".to_string(),
        work,
        spectrum,
        node_count: current_nodes,
        quant_cost: final_quant,
        framed_cost: framed,
        zero_tail_or_new_count: stack_18,
        compact_rounds,
        duplication_attempted,
        duplicated_nodes,
        duplication_reason,
        choice_flag: choice,
    })
}

/// Full coordinator execution for one sound unit.
#[derive(Debug, Clone)]
pub struct CoordinatorExecution {
    pub collected: CandidateCollection,
    pub finished: RateFeedback,
    pub root: Vec<u32>,
    pub spectrum: Vec<u32>,
    pub return_code: i64,
}

/// Drive the coordinator from the Stage09 root workspace to +0x175A1.
#[allow(clippy::too_many_arguments)]
pub fn run_coordinator(
    budget: u32,
    root_work: &[u32],
    source_words: &[u32],
    unit_spectrum: &[u32],
    address_base: u32,
    recovered_1754d: bool,
) -> Result<CoordinatorExecution> {
    let collected =
        collect_initial_candidates(budget, root_work, source_words, unit_spectrum, address_base)?;
    let finished = finish_coordinator(budget, &collected, address_base, recovered_1754d)?;
    let root = finished.work.clone();
    let spectrum = finished.spectrum.clone();
    let return_code = finished.return_code;
    Ok(CoordinatorExecution {
        collected,
        finished,
        root,
        spectrum,
        return_code,
    })
}
