"""Offline extractor: bake the R179 reference constants into Rust source.

The reference project ships its tables as .bin/.json files.  We are not allowed
to read those at runtime, so this script turns them into literals inside
atrac3/src/atrac3plus/tables.rs:

  * every byte blob (VLC prefix lookups, code-length books, geometry/spectral/
    tone/rotation/synth tables) goes into one hex-encoded blob that the Rust
    code slices through accessor functions;
  * every float table becomes a real `static [f32; N]` array of literals.

Re-running this file after a reference upgrade regenerates tables.rs.
"""
import json, os, pathlib, struct, sys

ROOT = pathlib.Path(os.environ.get("ATRAC_ROOT")
                     or pathlib.Path(__file__).resolve().parents[2])
CAND = ROOT / "ATRAC3plus_R179_Metadata_M1" / "R179_final_audit" / "candidate"
OUT = (pathlib.Path(sys.argv[1]) if len(sys.argv) > 1
       else ROOT / "atrac3" / "src" / "atrac3plus" / "tables.rs")

def raw(name):
    return (CAND / name).read_bytes()

def unpk(name, fmt, off=0):
    return struct.unpack_from(fmt, raw(name), off)

blob = bytearray()
offsets = {}

def intern(name, data):
    global blob
    offsets[name] = (len(blob), len(data))
    blob += data

# ---------------------------------------------------------------- byte blobs
vlc_json = json.loads((CAND / "native_vlc_tables.json").read_text())
vlc = sorted(((int(k, 16), v) for k, v in vlc_json.items()), key=lambda kv: kv[0])
vlc_meta = []
for addr, v in vlc:
    lk, ln = bytes.fromhex(v["lookup"]), bytes(v["lengths"])
    key = "v%08x" % addr
    intern(key + "l", lk)
    intern(key + "n", ln)
    vlc_meta.append((addr, v["width"], key))

BIN_NAMES = [
    "geometry.bin", "mapping.bin", "subbands.bin", "extra_counts.bin",
    "descriptor_constants.bin", "noise_map.bin", "noise_start.bin", "noise_end.bin",
    "wl_offsets.bin", "wl_shape_groups.bin", "wl_shapes.bin", "unit_groups.bin",
    "sf_shapes.bin", "tone_vlc_code.bin", "tone_count_code0.bin", "tone_count_code1.bin",
    "extra_indices.bin", "synth_filter.bin",
]
for i in range(3):
    BIN_NAMES += ["freq_amp_code%d.bin" % i, "freq_amp_lookup%d.bin" % i]
for i in range(4):
    BIN_NAMES += ["r25_book%d.bin" % i, "r25_lkup%d.bin" % i]
for i in range(2):
    BIN_NAMES += ["count_lookup%d.bin" % i, "count_lengths%d.bin" % i]
for i in range(4):
    BIN_NAMES += ["level%d_lookup.bin" % i, "level%d_lengths.bin" % i]
for i in range(5):
    BIN_NAMES += ["location%d_lookup.bin" % i, "location%d_lengths.bin" % i]
for n in BIN_NAMES:
    intern(n, raw(n))
intern("gain_table.bin", raw("gain_table.bin"))
intern("gain_table_live.bin", raw("gain_table_live.bin"))
intern("sf_offsets.bin", raw("sf_offsets.bin"))

# ---------------------------------------------------------------- f32 arrays
F32 = [
    ("DQ_WL", "dq_wl.bin", 8), ("DQ_SF", "dq_sf.bin", 64),
    ("NOISE_LEVELS", "noise_levels.bin", 16), ("NOISE_TABLE", "noise_table.bin", 1152),
    ("GAIN_INTERP", "gain_interp.bin", 45), ("TONE_WINDOWS", "tone_windows.bin", 256),
    ("TONE_SINE", "tone_sine.bin", 2048), ("TONE_AMP", "tone_amp.bin", 84),
    ("EXTRA_VALUES", "extra_values.bin", 1152), ("BUTTERFLY_COEFF", "butterfly_coeff.bin", 64),
    ("ROTATION_COEFF", "rotation_coeff.bin", 64), ("ROTATION_SCALE", "rotation_scale.bin", 128),
    ("ROTATION_WINDOWS", "rotation_windows.bin", 256), ("SYNTH_COEFF", "synth_coeff.bin", 35),
]
U32 = [("ROTATION_ORDER", "rotation_order.bin", 64, "I")]
U16 = [("EXTRA_INDICES", "extra_indices.bin", 48, "H")]
I32 = [("SF_OFFSETS", "sf_offsets.bin", 64, "i")]


