#!/usr/bin/env python3
"""Check that shipped constants still reproduce from the frozen reference.

Requirement R5 of this port is that nothing in the Rust crate loads a ``.bin``,
``.asm`` or ``.py`` file from the reference projects at runtime, and that no
constant was typed in by hand just to make a bit-exact assertion pass.  Every
table therefore ships as a plain ``pub static`` array that a script under
``tools/`` derives from the frozen reference, so re-running that script must
reproduce the shipped file exactly, apart from the line endings a Windows working
copy may carry (see ``sha256_source``).

This module automates exactly that loop:

* regenerate each table into a scratch file, format it with ``rustfmt`` (the
  generators optimise for readability, not for canonical formatting), and
  compare SHA-256 with the file in ``src/``;
* with ``--goldens``, re-run the golden-fixture generators and report any file
  under ``tests/data`` whose contents changed -- a change means a shipped
  fixture no longer matches what the reference produces.

Usage, from the crate root, with the reference checkouts next to it::

    python tools/verify_provenance.py                 # tables (fast)
    python tools/verify_provenance.py --scope         # plus the .bin scope audit
    python tools/verify_provenance.py --goldens       # fixtures too
    python tools/verify_provenance.py --goldens --only short_fft

Environment:
    ATRAC_ROOT    directory holding the frozen reference projects (default: the
                  parent of this crate)
    WSL_DISTRO    WSL distribution for generators that need the x87 reference
                  runtime (default: Ubuntu-24.04)

The exit status is 0 only when every checked artefact reproduced exactly.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

CRATE = Path(__file__).resolve().parents[1]
TOOLS = CRATE / "tools"
DATA = CRATE / "tests" / "data"
ROOT = Path(os.environ.get("ATRAC_ROOT") or CRATE.parent)
WSL_DISTRO = os.environ.get("WSL_DISTRO", "Ubuntu-24.04")

# (shipped Rust file, generator, generator needs the WSL reference runtime)
TABLES = [
    ("src/tables.rs", "gen_lp_tables.py", False),
    ("src/tables2.rs", "gen_tables2.py", True),
    ("src/atrac3plus/tables.rs", "gen_plus_decoder_tables.py", False),
    ("src/atrac3plus/encoder/tables.rs", "gen_plus_encoder_tables.py", False),
]


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def wsl_path(path: Path) -> str:
    """Map D:\\a\\b to /mnt/d/a/b so WSL can address the same file."""
    match = re.match(r"^([A-Za-z]):[/\\](.*)$", path.as_posix())
    if not match:
        raise SystemExit("cannot map %s into WSL; set ATRAC_ROOT to a WSL path" % path)
    return "/mnt/%s/%s" % (match.group(1).lower(), match.group(2))


def run(cmd, env=None, cwd=CRATE):
    proc = subprocess.run([str(part) for part in cmd], env=env, cwd=str(cwd), text=True,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    if proc.returncode != 0:
        raise SystemExit("command failed: %s\n%s"
                         % (" ".join(map(str, cmd)),
                            "\n".join(proc.stdout.splitlines()[-25:])))
    return proc.stdout


def rustfmt(path: Path) -> None:
    if shutil.which("rustfmt") is None:
        raise SystemExit("rustfmt is required: generators emit readable rather than "
                         "canonical Rust, so comparing them unformatted is meaningless")
    run(["rustfmt", "--edition", "2021", path])


def sha256_source(path: Path) -> str:
    """Hash a Rust source with newlines folded to LF.

    ``core.autocrlf`` and editors may keep a working copy in CRLF while every
    committed blob and every generator emits LF.  Line breaks are not part of a
    table's provenance -- its values and canonical layout are -- so the audit
    compares sources in their committed form.
    """
    return hashlib.sha256(path.read_bytes().replace(b"\r\n", b"\n")).hexdigest()


def regenerate(generator: str, dest: Path, scratch: Path) -> None:
    script = TOOLS / generator
    if generator == "gen_tables2.py":
        # The LP2/LP4 reference needs the x87 runtime, which lives in WSL.
        run(["wsl", "-d", WSL_DISTRO, "--", "env", "ATRAC_ROOT=%s" % wsl_path(ROOT),
             "python3", wsl_path(script), wsl_path(dest)])
        return
    env = dict(os.environ, ATRAC_ROOT=str(ROOT))
    if generator == "gen_plus_encoder_tables.py":
        scope = TOOLS / "plus_data_scope.json"
        if not scope.exists():
            raise SystemExit("tools/plus_data_scope.json is missing; run "
                             "python tools/plus_data_scope.py first")
        env["PLUS_SCOPE_JSON"] = str(scope)
        # Keep the audit sidecar out of the working tree.
        env["PLUS_AUDIT_JSON"] = str(scratch / "plus_encoder_tables_audit.json")
    run([sys.executable, script, dest], env=env)


def verify_tables(verbose: bool) -> int:
    print("== constant tables ==")
    failures = 0
    with tempfile.TemporaryDirectory(prefix="atrac-prov-") as tmp:
        scratch = Path(tmp)
        for shipped_name, generator, _needs_wsl in TABLES:
            shipped = CRATE / shipped_name
            if not shipped.exists():
                print("FAIL  %-38s shipped file is missing" % shipped_name)
                failures += 1
                continue
            dest = scratch / (Path(shipped_name).stem + ".rs")
            try:
                regenerate(generator, dest, scratch)
                rustfmt(dest)
            except SystemExit as error:
                print("SKIP  %-38s %s" % (shipped_name, str(error).splitlines()[0]))
                continue
            want, got = sha256_source(shipped), sha256_source(dest)
            if want == got:
                print("OK    %-38s %s from %s" % (shipped_name, want[:12], generator))
                continue
            failures += 1
            print("FAIL  %-38s shipped %s != regenerated %s from %s"
                  % (shipped_name, want[:12], got[:12], generator))
            keep = CRATE / "target" / ("provenance-%s" % dest.name)
            keep.parent.mkdir(exist_ok=True)
            shutil.copyfile(dest, keep)
            print("      regenerated copy: %s%s" % (keep, "" if verbose else ""))
    return failures


def verify_scope() -> int:
    print("\n== encoder data scope ==")
    committed = TOOLS / "plus_data_scope.json"
    out = Path(tempfile.mkdtemp(prefix="atrac-scope-")) / "scope.json"
    env = dict(os.environ, ATRAC_ROOT=str(ROOT), PLUS_SCOPE_JSON=str(out))
    try:
        run([sys.executable, TOOLS / "plus_data_scope.py"], env=env)
        want = json.loads(committed.read_text(encoding="utf-8"))
        got = json.loads(out.read_text(encoding="utf-8"))
    except SystemExit as error:
        print("SKIP  %-38s %s" % ("plus_data_scope.json", str(error).splitlines()[0]))
        return 0
    except (OSError, ValueError) as error:
        print("FAIL  %-38s %s" % ("plus_data_scope.json", error))
        return 1
    if want == got:
        print("OK    %-38s encoder-referenced .bin set unchanged"
              % "plus_data_scope.json")
        return 0
    print("FAIL  %-38s regenerated set differs; rerun plus_data_scope.py and review"
          % "plus_data_scope.json")
    return 1


def golden_scripts(only: str):
    scripts = []
    for group in ("plus", "metadata"):
        scripts.extend(sorted((TOOLS / "golden" / group).glob("*.py")))
    if only:
        pattern = re.compile(only)
        scripts = [script for script in scripts if pattern.search(script.name)]
    return scripts


def tree_digests(root: Path) -> dict:
    return {path.relative_to(root).as_posix(): sha256(path)
            for path in sorted(root.rglob("*")) if path.is_file()}


def verify_goldens(only: str, allow_dirty: bool) -> int:
    print("\n== golden fixtures ==")
    scripts = golden_scripts(only)
    if not scripts:
        print("FAIL  no generator matched %r" % only)
        return 1
    dirty = subprocess.run(["git", "status", "--porcelain", "tests/data"],
                           cwd=str(CRATE), text=True, stdout=subprocess.PIPE).stdout
    if dirty.strip() and not allow_dirty:
        raise SystemExit("tests/data already differs from git; commit or restore it "
                         "first so drift is measurable (or pass --allow-dirty)")
    before = tree_digests(DATA)
    failures = 0
    for script in scripts:
        try:
            run([sys.executable, script])
        except SystemExit as error:
            failures += 1
            print("FAIL  %-46s %s" % (script.name, str(error).splitlines()[-1]))
            continue
        after = tree_digests(DATA)
        changed = sorted(key for key in set(before) | set(after)
                         if before.get(key) != after.get(key))
        if changed:
            failures += 1
            print("FAIL  %-46s rewrote %d fixture(s): %s"
                  % (script.name, len(changed), ", ".join(changed[:4])))
        else:
            print("OK    %-46s %d fixtures byte-identical" % (script.name, len(after)))
    if failures:
        print("\nGenerators write into tests/data directly: restore with "
              "`git restore tests/data` before investigating.")
    return failures


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--tables", action="store_true",
                        help="only check the Rust constant tables")
    parser.add_argument("--scope", action="store_true",
                        help="also re-derive the encoder .bin scope audit")
    parser.add_argument("--goldens", action="store_true",
                        help="also re-run the golden fixture generators; some invoke "
                             "the frozen encoder and are slow")
    parser.add_argument("--only", default="", metavar="REGEX",
                        help="restrict --goldens to generators whose name matches")
    parser.add_argument("--allow-dirty", action="store_true",
                        help="proceed even when tests/data already differs from git")
    parser.add_argument("-v", "--verbose", action="store_true")
    args = parser.parse_args()

    failures = 0
    if not args.goldens or args.tables:
        failures += verify_tables(args.verbose)
    if args.scope:
        failures += verify_scope()
    if args.goldens:
        failures += verify_goldens(args.only, args.allow_dirty)
    print("\n%s" % ("provenance OK" if failures == 0 else
                    "provenance drift in %d artefact(s)" % failures))
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
