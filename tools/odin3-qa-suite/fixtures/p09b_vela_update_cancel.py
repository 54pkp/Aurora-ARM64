"""Real Aurora / Decky Loader 3.3.1 / Vela QA verifier & offline fixture for S2-1 Vela (P09b.06, P09b.07, P09b.08).

Uses Python 3.9+ stdlib only with ZERO `shutil` mock shortcuts:
  - Real Aurora / Decky Loader 3.3.1 / Vela verification paths:
      * `RealDeckyLoaderClient` + `LoopbackWebSocketTransport`: speaks the exact
        Decky Loader v3.3.1 JSON wire protocol (`type 0/1/2/3`, loopback-only
        `/auth/token` + `/ws?auth=<token>`) for read-only catalog snapshots
        (`loader/get_plugins`, `utilities/settings/get`), 5-field
        `loader/add_plugin_install_prompt` ticket binding, single-dispatch
        `utilities/cancel_plugin_install` / `utilities/confirm_plugin_install`
        with exact `{"type": 1, "id": rpc_id, "result": None}` ACK verification,
        and `loader/reload_plugin` + `loader/import_plugin` reconciliation.
      * `verify_real_aurora_vela_run`: fail-closed auditor for real Odin 3
        `P09b.06` (migration), `P09b.07` (update cancel), and `P09b.08`
        (rollback) runs via real Aurora `management.rs`/`staging.rs`/`manage.rs`
        and live Decky Loader 3.3.1. Explicitly rejects Python loopback /
        mock-copy shortcuts (`MockShortcutRejected`), enforces strictly
        advancing staging `transition_count` / `grant_epoch`, cancel-before-
        confirm zero writes, lossless Vela settings migration (`v1 -> v2 -> v1`),
        separate read-only Loader readback (`backend_health_verified=False`
        from metadata alone), and `Odin3 NPU Power` / `/run/vela-npu/power`
        zero-write redlines.
  - Offline rehearsal (`VelaSandbox`, `rehearse`) remains strictly offline
    (zero sockets, zero subprocesses, `device_qa: not_run`, `product_status: not_run`)
    and never promotes device SSoT.
"""

import argparse
import base64
import copy
import hashlib
import http.client
import io
import json
import os
from pathlib import Path
import re
import socket
import stat
import struct
import sys
import tempfile
from typing import Any, Callable, Dict, List, Optional, Sequence, Tuple
import uuid
import zipfile

_SUITE_DIR = str(Path(__file__).resolve().parent.parent)
if _SUITE_DIR not in sys.path:
    sys.path.insert(0, _SUITE_DIR)
from safe_fs_guard import assert_safe_delete_path

SOURCE = "agy-test-p09b-vela-v1"
REAL_VERIFIER_SCHEMA = "agy.p09b.vela-real-aurora.v2"
PLUGIN_NAME = "Vela"
PLUGIN_DIR_NAME = "Vela"
OLD_VERSION = "0.25.1"
NEW_VERSION = "0.32.1"
PLUGIN_API_VERSION = 1
ROWS = ("P09b.06", "P09b.07", "P09b.08")

INSTALL_TYPE_INSTALL = 0
INSTALL_TYPE_REINSTALL = 1
INSTALL_TYPE_UPDATE = 2
VALID_INSTALL_TYPES = frozenset({INSTALL_TYPE_INSTALL, INSTALL_TYPE_REINSTALL, INSTALL_TYPE_UPDATE})

TREE_DIGEST_DOMAIN = b"aurora.decky.stage.tree.v1\0"
FIXED_ZIP_TIME = (2026, 1, 1, 0, 0, 0)
MAX_ZIP_BYTES = 4 * 1024 * 1024
MAX_ENTRY_BYTES = 512 * 1024
MAX_WS_FRAME_BYTES = 4 * 1024 * 1024
PASSIVE_OBSERVER_CAP = 32
INSTALL_PROMPT_DEADLINE_MS = 30_000
DEFAULT_LOADER_HOST = "127.0.0.1"
DEFAULT_LOADER_PORT = 1337
LOOPBACK_HOSTS = frozenset({"127.0.0.1", "localhost", "::1"})
FORBIDDEN_NPU_POWER_PREFIX = "/run/vela-npu/power"
FORBIDDEN_MOCK_MARKERS = (
    "shutil",
    "copytree",
    "loopback_mock",
    "python_sandbox_mock",
    "fake_update",
    "mock_upgrade",
    "mock_rollback",
)
COMMIT_SHA1_RE = re.compile(r"^[0-9a-f]{40}\Z")
ALLOWED_MANAGEMENT_ROUTES = frozenset({
    "catalog_list",
    "plugin_detail",
    "stage_review",
    "confirm_action",
    "grants_list",
})
ALLOWED_STAGE_OPERATIONS = frozenset({None, "install", "upgrade", "rollback", "uninstall"})

UNBOUND_INSTALL_ROUTES = frozenset({
    "utilities/install_plugin",
    "utilities/install_plugins",
    "utilities/confirm_plugin_install",
    "utilities/cancel_plugin_install",
})
OBSERVER_END_REASONS = frozenset({
    "scope_end",
    "context_changed",
    "locked",
    "fence_closed",
    "session_lost",
    "observer_lost",
    "counter_fault",
})
NPU_LOCKED_NAME = "odin3 npu power"
SHA256_RE = re.compile(r"^[0-9a-f]{64}\Z")


class VelaFixtureError(RuntimeError):
    """Fail-closed contract error inside the offline P09b Vela fixture."""

    def __init__(self, code: str, message: str) -> None:
        super().__init__(f"{code}: {message}")
        self.code = code
        self.message = message


def _require(condition: bool, code: str, message: str) -> None:
    if not condition:
        raise VelaFixtureError(code, message)


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _canonical_json_bytes(obj: Any) -> bytes:
    return (json.dumps(obj, sort_keys=True, indent=2, ensure_ascii=True) + "\n").encode("utf-8")


def _is_reparse_or_link(path: Path) -> bool:
    info = path.lstat()
    reparse_flag = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400)
    if getattr(info, "st_file_attributes", 0) & reparse_flag:
        return True
    return stat.S_ISLNK(info.st_mode)


def _assert_plain_regular_file(path: Path) -> os.stat_result:
    info = path.lstat()
    if _is_reparse_or_link(path) or not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
        raise VelaFixtureError("UnsafeFileType", "symlink, reparse point, or multi-link refused: " + path.name)
    if info.st_size > MAX_ENTRY_BYTES:
        raise VelaFixtureError("LimitExceeded", "fixture file exceeds entry limit: " + path.name)
    return info


def _atomic_write_bytes(path: Path, data: bytes) -> None:
    _require(len(data) <= MAX_ENTRY_BYTES, "LimitExceeded", "file write exceeds safety bound")
    parent = path.parent
    _require(parent.is_dir() and not _is_reparse_or_link(parent), "UnsafeFileType", "unsafe parent directory")
    fd, tmp_name = tempfile.mkstemp(prefix=".agy-p09b-tmp-", dir=str(parent))
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
            handle.flush()
        _assert_plain_regular_file(tmp_path)
        os.replace(str(tmp_path), str(path))
    finally:
        tmp_path.unlink(missing_ok=True)


def is_npu_locked(name: str) -> bool:
    lowered = name.strip().lower()
    if lowered == NPU_LOCKED_NAME:
        return True
    tokens = re.findall(r"[a-z0-9]+", lowered)
    return "npu" in tokens


def check_generic_bridge_route(route: str, *, strict_consent: bool = False) -> None:
    """Enforce Loader 3.3.1 unbound install route rejection in BOTH consent modes."""
    _require(type(strict_consent) is bool, "InvalidInput", "strict_consent must be bool")
    if isinstance(route, str) and route.strip() in UNBOUND_INSTALL_ROUTES:
        raise VelaFixtureError(
            "UnboundInstallRouteDenied",
            f"generic bridge denies unbound install route {route.strip()!r} "
            f"(strict_consent={strict_consent})",
        )


def canonical_tree_sha256(root: Path) -> Tuple[str, int, int]:
    """Compute domain-separated canonical SHA-256, file count, and total bytes of a directory."""
    _require(root.is_dir() and not _is_reparse_or_link(root), "BackupMissing", "directory missing or linked")
    hasher = hashlib.sha256(TREE_DIGEST_DOMAIN)
    file_count = 0
    total_bytes = 0
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames.sort()
        filenames.sort()
        current = Path(dirpath)
        for dirname in dirnames:
            sub = current / dirname
            _require(not _is_reparse_or_link(sub), "UnsafeFileType", "symlink directory refused: " + dirname)
        for filename in filenames:
            fpath = current / filename
            _assert_plain_regular_file(fpath)
            rel = fpath.relative_to(root).as_posix().encode("utf-8")
            data = fpath.read_bytes()
            hasher.update(rel)
            hasher.update(b"\x00")
            hasher.update(str(len(data)).encode("ascii"))
            hasher.update(b"\x00")
            hasher.update(data)
            hasher.update(b"\x00")
            file_count += 1
            total_bytes += len(data)
    return hasher.hexdigest(), file_count, total_bytes


def tree_file_manifest(root: Path) -> Dict[str, Dict[str, Any]]:
    _require(root.is_dir() and not _is_reparse_or_link(root), "BackupMissing", "directory missing or linked")
    result: Dict[str, Dict[str, Any]] = {}
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames.sort()
        filenames.sort()
        current = Path(dirpath)
        for filename in filenames:
            fpath = current / filename
            _assert_plain_regular_file(fpath)
            rel = fpath.relative_to(root).as_posix()
            data = fpath.read_bytes()
            result[rel] = {"bytes": len(data), "sha256": _sha256_bytes(data)}
    return result


def build_vela_plugin_files(
    version: str,
    *,
    plugin_name: str = PLUGIN_NAME,
    api_version: int = PLUGIN_API_VERSION,
    corrupt_manifest: bool = False,
) -> Dict[str, bytes]:
    """Build deterministic inert synthetic Vela plugin tree files."""
    plugin_json = (
        b"{not valid json"
        if corrupt_manifest
        else _canonical_json_bytes({
            "name": plugin_name,
            "author": "AGY QA Synthetic",
            "flags": [],
            "api_version": api_version,
            "publish": {"tags": ["upscaler", "synthetic"]},
        })
    )
    package_json = _canonical_json_bytes({
        "name": "vela-synthetic",
        "version": version,
        "private": True,
    })
    main_py = (
        f"# Inert synthetic Vela backend stub ({version}) — never executed.\n"
        f"VERSION = {version!r}\n"
        f"SCHEMA_VERSION = {2 if version == NEW_VERSION else 1}\n"
    ).encode("utf-8")
    index_js = (
        f"// Inert synthetic Vela frontend stub ({version})\n"
        f"export const VERSION = {json.dumps(version)};\n"
    ).encode("utf-8")
    return {
        "plugin.json": plugin_json,
        "package.json": package_json,
        "main.py": main_py,
        "dist/index.js": index_js,
    }


def build_vela_plugin_zip(
    version: str,
    *,
    plugin_name: str = PLUGIN_NAME,
    top_dir: str = PLUGIN_DIR_NAME,
    api_version: int = PLUGIN_API_VERSION,
    corrupt_manifest: bool = False,
    extra_entries: Optional[Dict[str, bytes]] = None,
    symlink_entry: Optional[str] = None,
) -> bytes:
    """Build a deterministic offline ZIP package for Vela staged update/cancel tests."""
    files = build_vela_plugin_files(
        version,
        plugin_name=plugin_name,
        api_version=api_version,
        corrupt_manifest=corrupt_manifest,
    )
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        for rel, content in sorted(files.items()):
            info = zipfile.ZipInfo(f"{top_dir}/{rel}", date_time=FIXED_ZIP_TIME)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = 0o100644 << 16
            archive.writestr(info, content)
        if extra_entries:
            for arcname, content in sorted(extra_entries.items()):
                info = zipfile.ZipInfo(arcname, date_time=FIXED_ZIP_TIME)
                info.compress_type = zipfile.ZIP_DEFLATED
                info.external_attr = 0o100644 << 16
                archive.writestr(info, content)
        if symlink_entry is not None:
            info = zipfile.ZipInfo(symlink_entry, date_time=FIXED_ZIP_TIME)
            info.compress_type = zipfile.ZIP_STORED
            info.external_attr = (stat.S_IFLNK | 0o777) << 16
            archive.writestr(info, b"/etc/passwd")
    return buf.getvalue()


