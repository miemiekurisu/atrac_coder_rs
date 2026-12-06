//! The streaming CLI feed must reproduce the reference one-shot dispatch sequence.
//!
//! `ea3_container._encode_file` hands the whole PCM to a single
//! `EncoderStream.process(pcm, 2)`.  `main.rs::run_plus` cannot do that on a full
//! album, so it stages 0x40000-byte chunks behind `flag = 0` and closes with
//! `flag = 2`.  A traced stub core turns every `_step` (front-end call plus
//! serialization) into an ordered event log, so these tests compare the exact
//! block/drain schedule, not just a coincidentally equal byte count.
//!
//! They also pin why `flag = 1` per source block is *not* equivalent: with
//! `flag = 1` every call dispatches `pending // PCM_BYTES * PCM_BYTES` bytes, and
//! the first such group is one block, which the `blocks < STARTUP_COUNT` gate
//! rejects with `E_CODEC_INPUT`.

use atrac3::atrac3plus::encoder::container::{CidInput, Ea3EncoderSession};
use atrac3::atrac3plus::encoder::core::{CoreSchedule, EncoderCore};
use atrac3::atrac3plus::encoder::error::EncoderResult;
use atrac3::atrac3plus::encoder::stream::{EncoderStream, E_CODEC_INPUT, PROCESS_BUFFER_BYTES};
use atrac3::atrac3plus::stream::frame_bytes_for_rate;

/// A rate whose frame size is neither a power of two nor a multiple of 256.
const RATE: i64 = 128;

/// `wav::BLOCK_BYTES`: the granularity the CLI actually reads at.
const WAV_BLOCK_BYTES: usize = 4096;

/// `native_stream_schedule.PCM_BYTES` equivalent, re-derived locally so a change
/// in the schedule layer cannot silently make this test vacuous.
const CORE_BLOCK_BYTES: usize = 4 * 2048;

