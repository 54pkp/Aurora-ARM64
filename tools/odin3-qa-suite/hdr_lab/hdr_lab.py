#!/usr/bin/env python3
"""Offline-only evidence review for Odin 3 DSI-1 HDR experiments."""

import argparse
import hashlib
import json
import math
from pathlib import Path, PurePosixPath
import re
import sys

SCHEMA = "odin3-hdr-lab-evidence-v1"
STAGE3_SCHEMA = "stage3-hdr-lab-v1"
MAX_BYTES = 128 * 1024
STAGE3_MAX_BYTES = 512 * 1024
ERRORS = ("dpu", "lut", "enc35")
STAGE3_CORE_ERROR_MAP = {
    "dpu": ("dpu_plane_atomic_update",),
    "lut": ("lut_skip", "lut_timeout"),
    "enc35": ("enc35",),
}
STAGE3_EXTENDED_ERROR_KEYS = (
    "flip_done_timeout",
    "dpu_underrun",
    "dsi_error",
    "dpu_colorop_or_crtc_err",
)
PHASES = ("baseline", "trial", "restored")
TARGET_NITS = 650
TARGET_MODE_HZ = 120
TARGET_WIDTH = 1080
TARGET_HEIGHT = 1920
TARGET_REFRESH_MHZ = 120000
STAGE3_LUT_1D_ENTRIES = 257
STAGE3_LUT_3D_ENTRIES = 17 ** 3
STAGE3_LUT_BYTES = (STAGE3_LUT_1D_ENTRIES + STAGE3_LUT_3D_ENTRIES) * 16
STAGE3_PQ_650_PEAK = 46200 * 65537
STAGE3_ETC_PQ_LUT = "/etc/aurora/odin3/dsi650-pq.lut"
STAGE3_STEPS = (
    ("S0", "s0_baseline"),
    ("Step 1", "step1_static_and_120hz_baseline"),
    ("Step 2", "step2_optin_650nit_stress"),
    ("Step 3", "step3_rollback_and_redlines"),
)
STAGE3_CLAUSES = ("S03.05", "W06.05", "W17.10", "W21.05")
STAGE3_CLAUSE_VERDICTS = (
    "PASS",
    "SAFE_FALLBACK_NO_FALSE_PASS",
    "FAIL",
    "ABORTED_RESTORED",
    "FAIL_SCANOUT_REGRESSION",
)
STAGE3_FAIL_VERDICTS = ("FAIL", "ABORTED_RESTORED", "FAIL_SCANOUT_REGRESSION")
STAGE3_DEFAULT_OFF_GATES = ("unset_both", "only_gate", "only_nits", "wrong_nits")
STAGE3_OPTIN_ENV = {
    "WLR_ODIN_DSI_HDR": "1",
    "ARMADA_HDR_NITS": "650",
    "ENABLE_HDR_WSI": "1",
}
STAGE3_REDLINE_BOOL_KEYS = (
    "boot_same",
    "sway_wlroots_restored_exact",
    "zero_panel_dpu_errors",
    "vela_power_ro_zero_writes",
    "hostjs_same",
    "loader_same",
    "prod_same",
    "all_ok",
)
STAGE3_MANIFEST_KEYS = ("vdf", "userdata", "boot", "saves")
# The Charter floor is not a fallback or default baseline. The actual
# target is always selected from the supplied, reviewed pre-run manifest.
ROLLING_WAVE_SCHEMA = "odin3-rolling-wave-v1"
ROLLING_WAVE_CHECKS = (
    "candidate_boot_ok", "cases_ok", "redlines_ok", "app_ron_restored_ok",
    "dsi_120hz_ok", "fs_guard_ok", "sway_stacking_ok",
)
STAGE3_CLI_OPTIONS = (
    "--target-wave",
    "--hdr-aurora-bin",
    "--aurora-lab-dir",
    "--sway-lab-dir",
    "--hdr-probe-bin",
    "--expected-lut-sha256",
    "--baseline-appid",
    "--stress-appid",
    "--stress-seconds",
    "--watchdog-interval",
    "--step1-only",
    "--skip-step1-game",
    "--work-dir",
    "--keep-tmp",
    "--self-test",
)
STAGE3_CLI_DEFAULTS = {
    "target_wave": "hdr-lab",
    "baseline_appid": 70300,
    "stress_appid": 553420,
    "stress_seconds": 15.0,
    "watchdog_interval": 0.5,
}


def one_of(*values):
    return lambda x: type(x) is str and x in values


def bounded_int(low, high):
    return lambda x: type(x) is int and low <= x <= high


def bounded_number(low, high):
    return lambda x: type(x) in (int, float) and low <= x <= high and math.isfinite(x)


def digest(length):
    return lambda x: type(x) is str and re.fullmatch(r"[0-9a-f]{%d}" % length, x)


SHA = digest(64)
BOOL = lambda x: type(x) is bool
UINT = bounded_int(0, 2**64 - 1)
POS = bounded_int(1, 2**64 - 1)
NITS = bounded_number(0, 10000)
TAG = lambda x: type(x) is str and re.fullmatch(r"[a-zA-Z0-9_-]{1,64}", x)


def snapshot(prefix=False, optical=False):
    out = {
        "captured_ns": POS,
        "window_id": TAG,
        "boot_sha256": SHA,
        "compositor_sha256": SHA,
        "output": {
            "connector": one_of("DSI-1", "other"),
            "active": BOOL,
            "mode_hz": bounded_int(1, 1000),
            "stable_state_sha256": SHA,
        },
        "dri": {"window_id": TAG, "evidence_sha256": SHA, "crtc_id": POS, "primary_plane_id": POS},
        "scanout": {
            "window_id": TAG,
            "source_scope": one_of("panel", "fixture"),
            "evidence_sha256": SHA,
            "result": one_of("primary-aligned", "unverified", "composited"),
        },
        "backlight": {"requested": UINT, "actual": UINT, "maximum": POS},
        "journal": {
            "capture_sha256": SHA,
            "basis_sha256": SHA,
            "complete": BOOL,
            "counts": dict.fromkeys(ERRORS, UINT),
        },
        "blank_frame_observed": BOOL,
    }
    if prefix:
        out["journal"]["verified_prefix_sha256"] = SHA
    if optical:
        out["hdr"] = {
            "target_nits": bounded_int(1, 10000),
            "path_result": one_of("plane-lut-consistent", "unverified", "composited"),
            "binding_report_sha256": SHA,
            "measurement_window_id": TAG,
            "photometer_evidence_sha256": SHA,
            "peak_cd_m2": NITS,
            "uncertainty_cd_m2": NITS,
        }
    return out


FIELDS = {
    "schema": one_of(SCHEMA),
    "scope": one_of("panel", "fixture"),
    "offline": {
        "base_commit": digest(40),
        "candidate_commit": digest(40),
        "evidence_sha256": SHA,
        "current_takeover_reviewed": BOOL,
        "offline_checks_clean": BOOL,
        "restore_procedure_reviewed": BOOL,
    },
    "controlled_trial": {
        "operator_approval_ref": TAG,
        "rollback_evidence_sha256": SHA,
        "rollback_confirmed": BOOL,
    },
    **{name: snapshot(name != "baseline", name == "trial") for name in PHASES},
}


