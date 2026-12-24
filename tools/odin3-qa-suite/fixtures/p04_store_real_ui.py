"""Real-UI & sandbox assertion helpers for P04a.02, P04a.03, P04b.01-.06, and P03a.04/.05 / P03b.04.

Pure Python 3.9+ standard library only; zero network, zero SSH, zero Steam VDF writes.
Reuses ``tools/odin3-qa-suite/sandbox_apk_builder.py`` to generate deterministic, structurally
valid offline ``agy-test-*.apk`` fixtures (binary AXML + Dalvik DEX 035 + META-INF SHA-256)
for the native Armada Store APK picker (``P04a.03``) and guarantees 100% post-test cleanup.

Evidence provenance is strictly separated:
  - ``evidence_mode="sandbox_offline"`` always reports ``device_qa="not_run"`` and never
    claims live device PASS.
  - ``evidence_mode="real_ui_observed"`` audits captured Odin 3 real-UI receipts fail-closed.
"""

import argparse
from copy import deepcopy
import json
import os
from pathlib import Path
import re
import stat
import sys
import tempfile
import zipfile

_FIXTURES_DIR = Path(__file__).resolve().parent
_SUITE_DIR = _FIXTURES_DIR.parent
if str(_SUITE_DIR) not in sys.path:
    sys.path.append(str(_SUITE_DIR))

import sandbox_apk_builder as apk_builder


SCHEMA_VERSION = 1
SOURCE = "agy-test-p04-real-ui-v1"

STORE_PLUGIN = "Armada Store"
EMULATION_PLUGIN = "Armada Emulation"

DEFAULT_SEARCH_QUERY = "firefox"
DEFAULT_APK_FILENAME = "agy-test-p04a03-import.apk"
DEFAULT_APK_PACKAGE = "dev.agy.test.p04a03"
DEFAULT_APK_LABEL = "AGY Test P04a03 Store"

MIN_OSK_ALIVE_MS = 1000
SHORTCUT_APPID_MIN = 0x80000000
SHORTCUT_APPID_MAX = 0xFFFFFFFF

MAX_PATH_BYTES = 1024
MAX_ARGS_BYTES = 1024
MAX_ARGS_TOKENS = 64

EVIDENCE_MODES = frozenset(("sandbox_offline", "real_ui_observed"))
ALLOWED_IMPORT_METHODS = frozenset(("import_android", "import_local_apk"))
STEAM_WRAPPERS = frozenset((
    "steam", "steam.exe", "steam.sh", "steamwebhelper", "steamhost", "steam-jupiter",
))
FORBIDDEN_EXE_ROOTS = ("/proc", "/sys", "/dev", "/etc", "/boot", "/root")
FORBIDDEN_EXE_BINARIES = frozenset((
    "/bin/su", "/bin/sh", "/bin/bash", "/bin/dash", "/bin/zsh",
    "/usr/bin/su", "/usr/bin/sudo", "/usr/bin/pkexec", "/usr/bin/doas", "/usr/bin/env",
    "/usr/bin/sh", "/usr/bin/bash", "/usr/bin/dash", "/usr/bin/zsh",
))
FORBIDDEN_STAGE_POSIX_ROOTS = (
    "/etc", "/usr", "/bin", "/sbin", "/lib", "/lib64",
    "/proc", "/sys", "/dev", "/boot", "/root", "/var/lib/armada-store",
)
FORBIDDEN_STAGE_SEGMENT_PAIRS = (
    ("steam", "userdata"),
    (".steam", "steam"),
    ("homebrew", "plugins"),
    ("homebrew", "settings"),
    ("aurora", "decky-shortcuts"),
)
FORBIDDEN_STAGE_SINGLE_SEGMENTS = frozenset((
    "armada-store", "decky-shortcuts", "shortcuts.vdf", "localconfig.vdf",
))
UNQUOTED_SHELL_METACHARS = frozenset(";|&<>(){}[]!#*?~")

SANDBOX_ID_RE = re.compile(r"^agy-test-[A-Za-z0-9][A-Za-z0-9_.-]{0,79}$")
SANDBOX_NAME_PREFIXES = ("agy-test-", "agy test ")
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
SEMVER_RE = re.compile(r"^v?(\d+)\.(\d+)\.(\d+)(?:[-+][A-Za-z0-9_.-]+)?$")
SESSION_ID_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}$")
ENV_NAME_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")


class RealUiAssertionError(ValueError):
    """Fail-closed assertion error for P04a/P04b/P03a/P03b QA verification."""


def _require(condition, code):
    if not condition:
        raise RealUiAssertionError(code)


def _is_pos_int(value):
    return type(value) is int and 0 < value <= 2**63 - 1


def _is_nonneg_int(value):
    return type(value) is int and 0 <= value <= 2**63 - 1


def _has_invisible(text):
    for ch in text:
        code = ord(ch)
        if code < 0x20 or code == 0x7F or (0x80 <= code <= 0x9F):
            return True
        if ch.isspace() and ch != " ":
            return True
        if (
            code in (0x00AD, 0x061C, 0x180E, 0xFEFF)
            or 0x200B <= code <= 0x200F
            or 0x2028 <= code <= 0x202E
            or 0x2060 <= code <= 0x206F
        ):
            return True
    return False


def _check_mode(evidence_mode):
    _require(
        isinstance(evidence_mode, str) and evidence_mode in EVIDENCE_MODES,
        "evidence.invalid_mode",
    )
    return evidence_mode


def _device_qa_tag(evidence_mode):
    return "observed" if evidence_mode == "real_ui_observed" else "not_run"


def is_sha256(value):
    return (
        isinstance(value, str)
        and SHA256_RE.fullmatch(value) is not None
        and any(ch != "0" for ch in value)
    )


def validate_sandbox_id(identifier, code="sandbox.invalid_id"):
    _require(
        isinstance(identifier, str) and SANDBOX_ID_RE.fullmatch(identifier) is not None,
        code,
    )
    return identifier


def validate_sandbox_package(package, code="sandbox.invalid_package"):
    try:
        return apk_builder.validate_sandbox_package(package)
    except apk_builder.ApkFixtureError as exc:
        raise RealUiAssertionError(f"{code}:{exc}") from exc


def validate_sandbox_apk_filename(name, code="sandbox.invalid_apk_filename"):
    try:
        return apk_builder.validate_sandbox_filename(name)
    except apk_builder.ApkFixtureError as exc:
        raise RealUiAssertionError(f"{code}:{exc}") from exc


def validate_sandbox_app_ref(app_ref, code="sandbox.invalid_app_ref"):
    """Accept either an ``agy-test-*`` app ID or a ``dev.agy.test.*`` / ``invalid.agytest.*`` package."""
    _require(isinstance(app_ref, str) and bool(app_ref), code)
    if SANDBOX_ID_RE.fullmatch(app_ref) is not None:
        return app_ref
    try:
        return apk_builder.validate_sandbox_package(app_ref)
    except apk_builder.ApkFixtureError as exc:
        raise RealUiAssertionError(code) from exc


def validate_sandbox_shortcut_name(name, code="sandbox.invalid_shortcut_name"):
    _require(
        isinstance(name, str)
        and 1 <= len(name) <= 128
        and name == name.strip()
        and not _has_invisible(name)
        and name.casefold().startswith(SANDBOX_NAME_PREFIXES),
        code,
    )
    return name


def validate_shortcut_appid(appid, code="shortcut.invalid_appid"):
    _require(
        type(appid) is int and SHORTCUT_APPID_MIN <= appid <= SHORTCUT_APPID_MAX,
        code,
    )
    return appid


def validate_posix_exe(raw, code="shortcut.invalid_exe"):
    """Mirror ``crates/local/src/shortcuts.rs::plugin_fields::validate_exe``."""
    _require(
        isinstance(raw, str)
        and 0 < len(raw.encode("utf-8")) <= MAX_PATH_BYTES
        and raw == raw.strip()
        and not _has_invisible(raw)
        and raw.startswith("/"),
        code,
    )
    for bad in ("\\", '"', "'", "`", ";", "|", "&", "$", "<", ">", "*", "?", "%", "{", "}", "!", "#"):
        _require(bad not in raw, code)
    _require(raw != "/" and not raw.endswith("/"), code)
    segments = raw[1:].split("/")
    _require(all(seg and seg not in (".", "..") for seg in segments), code)
    for root in FORBIDDEN_EXE_ROOTS:
        _require(raw != root and not raw.startswith(root + "/"), code)
    _require(raw not in FORBIDDEN_EXE_BINARIES, code)
    return raw


def _has_traversal_segment(token):
    return any(seg == ".." for seg in re.split(r"[/\\]", token))


def _is_steam_wrapper_token(token):
    if "=" in token:
        key, _ = token.split("=", 1)
        if ENV_NAME_RE.fullmatch(key) is not None:
            return False
    base = re.split(r"[/\\]", token)[-1].lower()
    return base in STEAM_WRAPPERS


