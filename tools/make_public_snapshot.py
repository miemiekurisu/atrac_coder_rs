"""Materialise the code-only tree that is published to GitHub as its own repo.

The internal repository carries three things that are not redistributed: the
golden corpus in ``tests/data/`` (about 139 MB of reference transcripts and input
excerpts), the fixture-driven test groups in ``tests/`` that read it, and the
``tools/golden/`` generators that drive the frozen reference directly.  What is
published is the crate source, the constant-table generators, the provenance
audit tooling, the docs, the self-contained tests and the release metadata.

The tree is always rebuilt from a clean ``git archive`` of a committed ref, so
nothing private can leak through a dirty worktree and the corpus never enters
the pack file that gets pushed:

    python tools/make_public_snapshot.py --out ../atrac_coder_rs --tag v2.0
    python tools/make_public_snapshot.py --out ../atrac_coder_rs --dry-run

Publishing afterwards (kept releases are never touched):

    cd ../atrac_coder_rs
    git push -u origin main
    git push origin v2.0

"""

from __future__ import annotations

import argparse
import os
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

#: Test groups that compile and pass without the golden corpus.
SELF_CONTAINED_TESTS = (
    "e2e_profiles.rs",
    "plus_dsp_spectral_tables.rs",
    "plus_encoder_tables.rs",
    "plus_stack_footprint.rs",
    "plus_stream_feed.rs",
)

#: Directories that exist only to serve the private golden corpus.
EXCLUDED_DIRS = ("tests/data/", "tests/common/", "tools/golden/")

#: Byte strings that must never appear in the published tree, matched exactly and
#: case-sensitively.  Keep every needle specific enough that ordinary prose or
#: identifiers cannot match it: a bare artist surname also occurs inside the
#: ordinary word "linking", which would turn the audit into permanent noise.
BANNED_CONTENT = (
    b"192.168.",
    b"Linkin Park",
    b"Stained",
    b"From Zero",
    b"Toselli",
    b"\\Downloads\\",
    b"\\Users\\",
)

#: This tool quotes the private-content needles below verbatim, so it cannot be
#: audited against its own policy.
SELF_PATH = "tools/make_public_snapshot.py"

#: Manufacturer names are out of scope: this project describes the ATRAC format,
#: not its licensors.  The needles are stored base16 so that this file, which is
#: itself published, never quotes them and cannot trip its own audit.  Latin and
#: CJK spellings are both listed; bytes.lower() only folds ASCII, so the same
#: case-insensitive match covers both scripts.
VENDOR_TERM_HEX = (
    # Latin spellings.
    "736f6e79",
    "7068696c697073",
    "736f6e69637374616765",
    "77616c6b6d616e",
    "6d696e6964697363",
    "6d696e692064697363",
    "68692d6d64",
    "6e65746d64",
    "646f6c6279",
    "6f6c796d707573",
    # CJK spellings.
    "e7b4a2e5b0bc",
    "e88fb2e588a9e699ae",
    "e99a8fe8baabe590ac",
    "e69d9ce6af94",
)

#: Top-level names this tool is allowed to find in an existing output directory.
OWNED_ENTRIES = {".git", "docs", "src", "tests", "tools", ".gitattributes",
                 ".gitignore", "CHANGELOG.md", "Cargo.lock", "Cargo.toml",
                 "LICENSE", "README.md", "README.zh-CN.md"}

DEFAULT_BRANCH = "main"
DEFAULT_ORIGIN = "https://github.com/miemiekurisu/atrac_coder_rs.git"
COMMIT_SUBJECT = "release: code-only tree for public distribution"


def is_kept(path):
    """Decide whether an archive member belongs in the published tree."""
    if path.startswith(EXCLUDED_DIRS):
        return False
    if path.startswith("tests/"):
        return path.split("/", 1)[1] in SELF_CONTAINED_TESTS
    return True


def git(repo, *args, **kwargs):
    """Run git inside *repo* and return stdout."""
    result = subprocess.run(
        ("git", *args),
        cwd=repo,
        check=True,
        capture_output=kwargs.get("capture", True),
        text=True,
        encoding="utf-8",
    )
    return (result.stdout or "").strip()


def extract(archive, staging):
    """Unpack the kept members into *staging* and report what was dropped."""
    kept, dropped, dropped_bytes = [], [], 0
    with tarfile.open(archive) as bundle:
        for member in bundle.getmembers():
            if not member.isfile():
                continue
            path = member.name.replace("\\", "/")
            if is_kept(path):
                target = staging / path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(bundle.extractfile(member).read())
                kept.append(path)
            else:
                dropped.append(path)
                dropped_bytes += member.size
    return kept, dropped, dropped_bytes


