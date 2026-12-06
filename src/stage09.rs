//! Recovered native +0x15EC5 -> +0x15FA0 -> +0x170B0 bridge.
//!
//! Every constant, shift and mask mirrors the reference Python bridge; the
//! module deliberately keeps the reference's signed/unsigned distinctions so
//! the produced bitstream is identical.

use crate::bytes::{as_u32, le_u32};
use crate::coordinator::{run_coordinator, CoordinatorExecution, WORK_BYTES};
use crate::tables2::BAND_BOUNDARIES;

pub type Result<T> = std::result::Result<T, String>;

fn fail<T>(message: &str) -> Result<T> {
    Err(message.to_string())
}

/// Native root slice consumed by the +0x15D90 prelude.
pub const ROOT_USED: usize = 0x6780;
/// Caller stack frame owned by +0x15D90.
pub const CALLER_STACK_BYTES: usize = 0x540;
/// Callee frame words used by the allocator entry.
pub const CALLEE_STACK_WORDS: usize = 0x530 / 4;
/// Spectral unit base and stride inside the root workspace.
pub const UNIT_BASE: usize = 0xC80;
pub const UNIT_STRIDE: usize = 0x2D70;
/// Allocator work prefix.
pub const MAIN_WORK_WORDS: usize = 0x180 / 4;

fn unit_offset(channel: usize) -> usize {
    UNIT_BASE + UNIT_STRIDE * channel
}

/// Which native stage a [`Snapshot`] is destined for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotStage {
    /// Normal scalar allocator entry +0x017E5FD8.
    Main5Fd8,
    /// Tonal candidate bypass entry +0x017E6A10.
    Bypass16A10,
    /// Legacy continuation entry +0x017E61D7.
    Continue61D7,
}

/// Native-shaped stage-12 allocator entry.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub stage: SnapshotStage,
    pub work: Vec<u32>,
    pub stack: Vec<u32>,
    pub spectrum: Vec<u32>,
    pub mode: i64,
    pub history: i64,
    pub flags: Vec<u32>,
    pub marks: Vec<u32>,
    pub priority_boost: bool,
    pub native_unit_budget: Option<u32>,
}

/// Routing decided by +0x15EDD..+0x15F2B.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage09Path {
    Normal,
    Bypass,
}

/// Stage a [`Stage0911Result`] continues into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NextStage {
    Stage15Fd8,
    Stage16A10,
}

/// Recovered per-band budget plus the exact coordinator seed.
#[derive(Clone, Debug)]
pub struct Stage09Decision {
    pub active_bands: u32,
    pub budget: i64,
    pub overhead: i64,
    pub groups: usize,
    pub sub_counts: Vec<u32>,
    pub cumulative: u32,
    pub tier: i64,
    pub remaining: i64,
    pub path: Stage09Path,
    pub root: Vec<u32>,
    pub source_words: Option<Vec<u32>>,
    pub unit_spectrum: Option<Vec<u32>>,
}

/// Stage09 together with the coordinator outcome, when the normal path ran.
#[derive(Clone, Debug)]
pub struct Stage0911Result {
    pub decision: Stage09Decision,
    pub coordinator: Option<CoordinatorExecution>,
    pub remaining_for_allocator: Option<i64>,
    pub next_stage: NextStage,
}