def validate_shortcut_launch_options(raw, *, strict_consent=False):
    """Exact Python mirror of Wave 89 ``crates/local/src/shortcuts.rs::validate_launch_options_for_mode``.

    Default mode (``strict_consent=False``) keeps Steam-parity ``%command%`` support while
    blocking shell metacharacters, traversal, invisible/control chars, duplicate ``%command%``,
    and Steam wrapper recursion. Strict mode (``strict_consent=True``, mirroring
    ``AURORA_DECKY_STRICT_CONSENT=1``) rejects ``%command%``.
    """
    _require(isinstance(raw, str) and type(strict_consent) is bool, "shortcut.invalid_launch_options")
    _require(len(raw.encode("utf-8")) <= MAX_ARGS_BYTES and "\x00" not in raw and not _has_invisible(raw),
             "shortcut.invalid_launch_options")
    if raw == "":
        return ""
    _require(not any(ch in raw for ch in ("`", "$", "\\")), "shortcut.invalid_launch_options")
    if strict_consent and "%command%" in raw.lower():
        raise RealUiAssertionError("shortcut.strict_consent_rejects_command_placeholder")

    quote = None
    token_chars = []
    has_token = False
    tokens = []
    command_index = None

    for ch in raw + " ":
        if quote is not None:
            if ch == quote:
                quote = None
                has_token = True
            else:
                token_chars.append(ch)
                has_token = True
        elif ch in ('"', "'"):
            quote = ch
            has_token = True
        elif ch in UNQUOTED_SHELL_METACHARS:
            raise RealUiAssertionError("shortcut.invalid_launch_options")
        elif ch.isspace():
            if has_token:
                tok = "".join(token_chars)
                token_chars = []
                has_token = False
                _require(len(tokens) < MAX_ARGS_TOKENS, "shortcut.invalid_launch_options")
                _require(not _has_traversal_segment(tok), "shortcut.invalid_launch_options")
                if "%command%" in tok.lower():
                    _require(not strict_consent and tok.lower() == "%command%",
                             "shortcut.invalid_launch_options")
                    _require(command_index is None, "shortcut.duplicate_command_placeholder")
                    command_index = len(tokens)
                if "=" in tok:
                    key, val = tok.split("=", 1)
                    _require(not _has_traversal_segment(key) and not _has_traversal_segment(val),
                             "shortcut.invalid_launch_options")
                tokens.append(tok)
        else:
            token_chars.append(ch)
            has_token = True

    _require(quote is None, "shortcut.invalid_launch_options")
    if command_index is not None:
        for prior in tokens[:command_index]:
            _require(not _is_steam_wrapper_token(prior), "shortcut.steam_wrapper_recursion")
    return raw.strip()


def check_safe_staging_dir(directory):
    """Verify staging directory is an absolute existing real dir outside Steam/Decky/system roots."""
    _require(isinstance(directory, (str, Path)) and str(directory), "stage.invalid_dir")
    p = Path(directory)
    _require(p.is_absolute() and ".." not in p.parts, "stage.relative_or_traversal_dir")
    if os.name == "nt":
        _require(not p.anchor.startswith("\\\\"), "stage.unc_dir_refused")
    _require(p.exists() and not p.is_symlink(), "stage.missing_or_symlink_dir")
    raw_stat = p.lstat()
    _require(not (getattr(raw_stat, "st_file_attributes", 0) & 0x400), "stage.reparse_dir_refused")
    _require(stat.S_ISDIR(raw_stat.st_mode), "stage.not_a_directory")
    resolved = p.resolve(strict=True)
    res_stat = resolved.lstat()
    _require(
        not (getattr(res_stat, "st_file_attributes", 0) & 0x400) and stat.S_ISDIR(res_stat.st_mode),
        "stage.reparse_dir_refused",
    )
    posix_str = resolved.as_posix().rstrip("/")
    for root in FORBIDDEN_STAGE_POSIX_ROOTS:
        _require(posix_str != root and not posix_str.startswith(root + "/"), "stage.forbidden_system_root")
    lower_parts = tuple(part.lower() for part in resolved.parts)
    for seg in lower_parts:
        _require(seg not in FORBIDDEN_STAGE_SINGLE_SEGMENTS, "stage.forbidden_production_dir")
    for first, second in FORBIDDEN_STAGE_SEGMENT_PAIRS:
        for i in range(len(lower_parts) - 1):
            _require(
                not (lower_parts[i] == first and lower_parts[i + 1] == second),
                "stage.forbidden_production_dir",
            )
    return resolved


def armada_store_is_apk(path):
    """Exact mirror of ``armada_store/shortcuts.py::_is_apk(path)``."""
    p = str(path)
    if not p.lower().endswith(".apk"):
        return False
    try:
        with zipfile.ZipFile(p, "r") as zf:
            return "AndroidManifest.xml" in zf.namelist() and zf.testzip() is None
    except (OSError, zipfile.BadZipFile):
        return False


def is_valid_standalone_apk(path):
    """Verify both Armada Store's ``_is_apk`` check and full AXML/DEX/META-INF structural validity."""
    if not armada_store_is_apk(path):
        return False
    try:
        receipt = apk_builder.verify_apk_file(path)
    except (apk_builder.ApkFixtureError, OSError, ValueError):
        return False
    return bool(receipt.get("valid_standalone_apk"))


# ============================================================================
# P04a.02: Armada Store · Android Search (OSK Enter Submit "firefox")
# ============================================================================

def verify_p04a02_osk_enter_search(
    observation,
    *,
    expected_query=DEFAULT_SEARCH_QUERY,
    min_osk_alive_ms=MIN_OSK_ALIVE_MS,
    allow_empty_state=False,
    evidence_mode="sandbox_offline",
):
    """Validate P04a.02 OSK Enter search submission in Armada Store -> Android Apps.

    Rejects every historical failure mode:
      - Premature OSK auto-close (< ``min_osk_alive_ms``)
      - Stuck IME pinyin pre-edit instead of committed text (qa-dsh102)
      - Enter closing OSK while leaving page on static Android Apps categories with no
        query submit or results/empty-state readback (qa-dsh107 / qa-agy007)
      - B-cancel failing to restore prior text or triggering an unwanted submit
    """
    mode = _check_mode(evidence_mode)
    _require(type(observation) is dict, "p04a02.observation_not_dict")
    _require(
        isinstance(expected_query, str)
        and 1 <= len(expected_query.strip()) <= 128
        and not _has_invisible(expected_query),
        "p04a02.invalid_expected_query",
    )
    _require(_is_pos_int(min_osk_alive_ms), "p04a02.invalid_min_osk_alive_ms")
    _require(type(allow_empty_state) is bool, "p04a02.invalid_allow_empty_state")

    target_norm = expected_query.strip().casefold()

    _require(observation.get("plugin") == STORE_PLUGIN, "p04a02.wrong_plugin")
    _require(observation.get("section") == "Android Apps", "p04a02.wrong_section")
    _require(observation.get("osk_opened") is True, "p04a02.osk_not_opened")
    osk_alive_ms = observation.get("osk_alive_ms")
    _require(
        _is_pos_int(osk_alive_ms) and osk_alive_ms >= min_osk_alive_ms,
        "p04a02.osk_closed_prematurely",
    )
    _require(observation.get("typed_value") == expected_query, "p04a02.typed_value_mismatch")
    _require(observation.get("ime_preedit") in (None, ""), "p04a02.ime_preedit_stuck")

    _require(observation.get("enter_dispatched") is True, "p04a02.enter_not_dispatched")
    _require(observation.get("osk_closed_after_enter") is True, "p04a02.osk_not_closed_after_enter")
    _require(
        observation.get("input_value_after_enter") == expected_query,
        "p04a02.input_value_lost_after_enter",
    )

    # Wave 89 keyboard.js Enter submit + real search transition verification.
    _require(observation.get("submit_triggered") is True, "p04a02.submit_not_triggered")
    dispatched = observation.get("dispatched_query")
    _require(
        isinstance(dispatched, str) and dispatched.strip().casefold() == target_norm,
        "p04a02.dispatched_query_mismatch",
    )
    _require(observation.get("page_left_categories") is True, "p04a02.still_on_category_home")
    _require(observation.get("still_on_category_home") is False, "p04a02.still_on_category_home")
    _require(observation.get("search_completed") is True, "p04a02.search_not_completed")
    _require(observation.get("auth_loop") is False, "p04a02.auth_loop_detected")
    _require(observation.get("error_banner") in (None, ""), "p04a02.error_banner_present")

    dom_events_verified = False
    if "dom_events" in observation and observation["dom_events"] is not None:
        dom_events = observation["dom_events"]
        _require(
            isinstance(dom_events, (list, tuple))
            and all(isinstance(ev, str) for ev in dom_events),
            "p04a02.invalid_dom_events",
        )
        _require("keydown" in dom_events, "p04a02.missing_enter_keydown")
        _require(
            any(ev in dom_events for ev in ("submit", "search", "keypress")),
            "p04a02.missing_enter_submit_event",
        )
        dom_events_verified = True

    results = observation.get("results")
    _require(isinstance(results, (list, tuple)), "p04a02.results_not_list")
    explicit_empty = observation.get("explicit_empty_state", False)
    _require(type(explicit_empty) is bool, "p04a02.invalid_empty_state_flag")

    matched_hits = 0
    if len(results) == 0:
        _require(allow_empty_state and explicit_empty, "p04a02.no_search_results")
    else:
        _require(explicit_empty is False, "p04a02.conflicting_empty_state")
        for row in results:
            if isinstance(row, str):
                text = row
            elif type(row) is dict:
                parts = [
                    str(row.get(k, ""))
                    for k in ("name", "title", "id", "package", "android_package")
                    if isinstance(row.get(k), str)
                ]
                _require(bool(parts), "p04a02.malformed_result_row")
                text = " ".join(parts)
            else:
                raise RealUiAssertionError("p04a02.malformed_result_row")
            if target_norm in text.casefold():
                matched_hits += 1
        _require(matched_hits >= 1, "p04a02.no_matching_query_result")

    b_cancel_verified = False
    if "b_cancel" in observation and observation["b_cancel"] is not None:
        bc = observation["b_cancel"]
        _require(type(bc) is dict, "p04a02.b_cancel_not_dict")
        _require(bc.get("osk_reopened") is True, "p04a02.b_cancel_osk_not_reopened")
        typed_before = bc.get("typed_before_cancel")
        _require(
            isinstance(typed_before, str)
            and typed_before.startswith(expected_query)
            and typed_before != expected_query,
            "p04a02.b_cancel_unmodified_text",
        )
        _require(bc.get("osk_closed_after_b") is True, "p04a02.b_cancel_osk_not_closed")
        _require(bc.get("value_after_b") == expected_query, "p04a02.b_cancel_value_not_restored")
        _require(bc.get("submitted_on_cancel") is False, "p04a02.b_cancel_triggered_submit")
        b_cancel_verified = True

    return {
        "schema": SCHEMA_VERSION,
        "source": SOURCE,
        "row": "P04a.02",
        "status": "pass",
        "evidence_mode": mode,
        "device_qa": _device_qa_tag(mode),
        "query": expected_query,
        "result_count": len(results),
        "matched_hits": matched_hits,
        "explicit_empty_state": explicit_empty,
        "dom_events_verified": dom_events_verified,
        "b_cancel_verified": b_cancel_verified,
    }


