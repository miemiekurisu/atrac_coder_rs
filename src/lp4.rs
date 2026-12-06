//! Reference ATRAC3 LP4 joint-stereo PCM -> OMA engine (1:1 port of the frozen
//! `ref_lp4_cli.lp4` package: `native_encoder`, `syntax`, `first_sound_unit`,
//! `second_native_r2`, `second_bypass_r2`, `second_short_r2`,
//! `budget_feedback_r2`).
//!
//! Every shared stage (DSP front-end, band importance, Stage09/11 recovery,
//! the R23 allocator, the Sound Unit writer, the Huffman code books and the
//! WAV reader) is reused from the verified LP2 core.  Only the joint-stereo
//! packing, the dynamic +0x15B10 first-unit budget feedback and the two
//! second Sound Unit paths are LP4 specific.

use std::io::Write;
use std::path::Path;
use std::time::Instant;

use crate::allocator::allocate_from_snapshot;
use crate::bandimp::{emulate_band_importance, make_native_stack};
use crate::bits::{BitCursor, BitSink};
use crate::bytes::{as_u32, le_u32_vec, put_le_u32};
use crate::lp2::{new_output, same_path, sha256_file, unique_temp_path};
use crate::sha256::Sha256;
use crate::stage03::{ChannelGainDecisions, OnlineGainStage03, PCM_FRAME_BYTES};
use crate::stage09::{
    recover_stage09, recover_stage09_to_stage11, stage12_bypass_from_original_state,
    stage12_from_original_state, Snapshot, SnapshotStage, Stage09Path, CALLEE_STACK_WORDS,
    CALLER_STACK_BYTES, MAIN_WORK_WORDS, ROOT_USED,
};
use crate::syntax::{encode_symbols, huff_table, quantize_spectral, Huff};
use crate::tables::{BAND_EDGES, CLC_LEN, MANTISSA_CLC, MANTISSA_VLC};
use crate::wav::{inspect, WavReader, BLOCK_BYTES};
use crate::writer::{write_bypass_unit, write_unit, UnitMeta};

pub type Result<T> = std::result::Result<T, String>;

pub const FRAME_BYTES: usize = 192;
pub const HEADER_BYTES: usize = 96;
pub const FINALIZE_ZERO_BLOCKS: usize = 3;
pub const BATCH_BYTES: u64 = 256 * 1024;

/// Channel-1 (second Sound Unit) workspace base inside the native root.
const UNIT_SECOND: usize = 0x39f0;
const FRAME_BITS: usize = FRAME_BYTES * 8;
const SECOND_UNIT_BITS: usize = 1536;

const PATH_NORMAL: &str = "normal";
const PATH_BYPASS: &str = "bypass";
const PATH_EARLY_EXIT: &str = "observed_low_budget_early_exit";
const PATH_BYPASS_RECONSTRUCTED: &str = "bypass_native_reconstructed";

/// `second_native_r2`/`second_bypass_r2` report the recovered Stage09 route.
fn path_name(path: &Stage09Path) -> &'static str {
    match path {
        Stage09Path::Normal => PATH_NORMAL,
        Stage09Path::Bypass => PATH_BYPASS,
    }
}

/// Reference LP4 EA3 header: the LP2 magic with the LP4 rate fields.
pub fn lp4_header() -> [u8; HEADER_BYTES] {
    let mut header = [0u8; HEADER_BYTES];
    header[0..8].copy_from_slice(&[0x45, 0x41, 0x33, 0x01, 0x00, 0x60, 0xff, 0xff]);
    header[12..16].copy_from_slice(&[0x01, 0x0f, 0x50, 0x00]);
    header[0x11] = 4;
    header[32..36].copy_from_slice(&[0x00, 0x02, 0x20, 0x18]);
    header
}

/// `struct.unpack_from("<I", ...)` with the bounds made explicit.
fn dword(area: &[u8], offset: usize) -> Result<u32> {
    area.get(offset..offset + 4)
        .map(|value| u32::from_le_bytes([value[0], value[1], value[2], value[3]]))
        .ok_or_else(|| format!("root read {offset:#x} outside area"))
}

/// `struct.unpack_from("<i", ...)`.
fn sdword(area: &[u8], offset: usize) -> Result<i32> {
    area.get(offset..offset + 4)
        .map(|value| i32::from_le_bytes([value[0], value[1], value[2], value[3]]))
        .ok_or_else(|| format!("root read {offset:#x} outside area"))
}

/// `int(work[byte // 4])` on the unsigned dword view, bounds checked.
fn wword(area: &[u32], byte: i64) -> Result<i64> {
    if byte < 0 || byte % 4 != 0 {
        return Err(format!("unaligned workspace read {byte:#x}"));
    }
    area.get((byte / 4) as usize)
        .map(|value| i64::from(*value))
        .ok_or_else(|| format!("workspace read {byte:#x} outside area"))
}

/// `BitCursor.read`: the reference raises `Bitstream overrun` past the end.
fn bits(reader: &mut BitCursor<'_>, width: u32) -> Result<u64> {
    reader
        .try_read(width)
        .ok_or_else(|| "Bitstream overrun".to_string())
}

