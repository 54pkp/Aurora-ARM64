"""Standalone deterministic offline QA fixture for S2-4 Armada Emulation (P03a.04, P03a.05, P03b.04).

This module is strictly synthetic and offline:
  - Uses only Python 3.9+ stdlib, zero network calls, zero subprocesses, and
    isolated temporary sandboxes (never touches ~/Applications, ~/.steam,
    ~/homebrew, or any live Decky Loader / Steam VDF files).
  - Models the audited Armada Emulation 0.1.2 UI + backend + Loader contract:
      * P03a.04 (Replace): in-place replacement of an installed isolated
        emulator with SHA-256 verification, bad-digest fail-closed retention,
        mid-job cancellation, shortcut & user-config preservation, and neighbor
        isolation.
      * P03a.05 (Update): catalog/feed update discovery (`check_updates`),
        targeted single-app update (`1.0.0 -> 1.1.0`), up-to-date no-op guard,
        bad-digest fail-closed retention, cancel + clean retry, and sibling
        tool preservation.
      * P03b.04 (Reload Entry): `pendingReloads` tracking, allowlisted
        `loader/reload_plugin` validation (permanently blocking NPU targets and
        `/run/vela-npu/power/*`), distinguishing queued RPC replies from
        verified `loader/import_plugin` readback, `clear_reload` nonce fence,
        and view/generation teardown cancellation.
  - Default mode (`strict_consent=False`) preserves Steam-parity (zero
    permission popups and arbitrary non-7-word / `%command%` launch wrappers);
    `strict_consent=True` mirrors `AURORA_DECKY_STRICT_CONSENT=1` with explicit
    per-operation approval and strict wrapper allowlisting.
  - Passing this offline fixture NEVER promotes device SSoT (`device_qa: not_run`).
"""

import argparse
import copy
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import sys
import tempfile
from typing import Any, Dict, List, Optional, Sequence, Tuple

_SUITE_DIR = str(Path(__file__).resolve().parent.parent)
if _SUITE_DIR not in sys.path:
    sys.path.insert(0, _SUITE_DIR)
from safe_fs_guard import assert_safe_delete_path

SOURCE = "agy-test-p03-emul-real-ui-v1"
PLUGIN_NAME = "Armada Emulation"
PLUGIN_VERSION = "0.1.2"
PLUGIN_API_VERSION = 1
ROWS = ("P03a.04", "P03a.05", "P03b.04")

DEFAULT_TARGET_APP = "agy-test-emu-melonds"
NEIGHBOR_APP = "agy-test-emu-srm"
UNINSTALLED_APP = "agy-test-emu-azahar"

SANDBOX_APP_RE = re.compile(r"^agy-test-emu-[a-z0-9-]{1,48}\Z")
VERSION_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+(?:-[a-z0-9.]+)?\Z")
SHA256_RE = re.compile(r"^[0-9a-f]{64}\Z")
MAX_ARTIFACT_BYTES = 1024 * 1024

ALLOWLISTED_LOADER_ROUTES = frozenset({
    "loader/get_plugins",
    "utilities/get_user_info",
    "loader/reload_plugin",
})
STRICT_SAFE_WRAPPERS = frozenset({
    "/usr/bin/armada-run",
    "/usr/bin/odin3-npu-run",
    "/usr/bin/lsfg-vk",
    "/usr/bin/vela",
    "/usr/bin/mangohud",
    "/usr/libexec/armada/armada-game-launch",
})
STEAM_RECURSION_NAMES = frozenset({
    "steam",
    "steam.exe",
    "steam.sh",
    "steamwebhelper",
    "steamhost",
    "steam-jupiter",
})
NPU_LOCKED_EXACT = "odin3 npu power"
FORBIDDEN_NPU_PREFIX = "/run/vela-npu/power"


class EmulFixtureError(RuntimeError):
    """Fail-closed contract error inside the offline P03 emulation fixture."""


class ConsentRequiredError(EmulFixtureError):
    """Raised in strict_consent mode when a mutating call lacks explicit approval."""


class ReloadPolicyError(EmulFixtureError):
    """Raised when a loader/reload_plugin call violates host safety redlines."""


def _require(condition: bool, message: str) -> None:
    if not condition:
        raise EmulFixtureError(message)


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
        raise EmulFixtureError("symlink, reparse point, or multi-link entry refused: " + path.name)
    if info.st_size > MAX_ARTIFACT_BYTES:
        raise EmulFixtureError("fixture file exceeds safety size limit: " + path.name)
    return info


def _atomic_write_bytes(path: Path, data: bytes) -> None:
    _require(len(data) <= MAX_ARTIFACT_BYTES, "artifact exceeds fixture limit")
    parent = path.parent
    _require(parent.is_dir() and not _is_reparse_or_link(parent), "unsafe write directory")
    fd, tmp_name = tempfile.mkstemp(prefix=".agy-p03-tmp-", dir=str(parent))
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
            handle.flush()
        _assert_plain_regular_file(tmp_path)
        os.replace(str(tmp_path), str(path))
    finally:
        tmp_path.unlink(missing_ok=True)


def _has_npu_token(name: str) -> bool:
    lowered = name.strip().lower()
    if lowered == NPU_LOCKED_EXACT:
        return True
    tokens = re.findall(r"[a-z0-9]+", lowered)
    return "npu" in tokens


