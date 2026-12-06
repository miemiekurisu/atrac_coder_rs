//! Port of native_encoder_tone_quant.py (native 28b3e0, 28b3a0, 28b3d0,
//! 28ad90/28af80, 28ae20/28af30).
//!
//! The reference unpacks the first 256 bytes of tone_amp.bin into the 64 entry
//! amplitude table; this port reads the baked-in
//! [`crate::atrac3plus::tables::TONE_AMP`] arena instead, and the golden TB row
//! hashes both the 64 entry slice and the full 84 entry table so a drifted bake
//! fails immediately.

use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::error::{self, EncoderResult};
use crate::atrac3plus::tables;

/// Amplitude codes the table covers.
pub const AMP_CODES: usize = 64;
/// Phase codes after the five bit mask.
pub const PHASE_CODES: usize = 32;
/// Frequency code domain.
pub const FREQUENCY_CODES: usize = 1024;
/// Most records one ordering call accepts.
pub const MAX_RECORDS: usize = 15;
/// Bins the native peak scan requires.
pub const PEAK_BINS: usize = 129;

/// One tone record: amplitude code, fine index, phase slot, frequency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    pub amplitude: i64,
    pub fine: i64,
    pub phase: i64,
    pub frequency: i64,
}

/// The 64 entry amplitude table the reference loads from tone_amp.bin.
pub fn amp() -> &'static [f32] {
    &tables::TONE_AMP[..AMP_CODES]
}

/// native 28b3e4/28b3ea: exact binary32 product with the native factor, then a
/// lower bound scan of the amplitude table capped at the last code.
pub fn amplitude_index(amplitude: f64) -> EncoderResult<i64> {
    if !amplitude.is_finite() {
        return Err(error::value("finite amplitude required"));
    }
    let scaled = f64::from(f32r(f64::from(f32r(amplitude)) * 0.9169921875));
    let found = amp().partition_point(|value| f64::from(*value) < scaled);
    Ok((found as i64).min(AMP_CODES as i64 - 1))
}

/// native 28b3a7..28b3c4: floor((phase + 32) / 64) masked to five bits.
///
/// The reference calls this `phase_index`; the name is taken here because
/// [`super::super::transcendental::phase_index`] already owns it in this port
/// and implements a different native routine.
pub fn phase_slot(phase: i64) -> EncoderResult<i64> {
    if !(-2_147_483_648..2_147_483_648).contains(&phase) {
        return Err(error::value("signed integer phase required"));
    }
    Ok((phase + 32).div_euclid(64) & 31)
}

/// native table stride for a raw phase value.
pub fn phase_table_offset(phase: i64) -> i64 {
    (phase & 31) << 6
}

/// native 28af80: first strictly greatest bin, or -1 when none beats zero.
pub fn peak_index(spectrum: &[f32]) -> EncoderResult<i64> {
    if spectrum.len() != PEAK_BINS {
        return Err(error::value("129 bins required"));
    }
    let mut best = 0.0f64;
    let mut index = -1i64;
    for (position, value) in spectrum.iter().enumerate() {
        let bin = f64::from(*value);
        if !bin.is_finite() {
            return Err(error::value("finite spectrum required"));
        }
        if bin > best {
            best = bin;
            index = position as i64;
        }
    }
    Ok(index)
}

/// native 28ae50 then 28af30: optional zero product filter, then a stable
/// ascending sort on frequency so the first minimum wins on ties.
pub fn sort_records(records: &[Record], mode: i64) -> EncoderResult<Vec<Record>> {
    if mode != 0 && mode != 1 {
        return Err(error::value("tone amplitude mode"));
    }
    if records.len() > MAX_RECORDS {
        return Err(error::value("tone record count"));
    }
    if records
        .iter()
        .any(|record| !(0..FREQUENCY_CODES as i64).contains(&record.frequency))
    {
        return Err(error::value("invalid tone record"));
    }
    let mut ordered: Vec<Record> = if mode == 0 {
        records
            .iter()
            .filter(|record| record.amplitude.wrapping_mul(record.fine + 1) & 0xffff_ffff != 0)
            .copied()
            .collect()
    } else {
        records.to_vec()
    };
    ordered.sort_by_key(|record| record.frequency);
    Ok(ordered)
}

/// Observed direct amplitude mode; the fine index stays inactive (zero in the
/// traces), and the frequency domain is checked before anything is quantized.
pub fn quantize_candidate(amplitude: f64, phase: i64, frequency: i64) -> EncoderResult<Record> {
    if !(0..FREQUENCY_CODES as i64).contains(&frequency) {
        return Err(error::value("tone frequency"));
    }
    Ok(Record {
        amplitude: amplitude_index(amplitude)?,
        fine: 0,
        phase: phase_slot(phase)?,
        frequency,
    })
}

/// Quantize and order a retained prefix.  The selection count is an external
/// boundary until the 2896b0/28a2e0 acceptance logic is connected.
pub fn quantize_retained(
    candidates: &[(f64, i64, i64)],
    retained: i64,
) -> EncoderResult<Vec<Record>> {
    let limit = candidates.len().min(MAX_RECORDS) as i64;
    if retained < 0 || retained > limit {
        return Err(error::value("retained count"));
    }
    let mut quantized = Vec::with_capacity(retained as usize);
    for (amplitude, phase, frequency) in &candidates[..retained as usize] {
        quantized.push(quantize_candidate(*amplitude, *phase, *frequency)?);
    }
    sort_records(&quantized, 1)
}
