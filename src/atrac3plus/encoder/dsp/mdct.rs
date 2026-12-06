//! Port of native_mdct.py: the R18 SIMD MDCT, native 2a0f0f..2a1586, with
//! every stage kept in exact binary32.
//!
//! The frozen module loads `mdct_tables.bin` once at import
//! (native_mdct.py:6-11).  This port does not read any file: the same bytes are
//! the baked `MDCT_TABLES_BIN` arena slot of [`super::super::tables`], and the
//! five accessors below are exactly the frozen `struct.unpack_from` calls.
//!
//! Python semantics reproduced exactly:
//!
//! * the guard at native_mdct.py:13 is `len(samples)!=256 or window not in
//!   (0,1)`, so `window` must be literally 0 or 1;
//! * `g,j=divmod(i,4); b=g*16+j` (native_mdct.py:16) interleaves the four
//!   window taps of one 16-sample window group, which is why the tap offsets
//!   are `b`, `b+4`, `b+8`, `b+12` and not `4*i..`;
//! * `y[2*IDX[i]]=u;y[2*IDX[i]+1]=v` (native_mdct.py:23) scatters into an
//!   all-zero `y`, and `IDX` is a permutation of `0..63`, so every slot is
//!   written exactly once and the initialisation is unobservable;
//! * `small_butterfly` consumes overlapping 16-sample *views* of the input
//!   (`a=work[g*16:(g+1)*16]`) while writing four words per `j` to a fresh
//!   output list, so input and output never alias;
//! * `middle_butterfly` copies both halves *before* writing (`left=`/`right=`
//!   at native_mdct.py:36-37), so the in-place butterflies below must read from
//!   a scratch copy too;
//! * the span ladder `(4,8,16,32)` issues 16+8+4+2 = 30 butterflies, so only
//!   `MID[0..30]` is ever read even though the table holds 32 words.

use std::sync::OnceLock;

use super::constants::float_at;
use super::mdct_final::mdct_final;
use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::error::{value, EncoderResult};
use crate::atrac3plus::encoder::tables;

/// Input window length: `len(samples)!=256` at native_mdct.py:13.
pub const SAMPLES: usize = 256;
/// Transform length, and the width of the butterfly work array.
pub const SPECTRUM: usize = 128;
/// Delay line handed to the next band: `hist=[0.]*64` at native_mdct.py:15.
pub const HISTORY: usize = 64;
/// Butterflies in the `span=4` pass of native_mdct.py:34-35.
const SPANS: [usize; 4] = [4, 8, 16, 32];

/// `TW` at 0x200, `IDX` at 0x300, `WIN[0]` at 0x400, `WIN[1]` at 0x800,
/// `FIRST` at 0x100 and `MID` at 0x180 of native_mdct.py:7-11.
struct MdctTables {
    /// `TW=struct.unpack_from('<64f',TABLE,0x200)`.
    tw: [f32; 64],
    /// `IDX=struct.unpack_from('<64I',TABLE,0x300)`.
    idx: [u32; 64],
    /// `WIN=tuple(struct.unpack_from('<256f',TABLE,off) for off in (0x400,0x800))`.
    win: [[f32; 256]; 2],
    /// `FIRST=struct.unpack_from('<32f',TABLE,0x100)`.
    first: [f32; 32],
    /// `MID=struct.unpack_from('<32f',TABLE,0x180)`.
    mid: [f32; 32],
}

/// Decode the frozen table layout once per process.
fn mdct_tables() -> &'static MdctTables {
    static CACHE: OnceLock<MdctTables> = OnceLock::new();
    CACHE.get_or_init(|| {
        let raw = tables::blob(tables::MDCT_TABLES_BIN);
        let mut tables = MdctTables {
            tw: [0f32; 64],
            idx: [0; 64],
            win: [[0f32; 256]; 2],
            first: [0f32; 32],
            mid: [0f32; 32],
        };
        for i in 0..64 {
            tables.tw[i] = float_at(raw, 0x200 + 4 * i);
            let slot = 0x300 + 4 * i;
            tables.idx[i] = match raw.get(slot..slot + 4) {
                Some(word) => u32::from_le_bytes([word[0], word[1], word[2], word[3]]),
                None => 0,
            };
        }
        for (row, offset) in [0x400usize, 0x800].into_iter().enumerate() {
            for i in 0..256 {
                tables.win[row][i] = float_at(raw, offset + 4 * i);
            }
        }
        for i in 0..32 {
            tables.first[i] = float_at(raw, 0x100 + 4 * i);
            tables.mid[i] = float_at(raw, 0x180 + 4 * i);
        }
        tables
    })
}

/// `TW`: native_mdct.py:7, the sixty-four twiddle factors at 0x200.
pub fn twiddle() -> &'static [f32; 64] {
    &mdct_tables().tw
}

/// `IDX`: native_mdct.py:8, the sixty-four scatter indices at 0x300.
pub fn indices() -> &'static [u32; 64] {
    &mdct_tables().idx
}

/// `WIN`: native_mdct.py:9, the two 256 word windows at 0x400 and 0x800.
pub fn windows() -> &'static [[f32; 256]; 2] {
    &mdct_tables().win
}