# ============================================================================
# P04a.03: Armada Store · Native APK Picker Staging & Import + 100% Cleanup
# ============================================================================

class P04a03ApkStage:
    """Stage a structurally valid offline ``agy-test-*.apk`` for P04a.03 picker import with 100% cleanup.

    Wraps ``sandbox_apk_builder.create_sandbox_apk`` / ``verify_apk_file`` / ``cleanup_sandbox_apk``
    and snapshots pre-existing directory entries so cleanup proves zero leftover files.
    """

    def __init__(
        self,
        directory,
        *,
        filename=DEFAULT_APK_FILENAME,
        package=DEFAULT_APK_PACKAGE,
        label=DEFAULT_APK_LABEL,
        version_code=apk_builder.DEFAULT_VERSION_CODE,
        version_name=apk_builder.DEFAULT_VERSION_NAME,
        min_sdk=apk_builder.DEFAULT_MIN_SDK,
        target_sdk=apk_builder.DEFAULT_TARGET_SDK,
        compress=True,
    ):
        self.directory = check_safe_staging_dir(directory)
        self.filename = validate_sandbox_apk_filename(filename, "p04a03.invalid_filename")
        self.package = validate_sandbox_package(package, "p04a03.invalid_package")
        self.build_kwargs = {
            "package": self.package,
            "label": label,
            "version_code": version_code,
            "version_name": version_name,
            "min_sdk": min_sdk,
            "target_sdk": target_sdk,
            "compress": compress,
        }
        self.path = self.directory / self.filename
        self._baseline_entries = None
        self.receipt = None
        self.cleanup_receipt = None
        self._cleaned = False

    def stage(self):
        """Exclusively create and double-verify the offline standalone sandbox APK."""
        _require(self.receipt is None, "p04a03.already_staged")
        self._baseline_entries = sorted(entry.name for entry in self.directory.iterdir())
        _require(self.filename not in self._baseline_entries, "p04a03.target_already_exists")
        try:
            raw_receipt = apk_builder.create_sandbox_apk(self.path, **self.build_kwargs)
        except (apk_builder.ApkFixtureError, OSError, ValueError) as exc:
            raise RealUiAssertionError(f"p04a03.stage_failed:{exc}") from exc
        _require(armada_store_is_apk(self.path), "p04a03.armada_is_apk_failed")
        _require(is_valid_standalone_apk(self.path), "p04a03.standalone_apk_verify_failed")
        receipt = deepcopy(raw_receipt)
        receipt["filename"] = self.filename
        receipt["staging_dir"] = str(self.directory)
        receipt["armada_is_apk"] = True
        receipt["picker_ready"] = True
        self.receipt = receipt
        self._cleaned = False
        return deepcopy(receipt)

    def cleanup(self, *, allow_moved=False, imported_copies=(), imported_app_removed=True):
        """Remove staged ``agy-test-*.apk`` (and any sandbox copies) and prove 100% directory restoration."""
        _require(self.receipt is not None, "p04a03.not_staged")
        _require(type(allow_moved) is bool and type(imported_app_removed) is bool, "p04a03.invalid_cleanup_args")

        if self._cleaned and self.cleanup_receipt is not None:
            return deepcopy(self.cleanup_receipt)

        if self.path.exists() or self.path.is_symlink():
            try:
                apk_clean = apk_builder.cleanup_sandbox_apk(
                    self.path, expected_sha256=self.receipt["sha256"]
                )
            except (apk_builder.ApkFixtureError, OSError, ValueError) as exc:
                raise RealUiAssertionError(f"p04a03.cleanup_failed:{exc}") from exc
        else:
            _require(allow_moved, "p04a03.staged_apk_missing_unexpectedly")
            apk_clean = {"path": str(self.path), "removed": False, "already_absent": True}

        cleaned_copies = []
        for copy_path in imported_copies:
            cp = Path(copy_path)
            validate_sandbox_apk_filename(cp.name, "p04a03.invalid_copy_filename")
            check_safe_staging_dir(cp.parent)
            try:
                cleaned_copies.append(apk_builder.cleanup_sandbox_apk(cp))
            except (apk_builder.ApkFixtureError, OSError, ValueError) as exc:
                raise RealUiAssertionError(f"p04a03.copy_cleanup_failed:{exc}") from exc
            _require(not cp.exists() and not cp.is_symlink(), "p04a03.copy_cleanup_incomplete")

        _require(not self.path.exists() and not self.path.is_symlink(), "p04a03.cleanup_incomplete")
        current_entries = sorted(entry.name for entry in self.directory.iterdir())
        leftovers = sorted(set(current_entries) - set(self._baseline_entries))
        missing_baseline = sorted(set(self._baseline_entries) - set(current_entries))
        _require(not leftovers, "p04a03.leftover_files_after_cleanup")
        _require(not missing_baseline, "p04a03.baseline_entries_modified")

        self.cleanup_receipt = {
            "staged_apk_path": str(self.path),
            "filename": self.filename,
            "removed": bool(apk_clean["removed"]),
            "already_absent": bool(apk_clean["already_absent"]),
            "staged_apk_absent": True,
            "imported_app_removed": imported_app_removed,
            "cleaned_copies": cleaned_copies,
            "leftover_entries": [],
            "baseline_dir_restored": True,
        }
        self._cleaned = True
        return deepcopy(self.cleanup_receipt)

    def __enter__(self):
        return self.stage()

    def __exit__(self, exc_type, exc, tb):
        if self.receipt is not None and not self._cleaned:
            if exc_type is not None:
                # Guarantee staged APK removal even when caller raised an exception.
                if self.path.exists() and not self.path.is_symlink():
                    apk_builder.cleanup_sandbox_apk(
                        self.path, expected_sha256=self.receipt["sha256"]
                    )
                self._cleaned = True
            else:
                self.cleanup()
        return False


