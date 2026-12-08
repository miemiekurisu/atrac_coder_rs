//! Decoder parity against an external frozen reference vector set.
//!
//! The vectors contain third-party audio and are intentionally not checked
//! into this repository.  Point `ATRAC_REFERENCE_VECTORS` at a directory that
//! holds:
//!
//! * `lp2_control.oma` / `lp2_control.ref.pcm`
//! * `lp4_control.oma` / `lp4_control.ref.pcm`
//! * `sp_sine.raw` / `sp_sine.ref.pcm`
//!
//! With the variable unset (or the directory absent) the test reports a skip
//! and succeeds, so a checkout without private assets still builds and tests.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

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
            "atrac3_decoder_parity_{tag}_{}_{stamp}_{serial}",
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

fn vector_dir() -> Option<PathBuf> {
    let raw = match std::env::var_os("ATRAC_REFERENCE_VECTORS") {
        Some(value) if !value.is_empty() => value,
        _ => {
            eprintln!("skip: ATRAC_REFERENCE_VECTORS is not set");
            return None;
        }
    };
    let path = PathBuf::from(raw);
    if !path.is_dir() {
        eprintln!(
            "skip: ATRAC_REFERENCE_VECTORS does not point at a directory: {}",
            path.display()
        );
        return None;
    }
    Some(path)
}

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_atrac3")
}

fn capture(args: Vec<OsString>) -> Output {
    Command::new(binary())
        .args(args)
        .output()
        .expect("cannot launch atrac3")
}

fn decode(input: &Path, extra: &[&str], output: &Path) {
    let mut args = vec![
        OsString::from("--decode"),
        input.as_os_str().to_owned(),
        OsString::from("-q"),
        OsString::from("-o"),
        output.as_os_str().to_owned(),
    ];
    for value in extra {
        args.push(OsString::from(value));
    }
    let result = capture(args);
    assert!(
        result.status.success(),
        "decode {} failed: {}",
        input.display(),
        String::from_utf8_lossy(&result.stderr)
    );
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

fn decode_and_compare(vectors: &Path, input: &str, reference: &str, extra: &[&str]) {
    let temp = TempDir::new(input);
    let output = temp.path("decoded.pcm");
    decode(&vectors.join(input), extra, &output);
    let actual = std::fs::read(&output).expect("cannot read decoded output");
    let expected = std::fs::read(vectors.join(reference)).expect("cannot read reference PCM");
    assert_bytes_equal(input, &actual, &expected);
}

#[test]
fn lp2_matches_reference_pcm() {
    let Some(vectors) = vector_dir() else {
        return;
    };
    decode_and_compare(
        &vectors,
        "lp2_control.oma",
        "lp2_control.ref.pcm",
        &["--raw-pcm"],
    );
}

#[test]
fn lp4_matches_reference_pcm() {
    let Some(vectors) = vector_dir() else {
        return;
    };
    decode_and_compare(
        &vectors,
        "lp4_control.oma",
        "lp4_control.ref.pcm",
        &["--raw-pcm"],
    );
}

#[test]
fn sp_matches_reference_pcm() {
    let Some(vectors) = vector_dir() else {
        return;
    };
    decode_and_compare(
        &vectors,
        "sp_sine.raw",
        "sp_sine.ref.pcm",
        &["--sp", "--sp-tail-zero", "--format", "raw", "--raw-pcm"],
    );
}
