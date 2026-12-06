//! Reference ATRAC3 LP2 PCM -> OMA engine (1:1 port of `encode_core_r49`).
//!
//! Block order, priming suppression, the three-block Finalize, the strict
//! source-length validation and the atomic destination replace all follow the
//! frozen reference exactly, so the byte stream is bit-identical.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::allocator::allocate_from_snapshot;
use crate::bandimp::{emulate_band_importance, make_native_stack};
use crate::bytes::le_u32;
use crate::sha256::Sha256;
use crate::stage03::{OnlineGainStage03, PCM_FRAME_BYTES};
use crate::stage09::{
    recover_stage09_to_stage11, stage12_bypass_from_original_state, stage12_from_original_state,
    ROOT_USED,
};
use crate::wav::{inspect, WavReader, BLOCK_BYTES};
use crate::writer::{write_bypass_unit, write_unit, UnitMeta};

pub type Result<T> = std::result::Result<T, String>;

pub const FRAME_BYTES: usize = 384;
pub const SOUND_UNIT_BYTES: usize = 192;
pub const FINALIZE_ZERO_BLOCKS: usize = 3;
pub const BATCH_BYTES: u64 = 256 * 1024;

/// Reference LP2 EA3 header: deterministic 85 bytes plus the opaque runtime id.
pub fn native_lp2_header() -> [u8; 96] {
    let mut h = [0u8; 96];
    h[0..8].copy_from_slice(&[0x45, 0x41, 0x33, 0x01, 0x00, 0x60, 0xff, 0xff]);
    h[12..16].copy_from_slice(&[0x01, 0x0f, 0x50, 0x00]);
    h[0x11] = 4;
    h[32..36].copy_from_slice(&[0x00, 0x00, 0x20, 0x30]);
    h
}

