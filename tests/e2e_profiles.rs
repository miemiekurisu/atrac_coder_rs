//! End-to-end bit-exactness guard for both shipping profiles.
//!
//! A deterministic synthetic WAV is encoded with the Rust LP2 and LP4
//! pipelines and compared against the frozen Python reference encoders
//! (`encode_core_r49.encode_wav` / `ref_lp4_cli.lp4.native_encoder.encode_wav`)
//! run on byte-identical input.

use std::io::Write;
use std::path::PathBuf;

use atrac3::lp2::{self, sha256_file};
use atrac3::lp4;
use atrac3::sha256::Sha256;

const BLOCKS: usize = 80;
const SAMPLES: usize = BLOCKS * 1024;
const HEADER_BYTES: usize = 96;

const WAV_SHA256: &str = "0f4a7d67b65fedb0a50ae6867d0da32705765ed44473e7bfd1863f5e1cc47a3a";

/// Python `ref_lp4_cli.lp4.native_encoder.encode_wav(work/synth80.wav)`.
const LP4_FRAMES: usize = 82;
const LP4_PAYLOAD_SHA256: &str = "3a8997259787f374ed5a2b9b564293f10f72f76076f6368faa0232b97ebbefde";
const LP4_OUTPUT_SHA256: &str = "78f20b947b1ea330ba391722151acb96a5768dcf5786ddf86948a950c24c7925";

/// Python `encode_core_r49.encode_wav(work/synth80.wav)`.
const LP2_FRAMES: usize = 82;
const LP2_PAYLOAD_SHA256: &str = "1852b8b827062a9ec44a9338039bb0578ddca00b38e5254c23cd1c26617b2e05";
const LP2_OUTPUT_SHA256: &str = "7327ab80a3841df2cccdfc491ab84adb885107da97b1d3d51c656895608bdda6";

fn clamp(value: i64) -> i64 {
    if value < -32768 {
        -32768
    } else if value > 32767 {
        32767
    } else {
        value
    }
}

/// Integer-only signal generator; identical in Python and Rust, no floats.
fn interleave_pcm() -> Vec<u8> {
    let mut seed: u64 = 12345;
    let mut out = Vec::with_capacity(SAMPLES * 4);
    for index in 0..SAMPLES {
        seed = seed.wrapping_mul(1103515245).wrapping_add(12345) & 0x7FFF_FFFF;
        let triangle = (index as i64 / 8) % 2000 - 1000;
        let left = clamp(triangle + ((seed >> 7) % 400) as i64 - 200) as i16;
        let other = seed.wrapping_mul(69069).wrapping_add(1) & 0x7FFF_FFFF;
        let triangle2 = (index as i64 / 13) % 1600 - 800;
        let right = clamp(triangle2 - ((other >> 9) % 300) as i64 + 150) as i16;
        out.extend_from_slice(&left.to_le_bytes());
        out.extend_from_slice(&right.to_le_bytes());
    }
    out
}

fn riff_wave(pcm: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((36 + pcm.len()) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&44100u32.to_le_bytes());
    out.extend_from_slice(&176400u32.to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

struct TempWav {
    wav: PathBuf,
    oma: PathBuf,
}

impl Drop for TempWav {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.wav);
        let _ = std::fs::remove_file(&self.oma);
    }
}

fn synthetic_wav(tag: &str) -> TempWav {
    let stamp = std::process::id();
    let wav = std::env::temp_dir().join(format!("atrac3_e2e_{tag}_{stamp}.wav"));
    let oma = std::env::temp_dir().join(format!("atrac3_e2e_{tag}_{stamp}.oma"));
    let mut file = std::fs::File::create(&wav).expect("cannot create temporary wav");
    file.write_all(&riff_wave(&interleave_pcm()))
        .expect("cannot write temporary wav");
    file.flush().expect("cannot flush temporary wav");
    TempWav { wav, oma }
}

fn hex_sha(bytes: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(bytes);
    digest.finish_hex()
}

fn check_container(raw: &[u8], header: &[u8], frames: usize, frame_bytes: usize) {
    assert_eq!(&raw[..4], b"EA3\x01", "EA3/OMA container magic");
    assert_eq!(&raw[..HEADER_BYTES], header, "fixed container header");
    assert_eq!(raw.len(), HEADER_BYTES + frames * frame_bytes);
}

