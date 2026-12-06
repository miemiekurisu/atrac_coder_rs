//! ATRAC3plus inverse quantisation and noise-shaping compensation.
//!
//! Literal port of `native_inverse.py` (native 296390 / 2729c0 / 295c90 /
//! 295fe0).  Every stored value goes through the reference `f32()` boundary
//! while intermediates stay binary64, exactly like the Python reference.

use crate::atrac3plus::bits::CoreResult;
use crate::atrac3plus::common::{domain, f32r};
use crate::atrac3plus::parser::SideInfo;
use crate::atrac3plus::spectrum::{unit_offsets, CtInfo, Spectrum};
use crate::atrac3plus::tables;

/// `constants()`: the eight-element reference table tuple.
///
/// Index order matters and mirrors Python `t[0] .. t[7]`:
/// `dq_wl`, `dq_sf`, `noise_levels`, `noise_table`, `noise_map`,
/// `noise_start`, `noise_end`, unit offsets.
#[derive(Clone, Copy, Debug)]
pub struct Constants {
    pub dq_wl: &'static [f32; 8],
    pub dq_sf: &'static [f32; 64],
    pub noise_levels: &'static [f32; 16],
    pub noise_table: &'static [f32],
    pub noise_map: &'static [u8],
    pub noise_start: &'static [u8],
    pub noise_end: &'static [u8],
    pub offsets: [usize; 33],
}

/// `constants()`.
pub fn constants() -> Constants {
    Constants {
        dq_wl: &tables::DQ_WL,
        dq_sf: &tables::DQ_SF,
        noise_levels: &tables::NOISE_LEVELS,
        noise_table: &tables::NOISE_TABLE,
        noise_map: tables::blob(tables::NOISE_MAP_BIN),
        noise_start: tables::blob(tables::NOISE_START_BIN),
        noise_end: tables::blob(tables::NOISE_END_BIN),
        offsets: unit_offsets(),
    }
}

/// Per-(channel, subband) gain exponents; `None` reproduces a dict miss.
pub type GainExponents = [[Option<i32>; 16]; 2];

/// Empty `g = {}` equivalent for `reconstruct_float`.
pub fn no_gain_exponents() -> GainExponents {
    [[None; 16]; 2]
}

/// 296390: single binary32 factor store, then one store per result.
pub fn inverse_unit(
    t: &Constants,
    values: &[i64],
    wordlength: u8,
    scalefactor: u8,
) -> CoreResult<Vec<f32>> {
    if !(1..=7).contains(&wordlength)
        || scalefactor >= 64
        || !matches!(values.len(), 16 | 32 | 64 | 128)
    {
        return Err(domain("unverified geometry"));
    }
    if values.iter().any(|value| !(-32768..=32767).contains(value)) {
        return Err(domain("invalid int16"));
    }
    let factor = f32r(
        f64::from(t.dq_wl[usize::from(wordlength)]) * f64::from(t.dq_sf[usize::from(scalefactor)]),
    );
    Ok(values
        .iter()
        .map(|value| f32r(*value as f64 * f64::from(factor)))
        .collect())
}

/// 272a02..272b1f: native mono-copy condition plus inverse quantisation.
pub fn initial_spectrum(
    t: &Constants,
    side: &SideInfo,
    ct: &CtInfo,
    sp: &Spectrum,
) -> CoreResult<([[f32; 2048]; 2], [[u8; 32]; 2])> {
    let off = t.offsets;
    let used = side.used;
    let mut ww = side.wordlength;
    let mut q = [sp.spectra[0].clone(), sp.spectra[1].clone()];
    let sf = side.scalefactor;
    let mut f = [[0.0f32; 2048]; 2];
    for j in 0..used {
        if ww[1][j] == 0 && ww[0][j] > 0 && ct.indices[1][j] == 0 {
            ww[1][j] = ww[0][j];
            let (start, end) = (off[j], off[j + 1]);
            for slot in start..end {
                q[1][slot] = q[0][slot];
            }
        }
    }
    for c in 0..2 {
        for j in 0..used {
            if ww[c][j] != 0 {
                let (start, end) = (off[j], off[j + 1]);
                let values = inverse_unit(t, &q[c][start..end], ww[c][j], sf[c][j])?;
                f[c][start..end].copy_from_slice(&values);
            }
        }
    }
    Ok((f, ww))
}

