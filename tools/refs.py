"""Discovery of the frozen reference trees used by the dev-time generators.

The frozen pure-Python reference project is a read-only input that lives
outside this repository.  Its package, directory and module names are resolved
here from semantic name fragments, so this repository never carries the
upstream naming.  Set ``ATRAC_ROOT`` to the directory that holds the reference
trees (default: two levels above this file).

Every helper resolves exactly one entry; an ambiguous or missing tree raises
:class:`ReferenceNotFound` rather than silently reading the wrong file.
"""
from __future__ import annotations

import os
from pathlib import Path

ROOT = Path(os.environ.get("ATRAC_ROOT") or Path(__file__).resolve().parents[2])

#: Frozen reference project, one tree per codec role.
ROLE_TOKENS = {"lp2": ("lp2", "metadata"), "lp4": ("lp4", "metadata"),
               "plus": ("plus", "metadata")}


class ReferenceNotFound(RuntimeError):
    """A reference file or directory could not be located unambiguously."""


def _hits(base: Path, tokens, *, dirs: bool, files: bool, recursive: bool):
    if not base.is_dir():
        raise ReferenceNotFound("missing reference directory %s" % base)
    walker = base.rglob("*") if recursive else base.iterdir()
    found = []
    for entry in walker:
        if "__pycache__" in entry.parts or ".git" in entry.parts:
            continue
        if entry.is_dir() and not dirs:
            continue
        if entry.is_file() and not files:
            continue
        low = entry.name.lower()
        if all(token in low for token in tokens):
            found.append(entry)
    return sorted(found)


def one(base: Path, *tokens: str) -> Path:
    """Return the single entry (file or directory) under *base* matching *tokens*."""
    found = _hits(base, tokens, dirs=True, files=True, recursive=False)
    if len(found) != 1:
        raise ReferenceNotFound(
            "expected exactly one %r under %s, found %d" % (list(tokens), base, len(found)))
    return found[0]


def one_dir(base: Path, *tokens: str) -> Path:
    """Return the single directory under *base* whose name holds every token."""
    found = _hits(base, tokens, dirs=True, files=False, recursive=False)
    if len(found) != 1:
        raise ReferenceNotFound(
            "expected exactly one directory %r under %s, found %d"
            % (list(tokens), base, len(found)))
    return found[0]


def one_file(base: Path, *tokens: str) -> Path:
    """Return the single file under *base* whose name holds every token."""
    found = _hits(base, tokens, dirs=False, files=True, recursive=False)
    if len(found) != 1:
        raise ReferenceNotFound(
            "expected exactly one file %r under %s, found %d"
            % (list(tokens), base, len(found)))
    return found[0]


def find_dir(base: Path, *tokens: str) -> Path:
    """Like :func:`one_dir` but searching the whole subtree."""
    found = _hits(base, tokens, dirs=True, files=False, recursive=True)
    if len(found) != 1:
        raise ReferenceNotFound(
            "expected exactly one nested directory %r under %s, found %d"
            % (list(tokens), base, len(found)))
    return found[0]


def name(base: Path, *tokens: str) -> str:
    """Return the name (without suffix) of the single file matching *tokens*."""
    return one_file(base, *tokens).stem


def nested_name(base: Path, *tokens: str) -> str:
    """Like :func:`name` but searching the whole subtree of *base*."""
    found = _hits(base, tokens, dirs=False, files=True, recursive=True)
    if len(found) != 1:
        raise ReferenceNotFound(
            "expected exactly one nested file %r under %s, found %d"
            % (list(tokens), base, len(found)))
    return found[0].stem


def dirs(base: Path, *tokens: str) -> list:
    """Return every directory under *base* whose name holds every token."""
    return _hits(base, tokens, dirs=True, files=False, recursive=False)


# --- tree discovery ---------------------------------------------------------
def tree(role: str) -> Path:
    """Root of the frozen reference tree for *role* (``lp2``/``lp4``/``plus``)."""
    try:
        tokens = ROLE_TOKENS[role]
    except KeyError:
        raise ReferenceNotFound("unknown reference role %r" % role) from None
    return one_dir(ROOT, *tokens)


def has_tree(role: str) -> bool:
    """True when the reference tree for *role* is present and unambiguous."""
    try:
        tree(role)
    except ReferenceNotFound:
        return False
    return True


def release(role: str) -> Path:
    """Release root of a reference tree: the unique subtree with a project file."""
    candidates = [d for d in tree(role).iterdir()
                  if d.is_dir() and "__pycache__" not in d.parts and (d / "pyproject.toml").is_file()]
    if len(candidates) != 1:
        raise ReferenceNotFound(
            "expected exactly one release directory under %s, found %d"
            % (tree(role), len(candidates)))
    return candidates[0]


# --- LP2 --------------------------------------------------------------------
def lp2_release() -> Path:
    """Root of the frozen LP2 reference release."""
    return release("lp2")


def lp2_package() -> Path:
    """Top-level package directory of the frozen LP2 reference."""
    found = [d for d in lp2_release().iterdir()
             if d.is_dir() and "__pycache__" not in d.parts and (d / "__init__.py").is_file()]
    if len(found) != 1:
        raise ReferenceNotFound(
            "expected exactly one package under %s, found %d" % (lp2_release(), len(found)))
    return found[0]


def lp2_engine() -> Path:
    """Engine tree of the frozen LP2 reference."""
    return one_dir(lp2_package(), "engine")


def lp2_stage(*tokens: str) -> Path:
    """Stage directory of the LP2 engine tree, selected by name fragment."""
    return one_dir(lp2_engine(), *tokens)


def lp2_file_path(base: Path, *tokens: str) -> str:
    """Dotted import path for the reference file *tokens* under *base*."""
    module = one_file(base, *tokens)
    root = lp2_release()
    try:
        rel = module.relative_to(root)
    except ValueError:
        raise ReferenceNotFound("%s is not inside %s" % (module, root)) from None
    return ".".join(rel.with_suffix("").parts)


def lp2_allocator_src() -> Path:
    """Allocator source directory inside the LP2 engine tree."""
    return one_dir(lp2_engine(), "allocator")


def lp2_allocator_round5() -> Path:
    """Late-round allocator revision reviewed for the bit allocator."""
    return one_dir(lp2_allocator_src(), "atrac3", "round")


# --- LP4 --------------------------------------------------------------------
def lp4_release() -> Path:
    """Root of the frozen LP4 reference release."""
    return release("lp4")


def lp4_evidence() -> Path:
    """Metadata evidence directory shipped with the frozen LP4 reference."""
    return find_dir(lp4_release(), "metadata", "evidence")


# --- ATRAC3plus -------------------------------------------------------------
def plus_release() -> Path:
    """Audit root of the frozen ATRAC3plus reference."""
    found = [d for d in tree("plus").iterdir()
             if d.is_dir() and "__pycache__" not in d.parts and (d / "candidate").is_dir()]
    if len(found) != 1:
        raise ReferenceNotFound(
            "expected exactly one audit root, found %d" % len(found))
    return found[0]


def plus_candidate() -> Path:
    """Candidate module directory of the frozen ATRAC3plus reference."""
    return plus_release() / "candidate"


def plus_fixtures() -> Path:
    """Fixture directory of the frozen ATRAC3plus reference."""
    return plus_release() / "fixtures"


def plus_evidence() -> Path:
    """Metadata evidence directory shipped with the frozen ATRAC3plus reference."""
    return find_dir(plus_release(), "metadata", "evidence")