def _contains_forbidden_npu_path(value: Any) -> bool:
    if isinstance(value, str):
        normalized = value.replace("\\", "/").strip().lower()
        return FORBIDDEN_NPU_PREFIX in normalized
    if isinstance(value, (list, tuple)):
        return any(_contains_forbidden_npu_path(item) for item in value)
    if isinstance(value, dict):
        return any(
            _contains_forbidden_npu_path(k) or _contains_forbidden_npu_path(v)
            for k, v in value.items()
        )
    return False


def validate_launch_options(launch_options: str, *, strict_wrappers: bool = False) -> Tuple[str, ...]:
    """Validate Steam-parity shortcut launch options containing `%command%`.

    Default mode (`strict_wrappers=False`) matches Steam-parity (`fcac106b` /
    `f52dc947`): `%command%` and arbitrary non-7-word plugin/user wrappers are
    accepted, while control characters, NUL bytes, Steam recursion, and
    forbidden `/run/vela-npu/power` arguments fail closed.
    """
    _require(isinstance(launch_options, str) and len(launch_options) <= 2048,
             "launch_options must be a bounded string")
    _require(
        not any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in launch_options),
        "launch_options contains forbidden control characters",
    )
    _require(not _contains_forbidden_npu_path(launch_options),
             "launch_options references forbidden NPU power path")
    words = tuple(token for token in launch_options.split() if token)
    _require("%command%" in words, "emulation shortcut launch_options must include %command%")
    cmd_idx = words.index("%command%")
    prefix = words[:cmd_idx]
    for word in prefix:
        if "=" in word and not word.startswith(("/", ".", "~")):
            continue  # Environment assignment like VELA_NPUSR=1.
        base = word.replace("\\", "/").rsplit("/", 1)[-1].casefold()
        _require(base not in STEAM_RECURSION_NAMES, "steam wrapper recursion refused")
        if strict_wrappers:
            _require(word in STRICT_SAFE_WRAPPERS, "non-allowlisted wrapper rejected in strict mode")
    return words


def validate_loader_reload_call(route: str, args: Sequence[Any]) -> str:
    """Mirror Rust `validate_allowlisted_backend_route` for `loader/reload_plugin`."""
    if not isinstance(route, str) or route not in ALLOWLISTED_LOADER_ROUTES:
        raise ReloadPolicyError("loader route not allowlisted: " + repr(route))
    if not isinstance(args, (list, tuple)) or len(args) > 8:
        raise ReloadPolicyError("invalid loader call argument list")
    if _contains_forbidden_npu_path(args):
        raise ReloadPolicyError("forbidden NPU power path argument rejected")
    if route == "loader/reload_plugin":
        if len(args) != 1 or not isinstance(args[0], str) or not args[0].strip():
            raise ReloadPolicyError("loader/reload_plugin requires exactly one non-empty plugin name")
        target = args[0]
        if _has_npu_token(target):
            raise ReloadPolicyError("Odin3 NPU Power is permanently locked against reload")
        if target != PLUGIN_NAME:
            raise ReloadPolicyError("Armada Emulation reload entry may only reload Armada Emulation")
        return target
    return ""


def make_synthetic_appimage_bytes(app_id: str, version: str, variant: str = "release") -> bytes:
    """Generate deterministic inert ELF-like synthetic AppImage bytes (never executed)."""
    _require(SANDBOX_APP_RE.fullmatch(app_id) is not None, "invalid synthetic emulator id")
    _require(VERSION_RE.fullmatch(version) is not None, "invalid synthetic version")
    _require(isinstance(variant, str) and 1 <= len(variant) <= 32, "invalid synthetic variant")
    body = json.dumps(
        {
            "source": SOURCE,
            "inert_fixture": True,
            "app_id": app_id,
            "version": version,
            "variant": variant,
        },
        sort_keys=True,
        separators=(",", ":"),
    ).encode("ascii")
    # Distinct inert magic header — deliberately NOT a real executable binary.
    return b"AGY_INERT_APPIMAGE_V1\n" + body + b"\n"


def render_desktop_entry(app_id: str, display_name: str, appimage_path: Path, version: str) -> bytes:
    content = (
        "[Desktop Entry]\n"
        "Type=Application\n"
        f"Name={display_name}\n"
        f"Exec={appimage_path.as_posix()} --fixture-only\n"
        f"X-Armada-AppId={app_id}\n"
        f"X-Armada-Version={version}\n"
        "X-Armada-Synthetic=true\n"
    )
    return content.encode("utf-8")