def template(fields=FIELDS):
    result = {
        key: template(rule) if isinstance(rule, dict) else None
        for key, rule in fields.items()
    }
    if fields is FIELDS:
        result["schema"] = SCHEMA
    return result


def plan():
    return {
        "schema": "odin3-hdr-lab-plan-v1",
        "scope": "offline planner and saved evidence reviewer; does not operate devices",
        "connector": "DSI-1",
        "mode_hz": TARGET_MODE_HZ,
        "target_nits": TARGET_NITS,
        "stages": [
            {
                "name": "offline",
                "requires": [
                    "review a minimal candidate against current takeover/reset behavior",
                    "use exp/odin3-dsi-hdr as historical reference, not as a merge or install plan",
                    "review a reversible restore procedure that does not reboot",
                    "run offline evidence and regression checks",
                ],
            },
            {
                "name": "read-only baseline",
                "requires": [
                    "operator-authorized isolated hardware session",
                    "one boot and compositor instance, active DSI-1 and nominal 120 Hz",
                    "same-window plane-aligned direct scanout and DRI state",
                    "complete same-boot error-capture basis and requested/actual/max backlight",
                ],
            },
            {
                "name": "controlled device test",
                "requires": [
                    "separate explicit operator approval and a ready restore path",
                    "independently measured peak, uncertainty and same-window plane-LUT evidence",
                    "zero DPU, LUT and enc35 error deltas into trial and through restoration",
                    "120 Hz direct scanout in stable baseline, trial and restored game windows",
                    "same boot and compositor; restore display state and backlight",
                ],
            },
        ],
        "stop": [
            "any new DPU/LUT/enc35 error, blank frame, lost direct scanout or connector/mode change",
            "missing or discontinuous evidence, or doubtful rollback readiness",
            "stop the experiment, preserve evidence, use only the separately approved restore procedure",
            "never reboot, restart the compositor or write display configuration from this helper",
        ],
        "acceptance": "manual review only; fixture/probe modes do not prove device behavior",
    }


def read_fields(value, fields, path, missing):
    if value is None:
        value = {}
    if not isinstance(value, dict) or value.keys() - fields.keys():
        raise EvidenceError("invalid object or extra field at " + (path or "root"))
    out = {}
    for key, rule in fields.items():
        item = value.get(key)
        full = path + key
        if isinstance(rule, dict):
            out[key] = read_fields(item, rule, full + ".", missing)
        else:
            if item is None:
                missing.append(full)
            elif not rule(item):
                raise EvidenceError("invalid field " + full)
            out[key] = item
    return out


class EvidenceError(ValueError):
    """Input is not valid saved evidence."""


def stage3_contract():
    """Return offline SSoT contract summary matching qa_stage3_hdr_lab.py."""
    return {
        "schema": "odin3-hdr-lab-stage3-contract-v1",
        "runner_schema": STAGE3_SCHEMA,
        "evidence_schema": SCHEMA,
        "connector": "DSI-1",
        "panel_mode": {
            "width": TARGET_WIDTH,
            "height": TARGET_HEIGHT,
            "refresh_mhz": TARGET_REFRESH_MHZ,
            "mode_hz": TARGET_MODE_HZ,
        },
        "target_nits": TARGET_NITS,
        "lut": {
            "entries_1d": STAGE3_LUT_1D_ENTRIES,
            "entries_3d": STAGE3_LUT_3D_ENTRIES,
            "bytes": STAGE3_LUT_BYTES,
            "pq_650_peak_u32": STAGE3_PQ_650_PEAK,
            "etc_path": STAGE3_ETC_PQ_LUT,
        },
        "steps": [{"id": sid, "report_section": sec} for sid, sec in STAGE3_STEPS],
        "clauses": list(STAGE3_CLAUSES),
        "clause_verdicts": list(STAGE3_CLAUSE_VERDICTS),
        "cli": {
            "options": list(STAGE3_CLI_OPTIONS),
            "defaults": dict(STAGE3_CLI_DEFAULTS),
        },
        "safety_guards": {
            "default_off_fail_closed_gates": list(STAGE3_DEFAULT_OFF_GATES),
            "step2_scoped_optin_env": dict(STAGE3_OPTIN_ENV),
            "baseline_hdr_must_be_off": True,
            "restored_hdr_must_be_off": True,
            "rollback_baseline_wave": None,
            "rolling_wave": {
                "schema": ROLLING_WAVE_SCHEMA,
                "source": "reviewed pre-run verified_waves manifest (not filenames or a default)",
                "minimum_wave_number": 110,
                "selection": "latest verified wave; candidate must be strictly newer",
                "success": "keep_candidate",
                "failure": "rollback_to_previous",
                "case_only_failure": "keep_candidate_unverified",
                "checks": list(ROLLING_WAVE_CHECKS),
                "requires_observed_parked_binary_sha256": True,
                "offline_only": True,
            },
            "core_kernel_errors": {k: list(v) for k, v in STAGE3_CORE_ERROR_MAP.items()},
            "extended_kernel_errors": list(STAGE3_EXTENDED_ERROR_KEYS),
            "redline_bool_keys": list(STAGE3_REDLINE_BOOL_KEYS),
            "manifest_keys": list(STAGE3_MANIFEST_KEYS),
        },
        "exit_codes": {
            "runner": {"0": "redlines.all_ok and empty errors", "1": "redline violation or runner error"},
            "reviewer": {
                "0": "MANUAL_REVIEW_REQUIRED (complete independent panel+optical evidence only)",
                "1": "STOP (hard-gate or Stage 3 safety violation)",
                "2": "BLOCKED, FIXTURE_ONLY, or INVALID",
            },
        },
        "device_actions_performed": False,
    }


def map_stage3_core_counts(core_counts):
    """Aggregate qa_stage3_hdr_lab.py 4-key core counts into hdr_lab's 3 error buckets."""
    if not isinstance(core_counts, dict):
        raise EvidenceError("stage3 core counts must be an object")
    mapped = {}
    for target, sources in STAGE3_CORE_ERROR_MAP.items():
        total = 0
        for key in sources:
            val = core_counts.get(key)
            if not UINT(val):
                raise EvidenceError("invalid stage3 core error count: " + key)
            total += val
        if not UINT(total):
            raise EvidenceError("stage3 core error total out of range: " + target)
        mapped[target] = total
    return mapped


