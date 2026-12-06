//! Port of the reference +0x14DB0 band initializer, +0x148C0 constructor,
//! +0x17880 cross-frame mode state and +0x153A0 four-lane pre-encoder.
//!
//! Reference: r36_mode/src/ref_init_band_mode_r36.py,
//! r41_stage04/src/ref_constructor_stage04_r41.py,
//! r36_mode/src/ref_crossframe_mode_r36.py,
//! lp4/mode_rounding_r3.py,
//! r37_preencode/src/ref_preencode_153a0_r37.py,
//! audio/ref_dsp/ref_mode_control_r36.py.
//!
//! LP2 and LP4 share this module verbatim. The single recovered divergence is
//! the +0x178f6/+0x17908 feedback accumulate, selected by [`Profile`].

use crate::f80::F80;
use std::cmp::Ordering;

pub type Result<T> = std::result::Result<T, String>;

pub const ROOT_BYTES: usize = 0x6780;
pub const ROOT_CHANNEL_BASE: usize = 0xC80;
pub const ROOT_CHANNEL_STRIDE: usize = 0x2D70;
pub const WORK_SIZE: usize = 0x5000;

/// Which frozen reference engine drives the shared core.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Profile {
    /// CURRENT_v1.0.6_R158 ref_lp2_cli (extended new/old feedback).
    Lp2,
    /// LP4 reference tree ref_lp4_cli (float32-rounded feedback).
    Lp4,
}

impl Profile {
    /// +0x179d5/+0x179e1 accumulate the float32-rounded spectral sums.
    pub fn rounded_mode_feedback(self) -> bool {
        matches!(self, Profile::Lp4)
    }
}

pub fn signed32(v: i64) -> i32 {
    (v as u64 & 0xffff_ffff) as u32 as i32
}

pub fn idiv32_trunc(a: i64, b: i64) -> Result<i64> {
    if b == 0 {
        return Err(String::from("division by zero"));
    }
    let q = a.unsigned_abs() / b.unsigned_abs();
    Ok(if (a < 0) != (b < 0) {
        -(q as i64)
    } else {
        q as i64
    })
}

#[inline]
fn r32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[inline]
fn i32_at(buf: &[u8], off: usize) -> i32 {
    r32(buf, off) as i32
}

#[inline]
fn w32(buf: &mut [u8], off: usize, value: u32) {
    buf[off..off + 4].copy_from_slice(&value.to_le_bytes());
}

#[inline]
fn ld32(buf: &[u8], off: usize) -> F80 {
    F80::from_f32_bits(r32(buf, off))
}

#[inline]
fn wf32(buf: &mut [u8], off: usize, v: F80) {
    w32(buf, off, v.to_f32_bits());
}

#[inline]
fn lt(a: F80, b: F80) -> bool {
    matches!(a.cmp_ld(b), Some(Ordering::Less))
}

#[inline]
fn gt(a: F80, b: F80) -> bool {
    matches!(a.cmp_ld(b), Some(Ordering::Greater))
}

#[inline]
fn le(a: F80, b: F80) -> bool {
    matches!(a.cmp_ld(b), Some(Ordering::Less | Ordering::Equal))
}

#[inline]
fn ge(a: F80, b: F80) -> bool {
    matches!(a.cmp_ld(b), Some(Ordering::Greater | Ordering::Equal))
}

#[inline]
/// Python `a != b`: unlike the ordered comparisons this is True when either
/// side is a NaN, because the unordered result is not `Equal`.
fn ne(a: F80, b: F80) -> bool {
    !matches!(a.cmp_ld(b), Some(Ordering::Equal))
}

#[inline]
fn ld_bits(v: u32) -> F80 {
    F80::from_f32_bits(v)
}

/// Round-trip a longdouble through the IEEE single store, as the original
/// `f32bits`/`f32frombits` pair does around every x87 spill slot.
#[inline]
fn round_f32(v: F80) -> F80 {
    F80::from_f32_bits(v.to_f32_bits())
}

