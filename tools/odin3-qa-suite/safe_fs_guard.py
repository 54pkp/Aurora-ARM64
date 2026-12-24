"""Hard filesystem deletion safety guard for Aurora ARM64 x Odin 3 QA scripts.

Permanent engineering law (Charter §10 Rule 11):
  1. HARD ALLOWLIST (default-deny everything else):
       - Deleting temporary files/directories strictly inside `/tmp/` (excluding
         protected shared QA infrastructure roots such as `/tmp/agy-qa-suite`,
         `/tmp/agy-w3-tools`, `/tmp/aurora-qa-state.json`, `/tmp/agy-qa-inhibit.pids`), OR
       - Explicitly deleting a single regular file created by the calling script
         whose exact basename matches `agy-test-*` (never a directory, never inside
         any forbidden prefix, and verified against `created_files` when provided).
  2. HARD FORBIDDEN BLACKLIST (ALWAYS raises SafetyViolationError immediately):
       - `/var/home/armada/Applications` (incl. `PeanutsNative`,
         `PeanutsNative-backups`, `Aurora`, `.aurora-qa-fast`) and `/home/armada/Applications`
       - `/var/home/armada/.local/share/Steam` and `/home/armada/.local/share/Steam`
       - `/var/home/armada/.local/share/peanuts-native` and `/home/armada/.local/share/peanuts-native`
       - `/run/media`
       - Any ancestor of a forbidden prefix (`/`, `/var`, `/var/home`, `/var/home/armada`, ...)
       - Any `..` traversal or symlink escaping into a forbidden prefix
       - Any directory-level `removed_extra` / `rel not in orig` unknown-file cleanup!

Pure Python 3.9+ standard library only.
"""

from __future__ import annotations

import os
from pathlib import Path
import posixpath
import re
import shutil
import stat
import tempfile
from typing import Iterable, Optional, Set, Tuple, Union


class SafetyViolationError(RuntimeError):
    """Raised immediately whenever a QA script attempts an unsafe filesystem deletion."""


# Hard-forbidden deletion roots (checked FIRST, unconditionally, even for agy-test-* names).
FORBIDDEN_DELETE_PREFIXES: Tuple[str, ...] = (
    "/var/home/armada/Applications",
    "/home/armada/Applications",
    "/var/home/armada/Applications/PeanutsNative",
    "/var/home/armada/Applications/PeanutsNative-backups",
    "/var/home/armada/Applications/Aurora",
    "/var/home/armada/.local/share/Steam",
    "/home/armada/.local/share/Steam",
    "/var/home/armada/.local/share/peanuts-native",
    "/home/armada/.local/share/peanuts-native",
    "/run/media",
)

# Alias kept for script readability / cross-module parity.
FORBIDDEN_PREFIXES: Tuple[str, ...] = FORBIDDEN_DELETE_PREFIXES

# Protected shared /tmp infrastructure that must never be deleted by QA cleanup.
PROTECTED_TMP_INFRA_PATHS: Tuple[str, ...] = (
    "/tmp",
    "/tmp/agy-qa-suite",
    "/tmp/agy-w3-tools",
    "/tmp/aurora-qa-state.json",
    "/tmp/agy-qa-inhibit.pids",
)

AGY_TEST_FILENAME_RE = re.compile(r"^agy-test-[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$")
_REMOVED_EXTRA_TOKENS = ("removed_extra", "extra_cleanup", "rel_not_in", "unknown_extra")
_HOME_ALIAS_PREFIXES = ("/var/home/armada", "/home/armada")


def _strip_trailing_slash(p: str) -> str:
    if p == "/":
        return "/"
    return p.rstrip("/") or "/"


def _expand_tilde_posix(raw: str) -> str:
    if raw == "~":
        return "/var/home/armada"
    if raw.startswith("~/"):
        return "/var/home/armada/" + raw[2:]
    if raw.startswith("~armada/"):
        return "/var/home/armada/" + raw[len("~armada/"):]
    if raw == "~armada":
        return "/var/home/armada"
    return raw


def _is_posix_style_str(raw: str) -> bool:
    if not raw:
        return False
    if raw.startswith(("/", "~")):
        return True
    # Handle Path("/var/home/armada/...") stringified on Windows ("\var\home\armada\..."),
    # excluding Windows UNC paths ("\\server\share").
    if os.name == "nt" and raw.startswith("\\") and not raw.startswith("\\\\"):
        return True
    return False


