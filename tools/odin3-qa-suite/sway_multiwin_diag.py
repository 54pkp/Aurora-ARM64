#!/usr/bin/env python3
"""Safe, generic S0-SWAY-MULTIWIN-RENDER 4-case diagnostic harness.

Absolute safety invariants:
  - ZERO file or directory deletion APIs anywhere in this module (no unlink,
    no rmtree, no rmdir, no snapshot-diff cleanup against user directories).
  - Strictly confines all writes (screenshots, Sway trees, logs, reports) to
    `/tmp/agy-sway-multiwin-diag-<ts>/`; refuses `/var/home`, `/home`, `..`,
    and symlink escapes with zero side effects.
  - Never kills, restarts, or sends exit commands to the live Sway compositor;
    records live Sway PID + starttime + boot_id before and after execution.
  - Resolves `swaymsg` and `grim` across standard and Aurora staging/bundle
    paths before performing any side effects, preventing `rc=127` failures.
  - 100% generic: accepts any multi-window executable via `--sample-exec` with
    zero hardcoded application names or store IDs.

4 controlled diagnostic comparisons:
  1. Case 1: `swaymsg fullscreen enable` (1920x1080) to test UBWC stride/pitch
     alignment vs tiled sub-window geometry.
  2. Case 2: Strip `vk_overlay` injection variables and force overlay disable.
  3. Case 3: Read-only audit of live Sway `WLR_RENDERER` / `WLR_DRM_NO_MODIFIERS`
     + single-process `TU_DEBUG=noubwc` probe (without restarting Sway).
  4. Case 4: Read-only extraction of official Gamescope session environment
     variables into a side-by-side comparison table against live Sway & sample.
"""

from __future__ import annotations

import argparse
import ast
from datetime import datetime, timezone
import hashlib
import json
import math
import os
from pathlib import Path, PurePosixPath
import re
import secrets
import shlex
from shutil import which as _shutil_which
import signal
import stat
import struct
import subprocess
import sys
import time
from typing import Any, Callable, Dict, Iterable, List, Mapping, Optional, Sequence, Set, Tuple
import zlib

SCHEMA_VERSION = 1
DIAG_ID = "S0-SWAY-MULTIWIN-RENDER"

TMP_ROOT = PurePosixPath("/tmp")
OUTPUT_DIR_PREFIX = "agy-sway-multiwin-diag-"
OUTPUT_DIR_NAME_RE = re.compile(r"^agy-sway-multiwin-diag-[A-Za-z0-9][A-Za-z0-9._-]{0,95}$")
SAFE_FILENAME_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$")
FORBIDDEN_WRITE_PREFIXES = (
    "/var/home",
    "/home",
    "/root",
    "/etc",
    "/usr",
    "/opt",
    "/srv",
    "/mnt",
    "/media",
    "/boot",
    "/sys",
    "/proc",
    "/dev",
)

# Priority order fixes rc=127 when swaymsg/grim live in Aurora QA/release/staging paths.
SWAYMSG_CANDIDATES: Tuple[str, ...] = (
    "/usr/bin/swaymsg",
    "/var/home/armada/Applications/.aurora-qa-fast/Aurora-Linux-aarch64/libexec/sway-rotation/swaymsg",
    "/var/home/armada/Applications/Aurora/libexec/sway-rotation/swaymsg",
    "/var/home/armada/Applications/.aurora-qa-fast/Aurora-Linux-aarch64/libexec/sway/swaymsg",
    "/var/home/armada/Applications/Aurora/libexec/sway/swaymsg",
)

GRIM_CANDIDATES: Tuple[str, ...] = (
    "/usr/bin/grim",
    "/var/home/armada/Applications/.aurora-staging-grim-f44/usr/bin/grim",
    "/var/home/armada/.aurora-staging-grim-f44/usr/bin/grim",
    "/tmp/.aurora-staging-grim-f44/usr/bin/grim",
    "/usr/local/bin/grim",
)

GAMESCOPE_READONLY_SOURCES: Tuple[str, ...] = (
    "/usr/share/wayland-sessions/gamescope-session-plus@steam.desktop",
    "/usr/share/wayland-sessions/gamescope-session.desktop",
    "/usr/share/wayland-sessions/steam.desktop",
    "/usr/bin/gamescope-session-plus",
    "/usr/bin/gamescope-session",
    "/usr/share/gamescope-session-plus/gamescope-session-plus",
    "/usr/share/gamescope-session-plus/sessions.d/steam",
    "/usr/share/gamescope-session-plus/device-quirks",
    "/usr/lib/systemd/user/gamescope-session-plus@.service",
    "/usr/lib/systemd/user/gamescope-session.service",
    "/etc/systemd/user/gamescope-session-plus@.service",
    "/etc/gamescope-session-plus/environment",
)

GAMESCOPE_ENV_D_DIRS: Tuple[str, ...] = (
    "/usr/lib/environment.d",
    "/etc/environment.d",
)
GAMESCOPE_ENV_D_FILTER_RE = re.compile(
    r"(?:gamescope|steam|mesa|turnip|vulkan|wayland|wlr|drm|sdl)",
    re.I,
)

VK_OVERLAY_STRIP_EXACT_KEYS: Tuple[str, ...] = (
    "AURORA_VK_OVERLAY",
    "AURORA_OVERLAY_PORT",
    "AURORA_OVERLAY_TOKEN",
    "ENABLE_AURORA_OVERLAY",
)
VK_OVERLAY_FILTER_PATH_KEYS: Tuple[str, ...] = (
    "VK_ADD_IMPLICIT_LAYER_PATH",
    "VK_IMPLICIT_LAYER_PATH",
    "VK_LAYER_PATH",
    "VK_ADD_LAYER_PATH",
    "VK_INSTANCE_LAYERS",
    "LD_PRELOAD",
)
VK_OVERLAY_ENTRY_PATTERNS: Tuple[str, ...] = (
    "aurora_overlay",
    "vk_overlay",
    "vklayer_aurora",
    "libvklayer_aurora",
    "gameoverlayrenderer",
)
VK_OVERLAY_FORCE_DISABLE_ENV: Dict[str, str] = {
    "DISABLE_AURORA_OVERLAY": "1",
    "AURORA_DISABLE_OVERLAY": "1",
}

SWAY_AUDIT_ENV_KEYS: Tuple[str, ...] = (
    "WLR_RENDERER",
    "WLR_DRM_NO_MODIFIERS",
    "WLR_DRM_NO_ATOMIC",
    "WLR_BACKENDS",
    "WLR_ODIN_SCANOUT_ROTATION",
    "WLR_ODIN_TRACE_FLIPS",
    "WLR_NO_HARDWARE_CURSORS",
    "WLR_RENDER_DRM_DEVICE",
    "TU_DEBUG",
    "MESA_LOADER_DRIVER_OVERRIDE",
    "VK_ICD_FILENAMES",
    "VK_DRIVER_FILES",
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "SWAYSOCK",
    "XDG_SESSION_TYPE",
    "XDG_CURRENT_DESKTOP",
)

SENSITIVE_KEY_RE = re.compile(
    r"(?:TOKEN|SECRET|PASS(?:WORD)?|API_?KEY|AUTH|COOKIE|CREDENTIAL|PRIVATE_KEY|SESSION_KEY)",
    re.I,
)
ENV_NAME_RE = re.compile(r"^[A-Z][A-Z0-9_]{1,95}$")
SHELL_ASSIGN_RE = re.compile(r"^\s*(?:export\s+)?([A-Z][A-Z0-9_]{1,95})=(.*)$")
SWAYSOCK_PID_RE = re.compile(r"sway-ipc\.\d+\.(\d+)\.sock$")
FORBIDDEN_SWAYMSG_TOKEN_RE = re.compile(r"\b(?:exit|kill|reload)\b", re.I)

MAX_TEXT_READ_BYTES = 512 * 1024
MAX_ENVIRON_READ_BYTES = 1024 * 1024
MAX_PNG_BYTES = 32 * 1024 * 1024


class DiagError(RuntimeError):
    """Structured error emitted by the multi-window Sway diagnostic tool."""

    def __init__(self, code: str, message: str, *, details: Optional[Dict[str, Any]] = None) -> None:
        super().__init__(message)
        self.code = code
        self.message = message
        self.details = details or {}

    def to_dict(self) -> Dict[str, Any]:
        return {
            "ok": False,
            "error_code": self.code,
            "message": self.message,
            "details": self.details,
        }


class SafetyError(DiagError):
    """Raised when an operation would violate output confinement or Sway safety."""


class MissingToolError(DiagError):
    """Raised before side effects when required swaymsg or grim binary is absent."""


class PreflightError(DiagError):
    """Raised before side effects when inputs or live Sway prerequisites fail."""


# ---------------------------------------------------------------------------
# Strict /tmp-only output confinement (ONLY place in module that creates/writes)
# ---------------------------------------------------------------------------


def validate_tmp_output_dir(
    path_str: str,
    *,
    require_prefix: bool = True,
    check_real_fs: bool = True,
) -> PurePosixPath:
    """Validate that an output directory is strictly confined under `/tmp/agy-sway-multiwin-diag-...`."""
    if not isinstance(path_str, str) or not path_str or "\x00" in path_str:
        raise SafetyError("invalid_output_dir", "output directory must be a non-empty POSIX path")
    if "\\" in path_str:
        raise SafetyError("invalid_output_dir", "backslashes are not permitted in /tmp output paths")

    raw_segments = [seg for seg in path_str.split("/") if seg]
    if any(seg in (".", "..") for seg in raw_segments):
        raise SafetyError(
            "path_traversal_rejected",
            f"dot/traversal segments are forbidden in output path: {path_str}",
        )

    lowered = path_str.rstrip("/")
    for prefix in FORBIDDEN_WRITE_PREFIXES:
        if lowered == prefix or lowered.startswith(prefix + "/"):
            raise SafetyError(
                "forbidden_write_prefix",
                f"refusing output path under protected prefix {prefix}: {path_str}",
            )

    posix_path = PurePosixPath(path_str)
    parts = posix_path.parts
    if len(parts) < 3 or parts[0] != "/" or parts[1] != "tmp":
        raise SafetyError(
            "outside_tmp_root",
            f"output directory must be a subdirectory strictly inside /tmp: {path_str}",
        )
    if require_prefix:
        if len(parts) != 3 or not OUTPUT_DIR_NAME_RE.fullmatch(parts[2]):
            raise SafetyError(
                "invalid_diag_dirname",
                f"output directory must match /tmp/{OUTPUT_DIR_PREFIX}<ts>: {path_str}",
            )

    if check_real_fs and os.name == "posix":
        tmp_real = os.path.realpath("/tmp")
        target_str = str(posix_path)
        if os.path.islink(target_str):
            raise SafetyError("symlink_output_dir", f"output directory cannot be a symlink: {target_str}")
        target_real = os.path.realpath(target_str)
        if target_real == tmp_real or not target_real.startswith(tmp_real.rstrip("/") + "/"):
            raise SafetyError(
                "symlink_escape_rejected",
                f"resolved output directory escapes /tmp: {target_real}",
            )
    return posix_path


def make_default_output_dir(
    *,
    now: Optional[datetime] = None,
    suffix: Optional[str] = None,
) -> str:
    """Create a fresh `/tmp/agy-sway-multiwin-diag-<ts>` path string."""
    stamp = (now or datetime.now(timezone.utc)).strftime("%Y%m%d-%H%M%S")
    token = suffix if suffix is not None else secrets.token_hex(2)
    candidate = f"/tmp/{OUTPUT_DIR_PREFIX}{stamp}-{token}"
    validate_tmp_output_dir(candidate, require_prefix=True, check_real_fs=False)
    return candidate


class TmpOutputDir:
    """Confined append/write-only sink strictly inside `/tmp/agy-sway-multiwin-diag-<ts>/`.

    This class intentionally implements ZERO deletion methods.
    """

    def __init__(self, path_str: str, *, check_real_fs: bool = True) -> None:
        self._check_real_fs = check_real_fs
        self.root = validate_tmp_output_dir(path_str, require_prefix=True, check_real_fs=check_real_fs)
        self._created = False
        self.written_files: List[str] = []

    @property
    def path_str(self) -> str:
        return str(self.root)

    def ensure_dir(self) -> str:
        validate_tmp_output_dir(self.path_str, require_prefix=True, check_real_fs=self._check_real_fs)
        os.makedirs(self.path_str, mode=0o700, exist_ok=True)
        if os.name == "posix":
            info = os.lstat(self.path_str)
            if stat.S_ISLNK(info.st_mode) or not stat.S_ISDIR(info.st_mode):
                raise SafetyError("non_directory_output", f"output root is not a real directory: {self.path_str}")
        self._created = True
        return self.path_str

    def safe_file_path(self, filename: str) -> str:
        if not isinstance(filename, str) or not SAFE_FILENAME_RE.fullmatch(filename):
            raise SafetyError("unsafe_filename", f"invalid output filename: {filename!r}")
        full = str(self.root / filename)
        if not full.startswith(self.path_str + "/"):
            raise SafetyError("file_escape_rejected", f"file escapes output root: {full}")
        return full

    def _open_confined_fd(self, filename: str) -> Tuple[int, str]:
        if not self._created:
            self.ensure_dir()
        dest = self.safe_file_path(filename)
        flags = os.O_WRONLY | os.O_CREAT | os.O_TRUNC
        if hasattr(os, "O_NOFOLLOW"):
            flags |= os.O_NOFOLLOW
        if hasattr(os, "O_CLOEXEC"):
            flags |= os.O_CLOEXEC
        fd = os.open(dest, flags, 0o600)
        return fd, dest

    def write_bytes(self, filename: str, data: bytes) -> str:
        fd, dest = self._open_confined_fd(filename)
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
        self.written_files.append(dest)
        return dest

    def write_text(self, filename: str, text: str) -> str:
        return self.write_bytes(filename, text.encode("utf-8"))

    def write_json(self, filename: str, payload: Any) -> str:
        encoded = json.dumps(payload, ensure_ascii=False, indent=2, sort_keys=True) + "\n"
        return self.write_text(filename, encoded)

    def open_log_handle(self, filename: str) -> Any:
        fd, dest = self._open_confined_fd(filename)
        self.written_files.append(dest)
        return os.fdopen(fd, "wb")