def _stage3_output(outputs, panel_modes=None):
    out = {"connector": None, "active": None, "mode_hz": None}
    dsi1 = outputs.get("dsi1") if isinstance(outputs, dict) else None
    other_active = outputs.get("other_active_outputs") if isinstance(outputs, dict) else None
    internal_only = outputs.get("internal_only") if isinstance(outputs, dict) else None
    has_external = (
        (isinstance(other_active, list) and len(other_active) > 0)
        or internal_only is False
    )
    if isinstance(dsi1, dict):
        if has_external:
            out["connector"] = "other"
        else:
            out["connector"] = dsi1.get("name") if dsi1.get("name") == "DSI-1" else "other"
        active = dsi1.get("active")
        power = dsi1.get("power")
        if BOOL(active):
            out["active"] = False if power is False else active
        elif power is False:
            out["active"] = False
        mhz = dsi1.get("refresh_mhz")
        if type(mhz) is int and mhz >= 1000:
            hz = int(round(mhz / 1000.0))
            if bounded_int(1, 1000)(hz):
                out["mode_hz"] = hz
    elif has_external:
        out["connector"] = "other"
    if isinstance(panel_modes, dict):
        active_mode = panel_modes.get("active")
        if isinstance(active_mode, dict):
            mhz = active_mode.get("refresh_mhz")
            if type(mhz) is int and mhz >= 1000:
                hz = int(round(mhz / 1000.0))
                if bounded_int(1, 1000)(hz):
                    if out["mode_hz"] is None or hz != TARGET_MODE_HZ:
                        out["mode_hz"] = hz
    return out


def _single_positive_plane(planes_summary):
    if not isinstance(planes_summary, dict):
        return None
    planes = planes_summary.get("primary_planes")
    if isinstance(planes, list) and len(planes) == 1 and POS(planes[0]):
        return planes[0]
    return None


def _panel_mode_exact_120hz(panel_modes):
    if not isinstance(panel_modes, dict):
        return None
    if panel_modes.get("exact_1080x1920_120hz") is False:
        return False
    active = panel_modes.get("active")
    if isinstance(active, dict):
        if (
            active.get("width") != TARGET_WIDTH
            or active.get("height") != TARGET_HEIGHT
            or active.get("refresh_mhz") != TARGET_REFRESH_MHZ
        ):
            return False
        return True
    return panel_modes.get("exact_1080x1920_120hz") if BOOL(panel_modes.get("exact_1080x1920_120hz")) else None



def _rolling_wrapper_policy():
    """Import the repo-local wrapper for pure policy helpers, never its CLI."""
    parent = Path(__file__).resolve().parent.parent
    sys.path.insert(0, str(parent))
    try:
        import qa_run_wrapper as wrapper
    finally:
        sys.path.pop(0)
    if Path(wrapper.__file__).resolve() != parent / "qa_run_wrapper.py":
        raise EvidenceError("wrong rolling wave wrapper source")
    return wrapper


