//! Native scalar constants decoded from the baked byte arena at first use.
//!
//! The reference ships these as little-endian .bin blobs.  Here they live in
//! the generated hex arena (see [`super::super::tables`]) and are widened into
//! f32/f64 tables on demand, so no fixed-parameter file is read at runtime.

use std::sync::OnceLock;

use crate::atrac3plus::encoder::tables;

const FLOAT_SIZE: usize = 4;
const DOUBLE_SIZE: usize = 8;

/// Address of the first entry of the native mix constant table.
pub const MIX_ADDRESS_BASE: u32 = 0x2e8f_a0;
/// Address of the ratio scale factor.
pub const ADDRESS_SCALE: u32 = 0x2e8f_d4;
/// Address of the lower branch threshold.
pub const ADDRESS_FLOOR: u32 = 0x2e8f_d8;
/// Address of the divergence threshold.
pub const ADDRESS_LIMIT: u32 = 0x2e8f_dc;
/// Address of the maximum blend weight.
pub const ADDRESS_HALF: u32 = 0x2e8f_a8;
/// Address of the adaptation rate.
pub const ADDRESS_RATE: u32 = 0x2e8f_f4;
/// Address of the arctangent coefficient.
pub const ADDRESS_ATAN: u32 = 0x2e8f_f8;
/// Address of the arctangent offset.
pub const ADDRESS_OFFSET: u32 = 0x2e8f_fc;
/// Address of the blend base scale.
pub const ADDRESS_BASE: u32 = 0x2e90_00;

/// Numerator of the extended-precision natural log of two, scale -64.
pub const LN2_EXT_NUMERATOR: u64 = 0xb172_17f7_d1cf_79ac;
/// Binary scale that goes with [`LN2_EXT_NUMERATOR`].
pub const LN2_EXT_SHIFT: i32 = -64;

/// Number of packed blend weight rows (3 groups of 16 bands).
pub const MIX_WEIGHT_GROUPS: usize = 3;

static MIX_WEIGHTS: OnceLock<Box<[f32]>> = OnceLock::new();
static MIX_CONSTANTS: OnceLock<Box<[f32]>> = OnceLock::new();

/// Binary32 word at a byte offset, zero outside the blob.
pub(crate) fn float_at(bytes: &[u8], at: usize) -> f32 {
    match bytes.get(at..at + FLOAT_SIZE) {
        Some(window) => f32::from_le_bytes([window[0], window[1], window[2], window[3]]),
        None => 0.0,
    }
}

/// Binary64 word at a byte offset, zero outside the blob.
pub(crate) fn double_at(bytes: &[u8], at: usize) -> f64 {
    match bytes.get(at..at + DOUBLE_SIZE) {
        Some(window) => f64::from_le_bytes([
            window[0], window[1], window[2], window[3], window[4], window[5], window[6], window[7],
        ]),
        None => 0.0,
    }
}

fn decode_floats(blob: tables::Blob) -> Box<[f32]> {
    let bytes = tables::blob(blob);
    (0..bytes.len() / FLOAT_SIZE)
        .map(|index| float_at(bytes, index * FLOAT_SIZE))
        .collect()
}

/// All packed blend weights, band-major inside each mode group.
pub fn mix_weights() -> &'static [f32] {
    MIX_WEIGHTS.get_or_init(|| decode_floats(tables::MIX_WEIGHTS_BIN))
}

/// Packed constants indexed the same way as the reference _CONST slice.
pub fn mix_constant_table() -> &'static [f32] {
    MIX_CONSTANTS.get_or_init(|| decode_floats(tables::MIX_CONSTANTS_BIN))
}

/// Table row for a blend mode: modes 15+ share a row, 13 and 14 another.
pub fn mix_weight_row(mode: usize) -> usize {
    if mode >= 15 {
        0
    } else if mode >= 13 {
        16
    } else {
        32
    }
}

/// Blend weight for a mode and band as an exact double widening.
pub fn mix_weight(mode: usize, band: usize) -> f64 {
    let index = mix_weight_row(mode) + band;
    match mix_weights().get(index) {
        Some(value) => f64::from(*value),
        None => 0.0,
    }
}

/// Constant at a native load address, zero for anything outside the table.
pub fn mix_constant(address: u32) -> f64 {
    let offset = match address.checked_sub(MIX_ADDRESS_BASE) {
        Some(offset) if offset % FLOAT_SIZE as u32 == 0 => offset as usize / FLOAT_SIZE,
        _ => return 0.0,
    };
    match mix_constant_table().get(offset) {
        Some(value) => f64::from(*value),
        None => 0.0,
    }
}

fn activation_bytes() -> &'static [u8] {
    tables::blob(tables::STEREO_ACTIVATION_CONSTANTS_BIN)
}

fn transcendental_bytes() -> &'static [u8] {
    tables::blob(tables::X87_TRANSCENDENTAL_CONSTANTS_BIN)
}

/// Score ceiling for the inter-channel difference metric.
pub fn activation_cap() -> f64 {
    f64::from(float_at(activation_bytes(), 0))
}

/// Activation threshold compared against the score.
pub fn activation_threshold() -> f64 {
    f64::from(float_at(activation_bytes(), 4))
}

/// Logarithm used in place of log(0).
pub fn log_zero() -> f64 {
    f64::from(float_at(activation_bytes(), 8))
}

/// Decibel scale factor for the difference metric.
pub fn log_multiplier() -> f64 {
    double_at(activation_bytes(), 12)
}

/// Substituted ratio when both channels or the difference are silent.
pub fn small_ratio() -> f32 {
    float_at(activation_bytes(), 20)
}

/// Full-scale phase conversion factor.
pub fn phase_scale() -> f64 {
    double_at(transcendental_bytes(), 0)
}

/// Rounding bias applied before flooring the phase value.
pub fn phase_half() -> f64 {
    double_at(transcendental_bytes(), 8)
}

/// Decibel scale factor used by the phase stage.
pub fn db_scale() -> f64 {
    double_at(transcendental_bytes(), 16)
}

/// Signed 32 bit word at a byte offset, zero outside the blob.
pub(crate) fn int_at(bytes: &[u8], at: usize) -> i32 {
    match bytes.get(at..at + 4) {
        Some(window) => i32::from_le_bytes([window[0], window[1], window[2], window[3]]),
        None => 0,
    }
}

/// Signed 16 bit word at a byte offset, zero outside the blob.
pub(crate) fn short_at(bytes: &[u8], at: usize) -> i16 {
    match bytes.get(at..at + 2) {
        Some(window) => i16::from_le_bytes([window[0], window[1]]),
        None => 0,
    }
}