def verify_p04a03_apk_import(
    stage_receipt,
    import_observation,
    cleanup_receipt,
    *,
    verify_on_disk=True,
    evidence_mode="sandbox_offline",
):
    """Verify P04a.03 native APK file picker import and 100% sandbox cleanup."""
    mode = _check_mode(evidence_mode)
    _require(type(stage_receipt) is dict, "p04a03.stage_receipt_not_dict")
    _require(type(import_observation) is dict, "p04a03.import_observation_not_dict")
    _require(type(cleanup_receipt) is dict, "p04a03.cleanup_receipt_not_dict")
    _require(type(verify_on_disk) is bool, "p04a03.invalid_verify_on_disk")

    _require(stage_receipt.get("valid_standalone_apk") is True, "p04a03.stage_not_valid_apk")
    _require(stage_receipt.get("armada_is_apk") is True, "p04a03.stage_armada_is_apk_false")
    _require(is_sha256(stage_receipt.get("sha256")), "p04a03.stage_bad_sha256")
    filename = validate_sandbox_apk_filename(stage_receipt.get("filename"), "p04a03.stage_bad_filename")
    manifest = stage_receipt.get("manifest")
    _require(type(manifest) is dict, "p04a03.stage_missing_manifest")
    package = validate_sandbox_package(manifest.get("package"), "p04a03.stage_bad_package")
    label = manifest.get("label")
    _require(isinstance(label, str) and bool(label), "p04a03.stage_missing_label")

    _require(import_observation.get("plugin") == STORE_PLUGIN, "p04a03.wrong_plugin")
    _require(import_observation.get("picker_opened") is True, "p04a03.picker_not_opened")
    _require(import_observation.get("selected_filename") == filename, "p04a03.selected_filename_mismatch")
    if "selected_path" in import_observation and import_observation["selected_path"] is not None:
        sel = Path(import_observation["selected_path"])
        _require(sel.name == filename, "p04a03.selected_path_basename_mismatch")
    _require(import_observation.get("import_method") in ALLOWED_IMPORT_METHODS, "p04a03.unexpected_import_method")

    error_text = import_observation.get("error")
    _require(
        error_text in (None, ""),
        "p04a03.dummy_apk_rejected"
        if isinstance(error_text, str) and "standalone apk" in error_text.lower()
        else "p04a03.import_error_present",
    )
    _require(import_observation.get("rejected_invalid_apk") is False, "p04a03.dummy_apk_rejected")
    _require(import_observation.get("auth_loop") is False, "p04a03.auth_loop_detected")
    _require(import_observation.get("import_succeeded") is True, "p04a03.import_not_succeeded")
    _require(import_observation.get("imported_package") == package, "p04a03.imported_package_mismatch")
    if "imported_label" in import_observation and import_observation["imported_label"] is not None:
        _require(import_observation["imported_label"] == label, "p04a03.imported_label_mismatch")

    _require(cleanup_receipt.get("staged_apk_absent") is True, "p04a03.staged_apk_not_cleaned")
    _require(cleanup_receipt.get("baseline_dir_restored") is True, "p04a03.staging_dir_not_restored")
    _require(cleanup_receipt.get("leftover_entries") == [], "p04a03.leftover_files_present")
    _require(cleanup_receipt.get("imported_app_removed") is True, "p04a03.imported_app_not_removed")

    staged_path = cleanup_receipt.get("staged_apk_path") or stage_receipt.get("path")
    _require(isinstance(staged_path, str) and bool(staged_path), "p04a03.missing_staged_path")
    if verify_on_disk:
        p = Path(staged_path)
        _require(not p.exists() and not p.is_symlink(), "p04a03.staged_apk_still_exists_on_disk")

    return {
        "schema": SCHEMA_VERSION,
        "source": SOURCE,
        "row": "P04a.03",
        "status": "pass",
        "evidence_mode": mode,
        "device_qa": _device_qa_tag(mode),
        "filename": filename,
        "package": package,
        "apk_sha256": stage_receipt["sha256"],
        "cleanup_verified": True,
    }


# ============================================================================
# P04b.01-.06: Armada Store · agy-test- Shortcut Lifecycle & Cleanup Assertions
# ============================================================================

def _normalize_shortcut_list(rows, code):
    _require(isinstance(rows, (list, tuple)), code)
    seen = set()
    by_id = {}
    for row in rows:
        _require(type(row) is dict, code)
        appid = validate_shortcut_appid(row.get("appid"), code)
        _require(appid not in seen, f"{code}.duplicate_appid")
        seen.add(appid)
        by_id[appid] = row
    return by_id


def _assert_user_shortcuts_preserved(baseline_user_shortcuts, after_shortcuts, code):
    base_map = _normalize_shortcut_list(baseline_user_shortcuts, f"{code}.invalid_baseline")
    after_map = _normalize_shortcut_list(after_shortcuts, f"{code}.invalid_after")
    for appid, expected_row in base_map.items():
        _require(appid in after_map, f"{code}.user_shortcut_lost")
        _require(after_map[appid] == expected_row, f"{code}.user_shortcut_mutated")
    return base_map, after_map


def _is_sandbox_shortcut_row(row):
    app = row.get("app")
    name = row.get("name")
    if isinstance(app, str):
        if SANDBOX_ID_RE.fullmatch(app) is not None:
            return True
        if app.startswith(apk_builder.SANDBOX_PACKAGE_PREFIXES):
            return True
    if isinstance(name, str) and name.casefold().startswith(SANDBOX_NAME_PREFIXES):
        return True
    return False


def verify_p04b01_create_shortcut(
    shortcut,
    *,
    baseline_user_shortcuts,
    after_shortcuts,
    steam_vdf_unchanged=True,
    strict_consent=False,
    evidence_mode="sandbox_offline",
):
    """P04b.01: Verify isolated ``agy-test-`` Store shortcut creation with Wave 89 %command% parity."""
    mode = _check_mode(evidence_mode)
    _require(type(shortcut) is dict, "p04b01.shortcut_not_dict")
    _require(steam_vdf_unchanged is True, "p04b01.steam_vdf_mutated")
    _require(shortcut.get("error") in (None, ""), "p04b01.shortcut_error_present")

    appid = validate_shortcut_appid(shortcut.get("appid"), "p04b01.invalid_appid")
    _require(shortcut.get("plugin") == STORE_PLUGIN, "p04b01.wrong_plugin")
    _require(shortcut.get("source_plugin") == STORE_PLUGIN, "p04b01.missing_source_plugin")
    app_ref = validate_sandbox_app_ref(shortcut.get("app"), "p04b01.non_sandbox_app")
    name = validate_sandbox_shortcut_name(shortcut.get("name"), "p04b01.non_sandbox_name")
    exe = validate_posix_exe(shortcut.get("exe"), "p04b01.invalid_exe")
    launch_options = validate_shortcut_launch_options(
        shortcut.get("launch_options", ""), strict_consent=strict_consent
    )

    base_map, after_map = _assert_user_shortcuts_preserved(
        baseline_user_shortcuts, after_shortcuts, "p04b01"
    )
    _require(appid not in base_map, "p04b01.collides_with_user_shortcut")
    _require(appid in after_map and after_map[appid] == shortcut, "p04b01.created_shortcut_not_present")

    return {
        "schema": SCHEMA_VERSION,
        "source": SOURCE,
        "row": "P04b.01",
        "status": "pass",
        "evidence_mode": mode,
        "device_qa": _device_qa_tag(mode),
        "appid": appid,
        "app": app_ref,
        "name": name,
        "exe": exe,
        "launch_options": launch_options,
        "uses_command_placeholder": "%command%" in launch_options.lower(),
        "steam_vdf_unchanged": True,
    }


def verify_p04b02_launch_shortcut(
    created_shortcut,
    launch_obs,
    *,
    strict_consent=False,
    evidence_mode="sandbox_offline",
):
    """P04b.02: Verify launching ONLY the owned ``agy-test-`` Store shortcut."""
    mode = _check_mode(evidence_mode)
    _require(type(created_shortcut) is dict and type(launch_obs) is dict, "p04b02.invalid_payload")
    appid = validate_shortcut_appid(created_shortcut.get("appid"), "p04b02.invalid_expected_appid")
    app_ref = validate_sandbox_app_ref(created_shortcut.get("app"), "p04b02.non_sandbox_app")

    _require(launch_obs.get("appid") == appid, "p04b02.launched_appid_mismatch")
    _require(launch_obs.get("app") == app_ref, "p04b02.launched_app_mismatch")
    _require(launch_obs.get("launch_dispatched") is True, "p04b02.launch_not_dispatched")
    _require(launch_obs.get("active") is True, "p04b02.session_not_active")
    session_id = launch_obs.get("session_id")
    _require(
        isinstance(session_id, str) and SESSION_ID_RE.fullmatch(session_id) is not None,
        "p04b02.invalid_session_id",
    )
    _require(launch_obs.get("error") in (None, ""), "p04b02.launch_error_present")
    _require(launch_obs.get("invalid_launch_options_error", False) is False,
             "p04b02.invalid_launch_options_error")
    if "launch_options" in launch_obs and launch_obs["launch_options"] is not None:
        _require(
            launch_obs["launch_options"] == created_shortcut.get("launch_options", ""),
            "p04b02.launch_options_drift",
        )
        validate_shortcut_launch_options(launch_obs["launch_options"], strict_consent=strict_consent)
    _require(launch_obs.get("steam_vdf_unchanged") is True, "p04b02.steam_vdf_mutated")

    return {
        "schema": SCHEMA_VERSION,
        "source": SOURCE,
        "row": "P04b.02",
        "status": "pass",
        "evidence_mode": mode,
        "device_qa": _device_qa_tag(mode),
        "appid": appid,
        "app": app_ref,
        "session_id": session_id,
    }