/// `BitSink.write`: anything outside `0 <= value < 1 << n` is rejected.
fn wb(sink: &mut BitSink, value: i64, width: u32) -> Result<()> {
    if width == 0 || width >= 64 || value < 0 || value >= (1i64 << width) {
        return Err(format!("Invalid bits {value} width={width}"));
    }
    sink.write(value as u64, width);
    Ok(())
}

/// `native_encoder._join_head`: 12-bit joint weight plus the 4 lane codes.
fn join_head(root: &[u8]) -> Result<BitSink> {
    let mode = dword(root, 0xB88)?;
    if mode > 15 {
        return Err("unexpected original joint matrix state".to_string());
    }
    let mut output = BitSink::new();
    wb(&mut output, i64::from((mode >> 3) & 1), 1)?;
    wb(&mut output, i64::from(mode & 7), 3)?;
    for lane in 0..4usize {
        let code = sdword(root, 0xB68 + lane * 4)?;
        if !(0..=3).contains(&code) {
            return Err(format!(
                "invalid reference joint matrix mode {code} at lane {lane}"
            ));
        }
        wb(&mut output, i64::from(code), 2)?;
    }
    Ok(output)
}

/// `native_encoder.native_second_unit_budget` (+0x1532E..+0x1534E).
fn native_second_unit_budget(root: &[u8], first_bits: i64) -> Result<i64> {
    if first_bits < 0 {
        return Err("negative first Sound Unit length".to_string());
    }
    let frame_byte_half = i64::from(dword(root, 0xB60)?);
    Ok((2 * frame_byte_half - (first_bits + 7) / 8) * 8 - 27)
}

/// Native runtime table at `base+0x20160`: `(8,)*8+(16,)*8+(32,)*10+(64,)*4+(128,)*2`.
const NAT_WEIGHTS: [i32; 32] = build_nat_weights();

/// The frozen reference spells the table out literally; it is derived here.
const fn build_nat_weights() -> [i32; 32] {
    let mut table = [0i32; 32];
    let mut index = 0usize;
    while index < 8 {
        table[index] = 8;
        index += 1;
    }
    while index < 16 {
        table[index] = 16;
        index += 1;
    }
    while index < 26 {
        table[index] = 32;
        index += 1;
    }
    while index < 30 {
        table[index] = 64;
        index += 1;
    }
    while index < 32 {
        table[index] = 128;
        index += 1;
    }
    table
}

/// `budget_feedback_r2._weighted_peak_sum` (+0x15B60): per-band `max(abs(f32))`
/// times an integer weight, summed in double precision.  Every weight is a
/// power of two, so each product is exact and the sum order is all that
/// matters.
fn weighted_peak_sum(root: &[u8], start: usize, groups: usize) -> Result<f64> {
    let end = start
        .checked_add(4096)
        .ok_or_else(|| "budget spectrum window out of range".to_string())?;
    let window = root
        .get(start..end)
        .ok_or_else(|| format!("budget spectrum read {start:#x} outside area"))?;
    let mut result = 0f64;
    for index in 0..groups {
        let low =
            usize::try_from(BAND_EDGES[index]).map_err(|_| "negative band edge".to_string())?;
        let high =
            usize::try_from(BAND_EDGES[index + 1]).map_err(|_| "negative band edge".to_string())?;
        let band = window
            .get(low * 4..high * 4)
            .ok_or_else(|| "band edge outside the spectral window".to_string())?;
        let mut peak = f32::NEG_INFINITY;
        let mut raw = band.chunks_exact(4);
        for slot in raw.by_ref() {
            let value = f32::from_le_bytes([slot[0], slot[1], slot[2], slot[3]]).abs();
            if peak.is_nan() || value.is_nan() {
                peak = f32::NAN;
            } else if value > peak {
                peak = value;
            }
        }
        result += f64::from(peak) * f64::from(NAT_WEIGHTS[index]);
    }
    Ok(result)
}

/// `budget_feedback_r2.next_first_budget`: the reference +0x15B10 dynamic
/// first-unit budget, reproducing the +0x15D25 / +0x15D6C / +0x15D78 sites.
fn next_first_budget(root: &[u8]) -> Result<u32> {
    let first_groups = std::cmp::min(19, dword(root, 0x39dc)? as usize);
    let second_groups = dword(root, 0x674c)? as usize;
    if first_groups > NAT_WEIGHTS.len() || second_groups > NAT_WEIGHTS.len() {
        return Err("native LP4 band group count out of range".to_string());
    }
    let first = weighted_peak_sum(root, 0xc80, first_groups)?;
    let second = 2.0 * weighted_peak_sum(root, 0x39f0, second_groups)?;
    let base = i64::from(dword(root, 0x6754)?);
    let maximum = (i64::from(dword(root, 0xb60)?) << 4) - 59;
    if maximum < base {
        return Err("invalid native first-unit budget bounds".to_string());
    }
    let delta = maximum - base;
    let mode = dword(root, 0xb68)?;
    if second < 1.0 || (mode != 3 && second < 4.0) {
        return clamp_budget(maximum);
    }
    let primary = dword(root, 0x64e0)? == 0
        && ((mode == 3 && 3.0 * second <= first) || 6.0 * second <= first);
    if primary {
        if 12.0 * second <= first {
            return clamp_budget(maximum);
        }
        let deltaf = delta as f64;
        let scale = if 10.0 * second <= first {
            1.5 * deltaf
        } else if 5.0 * second <= first {
            1.25 * deltaf
        } else {
            deltaf
        };
        let increment = ((first - second) / (first * 2.0) * scale).trunc() as i64 & -8;
        return clamp_budget(base + increment);
    }
    if mode == 3 && second < first {
        let increment = ((first - second) / (first * 10.0) * (delta as f64)).trunc() as i64 & -8;
        return clamp_budget(base + increment);
    }
    clamp_budget(base)
}