def _canonicalize_posix_lexical(raw: str) -> Tuple[str, bool]:
    expanded = _expand_tilde_posix(raw.replace("\\", "/"))
    raw_parts = [part for part in expanded.split("/") if part]
    has_traversal = ".." in raw_parts
    norm = posixpath.normpath(expanded)
    while norm.startswith("//"):
        norm = norm[1:]
    if not norm.startswith("/"):
        norm = "/" + norm
    return _strip_trailing_slash(norm), has_traversal


def _matches_prefix(candidate: str, prefix: str) -> bool:
    cand = _strip_trailing_slash(candidate)
    pref = _strip_trailing_slash(prefix)
    return cand == pref or cand.startswith(pref + "/")


def _is_ancestor_of_forbidden(candidate: str) -> Optional[str]:
    cand = _strip_trailing_slash(candidate)
    if cand == "/":
        return "/"
    for prefix in FORBIDDEN_DELETE_PREFIXES:
        pref = _strip_trailing_slash(prefix)
        if pref.startswith(cand + "/"):
            return pref
    return None


def _check_forbidden_posix(norm: str, label: str = "path") -> None:
    for prefix in FORBIDDEN_DELETE_PREFIXES:
        if _matches_prefix(norm, prefix):
            raise SafetyViolationError(
                f"FORBIDDEN_DELETE_PREFIX: refusing delete on {label} '{norm}' (matched blacklist '{prefix}')"
            )


def _check_protected_tmp_infra(norm: str) -> None:
    for infra in PROTECTED_TMP_INFRA_PATHS:
        if norm == infra or (infra != "/tmp" and _matches_prefix(norm, infra)):
            raise SafetyViolationError(
                f"PROTECTED_TMP_INFRA: refusing delete on protected QA infra path '{norm}' ('{infra}')"
            )


def _resolve_posix_realpath(norm: str) -> Optional[str]:
    """Resolve symlinks on POSIX (or when os.path.realpath is mocked in unit tests)."""
    if os.name == "posix":
        real = os.path.realpath(norm)
        return _strip_trailing_slash(real.replace("\\", "/"))
    # Even on Windows unit tests, inspect mocked os.path.realpath if it returns a POSIX path.
    try:
        real = os.path.realpath(norm)
    except OSError:
        return None
    if isinstance(real, str) and real.startswith("/"):
        return _strip_trailing_slash(real)
    return None


def _is_under_host_tempdir(raw_path: Path) -> bool:
    """Allow OS temp directory deletions strictly inside tempfile.gettempdir() for local unit tests."""
    try:
        temp_root = Path(tempfile.gettempdir()).resolve()
        # Do not resolve a non-existent leaf blindly via symlink; resolve parent + leaf separately.
        cand = raw_path.resolve()
        if cand == temp_root:
            return False
        cand.relative_to(temp_root)
        return True
    except (OSError, ValueError):
        return False


def _normalize_created_set(created_files: Optional[Iterable[Union[str, os.PathLike[str]]]]) -> Optional[Set[str]]:
    if created_files is None:
        return None
    normalized: Set[str] = set()
    for item in created_files:
        s = os.fspath(item)
        if _is_posix_style_str(s):
            norm, _ = _canonicalize_posix_lexical(s)
            normalized.add(norm)
            if norm.startswith("/home/armada/"):
                normalized.add("/var" + norm)
            elif norm.startswith("/var/home/armada/"):
                normalized.add(norm[4:])
        else:
            normalized.add(str(Path(s).resolve()))
    return normalized


def is_forbidden_delete_path(path: Union[str, os.PathLike[str]]) -> bool:
    """Return True if path hits the hard-forbidden deletion blacklist or its ancestors."""
    try:
        raw = os.fspath(path)
    except TypeError:
        return True
    if not isinstance(raw, str) or not raw.strip() or "\x00" in raw:
        return True
    if _is_posix_style_str(raw):
        norm, _ = _canonicalize_posix_lexical(raw)
        for prefix in FORBIDDEN_DELETE_PREFIXES:
            if _matches_prefix(norm, prefix):
                return True
        if _is_ancestor_of_forbidden(norm) is not None:
            return True
        real = _resolve_posix_realpath(norm)
        if real is not None:
            for prefix in FORBIDDEN_DELETE_PREFIXES:
                if _matches_prefix(real, prefix):
                    return True
            if _is_ancestor_of_forbidden(real) is not None:
                return True
        return False
    # Windows drive path: check normalized slash form just in case a forbidden Linux subpath is embedded
    slash = raw.replace("\\", "/")
    if len(slash) >= 2 and slash[1] == ":":
        tail = slash[2:]
        if tail.startswith("/"):
            norm_tail, _ = _canonicalize_posix_lexical(tail)
            for prefix in FORBIDDEN_DELETE_PREFIXES:
                if _matches_prefix(norm_tail, prefix):
                    return True
    return False