// ---------------------------------------------------------------------------
// +0x14DB0 integer mode/band setup
// ---------------------------------------------------------------------------

/// Original 33-entry shared band table at 0x17EEA70.
pub const BAND_TABLE_14DB0: [i64; 33] = [
    0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256, 288, 320,
    352, 384, 416, 448, 480, 512, 576, 640, 704, 768, 896, 1024,
];

#[derive(Copy, Clone, Debug)]
pub struct BandInitResult {
    pub returned: i64,
    pub band: i32,
    pub root_mode: i64,
}

pub fn apply_band_initializer(
    sample_rate: i64,
    cutoff_hz: i64,
    extra_flag: u32,
    work: &mut [u8],
    unit_base: usize,
) -> Result<BandInitResult> {
    if sample_rate <= 0 {
        return Err(String::from("sample_rate must be positive"));
    }
    if unit_base + 0x2d68 > work.len() {
        return Err(String::from("unit too small"));
    }
    if work.len() < 0xb68 {
        return Err(String::from("root too small"));
    }
    let scaled = signed32(i64::from(signed32(cutoff_hz)) << 11);
    let q = idiv32_trunc(i64::from(scaled), i64::from(signed32(sample_rate)))?;
    let mut idx = 0usize;
    while idx < 31 && BAND_TABLE_14DB0[idx + 1] < q {
        idx += 1;
    }
    let band = (idx + 1) as i32;
    let root_mode = if extra_flag == 0 {
        -1
    } else {
        let mut tmp = signed32(q + 255);
        if tmp < 0 {
            tmp = signed32(i64::from(tmp) + 255);
        }
        (i64::from(tmp) >> 8).max(1)
    };
    let mut cutoff_bin = i64::from(signed32(BAND_TABLE_14DB0[band as usize] * sample_rate));
    if cutoff_bin < 0 {
        cutoff_bin = i64::from(signed32(cutoff_bin + 1023));
    }
    let mut ret = cutoff_bin >> 10;
    if ret < 0 {
        ret = i64::from(signed32(ret + 1));
    }
    ret >>= 1;
    w32(work, unit_base + 0x2d5c, band as u32);
    w32(work, 0xb64, root_mode as u32);
    Ok(BandInitResult {
        returned: ret,
        band,
        root_mode,
    })
}

// ---------------------------------------------------------------------------
// +0x148C0 constructor / +0x14B10 dispatch / +0x14DB0 setup loop
// ---------------------------------------------------------------------------

pub const SSE_DISPATCH: [u32; 8] = [
    0x017E_2D50,
    0x017E_3480,
    0x017E_3F80,
    0x017E_3620,
    0x017E_4BC0,
    0x017E_1FB0,
    0x017E_1FE0,
    0x017E_42A0,
];

pub const SCALAR_DISPATCH: [u32; 8] = [
    0x017E_3100,
    0x017E_3550,
    0x017E_4110,
    0x017E_3D20,
    0x017E_A800,
    0x017E_28B0,
    0x017E_28E0,
    0x017E_4550,
];

#[derive(Copy, Clone, Debug)]
pub struct Stage04Channel {
    pub index: usize,
    pub unit_base: usize,
    pub payload_bytes: u32,
    pub cutoff_hz: i64,
    pub available_bits: i32,
    pub band_count: i32,
    pub input_mode_descriptor: u32,
    pub returned_cutoff_hz: i64,
}

#[derive(Clone, Debug)]
pub struct Stage04Setup {
    pub channels: usize,
    pub mode_argument: i64,
    pub sample_rate: i64,
    pub root_b64: i64,
    pub root_b60: i64,
    pub channel_results: Vec<Stage04Channel>,
}