/// The reference packs the result with `struct.pack_into("<I", ...)`.
fn clamp_budget(value: i64) -> Result<u32> {
    u32::try_from(value)
        .map_err(|_| format!("LP4 first-unit budget {value} is not unsigned 32-bit"))
}
// ---------------------------------------------------------------------------
// First Sound Unit: frozen LP2 core plus the native +0x15B10 budget override
// ---------------------------------------------------------------------------

/// `first_sound_unit.first_native_shared`.  The dynamic budget is written into
/// `unit+0x2D60` *before* the band-importance scan, matching +0x15288.
fn first_native_shared(
    root_src: &[u8],
    channel: &ChannelGainDecisions,
    budget_override: u32,
) -> Result<(Vec<u8>, usize, UnitMeta)> {
    let mut root = root_src[..ROOT_USED].to_vec();
    let unit = 0xc80;
    let descriptor = dword(&root, unit + 0x2d64)?;
    if descriptor != 0 {
        return Err("first unit must have zero descriptor".to_string());
    }
    put_le_u32(&mut root, unit + 0x2d60, budget_override);
    let pre = emulate_band_importance(&root, 0)?;
    if pre.root_at_5ec5.len() < ROOT_USED {
        return Err("rewritten root shorter than the stage09 view".to_string());
    }
    let root = pre.root_at_5ec5[..ROOT_USED].to_vec();
    let stack = make_native_stack(&pre);
    let budget = dword(&root, unit + 0x2d60)?;
    let result = recover_stage09_to_stage11(&root, &stack, budget, 0, true)?;
    if result.coordinator.is_none() {
        let snapshot = stage12_bypass_from_original_state(&result, &root, &stack, 0)?;
        let alloc = allocate_from_snapshot(&snapshot)?;
        let work = alloc
            .bypass_work
            .clone()
            .ok_or_else(|| "missing bypass work buffer".to_string())?;
        return write_bypass_unit(channel, &alloc, &work);
    }
    let mut snapshot = stage12_from_original_state(&result, &root, &stack, 0)?;
    let boost = u64::from(dword(&root, unit + 0x2d58)?) + u64::from(dword(&root, unit + 0x2af0)?);
    snapshot.priority_boost = boost != 0 && descriptor == 0;
    let alloc = allocate_from_snapshot(&snapshot)?;
    write_unit(channel, &result, &alloc)
}

/// `first_sound_unit.from_raw_unit_to_sink`.
fn from_raw_unit_to_sink(unit: &[u8], length: usize) -> Result<BitSink> {
    if length > unit.len() * 8 {
        return Err("bad first Sound Unit bit length".to_string());
    }
    let mut sink = BitSink::new();
    for index in 0..length / 8 {
        sink.write(u64::from(unit[index]), 8);
    }
    if length % 8 != 0 {
        let rem = (length % 8) as u32;
        sink.write(u64::from(unit[length / 8]) >> (8 - rem), rem);
    }
    Ok(sink)
}

// ---------------------------------------------------------------------------
// Second Sound Unit: the three original routes
// ---------------------------------------------------------------------------

/// `second_short_r2.emit_empty_second_unit` (+0x152DC minimum spectrum path).
fn emit_empty_second_unit() -> BitSink {
    let mut sink = BitSink::new();
    sink.write(3, 2);
    sink.write(0, 2);
    sink.write(0, 3);
    sink.write(0, 5);
    sink.write(0, 5);
    sink.write(0, 1);
    sink.write(0, 3);
    debug_assert_eq!(sink.pos(), 21);
    sink
}