def _review_rolling_wave(report):
    """Review recorded manifest/decision/readback only; never discover or run a device.

    A caller can supply historical reports without this extension, but absence
    cannot authorize a baseline or claim a successful restoration. The digest
    binds the supplied manifest contents, not independent physical provenance.
    """
    stops, gaps = [], []
    summary = {
        "previous_verified_wave": None, "candidate_wave": None,
        "expected_parked_wave": None, "observed_parked_wave": None,
        "decision": None, "receipt_verified": None,
        "device_acceptance": "not_verified",
    }
    row = report.get("rolling_wave")
    s3_observation = report.get("step3_rollback_and_redlines")
    if isinstance(s3_observation, dict) and s3_observation.get("restored_wave42g") is True:
        stops.append("stage3.rolling.obsolete_restore")
        summary["receipt_verified"] = False
        return stops, gaps, summary
    if row is None:
        gaps.append("stage3.rolling.manifest_missing")
        return stops, gaps, summary

    def missing(code):
        gaps.append("stage3.rolling." + code)
        return stops, gaps, summary

    def reject(code):
        stops.append("stage3.rolling." + code)
        summary["receipt_verified"] = False
        return stops, gaps, summary

    if type(row) is not dict:
        return reject("invalid_manifest")
    if "schema" not in row:
        return missing("schema_missing")
    if row["schema"] != ROLLING_WAVE_SCHEMA:
        return reject("invalid_schema")
    try:
        wrapper = _rolling_wrapper_policy()
    except (ImportError, OSError, AttributeError, EvidenceError):
        return missing("wrapper_policy_unavailable")

    def wave_name(value):
        # The wrapper supports an optional aurora. prefix and a natural wave
        # sort key. Also require canonical spelling: no aliases or v-prefixed
        # names, ANSI/whitespace tricks, zero-padded version collisions.
        if type(value) is not str:
            raise ValueError("wave")
        clean = wrapper.normalize_wave_name(value)
        key = wrapper.parse_wave_sort_key(clean)
        if key is None or clean != f"wave{key[0]}{key[1]}" or value not in (clean, "aurora." + clean):
            raise ValueError("wave")
        return clean, key

    def observed_wave(exe):
        if not isinstance(exe, str) or not exe.startswith("/") or chr(92) in exe:
            raise ValueError("exe")
        path = PurePosixPath(exe)
        qa_roots = (PurePosixPath("/var/home/armada/Applications/.aurora-qa-fast"),
                    PurePosixPath("/home/armada/Applications/.aurora-qa-fast"))
        if ".." in path.parts or path.parent not in qa_roots or not path.name.startswith("aurora."):
            raise ValueError("exe")
        return wave_name(path.name)[0]

    def proof_sha(value):
        # Reject a syntactically valid but empty sentinel digest.
        return SHA(value) and value != "0" * 64

    required = ("verified_waves", "verified_waves_sha256", "previous_verified_wave",
                "candidate_wave", "candidate_sha256", "candidate_checks",
                "candidate_evidence_sha256", "wave_decision")
    if any(key not in row or row[key] is None for key in required):
        return missing("manifest_fields_missing")
    entries = row["verified_waves"]
    if type(entries) is not list or not entries:
        return reject("invalid_verified_waves")
    try:
        valid_digest = proof_sha(row["verified_waves_sha256"]) and wrapper.digest(entries) == row["verified_waves_sha256"]
    except (ValueError, TypeError, OverflowError):
        return reject("invalid_manifest")
    if not valid_digest:
        return reject("manifest_digest_mismatch")
    by_wave = {}
    verified_pins = set()
    verified_evidence = set()
    try:
        for item in entries:
            if type(item) is not dict:
                return reject("invalid_verified_entry")
            if any(k not in item or item[k] is None for k in
                   ("wave", "binary_sha256", "evidence_sha256", "boot_ok", "redlines_ok")):
                return missing("verified_entry_evidence_missing")
            name, key = wave_name(item["wave"])
            if key[0] < 110:
                return reject("obsolete_verified_wave")
            if name in by_wave:
                return reject("duplicate_verified_wave")
            if item["boot_ok"] is not True or item["redlines_ok"] is not True:
                return reject("unverified_manifest_wave")
            if not proof_sha(item["binary_sha256"]) or not proof_sha(item["evidence_sha256"]):
                return reject("invalid_verified_entry_pin")
            if item["binary_sha256"] in verified_pins or item["evidence_sha256"] in verified_evidence:
                return reject("duplicate_verified_pin")
            verified_pins.add(item["binary_sha256"])
            verified_evidence.add(item["evidence_sha256"])
            by_wave[name] = item
        latest = wrapper.detect_latest_verified_wave(verified_waves=list(by_wave))
        prev, prev_key = wave_name(row["previous_verified_wave"])
        cand, cand_key = wave_name(row["candidate_wave"])
        if prev != latest["wave"]:
            return reject("previous_not_latest_verified")
        if cand_key[0] < 110 or cand_key <= prev_key or cand in by_wave:
            return reject("candidate_downgrade_or_reuse")
    except (ValueError, TypeError, OverflowError, AttributeError):
        return reject("invalid_wave")
    summary.update(previous_verified_wave=prev, candidate_wave=cand)
    previous_pin = by_wave[prev]["binary_sha256"]
    if not proof_sha(row["candidate_sha256"]) or not proof_sha(row["candidate_evidence_sha256"]):
        return reject("candidate_pin_missing_or_invalid")
    if row["candidate_sha256"] in verified_pins:
        return reject("candidate_binary_reused")
    if row["candidate_evidence_sha256"] in verified_evidence:
        return reject("candidate_evidence_reused")

    checks = row["candidate_checks"]
    if type(checks) is not dict:
        return reject("invalid_candidate_checks")
    if any(k not in checks or checks[k] is None for k in ROLLING_WAVE_CHECKS):
        return missing("candidate_checks_missing")
    if set(checks) != set(ROLLING_WAVE_CHECKS) or any(type(v) is not bool for v in checks.values()):
        return reject("invalid_candidate_checks")
    # Reuse the wrapper's canonical success/failure decision, not a duplicate
    # policy, after denying absent booleans (wrapper truthiness is permissive).
    try:
        decision = wrapper.decide_post_qa_wave_action(
            previous_verified_wave=prev, candidate_wave=cand, **checks)
    except (ValueError, TypeError, AttributeError):
        return missing("wrapper_policy_unavailable_or_refused")
    if type(decision) is not dict or set(decision) != {
        "action", "parked_wave", "latest_verified_wave", "previous_verified_wave",
        "rollback_triggered", "reasons",
    } or decision["previous_verified_wave"] != prev or type(decision["rollback_triggered"]) is not bool:
        return missing("wrapper_policy_invalid_decision")
    case_only_fail = not checks["cases_ok"] and all(
        checks[k] for k in ROLLING_WAVE_CHECKS if k != "cases_ok")
    if case_only_fail:
        # Old wrapper builds classified case-only failure as a rollback.
        # Charter Rule 19 forbids that. Fail closed even before integration
        # with the updated wrapper; no fallback or promotion is certified.
        if decision.get("rollback_triggered") is True or decision.get("latest_verified_wave") != prev:
            if row["wave_decision"] == decision and decision.get("rollback_triggered") is True:
                return reject("case_only_rollback_forbidden")
            return missing("wrapper_policy_case_only_upgrade_required")
        if decision["action"] != "keep_candidate_unverified" or decision["parked_wave"] != cand:
            return missing("wrapper_policy_case_only_upgrade_required")
        gaps.append("stage3.rolling.case_only_unverified")
    elif all(checks.values()):
        if (decision["action"], decision["parked_wave"], decision["latest_verified_wave"],
                decision["rollback_triggered"]) != ("keep_candidate", cand, cand, False):
            return reject("wrapper_policy_unsafe_decision")
    elif (decision["action"], decision["parked_wave"], decision["latest_verified_wave"],
          decision["rollback_triggered"]) != ("rollback_to_previous", prev, prev, True):
        return reject("wrapper_policy_unsafe_decision")
    summary["decision"] = decision
    summary["expected_parked_wave"] = decision["parked_wave"]
    if row["wave_decision"] != decision:
        return reject("decision_mismatch")

    s0 = report.get("s0_baseline")
    s3 = report.get("step3_rollback_and_redlines")
    if type(s0) is not dict or type(s3) is not dict:
        return missing("observed_restore_missing")
    if any(s0.get(k) is None for k in ("aurora_exe", "aurora_sha256")):
        return missing("baseline_readback_missing")
    if any(s3.get(k) is None for k in ("restored_exe", "restored_sha256")):
        return missing("parked_readback_missing")
    try:
        baseline = observed_wave(s0["aurora_exe"])
        parked = observed_wave(s3["restored_exe"])
    except (ValueError, TypeError, OverflowError, AttributeError):
        return reject("invalid_observed_wave")
    summary["observed_parked_wave"] = parked
    if baseline != prev or s0["aurora_sha256"] != previous_pin:
        return reject("baseline_pin_mismatch")
    expected_pin = row["candidate_sha256"] if decision["parked_wave"] == cand else previous_pin
    if parked != decision["parked_wave"] or s3["restored_sha256"] != expected_pin:
        return reject("parked_pin_mismatch")
    # The wrapper only authorizes parking when every redline is explicitly
    # attested. After a failed candidate we separately require a clean
    # recovered window; failure itself still produces a STOP verdict.
    red = s3.get("redlines")
    if type(red) is not dict:
        return missing("restored_redlines_missing")
    restored_flags = ("tab_home_ok", "runner_restored_exact", "step3_120hz_direct_scanout_ok",
                      "app_ron_restored_exact")
    if any(s3.get(k) is None for k in restored_flags) or any(red.get(k) is None for k in STAGE3_REDLINE_BOOL_KEYS):
        return missing("restored_redlines_missing")
    if any(s3[k] is not True for k in restored_flags) or any(red[k] is not True for k in STAGE3_REDLINE_BOOL_KEYS):
        return reject("restored_redline_failed")
    manifests = red.get("manifests_same")
    if type(manifests) is not dict or any(k not in manifests or manifests[k] is None for k in STAGE3_MANIFEST_KEYS):
        return missing("restored_manifests_missing")
    if any(manifests[k] is not True for k in STAGE3_MANIFEST_KEYS) or any(v is not True for v in manifests.values()):
        return reject("restored_manifest_changed")
    summary["receipt_verified"] = True
    return stops, gaps, summary


