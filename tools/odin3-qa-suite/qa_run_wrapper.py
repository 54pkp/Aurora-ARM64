"""Evergreen S0-QA workflow wrapper, ANSI sanitizer, manifest/redline auditor, and byte-backup gate.

Zero-obsolescence design:
  - Never hardcodes stale historical helper/binary SHA pins; measures live artifact SHA-256 dynamically
    (optional explicit expected_sha256 pin still supported when caller opts in).
  - Strips terminal ANSI escape codes (CSI/OSC/charset/2-byte ESC) before parsing logs, journals,
    manifests, or Sway PID output.
  - Auto-verifies all five S0-QA redline pillars: 704 VDF, 4085 userdata, 421 saves, Sway session
    continuity (dynamic baseline PID/starttime/boot_id), and zero new DPU/LUT/enc35 kernel errors.
  - Immutable O_CREAT|O_EXCL durable byte backup (refuses /tmp and volatile roots) with read-back
    SHA-256 verification and try/finally guarded byte restoration.
  - Monotonic rolling `latest_verified_wave` promotion (Charter Rule 19): never hardcodes ancient
    `aurora.wave42g` rollback; keeps candidate wave `N` parked running when boot + all redlines pass
    (while restoring `app.ron`/VDF/userdata bytes) and rolls back to `previous_verified_wave` (`N-1`)
    ONLY when candidate wave `N` crashes or fails a redline.
  - Sway `GET_TREE` anti-split-screen invariant gate (`assert_stacking_no_split_screen`): enforces
    `workspace 1` `layout == "stacked"` and visible game/launcher `rect.width == 1920`.
  - Idempotent transient systemd user unit recreation via `systemd-run --user` (handles `--collect`
    unload after `systemctl --user stop`, preventing `restart_rc=5`) and post-stop byte-for-byte
    `app.ron` restoration with post-restart SHA-256 verification.
  - Safe rolling backup cleanup for `~/.local/share/aurora-qa-backups/`: retains only the newest 2
    `agy*` backup directories after each QA run while strictly preserving `s0`/`baseline`/`orig`/`qa-dsh45`,
    non-`agy*` directories, and refusing symlinks escaping the backup root.
  - Pure Python 3.9+ standard library only; no SSH, shell execution, input dispatch, or silent writes.
"""

import argparse
import ast
from contextlib import ExitStack
from copy import deepcopy
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import secrets
import stat
import subprocess
import sys
import time

try:
    import redline_audit as _redline_audit
except ImportError:
    _redline_audit = None

try:
    from safe_fs_guard import (
        FORBIDDEN_DELETE_PREFIXES,
        FORBIDDEN_PREFIXES,
        PROTECTED_TMP_INFRA_PATHS,
        SafetyViolationError,
        assert_no_directory_extra_cleanup,
        assert_safe_delete_path,
        is_forbidden_delete_path,
        safe_rmtree,
        safe_unlink,
    )
except ImportError:
    from .safe_fs_guard import (  # type: ignore
        FORBIDDEN_DELETE_PREFIXES,
        FORBIDDEN_PREFIXES,
        PROTECTED_TMP_INFRA_PATHS,
        SafetyViolationError,
        assert_no_directory_extra_cleanup,
        assert_safe_delete_path,
        is_forbidden_delete_path,
        safe_rmtree,
        safe_unlink,
    )

SCHEMA_VERSION = 3
MAX_JSON = 128 * 1024
MAX_HELPER_BYTES = 512 * 1024
MAX_INVENTORY_JSON = 8 * 1024 * 1024
BACKUP_MAX_FILE = 128 * 1024 * 1024
BACKUP_MAX_TOTAL = 2 * 1024 * 1024 * 1024
MAX_APP_RON_BYTES = 16 * 1024 * 1024
MAX_SUMMARY_LINES = 15
DEFAULT_AURORA_UNIT = "agy-qa-aurora.service"
DEFAULT_QA_BACKUP_ROOT_REL = (".local", "share", "aurora-qa-backups")
DEFAULT_ROLLING_BACKUP_KEEP = 2
PROTECTED_BACKUP_TOKENS = ("s0", "baseline", "orig", "qa-dsh45")

# Canonical Odin 3 S0-QA inventory baselines (configurable per plan/manifest, never blocking refreshes).
CANONICAL_VDF_COUNT = 704
CANONICAL_USERDATA_COUNT = 4085
CANONICAL_SAVES_COUNT = 421
CANONICAL_BOOT_COUNT = 10
DEFAULT_DSI_REFRESH_MHZ = 120000
DEFAULT_SCREEN_WIDTH = 1920
DEFAULT_SCREEN_HEIGHT = 1080
DEFAULT_LATEST_VERIFIED_WAVE = "wave110"
WAVE_NAME_RE = re.compile(r"^wave([0-9]+)([a-z]?)$", re.ASCII)

# Historical reference only; NEVER enforced as a blocking pin.
LEGACY_DECKY_COMMON_REFERENCE = "0f3c513b87d0ce5c3cf75b7b1203209532a59ab3b1de792d73a490c539ef8d9c"

HOME = {"screen": "Tab", "tab": "Home", "modal": None, "decky_plugin": None, "running_game": None}
DPU_FIELDS = ("dpu_plane_atomic_update", "lut_skip", "lut_timeout", "enc35")
ALLOWED_INVENTORY_KINDS = frozenset(("vdf", "userdata", "saves"))

ANSI_ESCAPE_RE = re.compile(
    r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)"  # OSC sequences terminated by BEL or ST
    r"|\x1b\[[0-?]*[ -/]*[@-~]"           # CSI sequences (SGR colors, cursor, erase, private modes)
    r"|\x1b[PX^_][^\x1b]*\x1b\\"          # DCS/SOS/PM/APC strings terminated by ST
    r"|\x1b[ -/]+[0-~]"                   # nF sequences (e.g. G0..G3 charset designation \x1b(B)
    r"|\x1b[0-~]"                         # 2-byte Fp/Fe/Fs ESC sequences (e.g. \x1b=, \x1b>, \x1bc)
)
MANIFEST_LINE_RE = re.compile(r"^([0-9a-fA-F]{64}) [ *](.+)$")
UUID_RE = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
SHA256_RE = re.compile(r"[0-9a-f]{64}")
IDENT_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,79}")
CURSOR_RE = re.compile(r"[!-~]{1,640}")
MODE_RE = re.compile(r"0o[0-7]{3}")
SYSTEMD_UNIT_RE = re.compile(r"[A-Za-z0-9:_@][A-Za-z0-9:_@.-]{0,199}")
SYSTEMD_ENV_NAME_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
SYSTEMD_PROP_NAME_RE = re.compile(r"[A-Za-z][A-Za-z0-9]*")
SYSTEMD_NON_SERVICE_SUFFIXES = (
    ".socket", ".device", ".mount", ".automount", ".swap", ".target",
    ".path", ".timer", ".slice", ".scope",
)
SYSTEMD_SHOW_PROPERTIES = (
    "Id",
    "LoadState",
    "ActiveState",
    "SubState",
    "MainPID",
    "Transient",
    "CollectMode",
    "WorkingDirectory",
    "Environment",
    "EnvironmentFiles",
    "ExecStartEx",
    "ExecStart",
    "Description",
    "TimeoutStopUSec",
)
BENIGN_DISPLAY_RE = re.compile(
    r"\b(?:0|no|zero)\s+(?:errors?|faults?|failures?|timeouts?)\b"
    r"|\b(?:errors?|faults?|failures?|timeouts?)\s*[:=]\s*0\b",
    re.I,
)
DPU_TOKEN_PATTERNS = {
    "dpu_plane_atomic_update": re.compile(r"\bdpu_plane_atomic_update\b", re.I),
    "lut_skip": re.compile(r"\b(?:lut_skip|lut load skipped)\b", re.I),
    "lut_timeout": re.compile(r"\b(?:lut_timeout|pipe lut load timed out)\b", re.I),
    "enc35": re.compile(
        r"\benc35\b(?=.*\b(?:errors?|fault|failed|timeout|timed out|underrun)\b)"
        r"|(?:\b(?:errors?|fault|failed|timeout|timed out|underrun)\b).*\benc35\b",
        re.I,
    ),
}

STEPS = (
    "Authorize one isolated QA session and durable backup/restore scope; never reuse volatile /tmp roots.",
    "Dynamically measure current helper, rolling previous_verified_wave (latest_verified_wave), candidate waveN, and runner SHA/size/mode (no stale SHA or hardcoded wave42g pins).",
    "Capture fresh baseline identity (boot_id, live Sway PID/starttime, session), Tab/Home state, and journal cursor.",
    "Seal immutable O_CREAT|O_EXCL original-byte backups in a private durable root and verify SHA-256 readback.",
    "Verify pre-switch manifests (704 VDF, 4085 userdata, 421 saves), candidate disk pin, and prompt-clear Home guard.",
    "Perform the approved candidate switch and confirm active candidate/runner plus named non-Unknown screen.",
    "Run only approved isolated case IDs with ANSI-stripped log parsing and Sway GET_TREE stacking check; stop immediately on unexpected modal or drift.",
    "In finally, audit all S0-QA redlines (704 VDF, 4085 userdata, 421 saves, 10 boot, Sway continuity, 0 new DPU/LUT/enc35, DSI-1 120000 mHz, FS_GUARD=0) and check restore-guard.",
    "Stop Aurora first and restore app.ron/VDF/userdata exact bytes post-stop; keep candidate waveN parked running when boot + all redlines pass (monotonic latest_verified_wave), or roll back to previous_verified_wave (N-1) ONLY on crash/redline failure via idempotent systemd-run --user.",
    "Verify post-restart app.ron SHA-256 + Tab/Home and emit <=15-line ANSI-free summary.",
    "Prune older agy* backup dirs under ~/.local/share/aurora-qa-backups/ (keep newest 2; never touch s0/baseline/orig/qa-dsh45 or escaping symlinks).",
)

FAULTS = (
    "none", "candidate_pin", "switch_error", "case_error", "case_exception",
    "identity", "prompt", "restore_pin", "restore_state", "redline", "journal",
)

LINUX_BACKUP_FILESYSTEMS = frozenset((b"ext2", b"ext3", b"ext4", b"f2fs", b"btrfs", b"xfs"))
LINUX_VOLATILE_ROOTS = tuple(map(PurePosixPath, ("/tmp", "/var/tmp", "/run", "/dev/shm", "/var/cache")))


class Blocked(ValueError):
    """A missing, ambiguous, unsafe, or mismatched S0-QA observation."""

    def __init__(self, code, *, details=None):
        super().__init__(code)
        self.code = code
        self.details = details


def require(condition, code):
    if not condition:
        raise Blocked(code)


def record(value, keys, code):
    require(type(value) is dict and set(value) == set(keys), code)
    return value


def sha(value):
    return isinstance(value, str) and SHA256_RE.fullmatch(value) is not None and any(c != "0" for c in value)


def identifier(value):
    return isinstance(value, str) and IDENT_RE.fullmatch(value) is not None


def positive(value):
    return type(value) is int and 0 < value <= 2**63 - 1


def nonneg(value):
    return type(value) is int and 0 <= value <= 2**63 - 1


def cursor(value):
    return isinstance(value, str) and CURSOR_RE.fullmatch(value) is not None


def digest(value):
    data = json.dumps(value, ensure_ascii=True, sort_keys=True, separators=(",", ":"), allow_nan=False)
    return hashlib.sha256(data.encode("ascii")).hexdigest()


def strip_ansi(text):
    """Remove ANSI CSI, OSC, charset, and 2-byte ESC sequences without touching real UTF-8 text."""
    require(isinstance(text, str), "ansi.not_string")
    return ANSI_ESCAPE_RE.sub("", text)


def sanitize_log_lines(text):
    """Strip ANSI escape sequences and normalize CRLF/CR endings into clean log lines."""
    clean = strip_ansi(text).replace("\r\n", "\n").replace("\r", "\n")
    return clean.split("\n")


def check_pin(pin, code):
    record(pin, ("sha256", "size", "mode"), code)
    mode = pin["mode"]
    require(
        sha(pin["sha256"]) and positive(pin["size"]) and isinstance(mode, str)
        and MODE_RE.fullmatch(mode) is not None
        and bool(int(mode, 8) & 0o100) and not (int(mode, 8) & 0o022),
        code,
    )


def check_identity(value):
    record(value, ("boot_id", "sway_pid", "sway_starttime", "session"), "identity.shape")
    boot = value["boot_id"]
    require(
        isinstance(boot, str) and UUID_RE.fullmatch(boot) is not None
        and positive(value["sway_pid"]) and positive(value["sway_starttime"])
        and identifier(value["session"]),
        "identity.fields",
    )


def backup_spec(plan):
    spec = record(plan["backup"], ("inventory_sha256", "userdata_count", "saves_count"), "backup.plan")
    require(
        sha(spec["inventory_sha256"]) and positive(spec["userdata_count"]) and positive(spec["saves_count"]),
        "backup.plan",
    )
    return spec


def check_plan(p):
    require(type(p) is dict, "plan.shape")
    required_keys = {"schema", "run", "identity", "vdf_count", "baseline", "candidate", "cases", "backup"}
    optional_keys = {"helper_sha256", "promote_on_pass", "sw08_expectations"}
    require(required_keys <= set(p) <= (required_keys | optional_keys), "plan.shape")
    require(type(p["schema"]) is int and p["schema"] == SCHEMA_VERSION and identifier(p["run"]), "plan.version_or_run")
    if "helper_sha256" in p and p["helper_sha256"] is not None:
        require(sha(p["helper_sha256"]), "plan.helper_sha256")
    if "promote_on_pass" in p:
        require(type(p["promote_on_pass"]) is bool, "plan.promote_on_pass")
    backup_spec(p)
    check_identity(p["identity"])
    require(positive(p["vdf_count"]), "plan.vdf_count")
    for phase in ("baseline", "candidate"):
        a = record(p[phase], ("wave", "exe", "runner"), "plan." + phase)
        require(identifier(a["wave"]), "plan.wave")
        for key in ("exe", "runner"):
            check_pin(a[key], "plan." + phase + "." + key)
    previous,pk=verified_wave_name(p["baseline"]["wave"])
    candidate,ck=verified_wave_name(p["candidate"]["wave"])
    require(previous==p["baseline"]["wave"] and candidate==p["candidate"]["wave"] and ck>pk,"plan.waves")
    require(p["baseline"]["exe"]["sha256"] != p["candidate"]["exe"]["sha256"], "plan.distinct_exe")
    c = p["cases"]
    require(type(c) is list and 1 <= len(c) <= 8 and all(map(identifier, c)) and len(set(c)) == len(c), "plan.cases")
    if any(sw08_case(case) for case in c) or "sw08_expectations" in p:
        gate=sw08_module()
        try:
            gate.check_expectations(c,p.get("sw08_expectations"))
        except gate.GateError as exc:
            raise Blocked(exc.code) from None
        except (TypeError,ValueError,KeyError,OverflowError,RecursionError):
            raise Blocked("sw08.invalid_plan") from None


def match_identity(p, observed, code):
    check_identity(observed)
    require(observed == p["identity"], code + ".identity_changed")


def check_point(p, value, phase, code, home=False):
    record(value, ("identity", "active", "state", "prompt_clear"), code + ".shape")
    match_identity(p, value["identity"], code)
    require(value["prompt_clear"] is True, code + ".authorization_pause")
    active = record(value["active"], ("wave", "exe", "runner"), code + ".active_shape")
    for key in ("exe", "runner"):
        check_pin(active[key], code + "." + key)
    require(active == p[phase], code + ".active_pin")
    state = record(value["state"], HOME, code + ".state_shape")
    require(state["modal"] is None, code + ".modal")
    screen = state["screen"]
    require(
        type(screen) is str and 0 < len(screen) <= 128 and screen.isprintable()
        and screen == screen.strip() and screen == strip_ansi(screen)
        and screen.casefold() != "unknown",
        code + ".screen_unverified",
    )
    if home:
        require(state == HOME, code + ".tab_home")


def check_guard(p, g):
    record(g, ("identity", "baseline_on_disk", "prompt_clear"), "restore.guard_shape")
    match_identity(p, g["identity"], "restore.guard")
    require(g["prompt_clear"] is True, "restore.operator_needed")
    disk = record(g["baseline_on_disk"], ("wave", "exe", "runner"), "restore.disk_shape")
    for key in ("exe", "runner"):
        check_pin(disk[key], "restore." + key)
    require(disk == p["baseline"], "restore.baseline_pin_changed")


def check_restoration(value):
    require(type(value) is dict, "restore.unacknowledged")
    required_keys = {"complete", "in_flight"}
    optional_keys = {
        "restart_rc", "app_ron_sha_match", "unit_recreated", "unit_method",
        "rollback_triggered", "parked_wave",
    }
    require(required_keys <= set(value) <= (required_keys | optional_keys), "restore.unacknowledged")
    require(value["complete"] is True and value["in_flight"] is False, "restore.in_flight")
    if "restart_rc" in value:
        require(type(value["restart_rc"]) is int and value["restart_rc"] == 0, "restore.restart_failed")
    if "app_ron_sha_match" in value:
        require(value["app_ron_sha_match"] is True, "restore.app_ron_sha_mismatch")
    if "unit_recreated" in value:
        require(type(value["unit_recreated"]) is bool, "restore.unacknowledged")
    if "unit_method" in value:
        require(
            value["unit_method"] in ("systemctl-start", "systemctl-restart", "systemd-run", "already-active"),
            "restore.unacknowledged",
        )
    if "rollback_triggered" in value:
        require(type(value["rollback_triggered"]) is bool, "restore.unacknowledged")
    if "parked_wave" in value:
        require(identifier(value["parked_wave"]), "restore.unacknowledged")


def check_redline(p, value, code):
    record(
        value,
        (
            "identity", "vdf_count", "vdf_digest", "vdf_errors",
            "userdata_count", "userdata_digest", "userdata_errors",
            "saves_count", "saves_digest", "saves_errors",
            "protected_digest", "cursor",
        ),
        code + ".shape",
    )
    match_identity(p, value["identity"], code)
    spec = backup_spec(p)
    require(type(value["vdf_count"]) is int and value["vdf_count"] == p["vdf_count"], code + ".vdf_count")
    require(type(value["userdata_count"]) is int and value["userdata_count"] == spec["userdata_count"],
            code + ".userdata_count")
    require(type(value["saves_count"]) is int and value["saves_count"] == spec["saves_count"],
            code + ".saves_count")
    require(
        type(value["vdf_errors"]) is int and value["vdf_errors"] == 0
        and type(value["userdata_errors"]) is int and value["userdata_errors"] == 0
        and type(value["saves_errors"]) is int and value["saves_errors"] == 0
        and sha(value["vdf_digest"]) and sha(value["userdata_digest"])
        and sha(value["saves_digest"]) and sha(value["protected_digest"]),
        code + ".inventory",
    )
    require(cursor(value["cursor"]), code + ".journal_cursor")


def check_candidate_disk(p, disk):
    record(disk, ("wave", "exe", "runner"), "candidate.disk_shape")
    for key in ("exe", "runner"):
        check_pin(disk[key], "candidate." + key)
    require(disk == p["candidate"], "candidate.disk_pin")


def sw08_case(case):
    # Exact family boundary; no unrelated ticket inherits this new evidence gate.
    return isinstance(case,str) and re.match(r"^(?:G11|P05b)(?:$|[._-])",case,re.I) is not None


def sw08_module():
    # Lazy import preserves unrelated legacy standalone wrapper deployments.
    try:
        import sway_overlay_gate as gate
    except ImportError:
        try:
            from . import sway_overlay_gate as gate
        except ImportError:
            raise Blocked("sw08.module_required") from None
    return gate


