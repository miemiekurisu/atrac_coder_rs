//! ATRAC3plus encoder DSP front end.
//!
//! This subtree ports the verified scalar-equivalent leaves of the R179
//! analysis path, in the order the reference calls them:
//!
//! * native_analysis.py -> [`analysis`] (PQF analysis filter bank)
//! * encoder_frontend.py -> [`frontend`] (interleaved frame adapter)
//! * native_stereo_mix.py -> [`mix`] (SIMD crossmix)
//! * native_stereo_ramp.py -> [`ramp`] (energy, stereo gain, gain ramp)
//! * atan_candidate.py, native_x87_transcendental.py -> [`dd`] (extended
//!   precision scalars and the exact dyadic rounding they rely on)
//! * native_x87_transcendental.py -> [`transcendental`] (scaled log, FPATAN,
//!   phase index)
//! * constants and packed tables -> [`constants`] (decoded from the byte arena)
//! * stereo_activation_r78.py -> [`activation`] (inter-channel difference score)
//! * native_mix_decision_r51.py -> [`mix_decision`] (crossmix weight decision)
//! * stereo_front_r78.py -> [`stereo_front`] (stateful stereo front end)
//! * native_gain_fft.py -> [`gain_fft`] (scalar 64/128 point kernels)
//! * native_gain_preanalysis.py -> [`gain_preanalysis`] (spectral ratio band gate
//!   and the high rate post bias pass)
//! * native_gain_pipeline.py -> [`gain_pipeline`] (band window decimation to the
//!   twelve power spectra the gate needs)
//! * native_band_history.py -> [`band_history`] (one group deep tone/residual
//!   history that hands the older residual to the gain stage)
//! * native_geometry.py -> [`geometry`] (unit count to band and group counts)
//! * native_gain_correlation.py -> [`gain_correlation`] (difference score state
//!   machine feeding the gain stages)
//! * native_short_fft128.py -> [`short_fft`] (tone path entry for the same native
//!   0x2889f0 kernel that gain_fft already implements
//! * native_encoder_tone_quant/accept, native_tone_front/stereo/activation ->
//!   [`tone`] (tone layer part A: tone record quantization, candidate
//!   acceptance, band weights and detector windows, stereo flags, late gate)
//! * native_encoder_sf, native_spectral_metric, native_score_control,
//!   native_initial, native_seed_wl, native_seed_spectral_input,
//!   native_spectral_post -> [`spectral`] (scale factor analysis, temporal
//!   metric, allocation level ladder, seed wordlengths and the frame record the
//!   backend consumes)
//!
//! * native_gain_control.py -> [`gain_control`] (fixed level quantizer and the
//!   stereo gain-control synchroniser)
//! * native_gain_envelope.py -> [`gain_envelope`] (candidate merge, curve emission
//!   and the compensated peak rescale)
//! * native_gain_candidate_history.py -> [`gain_candidate_history`] (band zero
//!   history edit after the first forward scan)
//! * native_gain_overflow.py -> [`gain_overflow`] (overflow state reset and the
//!   0x8e internal status)
//! * native_gain_candidates.py -> [`gain_candidates`] (bit cell helpers and the
//!   forward/backward gain candidate pointer walks)
//! * native_gain_pre_sync_peak.py -> [`gain_pre_sync_peak`] (prior right peak
//!   copy driven by the coded-band correlation average)
//! * native_gain_detector_front.py -> [`gain_detector_front`] (per-band peak
//!   window and the pair scan the scheduler reads)
//! * native_gain_stereo_post.py -> [`gain_stereo_post`] (two stage stereo gain
//!   record copy with the preceding equality flags)
//! * native_gain_window_sync.py -> [`gain_window_sync`] (pre-scheduler stereo
//!   window flag copy)
//! * native_gain_modes.py -> [`gain_modes`] (gain syntax cost tables and the
//!   per-channel gain header row)
//! * native_gain_schedule.py -> [`gain_schedule`] (mode-2 gain candidate
//!   scheduler, native 0x299de0, and the shared CPython numeric primitives)
//! * native_gain_curve_r85.py -> [`gain_curve`] (mode-2 curve correction,
//!   native 0x29bdd0)
//! * native_mdct_final.py -> [`mdct_final`] (MDCT final fold, native
//!   0x2a1586..0x2a161b)
//! * native_mdct.py -> [`mdct`] (R18 SIMD MDCT: prewindow, both butterfly
//!   ladders, native 0x2a0f0f..0x2a1586)
//! * native_encoder_gain.py -> [`encoder_gain`] (record driven gain ramp and the
//!   band scale, native 0x29d480..0x29d6a5)
//!
//! Later DSP layers (the gain pipeline and the allocation backend) land as
//! sibling modules here.

