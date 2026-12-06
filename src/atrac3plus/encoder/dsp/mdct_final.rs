//! Port of native_mdct_final.py: the SIMD MDCT final stage only, native
//! 2a1586..2a161b.
//!
//! The frozen module is self-contained: it takes the 128-float butterfly work
//! array and rewrites it into the transformed row.  It reads no `.bin` file, so
//! the only constant is the twiddle built from its bit pattern at
//! native_mdct_final.py:6.
//!
//! Python semantics reproduced exactly:
//!
//! * `SCALE=struct.unpack('<f',struct.pack('<I',0x3f3504f3))[0]`
//!   (native_mdct_final.py:6) is a *binary32* constant, so it is rebuilt with
//!   `f32::from_bits` rather than from a decimal literal;
//! * the guard at native_mdct_final.py:8 is `len(work)!=128 or odd not in
//!   (0,1)`, i.e. `odd` outside `{0, 1}` raises and nothing else is checked;
//! * the fold at native_mdct_final.py:10-12 reads `out[i]` and `out[127-i]`
//!   before either is stored, and each index in `64..128` is written at most
//!   once, so the loop is safe to run in place exactly as written;
//! * the upper half keeps `f32((work[i]-work[64+i])*SCALE)` untouched on the
//!   even pass -- only `out[i]` receives the sum there.

use crate::atrac3plus::common::f32r;
use crate::atrac3plus::encoder::error::{value, EncoderResult};

/// `SCALE`, native_mdct_final.py:6.
pub const SCALE: f32 = f32::from_bits(0x3f35_04f3);
/// Words in the butterfly work array: `len(work)!=128` at
/// native_mdct_final.py:8.
pub const WORK_WORDS: usize = 128;
/// Halves of the work array, the `range(64)` of both loops.
pub const HALF: usize = 64;

/// `native_inverse.f32`: the binary32 rounding of a binary64 value.
///
/// CPython `float` is binary64, so a rounded value keeps flowing through later
/// arithmetic as a binary64 that is exactly representable in binary32.  Holding
/// the working row in `f32` slots is therefore lossless, and `round32(..) as f32`
/// is the same value Python would have carried on.
#[inline(always)]
fn round32(value: f64) -> f64 {
    f64::from(f32r(value))
}

/// `mdct_final`: native_mdct_final.py:7.
pub fn mdct_final(work: &[f32], odd: i64) -> EncoderResult<[f32; WORK_WORDS]> {
    // if len(work)!=128 or odd not in (0,1):raise ValueError(...)
    if work.len() != WORK_WORDS || !(odd == 0 || odd == 1) {
        return Err(value("MDCT final geometry"));
    }
    let scale = f64::from(SCALE);
    // out=[f32(work[i]+work[64+i]) for i in range(64)]
    //     +[f32(f32(work[i]-work[64+i])*SCALE) for i in range(64)]
    let mut out = [0f32; WORK_WORDS];
    for i in 0..HALF {
        let a = f64::from(work[i]);
        let b = f64::from(work[HALF + i]);
        out[i] = round32(a + b) as f32;
        out[HALF + i] = round32(round32(a - b) * scale) as f32;
    }
    // for i in range(64): x,y=out[i],out[127-i];z=f32(x+y)
    //     if odd:out[i]=y;out[127-i]=z  else:out[i]=z
    for i in 0..HALF {
        let tail = WORK_WORDS - 1 - i;
        let x = f64::from(out[i]);
        let y = f64::from(out[tail]);
        let z = round32(x + y) as f32;
        if odd == 1 {
            out[i] = out[tail];
            out[tail] = z;
        } else {
            out[i] = z;
        }
    }
    Ok(out)
}
