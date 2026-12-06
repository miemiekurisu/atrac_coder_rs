#!/usr/bin/env python3
"""Dev-time generator: frozen reference constants -> Rust const arrays.

Reads the frozen Python reference trees READ-ONLY and emits
``atrac3/src/tables.rs``.  Nothing at runtime opens a .bin/.asm/.py file.
"""
from __future__ import annotations

import ast
import re
import struct
import sys
from pathlib import Path

import refs

ROOT = refs.ROOT
ENGINE = refs.lp2_engine()
R34 = ENGINE / 'r34_recovery' / 'src'
DSP = refs.one(ENGINE / 'audio', '*_dsp')
SYN = ENGINE / 'audio' / 'atrac3_independent' / 'syntax_reference.py'
ASM = refs.one(ENGINE / 'r34_recovery' / 'reference', '*_17e00_original.asm')
X87 = R34 / 'x87_runtime_r34.py'
ENVLP = refs.one(R34, '*_gain_envelope_r34.py')
POBS = refs.one(R34, '*_parent_observed_r34.py')
PWS = refs.one(R34, '*_parent_workspace_r34.py')
INITB = refs.one(ENGINE / 'r36_mode' / 'src', '*_init_band_mode_r36.py')
PRE15 = refs.one(ENGINE / 'r37_preencode' / 'src', '*_preencode_153a0_r37.py')
XFRAME = refs.one(ENGINE / 'r36_mode' / 'src', '*_crossframe_mode_r36.py')
CTOR = refs.one(ENGINE / 'r41_stage04' / 'src', '*_constructor_stage04_r41.py')
QUANT = refs.one(refs.lp2_allocator_round5(), '*_simd_quantizer.py')
OUT = (Path(sys.argv[1]) if len(sys.argv) > 1
     else ROOT / 'atrac3' / 'src' / 'tables.rs')

ASM_LINE = re.compile(
    r'^\s*([0-9a-f]+):\s+(?:[0-9a-f]{2}\s+)+\s*([a-z][a-z0-9]*)\s*(.*?)\s*$')
HEX = re.compile(r'0x[0-9a-fA-F]+')


def tree(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding='utf-8'))


def assign_node(path: Path, name: str) -> ast.expr:
    for node in tree(path).body:
        if isinstance(node, ast.Assign):
            for tgt in node.targets:
                if isinstance(tgt, ast.Name) and tgt.id == name:
                    return node.value
    raise KeyError('%s in %s' % (name, path.name))


def literal(path: Path, name: str):
    return ast.literal_eval(assign_node(path, name))


def first_sequence(path: Path, name: str):
    """First Tuple/List literal nested anywhere in an assignment value."""
    value = assign_node(path, name)
    for node in ast.walk(value):
        if isinstance(node, (ast.Tuple, ast.List)):
            return ast.literal_eval(node)
    raise KeyError('%s: no literal sequence' % name)


def hex_const(path: Path, name: str) -> int:
    """First integer literal written in the source of an assignment."""
    source = path.read_text(encoding='utf-8')
    segment = ast.get_source_segment(source, assign_node(path, name))
    found = HEX.findall(segment or '')
    if not found:
        raise KeyError('%s: no hex literal (%r)' % (name, segment))
    return int(found[0], 16)


def bits_of(value: float) -> int:
    return struct.unpack('<I', struct.pack('<f', value))[0]


def read_f32(path: Path, count: int):
    raw = path.read_bytes()
    assert len(raw) == count * 4, (path, len(raw))
    return list(struct.unpack('<%df' % count, raw))


def parse_asm(path: Path):
    items = []
    for line in path.read_text(encoding='utf-8', errors='replace').splitlines():
        m = ASM_LINE.match(line)
        if m and 0x017E7E00 <= int(m[1], 16) <= 0x017E8173:
            items.append((int(m[1], 16), m[2], m[3]))
    assert len(items) == 288, len(items)
    assert items[0][0] == 0x017E7E00 and items[-1][0] == 0x017E8173
    return items


def parse_x87_constants(path: Path):
    """The {virtual address: u32} table preloaded into emulator memory."""
    source = path.read_text(encoding='utf-8')
    start = source.index('CONSTANTS')
    body = source[start:start + 600]
    pairs = re.findall(r'(0x[0-9a-fA-F]+)\s*:\s*(0x[0-9a-fA-F]+)', body)
    items = [(int(a, 16), int(v, 16)) for a, v in pairs]
    assert items and items == sorted(items), items
    return items