# ---------------------------------------------------------------------------
# Binary discovery (fixes swaymsg/grim rc=127 with 0 side effects on error)
# ---------------------------------------------------------------------------


def is_executable_file(path: str) -> bool:
    """Return True if path is a regular (or symlinked regular) executable file."""
    try:
        st = os.stat(path)
    except OSError:
        return False
    return stat.S_ISREG(st.st_mode) and os.access(path, os.X_OK)


def _derive_extra_lib_dirs(tool_name: str, resolved_path: str, is_dir_fn: Callable[[str], bool]) -> List[str]:
    """Derive read-only sibling LD_LIBRARY_PATH directories for bundled/staged binaries."""
    posix = PurePosixPath(resolved_path)
    candidates: List[str] = []
    if tool_name == "swaymsg":
        parent = str(posix.parent)
        if parent not in ("/usr/bin", "/bin", "/usr/local/bin"):
            candidates.append(parent)
    elif tool_name == "grim":
        parent = posix.parent
        if parent.name == "bin" and str(parent) not in ("/usr/bin", "/bin", "/usr/local/bin"):
            usr_dir = parent.parent
            candidates.extend((str(usr_dir / "lib64"), str(usr_dir / "lib")))
    return [d for d in candidates if is_dir_fn(d)]


def _expand_home_candidates(
    base_candidates: Sequence[str],
    home_dir: Optional[str],
) -> List[str]:
    ordered: List[str] = []
    seen: Set[str] = set()

    def _add(item: str) -> None:
        if item and item not in seen:
            seen.add(item)
            ordered.append(item)

    for item in base_candidates:
        _add(item)
    if home_dir:
        norm_home = home_dir.rstrip("/")
        if norm_home and norm_home != "/var/home/armada":
            for item in base_candidates:
                if item.startswith("/var/home/armada/"):
                    _add(norm_home + item[len("/var/home/armada"):])
    return ordered


def discover_tool(
    name: str,
    candidates: Sequence[str],
    *,
    explicit: Optional[str] = None,
    home_dir: Optional[str] = None,
    path_env: Optional[str] = None,
    exists_exec_fn: Callable[[str], bool] = is_executable_file,
    which_fn: Callable[..., Optional[str]] = _shutil_which,
    is_dir_fn: Callable[[str], bool] = os.path.isdir,
) -> Dict[str, Any]:
    """Locate an executable in priority order without executing or mutating anything."""
    probed: List[str] = []
    if explicit:
        probed.append(explicit)
        if exists_exec_fn(explicit):
            return {
                "name": name,
                "path": explicit,
                "source": "explicit",
                "probed": probed,
                "extra_lib_dirs": _derive_extra_lib_dirs(name, explicit, is_dir_fn),
            }
        raise MissingToolError(
            "missing_explicit_tool",
            f"explicit {name} binary is missing or not executable: {explicit}",
            details={"tool": name, "probed": probed},
        )

    for cand in _expand_home_candidates(candidates, home_dir):
        probed.append(cand)
        if exists_exec_fn(cand):
            return {
                "name": name,
                "path": cand,
                "source": "candidate",
                "probed": probed,
                "extra_lib_dirs": _derive_extra_lib_dirs(name, cand, is_dir_fn),
            }

    from_path = which_fn(name, path=path_env) if path_env is not None else which_fn(name)
    if from_path:
        probed.append(from_path)
        if exists_exec_fn(from_path):
            return {
                "name": name,
                "path": from_path,
                "source": "PATH",
                "probed": probed,
                "extra_lib_dirs": _derive_extra_lib_dirs(name, from_path, is_dir_fn),
            }

    raise MissingToolError(
        f"missing_{name}",
        f"required tool '{name}' was not found in any standard or Aurora staging path",
        details={"tool": name, "probed": probed},
    )


def discover_required_tools(
    *,
    explicit_swaymsg: Optional[str] = None,
    explicit_grim: Optional[str] = None,
    home_dir: Optional[str] = None,
    path_env: Optional[str] = None,
    exists_exec_fn: Callable[[str], bool] = is_executable_file,
    which_fn: Callable[..., Optional[str]] = _shutil_which,
    is_dir_fn: Callable[[str], bool] = os.path.isdir,
) -> Dict[str, Dict[str, Any]]:
    """Resolve both `swaymsg` and `grim` up front; fail cleanly with 0 side effects if either is absent."""
    resolved: Dict[str, Dict[str, Any]] = {}
    missing: Dict[str, Any] = {}
    specs = (
        ("swaymsg", SWAYMSG_CANDIDATES, explicit_swaymsg),
        ("grim", GRIM_CANDIDATES, explicit_grim),
    )
    for name, cands, explicit in specs:
        try:
            resolved[name] = discover_tool(
                name,
                cands,
                explicit=explicit,
                home_dir=home_dir,
                path_env=path_env,
                exists_exec_fn=exists_exec_fn,
                which_fn=which_fn,
                is_dir_fn=is_dir_fn,
            )
        except MissingToolError as exc:
            missing[name] = exc.details
    if missing:
        names = ", ".join(sorted(missing))
        raise MissingToolError(
            "missing_required_tools",
            f"missing required diagnostic tool(s): {names} (aborted with zero side effects)",
            details={"missing": missing, "resolved": {k: v["path"] for k, v in resolved.items()}},
        )
    return resolved


def build_tool_env(
    base_env: Mapping[str, str],
    resolution: Mapping[str, Any],
    *,
    swaysock: Optional[str] = None,
    wayland_display: Optional[str] = None,
) -> Dict[str, str]:
    """Build an isolated subprocess environment for invoking resolved swaymsg/grim."""
    env = dict(base_env)
    extra_dirs = [d for d in resolution.get("extra_lib_dirs", ()) if d]
    if extra_dirs:
        existing = [p for p in env.get("LD_LIBRARY_PATH", "").split(":") if p]
        merged: List[str] = []
        for entry in extra_dirs + existing:
            if entry not in merged:
                merged.append(entry)
        env["LD_LIBRARY_PATH"] = ":".join(merged)
    if swaysock:
        env["SWAYSOCK"] = swaysock
    if wayland_display:
        env["WAYLAND_DISPLAY"] = wayland_display
    return env


# ---------------------------------------------------------------------------
# Read-only /proc inspection & live Sway discovery (never kills Sway)
# ---------------------------------------------------------------------------


def parse_proc_stat(line: str) -> Dict[str, Any]:
    """Parse `/proc/<pid>/stat` safely even when comm contains spaces or `)`."""
    lparen = line.index("(")
    rparen = line.rindex(")")
    pid = int(line[:lparen].strip())
    comm = line[lparen + 1 : rparen]
    tail = line[rparen + 1 :].split()
    if len(tail) < 20:
        raise ValueError("truncated /proc/<pid>/stat record")
    return {
        "pid": pid,
        "comm": comm,
        "state": tail[0],
        "ppid": int(tail[1]),
        "pgrp": int(tail[2]),
        "session": int(tail[3]),
        "starttime": int(tail[19]),
    }


def parse_proc_environ_bytes(raw: bytes) -> Dict[str, str]:
    """Parse NUL-delimited `/proc/<pid>/environ` bytes into a key->value dictionary."""
    result: Dict[str, str] = {}
    for item in raw.split(b"\x00"):
        if not item or b"=" not in item:
            continue
        k_raw, v_raw = item.split(b"=", 1)
        key = k_raw.decode("utf-8", "replace")
        val = v_raw.decode("utf-8", "replace")
        if key:
            result[key] = val
    return result


def sanitize_environ(env: Mapping[str, str]) -> Dict[str, str]:
    """Redact secret-like environment values while preserving graphics/display/overlay vars."""
    out: Dict[str, str] = {}
    for key in sorted(env):
        if SENSITIVE_KEY_RE.search(key):
            out[key] = "<redacted>"
        else:
            out[key] = env[key]
    return out


class LinuxProcReader:
    """Read-only `/proc` reader for process trees, live Sway identity, and environ snapshots."""

    def __init__(self, proc_root: str = "/proc") -> None:
        self.proc_root = proc_root

    def current_uid(self) -> int:
        if hasattr(os, "geteuid"):
            return int(os.geteuid())
        return 0

    def read_boot_id(self) -> Optional[str]:
        path = os.path.join(self.proc_root, "sys", "kernel", "random", "boot_id")
        try:
            with open(path, "r", encoding="utf-8", errors="replace") as f:
                return f.read(128).strip() or None
        except OSError:
            return None

    def list_pids(self) -> List[int]:
        try:
            entries = os.listdir(self.proc_root)
        except OSError:
            return []
        return sorted(int(e) for e in entries if e.isdigit())

    def read_uid(self, pid: int) -> Optional[int]:
        try:
            return int(os.stat(os.path.join(self.proc_root, str(pid))).st_uid)
        except OSError:
            return None

    def read_stat(self, pid: int) -> Optional[Dict[str, Any]]:
        path = os.path.join(self.proc_root, str(pid), "stat")
        try:
            with open(path, "r", encoding="utf-8", errors="replace") as f:
                return parse_proc_stat(f.read(4096))
        except (OSError, ValueError):
            return None

    def read_exe(self, pid: int) -> Optional[str]:
        try:
            return os.readlink(os.path.join(self.proc_root, str(pid), "exe"))
        except OSError:
            return None

    def read_cmdline(self, pid: int) -> List[str]:
        path = os.path.join(self.proc_root, str(pid), "cmdline")
        try:
            with open(path, "rb") as f:
                raw = f.read(65536)
        except OSError:
            return []
        return [part.decode("utf-8", "replace") for part in raw.split(b"\x00") if part]

    def read_environ(self, pid: int) -> Dict[str, str]:
        path = os.path.join(self.proc_root, str(pid), "environ")
        try:
            with open(path, "rb") as f:
                raw = f.read(MAX_ENVIRON_READ_BYTES)
        except OSError:
            return {}
        return parse_proc_environ_bytes(raw)

    def read_mapped_libs(self, pid: int, substrings: Sequence[str] = ("libwlroots",)) -> List[str]:
        path = os.path.join(self.proc_root, str(pid), "maps")
        found: List[str] = []
        seen: Set[str] = set()
        try:
            with open(path, "r", encoding="utf-8", errors="replace") as f:
                for line in f:
                    parts = line.strip().split(None, 5)
                    if len(parts) < 6:
                        continue
                    mapped = parts[5]
                    low = mapped.lower()
                    if any(sub.lower() in low for sub in substrings) and mapped not in seen:
                        seen.add(mapped)
                        found.append(mapped)
        except OSError:
            return []
        return sorted(found)

    def list_runtime_sockets(self, runtime_dir: str) -> List[str]:
        try:
            entries = sorted(os.listdir(runtime_dir))
        except OSError:
            return []
        return [os.path.join(runtime_dir, name) for name in entries]


def collect_descendant_pids(proc_reader: Any, root_pid: int) -> List[int]:
    """Return `[root_pid, ...descendants]` discovered read-only from `/proc`."""
    children: Dict[int, List[int]] = {}
    for pid in proc_reader.list_pids():
        st = proc_reader.read_stat(pid)
        if st is None:
            continue
        children.setdefault(st["ppid"], []).append(pid)
    seen: Set[int] = set()
    order: List[int] = []
    queue: List[int] = [root_pid]
    while queue:
        cur = queue.pop(0)
        if cur in seen:
            continue
        seen.add(cur)
        order.append(cur)
        for child in sorted(children.get(cur, ())):
            if child not in seen:
                queue.append(child)
    return order


def discover_live_sway(
    proc_reader: Any,
    base_env: Mapping[str, str],
    *,
    preferred_pid: Optional[int] = None,
    explicit_swaysock: Optional[str] = None,
    explicit_wayland_display: Optional[str] = None,
) -> Optional[Dict[str, Any]]:
    """Discover the live Sway compositor read-only without ever signaling or mutating it."""
    uid = proc_reader.current_uid()
    swaysock = explicit_swaysock or base_env.get("SWAYSOCK") or None
    candidate_pids: List[int] = []

    if preferred_pid is not None and preferred_pid > 1:
        candidate_pids.append(preferred_pid)
    if swaysock:
        m = SWAYSOCK_PID_RE.search(swaysock)
        if m:
            sock_pid = int(m.group(1))
            if sock_pid not in candidate_pids:
                candidate_pids.append(sock_pid)

    for pid in proc_reader.list_pids():
        if pid in candidate_pids:
            continue
        proc_uid = proc_reader.read_uid(pid)
        if proc_uid is not None and uid and proc_uid != uid:
            continue
        st = proc_reader.read_stat(pid)
        if st and st.get("comm") == "sway":
            candidate_pids.append(pid)

    for pid in candidate_pids:
        st = proc_reader.read_stat(pid)
        exe = proc_reader.read_exe(pid)
        if not st or (st.get("comm") != "sway" and not (exe and PurePosixPath(exe).name == "sway")):
            continue
        sway_env = proc_reader.read_environ(pid)
        runtime_dir = sway_env.get("XDG_RUNTIME_DIR") or base_env.get("XDG_RUNTIME_DIR") or f"/run/user/{uid}"
        resolved_sock = swaysock or sway_env.get("SWAYSOCK")
        if not resolved_sock:
            expected_sock = f"{runtime_dir.rstrip('/')}/sway-ipc.{uid}.{pid}.sock"
            sockets = proc_reader.list_runtime_sockets(runtime_dir)
            if expected_sock in sockets:
                resolved_sock = expected_sock
            else:
                for entry in sockets:
                    if entry.endswith(f".{pid}.sock") and "sway-ipc." in os.path.basename(entry):
                        resolved_sock = entry
                        break
        resolved_wayland = (
            explicit_wayland_display
            or base_env.get("WAYLAND_DISPLAY")
            or sway_env.get("WAYLAND_DISPLAY")
        )
        if not resolved_wayland:
            for entry in proc_reader.list_runtime_sockets(runtime_dir):
                base = os.path.basename(entry)
                if re.fullmatch(r"wayland-\d+", base):
                    resolved_wayland = base
                    break
        return {
            "pid": pid,
            "starttime": st["starttime"],
            "pgrp": st["pgrp"],
            "session": st["session"],
            "comm": st["comm"],
            "exe": exe,
            "cmdline": proc_reader.read_cmdline(pid),
            "wlroots_libs": proc_reader.read_mapped_libs(pid, ("libwlroots",)),
            "environ": sway_env,
            "swaysock": resolved_sock,
            "wayland_display": resolved_wayland,
            "runtime_dir": runtime_dir,
        }
    return None