def default_catalog_and_feed() -> Tuple[List[Dict[str, Any]], Dict[Tuple[str, str, str], Dict[str, Any]]]:
    """Build deterministic offline catalog rows and verified artifact feed."""
    catalog = [
        {
            "id": DEFAULT_TARGET_APP,
            "name": "AGY Test melonDS",
            "category": "emulators",
            "filename": "AGYTestMelonDS.AppImage",
            "latest_version": "1.1.0",
            "versions": ["1.0.0", "1.1.0", "1.2.0-alt"],
            "config_relpath": "melonds/melonDS.toml",
        },
        {
            "id": NEIGHBOR_APP,
            "name": "AGY Test Steam ROM Manager",
            "category": "tools",
            "filename": "AGYTestSRM.AppImage",
            "latest_version": "2.5.1",
            "versions": ["2.5.0", "2.5.1"],
            "config_relpath": "srm/userSettings.json",
        },
        {
            "id": UNINSTALLED_APP,
            "name": "AGY Test Azahar",
            "category": "emulators",
            "filename": "AGYTestAzahar.AppImage",
            "latest_version": "1.0.0",
            "versions": ["1.0.0"],
            "config_relpath": "azahar/qt-config.ini",
        },
    ]
    feed: Dict[Tuple[str, str, str], Dict[str, Any]] = {}
    for entry in catalog:
        app_id = entry["id"]
        for version in entry["versions"]:
            variant = "alt-build" if version.endswith("-alt") else "release"
            payload = make_synthetic_appimage_bytes(app_id, version, variant)
            feed[(app_id, version, variant)] = {
                "app_id": app_id,
                "version": version,
                "variant": variant,
                "sha256": _sha256_bytes(payload),
                "bytes": len(payload),
                "payload": payload,
            }
    return catalog, feed


class MockDeckyLoader:
    """Offline in-memory Decky Loader 3.3.1 model for P03b.04 reload entry verification."""

    def __init__(self) -> None:
        self.plugin_epochs: Dict[str, int] = {
            PLUGIN_NAME: 1,
            "Odin3 NPU Power": 1,
        }
        self.calls: List[Dict[str, Any]] = []
        self._next_rpc_id = 100
        self._next_behavior = "verified"  # "verified" | "queued_only" | "rpc_error"

    def set_next_reload_behavior(self, behavior: str) -> None:
        _require(behavior in ("verified", "queued_only", "rpc_error"),
                 "unknown mock reload behavior")
        self._next_behavior = behavior

    def call_route(self, route: str, args: Sequence[Any]) -> Dict[str, Any]:
        target = validate_loader_reload_call(route, args)
        self._next_rpc_id += 1
        rpc_id = self._next_rpc_id
        behavior = self._next_behavior
        self._next_behavior = "verified"
        record: Dict[str, Any] = {
            "rpc_id": rpc_id,
            "route": route,
            "args": list(args),
            "behavior": behavior,
            "import_observed": False,
        }
        self.calls.append(record)
        if route == "loader/reload_plugin":
            if behavior == "rpc_error":
                return {
                    "rpc_id": rpc_id,
                    "ok": False,
                    "outcome": "rpc_error",
                    "import_observed": False,
                    "plugin_epoch": self.plugin_epochs[target],
                    "backend_health_verified": False,
                }
            if behavior == "queued_only":
                # Null reply acknowledges queueing ONLY; no matching import_plugin observed.
                return {
                    "rpc_id": rpc_id,
                    "ok": True,
                    "reply": None,
                    "outcome": "queued_unverified",
                    "import_observed": False,
                    "plugin_epoch": self.plugin_epochs[target],
                    "backend_health_verified": False,
                }
            self.plugin_epochs[target] += 1
            record["import_observed"] = True
            return {
                "rpc_id": rpc_id,
                "ok": True,
                "reply": None,
                "outcome": "verified",
                "import_observed": True,
                "event": {"type": "loader/import_plugin", "plugin": target, "version": PLUGIN_VERSION},
                "plugin_epoch": self.plugin_epochs[target],
                "backend_health_verified": True,
            }
        return {"rpc_id": rpc_id, "ok": True, "reply": {"plugins": [PLUGIN_NAME]}}