/// FNV-1a, used only to turn PCM content into a stable opaque tone token.
fn digest(raw: &[u8]) -> u32 {
    let mut hash = 0x811c_9dc5u32;
    for &byte in raw {
        hash ^= byte as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

/// Deterministic stub core that records every `_step` in order.
#[derive(Default)]
struct TraceCore {
    sched: CoreSchedule<u32>,
    front_calls: u64,
    trace: Vec<String>,
}

impl TraceCore {
    /// Deterministic frame body of the exact size the container expects.
    fn frame_bytes(&self) -> usize {
        frame_bytes_for_rate(RATE as u32).expect("rate supported")
    }
}

impl EncoderCore for TraceCore {
    type Analysis = u32;

    fn sched(&self) -> &CoreSchedule<u32> {
        &self.sched
    }

    fn sched_mut(&mut self) -> &mut CoreSchedule<u32> {
        &mut self.sched
    }

    fn front_calls(&self) -> u64 {
        self.front_calls
    }

    fn analyze_block(&mut self, raw: &[u8]) -> EncoderResult<u32> {
        self.front_calls += 1;
        let tone = digest(raw);
        self.trace
            .push(format!("A {} {tone:08x} {}", self.front_calls, raw.len()));
        assert_eq!(
            raw.len(),
            CORE_BLOCK_BYTES,
            "core always sees a padded block"
        );
        Ok(tone)
    }

    fn serialize_frame(&mut self, current: &u32, oldest: &u32) -> EncoderResult<Vec<u8>> {
        let (tone, oldest) = (*current, *oldest);
        self.trace.push(format!("S {tone:08x} {oldest:08x}"));
        let width = self.frame_bytes();
        Ok((0..width)
            .map(|index| {
                let seed = tone ^ oldest.rotate_left(7) ^ (index as u32).wrapping_mul(0x9e37_79b9);
                (seed >> ((index % 4) * 8)) as u8
            })
            .collect())
    }
}

/// A reproducible PCM pattern of `pcm_bytes` bytes.
fn pcm(pcm_bytes: usize, seed: i64) -> Vec<u8> {
    (0..pcm_bytes)
        .map(|index| {
            let value = (index as i64 / 3 + seed * 7919) % 251;
            (value as u8).wrapping_add((index as u8) >> 3)
        })
        .collect()
}

/// `ea3_container._encode_file`: one `Process(pcm, 2)` call.
fn one_shot(pcm: &[u8]) -> (Vec<u8>, Vec<String>, u32, u64) {
    let mut session = Ea3EncoderSession::new(
        pcm.len() as i64,
        RATE,
        CidInput::Absent,
        TraceCore::default(),
    )
    .expect("session");
    session.enter().expect("enter");
    let result = session.process(pcm, 2).expect("reference process");
    let outcome = (
        result.payload.clone(),
        session.stream.core.as_ref().expect("core").trace.clone(),
        result.status,
        session.stream.core.as_ref().expect("core").front_calls,
    );
    session.exit();
    outcome
}

/// `main.rs::run_plus`: WAV-granular staging, `flag = 0` chunk boundary, `flag = 2`
/// terminal call.
fn cli_stream(pcm: &[u8]) -> (Vec<u8>, Vec<String>, u32, u64) {
    let mut session = Ea3EncoderSession::new(
        pcm.len() as i64,
        RATE,
        CidInput::Absent,
        TraceCore::default(),
    )
    .expect("session");
    session.enter().expect("enter");
    let mut payload = Vec::new();
    let mut staging: Vec<u8> = Vec::with_capacity(PROCESS_BUFFER_BYTES);
    let mut position = 0usize;
    while position < pcm.len() {
        let end = (position + WAV_BLOCK_BYTES).min(pcm.len());
        staging.extend_from_slice(&pcm[position..end]);
        position = end;
        if staging.len() == PROCESS_BUFFER_BYTES && position < pcm.len() {
            let result = session.process(&staging, 0).expect("chunk process");
            assert_eq!(result.status, 0, "mid-stream chunk must succeed");
            payload.extend_from_slice(&result.payload);
            staging.clear();
        }
    }
    let result = session.process(&staging, 2).expect("final process");
    assert_eq!(result.status, 0, "terminal call must succeed");
    payload.extend_from_slice(&result.payload);
    let outcome = (
        payload,
        session.stream.core.as_ref().expect("core").trace.clone(),
        result.status,
        session.stream.core.as_ref().expect("core").front_calls,
    );
    session.exit();
    outcome
}

#[test]
fn cli_stream_matches_one_shot_dispatch_schedule() {
    let buffer = PROCESS_BUFFER_BYTES;
    let lengths = [
        WAV_BLOCK_BYTES,
        40 * WAV_BLOCK_BYTES,
        buffer - 8 * WAV_BLOCK_BYTES,
        buffer,
        buffer + WAV_BLOCK_BYTES,
        2 * buffer,
        2 * buffer + 40 * WAV_BLOCK_BYTES,
        3 * buffer,
    ];
    for (seed, length) in lengths.iter().enumerate() {
        let source = pcm(*length, seed as i64 + 1);
        let reference = one_shot(&source);
        let streamed = cli_stream(&source);
        assert_eq!(reference.2, 0, "reference status for {length} bytes");
        assert_eq!(
            reference.0,
            streamed.0,
            "payload differs for {length} bytes ({} vs {} frames)",
            reference.0.len(),
            streamed.0.len()
        );
        assert_eq!(
            reference.1, streamed.1,
            "step schedule differs for {length} bytes"
        );
        assert_eq!(
            reference.3, streamed.3,
            "front-end calls differ for {length}"
        );
        assert_eq!(streamed.2, 0, "streamed status for {length} bytes");
        assert!(
            !reference.1.is_empty(),
            "{length} bytes must reach the core"
        );
    }
}

#[test]
fn one_shot_matches_the_reference_frame_count() {
    // Counters measured through the reference `EncoderStream` driven by a
    // counting stub core (see `work/m1_stream_oracle.py`), as
    // `(pcm bytes, core `_step` calls, serializations, committed frames)`.
    //
    // A serialization is not a committed frame.  `needs_serialization` is
    // `startup <= FIFO_DELAY`, so the first two calls of a stream never reach
    // `serialize_frame` at all, and the following five serialize into the delay
    // slots without anything popping out of the FIFO.  `output_frames ==
    // pq_blocks - STARTUP_COUNT` counts pops, not serializations, which is why
    // 29 calls / 27 serializations still yield 22 frames.
    const ORACLE: [(usize, usize, usize, usize); 6] = [
        (4_096, 10, 8, 3),
        (8_192, 10, 8, 3),
        (65_536, 17, 15, 10),
        (163_840, 29, 27, 22),
        (262_144, 41, 39, 34),
        (266_240, 42, 40, 35),
    ];
    let frame_bytes = frame_bytes_for_rate(RATE as u32).unwrap();
    for (index, entry) in ORACLE.iter().enumerate() {
        let (length, calls, serials, committed) = *entry;
        let source = pcm(length, index as i64 + 11);
        let (payload, trace, status, front_calls) = one_shot(&source);
        assert_eq!(status, 0, "one-shot status for {length} bytes");
        let analyze = trace.iter().filter(|event| event.starts_with('A')).count();
        let serialize = trace.iter().filter(|event| event.starts_with('S')).count();
        assert_eq!(analyze, calls, "core calls for {length} bytes");
        assert_eq!(serialize, serials, "serializations for {length} bytes");
        assert_eq!(
            payload.len(),
            committed * frame_bytes,
            "committed payload for {length} bytes"
        );
        assert_eq!(
            front_calls as usize, calls,
            "front-end calls for {length} bytes"
        );
    }
}

#[test]
fn per_wav_block_flag_one_is_rejected_by_the_startup_gate() {
    // Regression guard for the reason run_plus stages behind flag = 0: a flag = 1
    // call dispatches every whole PCM block group it holds, and the first group is
    // one block, below STARTUP_COUNT.
    let mut stream = EncoderStream::new(RATE, TraceCore::default()).expect("stream");
    let first = stream
        .process(&vec![0x11u8; WAV_BLOCK_BYTES], 1)
        .expect("first process");
    assert_eq!(first.status, 0, "a sub-block call only buffers");
    let second = stream
        .process(&vec![0x22u8; WAV_BLOCK_BYTES], 1)
        .expect("second process");
    assert_eq!(second.status, E_CODEC_INPUT);
    assert!(second.payload.is_empty());
    assert_eq!(
        stream.core.as_ref().expect("core").front_calls,
        0,
        "the startup gate must not reach the core"
    );
}