def check_case(case, expected, plan=None):
    keys=("id","exit","evidence_sha256","sw08") if sw08_case(expected) else ("id","exit","evidence_sha256")
    record(case,keys,"case.shape")
    require(case["id"]==expected and type(case["exit"]) is int and case["exit"]==0
            and sha(case["evidence_sha256"]),"case.failed_or_unverified")
    if sw08_case(expected):
        require(plan is not None and expected in plan.get("sw08_expectations",{}),
                "sw08.plan_expectations")
        gate=sw08_module()
        try:
            gate.verify_case(plan,expected,case["sw08"])
        except gate.GateError as exc:
            raise Blocked(exc.code) from None
        except (TypeError,ValueError,KeyError,OverflowError,RecursionError):
            raise Blocked("sw08.invalid_receipt") from None


def check_final_redline(p, r):
    a, b = r["redline_before"], r["redline_after"]
    check_redline(p, a, "before.redline")
    check_redline(p, b, "after.redline")
    require(
        a["vdf_digest"] == b["vdf_digest"]
        and a["userdata_digest"] == b["userdata_digest"]
        and a["saves_digest"] == b["saves_digest"]
        and a["protected_digest"] == b["protected_digest"],
        "redline.changed",
    )
    j = record(r["dpu"], ("from", "to", "continuous", "suppressed", "counts"), "dpu.shape")
    require(
        j["from"] == a["cursor"] and j["to"] == b["cursor"] and j["from"] != j["to"]
        and j["continuous"] is True and j["suppressed"] is False,
        "dpu.window_unproved",
    )
    counts = record(j["counts"], DPU_FIELDS, "dpu.counts_missing")
    require(all(type(v) is int and v == 0 for v in counts.values()), "dpu.nonzero")


def validate(p, r, *, backup=None):
    """Return offline consistency lines (<=15 lines). Never infer live provenance or PASS."""
    check_plan(p)
    record(
        r,
        (
            "schema", "plan_sha256", "helper_sha256", "before", "candidate_on_disk", "redline_before",
            "switched", "cases", "restore_guard", "restored", "restoration", "redline_after",
            "dpu", "backup_sha256",
        ),
        "receipt.shape",
    )
    require(type(r["schema"]) is int and r["schema"] == SCHEMA_VERSION and r["plan_sha256"] == digest(p),
            "receipt.plan_binding")
    require(sha(r["helper_sha256"]), "receipt.helper_sha256")
    if p.get("helper_sha256") is not None:
        require(r["helper_sha256"] == p["helper_sha256"], "helper.sha256_mismatch")
    check_point(p, r["before"], "baseline", "before", home=True)
    check_redline(p, r["redline_before"], "before.redline")
    check_candidate_disk(p, r["candidate_on_disk"])
    check_point(p, r["switched"], "candidate", "switched")
    require(type(r["cases"]) is list and len(r["cases"]) == len(p["cases"]), "case.missing_or_extra")
    for c, expected in zip(r["cases"], p["cases"]):
        check_case(c, expected, p)
    check_guard(p, r["restore_guard"])
    check_restoration(r["restoration"])
    expected_park_phase = "candidate" if p.get("promote_on_pass", True) else "baseline"
    check_point(p, r["restored"], expected_park_phase, "restored", home=True)
    check_final_redline(p, r)
    check_backup(p, backup, synthetic=True)
    require(r["backup_sha256"] == backup_call(backup.verify), "backup.receipt_binding")
    spec = backup_spec(p)
    level = "SYNTHETIC_CONSISTENT" if type(backup) is _SyntheticBackup else "OFFLINE_CONSISTENT"
    return (
        level,
        f"run={p['run']} baseline={p['baseline']['wave']} candidate={p['candidate']['wave']} parked={p[expected_park_phase]['wave']} helper_sha256={r['helper_sha256'][:16]}",
        f"inventory=VDF:{p['vdf_count']} userdata:{spec['userdata_count']} saves:{spec['saves_count']} (0 errors)",
        f"sway_pid={p['identity']['sway_pid']} boot={p['identity']['boot_id'][:8]} dpu_deltas=0/0/0/0",
        "Backup/original bytes matched and guarded Tab/Home post-run state verified",
        "Device acceptance: NOT VERIFIED",
    )


def example(baseline_wave=DEFAULT_LATEST_VERIFIED_WAVE, candidate_wave="wave111", *, promote_on_pass=True):
    baseline_wave,pk=verified_wave_name(baseline_wave)
    candidate_wave,ck=verified_wave_name(candidate_wave)
    require(ck>pk,"plan.waves")
    require(type(promote_on_pass) is bool, "plan.promote_on_pass")

    def pin(ch):
        return dict(sha256=ch * 64, size=12345, mode="0o755")

    ident = dict(
        boot_id="c2c2c2c2-a1a1-4321-a123-123456789aba",
        sway_pid=61791,
        sway_starttime=12345,
        session="synthetic",
    )
    p = dict(
        schema=SCHEMA_VERSION,
        run="memory-only",
        identity=ident,
        vdf_count=CANONICAL_VDF_COUNT,
        backup=dict(
            inventory_sha256="5" * 64,
            userdata_count=CANONICAL_USERDATA_COUNT,
            saves_count=CANONICAL_SAVES_COUNT,
        ),
        baseline=dict(wave=baseline_wave, exe=pin("a"), runner=pin("b")),
        candidate=dict(wave=candidate_wave, exe=pin("c"), runner=pin("d")),
        cases=["isolated-unit"],
        promote_on_pass=promote_on_pass,
    )

    def point(which):
        return dict(identity=ident, active=p[which], state=HOME, prompt_clear=True)

    def redline(mark):
        return dict(
            identity=ident,
            vdf_count=CANONICAL_VDF_COUNT,
            vdf_digest="e" * 64,
            vdf_errors=0,
            userdata_count=CANONICAL_USERDATA_COUNT,
            userdata_digest="9" * 64,
            userdata_errors=0,
            saves_count=CANONICAL_SAVES_COUNT,
            saves_digest="8" * 64,
            saves_errors=0,
            protected_digest="f" * 64,
            cursor=mark,
        )

    final_phase = "candidate" if promote_on_pass else "baseline"
    r = dict(
        schema=SCHEMA_VERSION,
        plan_sha256=digest(p),
        helper_sha256="7" * 64,
        backup_sha256=_SyntheticBackup(p).token,
        before=point("baseline"),
        candidate_on_disk=p["candidate"],
        redline_before=redline("synthetic-before"),
        switched=point("candidate"),
        cases=[dict(id="isolated-unit", exit=0, evidence_sha256="1" * 64)],
        restore_guard=dict(identity=ident, baseline_on_disk=p["baseline"], prompt_clear=True),
        restored=point(final_phase),
        restoration=dict(
            complete=True,
            in_flight=False,
            rollback_triggered=not promote_on_pass,
            parked_wave=p[final_phase]["wave"],
        ),
        redline_after=redline("synthetic-after"),
        dpu={
            "from": "synthetic-before",
            "to": "synthetic-after",
            "continuous": True,
            "suppressed": False,
            "counts": dict.fromkeys(DPU_FIELDS, 0),
        },
    )
    return json.loads(json.dumps({"plan": p, "receipt": r}))


def workflow_plan(p):
    """Emit a data-only evergreen workflow map with dynamic helper and rolling wave resolution."""
    check_plan(p)
    spec = backup_spec(p)
    prev_wave = p["baseline"]["wave"]
    cand_wave = p["candidate"]["wave"]
    promote = p.get("promote_on_pass", True)
    return {
        "kind": "OPERATOR_REVIEW_ONLY",
        "schema": SCHEMA_VERSION,
        "plan_sha256": digest(p),
        "helper_pin_mode": "explicit" if p.get("helper_sha256") else "dynamic",
        "previous_verified_wave": prev_wave,
        "candidate_wave": cand_wave,
        "promote_on_pass": promote,
        **({"sw08_expectations":p["sw08_expectations"]} if "sw08_expectations" in p else {}),
        "expected_counts": {
            "vdf": p["vdf_count"],
            "userdata": spec["userdata_count"],
            "saves": spec["saves_count"],
        },
        "steps": [
            ["measure_helper", "qa_run_wrapper.py check-helper <decky_common.py> (dynamic SHA, never stale-pinned)"],
            ["observe", f"read_snapshot + fresh observer: {prev_wave} (latest_verified_wave), Tab/Home, dynamic Sway PID/starttime"],
            ["redline_before", "verify-manifests (704 VDF/4085 userdata/421 saves) + kernel cursor baseline"],
            ["candidate_disk", f"measure live candidate {cand_wave} executable and runner SHA/size/mode on disk"],
            ["backup_before", "backup-create in private durable root; backup-check --phase before"],
            ["switch", f"approved switch to candidate {cand_wave} after fresh UI guard and byte readback"],
            ["observe", f"verify active {cand_wave}/runner, named non-Unknown screen, and Sway GET_TREE stacking layout"],
            ["case", "approved isolated case IDs with ANSI-stripped log capture; for G11/P05b follow the exact sw08_expectations list, begin_overlay before each input and capture_overlay after mapped state; missing/raw drift blocks the case"],
            ["redline_after", "audit-redlines (704 VDF/4085 userdata/421 saves/10 boot/Sway/DPU/DSI-120Hz/FS_GUARD=0)"],
            [
                "finally",
                (
                    f"check restore-guard + backup-check --phase restore-guard; stop Aurora -> restore app.ron/VDF/userdata exact bytes -> "
                    f"keep {cand_wave} parked running via systemd-run when boot + all redlines pass, "
                    f"or roll back to {prev_wave} ONLY on crash/redline failure -> verify app.ron SHA-256 & Tab/Home"
                ),
            ],
            ["cleanup_backups", "qa_run_wrapper.py cleanup-backups --keep 2 (prune old agy* dirs; preserve s0/baseline/orig/qa-dsh45)"],
            [
                "validate",
                "qa_run_wrapper.py validate --plan <plan.json> --receipt <receipt.json> "
                "--inventory <inventory.json> --source-root <source> --backup-root <backup>",
            ],
        ],
        "cases": list(p["cases"]),
        "device_execution": False,
    }


# ---------- Rolling Verified Wave Policy (Charter Rule 19) & Sway GET_TREE Guard ----------

def normalize_wave_name(wave):
    """Normalize and validate a rolling wave identifier (stripping optional leading 'aurora.')."""
    require(isinstance(wave, str), "wave.invalid_name")
    clean = strip_ansi(wave).strip()
    if clean.startswith("aurora."):
        clean = clean[len("aurora."):]
    require(bool(clean) and identifier(clean), "wave.invalid_name")
    return clean


def parse_wave_sort_key(wave):
    """Return monotonic sort key `(num, suffix)` for `wave<N>[a-z]` names, or None."""
    if not isinstance(wave, str):
        return None
    clean = strip_ansi(wave).strip()
    if clean.startswith("aurora."):
        clean = clean[len("aurora."):]
    m = WAVE_NAME_RE.fullmatch(clean)
    if m is None:
        return None
    return (int(m.group(1)), m.group(2))


def verified_wave_name(value):
    wave=normalize_wave_name(value)
    key=parse_wave_sort_key(wave)
    require(key is not None and key[0]>=110,"wave.unverified_or_legacy_wave")
    return wave,key


def detect_latest_verified_wave(
    *,
    baseline_wave=None,
    running_exe=None,
    staged_dir=None,
    verified_waves=None,
):
    """Resolve from independently verified receipt names, not a file listing.

    An explicit/current process name is a consistency hint, not a verification.
    A later running candidate can be parked unverified; it must never advance
    latest_verified_wave. The caller (or pinned CLI receipt) verifies the records.
    """
    require(staged_dir is None,"wave.staged_dir_not_verification")
    explicit=None
    if baseline_wave is not None:
        require(isinstance(baseline_wave,str),"wave.invalid_name")
        raw=strip_ansi(baseline_wave).strip()
        if raw and raw.lower()!="auto":
            explicit,_=verified_wave_name(raw)
    running=None
    if running_exe is not None:
        require(isinstance(running_exe,(str,os.PathLike)),"wave.invalid_running_exe")
        name=str(running_exe).replace("\\","/").rsplit("/",1)[-1]
        require(name.startswith("aurora."),"wave.unrecognized_running_exe")
        running,running_key=verified_wave_name(name)
    require(isinstance(verified_waves,(list,tuple)) and 0<len(verified_waves)<=256,
            "wave.verified_receipt_required")
    items=[verified_wave_name(x) for x in verified_waves]
    require(len({w for w,_ in items})==len(items),"wave.duplicate_verified_wave")
    wave,key=max(items,key=lambda x:x[1])
    require(explicit is None or explicit==wave,"wave.explicit_not_latest_verified")
    require(running is None or running_key>=key,"wave.running_wave_behind_verified")
    return {"wave":wave,"source":"verified_waves"}


def verified_wave_names_from_receipt(receipt):
    """Validate B3's pinned rolling-wave-v1 record; never infer from staging."""
    record(receipt,("schema","verified_waves","verified_waves_sha256","previous_verified_wave",
         "candidate_wave","candidate_sha256","candidate_evidence_sha256","candidate_checks",
         "wave_decision"),"wave.receipt_shape")
    require(receipt["schema"]=="odin3-rolling-wave-v1","wave.receipt_schema")
    rows=receipt["verified_waves"]
    require(type(rows) is list and 0<len(rows)<=256 and digest(rows)==receipt["verified_waves_sha256"],
            "wave.receipt_inventory_hash")
    names=[]
    for row in rows:
        record(row,("wave","binary_sha256","evidence_sha256","boot_ok","redlines_ok"),"wave.verified_record")
        require(sha(row["binary_sha256"]) and sha(row["evidence_sha256"]) and row["boot_ok"] is True
             and row["redlines_ok"] is True,"wave.verified_record")
        names.append(verified_wave_name(row["wave"])[0])
    previous=detect_latest_verified_wave(verified_waves=names)["wave"]
    require(receipt["previous_verified_wave"]==previous and sha(receipt["candidate_sha256"])
         and sha(receipt["candidate_evidence_sha256"]),"wave.receipt_candidate_binding")
    checks=record(receipt["candidate_checks"],("candidate_boot_ok","cases_ok","redlines_ok",
          "app_ron_restored_ok","dsi_120hz_ok","fs_guard_ok","sway_stacking_ok"),"wave.receipt_checks")
    decision=decide_post_qa_wave_action(previous_verified_wave=previous,
        candidate_wave=receipt["candidate_wave"],**checks)
    require(receipt["wave_decision"]==decision,"wave.receipt_decision_mismatch")
    if decision["action"]=="keep_candidate":
        names.append(decision["latest_verified_wave"])
    return names


def decide_post_qa_wave_action(
    *,
    previous_verified_wave,
    candidate_wave,
    candidate_boot_ok,
    cases_ok,
    redlines_ok,
    app_ron_restored_ok=True,
    dsi_120hz_ok=True,
    fs_guard_ok=True,
    sway_stacking_ok=True,
):
    """Only boot/redline failures permit automatic rollback. Case failure
    parks the candidate UNVERIFIED and retains the previous verified wave.
    """
    prev,pkey=verified_wave_name(previous_verified_wave)
    cand,ckey=verified_wave_name(candidate_wave)
    require(ckey>pkey,"wave.candidate_not_monotonic")
    checks=(
        ("candidate_boot_failed",candidate_boot_ok),("cases_failed",cases_ok),
        ("redlines_failed",redlines_ok),("app_ron_restore_failed",app_ron_restored_ok),
        ("dsi_120hz_failed",dsi_120hz_ok),("fs_guard_failed",fs_guard_ok),
        ("sway_stacking_failed",sway_stacking_ok),
    )
    require(all(type(ok) is bool for _,ok in checks),"wave.decision_missing_or_unverified_check")
    reasons=[label for label,ok in checks if not ok]
    hard=any(label!="cases_failed" for label in reasons)
    action="rollback_to_previous" if hard else "keep_candidate_unverified" if reasons else "keep_candidate"
    return {"action":action,"parked_wave":prev if hard else cand,
            "latest_verified_wave":prev if reasons else cand,
            "previous_verified_wave":prev,"rollback_triggered":hard,"reasons":reasons}


def assert_stacking_no_split_screen(
    tree,
    *,
    expected_width=DEFAULT_SCREEN_WIDTH,
    expected_height=None,
    workspace_name="1",
    launcher_app_id="SteamInRust",
    require_visible_game=False,
):
    """Verify Sway `GET_TREE` anti-split-screen invariant (RE-8 Part E):
      1. Workspace `1` MUST have `layout == "stacked"` (zero `splith`/`splitv`).
      2. Zero nested tiling split (`splith`/`splitv`) containers inside workspace `1`.
      3. Every visible tiling game (and launcher) container on workspace `1` MUST have
         `rect.width == 1920` (never half-screen `960x1080` split).
    Raises `Blocked(...)` on any violation; returns verified summary dict on pass.
    """
    require(isinstance(tree, dict), "sway_tree.invalid_shape")
    require(positive(expected_width) and expected_width == DEFAULT_SCREEN_WIDTH,
            "sway_tree.invalid_expected_width")
    require(expected_height is None or (positive(expected_height) and expected_height == 1080),
            "sway_tree.invalid_expected_height")
    require(str(workspace_name) == "1", "sway_tree.invalid_workspace")
    require(tree.get("type") == "root" and isinstance(tree.get("nodes"), list), "sway_tree.invalid_shape")
    owners = []
    for output in tree["nodes"]:
        require(isinstance(output, dict) and isinstance(output.get("nodes", []), list), "sway_tree.invalid_shape")
        if output.get("type") == "output":
            owners.extend((output, child) for child in output.get("nodes", [])
                          if isinstance(child, dict) and child.get("type") == "workspace"
                          and child.get("name") == str(workspace_name))
    if not owners:
        raise Blocked("sway_tree.workspace_1_missing", details={"workspace": str(workspace_name)})

    require(len(owners) == 1, "sway_tree.ambiguous_workspace")
    output, ws = owners[0]
    require(output.get("name") == ws.get("output") == "DSI-1" and output.get("active") is True
            and output.get("current_workspace") == str(workspace_name)
            and ws.get("visible") is not False, "sway_tree.workspace_hidden")
    expected_height = 1080 if expected_height is None else expected_height
    rect = ws.get("rect")
    require(isinstance(rect, dict) and all(type(rect.get(k)) is int and rect[k] == v for k, v in
            (("x", 0), ("y", 0), ("width", expected_width), ("height", expected_height))),
            "sway_tree.workspace_rect")
    ws_layout = ws.get("layout")
    if ws_layout != "stacked":
        raise Blocked(
            "sway_tree.workspace_not_stacking",
            details={
                "workspace": str(workspace_name),
                "layout": ws_layout,
                "expected_layout": "stacked",
            },
        )

    visible_games = []
    visible_launchers = []

    def walk_tiling(node):
        require(isinstance(node, dict) and node.get("type") == "con", "sway_tree.invalid_shape")
        children = node.get("nodes")
        require(isinstance(children, list), "sway_tree.invalid_shape")
        has_children = bool(children)
        if node.get("type") == "con":
            if has_children and node.get("layout") != "stacked":
                raise Blocked(
                    "sway_tree.nested_split_container",
                    details={
                        "workspace": str(workspace_name),
                        "con_id": node.get("id"),
                        "layout": node.get("layout"),
                    },
                )
            is_view = node.get("pid") is not None or isinstance(node.get("shell"), str)
            if is_view and node.get("visible") is True:
                rect = node.get("rect")
                if not isinstance(rect, dict) or not positive(rect.get("width")) or not positive(rect.get("height")):
                    raise Blocked(
                        "sway_tree.missing_rect",
                        details={"con_id": node.get("id"), "pid": node.get("pid"), "rect": rect},
                    )
                width = rect["width"]
                height = rect["height"]
                # Ignore 1x1 hidden/helper placeholders (D04).
                if width <= 1 and height <= 1:
                    return
                if width != expected_width or any(type(rect.get(k)) is not int or rect[k] != 0 for k in ("x", "y")):
                    raise Blocked(
                        "sway_tree.split_screen_detected",
                        details={
                            "workspace": str(workspace_name),
                            "con_id": node.get("id"),
                            "pid": node.get("pid"),
                            "app_id": node.get("app_id"),
                            "class": (node.get("window_properties") or {}).get("class")
                            if isinstance(node.get("window_properties"), dict) else None,
                            "rect": dict(rect),
                            "expected_width": expected_width,
                        },
                    )
                if expected_height is not None and height != expected_height:
                    raise Blocked(
                        "sway_tree.unexpected_height",
                        details={
                            "workspace": str(workspace_name),
                            "con_id": node.get("id"),
                            "rect": dict(rect),
                            "expected_height": expected_height,
                        },
                    )
                summary = {
                    "id": node.get("id"),
                    "pid": node.get("pid"),
                    "shell": node.get("shell"),
                    "app_id": node.get("app_id"),
                    "class": (node.get("window_properties") or {}).get("class")
                    if isinstance(node.get("window_properties"), dict) else None,
                    "rect": {"x": rect.get("x"), "y": rect.get("y"), "width": width, "height": height},
                    "fullscreen_mode": node.get("fullscreen_mode"),
                }
                if node.get("shell") == "xdg_shell" and node.get("app_id") == launcher_app_id:
                    visible_launchers.append(summary)
                else:
                    visible_games.append(summary)
        if has_children:
            for child in children:
                walk_tiling(child)

    require(isinstance(ws.get("nodes"), list), "sway_tree.invalid_shape")
    for child in ws["nodes"]:
        walk_tiling(child)

    if require_visible_game and not visible_games:
        raise Blocked(
            "sway_tree.no_visible_game",
            details={"workspace": str(workspace_name), "visible_launchers": len(visible_launchers)},
        )

    return {
        "ok": True,
        "workspace": str(workspace_name),
        "layout": ws_layout,
        "output": output["name"], "active": output["active"], "current_workspace": output["current_workspace"],
        "workspace_rect": dict(rect),
        "expected_width": expected_width,
        "visible_games": visible_games,
        "visible_launchers": visible_launchers,
    }