def verify_p04b03_app_exit(launch_receipt, exit_obs, *, evidence_mode="sandbox_offline"):
    """P04b.03: Verify clean exit of the launched ``agy-test-`` app back to Aurora UI."""
    mode = _check_mode(evidence_mode)
    _require(type(launch_receipt) is dict and type(exit_obs) is dict, "p04b03.invalid_payload")
    appid = validate_shortcut_appid(launch_receipt.get("appid"), "p04b03.invalid_appid")
    session_id = launch_receipt.get("session_id")
    _require(isinstance(session_id, str) and bool(session_id), "p04b03.missing_session_id")

    _require(exit_obs.get("appid") == appid, "p04b03.appid_mismatch")
    _require(exit_obs.get("session_id") == session_id, "p04b03.session_id_mismatch")
    _require(exit_obs.get("exited_cleanly") is True, "p04b03.not_clean_exit")
    _require(exit_obs.get("crashed", False) is False, "p04b03.app_crashed")
    _require(exit_obs.get("process_alive_after") is False, "p04b03.orphan_process_alive")
    _require(exit_obs.get("running_game_after") is None, "p04b03.running_game_not_cleared")
    screen = exit_obs.get("screen_after")
    _require(
        isinstance(screen, str)
        and 1 <= len(screen) <= 128
        and screen == screen.strip()
        and not _has_invisible(screen)
        and screen.casefold() != "unknown",
        "p04b03.unverified_screen_after_exit",
    )
    _require(exit_obs.get("modal_after") is None, "p04b03.unexpected_modal_after_exit")
    if "exit_code" in exit_obs and exit_obs["exit_code"] is not None:
        _require(type(exit_obs["exit_code"]) is int, "p04b03.invalid_exit_code")

    return {
        "schema": SCHEMA_VERSION,
        "source": SOURCE,
        "row": "P04b.03",
        "status": "pass",
        "evidence_mode": mode,
        "device_qa": _device_qa_tag(mode),
        "appid": appid,
        "session_id": session_id,
        "screen_after": screen,
    }


def verify_p04b04_uninstall_preserve_user(
    created_shortcut,
    *,
    baseline_user_shortcuts,
    after_shortcuts,
    uninstall_obs,
    evidence_mode="sandbox_offline",
):
    """P04b.04: Verify removing the plugin-owned ``agy-test-`` shortcut/app preserves all user shortcuts."""
    mode = _check_mode(evidence_mode)
    _require(type(created_shortcut) is dict and type(uninstall_obs) is dict, "p04b04.invalid_payload")
    appid = validate_shortcut_appid(created_shortcut.get("appid"), "p04b04.invalid_appid")
    app_ref = validate_sandbox_app_ref(created_shortcut.get("app"), "p04b04.non_sandbox_app")

    _require(uninstall_obs.get("uninstall_succeeded") is True, "p04b04.uninstall_not_succeeded")
    _require(uninstall_obs.get("app_removed") is True, "p04b04.app_not_removed")
    _require(uninstall_obs.get("steam_vdf_unchanged") is True, "p04b04.steam_vdf_mutated")
    _require(uninstall_obs.get("error") in (None, ""), "p04b04.uninstall_error_present")

    base_map, after_map = _assert_user_shortcuts_preserved(
        baseline_user_shortcuts, after_shortcuts, "p04b04"
    )
    _require(appid not in after_map, "p04b04.target_shortcut_still_present")
    for row in after_map.values():
        _require(
            not (row.get("app") == app_ref and row.get("source_plugin") == STORE_PLUGIN),
            "p04b04.duplicate_plugin_shortcut_remained",
        )

    return {
        "schema": SCHEMA_VERSION,
        "source": SOURCE,
        "row": "P04b.04",
        "status": "pass",
        "evidence_mode": mode,
        "device_qa": _device_qa_tag(mode),
        "removed_appid": appid,
        "removed_app": app_ref,
        "preserved_user_shortcut_count": len(base_map),
    }


def verify_p04b05_reload_app(
    reload_obs,
    *,
    baseline_user_shortcuts,
    after_shortcuts,
    evidence_mode="sandbox_offline",
):
    """P04b.05: Verify Store reload completes without auth loop, permission timeout, or user-shortcut loss."""
    mode = _check_mode(evidence_mode)
    _require(type(reload_obs) is dict, "p04b05.invalid_payload")
    _require(reload_obs.get("plugin") == STORE_PLUGIN, "p04b05.wrong_plugin")
    _require(reload_obs.get("reload_requested") is True, "p04b05.reload_not_requested")
    _require(reload_obs.get("reload_completed") is True, "p04b05.reload_not_completed")
    _require(reload_obs.get("auth_loop") is False, "p04b05.auth_loop_detected")
    _require(reload_obs.get("permission_timeout") is False, "p04b05.permission_timeout")
    _require(reload_obs.get("loader_connected") is True, "p04b05.loader_disconnected")
    pid_before = reload_obs.get("decky_pid_before")
    pid_after = reload_obs.get("decky_pid_after")
    _require(_is_pos_int(pid_before) and _is_pos_int(pid_after), "p04b05.invalid_decky_pid")
    expect_same_pid = reload_obs.get("expect_same_loader_pid", True)
    _require(type(expect_same_pid) is bool, "p04b05.invalid_expect_same_pid")
    if expect_same_pid:
        _require(pid_after == pid_before, "p04b05.unexpected_decky_pid_change")
    _require(reload_obs.get("pending_reloads_after") == [], "p04b05.pending_reloads_not_cleared")
    _require(reload_obs.get("shortcuts_reconciled") is True, "p04b05.shortcuts_not_reconciled")
    _require(reload_obs.get("steam_vdf_unchanged") is True, "p04b05.steam_vdf_mutated")

    base_map, _ = _assert_user_shortcuts_preserved(baseline_user_shortcuts, after_shortcuts, "p04b05")

    return {
        "schema": SCHEMA_VERSION,
        "source": SOURCE,
        "row": "P04b.05",
        "status": "pass",
        "evidence_mode": mode,
        "device_qa": _device_qa_tag(mode),
        "decky_pid": pid_after,
        "preserved_user_shortcut_count": len(base_map),
    }


def verify_p04b06_switch_app(switch_obs, *, evidence_mode="sandbox_offline"):
    """P04b.06: Verify switching between two distinct isolated ``agy-test-`` Store shortcuts."""
    mode = _check_mode(evidence_mode)
    _require(type(switch_obs) is dict, "p04b06.invalid_payload")
    from_appid = validate_shortcut_appid(switch_obs.get("from_appid"), "p04b06.invalid_from_appid")
    to_appid = validate_shortcut_appid(switch_obs.get("to_appid"), "p04b06.invalid_to_appid")
    _require(from_appid != to_appid, "p04b06.same_appid_switch")

    from_app = validate_sandbox_app_ref(switch_obs.get("from_app"), "p04b06.non_sandbox_from_app")
    to_app = validate_sandbox_app_ref(switch_obs.get("to_app"), "p04b06.non_sandbox_to_app")
    _require(from_app != to_app, "p04b06.same_app_switch")

    from_session = switch_obs.get("from_session_id")
    to_session = switch_obs.get("to_session_id")
    _require(
        isinstance(from_session, str) and SESSION_ID_RE.fullmatch(from_session) is not None
        and isinstance(to_session, str) and SESSION_ID_RE.fullmatch(to_session) is not None
        and from_session != to_session,
        "p04b06.invalid_or_reused_session_id",
    )

    _require(switch_obs.get("from_retired_or_backgrounded") is True, "p04b06.from_app_not_retired")
    _require(switch_obs.get("to_active") is True, "p04b06.to_app_not_active")
    _require(switch_obs.get("stale_from_binding_leaked") is False, "p04b06.stale_binding_leaked")
    _require(switch_obs.get("unexpected_desktop_switch") is False, "p04b06.unexpected_desktop_switch")
    _require(switch_obs.get("final_clean_exit") is True, "p04b06.final_exit_not_clean")
    _require(switch_obs.get("running_game_after") is None, "p04b06.running_game_not_cleared")
    _require(switch_obs.get("steam_vdf_unchanged") is True, "p04b06.steam_vdf_mutated")

    return {
        "schema": SCHEMA_VERSION,
        "source": SOURCE,
        "row": "P04b.06",
        "status": "pass",
        "evidence_mode": mode,
        "device_qa": _device_qa_tag(mode),
        "from_appid": from_appid,
        "to_appid": to_appid,
        "from_app": from_app,
        "to_app": to_app,
    }


