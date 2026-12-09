//! CLI contract for the merged decoder front-end.
//!
//! These tests only use audio generated at run time, so they work in a public
//! checkout.  They pin the transport contract rather than the DSP output:
//! file / `--stdout` / `-o -` / `--stdin` must agree byte for byte, WAV bodies
//! must equal `--raw-pcm`, and machine-readable progress must never leak into
//! the audio stream.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use atrac3::lp2;
use atrac3::lp4;

const BLOCKS: usize = 16;
const SAMPLES: usize = BLOCKS * 1024;

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before unix epoch")
            .as_nanos();
        let serial = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "atrac3_cli_decode_{tag}_{}_{stamp}_{serial}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("cannot create temporary directory");
        TempDir(path)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn clamp(value: i64) -> i64 {
    if value < -32768 {
        -32768
    } else if value > 32767 {
        32767
    } else {
        value
    }
}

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

fn encode_fixture(temp: &TempDir, tag: &str, lp4_profile: bool) -> PathBuf {
    let wav = temp.path(&format!("{tag}.wav"));
    std::fs::write(&wav, riff_wave(&interleave_pcm())).expect("cannot write fixture wav");
    let oma = temp.path(&format!("{tag}.oma"));
    let mut total = 0usize;
    if lp4_profile {
        lp4::encode_wav(&wav, &oma, None, &mut total, &mut |_, _, _| {})
            .expect("LP4 fixture encoding failed");
    } else {
        lp2::encode_wav(&wav, &oma, None, &mut total, &mut |_, _, _| {})
            .expect("LP2 fixture encoding failed");
    }
    oma
}

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_atrac3")
}

fn run_cli<I, S>(args: I, stdin_bytes: Option<&[u8]>) -> Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut child = Command::new(binary())
        .args(args)
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("cannot launch atrac3");
    if let Some(bytes) = stdin_bytes {
        let mut sink = child.stdin.take().expect("stdin pipe missing");
        sink.write_all(bytes).expect("cannot write child stdin");
    }
    child.wait_with_output().expect("cannot wait for atrac3")
}

fn os(value: &Path) -> OsString {
    value.as_os_str().to_owned()
}

fn assert_bytes_equal(label: &str, actual: &[u8], expected: &[u8]) {
    if actual == expected {
        return;
    }
    let first = actual
        .iter()
        .zip(expected.iter())
        .position(|(left, right)| left != right);
    match first {
        Some(index) => panic!(
            "{label}: first mismatch at byte {index}: actual 0x{:02x}, expected 0x{:02x} \
             (actual {} bytes, expected {} bytes)",
            actual[index],
            expected[index],
            actual.len(),
            expected.len()
        ),
        None => panic!(
            "{label}: length mismatch: actual {} bytes, expected {} bytes",
            actual.len(),
            expected.len()
        ),
    }
}

fn wav_payload(wav: &[u8]) -> &[u8] {
    assert_eq!(&wav[..4], b"RIFF", "WAV must start with RIFF");
    assert_eq!(&wav[8..12], b"WAVE", "WAV must carry a WAVE form");
    let mut offset = 12usize;
    while offset + 8 <= wav.len() {
        let id = &wav[offset..offset + 4];
        let length = u32::from_le_bytes(
            wav[offset + 4..offset + 8]
                .try_into()
                .expect("chunk length slice"),
        ) as usize;
        let start = offset + 8;
        let end = start.checked_add(length).expect("chunk length overflow");
        assert!(end <= wav.len(), "truncated WAV chunk");
        if id == b"data" {
            return &wav[start..end];
        }
        offset = end + (length & 1);
    }
    panic!("WAV has no data chunk");
}

