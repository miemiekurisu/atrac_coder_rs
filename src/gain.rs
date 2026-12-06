//! Bit-exact port of the frozen reference +0x17A70 parent / +0x17E00 child
//! gain-choice chain (`ref_gain_envelope_r34`, `ref_parent_observed_r34`,
//! `ref_parent_workspace_r34`, `ref_gain_choice_r39`) together with the
//! LP4-only nonzero-descriptor variant (`lp4/gain_mode_r2`).
//!
//! LP2 and LP4 share every helper below; only `lp4_choose_gain_from_work`
//! replaces the child-mode dispatch and the zero-count onset gate.

use std::sync::OnceLock;

use crate::dsp::extract_mode_peak_from_root;
use crate::tables::{GAIN_BITS, GAIN_ONSET_THRESHOLD_BITS, MIN_PEAK_BITS, RAMP_BITS};
use crate::x87asm::{Program, Transcript};

/// The frozen reference modules raise `ValueError` with plain messages.
pub type Error = String;
pub type Result<T> = std::result::Result<T, Error>;

pub const ROOT_SIZE: usize = 0x20000;
pub const UNIT_SIZE: usize = 0x2D70;
pub const CONTROL_OFFSET: usize = 0x2A28;
pub const CONTROL_STEP: usize = 0xCC;
pub const OLD_PEAK_OFFSET: usize = 0x40;
pub const PEAK_BYTES: usize = 128;
pub const ANALYSIS_BYTES: usize = 256;
pub const GAIN_LEVEL_OFFSET: usize = 0x20;

/// `Transcript.execute()` default loop guard.
const MAX_STEPS: u64 = 50_000;

/// The +0x17E00 disassembly is a frozen constant, decoded exactly once.
pub fn instructions() -> &'static Program {
    static PROGRAM: OnceLock<Program> = OnceLock::new();
    PROGRAM.get_or_init(Program::load)
}

fn raw_to_f32(word: u32) -> f64 {
    f32::from_bits(word) as f64
}

/// `struct.pack('<f', value)` plus the reference OverflowError fallback.
fn f32_to_raw(value: f64) -> u32 {
    if value.is_nan() {
        if value.is_sign_negative() {
            0xff80_0000
        } else {
            0x7fc0_0000
        }
    } else {
        (value as f32).to_bits()
    }
}

fn short(buf: &[u8], off: usize, len: usize) -> Result<&[u8]> {
    if off <= buf.len() && buf.len() - off >= len {
        Ok(&buf[off..off + len])
    } else {
        Err(format!(
            "unpack_from requires a buffer of at least {} bytes",
            off + len
        ))
    }
}

fn unpack32(buf: &[u8], off: usize) -> Result<u32> {
    let bytes = short(buf, off, 4)?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn f32_at(buf: &[u8], off: usize) -> Result<f64> {
    Ok(raw_to_f32(unpack32(buf, off)?))
}

fn pack32(buf: &mut [u8], off: usize, value: u32) -> Result<()> {
    if off + 4 > buf.len() {
        return Err(format!(
            "pack_into requires a buffer of at least {} bytes",
            off + 4
        ));
    }
    buf[off..off + 4].copy_from_slice(&value.to_le_bytes());
    Ok(())
}

fn unpack_array8(controls: &[u8], base: usize) -> Result<[u32; 8]> {
    let mut out = [0u32; 8];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = unpack32(controls, base + i * 4)?;
    }
    Ok(out)
}

/// Original x86 synthesis: `(delta*step + old*8)<<20 + RAMP_BITS[index&7]`.
pub fn interpolate_gain_bits(old: i64, new: i64, step: i64) -> Result<u32> {
    if !(1..=8).contains(&step) {
        return Err(String::from("interpolation position out of bounds"));
    }
    let index = (old * 8 + (new - old) * step) & 0xffff_ffff;
    let ramp = i64::from(RAMP_BITS[(index & 7) as usize]);
    Ok((((index << 20) + ramp) & 0xffff_ffff) as u32)
}

/// One interleaved 4-lane spectral multiply at +0x17E7CD1..+0x17E7DCF.
fn multiply(out: &mut [u8], start: usize, index: i64, raw_gain: u32) -> Result<()> {
    if index < 0 {
        return Err(String::from("gain write outside physical root buffer"));
    }
    let offset = start as i64 + 16 * index;
    if offset + 4 > out.len() as i64 {
        return Err(String::from("gain write outside physical root buffer"));
    }
    let offset = offset as usize;
    let value = f32_at(out, offset)? * raw_to_f32(raw_gain);
    pack32(out, offset, f32_to_raw(value))
}