/// `second_native_r2.second_native_pcm` (native +0x15FD8, `run_main_5fd8`).
fn second_native_pcm(
    stage_root: &[u8],
    channel: &ChannelGainDecisions,
    unit0_bits: usize,
) -> Result<(Option<BitSink>, &'static str)> {
    let budget1: i64 = 1536 - ((unit0_bits as i64 + 7) / 8) * 8 - 27;
    if budget1 < 1 {
        return Err("second unit budget exhausted".to_string());
    }
    let pre = emulate_band_importance(stage_root, 1)?;
    let mut stack = make_native_stack(&pre);
    if pre.root_at_5ec5.len() < ROOT_USED {
        return Err("rewritten root shorter than the stage09 view".to_string());
    }
    let decision = recover_stage09(&pre.root_at_5ec5[..ROOT_USED], &stack, budget1 as u32, 1)?;
    if !matches!(decision.path, Stage09Path::Normal) {
        return Ok((None, path_name(&decision.path)));
    }
    if decision.root.len() < MAIN_WORK_WORDS {
        return Err("stage09 workspace smaller than the main snapshot".to_string());
    }
    let mut work = decision.root[..MAIN_WORK_WORDS].to_vec();
    work[0x108 / 4] = 1;
    put_le_u32(&mut stack, 0x14, as_u32(decision.remaining));
    put_le_u32(&mut stack, 0x24, as_u32(decision.tier));
    let history_tail = *pre
        .stack_highcount_history
        .last()
        .ok_or_else(|| "missing band-importance history".to_string())?;
    put_le_u32(&mut stack, 0x20, history_tail);
    let source = decision
        .source_words
        .as_ref()
        .ok_or_else(|| "stage09 lost the coordinator seed words".to_string())?;
    for index in 0..decision.active_bands as usize {
        let word = *source
            .get(index)
            .ok_or_else(|| "stage09 source word index out of range".to_string())?;
        put_le_u32(&mut stack, 0x30 + index * 4, word);
    }
    let spectrum = le_u32_vec(&pre.root_at_5ec5, 0xc80, 1024);
    let root = &pre.root_at_5ec5;
    let mode = i64::from(dword(root, UNIT_SECOND + 0x2d64)?);
    let history = i64::from(dword(root, 0xb88)?);
    let band_index = wword(&work, 0x100)? as usize;
    if band_index >= BAND_EDGES.len() {
        return Err("native LP4 band group count out of range".to_string());
    }
    let groups = (i64::from(BAND_EDGES[band_index]) + 255) / 256;
    if groups > 32 {
        return Err("native LP4 band group count out of range".to_string());
    }
    let mut flags = vec![0u32; 32];
    for slot in 0..groups as usize {
        flags[slot] = dword(root, UNIT_SECOND + 0x2af0 + slot * 0xcc)?;
    }
    let mut marks = vec![0u32; 96];
    for row in 0..3usize {
        let words = le_u32_vec(root, 0x110 + row * 0x218, 32);
        marks[row * 32..row * 32 + 32].copy_from_slice(&words);
    }
    if stack.len() < 0x530 {
        return Err("wrong native stack size".to_string());
    }
    let alloc_stack = le_u32_vec(&stack[..0x530], 0, CALLEE_STACK_WORDS);
    let snapshot = Snapshot {
        stage: SnapshotStage::Main5Fd8,
        work: work.clone(),
        stack: alloc_stack,
        spectrum,
        mode,
        history,
        flags,
        marks,
        priority_boost: false,
        native_unit_budget: Some(budget1 as u32),
    };
    let out = allocate_from_snapshot(&snapshot)?;

    let mut sink = BitSink::new();
    sink.write(3, 2);
    let gain_count = wword(&out.work, 0x104)?;
    wb(&mut sink, gain_count - 1, 2)?;
    let controls: Vec<_> = channel
        .controls
        .iter()
        .rev()
        .take(gain_count.max(0) as usize)
        .collect();
    for control in controls {
        let points = control.count;
        wb(&mut sink, points as i64, 3)?;
        let levels = control.gain_levels()?;
        let positions = control.gain_positions()?;
        for index in 0..points.min(levels.len()).min(positions.len()) {
            wb(&mut sink, i64::from(levels[index]), 4)?;
            wb(&mut sink, i64::from(positions[index]), 5)?;
        }
    }
    let tone = wword(&work, 0x10c)?;
    wb(&mut sink, tone, 5)?;
    if tone != 0 {
        return Ok((None, path_name(&decision.path)));
    }
    let bands = out.active_bands();
    if !(1..=32).contains(&bands) {
        return Err(format!("invalid LP4 second unit band count {bands}"));
    }
    let count = bands as usize;
    let tiers: Vec<i64> = out.tiers()[..count].to_vec();
    let scales: Vec<i64> = out.scale_factors()[..count].to_vec();
    wb(&mut sink, bands - 1, 5)?;
    wb(&mut sink, 0, 1)?;
    for &tier in &tiers {
        wb(&mut sink, tier, 3)?;
    }
    for (&tier, &scale) in tiers.iter().zip(&scales) {
        if tier != 0 {
            wb(&mut sink, scale, 6)?;
        }
    }
    let tier_words: Vec<u32> = tiers.iter().map(|&value| value as u32).collect();
    let scale_words: Vec<u32> = scales.iter().map(|&value| value as u32).collect();
    let symbols = quantize_spectral(&out.spectrum, &tier_words, &scale_words)?;
    let huff = huff_table();
    for (&tier, values) in tiers.iter().zip(&symbols) {
        if tier != 0 {
            encode_symbols(&mut sink, tier as usize, 0, values, &huff)?;
        }
    }
    Ok((Some(sink), path_name(&decision.path)))
}

