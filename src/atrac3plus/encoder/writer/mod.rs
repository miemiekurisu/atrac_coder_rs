//! ATRAC3plus side-information writer, 1:1 with the frozen R179 native leaves.
//!
//! Module map (reference module -> Rust module):
//!
//! * native write_bits and the shared domain helpers -> [`bits`]
//! * native VLC bit placement -> [`vlc`]
//! * semantic frame records -> [`state`]
//! * native wordlength modes -> [`wl_modes`]
//! * native SF modes and SF writer -> [`sf_modes`] and [`sf_writer`]
//! * native CT spectra prefix -> [`frame_prefix`]
//! * native frame tail (gains, flags, tone, noise, padding) -> [`frame_tail`]
//! * native tone modes -> [`tone_modes`]
//! * native extra noise -> [`noise`]
//! * native final guard (0x2810d0 and 0x2814f0) -> [`final_guard`]
//!
//! Every function here is a bit writer or a pure record transform: it consumes
//! already-quantised side information and emits the frame bitstream.  The
//! analysis and allocation that produce that side information belongs to the
//! DSP stage and is deliberately out of scope.

pub mod bits;
pub mod final_guard;
pub mod frame_prefix;
pub mod frame_tail;
pub mod noise;
pub mod sf_modes;
pub mod sf_writer;
pub mod spectrum;
pub mod state;
pub mod tone_modes;
pub mod tone_prefix;
pub mod vlc;
pub mod wl_modes;

pub use final_guard::{error_condition, finish_guard, flag_cost};
pub use frame_prefix::{
    write_direct_ct, write_flag_record, write_frame_prefix, write_spectra, write_stereo_flags,
};
pub use frame_tail::{
    finish_frame, write_channel_flags, write_full_frame, write_gain, write_noise, write_tone,
};
pub use noise::{
    extra_noise_cost, initialize_extra_noise, validate_noise_record, write_extra_noise,
};
pub use sf_modes::{
    left_modes, modes_repr, right_modes, sf_commit, sf_select, shape_residual, suffix_plain,
    suffix_shape, LeftCost, SfCommit, SfField, SfRecord, SF_BAD,
};
pub use sf_writer::write_scalefactors;
pub use spectrum::encode_quantized_unit;
pub use state::{
    ChannelState, FrameEnds, FrameState, FrameTail, GainRecord, PrefixParams, ToneInput,
};
pub use tone_modes::{
    band_fields, direct_freq, from_detector, tone_modes, write_tone_modes, Field, ToneModesRecord,
    DETECTOR_BANDS,
};
pub use tone_prefix::write_tone_prefix;
pub use vlc::{put_vlc, vlc_code, write_vlc};
pub use wl_modes::{connect_wl_records, wordlength_modes, write_wordlengths, WlRecord};
