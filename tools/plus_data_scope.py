import os, re, sys, json

ROOT = os.environ.get("ATRAC_ROOT") or os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
CAND = os.path.join(ROOT, "ATRAC3plus_R179_Metadata_M1", "R179_final_audit", "candidate")
SCOPE_OUT = os.environ.get("PLUS_SCOPE_JSON") or os.path.join(os.path.dirname(os.path.abspath(__file__)), "plus_data_scope.json")
DEC_ROOTS = ["decoder.py", "decoder_frontend.py", "decoder_stream.py"]
ENC_ROOTS = ["encoder_candidate.py", "backend.py", "encoder_stream.py",
             "encoder_frontend.py", "front_seed_r82.py"]

IMPORT_RE = re.compile(r"^\s*(?:from\s+([A-Za-z_]\w*)\s+import|import\s+([A-Za-z_]\w*))", re.M)
DATA_RE = re.compile(r"[A-Za-z0-9_\-\.]+\.(?:bin|json)")


def read(name):
    with open(os.path.join(CAND, name), "r", encoding="utf-8", errors="replace") as f:
        return f.read()


def closure(roots):
    seen = {}
    queue = [r for r in roots if os.path.exists(os.path.join(CAND, r))]
    missing_roots = [r for r in roots if r not in queue]
    while queue:
        name = queue.pop()
        if name in seen:
            continue
        src = read(name)
        refs = set()
        deps = set()
        for m in IMPORT_RE.finditer(src):
            mod = (m.group(1) or m.group(2)) + ".py"
            if os.path.exists(os.path.join(CAND, mod)):
                deps.add(mod)
        for m in DATA_RE.finditer(src):
            tok = m.group(0)
            if os.path.exists(os.path.join(CAND, tok)):
                refs.add(tok)
        seen[name] = (len(src.splitlines()), len(src.encode("utf-8")), deps, refs)
        queue.extend(deps - set(seen))
    return seen, missing_roots


def aggregate(clo):
    data = {}
    for name, (ln, b, deps, refs) in clo.items():
        for d in refs:
            data.setdefault(d, []).append(name)
    return data


enc, enc_missing = closure(ENC_ROOTS)
dec, dec_missing = closure(DEC_ROOTS)
ed = aggregate(enc)
dd = aggregate(dec)

only = sorted(set(ed) - set(dd))
shared = sorted(set(ed) & set(dd))
dec_only = sorted(set(dd) - set(ed))

print("encoder closure: %d modules  %d lines" % (len(enc), sum(v[0] for v in enc.values())))
print("decoder closure: %d modules  %d lines" % (len(dec), sum(v[0] for v in dec.values())))
print("missing roots  : enc=%s dec=%s" % (enc_missing, dec_missing))
print()


def report(title, names, refmap):
    total = 0
    print("== %s (%d files) ==" % (title, len(names)))
    for n in names:
        size = os.path.getsize(os.path.join(CAND, n))
        total += size
        users = sorted(refmap[n])
        print("  %9d B  %-40s <- %s" % (size, n, ", ".join(users)))
    print("  ---- subtotal %d B" % total)
    print()


report("ENCODER-ONLY", only, ed)
report("SHARED with decoder", shared, ed)
print("== decoder-only (already baked) : %d files ==" % len(dec_only))
print("   missing-data check: enc modules referencing nothing = %d" %
      sum(1 for v in enc.values() if not v[3]))
json.dump({"encoder_only": only, "shared": shared,
           "encoder_modules": sorted(enc), "decoder_modules": sorted(dec)},
          open(SCOPE_OUT, "w", encoding="utf-8"),
          indent=1)