/// `second_bypass_r2.second_bypass_pcm` (native +0x16A10 bypass allocator).
fn second_bypass_pcm(
    stage_root: &[u8],
    channel: &ChannelGainDecisions,
    unit0_bits: usize,
) -> Result<(BitSink, UnitMeta)> {
    let budget1: i64 = 1536 - ((unit0_bits as i64 + 7) / 8) * 8 - 27;
    let pre = emulate_band_importance(stage_root, 1)?;
    let stack = make_native_stack(&pre);
    if pre.root_at_5ec5.len() < ROOT_USED {
        return Err("rewritten root shorter than the stage09 view".to_string());
    }
    let root = pre.root_at_5ec5[..ROOT_USED].to_vec();
    if budget1 < 0 || budget1 > u32::MAX as i64 {
        return Err("invalid channel / unsigned budget".to_string());
    }
    let decision = recover_stage09(&root, &stack, budget1 as u32, 1)?;
    if !matches!(decision.path, Stage09Path::Bypass) {
        return Err(path_name(&decision.path).to_string());
    }
    let work = decision.root.clone();
    if stack.len() != CALLER_STACK_BYTES {
        return Err("expected original +15EC5 root=0x6780 stack=0x540".to_string());
    }
    let mut caller = le_u32_vec(&stack, 0, CALLER_STACK_BYTES / 4);
    caller[0x14 / 4] = as_u32(decision.remaining);
    caller[0x24 / 4] = as_u32(decision.tier);
    let mut callee = vec![0u32; CALLEE_STACK_WORDS];
    callee[1] = as_u32(decision.remaining);
    callee[5..].copy_from_slice(&caller[..CALLEE_STACK_WORDS - 5]);
    let mut flags = vec![0u32; 32];
    for slot in 0..decision.groups {
        *flags
            .get_mut(slot)
            .ok_or_else(|| "native LP4 band group count out of range".to_string())? =
            dword(&root, UNIT_SECOND + 0x2af0 + slot * 0xcc)?;
    }
    let mut marks = vec![0u32; 96];
    for row in 0..3usize {
        let pos = (0x110 + 0x218 * row) / 4;
        let tail = pos
            .checked_add(32)
            .ok_or_else(|| "incorrect original input sizes".to_string())?;
        let slice = work
            .get(pos..tail)
            .ok_or_else(|| "incorrect original input sizes".to_string())?;
        marks[row * 32..row * 32 + 32].copy_from_slice(slice);
    }
    let mode = i64::from(dword(&root, UNIT_SECOND + 0x2d64)?);
    let priority =
        dword(&root, UNIT_SECOND + 0x2d58)?.wrapping_add(dword(&root, UNIT_SECOND + 0x2af0)?) != 0
            && mode == 0;
    let spectrum = le_u32_vec(&root, UNIT_SECOND, 1024);
    let snapshot = Snapshot {
        stage: SnapshotStage::Bypass16A10,
        work,
        stack: callee,
        spectrum,
        mode,
        history: i64::from(dword(&root, 0xb88)?),
        flags,
        marks,
        priority_boost: priority,
        native_unit_budget: None,
    };
    let out = allocate_from_snapshot(&snapshot)?;
    let bypass_work = out
        .bypass_work
        .clone()
        .ok_or_else(|| "missing bypass work buffer".to_string())?;
    let (unit_bytes, bitlen, meta) = write_bypass_unit(channel, &out, &bypass_work)?;
    // `write_bypass_unit` emits the 6-bit mono ID 0x28; LP4 needs the 2-bit 3.
    let mut cursor = BitCursor::new(&unit_bytes);
    let _id = cursor.read(6);
    let mut sink = BitSink::new();
    sink.write(3, 2);
    if bitlen < 6 {
        return Err("bypass Sound Unit shorter than its identifier".to_string());
    }
    cursor.copy_bits_to_sink(&mut sink, (bitlen - 6) as u32)?;
    Ok((sink, meta))
}
// ---------------------------------------------------------------------------
// Joint-stereo frame packing and the independent frame inspector
// ---------------------------------------------------------------------------

/// `syntax.pack_joint_frame`: two opposing streams inside one 192-byte frame.
fn pack_joint_frame(first: &mut BitSink, second: &mut BitSink) -> Result<Vec<u8>> {
    if first.pos() + second.pos() > FRAME_BITS {
        return Err("insufficient LP4 joint frame budget".to_string());
    }
    first.pad_to_byte();
    second.pad_to_byte();
    let left = first.finish();
    let mut right = second.finish();
    right.reverse();
    let left_len = left.len();
    let middle = FRAME_BYTES
        .checked_sub(left.len())
        .and_then(|value| value.checked_sub(right.len()))
        .ok_or_else(|| "LP4 joint frame overlap".to_string())?;
    let mut encoded = left;
    encoded.resize(FRAME_BYTES - right.len(), 0);
    debug_assert_eq!(
        encoded.len() - left_len,
        middle,
        "the zero gap is the padding"
    );
    encoded.extend_from_slice(&right);
    if encoded.len() != FRAME_BYTES {
        return Err("LP4 joint frame overlap".to_string());
    }
    Ok(encoded)
}

