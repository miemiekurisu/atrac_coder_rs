//! Port of `native_tone_writer_prefix.py`.
//!
//! The frame prefix tonal header up to the per-channel payloads: activity flag,
//! amplitude mode, band count codeword, then one flag record per channel. Which
//! mode, band count and flag records a frame uses is decided by the tone modes
//! layer; this leaf only serialises them.
//!
//! Reference:
//! `ATRAC3plus_R179_Metadata_M1/R179_final_audit/candidate/native_tone_writer_prefix.py`.

use crate::atrac3plus::encoder::error::{value, EncoderResult};
use crate::atrac3plus::encoder::writer::bits::write_bits;
use crate::atrac3plus::encoder::writer::frame_prefix::write_flag_record;
use crate::atrac3plus::tone::band_book;

/// Smallest band count the tone header accepts (`native_tone_writer_prefix.py:11`).
const BANDS_MIN: i64 = 1;
/// Largest band count the tone header accepts (`:11`).
const BANDS_MAX: i64 = 16;
/// Flag records the header carries, one per channel (`:11`).
const FLAG_RECORDS: usize = 3;

/// `write_tone_prefix` (`native_tone_writer_prefix.py:8-15`).
///
/// The activity flag is written before any validation, so an inactive tone
/// frame never reaches the mode, band count, or flag record checks.
pub fn write_tone_prefix(
    buffer: &mut [u8],
    position: usize,
    active: i64,
    amp_mode: i64,
    bands: i64,
    flags: &[Vec<i64>],
) -> EncoderResult<usize> {
    let mut position = write_bits(buffer, position, active, 1)?;
    if active == 0 {
        return Ok(position);
    }
    if !matches!(amp_mode, 0 | 1)
        || !(BANDS_MIN..=BANDS_MAX).contains(&bands)
        || flags.len() != FLAG_RECORDS
    {
        return Err(value("tone header"));
    }
    position = write_bits(buffer, position, amp_mode, 1)?;
    let entry = (bands - BANDS_MIN) as usize;
    let &(code, width) = &band_book()[entry];
    position = write_bits(buffer, position, code as i64, width as i64)?;
    for record in flags {
        position = write_flag_record(buffer, position, record, bands)?;
    }
    Ok(position)
}