def _audit_stage3_contract(report):
    """Audit Stage 3 safety guards, step gates, redlines and anti-false-pass invariants."""
    stops = []
    gaps = []
    s0 = report.get("s0_baseline") if isinstance(report.get("s0_baseline"), dict) else {}
    s1 = report.get("step1_static_and_120hz_baseline") if isinstance(report.get("step1_static_and_120hz_baseline"), dict) else {}
    s2 = report.get("step2_optin_650nit_stress") if isinstance(report.get("step2_optin_650nit_stress"), dict) else {}
    s3 = report.get("step3_rollback_and_redlines") if isinstance(report.get("step3_rollback_and_redlines"), dict) else {}
    wd = report.get("watchdog") if isinstance(report.get("watchdog"), dict) else {}
    red = s3.get("redlines") if isinstance(s3.get("redlines"), dict) else {}

    errors = report.get("errors")
    errors_count = 0
    if errors is not None:
        if not isinstance(errors, list):
            stops.append("stage3.runner_errors_invalid")
            errors_count = 1
        elif errors:
            stops.append("stage3.runner_errors_present")
            errors_count = len(errors)
            if any(isinstance(e, str) and e.startswith("KERNEL_ABORT:") for e in errors):
                stops.append("stage3.watchdog_kernel_abort")

    # Step 1 preflight & premature-HDR guards
    s1_dsi = ((s1.get("sway_outputs_baseline") or {}).get("dsi1") or {}) if isinstance(s1.get("sway_outputs_baseline"), dict) else {}
    if isinstance(s1_dsi, dict) and s1_dsi.get("hdr") is True:
        stops.append("stage3.step1.premature_hdr_active")

    default_off_ok = None
    gate = s1.get("default_off_gate_audit")
    if gate is not None:
        checks = gate.get("fail_closed_checks") if isinstance(gate, dict) else None
        default_off_ok = (
            isinstance(gate, dict)
            and isinstance(checks, dict)
            and all(checks.get(k) is True for k in STAGE3_DEFAULT_OFF_GATES)
            and gate.get("optin_export_valid") is True
            and gate.get("all_ok") is True
        )
        if not default_off_ok:
            stops.append("stage3.step1.default_off_gate_failed")
    elif s1.get("hdr_aurora_bin"):
        gaps.append("stage3.step1.default_off_gate_missing")

    if _panel_mode_exact_120hz(s1.get("panel_modes")) is False:
        stops.append("stage3.step1.panel_mode_not_1080x1920_120hz")
    if isinstance(s1.get("home_vblank_120hz"), dict) and s1["home_vblank_120hz"].get("hz_120_ok") is False:
        stops.append("stage3.step1.home_vblank_not_120hz")
    if isinstance(s1.get("baseline_game_vblank_120hz"), dict) and s1["baseline_game_vblank_120hz"].get("hz_120_ok") is False:
        stops.append("stage3.step1.baseline_game_vblank_not_120hz")
    if s1.get("baseline_120hz_ok") is False:
        stops.append("stage3.step1.baseline_120hz_failed")

    # Step 2 opt-in 650-nit stress & coexistence guards
    if not s2:
        gaps.append("stage3.step2.skipped_or_step1_only")
    else:
        lut = s2.get("etc_pq_lut")
        if isinstance(lut, dict):
            if lut.get("present") is True and lut.get("valid") is False:
                if lut.get("safe_owner_and_mode") is False:
                    stops.append("stage3.step2.lut_unsafe_permissions")
                else:
                    stops.append("stage3.step2.lut_invalid")
            if lut.get("bytes") is not None and lut.get("bytes") != STAGE3_LUT_BYTES:
                stops.append("stage3.step2.lut_wrong_size")
        gs = s2.get("game_stress") if isinstance(s2.get("game_stress"), dict) else {}
        for vk in ("full_vblank", "resumed_vblank"):
            if isinstance(gs.get(vk), dict) and gs[vk].get("hz_120_ok") is False:
                stops.append("stage3.step2.game_vblank_not_120hz")
                break
        for pk in ("full_planes", "resumed_planes", "post_stress_planes"):
            if isinstance(gs.get(pk), dict) and gs[pk].get("direct_scanout_ok") is False:
                stops.append("stage3.step2.scanout_lost")
                break
        w21 = s2.get("w2105_framegen_coexistence") if isinstance(s2.get("w2105_framegen_coexistence"), dict) else {}
        if w21.get("vela_power_ro_unchanged") is False:
            stops.append("stage3.step2.vela_power_ro_modified")
        if w21.get("dual_framegen_conflict") is True:
            stops.append("stage3.step2.dual_framegen_conflict")

    # Step 3 rollback, SDR restoration, redlines & watchdog guards
    s3_dsi = (((s3.get("sway_final") or {}).get("outputs") or {}).get("dsi1") or {}) if isinstance(s3.get("sway_final"), dict) else {}
    hdr_restored_sdr = None
    if s3:
        if s3.get("hdr_restored_sdr") is False or (isinstance(s3_dsi, dict) and s3_dsi.get("hdr") is True):
            hdr_restored_sdr = False
            stops.append("stage3.step3.hdr_not_restored_sdr")
        elif s3.get("hdr_restored_sdr") is True or (isinstance(s3_dsi, dict) and s3_dsi.get("hdr") is False):
            hdr_restored_sdr = True
    if _panel_mode_exact_120hz(s3.get("post_panel_modes")) is False:
        stops.append("stage3.step3.post_panel_mode_not_1080x1920_120hz")
    if isinstance(s3.get("post_home_vblank_120hz"), dict) and s3["post_home_vblank_120hz"].get("hz_120_ok") is False:
        stops.append("stage3.step3.post_vblank_not_120hz")
    if "app_ron_restored_exact" in s3 and s3.get("app_ron_restored_exact") is not True:
        stops.append("stage3.step3.app_ron_not_restored")

    for key in STAGE3_REDLINE_BOOL_KEYS:
        if key in red and red.get(key) is not True:
            stops.append("stage3.step3.redline_failed." + key)
    if "manifests_same" in red:
        ms = red.get("manifests_same")
        if not isinstance(ms, dict) or not ms or any(v is not True for v in ms.values()):
            stops.append("stage3.step3.manifests_changed")

    ext_delta = red.get("kernel_extended_delta")
    if isinstance(ext_delta, dict):
        all_ext_keys = list(STAGE3_EXTENDED_ERROR_KEYS) + [
            k for k in ext_delta if k not in STAGE3_EXTENDED_ERROR_KEYS
        ]
        for key in all_ext_keys:
            val = ext_delta.get(key)
            if type(val) is not int or val != 0:
                stops.append("stage3.step3.extended_kernel_error." + str(key))
    elif ext_delta is not None:
        stops.append("stage3.step3.invalid_extended_kernel_delta")

    if wd.get("aborted") is True:
        stops.append("stage3.watchdog.aborted")
    if wd.get("core_zero") is False:
        stops.append("stage3.watchdog.core_error_delta")
    if wd.get("extended_zero") is False:
        stops.append("stage3.watchdog.extended_error_delta")
    wd_deltas = wd.get("deltas")
    if isinstance(wd_deltas, dict):
        for grp in ("core", "extended"):
            sub = wd_deltas.get(grp)
            if isinstance(sub, dict) and any(type(v) is not int or v != 0 for v in sub.values()):
                stops.append("stage3.watchdog." + grp + "_delta_nonzero")

    # Clause verdicts & anti-false-pass consistency check
    cv = report.get("clause_verdicts")
    verdicts_out = None
    if cv is not None:
        if not isinstance(cv, dict):
            stops.append("stage3.invalid_clause_verdicts")
        else:
            verdicts_out = dict(cv)
            hdr_ready = bool(
                s2
                and s2.get("dsi_hdr_active") is True
                and isinstance(s2.get("etc_pq_lut"), dict)
                and s2["etc_pq_lut"].get("valid") is True
                and wd.get("aborted") is not True
                and red.get("zero_panel_dpu_errors") is True
            )
            w06 = s2.get("w0605_vulkan_layers") if isinstance(s2.get("w0605_vulkan_layers"), dict) else {}
            w21 = s2.get("w2105_framegen_coexistence") if isinstance(s2.get("w2105_framegen_coexistence"), dict) else {}
            for clause, verdict in cv.items():
                if verdict not in STAGE3_CLAUSE_VERDICTS:
                    stops.append("stage3.unknown_clause_verdict." + str(clause))
                elif verdict in STAGE3_FAIL_VERDICTS:
                    stops.append(f"stage3.clause_failed.{clause}.{verdict}")
                elif verdict == "PASS":
                    false_pass = not hdr_ready
                    if clause == "S03.05" and s2.get("s0305_qam_panel_checked") is False:
                        false_pass = True
                    elif clause == "W06.05" and w06.get("aurora_overlay_present") is False:
                        false_pass = True
                    elif clause == "W21.05" and w21.get("fg_active") is False:
                        false_pass = True
                    if false_pass:
                        stops.append("stage3.clause_false_pass." + str(clause))

    wave_stops, wave_gaps, rolling = _review_rolling_wave(report)
    stops.extend(wave_stops)
    gaps.extend(wave_gaps)
    decision = rolling["decision"]
    if decision is not None:
        if decision["rollback_triggered"]:
            # Recovery success does not erase the candidate failure.
            stops.append("stage3.rolling.candidate_failed")
        elif stops:
            stops.append("stage3.rolling.keep_with_stage3_failure")
            rolling["receipt_verified"] = False

    steps_present = [sid for sid, sec in STAGE3_STEPS if isinstance(report.get(sec), dict) and bool(report.get(sec))]
    summary = {
        "mode": "step1-only" if (s1 and not s2) else "full-3-step",
        "steps_present": steps_present,
        "default_off_gate_ok": default_off_ok,
        "hdr_restored_sdr": hdr_restored_sdr,
        "watchdog_aborted": bool(wd.get("aborted") is True),
        "errors_count": errors_count,
        "clause_verdicts": verdicts_out,
        "rolling_wave": rolling,
    }
    return list(dict.fromkeys(stops)), list(dict.fromkeys(gaps)), summary