def parse_dict_constants(path: Path, name: str = 'CONSTANTS'):
    """Ordered [(KEY, value)] pairs from a ``NAME = {'key': 0xvalue, ...}`` dict."""
    source = path.read_text(encoding='utf-8')
    start = source.index(name + ' ')
    body = source[start:source.index('\n}', start)]
    pairs = re.findall(r"'([a-z_]+)'\s*:\s*(0x[0-9a-fA-F]+)", body)
    assert pairs, name
    return [(key.upper(), int(value, 16)) for key, value in pairs]


def rust_str(text: str) -> str:
    assert all(32 <= ord(c) < 127 for c in text), repr(text)
    return '"' + text.replace('\\', '\\\\').replace('"', '\\"') + '"'


class Out:
    def __init__(self) -> None:
        self.lines: list[str] = []

    def doc(self, text: str) -> None:
        for line in text.splitlines():
            self.lines.append('/// ' + line if line else '///')

    def blank(self) -> None:
        self.lines.append('')

    def add(self, text: str) -> None:
        self.lines.append(text)


def emit_u32(out: Out, doc: str, name: str, values, per_row: int = 8) -> None:
    out.doc(doc)
    out.add('pub static %s: [u32; %d] = [' % (name, len(values)))
    for i in range(0, len(values), per_row):
        out.add('    ' + ', '.join('0x%08X' % v for v in values[i:i + per_row]) + ',')
    out.add('];')
    out.blank()


def emit_i32(out: Out, doc: str, name: str, values, per_row: int = 8) -> None:
    out.doc(doc)
    out.add('pub static %s: [i32; %d] = [' % (name, len(values)))
    for i in range(0, len(values), per_row):
        out.add('    ' + ', '.join('%d' % v for v in values[i:i + per_row]) + ',')
    out.add('];')
    out.blank()



BAND_WIDTH_FN = """\
/// ATRAC3 puts 32 bands over 1024 spectral lines: 8 of 8 lines, then 8 of 16,
/// 10 of 32, 4 of 64 and 2 of 128.
const fn band_width(band: usize) -> i32 {
    if band < 8 {
        8
    } else if band < 16 {
        16
    } else if band < 26 {
        32
    } else if band < 30 {
        64
    } else {
        128
    }
}

/// Prefix-sums the band widths so the 33 spectral boundaries are derived by
/// computation instead of transcribed from the reference.
const fn build_band_edges() -> [i32; 33] {
    let mut edges = [0i32; 33];
    let mut band = 0usize;
    while band < 32 {
        edges[band + 1] = edges[band] + band_width(band);
        band += 1;
    }
    edges
}"""

GAIN_BITS_FN = """\
/// Gain levels are the powers of two 2^(level-4); the biased-exponent form is
/// bit-exact for f32, so the 16 entries are computed rather than transcribed.
const fn build_gain_bits() -> [u32; 16] {
    let mut gain = [0u32; 16];
    let mut level = 0usize;
    while level < 16 {
        gain[level] = (123 + level as u32) << 23;
        level += 1;
    }
    gain
}"""

TESTS_MODULE = """\

#[cfg(test)]
mod tests {
    use super::{BAND_EDGES, BAND_TABLE, GAIN_BITS};

    #[test]
    fn band_edges_match_reference_anchors() {
        assert_eq!(BAND_EDGES.len(), 33);
        assert_eq!(BAND_EDGES[0], 0);
        assert_eq!(BAND_EDGES[8], 64);
        assert_eq!(BAND_EDGES[16], 192);
        assert_eq!(BAND_EDGES[26], 512);
        assert_eq!(BAND_EDGES[30], 768);
        assert_eq!(BAND_EDGES[32], 1024);
        assert_eq!(BAND_EDGES, BAND_TABLE);
        for pair in BAND_EDGES.windows(2) {
            assert!(pair[1] > pair[0], "band edges must increase: {pair:?}");
        }
    }

    #[test]
    fn gain_bits_are_exact_doubling_powers() {
        assert_eq!(GAIN_BITS[0], 0x3D80_0000);
        assert_eq!(GAIN_BITS[15], 0x4500_0000);
        for level in 1..16 {
            let previous = f32::from_bits(GAIN_BITS[level - 1]);
            let current = f32::from_bits(GAIN_BITS[level]);
            assert_eq!(current, previous * 2.0, "level {level}");
        }
    }
}"""


def closed_band_edges():
    widths = [8] * 8 + [16] * 8 + [32] * 10 + [64] * 4 + [128] * 2
    edges = [0]
    for width in widths:
        edges.append(edges[-1] + width)
    return edges


