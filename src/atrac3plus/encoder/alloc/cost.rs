//! Port of `native_cost.py`.
//!
//! Native 0x2a9c10 spectral code-book cost model.  The reference walks a
//! quantized unit in `lanes * group` sample blocks, adds one group-presence bit
//! per block for grouped books, sums the per-lane sign bits for books that code
//! the sign separately, composes each lane group into a symbol index and adds
//! the code-word width.  The four candidate books for a
//! (`family`, `wordlength`) pair come from the native address formula, which is
//! reproduced verbatim in [`estimate`].
//!
//! `estimate_channel` owns the 320 cell per-channel cost cache documented by
//! [`Cache`].  The mapping the reference reads from `cost_mapping.bin` is baked
//! as `COST_MAPPING_BIN` and the 56 books as `encoder_book`; nothing here reads
//! a file.

use crate::atrac3plus::encoder::error::{index_owned, key_owned, value, zero_owned, EncoderResult};
use crate::atrac3plus::encoder::tables::{blob, encoder_book, COST_MAPPING_BIN};
use crate::atrac3plus::encoder::writer::bits::s16;
use crate::atrac3plus::spectrum::{Descriptor, SPECTRAL_TABLE_BASE};

use super::quantizer::quantize_unit;
use super::{clipped, int_assign, int_at, unit_span, Cache, COST_ROW_BASE};

/// Candidate books per (`family`, `wordlength`) pair, `range(4)` in `estimate`.
pub const COST_CANDIDATES: usize = 4;
/// Smallest accepted code-word width.
const MIN_CODEWORD: i64 = 1;
/// Largest accepted code-word width.
const MAX_CODEWORD: i64 = 12;
/// Bytes in one `cost_mapping.bin` entry.
const MAPPING_BYTES: usize = 4;
/// Stride between consecutive spectral code-book records.
const BOOK_STRIDE: i64 = 24;
/// Wordlength families the reference accepts.
const FAMILIES: i64 = 2;
/// Wordlengths per family in the mapping stride, `7 * family + wordlength`.
const WORDLENGTHS: i64 = 7;
/// Wordlengths counted per family inside the address term, `8 * family`.
const FAMILY_STRIDE: i64 = 8;
/// Low cell of a cache candidate row, `cache[64 + 8 * unit + candidate]`.
const CACHE_ROW_STRIDE: usize = 8;
/// Mask that keeps one cache cell in its 16-bit field.
const SHORT_MASK: i64 = 65_535;
/// Mask that isolates a code-word width field.
const WIDTH_MASK: i64 = 255;

/// `candidate_cost`: bits one book needs for an already quantized unit.
///
/// `descriptor` and `codewords` are the two halves of one encoder book, spread
/// the same way the reference spreads `books[addr]`.  The reference raises
/// `ValueError` for a unit length that is not a whole number of blocks, a
/// magnitude beyond the book mask, a value outside the book signed range, and a
/// codeword whose width field escapes 1..=12; all four shapes are preserved.
pub fn candidate_cost(
    values: &[i64],
    descriptor: &Descriptor,
    codewords: &[i64],
) -> EncoderResult<i64> {
    // size=desc.lanes*desc.group
    let size = descriptor.lanes * descriptor.group;
    // if len(values)%size:raise ValueError('unsupported group geometry')
    if size == 0 {
        return Err(zero_owned("division by zero".to_string()));
    }
    if values.len() % size != 0 {
        return Err(value("unsupported group geometry"));
    }
    let edge = signed_edge(descriptor.bits);
    let mut total: i64 = 0;
    for block in values.chunks(size) {
        // if desc.group!=1:total+=1; if not any(group):continue
        if descriptor.group != 1 {
            total += 1;
            if block.iter().all(|value| *value == 0) {
                continue;
            }
        }
        for lane in block.chunks(descriptor.lanes) {
            let mut symbol: i64 = 0;
            for coefficient in lane {
                let magnitude = if descriptor.separate_sign != 0 {
                    // mag=abs(x);total+=bool(x)
                    let magnitude = coefficient.abs();
                    total += i64::from(*coefficient != 0);
                    // if mag>desc.mask:raise ValueError('unsupported magnitude')
                    if magnitude > descriptor.mask {
                        return Err(value("unsupported magnitude"));
                    }
                    magnitude
                } else {
                    // if not -(1<<(desc.bits-1))<=x<(1<<(desc.bits-1)):
                    //     raise ValueError('unsupported signed value')
                    if !(-edge..edge).contains(coefficient) {
                        return Err(value("unsupported signed value"));
                    }
                    // mag=x&desc.mask
                    coefficient & descriptor.mask
                };
                // symbol=(symbol<<desc.bits)|mag
                symbol = (symbol << descriptor.bits) | magnitude;
            }
            // width=(book[symbol]>>16)&255
            let entry = usize::try_from(symbol)
                .ok()
                .and_then(|slot| codewords.get(slot))
                .copied()
                .ok_or_else(|| index_owned(format!("codeword index {symbol} out of range")))?;
            let width = (entry >> 16) & WIDTH_MASK;
            // if not 1<=width<=12:raise ValueError('unsupported codeword')
            if !(MIN_CODEWORD..=MAX_CODEWORD).contains(&width) {
                return Err(value("unsupported codeword"));
            }
            total += width;
        }
    }
    Ok(total)
}