#[allow(clippy::too_many_arguments)]
pub fn initialize_full_mode_work(
    channels: usize,
    stereo_mode: i64,
    sample_rate: i64,
    payload_bytes: &[u32],
    cutoff_hz: &[i64],
    work: &mut [u8],
    scalar_dispatch: bool,
) -> Result<Stage04Setup> {
    if channels != 1 && channels != 2 {
        return Err(String::from("only native-verified 1/2 channel profiles"));
    }
    if sample_rate <= 0 || sample_rate > 0x7fff_ffff {
        return Err(String::from("invalid sample rate"));
    }
    if stereo_mode < 0 || stereo_mode > 0x7fff_ffff {
        return Err(String::from("invalid mode selector"));
    }
    if payload_bytes.len() < channels || cutoff_hz.len() < channels {
        return Err(String::from("insufficient per-channel arguments"));
    }
    for b in &payload_bytes[..channels] {
        if *b < 1 || *b > 0x0fff_ffff {
            return Err(String::from("invalid payload size"));
        }
    }
    for c in &cutoff_hz[..channels] {
        if *c < 0 || *c > 0x7fff_ffff {
            return Err(String::from("invalid cutoff"));
        }
    }
    if channels == 2 && stereo_mode == 0 && payload_bytes[0] != payload_bytes[1] {
        return Err(String::from(
            "original constructor returns null for unequal stereo payload and mode=0",
        ));
    }
    if work.len() < ROOT_BYTES {
        return Err(String::from("root work buffer smaller than 0x6780"));
    }
    work[..ROOT_BYTES].fill(0);
    w32(work, 0xb5c, channels as u32);
    let dispatch: &[u32; 8] = if scalar_dispatch {
        &SCALAR_DISPATCH
    } else {
        &SSE_DISPATCH
    };
    for (idx, addr) in dispatch.iter().enumerate() {
        w32(work, 0x6760 + idx * 4, *addr);
    }
    let mut units = Vec::with_capacity(channels);
    let mut previous_budget: u32 = 0;
    let mut total_bytes: u64 = 0;
    for ch in 0..channels {
        let base = ROOT_CHANNEL_BASE + ROOT_CHANNEL_STRIDE * ch;
        let mode_flag = stereo_mode != 0 && channels == 2 && ch == 1;
        let descriptor = if mode_flag { previous_budget } else { 0 };
        let current_budget =
            signed32(i64::from(payload_bytes[ch]) * 8 - (0x13 + 8 * i64::from(mode_flag as u32)));
        w32(work, base + 0x2d60, current_budget as u32);
        w32(work, base + 0x2d64, descriptor);
        let init = apply_band_initializer(sample_rate, cutoff_hz[ch], descriptor, work, base)?;
        previous_budget = current_budget as u32;
        total_bytes += u64::from(payload_bytes[ch]);
        units.push(Stage04Channel {
            index: ch,
            unit_base: base,
            payload_bytes: payload_bytes[ch],
            cutoff_hz: cutoff_hz[ch],
            available_bits: current_budget,
            band_count: init.band,
            input_mode_descriptor: descriptor,
            returned_cutoff_hz: init.returned,
        });
    }
    w32(
        work,
        0xb60,
        signed32(idiv32_trunc(total_bytes as i64, channels as i64)?) as u32,
    );
    if stereo_mode != 0 {
        w32(work, 0xb8c, 0xf);
        for ch in 0..4 {
            w32(work, 0xb78 + 4 * ch, (-3i32) as u32);
            w32(work, 0xb90 + 4 * ch, 0x3f80_0000);
            w32(work, 0xba0 + 4 * ch, 0x3f80_0000);
        }
    }
    Ok(Stage04Setup {
        channels,
        mode_argument: stereo_mode,
        sample_rate,
        root_b64: i64::from(i32_at(work, 0xb64)),
        root_b60: i64::from(i32_at(work, 0xb60)),
        channel_results: units,
    })
}

// ---------------------------------------------------------------------------
// +0x17880 cross-frame magnitude / mode helper
// ---------------------------------------------------------------------------