def lit_rows(vals, fmt):
    lines, cur = [], "    "
    for v in vals:
        if fmt == "f":
            bits = struct.unpack("<I", struct.pack("<f", v))[0]
            if v != v or v in (float("inf"), float("-inf")):
                s = "f32::from_bits(0x%08x)," % bits
            else:
                t = "%.9g" % v
                if "." not in t and "e" not in t:
                    t += ".0"
                assert struct.unpack("<f", struct.pack("<f", float(t)))[0] == v
                s = t + ","
        else:
            # The declared element type already fixes the width, so the
            # literals stay unsuffixed, matching idiomatic Rust.
            s = "%d," % v
        if len(cur) + len(s) > 100:
            lines.append(cur.rstrip())
            cur = "    "
        cur += s
    if cur.strip():
        lines.append(cur.rstrip())
    return "\n".join(lines)


out = []
w = out.append
w("// Generated offline from the frozen R179 reference constants by")
w("// tools/gen_plus_decoder_tables.py (run: python tools/gen_plus_decoder_tables.py).")
w("// No file from the reference project is read at runtime: every constant below is a")
w("// literal.  Byte tables share one hex blob; float tables are plain [f32; N] arrays.")
w("#![allow(clippy::upper_case_acronyms, dead_code)]")
w("")
w("use std::sync::OnceLock;")
w("")
w("/// Hex-encoded concatenation of every byte-oriented reference table.")
w("pub const RAW_HEX: &str = concat!(")
HEX = blob.hex()
CH = 118
for i in range(0, len(HEX), CH):
    w('    "%s",' % HEX[i:i + CH])
w(");")
w("")
w("/// Byte tables live in one decoded arena; offsets are fixed below.")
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
w("        _ => panic!(\"corrupt constant blob\"),")
w("    }")
w("}")
w("")
w("fn arena() -> &'static [u8] {")
w("    ARENA.get_or_init(|| {")
w("        let mut v: Vec<u8> = Vec::with_capacity(RAW_HEX.len() / 2);")
w("        let b = RAW_HEX.as_bytes();")
w("        let mut i = 0;")
w("        while i < b.len() {")
w("            v.push((nibble(b[i]) << 4) | nibble(b[i + 1]));")
w("            i += 2;")
w("        }")
w("        v.into_boxed_slice()")
w("    })")
w("}")
w("")
w("/// Slice one baked-in byte table.")
w("pub fn blob(name: Blob) -> &'static [u8] {")
w("    &arena()[name.off..name.off + name.len]")
w("}")
w("")
for n in BIN_NAMES + ["gain_table.bin", "gain_table_live.bin", "sf_offsets.bin"]:
    off, ln = offsets[n]
    w("pub static %s: Blob = Blob { off: %d, len: %d };" % (n.replace(".", "_").upper(), off, ln))
w("")
w("/// Resolve a native VLC descriptor by its live-code address.")
w("pub struct Vlc {")
w("    pub width: u32,")
w("    pub lookup: &'static [u8],")
w("    pub lengths: &'static [u8],")
w("}")
w("")
w("static VLC_BANK: [(u32, u32, Blob, Blob); %d] = [" % len(vlc_meta))
for addr, wd, key in vlc_meta:
    lo, ll = offsets[key + "l"]
    no, nl = offsets[key + "n"]
    w("    (0x%x, %d, Blob{off:%d,len:%d}, Blob{off:%d,len:%d})," % (addr, wd, lo, ll, no, nl))
w("];")
w("")
w("pub fn vlc(addr: u32) -> Vlc {")
w("    VLC_BANK")
w("        .iter()")
w("        .find(|e| e.0 == addr)")
w("        .map(|e| Vlc {")
w("            width: e.1,")
w("            lookup: blob(e.2),")
w("            lengths: blob(e.3),")
w("        })")
w("        .unwrap_or_else(|| panic!(\"missing vlc descriptor\"))")
w("}")
w("")
for ident, name, count in F32:
    vals = unpk(name, "<%df" % count)
    w("pub static %s: [f32; %d] = [" % (ident, count))
    w(lit_rows(vals, "f"))
    w("];")
    w("")
for ident, name, count, fmt in U32 + U16 + I32:
    vals = unpk(name, "<%d%s" % (count, fmt))
    rust = {"I": "u32", "H": "u16", "i": "i32"}[fmt]
    w("pub static %s: [%s; %d] = [" % (ident, rust, count))
    w(lit_rows(vals, fmt))
    w("];")
    w("")
half = unpk("synth_half.bin", "<f")[0]
w("pub static SYNTH_HALF: f32 = %s;" % ("%.9g" % half if half == half else "0.0"))
out.append("")
OUT.write_text("\n".join(out), encoding="utf-8")
print("wrote", OUT, OUT.stat().st_size, "bytes;", len(vlc_meta), "vlc descriptors;",
      len(blob), "blob bytes")