def _extract_verified_plugin_zip(zip_bytes: bytes, dest_dir: Path, *, expected_sha256: Optional[str] = None) -> Dict[str, Any]:
    """Validate and extract a plugin ZIP strictly offline with fail-closed security guards."""
    _require(isinstance(zip_bytes, (bytes, bytearray)) and 22 <= len(zip_bytes) <= MAX_ZIP_BYTES,
             "CorruptPackage", "ZIP bytes missing or outside bounds")
    observed_zip_sha = _sha256_bytes(bytes(zip_bytes))
    if expected_sha256 is not None:
        _require(SHA256_RE.fullmatch(expected_sha256) is not None, "DigestMismatch", "invalid expected SHA-256")
        _require(observed_zip_sha == expected_sha256, "DigestMismatch", "ZIP SHA-256 does not match update.json digest")

    try:
        archive = zipfile.ZipFile(io.BytesIO(zip_bytes), "r")
    except zipfile.BadZipFile as exc:
        raise VelaFixtureError("CorruptPackage", "invalid ZIP archive") from exc

    with archive:
        members = archive.infolist()
        _require(len(members) > 0, "CorruptPackage", "empty ZIP archive")
        top_dirs = set()
        for member in members:
            name = member.filename
            _require("\\" not in name and not name.startswith("/"),
                     "UnsafeFileType", "absolute or backslash ZIP entry refused: " + name)
            parts = [p for p in name.split("/") if p]
            _require(len(parts) >= 2 and ".." not in parts and "." not in parts,
                     "UnsafeFileType", "path traversal or root-level ZIP entry refused: " + name)
            mode = (member.external_attr >> 16) & 0o170000
            _require(mode != stat.S_IFLNK, "UnsafeFileType", "symlink entry inside ZIP refused: " + name)
            _require(member.file_size <= MAX_ENTRY_BYTES, "LimitExceeded", "ZIP member exceeds bound")
            top_dirs.add(parts[0])
        _require(len(top_dirs) == 1, "CorruptPackage", "ZIP must contain exactly one top-level plugin directory")
        top = next(iter(top_dirs))
        _require(not is_npu_locked(top), "ReadOnlyLocked", "NPU-locked top directory refused")

        dest_dir.mkdir(parents=True, exist_ok=False)
        for member in members:
            if member.is_dir():
                continue
            rel_parts = member.filename.split("/")[1:]
            target = dest_dir.joinpath(*rel_parts)
            target.parent.mkdir(parents=True, exist_ok=True)
            data = archive.read(member)
            _require(len(data) == member.file_size, "CorruptPackage", "ZIP member size mismatch")
            _atomic_write_bytes(target, data)

    # Validate required plugin metadata files.
    for req in ("plugin.json", "package.json", "dist/index.js"):
        _require((dest_dir / req).is_file(), "CorruptManifest", "missing required file: " + req)
    try:
        pmeta = json.loads((dest_dir / "plugin.json").read_text(encoding="utf-8"))
        pkg = json.loads((dest_dir / "package.json").read_text(encoding="utf-8"))
    except ValueError as exc:
        raise VelaFixtureError("CorruptManifest", "invalid JSON in plugin.json or package.json") from exc

    name = pmeta.get("name")
    version = pkg.get("version")
    api_ver = pmeta.get("api_version")
    _require(isinstance(name, str) and bool(name.strip()), "CorruptManifest", "missing plugin name")
    _require(not is_npu_locked(name), "ReadOnlyLocked", "Odin3 NPU Power is permanently read-only locked")
    _require(isinstance(version, str) and bool(version.strip()), "CorruptManifest", "missing package version")
    _require(type(api_ver) is int and 0 <= api_ver <= 3, "CorruptManifest", "invalid api_version")

    tree_sha, file_count, total_bytes = canonical_tree_sha256(dest_dir)
    return {
        "name": name,
        "dir_name": top,
        "version": version,
        "api_version": api_ver,
        "root": "root" in (pmeta.get("flags") or []),
        "zip_sha256": observed_zip_sha,
        "sha256": tree_sha,
        "file_count": file_count,
        "total_bytes": total_bytes,
    }


def _copy_tree_plain(src: Path, dst: Path) -> None:
    _require(src.is_dir() and not _is_reparse_or_link(src), "BackupMissing", "source tree invalid")
    dst.mkdir(parents=True, exist_ok=False)
    for dirpath, dirnames, filenames in os.walk(src):
        dirnames.sort()
        filenames.sort()
        current = Path(dirpath)
        rel_dir = current.relative_to(src)
        target_dir = dst / rel_dir
        target_dir.mkdir(parents=True, exist_ok=True)
        for filename in filenames:
            src_file = current / filename
            _assert_plain_regular_file(src_file)
            _atomic_write_bytes(target_dir / filename, src_file.read_bytes())


def _safe_remove_tree(path: Path, *, boundary: Optional[Path] = None, ignore_missing: bool = False) -> None:
    """Remove a sandbox directory tree bottom-up using low-level os unlink/rmdir (no shutil)."""
    if not path.exists() and not path.is_symlink():
        if ignore_missing:
            return
        return
    if boundary is not None:
        resolved_boundary = boundary.resolve()
        resolved_target = path.resolve()
        if resolved_target != resolved_boundary and resolved_boundary not in resolved_target.parents:
            raise VelaFixtureError("UnsafeFileType", "refusing removal outside sandbox boundary: " + path.name)
    if _is_reparse_or_link(path):
        raise VelaFixtureError("UnsafeFileType", "refusing to remove linked directory: " + path.name)
    for dirpath, dirnames, filenames in os.walk(path, topdown=False, followlinks=False):
        current = Path(dirpath)
        for filename in filenames:
            entry = current / filename
            if _is_reparse_or_link(entry):
                raise VelaFixtureError("UnsafeFileType", "refusing to remove linked file: " + filename)
            os.unlink(entry)
        for dirname in dirnames:
            sub = current / dirname
            if _is_reparse_or_link(sub):
                raise VelaFixtureError("UnsafeFileType", "refusing to remove linked subdir: " + dirname)
            os.rmdir(sub)
    os.rmdir(path)


def _swap_directory_atomic(live_dir: Path, replacement_dir: Path, scratch_parent: Path) -> None:
    """Cross-platform sibling swap inside our sandbox with compensating restore on error."""
    _require(live_dir.is_dir() and replacement_dir.is_dir(), "BackupMissing", "swap target missing")
    hold_dir = scratch_parent / f".agy-swap-hold-{os.getpid()}-{uuid.uuid4().hex}"
    _require(not hold_dir.exists() and not hold_dir.is_symlink(), "StagingLeak", "hold path collision")
    os.replace(str(live_dir), str(hold_dir))
    try:
        os.replace(str(replacement_dir), str(live_dir))
    except Exception:
        if not live_dir.exists() and hold_dir.exists():
            os.replace(str(hold_dir), str(live_dir))
        raise
    else:
        _safe_remove_tree(hold_dir, boundary=scratch_parent, ignore_missing=True)


# --- P09b.07 Passive Observer (mirrors loader/standard.rs + odin3_p09b07_passive_trace.py) ---


class PassivePromptObserver:
    """Single-arm capped passive observer for Loader 3.3.1 install_prompt broadcasts."""

    def __init__(self, view: int, generation: int) -> None:
        _require(type(view) is int and view > 0, "InvalidInput", "invalid view")
        _require(type(generation) is int and generation > 0, "InvalidInput", "invalid generation")
        self.view = view
        self.generation = generation
        self._armed = False
        self._retired = False
        self._seq = 0
        self.total = 0
        self.five_field_shape = 0
        self.during_rpc = 0
        self.records: List[Dict[str, Any]] = []

    def arm(self) -> Dict[str, Any]:
        if self._armed or self._retired:
            raise VelaFixtureError("ObserverAlreadyUsed", "passive observer cannot be re-armed")
        self._armed = True
        self._seq = 1
        rec = {
            "view": self.view,
            "generation": self.generation,
            "seq": self._seq,
            "phase": "armed",
            "reason": "scope_start",
            "total": 0,
            "five_field_shape": 0,
            "during_rpc": 0,
            "capped": False,
            "tail_known": True,
            "tail_unassigned": 0,
            "gate_open": False,
            "ownership_proven": False,
        }
        self.records.append(rec)
        return copy.deepcopy(rec)

    def observe_discarded(self, args: Any, *, active_rpc: bool = False) -> Optional[Dict[str, Any]]:
        if not self._armed or self._retired:
            return None
        if self.total >= PASSIVE_OBSERVER_CAP:
            return None
        shape_ok = (
            isinstance(args, (list, tuple))
            and len(args) == 5
            and all(isinstance(x, str) for x in args[:4])
            and type(args[4]) is int
        )
        self.total += 1
        if shape_ok:
            self.five_field_shape += 1
        if active_rpc:
            self.during_rpc += 1
        self._seq += 1
        rec = {
            "view": self.view,
            "generation": self.generation,
            "seq": self._seq,
            "phase": "prompt_discarded",
            "reason": "sample",
            "total": self.total,
            "five_field_shape": self.five_field_shape,
            "during_rpc": self.during_rpc,
            "capped": self.total == PASSIVE_OBSERVER_CAP,
            "tail_known": True,
            "tail_unassigned": 0,
            "gate_open": False,
            "ownership_proven": False,
        }
        self.records.append(rec)
        return copy.deepcopy(rec)

    def retire(self, reason: str = "scope_end", *, tail_unassigned: int = 0) -> Dict[str, Any]:
        _require(self._armed and not self._retired, "ObserverState", "observer not active")
        _require(reason in OBSERVER_END_REASONS, "InvalidInput", "invalid retirement reason")
        failure_tail = reason in ("session_lost", "observer_lost", "counter_fault")
        tail_known = not failure_tail
        if failure_tail:
            _require(tail_unassigned == 0, "InvalidInput", "failure retirement cannot claim known tail")
        else:
            _require(
                type(tail_unassigned) is int and 0 <= tail_unassigned and self.total + tail_unassigned <= PASSIVE_OBSERVER_CAP,
                "InvalidInput",
                "tail_unassigned out of cap bounds",
            )
        self._retired = True
        self._seq += 1
        rec = {
            "view": self.view,
            "generation": self.generation,
            "seq": self._seq,
            "phase": "retired",
            "reason": reason,
            "total": self.total,
            "five_field_shape": self.five_field_shape,
            "during_rpc": self.during_rpc,
            "capped": self.total == PASSIVE_OBSERVER_CAP,
            "tail_known": tail_known,
            "tail_unassigned": tail_unassigned if tail_known else 0,
            "gate_open": False,
            "ownership_proven": False,
        }
        self.records.append(rec)
        return copy.deepcopy(rec)


# --- P09b.07 Bound Native Install-Prompt Cancel Modal ---


class BoundInstallPromptModal:
    """Offline model of a bound native install-prompt cancellation modal (`P09b.07`).

    Enforces exact single-dispatch `utilities/cancel_plugin_install`, exact
    `{"type": 1, "id": rpc_id, "result": None}` receipt validation, 30s
    end-to-end deadline, zero confirm/install calls, and all mandatory negative
    controls from `tools/odin3_p09b07_fixture_receipt.py`.
    """

    def __init__(self) -> None:
        self._active: Optional[Dict[str, Any]] = None
        self.cancel_calls = 0
        self.confirm_calls = 0
        self.install_calls = 0
        self.last_request: Optional[Dict[str, Any]] = None
        self.last_receipt: Optional[Any] = None

    @property
    def is_active(self) -> bool:
        return self._active is not None

    def open_bound_prompt(
        self,
        *,
        view: int,
        generation: int,
        owner: int,
        request_id: str,
        rpc_id: int,
        started_ms: int = 0,
    ) -> Dict[str, Any]:
        _require(self._active is None, "PromptAlreadyActive", "modal already active")
        _require(type(view) is int and view > 0, "InvalidInput", "invalid view")
        _require(type(generation) is int and generation > 0, "InvalidInput", "invalid generation")
        _require(type(owner) is int and owner > 0, "InvalidInput", "invalid owner")
        _require(isinstance(request_id, str) and bool(request_id.strip()), "InvalidInput", "invalid request_id")
        _require(type(rpc_id) is int and rpc_id > 0, "InvalidInput", "invalid rpc_id")
        _require(type(started_ms) is int and started_ms >= 0, "InvalidInput", "invalid started_ms")
        self._active = {
            "view": view,
            "generation": generation,
            "owner": owner,
            "request_id": request_id,
            "rpc_id": rpc_id,
            "started_ms": started_ms,
            "deadline_ms": started_ms + INSTALL_PROMPT_DEADLINE_MS,
            "focused": "Cancel",
        }
        return copy.deepcopy(self._active)

    def teardown(self) -> None:
        """Retire modal on view close, context change, lock screen, or account switch."""
        self._active = None

    def press_b(
        self,
        *,
        view: int,
        generation: int,
        owner: int,
        request_id: Optional[str] = None,
        now_ms: int = 1000,
        rpc_responder: Optional[Callable[[Dict[str, Any]], Any]] = None,
    ) -> Dict[str, Any]:
        """Handle physical B press against the native install-prompt modal."""
        if self._active is None:
            return {
                "modal_was_active": False,
                "b_consumed": False,
                "modal_retired": False,
                "outcome": "NoModalNavigation",
                "cancel_calls": self.cancel_calls,
                "request": None,
                "receipt": None,
            }

        prompt = self._active
        if (
            view != prompt["view"]
            or generation != prompt["generation"]
            or owner != prompt["owner"]
            or (request_id is not None and request_id != prompt["request_id"])
        ):
            return {
                "modal_was_active": True,
                "b_consumed": False,
                "modal_retired": False,
                "outcome": "WrongBindingRejected",
                "cancel_calls": self.cancel_calls,
                "request": None,
                "receipt": None,
            }

        if type(now_ms) is not int or now_ms < prompt["started_ms"] or now_ms > prompt["deadline_ms"]:
            self._active = None
            return {
                "modal_was_active": True,
                "b_consumed": True,
                "modal_retired": True,
                "outcome": "DeadlineExpired",
                "cancel_calls": self.cancel_calls,
                "request": None,
                "receipt": None,
            }

        # Consume binding atomically BEFORE emitting RPC so repeat presses never double-send.
        self._active = None
        req = {
            "type": 0,
            "id": prompt["rpc_id"],
            "route": "utilities/cancel_plugin_install",
            "args": [prompt["request_id"]],
        }
        self.cancel_calls += 1
        self.last_request = copy.deepcopy(req)

        if rpc_responder is None:
            receipt: Any = {"type": 1, "id": prompt["rpc_id"], "result": None}
        else:
            receipt = rpc_responder(copy.deepcopy(req))
        self.last_receipt = copy.deepcopy(receipt)

        exact_null_ack = (
            isinstance(receipt, dict)
            and set(receipt.keys()) == {"type", "id", "result"}
            and type(receipt["type"]) is int
            and receipt["type"] == 1
            and type(receipt["id"]) is int
            and receipt["id"] == prompt["rpc_id"]
            and receipt["result"] is None
        )
        return {
            "modal_was_active": True,
            "b_consumed": True,
            "modal_retired": True,
            "outcome": "Cancelled" if exact_null_ack else "CancelUnconfirmed",
            "cancel_calls": self.cancel_calls,
            "request": req,
            "receipt": receipt,
        }