/// Recover stage09's native per-band budget and exact coordinator seed.
pub fn recover_stage09(
    root: &[u8],
    caller_stack: &[u8],
    budget: u32,
    channel: usize,
) -> Result<Stage09Decision> {
    if root.len() != ROOT_USED || caller_stack.len() != CALLER_STACK_BYTES {
        return fail("expected original +15EC5 root=0x6780 stack=0x540");
    }
    if channel > 1 {
        return fail("invalid channel / unsigned budget");
    }
    let active = le_u32(caller_stack, 0x1c);
    if !(1..=32).contains(&active) {
        return fail("invalid original active bands");
    }
    let unit = unit_offset(channel);
    let groups = ((BAND_BOUNDARIES[active as usize] as u64 + 255) / 256) as usize;
    let mut sub_counts = Vec::with_capacity(groups);
    let mut sub_sum: u64 = 0;
    for group in 0..groups {
        let value = le_u32(root, unit + 0x2af0 + 0xcc * group);
        sub_sum += u64::from(value);
        sub_counts.push(value);
    }
    let overhead = 9 * sub_sum as i64 + 3 * groups as i64;
    let cumulative = le_u32(caller_stack, 0x2c + active as usize * 4);
    let wide_budget = u64::from(budget);
    let wide_cumulative = u64::from(cumulative);
    let tier = if 2 * wide_budget < 12 * wide_cumulative {
        11
    } else {
        10
    };
    let remaining = wide_budget as i64 - 3 * i64::from(active) - overhead;
    if remaining < 0 {
        return fail("negative original budget - unsupported");
    }
    let path = if remaining > (32 * wide_cumulative) as i64 {
        Stage09Path::Bypass
    } else {
        Stage09Path::Normal
    };
    let mut work = vec![0u32; WORK_BYTES / 4];
    for (index, word) in work.iter_mut().enumerate() {
        *word = le_u32(root, index * 4);
    }
    work[0x100 / 4] = active;
    work[0x104 / 4] = as_u32(groups as i64);
    let mut source_words: Option<Vec<u32>> = None;
    let mut unit_spectrum: Option<Vec<u32>> = None;
    if path == Stage09Path::Normal {
        let global_sum = i64::from(le_u32(caller_stack, 0x10));
        let mut scores = vec![0u32; 32];
        for index in 0..active as usize {
            let level = i64::from(work[0x80 / 4 + index]);
            let (raw, selector) = if level >= 3 {
                let raw = (level << 8) - global_sum;
                let clamped = (raw >> tier).clamp(1, 7);
                (raw, clamped)
            } else {
                (level, 0)
            };
            scores[index] = as_u32(raw & 0xffff_ffff);
            work[index] = as_u32(selector);
        }
        work[0x10c / 4] = 0;
        let mut spectrum = vec![0u32; 1024];
        for (index, word) in spectrum.iter_mut().enumerate() {
            *word = le_u32(root, unit + index * 4);
        }
        unit_spectrum = Some(spectrum);
        source_words = Some(scores);
    }
    Ok(Stage09Decision {
        active_bands: active,
        budget: wide_budget as i64,
        overhead,
        groups,
        sub_counts,
        cumulative,
        tier,
        remaining,
        path,
        root: work,
        source_words,
        unit_spectrum,
    })
}

/// Run the recovered coordinator on native-shaped PCM state.
pub fn recover_stage09_to_stage11(
    root: &[u8],
    caller_stack: &[u8],
    budget: u32,
    channel: usize,
    recovered_1754d: bool,
) -> Result<Stage0911Result> {
    let stage09 = recover_stage09(root, caller_stack, budget, channel)?;
    if stage09.path == Stage09Path::Bypass {
        return Ok(Stage0911Result {
            decision: stage09,
            coordinator: None,
            remaining_for_allocator: None,
            next_stage: NextStage::Stage16A10,
        });
    }
    let unit = unit_offset(channel);
    if le_u32(root, unit + 0x2d64) != 0 {
        return fail("original unit+2d64 !=0; coordinator not called");
    }
    let budget_words = u32::try_from(stage09.remaining)
        .map_err(|_| "coordinator budget does not fit a native dword".to_string())?;
    let source_words = stage09
        .source_words
        .clone()
        .ok_or_else(|| "missing coordinator seed".to_string())?;
    let unit_spectrum = stage09
        .unit_spectrum
        .clone()
        .ok_or_else(|| "missing coordinator spectrum".to_string())?;
    let coordinator = run_coordinator(
        budget_words,
        &stage09.root,
        &source_words,
        &unit_spectrum,
        0,
        recovered_1754d,
    )?;
    let left = stage09.remaining - coordinator.return_code;
    if left < 0 {
        return fail("coordinator exceeded original bit budget");
    }
    Ok(Stage0911Result {
        decision: stage09,
        coordinator: Some(coordinator),
        remaining_for_allocator: Some(left),
        next_stage: NextStage::Stage15Fd8,
    })
}
/// Build the native-shaped stage12 +0x15FD8 allocator entry.
///
/// Mode/history/flags/marks MUST come from real external state.
pub fn stage12_normal_entry(
    result: &Stage0911Result,
    caller_stack: &[u8],
    mode: i64,
    history: i64,
    flags: &[u32],
    marks: &[u32],
) -> Result<Snapshot> {
    if result.next_stage != NextStage::Stage15Fd8 || result.coordinator.is_none() {
        return fail("stage12 normal path requires a coordinator result");
    }
    if caller_stack.len() != CALLER_STACK_BYTES {
        return fail("wrong native stack size");
    }
    if flags.len() != 32 || marks.len() != 96 {
        return fail("flags[32] and marks[96] are required");
    }
    let coordinator = result
        .coordinator
        .as_ref()
        .ok_or_else(|| "stage12 normal path requires a coordinator result".to_string())?;
    let mut stack = vec![0u32; CALLEE_STACK_WORDS];
    for (index, word) in stack.iter_mut().enumerate() {
        *word = le_u32(caller_stack, index * 4);
    }
    let remaining = result
        .remaining_for_allocator
        .ok_or_else(|| "missing allocator remainder".to_string())?;
    stack[0x14 / 4] = as_u32(remaining);
    stack[0x24 / 4] = as_u32(result.decision.tier);
    let source_words = result
        .decision
        .source_words
        .as_ref()
        .ok_or_else(|| "missing stage09 seed words".to_string())?;
    stack[0x30 / 4..0x30 / 4 + 32].copy_from_slice(source_words);
    Ok(Snapshot {
        stage: SnapshotStage::Main5Fd8,
        work: coordinator.root[..MAIN_WORK_WORDS].to_vec(),
        stack,
        spectrum: coordinator.spectrum.clone(),
        mode,
        history,
        flags: flags.to_vec(),
        marks: marks.to_vec(),
        priority_boost: false,
        native_unit_budget: None,
    })
}

