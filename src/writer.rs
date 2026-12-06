//! Sound Unit bitstream writer for recovered reference LP2 state (R46).
//!
//! Byte-for-byte mirror of
//! `ref_lp2_cli/engine/r46_integration/ref_sound_unit_writer_r46.py`.
//! Spectral requantization and symbol coding live in [`crate::syntax`]; this
//! module owns only the field layout plus the native-workspace validation the
//! Reference performs before it emits a field. Every reference `ValueError`
//! becomes a Rust `Err`, so an unsupported state never produces a frame.

use crate::allocator::{AllocatorResult, WORK_BASE};
use crate::bits::BitSink;
use crate::stage03::ChannelGainDecisions;
use crate::stage09::Stage0911Result;
use crate::syntax::{encode_symbols, huff_table, quantize_spectral, Huff};
use crate::tables::CLC_LEN;

pub type Result<T> = std::result::Result<T, String>;

/// Total coded size of one stereo Sound Unit pair, in bits.
pub const SOUND_UNIT_BITS: usize = 1536;

/// Diagnostic fields the reference returns next to the coded unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitMeta {
    pub gain_groups: usize,
    pub tones: usize,
    /// Only the bypass writer reports a component count.
    pub tone_components: Option<usize>,
    pub mode: i64,
    pub symbols: usize,
}

/// `int(work[byte // 4])` on an unsigned dword view, bounds checked.
fn word(area: &[u32], byte: i64) -> Result<i64> {
    if byte < 0 || byte % 4 != 0 {
        return Err(format!("unaligned workspace read {byte:#x}"));
    }
    area.get((byte / 4) as usize)
        .map(|&value| i64::from(value))
        .ok_or_else(|| format!("workspace read {byte:#x} outside area"))
}

/// `work[off // 4 : off // 4 + 6]`.
fn node_words(area: &[u32], byte: i64, count: usize) -> Result<&[u32]> {
    let start = (byte / 4) as usize;
    area.get(start..start + count)
        .ok_or_else(|| format!("workspace node {byte:#x} outside area"))
}

/// `BitSink.write`: the reference rejects anything outside `0 <= value < 1 << n`.
fn write_bits(sink: &mut BitSink, value: i64, n: u32) -> Result<()> {
    if n == 0 || n >= 64 || value < 0 || value >= (1i64 << n) {
        return Err(format!("Invalid bits {value} width={n}"));
    }
    sink.write(value as u64, n);
    Ok(())
}

/// `[int(x) & mask for x in values]` followed by two's complement sign extension.
fn sign_extend(values: &[u32], width: u32) -> Vec<i32> {
    let mask = (1i64 << width) - 1;
    let sign = 1i64 << (width - 1);
    values
        .iter()
        .map(|&raw| {
            let value = i64::from(raw) & mask;
            let signed = if value & sign != 0 {
                value - (1i64 << width)
            } else {
                value
            };
            signed as i32
        })
        .collect()
}

fn require_window(window: i64) -> Result<()> {
    if (1..=4).contains(&window) {
        Ok(())
    } else {
        Err(format!("invalid tonal window {window}"))
    }
}

/// `+0x156E0` gain envelope: sync nibble, group count, then every control.
fn write_gain_envelope(
    sink: &mut BitSink,
    channel: &ChannelGainDecisions,
    gain_n: usize,
) -> Result<()> {
    write_bits(sink, 0x28, 6)?;
    write_bits(sink, gain_n as i64 - 1, 2)?;
    for control in channel.controls.iter().rev().take(gain_n) {
        let count = control.count;
        write_bits(sink, count as i64, 3)?;
        let levels = control.gain_levels()?;
        let positions = control.gain_positions()?;
        for index in 0..count.min(levels.len()).min(positions.len()) {
            write_bits(sink, i64::from(levels[index]), 4)?;
            write_bits(sink, i64::from(positions[index]), 5)?;
        }
    }
    Ok(())
}