# ---------- Dynamic Artifact & Helper Inspection (Zero-Obsolescence) ----------

def measure_file_pin(path, *, require_executable=False, allow_empty=False, allow_hardlinks=False,
                     max_size=BACKUP_MAX_FILE):
    """Dynamically measure SHA-256, size, and octal mode of a bounded regular non-symlink file."""
    p = Path(path)
    if allow_hardlinks:
        require(
            p.is_absolute() and ".." not in p.parts
            and (os.name != "nt" or not p.anchor.startswith("\\\\")),
            "backup.absolute_local_path",
        )
        s = p.lstat()
        require(
            not (getattr(s, "st_file_attributes", 0) & 0x400)
            and stat.S_ISREG(s.st_mode),
            "backup.path_kind",
        )
    else:
        s = backup_path(p, False)
    min_size = 0 if allow_empty else 1
    require(min_size <= s.st_size <= max_size, "artifact.size_out_of_bounds")
    h = hashlib.sha256()
    before_stamp = file_stamp(s, path=p)
    with p.open("rb") as f:
        opened = os.fstat(f.fileno())
        require(file_stamp(opened, fd=f.fileno()) == before_stamp, "artifact.changed_before_read")
        total = 0
        while True:
            chunk = f.read(1024 * 1024)
            if not chunk:
                break
            total += len(chunk)
            require(total <= max_size, "artifact.size_out_of_bounds")
            h.update(chunk)
        require(total == s.st_size and file_stamp(os.fstat(f.fileno()), fd=f.fileno()) == before_stamp,
                "artifact.changed_during_read")
    after = p.lstat() if allow_hardlinks else backup_path(p, False)
    require(file_stamp(after, path=p) == before_stamp, "artifact.changed_after_read")
    mode_bits = stat.S_IMODE(s.st_mode)
    if require_executable and os.name != "nt":
        require(bool(mode_bits & 0o100) and not (mode_bits & 0o022), "artifact.unsafe_exec_mode")
    mode_str = f"0o{mode_bits:03o}"
    if require_executable and os.name == "nt":
        # Windows stat has no POSIX exec bit separation; normalize regular local executable readback.
        mode_str = "0o755"
    return {"sha256": h.hexdigest(), "size": s.st_size, "mode": mode_str}


def inspect_helper(path, *, expected_sha256=None):
    """Inspect a Python helper dynamically without importing/executing it. Never blocks on stale pins."""
    raw = regular_bytes(path, MAX_HELPER_BYTES)
    try:
        source = raw.decode("utf-8")
        ast.parse(source, filename=str(Path(path).name))
    except (UnicodeDecodeError, SyntaxError) as exc:
        raise Blocked("helper.invalid_python") from exc
    actual = hashlib.sha256(raw).hexdigest()
    mode = "dynamic"
    if expected_sha256 is not None:
        require(sha(expected_sha256), "helper.invalid_expected_sha256")
        require(actual == expected_sha256, "helper.sha256_mismatch")
        mode = "explicit_pin"
    return {
        "mode": mode,
        "sha256": actual,
        "size": len(raw),
        "syntax_ok": True,
        "executed": False,
        "matches_legacy_reference": actual == LEGACY_DECKY_COMMON_REFERENCE,
    }


# ---------- Manifest, Sway, and Kernel DPU Auto-Auditors ----------

def parse_sha256_manifest(text):
    """Parse sha256sum-style manifest lines after stripping ANSI escapes."""
    entries = []
    seen = set()
    for line_no, raw_line in enumerate(sanitize_log_lines(text), 1):
        line = raw_line.strip("\n")
        if not line.strip():
            continue
        m = MANIFEST_LINE_RE.match(line)
        require(m is not None, f"manifest.malformed_line_{line_no}")
        expected_sha = m.group(1).lower()
        target = m.group(2)
        require(target and "\x00" not in target, f"manifest.bad_path_{line_no}")
        norm = target.casefold() if os.name == "nt" else target
        require(norm not in seen, f"manifest.duplicate_path_{line_no}")
        seen.add(norm)
        entries.append((expected_sha, target))
    require(bool(entries), "manifest.empty")
    return entries


def _resolve_manifest_target(target, root_dir=None):
    if root_dir is not None:
        root = Path(root_dir).resolve(strict=True)
        rel = Path(target.lstrip("/\\")) if Path(target).is_absolute() else Path(target)
        require(".." not in rel.parts, "manifest.path_traversal")
        candidate = root / rel
        resolved = candidate.resolve(strict=False)
        require(resolved == root or root in resolved.parents, "manifest.path_outside_root")
        return candidate
    p = Path(target)
    require(p.is_absolute() and ".." not in p.parts, "manifest.non_absolute_target")
    return p


def verify_sha256_manifest(manifest_path, *, expected_count=None, root_dir=None):
    """Verify every file in a sha256sum manifest without shell execution."""
    raw = regular_bytes(manifest_path, MAX_INVENTORY_JSON)
    entries = parse_sha256_manifest(raw.decode("utf-8-sig"))
    manifest_sha = hashlib.sha256(raw).hexdigest()
    matched = 0
    mismatched = []
    missing = []
    errors = []
    for expected_sha, target in entries:
        try:
            full = _resolve_manifest_target(target, root_dir=root_dir)
            if not full.exists() and not full.is_symlink():
                missing.append(target)
                continue
            pin = measure_file_pin(full, require_executable=False, allow_empty=True, allow_hardlinks=True)
            if pin["sha256"] == expected_sha:
                matched += 1
            else:
                mismatched.append({"path": target, "expected": expected_sha, "actual": pin["sha256"]})
        except (Blocked, OSError) as exc:
            errors.append({"path": target, "error": str(exc)})
    count_ok = expected_count is None or len(entries) == expected_count
    ok = count_ok and not mismatched and not missing and not errors
    return {
        "ok": ok,
        "total": len(entries),
        "expected_count": expected_count,
        "count_ok": count_ok,
        "matched": matched,
        "fail_lines": len(mismatched) + len(missing) + len(errors),
        "mismatched": mismatched[:16],
        "missing": missing[:16],
        "errors": errors[:16],
        "manifest_sha256": manifest_sha,
    }


def verify_manifest_bundle(manifest_paths, *, expected_counts=None, root_dir=None):
    """Verify the full S0-QA manifest bundle (defaulting to 704 VDF / 4085 userdata / 421 saves)."""
    defaults = {
        "vdf": CANONICAL_VDF_COUNT,
        "userdata": CANONICAL_USERDATA_COUNT,
        "saves": CANONICAL_SAVES_COUNT,
        "boot": CANONICAL_BOOT_COUNT,
    }
    counts = dict(defaults)
    if expected_counts:
        counts.update(expected_counts)
    require(isinstance(manifest_paths, dict) and bool(manifest_paths), "manifest.bundle_empty")
    results = {}
    for key in ("vdf", "userdata", "saves"):
        require(key in manifest_paths and manifest_paths[key], f"manifest.missing_{key}")
    for key, path in manifest_paths.items():
        if path is None:
            continue
        results[key] = verify_sha256_manifest(path, expected_count=counts.get(key), root_dir=root_dir)
    all_ok = all(row["ok"] for row in results.values())
    return {"all_ok": all_ok, "manifests": results}


def parse_sway_pids(text):
    """Extract positive integer Sway PIDs from ANSI-potentially-polluted pgrep/ps output."""
    pids = []
    for line in sanitize_log_lines(text):
        token = line.strip()
        if not token:
            continue
        require(token.isdigit() and int(token) > 0, "sway.invalid_pid_token")
        pids.append(int(token))
    return pids


def check_sway_continuity(before_identity, after_identity, *, observed_pids_text=None):
    """Verify dynamic same-boot Sway continuity without hardcoding a historical PID."""
    check_identity(before_identity)
    check_identity(after_identity)
    reasons = []
    if before_identity["boot_id"] != after_identity["boot_id"]:
        reasons.append("boot_id_changed")
    if before_identity["sway_pid"] != after_identity["sway_pid"]:
        reasons.append("sway_pid_changed")
    if before_identity["sway_starttime"] != after_identity["sway_starttime"]:
        reasons.append("sway_starttime_changed")
    if before_identity["session"] != after_identity["session"]:
        reasons.append("session_changed")
    observed_pids = None
    if observed_pids_text is not None:
        try:
            observed_pids = parse_sway_pids(observed_pids_text)
        except Blocked as exc:
            reasons.append(str(exc))
        else:
            if observed_pids != [before_identity["sway_pid"]]:
                reasons.append("live_sway_pid_mismatch")
    return {
        "ok": not reasons,
        "status": "PASS" if not reasons else "FAIL",
        "baseline_sway_pid": before_identity["sway_pid"],
        "after_sway_pid": after_identity["sway_pid"],
        "observed_pids": observed_pids,
        "reasons": reasons,
    }


def scan_kernel_dpu_text(text):
    """Scan ANSI-stripped kernel log text for DPU/LUT/enc35 and redline_audit display errors."""
    counts = dict.fromkeys(DPU_FIELDS, 0)
    display_errors = 0
    lines = [line for line in sanitize_log_lines(text) if line.strip()]
    for line in lines:
        clean = BENIGN_DISPLAY_RE.sub("", line)
        for field, pat in DPU_TOKEN_PATTERNS.items():
            if pat.search(clean):
                counts[field] += 1
        if _redline_audit is not None and _redline_audit.display_error(line, 4):
            display_errors += 1
    return {"lines": len(lines), "counts": counts, "display_errors": display_errors}


def compare_kernel_dpu(before_text, after_text, *, continuous=True, suppressed=False,
                       before_cursor=None, after_cursor=None):
    """Compare ANSI-stripped baseline vs after kernel logs for zero new DPU/LUT/enc35 errors."""
    before = scan_kernel_dpu_text(before_text)
    after = scan_kernel_dpu_text(after_text)
    if continuous is not True or suppressed is not False:
        return {
            "ok": False,
            "status": "UNKNOWN",
            "reason": "dpu.window_unproved",
            "deltas": None,
            "display_error_delta": None,
        }
    if before_cursor is not None or after_cursor is not None:
        if not (cursor(before_cursor) and cursor(after_cursor) and before_cursor != after_cursor):
            return {
                "ok": False,
                "status": "UNKNOWN",
                "reason": "dpu.cursor_invalid",
                "deltas": None,
                "display_error_delta": None,
            }
    deltas = {}
    for field in DPU_FIELDS:
        diff = after["counts"][field] - before["counts"][field]
        if diff < 0:
            return {
                "ok": False,
                "status": "UNKNOWN",
                "reason": "dpu.journal_truncated",
                "deltas": None,
                "display_error_delta": None,
            }
        deltas[field] = diff
    display_delta = after["display_errors"] - before["display_errors"]
    if display_delta < 0:
        return {
            "ok": False,
            "status": "UNKNOWN",
            "reason": "dpu.journal_truncated",
            "deltas": None,
            "display_error_delta": None,
        }
    nonzero = any(v > 0 for v in deltas.values()) or display_delta > 0
    return {
        "ok": not nonzero,
        "status": "FAIL" if nonzero else "PASS",
        "reason": "dpu.nonzero" if nonzero else "ok",
        "deltas": deltas,
        "display_error_delta": display_delta,
    }


def audit_s0_redlines(
    before_identity,
    after_identity,
    *,
    manifest_results,
    kernel_before_text,
    kernel_after_text,
    sway_pids_text=None,
    restored_state=None,
    protected_before_digest=None,
    protected_after_digest=None,
    app_ron_before_sha256=None,
    app_ron_after_sha256=None,
    restart_rc=None,
    dsi_refresh_mhz=None,
    fs_guard=None,
    sway_tree=None,
    require_visible_game=False,
    previous_verified_wave=None,
    candidate_wave=None,
    candidate_boot_ok=True,
    cases_ok=True,
    continuous=True,
    suppressed=False,
    before_cursor=None,
    after_cursor=None,
):
    """Unified S0-QA redline auditor: 704 VDF, 4085 userdata, 421 saves, 10 boot, Sway, DPU, DSI-120Hz, FS_GUARD=0, stacking."""
    sway = check_sway_continuity(before_identity, after_identity, observed_pids_text=sway_pids_text)
    dpu = compare_kernel_dpu(
        kernel_before_text,
        kernel_after_text,
        continuous=continuous,
        suppressed=suppressed,
        before_cursor=before_cursor,
        after_cursor=after_cursor,
    )
    manifests = manifest_results.get("manifests", {}) if isinstance(manifest_results, dict) else {}
    checks = {}
    for key in ("vdf", "userdata", "saves"):
        row = manifests.get(key)
        if not isinstance(row, dict):
            checks[key] = {"status": "UNKNOWN", "detail": f"missing {key} manifest result"}
        elif row.get("ok") is True:
            checks[key] = {
                "status": "PASS",
                "detail": f"{row['matched']}/{row['total']} matched (expected={row.get('expected_count')})",
            }
        else:
            checks[key] = {
                "status": "FAIL",
                "detail": (
                    f"fail_lines={row.get('fail_lines')} total={row.get('total')} "
                    f"expected={row.get('expected_count')}"
                ),
            }
    if "boot" in manifests:
        brow = manifests["boot"]
        checks["boot"] = {
            "status": "PASS" if brow.get("ok") is True else "FAIL",
            "detail": f"{brow.get('matched')}/{brow.get('total')} matched",
        }
    checks["sway"] = {
        "status": sway["status"],
        "detail": (
            f"pid={sway['baseline_sway_pid']}->{sway['after_sway_pid']} "
            f"reasons={','.join(sway['reasons']) or 'none'}"
        ),
    }
    if dpu["deltas"] is not None:
        d_str = "/".join(str(dpu["deltas"][k]) for k in DPU_FIELDS)
        checks["dpu"] = {
            "status": dpu["status"],
            "detail": f"deltas={d_str} display_err_delta={dpu['display_error_delta']}",
        }
    else:
        checks["dpu"] = {"status": dpu["status"], "detail": dpu["reason"]}
    if restored_state is not None:
        home_ok = restored_state == HOME
        checks["restored_home"] = {
            "status": "PASS" if home_ok else "FAIL",
            "detail": "Tab/Home clean" if home_ok else "not clean Tab/Home",
        }
    if protected_before_digest is not None or protected_after_digest is not None:
        prot_ok = (
            sha(protected_before_digest) and sha(protected_after_digest)
            and protected_before_digest == protected_after_digest
        )
        checks["protected_state"] = {
            "status": "PASS" if prot_ok else "FAIL",
            "detail": "digest unchanged" if prot_ok else "digest mismatch or invalid",
        }
    app_ron_ok = None
    if app_ron_before_sha256 is not None or app_ron_after_sha256 is not None:
        app_ron_ok = (
            sha(app_ron_before_sha256) and sha(app_ron_after_sha256)
            and app_ron_before_sha256 == app_ron_after_sha256
        )
        checks["app_ron"] = {
            "status": "PASS" if app_ron_ok else "FAIL",
            "detail": (
                f"app_ron_sha_match=true sha={app_ron_after_sha256[:16]}"
                if app_ron_ok
                else "app_ron_sha_match=false"
            ),
        }
    if restart_rc is not None:
        restart_ok = type(restart_rc) is int and restart_rc == 0
        checks["unit_restart"] = {
            "status": "PASS" if restart_ok else "FAIL",
            "detail": f"restart_rc={restart_rc}",
        }
    dsi_120hz_ok = True
    if dsi_refresh_mhz is not None:
        dsi_120hz_ok = type(dsi_refresh_mhz) is int and dsi_refresh_mhz == DEFAULT_DSI_REFRESH_MHZ
        checks["dsi_120hz"] = {
            "status": "PASS" if dsi_120hz_ok else "FAIL",
            "detail": f"refresh_mhz={dsi_refresh_mhz} (expected={DEFAULT_DSI_REFRESH_MHZ})",
        }
    fs_guard_ok = True
    if fs_guard is not None:
        fs_guard_ok = type(fs_guard) is int and fs_guard == 0
        checks["fs_guard"] = {
            "status": "PASS" if fs_guard_ok else "FAIL",
            "detail": f"FS_GUARD={fs_guard}",
        }
    sway_stacking_ok = True
    sway_stacking_result = None
    if sway_tree is not None:
        try:
            sway_stacking_result = assert_stacking_no_split_screen(
                sway_tree,
                require_visible_game=require_visible_game,
            )
            checks["sway_stacking"] = {
                "status": "PASS",
                "detail": (
                    f"ws1={sway_stacking_result['layout']} width={sway_stacking_result['expected_width']} "
                    f"games={len(sway_stacking_result['visible_games'])}"
                ),
            }
        except Blocked as exc:
            sway_stacking_ok = False
            sway_stacking_result = {"ok": False, "code": exc.code, "details": exc.details}
            checks["sway_stacking"] = {
                "status": "FAIL",
                "detail": exc.code,
            }
    statuses = {c["status"] for c in checks.values()}
    overall = "FAIL" if "FAIL" in statuses else "UNKNOWN" if "UNKNOWN" in statuses else "PASS"
    report = {
        "overall": overall,
        "all_ok": overall == "PASS",
        "checks": checks,
        "sway": sway,
        "dpu": dpu,
    }
    if app_ron_ok is not None:
        report["app_ron_sha_match"] = app_ron_ok
    if restart_rc is not None:
        report["restart_rc"] = restart_rc
    if sway_stacking_result is not None:
        report["sway_stacking"] = sway_stacking_result
    if previous_verified_wave is not None and candidate_wave is not None:
        report["wave_decision"] = decide_post_qa_wave_action(
            previous_verified_wave=previous_verified_wave,
            candidate_wave=candidate_wave,
            candidate_boot_ok=candidate_boot_ok,
            cases_ok=cases_ok,
            redlines_ok=(overall == "PASS"),
            app_ron_restored_ok=(app_ron_ok is not False),
            dsi_120hz_ok=dsi_120hz_ok,
            fs_guard_ok=fs_guard_ok,
            sway_stacking_ok=sway_stacking_ok,
        )
    report["summary_lines"] = format_summary(report)
    return report


