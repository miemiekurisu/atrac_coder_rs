//! Port of native_encoder_gain.py: the native encoder gain at 29d480..29d6a5.
//!
//! The frozen module loads two constant blobs at import
//! (native_encoder_gain.py:7-9).  Both are already baked into
//! [`super::super::tables`], so this port reads the arena rather than a file:
//! `GAIN_LEVEL_LIVE_BIN` is `struct.unpack('<16h', ..)` and
//! `GAIN_INTERP_LIVE_BIN` is `struct.unpack('<45f', ..)`.
//!
//! Python semantics reproduced exactly:
//!
//! * the single guard at native_encoder_gain.py:11 is a conjunction of six
//!   tests and one message; `len(levels)>7` is what bounds `cursor` at
//!   `64+4*31+4 = 192` and every ramp write at `end+3 <= 191 < 256`;
//! * `nxt=LEVEL[levels[j+1]] if j+1<len(levels) else 0` uses the *zero*
//!   exponent, not the neutral scale, after the last record entry
//!   (native_encoder_gain.py:13);
//! * `for i in range(cursor,end+1)` is empty when a later record starts before
//!   the previous ramp ended, so that record only ramps its three edges;
//! * the ramp reads `INTERP[k+i-1]` ascending when the level rises and
//!   `INTERP[k+3-i]` descending when it falls -- the two tables share one blob
//!   and are traversed in opposite directions;
//! * each ramp word is `f32((INTERP[..]*y[..])*level)`, i.e. two binary64
//!   multiplies with the table word first, so the multiply order is preserved;
//! * the returned scale is `2.**LEVEL[levels[0]]` when the record is nonempty
//!   and `1.` otherwise (native_encoder_gain.py:22), and it stays binary64 all
//!   the way into `f32(samples[i]*scale)` in [`super::mdct::prewindow`].

use std::sync::OnceLock;

use super::constants::float_at;
use super::mdct::{mdct, HISTORY, SAMPLES, SPECTRUM};
use crate::atrac3plus::common::{f32r, pow2_neg};
use crate::atrac3plus::encoder::error::{value, EncoderResult};
use crate::atrac3plus::encoder::tables;

/// `len(samples)!=256` at native_encoder_gain.py:11.
pub const SAMPLE_COUNT: usize = SAMPLES;
/// `len(levels)>7`: the most gain edges one band record can carry.
pub const MAX_LEVELS: usize = 7;
/// `struct.unpack('<16h', ..)`: `0<=l<16` is the level index domain.
pub const LEVEL_COUNT: usize = 16;
/// `struct.unpack('<45f', ..)`: the ramp table width.
pub const INTERP_COUNT: usize = 45;
/// `0<=p<32`: the position index domain.
pub const POSITION_LIMIT: i64 = 32;
/// Sample index the record ramps from: `cursor=64` and `end=64+4*p`.
pub const RECORD_ORIGIN: usize = 64;
/// Samples one position step covers: `end=64+4*p`.
pub const POSITION_STRIDE: usize = 4;
/// Ramp samples after each edge: `for i in range(1,4)`.
pub const RAMP_TAPS: usize = 3;

/// `LEVEL` and `INTERP`, native_encoder_gain.py:8-9.
struct GainConstants {
    /// `LEVEL=struct.unpack('<16h',gain_level_live.bin.read_bytes())`.
    level: [i64; LEVEL_COUNT],
    /// `INTERP=struct.unpack('<45f',gain_interp_live.bin.read_bytes())`.
    interp: [f32; INTERP_COUNT],
}

/// Decode the two frozen blobs once per process.
fn gain_constants() -> &'static GainConstants {
    static CACHE: OnceLock<GainConstants> = OnceLock::new();
    CACHE.get_or_init(|| {
        let levels = tables::blob(tables::GAIN_LEVEL_LIVE_BIN);
        let interp = tables::blob(tables::GAIN_INTERP_LIVE_BIN);
        let mut constants = GainConstants {
            level: [0; LEVEL_COUNT],
            interp: [0f32; INTERP_COUNT],
        };
        for i in 0..LEVEL_COUNT {
            let slot = 2 * i;
            constants.level[i] = match levels.get(slot..slot + 2) {
                Some(word) => i16::from_le_bytes([word[0], word[1]]) as i64,
                None => 0,
            };
        }
        for i in 0..INTERP_COUNT {
            constants.interp[i] = float_at(interp, 4 * i);
        }
        constants
    })
}

