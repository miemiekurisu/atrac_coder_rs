//! Ported reference LP2 bit allocator.
//!
//! Two original entry states are reproduced: the main allocation path
//! `+0x017E5FD8..+0x017E67E6` and the candidate bypass path
//! `+0x017E6A10..+0x017E6D33..+0x017E61D7..+0x017E67E6`.  Both share the
//! common `+0x017E61D7` suffix exactly like the native code does.
//!
//! Every fixed table comes from [`crate::tables2`]; nothing is loaded from
//! Reference data files at runtime.

use crate::bytes::{as_i32, as_u32};
use crate::quantizer::{estimate_native_simd, quantize_four, update_band_words};
use crate::stage09::{Snapshot, SnapshotStage};
use crate::tables2::{
    BAND_BASE_BITS, BAND_BOUNDS, BAND_WIDTHS, DISCOUNT_PER_LOW_GROUP, GREEDY_BITS, GREEDY_NEW_BITS,
    LEVEL_SUM_LIMITS, NEIGHBOR_COEFF, PRUNE_THRESHOLD,
};

pub type Result<T> = std::result::Result<T, String>;

fn fail<T>(message: &str) -> Result<T> {
    Err(message.to_string())
}

/// Base address the native work pool uses inside its candidate pointers.
pub const WORK_BASE: i64 = 0x2000_0000;

/// Byte offsets inside the allocator's local stack frame, as word indices.
const W_BANDS: usize = 0x1c / 4;
const W_BUDGET: usize = 0x14 / 4;
const W_MODE: usize = 0x24 / 4;

fn stack_get(stack: &[u32], byte_offset: usize) -> i64 {
    as_i32(u64::from(stack[byte_offset / 4]) as i64) as i64
}

fn stack_put(stack: &mut [u32], byte_offset: usize, value: i64) {
    stack[byte_offset / 4] = as_u32(value);
}

fn work_get(work: &[u32], byte_offset: usize) -> i64 {
    as_i32(u64::from(work[byte_offset / 4]) as i64) as i64
}

fn work_put(work: &mut [u32], byte_offset: usize, value: i64) {
    work[byte_offset / 4] = as_u32(value);
}

fn scale_get(work: &[u32], band: usize) -> i64 {
    work_get(work, 0x80 + band * 4)
}

fn scale_put(work: &mut [u32], band: usize, value: i64) {
    work_put(work, 0x80 + band * 4, value)
}

/// Arithmetic right shift of the low 32 bits, matching `sar(v, n)`.
fn sar(value: i64, shift: u32) -> i64 {
    i64::from(as_i32(value)) >> shift
}

/// C-style truncating 32-bit division, including the original divide error.
fn tdiv(numerator: i64, divisor: i64) -> Result<i64> {
    if divisor == 0 {
        return fail("original allocator would trigger divide error");
    }
    let quotient = numerator.abs() / divisor.abs();
    Ok(if (numerator < 0) != (divisor < 0) {
        -quotient
    } else {
        quotient
    })
}

/// Reference `+0x169B0`: maximal 4-coefficient level from raw float32 words.
pub fn level_of_four(raw: &[u32]) -> i32 {
    let mut doubled_max = 0u32;
    for &word in &raw[..4] {
        let doubled = word.wrapping_mul(2);
        if doubled > doubled_max {
            doubled_max = doubled;
        }
    }
    let exponent = (doubled_max >> 24) as i64;
    let mantissa = doubled_max & 0x00ff_ffff;
    let level = exponent * 3 - 0x16c + i64::from(mantissa >= 0x0096_5fea)
        - i64::from(mantissa < 0x0042_8a30);
    if (0..=63).contains(&level) {
        level as i32
    } else {
        0
    }
}

/// Native `+0x142A0` SIMD bit-cost callback for one band.
fn band_cost(coefficients: &[f32], tier: i64, scale: i64, band: usize) -> Result<i64> {
    let begin = BAND_BOUNDS[band] as usize;
    let stop = BAND_BOUNDS[band + 1] as usize;
    estimate_native_simd(
        tier as usize,
        as_i32(scale),
        BAND_WIDTHS[band] as usize,
        &coefficients[begin..stop],
    )
    .map_err(|error| error.into())
}

/// Float32 bit patterns reinterpreted the way the reference views them.
fn float_words(spectrum: &[u32]) -> Vec<f32> {
    spectrum.iter().map(|&bits| f32::from_bits(bits)).collect()
}

// ---------------------------------------------------------------------
// Part 2: masked-band pruning at +0x017E61D7..+0x017E62A9 (+0x16810 cost)
// ---------------------------------------------------------------------

/// Unsigned read at a byte offset, matching reference `int(np.uint32)`.
fn uu(words: &[u32], byte_offset: usize) -> i64 {
    i64::from(words[byte_offset / 4])
}

/// Unsigned write at a byte offset, matching reference `& 0xffffffff`.
fn pu(words: &mut [u32], byte_offset: usize, value: i64) {
    words[byte_offset / 4] = as_u32(value);
}

/// Signed value of one raw word, matching reference `i32()`/`signed32()`.
fn signed_word(word: u32) -> i64 {
    i64::from(as_i32(i64::from(word)))
}

/// Byte length of the native bypass node pool.
const NODE_POOL_BYTES: usize = 0xc80;

/// Reference `ref_allocator_band_prune.count_band_bits` (+0x017E6810).
fn count_band_bits(tier: i64, scale: i64, levels: &[u32], start: usize, width: i64) -> Result<i64> {
    if !(0..=7).contains(&tier) {
        return fail("band codebook tier outside 0..7");
    }
    if width % 4 != 0 {
        return fail("band width is not a multiple of four");
    }
    let index = tier as usize;
    let threshold = scale - i64::from(PRUNE_THRESHOLD[index]);
    let mut cost = i64::from(BAND_BASE_BITS[index]) * width + 60;
    let first = start / 4;
    let stop = (start + width as usize) / 4;
    if stop > levels.len() {
        return fail("spectral level window exceeds the native stack image");
    }
    for &level in &levels[first..stop] {
        if i64::from(level) < threshold {
            cost -= i64::from(DISCOUNT_PER_LOW_GROUP[index]);
        }
    }
    Ok(cost)
}

