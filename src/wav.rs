//! Minimal streaming RIFF/WAVE reader for the encoder front-end.
//!
//! The checks and the truncation semantics deliberately mirror the frozen
//! reference front-end (`wave.open` + `inspect_wav`) so both engines accept
//! and reject exactly the same inputs. No third-party crate is used.

use std::fs::{File, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub type Result<T> = std::result::Result<T, String>;

/// One LP2/LP4 source block holds 1024 stereo frames of PCM16.
pub const SAMPLES_PER_BLOCK: usize = 1024;
pub const BYTES_PER_FRAME: usize = 4;
pub const BLOCK_BYTES: usize = SAMPLES_PER_BLOCK * BYTES_PER_FRAME;

const WAVE_FORMAT_PCM: u16 = 0x0001;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
/// KSDATAFORMAT_SUBTYPE_PCM, little-endian byte order as stored on disk.
const SUBTYPE_PCM: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
];
const MAX_INPUT_BYTES: u64 = 1 << 36;

fn u16le(b: &[u8], at: usize) -> Option<u16> {
    b.get(at..at + 2).map(|s| u16::from_le_bytes([s[0], s[1]]))
}

fn u32le(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// Frozen-layout description of a source file, as reported by `wave`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WavInfo {
    pub channels: usize,
    pub sample_rate: usize,
    pub sample_width: usize,
    pub comp_type: &'static str,
    pub frames: usize,
}

impl WavInfo {
    /// Python tuple repr used verbatim by the reference validation message.
    pub fn reference_tuple(&self) -> String {
        format!(
            "({}, {}, {}, '{}')",
            self.channels, self.sample_rate, self.sample_width, self.comp_type
        )
    }

    pub fn samples_per_channel(&self) -> usize {
        self.frames
    }

    pub fn full_input_blocks(&self) -> usize {
        (self.frames + SAMPLES_PER_BLOCK - 1) / SAMPLES_PER_BLOCK
    }
}

pub struct WavReader {
    file: File,
    data_offset: u64,
    data_len: usize,
    info: WavInfo,
}

impl WavReader {
    pub fn open(path: &Path) -> Result<WavReader> {
        let mut file =
            File::open(path).map_err(|error| format!("cannot open {}: {error}", path.display()))?;
        let meta: Metadata = file
            .metadata()
            .map_err(|error| format!("cannot stat {}: {error}", path.display()))?;
        let file_len = meta.len();

        let mut head = [0u8; 12];
        if !read_at(&mut file, 0, &mut head) {
            return Err("file does not start with RIFF id".to_string());
        }
        if &head[0..4] != b"RIFF" {
            return Err("file does not start with RIFF id".to_string());
        }
        if &head[8..12] != b"WAVE" {
            return Err("not a WAVE file".to_string());
        }

        let mut info: Option<WavInfo> = None;
        let mut data: Option<(u64, usize)> = None;
        let mut pos: u64 = 12;
        loop {
            if pos.checked_add(8).map_or(true, |next| next > file_len) {
                break;
            }
            let mut header = [0u8; 8];
            if !read_at(&mut file, pos, &mut header) {
                break;
            }
            let id = [header[0], header[1], header[2], header[3]];
            let size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as u64;
            let body = pos + 8;
            let available = std::cmp::min(size, file_len.saturating_sub(body)) as usize;
            if id == *b"fmt " {
                let mut body_bytes = vec![0u8; available];
                if !read_at(&mut file, body, &mut body_bytes) {
                    return Err("file trimmed in a bad way".to_string());
                }
                info = Some(parse_format(&body_bytes)?);
            } else if id == *b"data" {
                if info.is_none() {
                    return Err("data chunk before fmt chunk".to_string());
                }
                data = Some((body, available));
                break;
            }
            let padded = match size.checked_add(size & 1) {
                Some(value) => value,
                None => break,
            };
            pos = match body.checked_add(padded) {
                Some(next) => next,
                None => break,
            };
        }

        let mut info = info.ok_or_else(|| "fmt chunk and/or data chunk missing".to_string())?;
        let (data_offset, data_len) =
            data.ok_or_else(|| "fmt chunk and/or data chunk missing".to_string())?;
        let framesize = info
            .channels
            .checked_mul(info.sample_width)
            .ok_or_else(|| "bad # of channels".to_string())?;
        info.frames = data_len / framesize;

        let reader = WavReader {
            file,
            data_offset,
            data_len,
            info,
        };
        reader.validate()?;
        Ok(reader)
    }