def from_stage3_report(report, *, scope="fixture"):
    """Translate an already-saved stage3-hdr-lab-v1 report into a draft evidence record.

    Offline-only: populates only fields observed by qa_stage3_hdr_lab.py and leaves
    unobserved fields (photometer, backlight, journal prefix chain, same-flip plane-LUT
    binding, offline commit approvals) as None so review() never fabricates acceptance.
    """
    if not isinstance(report, dict) or report.get("schema") != STAGE3_SCHEMA:
        raise EvidenceError("unsupported stage3 report schema")
    if scope not in ("fixture", "panel"):
        raise EvidenceError("invalid evidence scope")

    data = template()
    data["scope"] = scope

    s0 = report.get("s0_baseline") if isinstance(report.get("s0_baseline"), dict) else {}
    s1 = report.get("step1_static_and_120hz_baseline") if isinstance(report.get("step1_static_and_120hz_baseline"), dict) else {}
    s2 = report.get("step2_optin_650nit_stress") if isinstance(report.get("step2_optin_650nit_stress"), dict) else {}
    s3 = report.get("step3_rollback_and_redlines") if isinstance(report.get("step3_rollback_and_redlines"), dict) else {}
    wd = report.get("watchdog") if isinstance(report.get("watchdog"), dict) else {}
    red = s3.get("redlines") if isinstance(s3.get("redlines"), dict) else {}
    stage3_stops, _, stage3_summary = _audit_stage3_contract(report)

    boot_id = s0.get("boot_id")
    if isinstance(boot_id, str) and boot_id:
        boot_sha = hashlib.sha256(boot_id.encode("utf-8")).hexdigest()
        data["baseline"]["boot_sha256"] = boot_sha
        if red.get("boot_same") is True:
            data["trial"]["boot_sha256"] = boot_sha
            data["restored"]["boot_sha256"] = boot_sha

    s0_sway = s0.get("sway") if isinstance(s0.get("sway"), dict) else {}
    base_wlr = s0_sway.get("wlroots_sha256")
    if SHA(base_wlr):
        data["baseline"]["compositor_sha256"] = base_wlr
    lab_sway = s2.get("lab_sway") if isinstance(s2.get("lab_sway"), dict) else {}
    if lab_sway.get("switched") is True:
        lab_status = lab_sway.get("status") if isinstance(lab_sway.get("status"), dict) else {}
        trial_wlr = lab_status.get("wlroots_sha256")
        if SHA(trial_wlr):
            data["trial"]["compositor_sha256"] = trial_wlr
    elif lab_sway.get("switched") is False and SHA(base_wlr):
        data["trial"]["compositor_sha256"] = base_wlr
    s3_sway = s3.get("sway_final") if isinstance(s3.get("sway_final"), dict) else {}
    restored_wlr = s3_sway.get("wlroots_sha256")
    if SHA(restored_wlr):
        data["restored"]["compositor_sha256"] = restored_wlr

    data["baseline"]["output"].update(
        _stage3_output(s1.get("sway_outputs_baseline"), s1.get("panel_modes"))
    )
    data["trial"]["output"].update(_stage3_output(s2.get("sway_outputs_optin")))
    data["restored"]["output"].update(
        _stage3_output(s3_sway.get("outputs"), s3.get("post_panel_modes"))
    )

    color_caps = s1.get("color_caps") if isinstance(s1.get("color_caps"), dict) else {}
    crtc_id = color_caps.get("panel_crtc") if POS(color_caps.get("panel_crtc")) else None
    for phase in PHASES:
        if crtc_id is not None:
            data[phase]["dri"]["crtc_id"] = crtc_id
        data[phase]["scanout"]["source_scope"] = scope

    s1_home = s1.get("home_planes") if isinstance(s1.get("home_planes"), dict) else {}
    s1_game = s1.get("baseline_game_planes") if isinstance(s1.get("baseline_game_planes"), dict) else None
    plane_b = _single_positive_plane(s1_game or s1_home)
    if plane_b is not None:
        data["baseline"]["dri"]["primary_plane_id"] = plane_b
    if s1_home or s1_game:
        home_ok = s1_home.get("direct_scanout_ok") if s1_home else None
        game_ok = s1_game.get("direct_scanout_ok") if s1_game is not None else True
        if home_ok is False or game_ok is False:
            data["baseline"]["scanout"]["result"] = "composited"
        elif home_ok is True and game_ok is True:
            data["baseline"]["scanout"]["result"] = "primary-aligned"
        else:
            data["baseline"]["scanout"]["result"] = "unverified"

    game_stress = s2.get("game_stress") if isinstance(s2.get("game_stress"), dict) else {}
    plane_candidates = [
        _single_positive_plane(game_stress.get(k))
        for k in ("full_planes", "resumed_planes", "post_stress_planes")
        if isinstance(game_stress.get(k), dict)
    ]
    non_null_planes = [p for p in plane_candidates if p is not None]
    if non_null_planes and len(set(non_null_planes)) == 1:
        data["trial"]["dri"]["primary_plane_id"] = non_null_planes[0]
    if game_stress:
        dual_ok = game_stress.get("dual_iface_ok")
        any_plane_lost = any(
            isinstance(game_stress.get(k), dict) and game_stress[k].get("direct_scanout_ok") is False
            for k in ("full_planes", "resumed_planes", "post_stress_planes")
        )
        if dual_ok is False or any_plane_lost:
            data["trial"]["scanout"]["result"] = "composited"
        elif dual_ok is True:
            data["trial"]["scanout"]["result"] = "primary-aligned"
        else:
            data["trial"]["scanout"]["result"] = "unverified"

    s3_planes = s3.get("post_home_planes") if isinstance(s3.get("post_home_planes"), dict) else {}
    plane_r = _single_positive_plane(s3_planes)
    if plane_r is not None:
        data["restored"]["dri"]["primary_plane_id"] = plane_r
    if s3_planes:
        post_ok = s3_planes.get("direct_scanout_ok")
        if post_ok is True:
            data["restored"]["scanout"]["result"] = "primary-aligned"
        elif post_ok is False:
            data["restored"]["scanout"]["result"] = "composited"
        else:
            data["restored"]["scanout"]["result"] = "unverified"

    base_core = (s0.get("kernel_counts") or {}).get("core") if isinstance(s0.get("kernel_counts"), dict) else None
    if isinstance(base_core, dict):
        data["baseline"]["journal"]["counts"] = map_stage3_core_counts(base_core)

    wd_latest_core = (wd.get("latest") or {}).get("core") if isinstance(wd.get("latest"), dict) else None
    if isinstance(wd_latest_core, dict):
        data["trial"]["journal"]["counts"] = map_stage3_core_counts(wd_latest_core)

    core_delta = red.get("kernel_core_delta")
    ext_delta = red.get("kernel_extended_delta")
    deltas_clean = True
    if isinstance(base_core, dict) and isinstance(core_delta, dict):
        final_core = {}
        valid_final = True
        for sources in STAGE3_CORE_ERROR_MAP.values():
            for key in sources:
                bval = base_core.get(key)
                dval = core_delta.get(key)
                if not UINT(bval) or type(dval) is not int:
                    valid_final = False
                    deltas_clean = False
                    break
                if dval != 0:
                    deltas_clean = False
                if bval + dval < 0:
                    valid_final = False
                    break
                final_core[key] = bval + dval
            if not valid_final:
                break
        if valid_final:
            data["restored"]["journal"]["counts"] = map_stage3_core_counts(final_core)
    elif core_delta is not None:
        deltas_clean = False

    if isinstance(ext_delta, dict):
        for key in list(STAGE3_EXTENDED_ERROR_KEYS) + [k for k in ext_delta if k not in STAGE3_EXTENDED_ERROR_KEYS]:
            val = ext_delta.get(key)
            if type(val) is not int or val != 0:
                deltas_clean = False
    elif ext_delta is not None:
        deltas_clean = False

    if s2:
        data["trial"]["hdr"]["target_nits"] = TARGET_NITS
        data["trial"]["hdr"]["path_result"] = "unverified"

    if (
        "stage3.step1.premature_hdr_active" in stage3_stops
        or "stage3.step1.default_off_gate_failed" in stage3_stops
    ):
        data["offline"]["offline_checks_clean"] = False

    rolling_verified = stage3_summary["rolling_wave"]["receipt_verified"]
    if s3 and rolling_verified is not None:
        rollback_ok = (
            rolling_verified is True
            and s3.get("tab_home_ok") is True
            and s3.get("runner_restored_exact") is True
            and s3.get("step3_120hz_direct_scanout_ok") is True
            and red.get("boot_same") is True
            and red.get("sway_wlroots_restored_exact") is True
            and red.get("all_ok") is True
            and red.get("zero_panel_dpu_errors") is True
            and wd.get("aborted") is not True
            and deltas_clean
            and not stage3_stops
        )
        data["controlled_trial"]["rollback_confirmed"] = bool(rollback_ok)
    elif stage3_stops:
        data["controlled_trial"]["rollback_confirmed"] = False

    return data