/// Reference `prune_and_measure`: masked-band pruning at +0x161D7..+0x162A9.
fn prune_and_measure(work: &[u32], stack: &[u32]) -> Result<(Vec<u32>, i64, i64, i64, i64, i64)> {
    let mut w = work.to_vec();
    if w.len() < 0x180 / 4 {
        return fail("allocator work shorter than the band header");
    }
    let levels_base = 0x130 / 4;
    let scores_base = 0x30 / 4;
    if stack.len() < levels_base + 256 {
        return fail("allocator stack too small for spectral levels");
    }
    if stack.len() < scores_base + 32 {
        return fail("allocator stack too small for band scores");
    }
    let band_count = uu(stack, 0x1c);
    let mut remaining = uu(stack, 0x14);
    if !(0..=32).contains(&band_count) {
        return fail("bad band count");
    }
    let count = band_count as usize;
    let spectral_levels = &stack[levels_base..levels_base + 256];
    let scores: Vec<i64> = stack[scores_base..scores_base + 32]
        .iter()
        .map(|&word| signed_word(word))
        .collect();
    let mut bit_cost = 0i64;
    let mut tier7_width = 0i64;
    let mut active_width = 0i64;
    for i in 0..count {
        let tier = uu(&w, i * 4);
        if tier == 0 {
            continue;
        }
        let current = scores[i];
        let masked_left = i > 1 && current < i64::from(as_i32(scores[i - 1] - 0xf00));
        let masked_right = i + 1 < count && current < i64::from(as_i32(scores[i + 1] - 0x1400));
        if masked_left || masked_right {
            pu(&mut w, i * 4, 0);
            continue;
        }
        let width = i64::from(BAND_WIDTHS[i]);
        active_width += width;
        if tier == 7 {
            tier7_width += width;
        }
        bit_cost += count_band_bits(
            tier,
            uu(&w, 0x80 + i * 4),
            spectral_levels,
            BAND_BOUNDS[i] as usize,
            width,
        )?;
    }
    let mut last = count as i64 - 1;
    while last > 0 && w[last as usize] == 0 {
        last -= 1;
        remaining += 3;
    }
    let active_groups = last + 1;
    pu(&mut w, 0x100, active_groups);
    Ok((
        w,
        bit_cost,
        active_width,
        tier7_width,
        remaining,
        active_groups,
    ))
}

// ---------------------------------------------------------------------
// Part 3: trailing-group overhead helper +0x017E68E0..+0x017E6987
// ---------------------------------------------------------------------

/// Reference `ref_allocator_extra_overhead.extra_overhead`.
fn extra_overhead(
    work: &[u32],
    mode_flag: i64,
    history_bits: i64,
    group_flags: &[u32],
    channel_marks: &[u32],
) -> Result<(Vec<u32>, i64)> {
    let mut w = work.to_vec();
    if w.len() < 0x180 / 4 {
        return fail("allocator work shorter than the group header");
    }
    if channel_marks.len() % 32 != 0 {
        return fail("channel marks must be whole rows of 32 words");
    }
    let rows = channel_marks.len() / 32;
    if mode_flag != 0 && (history_bits & 7) != 7 {
        return Ok((w, 0));
    }
    let group_count = uu(&w, 0x104);
    let channels = uu(&w, 0x10c);
    if !(1..=32).contains(&group_count) || !(0..=rows as i64).contains(&channels) {
        return Err(format!(
            "invalid group/channel counts ({group_count},{channels})"
        ));
    }
    if group_flags.len() < group_count as usize {
        return fail("group flags shorter than the group count");
    }
    let mut current = group_count as usize - 1;
    while current > 0 {
        if group_flags[current] != 0 {
            break;
        }
        let mut marked = false;
        for row in 0..channels as usize {
            if channel_marks[row * 32 + current] != 0 {
                marked = true;
                break;
            }
        }
        if marked {
            break;
        }
        current -= 1;
    }
    let new_count = current as i64 + 1;
    pu(&mut w, 0x104, new_count);
    Ok((w, (channels + 3) * (group_count - new_count)))
}

// ---------------------------------------------------------------------
// Part 4: budget feedback +0x017E62BF..+0x017E63DF
// ---------------------------------------------------------------------