/// `LEVEL`: native_encoder_gain.py:8, the sixteen signed level exponents.
pub fn level_exponents() -> &'static [i64; LEVEL_COUNT] {
    &gain_constants().level
}

/// `INTERP`: native_encoder_gain.py:9, the forty-five interpolation weights.
pub fn interpolation_weights() -> &'static [f32; INTERP_COUNT] {
    &gain_constants().interp
}

/// `2.**exponent` for a record exponent, as a binary64 exact power of two.
///
/// CPython routes `float ** int` through `pow(2.0, e)`, which is exact for a
/// power-of-two base; [`pow2_neg`] already reproduces that for the whole
/// binary64 exponent range, and the guard in [`prepare_gain`] confines `e` to
/// `LEVEL`, i.e. -6..9, well inside it.
pub fn pow2(exponent: i64) -> f64 {
    let negated = i32::try_from(-exponent).ok();
    match negated {
        Some(shift) => pow2_neg(shift),
        None => f64::INFINITY,
    }
}

/// `prepare_gain`: native_encoder_gain.py:10.
///
/// Returns the rescaled 256 sample block and the band scale the MDCT input is
/// multiplied by.
pub fn prepare_gain(
    samples: &[f32],
    positions: &[i64],
    levels: &[i64],
) -> EncoderResult<(Vec<f32>, f64)> {
    // The six tests of native_encoder_gain.py:11, in the frozen order.
    if samples.len() != SAMPLE_COUNT
        || positions.len() != levels.len()
        || levels.len() > MAX_LEVELS
        || positions.iter().any(|&x| !(0..POSITION_LIMIT).contains(&x))
        || levels
            .iter()
            .any(|&x| !(0..LEVEL_COUNT as i64).contains(&x))
        || positions.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(value("invalid encoder gain geometry"));
    }
    let constants = gain_constants();
    let mut y = samples.to_vec();
    let mut cursor = RECORD_ORIGIN;
    for j in 0..levels.len() {
        let p = positions[j] as usize;
        // e=LEVEL[l]
        let e = constants.level[levels[j] as usize];
        // nxt=LEVEL[levels[j+1]] if j+1<len(levels) else 0
        let next = if j + 1 < levels.len() {
            constants.level[levels[j + 1] as usize]
        } else {
            0
        };
        let a = pow2(e);
        let end = RECORD_ORIGIN + POSITION_STRIDE * p;
        // for i in range(cursor,end+1):y[i]=f32(y[i]*a)
        if cursor <= end {
            for cell in y.iter_mut().take(end + 1).skip(cursor) {
                *cell = f32r(f64::from(*cell) * a);
            }
        }
        if e < next {
            // Rising edge: walk the ramp forward and land on the next level.
            let k = (3 * (next - e - 1)) as usize;
            let b = pow2(next);
            for i in 1..=RAMP_TAPS {
                y[end + i] =
                    f32r((f64::from(constants.interp[k + i - 1]) * f64::from(y[end + i])) * b);
            }
        } else if e > next {
            // Falling edge: walk the same ramp backwards onto the current level.
            let k = (3 * (e - next - 1)) as usize;
            for i in 1..=RAMP_TAPS {
                y[end + i] = f32r(
                    (f64::from(constants.interp[k + RAMP_TAPS - i]) * f64::from(y[end + i])) * a,
                );
            }
        } else {
            for i in 1..=RAMP_TAPS {
                y[end + i] = f32r(f64::from(y[end + i]) * a);
            }
        }
        cursor = end + POSITION_STRIDE;
    }
    // return tuple(y),2.**LEVEL[levels[0]] if levels else 1.
    let scale = if levels.is_empty() {
        1.0
    } else {
        pow2(constants.level[levels[0] as usize])
    };
    Ok((y, scale))
}

/// `gain_mdct`: native_encoder_gain.py:23.
pub fn gain_mdct(
    samples: &[f32],
    positions: &[i64],
    levels: &[i64],
    window: i64,
    odd: i64,
) -> EncoderResult<([f32; SPECTRUM], [f32; HISTORY])> {
    let (data, scale) = prepare_gain(samples, positions, levels)?;
    mdct(&data, window, scale, odd)
}