/// `syntax._read_mantissas`.
fn read_mantissas(
    reader: &mut BitCursor<'_>,
    selector: usize,
    clc: usize,
    count: usize,
    huff: &[Huff; 7],
) -> Result<usize> {
    if !(1..=7).contains(&selector) {
        return Err("invalid quantization selector".to_string());
    }
    let mut nonzero = 0usize;
    if selector == 1 {
        for _ in 0..count / 2 {
            let pair: (i64, i64);
            if clc != 0 {
                let index = bits(reader, 4)?;
                pair = (
                    i64::from(MANTISSA_CLC[((index >> 2) as usize) & 3]),
                    i64::from(MANTISSA_CLC[(index & 3) as usize]),
                );
            } else {
                let index = huff[0]
                    .try_get(reader)
                    .ok_or_else(|| "Unrecognized Huffman code".to_string())?;
                if index < 0 || index as usize >= MANTISSA_VLC.len() {
                    return Err("bad mantissa pair".to_string());
                }
                let (low, high) = MANTISSA_VLC[index as usize];
                pair = (i64::from(low), i64::from(high));
            }
            nonzero += usize::from(pair.0 != 0) + usize::from(pair.1 != 0);
        }
    } else if clc != 0 {
        let width = CLC_LEN[selector] as u32;
        for _ in 0..count {
            let value = reader
                .try_signed(width)
                .ok_or_else(|| "Bitstream overrun".to_string())?;
            nonzero += usize::from(value != 0);
        }
    } else {
        for _ in 0..count {
            let value = huff[selector - 1]
                .try_get(reader)
                .ok_or_else(|| "Unrecognized Huffman code".to_string())?;
            nonzero += usize::from(value != 0);
        }
    }
    Ok(nonzero)
}

/// `syntax._unit`: walk one Sound Unit, returning the consumed bit count.
fn read_unit(reader: &mut BitCursor<'_>, second: bool, huff: &[Huff; 7]) -> Result<usize> {
    if second {
        if bits(reader, 2)? != 3 {
            return Err("bad joint stereo second sound-unit ID".to_string());
        }
    } else if bits(reader, 6)? != 0x28 {
        return Err("bad first sound-unit ID".to_string());
    }
    let coded = bits(reader, 2)? as usize;
    for _ in 0..coded + 1 {
        let points = bits(reader, 3)? as usize;
        let mut previous = -1i64;
        for _ in 0..points {
            let _level = bits(reader, 4)?;
            let location = bits(reader, 5)? as i64;
            if location <= previous {
                return Err("bad gain control point order".to_string());
            }
            previous = location;
        }
    }
    let groups = bits(reader, 5)? as usize;
    if groups > 32 {
        return Err("bad tonal group count".to_string());
    }
    let mut total_components = 0usize;
    if groups != 0 {
        let mode_select = bits(reader, 2)? as usize;
        if mode_select == 2 {
            return Err("invalid tonal mode selector".to_string());
        }
        let mut clc = mode_select & 1;
        for _group in 0..groups {
            let mut flags = Vec::with_capacity(coded + 1);
            for _ in 0..coded + 1 {
                flags.push(bits(reader, 1)? as usize);
            }
            let length = bits(reader, 3)? as usize + 1;
            let quant = bits(reader, 3)? as usize;
            if quant <= 1 {
                return Err("invalid tone selector".to_string());
            }
            if mode_select == 3 {
                clc = bits(reader, 1)? as usize;
            }
            for part in 0..(coded + 1) * 4 {
                if flags[part >> 2] == 0 {
                    continue;
                }
                let count = bits(reader, 3)? as usize;
                total_components += count;
                if total_components > 64 {
                    return Err("too many tonal components".to_string());
                }
                for _ in 0..count {
                    let _weight = bits(reader, 6)?;
                    let position = part * 64 + bits(reader, 6)? as usize;
                    let limit = 1024usize.saturating_sub(position).min(length);
                    read_mantissas(reader, quant, clc, limit, huff)?;
                }
            }
        }
    }
    let subbands = bits(reader, 5)? as usize + 1;
    let clc = bits(reader, 1)? as usize;
    let mut selectors = Vec::with_capacity(subbands);
    for _ in 0..subbands {
        selectors.push(bits(reader, 3)? as usize);
    }
    for &selector in &selectors {
        if selector != 0 {
            bits(reader, 6)?;
        }
    }
    for (index, &selector) in selectors.iter().enumerate() {
        if selector != 0 {
            let width = (BAND_EDGES[index + 1] - BAND_EDGES[index]) as usize;
            read_mantissas(reader, selector, clc, width, huff)?;
        }
    }
    Ok(reader.pos())
}

/// `syntax.inspect_frame`: decode-side cross-check of a packed frame.
fn inspect_frame(frame: &[u8]) -> Result<(usize, usize)> {
    if frame.len() != FRAME_BYTES {
        return Err("LP4 stereo frame must be 192 bytes".to_string());
    }
    let huff = huff_table();
    let mut left_reader = BitCursor::new(frame);
    let left = read_unit(&mut left_reader, false, &huff)?;
    let reversed: Vec<u8> = frame.iter().rev().copied().collect();
    let mut skip = 0usize;
    while skip < reversed.len() && reversed[skip] == 0xF8 {
        skip += 1;
    }
    if skip == reversed.len() {
        return Err("missing joint stereo second sound unit".to_string());
    }
    let mut right_reader = BitCursor::new(&reversed[skip..]);
    let _weight_flag = bits(&mut right_reader, 1)?;
    let _weight_index = bits(&mut right_reader, 3)?;
    for _ in 0..4 {
        bits(&mut right_reader, 2)?;
    }
    let second = read_unit(&mut right_reader, true, &huff)?;
    if left + second + skip * 8 > SECOND_UNIT_BITS {
        return Err("sound-unit fields overlap".to_string());
    }
    Ok((left, second))
}