/// Reference `ref_allocator_budget_feedback.budget_feedback`.
fn budget_feedback(
    work: &[u32],
    stack: &[u32],
    bitcost: i64,
    alloc_budget: i64,
    active_width: i64,
) -> Result<(Vec<u32>, Vec<u32>)> {
    let mut w = work.to_vec();
    let mut s = stack.to_vec();
    if w.len() < 0x180 / 4 || s.len() < 0x530 / 4 {
        return fail("budget feedback needs 0x180 work words and a 0x530 stack");
    }
    let mut bitcost = as_i32(bitcost) as i64;
    let mut alloc_budget = as_i32(alloc_budget) as i64;
    let mut active_width = as_i32(active_width) as i64;
    let _ = &mut bitcost;
    let _ = &mut alloc_budget;
    stack_put(&mut s, 0x14, alloc_budget);
    let ebx = as_i32(alloc_budget * 10) as i64;
    if ebx > bitcost {
        active_width = as_i32(active_width - stack_get(&s, 0x18)) as i64;
        stack_put(&mut s, 0x20, active_width);
        if active_width == 0 {
            return Ok((w, s));
        }
    }
    let correction_base = if alloc_budget < 600 {
        alloc_budget * 10
    } else {
        alloc_budget * 9
    };
    let delta = as_i32(correction_base - bitcost) as i64;
    let numerator = as_i32(delta << 10) as i64;
    let divisor = as_i32(active_width * 10) as i64;
    let mut ratio = as_i32(tdiv(numerator, divisor)?) as i64;
    stack_put(&mut s, 0x20, ratio);
    if delta >= 0 || stack_get(&s, 0x24) != 10 {
        return Ok((w, s));
    }
    ratio = as_i32(ratio + (ratio >> 3)) as i64;
    stack_put(&mut s, 0x20, ratio);
    let first = as_i32(stack_get(&s, 0x30) - ratio) as i64;
    stack_put(&mut s, 0x30, first);
    let triple = as_i32(ratio * 3) as i64;
    let shifted = as_i32((triple << 4) - ratio) as i64;
    let adjust = sar(as_i32(shifted << 2) as i64, 8);
    let second_score = as_i32(stack_get(&s, 0x34) - adjust) as i64;
    stack_put(&mut s, 0x34, second_score);
    let second = sar(as_i32(triple * 32 + ratio) as i64, 8);
    for index in 2..8usize {
        let value = as_i32(stack_get(&s, 0x30 + index * 4) - second) as i64;
        stack_put(&mut s, 0x30 + index * 4, value);
    }
    let third = sar(as_i32(as_i32(ratio * 74) as i64) as i64, 8);
    for index in 8..18usize {
        let value = as_i32(stack_get(&s, 0x30 + index * 4) - third) as i64;
        stack_put(&mut s, 0x30 + index * 4, value);
    }
    for index in 0..18usize {
        let current = scale_get(&w, index);
        if (as_i32(stack_get(&s, 0x30 + index * 4) + ratio) as i64) < 0 && current < 63 {
            scale_put(&mut w, index, current + 1);
        }
    }
    let bands = stack_get(&s, 0x1c);
    if bands > 32 {
        return fail("band score feedback beyond the native band array");
    }
    let mut index = 18usize;
    while (index as i64) < bands {
        let score = as_i32(stack_get(&s, 0x30 + index * 4) + ratio) as i64;
        if score < 1024 {
            let inc = (score - 1024) >> 10;
            let existing = scale_get(&w, index);
            let scale = as_i32(existing - inc) as i64;
            scale_put(&mut w, index, scale.min(63));
        }
        index += 1;
    }
    Ok((w, s))
}

// ---------------------------------------------------------------------
// Part 5: candidate prepass +0x017E63DF..+0x017E65D8
// ---------------------------------------------------------------------

/// Reference `ref_allocator_final_prepare.prepare_final_greedy`.
fn prepare_final_greedy(
    work: &[u32],
    stack: &[u32],
    spectrum: &[u32],
    prev_ebp: i64,
    prev_ebx: i64,
    priority_boost: bool,
) -> Result<(Vec<u32>, Vec<u32>, i64)> {
    if !(0..=32).contains(&prev_ebp) {
        return Err(format!("invalid previous active count ({prev_ebp})"));
    }
    let mut w = work.to_vec();
    let mut s = stack.to_vec();
    if w.len() < 0x180 / 4 || s.len() < 0x530 / 4 {
        return fail("candidate prepass needs 0x180 work words and a 0x530 stack");
    }
    if spectrum.len() != 1024 {
        return fail("candidate prepass needs exactly 1024 spectral words");
    }
    let coeff = float_words(spectrum);
    let bands = stack_get(&s, 0x1c);
    if bands > 32 {
        return Err(format!("invalid band count ({bands})"));
    }
    let bands = bands.max(0) as usize;
    stack_put(&mut s, 0x18, prev_ebp - 1);
    let mut ebx = as_i32(prev_ebx) as i64;
    let levels: Vec<u32> = s[0x130 / 4..0x130 / 4 + 256].to_vec();
    for step in 0..prev_ebp {
        let i = prev_ebp - 1 - step;
        if work_get(&w, (i * 4) as usize) == 0 {
            continue;
        }
        let mode = stack_get(&s, 0x24);
        let value = as_i32(stack_get(&s, 0x30 + i as usize * 4) + stack_get(&s, 0x20)) as i64;
        let tier = (value >> ((mode & 31) as u32)).clamp(1, 7);
        work_put(&mut w, (i * 4) as usize, tier);
        let cost0 = count_band_bits(
            tier,
            work_get(&w, 0x80 + i as usize * 4),
            &levels,
            BAND_BOUNDS[i as usize] as usize,
            i64::from(BAND_WIDTHS[i as usize]),
        )?;
        ebx = as_i32(ebx - cost0) as i64;
        stack_put(&mut s, 0x30 + 4 * i as usize, ebx);
    }
    let mut prev_sum = 0i64;
    for i in 0..bands {
        let mut tier = work_get(&w, i * 4);
        if tier == 0 {
            stack_put(&mut s, 0xb0 + i * 4, -1);
            continue;
        }
        let remaining = stack_get(&s, 0x14) - prev_sum;
        if i64::from(BAND_WIDTHS[i]) > 2 * remaining - 16 {
            work_put(&mut w, i * 4, 0);
            stack_put(&mut s, 0xb0 + i * 4, -1);
            continue;
        }
        let score = as_i32(stack_get(&s, 0x30 + i * 4) - prev_sum * 10) as i64;
        if tier < 7 && score > 0xfa0 {
            tier += 1;
            work_put(&mut w, i * 4, tier);
        } else if i > 0 && score < 0x12c {
            if tier > 1 {
                tier -= 1;
                work_put(&mut w, i * 4, tier);
            } else if work_get(&w, 0x80 + i * 4) != 63 {
                let bumped = work_get(&w, 0x80 + i * 4) + 1;
                work_put(&mut w, 0x80 + i * 4, bumped);
            }
        }
        let scale = work_get(&w, 0x80 + i * 4);
        let cost = band_cost(&coeff, tier, scale, i)?;
        stack_put(&mut s, 0x30 + i * 4, cost);
        if cost * 2 == i64::from(GREEDY_BITS[tier as usize]) * i64::from(BAND_WIDTHS[i]) + 12 {
            work_put(&mut w, i * 4, 0);
            stack_put(&mut s, 0xb0 + i * 4, -1);
        } else {
            prev_sum += cost;
            stack_put(&mut s, 0xb0 + i * 4, scale);
        }
    }
    let mut last = prev_ebp - 1;
    let mut budget = stack_get(&s, 0x14);
    while last > 0 && work_get(&w, (last * 4) as usize) == 0 {
        last -= 1;
        budget += 3;
    }
    stack_put(&mut s, 0x14, budget);
    stack_put(&mut s, 0x24, budget - prev_sum);
    let n_active = last + 1;
    work_put(&mut w, 0x100, n_active);
    stack_put(&mut s, 0x10, 0);
    if priority_boost {
        let limit = 5usize.min(n_active.max(0) as usize);
        for i in 0..limit {
            let priority = stack_get(&s, 0xb0 + i * 4);
            if priority >= 0 {
                stack_put(&mut s, 0xb0 + i * 4, priority.max(64));
            }
        }
    }
    Ok((w, s, n_active))
}

