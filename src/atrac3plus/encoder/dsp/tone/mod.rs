//! ATRAC3plus encoder tone layer.
//!
//! This subtree ports the tone leaves of the frozen R179 reference that sit on
//! top of the analysis bank output.  A tone window is the previous 128 sample
//! short half followed by the current one, so a tone band is 16 bands of 256
//! samples rather than the 128 sample analysis rows [`super::analysis`] hands
//! over; the constants below therefore mean something different from the ones
//! the analysis module exports and stay inside this module on purpose.
//!
//! Reference module to port:
//!
//! * native_encoder_tone_quant.py -> [`quant`] (amplitude and phase
//!   quantization, peak selection, record ordering)
//! * native_encoder_tone_accept.py -> [`accept`] (residual energy gate, tone
//!   subtraction, the two candidate loops)
//! * native_tone_front.py -> [`front`] (early reject, band weights, detector
//!   windows)
//! * native_tone_stereo.py -> [`stereo`] (correlation score and flags)
//! * native_tone_activation.py -> [`activation`] (packed short power spectrum,
//!   late gate, three history banks)
//! * native_encoder_tone_fft.py -> [`fft`] (256 point packed real FFT and the
//!   peak picking detector)
//! * native_encoder_tone_estimate.py -> [`estimate`] (least squares correlation
//!   and the candidate fit around an FFT peak)
//! * native_tone_allocation.py -> [`allocation`] (tone budget and the connected
//!   detect stage)
//! * native_tone_pipeline.py -> [`pipeline`] (four bit history, late gate to
//!   detector allocation, the amp_mode history gate)
//! * native_encoder_tone_residual.py -> [`residual`] (128 sample overlap
//!   synthesis and the residual subtraction)
//! * native_tone_residual_pipeline.py -> [`residual_pipeline`] (detector to
//!   overlap synthesis, one call per band window)
//!
//! tests/plus_dsp_tone.rs, tests/plus_dsp_tone_b.rs and tests/plus_dsp_tone_c.rs
//! pin every entry point to transcripts written by
//! work/gen_plus_tone_a_golden.py, work/gen_plus_tone_b_golden.py and
//! work/gen_plus_tone_c_golden.py, which call the frozen modules directly.

use crate::atrac3plus::tables;

pub mod accept;
pub mod activation;
pub mod allocation;
pub mod estimate;
pub mod fft;
pub mod front;
pub mod pipeline;
pub mod quant;
pub mod residual;
pub mod residual_pipeline;
pub mod stereo;

/// Samples in one tone band: previous short half then current short half.
pub const BAND_SAMPLES: usize = 256;
/// Subbands the tone layer addresses.
pub const BAND_COUNT: usize = 16;
/// Samples in one short window half.
pub const SHORT_SAMPLES: usize = 128;
/// Power bins a 128 point packed real spectrum expands to.
pub const POWER_BINS: usize = 65;

/// One 256 sample tone window.
pub type Band = [f32; BAND_SAMPLES];
/// One channel of tone windows.
pub type Channel = [Band; BAND_COUNT];
/// Both channels of tone windows, the shape every entry point takes.
pub type ToneBands = [Channel; 2];

/// One slot of the baked 2048 entry sine table 28ab00 reads.
#[inline]
pub fn sine_slot(slot: i64) -> f32 {
    tables::TONE_SINE[slot as usize]
}

/// Half of the current short window, the slice the gate and the detector work on.
#[inline]
pub fn current_half(band: &Band) -> &[f32] {
    &band[SHORT_SAMPLES..]
}