def format_summary(report):
    """Format an ANSI-free <=15-line S0-QA summary."""
    lines = [f"S0_REDLINES={report['overall']} all_ok={report['all_ok']}"]
    for name, row in report["checks"].items():
        lines.append(strip_ansi(f"- {name}: {row['status']} ({row['detail']})"))
    if len(lines) > MAX_SUMMARY_LINES:
        lines = lines[: MAX_SUMMARY_LINES - 1] + ["... (truncated to 15-line budget)"]
    return lines


# ---------- Guarded Workflow Lifecycle & Synthetic Rehearsal ----------

def run_workflow(p, adapter, *, backup=None):
    """Run the S0-QA lifecycle against an explicit in-process adapter with Charter Rule 19 wave promotion."""
    check_plan(p)
    p = deepcopy(p)
    receipt = {"schema": SCHEMA_VERSION, "plan_sha256": digest(p), "cases": []}
    events, errors = [], []
    attempted = False
    restore_status = "not_needed"
    parked_wave = p["baseline"]["wave"]
    latest_verified_wave = parked_wave
    rollback_triggered = False
    candidate_boot_ok = False
    redline_ok = False

    def call(name, *args):
        try:
            return deepcopy(getattr(adapter, name)(*deepcopy(args)))
        except Exception:
            raise Blocked(name + ".exception") from None

    def observe(phase, code, home=False):
        value = call("observe", code)
        check_point(p, value, phase, code, home=home)
        return value

    try:
        events.append("snapshot")
        helper_sha = call("helper_sha256")
        require(sha(helper_sha), "helper.invalid_sha256")
        if p.get("helper_sha256") is not None:
            require(helper_sha == p["helper_sha256"], "helper.sha256_mismatch")
        receipt["helper_sha256"] = helper_sha
        receipt["before"] = observe("baseline", "before", home=True)
        receipt["redline_before"] = call("redline_before")
        check_redline(p, receipt["redline_before"], "before.redline")
        receipt["candidate_on_disk"] = call("candidate_on_disk")
        check_candidate_disk(p, receipt["candidate_on_disk"])
        check_backup(p, backup, synthetic=type(adapter) is _SyntheticAdapter)
        token = backup_call(backup.capture)
        check_candidate_disk(p, call("candidate_on_disk"))
        switch_guard = observe("baseline", "switch_guard", home=True)
        receipt["backup_sha256"] = backup_call(backup.verify)
        require(receipt["backup_sha256"] == token, "backup.switch_binding")
        attempted = True
        events.append("switch")
        require(call("switch", p["candidate"], switch_guard) is True, "switch.unacknowledged")
        receipt["switched"] = observe("candidate", "switched")
        candidate_boot_ok = True
        for case_id in p["cases"]:
            case_guard = observe("candidate", "case_before")
            events.append("case")
            result = call("case", case_id, case_guard)
            check_case(result, case_id, p)
            observe("candidate", "case_after")
            receipt["cases"].append(result)
    except Blocked as e:
        errors.append(str(e))
    finally:
        if attempted:
            restore_status = "operator_needed"
            events.append("redline")
            try:
                audit = call("redline_after", receipt["redline_before"]["cursor"])
                record(audit, ("redline_after", "dpu"), "after.audit_shape")
                receipt.update(audit)
                check_final_redline(p, receipt)
                redline_ok = True
            except Blocked as e:
                errors.append(str(e))

            decision=decide_post_qa_wave_action(previous_verified_wave=p["baseline"]["wave"],
                candidate_wave=p["candidate"]["wave"],candidate_boot_ok=candidate_boot_ok,
                cases_ok=not errors,redlines_ok=redline_ok)
            promote=bool(p.get("promote_on_pass",True)) and decision["action"]=="keep_candidate"
            # Compatibility: an explicitly planned non-promoting *successful*
            # rehearsal can restore baseline; not an automatic case-failure rollback.
            park_unverified=decision["action"]=="keep_candidate_unverified"
            park=promote or park_unverified
            try:
                events.append("restore.guard")
                receipt["restore_guard"] = call("restore_guard")
                check_guard(p, receipt["restore_guard"])
                require(
                    receipt["backup_sha256"] == backup_call(backup.verify_snapshot),
                    "backup.restore_guard_binding",
                )
                restore_status = "attempted_unverified"
                target_phase="candidate" if park else "baseline"
                target_spec=p[target_phase]
                rollback_triggered=decision["rollback_triggered"]
                events.append("park_candidate" if promote else "park_candidate_unverified" if park_unverified
                              else "rollback" if rollback_triggered else "restore_planned_baseline")
                acknowledged = False
                try:
                    receipt["restoration"] = call("restore", target_spec, receipt["restore_guard"])
                    check_restoration(receipt["restoration"])
                    acknowledged = True
                except Blocked as e:
                    errors.append(str(e))
                try:
                    receipt["restored"] = observe(target_phase, "restored", home=True)
                    require(
                        receipt["backup_sha256"] == backup_call(backup.verify),
                        "backup.restore_binding",
                    )
                    if acknowledged:
                        parked_wave = target_spec["wave"]
                        if promote:
                            latest_verified_wave=parked_wave
                        restore_status="promoted" if promote else "candidate_unverified" if park_unverified else "verified"
                        events.append("promoted.verified" if promote else "candidate_unverified.parked"
                                      if park_unverified else "restored.verified")
                except Blocked as e:
                    errors.append(str(e))
                    if park:
                        # Actual post-restore Home/backup verification failure is a restoration redline,
                        # distinct from cases_failed. Roll back only on this hard failure.
                        rollback_triggered = True
                        events.append("rollback")
                        try:
                            call("restore", p["baseline"], receipt["restore_guard"])
                            observe("baseline", "rollback_restored", home=True)
                            parked_wave = p["baseline"]["wave"]
                            latest_verified_wave = p["baseline"]["wave"]
                            restore_status = "rolled_back"
                            events.append("restored.verified")
                        except Blocked as rb_err:
                            errors.append(str(rb_err))
            except Blocked as e:
                errors.append(str(e))
    if not errors:
        try:
            validate(p, receipt, backup=backup)
        except Blocked as e:
            errors.append(str(e))
            if restore_status in ("verified", "promoted"):
                restore_status = "attempted_unverified"
                latest_verified_wave=p["baseline"]["wave"]
                for marker in ("promoted.verified", "restored.verified"):
                    if marker in events:
                        events.remove(marker)
    return {
        "ok": not errors,
        "events": events,
        "errors": errors,
        "restore": restore_status,
        "parked_wave": parked_wave,
        "latest_verified_wave": latest_verified_wave,
        "rollback_triggered": rollback_triggered,
        "receipt": None if errors else receipt,
    }


class _SyntheticAdapter:
    """In-memory lifecycle rehearsal actor (no device, process, or filesystem I/O)."""

    def __init__(self, plan, receipt, fault, *, helper_sha=None):
        self.plan, self.receipt, self.fault = plan, receipt, fault
        self.active = plan["baseline"]["wave"]
        self._helper_sha = helper_sha or receipt["helper_sha256"]

    def helper_sha256(self):
        return self._helper_sha

    def observe(self, code):
        phase = "switched" if self.active == self.plan["candidate"]["wave"] else "before"
        point = deepcopy(self.receipt[phase])
        if code == "restored" and self.fault == "restore_state":
            point["state"]["tab"] = "Library"
        return point

    def redline_before(self):
        return self.receipt["redline_before"]

    def candidate_on_disk(self):
        pin = deepcopy(self.receipt["candidate_on_disk"])
        if self.fault == "candidate_pin":
            pin["exe"]["size"] += 1
        return pin

    def switch(self, candidate, guard):
        self.active = candidate["wave"]
        return self.fault != "switch_error"

    def case(self, case_id, guard):
        if self.fault == "case_exception":
            raise RuntimeError("synthetic")
        result = deepcopy(self.receipt["cases"][0])
        if self.fault == "case_error":
            result["exit"] = 1
        return result

    def restore_guard(self):
        value = deepcopy(self.receipt["restore_guard"])
        if self.fault == "identity":
            value["identity"]["sway_starttime"] += 1
        elif self.fault == "prompt":
            value["prompt_clear"] = False
        elif self.fault == "restore_pin":
            value["baseline_on_disk"]["runner"]["mode"] = "0o750"
        return value

    def restore(self, target_wave_spec, guard):
        self.active = target_wave_spec["wave"]
        is_rollback = target_wave_spec["wave"] == self.plan["baseline"]["wave"]
        return {
            "complete": True,
            "in_flight": False,
            "rollback_triggered": is_rollback,
            "parked_wave": self.active,
        }

    def redline_after(self, cursor_val):
        value = {k: deepcopy(self.receipt[k]) for k in ("redline_after", "dpu")}
        if self.fault == "redline":
            value["redline_after"]["vdf_count"] += 1
        elif self.fault == "journal":
            value["dpu"]["continuous"] = False
        return value


def rehearse(
    fault="none",
    *,
    baseline_wave=DEFAULT_LATEST_VERIFIED_WAVE,
    candidate_wave="wave111",
    promote_on_pass=True,
):
    """Exercise the guarded monotonic-promotion/rollback lifecycle in memory only."""
    require(fault in FAULTS, "rehearsal.invalid_fault")
    data = example(
        baseline_wave=baseline_wave,
        candidate_wave=candidate_wave,
        promote_on_pass=promote_on_pass,
    )
    adapter = _SyntheticAdapter(data["plan"], data["receipt"], fault)
    outcome = run_workflow(data["plan"], adapter, backup=_SyntheticBackup(data["plan"]))
    outcome["active"] = adapter.active
    return {
        key: outcome[key]
        for key in ("ok", "active", "parked_wave", "latest_verified_wave", "rollback_triggered", "events", "errors")
    }


# ---------- Durable Immutable ByteBackup ----------

def backup_inventory(plan, value):
    """Validate an exact independently pinned inventory covering VDF, userdata, and saves."""
    record(value, ("schema", "files"), "backup.inventory_shape")
    rows = value["files"]
    require(
        type(value["schema"]) is int and value["schema"] == 1
        and type(rows) is list and 0 < len(rows) <= 20000,
        "backup.inventory_shape",
    )
    seen, counts, total = set(), {"vdf": 0, "userdata": 0, "saves": 0}, 0
    for row in rows:
        record(row, ("path", "kinds", "sha256", "size"), "backup.file_shape")
        name, kinds, size = row["path"], row["kinds"], row["size"]
        require(
            type(name) is str and len(name) <= 800
            and not re.search(r'[\x00-\x1f\x7f\\:?"<>|*]', name),
            "backup.path",
        )
        parts = name.split("/")
        require(
            all(
                part and part not in (".", "..") and not part.endswith((" ", "."))
                and not re.match(r"(?i)^(CON|PRN|AUX|NUL|COM[0-9¹²³]|LPT[0-9¹²³])(?:\.|$)", part)
                for part in parts
            ),
            "backup.path",
        )
        require(name.casefold() not in seen, "backup.duplicate_path")
        seen.add(name.casefold())
        require(
            type(kinds) is list and 1 <= len(kinds) <= 3
            and len(set(kinds)) == len(kinds)
            and all(k in ALLOWED_INVENTORY_KINDS for k in kinds)
            and ("vdf" not in kinds or name.lower().endswith(".vdf"))
            and type(size) is int and 0 <= size <= BACKUP_MAX_FILE and sha(row["sha256"]),
            "backup.file_pin",
        )
        for kind in kinds:
            counts[kind] += 1
        total += size
    require(total <= BACKUP_MAX_TOTAL, "backup.budget")
    spec = backup_spec(plan)
    require(
        counts == {
            "vdf": plan["vdf_count"],
            "userdata": spec["userdata_count"],
            "saves": spec["saves_count"],
        },
        "backup.coverage",
    )
    require(digest(value) == spec["inventory_sha256"], "backup.inventory_binding")
    return deepcopy(rows)


def backup_path(path, directory):
    """Refuse symlinks, junctions/reparse points, special files, or multi-linked files."""
    path = Path(path)
    require(
        path.is_absolute() and ".." not in path.parts
        and (os.name != "nt" or not path.anchor.startswith("\\\\")),
        "backup.absolute_local_path",
    )
    s = None
    for part in reversed((path, *path.parents)):
        s = part.lstat()
        require(not (getattr(s, "st_file_attributes", 0) & 0x400), "backup.link")
        require(
            stat.S_ISDIR(s.st_mode) if directory or part != path
            else stat.S_ISREG(s.st_mode) and s.st_nlink == 1,
            "backup.path_kind",
        )
    return s


def volatile_backup_root(path):
    unsuitable = [Path(x) for x in ("/tmp", "/var/tmp", "/run", "/dev/shm") if os.name != "nt"]
    if os.name == "nt":
        unsuitable.append(Path(os.environ.get("SystemRoot", "C:/Windows")) / "Temp")
    unsuitable.extend(
        Path(os.environ[k])
        for k in ("TMP", "TEMP", "TMPDIR")
        if os.environ.get(k) and Path(os.environ[k]).is_absolute()
    )
    return any(root == path or root in path.parents for root in unsuitable)


def linux_mount_path(value):
    mapping = {b"040": b" ", b"011": b"\t", b"012": b"\n", b"134": b"\\"}
    return PurePosixPath(os.fsdecode(re.sub(rb"\\(040|011|012|134)", lambda m: mapping[m[1]], value)))


def check_linux_backup_mount(path, mount_id, device, mountinfo):
    matching = [line for line in mountinfo.splitlines() if line.split(b" ", 1)[0] == mount_id]
    require(len(matching) == 1, "backup.mount_unverified")
    head, sep, tail = matching[0].partition(b" - ")
    columns, result = head.split(), tail.split()
    require(sep and len(columns) >= 6 and len(result) >= 3 and columns[2] == device, "backup.mount_unverified")
    require(result[0] in LINUX_BACKUP_FILESYSTEMS, "backup.mount_not_durable")
    real_path = PurePosixPath(path)
    backing, mountpoint = map(linux_mount_path, columns[3:5])
    require(
        backing.is_absolute() and mountpoint.is_absolute()
        and ".." not in backing.parts and ".." not in mountpoint.parts
        and (real_path == mountpoint or mountpoint in real_path.parents),
        "backup.mount_unverified",
    )
    backing = backing / real_path.relative_to(mountpoint)
    require(
        not any(base == backing or base in backing.parents for base in LINUX_VOLATILE_ROOTS)
        and ".cache" not in backing.parts,
        "backup.volatile_root",
    )
    return (
        mount_id.decode("ascii"), device.decode("ascii"), result[0].decode("ascii"),
        str(mountpoint), str(backing),
    )


def verified_backup_mount(path, observed):
    if sys.platform != "linux":
        return None

    def bounded_proc(proc_path, limit):
        with open(proc_path, "rb") as f:
            data = f.read(limit + 1)
        require(0 < len(data) <= limit and data.endswith(b"\n"), "backup.mount_unverified")
        return data

    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        current = os.fstat(fd)
        require(os.path.samestat(observed, current), "backup.root_changed")
        info = bounded_proc(f"/proc/self/fdinfo/{fd}", 4096)
        tokens = re.findall(rb"^mnt_id:[ \t]*([0-9]{1,20})[ \t]*$", info, re.MULTILINE)
        require(len(tokens) == 1, "backup.mount_unverified")
        device = f"{os.major(current.st_dev)}:{os.minor(current.st_dev)}".encode("ascii")
        table = bounded_proc("/proc/self/mountinfo", 2 * 1024 * 1024)
        return check_linux_backup_mount(path, tokens[0], device, table)
    finally:
        os.close(fd)


def _windows_stat_identity(s, *, native_birth_ns=None):
    # Keep the full identity tuple. A legacy path stat cannot expose birthtime
    # separately, so its already-matching no-follow path witness supplies it.
    birth = getattr(s, "st_birthtime_ns", native_birth_ns)
    attrs = getattr(s, "st_file_attributes", None)
    tag = getattr(s, "st_reparse_tag", None)
    require(
        s.st_ino != 0 and type(birth) is int and type(attrs) is int and tag == 0
        and not (attrs & 0x400)
        and (stat.S_ISREG(s.st_mode) or stat.S_ISDIR(s.st_mode)),
        "artifact.stamp_identity_unavailable",
    )
    return (s.st_dev, s.st_ino, s.st_mode, s.st_nlink, s.st_size, s.st_mtime_ns,
            birth, attrs, tag)


def _windows_descriptor_times(fd, info):
    if getattr(info, "st_birthtime_ns", None) is not None:
        return info  # Newer CPython descriptor stat already carries both clocks.
    require(type(fd) is int and fd >= 0, "artifact.stamp_identity_unavailable")

    # CPython 3.9 aliases fd ctime to creation; query FileBasicInfo on that
    # very descriptor, using the existing handle and no additional rights.
    import ctypes
    from ctypes import wintypes
    import msvcrt
    from types import SimpleNamespace

    class FileBasicInfo(ctypes.Structure):
        _fields_ = [
            ("creation_time", ctypes.c_int64), ("last_access_time", ctypes.c_int64),
            ("last_write_time", ctypes.c_int64), ("change_time", ctypes.c_int64),
            ("attributes", wintypes.DWORD),
        ]

    query = ctypes.WinDLL("kernel32", use_last_error=True).GetFileInformationByHandleEx
    query.argtypes = (wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD)
    query.restype = wintypes.BOOL
    basic = FileBasicInfo()
    if not query(msvcrt.get_osfhandle(fd), 0, ctypes.byref(basic), ctypes.sizeof(basic)):
        raise ctypes.WinError(ctypes.get_last_error())

    def unix_ns(value):
        return (value - 116444736000000000) * 100

    birth, write, change = map(unix_ns, (basic.creation_time, basic.last_write_time, basic.change_time))
    dev, ino, mode, nlink, size, mtime, _, attrs, tag = _windows_stat_identity(info, native_birth_ns=birth)
    require(attrs == basic.attributes, "artifact.stamp_identity_changed")
    require(mtime == write and info.st_ctime_ns in (birth, change), "artifact.stamp_time_changed")
    return SimpleNamespace(st_dev=dev, st_ino=ino, st_mode=mode, st_nlink=nlink,
                           st_size=size, st_mtime_ns=mtime, st_birthtime_ns=birth,
                           st_file_attributes=attrs, st_reparse_tag=tag, st_ctime_ns=change)


def _windows_path_fstat(path):
    # Open only attributes, not file contents, and never traverse a reparse
    # leaf. The original ancestor/path and permission gates remain callers'
    # responsibility. The handle is needed for comparable real ChangeTime.
    import ctypes
    from ctypes import wintypes
    import msvcrt
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    create = kernel.CreateFileW
    create.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD,
                       wintypes.LPVOID, wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE]
    create.restype = wintypes.HANDLE
    close = kernel.CloseHandle
    close.argtypes = [wintypes.HANDLE]
    close.restype = wintypes.BOOL
    file_read_attributes = 0x80
    share_read_write_delete = 0x7
    open_existing = 3
    open_reparse_point = 0x00200000
    backup_semantics = 0x02000000  # Allows an attribute-only directory handle.
    handle = create(str(path), file_read_attributes, share_read_write_delete, None,
                    open_existing, open_reparse_point | backup_semantics, None)
    if handle == ctypes.c_void_p(-1).value:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        fd = msvcrt.open_osfhandle(handle, os.O_RDONLY | os.O_BINARY)
    except BaseException:
        close(handle)
        raise
    try:
        return _windows_descriptor_times(fd, os.fstat(fd))
    finally:
        os.close(fd)  # CRT descriptor owns the original handle.


def file_stamp(s, *, path=None, fd=None):
    if os.name != "nt":
        return (s.st_dev, s.st_ino, s.st_mode, s.st_nlink, s.st_size, s.st_mtime_ns, s.st_ctime_ns)
    if path is not None:
        observed = _windows_path_fstat(path)
        shared = _windows_stat_identity(s, native_birth_ns=observed.st_birthtime_ns)
        # Do not accept a substituted object, changed attributes, size,
        # permissions, links, birth or write time while obtaining ChangeTime.
        require(_windows_stat_identity(observed) == shared,
                "artifact.stamp_identity_changed")
        # A platform which already reports ChangeTime through the path stat
        # must agree, too; only the proven creation-time alias is different.
        require(s.st_ctime_ns in (observed.st_birthtime_ns, observed.st_ctime_ns),
                "artifact.stamp_time_changed")
        return (*shared, observed.st_ctime_ns)
    s = _windows_descriptor_times(fd, s)
    return (*_windows_stat_identity(s), s.st_ctime_ns)


