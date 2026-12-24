"""Evergreen S0-QA workflow wrapper, ANSI sanitizer, manifest/redline auditor, and byte-backup gate.

Zero-obsolescence design:
  - Never hardcodes stale historical helper/binary SHA pins; measures live artifact SHA-256 dynamically
    (optional explicit expected_sha256 pin still supported when caller opts in).
  - Strips terminal ANSI escape codes (CSI/OSC/charset/2-byte ESC) before parsing logs, journals,
    manifests, or Sway PID output.
  - Auto-verifies all five S0-QA redline pillars: 704 VDF, 4085 userdata, 421 saves, Sway session
    continuity (dynamic baseline PID/starttime/boot_id), and zero new DPU/LUT/enc35 kernel errors.
  - Immutable O_CREAT|O_EXCL durable byte backup (refuses /tmp and volatile roots) with read-back
    SHA-256 verification and try/finally guarded baseline restoration.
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
import stat
import sys

try:
    import redline_audit as _redline_audit
except ImportError:
    _redline_audit = None

SCHEMA_VERSION = 3
MAX_JSON = 128 * 1024
MAX_HELPER_BYTES = 512 * 1024
MAX_INVENTORY_JSON = 8 * 1024 * 1024
BACKUP_MAX_FILE = 128 * 1024 * 1024
BACKUP_MAX_TOTAL = 2 * 1024 * 1024 * 1024
MAX_SUMMARY_LINES = 15

# Canonical Odin 3 S0-QA inventory baselines (configurable per plan/manifest, never blocking refreshes).
CANONICAL_VDF_COUNT = 704
CANONICAL_USERDATA_COUNT = 4085
CANONICAL_SAVES_COUNT = 421
CANONICAL_BOOT_COUNT = 10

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
    "Dynamically measure current helper, baseline wave42g, candidate waveXX, and runner SHA/size/mode (no stale SHA pins).",
    "Capture fresh baseline identity (boot_id, live Sway PID/starttime, session), Tab/Home state, and journal cursor.",
    "Seal immutable O_CREAT|O_EXCL original-byte backups in a private durable root and verify SHA-256 readback.",
    "Verify pre-switch manifests (704 VDF, 4085 userdata, 421 saves), candidate disk pin, and prompt-clear Home guard.",
    "Perform the approved candidate switch and confirm active candidate/runner plus named non-Unknown screen.",
    "Run only approved isolated case IDs with ANSI-stripped log parsing; stop immediately on unexpected modal or drift.",
    "In finally, check restore-guard (same boot/Sway/session, prompt clear, baseline pin, stored backup bytes).",
    "Restore wave42g, runner, and original bytes; confirm Tab/Home with no modal, plugin, or running game.",
    "Audit all 5 S0-QA redlines (704 VDF, 4085 userdata, 421 saves, Sway continuity, 0 new DPU/LUT/enc35) and emit <=15-line summary.",
)

FAULTS = (
    "none", "candidate_pin", "switch_error", "case_error", "case_exception",
    "identity", "prompt", "restore_pin", "restore_state", "redline", "journal",
)

LINUX_BACKUP_FILESYSTEMS = frozenset((b"ext2", b"ext3", b"ext4", b"f2fs", b"btrfs", b"xfs"))
LINUX_VOLATILE_ROOTS = tuple(map(PurePosixPath, ("/tmp", "/var/tmp", "/run", "/dev/shm", "/var/cache")))


class Blocked(ValueError):
    """A missing, ambiguous, unsafe, or mismatched S0-QA observation."""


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
    optional_keys = {"helper_sha256"}
    require(required_keys <= set(p) <= (required_keys | optional_keys), "plan.shape")
    require(type(p["schema"]) is int and p["schema"] == SCHEMA_VERSION and identifier(p["run"]), "plan.version_or_run")
    if "helper_sha256" in p and p["helper_sha256"] is not None:
        require(sha(p["helper_sha256"]), "plan.helper_sha256")
    backup_spec(p)
    check_identity(p["identity"])
    require(positive(p["vdf_count"]), "plan.vdf_count")
    for phase in ("baseline", "candidate"):
        a = record(p[phase], ("wave", "exe", "runner"), "plan." + phase)
        require(identifier(a["wave"]), "plan.wave")
        for key in ("exe", "runner"):
            check_pin(a[key], "plan." + phase + "." + key)
    require(p["baseline"]["wave"] == "wave42g" and p["candidate"]["wave"] != "wave42g", "plan.waves")
    require(p["baseline"]["exe"]["sha256"] != p["candidate"]["exe"]["sha256"], "plan.distinct_exe")
    c = p["cases"]
    require(type(c) is list and 1 <= len(c) <= 8 and all(map(identifier, c)) and len(set(c)) == len(c), "plan.cases")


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
    record(value, ("complete", "in_flight"), "restore.unacknowledged")
    require(value["complete"] is True and value["in_flight"] is False, "restore.in_flight")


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


def check_case(case, expected):
    record(case, ("id", "exit", "evidence_sha256"), "case.shape")
    require(
        case["id"] == expected and type(case["exit"]) is int and case["exit"] == 0
        and sha(case["evidence_sha256"]),
        "case.failed_or_unverified",
    )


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
        check_case(c, expected)
    check_guard(p, r["restore_guard"])
    check_restoration(r["restoration"])
    check_point(p, r["restored"], "baseline", "restored", home=True)
    check_final_redline(p, r)
    check_backup(p, backup, synthetic=True)
    require(r["backup_sha256"] == backup_call(backup.verify), "backup.receipt_binding")
    spec = backup_spec(p)
    level = "SYNTHETIC_CONSISTENT" if type(backup) is _SyntheticBackup else "OFFLINE_CONSISTENT"
    return (
        level,
        f"run={p['run']} candidate={p['candidate']['wave']} helper_sha256={r['helper_sha256'][:16]}",
        f"inventory=VDF:{p['vdf_count']} userdata:{spec['userdata_count']} saves:{spec['saves_count']} (0 errors)",
        f"sway_pid={p['identity']['sway_pid']} boot={p['identity']['boot_id'][:8]} dpu_deltas=0/0/0/0",
        "Backup/original bytes matched and guarded Tab/Home restoration verified",
        "Device acceptance: NOT VERIFIED",
    )


def example():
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
        baseline=dict(wave="wave42g", exe=pin("a"), runner=pin("b")),
        candidate=dict(wave="wave-demo", exe=pin("c"), runner=pin("d")),
        cases=["isolated-unit"],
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
        restored=point("baseline"),
        restoration=dict(complete=True, in_flight=False),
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
    """Emit a data-only evergreen workflow map with dynamic helper resolution."""
    check_plan(p)
    spec = backup_spec(p)
    return {
        "kind": "OPERATOR_REVIEW_ONLY",
        "schema": SCHEMA_VERSION,
        "plan_sha256": digest(p),
        "helper_pin_mode": "explicit" if p.get("helper_sha256") else "dynamic",
        "expected_counts": {
            "vdf": p["vdf_count"],
            "userdata": spec["userdata_count"],
            "saves": spec["saves_count"],
        },
        "steps": [
            ["measure_helper", "qa_run_wrapper.py check-helper <decky_common.py> (dynamic SHA, never stale-pinned)"],
            ["observe", "read_snapshot + fresh observer: wave42g, Tab/Home, dynamic Sway PID/starttime"],
            ["redline_before", "verify-manifests (704 VDF/4085 userdata/421 saves) + kernel cursor baseline"],
            ["candidate_disk", "measure live candidate executable and runner SHA/size/mode on disk"],
            ["backup_before", "backup-create in private durable root; backup-check --phase before"],
            ["switch", "approved candidate switch after fresh UI guard and byte readback"],
            ["observe", "verify active candidate/runner and named non-Unknown screen"],
            ["case", "approved isolated case IDs with ANSI-stripped log capture"],
            ["finally", "check restore-guard + backup-check --phase restore-guard; restore wave42g and Tab/Home"],
            ["redline_after", "audit-redlines (704 VDF/4085 userdata/421 saves/Sway/DPU) + backup-check --phase restored"],
            [
                "validate",
                "qa_run_wrapper.py validate --plan <plan.json> --receipt <receipt.json> "
                "--inventory <inventory.json> --source-root <source> --backup-root <backup>",
            ],
        ],
        "cases": list(p["cases"]),
        "device_execution": False,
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
    with p.open("rb") as f:
        opened = os.fstat(f.fileno())
        require(file_stamp(opened) == file_stamp(s), "artifact.changed_before_read")
        total = 0
        while True:
            chunk = f.read(1024 * 1024)
            if not chunk:
                break
            total += len(chunk)
            require(total <= max_size, "artifact.size_out_of_bounds")
            h.update(chunk)
        require(total == s.st_size and file_stamp(os.fstat(f.fileno())) == file_stamp(s), "artifact.changed_during_read")
    after = p.lstat() if allow_hardlinks else backup_path(p, False)
    require(file_stamp(after) == file_stamp(s), "artifact.changed_after_read")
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
    continuous=True,
    suppressed=False,
    before_cursor=None,
    after_cursor=None,
):
    """Unified S0-QA 5-pillar auditor: 704 VDF, 4085 userdata, 421 saves, Sway, and DPU."""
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
    statuses = {c["status"] for c in checks.values()}
    overall = "FAIL" if "FAIL" in statuses else "UNKNOWN" if "UNKNOWN" in statuses else "PASS"
    report = {
        "overall": overall,
        "all_ok": overall == "PASS",
        "checks": checks,
        "sway": sway,
        "dpu": dpu,
    }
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
    """Run the S0-QA lifecycle against an explicit in-process adapter with dynamic helper SHA."""
    check_plan(p)
    p = deepcopy(p)
    receipt = {"schema": SCHEMA_VERSION, "plan_sha256": digest(p), "cases": []}
    events, errors = [], []
    attempted = False
    restore_status = "not_needed"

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
        for case_id in p["cases"]:
            case_guard = observe("candidate", "case_before")
            events.append("case")
            result = call("case", case_id, case_guard)
            check_case(result, case_id)
            observe("candidate", "case_after")
            receipt["cases"].append(result)
    except Blocked as e:
        errors.append(str(e))
    finally:
        if attempted:
            restore_status = "operator_needed"
            try:
                events.append("restore.guard")
                receipt["restore_guard"] = call("restore_guard")
                check_guard(p, receipt["restore_guard"])
                require(
                    receipt["backup_sha256"] == backup_call(backup.verify_snapshot),
                    "backup.restore_guard_binding",
                )
                restore_status = "attempted_unverified"
                events.append("restore")
                acknowledged = False
                try:
                    receipt["restoration"] = call("restore", p["baseline"], receipt["restore_guard"])
                    check_restoration(receipt["restoration"])
                    acknowledged = True
                except Blocked as e:
                    errors.append(str(e))
                finally:
                    receipt["restored"] = observe("baseline", "restored", home=True)
            except Blocked as e:
                errors.append(str(e))
            finally:
                events.append("redline")
                try:
                    audit = call("redline_after", receipt["redline_before"]["cursor"])
                    record(audit, ("redline_after", "dpu"), "after.audit_shape")
                    receipt.update(audit)
                    check_final_redline(p, receipt)
                    if restore_status == "attempted_unverified" and acknowledged and "restored" in receipt:
                        require(
                            receipt["backup_sha256"] == backup_call(backup.verify),
                            "backup.restore_binding",
                        )
                        restore_status = "verified"
                        events.append("restored.verified")
                except Blocked as e:
                    errors.append(str(e))
    if not errors:
        try:
            validate(p, receipt, backup=backup)
        except Blocked as e:
            errors.append(str(e))
            if restore_status == "verified":
                restore_status = "attempted_unverified"
                events.remove("restored.verified")
    return {
        "ok": not errors,
        "events": events,
        "errors": errors,
        "restore": restore_status,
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

    def restore(self, baseline, guard):
        self.active = baseline["wave"]
        return {"complete": True, "in_flight": False}

    def redline_after(self, cursor_val):
        value = {k: deepcopy(self.receipt[k]) for k in ("redline_after", "dpu")}
        if self.fault == "redline":
            value["redline_after"]["vdf_count"] += 1
        elif self.fault == "journal":
            value["dpu"]["continuous"] = False
        return value


def rehearse(fault="none"):
    """Exercise the guarded lifecycle in memory only."""
    require(fault in FAULTS, "rehearsal.invalid_fault")
    data = example()
    adapter = _SyntheticAdapter(data["plan"], data["receipt"], fault)
    outcome = run_workflow(data["plan"], adapter, backup=_SyntheticBackup(data["plan"]))
    outcome["active"] = adapter.active
    return {key: outcome[key] for key in ("ok", "active", "events", "errors")}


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


def file_stamp(s):
    return (s.st_dev, s.st_ino, s.st_mode, s.st_nlink, s.st_size, s.st_mtime_ns, s.st_ctime_ns)


def pinned_read(path, size):
    s = backup_path(path, False)
    require(s.st_size == size, "backup.byte_size")
    fd = os.open(
        path,
        os.O_RDONLY | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0),
    )
    f = os.fdopen(fd, "rb")
    try:
        require(file_stamp(os.fstat(fd)) == file_stamp(s), "backup.file_changed")
    except BaseException:
        f.close()
        raise
    return f, s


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
            file_stamp(os.fstat(f.fileno())) == file_stamp(before) == file_stamp(backup_path(path, False)),
            "backup.file_changed",
        )
        if equal_to is not None:
            require(
                not other.read(1)
                and file_stamp(os.fstat(other.fileno())) == file_stamp(other_before)
                == file_stamp(backup_path(equal_to, False)),
                "backup.copy_changed",
            )
        if copy_to is not None:
            out.flush()
            os.fsync(out.fileno())
    return file_stamp(before), file_stamp(other_before) if equal_to is not None else None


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
        run_stamp = file_stamp(private_store_path(self.run, True))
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
            require(file_stamp(s) == previous, "backup.file_changed_during_audit")
        require(
            self._roots() == self.roots and directory_identity(self.run, private=True) == run_id
            and file_stamp(private_store_path(self.run, True)) == run_stamp,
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
    sub.add_parser("example", help="print synthetic schema example JSON")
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
    ar = sub.add_parser("audit-redlines", help="audit 5-pillar S0-QA redlines and print <=15-line summary")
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
    ar.add_argument("--json", action="store_true", dest="as_json")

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
            print(json.dumps(example(), sort_keys=True))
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
            out = rehearse(a.fault)
            tag = "SYNTHETIC_OK" if out["ok"] else "SYNTHETIC_BLOCKED"
            print(f"{tag}: active={out['active']} events={','.join(out['events'])} errors={','.join(out['errors']) or 'none'}")
            return 0 if out["ok"] else 2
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
            report = audit_s0_redlines(
                load(a.before_identity),
                load(a.after_identity),
                manifest_results=bundle,
                kernel_before_text=kb,
                kernel_after_text=ka,
                sway_pids_text=sp,
            )
            if a.as_json:
                print(json.dumps(report, sort_keys=True))
            else:
                print("\n".join(report["summary_lines"]))
            return 0 if report["all_ok"] else 2
        if a.command in ("backup-create", "backup-check", "validate"):
            plan = load(a.plan)
            inventory = load(a.inventory, MAX_INVENTORY_JSON)
            backup = backup_call(lambda: ByteBackup(plan, inventory, a.source_root, a.backup_root))
            if a.command == "validate":
                print("\n".join(validate(plan, load(a.receipt), backup=backup)))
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