/// Common tail: band table, scale factors, requantized spectrum and padding.
#[allow(clippy::too_many_arguments)]
fn write_spectrum_tail(
    sink: &mut BitSink,
    stage12: &AllocatorResult,
    tiers: &[i64],
    scales: &[i64],
    huff: &[Huff; 7],
    overflow: &str,
) -> Result<(usize, usize)> {
    write_bits(sink, tiers.len() as i64 - 1, 5)?;
    write_bits(sink, 0, 1)?;
    for &tier in tiers {
        write_bits(sink, tier, 3)?;
    }
    for (&tier, &scale) in tiers.iter().zip(scales.iter()) {
        if tier != 0 {
            write_bits(sink, scale, 6)?;
        }
    }
    let unsigned_tiers: Vec<u32> = tiers.iter().map(|&tier| tier as u32).collect();
    let unsigned_scales: Vec<u32> = scales.iter().map(|&scale| scale as u32).collect();
    let quantized = quantize_spectral(&stage12.spectrum, &unsigned_tiers, &unsigned_scales)?;
    let mut symbols = 0usize;
    for (&tier, values) in tiers.iter().zip(quantized.iter()) {
        symbols += values.len();
        if tier != 0 {
            encode_symbols(sink, tier as usize, 0, values, huff)?;
        }
    }
    let bits = sink.pos();
    if bits > SOUND_UNIT_BITS {
        return Err(overflow.replace("{}", &bits.to_string()));
    }
    if bits < SOUND_UNIT_BITS {
        sink.write(0, (SOUND_UNIT_BITS - bits) as u32);
    }
    Ok((bits, symbols))
}
/// Reference `+0x15900`: serialize the per-group tonal work area verbatim.
///
/// `address_base` is the native workspace pointer, or zero for
/// coordinator-generated normalized candidate pointers. The caller owns the
/// group-count field, the gain envelope and the spectral tail.
pub fn write_tonal_groups_from_native_work(
    sink: &mut BitSink,
    work: &[u32],
    gain_n: usize,
    address_base: i64,
    huff: &[Huff; 7],
) -> Result<usize> {
    if work.len() * 4 != 0xc80 {
        return Err("original tonal workspace must be 0xC80 bytes".to_string());
    }
    let groups = word(work, 0x10c)?;
    let mode = word(work, 0x108)?;
    if !(1..=4).contains(&gain_n) || !(1..=2).contains(&groups) || (mode != 0 && mode != 1) {
        return Err(format!(
            "invalid original tonal header gain={gain_n} groups={groups} mode={mode}"
        ));
    }
    if address_base < 0 || address_base > i64::from(u32::MAX) - 0xc80 {
        return Err("invalid 32-bit tonal workspace base".to_string());
    }
    write_bits(sink, mode, 2)?;
    let mut emitted = 0usize;
    for group in 0..groups {
        let lane = 0x110 + group * 0x218;
        let mut flags = Vec::with_capacity(gain_n);
        for index in 0..(gain_n as i64) {
            let set = word(work, lane + 4 * index)? != 0;
            write_bits(sink, i64::from(set), 1)?;
            flags.push(set);
        }
        let window_len = word(work, lane + 0x14)? + 1;
        let qsel = word(work, lane + 0x10)?;
        require_window(window_len)?;
        if !(2..=7).contains(&qsel) {
            return Err(format!(
                "unsupported native tonal selector/window group={group} qsel={qsel} window={window_len}"
            ));
        }
        // R116 runtime tables contain no mode=1 codebook for qsel 2/4/6.
        if mode == 1 && matches!(qsel, 2 | 4 | 6) {
            return Err(format!(
                "native tonal codebook is NULL mode={mode} qsel={qsel}"
            ));
        }
        write_bits(sink, window_len - 1, 3)?;
        write_bits(sink, qsel, 3)?;
        let width = CLC_LEN[qsel as usize];
        if width < 1 {
            return Err(format!("invalid codebook width for selector {qsel}"));
        }
        let width = width as u32;
        for part in 0..(4 * gain_n) {
            if !flags[part >> 2] {
                continue;
            }
            let block = lane + (part as i64) * 32;
            let count = word(work, block + 0x18)?;
            if !(0..=7).contains(&count) {
                return Err("invalid native tonal component count".to_string());
            }
            write_bits(sink, count, 3)?;
            for index in 0..count {
                let pointer = word(work, block + 0x1c + 4 * index)?;
                let node_off = pointer - address_base;
                if node_off < 0x540 || node_off + 24 > 0xc80 || (node_off - 0x540) % 24 != 0 {
                    return Err(format!(
                        "invalid native tonal node pointer {pointer:#x} base {address_base:#x}"
                    ));
                }
                let node = node_words(work, node_off, 6)?;
                let position = i64::from(node[4]);
                let scale = i64::from(node[5]);
                if position < (part as i64) * 64
                    || position >= ((part + 1) as i64) * 64
                    || !(0..64).contains(&scale)
                {
                    return Err(format!(
                        "invalid native tonal node position/scale pos={position} scale={scale} part={part}"
                    ));
                }
                write_bits(sink, scale, 6)?;
                write_bits(sink, position % 64, 6)?;
                let values = sign_extend(&node[..window_len as usize], width);
                encode_symbols(sink, qsel as usize, mode as usize, &values, huff)?;
                emitted += 1;
            }
        }
    }
    Ok(emitted)
}