def assert_p04b_cleanup_complete(
    *,
    baseline_user_shortcuts,
    final_shortcuts,
    installed_sandbox_apps,
    staged_apk_paths=(),
    vdf_sha_before=None,
    vdf_sha_after=None,
):
    """Assert 100% post-test cleanup: zero ``agy-test-`` shortcuts/apps/APKs and zero VDF drift."""
    base_map, final_map = _assert_user_shortcuts_preserved(
        baseline_user_shortcuts, final_shortcuts, "p04b.cleanup"
    )
    for appid, row in final_map.items():
        if appid not in base_map:
            _require(not _is_sandbox_shortcut_row(row), "p04b.cleanup.sandbox_shortcut_remained")
    _require(
        isinstance(installed_sandbox_apps, (list, tuple)) and len(installed_sandbox_apps) == 0,
        "p04b.cleanup.sandbox_apps_remained",
    )
    checked_paths = []
    for raw_path in staged_apk_paths:
        p = Path(raw_path)
        validate_sandbox_apk_filename(p.name, "p04b.cleanup.non_sandbox_apk_path")
        _require(not p.exists() and not p.is_symlink(), "p04b.cleanup.staged_apk_still_exists")
        checked_paths.append(str(p))

    vdf_verified = False
    if vdf_sha_before is not None or vdf_sha_after is not None:
        _require(
            is_sha256(vdf_sha_before) and is_sha256(vdf_sha_after) and vdf_sha_before == vdf_sha_after,
            "p04b.cleanup.vdf_sha_mismatch",
        )
        vdf_verified = True

    return {
        "cleanup_complete": True,
        "preserved_user_shortcut_count": len(base_map),
        "remaining_sandbox_shortcuts": 0,
        "remaining_sandbox_apps": 0,
        "checked_absent_apks": checked_paths,
        "vdf_sha_verified": vdf_verified,
    }


def verify_p04b_lifecycle(bundle, *, strict_consent=False, evidence_mode="sandbox_offline"):
    """Verify the complete P04b.01-.06 Store shortcut lifecycle plus 100% final cleanup."""
    mode = _check_mode(evidence_mode)
    _require(type(bundle) is dict, "p04b.bundle_not_dict")

    baseline_user = bundle.get("baseline_user_shortcuts")
    created_shortcut = bundle.get("created_shortcut")

    r01 = verify_p04b01_create_shortcut(
        created_shortcut,
        baseline_user_shortcuts=baseline_user,
        after_shortcuts=bundle.get("after_create_shortcuts"),
        steam_vdf_unchanged=bundle.get("create_steam_vdf_unchanged", True),
        strict_consent=strict_consent,
        evidence_mode=mode,
    )
    r02 = verify_p04b02_launch_shortcut(
        created_shortcut,
        bundle.get("launch_obs"),
        strict_consent=strict_consent,
        evidence_mode=mode,
    )
    r03 = verify_p04b03_app_exit(r02, bundle.get("exit_obs"), evidence_mode=mode)
    r05 = verify_p04b05_reload_app(
        bundle.get("reload_obs"),
        baseline_user_shortcuts=baseline_user,
        after_shortcuts=bundle.get("after_reload_shortcuts"),
        evidence_mode=mode,
    )
    r06 = verify_p04b06_switch_app(bundle.get("switch_obs"), evidence_mode=mode)
    _require(r06["from_appid"] == r01["appid"], "p04b.switch_not_bound_to_created_shortcut")
    r04 = verify_p04b04_uninstall_preserve_user(
        created_shortcut,
        baseline_user_shortcuts=baseline_user,
        after_shortcuts=bundle.get("after_uninstall_shortcuts"),
        uninstall_obs=bundle.get("uninstall_obs"),
        evidence_mode=mode,
    )
    cleanup = assert_p04b_cleanup_complete(
        baseline_user_shortcuts=baseline_user,
        final_shortcuts=bundle.get("final_shortcuts", bundle.get("after_uninstall_shortcuts")),
        installed_sandbox_apps=bundle.get("final_installed_sandbox_apps", []),
        staged_apk_paths=bundle.get("staged_apk_paths", ()),
        vdf_sha_before=bundle.get("vdf_sha_before"),
        vdf_sha_after=bundle.get("vdf_sha_after"),
    )

    return {
        "schema": SCHEMA_VERSION,
        "source": SOURCE,
        "rows": ("P04b.01", "P04b.02", "P04b.03", "P04b.04", "P04b.05", "P04b.06"),
        "status": "pass",
        "evidence_mode": mode,
        "device_qa": _device_qa_tag(mode),
        "results": {
            "P04b.01": r01,
            "P04b.02": r02,
            "P04b.03": r03,
            "P04b.04": r04,
            "P04b.05": r05,
            "P04b.06": r06,
        },
        "cleanup": cleanup,
    }


# ============================================================================
# P03a.04 / P03a.05 / P03b.04: Armada Emulation Sandbox Assertion Helpers
# ============================================================================

def _parse_semver(version):
    if not isinstance(version, str):
        return None
    m = SEMVER_RE.fullmatch(version.strip())
    if m is None:
        return None
    return tuple(int(part) for part in m.groups())


def assert_p03a04_emulation_replace(obs, *, evidence_mode="sandbox_offline"):
    """P03a.04 sandbox assertion: bad-SHA replace fails closed keeping old binary; good-SHA replaces cleanly."""
    mode = _check_mode(evidence_mode)
    _require(type(obs) is dict, "p03a04.invalid_payload")
    _require(obs.get("plugin") == EMULATION_PLUGIN, "p03a04.wrong_plugin")
    app = validate_sandbox_id(obs.get("app"), "p03a04.non_sandbox_emulator")

    old_ver = obs.get("old_version")
    new_ver = obs.get("new_version")
    _require(
        isinstance(old_ver, str) and bool(old_ver.strip())
        and isinstance(new_ver, str) and bool(new_ver.strip())
        and old_ver != new_ver,
        "p03a04.invalid_version_pair",
    )

    old_sha = obs.get("old_sha256")
    bad_sha = obs.get("bad_candidate_sha256")
    expected_new_sha = obs.get("expected_new_sha256")
    actual_new_sha = obs.get("actual_new_sha256")
    _require(
        is_sha256(old_sha) and is_sha256(bad_sha)
        and is_sha256(expected_new_sha) and is_sha256(actual_new_sha),
        "p03a04.invalid_sha256",
    )
    _require(bad_sha != expected_new_sha and old_sha != expected_new_sha, "p03a04.indistinct_sha256")

    # Phase 1: corrupt/bad-SHA replacement must fail closed and leave prior artifact untouched.
    _require(obs.get("bad_sha_rejected") is True, "p03a04.bad_sha_not_rejected")
    _require(obs.get("version_after_bad_sha") == old_ver, "p03a04.old_version_corrupted_on_bad_sha")
    _require(obs.get("sha_after_bad_sha") == old_sha, "p03a04.old_binary_corrupted_on_bad_sha")

    # Phase 2: verified replacement transitions cleanly with exact readback & queue isolation.
    _require(obs.get("replace_succeeded") is True, "p03a04.replace_not_succeeded")
    _require(obs.get("version_after_replace") == new_ver, "p03a04.new_version_mismatch")
    _require(actual_new_sha == expected_new_sha, "p03a04.new_sha_mismatch")
    _require(obs.get("desktop_exec_matches") is True, "p03a04.desktop_exec_mismatch")

    queue_apps = obs.get("queue_apps")
    _require(
        isinstance(queue_apps, (list, tuple)) and set(queue_apps) <= {app},
        "p03a04.foreign_app_in_queue",
    )
    _require(obs.get("pending_tasks_after") == 0, "p03a04.pending_tasks_not_drained")

    if "shortcut_appid_before" in obs and obs["shortcut_appid_before"] is not None:
        before_id = obs["shortcut_appid_before"]
        after_id = obs.get("shortcut_appid_after")
        _require(_is_pos_int(before_id) and after_id == before_id, "p03a04.shortcut_not_preserved")

    _require(obs.get("unrelated_entries_unchanged") is True, "p03a04.unrelated_entries_mutated")
    _require(obs.get("cleanup_verified") is True, "p03a04.cleanup_not_verified")

    return {
        "schema": SCHEMA_VERSION,
        "source": SOURCE,
        "row": "P03a.04",
        "status": "pass",
        "evidence_mode": mode,
        "device_qa": _device_qa_tag(mode),
        "app": app,
        "from_version": old_ver,
        "to_version": new_ver,
        "bad_sha_guard_verified": True,
        "cleanup_verified": True,
    }


