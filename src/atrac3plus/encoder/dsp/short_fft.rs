//! Scalar 128-point FFT for the ATRAC3plus short-window tone path.
//!
//! The tone detector reaches this kernel through candidate/native_tone_pipeline,
//! which imports candidate/native_short_fft128.scalar_fft128. That module is a
//! second bounded static translation of the very same reference routine the gain path
//! uses, native 0x2889f0, at the same 128 sample size: the two reference modules
//! carry the same instruction sequence, the same twiddle table and the same
//! memory-store narrowing points, and they agree word for word on every input
//! class the goldens exercise (zeros, signed zeros, denormals, powers of two,
//! extreme magnitudes and real analysis bank rows) plus 400 random vectors.//! So the tone path does not need a second copy of 2400 translated operations; it
//! needs a name that matches where the spectrum comes from. [`short_fft128`] is
//! that name, delegating to the gain kernel, and tests/plus_short_fft.rs keeps it
//! pinned to the short FFT golden *and* to the gain kernel so the two can never
//! drift apart silently.//! The reference keeps every intermediate in a binary64 x87 register and narrows
//! to binary32 only when a value crosses the memory boundary; the shared kernel in
//! [`super::gain_fft`] models that with f64 intermediates plus explicit round
//! trips, which is what the golden word comparison validates.
//! Like the reference the transform is out of place, and the packed result is
//! `(DC, Nyquist, complex pairs)`, which is what
//! `native_tone_activation.short_power_tail` consumes.

use super::gain_fft::scalar_fft128;

/// Transform size accepted by [`short_fft128`].
pub use super::gain_fft::SIZE128;

/// 128 real samples in, 128 packed spectrum floats out.
#[inline]
pub fn short_fft128(samples: &[f32; SIZE128]) -> [f32; SIZE128] {
    let mut work = *samples;
    scalar_fft128(&mut work);
    work
}