/// Reference +0x17A70 spectral gain applicator for decoded control points.
pub fn apply_gain_envelope(
    root: &[u8],
    unit_offset: usize,
    mode: usize,
    controls: &[u8],
    control_count: i64,
) -> Result<Vec<u8>> {
    if !(0..=3).contains(&mode) || !(0..=7).contains(&control_count) {
        return Err(String::from("unsupported mode or control point count"));
    }
    let control_count = control_count as usize;
    if controls.len() < 0x40 {
        return Err(String::from("controls buffer too short"));
    }
    let mut out = root.to_vec();
    if control_count == 0 {
        return Ok(out);
    }
    let start = unit_offset + 0x1000 + 4 * mode;
    if start + 16 * 265 > out.len() {
        return Err(String::from("gain buffer outside root memory"));
    }
    let pos = unpack_array8(controls, 0)?;
    let levels = unpack_array8(controls, 0x20)?;
    if levels[control_count] != 4 {
        return Err(String::from("missing reference level-4 gain sentinel"));
    }
    if pos[..control_count].iter().any(|&point| point > 32) {
        return Err(String::from("gain position outside 32 blocks"));
    }
    if levels[..=control_count]
        .iter()
        .any(|&level| level >= GAIN_BITS.len() as u32)
    {
        return Err(String::from("gain level outside source table"));
    }
    let mut cursor = 0i64;
    for i in 0..=control_count {
        let level = i64::from(levels[i]);
        if level == 4 {
            // +0x17E7CBF: the terminal sentinel ends the walk.
            if i == control_count {
                break;
            }
            cursor = i64::from(pos[i]) * 8 + 1;
        } else {
            let bound = i64::from(pos[i]) * 8;
            let mut k = cursor;
            while k <= bound {
                multiply(&mut out, start, k, GAIN_BITS[level as usize])?;
                k += 1;
            }
            cursor = bound + 1;
        }
        if i >= control_count {
            break;
        }
        let target = i64::from(levels[i + 1]);
        for j in 1..=8i64 {
            let gain = interpolate_gain_bits(level, target, j)?;
            multiply(&mut out, start, i64::from(pos[i]) * 8 + j, gain)?;
        }
        cursor = i64::from(pos[i]) * 8 + 9;
    }
    Ok(out)
}

/// Recovered bounded parent +0x17A70 path: run the +0x17E00 child transcript.
pub fn apply_observed_parent(
    state: &[u8],
    spectrum: &[u8],
    new_input: &[u8],
    child_mode: i32,
    prog: &Program,
) -> Result<(i32, Vec<u8>)> {
    if state.len() != 256 || spectrum.len() != 256 || new_input.len() != 128 {
        return Err(String::from(
            "256 byte state and spectrum and 128 byte input expected",
        ));
    }
    // +0x17A70 caches the original 32 words as local x87 analysis input.
    if state[0x40..0xc0] != spectrum[..128] {
        return Err(String::from(
            "the 32 historic state samples must equal analysis scratch",
        ));
    }
    let mut buffer = state.to_vec();
    buffer[0x40..0xc0].copy_from_slice(new_input);
    // +0x17B38 calls the original +0x17E00.
    let mut cpu = Transcript::new(&buffer, spectrum, child_mode, prog);
    let rc = cpu.execute(MAX_STEPS);
    let mut new = cpu.state();
    // +0x17AC5..+0x17AF2 compares positive f32 raw words as uint32.
    let mut peak = MIN_PEAK_BITS;
    for i in 0..32usize {
        let word = unpack32(spectrum, i * 4)?;
        if word & 0x8000_0000 != 0 {
            return Err(String::from(
                "signed or NaN input outside verified unsigned-positive domain",
            ));
        }
        if word > peak {
            peak = word;
        }
    }
    pack32(&mut new, 0xc0, peak)?;
    // +0x17C35: the positive-return gain branch inserts a level-4 sentinel.
    if rc != 0 {
        if !(1..=7).contains(&rc) {
            return Err(String::from("candidate count outside observed range"));
        }
        pack32(&mut new, 0x20 + rc as usize * 4, 4)?;
    }
    Ok((rc, new))
}

