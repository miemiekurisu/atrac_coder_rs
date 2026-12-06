//! Reference x86 +0x15D90..+0x15EC5 exact 32-band prelude.
//!
//! Original code mapped at 0x017E5D90 with data tables at 0x017EEA70 and
//! 0x017F01E0. +0x6768 performs a spectral level-of-four scan where each band
//! owns a disjoint interval of spectral levels and the global scores are
//! cumulative.  Both fixed tables live in [`crate::tables2`], so nothing is
//! read from a reference data file at runtime.

use crate::allocator::level_of_four;
use crate::bytes::{as_u32, le_u32, put_le_u32, put_le_u32_slice};
use crate::stage09::{ROOT_USED, UNIT_BASE, UNIT_STRIDE};
use crate::tables2::{BAND_BOUNDS as BAND_EDGES, SCORE_THRESHOLDS};

pub type Result<T> = std::result::Result<T, String>;

fn fail<T>(message: &str) -> Result<T> {
    Err(message.to_string())
}

/// Spectral unit stride used by the +0x6770 dispatch copy.
const SPECTRAL_BYTES: usize = 4096;

/// Native stack values plus the rewritten root at the entry of +0x15EC5.
#[derive(Clone, Debug)]
pub struct BandImportanceResult {
    pub root_at_5ec5: Vec<u8>,
    pub stack_levels: Vec<u32>,
    pub stack_band_sums: Vec<u32>,
    pub stack_highcount_history: Vec<u32>,
    pub active_band_count_pending: u32,
    pub candidate_threshold_branch: Vec<&'static str>,
}

/// Reproduce +0x15D90..+0x15EC5 from the actual pre-call root.
///
/// All branch comparisons use signed 32-bit or non-negative bounded integers as
/// in the native implementation; the only float access is the raw float32
/// spectral bit pattern scan.
pub fn emulate_band_importance(entry_root: &[u8], channel: usize) -> Result<BandImportanceResult> {
    if channel > 1 || entry_root.len() < ROOT_USED {
        return fail("requires native root >=0x6780 and stereo channel 0 or 1");
    }
    let mut root = entry_root.to_vec();
    let unit = UNIT_BASE + UNIT_STRIDE * channel;
    // +0x15DBC / dispatch +0x6770 moves the channel-1 spectral block into
    // root+0xC80; +0x6768 then scans that copy.
    if channel == 1 {
        root.copy_within(unit..unit + SPECTRAL_BYTES, UNIT_BASE);
    }
    let mut spec = [0u32; 1024];
    for (index, word) in spec.iter_mut().enumerate() {
        *word = le_u32(&root, UNIT_BASE + index * 4);
    }
    let levels: Vec<i64> = (0..256)
        .map(|four| i64::from(level_of_four(&spec[four * 4..four * 4 + 4])))
        .collect();
    let initial_bands = as_i32_at(&root, unit + 0x2d5c);
    let budget = as_i32_at(&root, unit + 0x2d60);
    let mode = as_i32_at(&root, unit + 0x2d64);
    if !(0..=32).contains(&initial_bands) {
        return fail("invalid native initial active band count");
    }
    let mut active_bands = initial_bands;
    let mut global_max: i64 = 0;
    let mut global_sum: i64 = 0;
    let mut highcount: i64 = 0;
    let mut band_sums = Vec::with_capacity(32);
    let mut highcount_history = Vec::with_capacity(32);
    let mut branches = Vec::with_capacity(32);
    for band in 0..32 {
        // +0x15DEE loads boundary[i+1]/4; EBP persists across bands so
        // +0x15DFC scans the disjoint interval [edge[i], edge[i+1]).
        let begin = BAND_EDGES[band] as usize / 4;
        let stop = BAND_EDGES[band + 1] as usize / 4;
        let section = &levels[begin..stop];
        let mut raw_sum: i64 = 0;
        let mut peak: i64 = 0;
        let mut over_seven: i64 = 0;
        for &value in section {
            raw_sum += value;
            if value > peak {
                peak = value;
            }
            if value > 7 {
                over_seven += 1;
            }
        }
        highcount += over_seven;
        band_sums.push(as_u32(raw_sum & 0xffff_ffff));
        let mut chosen = "no_peak_increase";
        if peak > global_max {
            global_max = peak;
            chosen = "peak_increase";
            if mode == 0 {
                // +0x15E3D tests byte 0x80 at the left edge of the band.
                let threshold_pass = if BAND_EDGES[band] & 0x80 != 0 && band < 22 {
                    chosen = "flagged_high_frequency";
                    true
                } else {
                    let pass = (highcount * 8) < budget || (highcount * 16) < budget;
                    chosen = if pass {
                        "budget_permits_peak"
                    } else {
                        "budget_blocks_peak"
                    };
                    pass
                };
                if threshold_pass {
                    let proposal: i64 = if band <= 26 {
                        28
                    } else {
                        (32usize).min(band + 2) as i64
                    };
                    if proposal > active_bands {
                        active_bands = proposal;
                    }
                }
            }
        } else if raw_sum < i64::from(SCORE_THRESHOLDS[band]) || peak < 3 {
            raw_sum = 0;
            peak = 0;
            chosen = "suppress_low_importance";
        }
        put_le_u32(&mut root, 0x80 + band * 4, as_u32(peak & 0xffff_ffff));
        put_le_u32(&mut root, band * 4, as_u32(global_sum + raw_sum));
        global_sum = (global_sum + raw_sum) & 0xffff_ffff;
        highcount_history.push(as_u32(highcount));
        branches.push(chosen);
    }
    Ok(BandImportanceResult {
        root_at_5ec5: root,
        stack_levels: levels.iter().map(|&value| as_u32(value)).collect(),
        stack_band_sums: band_sums,
        stack_highcount_history: highcount_history,
        active_band_count_pending: active_bands as u32,
        candidate_threshold_branch: branches,
    })
}

fn as_i32_at(bytes: &[u8], offset: usize) -> i64 {
    i64::from(crate::bytes::as_i32(i64::from(le_u32(bytes, offset))))
}

/// Restore the +0x15EC5 caller locals from a verified spectral prelude.
pub fn make_native_stack(prelude: &BandImportanceResult) -> Vec<u8> {
    let mut stack = vec![0u8; 0x540];
    put_le_u32(&mut stack, 0x10, le_u32(&prelude.root_at_5ec5, 0x7c));
    put_le_u32(&mut stack, 0x1c, prelude.active_band_count_pending);
    put_le_u32_slice(&mut stack, 0x30, &prelude.stack_highcount_history);
    put_le_u32_slice(&mut stack, 0xb0, &prelude.stack_band_sums);
    put_le_u32_slice(&mut stack, 0x130, &prelude.stack_levels);
    stack
}