# --- Vela Isolated Sandbox (P09b.06 / P09b.07 / P09b.08) ---


class VelaSandbox:
    """Isolated offline Vela update / backup / cancel / rollback / migration workspace."""

    def __init__(self, *, strict_consent: bool = False) -> None:
        _require(type(strict_consent) is bool, "InvalidInput", "strict_consent must be bool")
        self.strict_consent = strict_consent
        self.root = Path(tempfile.mkdtemp(prefix="agy-test-p09b-"))
        self._closed = False

        self.plugins_dir = self.root / "plugins"
        self.vela_dir = self.plugins_dir / PLUGIN_DIR_NAME
        self.npu_plugin_dir = self.plugins_dir / "Odin3NpuPower"
        self.npu_power_sentinel = self.root / "npu_power_sentinel"
        self.settings_dir = self.root / "settings" / "upscale"
        self.staging_dir = self.root / "staging"
        self.backups_dir = self.staging_dir / "backups"
        self.work_dir = self.staging_dir / "work"
        self.grants_dir = self.root / "grants"

        for directory in (
            self.vela_dir,
            self.npu_plugin_dir,
            self.npu_power_sentinel,
            self.settings_dir / "live",
            self.settings_dir / "gamecfg",
            self.settings_dir / "reports",
            self.backups_dir,
            self.work_dir,
            self.grants_dir,
        ):
            directory.mkdir(parents=True, exist_ok=True)

        self.upgrade_zip_bytes = build_vela_plugin_zip(NEW_VERSION)
        self.upgrade_zip_sha256 = _sha256_bytes(self.upgrade_zip_bytes)
        self.loader_loaded_version = OLD_VERSION
        self.backend_health_verified = True
        self._tx_seq = 0
        self.owner_id = 1000

        self._seed_baseline()
        self.baseline_vela_manifest = tree_file_manifest(self.vela_dir)
        self.baseline_settings_manifest = tree_file_manifest(self.settings_dir)
        self.baseline_npu_plugin_manifest = tree_file_manifest(self.npu_plugin_dir)
        self.baseline_npu_power_manifest = tree_file_manifest(self.npu_power_sentinel)

    def _assert_open(self) -> None:
        _require(not self._closed and self.root.is_dir(), "SandboxClosed", "sandbox already closed")
        _require(not _is_reparse_or_link(self.root), "UnsafeFileType", "sandbox root is linked")

    def _seed_baseline(self) -> None:
        # 1. Seed Vela 0.25.1 plugin tree.
        for rel, content in build_vela_plugin_files(OLD_VERSION).items():
            target = self.vela_dir / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            _atomic_write_bytes(target, content)

        # 2. Seed Odin3 NPU Power 0.1.1 neighbor sentinel + /run/vela-npu/power sentinel.
        for rel, content in build_vela_plugin_files("0.1.1", plugin_name="Odin3 NPU Power").items():
            target = self.npu_plugin_dir / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            _atomic_write_bytes(target, content)
        _atomic_write_bytes(self.npu_power_sentinel / "power_mode.readonly", b"auto\n")

        # 3. Seed Vela schema v1 settings tree.
        _atomic_write_bytes(
            self.settings_dir / "ui_settings.json",
            _canonical_json_bytes({
                "schema_version": 1,
                "paused_all": False,
                "npu_power_mode": "auto",
                "telemetry_hz": 60,
            }),
        )
        _atomic_write_bytes(
            self.settings_dir / "update.json",
            _canonical_json_bytes({
                "current": OLD_VERSION,
                "latest": {
                    "version": NEW_VERSION,
                    "digest": self.upgrade_zip_sha256,
                },
            }),
        )
        _atomic_write_bytes(
            self.settings_dir / "live" / "553420.json",
            _canonical_json_bytes({"appid": 553420, "model": "cunny", "in_res": "720p", "npuexact": 1}),
        )
        _atomic_write_bytes(
            self.settings_dir / "live" / "3447040.json",
            _canonical_json_bytes({"appid": 3447040, "model": "fsr4fast", "npu": 2, "fastgrid": 810, "npuexact": 1}),
        )
        _atomic_write_bytes(self.settings_dir / "gamecfg" / "npusr.ini", b"[553420]\nsr=cunny\nin_res=720p\n")
        _atomic_write_bytes(self.settings_dir / "gamecfg" / "npufg.ini", b"[553420]\nfg=2\n")

        # 4. Seed staging/state.json.
        vela_sha, vela_files, vela_bytes = canonical_tree_sha256(self.vela_dir)
        self._write_staging_state({
            "format": 1,
            "plugins": {
                PLUGIN_NAME: {
                    "plugin_name": PLUGIN_NAME,
                    "dir_name": PLUGIN_DIR_NAME,
                    "active": {
                        "name": PLUGIN_NAME,
                        "version": OLD_VERSION,
                        "api_version": PLUGIN_API_VERSION,
                        "root": False,
                        "sha256": vela_sha,
                        "file_count": vela_files,
                        "total_bytes": vela_bytes,
                    },
                    "backup": None,
                    "transition_count": 1,
                    "grant_epoch": 1,
                    "pending_grant_invalidation": False,
                }
            },
        })

        # 5. Seed saved grants ledger for owner 1000.
        self._write_grants({
            "owner": self.owner_id,
            "epoch": 1,
            "records": [
                {
                    "id": "grant-vela-0251-get-settings",
                    "plugin": PLUGIN_NAME,
                    "version": OLD_VERSION,
                    "code": vela_sha,
                    "method": "get_settings",
                }
            ],
        })

    def _staging_state_path(self) -> Path:
        return self.staging_dir / "state.json"

    def _grants_path(self) -> Path:
        return self.grants_dir / f"owner-{self.owner_id}.json"

    def read_staging_state(self) -> Dict[str, Any]:
        self._assert_open()
        path = self._staging_state_path()
        _assert_plain_regular_file(path)
        try:
            state = json.loads(path.read_text(encoding="utf-8"))
        except ValueError as exc:
            raise VelaFixtureError("StateCorrupt", "staging state.json is malformed") from exc
        _require(
            isinstance(state, dict) and state.get("format") == 1 and isinstance(state.get("plugins"), dict),
            "StateCorrupt",
            "staging state.json schema invalid",
        )
        return state

    def _write_staging_state(self, state: Dict[str, Any]) -> None:
        _atomic_write_bytes(self._staging_state_path(), _canonical_json_bytes(state))

    def read_grants(self) -> Dict[str, Any]:
        self._assert_open()
        path = self._grants_path()
        _assert_plain_regular_file(path)
        return json.loads(path.read_text(encoding="utf-8"))

    def _write_grants(self, grants: Dict[str, Any]) -> None:
        _atomic_write_bytes(self._grants_path(), _canonical_json_bytes(grants))

    def _invalidate_plugin_grants(self, plugin_name: str) -> int:
        grants = self.read_grants()
        before_count = len(grants["records"])
        grants["records"] = [r for r in grants["records"] if r["plugin"] != plugin_name]
        grants["epoch"] += 1
        self._write_grants(grants)
        return before_count - len(grants["records"])

    def assert_redlines_intact(self) -> Dict[str, bool]:
        self._assert_open()
        npu_plugin_ok = tree_file_manifest(self.npu_plugin_dir) == self.baseline_npu_plugin_manifest
        npu_power_ok = tree_file_manifest(self.npu_power_sentinel) == self.baseline_npu_power_manifest
        reports_empty = list((self.settings_dir / "reports").iterdir()) == []
        work_empty = list(self.work_dir.iterdir()) == []
        _require(npu_plugin_ok, "ReadOnlyLocked", "Odin3 NPU Power plugin tree was modified")
        _require(npu_power_ok, "ReadOnlyLocked", "npu_power_sentinel was modified")
        _require(reports_empty, "OutboundReportLeak", "unexpected file created in Vela reports/")
        _require(work_empty, "StagingLeak", "staging/work/ left non-empty")
        return {
            "npu_plugin_untouched": True,
            "npu_power_zero_writes": True,
            "reports_empty": True,
            "work_dir_clean": True,
        }

    # --- P09b.07: Prepare-only verification (0 live writes) ---

    def prepare_update_zip(
        self,
        zip_bytes: bytes,
        *,
        expected_digest: Optional[str] = None,
    ) -> Dict[str, Any]:
        """Verify downloaded update ZIP against `update.json.latest.digest` with zero live writes."""
        self._assert_open()
        update_meta = json.loads((self.settings_dir / "update.json").read_text(encoding="utf-8"))
        pinned_digest = expected_digest if expected_digest is not None else update_meta["latest"]["digest"]
        self._tx_seq += 1
        probe_dir = self.work_dir / f"prepare-{self._tx_seq}"
        try:
            identity = _extract_verified_plugin_zip(zip_bytes, probe_dir, expected_sha256=pinned_digest)
            _require(identity["name"] == PLUGIN_NAME, "PluginIdentityMismatch",
                     "update package name does not match Vela")
            return {
                "source": SOURCE,
                "device_qa": "not_run",
                "prepared": True,
                "plugin": identity["name"],
                "candidate_version": identity["version"],
                "zip_sha256": identity["zip_sha256"],
                "candidate_tree_sha256": identity["sha256"],
                "installed_version_still": self.read_staging_state()["plugins"][PLUGIN_NAME]["active"]["version"],
                "live_filesystem_writes": 0,
            }
        finally:
            if probe_dir.exists():
                _safe_remove_tree(probe_dir, boundary=self.work_dir, ignore_missing=True)

    # --- P09b.06: Backup + Staged Upgrade + Lossless Settings Migration ---

    def migrate_settings_v1_to_v2(self, *, target_version: str = NEW_VERSION, inject_fault: bool = False) -> Dict[str, Any]:
        """Lossless schema v1 -> v2 migration preserving all user and per-game settings."""
        self._assert_open()
        ui_path = self.settings_dir / "ui_settings.json"
        _assert_plain_regular_file(ui_path)
        current = json.loads(ui_path.read_text(encoding="utf-8"))
        schema = current.get("schema_version")
        if schema == 2:
            return {
                "migrated": False,
                "idempotent_noop": True,
                "from_schema": 2,
                "to_schema": 2,
                "preserved_games": sorted(p.stem for p in (self.settings_dir / "live").glob("*.json")),
            }
        _require(schema == 1, "StateCorrupt", "unsupported Vela settings schema version")

        if inject_fault:
            raise VelaFixtureError("MigrationFault", "simulated mid-migration write failure")

        upgraded = copy.deepcopy(current)
        upgraded["schema_version"] = 2
        upgraded["migrated_from_version"] = OLD_VERSION
        upgraded["migration_schema_history"] = [1, 2]
        upgraded["compat_preset"] = "balanced"
        _atomic_write_bytes(ui_path, _canonical_json_bytes(upgraded))

        update_path = self.settings_dir / "update.json"
        update_meta = json.loads(update_path.read_text(encoding="utf-8"))
        update_meta["current"] = target_version
        _atomic_write_bytes(update_path, _canonical_json_bytes(update_meta))

        return {
            "migrated": True,
            "idempotent_noop": False,
            "from_schema": 1,
            "to_schema": 2,
            "preserved_games": sorted(p.stem for p in (self.settings_dir / "live").glob("*.json")),
        }

    def review_upgrade(self, zip_bytes: bytes) -> Dict[str, Any]:
        """Build a read-only StagePreview for Vela upgrade without mutating live files."""
        self._assert_open()
        state = self.read_staging_state()
        record = state["plugins"][PLUGIN_NAME]
        _require(not is_npu_locked(record["plugin_name"]), "ReadOnlyLocked", "plugin is read-only locked")
        prepared = self.prepare_update_zip(zip_bytes)
        _require(
            prepared["candidate_version"] != record["active"]["version"],
            "NoChange",
            "candidate version equals active version",
        )
        return {
            "source": SOURCE,
            "device_qa": "not_run",
            "operation": "upgrade",
            "plugin_name": PLUGIN_NAME,
            "current_version": record["active"]["version"],
            "target_version": prepared["candidate_version"],
            "zip_sha256": prepared["zip_sha256"],
            "candidate_tree_sha256": prepared["candidate_tree_sha256"],
            "will_create_backup": True,
            "will_invalidate_grants": True,
            "default_focus": "Cancel",
            "transition_count": record["transition_count"],
            "grant_epoch": record["grant_epoch"],
        }

    def stage_upgrade_with_migration(
        self,
        zip_bytes: bytes,
        *,
        confirm: bool = True,
        inject_migration_fault: bool = False,
        inject_post_swap_fault: bool = False,
    ) -> Dict[str, Any]:
        """P09b.06: backup -> staged atomic upgrade -> lossless settings migration -> grant invalidation."""
        self._assert_open()
        state = self.read_staging_state()
        record = state["plugins"][PLUGIN_NAME]
        _require(not is_npu_locked(record["plugin_name"]), "ReadOnlyLocked", "plugin is read-only locked")

        update_meta = json.loads((self.settings_dir / "update.json").read_text(encoding="utf-8"))
        pinned_digest = update_meta["latest"]["digest"]

        self._tx_seq += 1
        tx_id = f"tx-{self._tx_seq}"
        staged_dir = self.work_dir / f"stage-{tx_id}"
        try:
            candidate = _extract_verified_plugin_zip(zip_bytes, staged_dir, expected_sha256=pinned_digest)
            _require(candidate["name"] == PLUGIN_NAME, "PluginIdentityMismatch", "package identity mismatch")
            _require(candidate["version"] != record["active"]["version"], "NoChange", "candidate equals active version")

            if not confirm:
                return {
                    "source": SOURCE,
                    "device_qa": "not_run",
                    "row": "P09b.06",
                    "committed": False,
                    "cancelled_at_review": True,
                    "active_version": record["active"]["version"],
                    "filesystem_writes": 0,
                }

            # 1. Create immutable pre-update backup (plugin tree + settings snapshot).
            backup_id = f"bak-{record['active']['version']}-{tx_id}"
            backup_root = self.backups_dir / backup_id
            backup_plugin_dir = backup_root / "plugin"
            backup_settings_dir = backup_root / "settings"
            backup_root.mkdir(parents=True, exist_ok=False)
            _copy_tree_plain(self.vela_dir, backup_plugin_dir)
            _copy_tree_plain(self.settings_dir, backup_settings_dir)

            bak_plugin_sha, bak_plugin_files, bak_plugin_bytes = canonical_tree_sha256(backup_plugin_dir)
            bak_settings_sha, bak_settings_files, bak_settings_bytes = canonical_tree_sha256(backup_settings_dir)
            _require(bak_plugin_sha == record["active"]["sha256"], "PreconditionChanged",
                     "live Vela tree changed before backup")

            # 2. Atomic swap live plugin tree + migrate settings, with full compensating restore on error.
            try:
                _swap_directory_atomic(self.vela_dir, staged_dir, self.work_dir)
                if inject_post_swap_fault:
                    raise VelaFixtureError("PostSwapVerifyFailed", "simulated post-swap reload failure")
                migration = self.migrate_settings_v1_to_v2(
                    target_version=candidate["version"],
                    inject_fault=inject_migration_fault,
                )
            except VelaFixtureError as fault:
                # Compensating rollback back to exact pre-update backup bytes!
                restore_plugin_tmp = self.work_dir / f"comp-plugin-{tx_id}"
                restore_settings_tmp = self.work_dir / f"comp-settings-{tx_id}"
                _copy_tree_plain(backup_plugin_dir, restore_plugin_tmp)
                _copy_tree_plain(backup_settings_dir, restore_settings_tmp)
                _swap_directory_atomic(self.vela_dir, restore_plugin_tmp, self.work_dir)
                _swap_directory_atomic(self.settings_dir, restore_settings_tmp, self.work_dir)
                _safe_remove_tree(backup_root, boundary=self.backups_dir, ignore_missing=True)
                self.backend_health_verified = False
                return {
                    "source": SOURCE,
                    "device_qa": "not_run",
                    "row": "P09b.06",
                    "committed": False,
                    "compensated_disk_restored": True,
                    "fault_code": fault.code,
                    "active_version": record["active"]["version"],
                    "plugin_sha256_after": canonical_tree_sha256(self.vela_dir)[0],
                    "settings_sha256_after": canonical_tree_sha256(self.settings_dir)[0],
                }

            # 3. Persist staging state with backup pointer, advance transition/grant epochs, invalidate grants.
            revoked = self._invalidate_plugin_grants(PLUGIN_NAME)
            record["backup"] = {
                "backup_id": backup_id,
                "dir_name": PLUGIN_DIR_NAME,
                "identity": copy.deepcopy(record["active"]),
                "settings_sha256": bak_settings_sha,
                "settings_file_count": bak_settings_files,
                "settings_total_bytes": bak_settings_bytes,
            }
            record["active"] = {
                "name": candidate["name"],
                "version": candidate["version"],
                "api_version": candidate["api_version"],
                "root": candidate["root"],
                "sha256": candidate["sha256"],
                "file_count": candidate["file_count"],
                "total_bytes": candidate["total_bytes"],
            }
            record["transition_count"] += 1
            record["grant_epoch"] += 1
            record["pending_grant_invalidation"] = False
            self._write_staging_state(state)
            # Disk updated; backend health remains unverified until fresh Loader readback.
            self.backend_health_verified = False

            return {
                "source": SOURCE,
                "device_qa": "not_run",
                "row": "P09b.06",
                "committed": True,
                "active_version": candidate["version"],
                "backup_id": backup_id,
                "backup_plugin_sha256": bak_plugin_sha,
                "backup_settings_sha256": bak_settings_sha,
                "transition_count": record["transition_count"],
                "grant_epoch": record["grant_epoch"],
                "grants_revoked": revoked,
                "migration": migration,
                "backend_health_verified": self.backend_health_verified,
            }
        finally:
            if staged_dir.exists():
                _safe_remove_tree(staged_dir, boundary=self.work_dir, ignore_missing=True)

    # --- P09b.08: Rollback from Verified Backup ---

    def review_rollback(self, *, plugin_name: str = PLUGIN_NAME) -> Dict[str, Any]:
        """Inspect and cryptographically verify rollback backup before presenting confirmation."""
        self._assert_open()
        if is_npu_locked(plugin_name):
            raise VelaFixtureError("ReadOnlyLocked", "Odin3 NPU Power cannot be rolled back")
        state = self.read_staging_state()
        record = state["plugins"].get(plugin_name)
        _require(record is not None, "NotInstalled", "plugin absent from staging state")
        backup = record.get("backup")
        if backup is None:
            raise VelaFixtureError("NoRollbackBackup", "no backup recorded for rollback")

        backup_root = self.backups_dir / backup["backup_id"]
        backup_plugin_dir = backup_root / "plugin"
        backup_settings_dir = backup_root / "settings"
        if not backup_plugin_dir.is_dir() or not backup_settings_dir.is_dir():
            raise VelaFixtureError("BackupMissing", "backup directory missing on disk")

        observed_plugin_sha, _, _ = canonical_tree_sha256(backup_plugin_dir)
        observed_settings_sha, _, _ = canonical_tree_sha256(backup_settings_dir)
        if observed_plugin_sha != backup["identity"]["sha256"]:
            raise VelaFixtureError("DigestMismatch", "plugin backup digest mismatch")
        if observed_settings_sha != backup["settings_sha256"]:
            raise VelaFixtureError("DigestMismatch", "settings backup digest mismatch")

        return {
            "source": SOURCE,
            "device_qa": "not_run",
            "operation": "rollback",
            "plugin_name": plugin_name,
            "current_version": record["active"]["version"],
            "target_version": backup["identity"]["version"],
            "backup_id": backup["backup_id"],
            "transition_count": record["transition_count"],
            "grant_epoch": record["grant_epoch"],
            "will_invalidate_grants": True,
            "default_focus": "Cancel",
        }

    def commit_rollback(
        self,
        *,
        plugin_name: str = PLUGIN_NAME,
        confirm: bool = True,
        expected_transition: Optional[int] = None,
        expected_grant_epoch: Optional[int] = None,
    ) -> Dict[str, Any]:
        """P09b.08: atomically roll back Vela plugin + settings to verified pre-update backup."""
        self._assert_open()
        review = self.review_rollback(plugin_name=plugin_name)
        if not confirm:
            return {
                "source": SOURCE,
                "device_qa": "not_run",
                "row": "P09b.08",
                "rolled_back": False,
                "cancelled_at_review": True,
                "active_version": review["current_version"],
                "filesystem_writes": 0,
            }

        state = self.read_staging_state()
        record = state["plugins"][plugin_name]
        if expected_transition is not None and record["transition_count"] != expected_transition:
            raise VelaFixtureError("PreconditionChanged", "stale transition_count on rollback commit")
        if expected_grant_epoch is not None and record["grant_epoch"] != expected_grant_epoch:
            raise VelaFixtureError("PreconditionChanged", "stale grant_epoch on rollback commit")

        backup = record["backup"]
        backup_root = self.backups_dir / backup["backup_id"]
        backup_plugin_dir = backup_root / "plugin"
        backup_settings_dir = backup_root / "settings"

        self._tx_seq += 1
        tx_id = f"rb-{self._tx_seq}"
        staged_plugin = self.work_dir / f"plugin-{tx_id}"
        staged_settings = self.work_dir / f"settings-{tx_id}"
        try:
            _copy_tree_plain(backup_plugin_dir, staged_plugin)
            _copy_tree_plain(backup_settings_dir, staged_settings)
            _require(canonical_tree_sha256(staged_plugin)[0] == backup["identity"]["sha256"],
                     "DigestMismatch", "staged rollback plugin digest mismatch")
            _require(canonical_tree_sha256(staged_settings)[0] == backup["settings_sha256"],
                     "DigestMismatch", "staged rollback settings digest mismatch")

            _swap_directory_atomic(self.vela_dir, staged_plugin, self.work_dir)
            _swap_directory_atomic(self.settings_dir, staged_settings, self.work_dir)
        finally:
            for leftover in (staged_plugin, staged_settings):
                if leftover.exists():
                    _safe_remove_tree(leftover, boundary=self.work_dir, ignore_missing=True)

        revoked = self._invalidate_plugin_grants(plugin_name)
        record["active"] = copy.deepcopy(backup["identity"])
        record["backup"] = None
        record["transition_count"] += 1
        record["grant_epoch"] += 1
        record["pending_grant_invalidation"] = False
        self._write_staging_state(state)
        _safe_remove_tree(backup_root, boundary=self.backups_dir, ignore_missing=True)

        # Disk is restored; Loader backend health remains unproven until explicit readback.
        self.backend_health_verified = False
        return {
            "source": SOURCE,
            "device_qa": "not_run",
            "row": "P09b.08",
            "rolled_back": True,
            "native_result": "disk_restored",
            "active_version": record["active"]["version"],
            "active_sha256": record["active"]["sha256"],
            "settings_sha256": canonical_tree_sha256(self.settings_dir)[0],
            "transition_count": record["transition_count"],
            "grant_epoch": record["grant_epoch"],
            "grants_revoked": revoked,
            "backend_health_verified": self.backend_health_verified,
        }

    def reconcile_loader_readback(self, reported_loader_version: str) -> Dict[str, Any]:
        """Separate read-only Loader readback after upgrade or rollback (mirrors D04.11)."""
        self._assert_open()
        active_version = self.read_staging_state()["plugins"][PLUGIN_NAME]["active"]["version"]
        self.loader_loaded_version = reported_loader_version
        matched = reported_loader_version == active_version
        self.backend_health_verified = matched
        return {
            "source": SOURCE,
            "device_qa": "not_run",
            "disk_version": active_version,
            "loader_plugin_version": reported_loader_version,
            "version_consistent": matched,
            "backend_health_verified": self.backend_health_verified,
        }

    def close(self) -> None:
        if self._closed:
            return
        self._closed = True
        if self.root.exists():
            _require(self.root.name.startswith("agy-test-p09b-"), "UnsafeFileType", "refusing to delete non-sandbox dir")
            assert_safe_delete_path(self.root, is_dir=True, allow_host_tempdir=True)
            _safe_remove_tree(self.root, boundary=self.root, ignore_missing=True)

    def __enter__(self) -> "VelaSandbox":
        return self

    def __exit__(self, exc_type: Any, exc_val: Any, exc_tb: Any) -> None:
        self.close()