def closed_gain_bits():
    return [(123 + level) << 23 for level in range(16)]


def emit_raw(out, text):
    for line in text.splitlines():
        out.add(line)


def main() -> None:
    out = Out()
    out.add('//! Transcoded constants of the frozen Python reference.  The reference reads')
    out.add("//! these values out of `.bin` dumps of the original image at import time; here")
    out.add('//! they are plain arrays so that no `.bin`/`.asm`/`.py` file is ever read at')
    out.add('//! runtime.  Anything with an exact closed form is computed by a `const fn`')
    out.add('//! instead of transcribed (see `build_band_edges`, `build_gain_bits`).')
    out.add('//! Regenerate the transcribed tables with tools/gen_lp_tables.py, not by hand.')
    out.blank()

    # ---- QMF analysis / synthesis prototypes ---------------------------
    qmf_a = read_f32(DSP / 'reference_constants' / 'qmf_simd48.bin', 48)
    qmf_b = read_f32(DSP / 'reference_constants' / 'qmf_simd96.bin', 96)
    emit_u32(out, 'Quad mirror filter analysis prototypes as float32 bit\n'
                  'patterns (SSE lane-major, 12 x 4).',
             'QMF_A_BITS', [bits_of(v) for v in qmf_a], 4)
    emit_u32(out, 'Quad mirror filter synthesis prototypes as float32 bit\n'
                  'patterns (SSE lane-major, 24 x 4).',
             'QMF_B_BITS', [bits_of(v) for v in qmf_b], 4)

    # ---- MDCT constant image ------------------------------------------
    raw = (DSP / 'mdct_constants.bin').read_bytes()
    assert len(raw) % 4 == 0
    image = list(struct.unpack('<%dI' % (len(raw) // 4), raw))
    out.doc('Virtual address the reference MDCT constant image was dumped from.')
    out.add('pub const MDCT_BASE: u32 = 0x018A_BF48;')
    out.blank()
    emit_u32(out, 'Whole MDCT constant image (permutation, twiddles, gains).',
             'MDCT_IMAGE', image, 8)

    # ---- recovered gain callback instruction stream --------------------
    instr = parse_asm(ASM)
    out.doc('Recovered gain-control callback instructions at +0x17E7E00.')
    out.add('pub static ASM_PC: [u32; %d] = [' % len(instr))
    for i in range(0, len(instr), 8):
        out.add('    ' + ', '.join('0x%08X' % pc for pc, _, _ in instr[i:i + 8]) + ',')
    out.add('];')
    out.blank()
    out.add('pub static ASM_OP: [&str; %d] = [' % len(instr))
    for i in range(0, len(instr), 4):
        out.add('    ' + ', '.join(rust_str(op) for _, op, _ in instr[i:i + 4]) + ',')
    out.add('];')
    out.blank()
    out.add('pub static ASM_ARGS: [&str; %d] = [' % len(instr))
    for i in range(0, len(instr), 2):
        out.add('    ' + ', '.join(rust_str(args) for _, _, args in instr[i:i + 2]) + ',')
    out.add('];')
    out.blank()

    addrs, vals = zip(*parse_x87_constants(X87))
    emit_u32(out, 'Virtual addresses preloaded into emulator memory.',
             'X87_CONST_ADDR', list(addrs), 5)
    emit_u32(out, 'Values stored at X87_CONST_ADDR.', 'X87_CONST_VALUE', list(vals), 5)

    # ---- syntax tables -------------------------------------------------
    edges = list(literal(SYN, 'BAND_EDGES'))
    assert edges == closed_band_edges(), 'band edge closed form drifted from the reference'
    emit_raw(out, BAND_WIDTH_FN)
    out.blank()
    out.doc('Sound-unit band edges in spectral lines (33 boundaries).')
    out.add('pub static BAND_EDGES: [i32; 33] = build_band_edges();')
    out.blank()
    emit_i32(out, 'Conditional length coding widths per spectral selector.',
             'CLC_LEN', list(literal(SYN, 'CLC_LEN')))
    emit_i32(out, 'Tier 1 conditional length coding symbols.',
             'MANTISSA_CLC', list(literal(SYN, 'MANTISSA_CLC')))
    pairs = list(literal(SYN, 'MANTISSA_VLC'))
    out.doc('Tier 1 variable length coding symbol pairs.')
    out.add('pub static MANTISSA_VLC: [(i32, i32); %d] = [' % len(pairs))
    out.add('    ' + ', '.join('(%d, %d)' % p for p in pairs) + ',')
    out.add('];')
    out.blank()

    huff = list(literal(SYN, 'HUFF_PAIRS'))
    width = max(len(tier) for tier in huff)
    out.doc('Huffman code books for selectors 1..7 as (symbol + 31, code length)\n'
            'pairs in canonical order.  Unused padding slots have length 0.')
    out.add('pub static HUFF_PAIRS: [[(i32, u32); %d]; %d] = [' % (width, len(huff)))
    for tier in huff:
        cells = ['(%d, %d)' % p for p in tier]
        cells += ['(0, 0)'] * (width - len(tier))
        out.add('    [' + ', '.join(cells) + '],')
    out.add('];')
    out.blank()

    # ---- quantizer scale table ----------------------------------------
    emit_u32(out, 'Raw scale-factor table (index by tier/level).',
             'RAW_SCALE', list(first_sequence(QUANT, 'RAW_SCALE')), 6)

    # ---- gain control --------------------------------------------------
    gain = list(literal(ENVLP, 'GAIN_BITS'))
    assert gain == closed_gain_bits(), 'gain bit closed form drifted from the reference'
    emit_raw(out, GAIN_BITS_FN)
    out.blank()
    out.doc('Gain levels as float32 bit patterns, index 0..15.')
    out.add('pub static GAIN_BITS: [u32; 16] = build_gain_bits();')
    out.blank()
    emit_u32(out, 'Inter-stage ramp increments as float32 bit patterns.',
             'RAMP_BITS', list(literal(ENVLP, 'RAMP_BITS')), 8)
    out.doc('Minimum reported peak magnitude as float32 bits.')
    out.add('pub const MIN_PEAK_BITS: u32 = 0x%08X;' % hex_const(POBS, 'MIN_PEAK_BITS'))
    out.blank()
    out.doc('Gain onset threshold as float32 bits.')
    out.add('pub const GAIN_ONSET_THRESHOLD_BITS: u32 = 0x%08X;'
            % hex_const(PWS, 'GAIN_ONSET_THRESHOLD'))
    out.blank()

    # ---- band initialiser ---------------------------------------------
    assert list(literal(INITB, 'TABLE')) == closed_band_edges(), \
        'band table closed form drifted from the reference'
    out.doc('Bitrate band table used by the band initialiser (same band geometry).')
    out.add('pub static BAND_TABLE: [i32; 33] = build_band_edges();')
    out.blank()

    # ---- mode tables ---------------------------------------------------
    emit_u32(out, 'Native gain-control mode table as float32 bit patterns.',
             'MODE_TABLE_BITS', list(first_sequence(PRE15, '_MTAB')), 7)
    emit_u32(out, 'Passive mode sweep table as float32 bit patterns.',
             'SWEEP_TABLE_BITS', list(first_sequence(PRE15, 'SWEEP_TABLE')), 8)
    for name in ('K_EIGHT', 'K_MIX', 'ONE', 'RATIO', 'LARGE', 'FIVE_THIRDS_F32'):
        out.doc('%s as float32 bits.' % name)
        out.add('pub const %s_BITS: u32 = 0x%08X;' % (name, hex_const(PRE15, name)))
        out.blank()
    for name in ('CLAMP', 'THRESH'):
        out.doc('%s as float64 bits.' % name)
        out.add('pub const %s_BITS: u64 = 0x%016X;' % (name, hex_const(PRE15, name)))
        out.blank()

    # ---- stage 04 dispatch tables --------------------------------------
    emit_u32(out, 'Window path dispatch addresses written to the work root.',
             'WINDOW_DISPATCH', list(literal(CTOR, 'SSE_DISPATCH')), 4)
    emit_u32(out, 'Scalar path dispatch addresses written to the work root.',
             'SCALAR_DISPATCH', list(literal(CTOR, 'SCALAR_DISPATCH')), 4)

    # ---- cross-frame +0x17880 constants ---------------------------------
    for key, value in parse_dict_constants(XFRAME):
        out.doc('Cross-frame mode constant %s as float32 bits.' % key)
        out.add('pub const M17880_%s_BITS: u32 = 0x%08X;' % (key, value))
        out.blank()

    emit_raw(out, TESTS_MODULE)

    OUT.write_text('\n'.join(out.lines) + '\n', encoding='utf-8')
    print('wrote %s (%d bytes)' % (OUT, OUT.stat().st_size))
    print('qmf %d/%d  mdct words %d  asm %d  x87 consts %d'
          % (len(qmf_a), len(qmf_b), len(image), len(instr), len(addrs)))


if __name__ == '__main__':
    main()