/// `1 << (bits - 1)`, the exclusive edge of a `bits`-wide signed field.
///
/// Every baked book has at least one value bit, so folding the shift into
/// `checked_shl` reproduces the reference over the observed domain without
/// introducing a shift overflow.
fn signed_edge(bits: u32) -> i64 {
    1i64.checked_shl(bits).unwrap_or(i64::MAX).max(2) / 2
}

/// One `estimate` result: the quantized unit, its four book addresses and costs.
#[derive(Clone, Debug, PartialEq)]
pub struct CostEstimate {
    /// `quantize_unit` output for the unit.
    pub quantized: Vec<i64>,
    /// Native RVA of each candidate book, in candidate order.
    pub addresses: [u32; COST_CANDIDATES],
    /// `candidate_cost` for each candidate, still in native field form.
    pub costs: [i64; COST_CANDIDATES],
}

/// `estimate`: quantize a unit and cost it against its four candidate books.
///
/// The address formula is the reference expression
/// `0x2a9c10+24*(7*(mapping[4*(7*family+wordlength)+j]+8*family)+wordlength)`.
/// As in the reference every address is derived before any book is looked up,
/// so a book absent from the spectral table reports `KeyError(addr)` for the
/// first candidate regardless of the mappings that follow.
pub fn estimate(
    values: &[f64],
    wordlength: i64,
    threshold: i64,
    multiplier: f64,
    family: i64,
) -> EncoderResult<CostEstimate> {
    // if family not in (0,1):raise ValueError('unsupported family')
    if !(0..FAMILIES).contains(&family) {
        return Err(value("unsupported family"));
    }
    let quantized = quantize_unit(values, wordlength, threshold, multiplier)?;
    let mapping = blob(COST_MAPPING_BIN);
    // addresses=tuple(0x2a9c10+24*(7*(mapping[4*(7*family+wordlength)+j]+8*family)
    //                  +wordlength) for j in range(4))
    let family_slot = usize::try_from(WORDLENGTHS * family + wordlength)
        .map_err(|_| index_owned("mapping family slot out of range".to_string()))?;
    let mut addresses = [0u32; COST_CANDIDATES];
    for (candidate, address) in addresses.iter_mut().enumerate() {
        let slot = MAPPING_BYTES * family_slot + candidate;
        let mapped = i64::from(
            *mapping
                .get(slot)
                .ok_or_else(|| index_owned("index out of range".to_string()))?,
        );
        let value = SPECTRAL_TABLE_BASE as i64
            + BOOK_STRIDE * (WORDLENGTHS * (mapped + FAMILY_STRIDE * family) + wordlength);
        if value < 0 {
            return Err(key_owned(value));
        }
        *address = value as u32;
    }
    // costs=tuple(candidate_cost(q,*books[a]) for a in addresses)
    let mut costs = [0i64; COST_CANDIDATES];
    for (candidate, &address) in addresses.iter().enumerate() {
        let book = encoder_book(address).ok_or_else(|| key_owned(i64::from(address)))?;
        costs[candidate] = candidate_cost(&quantized, &book.descriptor, book.codewords)?;
    }
    Ok(CostEstimate {
        quantized,
        addresses,
        costs,
    })
}