/// 295c90: 16-bit scalefactor sum with the low two bits cleared.
pub fn noise_seed(sf: &[[u8; 32]; 2], used: usize) -> usize {
    let mut total: i64 = 0;
    for row in sf {
        for value in row.iter().take(used) {
            total += i64::from(*value);
        }
    }
    (total & 0x3fc) as usize
}

/// 295fe0: power compensation for one subband.
#[allow(clippy::too_many_arguments)]
pub fn compensate_subband(
    t: &Constants,
    values: &[f32],
    wl: &[u8; 32],
    sf: &[u8; 32],
    level_index: usize,
    seed: usize,
    band: usize,
    gain_exponent: Option<i32>,
) -> CoreResult<Vec<f32>> {
    if values.len() != 128 || band >= 16 || level_index >= 16 || seed > 1020 || seed & 3 != 0 {
        return Err(domain("invalid compensation input"));
    }
    let mut out = values.to_vec();
    let level = t.noise_levels[level_index];
    if level == 0.0 {
        return Ok(out);
    }
    let gain = match gain_exponent {
        Some(value) if (0..13).contains(&value) => value,
        _ => {
            return Err(domain(
                "nonzero compensation requires verified current/previous gain exponent",
            ))
        }
    };
    let level = f32r(f64::from(level) / (1i64 << gain) as f64);
    let seq = &t.noise_table[seed..seed + 128];
    let start = t.noise_start[band] as usize;
    let end = t.noise_end[band + 1] as usize;
    for j in start..end {
        let k = usize::from(wl[j]);
        if k == 0 {
            continue;
        }
        if k >= t.dq_wl.len() || sf[j] >= 64 {
            return Err(domain("compensation table index outside native domain"));
        }
        let factor = f32r(
            f64::from(t.dq_sf[usize::from(sf[j])]) * f64::from(t.dq_wl[k]) * f64::from(level)
                / (1i64 << k) as f64,
        );
        let (unit_start, unit_end) = (t.offsets[j], t.offsets[j + 1]);
        for p in unit_start..unit_end {
            let index = p as i64 - (band * 128) as i64;
            if !(0..128).contains(&index) {
                return Err(domain("compensation index outside subband"));
            }
            let index = index as usize;
            out[index] =
                f32r(f64::from(out[index]) + f64::from(factor) * f64::from(seq[p - unit_start]));
        }
    }
    Ok(out)
}

/// 272a02..272c95: float spectrum including stereo processing and mute.
pub fn reconstruct_float(
    t: &Constants,
    side: &SideInfo,
    ct: &CtInfo,
    sp: &Spectrum,
    gain_exponents: &GainExponents,
) -> CoreResult<[[f32; 2048]; 2]> {
    let (mut f, ww) = initial_spectrum(t, side, ct, sp)?;
    let sf = side.scalefactor;
    let seed = noise_seed(&sf, side.used);
    let mapping = t.noise_map;
    for c in 0..2 {
        for b in 0..sp.subbands {
            let src = if sp.flags[0].2[b] != 0 { 1 - c } else { c };
            let slot = usize::from(mapping[b]);
            if slot >= 5 {
                return Err(domain("noise map index outside extra field domain"));
            }
            let lev = sp.extras[src][slot];
            if !(0..16).contains(&lev) {
                return Err(domain("invalid noise level index"));
            }
            let lev = lev as usize;
            if t.noise_levels[lev] == 0.0 {
                continue;
            }
            let (start, end) = (b * 128, (b + 1) * 128);
            let compensated = compensate_subband(
                t,
                &f[c][start..end],
                &ww[c],
                &sf[c],
                lev,
                (seed + b * 128) & 1020,
                b,
                gain_exponents[c][b],
            )?;
            f[c][start..end].copy_from_slice(&compensated);
        }
    }
    for b in 0..sp.subbands {
        let (start, end) = (b * 128, (b + 1) * 128);
        if sp.flags[0].2[b] != 0 {
            for offset in 0..128 {
                let hold = f[0][start + offset];
                f[0][start + offset] = f[1][start + offset];
                f[1][start + offset] = hold;
            }
        }
        if sp.flags[1].2[b] != 0 {
            for value in &mut f[1][start..end] {
                *value = -*value;
            }
        }
    }
    // 272c64..272c95: clear the 0x800 float words after stereo reconstruction.
    if side.flag {
        return Ok([[0.0f32; 2048]; 2]);
    }
    Ok(f)
}