def _parse_json_object(raw, *, max_bytes, expected_schema, schema_error):
    def unique(pairs):
        out = dict(pairs)
        if len(pairs) != len(out):
            raise EvidenceError("duplicate JSON property")
        return out

    def int64(value):
        if len(value) > 20:
            raise EvidenceError("numeric field out of range")
        return int(value)

    def finite(value):
        result = float(value)
        if not math.isfinite(result):
            raise EvidenceError("non-finite number")
        return result

    if len(raw) > max_bytes:
        raise EvidenceError("evidence exceeds size limit")
    try:
        data = json.loads(
            raw.decode("utf-8"), object_pairs_hook=unique,
            parse_int=int64, parse_float=finite, parse_constant=finite,
        )
    except (UnicodeError, json.JSONDecodeError, RecursionError) as exc:
        raise EvidenceError("invalid UTF-8 or JSON") from exc
    if not isinstance(data, dict) or data.get("schema") != expected_schema:
        raise EvidenceError(schema_error)
    return data


def parse(raw):
    return _parse_json_object(
        raw,
        max_bytes=MAX_BYTES,
        expected_schema=SCHEMA,
        schema_error="unsupported evidence schema",
    )


def parse_stage3(raw):
    return _parse_json_object(
        raw,
        max_bytes=STAGE3_MAX_BYTES,
        expected_schema=STAGE3_SCHEMA,
        schema_error="unsupported stage3 report schema",
    )


def review_stage3(report, *, scope="fixture"):
    """Review an already-saved stage3-hdr-lab-v1 report offline without fabricating acceptance."""
    draft = from_stage3_report(report, scope=scope)
    result, _ = review(draft)
    stage3_stops, stage3_gaps, summary = _audit_stage3_contract(report)
    stops = list(dict.fromkeys(result["stop_reasons"] + stage3_stops))
    gaps = list(dict.fromkeys(result["evidence_gaps"] + stage3_gaps))
    result["stop_reasons"] = stops
    result["evidence_gaps"] = gaps
    result["stage3_summary"] = summary
    if stops:
        status, code = "STOP", 1
    elif result["unverified_fields"] or gaps:
        status, code = "BLOCKED", 2
    elif scope == "fixture":
        status, code = "FIXTURE_ONLY", 2
    else:
        status, code = "MANUAL_REVIEW_REQUIRED", 0
    result["status"] = status
    return result, code