def verify_sway_continuity(
    proc_reader: Any,
    before_sway: Optional[Mapping[str, Any]],
    boot_before: Optional[str],
) -> Dict[str, Any]:
    """Verify live Sway PID, starttime, and host boot_id remained completely unchanged."""
    boot_after = proc_reader.read_boot_id()
    if before_sway is None:
        return {
            "checked": False,
            "sway_alive_and_unchanged": False,
            "reason": "no_baseline_sway_identity",
            "boot_before": boot_before,
            "boot_after": boot_after,
        }
    pid = int(before_sway["pid"])
    st_after = proc_reader.read_stat(pid)
    same_pid_and_start = (
        st_after is not None
        and st_after.get("comm") == "sway"
        and st_after.get("starttime") == before_sway["starttime"]
    )
    same_boot = boot_before is None or boot_after == boot_before
    return {
        "checked": True,
        "sway_pid": pid,
        "starttime_before": before_sway["starttime"],
        "starttime_after": st_after.get("starttime") if st_after else None,
        "boot_before": boot_before,
        "boot_after": boot_after,
        "same_boot": same_boot,
        "sway_alive_and_unchanged": bool(same_pid_and_start and same_boot),
    }


# ---------------------------------------------------------------------------
# PNG inspection, Sway IPC client, Grim capture client
# ---------------------------------------------------------------------------


def inspect_png_bytes(data: bytes) -> Dict[str, Any]:
    """Inspect PNG header dimensions and SHA-256 without external dependencies."""
    digest = hashlib.sha256(data).hexdigest()
    valid = (
        24 <= len(data) <= MAX_PNG_BYTES
        and data[:8] == b"\x89PNG\r\n\x1a\n"
        and data[12:16] == b"IHDR"
    )
    width = height = None
    if valid:
        width, height = struct.unpack(">II", data[16:24])
    return {
        "valid_png": valid,
        "width": width,
        "height": height,
        "bytes": len(data),
        "sha256": digest,
    }


def make_synthetic_png(width: int = 1920, height: int = 1080, rgb: Tuple[int, int, int] = (24, 48, 72)) -> bytes:
    """Create a tiny spec-valid PNG in memory (used only by offline --self-test)."""

    def _chunk(tag: bytes, body: bytes) -> bytes:
        crc = zlib.crc32(tag + body) & 0xFFFFFFFF
        return struct.pack(">I", len(body)) + tag + body + struct.pack(">I", crc)

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    row = b"\x00" + bytes(rgb) * width
    # Keep --self-test instant: compress identical rows efficiently.
    raw = row * height
    idat = zlib.compress(raw, level=1)
    return b"\x89PNG\r\n\x1a\n" + _chunk(b"IHDR", ihdr) + _chunk(b"IDAT", idat) + _chunk(b"IEND", b"")


class SwayClient:
    """Read-only + safe fullscreen IPC wrapper around resolved `swaymsg`."""

    def __init__(
        self,
        resolution: Mapping[str, Any],
        base_env: Mapping[str, str],
        *,
        swaysock: Optional[str] = None,
        run_fn: Callable[..., Any] = subprocess.run,
        timeout_s: float = 10.0,
    ) -> None:
        self.resolution = resolution
        self.swaysock = swaysock
        self.env = build_tool_env(base_env, resolution, swaysock=swaysock)
        self.run_fn = run_fn
        self.timeout_s = timeout_s

    def _base_cmd(self) -> List[str]:
        cmd = [str(self.resolution["path"])]
        if self.swaysock:
            cmd.extend(("-s", self.swaysock))
        cmd.append("-r")
        return cmd

    def _invoke(self, extra_args: Sequence[str]) -> Tuple[Any, List[str]]:
        cmd = self._base_cmd() + list(extra_args)
        proc = self.run_fn(
            cmd,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=self.env,
            timeout=self.timeout_s,
            check=False,
        )
        if proc.returncode != 0:
            stderr_text = (proc.stderr or b"").decode("utf-8", "replace").strip()
            code = "swaymsg_rc127" if proc.returncode == 127 else "swaymsg_failed"
            raise DiagError(
                code,
                f"swaymsg exited with rc={proc.returncode}: {stderr_text or 'no stderr'}",
                details={"cmd": cmd, "returncode": proc.returncode, "stderr": stderr_text},
            )
        raw = (proc.stdout or b"").decode("utf-8", "replace")
        try:
            parsed = json.loads(raw) if raw.strip() else None
        except ValueError as exc:
            raise DiagError(
                "swaymsg_invalid_json",
                f"swaymsg returned non-JSON output: {exc}",
                details={"cmd": cmd, "stdout_prefix": raw[:256]},
            ) from exc
        return parsed, cmd

    def get_tree(self) -> Dict[str, Any]:
        parsed, _ = self._invoke(["-t", "get_tree"])
        if not isinstance(parsed, dict):
            raise DiagError("swaymsg_invalid_tree", "swaymsg -t get_tree did not return a JSON object")
        return parsed

    def get_outputs(self) -> List[Dict[str, Any]]:
        parsed, _ = self._invoke(["-t", "get_outputs"])
        if not isinstance(parsed, list):
            raise DiagError("swaymsg_invalid_outputs", "swaymsg -t get_outputs did not return a JSON list")
        return [item for item in parsed if isinstance(item, dict)]

    def run_safe_command(self, criteria_command: str) -> Dict[str, Any]:
        """Run a validated non-destructive Sway command (never exit/kill/reload)."""
        if FORBIDDEN_SWAYMSG_TOKEN_RE.search(criteria_command):
            raise SafetyError(
                "forbidden_swaymsg_command",
                f"refusing destructive swaymsg command: {criteria_command!r}",
            )
        parsed, cmd = self._invoke(["--", criteria_command])
        receipts = parsed if isinstance(parsed, list) else []
        ok = bool(receipts) and all(isinstance(r, dict) and r.get("success") is True for r in receipts)
        return {"cmd": cmd, "command": criteria_command, "success": ok, "receipts": receipts}

    def focus_and_fullscreen(self, con_id: int, enable: bool) -> Dict[str, Any]:
        if type(con_id) is not int or con_id <= 0:
            raise SafetyError("invalid_con_id", f"invalid Sway container id: {con_id!r}")
        focus_res = self.run_safe_command(f"[con_id={con_id}] focus")
        mode = "enable" if enable else "disable"
        fs_res = self.run_safe_command(f"[con_id={con_id}] fullscreen {mode}")
        return {
            "con_id": con_id,
            "enable": enable,
            "focus": focus_res,
            "fullscreen": fs_res,
            "success": bool(focus_res["success"] and fs_res["success"]),
        }


class GrimClient:
    """Screenshot capture client invoking resolved `grim` and piping PNG to confined TmpOutputDir."""

    def __init__(
        self,
        resolution: Mapping[str, Any],
        base_env: Mapping[str, str],
        *,
        wayland_display: Optional[str] = None,
        run_fn: Callable[..., Any] = subprocess.run,
        timeout_s: float = 12.0,
    ) -> None:
        self.resolution = resolution
        self.wayland_display = wayland_display
        self.env = build_tool_env(base_env, resolution, wayland_display=wayland_display)
        self.run_fn = run_fn
        self.timeout_s = timeout_s

    def capture_to(self, out_dir: TmpOutputDir, filename: str, output_name: Optional[str]) -> Dict[str, Any]:
        attempts: List[List[str]] = []
        if output_name:
            attempts.append([str(self.resolution["path"]), "-t", "png", "-o", output_name, "-"])
        attempts.append([str(self.resolution["path"]), "-t", "png", "-"])

        last_err: Optional[Dict[str, Any]] = None
        for idx, cmd in enumerate(attempts):
            proc = self.run_fn(
                cmd,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                env=self.env,
                timeout=self.timeout_s,
                check=False,
            )
            if proc.returncode == 0 and proc.stdout:
                info = inspect_png_bytes(proc.stdout)
                if info["valid_png"]:
                    saved = out_dir.write_bytes(filename, proc.stdout)
                    return {
                        "ok": True,
                        "path": saved,
                        "filename": filename,
                        "cmd": cmd,
                        "used_output_flag": bool(output_name and idx == 0),
                        "output_name": output_name if (output_name and idx == 0) else None,
                        **info,
                    }
                last_err = {
                    "cmd": cmd,
                    "returncode": proc.returncode,
                    "error": "grim output was not a valid PNG",
                    "bytes": len(proc.stdout),
                }
            else:
                stderr_text = (proc.stderr or b"").decode("utf-8", "replace").strip()
                last_err = {
                    "cmd": cmd,
                    "returncode": proc.returncode,
                    "stderr": stderr_text,
                }
        return {"ok": False, "filename": filename, "error": last_err}


# ---------------------------------------------------------------------------
# Sway window tree extraction & UBWC stride alignment inspection
# ---------------------------------------------------------------------------


def extract_sway_windows(tree: Mapping[str, Any]) -> List[Dict[str, Any]]:
    """Flatten all client window nodes from `swaymsg -t get_tree` with output/workspace/layout metadata."""
    windows: List[Dict[str, Any]] = []

    def _walk(
        node: Mapping[str, Any],
        output_name: Optional[str],
        workspace_name: Optional[str],
        parent_layout: Optional[str],
    ) -> None:
        node_type = node.get("type")
        cur_output = node.get("name") if node_type == "output" else output_name
        cur_workspace = node.get("name") if node_type == "workspace" else workspace_name
        child_nodes = node.get("nodes") or []
        floating_nodes = node.get("floating_nodes") or []
        pid = node.get("pid")
        is_window = (
            node_type in ("con", "floating_con")
            and not child_nodes
            and not floating_nodes
            and (
                (isinstance(pid, int) and pid > 0)
                or node.get("app_id") is not None
                or isinstance(node.get("window"), int)
            )
        )
        if is_window:
            wprops = node.get("window_properties") if isinstance(node.get("window_properties"), dict) else {}
            windows.append(
                {
                    "con_id": node.get("id"),
                    "pid": pid,
                    "name": node.get("name"),
                    "app_id": node.get("app_id"),
                    "shell": node.get("shell"),
                    "window_class": wprops.get("class"),
                    "window_instance": wprops.get("instance"),
                    "rect": node.get("rect"),
                    "window_rect": node.get("window_rect"),
                    "deco_rect": node.get("deco_rect"),
                    "fullscreen_mode": node.get("fullscreen_mode"),
                    "floating": node.get("floating"),
                    "focused": bool(node.get("focused")),
                    "visible": bool(node.get("visible")),
                    "output": cur_output,
                    "workspace": cur_workspace,
                    "parent_layout": parent_layout,
                }
            )
            return

        next_layout = node.get("layout") if isinstance(node.get("layout"), str) else parent_layout
        for child in child_nodes:
            if isinstance(child, Mapping):
                _walk(child, cur_output, cur_workspace, next_layout)
        for child in floating_nodes:
            if isinstance(child, Mapping):
                _walk(child, cur_output, cur_workspace, next_layout)

    _walk(tree, None, None, None)
    return windows


def select_active_output_name(
    outputs: Sequence[Mapping[str, Any]],
    explicit_output: Optional[str] = None,
) -> Optional[str]:
    """Select active Sway output name (explicit override -> focused active -> DSI-1 -> first active)."""
    if explicit_output:
        return explicit_output
    active = [o for o in outputs if o.get("active") is True and isinstance(o.get("name"), str)]
    for out in active:
        if out.get("focused") is True:
            return str(out["name"])
    for out in active:
        if out.get("name") == "DSI-1":
            return "DSI-1"
    if active:
        return str(active[0]["name"])
    return None


def match_sample_windows(
    windows: Sequence[Mapping[str, Any]],
    descendant_pids: Iterable[int],
    pre_con_ids: Set[int],
) -> List[Dict[str, Any]]:
    """Match generic sample windows by process tree PID or newly created Sway con_id."""
    pid_set = set(descendant_pids)
    matched: List[Dict[str, Any]] = []
    for win in windows:
        cid = win.get("con_id")
        pid = win.get("pid")
        by_pid = isinstance(pid, int) and pid in pid_set
        by_new = isinstance(cid, int) and cid not in pre_con_ids
        if by_pid or by_new:
            item = dict(win)
            item["matched_by"] = "pid_tree+new_con_id" if (by_pid and by_new) else ("pid_tree" if by_pid else "new_con_id")
            matched.append(item)
    return matched


def select_primary_window(matched_windows: Sequence[Mapping[str, Any]]) -> Optional[Dict[str, Any]]:
    """Choose the primary window for Case 1 fullscreen test (focused -> largest visible -> first)."""
    if not matched_windows:
        return None

    def _score(win: Mapping[str, Any]) -> Tuple[int, int, int]:
        rect = win.get("rect") if isinstance(win.get("rect"), Mapping) else {}
        w = int(rect.get("width") or 0)
        h = int(rect.get("height") or 0)
        return (
            1 if win.get("focused") else 0,
            1 if win.get("visible") else 0,
            w * h,
        )

    return dict(max(matched_windows, key=_score))