def audit(tree, kept):
    """Fail if a kept file carries private content or a manufacturer name."""
    problems = []
    for path in kept:
        if path.endswith((".jpg", ".png", ".bin")):
            continue
        if path == SELF_PATH:
            continue
        blob = (tree / path).read_bytes()
        for needle in BANNED_CONTENT:
            if needle in blob:
                problems.append("%s: %r" % (path, needle))
        folded = blob.lower()
        for hex_needle in VENDOR_TERM_HEX:
            if bytes.fromhex(hex_needle) in folded:
                problems.append("%s: manufacturer name %s" % (path, hex_needle))
    if problems:
        raise SystemExit("privacy audit failed:\n  " + "\n  ".join(problems))


def _clear_readonly(func, path, _exc):
    """Clear the read-only bit git sets on loose objects, then retry."""
    if os.name == "nt":
        os.chmod(path, stat.S_IWRITE)
        func(path)


def remove_tree(path):
    """Remove *path* even when it holds a git store of read-only files."""
    if sys.version_info >= (3, 12):
        shutil.rmtree(path, onexc=_clear_readonly)
    else:  # pragma: no cover - older interpreters
        shutil.rmtree(path, onerror=_clear_readonly)


def prepare_out(out, force):
    """Make *out* an empty directory, refusing to touch anything unrecognised."""
    if out.exists() and any(out.iterdir()):
        strangers = sorted(entry.name for entry in out.iterdir()
                           if entry.name not in OWNED_ENTRIES)
        if strangers:
            raise SystemExit("refusing to write into %s; unexpected entries: %s"
                             % (out, ", ".join(strangers)))
        if not force:
            raise SystemExit("%s already materialised; pass --force to rebuild it" % out)
        remove_tree(out)
    out.mkdir(parents=True, exist_ok=True)


def summarise(tree, kept, dropped, dropped_bytes):
    """Print a per-directory manifest of the published tree."""
    by_root = {}
    for path in kept:
        root = path.split("/", 1)[0] if "/" in path else path
        files, size = by_root.get(root, (0, 0))
        by_root[root] = (files + 1, size + (tree / path).stat().st_size)
    print("kept %d files" % len(kept))
    for root in sorted(by_root):
        files, size = by_root[root]
        print("  %-16s %5d files  %8.2f MiB" % (root, files, size / 1048576.0))
    print("dropped %d files / %.2f MiB (golden corpus, corpus-driven tests, "
          "golden generators)" % (len(dropped), dropped_bytes / 1048576.0))


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--out", required=True, type=Path,
                        help="directory for the standalone public repository")
    parser.add_argument("--ref", default="master", help="internal ref to snapshot")
    parser.add_argument("--branch", default=DEFAULT_BRANCH, help="published branch")
    parser.add_argument("--origin", default=DEFAULT_ORIGIN, help="public remote URL")
    parser.add_argument("--tag", help="annotation-free tag to create, e.g. v2.0")
    parser.add_argument("--force", action="store_true",
                        help="rebuild an output directory this tool created")
    parser.add_argument("--dry-run", action="store_true", help="report only")
    args = parser.parse_args()

    repo = Path(__file__).resolve().parent.parent
    commit = git(repo, "rev-parse", "--short", args.ref)
    name = git(repo, "config", "user.name")
    email = git(repo, "config", "user.email")

    scratch = Path(tempfile.mkdtemp(prefix="atrac3_public_"))
    staging = scratch / "tree"
    staging.mkdir()
    try:
        archive = scratch / "snapshot.tar"
        git(repo, "archive", "--format=tar", "-o", str(archive), args.ref)
        kept, dropped, dropped_bytes = extract(archive, staging)
        audit(staging, kept)
        summarise(staging, kept, dropped, dropped_bytes)

        if args.dry_run:
            print("dry run: nothing written")
            return 0

        out = args.out.resolve()
        prepare_out(out, args.force)
        for entry in staging.iterdir():
            shutil.copytree(entry, out / entry.name) if entry.is_dir() \
                else shutil.copy2(entry, out / entry.name)

        git(out, "init", "-q", "-b", args.branch)
        if git(out, "remote"):
            git(out, "remote", "set-url", "origin", args.origin)
        else:
            git(out, "remote", "add", "origin", args.origin)
        git(out, "add", "-A")
        message = ("%s\n\nBuilt from internal %s %s by tools/make_public_snapshot.py.\n"
                   "The golden corpus under tests/data/, the test groups that read it and the\n"
                   "tools/golden/ generators are not redistributed.\n"
                   % (COMMIT_SUBJECT, args.ref, commit))
        git(out, "-c", "user.name=" + name, "-c", "user.email=" + email,
            "commit", "-q", "--no-gpg-sign", "-m", message)
        head = git(out, "rev-parse", "HEAD")
        if args.tag:
            git(out, "-c", "user.name=" + name, "-c", "user.email=" + email,
                "tag", "-a", "-f", args.tag, "-m", "Release " + args.tag.lstrip("v"))
        print("wrote %s" % out)
        print("  branch %s -> %s" % (args.branch, head[:12]))
        if args.tag:
            print("  tag %s" % args.tag)
        print("next: git push -u origin %s && git push origin %s"
              % (args.branch, args.tag or "HEAD"))
        return 0
    finally:
        shutil.rmtree(scratch, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())