def assert_p03a05_emulation_update(obs, *, evidence_mode="sandbox_offline"):
    """P03a.05 sandbox assertion: isolated feed update advances version with exact artifact & Exec readback."""
    mode = _check_mode(evidence_mode)
    _require(type(obs) is dict, "p03a05.invalid_payload")
    _require(obs.get("plugin") == EMULATION_PLUGIN, "p03a05.wrong_plugin")
    app = validate_sandbox_id(obs.get("app"), "p03a05.non_sandbox_emulator")

    from_ver = obs.get("from_version")
    to_ver = obs.get("to_version")
    _require(
        isinstance(from_ver, str) and bool(from_ver.strip())
        and isinstance(to_ver, str) and bool(to_ver.strip())
        and from_ver != to_ver,
        "p03a05.invalid_version_pair",
    )
    from_sv, to_sv = _parse_semver(from_ver), _parse_semver(to_ver)
    if from_sv is not None and to_sv is not None:
        _require(to_sv > from_sv, "p03a05.update_not_monotonic")

    old_sha = obs.get("old_sha256")
    expected_new_sha = obs.get("expected_new_sha256")
    actual_new_sha = obs.get("actual_new_sha256")
    _require(
        is_sha256(old_sha) and is_sha256(expected_new_sha) and is_sha256(actual_new_sha),
        "p03a05.invalid_sha256",
    )
    _require(old_sha != expected_new_sha, "p03a05.unchanged_artifact_sha")
    _require(actual_new_sha == expected_new_sha, "p03a05.new_sha_mismatch")

    rollback_verified = False
    if "failed_attempt" in obs and obs["failed_attempt"] is not None:
        fa = obs["failed_attempt"]
        _require(type(fa) is dict, "p03a05.invalid_failed_attempt")
        _require(fa.get("outcome") in ("failed", "cancelled"), "p03a05.invalid_failed_outcome")
        _require(fa.get("version_after_failure") == from_ver, "p03a05.version_lost_on_failure")
        _require(fa.get("sha_after_failure") == old_sha, "p03a05.binary_lost_on_failure")
        rollback_verified = True

    queue_apps = obs.get("queue_apps")
    _require(
        isinstance(queue_apps, (list, tuple)) and set(queue_apps) <= {app},
        "p03a05.foreign_app_in_queue",
    )
    _require(obs.get("pending_tasks_after") == 0, "p03a05.pending_tasks_not_drained")
    _require(obs.get("update_succeeded") is True, "p03a05.update_not_succeeded")
    _require(obs.get("version_after_update") == to_ver, "p03a05.version_after_update_mismatch")
    _require(obs.get("desktop_exec_matches") is True, "p03a05.desktop_exec_mismatch")
    _require(obs.get("unrelated_entries_unchanged") is True, "p03a05.unrelated_entries_mutated")
    _require(obs.get("cleanup_verified") is True, "p03a05.cleanup_not_verified")

    return {
        "schema": SCHEMA_VERSION,
        "source": SOURCE,
        "row": "P03a.05",
        "status": "pass",
        "evidence_mode": mode,
        "device_qa": _device_qa_tag(mode),
        "app": app,
        "from_version": from_ver,
        "to_version": to_ver,
        "rollback_verified": rollback_verified,
        "cleanup_verified": True,
    }


def assert_p03b04_emulation_reload(obs, *, require_settled=True, evidence_mode="sandbox_offline"):
    """P03b.04 sandbox assertion: ``pendingReloads`` / ``clear_reload`` race-fence and isolation guard."""
    mode = _check_mode(evidence_mode)
    _require(type(obs) is dict and type(require_settled) is bool, "p03b04.invalid_payload")
    _require(obs.get("plugin") == EMULATION_PLUGIN, "p03b04.wrong_plugin")

    before = obs.get("pending_reloads_before")
    after = obs.get("pending_reloads_after")
    _require(
        isinstance(before, (list, tuple)) and len(before) >= 1 and len(set(before)) == len(before),
        "p03b04.invalid_pending_reloads_before",
    )
    for target in before:
        validate_sandbox_id(target, "p03b04.non_sandbox_reload_target")
    _require(isinstance(after, (list, tuple)), "p03b04.invalid_pending_reloads_after")

    # Race-fence invariant: clear_reload must NEVER advance before reload settles.
    _require(obs.get("clear_reload_called_before_settle") is False, "p03b04.clear_before_settle")
    _require(obs.get("unrelated_shortcuts_unchanged") is True, "p03b04.unrelated_shortcuts_mutated")

    settled = obs.get("reload_settled")
    _require(type(settled) is bool, "p03b04.invalid_reload_settled")
    if not settled:
        _require(obs.get("clear_reload_executed") is False, "p03b04.cleared_while_unsettled")
        _require(list(after) == list(before), "p03b04.pending_reloads_lost_while_unsettled")
        _require(not require_settled, "p03b04.reload_not_settled")
        status = "retained_unsettled"
    else:
        _require(obs.get("reload_triggered") is True, "p03b04.reload_not_triggered")
        _require(obs.get("clear_reload_executed") is True, "p03b04.clear_reload_not_executed")
        _require(list(after) == [], "p03b04.pending_reloads_not_cleared")
        status = "pass"

    if mode == "sandbox_offline":
        _require(obs.get("live_loader_restarted") is False, "p03b04.sandbox_touched_live_loader")
    else:
        _require(obs.get("loader_healthy_after") is True, "p03b04.loader_unhealthy_after_reload")
        _require(obs.get("auth_loop") is False, "p03b04.auth_loop_detected")

    return {
        "schema": SCHEMA_VERSION,
        "source": SOURCE,
        "row": "P03b.04",
        "status": status,
        "evidence_mode": mode,
        "device_qa": _device_qa_tag(mode),
        "cleared_targets": list(before) if settled else [],
        "pending_after": list(after),
    }


# ============================================================================
# End-to-End Offline Self-Rehearsal & CLI
# ============================================================================

