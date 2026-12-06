"""Generate atrac3/src/atrac3plus/encoder/tables.rs from the frozen R179 constants.

The encoder-only table list is derived from work/plus_data_scope.py output so it
can never drift from the reference import closure.  Every constant becomes a Rust
literal; nothing is read from the reference project at runtime.
"""
import collections, hashlib, json, os, struct, sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.environ.get("ATRAC_ROOT") or os.path.dirname(os.path.dirname(HERE))
CAND = os.path.join(ROOT, "ATRAC3plus_R179_Metadata_M1", "R179_final_audit", "candidate")
SCOPE = os.environ.get("PLUS_SCOPE_JSON") or os.path.join(HERE, "plus_data_scope.json")
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "atrac3", "src", "atrac3plus", "encoder", "tables.rs")
AUDIT = os.environ.get("PLUS_AUDIT_JSON") or os.path.join(HERE, "plus_encoder_tables_audit.json")

scope = json.load(open(SCOPE, encoding="utf-8"))
encoder_only = scope["encoder_only"]
BIN_NAMES = sorted(n for n in encoder_only if n.endswith(".bin"))
# encoder_books.json is shared with the decoder but only reaches it through
# native_spectrum.load_encoder_books(), which the Rust decoder never calls, so it
# is baked here.
JSON_NAMES = ["wl_cost_tables.json", "sf_mode_tables.json", "tone_fft_tables.json",
              "post_budget_tables.json", "encoder_books.json"]
for n in JSON_NAMES:
    if n not in encoder_only and n != "encoder_books.json":
        sys.exit("unexpected json set: " + n)


def rust_ident(name):
    stem = name[:-4].upper()
    if stem.startswith("NATIVE_"):
        stem = stem[len("NATIVE_"):]
    return stem + "_BIN"


def f32hex(x):
    b = struct.unpack("<I", struct.pack("<f", x))[0]
    if struct.unpack("<f", struct.pack("<I", b))[0] != x:
        sys.exit("not f32 exact: %r" % (x,))
    return "0x%08x" % b


def f64hex(x):
    return "%016x" % struct.unpack("<Q", struct.pack("<d", x))[0]


def wrap(items, per=8, indent="    "):
    out = []
    for i in range(0, len(items), per):
        out.append(indent + ",".join(items[i:i + per]) + ",")
    return "\n".join(out)


def jload(name):
    return json.load(open(os.path.join(CAND, name), encoding="utf-8"))


# ---------------------------------------------------------------- canonical spec
# Identical algorithm is re-implemented in atrac3/tests/plus_encoder_tables.rs.
CANON = []


def emit(text):
    CANON.append(text)


def canon_ints(tag, values):
    emit(tag + " " + str(len(values)) + " " + " ".join(str(v) for v in values))


def canon_floats(tag, values):
    emit(tag + " " + str(len(values)) + " " + " ".join("@" + f64hex(v) for v in values))


def canon_rows(tag, rows):
    emit(tag + " rows=" + str(len(rows)))
    for r in rows:
        emit(",".join(str(v) for v in r))


# ---------------------------------------------------------------- byte blobs
raw = bytearray()
BLOBS = []
for nm in BIN_NAMES:
    data = open(os.path.join(CAND, nm), "rb").read()
    BLOBS.append((nm, len(raw), len(data), data))
    raw += data
for nm, off, ln, data in BLOBS:
    emit("blob %s %d %s" % (nm, ln, hashlib.sha256(data).hexdigest()))

HEX = raw.hex()
HEX_LINES = [HEX[i:i + 110] for i in range(0, len(HEX), 110)]


def sha_lines(lines):
    return hashlib.sha256(("\n".join(lines) + "\n").encode("utf-8")).hexdigest()


TABLE_SHA = {}
part = []
w = part.append
w("// Generated offline from the frozen R179 reference constants by")
w("// tools/gen_plus_encoder_tables.py.  No file from the reference project is")
w("// read at runtime: every ATRAC3plus encoder constant below is a literal.")
w("//")
w("// Byte tables share one hex blob addressed by [Blob]; typed tables are plain")
w("// Rust arrays.  Element types follow the struct format used by the reference")
w("// extractor that produced each JSON table (B/u8, b/i8, I/u32, i/i32, f/f32).")
w("#![allow(clippy::upper_case_acronyms, dead_code)]")
w("")
w("use crate::atrac3plus::spectrum::Descriptor;")
w("use std::sync::OnceLock;")
w("")
w("/// Hex-encoded concatenation of every encoder-only byte table.")
w("pub const RAW_HEX: &str = concat!(")
for line in HEX_LINES:
    w('    "%s",' % line)