def compute_ubwc_alignment(rect: Optional[Mapping[str, Any]]) -> Dict[str, Any]:
    """Compute stride/tiling alignment metrics relevant to Adreno UBWC on 1920x1080 outputs."""
    if not isinstance(rect, Mapping):
        return {
            "width": None,
            "height": None,
            "is_1920x1080": False,
            "width_mod_64": None,
            "width_mod_128": None,
            "width_mod_256": None,
            "height_mod_16": None,
            "height_mod_32": None,
            "aligned_64px_width": False,
        }
    w = int(rect.get("width") or 0)
    h = int(rect.get("height") or 0)
    return {
        "width": w,
        "height": h,
        "x": int(rect.get("x") or 0),
        "y": int(rect.get("y") or 0),
        "is_1920x1080": bool(w == 1920 and h == 1080),
        "is_subwindow_of_1080p": bool((0 < w < 1920) or (0 < h < 1080)),
        "width_mod_64": w % 64 if w > 0 else None,
        "width_mod_128": w % 128 if w > 0 else None,
        "width_mod_256": w % 256 if w > 0 else None,
        "height_mod_16": h % 16 if h > 0 else None,
        "height_mod_32": h % 32 if h > 0 else None,
        "aligned_64px_width": bool(w > 0 and w % 64 == 0),
    }


# ---------------------------------------------------------------------------
# Case 2 (strip vk_overlay) & Case 3 (Sway audit + TU_DEBUG=noubwc) helpers
# ---------------------------------------------------------------------------


def build_strip_vk_overlay_env(base_env: Mapping[str, str]) -> Tuple[Dict[str, str], Dict[str, Any]]:
    """Return a clean child env with all vk_overlay injection stripped and disabled."""
    env = dict(base_env)
    removed_keys: List[str] = []
    filtered_keys: Dict[str, Dict[str, Any]] = {}

    for key in VK_OVERLAY_STRIP_EXACT_KEYS:
        if key in env:
            env.pop(key, None)
            removed_keys.append(key)

    for key in VK_OVERLAY_FILTER_PATH_KEYS:
        raw = env.get(key)
        if not raw:
            continue
        sep = ":" if ":" in raw or key != "LD_PRELOAD" else (" " if " " in raw else ":")
        entries = [part for part in raw.split(sep) if part]
        kept: List[str] = []
        dropped: List[str] = []
        for entry in entries:
            low = entry.lower()
            if any(pat in low for pat in VK_OVERLAY_ENTRY_PATTERNS):
                dropped.append(entry)
            else:
                kept.append(entry)
        if dropped:
            filtered_keys[key] = {"dropped": dropped, "kept": kept}
            if kept:
                env[key] = sep.join(kept)
            else:
                env.pop(key, None)
                removed_keys.append(key)

    for key, val in VK_OVERLAY_FORCE_DISABLE_ENV.items():
        env[key] = val

    return env, {
        "removed_keys": sorted(set(removed_keys)),
        "filtered_keys": filtered_keys,
        "set_keys": dict(VK_OVERLAY_FORCE_DISABLE_ENV),
    }


def verify_strip_vk_overlay_applied(proc_env: Mapping[str, str]) -> Dict[str, Any]:
    """Verify `/proc/<pid>/environ` confirms vk_overlay is stripped and disabled."""
    residual_exact = [k for k in VK_OVERLAY_STRIP_EXACT_KEYS if k in proc_env]
    residual_entries: Dict[str, List[str]] = {}
    for key in VK_OVERLAY_FILTER_PATH_KEYS:
        raw = proc_env.get(key, "")
        if not raw:
            continue
        hits = [
            part
            for part in re.split(r"[:\s]+", raw)
            if part and any(pat in part.lower() for pat in VK_OVERLAY_ENTRY_PATTERNS)
        ]
        if hits:
            residual_entries[key] = hits
    disable_flags_ok = all(proc_env.get(k) == v for k, v in VK_OVERLAY_FORCE_DISABLE_ENV.items())
    return {
        "verified": bool(not residual_exact and not residual_entries and disable_flags_ok),
        "residual_exact_keys": residual_exact,
        "residual_path_entries": residual_entries,
        "disable_flags_ok": disable_flags_ok,
    }


def build_tu_debug_noubwc_env(base_env: Mapping[str, str]) -> Tuple[Dict[str, str], Dict[str, Any]]:
    """Return a clean child env with `TU_DEBUG` including `noubwc` (single-process only)."""
    env = dict(base_env)
    prev = env.get("TU_DEBUG", "")
    tokens = [tok.strip() for tok in prev.split(",") if tok.strip()]
    has_noubwc = any(tok.lower() == "noubwc" for tok in tokens)
    if not has_noubwc:
        tokens.append("noubwc")
    applied = ",".join(tokens)
    env["TU_DEBUG"] = applied
    return env, {
        "previous_tu_debug": prev if prev else None,
        "applied_tu_debug": applied,
        "already_present": has_noubwc,
    }


def verify_tu_debug_noubwc_applied(proc_env: Mapping[str, str]) -> Dict[str, Any]:
    """Verify `/proc/<pid>/environ` has `noubwc` enabled in `TU_DEBUG`."""
    raw = proc_env.get("TU_DEBUG", "")
    tokens = [tok.strip() for tok in raw.split(",") if tok.strip()]
    active = any(tok.lower() == "noubwc" for tok in tokens)
    return {
        "verified": active,
        "tu_debug": raw if raw else None,
        "tokens": tokens,
    }


def audit_live_sway_environment(
    sway_identity: Optional[Mapping[str, Any]],
    outputs: Sequence[Mapping[str, Any]],
) -> Dict[str, Any]:
    """Read-only audit of live Sway WLR_RENDERER, WLR_DRM_NO_MODIFIERS, wlroots binary, and output state."""
    if sway_identity is None:
        return {
            "available": False,
            "sway_pid": None,
            "wlr_renderer": None,
            "wlr_drm_no_modifiers": None,
            "audited_env": {},
            "outputs_summary": [],
            "note": "live Sway process was not discovered",
        }
    sway_env = sway_identity.get("environ") or {}
    audited_env = {
        key: ("<redacted>" if SENSITIVE_KEY_RE.search(key) else sway_env.get(key))
        for key in SWAY_AUDIT_ENV_KEYS
    }
    outputs_summary = []
    for out in outputs:
        mode = out.get("current_mode") if isinstance(out.get("current_mode"), Mapping) else {}
        outputs_summary.append(
            {
                "name": out.get("name"),
                "active": out.get("active"),
                "focused": out.get("focused"),
                "transform": out.get("transform"),
                "scale": out.get("scale"),
                "adaptive_sync_status": out.get("adaptive_sync_status"),
                "max_render_time": out.get("max_render_time"),
                "mode_width": mode.get("width"),
                "mode_height": mode.get("height"),
                "mode_refresh_mhz": mode.get("refresh"),
                "rect": out.get("rect"),
            }
        )
    wlr_renderer = sway_env.get("WLR_RENDERER")
    wlr_no_mod = sway_env.get("WLR_DRM_NO_MODIFIERS")
    return {
        "available": True,
        "sway_pid": sway_identity.get("pid"),
        "sway_starttime": sway_identity.get("starttime"),
        "sway_exe": sway_identity.get("exe"),
        "wlroots_libs": list(sway_identity.get("wlroots_libs") or []),
        "wlr_renderer": wlr_renderer,
        "wlr_drm_no_modifiers": wlr_no_mod,
        "wlr_drm_no_modifiers_enabled": str(wlr_no_mod or "").strip().lower() in ("1", "true", "yes"),
        "audited_env": audited_env,
        "outputs_summary": outputs_summary,
        "live_sway_untouched": True,
        "note": (
            "Live Sway was audited strictly read-only (never killed or restarted). "
            "WLR_DRM_NO_MODIFIERS is recorded from /proc/<sway_pid>/environ while client UBWC "
            "disablement is probed via an isolated child with TU_DEBUG=noubwc."
        ),
    }


# ---------------------------------------------------------------------------
# Case 4: Read-only extraction of official Gamescope environment comparison table
# ---------------------------------------------------------------------------


def _strip_shell_quotes(val: str) -> str:
    val = val.strip()
    if len(val) >= 2 and val[0] == val[-1] and val[0] in ("'", '"'):
        return val[1:-1]
    # Trim trailing inline shell comment when unquoted.
    in_single = False
    in_double = False
    for idx, ch in enumerate(val):
        if ch == "'" and not in_double:
            in_single = not in_single
        elif ch == '"' and not in_single:
            in_double = not in_double
        elif ch == "#" and not in_single and not in_double and (idx == 0 or val[idx - 1].isspace()):
            return val[:idx].strip()
    return val


def extract_env_assignments(text: str, source_path: str) -> Tuple[List[Dict[str, Any]], List[str]]:
    """Extract environment variable assignments and gamescope flags from a read-only text file."""
    assignments: List[Dict[str, Any]] = []
    gamescope_flags: List[str] = []
    seen_flags: Set[str] = set()

    for lineno, raw_line in enumerate(text.splitlines(), 1):
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue

        # Systemd unit Environment=... lines
        if line.startswith("Environment="):
            body = line[len("Environment=") :].strip()
            try:
                tokens = shlex.split(body, comments=False, posix=True)
            except ValueError:
                tokens = body.split()
            for tok in tokens:
                if "=" in tok:
                    k, v = tok.split("=", 1)
                    if ENV_NAME_RE.fullmatch(k):
                        assignments.append(
                            {
                                "key": k,
                                "value": "<redacted>" if SENSITIVE_KEY_RE.search(k) else v,
                                "source": source_path,
                                "line": lineno,
                                "syntax": "systemd_environment",
                            }
                        )
            continue

        # Desktop entry Exec=env KEY=VAL ... lines
        if line.startswith("Exec="):
            body = line[len("Exec=") :].strip()
            try:
                tokens = shlex.split(body, comments=False, posix=True)
            except ValueError:
                tokens = body.split()
            for idx, tok in enumerate(tokens):
                if tok == "env":
                    continue
                if "=" in tok and not tok.startswith("-"):
                    k, v = tok.split("=", 1)
                    if ENV_NAME_RE.fullmatch(k):
                        assignments.append(
                            {
                                "key": k,
                                "value": "<redacted>" if SENSITIVE_KEY_RE.search(k) else v,
                                "source": source_path,
                                "line": lineno,
                                "syntax": "desktop_exec",
                            }
                        )
                elif idx > 0 and any("gamescope" in t for t in tokens[:idx]) and tok.startswith("-"):
                    if tok not in seen_flags:
                        seen_flags.add(tok)
                        gamescope_flags.append(tok)
            continue

        # Shell export KEY=VAL or plain KEY=VAL
        match = SHELL_ASSIGN_RE.match(line)
        if match:
            key, val_raw = match.group(1), match.group(2)
            # Skip shell array or function definitions and noisy script internals.
            if val_raw.startswith("(") or val_raw.endswith("{"):
                continue
            val = _strip_shell_quotes(val_raw)
            assignments.append(
                {
                    "key": key,
                    "value": "<redacted>" if SENSITIVE_KEY_RE.search(key) else val,
                    "source": source_path,
                    "line": lineno,
                    "syntax": "shell_export" if line.startswith("export ") else "shell_assign",
                }
            )

        # Capture gamescope CLI flags from session scripts when present.
        if "gamescope" in line and "--" in line:
            for flag in re.findall(r"--[a-z0-9][a-z0-9-]{1,40}", line):
                if flag not in seen_flags:
                    seen_flags.add(flag)
                    gamescope_flags.append(flag)

    return assignments, gamescope_flags


def _classify_env_key(key: str) -> str:
    if key.startswith("WLR_"):
        return "compositor_wlr"
    if key.startswith(("TU_", "MESA_", "VK_", "RADV_", "AMD_", "DRI_", "EGL_", "LIBGL_")) or key == "FORCE_VK_DEVICE":
        return "vulkan_turnip_mesa"
    if "GAMESCOPE" in key or key in ("ENABLE_HDR_WSI", "DXVK_HDR"):
        return "gamescope_wsi"
    if key in ("WAYLAND_DISPLAY", "DISPLAY", "SWAYSOCK", "XDG_SESSION_TYPE", "XDG_CURRENT_DESKTOP") or key.startswith(
        "XWAYLAND"
    ):
        return "display_wayland_x11"
    if "OVERLAY" in key or key == "LD_PRELOAD":
        return "overlay"
    if key.startswith(("SDL_", "QT_", "GDK_", "PROTON_", "WINE", "DXVK_", "VKD3D_", "STEAM_", "MANGOHUD")):
        return "toolkit_sdl_proton"
    return "other"


_CATEGORY_ORDER = {
    "compositor_wlr": 0,
    "vulkan_turnip_mesa": 1,
    "gamescope_wsi": 2,
    "display_wayland_x11": 3,
    "overlay": 4,
    "toolkit_sdl_proton": 5,
    "other": 6,
}


def collect_gamescope_readonly_sources(
    extra_sources: Sequence[str] = (),
    *,
    default_sources: Sequence[str] = GAMESCOPE_READONLY_SOURCES,
    env_d_dirs: Sequence[str] = GAMESCOPE_ENV_D_DIRS,
    read_file_fn: Optional[Callable[[str], Optional[str]]] = None,
    list_dir_fn: Callable[[str], List[str]] = os.listdir,
) -> Dict[str, Any]:
    """Read-only scan of official Gamescope session files (never modifies anything)."""
    candidate_paths: List[str] = []
    seen: Set[str] = set()

    def _add(p: str) -> None:
        if p and p not in seen:
            seen.add(p)
            candidate_paths.append(p)

    for p in default_sources:
        _add(p)
    for d in env_d_dirs:
        try:
            entries = sorted(list_dir_fn(d))
        except OSError:
            entries = []
        for entry in entries:
            if entry.endswith(".conf") and GAMESCOPE_ENV_D_FILTER_RE.search(entry):
                _add(f"{d.rstrip('/')}/{entry}")
    for p in extra_sources:
        _add(p)

    def _default_read(path_str: str) -> Optional[str]:
        try:
            st = os.stat(path_str)
            if not stat.S_ISREG(st.st_mode):
                return None
            with open(path_str, "rb") as f:
                raw = f.read(MAX_TEXT_READ_BYTES + 1)
        except OSError:
            return None
        if len(raw) > MAX_TEXT_READ_BYTES or b"\x00" in raw:
            return None
        return raw.decode("utf-8", "replace")

    reader = read_file_fn or _default_read
    found_sources: List[str] = []
    missing_sources: List[str] = []
    all_assignments: List[Dict[str, Any]] = []
    all_flags: List[str] = []
    seen_flags: Set[str] = set()

    for path_str in candidate_paths:
        text = reader(path_str)
        if text is None:
            missing_sources.append(path_str)
            continue
        found_sources.append(path_str)
        parsed, flags = extract_env_assignments(text, path_str)
        all_assignments.extend(parsed)
        for fl in flags:
            if fl not in seen_flags:
                seen_flags.add(fl)
                all_flags.append(fl)

    by_key: Dict[str, List[Dict[str, Any]]] = {}
    for row in all_assignments:
        by_key.setdefault(row["key"], []).append(row)

    return {
        "sources_found": found_sources,
        "sources_missing": missing_sources,
        "env_by_key": by_key,
        "gamescope_flags": all_flags,
    }