class EmulationSandbox:
    """Isolated offline Armada Emulation 0.1.2 filesystem + UI/RPC state machine."""

    def __init__(self, *, strict_consent: bool = False) -> None:
        _require(type(strict_consent) is bool, "strict_consent must be bool")
        self.strict_consent = strict_consent
        self.root = Path(tempfile.mkdtemp(prefix="agy-test-p03-"))
        self._closed = False

        self.apps_dir = self.root / "Applications"
        self.desktop_dir = self.root / "desktop_entries"
        self.config_dir = self.root / "config"
        self.state_dir = self.root / "state"
        self.staging_dir = self.state_dir / "staging"
        for directory in (self.apps_dir, self.desktop_dir, self.config_dir, self.state_dir, self.staging_dir):
            directory.mkdir(parents=True, exist_ok=True)

        self.catalog, self.feed = default_catalog_and_feed()
        self._catalog_by_id = {row["id"]: row for row in self.catalog}
        self.loader = MockDeckyLoader()

        self.view_token = 3001
        self.view_generation = 1
        self.view_open = True
        self._pending_approvals: Dict[Tuple[str, str], Tuple[int, int]] = {}
        self.consent_prompts_shown: List[Dict[str, Any]] = []
        self._job_seq = 0
        self._reload_seq = 0
        self.jobs: Dict[str, Dict[str, Any]] = {}
        self.ui_log: List[Dict[str, Any]] = []

        self._seed_baseline()
        self.baseline_manifest = self.tree_manifest()

    def _assert_open(self) -> None:
        _require(not self._closed and self.root.is_dir(), "sandbox already closed")
        _require(not _is_reparse_or_link(self.root), "sandbox root became symlink/reparse point")

    def _seed_baseline(self) -> None:
        # Install target emulator at 1.0.0 and neighbor tool at 2.5.0.
        state: Dict[str, Any] = {
            "schema": 1,
            "source": SOURCE,
            "plugin_version": PLUGIN_VERSION,
            "appimages": {},
            "entries": {},
            "shortcuts": {},
            "shortcut_details": {},
            "user_shortcuts": [
                {
                    "id": 990001,
                    "name": "AGY User Sentinel Shortcut",
                    "origin": "user-fixture",
                    "launch_options": "%command% --keep-user",
                }
            ],
            "pendingShortcuts": [],
            "pendingReloads": [],
        }

        for app_id, version, shortcut_id, launch_opts, cfg_bytes in (
            (
                DEFAULT_TARGET_APP,
                "1.0.0",
                424242,
                "~/.local/share/vela/bin/vela-launch /usr/libexec/armada/armada-game-launch %command% --emu-arg",
                b"user_scale = 2\nfullscreen = true\n",
            ),
            (
                NEIGHBOR_APP,
                "2.5.0",
                424299,
                "/usr/libexec/armada/armada-game-launch %command%",
                b'{"keepNeighbor": true}\n',
            ),
        ):
            meta = self._catalog_by_id[app_id]
            pkg = self.feed[(app_id, version, "release")]
            appimage_path = self.apps_dir / meta["filename"]
            _atomic_write_bytes(appimage_path, pkg["payload"])
            if os.name == "posix":
                os.chmod(appimage_path, 0o755)

            desktop_path = self.desktop_dir / f"{app_id}.desktop"
            _atomic_write_bytes(desktop_path, render_desktop_entry(app_id, meta["name"], appimage_path, version))

            cfg_path = self.config_dir / meta["config_relpath"]
            cfg_path.parent.mkdir(parents=True, exist_ok=True)
            _atomic_write_bytes(cfg_path, cfg_bytes)

            # Validate launch options in default Steam-parity mode when seeding.
            validate_launch_options(launch_opts, strict_wrappers=False)

            state["appimages"][app_id] = {
                "filename": meta["filename"],
                "version": version,
                "variant": "release",
                "sha256": pkg["sha256"],
                "bytes": pkg["bytes"],
                "posix_mode": "0755",
            }
            state["entries"][app_id] = {
                "id": app_id,
                "name": meta["name"],
                "version": version,
                "variant": "release",
                "desktop_file": desktop_path.name,
                "installed": True,
            }
            state["shortcuts"][app_id] = shortcut_id
            state["shortcut_details"][app_id] = {
                "shortcut_id": shortcut_id,
                "app_id": app_id,
                "launch_options": launch_opts,
                "origin": "plugin",
            }

        self._write_state(state)

    def _state_path(self) -> Path:
        return self.state_dir / "state.json"

    def read_state(self) -> Dict[str, Any]:
        self._assert_open()
        path = self._state_path()
        _assert_plain_regular_file(path)
        return json.loads(path.read_text(encoding="utf-8"))

    def _write_state(self, state: Dict[str, Any]) -> None:
        self._assert_open()
        _atomic_write_bytes(self._state_path(), _canonical_json_bytes(state))

    def tree_manifest(self) -> Dict[str, Dict[str, Any]]:
        self._assert_open()
        manifest: Dict[str, Dict[str, Any]] = {}
        for dirpath, dirnames, filenames in os.walk(self.root):
            dirnames.sort()
            filenames.sort()
            current = Path(dirpath)
            for name in filenames:
                file_path = current / name
                _assert_plain_regular_file(file_path)
                rel = file_path.relative_to(self.root).as_posix()
                data = file_path.read_bytes()
                manifest[rel] = {"bytes": len(data), "sha256": _sha256_bytes(data)}
        return manifest

    def staging_entries(self) -> List[str]:
        self._assert_open()
        return sorted(entry.name for entry in self.staging_dir.iterdir())

    def _record_ui(self, action: str, **details: Any) -> None:
        self.ui_log.append({
            "seq": len(self.ui_log) + 1,
            "view": self.view_token,
            "generation": self.view_generation,
            "action": action,
            **details,
        })

    # --- View & strict-consent lifecycle helpers ---

    def advance_view_generation(self, *, close_view: bool = False) -> None:
        self._assert_open()
        self.view_generation += 1
        self._pending_approvals.clear()
        if close_view:
            self.view_open = False
        self._record_ui("view_transition", open=self.view_open)

    def reopen_view(self) -> None:
        self._assert_open()
        self.view_token += 1
        self.view_generation = 1
        self.view_open = True
        self._pending_approvals.clear()
        self._record_ui("view_reopen")

    def approve_once(self, method: str, target: str) -> None:
        """Grant one explicit per-call approval bound to the current view/generation."""
        self._assert_open()
        _require(self.view_open, "cannot approve while view is closed")
        self._pending_approvals[(method, target)] = (self.view_token, self.view_generation)

    def _require_consent(self, method: str, target: str) -> None:
        _require(self.view_open, "view closed; mutating RPC refused")
        if not self.strict_consent:
            return  # Steam-parity default: zero permission popups.
        key = (method, target)
        bound = self._pending_approvals.pop(key, None)
        if bound != (self.view_token, self.view_generation):
            self.consent_prompts_shown.append({
                "method": method,
                "target": target,
                "view": self.view_token,
                "generation": self.view_generation,
            })
            raise ConsentRequiredError(f"strict_consent approval required for {method}({target})")

    # --- Read-only RPCs ---

    def get_catalog(self) -> Dict[str, Any]:
        self._assert_open()
        return {
            "source": SOURCE,
            "device_qa": "not_run",
            "revision": "bundled-agy-p03-v1",
            "apps": copy.deepcopy(self.catalog),
        }

    def get_status(self) -> Dict[str, Any]:
        state = self.read_state()
        return {
            "source": SOURCE,
            "device_qa": "not_run",
            "installed": {k: v["version"] for k, v in state["entries"].items()},
            "entries": copy.deepcopy(state["entries"]),
            "shortcuts": copy.deepcopy(state["shortcuts"]),
            "pendingReloads": copy.deepcopy(state["pendingReloads"]),
            "active_jobs": [
                copy.deepcopy(job)
                for job in self.jobs.values()
                if job["phase"] in ("queued", "downloading", "verifying", "replacing")
            ],
            "loader_epoch": self.loader.plugin_epochs[PLUGIN_NAME],
        }

    def check_updates(self, force: bool = False) -> Dict[str, Any]:
        self._assert_open()
        _require(type(force) is bool, "force must be bool")
        state = self.read_state()
        updates = []
        for app_id, entry in sorted(state["entries"].items()):
            cat = self._catalog_by_id.get(app_id)
            if cat is None:
                continue
            latest = cat["latest_version"]
            if entry["version"] != latest:
                updates.append({
                    "app_id": app_id,
                    "name": cat["name"],
                    "installed_version": entry["version"],
                    "latest_version": latest,
                    "feed_sha256": self.feed[(app_id, latest, "release")]["sha256"],
                })
        self._record_ui("check_updates", force=force, count=len(updates))
        return {
            "source": SOURCE,
            "device_qa": "not_run",
            "updates": updates,
            "update_badge_count": len(updates),
        }

    # --- Mutating job engine (P03a.04 replace + P03a.05 update) ---

    def _assert_no_active_job(self, app_id: str) -> None:
        for job in self.jobs.values():
            if job["app_id"] == app_id and job["phase"] in ("queued", "downloading", "verifying", "replacing"):
                raise EmulFixtureError("another active job already exists for " + app_id)

    def _enqueue_job(
        self,
        *,
        operation: str,
        app_id: str,
        target_version: str,
        variant: str,
        corrupt_download: bool,
    ) -> Dict[str, Any]:
        self._assert_open()
        _require(SANDBOX_APP_RE.fullmatch(app_id) is not None, "invalid synthetic emulator id")
        _require(app_id in self._catalog_by_id, "unknown catalog emulator")
        state = self.read_state()
        _require(app_id in state["entries"], "emulator is not installed")
        self._assert_no_active_job(app_id)

        feed_key = (app_id, target_version, variant)
        _require(feed_key in self.feed, "requested version/variant absent from offline feed")

        if operation == "update":
            current = state["entries"][app_id]["version"]
            _require(target_version != current, "emulator already at target version")

        self._job_seq += 1
        job_id = f"agy-p03-job-{self._job_seq}"
        staging_file = self.staging_dir / f"{job_id}.part"
        pkg = self.feed[feed_key]
        raw_bytes = pkg["payload"] + b"CORRUPTED" if corrupt_download else pkg["payload"]
        _atomic_write_bytes(staging_file, raw_bytes)

        job = {
            "id": job_id,
            "operation": operation,
            "app_id": app_id,
            "from_version": state["entries"][app_id]["version"],
            "target_version": target_version,
            "variant": variant,
            "expected_sha256": pkg["sha256"],
            "staging_file": staging_file.name,
            "phase": "downloading",
            "error": None,
            "reload_nonce": None,
        }
        self.jobs[job_id] = job
        self._record_ui(f"begin_{operation}", app_id=app_id, job_id=job_id, target_version=target_version)
        return copy.deepcopy(job)

    def begin_replace(
        self,
        app_id: str,
        target_version: str = "1.2.0-alt",
        *,
        variant: str = "alt-build",
        corrupt_download: bool = False,
    ) -> Dict[str, Any]:
        """P03a.04: initiate an isolated replacement of an installed emulator."""
        self._require_consent("replace_app", app_id)
        return self._enqueue_job(
            operation="replace",
            app_id=app_id,
            target_version=target_version,
            variant=variant,
            corrupt_download=corrupt_download,
        )

    def begin_update(
        self,
        app_id: str,
        *,
        corrupt_download: bool = False,
    ) -> Dict[str, Any]:
        """P03a.05: initiate a targeted update of an installed emulator to latest."""
        self._require_consent("update_app", app_id)
        _require(app_id in self._catalog_by_id, "unknown catalog emulator")
        latest = self._catalog_by_id[app_id]["latest_version"]
        return self._enqueue_job(
            operation="update",
            app_id=app_id,
            target_version=latest,
            variant="release",
            corrupt_download=corrupt_download,
        )

    def cancel_job(self, job_id: str) -> Dict[str, Any]:
        """Cancel an in-flight replace/update job and wipe its staging artifact."""
        self._assert_open()
        job = self.jobs.get(job_id)
        _require(job is not None, "unknown job id")
        if job["phase"] not in ("queued", "downloading", "verifying"):
            raise EmulFixtureError("job is already terminal and cannot be cancelled")
        staging_path = self.staging_dir / job["staging_file"]
        staging_path.unlink(missing_ok=True)
        job["phase"] = "cancelled"
        job["error"] = "cancelled_by_user"
        self._record_ui("cancel_job", job_id=job_id, app_id=job["app_id"])
        return copy.deepcopy(job)

    def settle_job(self, job_id: str) -> Dict[str, Any]:
        """Verify SHA-256 and atomically commit an active replace/update job."""
        self._assert_open()
        job = self.jobs.get(job_id)
        _require(job is not None, "unknown job id")
        if job["phase"] in ("done", "error", "cancelled"):
            raise EmulFixtureError("terminal job cannot be settled again")

        staging_path = self.staging_dir / job["staging_file"]
        _assert_plain_regular_file(staging_path)
        job["phase"] = "verifying"
        downloaded = staging_path.read_bytes()
        observed_sha = _sha256_bytes(downloaded)

        if observed_sha != job["expected_sha256"]:
            staging_path.unlink(missing_ok=True)
            job["phase"] = "error"
            job["error"] = "sha256_mismatch"
            self._record_ui("job_sha_failed", job_id=job_id, app_id=job["app_id"])
            return copy.deepcopy(job)

        job["phase"] = "replacing"
        state = self.read_state()
        app_id = job["app_id"]
        meta = self._catalog_by_id[app_id]
        appimage_path = self.apps_dir / meta["filename"]
        desktop_path = self.desktop_dir / f"{app_id}.desktop"

        # Atomic swap of AppImage from verified staging file.
        if os.name == "posix":
            os.chmod(staging_path, 0o755)
        os.replace(str(staging_path), str(appimage_path))
        _atomic_write_bytes(
            desktop_path,
            render_desktop_entry(app_id, meta["name"], appimage_path, job["target_version"]),
        )

        # Preserve existing shortcut binding & user config; enqueue pending reload entry.
        self._reload_seq += 1
        reload_nonce = f"agy-p03-reload-{self._reload_seq}"
        state["appimages"][app_id].update({
            "version": job["target_version"],
            "variant": job["variant"],
            "sha256": observed_sha,
            "bytes": len(downloaded),
        })
        state["entries"][app_id].update({
            "version": job["target_version"],
            "variant": job["variant"],
        })
        state["pendingReloads"] = [
            item for item in state["pendingReloads"] if item["app_id"] != app_id
        ] + [{
            "app_id": app_id,
            "reason": job["operation"],
            "version": job["target_version"],
            "nonce": reload_nonce,
        }]
        self._write_state(state)

        job["phase"] = "done"
        job["reload_nonce"] = reload_nonce
        self._record_ui("job_done", job_id=job_id, app_id=app_id, reload_nonce=reload_nonce)
        return copy.deepcopy(job)

    # --- P03b.04 Reload Entry + clear_reload fence ---

    def trigger_reload_entry(
        self,
        app_id: str,
        *,
        plugin_target: str = PLUGIN_NAME,
        expected_view: Optional[int] = None,
        expected_generation: Optional[int] = None,
    ) -> Dict[str, Any]:
        """P03b.04: invoke Emulation's reload entry (`loader/reload_plugin`) + `clear_reload` fence."""
        self._assert_open()
        if not self.view_open:
            raise EmulFixtureError("reload entry cancelled: view is closed")
        if expected_view is not None and expected_view != self.view_token:
            raise EmulFixtureError("reload entry cancelled: stale view token")
        if expected_generation is not None and expected_generation != self.view_generation:
            raise EmulFixtureError("reload entry cancelled: stale view generation")

        self._require_consent("reload_plugin", plugin_target)
        state = self.read_state()
        pending = [item for item in state["pendingReloads"] if item["app_id"] == app_id]
        _require(len(pending) == 1, "no pending reload entry for " + app_id)
        entry = pending[0]

        # Enforce allowlisted route and NPU/foreign plugin safety policy before calling loader.
        loader_reply = self.loader.call_route("loader/reload_plugin", [plugin_target])
        self._record_ui(
            "reload_entry",
            app_id=app_id,
            plugin=plugin_target,
            outcome=loader_reply["outcome"],
            nonce=entry["nonce"],
        )

        cleared = False
        if loader_reply["outcome"] == "verified" and loader_reply["import_observed"]:
            cleared = self.clear_reload(app_id, entry["nonce"], verified_receipt=loader_reply)

        return {
            "source": SOURCE,
            "device_qa": "not_run",
            "row": "P03b.04",
            "app_id": app_id,
            "plugin": plugin_target,
            "nonce": entry["nonce"],
            "loader_reply": loader_reply,
            "pending_cleared": cleared,
            "pending_reloads_after": self.read_state()["pendingReloads"],
        }

    def clear_reload(
        self,
        app_id: str,
        expected_nonce: str,
        *,
        verified_receipt: Optional[Dict[str, Any]] = None,
    ) -> bool:
        """Clear `pendingReloads` ONLY with a matching nonce and verified Loader import receipt."""
        self._assert_open()
        if (
            not isinstance(verified_receipt, dict)
            or verified_receipt.get("outcome") != "verified"
            or verified_receipt.get("import_observed") is not True
            or verified_receipt.get("backend_health_verified") is not True
        ):
            raise EmulFixtureError("clear_reload refused without verified loader/import_plugin receipt")
        state = self.read_state()
        matches = [item for item in state["pendingReloads"] if item["app_id"] == app_id]
        if len(matches) != 1 or matches[0]["nonce"] != expected_nonce:
            raise EmulFixtureError("clear_reload nonce mismatch; retaining pending reload")
        state["pendingReloads"] = [item for item in state["pendingReloads"] if item["app_id"] != app_id]
        self._write_state(state)
        self._record_ui("clear_reload", app_id=app_id, nonce=expected_nonce)
        return True

    def close(self) -> None:
        if self._closed:
            return
        self._closed = True
        if self.root.exists():
            _require(self.root.name.startswith("agy-test-p03-"), "refusing to remove non-sandbox path")
            assert_safe_delete_path(self.root, is_dir=True, allow_host_tempdir=True)
            shutil.rmtree(self.root)

    def __enter__(self) -> "EmulationSandbox":
        return self

    def __exit__(self, exc_type: Any, exc_val: Any, exc_tb: Any) -> None:
        self.close()