def assert_no_directory_extra_cleanup(
    root: Union[str, os.PathLike[str]],
    *,
    operation: str = "removed_extra",
) -> None:
    """Unconditionally reject directory-level unknown/extra-file cleanup (`removed_extra` / `rel not in orig`)."""
    raise SafetyViolationError(
        f"FORBIDDEN_EXTRA_CLEANUP: directory-level '{operation}' unknown-file deletion is permanently banned "
        f"for root '{root}'"
    )


def assert_safe_delete_path(
    path: Union[str, os.PathLike[str]],
    *,
    is_dir: bool = False,
    created_files: Optional[Iterable[Union[str, os.PathLike[str]]]] = None,
    removed_extra: bool = False,
    reason: str = "",
    allow_host_tempdir: bool = False,
) -> str:
    """Validate that deleting `path` satisfies the permanent QA filesystem safety law.

    Returns the canonicalized path string if allowed; otherwise raises `SafetyViolationError`.
    """
    if removed_extra:
        raise SafetyViolationError(
            f"FORBIDDEN_EXTRA_CLEANUP: refusing directory-level removed_extra deletion on '{path}'"
        )
    low_reason = (reason or "").lower()
    if any(tok in low_reason for tok in _REMOVED_EXTRA_TOKENS):
        raise SafetyViolationError(
            f"FORBIDDEN_EXTRA_CLEANUP: refusing deletion with forbidden reason '{reason}' on '{path}'"
        )

    try:
        raw = os.fspath(path)
    except TypeError as exc:
        raise SafetyViolationError(f"INVALID_DELETE_PATH: non-path object {type(path).__name__}") from exc

    if not isinstance(raw, str) or not raw.strip():
        raise SafetyViolationError("INVALID_DELETE_PATH: empty path")
    if "\x00" in raw or any(ord(ch) < 32 for ch in raw):
        raise SafetyViolationError(f"INVALID_DELETE_PATH: control characters in '{raw!r}'")

    created_set = _normalize_created_set(created_files)

    # Branch 1: POSIX-style paths (Odin 3 Linux paths, plus cross-platform unit tests passing POSIX strings).
    if _is_posix_style_str(raw):
        norm, has_traversal = _canonicalize_posix_lexical(raw)

        # Step 1a: Check hard-forbidden blacklist FIRST (before traversal / allowlist checks).
        _check_forbidden_posix(norm, label="path")

        real = _resolve_posix_realpath(norm)
        if real is not None:
            _check_forbidden_posix(real, label="resolved path")

        # Also check parent realpath on POSIX in case the leaf does not exist yet or is a symlink.
        if os.name == "posix":
            parent_real = _resolve_posix_realpath(posixpath.dirname(norm) or "/")
            if parent_real is not None:
                _check_forbidden_posix(parent_real, label="parent realpath")
                leaf = posixpath.basename(norm)
                if leaf:
                    joined = _strip_trailing_slash(posixpath.join(parent_real, leaf))
                    _check_forbidden_posix(joined, label="parent-resolved path")

        # Step 1b: Reject any path traversal (`..`).
        if has_traversal:
            raise SafetyViolationError(
                f"PATH_TRAVERSAL: refusing delete path containing '..': '{raw}' (normalized '{norm}')"
            )

        # Step 1c: Reject ancestors of forbidden prefixes (e.g. /, /var, /var/home, /var/home/armada, /run).
        ancestor_hit = _is_ancestor_of_forbidden(norm)
        if ancestor_hit is not None:
            raise SafetyViolationError(
                f"FORBIDDEN_ANCESTOR: refusing delete on ancestor '{norm}' of blacklisted '{ancestor_hit}'"
            )
        if real is not None:
            real_ancestor = _is_ancestor_of_forbidden(real)
            if real_ancestor is not None:
                raise SafetyViolationError(
                    f"FORBIDDEN_ANCESTOR: refusing delete on resolved ancestor '{real}' of '{real_ancestor}'"
                )

        # Step 1d: Reject protected /tmp infra paths.
        _check_protected_tmp_infra(norm)
        if real is not None:
            _check_protected_tmp_infra(real)

        # Step 2a: Hard Allowlist Rule A — strictly inside `/tmp/`.
        if norm.startswith("/tmp/"):
            if real is not None and not real.startswith("/tmp/"):
                raise SafetyViolationError(
                    f"SYMLINK_ESCAPE: /tmp delete target '{norm}' resolves outside /tmp to '{real}'"
                )
            return norm

        # Step 2b: Hard Allowlist Rule B — explicit single `agy-test-*` file outside `/tmp/`
        # (NEVER a directory, NEVER inside forbidden prefixes, NEVER a symlink escaping to blacklist).
        if is_dir:
            raise SafetyViolationError(
                f"OUTSIDE_TMP_DIR_DELETE: refusing directory deletion outside /tmp: '{norm}'"
            )

        basename = posixpath.basename(norm)
        if not AGY_TEST_FILENAME_RE.fullmatch(basename):
            raise SafetyViolationError(
                f"OUTSIDE_TMP_DELETE: refusing non-'agy-test-*' delete outside /tmp: '{norm}'"
            )

        if created_set is not None and norm not in created_set:
            raise SafetyViolationError(
                f"UNTRACKED_AGY_TEST_FILE: '{norm}' is not in this script's explicit created_files set"
            )

        # On live POSIX, ensure an existing file outside /tmp is not a directory.
        if os.name == "posix" and os.path.lexists(norm):
            st = os.lstat(norm)
            if stat.S_ISDIR(st.st_mode):
                raise SafetyViolationError(
                    f"OUTSIDE_TMP_DIR_DELETE: target '{norm}' is a directory on disk"
                )
            if stat.S_ISLNK(st.st_mode) and real is not None:
                _check_forbidden_posix(real, label="symlink target")

        return norm

    # Branch 2: Non-POSIX native path (e.g., Windows host temp dir in unit tests).
    p = Path(raw)
    if not p.is_absolute():
        raise SafetyViolationError(f"RELATIVE_DELETE_PATH: refusing relative delete path '{raw}'")
    if ".." in p.parts:
        raise SafetyViolationError(f"PATH_TRAVERSAL: refusing delete path containing '..': '{raw}'")
    if is_forbidden_delete_path(raw):
        raise SafetyViolationError(f"FORBIDDEN_DELETE_PREFIX: refusing delete on '{raw}'")

    if allow_host_tempdir and _is_under_host_tempdir(p):
        resolved_str = str(p.resolve())
        if not is_dir and created_set is not None and resolved_str not in created_set:
            raise SafetyViolationError(
                f"UNTRACKED_AGY_TEST_FILE: '{resolved_str}' is not in this script's explicit created_files set"
            )
        return resolved_str

    raise SafetyViolationError(
        f"OUTSIDE_TMP_DELETE: refusing delete outside /tmp on non-sandbox path '{raw}'"
    )