// ---------------------------------------------------------------------
// Part 6: final greedy loop +0x017E65D8..+0x017E67E6
// ---------------------------------------------------------------------

/// One greedy iteration's live registers, as returned at `+0x017E67E6`.
#[derive(Clone, Debug)]
pub struct GreedyInfo {
    pub winner: i64,
    pub ebx: i64,
    pub old_cost: i64,
}

/// Reference `ref_allocator_final_greedy.greedy_step`.
fn greedy_step(
    work: &[u32],
    stack: &[u32],
    spectrum: &[u32],
    active_count: i64,
) -> Result<(Vec<u32>, Vec<u32>, bool, GreedyInfo)> {
    let mut w = work.to_vec();
    let mut s = stack.to_vec();
    if w.len() < 0x180 / 4 || s.len() < 0x530 / 4 {
        return fail("greedy step needs 0x180 work words and a 0x530 stack");
    }
    if spectrum.len() != 1024 {
        return fail("greedy step needs exactly 1024 spectral words");
    }
    let coeff = float_words(spectrum);
    let mut ebx = active_count;
    if !(1..=32).contains(&ebx) {
        return Err(format!("invalid active count ({ebx})"));
    }
    let mut winner = -1i64;
    let mut high = -1i64;
    for i in 0..ebx as usize {
        let value = stack_get(&s, 0xb0 + i * 4);
        if high < value {
            high = value;
            winner = i as i64;
        }
    }
    if high < 0 {
        return Ok((
            w,
            s,
            true,
            GreedyInfo {
                winner: -1,
                ebx,
                old_cost: 0,
            },
        ));
    }
    let i = winner as usize;
    let mut old_cost = stack_get(&s, 0x30 + 4 * i);
    stack_put(&mut s, 0xb0 + 4 * i, -1);
    let budget = stack_get(&s, 0x14);
    let consumed = stack_get(&s, 0x10);
    let tier = work_get(&w, i * 4);
    let mut scale = work_get(&w, 0x80 + i * 4);
    if !(0..=7).contains(&tier) {
        return Err(format!("invalid greedy tier ({tier})"));
    }
    if consumed + old_cost > budget {
        let bit_upper = i64::from(GREEDY_BITS[tier as usize]) * (i64::from(BAND_WIDTHS[i]) / 2) + 6;
        stack_put(&mut s, 0x18, bit_upper);
        ebx -= 1;
        while ebx > i as i64 {
            if work_get(&w, (ebx * 4) as usize) != 0 && stack_get(&s, 0xb0 + 4 * ebx as usize) == -1
            {
                break;
            }
            work_put(&mut w, (ebx * 4) as usize, 0);
            stack_put(&mut s, 0xb0 + 4 * ebx as usize, -1);
            let refund = stack_get(&s, 0x14) + 3;
            stack_put(&mut s, 0x14, refund);
            ebx -= 1;
        }
        ebx += 1;
        work_put(&mut w, 0x100, ebx);
        if consumed + old_cost > stack_get(&s, 0x14) {
            loop {
                scale += 1;
                work_put(&mut w, 0x80 + i * 4, scale);
                if scale >= 64 || old_cost <= bit_upper {
                    break;
                }
                old_cost = band_cost(&coeff, tier, scale, i)?;
                if consumed + old_cost <= stack_get(&s, 0x14) {
                    break;
                }
            }
        }
    } else if tier < 7 {
        let next_lower =
            i64::from(GREEDY_NEW_BITS[tier as usize]) * (i64::from(BAND_WIDTHS[i]) / 2);
        if next_lower < budget - consumed - 7 {
            let mut candidate = tier + 1;
            if stack_get(&s, 0x24) > 4 * i64::from(BAND_WIDTHS[i]) && candidate < 7 {
                candidate += 1;
            }
            stack_put(&mut s, 0x18, candidate);
            let fresh_cost = band_cost(&coeff, candidate, scale, i)?;
            if 0.max(stack_get(&s, 0x24)) >= fresh_cost - old_cost {
                work_put(&mut w, i * 4, candidate);
                let slack = stack_get(&s, 0x24) + old_cost - fresh_cost;
                stack_put(&mut s, 0x24, slack);
                old_cost = fresh_cost;
            }
        }
    }
    if consumed + old_cost <= stack_get(&s, 0x14) {
        stack_put(&mut s, 0x10, consumed + old_cost);
    } else {
        let slack = stack_get(&s, 0x24) + old_cost;
        stack_put(&mut s, 0x24, slack);
        work_put(&mut w, i * 4, 0);
    }
    Ok((
        w,
        s,
        false,
        GreedyInfo {
            winner: i as i64,
            ebx,
            old_cost,
        },
    ))
}

// ---------------------------------------------------------------------
// Part 7: main nonzero allocation pass +0x017E5FD8..+0x017E61D7
// ---------------------------------------------------------------------