w(");")
w("")
w("/// Offset/length pair addressing one byte table inside [`RAW_HEX`].")
w("#[derive(Debug, Clone, Copy, PartialEq, Eq)]")
w("pub struct Blob {")
w("    pub off: usize,")
w("    pub len: usize,")
w("}")
w("")
w("static ARENA: OnceLock<Box<[u8]>> = OnceLock::new();")
w("")
w("fn nibble(c: u8) -> u8 {")
w("    match c {")
w("        b'0'..=b'9' => c - b'0',")
w("        b'a'..=b'f' => c - b'a' + 10,")
w('        _ => panic!("corrupt constant blob"),')
w("    }")
w("}")
w("")
w("fn arena() -> &'static [u8] {")
w("    ARENA.get_or_init(|| {")
w('        if RAW_HEX.len() % 2 != 0 {')
w('            panic!("corrupt constant blob");')
w("        }")
w("        let mut out: Box<[u8]> = vec![0u8; RAW_HEX.len() / 2].into_boxed_slice();")
w("        let src = RAW_HEX.as_bytes();")
w("        for i in 0..out.len() {")
w("            out[i] = nibble(src[2 * i]) << 4 | nibble(src[2 * i + 1]);")
w("        }")
w("        out")
w("    })")
w("}")
w("")
w("/// Borrow one baked byte table.")
w("pub fn blob(name: Blob) -> &'static [u8] {")
w("    let all = arena();")
w("    &all[name.off..name.off + name.len]")
w("}")
w("")
for nm, off, ln, data in BLOBS:
    w("pub static %s: Blob = Blob { off: %d, len: %d };" % (rust_ident(nm), off, ln))
w("")
w("/// Every baked byte table with its reference SHA-256, in name order.")
w("pub const BLOBS: [(&str, Blob, &str); %d] = [" % len(BLOBS))
for nm, off, ln, data in BLOBS:
    w('    ("%s", %s, "%s"),' % (nm, rust_ident(nm), hashlib.sha256(data).hexdigest()))
w("];")
w("")
w("/// Resolve a baked byte table by its reference file name.")
w("pub fn blob_by_name(name: &str) -> Option<Blob> {")
w("    BLOBS.iter().find(|entry| entry.0 == name).map(|entry| entry.1)")
w("}")
w("")

# ---------------------------------------------------------------- JSON tables
def emit_ints(tag, rust_name, rusttype, values, comment=None):
    vs = list(values)
    for v in vs:
        assert isinstance(v, int) and not isinstance(v, bool), (tag, v)
    if tag is not None:
        canon_ints(tag, vs)
    if comment:
        w("/// " + comment)
    w("pub static %s: [%s; %d] = [" % (rust_name, rusttype, len(vs)))
    w(wrap([str(v) for v in vs]))
    w("];")
    w("")


def emit_floats(tag, rust_name, values, comment=None):
    vs = list(values)
    if tag is not None:
        canon_floats(tag, vs)
    if comment:
        w("/// " + comment)
    w("pub static %s: [f32; %d] = [" % (rust_name, len(vs)))
    w(wrap(["f32::from_bits(%s)" % f32hex(v) for v in vs]))
    w("];")
    w("")


def emit_const_float(tag, rust_name, value, comment=None):
    if tag is not None:
        canon_floats(tag, [value])
    if comment:
        w("/// " + comment)
    w("pub const %s: f32 = f32::from_bits(%s);" % (rust_name, f32hex(value)))
    w("")


def emit_rows(tag, rust_name, rusttype, inner, rows, comment=None):
    if tag is not None:
        canon_rows(tag, rows)
    if comment:
        w("/// " + comment)
    w("pub static %s: [[%s; %d]; %d] = [" % (rust_name, rusttype, inner, len(rows)))
    for row in rows:
        w("    [" + ", ".join(str(v) for v in row) + "],")
    w("];")
    w("")