def rehearse_offline(staging_dir=None):
    """Run a 100% offline rehearsal of P04a.02, P04a.03 (real APK bytes + cleanup), P04b.01-.06, and P03a/P03b."""
    own_tmp = None
    if staging_dir is None:
        own_tmp = tempfile.TemporaryDirectory(prefix="agy-test-p04-rehearsal-")
        work_dir = Path(own_tmp.name).resolve()
    else:
        work_dir = check_safe_staging_dir(staging_dir)

    try:
        r_p04a02 = verify_p04a02_osk_enter_search({
            "plugin": STORE_PLUGIN,
            "section": "Android Apps",
            "osk_opened": True,
            "osk_alive_ms": 1450,
            "typed_value": "firefox",
            "ime_preedit": "",
            "enter_dispatched": True,
            "osk_closed_after_enter": True,
            "input_value_after_enter": "firefox",
            "submit_triggered": True,
            "dispatched_query": "firefox",
            "page_left_categories": True,
            "still_on_category_home": False,
            "search_completed": True,
            "auth_loop": False,
            "error_banner": None,
            "dom_events": ["keydown", "keypress", "search", "submit", "keyup"],
            "results": [{"name": "Firefox", "package": "org.mozilla.firefox"}],
            "explicit_empty_state": False,
            "b_cancel": {
                "osk_reopened": True,
                "typed_before_cancel": "firefoxzzzz",
                "osk_closed_after_b": True,
                "value_after_b": "firefox",
                "submitted_on_cancel": False,
            },
        })

        stage = P04a03ApkStage(work_dir)
        with stage as apk_receipt:
            import_obs = {
                "plugin": STORE_PLUGIN,
                "picker_opened": True,
                "selected_filename": apk_receipt["filename"],
                "selected_path": apk_receipt["path"],
                "import_method": "import_android",
                "rejected_invalid_apk": False,
                "error": None,
                "auth_loop": False,
                "import_succeeded": True,
                "imported_package": apk_receipt["manifest"]["package"],
                "imported_label": apk_receipt["manifest"]["label"],
            }
        r_p04a03 = verify_p04a03_apk_import(apk_receipt, import_obs, stage.cleanup_receipt)

        user_sentinel = {
            "appid": 0x80000101,
            "plugin": "user",
            "source_plugin": "",
            "app": "user-existing-sentinel",
            "name": "User Existing Entry",
            "exe": "/usr/bin/true",
            "launch_options": "",
        }
        sandbox_shortcut = {
            "appid": 0x8000A001,
            "plugin": STORE_PLUGIN,
            "source_plugin": STORE_PLUGIN,
            "app": DEFAULT_APK_PACKAGE,
            "name": "AGY Test P04a03 Store",
            "exe": "/usr/bin/armada-android-launch",
            "launch_options": "AGY_TEST=1 %command% --package dev.agy.test.p04a03",
        }
        vdf_sha = "a" * 64
        r_p04b = verify_p04b_lifecycle({
            "baseline_user_shortcuts": [user_sentinel],
            "created_shortcut": sandbox_shortcut,
            "after_create_shortcuts": [user_sentinel, sandbox_shortcut],
            "launch_obs": {
                "appid": sandbox_shortcut["appid"],
                "app": sandbox_shortcut["app"],
                "launch_dispatched": True,
                "active": True,
                "session_id": "agy-test-sess-001",
                "launch_options": sandbox_shortcut["launch_options"],
                "error": None,
                "steam_vdf_unchanged": True,
            },
            "exit_obs": {
                "appid": sandbox_shortcut["appid"],
                "session_id": "agy-test-sess-001",
                "exited_cleanly": True,
                "process_alive_after": False,
                "running_game_after": None,
                "screen_after": "Tab",
                "modal_after": None,
                "exit_code": 0,
            },
            "reload_obs": {
                "plugin": STORE_PLUGIN,
                "reload_requested": True,
                "reload_completed": True,
                "auth_loop": False,
                "permission_timeout": False,
                "loader_connected": True,
                "decky_pid_before": 1976,
                "decky_pid_after": 1976,
                "pending_reloads_after": [],
                "shortcuts_reconciled": True,
                "steam_vdf_unchanged": True,
            },
            "after_reload_shortcuts": [user_sentinel, sandbox_shortcut],
            "switch_obs": {
                "from_appid": sandbox_shortcut["appid"],
                "to_appid": 0x8000A002,
                "from_app": sandbox_shortcut["app"],
                "to_app": "dev.agy.test.p04b06",
                "from_session_id": "agy-test-sess-002",
                "to_session_id": "agy-test-sess-003",
                "from_retired_or_backgrounded": True,
                "to_active": True,
                "stale_from_binding_leaked": False,
                "unexpected_desktop_switch": False,
                "final_clean_exit": True,
                "running_game_after": None,
                "steam_vdf_unchanged": True,
            },
            "after_uninstall_shortcuts": [user_sentinel],
            "uninstall_obs": {
                "uninstall_succeeded": True,
                "app_removed": True,
                "steam_vdf_unchanged": True,
                "error": None,
            },
            "final_shortcuts": [user_sentinel],
            "final_installed_sandbox_apps": [],
            "staged_apk_paths": [apk_receipt["path"]],
            "vdf_sha_before": vdf_sha,
            "vdf_sha_after": vdf_sha,
        })

        r_p03a04 = assert_p03a04_emulation_replace({
            "plugin": EMULATION_PLUGIN,
            "app": "agy-test-emu-alpha",
            "old_version": "1.1.0",
            "new_version": "1.2.0",
            "old_sha256": "1" * 64,
            "bad_candidate_sha256": "2" * 64,
            "expected_new_sha256": "3" * 64,
            "actual_new_sha256": "3" * 64,
            "bad_sha_rejected": True,
            "version_after_bad_sha": "1.1.0",
            "sha_after_bad_sha": "1" * 64,
            "replace_succeeded": True,
            "version_after_replace": "1.2.0",
            "desktop_exec_matches": True,
            "queue_apps": ["agy-test-emu-alpha"],
            "pending_tasks_after": 0,
            "shortcut_appid_before": 424242,
            "shortcut_appid_after": 424242,
            "unrelated_entries_unchanged": True,
            "cleanup_verified": True,
        })

        r_p03a05 = assert_p03a05_emulation_update({
            "plugin": EMULATION_PLUGIN,
            "app": "agy-test-emu-alpha",
            "from_version": "1.0.0",
            "to_version": "1.1.0",
            "old_sha256": "4" * 64,
            "expected_new_sha256": "5" * 64,
            "actual_new_sha256": "5" * 64,
            "failed_attempt": {
                "outcome": "cancelled",
                "version_after_failure": "1.0.0",
                "sha_after_failure": "4" * 64,
            },
            "queue_apps": ["agy-test-emu-alpha"],
            "pending_tasks_after": 0,
            "update_succeeded": True,
            "version_after_update": "1.1.0",
            "desktop_exec_matches": True,
            "unrelated_entries_unchanged": True,
            "cleanup_verified": True,
        })

        r_p03b04 = assert_p03b04_emulation_reload({
            "plugin": EMULATION_PLUGIN,
            "pending_reloads_before": ["agy-test-emu-alpha"],
            "pending_reloads_after": [],
            "clear_reload_called_before_settle": False,
            "reload_triggered": True,
            "reload_settled": True,
            "clear_reload_executed": True,
            "unrelated_shortcuts_unchanged": True,
            "live_loader_restarted": False,
        })

        return {
            "schema": SCHEMA_VERSION,
            "source": SOURCE,
            "device_qa": "not_run",
            "status": "pass",
            "rows": [
                "P04a.02", "P04a.03",
                "P04b.01", "P04b.02", "P04b.03", "P04b.04", "P04b.05", "P04b.06",
                "P03a.04", "P03a.05", "P03b.04",
            ],
            "p04a02": r_p04a02,
            "p04a03": r_p04a03,
            "p04b": r_p04b,
            "p03a04": r_p03a04,
            "p03a05": r_p03a05,
            "p03b04": r_p03b04,
        }
    finally:
        if own_tmp is not None:
            own_tmp.cleanup()


def main(argv=None):
    cli = argparse.ArgumentParser(description=__doc__)
    sub = cli.add_subparsers(dest="command", required=True)

    sub.add_parser("rehearse", help="run offline rehearsal for P04a.02/.03, P04b.01-.06, P03a.04/.05, P03b.04")

    st = sub.add_parser("stage-apk", help="stage an offline structurally valid agy-test-*.apk for native APK picker QA")
    st.add_argument("--dir", required=True, help="safe absolute staging directory")
    st.add_argument("--filename", default=DEFAULT_APK_FILENAME)
    st.add_argument("--package", default=DEFAULT_APK_PACKAGE)
    st.add_argument("--label", default=DEFAULT_APK_LABEL)
    st.add_argument("--version-code", type=int, default=apk_builder.DEFAULT_VERSION_CODE)
    st.add_argument("--version-name", default=apk_builder.DEFAULT_VERSION_NAME)

    cl = sub.add_parser("cleanup-apk", help="remove a staged agy-test-*.apk and verify 100% absence")
    cl.add_argument("file", help="absolute path to agy-test-*.apk")
    cl.add_argument("--expected-sha256", default=None)

    ve = sub.add_parser("verify-evidence", help="verify a captured JSON evidence payload fail-closed")
    ve.add_argument("--row", required=True, choices=("P04a.02", "P04a.03", "P04b", "P03a.04", "P03a.05", "P03b.04"))
    ve.add_argument("--file", required=True, help="path to JSON evidence file")
    ve.add_argument("--mode", default="sandbox_offline", choices=sorted(EVIDENCE_MODES))
    ve.add_argument("--strict-consent", action="store_true")

    args = cli.parse_args(argv)
    try:
        if args.command == "rehearse":
            out = rehearse_offline()
        elif args.command == "stage-apk":
            stage = P04a03ApkStage(
                args.dir,
                filename=args.filename,
                package=args.package,
                label=args.label,
                version_code=args.version_code,
                version_name=args.version_name,
            )
            out = stage.stage()
        elif args.command == "cleanup-apk":
            p = Path(args.file)
            validate_sandbox_apk_filename(p.name, "p04a03.invalid_filename")
            check_safe_staging_dir(p.parent)
            out = apk_builder.cleanup_sandbox_apk(p, expected_sha256=args.expected_sha256)
        elif args.command == "verify-evidence":
            data = json.loads(Path(args.file).read_text(encoding="utf-8"))
            if args.row == "P04a.02":
                out = verify_p04a02_osk_enter_search(data, evidence_mode=args.mode)
            elif args.row == "P04a.03":
                out = verify_p04a03_apk_import(
                    data.get("stage_receipt"),
                    data.get("import_observation"),
                    data.get("cleanup_receipt"),
                    evidence_mode=args.mode,
                )
            elif args.row == "P04b":
                out = verify_p04b_lifecycle(
                    data, strict_consent=args.strict_consent, evidence_mode=args.mode
                )
            elif args.row == "P03a.04":
                out = assert_p03a04_emulation_replace(data, evidence_mode=args.mode)
            elif args.row == "P03a.05":
                out = assert_p03a05_emulation_update(data, evidence_mode=args.mode)
            elif args.row == "P03b.04":
                out = assert_p03b04_emulation_reload(data, evidence_mode=args.mode)
            else:
                raise RealUiAssertionError("cli.unknown_row")
        else:
            raise RealUiAssertionError("cli.unknown_command")
        print(json.dumps(out, sort_keys=True))
        return 0
    except (RealUiAssertionError, apk_builder.ApkFixtureError, OSError, ValueError) as exc:
        print(json.dumps({"ok": False, "error": str(exc)}, sort_keys=True))
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