def pinned_read(path, size):
    s = backup_path(path, False)
    require(s.st_size == size, "backup.byte_size")
    before = file_stamp(s, path=path)
    fd = os.open(
        path,
        os.O_RDONLY | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0),
    )
    f = os.fdopen(fd, "rb")
    try:
        require(file_stamp(os.fstat(fd), fd=fd) == before, "backup.file_changed")
    except BaseException:
        f.close()
        raise
    return f, before


def private_store_path(path, directory):
    s = backup_path(path, directory)
    if os.name != "nt":
        require(s.st_uid == os.geteuid() and s.st_mode & 0o077 == 0, "backup.private_root")
    return s


def directory_identity(path, *, private=False):
    s = private_store_path(path, True) if private else backup_path(path, True)
    require(s.st_ino != 0, "backup.root_identity_unavailable")
    return os.path.normcase(str(path)), s.st_dev, s.st_ino


def new_backup_file(path):
    return os.fdopen(
        os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_BINARY", 0), 0o600),
        "wb",
    )


def sync_backup_directory(path):
    if os.name != "nt":
        fd = os.open(path, os.O_RDONLY | getattr(os, "O_DIRECTORY", 0) | getattr(os, "O_NOFOLLOW", 0))
        try:
            os.fsync(fd)
        finally:
            os.close(fd)


def reread_pin(path, row, *, copy_to=None, equal_to=None):
    size = row["size"]
    h = hashlib.sha256()
    with ExitStack() as scope:
        f, before = pinned_read(path, size)
        scope.enter_context(f)
        if equal_to is not None:
            other, other_before = pinned_read(equal_to, size)
            scope.enter_context(other)
        if copy_to is not None:
            out = scope.enter_context(new_backup_file(copy_to))
        remaining = size
        while remaining:
            data = f.read(min(1024 * 1024, remaining))
            require(bool(data), "backup.short_read")
            remaining -= len(data)
            h.update(data)
            if copy_to is not None:
                require(out.write(data) == len(data), "backup.short_write")
            if equal_to is not None:
                require(data == other.read(len(data)), "backup.original_bytes_mismatch")
        require(not f.read(1) and h.hexdigest() == row["sha256"], "backup.original_sha_mismatch")
        require(
            file_stamp(os.fstat(f.fileno()), fd=f.fileno())
            == before == file_stamp(backup_path(path, False), path=path),
            "backup.file_changed",
        )
        if equal_to is not None:
            require(
                not other.read(1)
                and file_stamp(os.fstat(other.fileno()), fd=other.fileno()) == other_before
                == file_stamp(backup_path(equal_to, False), path=equal_to),
                "backup.copy_changed",
            )
        if copy_to is not None:
            out.flush()
            os.fsync(out.fileno())
    return before, other_before if equal_to is not None else None


class ByteBackup:
    """Immutable private local byte backup store with O_CREAT|O_EXCL and read-back verification."""

    def __init__(self, plan, inventory, source_root, backup_root):
        check_plan(plan)
        self.plan_sha = digest(plan)
        self.rows = backup_inventory(plan, inventory)
        self.source = Path(source_root)
        self.root = Path(backup_root)
        backup_path(self.source, True)
        backup_path(self.root, True)
        self.source = self.source.resolve(strict=True)
        self.root = self.root.resolve(strict=True)
        require(not volatile_backup_root(self.root), "backup.volatile_root")
        require(
            self.source != self.root and self.source not in self.root.parents
            and self.root not in self.source.parents,
            "backup.overlapping_roots",
        )
        self.roots = self._roots()
        self.run = self.root / (plan["run"] + "-" + self.plan_sha[:16])
        self.ready = self.run / "READY.json"
        self.marker = {
            "schema": 3,
            "plan_sha256": self.plan_sha,
            "inventory_sha256": backup_spec(plan)["inventory_sha256"],
            "roots_sha256": digest(self.roots),
            "files": len(self.rows),
        }
        self.marker_bytes = json.dumps(self.marker, sort_keys=True).encode("ascii")
        self.marker_pin = {
            "sha256": hashlib.sha256(self.marker_bytes).hexdigest(),
            "size": len(self.marker_bytes),
        }
        self.token = digest(self.marker)

    def _roots(self):
        original = directory_identity(self.source)
        store = directory_identity(self.root, private=True)
        require(original[1:] != store[1:], "backup.overlapping_roots")
        mount = verified_backup_mount(self.root, private_store_path(self.root, True))
        return original, store, mount

    def _paths(self, index, row):
        return self.source.joinpath(*row["path"].split("/")), self.run / f"{index:05d}.bin"

    def _readback(self, compare_source, *, ready=False):
        require(self._roots() == self.roots, "backup.root_changed")
        run_id = directory_identity(self.run, private=True)
        run_stamp = file_stamp(private_store_path(self.run, True), path=self.run)
        stamps = []
        if ready:
            private_store_path(self.ready, False)
            marker_stamp, _ = reread_pin(self.ready, self.marker_pin)
            stamps.append((self.ready, marker_stamp, True))
        for index, row in enumerate(self.rows):
            source, snapshot = self._paths(index, row)
            private_store_path(snapshot, False)
            saved, original = reread_pin(snapshot, row, equal_to=source if compare_source else None)
            stamps.append((snapshot, saved, True))
            if compare_source:
                stamps.append((source, original, False))
        expected = {f"{index:05d}.bin" for index in range(len(self.rows))}
        if ready:
            expected.add(self.ready.name)
        with os.scandir(self.run) as entries:
            for entry in entries:
                require(entry.name in expected, "backup.unexpected_store_entry")
                expected.remove(entry.name)
        require(not expected, "backup.incomplete_store")
        for path, previous, private in stamps:
            s = private_store_path(path, False) if private else backup_path(path, False)
            require(file_stamp(s, path=path) == previous, "backup.file_changed_during_audit")
        require(
            self._roots() == self.roots and directory_identity(self.run, private=True) == run_id
            and file_stamp(private_store_path(self.run, True), path=self.run) == run_stamp,
            "backup.root_changed",
        )

    def capture(self):
        require(self._roots() == self.roots, "backup.root_changed")
        self.run.mkdir(mode=0o700, exist_ok=False)
        sync_backup_directory(self.root)
        for index, row in enumerate(self.rows):
            source, snapshot = self._paths(index, row)
            reread_pin(source, row, copy_to=snapshot)
        self._readback(compare_source=True)
        pending = self.run / ".ready.pending"
        with new_backup_file(pending) as f:
            require(f.write(self.marker_bytes) == len(self.marker_bytes), "backup.short_write")
            f.flush()
            os.fsync(f.fileno())
        sync_backup_directory(self.run)
        os.replace(pending, self.ready)
        sync_backup_directory(self.run)
        return self.verify()

    def verify(self):
        self._readback(compare_source=True, ready=True)
        return self.token

    def verify_snapshot(self):
        self._readback(compare_source=False, ready=True)
        return self.token


class _SyntheticBackup:
    """In-memory backup stub for unit tests and offline rehearsals only."""

    def __init__(self, plan):
        self.plan_sha = digest(plan)
        self.token = digest({"synthetic": self.plan_sha})
        self.source = b"synthetic source bytes"
        self.snapshot = None

    def capture(self):
        self.snapshot = bytes(self.source)
        return self.verify()

    def verify(self):
        require(self.snapshot is not None and self.source == self.snapshot, "backup.synthetic_mismatch")
        return self.token

    def verify_snapshot(self):
        require(self.snapshot == b"synthetic source bytes", "backup.synthetic_snapshot_mismatch")
        return self.token


def check_backup(p, backup, *, synthetic=False):
    require(type(backup) is ByteBackup or (synthetic and type(backup) is _SyntheticBackup), "backup.required")
    require(backup.plan_sha == digest(p), "backup.plan_binding")


def backup_call(method):
    try:
        return method()
    except Blocked:
        raise
    except (OSError, ValueError, RecursionError):
        raise Blocked("backup.missing_or_io") from None


# ---------- Transient Systemd User Unit & Post-Stop app.ron Restore ----------

def normalize_systemd_unit_name(unit):
    """Validate and normalize a systemd user service unit name to '<base>.service'."""
    require(isinstance(unit, str), "systemd.invalid_unit_name")
    clean = strip_ansi(unit).strip()
    require(
        bool(clean)
        and SYSTEMD_UNIT_RE.fullmatch(clean) is not None
        and ".." not in clean
        and "/" not in clean
        and "\\" not in clean
        and not clean.startswith("-"),
        "systemd.invalid_unit_name",
    )
    require(not clean.endswith(SYSTEMD_NON_SERVICE_SUFFIXES), "systemd.non_service_unit")
    if clean.endswith(".service"):
        require(len(clean) > len(".service"), "systemd.invalid_unit_name")
        return clean
    return clean + ".service"


def systemd_unit_base_name(unit):
    """Return the unit name without the '.service' suffix for `systemd-run --unit=...`."""
    service = normalize_systemd_unit_name(unit)
    return service[: -len(".service")]


def _unescape_systemd_escape(text, idx):
    """Decode one backslash escape starting at index `idx` (character after '\\')."""
    require(idx < len(text), "systemd.malformed_escape")
    ch = text[idx]
    simple = {
        "\\": "\\",
        '"': '"',
        "'": "'",
        "n": "\n",
        "r": "\r",
        "t": "\t",
        "a": "\a",
        "b": "\b",
        "f": "\f",
        "v": "\v",
        "s": " ",
    }
    if ch in simple:
        return simple[ch], idx + 1
    if ch == "x":
        require(idx + 3 <= len(text), "systemd.malformed_escape")
        hex_digits = text[idx + 1 : idx + 3]
        require(all(c in "0123456789abcdefABCDEF" for c in hex_digits), "systemd.malformed_escape")
        return chr(int(hex_digits, 16)), idx + 3
    if ch in "01234567":
        end = idx + 1
        while end < len(text) and end < idx + 3 and text[end] in "01234567":
            end += 1
        return chr(int(text[idx:end], 8)), end
    return ch, idx + 1


def _split_systemd_quoted_tokens(raw):
    """Split systemd show Environment/ExecStartEx tokens with C-escape and quote handling."""
    tokens = []
    buf = []
    in_token = False
    quote = None
    i = 0
    n = len(raw)
    while i < n:
        ch = raw[i]
        if quote is None:
            if ch in (" ", "\t", "\r", "\n"):
                if in_token:
                    tokens.append("".join(buf))
                    buf = []
                    in_token = False
                i += 1
                continue
            if ch in ('"', "'"):
                quote = ch
                in_token = True
                i += 1
                continue
            if ch == "\\":
                decoded, i = _unescape_systemd_escape(raw, i + 1)
                buf.append(decoded)
                in_token = True
                continue
            buf.append(ch)
            in_token = True
            i += 1
        elif quote == "'":
            if ch == "'":
                quote = None
            else:
                buf.append(ch)
            i += 1
        else:  # quote == '"'
            if ch == '"':
                quote = None
                i += 1
            elif ch == "\\":
                decoded, i = _unescape_systemd_escape(raw, i + 1)
                buf.append(decoded)
            else:
                buf.append(ch)
                i += 1
    require(quote is None, "systemd.malformed_quoted_tokens")
    if in_token:
        tokens.append("".join(buf))
    return tokens


def parse_systemd_exec_start(raw):
    """Parse a systemd `ExecStart=` or `ExecStartEx=` `{ path=... ; argv[]=... ; ... }` block."""
    require(isinstance(raw, str), "systemd.malformed_exec_start")
    s = strip_ansi(raw).strip()
    require(s.startswith("{") and s.endswith("}"), "systemd.malformed_exec_start")
    depth = 0
    quote = None
    i = 0
    n = len(s)
    while i < n:
        ch = s[i]
        if quote is not None:
            if quote == '"' and ch == "\\":
                i += 2
                continue
            if ch == quote:
                quote = None
            i += 1
            continue
        if ch == "\\":
            i += 2
            continue
        if ch in ('"', "'"):
            quote = ch
        elif ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                require(i == n - 1, "systemd.multiple_exec_start")
                break
        i += 1
    require(depth == 0 and quote is None, "systemd.malformed_exec_start")

    inner = s[1:-1]
    fields = []
    start = 0
    quote = None
    i = 0
    while i < len(inner):
        ch = inner[i]
        if quote is not None:
            if quote == '"' and ch == "\\":
                i += 2
                continue
            if ch == quote:
                quote = None
            i += 1
            continue
        if ch == "\\":
            i += 2
            continue
        if ch in ('"', "'"):
            quote = ch
        elif ch == ";":
            fields.append(inner[start:i].strip())
            start = i + 1
        i += 1
    fields.append(inner[start:].strip())

    parsed = {}
    for field in fields:
        if not field:
            continue
        key, sep, val = field.partition("=")
        if sep:
            parsed[key.strip()] = val.strip()

    path = parsed.get("path", "").strip()
    argv_raw = parsed.get("argv[]", "").strip()
    if argv_raw:
        argv = _split_systemd_quoted_tokens(argv_raw)
        if path and path.startswith("/") and argv and not argv[0].startswith("/"):
            argv[0] = path
    elif path:
        argv = [path]
    else:
        raise Blocked("systemd.missing_exec_start")
    require(
        bool(argv)
        and all(isinstance(tok, str) and "\x00" not in tok for tok in argv)
        and argv[0].startswith("/")
        and ".." not in PurePosixPath(argv[0]).parts,
        "systemd.invalid_exec_start",
    )
    return argv


def parse_systemd_environment(raw):
    """Parse systemd `Environment=` property text into validated `KEY=VALUE` strings."""
    require(isinstance(raw, str), "systemd.invalid_environment")
    clean = strip_ansi(raw).strip()
    if not clean:
        return []
    entries = _split_systemd_quoted_tokens(clean)
    out = []
    for entry in entries:
        key, sep, _val = entry.partition("=")
        require(
            sep == "="
            and SYSTEMD_ENV_NAME_RE.fullmatch(key) is not None
            and "\x00" not in entry,
            "systemd.invalid_environment",
        )
        out.append(entry)
    return out


def parse_systemd_environment_files(raw):
    """Parse systemd `EnvironmentFiles=` property text into `EnvironmentFile` specs."""
    require(isinstance(raw, str), "systemd.invalid_environment_file")
    clean = strip_ansi(raw).strip()
    if not clean:
        return []
    tokens = _split_systemd_quoted_tokens(clean)
    files = []
    for tok in tokens:
        if tok == "(ignore_errors=yes)":
            require(bool(files), "systemd.invalid_environment_file")
            if not files[-1].startswith("-"):
                files[-1] = "-" + files[-1]
            continue
        if tok == "(ignore_errors=no)":
            require(bool(files), "systemd.invalid_environment_file")
            continue
        bare = tok[1:] if tok.startswith("-") else tok
        require(
            bare.startswith("/")
            and "\x00" not in tok
            and ".." not in PurePosixPath(bare).parts,
            "systemd.invalid_environment_file",
        )
        files.append(tok)
    return files


def parse_systemd_unit_show(text, *, fallback_unit=None):
    """Parse ANSI-stripped `systemctl --user show` output into runtime state + recreation fields."""
    props = {}
    for line in sanitize_log_lines(text):
        stripped = line.strip()
        if not stripped:
            continue
        key, sep, val = stripped.partition("=")
        if not sep:
            continue
        props.setdefault(key.strip(), []).append(val)

    unit_raw = props.get("Id", [""])[-1].strip() or fallback_unit
    unit_service = normalize_systemd_unit_name(unit_raw)
    load_state = props.get("LoadState", [""])[-1].strip() or "unknown"
    active_state = props.get("ActiveState", [""])[-1].strip() or "unknown"
    sub_state = props.get("SubState", [""])[-1].strip() or "unknown"
    pid_raw = props.get("MainPID", ["0"])[-1].strip() or "0"
    require(pid_raw.isdigit(), "systemd.invalid_main_pid")
    main_pid = int(pid_raw)
    transient = props.get("Transient", [""])[-1].strip().lower() == "yes"
    collect_mode = props.get("CollectMode", [""])[-1].strip()
    collect = (collect_mode == "inactive-or-failed") if collect_mode else True
    wd_raw = props.get("WorkingDirectory", [""])[-1].strip()
    working_directory = wd_raw or None
    desc_raw = props.get("Description", [""])[-1].strip()
    description = desc_raw if (desc_raw and desc_raw != unit_service) else None

    environment = []
    for raw_env in props.get("Environment", []):
        environment.extend(parse_systemd_environment(raw_env))
    environment_files = []
    for raw_ef in props.get("EnvironmentFiles", []):
        environment_files.extend(parse_systemd_environment_files(raw_ef))

    exec_blocks = [v for v in props.get("ExecStartEx", []) if v.strip()]
    if not exec_blocks:
        exec_blocks = [v for v in props.get("ExecStart", []) if v.strip()]
    require(len(exec_blocks) <= 1, "systemd.multiple_exec_start")
    exec_start = parse_systemd_exec_start(exec_blocks[0]) if exec_blocks else None

    extra_properties = []
    timeout_stop = props.get("TimeoutStopUSec", [""])[-1].strip()
    if timeout_stop and timeout_stop not in ("n/a", "(null)", "0"):
        extra_properties.append(f"TimeoutStopSec={timeout_stop}")

    return {
        "unit": unit_service,
        "load_state": load_state,
        "active_state": active_state,
        "sub_state": sub_state,
        "main_pid": main_pid,
        "transient": transient,
        "collect_mode": collect_mode,
        "collect": collect,
        "working_directory": working_directory,
        "environment": environment,
        "environment_files": environment_files,
        "exec_start": exec_start,
        "description": description,
        "properties": extra_properties,
    }