const M_INITIAL: u32 = 0x3dcc_cccd;
const M_BASE: u32 = 0x3dcc_cccd;
const M_SUM_SEED: u32 = 0x0000_0000;
const M_TH_DEFAULT: u32 = 0x419d_94ec;
const M_TH_MODE_ZERO: u32 = 0x42c0_0000;
const M_TH_ACTIVE: u32 = 0x4510_0000;
const M_LARGE_LIMIT: u32 = 0x548b_771f;
const M_FEEDBACK: u32 = 0x4180_0000;
const M_RATIO_SCALE: u32 = 0x4160_0000;
const M_RATIO_MAGIC: u32 = 0x4b40_0000;

/// Original +0x17A59/+0x17A5D: the reserved selectors 0 and 8 are skipped.
pub fn normalize_selector_17880(selector: u32) -> u32 {
    if selector == 0 || selector == 8 {
        selector + 1
    } else {
        selector
    }
}

pub fn apply_17880(work: &mut [u8], rounded_feedback: bool) -> Result<()> {
    if work.len() < WORK_SIZE {
        return Err(String::from("work buffer must be >= 0x5000"));
    }
    let n = i32_at(work, 0xb64);
    let zero = ld_bits(M_SUM_SEED);
    let mut a = ld_bits(M_INITIAL);
    let mut b = ld_bits(M_BASE);
    let tdef = ld_bits(M_TH_DEFAULT);
    let t0 = ld_bits(M_TH_MODE_ZERO);
    let tact = ld_bits(M_TH_ACTIVE);
    let large = ld_bits(M_LARGE_LIMIT);
    let feedback = ld_bits(M_FEEDBACK);
    let rscale = ld_bits(M_RATIO_SCALE);
    let magic = ld_bits(M_RATIO_MAGIC);
    for lane in 0..4usize {
        let mut new = zero;
        let mut old = zero;
        for j in 0..256usize {
            new = new + ld32(work, 0xc80 + lane * 4 + j * 16).abs();
            old = old + ld32(work, 0x39f0 + lane * 4 + j * 16).abs();
        }
        let new_f = new.to_f32_bits();
        let old_f = old.to_f32_bits();
        let p = 0xbf0 + lane * 16;
        let last = r32(work, p);
        let prev = r32(work, p - 0x40);
        let last2 = r32(work, p + 4);
        let prev2 = r32(work, p - 0x3c);
        w32(work, p + 0x40, last);
        w32(work, p, prev);
        w32(work, p - 0x40, new_f);
        w32(work, p + 0x44, last2);
        w32(work, p + 4, prev2);
        w32(work, p - 0x3c, old_f);
        let mode = i32_at(work, 0xb78 + lane * 4);
        let (threshold, factor) = if (lane as i32) >= n {
            (tdef, tdef)
        } else {
            (
                if mode == 0 { t0 } else { tact },
                ld_bits(if mode == 1 { 0x42c0_0000 } else { 0x4510_0000 }),
            )
        };
        let result: i32 = if lt(threshold * new, old) {
            0
        } else if lt(factor * old, new) {
            1
        } else if lt(new + old, large) {
            -3
        } else {
            3
        };
        w32(work, 0xb68 + lane * 4, mode.unsigned_abs());
        w32(work, 0xb78 + lane * 4, result as u32);
        if (lane as i32) >= n && (result == -3 || result == 3) {
            let (add_b, add_a) = if rounded_feedback {
                (ld_bits(new_f), ld_bits(old_f))
            } else {
                (new, old)
            };
            b = b * feedback + add_b;
            a = a * feedback + add_a;
        }
    }
    let a_f = a.to_f32_bits();
    let sum_ab = round_f32(a + b);
    let previous = r32(work, 0xb8c);
    w32(work, 0xb88, previous);
    let (ratio_num, offset) = if gt(b, a) { (ld_bits(a_f), 8) } else { (b, 0) };
    let ratio = ratio_num / sum_ab;
    let packed = (ratio * rscale + magic).to_f32_bits();
    let selector = normalize_selector_17880((packed & 7) + offset);
    w32(work, 0xb8c, selector);
    Ok(())
}

// ---------------------------------------------------------------------------
// +0x153A0 four-lane interleaved pre-encoder
// ---------------------------------------------------------------------------