pub mod activation;
pub mod analysis;
pub mod band_history;
pub mod constants;
pub mod dd;
pub mod encoder_gain;
pub mod frontend;
pub mod gain_candidate_history;
pub mod gain_candidates;
pub mod gain_control;
pub mod gain_correlation;
pub mod gain_curve;
pub mod gain_detector_front;
pub mod gain_envelope;
pub mod gain_fft;
pub mod gain_modes;
pub mod gain_overflow;
pub mod gain_pipeline;
pub mod gain_pre_sync_peak;
pub mod gain_preanalysis;
pub mod gain_schedule;
pub mod gain_stereo_post;
pub mod gain_window_sync;
pub mod geometry;
pub mod mdct;
pub mod mdct_final;
pub mod mix;
pub mod mix_decision;
pub mod ramp;
pub mod short_fft;
pub mod spectral;
pub mod stereo_front;
pub mod tone;
pub mod transcendental;

pub use activation::{activation_plan, active, metric, BandEnergies};
pub use analysis::{
    analysis_transform, analyze, filter_first, pcm16_to_float, Bands, History, BAND_COUNT,
    BAND_SAMPLES, BLOCK_SAMPLES, FRAME_PCM_BYTES, HISTORY_SAMPLES,
};
pub use band_history::{zero_block, BandHistoryFrame, BandHistoryPipeline, Block, CHANNELS};
pub use dd::{BinaryRational, DoubleDouble};
pub use encoder_gain::{gain_mdct, pow2, prepare_gain, INTERP_COUNT, LEVEL_COUNT, MAX_LEVELS};
pub use frontend::EncoderFrontend;
pub use gain_candidate_history::{edit_forward, history_limit, BaseHistory};
pub use gain_candidates::{
    b_bits, backward, candidate_constants, candidate_windows, cell_get, f_bits, feedback_level,
    forward, i_cell, level, peak_at, BackwardPtr, CandidateConstants, CandidateWindows, Cells,
    ForwardPtr,
};
pub use gain_control::{gain_level_index, level_table, synchronize_gain};
pub use gain_correlation::{
    band_count, evaluate, initial, unit_count, Evaluation, GainCorrelation, GainFrame, ENERGY_CELLS,
};
pub use gain_curve::{correction, curve_constants, CurveConstants, CurveEdit, LENGTH_CELLS};
pub use gain_detector_front::{
    change_count, detector_constants, front, front_mode, FrontPeak, GainDetectorFrontState,
};
pub use gain_envelope::{
    accumulate, compensated_peak, emit_records, merge_curve, normalize_clip, CURVE_POINTS,
    PEAK_CELLS,
};
pub use gain_fft::{scalar_fft, scalar_fft128, scalar_fft64, SIZE128, SIZE64};
pub use gain_modes::{
    arrays, chain, costs, direct, direct_from, encode_records, gain_vlc, header, lc,
    mode_constants, GainHeader, GainModeCosts, GainRecordEntry, ModeConstants, BAD, GRADE_NONE,
};
pub use gain_overflow::{reset_overflow, INTERNAL_STATUS};
pub use gain_pipeline::{
    analyze_gain_windows, analyze_gain_windows_shape, gain_power, GainWindows, WINDOWS,
    WINDOW_SAMPLES,
};
pub use gain_pre_sync_peak::{
    copy_peak, correlation_average, pre_sync_constants, synchronize, PreSyncConstants, Records,
    StereoRecords, PEAK_CELL,
};
pub use gain_preanalysis::{
    cleared_prior, gain_band_from_power, gain_preanalysis, high_rate_post, post_bias, thresholds,
    GainBand, PriorRecord,
};
pub use gain_schedule::{
    apply_reverse_limit, current_base_history, finish_curve, first_controls, initial_history,
    log_gain, next_history, records, reference_peak, reference_thresholds, reverse_cap,
    reverse_controls, reverse_limit_level, schedule, EmittedCurve, GainScheduleResult, ScanPointer,
    HISTORY_CELLS,
};
pub use gain_stereo_post::{stereo_post, stereo_post_constants, CopyEvent, StereoPost};
pub use gain_window_sync::{corr_limit, diff_limit, sync_constants, sync_windows};
pub use geometry::{band_table, geometry, group_table, Geometry};
pub use mdct::{mdct, middle_butterfly, prewindow, small_butterfly, HISTORY, SAMPLES, SPECTRUM};
pub use mdct_final::{mdct_final, HALF, SCALE, WORK_WORDS};
pub use mix::crossmix;
pub use mix_decision::{
    absolute_sum, mix_decision, Branch, MixDecision, MixStatistics, MODE_COUNT,
};
pub use ramp::{energy, ramp, stereo_gain};
pub use short_fft::short_fft128;
pub use spectral::{
    analyze_sf, clip_top_sf, codebook_family, floor_control, level_from_metric, normalize,
    peak_level, scale_index, seed_spectral_input, seed_wordlengths, spectral_metric, spectral_post,
    swap_decision, wordlength_from_score, zero_unit, SeedInput, SeedWordlengths,
    SpectralMetricState, SwapBand, SwapState,
};
pub use stereo_front::{MixEvent, RampEvent, StereoFrame, StereoFrontend, MAX_FIRST_BAND};
pub use transcendental::{
    atan_term, fpatan, ln2_extended, ln2_extended_rational, phase_index, scaled_log,
};