# wl_cost_tables.json -> 4 x 8 unsigned wordlength costs
wl = jload("wl_cost_tables.json")
start = len(CANON)
assert len(wl) == 4 and all(len(r) == 8 for r in wl)
emit_rows("wl_cost", "WL_COST_TABLES", "u8", 8, wl,
          "`wl_cost_tables.json`: native 0x283010 side-information cost rows.")
TABLE_SHA["wl_cost"] = sha_lines(CANON[start:])

# sf_mode_tables.json
sf = jload("sf_mode_tables.json")
start = len(CANON)
emit_ints("sf_offsets", "SF_MODE_OFFSETS", "i32", sf["offsets"],
          "`sf_mode_tables.json` offsets (struct format i).")
emit_ints("sf_avg", "SF_MODE_AVG", "i32", sf["avg"],
          "`sf_mode_tables.json` avg table (struct format i).")
emit_ints("sf_shapes", "SF_MODE_SHAPES", "i8", sf["shapes"],
          "`sf_mode_tables.json` shape residuals (struct format b).")
emit_ints("sf_groups", "SF_MODE_GROUPS", "u8", sf["groups"],
          "`sf_mode_tables.json` group counts (struct format B).")
assert [len(r) for r in sf["lengths"]] == [64] * 4 + [16] * 4
canon_rows("sf_lengths", sf["lengths"])
emit_rows(None, "SF_MODE_LENGTHS_LONG", "u8", 64, sf["lengths"][:4],
          "`sf_mode_tables.json` lengths rows 0..4 (long windows).")
emit_rows(None, "SF_MODE_LENGTHS_SHORT", "u8", 16, sf["lengths"][4:],
          "`sf_mode_tables.json` lengths rows 4..8 (short windows).")
w("/// `tables()['lengths'][mode]`: 64 entries for long windows, 16 for short.")
w("pub fn sf_mode_lengths(mode: usize) -> &'static [u8] {")
w("    if mode < 4 {")
w("        &SF_MODE_LENGTHS_LONG[mode]")
w("    } else {")
w("        &SF_MODE_LENGTHS_SHORT[mode - 4]")
w("    }")
w("}")
w("")
TABLE_SHA["sf_mode"] = sha_lines(CANON[start:])

# tone_fft_tables.json
tf = jload("tone_fft_tables.json")
start = len(CANON)
emit_ints("tone_fft_swap_a", "TONE_FFT_SWAP_A", "u16", tf["swap_a"],
          "`tone_fft_tables.json` native pair swaps (stage 1 indices).")
emit_ints("tone_fft_swap_b", "TONE_FFT_SWAP_B", "u16", tf["swap_b"],
          "`tone_fft_tables.json` native pair swaps (stage 2 indices).")
emit_floats("tone_fft_twiddle", "TONE_FFT_TWIDDLE", tf["twiddle"],
            "`tone_fft_tables.json` twiddles (struct format f).")
emit_floats("tone_fft_post", "TONE_FFT_POST", tf["post"],
            "`tone_fft_tables.json` real-post coefficients (struct format f).")
emit_const_float("tone_fft_half", "TONE_FFT_HALF", tf["half"],
                 "`tone_fft_tables.json` half scalar used by the x87 path.")
TABLE_SHA["tone_fft"] = sha_lines(CANON[start:])

# post_budget_tables.json (key order is the file order)
pb = jload("post_budget_tables.json")
start = len(CANON)
PB_INT = [
    ("group_count", "u8"), ("group", "u8"), ("band", "u8"),
    ("offset_lo", "i8"), ("offset_hi", "i8"), ("cost", "u32"),
    ("sf_start", "u8"), ("sf_band", "u8"), ("sf_group", "u8"),
]
PB_FLOAT = ["threshold", "wl_cut", "sf_scale", "wl_scale", "noise_levels",
            "noise_wave", "energy_scales"]
PB_SCALAR = ["scale_hi", "scale_lo"]
NAMES = [k for k, _ in PB_INT] + PB_FLOAT + PB_SCALAR
assert set(pb) == set(NAMES), set(pb) ^ set(NAMES)
assert len(NAMES) == len(set(NAMES))
for key, rusttype in PB_INT:
    emit_ints("post_" + key, "POST_" + key.upper(), rusttype, pb[key],
              "`post_budget_tables.json` " + key + ".")
for key in PB_FLOAT:
    emit_floats("post_" + key, "POST_" + key.upper(), pb[key],
                "`post_budget_tables.json` " + key + " (struct format f).")