const MODE_TABLE: [u32; 14] = [
    0x0000_0000,
    0x4000_0000,
    0x4000_0000,
    0x3f80_0000,
    0x3f80_0000,
    0x0000_0000,
    0x3fb5_04f3,
    0x3fc6_610e,
    0x3fd5_dba6,
    0x3fe3_5d3e,
    0x3fee_ba1f,
    0x3ff7_a96b,
    0x3ffd_b236,
    0x4000_0000,
];

const SWEEP_TABLE: [u32; 24] = [
    0x3fb5_04f3,
    0x3fc6_610e,
    0x3fd5_dba6,
    0x3fe3_5d3e,
    0x3fee_ba1f,
    0x3ff7_a96b,
    0x3ffd_b236,
    0x4000_0000,
    0x0000_0000,
    0x3e92_4925,
    0x3f12_4925,
    0x3f5b_6db7,
    0x3f92_4925,
    0x3fb6_db6e,
    0x3fdb_6db7,
    0x4000_0000,
    0x4035_04f3,
    0x4034_17e9,
    0x4031_495d,
    0x402c_81d0,
    0x4025_958d,
    0x401c_3bb4,
    0x400f_fb5b,
    0x4000_0000,
];

const K_EIGHT: u32 = 0x3e00_0000;
const K_MIX: u32 = 0x3f00_0000;
const K_ONE: u32 = 0x3f80_0000;
const K_RATIO: u32 = 0x3fd7_1328;
const K_LARGE: u32 = 0x4380_0000;
/// +0x17F1DAC: original binary64 0.05.
const K_CLAMP: u64 = 0x3fa9_9999_9999_999a;
/// +0x17F1DC4: original binary64 3.94.
const K_THRESH: u64 = 0x400f_851e_b851_eb85;
const K_FIVE_THIRDS: u32 = 0x3fd5_5555;

fn native_mode_table(index: i32) -> Result<(F80, F80)> {
    if index < 0 || (index as usize) + 1 >= MODE_TABLE.len() {
        return Err(String::from("mode index outside original lookup table"));
    }
    let i = index as usize;
    Ok((ld_bits(MODE_TABLE[i]), ld_bits(MODE_TABLE[i + 1])))
}

fn sweep(index: u32) -> Result<F80> {
    match SWEEP_TABLE.get(index as usize) {
        Some(bits) => Ok(ld_bits(*bits)),
        None => Err(String::from(
            "native +153A0 scale index outside recovered table",
        )),
    }
}

fn do_passive(work: &mut [u8], lane: usize, mode: i32) -> Result<()> {
    let mut prev = r32(work, 0xb88);
    let mut now = r32(work, 0xb8c);
    match mode.unsigned_abs() {
        0 => {
            prev = (prev ^ 8) + 8;
            now = (now ^ 8) + 8;
        }
        1 => {
            prev += 8;
            now += 8;
        }
        3 => {
            prev &= 7;
            now &= 7;
        }
        _ => {}
    }
    let curr = sweep(now)?;
    let delta = sweep(prev)? - curr;
    let delta = delta * ld_bits(K_EIGHT);
    let newbase = 0xc80 + lane * 4;
    let oldbase = 0x39f0 + lane * 4;
    for j in 0..8usize {
        let srcnew = ld32(work, newbase + j * 16);
        let srcold = ld32(work, oldbase + j * 16);
        let t = F80::from_i32(j as i32 - 8);
        let base = curr - t * delta;
        let val = (srcold + srcnew) / base;
        wf32(work, newbase + j * 16, val);
    }
    let scale = ld_bits(K_ONE) / curr;
    for j in 8..256usize {
        let srcnew = ld32(work, newbase + j * 16);
        let srcold = ld32(work, oldbase + j * 16);
        wf32(work, newbase + j * 16, (srcold + srcnew) * scale);
    }
    Ok(())
}