def check_systemd_unit_spec(spec, *, expected_unit=None):
    """Validate and normalize a transient systemd user service recreation spec."""
    require(type(spec) is dict, "systemd.spec_shape")
    required_keys = {"unit", "exec_start"}
    optional_keys = {
        "working_directory", "environment", "environment_files",
        "collect", "transient", "description", "properties",
    }
    require(required_keys <= set(spec) <= (required_keys | optional_keys), "systemd.spec_shape")

    unit_service = normalize_systemd_unit_name(spec["unit"])
    if expected_unit is not None:
        require(unit_service == normalize_systemd_unit_name(expected_unit), "systemd.unit_mismatch")

    exec_start = spec["exec_start"]
    require(
        type(exec_start) is list
        and bool(exec_start)
        and all(type(tok) is str and "\x00" not in tok for tok in exec_start)
        and exec_start[0].startswith("/")
        and not exec_start[0].startswith("-")
        and ".." not in PurePosixPath(exec_start[0]).parts,
        "systemd.invalid_exec_start",
    )

    wd = spec.get("working_directory")
    if wd is not None:
        require(
            type(wd) is str
            and wd.startswith("/")
            and "\x00" not in wd
            and ".." not in PurePosixPath(wd).parts,
            "systemd.invalid_working_directory",
        )

    raw_env = spec.get("environment", [])
    env_list = []
    if type(raw_env) is dict:
        for k, v in raw_env.items():
            require(
                type(k) is str and type(v) is str
                and SYSTEMD_ENV_NAME_RE.fullmatch(k) is not None
                and "\x00" not in k and "\x00" not in v,
                "systemd.invalid_environment",
            )
            env_list.append(f"{k}={v}")
    elif type(raw_env) is list:
        for item in raw_env:
            require(type(item) is str and "\x00" not in item, "systemd.invalid_environment")
            k, sep, _v = item.partition("=")
            require(sep == "=" and SYSTEMD_ENV_NAME_RE.fullmatch(k) is not None, "systemd.invalid_environment")
            env_list.append(item)
    else:
        raise Blocked("systemd.invalid_environment")

    raw_ef = spec.get("environment_files", [])
    require(type(raw_ef) is list, "systemd.invalid_environment_file")
    ef_list = []
    for item in raw_ef:
        require(type(item) is str and "\x00" not in item, "systemd.invalid_environment_file")
        bare = item[1:] if item.startswith("-") else item
        require(
            bare.startswith("/") and ".." not in PurePosixPath(bare).parts,
            "systemd.invalid_environment_file",
        )
        ef_list.append(item)

    collect = spec.get("collect", True)
    require(type(collect) is bool, "systemd.spec_shape")
    transient = spec.get("transient", True)
    require(type(transient) is bool, "systemd.spec_shape")

    desc = spec.get("description")
    if desc is not None:
        require(
            type(desc) is str
            and bool(desc.strip())
            and "\x00" not in desc
            and "\n" not in desc
            and "\r" not in desc,
            "systemd.invalid_description",
        )
        desc = strip_ansi(desc).strip()

    raw_props = spec.get("properties", [])
    prop_list = []
    if type(raw_props) is dict:
        for k, v in raw_props.items():
            require(
                type(k) is str and type(v) is str
                and SYSTEMD_PROP_NAME_RE.fullmatch(k) is not None
                and "\x00" not in v and "\n" not in v and "\r" not in v,
                "systemd.invalid_property",
            )
            prop_list.append(f"{k}={v}")
    elif type(raw_props) is list:
        for item in raw_props:
            require(
                type(item) is str and "\x00" not in item and "\n" not in item and "\r" not in item,
                "systemd.invalid_property",
            )
            k, sep, _v = item.partition("=")
            require(sep == "=" and SYSTEMD_PROP_NAME_RE.fullmatch(k) is not None, "systemd.invalid_property")
            prop_list.append(item)
    else:
        raise Blocked("systemd.invalid_property")

    return {
        "unit": unit_service,
        "exec_start": list(exec_start),
        "working_directory": wd,
        "environment": env_list,
        "environment_files": ef_list,
        "collect": collect,
        "transient": transient,
        "description": desc,
        "properties": prop_list,
    }


def build_systemd_run_argv(spec):
    """Build an explicit shell-free `systemd-run --user` argv preserving unit, ExecStart, cwd, env, and properties."""
    clean = check_systemd_unit_spec(spec)
    cmd = ["systemd-run", "--user", f"--unit={systemd_unit_base_name(clean['unit'])}"]
    if clean["collect"]:
        cmd.append("--collect")
    if clean["description"] is not None:
        cmd.append(f"--description={clean['description']}")
    if clean["working_directory"] is not None:
        cmd.append(f"--working-directory={clean['working_directory']}")
    for env_entry in clean["environment"]:
        cmd.append(f"--setenv={env_entry}")
    for env_file in clean["environment_files"]:
        cmd.append(f"--property=EnvironmentFile={env_file}")
    for prop in clean["properties"]:
        cmd.append(f"--property={prop}")
    cmd.append("--")
    cmd.extend(clean["exec_start"])
    return cmd


def _default_systemd_runner(argv, *, timeout=25):
    proc = subprocess.run(
        list(argv),
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
        shell=False,
        check=False,
    )
    return proc.returncode, proc.stdout, proc.stderr


def _run_systemd_cmd(argv, *, runner=None, timeout=25):
    """Run ONLY explicit `systemctl --user` or `systemd-run --user` commands without shell."""
    require(
        type(argv) is list
        and len(argv) >= 2
        and argv[0] in ("systemctl", "systemd-run")
        and argv[1] == "--user"
        and all(type(tok) is str and "\x00" not in tok for tok in argv),
        "systemd.invalid_command",
    )
    fn = _default_systemd_runner if runner is None else runner
    try:
        try:
            res = fn(list(argv), timeout=timeout)
        except TypeError:
            res = fn(list(argv))
    except subprocess.TimeoutExpired as exc:
        raise Blocked("systemd.command_timeout", details={"command": list(argv)}) from exc
    except OSError as exc:
        raise Blocked("systemd.command_os_error", details={"command": list(argv), "error": str(exc)}) from exc

    if hasattr(res, "returncode"):
        rc, out, err = res.returncode, getattr(res, "stdout", ""), getattr(res, "stderr", "")
    else:
        require(isinstance(res, tuple) and len(res) == 3, "systemd.invalid_runner_result")
        rc, out, err = res
    require(type(rc) is int, "systemd.invalid_runner_result")
    out_s = strip_ansi(out.decode("utf-8", errors="replace") if isinstance(out, bytes) else (out or ""))
    err_s = strip_ansi(err.decode("utf-8", errors="replace") if isinstance(err, bytes) else (err or ""))
    return rc, out_s, err_s


def query_systemd_unit_state(unit, *, runner=None, timeout=15):
    """Query live `LoadState`/`ActiveState`/`SubState`/`MainPID`/`Transient` of a user service."""
    unit_service = normalize_systemd_unit_name(unit)
    cmd = [
        "systemctl", "--user", "show", unit_service,
        "--property=Id,LoadState,ActiveState,SubState,MainPID,Transient,CollectMode",
    ]
    rc, out, err = _run_systemd_cmd(cmd, runner=runner, timeout=timeout)
    if rc == 5:
        return {
            "unit": unit_service,
            "load_state": "not-found",
            "active_state": "inactive",
            "sub_state": "dead",
            "main_pid": 0,
            "transient": False,
            "collect_mode": "",
        }
    if rc != 0:
        raise Blocked(
            f"systemd.show_failed_rc_{rc}",
            details={"unit": unit_service, "rc": rc, "stderr": err.strip()},
        )
    parsed = parse_systemd_unit_show(out, fallback_unit=unit_service)
    return {
        "unit": parsed["unit"],
        "load_state": parsed["load_state"],
        "active_state": parsed["active_state"],
        "sub_state": parsed["sub_state"],
        "main_pid": parsed["main_pid"],
        "transient": parsed["transient"],
        "collect_mode": parsed["collect_mode"],
    }


def capture_systemd_unit_spec(unit, *, runner=None, timeout=15):
    """Capture a live user service's ExecStart, WorkingDirectory, Environment, and properties before stopping it."""
    unit_service = normalize_systemd_unit_name(unit)
    cmd = [
        "systemctl", "--user", "show", unit_service,
        "--property=" + ",".join(SYSTEMD_SHOW_PROPERTIES),
    ]
    rc, out, err = _run_systemd_cmd(cmd, runner=runner, timeout=timeout)
    if rc == 5:
        raise Blocked("systemd.unit_not_found", details={"unit": unit_service})
    if rc != 0:
        raise Blocked(
            f"systemd.show_failed_rc_{rc}",
            details={"unit": unit_service, "rc": rc, "stderr": err.strip()},
        )
    parsed = parse_systemd_unit_show(out, fallback_unit=unit_service)
    if parsed["load_state"] == "not-found":
        raise Blocked("systemd.unit_not_found", details={"unit": unit_service})
    if not parsed["exec_start"]:
        raise Blocked("systemd.missing_exec_start", details={"unit": unit_service})
    return check_systemd_unit_spec(
        {
            "unit": parsed["unit"],
            "exec_start": parsed["exec_start"],
            "working_directory": parsed["working_directory"],
            "environment": parsed["environment"],
            "environment_files": parsed["environment_files"],
            "collect": parsed["collect"],
            "transient": parsed["transient"],
            "description": parsed["description"],
            "properties": parsed["properties"],
        },
        expected_unit=unit_service,
    )


def stop_systemd_unit(
    unit,
    *,
    runner=None,
    timeout=25,
    wait_timeout=15.0,
    poll_interval=0.25,
    sleep_fn=time.sleep,
    monotonic_fn=time.monotonic,
    is_process_alive=None,
):
    """Idempotently stop a systemd user unit (tolerating rc=5 if already unloaded) and wait until fully exited."""
    unit_service = normalize_systemd_unit_name(unit)
    rc, _out, err = _run_systemd_cmd(["systemctl", "--user", "stop", unit_service], runner=runner, timeout=timeout)
    if rc not in (0, 5):
        raise Blocked(
            f"systemd.stop_failed_rc_{rc}",
            details={"unit": unit_service, "stop_rc": rc, "stderr": err.strip()},
        )
    deadline = monotonic_fn() + wait_timeout
    while True:
        state = query_systemd_unit_state(unit_service, runner=runner, timeout=timeout)
        unit_stopped = (
            state["load_state"] == "not-found"
            or (state["active_state"] in ("inactive", "failed") and state["main_pid"] == 0)
        )
        proc_alive = bool(is_process_alive()) if is_process_alive is not None else False
        if unit_stopped and not proc_alive:
            return {
                "unit": unit_service,
                "stop_rc": rc,
                "stopped": True,
                "unloaded": state["load_state"] == "not-found",
                "load_state": state["load_state"],
                "active_state": state["active_state"],
                "main_pid": state["main_pid"],
            }
        if monotonic_fn() >= deadline:
            raise Blocked(
                "systemd.stop_timeout",
                details={
                    "unit": unit_service,
                    "stop_rc": rc,
                    "state": state,
                    "process_alive": proc_alive,
                },
            )
        sleep_fn(poll_interval)


def start_or_recreate_systemd_unit(
    unit_spec,
    *,
    force_recreate=False,
    verify_active=True,
    runner=None,
    timeout=25,
    wait_timeout=15.0,
    poll_interval=0.25,
    sleep_fn=time.sleep,
    monotonic_fn=time.monotonic,
    is_process_alive=None,
):
    """Idempotently start a user unit or recreate an unloaded `--collect` transient unit via `systemd-run --user`."""
    spec = check_systemd_unit_spec(unit_spec)
    unit_service = spec["unit"]
    state = query_systemd_unit_state(unit_service, runner=runner, timeout=timeout)
    actions = []

    if force_recreate and state["load_state"] != "not-found" and state["active_state"] not in ("inactive", "failed"):
        stop_systemd_unit(
            unit_service,
            runner=runner,
            timeout=timeout,
            wait_timeout=wait_timeout,
            poll_interval=poll_interval,
            sleep_fn=sleep_fn,
            monotonic_fn=monotonic_fn,
            is_process_alive=is_process_alive,
        )
        actions.append("stop")
        state = query_systemd_unit_state(unit_service, runner=runner, timeout=timeout)

    if state["load_state"] != "not-found" and state["active_state"] == "failed":
        rf_rc, _rf_out, rf_err = _run_systemd_cmd(
            ["systemctl", "--user", "reset-failed", unit_service],
            runner=runner,
            timeout=timeout,
        )
        if rf_rc not in (0, 5):
            raise Blocked(
                f"systemd.reset_failed_rc_{rf_rc}",
                details={"unit": unit_service, "rc": rf_rc, "stderr": rf_err.strip()},
            )
        actions.append("reset-failed")
        state = query_systemd_unit_state(unit_service, runner=runner, timeout=timeout)

    command = None
    recreated = False
    method = None
    restart_rc = None

    if state["load_state"] == "not-found":
        command = build_systemd_run_argv(spec)
        rc, _out, err = _run_systemd_cmd(command, runner=runner, timeout=timeout)
        actions.append("systemd-run")
        restart_rc = rc
        method = "systemd-run"
        recreated = True
        if rc != 0:
            raise Blocked(
                f"systemd.recreate_failed_rc_{rc}",
                details={
                    "unit": unit_service,
                    "restart_rc": rc,
                    "method": method,
                    "command": command,
                    "stderr": err.strip(),
                },
            )
    elif state["load_state"] == "loaded" and state["active_state"] in ("active", "activating", "reloading"):
        restart_rc = 0
        method = "already-active"
        recreated = False
        actions.append("already-active")
    elif state["load_state"] == "loaded" and state["active_state"] == "inactive":
        start_cmd = ["systemctl", "--user", "start", unit_service]
        rc, _out, err = _run_systemd_cmd(start_cmd, runner=runner, timeout=timeout)
        actions.append("systemctl-start")
        if rc == 5:
            # Transient unit was collected between `show` and `start`: fall back to `systemd-run --user`.
            command = build_systemd_run_argv(spec)
            rc2, _out2, err2 = _run_systemd_cmd(command, runner=runner, timeout=timeout)
            actions.append("systemd-run")
            restart_rc = rc2
            method = "systemd-run"
            recreated = True
            if rc2 != 0:
                raise Blocked(
                    f"systemd.recreate_failed_rc_{rc2}",
                    details={
                        "unit": unit_service,
                        "restart_rc": rc2,
                        "method": method,
                        "command": command,
                        "stderr": err2.strip(),
                    },
                )
        elif rc == 0:
            command = start_cmd
            restart_rc = 0
            method = "systemctl-start"
            recreated = False
        else:
            raise Blocked(
                f"systemd.start_failed_rc_{rc}",
                details={
                    "unit": unit_service,
                    "restart_rc": rc,
                    "method": "systemctl-start",
                    "command": start_cmd,
                    "stderr": err.strip(),
                },
            )
    else:
        raise Blocked(
            f"systemd.unexpected_load_state_{state['load_state']}",
            details={"unit": unit_service, "state": state},
        )

    post_state = state
    if verify_active:
        deadline = monotonic_fn() + wait_timeout
        while True:
            post_state = query_systemd_unit_state(unit_service, runner=runner, timeout=timeout)
            if post_state["load_state"] == "loaded" and post_state["active_state"] == "active":
                break
            if post_state["active_state"] == "failed" or post_state["load_state"] == "not-found":
                raise Blocked(
                    "systemd.unit_not_active",
                    details={
                        "unit": unit_service,
                        "restart_rc": restart_rc,
                        "method": method,
                        "state": post_state,
                    },
                )
            if monotonic_fn() >= deadline:
                raise Blocked(
                    "systemd.start_timeout",
                    details={
                        "unit": unit_service,
                        "restart_rc": restart_rc,
                        "method": method,
                        "state": post_state,
                    },
                )
            sleep_fn(poll_interval)

    return {
        "ok": True,
        "unit": unit_service,
        "restart_rc": restart_rc,
        "method": method,
        "recreated": recreated,
        "actions": actions,
        "command": command,
        "spec": spec,
        "state": post_state,
    }


def restart_systemd_unit(
    unit,
    *,
    unit_spec=None,
    always_recreate_transient=True,
    verify_active=True,
    runner=None,
    timeout=25,
    wait_timeout=15.0,
    poll_interval=0.25,
    sleep_fn=time.sleep,
    monotonic_fn=time.monotonic,
    is_process_alive=None,
):
    """Stop and idempotently restart/recreate a user unit (never failing with rc=5 on `--collect` unload)."""
    unit_service = normalize_systemd_unit_name(unit)
    if unit_spec is None:
        spec = capture_systemd_unit_spec(unit_service, runner=runner, timeout=timeout)
    else:
        spec = check_systemd_unit_spec(unit_spec, expected_unit=unit_service)

    stop_info = stop_systemd_unit(
        unit_service,
        runner=runner,
        timeout=timeout,
        wait_timeout=wait_timeout,
        poll_interval=poll_interval,
        sleep_fn=sleep_fn,
        monotonic_fn=monotonic_fn,
        is_process_alive=is_process_alive,
    )
    start_info = start_or_recreate_systemd_unit(
        spec,
        force_recreate=bool(always_recreate_transient and spec["transient"]),
        verify_active=verify_active,
        runner=runner,
        timeout=timeout,
        wait_timeout=wait_timeout,
        poll_interval=poll_interval,
        sleep_fn=sleep_fn,
        monotonic_fn=monotonic_fn,
        is_process_alive=is_process_alive,
    )
    return {
        "ok": True,
        "unit": unit_service,
        "restart_rc": start_info["restart_rc"],
        "recreated": start_info["recreated"],
        "method": start_info["method"],
        "stop": stop_info,
        "start": start_info,
        "spec": spec,
    }


def _resolve_non_symlink_regular_file(path, *, must_exist=True):
    """Validate absolute local path and forbid symlink/reparse leaf while allowing OS ancestor symlinks (/home -> /var/home)."""
    p = Path(path)
    require(
        p.is_absolute()
        and ".." not in p.parts
        and (os.name != "nt" or not p.anchor.startswith("\\\\")),
        "backup.absolute_local_path",
    )
    require(bool(p.name) and p.name not in (".", ".."), "backup.path_kind")
    try:
        parent = p.parent.resolve(strict=True)
    except OSError as exc:
        raise Blocked("backup.missing_or_io") from exc
    target = parent / p.name
    try:
        st = target.lstat()
    except FileNotFoundError:
        if must_exist:
            raise Blocked("backup.missing_or_io") from None
        return target, None
    require(
        not (getattr(st, "st_file_attributes", 0) & 0x400)
        and stat.S_ISREG(st.st_mode),
        "backup.path_kind",
    )
    return target, st


def _read_pinned_regular_bytes(target, st, *, max_size=MAX_APP_RON_BYTES):
    """Read bounded regular file bytes without following symlinks and verify stat stability."""
    require(0 < st.st_size <= max_size, "artifact.size_out_of_bounds")
    before_stamp = file_stamp(st, path=target)
    fd = os.open(
        target,
        os.O_RDONLY | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0),
    )
    with os.fdopen(fd, "rb") as f:
        opened = os.fstat(fd)
        require(file_stamp(opened, fd=fd) == before_stamp, "artifact.changed_before_read")
        data = f.read(max_size + 1)
        require(len(data) == st.st_size and file_stamp(os.fstat(fd), fd=fd) == before_stamp,
                "artifact.changed_during_read")
    after = target.lstat()
    require(file_stamp(after, path=target) == before_stamp, "artifact.changed_after_read")
    return data, hashlib.sha256(data).hexdigest(), st


def seal_app_ron_backup(app_ron_path, backup_path, *, max_size=MAX_APP_RON_BYTES):
    """Seal an immutable O_CREAT|O_EXCL backup of `app.ron` in durable storage with readback verification."""
    src_target, src_st = _resolve_non_symlink_regular_file(app_ron_path, must_exist=True)
    bak_target, bak_st = _resolve_non_symlink_regular_file(backup_path, must_exist=False)
    require(bak_st is None, "backup.already_exists")
    require(bak_target != src_target, "backup.overlapping_roots")
    require(not volatile_backup_root(bak_target.parent), "backup.volatile_root")
    verified_backup_mount(bak_target.parent, bak_target.parent.lstat())

    data, baseline_sha, _ = _read_pinned_regular_bytes(src_target, src_st, max_size=max_size)
    try:
        with new_backup_file(bak_target) as out:
            written = out.write(data)
            require(written == len(data), "backup.short_write")
            out.flush()
            os.fsync(out.fileno())
    except FileExistsError as exc:
        raise Blocked("backup.already_exists") from exc
    sync_backup_directory(bak_target.parent)

    rb_target, rb_st = _resolve_non_symlink_regular_file(bak_target, must_exist=True)
    rb_data, rb_sha, _ = _read_pinned_regular_bytes(rb_target, rb_st, max_size=max_size)
    require(rb_data == data and rb_sha == baseline_sha, "backup.original_bytes_mismatch")
    mode_str = f"0o{stat.S_IMODE(src_st.st_mode):03o}"
    return {
        "app_ron_path": str(src_target),
        "backup_path": str(bak_target),
        "sha256": baseline_sha,
        "size": len(data),
        "mode": mode_str,
    }


def _parse_file_mode(mode, fallback):
    if mode is None:
        return fallback
    if type(mode) is int:
        require(0 <= mode <= 0o777, "restore.invalid_mode")
        return mode
    require(isinstance(mode, str) and MODE_RE.fullmatch(mode) is not None, "restore.invalid_mode")
    return int(mode, 8)