/// `select`: the cheapest candidate; ties keep the first.
///
/// The reference compares `s16(cost)` values with `min(range(4), key=...)`, so
/// the comparison happens on the signed short image of each cost.
pub fn select(costs: &[i64; COST_CANDIDATES]) -> usize {
    let mut best = 0usize;
    let mut target = s16(costs[0]);
    for (index, cost) in costs.iter().enumerate().skip(1) {
        let signed = s16(*cost);
        if signed < target {
            target = signed;
            best = index;
        }
    }
    best
}

/// `cache[off:off + 4] = costs`: one quant unit's four candidate costs.
///
/// The reference uses a slice store, whose Python semantics clamp and even
/// extend past the end of the list.  A store that left the 320 cell cache needs
/// a quant unit index of 32 or more, which the loop never reaches: `wordlengths`,
/// `flags` and the 33 cell `geometry` table all subscript before it, so the
/// reference raises `IndexError` first.  Reporting the same error here keeps the
/// port total without claiming a native behaviour the reference does not have.
fn assign_row(
    cache: &mut Cache,
    start: usize,
    costs: &[i64; COST_CANDIDATES],
) -> EncoderResult<()> {
    let end = start
        .checked_add(costs.len())
        .filter(|end| *end <= cache.len())
        .ok_or_else(|| index_owned(format!("cost row offset {start} out of range")))?;
    cache[start..end].copy_from_slice(costs);
    Ok(())
}

/// `estimate_channel`: refresh one channel's cache rows and total the frame.
///
/// `units` quant units are scanned.  A unit with a non-positive wordlength has
/// its cache index pair cleared and contributes nothing, a unit whose `flags`
/// entry is set is re-estimated, and a cleared flag reuses the cached choice.
/// The total is the signed short image of the summed unsigned shorts, exactly
/// the reference `s16(total)`.
///
/// `geometry` is the native 33 entry quant unit offset array, not the band
/// geometry of `super::dsp::geometry`: unit `i` spans
/// `geometry[i]..geometry[i + 1]`, read with Python slice clamping.
///
/// `units` is deliberately not range checked: the reference has no guard in
/// this function, and a count past the end of `wordlengths`, `flags` or the
/// 33 entry `geometry` table leaves it through the subscript itself.  The
/// golden transcript row with 33 quant units and 8 long wordlength rows is
/// such a call, and it fails here at `wordlengths[8]` -- the first subscript
/// of the loop body -- exactly as the frozen code does.
pub fn estimate_channel(
    spectrum: &[f64],
    flags: &[i64],
    wordlengths: &[i64],
    thresholds: &[i64],
    multipliers: &[f64],
    family: i64,
    units: usize,
    cache: &Cache,
    geometry: &[usize],
) -> EncoderResult<(i64, Cache, Vec<(usize, [i64; COST_CANDIDATES])>)> {
    let mut cache = cache.clone();
    let mut total: i64 = 0;
    let mut changes = Vec::new();
    for unit in 0..units {
        // w=wordlengths[i];idx=2*i;off=64+8*i
        let wordlength = int_at(wordlengths, unit, "wordlength")?;
        let index = 2 * unit;
        let row = COST_ROW_BASE + CACHE_ROW_STRIDE * unit;
        // if w<=0:c[idx:idx+2]=[0,0];continue
        if wordlength <= 0 {
            int_assign(&mut cache, index as i64, 0, "cached index")?;
            int_assign(&mut cache, index as i64 + 1, 0, "cached index")?;
            continue;
        }
        // if flags[i]:... else:chosen=c[idx]
        let chosen = if int_at(flags, unit, "flag")? != 0 {
            let span = unit_span(geometry, unit)?;
            let estimate = estimate(
                clipped(spectrum, &span),
                wordlength,
                int_at(thresholds, unit, "threshold")?,
                *clipped(multipliers, &(unit, unit + 1))
                    .first()
                    .ok_or_else(|| index_owned(format!("multiplier {unit} out of range")))?,
                family,
            )?;
            let pick = select(&estimate.costs);
            assign_row(&mut cache, row, &estimate.costs)?;
            cache[index] = pick as i64;
            cache[index + 1] = 0;
            changes.push((unit, estimate.costs));
            pick as i64
        } else {
            int_at(&cache, index, "cached index")?
        };
        // total+=c[off+chosen]&65535
        let slot = usize::try_from(chosen)
            .map_err(|_| index_owned(format!("cached candidate index {chosen} out of range")))?;
        total += int_at(&cache, row + slot, "cached cost")? & SHORT_MASK;
    }
    Ok((s16(total), cache, changes))
}