/// Reference mode-0 zero-count transient override (+0x17B68..+0x17C26).
pub fn recover_zero_count_onset(
    root: &[u8],
    unit_offset: usize,
    mode: usize,
    state: &[u8],
    previous_peaks: &[u8],
) -> Result<(i32, Vec<u8>)> {
    if mode != 0 {
        return Ok((0, state.to_vec()));
    }
    let threshold = raw_to_f32(GAIN_ONSET_THRESHOLD_BITS);
    if unpack32(root, unit_offset + 0x2d64)? != 0 || unpack32(state, 0xc8)? != 0 {
        return Ok((0, state.to_vec()));
    }
    let mode1_count = unpack32(root, unit_offset + 0x2bbc)?;
    if !(1..=7).contains(&mode1_count) {
        return Ok((0, state.to_vec()));
    }
    if !(f32_at(state, 0xc0)? <= threshold) {
        return Ok((0, state.to_vec()));
    }
    // +0x17B9F initializes min/max to the unity level 4.
    let mut lowest = 4i64;
    let mut highest = 4i64;
    for i in 0..mode1_count as usize {
        let level = i64::from(unpack32(root, unit_offset + 0x2b14 + i * 4)?);
        if level < lowest {
            lowest = level;
        }
        if level > highest {
            highest = level;
        }
    }
    if highest - lowest < 2 {
        return Ok((0, state.to_vec()));
    }
    let first_position = unpack32(root, unit_offset + 0x2af4)?;
    if first_position > 31 {
        return Err(String::from(
            "mode1 first position outside original 32 peak groups",
        ));
    }
    if previous_peaks.len() != 128 {
        return Err(String::from(
            "previous peak scratch requires 32 float32 words",
        ));
    }
    for i in 0..=first_position as usize {
        if !(f32_at(previous_peaks, i * 4)? <= threshold) {
            return Ok((0, state.to_vec()));
        }
    }
    let mut new = state.to_vec();
    pack32(&mut new, 0, first_position)?;
    pack32(&mut new, 0x20, 5)?;
    pack32(&mut new, 0x24, 4)?;
    Ok((1, new))
}

/// Observed reference +0x17A70 root-workspace effects: (result, updated root).
pub fn apply_observed_parent_workspace(
    root: &[u8],
    unit_offset: usize,
    mode: usize,
    child_spectrum: &[u8],
    new_inputs: &[u8],
    prog: &Program,
) -> Result<(i32, Vec<u8>)> {
    if unit_offset >= root.len() {
        return Err(String::from("invalid unit offset"));
    }
    let base = unit_offset + 0x2a28 + mode * 204;
    if base + 256 > root.len() {
        return Err(String::from("state outside root"));
    }
    let (mut rc, mut state) = apply_observed_parent(
        short(root, base, 256)?,
        child_spectrum,
        new_inputs,
        mode as i32,
        prog,
    )?;
    if rc == 0 && mode == 0 {
        let peaks: &[u8] = if child_spectrum.len() >= 128 {
            &child_spectrum[..128]
        } else {
            child_spectrum
        };
        let (next_rc, next_state) =
            recover_zero_count_onset(root, unit_offset, mode, &state, peaks)?;
        rc = next_rc;
        state = next_state;
    }
    let mut updated = root.to_vec();
    updated[base..base + 256].copy_from_slice(short(&state, 0, 256)?);
    // +0x17B54: mode 0 mirrors state[0xC8] into unit+0x2D58, even at zero.
    if mode == 0 {
        if unit_offset + 0x2d58 + 4 > updated.len() {
            return Err(String::from("mode0 cross-state field outside root"));
        }
        updated[unit_offset + 0x2d58..unit_offset + 0x2d5c]
            .copy_from_slice(short(&state, 0xc8, 4)?);
    }
    let updated = apply_gain_envelope(&updated, unit_offset, mode, &state, i64::from(rc))?;
    Ok((rc, updated))
}

/// One recovered +0x17A70 gain decision for a single analysis mode.
#[derive(Clone, Debug)]
pub struct GainChoiceResult {
    pub count: usize,
    pub mode: usize,
    pub unit_offset: usize,
    pub previous_peaks: Vec<u8>,
    pub current_peaks: Vec<u8>,
    /// State exactly at the original +0x17A70 return.
    pub parent_exit_root: Vec<u8>,
    /// State after the +0x150F0 count and sentinel stores.
    pub caller_exit_root: Vec<u8>,
}

impl GainChoiceResult {
    pub fn analysis_scratch(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(ANALYSIS_BYTES);
        out.extend_from_slice(&self.previous_peaks);
        out.extend_from_slice(&self.current_peaks);
        out
    }

    pub fn control_base(&self) -> usize {
        self.unit_offset + CONTROL_OFFSET + self.mode * CONTROL_STEP
    }

    /// +0x017E5219: count returned by the child at descriptor+0xC8.
    pub fn count_offset(&self) -> usize {
        self.control_base() + 0xC8
    }

    pub fn sentinel_offset(&self) -> usize {
        self.control_base() + GAIN_LEVEL_OFFSET + self.count * 4
    }

    pub fn gain_positions(&self) -> Result<Vec<u32>> {
        let base = self.control_base();
        let mut out = Vec::with_capacity(self.count);
        for i in 0..self.count {
            out.push(unpack32(&self.caller_exit_root, base + i * 4)?);
        }
        Ok(out)
    }

