//! ATRAC3plus encoder spectral layer.
//!
//! This subtree ports the scale-factor and allocation-seed leaves of the frozen
//! R179 reference.  They sit on top of a full 2048 sample spectral row, laid
//! out as 32 quant units whose sample boundaries are the `sf_geometry.bin`
//! prefix sum; [`sf`] regenerates that table from the unit widths instead of
//! reading the fixed-parameter file.
//!
//! Reference module to port:
//!
//! * native_encoder_sf.py -> [`sf`] (unit peak levels, scale factor indexes,
//!   per-unit normalization, top level saturation, unit zeroing)
//! * native_spectral_metric.py -> [`metric`] (per-unit peak over four lane mean
//!   and the two frame temporal average)
//! * native_score_control.py -> [`score`] (mean metric to level ladder)
//! * native_initial.py -> [`initial`] (score to wordlength clamp)
//! * native_seed_wl.py -> [`seed_wl`] (seed wordlengths, stereo elimination,
//!   floor control, codebook family)
//! * native_seed_spectral_input.py -> [`seed_input`] (mid/side difference peaks
//!   and quantizer multipliers)
//! * native_spectral_post.py -> [`post`] (hysteretic band swap, secondary row
//!   build, the aggregate record the allocation backend consumes)
//!
//! tests/plus_dsp_spectral.rs pins every entry point to a transcript written by
//! work/gen_plus_spectral_golden.py, which calls the frozen modules directly.

use crate::atrac3plus::encoder::tables;

pub mod metric;
pub mod post;
pub mod score;
pub mod seed_input;
pub mod seed_wl;
pub mod sf;

/// Bytes in one little-endian binary32 slot.
const FLOAT_SIZE: usize = 4;

/// Read one binary32 slot out of a baked constant blob.
///
/// Out-of-range offsets read zero, matching [`super::constants`]; every caller
/// below asks for a slot the arena provably holds, and the table equality tests
/// in tests/plus_dsp_spectral.rs pin that.
#[inline]
pub(crate) fn constant(name: tables::Blob, at: usize) -> f32 {
    let bytes = tables::blob(name);
    match bytes.get(at..at + FLOAT_SIZE) {
        Some(slot) => f32::from_le_bytes([slot[0], slot[1], slot[2], slot[3]]),
        None => 0.0,
    }
}

pub use crate::atrac3plus::encoder::alloc::wordlength_from_score;
pub use metric::{spectral_metric, SpectralMetricState};
pub use post::{spectral_post, swap_decision, Record, SwapBand, SwapState};
pub use score::level_from_metric;
pub use seed_input::{seed_spectral_input, SeedInput};
pub use seed_wl::{codebook_family, floor_control, seed_wordlengths, SeedWordlengths};
pub use sf::{analyze_sf, clip_top_sf, normalize, peak_level, scale_index, zero_unit};