def restore_app_ron_from_backup(app_ron_path, backup_path, expected_sha256, *, mode=None, max_size=MAX_APP_RON_BYTES):
    """Restore `app.ron` byte-for-byte from its verified backup using atomic fsync+replace and readback verification."""
    require(sha(expected_sha256), "restore.invalid_expected_sha256")
    bak_target, bak_st = _resolve_non_symlink_regular_file(backup_path, must_exist=True)
    backup_bytes, backup_sha, _ = _read_pinned_regular_bytes(bak_target, bak_st, max_size=max_size)
    if backup_sha != expected_sha256:
        raise Blocked(
            "restore.app_ron_backup_corrupt",
            details={
                "backup_path": str(bak_target),
                "expected_sha256": expected_sha256,
                "actual_sha256": backup_sha,
                "app_ron_sha_match": False,
            },
        )

    dst_target, dst_st = _resolve_non_symlink_regular_file(app_ron_path, must_exist=False)
    require(dst_target != bak_target, "restore.app_ron_overlapping_backup")
    fallback_mode = stat.S_IMODE(dst_st.st_mode) if dst_st is not None else 0o644
    target_mode = _parse_file_mode(mode, fallback_mode)

    tmp = dst_target.parent / f".{dst_target.name}.restore.{os.getpid()}.{secrets.token_hex(6)}.tmp"
    try:
        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_BINARY", 0), 0o600)
        with os.fdopen(fd, "wb") as out:
            written = out.write(backup_bytes)
            require(written == len(backup_bytes), "backup.short_write")
            out.flush()
            os.fsync(out.fileno())
        if os.name != "nt":
            os.chmod(tmp, target_mode)
        os.replace(tmp, dst_target)
        sync_backup_directory(dst_target.parent)
    except BaseException:
        try:
            if tmp.exists():
                tmp.unlink()
        except OSError:
            pass
        raise

    rb_target, rb_st = _resolve_non_symlink_regular_file(dst_target, must_exist=True)
    rb_bytes, rb_sha, _ = _read_pinned_regular_bytes(rb_target, rb_st, max_size=max_size)
    if rb_bytes != backup_bytes or rb_sha != expected_sha256:
        raise Blocked(
            "restore.app_ron_write_mismatch",
            details={
                "app_ron_path": str(rb_target),
                "expected_sha256": expected_sha256,
                "actual_sha256": rb_sha,
                "app_ron_sha_match": False,
            },
        )
    return {
        "app_ron_path": str(rb_target),
        "backup_path": str(bak_target),
        "expected_sha256": expected_sha256,
        "restored_sha256": rb_sha,
        "size": len(backup_bytes),
        "app_ron_sha_match": True,
    }


def verify_app_ron_sha256(app_ron_path, expected_sha256, *, max_size=MAX_APP_RON_BYTES, raise_on_mismatch=True):
    """Verify current `app.ron` SHA-256 against the pre-run baseline; fails loudly by default on mismatch."""
    require(sha(expected_sha256), "restore.invalid_expected_sha256")
    target, st = _resolve_non_symlink_regular_file(app_ron_path, must_exist=True)
    data, actual_sha, _ = _read_pinned_regular_bytes(target, st, max_size=max_size)
    matched = actual_sha == expected_sha256
    result = {
        "app_ron_path": str(target),
        "expected_sha256": expected_sha256,
        "actual_sha256": actual_sha,
        "size": len(data),
        "app_ron_sha_match": matched,
    }
    if not matched and raise_on_mismatch:
        raise Blocked("restore.app_ron_sha_mismatch", details=result)
    return result


def restore_aurora_and_app_ron(
    unit,
    *,
    unit_spec=None,
    app_ron_path=None,
    app_ron_backup_path=None,
    app_ron_baseline_sha256=None,
    app_ron_mode=None,
    post_stop_restore=None,
    post_start_wait=None,
    always_recreate_transient=True,
    verify_active=True,
    runner=None,
    timeout=25,
    wait_timeout=15.0,
    poll_interval=0.25,
    sleep_fn=time.sleep,
    monotonic_fn=time.monotonic,
    is_process_alive=None,
    cleanup_backup_root=None,
    cleanup_keep=DEFAULT_ROLLING_BACKUP_KEEP,
    cleanup_dry_run=False,
    cleanup_pinned_names=None,
    cleanup_logger=None,
):
    """Safe restore flow: stop Aurora -> restore `app.ron` byte-for-byte -> idempotent systemd-run start -> verify SHA-256."""
    unit_service = normalize_systemd_unit_name(unit)
    app_ron_args = (app_ron_path, app_ron_backup_path, app_ron_baseline_sha256)
    has_app_ron = any(x is not None for x in app_ron_args)
    if has_app_ron:
        require(all(x is not None for x in app_ron_args), "restore.app_ron_args_incomplete")
        require(sha(app_ron_baseline_sha256), "restore.invalid_expected_sha256")
        # Pre-verify backup integrity BEFORE stopping Aurora so a corrupt backup never leaves Aurora stopped.
        bak_target, bak_st = _resolve_non_symlink_regular_file(app_ron_backup_path, must_exist=True)
        _bak_bytes, bak_sha, _ = _read_pinned_regular_bytes(bak_target, bak_st)
        if bak_sha != app_ron_baseline_sha256:
            raise Blocked(
                "restore.app_ron_backup_corrupt",
                details={
                    "backup_path": str(bak_target),
                    "expected_sha256": app_ron_baseline_sha256,
                    "actual_sha256": bak_sha,
                    "app_ron_sha_match": False,
                },
            )

    if unit_spec is None:
        spec = capture_systemd_unit_spec(unit_service, runner=runner, timeout=timeout)
    else:
        spec = check_systemd_unit_spec(unit_spec, expected_unit=unit_service)

    events = []

    # 1. Stop Aurora FIRST so graceful shutdown writes to `app.ron` finish before restoration.
    events.append("stop_aurora")
    stop_info = stop_systemd_unit(
        unit_service,
        runner=runner,
        timeout=timeout,
        wait_timeout=wait_timeout,
        poll_interval=poll_interval,
        sleep_fn=sleep_fn,
        monotonic_fn=monotonic_fn,
        is_process_alive=is_process_alive,
    )

    # 2. Restore runner/aux files and `app.ron` byte-for-byte strictly AFTER Aurora has stopped.
    if post_stop_restore is not None:
        events.append("post_stop_restore")
        post_stop_restore()

    app_ron_restore = None
    if has_app_ron:
        events.append("restore_app_ron")
        app_ron_restore = restore_app_ron_from_backup(
            app_ron_path,
            app_ron_backup_path,
            app_ron_baseline_sha256,
            mode=app_ron_mode,
        )

    # 3. Idempotently start/recreate Aurora (using `systemd-run --user` when `--collect` unloaded the unit).
    events.append("start_aurora")
    start_info = start_or_recreate_systemd_unit(
        spec,
        force_recreate=bool(always_recreate_transient and spec["transient"]),
        verify_active=verify_active,
        runner=runner,
        timeout=timeout,
        wait_timeout=wait_timeout,
        poll_interval=poll_interval,
        sleep_fn=sleep_fn,
        monotonic_fn=monotonic_fn,
        is_process_alive=is_process_alive,
    )

    if post_start_wait is not None:
        events.append("post_start_wait")
        post_start_wait(start_info)

    # 4. Verify restored `app.ron` SHA-256 AFTER Aurora has restarted (fails loudly if mismatched).
    app_ron_verify = None
    if has_app_ron:
        events.append("verify_app_ron")
        app_ron_verify = verify_app_ron_sha256(
            app_ron_path,
            app_ron_baseline_sha256,
            raise_on_mismatch=True,
        )

    restoration = {
        "complete": True,
        "in_flight": False,
        "restart_rc": start_info["restart_rc"],
        "unit_recreated": start_info["recreated"],
        "unit_method": start_info["method"],
    }
    if app_ron_verify is not None:
        restoration["app_ron_sha_match"] = app_ron_verify["app_ron_sha_match"]
    check_restoration(restoration)

    backup_cleanup = None
    if cleanup_backup_root is not None:
        events.append("cleanup_backups")
        backup_cleanup = prune_rolling_qa_backups(
            cleanup_backup_root,
            keep=cleanup_keep,
            dry_run=cleanup_dry_run,
            pinned_names=cleanup_pinned_names,
            logger=cleanup_logger,
        )

    result = {
        "ok": True,
        "unit": unit_service,
        "events": events,
        "stop": stop_info,
        "start": start_info,
        "restart_rc": start_info["restart_rc"],
        "unit_recreated": start_info["recreated"],
        "unit_method": start_info["method"],
        "app_ron_restore": app_ron_restore,
        "app_ron": app_ron_verify,
        "app_ron_sha_match": app_ron_verify["app_ron_sha_match"] if app_ron_verify is not None else None,
        "restoration": restoration,
    }
    if backup_cleanup is not None:
        result["backup_cleanup"] = backup_cleanup
    return result


# ---------- Safe Rolling Backup Cleanup (~/.local/share/aurora-qa-backups/) ----------

def default_qa_backup_root(home=None):
    """Return the canonical durable QA backup root `~/.local/share/aurora-qa-backups`."""
    base = Path(home) if home is not None else Path.home()
    return base.joinpath(*DEFAULT_QA_BACKUP_ROOT_REL)


def matched_protected_backup_tokens(name):
    """Return all case-insensitive protected tokens (`s0`, `baseline`, `orig`, `qa-dsh45`) matched by `name`."""
    if not isinstance(name, str):
        return ()
    lowered = name.casefold()
    return tuple(tok for tok in PROTECTED_BACKUP_TOKENS if tok in lowered)


def is_protected_backup_name(name):
    """Return True if `name` contains any protected token (`s0`, `baseline`, `orig`, `qa-dsh45`, case-insensitive)."""
    return bool(matched_protected_backup_tokens(name))


def is_prunable_agy_backup_name(name):
    """Return True iff `name` is a safe single-segment `agy*` directory name with ZERO protected tokens."""
    if not isinstance(name, str) or not name or name in (".", ".."):
        return False
    if "/" in name or "\\" in name or "\x00" in name:
        return False
    if is_protected_backup_name(name):
        return False
    return name.startswith("agy")


def _is_link_or_reparse(st):
    return stat.S_ISLNK(st.st_mode) or bool(getattr(st, "st_file_attributes", 0) & 0x400)


def _is_within_root(path_obj, resolved_root):
    try:
        path_obj.relative_to(resolved_root)
        return True
    except ValueError:
        return False


def _format_bytes_human(num_bytes):
    value = float(max(0, int(num_bytes)))
    for unit in ("B", "KiB", "MiB", "GiB", "TiB"):
        if value < 1024.0 or unit == "TiB":
            return f"{int(value)} B" if unit == "B" else f"{value:.2f} {unit}"
        value /= 1024.0
    return f"{int(num_bytes)} B"


def _symlink_escapes_root(link_path, resolved_root):
    """Return (escapes: bool, target_str: str) without following the symlink to mutate anything."""
    try:
        raw_target = os.readlink(link_path)
    except OSError:
        # Unreadable symlink or Windows junction/reparse point: fail closed as escaping!
        return True, "<unreadable-reparse-point>"
    target_path = Path(raw_target)
    candidate = target_path if target_path.is_absolute() else (link_path.parent / target_path)
    try:
        resolved_target = candidate.resolve(strict=False)
    except OSError:
        return True, raw_target
    return (not _is_within_root(resolved_target, resolved_root)), raw_target


def _inspect_backup_dir_tree(dir_path, resolved_root):
    """Walk a backup dir without following symlinks, measuring bytes/files and flagging escaping links."""
    total_bytes = 0
    file_count = 0
    escaping_links = []
    stack = [dir_path]
    while stack:
        current = stack.pop()
        cur_st = current.lstat()
        if _is_link_or_reparse(cur_st):
            escapes, raw_target = _symlink_escapes_root(current, resolved_root)
            if escapes:
                escaping_links.append({"path": str(current), "target": raw_target})
            continue
        if not stat.S_ISDIR(cur_st.st_mode):
            continue
        if not _is_within_root(current.resolve(strict=True), resolved_root):
            escaping_links.append({"path": str(current), "target": "<outside-backup-root>"})
            continue
        with os.scandir(current) as it:
            for entry in it:
                epath = current / entry.name
                est = entry.stat(follow_symlinks=False)
                if entry.is_symlink() or _is_link_or_reparse(est):
                    escapes, raw_target = _symlink_escapes_root(epath, resolved_root)
                    if escapes:
                        escaping_links.append({"path": str(epath), "target": raw_target})
                    else:
                        file_count += 1
                    continue
                if stat.S_ISDIR(est.st_mode):
                    stack.append(epath)
                else:
                    file_count += 1
                    if stat.S_ISREG(est.st_mode):
                        total_bytes += max(0, int(est.st_size))
    return total_bytes, file_count, escaping_links


def _safe_remove_dir_within_root(dir_path, resolved_root):
    """Bottom-up symlink-safe directory removal strictly confined inside `resolved_root`."""
    resolved_dir = dir_path.resolve(strict=True)
    require(
        resolved_dir != resolved_root and _is_within_root(resolved_dir, resolved_root),
        "backup_cleanup.escape_attempt",
    )
    root_st = dir_path.lstat()
    require(not _is_link_or_reparse(root_st) and stat.S_ISDIR(root_st.st_mode), "backup_cleanup.not_directory")

    # Gather directories top-down without following links, then remove files and rmdir bottom-up.
    order = []
    stack = [dir_path]
    while stack:
        current = stack.pop()
        cur_st = current.lstat()
        require(not _is_link_or_reparse(cur_st) and stat.S_ISDIR(cur_st.st_mode), "backup_cleanup.symlink_race")
        require(_is_within_root(current.resolve(strict=True), resolved_root), "backup_cleanup.escape_attempt")
        order.append(current)
        with os.scandir(current) as it:
            for entry in it:
                epath = current / entry.name
                est = entry.stat(follow_symlinks=False)
                if entry.is_symlink() or _is_link_or_reparse(est):
                    escapes, _raw = _symlink_escapes_root(epath, resolved_root)
                    require(not escapes, "backup_cleanup.escaping_symlink")
                    continue
                if stat.S_ISDIR(est.st_mode):
                    stack.append(epath)

    removed_files = 0
    for current in reversed(order):
        with os.scandir(current) as it:
            for entry in it:
                epath = current / entry.name
                est = entry.stat(follow_symlinks=False)
                if entry.is_symlink() or _is_link_or_reparse(est):
                    escapes, _raw = _symlink_escapes_root(epath, resolved_root)
                    require(not escapes, "backup_cleanup.escaping_symlink")
                    os.unlink(epath)
                    removed_files += 1
                    continue
                require(not stat.S_ISDIR(est.st_mode), "backup_cleanup.unexpected_subdir")
                try:
                    os.unlink(epath)
                except PermissionError:
                    if stat.S_ISREG(est.st_mode):
                        os.chmod(epath, 0o600)
                        os.unlink(epath)
                    else:
                        raise
                removed_files += 1
        try:
            os.rmdir(current)
        except PermissionError:
            os.chmod(current, 0o700)
            os.rmdir(current)
    return removed_files


def _emit_cleanup_logs(logger, lines):
    if logger is None:
        return
    if hasattr(logger, "info") and callable(logger.info):
        for line in lines:
            logger.info("%s", line)
    elif callable(logger):
        for line in lines:
            logger(line)


def prune_rolling_qa_backups(
    backup_root=None,
    *,
    keep=DEFAULT_ROLLING_BACKUP_KEEP,
    dry_run=False,
    pinned_names=None,
    logger=None,
):
    """Safely retain only the newest `keep` (default 2) `agy*` backup dirs under `~/.local/share/aurora-qa-backups/`.

    CRITICAL SAFETY INVARIANTS (NEVER VIOLATED):
      - NEVER delete any directory whose name contains (case-insensitive) `s0`, `baseline`, `orig`, or `qa-dsh45`.
      - NEVER delete any non-`agy*` directory or top-level regular file.
      - NEVER delete symlinks/reparse points or any directory containing symlinks escaping `backup_root`.
      - Handle missing or empty `backup_root` safely as a zero-error no-op.
    """
    require(type(keep) is int and keep >= 0, "backup_cleanup.invalid_keep")
    require(type(dry_run) is bool, "backup_cleanup.invalid_dry_run")
    raw_root = default_qa_backup_root() if backup_root is None else Path(backup_root).expanduser()
    require(
        ".." not in raw_root.parts and (os.name != "nt" or not raw_root.anchor.startswith("\\\\")),
        "backup_cleanup.unsafe_root",
    )

    pinned_set = set()
    if pinned_names is not None:
        for item in pinned_names:
            require(isinstance(item, str) and bool(item), "backup_cleanup.invalid_pinned_name")
            pinned_set.add(item)

    try:
        root_st = raw_root.lstat()
    except FileNotFoundError:
        log_lines = [
            strip_ansi(
                f"[backup-cleanup] root={raw_root} exists=False kept=0 pruned=0 preserved=0 freed=0 B (0 bytes)"
            )
        ]
        _emit_cleanup_logs(logger, log_lines)
        return {
            "ok": True,
            "backup_root": str(raw_root),
            "exists": False,
            "dry_run": dry_run,
            "keep": keep,
            "protected_tokens": list(PROTECTED_BACKUP_TOKENS),
            "kept": [],
            "pruned": [],
            "preserved": [],
            "errors": [],
            "freed_bytes": 0,
            "would_free_bytes": 0,
            "freed_human": "0 B",
            "kept_count": 0,
            "pruned_count": 0,
            "preserved_count": 0,
            "log_lines": log_lines,
        }

    require(not _is_link_or_reparse(root_st), "backup_cleanup.symlink_root")
    require(stat.S_ISDIR(root_st.st_mode), "backup_cleanup.not_directory")
    resolved_root = raw_root.resolve(strict=True)

    candidates = []
    preserved = []
    kept = []
    pruned = []
    errors = []
    log_lines = []

    with os.scandir(resolved_root) as it:
        entries = sorted(it, key=lambda e: e.name)

    for entry in entries:
        child = resolved_root / entry.name
        st = entry.stat(follow_symlinks=False)
        if entry.is_symlink() or _is_link_or_reparse(st):
            escapes, raw_target = _symlink_escapes_root(child, resolved_root)
            reason = "symlink_escape" if escapes else "symlink"
            preserved.append({
                "name": entry.name,
                "path": str(child),
                "reason": reason,
                "target": raw_target,
                "escapes_root": escapes,
            })
            if escapes:
                log_lines.append(
                    strip_ansi(f"[backup-cleanup] PRESERVED symlink escaping root: {child} -> {raw_target}")
                )
            continue

        if not stat.S_ISDIR(st.st_mode):
            preserved.append({"name": entry.name, "path": str(child), "reason": "not_directory"})
            continue

        if child.resolve(strict=True).parent != resolved_root:
            preserved.append({"name": entry.name, "path": str(child), "reason": "escapes_backup_root"})
            continue

        matched = matched_protected_backup_tokens(entry.name)
        if matched:
            preserved.append({
                "name": entry.name,
                "path": str(child),
                "reason": "protected_pattern",
                "matched_tokens": list(matched),
            })
            continue

        if not is_prunable_agy_backup_name(entry.name):
            preserved.append({"name": entry.name, "path": str(child), "reason": "non_agy"})
            continue

        if entry.name in pinned_set:
            preserved.append({"name": entry.name, "path": str(child), "reason": "pinned"})
            continue

        candidates.append((st.st_mtime_ns, entry.name, child))

    # Retain the newest `keep` agy* directories (newest mtime_ns first; name descending tie-breaker).
    candidates.sort(key=lambda item: (item[0], item[1]), reverse=True)
    to_keep = candidates[:keep]
    to_prune = candidates[keep:]

    for mtime_ns, name, child in to_keep:
        size_bytes, file_count, _esc = _inspect_backup_dir_tree(child, resolved_root)
        kept.append({
            "name": name,
            "path": str(child),
            "mtime_ns": mtime_ns,
            "size_bytes": size_bytes,
            "files": file_count,
        })

    total_freed_bytes = 0
    total_would_free_bytes = 0
    for mtime_ns, name, child in to_prune:
        # Defense-in-depth re-check of name safety invariants before inspecting or touching disk.
        if not is_prunable_agy_backup_name(name):
            preserved.append({"name": name, "path": str(child), "reason": "protected_recheck"})
            continue
        size_bytes, file_count, escaping_links = _inspect_backup_dir_tree(child, resolved_root)
        if escaping_links:
            preserved.append({
                "name": name,
                "path": str(child),
                "reason": "contains_escaping_symlink",
                "escaping_links": escaping_links,
            })
            log_lines.append(
                strip_ansi(
                    f"[backup-cleanup] SKIPPED {child} (contains_escaping_symlink: "
                    f"{escaping_links[0]['path']} -> {escaping_links[0]['target']})"
                )
            )
            continue

        if dry_run:
            total_would_free_bytes += size_bytes
            pruned.append({
                "name": name,
                "path": str(child),
                "mtime_ns": mtime_ns,
                "freed_bytes": 0,
                "would_free_bytes": size_bytes,
                "files_removed": 0,
                "would_remove_files": file_count,
                "dry_run": True,
            })
            log_lines.append(
                strip_ansi(
                    f"[backup-cleanup] dry-run would prune {child} "
                    f"({_format_bytes_human(size_bytes)}, {file_count} files)"
                )
            )
            continue

        try:
            removed_files = _safe_remove_dir_within_root(child, resolved_root)
        except (Blocked, OSError) as exc:
            err_msg = str(exc)
            errors.append({"name": name, "path": str(child), "error": err_msg})
            log_lines.append(strip_ansi(f"[backup-cleanup] ERROR pruning {child}: {err_msg}"))
            continue

        total_freed_bytes += size_bytes
        pruned.append({
            "name": name,
            "path": str(child),
            "mtime_ns": mtime_ns,
            "freed_bytes": size_bytes,
            "freed_human": _format_bytes_human(size_bytes),
            "files_removed": removed_files,
            "dry_run": False,
        })
        log_lines.append(
            strip_ansi(
                f"[backup-cleanup] pruned {child} "
                f"(freed {_format_bytes_human(size_bytes)}, {removed_files} files)"
            )
        )

    effective_freed = total_would_free_bytes if dry_run else total_freed_bytes
    log_lines.append(
        strip_ansi(
            f"[backup-cleanup] root={resolved_root} kept={len(kept)} pruned={len(pruned)} "
            f"preserved={len(preserved)} errors={len(errors)} "
            f"freed={_format_bytes_human(total_freed_bytes)} ({total_freed_bytes} bytes) "
            f"dry_run={dry_run}"
        )
    )
    _emit_cleanup_logs(logger, log_lines)
    return {
        "ok": not errors,
        "backup_root": str(resolved_root),
        "exists": True,
        "dry_run": dry_run,
        "keep": keep,
        "protected_tokens": list(PROTECTED_BACKUP_TOKENS),
        "kept": kept,
        "pruned": pruned,
        "preserved": preserved,
        "errors": errors,
        "freed_bytes": total_freed_bytes,
        "would_free_bytes": total_would_free_bytes if dry_run else total_freed_bytes,
        "freed_human": _format_bytes_human(effective_freed),
        "kept_count": len(kept),
        "pruned_count": len(pruned),
        "preserved_count": len(preserved),
        "log_lines": log_lines,
    }


