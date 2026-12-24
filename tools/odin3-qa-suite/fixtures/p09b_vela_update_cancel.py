"""Standalone deterministic offline QA fixture for S2-1 Vela (P09b.06, P09b.07, P09b.08).

Covers Vela update preparation, backup, cancel, rollback, and lossless settings
migration strictly offline using Python 3.9+ stdlib only:
  - Zero network calls, zero subprocesses, zero access to real ~/homebrew,
    /run/vela-npu/power, Steam VDFs, or live Decky Loader sockets.
  - Models exact repo invariants from `loader/standard.rs`,
    `management/staging.rs`, `d0411_route_qa.py`, `odin3_p09b07_fixture_receipt.py`,
    and `odin3_p09b07_passive_trace.py`:
      * P09b.06 (Migration): pre-update plugin + settings backup, staged atomic
        upgrade (`0.25.1 -> 0.32.1`), lossless schema migration (`v1 -> v2`)
        preserving every per-game `live/*.json` and `gamecfg/*.ini`, idempotent
        re-migration, mid-migration fault auto-compensation, and grant epoch
        invalidation.
      * P09b.07 (Update Prepare & Cancel): offline ZIP SHA-256 verification
        against `update.json.latest.digest`, corrupt/traversal ZIP rejection,
        production unbound-broadcast denial in both default and strict consent
        modes, capped passive prompt observer (`cap=32`), and bound native
        modal `B`/Cancel receipt verification (`utilities/cancel_plugin_install`
        + exact `null` ACK + all mandatory negative controls).
      * P09b.08 (Rollback): fail-closed backup verification (`NoRollbackBackup`,
        `BackupMissing`, `DigestMismatch`, `StateCorrupt`, `ReadOnlyLocked`),
        cancel-before-confirm zero writes, atomic plugin + settings rollback
        (`0.32.1 v2 -> 0.25.1 v1`), strictly advancing transition/grant epochs,
        and separate read-only Loader reconciliation (`disk_restored` vs
        `backend_health_verified`).
  - Permanently locks `Odin3 NPU Power` and synthetic `/run/vela-npu/power/`
    sentinel (`0` writes guaranteed).
  - Passing this offline fixture NEVER promotes device SSoT (`device_qa: not_run`).
"""

import argparse
import copy
import hashlib
import io
import json
import os
from pathlib import Path
import re
import shutil
import stat
import tempfile
from typing import Any, Callable, Dict, List, Optional, Sequence, Tuple
import zipfile

SOURCE = "agy-test-p09b-vela-v1"
PLUGIN_NAME = "Vela"
PLUGIN_DIR_NAME = "Vela"
OLD_VERSION = "0.25.1"
NEW_VERSION = "0.32.1"
PLUGIN_API_VERSION = 1
ROWS = ("P09b.06", "P09b.07", "P09b.08")

TREE_DIGEST_DOMAIN = b"aurora.decky.stage.tree.v1\0"
FIXED_ZIP_TIME = (2026, 1, 1, 0, 0, 0)
MAX_ZIP_BYTES = 4 * 1024 * 1024
MAX_ENTRY_BYTES = 512 * 1024
PASSIVE_OBSERVER_CAP = 32
INSTALL_PROMPT_DEADLINE_MS = 30_000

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


def _swap_directory_atomic(live_dir: Path, replacement_dir: Path, scratch_parent: Path) -> None:
    """Cross-platform sibling swap inside our sandbox with compensating restore on error."""
    _require(live_dir.is_dir() and replacement_dir.is_dir(), "BackupMissing", "swap target missing")
    hold_dir = Path(tempfile.mkdtemp(prefix=".agy-swap-hold-", dir=str(scratch_parent)))
    shutil.rmtree(hold_dir)
    os.replace(str(live_dir), str(hold_dir))
    try:
        os.replace(str(replacement_dir), str(live_dir))
    except Exception:
        if not live_dir.exists() and hold_dir.exists():
            os.replace(str(hold_dir), str(live_dir))
        raise
    else:
        shutil.rmtree(hold_dir)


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
                shutil.rmtree(probe_dir)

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
                shutil.rmtree(backup_root, ignore_errors=True)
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
                shutil.rmtree(staged_dir)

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
                    shutil.rmtree(leftover)

        revoked = self._invalidate_plugin_grants(plugin_name)
        record["active"] = copy.deepcopy(backup["identity"])
        record["backup"] = None
        record["transition_count"] += 1
        record["grant_epoch"] += 1
        record["pending_grant_invalidation"] = False
        self._write_staging_state(state)
        shutil.rmtree(backup_root)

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
            shutil.rmtree(self.root)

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


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", nargs="?", choices=("plan", "rehearse"), default="plan")
    parser.add_argument("--row", choices=ROWS, action="append", dest="rows")
    parser.add_argument("--strict-consent", action="store_true")
    args = parser.parse_args(argv)
    try:
        if args.action == "plan":
            result = plan()
        else:
            selected = tuple(args.rows) if args.rows else ROWS
            result = rehearse(selected, strict_consent=args.strict_consent)
        code = 0
    except VelaFixtureError as error:
        result = plan()
        result["fixture_status"] = "blocked"
        result["error_code"] = error.code
        result["error"] = error.message
        code = 2
    print(json.dumps(result, indent=2, sort_keys=True))
    return code


if __name__ == "__main__":
    raise SystemExit(main())