# --- Scenario Rehearsals & CLI ---


def rehearse_p09b07(*, strict_consent: bool = False) -> Dict[str, Any]:
    """Rehearse P09b.07: prepare ZIP check, unbound bridge denial, passive observer, bound B cancel."""
    with VelaSandbox(strict_consent=strict_consent) as box:
        # 1. Prepare-only verifies ZIP SHA-256 without touching installed Vela 0.25.1.
        prepared = box.prepare_update_zip(box.upgrade_zip_bytes)
        _require(prepared["prepared"] and prepared["installed_version_still"] == OLD_VERSION,
                 "PrepareFailed", "prepare modified live version")
        _require(tree_file_manifest(box.vela_dir) == box.baseline_vela_manifest,
                 "UnexpectedWrite", "prepare modified Vela files")
        _require(tree_file_manifest(box.settings_dir) == box.baseline_settings_manifest,
                 "UnexpectedWrite", "prepare modified Vela settings")

        # 2. Generic bridge rejects unbound install routes in BOTH consent modes.
        unbound_denied = True
        for route in sorted(UNBOUND_INSTALL_ROUTES):
            try:
                check_generic_bridge_route(route, strict_consent=strict_consent)
                unbound_denied = False
            except VelaFixtureError as err:
                if err.code != "UnboundInstallRouteDenied":
                    unbound_denied = False
        _require(unbound_denied, "PolicyViolation", "unbound install route was not denied")

        # 3. Passive observer samples 5-field broadcast shape and retires atomically.
        observer = PassivePromptObserver(view=7001, generation=3)
        observer.arm()
        observer.observe_discarded(
            [PLUGIN_NAME, NEW_VERSION, "fixture-p09b07-prompt", box.upgrade_zip_sha256, 0],
            active_rpc=True,
        )
        retired = observer.retire("scope_end")
        _require(retired["gate_open"] is False and retired["ownership_proven"] is False,
                 "PolicyViolation", "passive observer claimed gate_open or ownership")

        # 4. Bound native modal B press sends exact single cancel RPC + null receipt, 0 live writes.
        modal = BoundInstallPromptModal()
        modal.open_bound_prompt(
            view=7001,
            generation=3,
            owner=box.owner_id,
            request_id="fixture-p09b07-prompt",
            rpc_id=19,
            started_ms=100,
        )
        cancelled = modal.press_b(
            view=7001,
            generation=3,
            owner=box.owner_id,
            request_id="fixture-p09b07-prompt",
            now_ms=1500,
        )
        _require(cancelled["outcome"] == "Cancelled" and cancelled["b_consumed"] and cancelled["modal_retired"],
                 "CancelFailed", "bound B cancel did not produce Cancelled receipt")
        _require(modal.cancel_calls == 1 and modal.confirm_calls == 0 and modal.install_calls == 0,
                 "CancelFailed", "unexpected RPC count")
        _require(tree_file_manifest(box.vela_dir) == box.baseline_vela_manifest,
                 "UnexpectedWrite", "cancel modified live Vela files")
        redlines = box.assert_redlines_intact()

        return {
            "row": "P09b.07",
            "fixture_result": "pass",
            "prepared_zip_verified": True,
            "unbound_bridge_denied": True,
            "passive_observer_retired": True,
            "bound_b_cancelled": True,
            "cancel_calls": modal.cancel_calls,
            "live_writes": 0,
            "strict_consent": strict_consent,
            **redlines,
        }