fn decode_file(oma: &Path, output: &Path, extra: &[&str]) {
    let mut args = vec![
        OsString::from("--decode"),
        os(oma),
        OsString::from("-q"),
        OsString::from("-o"),
        os(output),
    ];
    args.extend(extra.iter().map(OsString::from));
    let result = run_cli(args, None);
    assert!(
        result.status.success(),
        "decode failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(result.stdout.is_empty(), "-q file decode wrote to stdout");
    assert!(result.stderr.is_empty(), "-q file decode wrote to stderr");
}

fn decode_stdout(oma: &Path, extra: &[&str]) -> Output {
    let mut args = vec![
        OsString::from("--decode"),
        os(oma),
        OsString::from("--stdout"),
    ];
    args.extend(extra.iter().map(OsString::from));
    run_cli(args, None)
}

#[test]
fn lp2_file_stdout_and_dash_are_identical() {
    let temp = TempDir::new("lp2");
    let oma = encode_fixture(&temp, "lp2", false);

    let file = temp.path("file.wav");
    decode_file(&oma, &file, &[]);
    let file_bytes = std::fs::read(&file).expect("cannot read decoded WAV");

    let piped = decode_stdout(&oma, &["-q"]);
    assert!(piped.status.success(), "stdout decode failed");
    assert!(piped.stderr.is_empty(), "-q stdout decode wrote to stderr");
    assert_bytes_equal("file vs --stdout", &piped.stdout, &file_bytes);

    let dash_result = run_cli(
        vec![
            OsString::from("--decode"),
            os(&oma),
            OsString::from("-q"),
            OsString::from("-o"),
            OsString::from("-"),
        ],
        None,
    );
    assert!(dash_result.status.success(), "-o - decode failed");
    assert_bytes_equal("-o - vs --stdout", &dash_result.stdout, &file_bytes);
    assert!(dash_result.stderr.is_empty(), "-o - -q wrote to stderr");
    assert!(
        dash_result.stdout.starts_with(b"RIFF"),
        "stdout WAV header must be written first"
    );
    assert_eq!(&dash_result.stdout[8..12], b"WAVE");

    let raw_file = temp.path("file.pcm");
    decode_file(&oma, &raw_file, &["--raw-pcm"]);
    let raw_bytes = std::fs::read(&raw_file).expect("cannot read raw PCM");
    assert_eq!(wav_payload(&file_bytes), raw_bytes.as_slice());

    let raw_pipe = decode_stdout(&oma, &["-q", "--raw-pcm"]);
    assert!(raw_pipe.status.success(), "raw stdout decode failed");
    assert_bytes_equal("raw file vs raw stdout", &raw_pipe.stdout, &raw_bytes);
}

#[test]
fn lp4_file_and_stdout_agree() {
    let temp = TempDir::new("lp4");
    let oma = encode_fixture(&temp, "lp4", true);

    let file = temp.path("file.wav");
    decode_file(&oma, &file, &[]);
    let file_bytes = std::fs::read(&file).expect("cannot read decoded WAV");

    let piped = decode_stdout(&oma, &["-q"]);
    assert!(piped.status.success(), "LP4 stdout decode failed");
    assert!(piped.stderr.is_empty(), "-q LP4 stdout wrote to stderr");
    assert_bytes_equal("LP4 file vs --stdout", &piped.stdout, &file_bytes);

    let raw_file = temp.path("file.pcm");
    decode_file(&oma, &raw_file, &["--raw-pcm"]);
    let raw_bytes = std::fs::read(&raw_file).expect("cannot read raw PCM");
    assert_eq!(wav_payload(&file_bytes), raw_bytes.as_slice());
}

#[test]
fn stdin_contract_matches_file_decode() {
    let temp = TempDir::new("stdin");
    let oma = encode_fixture(&temp, "lp2", false);
    let input = std::fs::read(&oma).expect("cannot read fixture OMA");

    let file = temp.path("file.wav");
    decode_file(&oma, &file, &[]);
    let file_bytes = std::fs::read(&file).expect("cannot read decoded WAV");

    let explicit = run_cli(
        vec![
            OsString::from("--decode"),
            OsString::from("--stdin"),
            OsString::from("--stdout"),
            OsString::from("-q"),
        ],
        Some(&input),
    );
    assert!(
        explicit.status.success(),
        "stdin decode failed: {}",
        String::from_utf8_lossy(&explicit.stderr)
    );
    assert!(
        explicit.stderr.is_empty(),
        "-q stdin decode wrote to stderr"
    );
    assert_bytes_equal("stdin vs file", &explicit.stdout, &file_bytes);

    let dash = run_cli(
        vec![
            OsString::from("--decode"),
            OsString::from("-"),
            OsString::from("-o"),
            OsString::from("-"),
            OsString::from("-q"),
        ],
        Some(&input),
    );
    assert!(
        dash.status.success(),
        "dash stdin decode failed: {}",
        String::from_utf8_lossy(&dash.stderr)
    );
    assert_bytes_equal("dash stdin vs file", &dash.stdout, &file_bytes);
}

#[test]
fn positional_dash_output_matches_file_decode() {
    let temp = TempDir::new("dash");
    let oma = encode_fixture(&temp, "lp2", false);
    let input = std::fs::read(&oma).expect("cannot read fixture OMA");

    let file = temp.path("file.wav");
    decode_file(&oma, &file, &[]);
    let file_bytes = std::fs::read(&file).expect("cannot read decoded WAV");

    let file_input = run_cli(
        vec![
            OsString::from("--decode"),
            os(&oma),
            OsString::from("-"),
            OsString::from("-q"),
        ],
        None,
    );
    assert!(
        file_input.status.success(),
        "positional stdout decode failed: {}",
        String::from_utf8_lossy(&file_input.stderr)
    );
    assert!(
        file_input.stderr.is_empty(),
        "-q positional stdout wrote to stderr"
    );
    assert_bytes_equal("positional stdout vs file", &file_input.stdout, &file_bytes);

    let stdin_input = run_cli(
        vec![
            OsString::from("--decode"),
            OsString::from("-"),
            OsString::from("-"),
            OsString::from("-q"),
        ],
        Some(&input),
    );
    assert!(
        stdin_input.status.success(),
        "positional stdin/stdout decode failed: {}",
        String::from_utf8_lossy(&stdin_input.stderr)
    );
    assert!(
        stdin_input.stderr.is_empty(),
        "-q positional stdin/stdout wrote to stderr"
    );
    assert_bytes_equal(
        "positional stdin/stdout vs file",
        &stdin_input.stdout,
        &file_bytes,
    );
}

#[test]
fn percent_progress_goes_to_stderr_when_audio_owns_stdout() {
    let temp = TempDir::new("progress");
    let oma = encode_fixture(&temp, "lp2", false);

    let result = decode_stdout(&oma, &["--progress", "percent"]);
    assert!(
        result.status.success(),
        "progress decode failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(result.stdout.starts_with(b"RIFF"), "stdout must be audio");
    assert!(
        !result
            .stdout
            .windows(9)
            .any(|window| window == b"Progress:"),
        "progress text leaked into the audio stream"
    );
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("Progress: 100%"), "stderr: {stderr}");
}

#[test]
fn auto_detection_ignores_the_file_extension() {
    let temp = TempDir::new("auto");
    let oma = encode_fixture(&temp, "lp2", false);
    let renamed = temp.path("container.bin");
    std::fs::copy(&oma, &renamed).expect("cannot copy fixture");

    let file = temp.path("file.wav");
    decode_file(&renamed, &file, &[]);
    assert!(std::fs::metadata(&file).expect("missing WAV").len() > 44);
}

#[test]
fn invalid_input_fails_without_audio_on_stdout() {
    let temp = TempDir::new("invalid");
    let bad = temp.path("bad.oma");
    std::fs::write(&bad, b"this is not an ATRAC container").expect("cannot write bad input");

    let result = run_cli(
        vec![
            OsString::from("--decode"),
            os(&bad),
            OsString::from("--stdout"),
            OsString::from("-q"),
        ],
        None,
    );
    assert!(!result.status.success(), "invalid input must fail");
    assert!(result.stdout.is_empty(), "failure wrote audio to stdout");
    assert!(!result.stderr.is_empty(), "failure must explain itself");
}