/// `FIRST`: native_mdct.py:10, the thirty-two first-stage weights at 0x100.
pub fn first_stage() -> &'static [f32; 32] {
    &mdct_tables().first
}

/// `MID`: native_mdct.py:11, the thirty-two middle-stage weights at 0x180.
pub fn middle_stage() -> &'static [f32; 32] {
    &mdct_tables().mid
}

/// `native_inverse.f32`: the binary32 rounding of a binary64 value.
///
/// CPython `float` is binary64, so a rounded value keeps flowing through later
/// arithmetic as a binary64 that is exactly representable in binary32.  Holding
/// the rows in `f32` slots is therefore lossless, and `round32(..) as f32`
/// reproduces the value Python would have carried on.
#[inline(always)]
fn round32(value: f64) -> f64 {
    f64::from(f32r(value))
}

/// `prewindow`: native_mdct.py:12.
///
/// `scale` is binary64 because the caller passes the `2.**level` factor of
/// [`super::encoder_gain::prepare_gain`] unrounded, exactly as Python does.
pub fn prewindow(
    samples: &[f32],
    window: i64,
    scale: f64,
) -> EncoderResult<([f32; SPECTRUM], [f32; HISTORY])> {
    if samples.len() != SAMPLES || !(window == 0 || window == 1) {
        return Err(value("MDCT geometry"));
    }
    let tables = mdct_tables();
    let w = &tables.win[window as usize];
    // y=[0.]*128; hist=[0.]*64
    let mut y = [0f32; SPECTRUM];
    let mut hist = [0f32; HISTORY];
    for i in 0..HISTORY {
        // g,j=divmod(i,4); b=g*16+j
        let b = (i / 4) * 16 + (i % 4);
        let head = f64::from(samples[191 - i]);
        let tail = f64::from(samples[64 + i]);
        let a = round32(-round32(head * f64::from(w[b])) - round32(tail * f64::from(w[b + 8])));
        hist[i] =
            round32(round32(tail * f64::from(w[b + 12])) - round32(head * f64::from(w[b + 4])))
                as f32;
        let z = round32(f64::from(samples[i]) * scale);
        let v = round32(round32(a - z) * f64::from(tables.tw[i]));
        let u = round32(f64::from(v) + round32(a + z));
        // y[2*IDX[i]]=u;y[2*IDX[i]+1]=v
        let slot = 2 * tables.idx[i] as usize;
        y[slot] = u as f32;
        y[slot + 1] = v as f32;
    }
    Ok((y, hist))
}

/// `small_butterfly`: native_mdct.py:24.
pub fn small_butterfly(work: &[f32; SPECTRUM]) -> [f32; SPECTRUM] {
    let tables = mdct_tables();
    let mut y = [0f32; SPECTRUM];
    let mut out = 0usize;
    for group in 0..8 {
        // a=work[g*16:(g+1)*16]
        let a = &work[group * 16..(group + 1) * 16];
        for j in 0..4 {
            let p = f64::from(a[4 * j]);
            let q = f64::from(a[4 * j + 1]);
            let r = f64::from(a[4 * j + 2]);
            let s = f64::from(a[4 * j + 3]);
            let c = f64::from(tables.first[group * 4 + j]);
            let d = round32(round32(p - r) * c);
            let e = round32(round32(q - s) * c);
            // y.extend((f32(f32(p+r)+e), f32(f32(q+s)+d), d, e))
            y[out] = round32(round32(p + r) + e) as f32;
            y[out + 1] = round32(round32(q + s) + d) as f32;
            y[out + 2] = d as f32;
            y[out + 3] = e as f32;
            out += 4;
        }
    }
    y
}

/// `middle_butterfly`: native_mdct.py:32.
pub fn middle_butterfly(work: &[f32; SPECTRUM]) -> [f32; SPECTRUM] {
    let tables = mdct_tables();
    let mut a = *work;
    let mut n = 0usize;
    for span in SPANS {
        let mut start = 0usize;
        while start < SPECTRUM {
            let w = f64::from(tables.mid[n]);
            n += 1;
            // left/right snapshot the two halves, so the reads below cannot see
            // the stores that follow.
            let mut difference = [0f64; 32];
            let mut total = [0f64; 32];
            for k in 0..span {
                let x = f64::from(a[start + k]);
                let y = f64::from(a[start + span + k]);
                difference[k] = round32(round32(x - y) * w);
                total[k] = round32(x + y);
            }
            // a[start:start+span]=[f32(x+y) for x,y in zip(s,reversed(d))]
            for k in 0..span {
                a[start + k] = round32(total[k] + difference[span - 1 - k]) as f32;
                a[start + span + k] = difference[k] as f32;
            }
            start += 2 * span;
        }
    }
    a
}

/// `mdct`: native_mdct.py:44.
pub fn mdct(
    samples: &[f32],
    window: i64,
    scale: f64,
    odd: i64,
) -> EncoderResult<([f32; SPECTRUM], [f32; HISTORY])> {
    let (work, hist) = prewindow(samples, window, scale)?;
    let spectrum = mdct_final(&middle_butterfly(&small_butterfly(&work)), odd)?;
    Ok((spectrum, hist))
}