/// Encode one Sound Unit from PCM-derived Stage03 decisions, the recovered
/// Stage09/11 coordinator workspace and the Stage12 allocator result.
pub fn write_unit(
    channel: &ChannelGainDecisions,
    stage11: &Stage0911Result,
    stage12: &AllocatorResult,
) -> Result<(Vec<u8>, usize, UnitMeta)> {
    let coordinator = stage11
        .coordinator
        .as_ref()
        .ok_or_else(|| "bypass SU not yet attached".to_string())?;
    let huff = huff_table();
    let root = &coordinator.root;
    // +0x17650 can append candidate copies at position+2. The original writer
    // consumes the *post-expansion* list, not the initial collector.
    let mut nodes = coordinator.finished.node_count;
    // +0x17447 single-node early exits cancel the candidates.
    let num_tone = word(root, 0x10c)?;
    if num_tone == 0 {
        nodes = 0;
    }
    let mut positions: Vec<i64> = Vec::with_capacity(nodes);
    let mut tones: Vec<(i64, i64, Vec<i32>)> = Vec::with_capacity(nodes);
    for index in 0..(nodes as i64) {
        let base = 0x540 + 24 * index;
        let node = node_words(root, base, 6)?;
        let position = i64::from(node[4]);
        let scale = i64::from(node[5]);
        let symbols: Vec<i32> = node[..4]
            .iter()
            .map(|&raw| {
                let value = i64::from(raw) & 7;
                let signed = if value & 4 != 0 { value - 8 } else { value };
                signed as i32
            })
            .collect();
        positions.push(position);
        tones.push((position, scale, symbols));
    }
    if num_tone > 2 {
        return Err("unverified native tonal group count".to_string());
    }
    // Original +0x156E0 consumes the post-allocator group count at work+0x104.
    let gain_n = word(&stage12.work, 0x104)?;
    if gain_n > 4 {
        return Err("too many gain groups".to_string());
    }
    let gain_n = gain_n as usize;
    let mode = if nodes != 0 { word(root, 0x108)? } else { 0 };
    let window_length = if nodes != 0 {
        word(root, 0x124)? + 1
    } else {
        4
    };
    require_window(window_length)?;
    if mode != 0 && mode != 1 {
        return Err("invalid tonal mode".to_string());
    }

    let mut sink = BitSink::new();
    write_gain_envelope(&mut sink, channel, gain_n)?;
    write_bits(&mut sink, num_tone, 5)?;
    if num_tone == 2 {
        // R116 directly executes reference +0x15900 with two valid 0x218-stride
        // lanes. The coordinator uses zero-based normalized candidate pointers.
        write_tonal_groups_from_native_work(&mut sink, root, gain_n, 0, &huff)?;
    } else if num_tone != 0 {
        write_bits(&mut sink, mode, 2)?;
        // Preserve the verified native single-group path byte-for-byte.
        for _group in 0..num_tone {
            let mut flags = Vec::with_capacity(gain_n);
            for band in 0..gain_n {
                let set = positions
                    .iter()
                    .any(|&position| position / 256 == band as i64);
                write_bits(&mut sink, i64::from(set), 1)?;
                flags.push(set);
            }
            write_bits(&mut sink, window_length - 1, 3)?;
            write_bits(&mut sink, 3, 3)?;
            for part in 0..(4 * gain_n) {
                if !flags[part >> 2] {
                    continue;
                }
                let part_base = part as i64;
                let matching: Vec<&(i64, i64, Vec<i32>)> = tones
                    .iter()
                    .filter(|tone| tone.0 / 64 == part_base)
                    .collect();
                write_bits(&mut sink, matching.len() as i64, 3)?;
                for entry in &matching {
                    let position = entry.0;
                    let scale = entry.1;
                    let values = &entry.2;
                    write_bits(&mut sink, scale, 6)?;
                    write_bits(&mut sink, position % 64, 6)?;
                    let take = (window_length as usize).min(values.len());
                    encode_symbols(&mut sink, 3, mode as usize, &values[..take], &huff)?;
                }
            }
        }
    }

    let bands = stage12.active_bands();
    if !(1..=32).contains(&bands) {
        return Err(format!("invalid active band count {bands}"));
    }
    let all_tiers = stage12.tiers();
    let all_scales = stage12.scale_factors();
    let tiers = &all_tiers[..bands as usize];
    let scales = &all_scales[..bands as usize];
    let (bits, symbols) = write_spectrum_tail(
        &mut sink,
        stage12,
        tiers,
        scales,
        &huff,
        "Sound Unit overflow: {} bits",
    )?;
    Ok((
        sink.finish(),
        bits,
        UnitMeta {
            gain_groups: gain_n,
            tones: num_tone as usize,
            tone_components: None,
            mode: if num_tone == 2 {
                word(root, 0x108)?
            } else {
                mode
            },
            symbols,
        },
    ))
}