/// Reference `ref_allocator_nonzero_pass.allocate_initial_pass`.
fn allocate_initial_pass(
    work: &[u32],
    stack: &[u32],
    spectrum: &[u32],
    native_unit_budget: Option<u32>,
) -> Result<(Vec<u32>, Vec<u32>)> {
    let mut w = work.to_vec();
    let mut st = stack.to_vec();
    if spectrum.len() != 1024 {
        return fail("require exactly 1024 spectrum coefficients");
    }
    if w.len() < 0x180 / 4 || st.len() < 0x530 / 4 {
        return fail("initial pass needs 0x180 work words and a 0x530 stack");
    }
    let bands = uu(&st, 0x1c);
    let mode = uu(&st, 0x24);
    let input_budget = uu(&st, 0x14);
    let unit_budget = i64::from(native_unit_budget.unwrap_or(input_budget as u32));
    if !(0..=32).contains(&bands) {
        return fail("bad band count");
    }
    if mode != 10 && mode != 11 {
        return fail("bad allocation mode tag");
    }
    for i in 0..bands as usize {
        let x = work_get(&w, 0x80 + i * 4);
        let width = i64::from(BAND_WIDTHS[i]);
        if x >= 0 {
            if mode == 10 {
                if as_i32(width * x) as i64 > as_i32(uu(&st, 0xb0 + i * 4) * 8) as i64 {
                    let bumped = uu(&st, 0x30 + i * 4) + 256;
                    pu(&mut st, 0x30 + i * 4, bumped);
                }
            } else {
                if (as_i32(width * x) as i64) < (as_i32(uu(&st, 0xb0 + i * 4) * 5) as i64) && x < 62
                {
                    let incremented = x + 1;
                    work_put(&mut w, 0x80 + i * 4, incremented);
                }
                let current = work_get(&w, 0x80 + i * 4);
                if current < 62 {
                    work_put(&mut w, 0x80 + i * 4, current + 1);
                }
            }
            continue;
        }
        let begin = BAND_BOUNDS[i] as usize / 4;
        let stop = BAND_BOUNDS[i + 1] as usize / 4;
        let mut max_level = i64::MIN;
        let mut sum_levels = 0i64;
        for j in begin..stop {
            let value = i64::from(level_of_four(&spectrum[4 * j..4 * j + 4]));
            sum_levels += value;
            if value > max_level {
                max_level = value;
            }
            pu(&mut st, 0x130 + j * 4, value);
        }
        work_put(&mut w, 0x80 + i * 4, max_level);
        let original_tier = uu(&w, i * 4);
        let mut tier = 0i64;
        if original_tier != 0 {
            let selection = (((original_tier - 1) / 2) as usize).min(4);
            let mut delta = as_i32(i64::from(NEIGHBOR_COEFF[selection]) * (max_level + x)) as i64;
            if unit_budget < 1100 {
                delta = as_i32(delta * 2) as i64;
            } else if width <= 16 && stack_get(&st, 0x30 + i * 4) > 0x1800 {
                let cap = stack_get(&st, 0x30 + i * 4) - 0x400;
                delta = as_i32(delta * 2) as i64;
                if delta >= cap {
                    delta = cap;
                }
            }
            if i > 1 {
                let adjusted = stack_get(&st, 0x30 + (i - 1) * 4) - (delta >> 3);
                pu(&mut st, 0x30 + (i - 1) * 4, adjusted);
            }
            if i < 31 {
                let adjusted = stack_get(&st, 0x30 + (i + 1) * 4) - (delta >> 2);
                pu(&mut st, 0x30 + (i + 1) * 4, adjusted);
            }
            let adjusted = stack_get(&st, 0x30 + i * 4) - delta;
            pu(&mut st, 0x30 + i * 4, adjusted);
        } else {
            let bumped = uu(&st, 0x30 + i * 4) + 256;
            pu(&mut st, 0x30 + i * 4, bumped);
        }
        if max_level > 7 && sum_levels > i64::from(LEVEL_SUM_LIMITS[i]) {
            let score = stack_get(&st, 0x30 + i * 4);
            if score >= 0x400 || unit_budget > 0x708 {
                tier = (score >> (mode as u32)).clamp(1, 7);
            }
        }
        work_put(&mut w, i * 4, tier);
    }
    Ok((w, st))
}

// ---------------------------------------------------------------------
// Part 8: candidate bypass +0x017E6A10..+0x017E6AB3, +0x017E6AB3..+0x017E6C7D
//         and +0x017E6C7D..+0x017E6D33.
// ---------------------------------------------------------------------

/// Diagnostics collected by the reference bypass loop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BypassStats {
    /// Candidate scan passes that reached a fixed point.
    pub passes: usize,
    /// Group quantizer invocations (+0x017E6D40).
    pub quant_calls: usize,
    /// Candidate dispatch invocations (+0x017E6F30).
    pub dispatch_calls: usize,
    /// Node slots consumed when the loop stopped.
    pub count: i64,
    /// Byte-window markers written.
    pub markers: i64,
    /// Coefficient threshold tests executed.
    pub thresholds: i64,
    /// True when the budget or node limit stopped the loop early.
    pub early: bool,
}

/// Bounds-checked unsigned word read for bypass arithmetic.
fn read_word(words: &[u32], byte_offset: i64) -> Result<i64> {
    if byte_offset < 0 || byte_offset > (words.len() * 4) as i64 - 4 {
        return fail("native work word outside the image");
    }
    Ok(uu(words, byte_offset as usize))
}

/// Bounds-checked unsigned word write for bypass arithmetic.
fn write_word(words: &mut [u32], byte_offset: i64, value: i64) -> Result<()> {
    if byte_offset < 0 || byte_offset > (words.len() * 4) as i64 - 4 {
        return fail("native work word outside the image");
    }
    pu(words, byte_offset as usize, value);
    Ok(())
}

/// Reference `ref_bypass_branches.accept_spectral_coefficient`.
fn accept_spectral_coefficient(raw_bits: u32, threshold: u32) -> bool {
    raw_bits.wrapping_mul(2) >= (threshold & 0xffff_ffff)
}