def build_env_comparison_table(
    gamescope_data: Mapping[str, Any],
    sway_env: Mapping[str, str],
    sample_env: Mapping[str, str],
) -> List[Dict[str, Any]]:
    """Build a categorized side-by-side comparison table: Official Gamescope vs Live Sway vs Sample."""
    gs_map: Mapping[str, List[Dict[str, Any]]] = gamescope_data.get("env_by_key") or {}
    clean_sway = sanitize_environ(sway_env)
    clean_sample = sanitize_environ(sample_env)

    focus_keys: Set[str] = set(gs_map.keys()) | set(SWAY_AUDIT_ENV_KEYS)
    for key in set(clean_sway.keys()) | set(clean_sample.keys()):
        if _classify_env_key(key) != "other":
            focus_keys.add(key)

    rows: List[Dict[str, Any]] = []
    for key in focus_keys:
        gs_entries = list(gs_map.get(key) or ())
        gs_values = []
        for entry in gs_entries:
            val = entry["value"]
            if val not in gs_values:
                gs_values.append(val)
        sway_val = clean_sway.get(key)
        sample_val = clean_sample.get(key)

        if gs_values and sway_val is None and sample_val is None:
            status = "gamescope_only"
        elif not gs_values and (sway_val is not None or sample_val is not None):
            status = "sway_or_sample_only"
        elif gs_values and (sway_val in gs_values or sample_val in gs_values):
            status = "match" if (sway_val in gs_values and sample_val in gs_values) else "partial_match"
        elif not gs_values and sway_val is None and sample_val is None:
            status = "unset_everywhere"
        else:
            status = "mismatch"

        rows.append(
            {
                "key": key,
                "category": _classify_env_key(key),
                "gamescope_values": gs_values,
                "gamescope_sources": [f"{e['source']}:{e['line']}" for e in gs_entries],
                "sway_live_value": sway_val,
                "sample_baseline_value": sample_val,
                "status": status,
            }
        )

    rows.sort(key=lambda r: (_CATEGORY_ORDER.get(r["category"], 99), r["key"]))
    return rows


def render_env_comparison_markdown(
    rows: Sequence[Mapping[str, Any]],
    gamescope_data: Mapping[str, Any],
) -> str:
    """Render Case 4 environment comparison table as readable Markdown."""

    def _cell(value: Any) -> str:
        if value is None or value == []:
            return "_(unset)_"
        if isinstance(value, list):
            text = " / ".join(str(v) for v in value)
        else:
            text = str(value)
        return "`" + text.replace("|", "\\|").replace("`", "'") + "`"

    lines = [
        "# Case 4: Official Gamescope vs Live Sway vs Sample Environment Comparison",
        "",
        f"- Read-only Gamescope sources found: `{len(gamescope_data.get('sources_found') or [])}`",
        f"- Gamescope flags observed: `{', '.join(gamescope_data.get('gamescope_flags') or []) or 'none'}`",
        "",
        "| Key | Category | Official Gamescope | Live Sway | Sample Baseline | Status |",
        "| --- | --- | --- | --- | --- | --- |",
    ]
    for row in rows:
        if row["status"] == "unset_everywhere":
            continue
        lines.append(
            f"| `{row['key']}` | `{row['category']}` | {_cell(row['gamescope_values'])} "
            f"| {_cell(row['sway_live_value'])} | {_cell(row['sample_baseline_value'])} | `{row['status']}` |"
        )
    lines.append("")
    return "\n".join(lines)


# ---------------------------------------------------------------------------
# Safe spawned-sample lifecycle (strictly isolated from live Sway)
# ---------------------------------------------------------------------------