#[test]
fn lp4_matches_python_reference() {
    let temp = synthetic_wav("lp4");
    assert_eq!(
        sha256_file(&temp.wav, 1 << 20).expect("cannot hash wav"),
        WAV_SHA256,
        "synthetic fixture drifted away from the reference input"
    );

    let mut total = 0usize;
    let summary = lp4::encode_wav(&temp.wav, &temp.oma, None, &mut total, &mut |_, _, _| {})
        .expect("LP4 encoding failed");

    assert_eq!(summary.frames, LP4_FRAMES);
    assert_eq!(summary.payload_sha256, LP4_PAYLOAD_SHA256);
    assert_eq!(summary.output_sha256, LP4_OUTPUT_SHA256);
    assert_eq!(total, BLOCKS + 3);

    let raw = std::fs::read(&temp.oma).expect("cannot read output");
    assert_eq!(raw.len() as u64, summary.output_bytes);
    check_container(&raw, &lp4::lp4_header(), LP4_FRAMES, lp4::FRAME_BYTES);
    assert_eq!(hex_sha(&raw[HEADER_BYTES..]), LP4_PAYLOAD_SHA256);
    assert_eq!(hex_sha(&raw), LP4_OUTPUT_SHA256);
    assert_eq!(summary.second_native + summary.second_bypass, LP4_FRAMES);
}

#[test]
fn lp2_matches_python_reference() {
    let temp = synthetic_wav("lp2");
    assert_eq!(
        sha256_file(&temp.wav, 1 << 20).expect("cannot hash wav"),
        WAV_SHA256,
        "synthetic fixture drifted away from the reference input"
    );

    let mut total = 0usize;
    let summary = lp2::encode_wav(&temp.wav, &temp.oma, None, &mut total, &mut |_, _, _| {})
        .expect("LP2 encoding failed");

    assert_eq!(summary.lp2_frames, LP2_FRAMES);
    assert_eq!(summary.payload_sha256, LP2_PAYLOAD_SHA256);
    assert_eq!(summary.output_sha256, LP2_OUTPUT_SHA256);
    assert_eq!(total, BLOCKS + 3);

    let raw = std::fs::read(&temp.oma).expect("cannot read output");
    assert_eq!(raw.len() as u64, summary.output_bytes);
    check_container(
        &raw,
        &lp2::native_lp2_header(),
        LP2_FRAMES,
        lp2::FRAME_BYTES,
    );
    assert_eq!(hex_sha(&raw[HEADER_BYTES..]), LP2_PAYLOAD_SHA256);
    assert_eq!(hex_sha(&raw), LP2_OUTPUT_SHA256);
}

#[test]
fn lp4_prefix_mode_and_input_guards() {
    let temp = synthetic_wav("lp4_prefix");

    let mut total = 0usize;
    let summary = lp4::encode_wav(
        &temp.wav,
        &temp.oma,
        Some(10),
        &mut total,
        &mut |_, _, _| {},
    )
    .expect("LP4 prefix encoding failed");
    assert_eq!(summary.status, "ENCODED_PREFIX_UNVERIFIED");
    assert_eq!(summary.frames, 9);
    assert_eq!(total, 10);
    assert_eq!(summary.finalize_zero_blocks, 0);
    let raw = std::fs::read(&temp.oma).expect("cannot read output");
    check_container(&raw, &lp4::lp4_header(), 9, lp4::FRAME_BYTES);

    let mut total = 0usize;
    let error = lp4::encode_wav(&temp.wav, &temp.oma, Some(0), &mut total, &mut |_, _, _| {})
        .expect_err("zero blocks must be rejected");
    assert!(error.contains("max_source_blocks"), "unexpected: {error}");

    let mut total = 0usize;
    let error = lp4::encode_wav(&temp.wav, &temp.wav, None, &mut total, &mut |_, _, _| {})
        .expect_err("self-overwrite must be rejected");
    assert!(error.contains("overwrite"), "unexpected: {error}");
}