/// Reference `ref_bypass_prefix.prepare_bypass_prefix`.
pub fn prepare_bypass_prefix(work: &[u32]) -> Result<(Vec<u32>, i64)> {
    if work.len() < 0x540 / 4 {
        return fail("reference bypass work buffer needs 0x540 bytes");
    }
    let mut w = work.to_vec();
    let bands = uu(&w, 0x100);
    let old_count = uu(&w, 0x104);
    if bands < 0 || bands > 32 {
        return fail("invalid reference active band count");
    }
    let max_segments = i64::from(BAND_BOUNDS[bands as usize]) >> 8;
    let mut cost = 22i64;
    if old_count < max_segments {
        cost += 3 * (max_segments - old_count);
        pu(&mut w, 0x104, max_segments);
    }
    for index in 0x110 / 4..0x110 / 4 + 0x10c {
        w[index] = 0;
    }
    for (offset, value) in [
        (0x120usize, 5i64),
        (0x338, 7),
        (0x33c, 3),
        (0x124, 3),
        (0x108, 1),
        (0x10c, 2),
    ] {
        pu(&mut w, offset, value);
    }
    Ok((w, cost))
}

/// Reference `ref_bypass_direct_loop.bypass_middle_direct`.
pub fn bypass_middle_direct(
    work: &[u32],
    spectrum: &[u32],
    initial_cost: i64,
    budget_limit: i64,
    enable_dispatch: bool,
) -> Result<(Vec<u32>, Vec<u32>, i64, BypassStats)> {
    if work.len() < 0xc80 / 4 {
        return fail("reference bypass loop needs a 0xC80 byte work image");
    }
    if spectrum.len() != 1024 {
        return fail("reference bypass loop needs 1024 spectrum words");
    }
    let mut w = work.to_vec();
    let mut s = spectrum.to_vec();
    let limit = as_i32(budget_limit) as i64;
    let bands = uu(&w, 0x100);
    if bands < 0 || bands > 32 {
        return fail("invalid reference active band count");
    }
    let bound = i64::from(BAND_BOUNDS[bands as usize]);
    let mut cost = initial_cost;
    let mut count: i64 = 0;
    let mut stats = BypassStats::default();
    let mut reached_fixed_point = false;
    for _round in 0..100 {
        stats.passes += 1;
        let before = count;
        let mut idx: i64 = 0;
        while idx < bound {
            stats.thresholds += 1;
            if !accept_spectral_coefficient(s[idx as usize], 0x8000_0000) {
                idx += 1;
                continue;
            }
            let mut node_off = 0x540 + 24 * count;
            count += 1;
            if node_off + 24 > 0xc80 as i64 {
                return fail("candidate node pool exhausted");
            }
            let clamped = idx.min(1020);
            write_word(&mut w, node_off + 0x10, clamped)?;
            let lv = i64::from(level_of_four(&s[clamped as usize..clamped as usize + 4]));
            let mut lane = if lv > 30 { 1i64 } else { 0i64 };
            let band = idx >> 6;
            let tier_slot0 = 0x128 + band * 32 + lane * 0x218;
            let tier_slot1 = 0x128 + band * 32 + (1 - lane) * 0x218;
            if read_word(&w, tier_slot0)? == 7 {
                lane = 1 - lane;
                if read_word(&w, tier_slot1)? == 7 {
                    if !enable_dispatch {
                        return fail("native candidate dispatch required at +0x017E6F30");
                    }
                    lane = 1 - lane;
                    count -= 1;
                    let group_base = 0x110 + lane * 0x218 + band * 32;
                    let slot_base = group_base + 0x1c;
                    let mut minimum = lv;
                    let mut best: i64 = -1;
                    for k in 0..7i64 {
                        let old_ptr = read_word(&w, slot_base + k * 4)?;
                        let old_off = old_ptr - WORK_BASE;
                        if old_off < 0x540 || old_off >= 0xc80 {
                            return fail("candidate pointer outside node pool");
                        }
                        let cand_level = read_word(&w, old_off + 0x14)?;
                        if cand_level < minimum {
                            minimum = cand_level;
                            best = k;
                        }
                    }
                    stats.dispatch_calls += 1;
                    if best == -1 {
                        idx += 1;
                        continue;
                    }
                    let selected_ptr = read_word(&w, slot_base + best * 4)?;
                    let selected_off = selected_ptr - WORK_BASE;
                    if selected_off < 0x540 || selected_off >= 0xc80 {
                        return fail("candidate pointer outside node pool");
                    }
                    let previous_tier = read_word(&w, 0x120 + lane * 0x218)?;
                    let restore_count = read_word(&w, 0x124 + lane * 0x218)? + 1;
                    let old_index = read_word(&w, selected_off + 0x10)?;
                    if restore_count <= 0 || restore_count > 4 {
                        return fail("candidate restore count outside 1..4");
                    }
                    if old_index < 0 || old_index + restore_count > 1024 {
                        return fail("candidate restore window beyond the spectrum");
                    }
                    let selected_level = read_word(&w, selected_off + 0x14)?;
                    let node_words = (selected_off / 4) as usize;
                    let prior_words = old_index as usize;
                    let window = restore_count as usize;
                    let coeff: Vec<i32> = w[node_words..node_words + window]
                        .iter()
                        .map(|&word| as_i32(i64::from(word)))
                        .collect();
                    let prior: Vec<u32> = s[prior_words..prior_words + window].to_vec();
                    let restored = update_band_words(
                        previous_tier as usize,
                        as_i32(selected_level),
                        &coeff,
                        &prior,
                    )?;
                    s[prior_words..prior_words + window].copy_from_slice(&restored);
                    for k in best..6 {
                        let moved = read_word(&w, slot_base + (k + 1) * 4)?;
                        write_word(&mut w, slot_base + k * 4, moved)?;
                    }
                    let counter = read_word(&w, group_base + 0x18)? as u32;
                    write_word(
                        &mut w,
                        group_base + 0x18,
                        i64::from(counter.wrapping_sub(1)),
                    )?;
                    node_off = selected_off;
                }
            }
            let mark_off = 0x110 + lane * 0x218 + (idx >> 8) * 4;
            if read_word(&w, mark_off)? == 0 {
                write_word(&mut w, mark_off, 1)?;
                cost += 12;
                stats.markers += 1;
            }
            let block_base = 0x110 + lane * 0x218 + band * 32;
            let counter_off = block_base + 0x18;
            let slots = read_word(&w, counter_off)?;
            let slot_off = block_base + 0x1c + 4 * slots;
            if slot_off >= 0xc80 {
                return fail("candidate slot beyond the node pool");
            }
            write_word(&mut w, slot_off, WORK_BASE + node_off)?;
            write_word(&mut w, counter_off, slots + 1)?;
            let tier = read_word(&w, 0x110 + lane * 0x218 + 0x10)?;
            if tier != 5 && tier != 7 {
                return fail("bypass quantizer tier must be 5 or 7");
            }
            let location = read_word(&w, node_off + 0x10)?;
            if location < 0 || location + 4 > 1024 {
                return fail("candidate position beyond the spectrum");
            }
            let start = location as usize;
            let group_words = [
                f32::from_bits(s[start]),
                f32::from_bits(s[start + 1]),
                f32::from_bits(s[start + 2]),
                f32::from_bits(s[start + 3]),
            ];
            let quantized = quantize_four(tier as usize, &group_words)?;
            let node_words = (node_off / 4) as usize;
            w[node_words..node_words + 4].copy_from_slice(&quantized.symbols);
            write_word(&mut w, node_off + 0x14, i64::from(quantized.level))?;
            s[start..start + 4].copy_from_slice(&quantized.residual.map(f32::to_bits));
            stats.quant_calls += 1;
            cost += 0x1c + lane * 8;
            if cost > limit || count >= 64 {
                stats.count = count;
                stats.early = true;
                return Ok((w, s, cost, stats));
            }
            idx += 4;
        }
        if count == before {
            reached_fixed_point = true;
            break;
        }
    }
    if !reached_fixed_point {
        return fail("no fixed point after 100 candidate passes");
    }
    stats.count = count;
    Ok((w, s, cost, stats))
}