/// Bounded-memory source checksum, matching `sha256_file`.
pub fn sha256_file(path: &Path, chunk_size: usize) -> Result<String> {
    let mut file =
        File::open(path).map_err(|error| format!("cannot open {}: {error}", path.display()))?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; chunk_size];
    loop {
        let mut filled = 0usize;
        while filled < buffer.len() {
            match file.read(&mut buffer[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(ref error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
            }
        }
        if filled == 0 {
            break;
        }
        digest.update(&buffer[..filled]);
    }
    Ok(digest.finish_hex())
}

/// Aggregated per-unit accounting, accumulated exactly as in the reference.
#[derive(Debug, Clone, Default)]
pub struct EncodeStats {
    pub active_bands_total: i64,
    pub gain_groups_total: i64,
    pub tone_groups_total: i64,
    pub coded_frames: usize,
    pub flush_processed: usize,
    pub last_bits: usize,
}

/// Stateful block-at-a-time LP2 encoder core (Stage03 through the SU writer).
pub struct Lp2Encoder {
    stage03: OnlineGainStage03,
    primed: bool,
    pub stats: EncodeStats,
}

impl Lp2Encoder {
    pub fn new() -> Result<Lp2Encoder> {
        Ok(Lp2Encoder {
            stage03: OnlineGainStage03::new_lp2()?,
            primed: false,
            stats: EncodeStats::default(),
        })
    }

    /// Feed one 4096-byte PCM block; `None` for the suppressed priming packet.
    pub fn process_block(&mut self, block: &[u8], index: usize) -> Result<Option<Vec<u8>>> {
        if block.len() != PCM_FRAME_BYTES {
            return Err(format!(
                "PCM block must be {PCM_FRAME_BYTES} bytes, got {}",
                block.len()
            ));
        }
        let channel_info = self.stage03.process_frame(block)?;
        if !self.primed {
            self.primed = true;
            return Ok(None);
        }
        let mut frame: Vec<u8> = Vec::with_capacity(FRAME_BYTES);
        for channel in 0..2usize {
            let unit = 0xc80 + channel * 0x2d70;
            let prelude = emulate_band_importance(&self.stage03.root, channel)?;
            if prelude.root_at_5ec5.len() < ROOT_USED {
                return Err("rewritten root shorter than the stage09 view".to_string());
            }
            let root = prelude.root_at_5ec5[..ROOT_USED].to_vec();
            let stack = make_native_stack(&prelude);
            let budget = le_u32(&root, unit + 0x2d60);
            if budget < 40 {
                return Err(format!(
                    "core source block {index}, channel {channel}: +0x152DC low-budget branch"
                ));
            }
            let result = recover_stage09_to_stage11(&root, &stack, budget, channel, true)?;
            let (unit_bytes, bits, meta, active_bands) = if result.coordinator.is_none() {
                let snapshot = stage12_bypass_from_original_state(&result, &root, &stack, channel)?;
                let alloc = allocate_from_snapshot(&snapshot)?;
                let work = alloc
                    .bypass_work
                    .clone()
                    .ok_or_else(|| "missing bypass work buffer".to_string())?;
                let (bytes, bits, meta) = write_bypass_unit(&channel_info[channel], &alloc, &work)?;
                (bytes, bits, meta, alloc.active_bands())
            } else {
                let mut snapshot = stage12_from_original_state(&result, &root, &stack, channel)?;
                let boost = u64::from(le_u32(&root, unit + 0x2d58))
                    + u64::from(le_u32(&root, unit + 0x2af0));
                snapshot.priority_boost = boost != 0 && le_u32(&root, unit + 0x2d64) == 0;
                let alloc = allocate_from_snapshot(&snapshot)?;
                let (bytes, bits, meta) = write_unit(&channel_info[channel], &result, &alloc)?;
                (bytes, bits, meta, alloc.active_bands())
            };
            if unit_bytes.len() != SOUND_UNIT_BYTES || !(0..=1536).contains(&bits) {
                return Err(format!(
                    "broken Sound Unit size at block={index} ch={channel}"
                ));
            }
            frame.extend_from_slice(&unit_bytes);
            self.stats.active_bands_total += active_bands;
            self.stats.gain_groups_total += meta.gain_groups as i64;
            self.stats.tone_groups_total += meta.tones as i64;
            self.stats.last_bits = bits;
            let _: &UnitMeta = &meta;
        }
        if frame.len() != FRAME_BYTES {
            return Err("wrong LP2 frame length".to_string());
        }
        self.stats.coded_frames += 1;
        Ok(Some(frame))
    }
}

#[derive(Debug, Clone)]
pub struct EncodeSummary {
    pub status: &'static str,
    pub input_sha256: String,
    pub output_sha256: String,
    pub payload_sha256: String,
    pub source_samples_per_channel: usize,
    pub source_blocks: usize,
    pub source_blocks_used: usize,
    pub lp2_frames: usize,
    pub sound_units: usize,
    pub pcm_priming_blocks: usize,
    pub finalize_zero_blocks: usize,
    pub gain_groups_total: i64,
    pub tone_groups_total: i64,
    pub active_bands_total: i64,
    pub elapsed_seconds: f64,
    pub output_bytes: u64,
}

/// Encode `src` into an LP2 `.oma`, streaming to a private temporary file.
pub fn encode_wav(
    src: &Path,
    dst: &Path,
    max_source_blocks: Option<usize>,
    total_out: &mut usize,
    on_progress: &mut dyn FnMut(usize, usize, usize),
) -> Result<EncodeSummary> {
    if let Some(blocks) = max_source_blocks {
        if blocks < 1 {
            return Err("max_source_blocks must be >=1".to_string());
        }
    }
    if same_path(src, dst) {
        return Err("output would overwrite input".to_string());
    }
    let info = inspect(src)?;
    let original_blocks = info.full_input_blocks();
    let partial = max_source_blocks.map_or(false, |blocks| blocks < original_blocks);
    let pending_final_pcm = (info.samples_per_channel() as u64 * 4) % BATCH_BYTES;
    let finalize_zero_blocks = if pending_final_pcm != 0 {
        FINALIZE_ZERO_BLOCKS
    } else {
        0
    };
    let cutoff = match max_source_blocks {
        Some(blocks) => std::cmp::min(blocks, original_blocks),
        None => original_blocks,
    };
    let started = Instant::now();
    let pcm_sha = sha256_file(src, 1024 * 1024)?;
    if let Some(parent) = dst.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
    }

    let mut encoder = Lp2Encoder::new()?;
    let temp = unique_temp_path(dst);
    let mut payload_digest = Sha256::new();
    let mut output_digest = Sha256::new();
    let header = native_lp2_header();
    let mut written: u64 = 0;
    let mut reader = WavReader::open(src)?;
    let total_blocks = cutoff + if partial { 0 } else { finalize_zero_blocks };
    *total_out = total_blocks;

    let outcome: Result<()> = (|| {
        let mut out = new_output(&temp)?;
        out.write_all(&header)
            .map_err(|error| format!("cannot write {}: {error}", temp.display()))?;
        written += header.len() as u64;
        output_digest.update(&header);
        let mut processed = 0usize;
        let zero_padding = vec![0u8; BLOCK_BYTES];
        for index in 0..total_blocks {
            let block = if index < cutoff {
                reader.read_block(index)?
            } else {
                encoder.stats.flush_processed += 1;
                zero_padding.clone()
            };
            match encoder.process_block(&block, index)? {
                Some(frame) => {
                    out.write_all(&frame)
                        .map_err(|error| format!("cannot write {}: {error}", temp.display()))?;
                    written += frame.len() as u64;
                    payload_digest.update(&frame);
                    output_digest.update(&frame);
                }
                None => {}
            }
            processed += 1;
            on_progress(processed, total_blocks, encoder.stats.coded_frames);
        }
        if !partial {
            let expected = if finalize_zero_blocks == 0 {
                original_blocks.saturating_sub(1)
            } else {
                original_blocks + 2
            };
            if encoder.stats.coded_frames != expected {
                return Err(format!(
                    "Finalize frame count mismatch, expected {expected}, got {}",
                    encoder.stats.coded_frames
                ));
            }
        }
        out.flush()
            .map_err(|error| format!("cannot flush: {error}"))?;
        Ok(())
    })();

    if let Err(error) = outcome {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    if std::fs::rename(&temp, dst).is_err() {
        let _ = std::fs::remove_file(dst);
        if let Err(error) = std::fs::rename(&temp, dst) {
            let _ = std::fs::remove_file(&temp);
            return Err(format!("cannot replace {}: {error}", dst.display()));
        }
    }

    Ok(EncodeSummary {
        status: if partial {
            "ENCODED_PREFIX_UNVERIFIED"
        } else {
            "ENCODED_FULL_UNVERIFIED"
        },
        input_sha256: pcm_sha,
        output_sha256: output_digest.finish_hex(),
        payload_sha256: payload_digest.finish_hex(),
        source_samples_per_channel: info.samples_per_channel(),
        source_blocks: original_blocks,
        source_blocks_used: cutoff,
        lp2_frames: encoder.stats.coded_frames,
        sound_units: encoder.stats.coded_frames * 2,
        pcm_priming_blocks: 1,
        finalize_zero_blocks: encoder.stats.flush_processed,
        gain_groups_total: encoder.stats.gain_groups_total,
        tone_groups_total: encoder.stats.tone_groups_total,
        active_bands_total: encoder.stats.active_bands_total,
        elapsed_seconds: started.elapsed().as_secs_f64(),
        output_bytes: written,
    })
}

pub(crate) fn new_output(path: &Path) -> Result<File> {
    OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .map_err(|error| format!("cannot create {}: {error}", path.display()))
}

pub(crate) fn unique_temp_path(dst: &Path) -> PathBuf {
    let name = dst
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_else(|| "output.oma".to_string());
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or(0);
    let name = format!("{name}.writing.{pid}-{stamp}", pid = std::process::id());
    dst.parent().unwrap_or(Path::new(".")).join(name)
}

/// Best-effort `Path::resolve() == Path::resolve()` comparison.
pub(crate) fn same_path(src: &Path, dst: &Path) -> bool {
    let left = std::fs::canonicalize(src).unwrap_or_else(|_| src.to_path_buf());
    let right = std::fs::canonicalize(dst).unwrap_or_else(|_| dst.to_path_buf());
    left == right
}