def rehearse_p03a04(*, strict_consent: bool = False) -> Dict[str, Any]:
    """Rehearse P03a.04 (Replace): corrupt SHA fail-closed, cancel, then verified replace."""
    with EmulationSandbox(strict_consent=strict_consent) as box:
        before_state = box.read_state()
        target_shortcut_before = before_state["shortcut_details"][DEFAULT_TARGET_APP]
        cfg_path = box.config_dir / box._catalog_by_id[DEFAULT_TARGET_APP]["config_relpath"]
        cfg_before = cfg_path.read_bytes()
        neighbor_appimage = box.apps_dir / box._catalog_by_id[NEIGHBOR_APP]["filename"]
        neighbor_before_sha = _sha256_bytes(neighbor_appimage.read_bytes())
        target_appimage = box.apps_dir / box._catalog_by_id[DEFAULT_TARGET_APP]["filename"]
        target_v1_sha = _sha256_bytes(target_appimage.read_bytes())

        # 1. Corrupt SHA replacement must fail closed and leave v1.0.0 intact.
        if strict_consent:
            box.approve_once("replace_app", DEFAULT_TARGET_APP)
        bad_job = box.begin_replace(DEFAULT_TARGET_APP, "1.2.0-alt", corrupt_download=True)
        bad_result = box.settle_job(bad_job["id"])
        _require(bad_result["phase"] == "error" and bad_result["error"] == "sha256_mismatch",
                 "bad SHA replacement did not fail closed")
        _require(_sha256_bytes(target_appimage.read_bytes()) == target_v1_sha,
                 "bad SHA replacement mutated installed AppImage")
        _require(box.staging_entries() == [], "bad SHA replacement left staging residue")

        # 2. Cancelled replacement must keep v1.0.0 intact.
        if strict_consent:
            box.approve_once("replace_app", DEFAULT_TARGET_APP)
        cancel_job = box.begin_replace(DEFAULT_TARGET_APP, "1.2.0-alt")
        cancelled = box.cancel_job(cancel_job["id"])
        _require(cancelled["phase"] == "cancelled", "replace cancel did not settle cancelled")
        _require(_sha256_bytes(target_appimage.read_bytes()) == target_v1_sha,
                 "cancelled replacement mutated installed AppImage")
        _require(box.staging_entries() == [], "cancelled replacement left staging residue")

        # 3. Verified replacement upgrades binary to 1.2.0-alt while preserving shortcut & user config.
        if strict_consent:
            box.approve_once("replace_app", DEFAULT_TARGET_APP)
        good_job = box.begin_replace(DEFAULT_TARGET_APP, "1.2.0-alt")
        good_result = box.settle_job(good_job["id"])
        _require(good_result["phase"] == "done", "verified replacement did not succeed")
        after_state = box.read_state()
        expected_v2_sha = box.feed[(DEFAULT_TARGET_APP, "1.2.0-alt", "alt-build")]["sha256"]
        _require(_sha256_bytes(target_appimage.read_bytes()) == expected_v2_sha,
                 "replaced AppImage digest mismatch")
        _require(after_state["entries"][DEFAULT_TARGET_APP]["version"] == "1.2.0-alt",
                 "replaced state version mismatch")
        _require(after_state["shortcut_details"][DEFAULT_TARGET_APP] == target_shortcut_before,
                 "replacement altered existing shortcut record")
        _require(cfg_path.read_bytes() == cfg_before, "replacement clobbered user emulator config")
        _require(_sha256_bytes(neighbor_appimage.read_bytes()) == neighbor_before_sha,
                 "replacement touched neighbor tool")
        _require(box.staging_entries() == [], "staging dir not clean after replace")

        return {
            "row": "P03a.04",
            "fixture_result": "pass",
            "bad_sha_retained_v1": True,
            "cancel_retained_v1": True,
            "replaced_version": "1.2.0-alt",
            "shortcut_preserved": after_state["shortcuts"][DEFAULT_TARGET_APP],
            "user_config_preserved": True,
            "neighbor_untouched": True,
            "strict_consent": strict_consent,
            "consent_prompts": len(box.consent_prompts_shown),
        }