fn do_active(work: &mut [u8], lane: usize, mode: i32, prev_mode: i32) -> Result<()> {
    let m = mode.unsigned_abs();
    let (cur0, cur1) = native_mode_table(m as i32)?;
    let (prev0, prev1) = native_mode_table(prev_mode)?;
    let a = ld32(work, 0xbb0 + lane * 16);
    let b = ld32(work, 0xbb4 + lane * 16);
    let thresh = F80::from_f64_bits(K_THRESH);
    let large = ld_bits(K_LARGE);
    let ratio = ld_bits(K_RATIO);
    let five_thirds = ld_bits(K_FIVE_THIRDS);
    let mut weight = ld_bits(K_ONE);
    if m == 3 {
        if gt(b, a * thresh) && gt(a * large, b) {
            weight = ((b - a) * ratio) / (b + a);
        } else if gt(a, b * thresh) && gt(b * large, a) {
            weight = ((a - b) * ratio) / (b + a);
        } else {
            let nonzero = ne(a, F80::zero(false)) && ne(b, F80::zero(false));
            if nonzero && (le(b * large, a) || le(a * large, b)) {
                weight = five_thirds;
            }
        }
    }
    let prev_weight = ld32(work, 0xb90 + lane * 4);
    let clamp = F80::from_f64_bits(K_CLAMP);
    weight = round_f32(weight);
    if ge(weight - prev_weight, clamp) {
        weight = round_f32(prev_weight + clamp);
    }
    if ge(prev_weight - weight, clamp) {
        weight = round_f32(prev_weight - clamp);
    }
    wf32(work, 0xba0 + lane * 4, weight);
    wf32(work, 0xb90 + lane * 4, weight);
    let new1 = cur1 * weight;
    let old1 = prev1 * prev_weight;
    let d0 = (prev0 - cur0) * ld_bits(K_EIGHT);
    let d1 = (old1 - new1) * ld_bits(K_EIGHT);
    let newbase = 0xc80 + lane * 4;
    let oldbase = 0x39f0 + lane * 4;
    for j in 0..8usize {
        let offn = newbase + j * 16;
        let offo = oldbase + j * 16;
        let sample_new = ld32(work, offn);
        let sample_old = ld32(work, offo);
        let mixed = (sample_old + sample_new) * ld_bits(K_MIX);
        let t = F80::from_i32(j as i32 - 8);
        let numerator = sample_new - (cur0 - d0 * t) * mixed;
        let denom = new1 - t * d1;
        wf32(work, offo, numerator / denom);
        wf32(work, offn, mixed);
    }
    let scale = ld_bits(K_ONE) / new1;
    for j in 8..256usize {
        let offn = newbase + j * 16;
        let offo = oldbase + j * 16;
        let sample_new = ld32(work, offn);
        let sample_old = ld32(work, offo);
        let mixed = (sample_old + sample_new) * ld_bits(K_MIX);
        wf32(work, offo, (sample_new - mixed * cur0) * scale);
        wf32(work, offn, mixed);
    }
    Ok(())
}

pub fn apply_153a0(work: &mut [u8], lane: usize) -> Result<()> {
    if work.len() < WORK_SIZE {
        return Err(String::from("work must have >=0x5000 bytes"));
    }
    if lane >= 4 {
        return Err(String::from("lane must be 0..3"));
    }
    let mode = i32_at(work, 0xb78 + lane * 4);
    let gate = i32_at(work, 0xb64);
    if (lane as i32) >= gate {
        do_passive(work, lane, mode)
    } else {
        let prev_mode = i32_at(work, 0xb68 + lane * 4);
        do_active(work, lane, mode, prev_mode)
    }
}

/// Consecutive native +0x17880 then +0x153A0(lanes 0..3) pass.
/// Returns false when the original +0xB64 gate skips the whole path.
pub fn advance_mode_and_preencode(work: &mut [u8], profile: Profile) -> Result<bool> {
    if work.len() < WORK_SIZE {
        return Err(String::from("root work too small"));
    }
    if i32_at(work, 0xb64) < 0 {
        return Ok(false);
    }
    apply_17880(work, profile.rounded_mode_feedback())?;
    for lane in 0..4usize {
        apply_153a0(work, lane)?;
    }
    Ok(true)
}