def review(data):
    missing = []
    evidence = read_fields(data, FIELDS, "", missing)
    scope = evidence["scope"]
    stops = []
    unavailable = []
    deltas = {}
    measured_lower = None

    def expect(value, target, reason, issues=stops):
        if value is not None and value != target:
            issues.append(reason)

    for item in ("current_takeover_reviewed", "offline_checks_clean", "restore_procedure_reviewed"):
        expect(evidence["offline"][item], True, "offline." + item)
    expect(evidence["controlled_trial"]["rollback_confirmed"], True, "controlled_trial.rollback_confirmed")

    for name in PHASES:
        row = evidence[name]
        output, scanout, backlight = row["output"], row["scanout"], row["backlight"]
        expect(output["connector"], "DSI-1", name + ".wrong_connector")
        expect(output["active"], True, name + ".output_inactive")
        expect(output["mode_hz"], TARGET_MODE_HZ, name + ".mode_not_120hz")
        expect(row["blank_frame_observed"], False, name + ".blank_frame")
        expect(row["journal"]["complete"], True, name + ".journal_incomplete", unavailable)
        if scanout["result"] == "unverified":
            unavailable.append(name + ".no_direct_scanout_evidence")
        else:
            expect(scanout["result"], "primary-aligned", name + ".direct_scanout_lost")
        if scope is not None and scanout["source_scope"] is not None and scope != scanout["source_scope"]:
            unavailable.append(name + ".scanout_scope_mismatch")
        if row["window_id"] is not None:
            expect(scanout["window_id"], row["window_id"], name + ".scanout_wrong_window", unavailable)
            expect(row["dri"]["window_id"], row["window_id"], name + ".dri_wrong_window", unavailable)
        for key in ("requested", "actual"):
            if backlight["maximum"] is not None and backlight[key] is not None and backlight[key] > backlight["maximum"]:
                stops.append(name + ".backlight_out_of_range")

    for before, after in zip(PHASES, PHASES[1:]):
        a, b = evidence[before], evidence[after]
        pair = before + "_to_" + after
        ja, jb = a["journal"], b["journal"]
        for field in ("boot_sha256", "compositor_sha256"):
            if a[field] is not None:
                expect(b[field], a[field], pair + "." + field + "_changed")
        if a["captured_ns"] is not None and b["captured_ns"] is not None and b["captured_ns"] <= a["captured_ns"]:
            stops.append(pair + ".invalid_monotonic_order")
        if a["window_id"] is not None and a["window_id"] == b["window_id"]:
            unavailable.append(pair + ".reused_observation_window")
        if a["backlight"]["maximum"] is not None:
            expect(b["backlight"]["maximum"], a["backlight"]["maximum"], pair + ".backlight_maximum_changed")
        if a["backlight"]["requested"] is not None:
            expect(b["backlight"]["requested"], a["backlight"]["requested"], pair + ".requested_backlight_changed")
        continuous = (
            ja["complete"] is True and jb["complete"] is True
            and ja["basis_sha256"] is not None and ja["basis_sha256"] == jb["basis_sha256"]
            and a["boot_sha256"] is not None and a["boot_sha256"] == b["boot_sha256"]
            and a["captured_ns"] is not None and b["captured_ns"] is not None
            and a["captured_ns"] < b["captured_ns"]
            and ja["capture_sha256"] is not None and ja["capture_sha256"] == jb["verified_prefix_sha256"]
        )
        if not continuous:
            unavailable.append(pair + ".journal_continuity_unproven")
        deltas[pair] = {}
        for key in ERRORS:
            start, end = ja["counts"][key], jb["counts"][key]
            delta = end - start if continuous and start is not None and end is not None else None
            deltas[pair][key] = delta
            if delta is not None and delta != 0:
                stops.append(pair + "." + key + ("_counter_reset" if delta < 0 else "_new_error"))

    baseline, trial, restored = (evidence[p] for p in PHASES)
    if baseline["window_id"] is not None and baseline["window_id"] == restored["window_id"]:
        unavailable.append("baseline_to_restored.reused_observation_window")
    a, b = baseline["output"]["stable_state_sha256"], restored["output"]["stable_state_sha256"]
    if a is not None:
        expect(b, a, "restored.display_state_differs")
    if baseline["backlight"]["actual"] is not None:
        expect(restored["backlight"]["actual"], baseline["backlight"]["actual"], "restored.actual_backlight_differs")
    hdr = trial["hdr"]
    expect(hdr["target_nits"], TARGET_NITS, "trial.wrong_hdr_target")
    if hdr["path_result"] == "unverified":
        unavailable.append("trial.no_same_window_plane_lut_evidence")
    else:
        expect(hdr["path_result"], "plane-lut-consistent", "trial.no_plane_lut_binding")
    if trial["scanout"]["evidence_sha256"] is not None:
        expect(hdr["binding_report_sha256"], trial["scanout"]["evidence_sha256"],
               "trial.lut_and_scanout_reports_differ", unavailable)
    if trial["window_id"] is not None:
        expect(hdr["measurement_window_id"], trial["window_id"], "trial.photometer_wrong_window", unavailable)
    if hdr["peak_cd_m2"] is not None and hdr["uncertainty_cd_m2"] is not None:
        if hdr["uncertainty_cd_m2"] > hdr["peak_cd_m2"] or hdr["uncertainty_cd_m2"] == 0:
            unavailable.append("trial.invalid_photometer_uncertainty")
        elif (trial["window_id"] is not None and trial["window_id"] == hdr["measurement_window_id"]
              and hdr["photometer_evidence_sha256"] is not None):
            measured_lower = hdr["peak_cd_m2"] - hdr["uncertainty_cd_m2"]
            if measured_lower < TARGET_NITS:
                stops.append("trial.measured_lower_bound_below_650")

    if stops:
        status, code = "STOP", 1
    elif missing or unavailable:
        status, code = "BLOCKED", 2
    elif scope == "fixture":
        status, code = "FIXTURE_ONLY", 2
    else:
        status, code = "MANUAL_REVIEW_REQUIRED", 0
    return {
        "schema": "odin3-hdr-lab-review-v1", "status": status, "scope": scope,
        "unverified_fields": missing, "evidence_gaps": unavailable, "stop_reasons": stops,
        "error_deltas": deltas, "measured_lower_cd_m2": measured_lower,
        "device_actions_performed": False, "device_acceptance": "not_verified",
    }, code


def _read_saved_bytes(path, *, max_bytes):
    if path.startswith(("\\\\", "//")):
        raise EvidenceError("input must be a saved local regular file")
    resolved = Path(path).resolve(strict=True)
    # This tool does not collect live evidence or accept explicit UNC locations.
    if (str(resolved).startswith("\\\\") or not resolved.is_file()
            or (resolved.anchor == "/" and len(resolved.parts) > 1 and resolved.parts[1] in {"dev", "proc", "sys"})):
        raise EvidenceError("input must be a saved local regular file")
    with resolved.open("rb") as source:
        return source.read(max_bytes + 1)


def read_saved(path):
    return parse(_read_saved_bytes(path, max_bytes=MAX_BYTES))


def read_saved_stage3(path):
    return parse_stage3(_read_saved_bytes(path, max_bytes=STAGE3_MAX_BYTES))


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("plan", help="print an offline lab plan, no actions")
    commands.add_parser("template", help="print a blank evidence record with unknown fields")
    commands.add_parser("stage3-contract", help="print the offline Stage 3 SSoT contract summary")
    validate = commands.add_parser("validate", help="review an already saved evidence record")
    validate.add_argument("evidence")
    review_s3 = commands.add_parser("review-stage3", help="review an already saved stage3-hdr-lab-v1 report")
    review_s3.add_argument("report")
    review_s3.add_argument("--scope", choices=("fixture", "panel"), default="fixture")
    args = parser.parse_args(argv)
    if args.command == "plan":
        report, code = plan(), 0
    elif args.command == "template":
        report, code = template(), 0
    elif args.command == "stage3-contract":
        report, code = stage3_contract(), 0
    elif args.command == "review-stage3":
        try:
            report, code = review_stage3(read_saved_stage3(args.report), scope=args.scope)
        except OSError:
            report, code = {"status": "INVALID", "reason": "evidence file unreadable"}, 2
        except EvidenceError as exc:
            report, code = {"status": "INVALID", "reason": str(exc)}, 2
    else:
        try:
            report, code = review(read_saved(args.evidence))
        except OSError:
            report, code = {"status": "INVALID", "reason": "evidence file unreadable"}, 2
        except EvidenceError as exc:
            report, code = {"status": "INVALID", "reason": str(exc)}, 2
    print(json.dumps(report, indent=2, ensure_ascii=True, allow_nan=False))
    return code


if __name__ == "__main__":
    sys.exit(main())