/// Reference `ref_bypass_tail.finalize_bypass_bands`.
pub fn finalize_bypass_bands(work: &[u32], spectral: &[u32]) -> Result<Vec<u32>> {
    if work.len() < 0x540 / 4 || spectral.len() != 1024 {
        return fail("requires >=0x540 bytes work and 1024 native float32 coefficient words");
    }
    let mut w = work.to_vec();
    let count = uu(&w, 0x100);
    if count < 0 || count > 32 {
        return fail("invalid band count");
    }
    for band in 0..count as usize {
        let mut maximum = 0i64;
        let stop = BAND_BOUNDS[band + 1] as usize;
        let mut index = BAND_BOUNDS[band] as usize;
        while index < stop {
            if index + 4 > spectral.len() {
                return fail("band window beyond the spectrum");
            }
            let level = i64::from(level_of_four(&spectral[index..index + 4]));
            if level > maximum {
                maximum = level;
            }
            index += 4;
        }
        w[band] = u32::from(maximum != 0);
        pu(&mut w, 0x80 + band * 4, maximum);
    }
    Ok(w)
}

/// Reference `ref_bypass_integrated.run_bypass` (whole +0x017E6A10 branch).
pub fn run_bypass(
    work: &[u32],
    spectrum: &[u32],
    budget_limit: i64,
) -> Result<(Vec<u32>, Vec<u32>, i64, BypassStats)> {
    let (prefix, prefix_cost) = prepare_bypass_prefix(work)?;
    let (middle, spec, cost, stats) =
        bypass_middle_direct(&prefix, spectrum, prefix_cost, budget_limit, true)?;
    let final_work = finalize_bypass_bands(&middle, &spec)?;
    Ok((final_work, spec, cost, stats))
}

// ---------------------------------------------------------------------
// Part 9: native allocator entries (`ref_full_allocator_r23`).
// ---------------------------------------------------------------------

/// Final allocator state for one native entry.
#[derive(Clone, Debug)]
pub struct AllocatorResult {
    /// Band header (and, for the bypass, the full 0xC80 pool in `bypass_work`).
    pub work: Vec<u32>,
    /// Mutated allocator stack frame.
    pub stack: Vec<u32>,
    /// Post-quantization float32 spectrum words.
    pub spectrum: Vec<u32>,
    /// Greedy refinement steps executed.
    pub steps: usize,
    /// Extra tonal-group overhead in bits.
    pub overhead: i64,
    /// Candidate loop diagnostics, bypass path only.
    pub bypass_stats: Option<BypassStats>,
    /// Complete two-lane tone node pool, bypass path only.
    pub bypass_work: Option<Vec<u32>>,
}

impl AllocatorResult {
    /// Per-band coding tiers.
    pub fn tiers(&self) -> Vec<i64> {
        (0..32).map(|band| uu(&self.work, band * 4)).collect()
    }

    /// Per-band scale factors.
    pub fn scale_factors(&self) -> Vec<i64> {
        (0..32)
            .map(|band| uu(&self.work, 0x80 + band * 4))
            .collect()
    }

    /// Active band count.
    pub fn active_bands(&self) -> i64 {
        uu(&self.work, 0x100)
    }
}

fn u32_copy(values: &[u32], size: usize, label: &str) -> Result<Vec<u32>> {
    if values.len() != size {
        return Err(format!(
            "{label}: expected {size} uint32 values, got {}",
            values.len()
        ));
    }
    Ok(values.to_vec())
}