/// Encode the original `+0x16A10` two-lane tonal bypass result.
///
/// `full_work` is the post-bypass 0xC80-byte work area from the independent
/// R23 x86-matched `+0x16A10` implementation, including its 0x540 node pool
/// and separate 0x218-stride tonal lanes. The scalar allocator result keeps
/// only the first 0x180 bytes and cannot serialize those lanes itself.
pub fn write_bypass_unit(
    channel: &ChannelGainDecisions,
    stage12: &AllocatorResult,
    full_work: &[u32],
) -> Result<(Vec<u8>, usize, UnitMeta)> {
    if full_work.len() * 4 != 0xc80 {
        return Err("bypass full work must be 0xC80 bytes".to_string());
    }
    let huff = huff_table();
    let mode = word(full_work, 0x108)?;
    let tone_groups = word(full_work, 0x10c)?;
    let gain_n = word(&stage12.work, 0x104)?;
    if (mode != 0 && mode != 1) || !(0..=2).contains(&tone_groups) || !(1..=4).contains(&gain_n) {
        return Err(format!(
            "unsupported bypass mode mode={mode} tone_groups={tone_groups} gain_n={gain_n}"
        ));
    }
    let gain_n = gain_n as usize;

    let mut sink = BitSink::new();
    write_gain_envelope(&mut sink, channel, gain_n)?;
    write_bits(&mut sink, tone_groups, 5)?;
    let mut tone_count = 0usize;
    if tone_groups != 0 {
        write_bits(&mut sink, mode, 2)?;
        for group in 0..tone_groups {
            let base = 0x110 + 0x218 * group;
            let mut flags = Vec::with_capacity(gain_n);
            for index in 0..(gain_n as i64) {
                let set = word(full_work, base + 4 * index)? != 0;
                write_bits(&mut sink, i64::from(set), 1)?;
                flags.push(set);
            }
            let window_len = word(full_work, base + 0x14)? + 1;
            let qsel = word(full_work, base + 0x10)?;
            require_window(window_len)?;
            if !(2..=7).contains(&qsel) {
                return Err(format!(
                    "invalid bypass tonal lane group={group} window={window_len} qsel={qsel}"
                ));
            }
            write_bits(&mut sink, window_len - 1, 3)?;
            write_bits(&mut sink, qsel, 3)?;
            let width = CLC_LEN[qsel as usize];
            if width < 1 {
                return Err(format!("invalid codebook width for selector {qsel}"));
            }
            let width = width as u32;
            for part in 0..(4 * gain_n) {
                if !flags[part >> 2] {
                    continue;
                }
                let block = base + (part as i64) * 32;
                let count = word(full_work, block + 0x18)?;
                write_bits(&mut sink, count, 3)?;
                for item in 0..count {
                    let pointer = word(full_work, block + 0x1c + 4 * item)?;
                    let offset = pointer - WORK_BASE;
                    if offset < 0x540 || offset >= 0xc80 || (offset - 0x540) % 24 != 0 {
                        return Err("invalid recovered bypass tonal pointer".to_string());
                    }
                    let node = node_words(full_work, offset, 6)?;
                    let position = i64::from(node[4]);
                    let scale = i64::from(node[5]);
                    if position < (part as i64) * 64 || position >= ((part + 1) as i64) * 64 {
                        return Err("wrong bypass tonal lane".to_string());
                    }
                    write_bits(&mut sink, scale, 6)?;
                    write_bits(&mut sink, position % 64, 6)?;
                    let values = sign_extend(&node[..window_len as usize], width);
                    encode_symbols(&mut sink, qsel as usize, mode as usize, &values, &huff)?;
                    tone_count += 1;
                }
            }
        }
    }

    let bands = stage12.active_bands();
    if !(1..=32).contains(&bands) {
        return Err("invalid bypass spectrum bands".to_string());
    }
    let all_tiers = stage12.tiers();
    let all_scales = stage12.scale_factors();
    let tiers = &all_tiers[..bands as usize];
    let scales = &all_scales[..bands as usize];
    let (bits, symbols) = write_spectrum_tail(
        &mut sink,
        stage12,
        tiers,
        scales,
        &huff,
        "bypass Sound Unit exceeds 1536 bits: {}",
    )?;
    Ok((
        sink.finish(),
        bits,
        UnitMeta {
            gain_groups: gain_n,
            tones: tone_groups as usize,
            tone_components: Some(tone_count),
            mode,
            symbols,
        },
    ))
}