def terminate_spawned_sample(
    proc: Any,
    sway_identity: Optional[Mapping[str, Any]],
    *,
    grace_sec: float = 3.0,
    killpg_fn: Optional[Callable[[int, int], None]] = None,
    getpgid_fn: Optional[Callable[[int], int]] = None,
) -> Dict[str, Any]:
    """Safely terminate ONLY the sample subprocess spawned by this tool; NEVER signal Sway."""
    pid = getattr(proc, "pid", None)
    sway_pid = int(sway_identity["pid"]) if sway_identity and sway_identity.get("pid") else None
    sway_pgrp = int(sway_identity["pgrp"]) if sway_identity and sway_identity.get("pgrp") else None

    if not isinstance(pid, int) or pid <= 1 or pid == os.getpid():
        raise SafetyError("invalid_child_pid", f"refusing to terminate unsafe pid: {pid!r}")
    if sway_pid is not None and pid == sway_pid:
        raise SafetyError("refuse_signal_sway", f"HARD GUARD: refusing to signal live Sway pid={sway_pid}")

    already = proc.poll()
    if already is not None:
        return {"pid": pid, "already_exited": True, "returncode": already, "signal_used": None}

    signal_used = "SIGTERM"
    used_pgid = False
    if os.name == "posix":
        _getpgid = getpgid_fn or os.getpgid
        _killpg = killpg_fn or os.killpg
        try:
            child_pgid = _getpgid(pid)
            own_pgid = _getpgid(os.getpid())
        except OSError:
            child_pgid = -1
            own_pgid = -1
        if (
            child_pgid == pid
            and child_pgid > 1
            and child_pgid != own_pgid
            and (sway_pgrp is None or child_pgid != sway_pgrp)
            and (sway_pid is None or child_pgid != sway_pid)
        ):
            try:
                _killpg(child_pgid, signal.SIGTERM)
                used_pgid = True
            except ProcessLookupError:
                pass
        if not used_pgid:
            proc.terminate()
    else:
        proc.terminate()

    try:
        rc = proc.wait(timeout=grace_sec)
        return {"pid": pid, "already_exited": False, "returncode": rc, "signal_used": signal_used, "pgid": used_pgid}
    except subprocess.TimeoutExpired:
        signal_used = "SIGKILL"
        if used_pgid and os.name == "posix":
            _killpg = killpg_fn or os.killpg
            try:
                _killpg(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        else:
            proc.kill()
        rc = proc.wait(timeout=5.0)
        return {"pid": pid, "already_exited": False, "returncode": rc, "signal_used": signal_used, "pgid": used_pgid}


def wait_for_sample_windows(
    sway_client: SwayClient,
    proc_reader: Any,
    proc: Any,
    pre_con_ids: Set[int],
    *,
    window_wait_sec: float,
    settle_sec: float,
    sleep_fn: Callable[[float], None] = time.sleep,
    monotonic_fn: Callable[[], float] = time.monotonic,
) -> Tuple[Dict[str, Any], List[Dict[str, Any]], List[int]]:
    """Poll Sway tree until sample window(s) appear or deadline elapses, then settle."""
    deadline = monotonic_fn() + max(0.0, window_wait_sec)
    tree = sway_client.get_tree()
    descendants = collect_descendant_pids(proc_reader, proc.pid)
    matched = match_sample_windows(extract_sway_windows(tree), descendants, pre_con_ids)

    while not matched and monotonic_fn() < deadline:
        if proc.poll() is not None:
            break
        remaining = deadline - monotonic_fn()
        if remaining <= 0:
            break
        sleep_fn(min(0.25, remaining))
        tree = sway_client.get_tree()
        descendants = collect_descendant_pids(proc_reader, proc.pid)
        matched = match_sample_windows(extract_sway_windows(tree), descendants, pre_con_ids)

    if settle_sec > 0 and proc.poll() is None:
        sleep_fn(settle_sec)
        tree = sway_client.get_tree()
        descendants = collect_descendant_pids(proc_reader, proc.pid)
        matched = match_sample_windows(extract_sway_windows(tree), descendants, pre_con_ids)

    return tree, matched, descendants


def snapshot_sample_environs(
    proc_reader: Any,
    root_pid: int,
    matched_windows: Sequence[Mapping[str, Any]],
) -> Dict[str, Dict[str, str]]:
    """Read-only sanitized `/proc/<pid>/environ` snapshots for root sample PID and window PIDs."""
    pids: List[int] = [root_pid]
    for win in matched_windows:
        wpid = win.get("pid")
        if isinstance(wpid, int) and wpid > 0 and wpid not in pids:
            pids.append(wpid)
    snapshots: Dict[str, Dict[str, str]] = {}
    for pid in pids:
        env_map = proc_reader.read_environ(pid)
        if env_map:
            snapshots[str(pid)] = sanitize_environ(env_map)
    return snapshots


# ---------------------------------------------------------------------------
# Main 4-case diagnostic orchestrator
# ---------------------------------------------------------------------------


def render_summary_markdown(report: Mapping[str, Any]) -> str:
    """Render concise human-readable diagnostic report written inside `/tmp/agy-sway-multiwin-diag-<ts>/`."""
    c1 = report.get("cases", {}).get("case1_fullscreen_1920x1080") or {}
    c2 = report.get("cases", {}).get("case2_strip_vk_overlay") or {}
    c3 = report.get("cases", {}).get("case3_sway_audit_and_noubwc") or {}
    c4 = report.get("cases", {}).get("case4_gamescope_env_table") or {}
    cont = report.get("sway_continuity") or {}
    sway_audit = c3.get("sway_audit") or {}

    lines = [
        f"# {DIAG_ID} Diagnostic Report",
        "",
        f"- Output dir: `{report.get('output_dir')}`",
        f"- Sample executable: `{report.get('sample_exec')}`",
        f"- Sway continuity intact: `{cont.get('sway_alive_and_unchanged')}` (PID `{cont.get('sway_pid')}`)",
        f"- Tools: `swaymsg={report.get('tools', {}).get('swaymsg', {}).get('path')}`, "
        f"`grim={report.get('tools', {}).get('grim', {}).get('path')}`",
        "",
        "## Cases",
        f"1. **Case 1 (Fullscreen 1920x1080 UBWC Stride)**: status=`{c1.get('status')}`, "
        f"before=`{(c1.get('alignment_before') or {}).get('width')}x{(c1.get('alignment_before') or {}).get('height')}`, "
        f"after=`{(c1.get('alignment_after') or {}).get('width')}x{(c1.get('alignment_after') or {}).get('height')}`, "
        f"matched_1920x1080=`{c1.get('matched_1920x1080')}`",
        f"2. **Case 2 (Strip vk_overlay)**: status=`{c2.get('status')}`, "
        f"verified_stripped=`{(c2.get('env_verification') or {}).get('verified')}`",
        f"3. **Case 3 (Live Sway Audit + TU_DEBUG=noubwc)**: "
        f"WLR_RENDERER=`{sway_audit.get('wlr_renderer')}`, "
        f"WLR_DRM_NO_MODIFIERS=`{sway_audit.get('wlr_drm_no_modifiers')}`, "
        f"noubwc_status=`{(c3.get('tu_debug_noubwc_probe') or {}).get('status')}`, "
        f"noubwc_verified=`{((c3.get('tu_debug_noubwc_probe') or {}).get('env_verification') or {}).get('verified')}`",
        f"4. **Case 4 (Official Gamescope Env Table)**: "
        f"sources_found=`{len((c4.get('sources_found') or []))}`, "
        f"table_rows=`{len((c4.get('comparison_table') or []))}`, "
        f"markdown=`{c4.get('markdown_path')}`",
        "",
    ]
    return "\n".join(lines)


def run_diagnostic(
    *,
    sample_exec: Optional[str],
    sample_args: Sequence[str] = (),
    sample_cwd: Optional[str] = None,
    output_name: Optional[str] = None,
    out_dir_path: Optional[str] = None,
    explicit_swaymsg: Optional[str] = None,
    explicit_grim: Optional[str] = None,
    explicit_swaysock: Optional[str] = None,
    explicit_wayland_display: Optional[str] = None,
    preferred_sway_pid: Optional[int] = None,
    settle_sec: float = 2.0,
    window_wait_sec: float = 10.0,
    teardown_grace_sec: float = 3.0,
    extra_gamescope_sources: Sequence[str] = (),
    audit_only: bool = False,
    base_env: Optional[Mapping[str, str]] = None,
    proc_reader: Optional[Any] = None,
    exists_exec_fn: Callable[[str], bool] = is_executable_file,
    which_fn: Callable[..., Optional[str]] = _shutil_which,
    is_dir_fn: Callable[[str], bool] = os.path.isdir,
    run_fn: Callable[..., Any] = subprocess.run,
    popen_fn: Callable[..., Any] = subprocess.Popen,
    sleep_fn: Callable[[float], None] = time.sleep,
    monotonic_fn: Callable[[], float] = time.monotonic,
    read_file_fn: Optional[Callable[[str], Optional[str]]] = None,
    list_dir_fn: Callable[[str], List[str]] = os.listdir,
    out_dir_factory: Callable[[str], TmpOutputDir] = TmpOutputDir,
) -> Dict[str, Any]:
    """Execute the full safe diagnostic flow; preflight failures perform zero side effects."""
    if not (math.isfinite(settle_sec) and 0.0 <= settle_sec <= 60.0):
        raise PreflightError("invalid_settle_sec", "settle_sec must be within 0..60")
    if not (math.isfinite(window_wait_sec) and 0.0 <= window_wait_sec <= 120.0):
        raise PreflightError("invalid_window_wait_sec", "window_wait_sec must be within 0..120")
    if not (math.isfinite(teardown_grace_sec) and 0.1 <= teardown_grace_sec <= 30.0):
        raise PreflightError("invalid_teardown_grace_sec", "teardown_grace_sec must be within 0.1..30")

    env_map = dict(os.environ if base_env is None else base_env)
    reader = proc_reader or LinuxProcReader()

    # Preflight 1: Discover swaymsg and grim BEFORE creating output dir or spawning anything.
    tools = discover_required_tools(
        explicit_swaymsg=explicit_swaymsg,
        explicit_grim=explicit_grim,
        home_dir=env_map.get("HOME"),
        path_env=env_map.get("PATH"),
        exists_exec_fn=exists_exec_fn,
        which_fn=which_fn,
        is_dir_fn=is_dir_fn,
    )

    # Preflight 2: Validate sample executable (unless --audit-only).
    if not audit_only:
        if not sample_exec:
            raise PreflightError("missing_sample_exec", "--sample-exec <path> is required unless --audit-only is set")
        if not exists_exec_fn(sample_exec):
            raise PreflightError(
                "invalid_sample_exec",
                f"--sample-exec does not exist or is not executable: {sample_exec}",
                details={"sample_exec": sample_exec},
            )
    if sample_cwd is not None and not is_dir_fn(sample_cwd):
        raise PreflightError("invalid_sample_cwd", f"--sample-cwd is not an existing directory: {sample_cwd}")

    # Preflight 3: Validate `/tmp/agy-sway-multiwin-diag-<ts>` target path BEFORE creating it.
    target_dir = out_dir_path or make_default_output_dir()
    out = out_dir_factory(target_dir)

    # Preflight 4: Read-only live Sway discovery & boot_id baseline.
    boot_before = reader.read_boot_id()
    sway_before = discover_live_sway(
        reader,
        env_map,
        preferred_pid=preferred_sway_pid,
        explicit_swaysock=explicit_swaysock,
        explicit_wayland_display=explicit_wayland_display,
    )
    swaysock = explicit_swaysock or (sway_before or {}).get("swaysock") or env_map.get("SWAYSOCK")
    wayland_display = (
        explicit_wayland_display or (sway_before or {}).get("wayland_display") or env_map.get("WAYLAND_DISPLAY")
    )
    if not swaysock:
        raise PreflightError(
            "missing_swaysock",
            "could not determine SWAYSOCK from environment or live Sway session (aborted with zero side effects)",
        )

    sway = SwayClient(tools["swaymsg"], env_map, swaysock=swaysock, run_fn=run_fn)
    grim = GrimClient(tools["grim"], env_map, wayland_display=wayland_display, run_fn=run_fn)

    # Verify Sway IPC works read-only before creating `/tmp/agy-sway-multiwin-diag-<ts>/`.
    pre_outputs = sway.get_outputs()
    pre_tree = sway.get_tree()
    active_output = select_active_output_name(pre_outputs, output_name)

    # Side effects begin ONLY here, strictly confined to `/tmp/agy-sway-multiwin-diag-<ts>/`.
    out.ensure_dir()
    out.write_json("pre_outputs.json", pre_outputs)
    out.write_json("pre_tree.json", pre_tree)
    pre_con_ids = {
        int(w["con_id"]) for w in extract_sway_windows(pre_tree) if isinstance(w.get("con_id"), int)
    }

    sample_base_env = dict(env_map)
    sample_base_env["SWAYSOCK"] = swaysock
    if wayland_display:
        sample_base_env["WAYLAND_DISPLAY"] = wayland_display

    def _spawn_sample(label: str, child_env: Mapping[str, str]) -> Tuple[Any, Any, Any, str, str]:
        assert sample_exec is not None
        stdout_name = f"{label}.stdout.log"
        stderr_name = f"{label}.stderr.log"
        stdout_fh = out.open_log_handle(stdout_name)
        stderr_fh = out.open_log_handle(stderr_name)
        cwd_to_use = sample_cwd if sample_cwd is not None else out.path_str
        cmd = [sample_exec] + list(sample_args)
        kwargs: Dict[str, Any] = {
            "stdin": subprocess.DEVNULL,
            "stdout": stdout_fh,
            "stderr": stderr_fh,
            "cwd": cwd_to_use,
            "env": dict(child_env),
        }
        if os.name == "posix":
            kwargs["start_new_session"] = True
        try:
            proc = popen_fn(cmd, **kwargs)
        except Exception:
            stdout_fh.close()
            stderr_fh.close()
            raise
        return proc, stdout_fh, stderr_fh, out.safe_file_path(stdout_name), out.safe_file_path(stderr_name)

    baseline_section: Dict[str, Any] = {"status": "audit_only_skipped"}
    baseline_raw_env: Dict[str, str] = {}
    case1_section: Dict[str, Any] = {"status": "audit_only_skipped"}
    case2_section: Dict[str, Any] = {"status": "audit_only_skipped"}
    case3_probe_section: Dict[str, Any] = {"status": "audit_only_skipped"}

    if audit_only:
        baseline_shot = grim.capture_to(out, "baseline_readonly.png", active_output)
        baseline_section = {
            "status": "readonly_captured",
            "screenshot": baseline_shot,
            "windows": extract_sway_windows(pre_tree),
        }
    else:
        # ------------------------------------------------------------------
        # Baseline capture + Case 1 (fullscreen enable 1920x1080 UBWC stride)
        # ------------------------------------------------------------------
        proc, out_fh, err_fh, out_log, err_log = _spawn_sample("baseline", sample_base_env)
        primary_win: Optional[Dict[str, Any]] = None
        fs_toggled = False
        try:
            base_tree, matched, descendants = wait_for_sample_windows(
                sway,
                reader,
                proc,
                pre_con_ids,
                window_wait_sec=window_wait_sec,
                settle_sec=settle_sec,
                sleep_fn=sleep_fn,
                monotonic_fn=monotonic_fn,
            )
            base_tree_path = out.write_json("baseline_tree.json", base_tree)
            base_environs = snapshot_sample_environs(reader, proc.pid, matched)
            baseline_raw_env = reader.read_environ(proc.pid) or dict(sample_base_env)
            base_env_path = out.write_json("baseline_environ.json", base_environs)
            base_shot = grim.capture_to(out, "baseline_abnormal.png", active_output)
            primary_win = select_primary_window(matched)

            baseline_section = {
                "status": "captured",
                "pid": proc.pid,
                "descendant_pids": descendants,
                "matched_window_count": len(matched),
                "multi_window_detected": len(matched) >= 2,
                "matched_windows": matched,
                "primary_window": primary_win,
                "tree_path": base_tree_path,
                "environ_path": base_env_path,
                "screenshot": base_shot,
                "stdout_log": out_log,
                "stderr_log": err_log,
                "process_alive_at_capture": proc.poll() is None,
            }

            # Case 1: swaymsg fullscreen enable -> 1920x1080 UBWC stride check
            if primary_win is None or not isinstance(primary_win.get("con_id"), int):
                case1_section = {
                    "status": "skipped_no_window",
                    "reason": "no matched sample window available to toggle fullscreen",
                }
            else:
                con_id = int(primary_win["con_id"])
                align_before = compute_ubwc_alignment(primary_win.get("rect"))
                try:
                    ipc_enable = sway.focus_and_fullscreen(con_id, True)
                    fs_toggled = bool(ipc_enable.get("success"))
                    if settle_sec > 0:
                        sleep_fn(min(settle_sec, 2.0))
                    fs_tree = sway.get_tree()
                    fs_tree_path = out.write_json("case1_fullscreen_tree.json", fs_tree)
                    fs_windows = extract_sway_windows(fs_tree)
                    fs_target = next((w for w in fs_windows if w.get("con_id") == con_id), None)
                    align_after = compute_ubwc_alignment(fs_target.get("rect") if fs_target else None)
                    fs_shot = grim.capture_to(out, "case1_fullscreen_1920x1080.png", active_output)
                    case1_section = {
                        "status": "completed",
                        "target_con_id": con_id,
                        "ipc_enable": ipc_enable,
                        "geometry_before": primary_win.get("rect"),
                        "geometry_after": fs_target.get("rect") if fs_target else None,
                        "fullscreen_mode_before": primary_win.get("fullscreen_mode"),
                        "fullscreen_mode_after": fs_target.get("fullscreen_mode") if fs_target else None,
                        "alignment_before": align_before,
                        "alignment_after": align_after,
                        "matched_1920x1080": bool(align_after.get("is_1920x1080")),
                        "geometry_changed": align_before.get("width") != align_after.get("width")
                        or align_before.get("height") != align_after.get("height"),
                        "tree_path": fs_tree_path,
                        "screenshot": fs_shot,
                        "ubwc_stride_hypothesis_note": (
                            "Compare baseline_abnormal.png (tiled/sub-window geometry) against "
                            "case1_fullscreen_1920x1080.png (1920x1080 fullscreen). Clean fullscreen "
                            "with corrupted sub-window indicates UBWC/stride alignment sensitivity."
                        ),
                    }
                except SafetyError:
                    raise
                except DiagError as exc:
                    case1_section = {
                        "status": "error",
                        "target_con_id": con_id,
                        "alignment_before": align_before,
                        "error": exc.to_dict(),
                    }
        finally:
            if fs_toggled and primary_win and isinstance(primary_win.get("con_id"), int):
                try:
                    case1_section["ipc_restore"] = sway.focus_and_fullscreen(int(primary_win["con_id"]), False)
                except SafetyError:
                    raise
                except DiagError as exc:
                    case1_section["ipc_restore_error"] = exc.to_dict()
            baseline_section["teardown"] = terminate_spawned_sample(
                proc, sway_before, grace_sec=teardown_grace_sec
            )
            out_fh.close()
            err_fh.close()

        # ------------------------------------------------------------------
        # Case 2: Strip vk_overlay
        # ------------------------------------------------------------------
        c2_env, c2_diff = build_strip_vk_overlay_env(sample_base_env)
        proc2, out_fh2, err_fh2, out_log2, err_log2 = _spawn_sample("case2_strip_vk_overlay", c2_env)
        try:
            c2_tree, c2_matched, c2_desc = wait_for_sample_windows(
                sway,
                reader,
                proc2,
                pre_con_ids,
                window_wait_sec=window_wait_sec,
                settle_sec=settle_sec,
                sleep_fn=sleep_fn,
                monotonic_fn=monotonic_fn,
            )
            c2_tree_path = out.write_json("case2_strip_vk_overlay_tree.json", c2_tree)
            c2_raw_proc_env = reader.read_environ(proc2.pid)
            c2_verify = verify_strip_vk_overlay_applied(c2_raw_proc_env or c2_env)
            c2_env_path = out.write_json(
                "case2_strip_vk_overlay_environ.json",
                snapshot_sample_environs(reader, proc2.pid, c2_matched),
            )
            c2_shot = grim.capture_to(out, "case2_strip_vk_overlay.png", active_output)
            case2_section = {
                "status": "completed",
                "pid": proc2.pid,
                "descendant_pids": c2_desc,
                "matched_window_count": len(c2_matched),
                "matched_windows": c2_matched,
                "env_diff": c2_diff,
                "env_verification": c2_verify,
                "verified_from_proc_environ": bool(c2_raw_proc_env),
                "tree_path": c2_tree_path,
                "environ_path": c2_env_path,
                "screenshot": c2_shot,
                "stdout_log": out_log2,
                "stderr_log": err_log2,
            }
        finally:
            case2_section["teardown"] = terminate_spawned_sample(
                proc2, sway_before, grace_sec=teardown_grace_sec
            )
            out_fh2.close()
            err_fh2.close()

        # ------------------------------------------------------------------
        # Case 3B: Single-process TU_DEBUG=noubwc probe (never restarts Sway)
        # ------------------------------------------------------------------
        c3_env, c3_diff = build_tu_debug_noubwc_env(sample_base_env)
        proc3, out_fh3, err_fh3, out_log3, err_log3 = _spawn_sample("case3_tu_debug_noubwc", c3_env)
        try:
            c3_tree, c3_matched, c3_desc = wait_for_sample_windows(
                sway,
                reader,
                proc3,
                pre_con_ids,
                window_wait_sec=window_wait_sec,
                settle_sec=settle_sec,
                sleep_fn=sleep_fn,
                monotonic_fn=monotonic_fn,
            )
            c3_tree_path = out.write_json("case3_tu_debug_noubwc_tree.json", c3_tree)
            c3_raw_proc_env = reader.read_environ(proc3.pid)
            c3_verify = verify_tu_debug_noubwc_applied(c3_raw_proc_env or c3_env)
            c3_env_path = out.write_json(
                "case3_tu_debug_noubwc_environ.json",
                snapshot_sample_environs(reader, proc3.pid, c3_matched),
            )
            c3_shot = grim.capture_to(out, "case3_tu_debug_noubwc.png", active_output)
            case3_probe_section = {
                "status": "completed",
                "pid": proc3.pid,
                "descendant_pids": c3_desc,
                "matched_window_count": len(c3_matched),
                "matched_windows": c3_matched,
                "env_diff": c3_diff,
                "env_verification": c3_verify,
                "verified_from_proc_environ": bool(c3_raw_proc_env),
                "tree_path": c3_tree_path,
                "environ_path": c3_env_path,
                "screenshot": c3_shot,
                "stdout_log": out_log3,
                "stderr_log": err_log3,
            }
        finally:
            case3_probe_section["teardown"] = terminate_spawned_sample(
                proc3, sway_before, grace_sec=teardown_grace_sec
            )
            out_fh3.close()
            err_fh3.close()

    # ------------------------------------------------------------------
    # Case 3A: Read-only live Sway WLR_RENDERER / WLR_DRM_NO_MODIFIERS audit
    # ------------------------------------------------------------------
    sway_audit = audit_live_sway_environment(sway_before, pre_outputs)
    sway_audit_path = out.write_json("case3_sway_audit.json", sway_audit)
    case3_section = {
        "sway_audit": sway_audit,
        "sway_audit_path": sway_audit_path,
        "tu_debug_noubwc_probe": case3_probe_section,
    }

    # ------------------------------------------------------------------
    # Case 4: Read-only official Gamescope env comparison table
    # ------------------------------------------------------------------
    gamescope_data = collect_gamescope_readonly_sources(
        extra_gamescope_sources,
        read_file_fn=read_file_fn,
        list_dir_fn=list_dir_fn,
    )
    sway_raw_env = (sway_before or {}).get("environ") or {}
    comparison_table = build_env_comparison_table(
        gamescope_data,
        sway_raw_env,
        baseline_raw_env or sample_base_env,
    )
    gs_json_path = out.write_json(
        "case4_gamescope_env_table.json",
        {
            "sources_found": gamescope_data["sources_found"],
            "sources_missing": gamescope_data["sources_missing"],
            "gamescope_flags": gamescope_data["gamescope_flags"],
            "comparison_table": comparison_table,
        },
    )
    gs_md_path = out.write_text(
        "case4_gamescope_env_table.md",
        render_env_comparison_markdown(comparison_table, gamescope_data),
    )
    case4_section = {
        "status": "completed",
        "sources_found": gamescope_data["sources_found"],
        "sources_missing": gamescope_data["sources_missing"],
        "gamescope_flags": gamescope_data["gamescope_flags"],
        "comparison_table": comparison_table,
        "json_path": gs_json_path,
        "markdown_path": gs_md_path,
    }

    # ------------------------------------------------------------------
    # Final continuity receipt & report persistence inside /tmp
    # ------------------------------------------------------------------
    continuity = verify_sway_continuity(reader, sway_before, boot_before)
    report: Dict[str, Any] = {
        "schema_version": SCHEMA_VERSION,
        "diag_id": DIAG_ID,
        "ok": True,
        "output_dir": out.path_str,
        "sample_exec": sample_exec,
        "sample_args": list(sample_args),
        "audit_only": bool(audit_only),
        "active_output": active_output,
        "tools": tools,
        "sway_continuity": continuity,
        "baseline": baseline_section,
        "cases": {
            "case1_fullscreen_1920x1080": case1_section,
            "case2_strip_vk_overlay": case2_section,
            "case3_sway_audit_and_noubwc": case3_section,
            "case4_gamescope_env_table": case4_section,
        },
    }
    report_json_path = out.write_json("report.json", report)
    report_md_path = out.write_text("report.md", render_summary_markdown(report))
    report["report_json_path"] = report_json_path
    report["report_md_path"] = report_md_path
    report["written_files"] = list(out.written_files)
    return report


# ---------------------------------------------------------------------------
# AST + Regex static safety audit (verifies 0 deletion APIs & /tmp confinement)
# ---------------------------------------------------------------------------

_FORBIDDEN_DELETE_CALLS = frozenset(("unlink", "remove", "rmtree", "rmdir", "removedirs", "send2trash"))
_FORBIDDEN_SHUTIL_MUTATIONS = frozenset(("rmtree", "move", "copy", "copy2", "copyfile", "copytree"))
_FORBIDDEN_SHELL_EXEC_CALLS = frozenset(("system", "popen"))
_FORBIDDEN_SUBPROCESS_BINS = frozenset(("rm", "unlink", "rmdir", "shred", "pkill", "killall"))
_WRITE_MODES_RE = re.compile(r"[wax+]")
_GENERIC_APPID_PATTERN = re.compile(r"(?:steamapps/common/[A-Za-z0-9_.-]+|\bappid\s*[:=]\s*\d{4,})", re.I)
_DIRECT_DELETE_REGEX = re.compile(
    r"(?:^|[^\w])(?:os|shutil|pathlib|Path)\s*\.\s*(?:unlink|remove|rmtree|rmdir|removedirs)\b"
    r"|\.\s*(?:unlink|rmtree|rmdir|removedirs)\s*\("
)


def static_safety_audit(source_text: str) -> Dict[str, Any]:
    """Static AST + regex audit proving zero deletion APIs, zero shell execution, and /tmp-only writes."""
    tree = ast.parse(source_text)
    violations: List[str] = []

    parent_map: Dict[ast.AST, ast.AST] = {}
    for parent in ast.walk(tree):
        for child in ast.iter_child_nodes(parent):
            parent_map[child] = parent

    def _enclosing_class(node: ast.AST) -> Optional[str]:
        cur: Optional[ast.AST] = node
        while cur is not None:
            if isinstance(cur, ast.ClassDef):
                return cur.name
            cur = parent_map.get(cur)
        return None

    def _enclosing_func(node: ast.AST) -> Optional[str]:
        cur: Optional[ast.AST] = node
        while cur is not None:
            if isinstance(cur, ast.FunctionDef):
                return cur.name
            cur = parent_map.get(cur)
        return None

    for node in ast.walk(tree):
        if isinstance(node, ast.ImportFrom):
            mod = node.module or ""
            for alias in node.names:
                if alias.name in _FORBIDDEN_DELETE_CALLS:
                    violations.append(f"L{node.lineno}: forbidden deletion import {alias.name}")
                if mod == "shutil" and alias.name in _FORBIDDEN_SHUTIL_MUTATIONS:
                    violations.append(f"L{node.lineno}: forbidden shutil mutation import {alias.name}")

        elif isinstance(node, ast.Attribute):
            if node.attr in _FORBIDDEN_DELETE_CALLS:
                violations.append(f"L{node.lineno}: forbidden deletion attribute .{node.attr}")
            if isinstance(node.value, ast.Name) and node.value.id == "os" and node.attr == "kill":
                violations.append(f"L{node.lineno}: forbidden direct os.kill reference")

        elif isinstance(node, ast.Call):
            func = node.func
            func_name = func.id if isinstance(func, ast.Name) else (func.attr if isinstance(func, ast.Attribute) else "")
            owner_name = func.value.id if isinstance(func, ast.Attribute) and isinstance(func.value, ast.Name) else ""

            if func_name in _FORBIDDEN_DELETE_CALLS:
                violations.append(f"L{node.lineno}: forbidden deletion call {func_name}()")
            if owner_name == "os" and func_name in _FORBIDDEN_SHELL_EXEC_CALLS:
                violations.append(f"L{node.lineno}: forbidden shell call os.{func_name}()")
            if owner_name == "os" and func_name == "killpg" and _enclosing_func(node) != "terminate_spawned_sample":
                violations.append(f"L{node.lineno}: os.killpg() outside terminate_spawned_sample")
            if func_name in ("eval", "exec"):
                violations.append(f"L{node.lineno}: forbidden dynamic execution {func_name}()")

            for kw in node.keywords:
                if kw.arg == "shell" and isinstance(kw.value, ast.Constant) and kw.value.value is True:
                    violations.append(f"L{node.lineno}: forbidden shell execution flag")

            # Ensure all filesystem write/create/rename operations exist strictly inside TmpOutputDir.
            cls_name = _enclosing_class(node)
            if func_name in ("makedirs", "mkdir"):
                if cls_name != "TmpOutputDir":
                    violations.append(f"L{node.lineno}: {func_name}() outside TmpOutputDir (in {cls_name})")
            if func_name in ("write_bytes", "write_text"):
                if cls_name not in ("TmpOutputDir", "_MemoryOutputDir") and owner_name not in ("out", "out_dir"):
                    violations.append(f"L{node.lineno}: {func_name}() on non-TmpOutputDir receiver {owner_name!r}")
            if func_name in ("replace", "rename", "move", "copy", "copy2", "copyfile", "copytree"):
                is_fs_call = owner_name in ("os", "shutil") or (
                    func_name in ("replace", "rename") and len(node.args) == 1
                )
                if is_fs_call and cls_name != "TmpOutputDir":
                    violations.append(f"L{node.lineno}: filesystem {func_name}() outside TmpOutputDir (in {cls_name})")
            if func_name == "open" and owner_name in ("", "os"):
                if owner_name == "os":
                    if cls_name != "TmpOutputDir":
                        violations.append(f"L{node.lineno}: os.open() outside TmpOutputDir (in {cls_name})")
                else:
                    mode_val = None
                    if len(node.args) >= 2 and isinstance(node.args[1], ast.Constant) and isinstance(node.args[1].value, str):
                        mode_val = node.args[1].value
                    for kw in node.keywords:
                        if kw.arg == "mode" and isinstance(kw.value, ast.Constant) and isinstance(kw.value.value, str):
                            mode_val = kw.value.value
                    if mode_val is not None and _WRITE_MODES_RE.search(mode_val) and cls_name != "TmpOutputDir":
                        violations.append(f"L{node.lineno}: write-mode open({mode_val!r}) outside TmpOutputDir")

            # Check subprocess command list literals for forbidden deletion/kill tools.
            if func_name in ("run", "Popen", "check_call", "check_output") and node.args:
                first_arg = node.args[0]
                if isinstance(first_arg, (ast.List, ast.Tuple)) and first_arg.elts:
                    head = first_arg.elts[0]
                    if isinstance(head, ast.Constant) and isinstance(head.value, str):
                        base = PurePosixPath(head.value).name
                        if base in _FORBIDDEN_SUBPROCESS_BINS:
                            violations.append(f"L{node.lineno}: forbidden subprocess command {head.value!r}")

    if _DIRECT_DELETE_REGEX.search(source_text):
        violations.append("regex: direct filesystem deletion call syntax detected")
    if _GENERIC_APPID_PATTERN.search(source_text):
        violations.append("regex: hardcoded steamapps/common or appid detected")

    return {
        "ok": not violations,
        "violations": violations,
        "checked_delete_apis": sorted(_FORBIDDEN_DELETE_CALLS),
    }


# ---------------------------------------------------------------------------
# Offline synthetic --self-test (0 filesystem writes, works on Windows & Linux)
# ---------------------------------------------------------------------------


class _MemoryOutputDir(TmpOutputDir):
    """In-memory TmpOutputDir enforcing identical `/tmp` path validation with zero disk I/O."""

    def __init__(self, path_str: str) -> None:
        super().__init__(path_str, check_real_fs=False)
        self.files: Dict[str, bytes] = {}

    def ensure_dir(self) -> str:
        validate_tmp_output_dir(self.path_str, require_prefix=True, check_real_fs=False)
        self._created = True
        return self.path_str

    def write_bytes(self, filename: str, data: bytes) -> str:
        if not self._created:
            self.ensure_dir()
        dest = self.safe_file_path(filename)
        self.files[dest] = bytes(data)
        self.written_files.append(dest)
        return dest

    def open_log_handle(self, filename: str) -> Any:
        import io

        if not self._created:
            self.ensure_dir()
        dest = self.safe_file_path(filename)
        self.written_files.append(dest)
        buf = io.BytesIO()
        self.files[dest] = b""
        return buf


def run_self_test() -> Dict[str, Any]:
    """Run offline self-verification (static safety + discovery + 4-case synthetic pipeline)."""
    # 1. Static AST/regex safety audit on our own source file.
    with open(__file__, "r", encoding="utf-8") as src_f:
        audit = static_safety_audit(src_f.read())
    if not audit["ok"]:
        raise SafetyError("self_test_static_audit_failed", f"static audit failed: {audit['violations']}")

    # 2. Validate /tmp confinement rejects unsafe roots.
    validate_tmp_output_dir("/tmp/agy-sway-multiwin-diag-20261224-000000-abcd", check_real_fs=False)
    for bad in (
        "/var/home/armada/Applications/diag",
        "/home/user/diag",
        "/tmp",
        "/tmp/agy-sway-multiwin-diag-ok/../../var/home/armada",
        "relative/path",
    ):
        try:
            validate_tmp_output_dir(bad, check_real_fs=False)
        except SafetyError:
            pass
        else:
            raise AssertionError(f"unsafe output path accepted: {bad}")

    # 3. Validate swaymsg + grim discovery priority and missing-tool 0-side-effect exit.
    qa_swaymsg = SWAYMSG_CANDIDATES[1]
    staged_grim = GRIM_CANDIDATES[1]
    tools = discover_required_tools(
        exists_exec_fn=lambda p: p in (qa_swaymsg, staged_grim),
        which_fn=lambda *a, **k: None,
        is_dir_fn=lambda d: d.endswith(("sway-rotation", "lib64")),
    )
    assert tools["swaymsg"]["path"] == qa_swaymsg
    assert tools["grim"]["path"] == staged_grim

    try:
        discover_required_tools(
            exists_exec_fn=lambda p: p == qa_swaymsg,
            which_fn=lambda *a, **k: None,
        )
    except MissingToolError as exc:
        assert "grim" in exc.details.get("missing", {})
    else:
        raise AssertionError("missing grim was not rejected")

    # 4. End-to-end 4-case synthetic run with live Sway untouched.
    sway_pid = 42001
    sample_pids = [51001, 51002, 51003]
    state = {"launch_idx": 0, "fullscreen": False, "alive": set(), "proc_envs": {}}
    png_1080 = make_synthetic_png(1920, 1080)

    class _FakeProcReader:
        def current_uid(self) -> int:
            return 1000

        def read_boot_id(self) -> str:
            return "boot-synthetic-0001"

        def list_pids(self) -> List[int]:
            return [sway_pid] + sorted(state["alive"])

        def read_uid(self, pid: int) -> int:
            return 1000

        def read_stat(self, pid: int) -> Optional[Dict[str, Any]]:
            if pid == sway_pid:
                return {"pid": sway_pid, "comm": "sway", "state": "S", "ppid": 1, "pgrp": sway_pid, "session": sway_pid, "starttime": 99991}
            if pid in state["alive"]:
                return {"pid": pid, "comm": "generic_multiwin", "state": "S", "ppid": os.getpid(), "pgrp": pid, "session": pid, "starttime": 120000 + pid}
            return None

        def read_exe(self, pid: int) -> Optional[str]:
            return "/var/home/armada/Applications/Aurora/libexec/sway-rotation/sway" if pid == sway_pid else "/usr/local/bin/generic_multiwin"

        def read_cmdline(self, pid: int) -> List[str]:
            return ["sway"] if pid == sway_pid else ["/usr/local/bin/generic_multiwin"]

        def read_environ(self, pid: int) -> Dict[str, str]:
            if pid == sway_pid:
                return {
                    "WLR_RENDERER": "vulkan",
                    "WLR_DRM_NO_MODIFIERS": "0",
                    "WLR_ODIN_SCANOUT_ROTATION": "1",
                    "WAYLAND_DISPLAY": "wayland-1",
                    "SWAYSOCK": f"/run/user/1000/sway-ipc.1000.{sway_pid}.sock",
                    "XDG_RUNTIME_DIR": "/run/user/1000",
                }
            return dict(state["proc_envs"].get(pid, {}))

        def read_mapped_libs(self, pid: int, substrings: Sequence[str] = ("libwlroots",)) -> List[str]:
            return ["/var/home/armada/Applications/Aurora/libexec/sway-rotation/libwlroots-0.20.so"] if pid == sway_pid else []

        def list_runtime_sockets(self, runtime_dir: str) -> List[str]:
            return [f"{runtime_dir}/sway-ipc.1000.{sway_pid}.sock", f"{runtime_dir}/wayland-1"]

    class _FakePopen:
        def __init__(self, cmd: Sequence[str], **kwargs: Any) -> None:
            idx = state["launch_idx"]
            state["launch_idx"] += 1
            self.pid = sample_pids[idx]
            self._rc: Optional[int] = None
            state["alive"].add(self.pid)
            state["proc_envs"][self.pid] = dict(kwargs.get("env") or {})

        def poll(self) -> Optional[int]:
            return self._rc

        def terminate(self) -> None:
            self._rc = 0
            state["alive"].discard(self.pid)

        def kill(self) -> None:
            self._rc = -9
            state["alive"].discard(self.pid)

        def wait(self, timeout: Optional[float] = None) -> int:
            if self._rc is None:
                self._rc = 0
            state["alive"].discard(self.pid)
            return self._rc

    def _fake_run(cmd: Sequence[str], **kwargs: Any) -> Any:
        exe = cmd[0]
        if exe == staged_grim:
            return subprocess.CompletedProcess(cmd, 0, stdout=png_1080, stderr=b"")
        if exe == qa_swaymsg:
            if "get_outputs" in cmd:
                payload = [{"name": "DSI-1", "active": True, "focused": True, "transform": "90", "scale": 1.0,
                            "current_mode": {"width": 1080, "height": 1920, "refresh": 120000},
                            "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080}}]
                return subprocess.CompletedProcess(cmd, 0, stdout=json.dumps(payload).encode(), stderr=b"")
            if "get_tree" in cmd:
                nodes = []
                for spid in sorted(state["alive"]):
                    rect = {"x": 0, "y": 0, "width": 1920, "height": 1080} if state["fullscreen"] else {"x": 0, "y": 0, "width": 960, "height": 1080}
                    nodes.append({"id": 700 + spid % 100, "type": "con", "pid": spid, "name": "MainWin",
                                  "app_id": "generic.sample", "shell": "xdg_shell", "rect": rect,
                                  "fullscreen_mode": 1 if state["fullscreen"] else 0, "focused": True, "visible": True,
                                  "nodes": [], "floating_nodes": []})
                    nodes.append({"id": 800 + spid % 100, "type": "con", "pid": spid, "name": "AuxWin",
                                  "app_id": "generic.sample", "shell": "xdg_shell",
                                  "rect": {"x": 960, "y": 0, "width": 960, "height": 1080},
                                  "fullscreen_mode": 0, "focused": False, "visible": True,
                                  "nodes": [], "floating_nodes": []})
                tree_obj = {"id": 1, "type": "root", "nodes": [{"id": 2, "type": "output", "name": "DSI-1",
                            "nodes": [{"id": 3, "type": "workspace", "name": "1", "layout": "splith",
                            "nodes": nodes, "floating_nodes": []}], "floating_nodes": []}], "floating_nodes": []}
                return subprocess.CompletedProcess(cmd, 0, stdout=json.dumps(tree_obj).encode(), stderr=b"")
            if "--" in cmd:
                action = cmd[-1]
                if "fullscreen enable" in action:
                    state["fullscreen"] = True
                elif "fullscreen disable" in action:
                    state["fullscreen"] = False
                return subprocess.CompletedProcess(cmd, 0, stdout=b'[{"success": true}]', stderr=b"")
        return subprocess.CompletedProcess(cmd, 1, stdout=b"", stderr=b"unexpected fake command")

    fake_gs_files = {
        "/usr/share/gamescope-session-plus/sessions.d/steam": (
            'export ENABLE_GAMESCOPE_WSI=1\n'
            'export SDL_VIDEODRIVER=x11\n'
            'export TU_DEBUG=noconform\n'
            'GAMESCOPECMD="gamescope --prefer-vk-device 5143:4305 --rt"\n'
        ),
    }
    mem_sink_holder: List[_MemoryOutputDir] = []

    def _sink_factory(p: str) -> TmpOutputDir:
        sink = _MemoryOutputDir(p)
        mem_sink_holder.append(sink)
        return sink

    report = run_diagnostic(
        sample_exec="/usr/local/bin/generic_multiwin",
        out_dir_path="/tmp/agy-sway-multiwin-diag-selftest-0001",
        settle_sec=0.0,
        window_wait_sec=0.2,
        base_env={
            "HOME": "/var/home/armada",
            "PATH": "/usr/bin",
            "AURORA_VK_OVERLAY": "1",
            "AURORA_OVERLAY_PORT": "41234",
            "AURORA_OVERLAY_TOKEN": "secret-token-value",
            "VK_ADD_IMPLICIT_LAYER_PATH": "/tmp/aurora_overlay:/usr/share/vulkan/implicit_layer.d",
        },
        proc_reader=_FakeProcReader(),
        exists_exec_fn=lambda p: p in (qa_swaymsg, staged_grim, "/usr/local/bin/generic_multiwin"),
        which_fn=lambda *a, **k: None,
        is_dir_fn=lambda d: True,
        run_fn=_fake_run,
        popen_fn=_FakePopen,
        sleep_fn=lambda _: None,
        read_file_fn=lambda p: fake_gs_files.get(p),
        list_dir_fn=lambda _: [],
        out_dir_factory=_sink_factory,
    )

    assert report["ok"] is True
    assert report["sway_continuity"]["sway_alive_and_unchanged"] is True
    assert report["baseline"]["multi_window_detected"] is True
    assert report["cases"]["case1_fullscreen_1920x1080"]["matched_1920x1080"] is True
    assert report["cases"]["case1_fullscreen_1920x1080"]["alignment_before"]["width"] == 960
    assert report["cases"]["case2_strip_vk_overlay"]["env_verification"]["verified"] is True
    assert report["cases"]["case3_sway_audit_and_noubwc"]["sway_audit"]["wlr_renderer"] == "vulkan"
    assert report["cases"]["case3_sway_audit_and_noubwc"]["sway_audit"]["wlr_drm_no_modifiers"] == "0"
    assert report["cases"]["case3_sway_audit_and_noubwc"]["tu_debug_noubwc_probe"]["env_verification"]["verified"] is True
    gs_keys = {r["key"] for r in report["cases"]["case4_gamescope_env_table"]["comparison_table"]}
    assert {"ENABLE_GAMESCOPE_WSI", "WLR_RENDERER", "WLR_DRM_NO_MODIFIERS", "TU_DEBUG"} <= gs_keys
    assert all(p.startswith("/tmp/agy-sway-multiwin-diag-selftest-0001/") for p in mem_sink_holder[0].written_files)

    # Confirm secret redaction happened in persisted baseline environ JSON.
    persisted_env = json.loads(mem_sink_holder[0].files["/tmp/agy-sway-multiwin-diag-selftest-0001/baseline_environ.json"].decode("utf-8"))
    assert persisted_env["51001"]["AURORA_OVERLAY_TOKEN"] == "<redacted>"

    return {
        "ok": True,
        "static_audit_violations": 0,
        "cases_verified": 4,
        "written_virtual_files": len(mem_sink_holder[0].written_files),
    }


# ---------------------------------------------------------------------------
# CLI entrypoint
# ---------------------------------------------------------------------------


def build_arg_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        description=(
            "Safe generic S0-SWAY-MULTIWIN-RENDER 4-case diagnostic tool "
            "(strictly /tmp output, zero deletions, never kills live Sway)."
        )
    )
    p.add_argument("--sample-exec", help="Path to any generic multi-window executable to diagnose.")
    p.add_argument("--sample-arg", action="append", default=[], help="Repeatable argument passed to --sample-exec.")
    p.add_argument("--sample-cwd", help="Optional existing working directory for --sample-exec (default: /tmp output dir).")
    p.add_argument("--output", help="Sway output name for grim -o (default: active/focused output, preferring DSI-1).")
    p.add_argument("--out-dir", help="Output directory (must match /tmp/agy-sway-multiwin-diag-<ts>).")
    p.add_argument("--swaymsg", help="Optional explicit path to swaymsg.")
    p.add_argument("--grim", help="Optional explicit path to grim.")
    p.add_argument("--swaysock", help="Optional explicit SWAYSOCK path.")
    p.add_argument("--wayland-display", help="Optional explicit WAYLAND_DISPLAY name.")
    p.add_argument("--sway-pid", type=int, help="Optional explicit live Sway PID (read-only audit only).")
    p.add_argument("--settle-sec", type=float, default=2.0, help="Seconds to settle after launch/fullscreen (default: 2.0).")
    p.add_argument("--window-wait-sec", type=float, default=10.0, help="Max seconds waiting for sample windows (default: 10.0).")
    p.add_argument("--teardown-grace-sec", type=float, default=3.0, help="Graceful SIGTERM timeout for spawned sample (default: 3.0).")
    p.add_argument("--gamescope-source", action="append", default=[], help="Extra read-only Gamescope env/session file for Case 4.")
    p.add_argument("--audit-only", action="store_true", help="Run read-only Sway/Gamescope audit without spawning --sample-exec.")
    p.add_argument("--dry-run", action="store_true", help="Probe binaries/paths and print 4-case plan with zero side effects.")
    p.add_argument("--self-test", action="store_true", help="Run built-in offline safety & 4-case synthetic self-test.")
    return p


def build_dry_run_plan(args: argparse.Namespace, env_map: Mapping[str, str]) -> Dict[str, Any]:
    """Produce a zero-side-effect dry-run plan showing probed tools and output target."""
    target_dir = args.out_dir or make_default_output_dir()
    validate_tmp_output_dir(target_dir, require_prefix=True, check_real_fs=False)
    tools_status: Dict[str, Any] = {}
    missing: List[str] = []
    for name, cands, explicit in (
        ("swaymsg", SWAYMSG_CANDIDATES, args.swaymsg),
        ("grim", GRIM_CANDIDATES, args.grim),
    ):
        try:
            tools_status[name] = discover_tool(
                name,
                cands,
                explicit=explicit,
                home_dir=env_map.get("HOME"),
                path_env=env_map.get("PATH"),
            )
        except MissingToolError as exc:
            missing.append(name)
            tools_status[name] = {"found": False, **exc.details}
    return {
        "ok": True,
        "dry_run": True,
        "side_effects": 0,
        "diag_id": DIAG_ID,
        "output_dir": target_dir,
        "sample_exec": args.sample_exec,
        "sample_args": list(args.sample_arg),
        "audit_only": bool(args.audit_only),
        "tools_ready": not missing,
        "missing_tools": missing,
        "tools": tools_status,
        "planned_cases": [
            "baseline_abnormal_capture_tree_environ",
            "case1_fullscreen_1920x1080_ubwc_stride",
            "case2_strip_vk_overlay",
            "case3_live_sway_wlr_audit_and_tu_debug_noubwc",
            "case4_readonly_official_gamescope_env_table",
        ],
    }


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)

    if args.self_test:
        try:
            res = run_self_test()
        except Exception as exc:
            print(json.dumps({"ok": False, "error": str(exc)}, sort_keys=True), file=sys.stderr)
            return 1
        print(json.dumps(res, sort_keys=True))
        return 0

    if args.dry_run:
        try:
            plan = build_dry_run_plan(args, os.environ)
        except DiagError as exc:
            print(json.dumps(exc.to_dict(), ensure_ascii=False, sort_keys=True), file=sys.stderr)
            return 2
        print(json.dumps(plan, ensure_ascii=False, indent=2, sort_keys=True))
        return 0

    try:
        report = run_diagnostic(
            sample_exec=args.sample_exec,
            sample_args=args.sample_arg,
            sample_cwd=args.sample_cwd,
            output_name=args.output,
            out_dir_path=args.out_dir,
            explicit_swaymsg=args.swaymsg,
            explicit_grim=args.grim,
            explicit_swaysock=args.swaysock,
            explicit_wayland_display=args.wayland_display,
            preferred_sway_pid=args.sway_pid,
            settle_sec=args.settle_sec,
            window_wait_sec=args.window_wait_sec,
            teardown_grace_sec=args.teardown_grace_sec,
            extra_gamescope_sources=args.gamescope_source,
            audit_only=args.audit_only,
        )
    except (MissingToolError, PreflightError, SafetyError) as exc:
        print(json.dumps(exc.to_dict(), ensure_ascii=False, sort_keys=True), file=sys.stderr)
        return 2
    except DiagError as exc:
        print(json.dumps(exc.to_dict(), ensure_ascii=False, sort_keys=True), file=sys.stderr)
        return 1

    print(
        json.dumps(
            {
                "ok": report["ok"],
                "diag_id": report["diag_id"],
                "output_dir": report["output_dir"],
                "report_json_path": report["report_json_path"],
                "report_md_path": report["report_md_path"],
                "sway_alive_and_unchanged": report["sway_continuity"]["sway_alive_and_unchanged"],
                "written_files_count": len(report["written_files"]),
            },
            ensure_ascii=False,
            sort_keys=True,
        )
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
