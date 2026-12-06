//! Port of native_gain_window_sync.py: the 299884 window synchroniser that
//! copies one channel's band flag onto the other.
//!
//! The frozen module reads exactly one constant pair,
//! `struct.unpack("<2f", gain_window_sync_constants.bin)`, at
//! native_gain_window_sync.py:6, and takes the gain grid, the correlation row,
//! the swap decisions and the cutoff from its caller.
//!
//! Python semantics reproduced exactly:
//!
//! * the first pass keys off `l[0] != r[0]` and copies only the flag, leaving the
//!   destination scale and ratio alone (native_gain_window_sync.py:11-14);
//! * `k = int(l[2] <= r[2])` selects the *smaller* ratio as source and, on a tie,
//!   band left (index 1 is written into channel 0), because `int(True)` is one;
//! * the second pass runs from `cutoff` to sixteen regardless of flag agreement
//!   and uses `int(bool(swap[b]))`, so any non-zero swap word counts as one
//!   (native_gain_window_sync.py:15-17);
//! * the second pass reads `a[k][b]` *after* the first pass may have rewritten
//!   it, so the two passes compose rather than being independent.

use std::sync::OnceLock;

use super::constants;
use super::gain_preanalysis::GainBand;
use crate::atrac3plus::encoder::tables;

/// Bands per channel.
pub const BANDS: usize = 16;
/// Channels.
pub const CHANNELS: usize = 2;

/// `DIFF_LIMIT, CORR_LIMIT`, native_gain_window_sync.py:6:
/// `struct.unpack("<2f", gain_window_sync_constants.bin)`.
pub fn sync_constants() -> (f64, f64) {
    static CACHE: OnceLock<(f64, f64)> = OnceLock::new();
    *CACHE.get_or_init(|| {
        let raw = tables::blob(tables::GAIN_WINDOW_SYNC_CONSTANTS_BIN);
        (
            f64::from(constants::float_at(raw, 0)),
            f64::from(constants::float_at(raw, 4)),
        )
    })
}

/// `DIFF_LIMIT`: the ratio gap that still allows a flag copy.
pub fn diff_limit() -> f64 {
    sync_constants().0
}

/// `CORR_LIMIT`: the correlation above which a flag copy is allowed anyway.
pub fn corr_limit() -> f64 {
    sync_constants().1
}

/// `sync_windows`, native_gain_window_sync.py:7-18.
///
/// `correlation` holds the binary32 correlation words widened to binary64 the
/// way Python stores them, and `swap` holds the per-band swap decisions the
/// [`super::spectral::post::SwapState`] produces.
pub fn sync_windows(
    gain: &[Vec<GainBand>],
    correlation: &[f64],
    swap: &[i64],
    cutoff: usize,
) -> [Vec<GainBand>; CHANNELS] {
    let mut a: [Vec<GainBand>; CHANNELS] = [gain[0].clone(), gain[1].clone()];
    for band in 0..BANDS {
        let left = a[0][band];
        let right = a[1][band];
        if left.flag != right.flag {
            let k = usize::from(f64::from(left.ratio) <= f64::from(right.ratio));
            let j = 1 - k;
            if (f64::from(left.ratio) - f64::from(right.ratio)).abs() < diff_limit()
                || correlation[band] > corr_limit()
            {
                a[j][band] = GainBand {
                    flag: a[k][band].flag,
                    ..a[j][band]
                };
            }
        }
    }
    for band in cutoff..BANDS {
        let k = usize::from(swap[band] != 0);
        let j = 1 - k;
        a[j][band] = GainBand {
            flag: a[k][band].flag,
            ..a[j][band]
        };
    }
    a
}
