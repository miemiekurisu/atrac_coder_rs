//! Stack and layout guards for the atrac3plus analysis front end.
//!
//! The reference front end is a deep inheritance chain (front_gain_r79 ->
//! front_gain_r80 -> gain_scheduler_r80 -> front_mdct_r80 ->
//! front_spectral_r81 -> front_seed_r82).  Every level used to embed the level
//! below it by value, so building or driving one frame copied tens of kilobytes
//! per stack frame; the debug build needed well over the 1 MiB stack Windows
//! gives a plain thread.  Buffers the reference shares as one mutable object
//! now live behind a `Box`, the stages are small, and the command line front
//! end runs on the sized worker thread of `atrac3::worker`.
//!
//! Both guards below are derived measurements, recorded here so a regression
//! cannot come back silently:
//!
//! * per stage and per frame record sizes, asserted by `stages_stay_small`;
//! * `front_end_fits_a_plain_thread_stack`, which drove
//!   `FrontSeedR82::new` plus three frames on explicitly sized threads and
//!   overflowed at 786_432 bytes while fitting in 917_504 bytes for the debug
//!   build (a release build already fits in 131_072 bytes).
//!
//! A stack overflow on Windows aborts the process, it is not a catchable
//! panic, so a failing guard test shows up as a crashed test binary.

use std::mem::size_of;
use std::thread;

use atrac3::atrac3plus::encoder::dsp::analysis::FRAME_PCM_BYTES;
use atrac3::atrac3plus::encoder::dsp::band_history::{BandHistoryFrame, BandHistoryPipeline};
use atrac3::atrac3plus::encoder::dsp::frontend::EncoderFrontend;
use atrac3::atrac3plus::encoder::dsp::gain_correlation::GainCorrelation;
use atrac3::atrac3plus::encoder::dsp::gain_detector_front::GainDetectorFrontState;
use atrac3::atrac3plus::encoder::dsp::stereo_front::StereoFrontend;
use atrac3::atrac3plus::encoder::dsp::tone::pipeline::ToneAnalysis;
use atrac3::atrac3plus::encoder::front_gain::{
    FrontGain, FrontGainFrame, FrontGainR80, FrontGainR80Frame,
};
use atrac3::atrac3plus::encoder::front_mdct::{FrontMdctFrame, FrontMdctR80};
use atrac3::atrac3plus::encoder::front_spectral::{FrontSpectralFrame, FrontSpectralR81};
use atrac3::atrac3plus::encoder::gain_scheduler::{GainSchedulerFrame, GainSchedulerR80};
use atrac3::atrac3plus::encoder::mdct_schedule::MdctStage;
use atrac3::atrac3plus::encoder::seed::{FrontSeedR82, SeedFrame};

/// Stack bytes a Windows thread is guaranteed: the default main thread reserve.
const PLAIN_THREAD_STACK: usize = 1 << 20;

/// Every stage plus every per frame record, with the byte budget it must stay
/// inside.  The budgets are the measured sizes rounded up to the next
/// power-of-two-ish step, so growing a stage by one field still passes while
/// re-embedding a 16 KiB band buffer does not.
const BUDGETS: [(&str, usize, usize); 20] = [
    ("EncoderFrontend", size_of::<EncoderFrontend>(), 4096),
    ("StereoFrontend", size_of::<StereoFrontend>(), 4096),
    ("ToneAnalysis", size_of::<ToneAnalysis>(), 512),
    (
        "BandHistoryPipeline",
        size_of::<BandHistoryPipeline>(),
        1024,
    ),
    ("BandHistoryFrame", size_of::<BandHistoryFrame>(), 512),
    ("GainCorrelation", size_of::<GainCorrelation>(), 512),
    (
        "GainDetectorFrontState",
        size_of::<GainDetectorFrontState>(),
        8192,
    ),
    ("FrontGain", size_of::<FrontGain>(), 8192),
    ("FrontGainFrame", size_of::<FrontGainFrame>(), 1024),
    ("FrontGainR80", size_of::<FrontGainR80>(), 8192),
    ("FrontGainR80Frame", size_of::<FrontGainR80Frame>(), 1024),
    ("GainSchedulerR80", size_of::<GainSchedulerR80>(), 8192),
    ("GainSchedulerFrame", size_of::<GainSchedulerFrame>(), 2048),
    ("MdctStage", size_of::<MdctStage>(), 64),
    ("FrontMdctR80", size_of::<FrontMdctR80>(), 8192),
    ("FrontMdctFrame", size_of::<FrontMdctFrame>(), 2048),
    ("FrontSpectralR81", size_of::<FrontSpectralR81>(), 8192),
    ("FrontSpectralFrame", size_of::<FrontSpectralFrame>(), 4096),
    ("FrontSeedR82", size_of::<FrontSeedR82>(), 8192),
    ("SeedFrame", size_of::<SeedFrame>(), 4096),
];

#[test]
fn stages_stay_small() {
    let oversize: Vec<String> = BUDGETS
        .iter()
        .filter(|(_name, size, budget)| size > budget)
        .map(|(name, size, budget)| format!("{name} {size} > {budget}"))
        .collect();
    assert!(
        oversize.is_empty(),
        "front end records out of their stack budget: {}",
        oversize.join(", ")
    );
}

#[test]
fn front_end_fits_a_plain_thread_stack() {
    for rate in [32i64, 352] {
        let handle = thread::Builder::new()
            .name(format!("plus-stack-{rate}"))
            .stack_size(PLAIN_THREAD_STACK)
            .spawn(move || {
                let mut front = FrontSeedR82::new(rate).expect("front end state");
                let raw = vec![0u8; FRAME_PCM_BYTES];
                for _ in 0..3 {
                    front.process(&raw).expect("front end frame");
                }
            })
            .expect("spawn bounded stack thread");
        handle
            .join()
            .unwrap_or_else(|_| panic!("front end failed on a {PLAIN_THREAD_STACK} byte stack"));
    }
}