    /// Replays the frozen `inspect_wav` acceptance rules.
    fn validate(&self) -> Result<()> {
        let expected = (2usize, 44100usize, 2usize);
        let actual = (
            self.info.channels,
            self.info.sample_rate,
            self.info.sample_width,
        );
        if actual != expected || self.info.comp_type != "NONE" {
            return Err(format!(
                "input must be stereo 44100Hz PCM16 WAV, got {}",
                self.info.reference_tuple()
            ));
        }
        if self.info.frames == 0 {
            return Err("empty WAV input is unsupported".to_string());
        }
        let pcm_bytes = (self.info.frames as u64)
            .checked_mul(BYTES_PER_FRAME as u64)
            .ok_or_else(|| "input too large for frozen reference profile".to_string())?;
        if pcm_bytes > MAX_INPUT_BYTES {
            return Err("input too large for frozen reference profile".to_string());
        }
        Ok(())
    }

    pub fn info(&self) -> &WavInfo {
        &self.info
    }

    /// Read source block `index`, zero-padding a genuinely partial final
    /// block, exactly like `readframes(1024)` plus the reference `ljust`.
    pub fn read_block(&mut self, index: usize) -> Result<Vec<u8>> {
        let remaining = self
            .info
            .frames
            .saturating_sub(index.saturating_mul(SAMPLES_PER_BLOCK));
        let samples_this_block = std::cmp::min(SAMPLES_PER_BLOCK, remaining);
        let expected_bytes = samples_this_block * BYTES_PER_FRAME;
        let offset = self.data_offset + (index as u64) * (BLOCK_BYTES as u64);
        let mut block = vec![0u8; BLOCK_BYTES];
        let want = std::cmp::min(expected_bytes, BLOCK_BYTES);
        let data_end = self.data_offset + self.data_len as u64;
        let available = data_end.saturating_sub(offset).min(want as u64) as usize;
        let mut got = 0usize;
        if available > 0 {
            let mut buf = vec![0u8; available];
            if read_at(&mut self.file, offset, &mut buf) {
                block[..available].copy_from_slice(&buf);
                got = available;
            }
        }
        if got != expected_bytes {
            return Err(format!(
                "truncated WAV PCM at source block {index}: expected {expected_bytes} bytes, got {got}"
            ));
        }
        Ok(block)
    }
}

/// `wave.open` + `inspect_wav` without keeping the handle alive.
pub fn inspect(path: &Path) -> Result<WavInfo> {
    WavReader::open(path).map(|reader| reader.info)
}

fn parse_format(bytes: &[u8]) -> Result<WavInfo> {
    if bytes.len() < 14 {
        return Err("fmt chunk missing".to_string());
    }
    let format_tag = u16le(bytes, 0).ok_or_else(|| "fmt chunk missing".to_string())?;
    let channels = u16le(bytes, 2).unwrap_or(0) as usize;
    let sample_rate = u32le(bytes, 4).unwrap_or(0) as usize;
    let bits = u16le(bytes, 14).ok_or_else(|| "file trimmed in a bad way".to_string())?;
    if format_tag != WAVE_FORMAT_PCM && format_tag != WAVE_FORMAT_EXTENSIBLE {
        return Err(format!("unknown format: '{format_tag}'"));
    }
    if format_tag == WAVE_FORMAT_EXTENSIBLE {
        if bytes.len() < 40 {
            return Err("file trimmed in a bad way".to_string());
        }
        if bytes[24..40] != SUBTYPE_PCM {
            return Err("unknown extended format".to_string());
        }
    }
    let sample_width = ((bits as usize) + 7) / 8;
    if sample_width == 0 {
        return Err("bad sample width".to_string());
    }
    if channels == 0 {
        return Err("bad # of channels".to_string());
    }
    Ok(WavInfo {
        channels,
        sample_rate,
        sample_width,
        comp_type: "NONE",
        frames: 0,
    })
}

/// Fill `buf` from `offset`; false when the file ends early.
fn read_at(file: &mut File, offset: u64, buf: &mut [u8]) -> bool {
    if buf.is_empty() {
        return true;
    }
    if file.seek(SeekFrom::Start(offset)).is_err() {
        return false;
    }
    let mut filled = 0usize;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(ref error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    filled == buf.len()
}