    pub fn gain_levels(&self) -> Result<Vec<u32>> {
        let base = self.control_base() + GAIN_LEVEL_OFFSET;
        let mut out = Vec::with_capacity(self.count + 1);
        for i in 0..=self.count {
            out.push(unpack32(&self.caller_exit_root, base + i * 4)?);
        }
        Ok(out)
    }
}

/// Choose the native gain control from the current original root state.
pub fn choose_gain_from_work(
    root: &[u8],
    unit_offset: usize,
    mode: usize,
) -> Result<GainChoiceResult> {
    if root.len() < ROOT_SIZE {
        return Err(String::from(
            "requires complete original 0x20000-byte root-workspace",
        ));
    }
    if !(0..=3).contains(&mode) {
        return Err(String::from("four modes (0..3)"));
    }
    if unit_offset > root.len() - UNIT_SIZE {
        return Err(String::from("native channel unit outside root workspace"));
    }
    let base = unit_offset + CONTROL_OFFSET + mode * CONTROL_STEP;
    let previous = short(root, base + OLD_PEAK_OFFSET, PEAK_BYTES)?.to_vec();
    let current = extract_mode_peak_from_root(root, unit_offset, mode);
    if previous.len() != PEAK_BYTES || current.len() != PEAK_BYTES {
        return Err(String::from("truncated gain analysis scratch"));
    }
    let child_scratch = {
        let mut scratch = previous.clone();
        scratch.extend_from_slice(&current);
        scratch
    };
    let (rc, parent) = apply_observed_parent_workspace(
        root,
        unit_offset,
        mode,
        &child_scratch,
        &current,
        instructions(),
    )?;
    if !(0..=7).contains(&rc) {
        return Err(format!("original +0x17A70 returned unsupported count {rc}"));
    }
    let mut caller = parent.clone();
    // +0x017E5219: [unit + 0x2AF0 + mode*0xCC] <- rc.
    pack32(&mut caller, base + 0xC8, rc as u32)?;
    // +0x017E5223: [unit + 0x2A48 + mode*0xCC + rc*4] <- 4.
    pack32(&mut caller, base + GAIN_LEVEL_OFFSET + rc as usize * 4, 4)?;
    Ok(GainChoiceResult {
        count: rc as usize,
        mode,
        unit_offset,
        previous_peaks: previous,
        current_peaks: current,
        parent_exit_root: parent,
        caller_exit_root: caller,
    })
}

/// LP4 Joint Stereo variant: nonzero descriptor selects the +0x17AFB child mode.
pub fn lp4_choose_gain_from_work(
    root: &[u8],
    unit: usize,
    mode: usize,
) -> Result<GainChoiceResult> {
    let base = unit + CONTROL_OFFSET + mode * CONTROL_STEP;
    let previous = short(root, base + 0x40, 0x80)?.to_vec();
    let current = extract_mode_peak_from_root(root, unit, mode);
    let spectrum = {
        let mut scratch = previous.clone();
        scratch.extend_from_slice(&current);
        scratch
    };
    let descriptor = unpack32(root, unit + 0x2d64)?;
    let child_mode = if descriptor != 0 {
        let previous_mode = unpack32(root, 0xb68 + mode * 4)? as i32;
        let current_mode = unpack32(root, 0xb78 + mode * 4)? as i32;
        if previous_mode != current_mode {
            5
        } else if previous_mode == 3 {
            -1
        } else {
            0
        }
    } else {
        mode as i32
    };
    let (rc, state) = apply_observed_parent(
        short(root, base, 256)?,
        &spectrum,
        &current,
        child_mode,
        instructions(),
    )?;
    let mut final_state = state;
    let mut count = rc;
    if rc == 0 && mode == 0 && descriptor == 0 {
        let (next_rc, next_state) =
            recover_zero_count_onset(root, unit, mode, &final_state, &previous)?;
        count = next_rc;
        final_state = next_state;
    }
    let mut parent = root.to_vec();
    parent[base..base + 256].copy_from_slice(short(&final_state, 0, 256)?);
    if mode == 0 {
        if unit + 0x2d58 + 4 > parent.len() {
            return Err(String::from("mode0 cross-state field outside root"));
        }
        parent[unit + 0x2d58..unit + 0x2d5c].copy_from_slice(short(&final_state, 0xc8, 4)?);
    }
    let parent = apply_gain_envelope(&parent, unit, mode, &final_state, i64::from(count))?;
    let mut caller = parent.clone();
    pack32(&mut caller, base + 0xc8, count as u32)?;
    pack32(
        &mut caller,
        base + GAIN_LEVEL_OFFSET + count as usize * 4,
        4,
    )?;
    Ok(GainChoiceResult {
        count: count as usize,
        mode,
        unit_offset: unit,
        previous_peaks: previous,
        current_peaks: current,
        parent_exit_root: parent,
        caller_exit_root: caller,
    })
}
