"""Vendor-free discovery of the frozen reference trees used by the generators.

The frozen pure-Python reference implementations are read-only inputs that live
outside this repository.  Their package, directory and module names are resolved
here from glob patterns, so this repository never carries the upstream naming.
Set ``ATRAC_ROOT`` to the directory that holds the reference trees (default: two
levels above this file).
"""
from __future__ import annotations

import os
from pathlib import Path

ROOT = Path(os.environ.get("ATRAC_ROOT") or Path(__file__).resolve().parents[2])

LP2_TREE = "ATRAC3_LP2_R158_Metadata_M1"
LP4_TREE = "ATRAC3_LP4_R31_Metadata_M1"
PLUS_TREE = "ATRAC3plus_R179_Metadata_M1"
LP2_RELEASE = "CURRENT_v1.0.6_R158"


class ReferenceNotFound(RuntimeError):
    """A reference file could not be located unambiguously."""


def one(base: Path, pattern: str, *, recursive: bool = False) -> Path:
    """Return the single entry under *base* matching *pattern*."""
    if not base.is_dir():
        raise ReferenceNotFound("missing reference directory %s" % base)
    glob = "**/" + pattern if recursive else pattern
    hits = [p for p in sorted(base.glob(glob)) if "__pycache__" not in p.parts]
    if len(hits) != 1:
        raise ReferenceNotFound(
            "expected exactly one %r under %s, found %d" % (pattern, base, len(hits)))
    return hits[0]


def name(base: Path, pattern: str, *, recursive: bool = False) -> str:
    """Return the name (without suffix) of the single entry matching *pattern*."""
    return one(base, pattern, recursive=recursive).stem


def lp2_release() -> Path:
    """Root of the frozen LP2 reference release."""
    return ROOT / LP2_TREE / LP2_RELEASE


def lp2_package() -> Path:
    """Top-level package directory of the frozen LP2 reference."""
    return one(lp2_release(), "*_lp2_cli")


def lp2_engine() -> Path:
    """Engine tree of the frozen LP2 reference."""
    return lp2_package() / "engine"


def lp2_allocator_src() -> Path:
    """Allocator source directory inside the LP2 engine tree."""
    return one(lp2_engine(), "*_allocator_src")


def lp2_allocator_round5() -> Path:
    """Round-5 allocator revision directory reviewed for the bit allocator."""
    return one(lp2_allocator_src(), "ATRAC3_*_RE_*_round5")


def lp4_evidence() -> Path:
    """Metadata evidence directory shipped with the frozen LP4 reference."""
    return one(ROOT / LP4_TREE, "*_LP4_R31") / "metadata_m1_evidence"