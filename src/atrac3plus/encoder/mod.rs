//! ATRAC3plus encoder framing layers, 1:1 with the frozen R179 reference.
//!
//! Layer map (reference module -> Rust module):
//!
//! * `native_stream_schedule.py` -> [`schedule`]
//! * `native_codec_config.py` -> [`config`]
//! * `encoder_candidate.py` -> [`core`] (framing), [`backend`] (bit allocation)
//!   and [`candidate`](crate::atrac3plus::encoder::candidate) (the callable encoder)
//! * `encoder_stream.py` -> [`stream`
//! * `front_gain_r79.py`, `front_gain_r80.py` -> [`front_gain`] (stereo shaping to
//!   the gain preanalysis gate, plus the two frame gain correlation stage)
//! * `gain_scheduler_r80.py` -> [`gain_scheduler`] (mode-2 gain scheduling from
//!   the R80 front through the stereo post stage and gain headers)
//! * `mdct_schedule_r80.py` -> [`mdct_schedule`] (native 296874..296aac main and
//!   secondary MDCT scheduling over the scheduled gain records)
//! * `front_mdct_r80.py` -> [`front_mdct`] (PCM through the raw main/secondary
//!   MDCT spectra on top of the gain scheduler)
//! * `ea3_container.py` (encoder half) -> [`container`]
//! * the `native_cost.py` / `native_initial.py` / `native_budget_*.py` cost model
//!   and bit-allocation family -> [`alloc`]
//! * every `.bin` / `.json` constant of the encoder import closure -> [`tables`]
//!
//! The DSP leaf and the bit allocation backend are ported;
//! [`core::EncoderCore`] abstracts the per block pipeline so the scheduling,
//! buffering, capacity and container logic stays exact.  See
//! `docs/atrac3plus_encoder_plan.md`.

pub mod alloc;
pub mod backend;
pub mod candidate;
pub mod config;
pub mod container;
pub mod core;
pub mod dsp;
pub mod error;
pub mod front_gain;
pub mod front_mdct;
pub mod front_spectral;
pub mod gain_scheduler;
pub mod mdct_schedule;
pub mod narrow;
pub mod post;
pub mod schedule;
pub mod seed;
pub mod sequence;
pub mod stream;
pub mod tables;
pub mod value;
pub mod writer;

pub use alloc::{
    allocate_from_state, candidate_cost, estimate, estimate_channel, incremental_cost, lengths,
    prepare_greedy_stereo, priorities, quantize_unit, reduce_pipeline, reduce_thresholds,
    reduce_zero, select, sort_priority, wordlength_cost, Allocation, Attempt, Cache, CostEstimate,
    GreedyStereo, InitialThreshold, PriorityOrder, ReducePass, ThresholdPass, ThresholdStep,
    ZeroPass, ZeroStep, CACHE_CELLS, COST_CANDIDATES, COST_ROW_BASE, FLAG_CELLS, MAX_UNITS,
};
pub use container::{
    encode_oma, encode_oma_minimal, encode_oma_minimal_typed, encode_oma_typed, estimate_checked,
    estimate_typed, minimal_header, oma_frames, oma_frames_typed, oma_header, parse_header,
    split_checked, split_typed, CidInput, Ea3EncoderSession, ENCODER_HEADER_BYTES,
};
pub use core::{
    close, drain, drain_one, encode, feed_block, feed_block_input, feed_samples,
    feed_samples_input, CoreSchedule, EncoderCore, UnavailableCore, DSP_UNPORTED_MESSAGE,
    HISTORY_LIMIT,
};
pub use error::{
    assertion_owned, index_owned, key_owned, runtime, runtime_owned, type_error, unported_owned,
    value, value_owned, EncoderError, EncoderResult, CONTENT_ID_MESSAGE, RECOVERY_MESSAGE,
};
pub use front_gain::{
    start_table, stereo_config, FrontGain, FrontGainFrame, FrontGainR80, FrontGainR80Frame,
    CHANNEL_COUNT, LOW_MIX_CONFIG_LIMIT, NON_JOINT_RATES, START_TABLE_LEN,
};
pub use front_mdct::{FrontMdctFrame, FrontMdctR80, Spectra};
pub use front_spectral::{FrontSpectralFrame, FrontSpectralR81, SpectralReport, METRIC_CELLS};
pub use gain_scheduler::{GainSchedulerFrame, GainSchedulerR80};
pub use mdct_schedule::{
    plan as mdct_plan, secondary_needed as mdct_secondary_needed, MdctEvent, MdctStage,
    CHANNELS as MDCT_CHANNELS, SECONDARY_BANDS, ZERO_HISTORY as MDCT_ZERO_HISTORY,
};
pub use narrow::{int_of_float, pack_f32, pack_f32_cell, round_f32};
pub use post::{
    band_thresholds, finish_post_budget, fixed_vlc_cost, post_greedy, quantize_channels,
    second_quantization, sf_energy_candidate, sse_sum, BandInput, GreedyInput, PostConnectedInput,
    PostConnection, PostGreedy, SecondInput, SecondQuantization, SfEnergyInput, ShapeRecord,
    UnitMap, GROUPS,
};
pub use schedule::{
    drain_count, iter_pcm_blocks, schedule, Mode2Output, Schedule, BLOCK_SAMPLES,
    CODEC_DELAY_SAMPLES, FIFO_DELAY, FULL_BLOCK_DRAIN_COUNT, INITIAL_DRAIN_COUNT, PCM_BYTES,
    STARTUP_COUNT,
};
pub use seed::{
    abs_sum, floor_constants, floor_metrics, frame_capacity, frame_capacity_default,
    initial_budget, initial_ct, score_seed, sharing, state_filter, BudgetInputs, FloorConstants,
    FrontSeedR82, InitialBudget, ScoreSeed, Seed, SeedFrame, Sharing, SharingStages, StageSnapshot,
    ToneBudget, ToneFields,
};
pub use stream::{
    group_core, is_supported_rate, rate_mode, EncodeResult, EncoderStream, E_CODEC_INPUT,
    E_INVALIDARG, LOWER_CAPACITY_OVERHEAD, LOWER_FRAME_CAPACITY, PROCESS_BUFFER_BYTES, RATE_CONFIG,
    S_OK,
};
pub use tables::{
    blob, blob_by_name, encoder_book, encoder_books, sf_mode_lengths, Blob, EncoderBook,
    ENCODER_BOOKS, RAW_HEX,
};
pub use value::{ByteInput, IntInput, ProcessFlag};