def rehearse_p09b06_and_p09b08(*, strict_consent: bool = False) -> Tuple[Dict[str, Any], Dict[str, Any]]:
    """Rehearse P09b.06 (backup + upgrade + lossless migration) and P09b.08 (verified rollback)."""
    with VelaSandbox(strict_consent=strict_consent) as box:
        # Cancel at upgrade review produces 0 writes.
        review_cancel = box.stage_upgrade_with_migration(box.upgrade_zip_bytes, confirm=False)
        _require(review_cancel["cancelled_at_review"] and review_cancel["filesystem_writes"] == 0,
                 "CancelFailed", "upgrade review cancel mutated state")
        _require(tree_file_manifest(box.vela_dir) == box.baseline_vela_manifest,
                 "UnexpectedWrite", "upgrade review cancel touched Vela")

        # P09b.06: confirmed backup + upgrade + lossless v1 -> v2 migration.
        upgraded = box.stage_upgrade_with_migration(box.upgrade_zip_bytes, confirm=True)
        _require(upgraded["committed"] and upgraded["active_version"] == NEW_VERSION,
                 "UpgradeFailed", "staged upgrade failed")
        _require(upgraded["migration"]["migrated"] and upgraded["migration"]["to_schema"] == 2,
                 "MigrationFailed", "v1 -> v2 migration did not run")
        _require(upgraded["grants_revoked"] == 1, "GrantError", "old 0.25.1 grants were not revoked")

        # Verify per-game live/*.json & gamecfg/*.ini preserved identically after migration.
        for rel in ("live/553420.json", "live/3447040.json", "gamecfg/npusr.ini", "gamecfg/npufg.ini"):
            _require(
                tree_file_manifest(box.settings_dir)[rel] == box.baseline_settings_manifest[rel],
                "MigrationDataLoss",
                f"per-game config drifted during migration: {rel}",
            )
        # Idempotent re-migration is a no-op.
        noop = box.migrate_settings_v1_to_v2()
        _require(noop["idempotent_noop"] is True, "MigrationNotIdempotent", "second migration was not a no-op")
        reconciled_up = box.reconcile_loader_readback(NEW_VERSION)
        _require(reconciled_up["backend_health_verified"] is True, "LoaderMismatch", "upgrade readback failed")
        redlines_up = box.assert_redlines_intact()

        p09b06_report = {
            "row": "P09b.06",
            "fixture_result": "pass",
            "upgraded_version": NEW_VERSION,
            "backup_id": upgraded["backup_id"],
            "migration_v1_to_v2": True,
            "idempotent_noop_verified": True,
            "per_game_configs_preserved": True,
            "grants_revoked": upgraded["grants_revoked"],
            "transition_count": upgraded["transition_count"],
            "strict_consent": strict_consent,
            **redlines_up,
        }

        # P09b.08: cancel at rollback review preserves 0.32.1; then confirm rollback back to 0.25.1 v1.
        rb_cancel = box.commit_rollback(confirm=False)
        _require(rb_cancel["cancelled_at_review"] and rb_cancel["active_version"] == NEW_VERSION,
                 "CancelFailed", "rollback review cancel mutated state")

        rb = box.commit_rollback(
            confirm=True,
            expected_transition=upgraded["transition_count"],
            expected_grant_epoch=upgraded["grant_epoch"],
        )
        _require(rb["rolled_back"] and rb["native_result"] == "disk_restored",
                 "RollbackFailed", "rollback did not restore disk")
        _require(rb["backend_health_verified"] is False,
                 "PolicyViolation", "rollback claimed backend_health_verified before Loader readback")
        _require(rb["transition_count"] > upgraded["transition_count"],
                 "EpochError", "rollback transition_count did not advance")
        _require(rb["grant_epoch"] > upgraded["grant_epoch"],
                 "EpochError", "rollback grant_epoch did not advance")
        _require(tree_file_manifest(box.vela_dir) == box.baseline_vela_manifest,
                 "RollbackMismatch", "rolled-back Vela plugin files differ from 0.25.1 baseline")
        _require(tree_file_manifest(box.settings_dir) == box.baseline_settings_manifest,
                 "RollbackMismatch", "rolled-back Vela settings differ from v1 baseline")

        reconciled_rb = box.reconcile_loader_readback(OLD_VERSION)
        _require(reconciled_rb["backend_health_verified"] is True, "LoaderMismatch", "rollback readback failed")
        redlines_rb = box.assert_redlines_intact()

        p09b08_report = {
            "row": "P09b.08",
            "fixture_result": "pass",
            "rolled_back_version": OLD_VERSION,
            "exact_plugin_bytes_restored": True,
            "exact_settings_v1_restored": True,
            "transition_count": rb["transition_count"],
            "grant_epoch": rb["grant_epoch"],
            "loader_readback_verified": True,
            "strict_consent": strict_consent,
            **redlines_rb,
        }
        return p09b06_report, p09b08_report


def plan() -> Dict[str, Any]:
    return {
        "schema": "agy.p09b.vela-update-cancel.v1",
        "source": SOURCE,
        "synthetic_only": True,
        "device_qa": "not_run",
        "product_status": "not_run",
        "rows": {row: {"fixture_result": "not_run", "product_status": "not_run"} for row in ROWS},
    }


def rehearse(rows: Sequence[str] = ROWS, *, strict_consent: bool = False) -> Dict[str, Any]:
    _require(bool(rows) and all(row in ROWS for row in rows), "InvalidInput", "unknown P09b row requested")
    report = plan()
    report["strict_consent"] = strict_consent
    selected = set(rows)
    if "P09b.07" in selected:
        report["rows"]["P09b.07"] = {**rehearse_p09b07(strict_consent=strict_consent), "product_status": "not_run"}
    if "P09b.06" in selected or "P09b.08" in selected:
        r06, r08 = rehearse_p09b06_and_p09b08(strict_consent=strict_consent)
        if "P09b.06" in selected:
            report["rows"]["P09b.06"] = {**r06, "product_status": "not_run"}
        if "P09b.08" in selected:
            report["rows"]["P09b.08"] = {**r08, "product_status": "not_run"}
    report["fixture_status"] = "pass"
    return report


# --- Real Aurora / Decky Loader 3.3.1 / Vela Protocol & Evidence Verification ---


def is_supported_loader_version(raw: Any) -> bool:
    """Exact Python mirror of Rust `loader/manage.rs::is_supported_loader_version` (v3.3.1+ on major 3)."""
    if not isinstance(raw, str):
        return False
    if any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in raw):
        return False
    trimmed = raw.strip()
    if not trimmed or len(trimmed) > 64:
        return False
    if "/" in trimmed or "\\" in trimmed:
        return False
    stripped = trimmed[1:] if trimmed[:1] in ("v", "V") else trimmed
    core = re.split(r"[-+]", stripped, maxsplit=1)[0]
    parts = core.split(".")
    if len(parts) != 3 or not all(p.isdigit() for p in parts):
        return False
    major, minor, patch = int(parts[0]), int(parts[1]), int(parts[2])
    return major == 3 and (minor > 3 or (minor == 3 and patch >= 1))


def validate_loopback_endpoint(host: str, port: int) -> Tuple[str, int]:
    """Fail-closed loopback-only guard for live Decky Loader endpoints."""
    _require(isinstance(host, str) and host.strip().lower() in LOOPBACK_HOSTS,
             "ForbiddenHost", "Decky Loader connection must target loopback only")
    _require(type(port) is int and 1 <= port <= 65535, "InvalidInput", "invalid loopback port")
    return host.strip().lower(), port


def _contains_forbidden_npu_path(value: Any) -> bool:
    if isinstance(value, str):
        return FORBIDDEN_NPU_POWER_PREFIX in value.replace("\\", "/").strip().lower()
    if isinstance(value, (list, tuple)):
        return any(_contains_forbidden_npu_path(item) for item in value)
    if isinstance(value, dict):
        return any(_contains_forbidden_npu_path(k) or _contains_forbidden_npu_path(v) for k, v in value.items())
    return False


def contains_mock_shortcut_marker(value: Any) -> Optional[str]:
    """Detect forbidden Python mock / loopback-copy shortcuts inside real-QA evidence."""
    if isinstance(value, str):
        lowered = value.lower()
        for marker in FORBIDDEN_MOCK_MARKERS:
            if marker in lowered:
                return marker
        return None
    if isinstance(value, (list, tuple)):
        for item in value:
            found = contains_mock_shortcut_marker(item)
            if found is not None:
                return found
        return None
    if isinstance(value, dict):
        for key, item in value.items():
            found_k = contains_mock_shortcut_marker(key)
            if found_k is not None:
                return found_k
            found_v = contains_mock_shortcut_marker(item)
            if found_v is not None:
                return found_v
        return None
    return None


def _is_valid_label(text: Any, *, max_len: int = 128) -> bool:
    return (
        isinstance(text, str)
        and 0 < len(text) <= max_len
        and text == text.strip()
        and not any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in text)
        and "/" not in text
        and "\\" not in text
    )


def _is_valid_request_id(request_id: Any) -> bool:
    return (
        isinstance(request_id, str)
        and 0 < len(request_id) <= 128
        and all(0x21 <= ord(ch) <= 0x7E for ch in request_id)
    )


def _is_nonneg_int(value: Any) -> bool:
    return type(value) is int and 0 <= value < 2**63


def _is_pos_int(value: Any) -> bool:
    return type(value) is int and 0 < value < 2**63


def _is_sha256(value: Any) -> bool:
    return isinstance(value, str) and SHA256_RE.fullmatch(value) is not None and any(ch != "0" for ch in value)