/// Reference `_continue_at_61d7`: the shared +0x017E61D7..+0x017E67E6 suffix.
fn continue_at_61d7(
    work: &[u32],
    stack: &[u32],
    spectrum: &[u32],
    mode: i64,
    history: i64,
    flags: &[u32],
    marks: &[u32],
    priority_boost: bool,
) -> Result<AllocatorResult> {
    let (mut w, cost, width, tier7, mut remaining, bands) = prune_and_measure(work, stack)?;
    let (overhead_work, overhead) = extra_overhead(&w, mode, history, flags, marks)?;
    w = overhead_work;
    remaining += overhead;
    let mut st = stack.to_vec();
    for (offset, value) in [
        (0x10usize, cost),
        (0x14, remaining),
        (0x18, tier7),
        (0x1c, bands),
        (0x20, width),
    ] {
        pu(&mut st, offset, value);
    }
    let (feedback_work, feedback_stack) = budget_feedback(&w, &st, cost, remaining, width)?;
    w = feedback_work;
    st = feedback_stack;
    let (prepare_work, prepare_stack, mut active) = prepare_final_greedy(
        &w,
        &st,
        spectrum,
        uu(&st, 0x1c),
        uu(&st, 0x14) * 10,
        priority_boost,
    )?;
    w = prepare_work;
    st = prepare_stack;
    let mut steps = 0usize;
    let mut terminated = false;
    for step in 1..=40usize {
        steps = step;
        let (next_work, next_stack, done, info) = greedy_step(&w, &st, spectrum, active)?;
        w = next_work;
        st = next_stack;
        if done {
            terminated = true;
            break;
        }
        active = info.ebx;
    }
    if !terminated {
        return fail("reference greedy allocator did not terminate within 40 steps");
    }
    Ok(AllocatorResult {
        work: w,
        stack: st,
        spectrum: spectrum.to_vec(),
        steps,
        overhead,
        bypass_stats: None,
        bypass_work: None,
    })
}

/// Reference `run_main_5fd8`: normal scalar allocator entry.
fn run_main_5fd8(
    work: &[u32],
    caller_stack: &[u32],
    spectrum: &[u32],
    mode: i64,
    history: i64,
    flags: &[u32],
    marks: &[u32],
    priority_boost: bool,
    native_unit_budget: Option<u32>,
) -> Result<AllocatorResult> {
    let w = u32_copy(work, 0x180 / 4, "main work")?;
    let st = u32_copy(caller_stack, 0x530 / 4, "allocator stack")?;
    let spec = u32_copy(spectrum, 1024, "spectral float32 bit patterns")?;
    let (init_work, init_stack) = allocate_initial_pass(&w, &st, &spec, native_unit_budget)?;
    continue_at_61d7(
        &init_work,
        &init_stack,
        &spec,
        mode,
        history,
        flags,
        marks,
        priority_boost,
    )
}

/// Reference `run_bypass_16a10`: candidate bypass entry plus shared suffix.
fn run_bypass_16a10(
    work: &[u32],
    entry_stack: &[u32],
    spectrum: &[u32],
    mode: i64,
    history: i64,
    flags: &[u32],
    marks: &[u32],
    priority_boost: bool,
) -> Result<AllocatorResult> {
    let w = u32_copy(work, 0xc80 / 4, "bypass work")?;
    let callee = u32_copy(entry_stack, 0x530 / 4, "bypass callee stack")?;
    let spec = u32_copy(spectrum, 1024, "spectral float32 bit patterns")?;
    if uu(&w, 0x100) > 32 {
        return fail("invalid band count at bypass entry");
    }
    let remaining_at_entry = i64::from(callee[1]);
    let candidate_limit = i64::from(as_u32(remaining_at_entry - 0xc8));
    let (bypass_w, spec, bypass_cost, stats) = run_bypass(&w, &spec, candidate_limit)?;
    let mut st = vec![0u32; 0x530 / 4];
    st[..callee.len() - 5].copy_from_slice(&callee[5..]);
    pu(&mut st, 0x14, remaining_at_entry - bypass_cost);
    for band in 0..uu(&bypass_w, 0x100) as usize {
        let begin = BAND_BOUNDS[band] as usize / 4;
        let end = BAND_BOUNDS[band + 1] as usize / 4;
        let mut max_level = 0i64;
        for four in begin..end {
            let level = i64::from(level_of_four(&spec[four * 4..four * 4 + 4]));
            pu(&mut st, 0x130 + four * 4, level);
            if level > max_level {
                max_level = level;
            }
        }
        pu(&mut st, 0x30 + band * 4, max_level * 341);
    }
    if marks.len() % 32 != 0 {
        return fail("post-bypass group marks need a whole number of lanes");
    }
    if marks.len() / 32 < 2 {
        return fail("post-bypass group marks require both tonal lanes");
    }
    let mut post_marks = marks.to_vec();
    for lane in 0..2usize {
        let begin = (0x110 + lane as i64 * 0x218) as usize / 4;
        post_marks[lane * 32..lane * 32 + 32].copy_from_slice(&bypass_w[begin..begin + 32]);
    }
    let head = bypass_w[..0x180 / 4].to_vec();
    let mut out = continue_at_61d7(
        &head,
        &st,
        &spec,
        mode,
        history,
        flags,
        &post_marks,
        priority_boost,
    )?;
    out.bypass_stats = Some(stats);
    out.bypass_work = Some(bypass_w);
    Ok(out)
}

/// Reference `allocate_from_snapshot`: dispatch on the native entry stage.
pub fn allocate_from_snapshot(snapshot: &Snapshot) -> Result<AllocatorResult> {
    match snapshot.stage {
        SnapshotStage::Main5Fd8 => run_main_5fd8(
            &snapshot.work,
            &snapshot.stack,
            &snapshot.spectrum,
            snapshot.mode,
            snapshot.history,
            &snapshot.flags,
            &snapshot.marks,
            snapshot.priority_boost,
            snapshot.native_unit_budget,
        ),
        SnapshotStage::Bypass16A10 => run_bypass_16a10(
            &snapshot.work,
            &snapshot.stack,
            &snapshot.spectrum,
            snapshot.mode,
            snapshot.history,
            &snapshot.flags,
            &snapshot.marks,
            snapshot.priority_boost,
        ),
        SnapshotStage::Continue61D7 => {
            if snapshot.work.len() != 0x180 / 4
                || snapshot.stack.len() < 0x530 / 4
                || snapshot.spectrum.len() != 1024
            {
                return fail("Wrong original reference work/stack/spectrum sizes");
            }
            continue_at_61d7(
                &snapshot.work,
                &snapshot.stack,
                &snapshot.spectrum,
                snapshot.mode,
                snapshot.history,
                &snapshot.flags,
                &snapshot.marks,
                snapshot.priority_boost,
            )
        }
    }
}