for key in PB_SCALAR:
    emit_const_float("post_" + key, "POST_" + key.upper(), pb[key],
                     "`post_budget_tables.json` " + key + " scalar.")
TABLE_SHA["post_budget"] = sha_lines(CANON[start:])

# encoder_books.json (dict insertion order is significant)
bk = json.load(open(os.path.join(CAND, "encoder_books.json"), encoding="utf-8"),
               object_pairs_hook=collections.OrderedDict)
start = len(CANON)
items = []
for key, val in bk.items():
    addr = int(key, 16)
    d = list(val["descriptor"])
    cw = list(val["codewords"])
    width, lanes, group, shift, sep, bits, mask = d
    assert lanes == 1 << shift and group in (1, 2, 4) and sep in (0, 1)
    assert mask == (1 << bits) - 1
    assert len(cw) in (8, 16, 64, 256)
    items.append((addr, d, cw))
w("/// One native encoder-side coefficient book from `encoder_books.json`.")
w("#[derive(Debug, Clone, Copy, PartialEq, Eq)]")
w("pub struct EncoderBook {")
w("    pub addr: u32,")
w("    pub descriptor: Descriptor,")
w("    pub codewords: &'static [i64],")
w("}")
w("")
for addr, d, cw in items:
    canon_ints("book_%x" % addr, d + [len(cw)])
    canon_ints("cw_%x" % addr, cw)
    w("static CW_%X: [i64; %d] = [" % (addr, len(cw)))
    w(wrap([str(v) for v in cw]))
    w("];")
    w("")
w("/// Every encoder book in reference file order.")
w("pub static ENCODER_BOOKS: [EncoderBook; %d] = [" % len(items))
for addr, d, cw in items:
    width, lanes, group, shift, sep, bits, mask = d
    w("    EncoderBook {")
    w("        addr: 0x%x," % addr)
    w("        descriptor: Descriptor {")
    w("            width: %d, lanes: %d, group: %d, shift: %d," % (width, lanes, group, shift))
    w("            separate_sign: %d, bits: %d, mask: %d," % (sep, bits, mask))
    w("        },")
    w("        codewords: &CW_%X," % addr)
    w("    },")
w("];")
w("")
w("/// All encoder books, reference file order.")
w("pub fn encoder_books() -> &'static [EncoderBook] {")
w("    &ENCODER_BOOKS")
w("}")
w("")
w("/// `load_encoder_books()[addr]` lookup.")
w("pub fn encoder_book(addr: u32) -> Option<&'static EncoderBook> {")
w("    ENCODER_BOOKS.iter().find(|book| book.addr == addr)")
w("}")
w("")
TABLE_SHA["encoder_books"] = sha_lines(CANON[start:])
TABLE_SHA["total"] = sha_lines(CANON)
ORDER = ["wl_cost", "sf_mode", "tone_fft", "post_budget", "encoder_books", "total"]
w("/// SHA-256 of the canonical specification text for each baked table,")
w("/// recomputed by atrac3/tests/plus_encoder_tables.rs from the Rust literals.")
w("pub const CANON_SHA: [(&str, &str); %d] = [" % len(ORDER))
for tag in ORDER:
    w('    ("%s", "%s"),' % (tag, TABLE_SHA[tag]))
w("];")
w("")

text = "\n".join(part) + "\n"
open(OUT, "w", encoding="utf-8", newline="\n").write(text)
audit = {
    "blob_bytes": len(raw),
    "bins": {nm: {"sha256": hashlib.sha256(data).hexdigest(), "len": ln, "off": off}
             for nm, off, ln, data in BLOBS},
    "canon": TABLE_SHA,
    "canon_lines": len(CANON),
    "books": [format(addr, "x") for addr, _, _ in items],
}
json.dump(audit, open(AUDIT, "w", encoding="utf-8"), indent=1, sort_keys=True)
open(os.path.join(ROOT, "work", "plus_encoder_tables_blob.bin"), "wb").write(bytes(raw))
print("bins=%d blob=%dB canon=%d lines" % (len(BLOBS), len(raw), len(CANON)))
print("books=%d codewords=%d" % (len(items), sum(len(c) for _, _, c in items)))
print("tables.rs=%dB" % len(text))
for tag in ORDER:
    print("  %-14s %s" % (tag, TABLE_SHA[tag][:16]))