class InstallPromptTicket:
    """Single-use ticket parsed from real Decky Loader 3.3.1 `loader/add_plugin_install_prompt`."""

    def __init__(
        self,
        *,
        session_id: int,
        artifact: str,
        version: str,
        request_id: str,
        sha256_hash: str,
        install_type: int,
        received_ms: int,
        deadline_ms: Optional[int] = None,
    ) -> None:
        _require(_is_pos_int(session_id), "InvalidInput", "invalid session_id")
        _require(_is_valid_label(artifact, max_len=128), "InvalidFrame", "invalid artifact in install prompt")
        if is_npu_locked(artifact) or _contains_forbidden_npu_path(artifact):
            raise VelaFixtureError("ReadOnlyLocked", "Odin3 NPU Power install prompt permanently refused")
        _require(_is_valid_label(version, max_len=64), "InvalidFrame", "invalid version in install prompt")
        _require(_is_valid_request_id(request_id), "InvalidFrame", "invalid request_id in install prompt")
        _require(
            isinstance(sha256_hash, str)
            and len(sha256_hash) <= 128
            and not any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in sha256_hash),
            "InvalidFrame",
            "invalid hash in install prompt",
        )
        _require(type(install_type) is int and install_type in VALID_INSTALL_TYPES,
                 "InvalidFrame", "invalid install_type in install prompt")
        _require(_is_nonneg_int(received_ms), "InvalidInput", "invalid received_ms")
        computed_deadline = received_ms + INSTALL_PROMPT_DEADLINE_MS if deadline_ms is None else deadline_ms
        _require(_is_nonneg_int(computed_deadline) and computed_deadline >= received_ms,
                 "InvalidInput", "invalid deadline_ms")

        self.session_id = session_id
        self.artifact = artifact
        self.version = version
        self.request_id = request_id
        self.sha256_hash = sha256_hash
        self.install_type = install_type
        self.received_ms = received_ms
        self.deadline_ms = computed_deadline
        self.consumed = False

    @classmethod
    def from_broadcast_frame(
        cls,
        frame: Any,
        *,
        session_id: int,
        received_ms: int = 0,
    ) -> "InstallPromptTicket":
        _require(
            isinstance(frame, dict)
            and frame.get("type") == 3
            and frame.get("event") == "loader/add_plugin_install_prompt",
            "InvalidFrame",
            "frame is not a loader/add_plugin_install_prompt broadcast",
        )
        args = frame.get("args")
        _require(isinstance(args, list) and len(args) == 5, "InvalidFrame",
                 "install prompt broadcast must have exact 5-field args shape")
        artifact, version, request_id, raw_hash, install_type = args
        if raw_hash is False or raw_hash is None:
            sha256_hash = ""
        elif isinstance(raw_hash, str):
            sha256_hash = raw_hash
        else:
            raise VelaFixtureError("InvalidFrame", "invalid hash field type in install prompt")
        return cls(
            session_id=session_id,
            artifact=artifact,
            version=version,
            request_id=request_id,
            sha256_hash=sha256_hash,
            install_type=install_type,
            received_ms=received_ms,
        )

    def is_expired(self, now_ms: int) -> bool:
        _require(_is_nonneg_int(now_ms), "InvalidInput", "invalid now_ms")
        return now_ms < self.received_ms or now_ms >= self.deadline_ms


class LoopbackWebSocketTransport:
    """Minimal RFC 6455 stdlib WebSocket client restricted to loopback Decky Loader 3.3.1."""

    _WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"

    def __init__(
        self,
        host: str = DEFAULT_LOADER_HOST,
        port: int = DEFAULT_LOADER_PORT,
        *,
        timeout_s: float = 8.0,
    ) -> None:
        self.host, self.port = validate_loopback_endpoint(host, port)
        _require(isinstance(timeout_s, (int, float)) and 0.1 <= float(timeout_s) <= 60.0,
                 "InvalidInput", "invalid timeout_s")
        self.timeout_s = float(timeout_s)
        self._sock: Optional[socket.socket] = None
        self._buf = bytearray()

    def _fetch_auth_token(self) -> str:
        conn = http.client.HTTPConnection(self.host, self.port, timeout=self.timeout_s)
        try:
            conn.request("GET", "/auth/token")
            resp = conn.getresponse()
            body = resp.read(4096).decode("utf-8", errors="strict").strip()
            _require(resp.status == 200 and bool(body), "LoaderAuthFailed",
                     f"GET /auth/token failed with HTTP {resp.status}")
            return body
        except (OSError, http.client.HTTPException, UnicodeDecodeError) as exc:
            raise VelaFixtureError("LoaderDisconnected", f"failed to fetch Decky auth token: {exc}") from exc
        finally:
            conn.close()

    def connect(self) -> None:
        if self._sock is not None:
            return
        token = self._fetch_auth_token()
        ws_key = base64.b64encode(os.urandom(16)).decode("ascii")
        expected_accept = base64.b64encode(
            hashlib.sha1((ws_key + self._WS_GUID).encode("ascii")).digest()
        ).decode("ascii")
        try:
            sock = socket.create_connection((self.host, self.port), timeout=self.timeout_s)
            sock.settimeout(self.timeout_s)
            handshake = (
                f"GET /ws?auth={token} HTTP/1.1\r\n"
                f"Host: {self.host}:{self.port}\r\n"
                "Upgrade: websocket\r\n"
                "Connection: Upgrade\r\n"
                f"Sec-WebSocket-Key: {ws_key}\r\n"
                "Sec-WebSocket-Version: 13\r\n\r\n"
            ).encode("ascii")
            sock.sendall(handshake)
            header_buf = bytearray()
            while b"\r\n\r\n" not in header_buf:
                chunk = sock.recv(4096)
                if not chunk:
                    raise VelaFixtureError("LoaderDisconnected", "EOF during WebSocket handshake")
                header_buf.extend(chunk)
                _require(len(header_buf) <= 16384, "InvalidFrame", "oversize WebSocket handshake")
            split_idx = header_buf.index(b"\r\n\r\n")
            raw_headers = header_buf[:split_idx].decode("iso-8859-1")
            self._buf = bytearray(header_buf[split_idx + 4:])
            lines = raw_headers.split("\r\n")
            _require(bool(lines) and "101" in lines[0], "LoaderAuthFailed", "WebSocket upgrade rejected")
            headers = {}
            for line in lines[1:]:
                if ":" in line:
                    k, v = line.split(":", 1)
                    headers[k.strip().lower()] = v.strip()
            _require(headers.get("sec-websocket-accept") == expected_accept,
                     "InvalidFrame", "WebSocket accept digest mismatch")
            self._sock = sock
        except VelaFixtureError:
            self.close()
            raise
        except OSError as exc:
            self.close()
            raise VelaFixtureError("LoaderDisconnected", f"WebSocket connect failed: {exc}") from exc

    def _read_exact(self, n: int) -> bytes:
        assert self._sock is not None
        while len(self._buf) < n:
            try:
                chunk = self._sock.recv(max(4096, n - len(self._buf)))
            except socket.timeout as exc:
                raise VelaFixtureError("RpcTimeout", "timed out waiting for Decky Loader frame") from exc
            except OSError as exc:
                raise VelaFixtureError("LoaderDisconnected", f"socket read failed: {exc}") from exc
            if not chunk:
                raise VelaFixtureError("LoaderDisconnected", "Decky Loader closed WebSocket")
            self._buf.extend(chunk)
        out = bytes(self._buf[:n])
        del self._buf[:n]
        return out

    def send_frame(self, payload: Dict[str, Any]) -> None:
        if self._sock is None:
            self.connect()
        assert self._sock is not None
        data = json.dumps(payload, separators=(",", ":"), ensure_ascii=True).encode("utf-8")
        _require(len(data) <= MAX_WS_FRAME_BYTES, "LimitExceeded", "outbound WebSocket frame too large")
        mask = os.urandom(4)
        masked = bytes(b ^ mask[i & 3] for i, b in enumerate(data))
        length = len(data)
        if length < 126:
            header = bytes([0x81, 0x80 | length]) + mask
        elif length < 65536:
            header = bytes([0x81, 0xFE]) + struct.pack("!H", length) + mask
        else:
            header = bytes([0x81, 0xFF]) + struct.pack("!Q", length) + mask
        try:
            self._sock.sendall(header + masked)
        except OSError as exc:
            raise VelaFixtureError("LoaderDisconnected", f"socket send failed: {exc}") from exc

    def recv_frame(self, timeout_s: Optional[float] = None) -> Dict[str, Any]:
        if self._sock is None:
            self.connect()
        assert self._sock is not None
        if timeout_s is not None:
            self._sock.settimeout(float(timeout_s))
        while True:
            hdr = self._read_exact(2)
            opcode = hdr[0] & 0x0F
            masked = (hdr[1] & 0x80) != 0
            length = hdr[1] & 0x7F
            if length == 126:
                length = struct.unpack("!H", self._read_exact(2))[0]
            elif length == 127:
                length = struct.unpack("!Q", self._read_exact(8))[0]
            _require(length <= MAX_WS_FRAME_BYTES, "LimitExceeded", "inbound WebSocket frame too large")
            mask_key = self._read_exact(4) if masked else b""
            body = self._read_exact(length)
            if masked:
                body = bytes(b ^ mask_key[i & 3] for i, b in enumerate(body))
            if opcode == 0x8:
                raise VelaFixtureError("LoaderDisconnected", "Decky Loader sent close frame")
            if opcode == 0x9:
                # Reply to ping with pong frame.
                pong_mask = os.urandom(4)
                masked_pong = bytes(b ^ pong_mask[i & 3] for i, b in enumerate(body))
                self._sock.sendall(bytes([0x8A, 0x80 | len(body)]) + pong_mask + masked_pong)
                continue
            if opcode == 0xA:
                continue
            _require(opcode == 0x1, "InvalidFrame", f"unexpected WebSocket opcode {opcode}")
            try:
                parsed = json.loads(body.decode("utf-8"))
            except (UnicodeDecodeError, ValueError) as exc:
                raise VelaFixtureError("InvalidFrame", "malformed JSON frame from Decky Loader") from exc
            _require(isinstance(parsed, dict), "InvalidFrame", "Decky Loader frame must be a JSON object")
            return parsed

    def close(self) -> None:
        if self._sock is not None:
            try:
                self._sock.close()
            finally:
                self._sock = None
                self._buf.clear()