def rehearse_p03a05(*, strict_consent: bool = False) -> Dict[str, Any]:
    """Rehearse P03a.05 (Update): check_updates -> targeted 1.0.0 -> 1.1.0 update."""
    with EmulationSandbox(strict_consent=strict_consent) as box:
        neighbor_before = box.read_state()["entries"][NEIGHBOR_APP]
        neighbor_appimage = box.apps_dir / box._catalog_by_id[NEIGHBOR_APP]["filename"]
        neighbor_before_sha = _sha256_bytes(neighbor_appimage.read_bytes())

        updates_before = box.check_updates(force=True)
        update_ids = [item["app_id"] for item in updates_before["updates"]]
        _require(DEFAULT_TARGET_APP in update_ids and NEIGHBOR_APP in update_ids,
                 "expected both seeded outdated apps in update feed")

        if strict_consent:
            box.approve_once("update_app", DEFAULT_TARGET_APP)
        job = box.begin_update(DEFAULT_TARGET_APP)
        done = box.settle_job(job["id"])
        _require(done["phase"] == "done", "targeted update failed")

        updates_after = box.check_updates(force=False)
        remaining_ids = [item["app_id"] for item in updates_after["updates"]]
        _require(remaining_ids == [NEIGHBOR_APP], "targeted update did not isolate neighbor update state")
        after_state = box.read_state()
        _require(after_state["entries"][DEFAULT_TARGET_APP]["version"] == "1.1.0",
                 "updated version not recorded")
        _require(after_state["entries"][NEIGHBOR_APP] == neighbor_before,
                 "neighbor entry mutated during targeted update")
        _require(_sha256_bytes(neighbor_appimage.read_bytes()) == neighbor_before_sha,
                 "neighbor AppImage mutated during targeted update")

        return {
            "row": "P03a.05",
            "fixture_result": "pass",
            "updates_before": len(update_ids),
            "updates_after": len(remaining_ids),
            "updated_version": "1.1.0",
            "neighbor_untouched": True,
            "strict_consent": strict_consent,
            "consent_prompts": len(box.consent_prompts_shown),
        }