def safe_unlink(
    path: Union[str, os.PathLike[str]],
    *,
    created_files: Optional[Iterable[Union[str, os.PathLike[str]]]] = None,
    allow_host_tempdir: bool = False,
    missing_ok: bool = False,
) -> bool:
    """Safely unlink a single file after enforcing `assert_safe_delete_path(..., is_dir=False)`."""
    assert_safe_delete_path(
        path,
        is_dir=False,
        created_files=created_files,
        allow_host_tempdir=allow_host_tempdir,
    )
    p = Path(path)
    try:
        st = p.lstat()
    except FileNotFoundError:
        if missing_ok:
            return False
        raise
    if stat.S_ISDIR(st.st_mode) and not stat.S_ISLNK(st.st_mode):
        raise SafetyViolationError(f"SAFE_UNLINK_DIR: refusing unlink on directory '{path}'")
    os.unlink(p)
    return True


def safe_rmtree(
    path: Union[str, os.PathLike[str]],
    *,
    allow_host_tempdir: bool = False,
    ignore_errors: bool = False,
) -> bool:
    """Safely rmtree a temporary directory strictly inside `/tmp/` after enforcing `assert_safe_delete_path`."""
    assert_safe_delete_path(
        path,
        is_dir=True,
        allow_host_tempdir=allow_host_tempdir,
    )
    p = Path(path)
    if not p.exists() and not p.is_symlink():
        return False
    shutil.rmtree(p, ignore_errors=ignore_errors)
    return True