class RealDeckyLoaderClient:
    """Real Decky Loader v3.3.1 JSON-RPC & event client mirroring `loader/{standard,manage}.rs`.

    Speaks exact wire frames (`type 0` call, `type 1` reply, `type 2/-1` error,
    `type 3` event) over either `LoopbackWebSocketTransport` (live Odin 3) or an
    injected protocol transport for deterministic unit verification.
    """

    def __init__(self, transport: Any, *, session_id: int = 1) -> None:
        _require(_is_pos_int(session_id), "InvalidInput", "invalid session_id")
        self.transport = transport
        self.session_id = session_id
        self._next_rpc_id = 0
        self.sent_frames: List[Dict[str, Any]] = []
        self.received_events: List[Dict[str, Any]] = []
        self.cancel_calls = 0
        self.confirm_calls = 0
        self.install_calls = 0
        self.reload_calls = 0

    def _alloc_rpc_id(self) -> int:
        self._next_rpc_id += 1
        return self._next_rpc_id

    def _call_rpc(
        self,
        route: str,
        args: List[Any],
        *,
        timeout_s: float = 12.0,
        max_interleaved_events: int = 64,
    ) -> Tuple[Dict[str, Any], Dict[str, Any]]:
        rpc_id = self._alloc_rpc_id()
        req = {"type": 0, "id": rpc_id, "route": route, "args": args}
        self.sent_frames.append(copy.deepcopy(req))
        self.transport.send_frame(req)

        for _ in range(max_interleaved_events + 1):
            frame = self.transport.recv_frame(timeout_s=timeout_s)
            _require(isinstance(frame, dict), "InvalidFrame", "non-object frame from Decky Loader")
            ftype = frame.get("type")
            if ftype == 3:
                self.received_events.append(copy.deepcopy(frame))
                continue
            if ftype in (2, -1) and frame.get("id") == rpc_id:
                exc_text = str(frame.get("exception") or frame.get("error") or "Loader RPC error")
                raise VelaFixtureError("RpcError", f"{route} failed: {exc_text}")
            if ftype == 1:
                _require(frame.get("id") == rpc_id and "result" in frame,
                         "InvalidAck", f"mismatched reply id or missing result for {route}")
                return req, frame
            raise VelaFixtureError("InvalidAck", f"unexpected reply frame for {route}: {frame!r}")
        raise VelaFixtureError("RpcTimeout", f"exceeded interleaved event budget waiting for {route}")

    def read_loader_snapshot(self, *, loader_version: Optional[str] = None) -> Dict[str, Any]:
        """Strictly read-only Decky Loader 3.3.1 catalog & settings snapshot (`backend_health_verified=False`)."""
        if loader_version is None:
            _, ver_reply = self._call_rpc("utilities/get_version", [])
            version_str = ver_reply.get("result")
        else:
            version_str = loader_version
        _require(isinstance(version_str, str) and bool(version_str.strip()),
                 "InvalidAck", "missing loader version")
        version_supported = is_supported_loader_version(version_str)

        _, plugins_reply = self._call_rpc("loader/get_plugins", [])
        raw_plugins = plugins_reply.get("result")
        _require(isinstance(raw_plugins, list), "InvalidAck", "loader/get_plugins result must be list")

        _, order_reply = self._call_rpc("utilities/settings/get", ["pluginOrder", []])
        _, hidden_reply = self._call_rpc("utilities/settings/get", ["hiddenPlugins", []])
        _, disabled_reply = self._call_rpc("utilities/settings/get", ["disabled_plugins", []])
        _, alpha_reply = self._call_rpc("utilities/settings/get", ["sortPlugins", False])

        order = order_reply.get("result") if isinstance(order_reply.get("result"), list) else []
        hidden = hidden_reply.get("result") if isinstance(hidden_reply.get("result"), list) else []
        saved_disabled = disabled_reply.get("result") if isinstance(disabled_reply.get("result"), list) else []
        alphabetical = bool(alpha_reply.get("result"))

        plugins: Dict[str, Dict[str, Any]] = {}
        inconsistent: List[str] = []
        enabled_count = 0
        disabled_count = 0
        hidden_set = set(str(x) for x in hidden)
        saved_disabled_set = set(str(x) for x in saved_disabled)

        for item in raw_plugins:
            _require(isinstance(item, dict) and isinstance(item.get("name"), str),
                     "InvalidAck", "malformed plugin entry in loader/get_plugins")
            name = item["name"]
            mem_disabled = bool(item.get("disabled", False))
            is_saved_disabled = name in saved_disabled_set
            consistent = mem_disabled == is_saved_disabled
            if not consistent:
                inconsistent.append(name)
            elif mem_disabled:
                disabled_count += 1
            else:
                enabled_count += 1
            plugins[name] = {
                "name": name,
                "version": item.get("version"),
                "disabled": mem_disabled,
                "saved_disabled": is_saved_disabled,
                "hidden": name in hidden_set,
                "consistent": consistent,
            }

        inconsistent.sort()
        return {
            "loader_version": version_str,
            "version_supported": version_supported,
            "connected": True,
            "plugins": plugins,
            "settings": {
                "order": list(order),
                "hidden": list(hidden),
                "disabled": list(saved_disabled),
                "alphabetical": alphabetical,
            },
            "loader_health": {
                "connected": True,
                "loader_version": version_str,
                "version_supported": version_supported,
                "total_plugins": len(plugins),
                "enabled_plugins": enabled_count,
                "disabled_plugins": disabled_count,
                "hidden_plugins": sum(1 for p in plugins.values() if p["hidden"]),
                "inconsistent_count": len(inconsistent),
                "inconsistent_plugins": inconsistent,
                "quarantined_count": 0,
                "backend_health_verified": False,
            },
        }

    def await_install_prompt(
        self,
        *,
        expected_artifact: str = PLUGIN_NAME,
        now_ms: int = 0,
        timeout_s: float = 15.0,
        max_frames: int = 64,
    ) -> InstallPromptTicket:
        """Await a 5-field `loader/add_plugin_install_prompt` broadcast from Decky Loader."""
        _require(not is_npu_locked(expected_artifact), "ReadOnlyLocked",
                 "Odin3 NPU Power install prompts are permanently locked")
        for _ in range(max_frames):
            frame = self.transport.recv_frame(timeout_s=timeout_s)
            _require(isinstance(frame, dict), "InvalidFrame", "non-object frame while awaiting install prompt")
            if frame.get("type") == 3:
                self.received_events.append(copy.deepcopy(frame))
                if frame.get("event") == "loader/add_plugin_install_prompt":
                    ticket = InstallPromptTicket.from_broadcast_frame(
                        frame, session_id=self.session_id, received_ms=now_ms
                    )
                    if ticket.artifact == expected_artifact:
                        return ticket
        raise VelaFixtureError("PromptTimeout", f"did not receive install prompt for {expected_artifact}")

    def decide_install_prompt(
        self,
        ticket: InstallPromptTicket,
        decision: str,
        *,
        now_ms: int,
        timeout_s: float = 12.0,
    ) -> Dict[str, Any]:
        """Atomically consume a single-use install prompt ticket and dispatch one native RPC."""
        _require(isinstance(ticket, InstallPromptTicket), "InvalidInput", "expected InstallPromptTicket")
        _require(decision in ("cancel", "confirm"), "InvalidInput", "decision must be 'cancel' or 'confirm'")
        if ticket.consumed:
            raise VelaFixtureError("TicketAlreadyConsumed", "install prompt ticket already consumed")
        if ticket.session_id != self.session_id:
            raise VelaFixtureError("SessionMismatch", "install prompt ticket belongs to another session")
        if is_npu_locked(ticket.artifact) or _contains_forbidden_npu_path(ticket.artifact):
            raise VelaFixtureError("ReadOnlyLocked", "Odin3 NPU Power install decisions are permanently locked")
        if ticket.is_expired(now_ms):
            ticket.consumed = True
            raise VelaFixtureError("DeadlineExpired", "install prompt 30s deadline expired before decision")

        # Consume atomically BEFORE sending RPC so retries/double-B never double-dispatch.
        ticket.consumed = True
        route = "utilities/cancel_plugin_install" if decision == "cancel" else "utilities/confirm_plugin_install"
        if decision == "cancel":
            self.cancel_calls += 1
        else:
            self.confirm_calls += 1

        req, reply = self._call_rpc(route, [ticket.request_id], timeout_s=timeout_s)
        exact_null_ack = (
            set(reply.keys()) == {"type", "id", "result"}
            and type(reply["type"]) is int
            and reply["type"] == 1
            and type(reply["id"]) is int
            and reply["id"] == req["id"]
            and reply["result"] is None
        )
        if not exact_null_ack:
            raise VelaFixtureError("InvalidAck", f"{route} did not return exact null ACK: {reply!r}")

        return {
            "decision": decision,
            "outcome": "Cancelled" if decision == "cancel" else "Confirmed",
            "toast_text": "Cancelled" if decision == "cancel" else "Install decision sent to Decky Loader",
            "artifact": ticket.artifact,
            "version": ticket.version,
            "request_id": ticket.request_id,
            "install_type": ticket.install_type,
            "rpc_ack_only": True,
            "backend_health_verified": False,
            "request": req,
            "receipt": reply,
        }

    def reload_plugin(
        self,
        plugin_name: str,
        *,
        expected_version: Optional[str] = None,
        timeout_s: float = 12.0,
        max_event_frames: int = 8,
    ) -> Dict[str, Any]:
        """Dispatch `loader/reload_plugin` and observe whether matching `loader/import_plugin` arrived."""
        _require(_is_valid_label(plugin_name, max_len=128), "InvalidInput", "invalid plugin_name")
        if is_npu_locked(plugin_name) or _contains_forbidden_npu_path(plugin_name):
            raise VelaFixtureError("ReadOnlyLocked", "Odin3 NPU Power cannot be reloaded")
        self.reload_calls += 1
        before_events = len(self.received_events)
        req, reply = self._call_rpc("loader/reload_plugin", [plugin_name], timeout_s=timeout_s)
        exact_null_ack = (
            set(reply.keys()) == {"type", "id", "result"}
            and reply["type"] == 1
            and reply["id"] == req["id"]
            and reply["result"] is None
        )
        if not exact_null_ack:
            raise VelaFixtureError("InvalidAck", "loader/reload_plugin returned non-null ACK")

        def _matches_import(ev: Dict[str, Any]) -> bool:
            if ev.get("type") != 3 or ev.get("event") != "loader/import_plugin":
                return False
            args = ev.get("args")
            if not isinstance(args, list) or not args or args[0] != plugin_name:
                return False
            if expected_version is not None and len(args) >= 2 and args[1] != expected_version:
                return False
            return True

        import_observed = any(_matches_import(ev) for ev in self.received_events[before_events:])
        for _ in range(max_event_frames):
            if import_observed:
                break
            try:
                frame = self.transport.recv_frame(timeout_s=0.5)
            except VelaFixtureError as err:
                if err.code == "RpcTimeout":
                    break
                raise
            if isinstance(frame, dict) and frame.get("type") == 3:
                self.received_events.append(copy.deepcopy(frame))
                if _matches_import(frame):
                    import_observed = True
                    break

        return {
            "plugin": plugin_name,
            "request": req,
            "receipt": reply,
            "outcome": "verified" if import_observed else "queued_unverified",
            "import_observed": import_observed,
            "backend_health_verified": False,
        }

    def verify_live_update_cancel_flow(
        self,
        *,
        expected_plugin: str = PLUGIN_NAME,
        expected_old_version: str = OLD_VERSION,
        expected_new_version: str = NEW_VERSION,
        now_ms_provider: Optional[Callable[[], int]] = None,
    ) -> Dict[str, Any]:
        """Run end-to-end real Decky Loader 3.3.1 update-prompt -> cancel -> snapshot verification."""
        clock = now_ms_provider or (lambda: 1000)
        baseline = self.read_loader_snapshot()
        _require(baseline["version_supported"], "UnsupportedLoader", "Decky Loader version < 3.3.1")
        _require(baseline["loader_health"]["inconsistent_count"] == 0,
                 "LoaderInconsistent", "baseline Decky Loader state is inconsistent")
        _require(expected_plugin in baseline["plugins"], "NotInstalled",
                 f"{expected_plugin} absent from Decky Loader baseline")
        _require(baseline["plugins"][expected_plugin]["version"] == expected_old_version,
                 "VersionMismatch", f"expected baseline {expected_old_version}")

        ticket = self.await_install_prompt(expected_artifact=expected_plugin, now_ms=clock())
        _require(ticket.version == expected_new_version, "VersionMismatch",
                 f"unexpected candidate version {ticket.version}")
        _require(ticket.install_type == INSTALL_TYPE_UPDATE, "InvalidFrame",
                 f"expected Update install_type (2), got {ticket.install_type}")

        receipt = self.decide_install_prompt(ticket, "cancel", now_ms=clock() + 500)
        after = self.read_loader_snapshot()
        _require(after["plugins"] == baseline["plugins"], "UnexpectedWrite",
                 "Loader plugin catalog changed after cancel_plugin_install")
        _require(after["settings"] == baseline["settings"], "UnexpectedWrite",
                 "Loader settings changed after cancel_plugin_install")
        _require(self.cancel_calls == 1 and self.confirm_calls == 0 and self.install_calls == 0,
                 "PolicyViolation", "unexpected install/confirm RPC emitted during cancel")

        return {
            "schema": REAL_VERIFIER_SCHEMA,
            "row": "P09b.07",
            "execution_mode": "real_aurora_loader",
            "loader_version": baseline["loader_version"],
            "plugin": expected_plugin,
            "baseline_version": expected_old_version,
            "candidate_version": expected_new_version,
            "cancel_receipt": receipt,
            "cancel_calls": self.cancel_calls,
            "confirm_calls": self.confirm_calls,
            "install_calls": self.install_calls,
            "catalog_unchanged": True,
            "backend_health_verified": False,
        }


def verify_real_management_telemetry(
    telemetry: Any,
    required_phases: Sequence[str],
    expected_operation: Optional[str],
    expected_notice: Optional[str] = None,
) -> List[str]:
    """Validate real `aurora-qa-state.json` `decky_management` snapshots fail-closed."""
    problems: List[str] = []
    if not isinstance(telemetry, dict):
        return ["missing or invalid decky_management telemetry map"]
    for phase in required_phases:
        snap = telemetry.get(phase)
        if not isinstance(snap, dict):
            problems.append(f"missing decky_management telemetry for phase {phase}")
            continue
        if snap.get("open") is not True:
            problems.append(f"decky_management not open during phase {phase}")
        route = snap.get("route")
        if route not in ALLOWED_MANAGEMENT_ROUTES:
            problems.append(f"invalid decky_management route in phase {phase}: {route!r}")
        stage_op = snap.get("stage_operation")
        if stage_op not in ALLOWED_STAGE_OPERATIONS:
            problems.append(f"invalid stage_operation in phase {phase}: {stage_op!r}")
        lh = snap.get("loader_health")
        if not isinstance(lh, dict):
            problems.append(f"missing loader_health in phase {phase}")
            continue
        if lh.get("connected") is not True or not is_supported_loader_version(lh.get("loader_version")):
            problems.append(f"unhealthy or unsupported Decky Loader in phase {phase}")
        if lh.get("version_supported") is not True:
            problems.append(f"version_supported=False in phase {phase}")
        if lh.get("backend_health_verified") is not False:
            problems.append(f"Loader metadata falsely claimed backend_health_verified in phase {phase}")
        if type(lh.get("inconsistent_count")) is not int or lh["inconsistent_count"] != 0:
            problems.append(f"Loader inconsistent_count != 0 in phase {phase}")
        if phase.startswith("review") and expected_operation is not None:
            if route != "stage_review" or stage_op != expected_operation:
                problems.append(f"{phase} did not witness stage_review for {expected_operation}")
        if phase == "cancelled":
            if stage_op is not None or snap.get("pending_upgrade_reconcile") is True:
                problems.append("cancelled phase retained an active stage or pending reconcile")
        if phase == "outcome" and expected_notice is not None:
            if snap.get("notice") != expected_notice:
                problems.append(f"outcome notice {snap.get('notice')!r} != {expected_notice!r}")
    return problems