/// One emitted frame plus the `emit_frame` statistics dictionary.
#[derive(Debug, Clone)]
pub struct FrameRow {
    pub first_bits: usize,
    pub second_bits: usize,
    pub path: &'static str,
    pub control: u32,
    pub first_parsed: usize,
    pub second_parsed: usize,
    pub gain_groups: usize,
    pub tones: usize,
}

/// `native_encoder.emit_frame`.
fn emit_frame(
    stage: &mut OnlineGainStage03,
    channel_decisions: &[ChannelGainDecisions],
) -> Result<(Vec<u8>, FrameRow)> {
    let budget = next_first_budget(&stage.root)?;
    let (raw_first, first_bits, meta) =
        first_native_shared(&stage.root, &channel_decisions[0], budget)?;
    let mut first = from_raw_unit_to_sink(&raw_first, first_bits)?;
    let mut second = join_head(&stage.root)?;
    let budget2 = native_second_unit_budget(&stage.root, first_bits as i64)?;

    let (second_native, path) = if budget2 < 0x28 {
        (emit_empty_second_unit(), PATH_EARLY_EXIT)
    } else {
        let (sink, route) = second_native_pcm(&stage.root, &channel_decisions[1], first_bits)?;
        match sink {
            Some(sink) => (sink, route),
            None => {
                if route == PATH_BYPASS {
                    let (sink, _bypass_meta) =
                        second_bypass_pcm(&stage.root, &channel_decisions[1], first_bits)?;

                    (sink, PATH_BYPASS_RECONSTRUCTED)
                } else {
                    return Err(format!(
                        "Unreconstructed LP4 second path: {route}, frame budget={budget2}"
                    ));
                }
            }
        }
    };
    second.write_sink(&second_native);
    let frame = pack_joint_frame(&mut first, &mut second)?;
    let (first_parsed, second_parsed) = inspect_frame(&frame)?;
    let row = FrameRow {
        first_bits,
        second_bits: second.pos() - 12,
        path,
        control: dword(&stage.root, 0xb88)?,
        first_parsed,
        second_parsed,
        gain_groups: meta.gain_groups,
        tones: meta.tones,
    };
    Ok((frame, row))
}

#[derive(Debug, Default, Clone)]
pub struct Lp4Stats {
    pub coded_frames: usize,
    pub flush_processed: usize,
    pub path_normal: usize,
    pub path_bypass: usize,
    pub path_early_exit: usize,
    pub first_bits_total: usize,
    pub second_bits_total: usize,
    pub gain_groups_total: i64,
    pub tone_groups_total: i64,
    pub low_budget_frames: Vec<usize>,
}

/// Streaming LP4 encoder: one shared LP2 DSP front end, joint-stereo output.
pub struct Lp4Encoder {
    stage03: OnlineGainStage03,
    primed: bool,
    pub stats: Lp4Stats,
}

impl Lp4Encoder {
    pub fn new() -> Result<Self> {
        Ok(Lp4Encoder {
            stage03: OnlineGainStage03::new_lp4()?,
            primed: false,
            stats: Lp4Stats::default(),
        })
    }

    /// Feed one 4096-byte PCM block; `None` for the suppressed priming packet.
    pub fn process_block(&mut self, block: &[u8], index: usize) -> Result<Option<Vec<u8>>> {
        if block.len() != PCM_FRAME_BYTES {
            return Err(format!(
                "PCM block must be {PCM_FRAME_BYTES} bytes, got {}",
                block.len()
            ));
        }
        let channel_info = self.stage03.process_frame(block)?;
        if !self.primed {
            self.primed = true;
            return Ok(None);
        }
        let (frame, row) = emit_frame(&mut self.stage03, &channel_info)?;
        if frame.len() != FRAME_BYTES {
            return Err(format!("wrong LP4 frame length at block {index}"));
        }
        self.stats.coded_frames += 1;
        self.stats.first_bits_total += row.first_bits;
        self.stats.second_bits_total += row.second_bits;
        self.stats.gain_groups_total += row.gain_groups as i64;
        self.stats.tone_groups_total += row.tones as i64;
        if row.path == PATH_NORMAL {
            self.stats.path_normal += 1;
        } else if row.path == PATH_BYPASS_RECONSTRUCTED {
            self.stats.path_bypass += 1;
        } else if row.path == PATH_EARLY_EXIT {
            self.stats.path_early_exit += 1;
            self.stats
                .low_budget_frames
                .push(self.stats.coded_frames - 1);
        } else {
            return Err(format!("Unreconstructed LP4 second path: {}", row.path));
        }
        Ok(Some(frame))
    }
}
#[derive(Debug, Clone)]
pub struct Lp4EncodeSummary {
    pub status: &'static str,
    pub input_sha256: String,
    pub output_sha256: String,
    pub payload_sha256: String,
    pub source_samples_per_channel: usize,
    pub source_blocks: usize,
    pub source_blocks_used: usize,
    pub frames: usize,
    pub pcm_priming_blocks: usize,
    pub finalize_zero_blocks: usize,
    pub second_native: usize,
    pub second_bypass: usize,
    pub second_early_exit: usize,
    pub first_bits_total: usize,
    pub second_bits_total: usize,
    pub gain_groups_total: i64,
    pub tone_groups_total: i64,
    pub low_budget_frames: Vec<usize>,
    pub elapsed_seconds: f64,
    pub output_bytes: u64,
}