def no_duplicates(pairs):
    out = {}
    for k, v in pairs:
        require(k not in out, "input.duplicate_key")
        out[k] = v
    return out


def regular_bytes(path, limit):
    p = Path(path)
    s = p.lstat()
    require(
        stat.S_ISREG(s.st_mode) and not (getattr(s, "st_file_attributes", 0) & 0x400)
        and 0 < s.st_size <= limit,
        "input.not_bounded_regular_file",
    )
    with p.open("rb") as f:
        opened = os.fstat(f.fileno())
        require(
            stat.S_ISREG(opened.st_mode) and os.path.samestat(s, opened) and 0 < opened.st_size <= limit,
            "input.changed_or_unbounded",
        )
        data = f.read(limit + 1)
    require(0 < len(data) <= limit, "input.size")
    return data


def reject_constant(_value):
    raise Blocked("input.nonfinite_number")


def load(path, limit=MAX_JSON):
    return json.loads(
        regular_bytes(path, limit).decode("utf-8-sig"),
        object_pairs_hook=no_duplicates,
        parse_constant=reject_constant,
    )


def main(argv=None):
    cli = argparse.ArgumentParser(description=__doc__)
    sub = cli.add_subparsers(dest="command", required=True)
    sub.add_parser("plan", help="print the evergreen S0-QA checklist")
    w = sub.add_parser("workflow", help="print the data-only workflow map")
    w.add_argument("--plan", required=True)
    ex = sub.add_parser("example", help="print synthetic schema example JSON")
    ex.add_argument("--baseline-wave", default=DEFAULT_LATEST_VERIFIED_WAVE)
    ex.add_argument("--candidate-wave", default="wave111")
    h = sub.add_parser("check-helper", help="dynamically inspect a helper file without importing it")
    h.add_argument("file")
    h.add_argument("--expected-sha256", default=None, help="optional explicit SHA-256 pin")
    v = sub.add_parser("validate", help="validate receipt against plan and durable backup store")
    v.add_argument("--plan", required=True)
    v.add_argument("--receipt", required=True)
    capture = sub.add_parser("backup-create", help="create immutable original-byte backup in private durable root")
    check = sub.add_parser("backup-check", help="read-only byte verification against backup store")
    check.add_argument("--phase", choices=("before", "restore-guard", "restored"), required=True)
    for parser in (capture, check, v):
        parser.add_argument("--inventory", required=True)
        parser.add_argument("--source-root", required=True)
        parser.add_argument("--backup-root", required=True)
        if parser is not v:
            parser.add_argument("--plan", required=True)
    p = sub.add_parser("plan-digest", help="print canonical plan SHA-256")
    p.add_argument("file")
    inv = sub.add_parser("inventory-digest", help="print canonical inventory SHA-256")
    inv.add_argument("file")
    d = sub.add_parser("rehearse", help="run in-memory lifecycle rehearsal")
    d.add_argument("--fault", choices=FAULTS, default="none")
    d.add_argument("--baseline-wave", default=DEFAULT_LATEST_VERIFIED_WAVE)
    d.add_argument("--candidate-wave", default="wave111")
    rw = sub.add_parser("resolve-baseline-wave", help="resolve rolling latest_verified_wave / previous_verified_wave")
    rw.add_argument("--baseline-wave", default=None)
    rw.add_argument("--running-exe", default=None)
    rw.add_argument("--staged-dir", default=None, help="deprecated: staged files are not verification; always HOLD")
    rw.add_argument("--verified-receipt", default=None, help="reviewed odin3-rolling-wave-v1 receipt")
    rw.add_argument("--verified-receipt-sha256", default=None, help="independent raw receipt SHA-256")
    so = sub.add_parser("check-sway-overlay", help="verify SW08 raw mapped-layer receipt against exact expected identity")
    so.add_argument("--receipt",required=True)
    so.add_argument("--expected",required=True)
    st = sub.add_parser("check-sway-tree", help="verify Sway GET_TREE workspace 1 stacking and 1920px non-split invariant")
    st.add_argument("file")
    st.add_argument("--expected-width", type=int, default=DEFAULT_SCREEN_WIDTH)
    st.add_argument("--require-visible-game", action="store_true")
    sa = sub.add_parser("strip-ansi", help="strip ANSI escape sequences from a text file")
    sa.add_argument("file")
    vm = sub.add_parser("verify-manifests", help="verify 704 VDF / 4085 userdata / 421 saves manifests")
    vm.add_argument("--vdf", required=True)
    vm.add_argument("--userdata", required=True)
    vm.add_argument("--saves", required=True)
    vm.add_argument("--boot", default=None)
    vm.add_argument("--vdf-count", type=int, default=CANONICAL_VDF_COUNT)
    vm.add_argument("--userdata-count", type=int, default=CANONICAL_USERDATA_COUNT)
    vm.add_argument("--saves-count", type=int, default=CANONICAL_SAVES_COUNT)
    vm.add_argument("--boot-count", type=int, default=CANONICAL_BOOT_COUNT)
    vm.add_argument("--root-dir", default=None)
    ar = sub.add_parser("audit-redlines", help="audit S0-QA redlines and print <=15-line summary")
    ar.add_argument("--before-identity", required=True)
    ar.add_argument("--after-identity", required=True)
    ar.add_argument("--vdf", required=True)
    ar.add_argument("--userdata", required=True)
    ar.add_argument("--saves", required=True)
    ar.add_argument("--boot", default=None)
    ar.add_argument("--vdf-count", type=int, default=CANONICAL_VDF_COUNT)
    ar.add_argument("--userdata-count", type=int, default=CANONICAL_USERDATA_COUNT)
    ar.add_argument("--saves-count", type=int, default=CANONICAL_SAVES_COUNT)
    ar.add_argument("--boot-count", type=int, default=CANONICAL_BOOT_COUNT)
    ar.add_argument("--root-dir", default=None)
    ar.add_argument("--kernel-before", required=True)
    ar.add_argument("--kernel-after", required=True)
    ar.add_argument("--sway-pids", default=None)
    ar.add_argument("--app-ron-before-sha", default=None)
    ar.add_argument("--app-ron-after-sha", default=None)
    ar.add_argument("--app-ron", default=None, help="live app.ron path to hash as post-run SHA")
    ar.add_argument("--restart-rc", type=int, default=None)
    ar.add_argument("--dsi-refresh-mhz", type=int, default=None)
    ar.add_argument("--fs-guard", type=int, default=None)
    ar.add_argument("--sway-tree", default=None, help="optional Sway GET_TREE JSON file to enforce stacking non-split invariant")
    ar.add_argument("--require-visible-game", action="store_true")
    ar.add_argument("--baseline-wave", default=None, help="rolling previous_verified_wave for monotonic promotion decision")
    ar.add_argument("--candidate-wave", default=None, help="candidate waveN for monotonic promotion decision")
    ar.add_argument("--json", action="store_true", dest="as_json")
    cu = sub.add_parser("capture-unit", help="capture live systemd --user unit spec JSON before stopping")
    cu.add_argument("--unit", default=DEFAULT_AURORA_UNIT)
    ba = sub.add_parser("backup-app-ron", help="seal immutable O_CREAT|O_EXCL backup of app.ron in durable storage")
    ba.add_argument("--app-ron", required=True)
    ba.add_argument("--backup", required=True)
    ru = sub.add_parser(
        "restore-unit",
        help="stop Aurora -> restore app.ron exact bytes -> idempotent systemd-run recreate -> verify SHA-256",
    )
    ru.add_argument("--unit", default=DEFAULT_AURORA_UNIT)
    ru.add_argument("--unit-spec", default=None, help="optional saved capture-unit JSON file")
    ru.add_argument("--app-ron", default=None)
    ru.add_argument("--app-ron-backup", default=None)
    ru.add_argument("--app-ron-sha256", default=None)
    ru.add_argument("--no-always-recreate", action="store_true")
    ru.add_argument("--no-verify-active", action="store_true")
    ru.add_argument("--cleanup-backup-root", default=None, help="optional rolling backup root to prune after restore")
    ru.add_argument("--cleanup-keep", type=int, default=DEFAULT_ROLLING_BACKUP_KEEP)
    cb = sub.add_parser(
        "cleanup-backups",
        help="retain only newest 2 agy* dirs under ~/.local/share/aurora-qa-backups/ while preserving s0/baseline/orig/qa-dsh45",
    )
    cb.add_argument("--backup-root", default=None, help="defaults to ~/.local/share/aurora-qa-backups")
    cb.add_argument("--keep", type=int, default=DEFAULT_ROLLING_BACKUP_KEEP)
    cb.add_argument("--dry-run", action="store_true")
    cb.add_argument("--pin", action="append", default=None, help="directory name(s) to preserve in addition to protected tokens")
    cb.add_argument("--json", action="store_true", dest="as_json")

    a = cli.parse_args(argv)
    try:
        if a.command == "plan":
            for n, step in enumerate(STEPS, 1):
                print(f"{n:02d}. {step}")
            return 0
        if a.command == "workflow":
            print(json.dumps(workflow_plan(load(a.plan)), sort_keys=True))
            return 0
        if a.command == "example":
            print(json.dumps(example(baseline_wave=a.baseline_wave, candidate_wave=a.candidate_wave), sort_keys=True))
            return 0
        if a.command == "check-helper":
            info = inspect_helper(a.file, expected_sha256=a.expected_sha256)
            print(json.dumps(info, sort_keys=True))
            return 0
        if a.command == "plan-digest":
            plan = load(a.plan if hasattr(a, "plan") else a.file)
            check_plan(plan)
            print(digest(plan))
            return 0
        if a.command == "inventory-digest":
            print(digest(load(a.file, MAX_INVENTORY_JSON)))
            return 0
        if a.command == "strip-ansi":
            raw = regular_bytes(a.file, MAX_INVENTORY_JSON).decode("utf-8", errors="replace")
            sys.stdout.write(strip_ansi(raw))
            return 0
        if a.command == "rehearse":
            out = rehearse(a.fault, baseline_wave=a.baseline_wave, candidate_wave=a.candidate_wave)
            tag = "SYNTHETIC_OK" if out["ok"] else "SYNTHETIC_BLOCKED"
            print(
                f"{tag}: active={out['active']} rollback={out['rollback_triggered']} "
                f"events={','.join(out['events'])} errors={','.join(out['errors']) or 'none'}"
            )
            return 0 if out["ok"] else 2
        if a.command == "resolve-baseline-wave":
            require(a.staged_dir is None,"wave.staged_dir_not_verification")
            require(a.verified_receipt and sha(a.verified_receipt_sha256),"wave.verified_receipt_required")
            raw=regular_bytes(a.verified_receipt,MAX_INVENTORY_JSON)
            require(hashlib.sha256(raw).hexdigest()==a.verified_receipt_sha256,"wave.receipt_raw_sha")
            receipt=json.loads(raw.decode("utf-8"),object_pairs_hook=no_duplicates,parse_constant=reject_constant)
            info=detect_latest_verified_wave(baseline_wave=a.baseline_wave,running_exe=a.running_exe,
                verified_waves=verified_wave_names_from_receipt(receipt))
            print(json.dumps(info,sort_keys=True))
            return 0
        if a.command == "check-sway-overlay":
            gate=sw08_module()
            try:
                result=gate.verify_receipt(load(a.receipt,gate.MAX_RECEIPT),expected=load(a.expected))
            except gate.GateError as exc:
                raise Blocked(exc.code) from None
            except (TypeError,ValueError,KeyError,OverflowError,RecursionError):
                raise Blocked("sw08.invalid_receipt") from None
            print(json.dumps(result,sort_keys=True))
            return 0
        if a.command == "check-sway-tree":
            tree = load(a.file, MAX_INVENTORY_JSON)
            res = assert_stacking_no_split_screen(
                tree,
                expected_width=a.expected_width,
                require_visible_game=a.require_visible_game,
            )
            print(json.dumps(res, sort_keys=True))
            return 0
        if a.command == "verify-manifests":
            bundle = verify_manifest_bundle(
                {"vdf": a.vdf, "userdata": a.userdata, "saves": a.saves, **({"boot": a.boot} if a.boot else {})},
                expected_counts={
                    "vdf": a.vdf_count,
                    "userdata": a.userdata_count,
                    "saves": a.saves_count,
                    "boot": a.boot_count,
                },
                root_dir=a.root_dir,
            )
            print(json.dumps(bundle, sort_keys=True))
            return 0 if bundle["all_ok"] else 2
        if a.command == "audit-redlines":
            bundle = verify_manifest_bundle(
                {"vdf": a.vdf, "userdata": a.userdata, "saves": a.saves, **({"boot": a.boot} if a.boot else {})},
                expected_counts={
                    "vdf": a.vdf_count,
                    "userdata": a.userdata_count,
                    "saves": a.saves_count,
                    "boot": a.boot_count,
                },
                root_dir=a.root_dir,
            )
            kb = regular_bytes(a.kernel_before, MAX_INVENTORY_JSON).decode("utf-8", errors="replace")
            ka = regular_bytes(a.kernel_after, MAX_INVENTORY_JSON).decode("utf-8", errors="replace")
            sp = (
                regular_bytes(a.sway_pids, MAX_JSON).decode("utf-8", errors="replace")
                if a.sway_pids else None
            )
            app_ron_after = a.app_ron_after_sha
            if a.app_ron is not None:
                require(app_ron_after is None, "cli.conflicting_app_ron_after")
                target, st = _resolve_non_symlink_regular_file(a.app_ron, must_exist=True)
                _, app_ron_after, _ = _read_pinned_regular_bytes(target, st)
            sway_tree_obj = load(a.sway_tree, MAX_INVENTORY_JSON) if a.sway_tree else None
            report = audit_s0_redlines(
                load(a.before_identity),
                load(a.after_identity),
                manifest_results=bundle,
                kernel_before_text=kb,
                kernel_after_text=ka,
                sway_pids_text=sp,
                app_ron_before_sha256=a.app_ron_before_sha,
                app_ron_after_sha256=app_ron_after,
                restart_rc=a.restart_rc,
                dsi_refresh_mhz=a.dsi_refresh_mhz,
                fs_guard=a.fs_guard,
                sway_tree=sway_tree_obj,
                require_visible_game=a.require_visible_game,
                previous_verified_wave=a.baseline_wave,
                candidate_wave=a.candidate_wave,
            )
            if a.as_json:
                print(json.dumps(report, sort_keys=True))
            else:
                print("\n".join(report["summary_lines"]))
            return 0 if report["all_ok"] else 2
        if a.command == "capture-unit":
            spec = capture_systemd_unit_spec(a.unit)
            print(json.dumps(spec, sort_keys=True))
            return 0
        if a.command == "backup-app-ron":
            info = seal_app_ron_backup(a.app_ron, a.backup)
            print(json.dumps(info, sort_keys=True))
            return 0
        if a.command == "restore-unit":
            spec = load(a.unit_spec) if a.unit_spec else None
            outcome = restore_aurora_and_app_ron(
                a.unit,
                unit_spec=spec,
                app_ron_path=a.app_ron,
                app_ron_backup_path=a.app_ron_backup,
                app_ron_baseline_sha256=a.app_ron_sha256,
                always_recreate_transient=not a.no_always_recreate,
                verify_active=not a.no_verify_active,
                cleanup_backup_root=a.cleanup_backup_root,
                cleanup_keep=a.cleanup_keep,
            )
            print(json.dumps(outcome, sort_keys=True))
            return 0
        if a.command == "cleanup-backups":
            report = prune_rolling_qa_backups(
                a.backup_root,
                keep=a.keep,
                dry_run=a.dry_run,
                pinned_names=a.pin,
            )
            if a.as_json:
                print(json.dumps(report, sort_keys=True))
            else:
                print("\n".join(report["log_lines"]))
            return 0 if report["ok"] else 2
        if a.command in ("backup-create", "backup-check", "validate"):
            plan = load(a.plan)
            inventory = load(a.inventory, MAX_INVENTORY_JSON)
            backup = backup_call(lambda: ByteBackup(plan, inventory, a.source_root, a.backup_root))
            if a.command == "validate":
                limit=sw08_module().MAX_CASE_RECEIPT if any(sw08_case(c) for c in plan["cases"]) else MAX_JSON
                print("\n".join(validate(plan,load(a.receipt,limit),backup=backup)))
                return 0
            if a.command == "backup-create":
                token = backup_call(backup.capture)
                print(f"BACKUP_READY {token}")
                return 0
            method = backup.verify_snapshot if a.phase == "restore-guard" else backup.verify
            token = backup_call(method)
            print(f"BACKUP_OK {a.phase} {token}")
            return 0
        raise Blocked("cli.unknown_command")
    except (Blocked, OSError, ValueError, TypeError) as exc:
        code = str(exc) if isinstance(exc, Blocked) else type(exc).__name__
        print(f"BLOCKED: {code}")
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