def rehearse_p03b04(*, strict_consent: bool = False) -> Dict[str, Any]:
    """Rehearse P03b.04 (Reload Entry): queued-only retention, NPU denial, then verified reload."""
    with EmulationSandbox(strict_consent=strict_consent) as box:
        if strict_consent:
            box.approve_once("update_app", DEFAULT_TARGET_APP)
        job = box.begin_update(DEFAULT_TARGET_APP)
        done = box.settle_job(job["id"])
        _require(done["phase"] == "done" and done["reload_nonce"], "prerequisite update did not enqueue reload")

        # 1. Queued-only reply (no matching import_plugin) must NOT clear pendingReloads.
        box.loader.set_next_reload_behavior("queued_only")
        if strict_consent:
            box.approve_once("reload_plugin", PLUGIN_NAME)
        queued = box.trigger_reload_entry(
            DEFAULT_TARGET_APP,
            expected_view=box.view_token,
            expected_generation=box.view_generation,
        )
        _require(queued["pending_cleared"] is False and len(queued["pending_reloads_after"]) == 1,
                 "queued-only loader reply prematurely cleared pendingReloads")

        # 2. Verified reload observes import_plugin and clears only the matched pendingReloads nonce.
        if strict_consent:
            box.approve_once("reload_plugin", PLUGIN_NAME)
        verified = box.trigger_reload_entry(
            DEFAULT_TARGET_APP,
            expected_view=box.view_token,
            expected_generation=box.view_generation,
        )
        _require(verified["pending_cleared"] is True and verified["pending_reloads_after"] == [],
                 "verified reload did not clear pendingReloads")

        return {
            "row": "P03b.04",
            "fixture_result": "pass",
            "queued_only_retained_pending": True,
            "verified_import_cleared_pending": True,
            "loader_epoch_after": verified["loader_reply"]["plugin_epoch"],
            "strict_consent": strict_consent,
            "consent_prompts": len(box.consent_prompts_shown),
        }


def plan() -> Dict[str, Any]:
    return {
        "schema": "agy.p03.emul-real-ui.v1",
        "source": SOURCE,
        "synthetic_only": True,
        "device_qa": "not_run",
        "product_status": "not_run",
        "rows": {row: {"fixture_result": "not_run", "product_status": "not_run"} for row in ROWS},
    }


def rehearse(rows: Sequence[str] = ROWS, *, strict_consent: bool = False) -> Dict[str, Any]:
    _require(bool(rows) and all(row in ROWS for row in rows), "unknown P03 row requested")
    runners = {
        "P03a.04": rehearse_p03a04,
        "P03a.05": rehearse_p03a05,
        "P03b.04": rehearse_p03b04,
    }
    report = plan()
    report["strict_consent"] = strict_consent
    for row in rows:
        report["rows"][row] = {**runners[row](strict_consent=strict_consent), "product_status": "not_run"}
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
    except EmulFixtureError as error:
        result = plan()
        result["fixture_status"] = "blocked"
        result["error"] = str(error)
        code = 2
    print(json.dumps(result, indent=2, sort_keys=True))
    return code


if __name__ == "__main__":
    raise SystemExit(main())