def verify_real_aurora_vela_run(evidence: Dict[str, Any]) -> Dict[str, Any]:
    """Fail-closed verifier for real Odin 3 Aurora/Loader/Vela evidence (`P09b.06`, `P09b.07`, `P09b.08`).

    Rejects ALL Python `shutil` / loopback mock shortcuts (`MockShortcutRejected`).
    Never auto-promotes SSoT; emits `REVIEW_READY` only when real Aurora binary,
    real Decky Loader 3.3.1 RPC traces, real `decky_management` telemetry, exact
    disk/settings SHA-256 readbacks, and NPU zero-write redlines all pass.
    """
    _require(isinstance(evidence, dict), "InvalidInput", "evidence must be a JSON object")
    row = evidence.get("row")
    _require(row in ROWS, "InvalidInput", f"unsupported P09b row: {row!r}")

    problems: List[str] = []
    mock_marker = contains_mock_shortcut_marker(evidence)
    if mock_marker is not None or evidence.get("synthetic_only") is True:
        problems.append(f"MockShortcutRejected: forbidden mock shortcut detected ({mock_marker or 'synthetic_only'})")
    if evidence.get("execution_mode") != "real_aurora_loader":
        problems.append("MockShortcutRejected: execution_mode must be 'real_aurora_loader'")

    # 1. Real Aurora process / build provenance.
    if not _is_pos_int(evidence.get("aurora_pid")):
        problems.append("missing positive aurora_pid")
    if not _is_sha256(evidence.get("binary_sha256")):
        problems.append("missing valid Aurora binary_sha256")
    commit = evidence.get("commit")
    if not isinstance(commit, str) or COMMIT_SHA1_RE.fullmatch(commit) is None:
        problems.append("missing 40-char git commit SHA")

    # 2. Real Decky Loader 3.3.1 RPC transcript (proves live Loader participation, zero unbound shortcuts).
    rpc_trace = evidence.get("loader_rpc_trace")
    if not isinstance(rpc_trace, list) or not rpc_trace:
        problems.append("MockShortcutRejected: empty loader_rpc_trace (zero Decky Loader RPCs executed)")
        rpc_trace = []
    routes_seen: List[str] = []
    for idx, entry in enumerate(rpc_trace):
        if not isinstance(entry, dict) or not isinstance(entry.get("route"), str):
            problems.append(f"malformed loader_rpc_trace[{idx}]")
            continue
        route = entry["route"]
        routes_seen.append(route)
        if entry.get("origin") == "generic_plugin_bridge" and route in UNBOUND_INSTALL_ROUTES:
            problems.append(f"PolicyViolation: unbound plugin bridge invoked {route}")
        args = entry.get("args")
        if _contains_forbidden_npu_path(args) or (
            isinstance(args, list) and any(isinstance(a, str) and is_npu_locked(a) for a in args)
        ):
            problems.append(f"ReadOnlyLocked: Loader RPC targeted NPU-locked resource at index {idx}")

    # 3. Redlines (Odin3 NPU Power + /run/vela-npu/power + sibling plugins).
    redlines = evidence.get("redlines")
    if not isinstance(redlines, dict):
        problems.append("missing redlines block")
    else:
        if not _is_sha256(redlines.get("npu_plugin_sha256_before")) or (
            redlines.get("npu_plugin_sha256_before") != redlines.get("npu_plugin_sha256_after")
        ):
            problems.append("ReadOnlyLocked: Odin3 NPU Power plugin tree SHA-256 missing or mutated")
        if redlines.get("npu_power_writes") != 0:
            problems.append("ReadOnlyLocked: non-zero writes to /run/vela-npu/power")
        if redlines.get("npu_updater_procs") != 0:
            problems.append("ReadOnlyLocked: NPU updater process executed")
        if not _is_sha256(redlines.get("sibling_plugins_sha256_before")) or (
            redlines.get("sibling_plugins_sha256_before") != redlines.get("sibling_plugins_sha256_after")
        ):
            problems.append("sibling plugins mutated during Vela lifecycle")

    # 4. Row-specific real Aurora/Loader/Vela verification.
    if row == "P09b.07":
        if "utilities/cancel_plugin_install" not in routes_seen:
            problems.append("missing utilities/cancel_plugin_install RPC in loader_rpc_trace")
        if "utilities/confirm_plugin_install" in routes_seen:
            problems.append("confirm_plugin_install emitted during cancel verification")
        prompt = evidence.get("install_prompt")
        if not isinstance(prompt, dict):
            problems.append("missing install_prompt capture")
        else:
            if prompt.get("default_focus") != "Cancel":
                problems.append("native install prompt default focus was not Cancel")
            if prompt.get("install_type") not in VALID_INSTALL_TYPES:
                problems.append("invalid install_type on install_prompt")
            if prompt.get("toast_text") not in ("Cancelled", "已取消"):
                problems.append("missing Cancelled / 已取消 post-ACK toast observation")
        cancel_rpc = next(
            (e for e in rpc_trace if isinstance(e, dict) and e.get("route") == "utilities/cancel_plugin_install"),
            None,
        )
        if cancel_rpc is not None:
            reply = cancel_rpc.get("reply")
            if not (
                isinstance(reply, dict)
                and reply.get("type") == 1
                and reply.get("id") == cancel_rpc.get("id")
                and "result" in reply
                and reply["result"] is None
            ):
                problems.append("cancel_plugin_install reply was not exact null ACK")
        before = evidence.get("baseline") or {}
        after = evidence.get("after_cancel") or {}
        for field in ("plugin_sha256", "settings_sha256", "update_json_sha256"):
            if not _is_sha256(before.get(field)) or before.get(field) != after.get(field):
                problems.append(f"P09b.07 cancel did not preserve exact {field}")
        if before.get("version") != OLD_VERSION or after.get("version") != OLD_VERSION:
            problems.append("P09b.07 version drifted from 0.25.1")

    elif row == "P09b.06":
        problems.extend(
            verify_real_management_telemetry(
                evidence.get("decky_management"),
                ("baseline", "review-cancel", "cancelled", "review-confirm", "outcome", "refreshed"),
                expected_operation="upgrade",
            )
        )
        if not any(r in ("loader/reload_plugin", "loader/import_plugins", "utilities/confirm_plugin_install") for r in routes_seen):
            problems.append("MockShortcutRejected: no real Decky Loader upgrade/reload RPC recorded for P09b.06")
        if "loader/get_plugins" not in routes_seen:
            problems.append("missing independent loader/get_plugins readback for P09b.06")
        cw = evidence.get("cancel_writes") or {}
        if any(cw.get(k) != 0 for k in ("live_package", "settings", "saved_grants", "loader")):
            problems.append("P09b.06 cancel-at-review performed non-zero writes")
        before = evidence.get("baseline") or {}
        cancelled = evidence.get("cancelled") or {}
        upgraded = evidence.get("upgraded") or {}
        if before != cancelled:
            problems.append("P09b.06 cancelled snapshot differs from baseline")
        if not (_is_sha256(before.get("plugin_sha256")) and _is_sha256(upgraded.get("plugin_sha256"))):
            problems.append("P09b.06 missing plugin SHA-256 digests")
        elif before["plugin_sha256"] == upgraded["plugin_sha256"]:
            problems.append("P09b.06 plugin tree SHA-256 unchanged after upgrade")
        if not (
            _is_nonneg_int(before.get("transition_count"))
            and _is_nonneg_int(upgraded.get("transition_count"))
            and before["transition_count"] < upgraded["transition_count"]
        ):
            problems.append("P09b.06 staging transition_count did not strictly advance")
        if not (
            _is_nonneg_int(before.get("grant_epoch"))
            and _is_nonneg_int(upgraded.get("grant_epoch"))
            and before["grant_epoch"] < upgraded["grant_epoch"]
        ):
            problems.append("P09b.06 grant_epoch did not strictly advance")
        if before.get("version") != OLD_VERSION or upgraded.get("version") != NEW_VERSION:
            problems.append("P09b.06 version did not transition 0.25.1 -> 0.32.1")
        if upgraded.get("loader_plugin_version") != NEW_VERSION:
            problems.append("P09b.06 refreshed Loader version does not match 0.32.1")
        mig = evidence.get("migration") or {}
        if mig.get("from_schema") != 1 or mig.get("to_schema") != 2:
            problems.append("P09b.06 migration did not record schema v1 -> v2")
        if mig.get("user_prefs_preserved") is not True or mig.get("per_game_configs_preserved") is not True:
            problems.append("P09b.06 lossless settings/per-game config preservation not verified")

    elif row == "P09b.08":
        problems.extend(
            verify_real_management_telemetry(
                evidence.get("decky_management"),
                ("baseline", "review-cancel", "cancelled", "review-confirm", "outcome", "refreshed"),
                expected_operation="rollback",
                expected_notice="disk_restored",
            )
        )
        if not any(r in ("loader/reload_plugin", "loader/import_plugins") for r in routes_seen):
            problems.append("MockShortcutRejected: no real Decky Loader reload RPC recorded for P09b.08")
        if "loader/get_plugins" not in routes_seen:
            problems.append("missing independent loader/get_plugins readback for P09b.08")
        cw = evidence.get("cancel_writes") or {}
        if any(cw.get(k) != 0 for k in ("live_package", "settings", "saved_grants", "loader")):
            problems.append("P09b.08 cancel-at-rollback-review performed non-zero writes")
        pre_upgrade = evidence.get("pre_upgrade_baseline") or {}
        before_rb = evidence.get("baseline") or {}
        cancelled = evidence.get("cancelled") or {}
        restored = evidence.get("rolled_back") or {}
        if before_rb != cancelled:
            problems.append("P09b.08 cancelled rollback snapshot differs from upgraded baseline")
        if not _is_sha256(pre_upgrade.get("plugin_sha256")) or restored.get("plugin_sha256") != pre_upgrade.get("plugin_sha256"):
            problems.append("P09b.08 rollback did not restore exact 0.25.1 plugin SHA-256")
        if not _is_sha256(pre_upgrade.get("settings_sha256")) or restored.get("settings_sha256") != pre_upgrade.get("settings_sha256"):
            problems.append("P09b.08 rollback did not restore exact v1 settings SHA-256")
        if not (
            _is_nonneg_int(before_rb.get("transition_count"))
            and _is_nonneg_int(restored.get("transition_count"))
            and before_rb["transition_count"] < restored["transition_count"]
        ):
            problems.append("P09b.08 rollback transition_count did not strictly advance")
        if not (
            _is_nonneg_int(before_rb.get("grant_epoch"))
            and _is_nonneg_int(restored.get("grant_epoch"))
            and before_rb["grant_epoch"] < restored["grant_epoch"]
        ):
            problems.append("P09b.08 rollback grant_epoch did not strictly advance")
        if evidence.get("native_result") != "disk_restored":
            problems.append("P09b.08 native_result must be 'disk_restored'")
        if restored.get("version") != OLD_VERSION or restored.get("loader_plugin_version") != OLD_VERSION:
            problems.append("P09b.08 refreshed disk and Loader version did not return to 0.25.1")

    mock_detected = any("MockShortcutRejected" in p for p in problems)
    verdict = "NO_GO" if problems else "REVIEW_READY"
    return {
        "schema": REAL_VERIFIER_SCHEMA,
        "row": row,
        "verdict": verdict,
        "pass": False,
        "device_qa": "observed" if not mock_detected else "rejected_mock",
        "product_status": "requires_device_review" if verdict == "REVIEW_READY" else "rejected",
        "mock_shortcuts_detected": mock_detected,
        "problems": problems,
    }


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "action",
        nargs="?",
        choices=("plan", "rehearse", "verify-real", "probe-loader"),
        default="plan",
    )
    parser.add_argument("--row", choices=ROWS, action="append", dest="rows")
    parser.add_argument("--strict-consent", action="store_true")
    parser.add_argument("--evidence", type=str, default=None, help="Path to real Aurora/Loader evidence JSON")
    parser.add_argument("--host", type=str, default=DEFAULT_LOADER_HOST)
    parser.add_argument("--port", type=int, default=DEFAULT_LOADER_PORT)
    args = parser.parse_args(argv)
    try:
        if args.action == "plan":
            result = plan()
            code = 0
        elif args.action == "rehearse":
            selected = tuple(args.rows) if args.rows else ROWS
            result = rehearse(selected, strict_consent=args.strict_consent)
            code = 0
        elif args.action == "verify-real":
            _require(isinstance(args.evidence, str) and bool(args.evidence.strip()),
                     "InvalidInput", "--evidence path is required for verify-real")
            ev_path = Path(args.evidence)
            _assert_plain_regular_file(ev_path)
            payload = json.loads(ev_path.read_text(encoding="utf-8"))
            result = verify_real_aurora_vela_run(payload)
            code = 0 if result["verdict"] == "REVIEW_READY" else 1
        else:
            transport = LoopbackWebSocketTransport(args.host, args.port)
            try:
                client = RealDeckyLoaderClient(transport)
                result = client.read_loader_snapshot()
            finally:
                transport.close()
            code = 0
    except (VelaFixtureError, ValueError, OSError) as error:
        result = plan()
        result["fixture_status"] = "blocked"
        result["error_code"] = getattr(error, "code", "InvalidInput")
        result["error"] = getattr(error, "message", str(error))
        code = 2
    print(json.dumps(result, indent=2, sort_keys=True))
    return code


if __name__ == "__main__":
    raise SystemExit(main())