/// Encode `src` into an LP4 `.oma`, streaming to a private temporary file.
///
/// The driver is deliberately the same shape as the LP2 one: the only
/// differences are the header, the frame size and the joint-stereo encoder.
pub fn encode_wav(
    src: &Path,
    dst: &Path,
    max_source_blocks: Option<usize>,
    total_out: &mut usize,
    on_progress: &mut dyn FnMut(usize, usize, usize),
) -> Result<Lp4EncodeSummary> {
    if let Some(blocks) = max_source_blocks {
        if blocks < 1 {
            return Err("max_source_blocks must be >=1".to_string());
        }
    }
    if same_path(src, dst) {
        return Err("output would overwrite input".to_string());
    }
    let info = inspect(src)?;
    let original_blocks = info.full_input_blocks();
    let partial = max_source_blocks.map_or(false, |blocks| blocks < original_blocks);
    let pending_final_pcm = (info.samples_per_channel() as u64 * 4) % BATCH_BYTES;
    let finalize_zero_blocks = if pending_final_pcm != 0 {
        FINALIZE_ZERO_BLOCKS
    } else {
        0
    };
    let cutoff = match max_source_blocks {
        Some(blocks) => std::cmp::min(blocks, original_blocks),
        None => original_blocks,
    };
    let started = Instant::now();
    let pcm_sha = sha256_file(src, 1024 * 1024)?;
    if let Some(parent) = dst.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
    }

    let mut encoder = Lp4Encoder::new()?;
    let temp = unique_temp_path(dst);
    let mut payload_digest = Sha256::new();
    let mut output_digest = Sha256::new();
    let header = lp4_header();
    let mut written: u64 = 0;
    let mut reader = WavReader::open(src)?;
    let total_blocks = cutoff + if partial { 0 } else { finalize_zero_blocks };
    *total_out = total_blocks;

    let outcome: Result<()> = (|| {
        let mut out = new_output(&temp)?;
        out.write_all(&header)
            .map_err(|error| format!("cannot write {}: {error}", temp.display()))?;
        written += header.len() as u64;
        output_digest.update(&header);
        let mut processed = 0usize;
        let zero_padding = vec![0u8; BLOCK_BYTES];
        for index in 0..total_blocks {
            let block = if index < cutoff {
                reader.read_block(index)?
            } else {
                encoder.stats.flush_processed += 1;
                zero_padding.clone()
            };
            match encoder.process_block(&block, index)? {
                Some(frame) => {
                    out.write_all(&frame)
                        .map_err(|error| format!("cannot write {}: {error}", temp.display()))?;
                    written += frame.len() as u64;
                    payload_digest.update(&frame);
                    output_digest.update(&frame);
                }
                None => {}
            }
            processed += 1;
            on_progress(processed, total_blocks, encoder.stats.coded_frames);
        }
        if !partial {
            let expected = if finalize_zero_blocks == 0 {
                original_blocks.saturating_sub(1)
            } else {
                original_blocks + 2
            };
            if encoder.stats.coded_frames != expected {
                return Err(format!(
                    "Finalize frame count mismatch, expected {expected}, got {}",
                    encoder.stats.coded_frames
                ));
            }
        }
        out.flush()
            .map_err(|error| format!("cannot flush: {error}"))?;
        Ok(())
    })();

    if let Err(error) = outcome {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    if std::fs::rename(&temp, dst).is_err() {
        let _ = std::fs::remove_file(dst);
        if let Err(error) = std::fs::rename(&temp, dst) {
            let _ = std::fs::remove_file(&temp);
            return Err(format!("cannot replace {}: {error}", dst.display()));
        }
    }

    Ok(Lp4EncodeSummary {
        status: if partial {
            "ENCODED_PREFIX_UNVERIFIED"
        } else {
            "ENCODED_FULL_UNVERIFIED"
        },
        input_sha256: pcm_sha,
        output_sha256: output_digest.finish_hex(),
        payload_sha256: payload_digest.finish_hex(),
        source_samples_per_channel: info.samples_per_channel(),
        source_blocks: original_blocks,
        source_blocks_used: cutoff,
        frames: encoder.stats.coded_frames,
        pcm_priming_blocks: 1,
        finalize_zero_blocks: encoder.stats.flush_processed,
        second_native: encoder.stats.path_normal,
        second_bypass: encoder.stats.path_bypass,
        second_early_exit: encoder.stats.path_early_exit,
        first_bits_total: encoder.stats.first_bits_total,
        second_bits_total: encoder.stats.second_bits_total,
        gain_groups_total: encoder.stats.gain_groups_total,
        tone_groups_total: encoder.stats.tone_groups_total,
        low_budget_frames: encoder.stats.low_budget_frames.clone(),
        elapsed_seconds: started.elapsed().as_secs_f64(),
        output_bytes: written,
    })
}