/// Populate the real +0x15FD8 overhead arguments from mapped native structures.
pub fn stage12_from_original_state(
    result: &Stage0911Result,
    original_root: &[u8],
    caller_stack: &[u8],
    channel: usize,
) -> Result<Snapshot> {
    if original_root.len() != ROOT_USED || channel > 1 {
        return fail("wrong native state/channel");
    }
    let unit = unit_offset(channel);
    let mode = le_u32(original_root, unit + 0x2d64);
    if mode != 0 {
        return fail("nonzero +2d64 mode requires distinct branch");
    }
    let coordinator = result
        .coordinator
        .as_ref()
        .ok_or_else(|| "normal coordinator result required".to_string())?;
    let history = i64::from(coordinator.root[0xb88 / 4]);
    let mut flags = vec![0u32; 32];
    for group in 0..result.decision.groups {
        flags[group] = le_u32(original_root, unit + 0x2af0 + 0xcc * group);
    }
    let mut marks = vec![0u32; 96];
    for row in 0..3 {
        let start = (0x110 + 0x218 * row) / 4;
        marks[row * 32..row * 32 + 32].copy_from_slice(&coordinator.root[start..start + 32]);
    }
    let mut snapshot = stage12_normal_entry(
        result,
        caller_stack,
        i64::from(mode),
        history,
        &flags,
        &marks,
    )?;
    snapshot.native_unit_budget = Some(le_u32(original_root, unit + 0x2d60));
    Ok(snapshot)
}

/// Rebuild the +0x16A10 callee-entry stack from live PCM state.
pub fn stage12_bypass_from_original_state(
    result: &Stage0911Result,
    original_root: &[u8],
    caller_stack: &[u8],
    channel: usize,
) -> Result<Snapshot> {
    let decision = &result.decision;
    if decision.path != Stage09Path::Bypass || result.coordinator.is_some() || channel > 1 {
        return fail("bypass transfer requires +16A10 decision");
    }
    if original_root.len() != ROOT_USED || caller_stack.len() != CALLER_STACK_BYTES {
        return fail("incorrect original input sizes");
    }
    let unit = unit_offset(channel);
    let work = decision.root.clone();
    let mut stack = Vec::with_capacity(CALLER_STACK_BYTES / 4);
    for index in 0..CALLER_STACK_BYTES / 4 {
        stack.push(le_u32(caller_stack, index * 4));
    }
    stack[0x14 / 4] = as_u32(decision.remaining);
    stack[0x24 / 4] = as_u32(decision.tier);
    let mut callee = vec![0u32; CALLEE_STACK_WORDS];
    callee[1] = as_u32(decision.remaining);
    callee[5..].copy_from_slice(&stack[..CALLEE_STACK_WORDS - 5]);
    let mut flags = vec![0u32; 32];
    for group in 0..decision.groups {
        flags[group] = le_u32(original_root, unit + 0x2af0 + 0xcc * group);
    }
    let mut marks = vec![0u32; 96];
    for row in 0..3 {
        let start = (0x110 + 0x218 * row) / 4;
        marks[row * 32..row * 32 + 32].copy_from_slice(&work[start..start + 32]);
    }
    let mode = le_u32(original_root, unit + 0x2d64);
    if mode != 0 {
        return fail("unmatched nonzero bypass mode");
    }
    let priority = le_u32(original_root, unit + 0x2d58) + le_u32(original_root, unit + 0x2af0) != 0;
    let mut spectrum = vec![0u32; 1024];
    for (index, word) in spectrum.iter_mut().enumerate() {
        *word = le_u32(original_root, unit + index * 4);
    }
    Ok(Snapshot {
        stage: SnapshotStage::Bypass16A10,
        work,
        stack: callee,
        spectrum,
        mode: i64::from(mode),
        history: i64::from(le_u32(original_root, 0xb88)),
        flags,
        marks,
        priority_boost: priority,
        native_unit_budget: None,
    })
}

/// Native caller frame transfer helper sizes.
struct CalleeCopy;

impl CalleeCopy {
    const TAIL_WORDS: usize = CALLEE_STACK_WORDS - 5;
}
