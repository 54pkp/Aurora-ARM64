"""D04.11 supervised native UI capture and offline evidence check (never a PASS issuer)."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import struct
import subprocess
import sys
import time

from qa_common import device_only, output_path, parse_decky_management_telemetry

STEPS = {
    "baseline": "Open QAM > Decky > Manage plugins. Show the isolated dummy at its old version.",
    "review-cancel": "Select the dummy's Upgrade (Local ZIP) and open the approved failing fixture ZIP.",
    "cancelled": "Physically activate Cancel; capture the returned management page.",
    "review-confirm": "Open the same ZIP again from the dummy's management detail.",
    "outcome": "Physically move focus to Upgrade, activate once on a later frame, and wait for the terminal notice.",
    "refreshed": "Activate Refresh once; capture the fresh observation. Do not send another upgrade or reload.",
}
ACTIONS = ("select_zip", "cancel_review", "select_zip", "confirm_review", "refresh")
PNG_LIMIT = 12 * 1024 * 1024
JSON_LIMIT = 32 * 1024
EVIDENCE_SCHEMA = 2


def digest(raw):
    return hashlib.sha256(raw).hexdigest()


def hex_id(value, size=64):
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{%d}" % size, value) is not None


def count(value):
    return type(value) is int and 0 <= value < 2**63


def png_ok(raw):
    return (24 <= len(raw) <= PNG_LIMIT and raw[:16] == b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR"
            and struct.unpack(">II", raw[16:24]) == (1920, 1080))


def read_small(path, limit):
    with path.open("rb") as src:
        raw = src.read(limit + 1)
    if len(raw) > limit:
        raise ValueError(f"oversize evidence: {path.name}")
    return raw


def json_obj(raw):
    value = json.loads(raw)
    if not isinstance(value, dict):
        raise ValueError("expected an evidence object")
    return value


def run_dir(run):
    if not re.fullmatch(r"d0411-[A-Za-z0-9][A-Za-z0-9_-]{0,48}", run):
        raise ValueError("run name must start with d0411-")
    return output_path(Path(run))


def template(run):
    """Blank observation contract; all source receipts must be supplied by QA."""
    fields = ("package_sha256", "neighbor_disk_sha256", "neighbor_loader_sha256", "saved_grants_sha256",
              "transition", "grant_epoch", "loader_plugin_version")
    return {"schema": EVIDENCE_SCHEMA, "run": run, "source": "supervised-native-isolated-fixture",
            "boot_sha256": None, "binary_sha256": None, "commit": None, "ui_trace_sha256": None,
            "loader_trace_sha256": None, "disk_trace_sha256": None, "heartbeat_trace_sha256": None,
            "ui_actions": [{"action": action, "at_ns": None} for action in ACTIONS],
            "baseline": dict.fromkeys(fields), "cancelled": dict.fromkeys(fields),
            "baseline_backend": dict.fromkeys(("package_sha256", "process_identity_sha256",
                                               "started_ns", "heartbeat_observed_ns")),
            "cancel_writes": dict.fromkeys(("live_package", "saved_grants", "loader")),
            "reviewed_package_sha256": None,
            "published_candidate": dict.fromkeys(("package_sha256", "transition", "grant_epoch", "published_at_ns")),
            "confirm_writes": dict.fromkeys(("reload_candidate", "extra_loader_mutations",
                                             "attempt_sha256", "reload_at_ns")),
            "native_result": None, "stale_result_shown_before_refresh": None,
            "candidate_failure": dict.fromkeys(("attempt_sha256", "package_sha256", "transition", "failed_at_ns", "kind")),
            "disk_restored_at_ns": None,
            "refreshed": dict.fromkeys(fields),
            "restored_backend": dict.fromkeys(("package_sha256", "process_identity_sha256",
                                               "disk_transition", "started_ns", "heartbeat_samples_ns")),
            "management_telemetry": None}


def capture(run, phase, delay, isolated_fixture):
    if not isolated_fixture or not 2 <= delay <= 60:
        raise ValueError("capture requires --isolated-fixture and a 2–60 second delay")
    device_only()
    os.umask(0o077)
    directory = run_dir(run)
    directory.mkdir(parents=True, mode=0o700, exist_ok=True)
    info = directory.stat()
    if info.st_uid != os.geteuid() or stat.S_IMODE(info.st_mode) & 0o077:
        raise ValueError("capture directory must be private to the operator")
    index = tuple(STEPS).index(phase)
    existing = [name for name in STEPS if output_path(Path(run) / f"{name}.json").is_file()]
    if existing != list(STEPS)[:index]:
        raise ValueError("capture is out of order; create a new run after an incomplete or repeated step")
    image = output_path(Path(run) / f"{phase}.png")
    record = output_path(Path(run) / f"{phase}.json")
    if image.exists() or record.exists():
        raise ValueError("capture will not overwrite evidence")
    print(f"{STEPS[phase]} Capture in {delay}s; keep the native QA session focused.", file=sys.stderr, flush=True)
    time.sleep(delay)
    boot = digest(read_small(Path("/proc/sys/kernel/random/boot_id"), 128).strip())
    start = time.monotonic_ns()
    frame = subprocess.run(["grim", "-o", "DSI-1", "-t", "png", "-"],
                           stdin=subprocess.DEVNULL, capture_output=True, timeout=8, check=True).stdout
    end = time.monotonic_ns()
    if not png_ok(frame):
        raise ValueError("physical DSI-1 1920x1080 PNG not available")
    evidence = {"run": run, "phase": phase, "source": "grim:DSI-1", "boot_sha256": boot,
                "begin_ns": start, "end_ns": end, "frame_sha256": digest(frame)}
    with image.open("xb") as dst:
        dst.write(frame)
    with record.open("x", encoding="utf-8", newline="\n") as dst:
        dst.write(json.dumps(evidence, sort_keys=True) + "\n")
    return evidence


def frame_chain(run, frames):
    if not isinstance(frames, list) or len(frames) != len(STEPS):
        raise ValueError("missing ordered native frames")
    boot = None
    previous_end = -1
    for phase, frame in zip(STEPS, frames):
        if not isinstance(frame, dict) or frame.get("run") != run or frame.get("phase") != phase:
            raise ValueError("wrong run or phase")
        if frame.get("source") != "grim:DSI-1" or not hex_id(frame.get("frame_sha256")):
            raise ValueError("missing native frame origin or digest")
        if not hex_id(frame.get("boot_sha256")) or boot not in (None, frame["boot_sha256"]):
            raise ValueError("missing or mixed boot")
        boot = frame["boot_sha256"]
        begin, end = frame.get("begin_ns"), frame.get("end_ns")
        if not count(begin) or not count(end) or not previous_end < begin < end:
            raise ValueError("unordered/overlapping frames")
        previous_end = end
    return boot


def require_fields(observed, fields, test):
    if not isinstance(observed, dict) or any(not test(observed.get(k)) for k in fields):
        raise ValueError("missing evidence fields: " + ", ".join(fields))


def verify_management_telemetry(telemetry, expected_native_result):
    """Validate optional read-only Decky management & Loader health telemetry."""
    if not isinstance(telemetry, dict):
        raise ValueError("invalid management_telemetry container")
    parsed = {}
    for phase in STEPS:
        item = parse_decky_management_telemetry(telemetry.get(phase))
        if item is None:
            raise ValueError(f"missing or invalid management_telemetry for phase: {phase}")
        parsed[phase] = item
    problems = []
    for phase, item in parsed.items():
        if not item["open"]:
            problems.append(f"management telemetry not open during phase {phase}")
        if item["loader_health"]["backend_health_verified"]:
            problems.append(f"Loader metadata falsely claimed backend_health_verified in phase {phase}")
    base = parsed["baseline"]
    if (base["route"] != "catalog_list" or not base["loader_health"]["connected"]
            or not base["loader_health"]["version_supported"]
            or base["loader_health"]["inconsistent_count"] != 0):
        problems.append("baseline management telemetry does not show a healthy connected catalog")
    for review_phase in ("review-cancel", "review-confirm"):
        rev = parsed[review_phase]
        if rev["route"] != "stage_review" or rev["stage_operation"] != "upgrade":
            problems.append(f"{review_phase} telemetry did not witness upgrade stage_review")
    cancelled = parsed["cancelled"]
    if (cancelled["route"] not in ("plugin_detail", "catalog_list")
            or cancelled["stage_operation"] is not None
            or cancelled["pending_upgrade_reconcile"]):
        problems.append("cancelled management telemetry retained an active upgrade stage")
    outcome = parsed["outcome"]
    if outcome["notice"] != expected_native_result or outcome["stage_synced"]:
        problems.append("outcome management telemetry disagrees with native_result or claimed sync")
    refreshed = parsed["refreshed"]
    if (not refreshed["loader_health"]["connected"]
            or not refreshed["loader_health"]["version_supported"]
            or refreshed["loader_health"]["inconsistent_count"] != 0
            or refreshed["stage_synced"]):
        problems.append("refreshed management telemetry does not show clean read-only Loader reconciliation")
    return problems


def verify(run, frames, evidence):
    boot = frame_chain(run, frames)
    if (evidence.get("schema") != EVIDENCE_SCHEMA or evidence.get("run") != run or evidence.get("boot_sha256") != boot
            or evidence.get("source") != "supervised-native-isolated-fixture"):
        raise ValueError("wrong evidence schema, run, boot or source")
    require_fields(evidence, ("binary_sha256", "ui_trace_sha256", "loader_trace_sha256",
                              "disk_trace_sha256", "heartbeat_trace_sha256"), hex_id)
    if not hex_id(evidence.get("commit"), 40):
        raise ValueError("missing tested binary commit")
    events = evidence.get("ui_actions")
    if not isinstance(events, list) or len(events) != len(ACTIONS):
        raise ValueError("an independent native input trace must include the five real activations")
    for i, (name, event) in enumerate(zip(ACTIONS, events)):
        if not isinstance(event, dict) or event.get("action") != name:
            raise ValueError("out-of-order action: " + name)
        when = event.get("at_ns")
        if not count(when) or not frames[i]["end_ns"] < when < frames[i+1]["begin_ns"]:
            raise ValueError("action not bracketed by its native frames: " + name)

    before, cancel, final = (evidence.get(k) for k in ("baseline", "cancelled", "refreshed"))
    hashes = ("package_sha256", "neighbor_disk_sha256", "neighbor_loader_sha256", "saved_grants_sha256")
    generations = ("transition", "grant_epoch")
    for phase in (before, cancel, final):
        require_fields(phase, hashes, hex_id)
        require_fields(phase, generations, count)
        require_fields(phase, ("loader_plugin_version",), lambda s: isinstance(s, str) and 0 < len(s) <= 64)
    candidate = evidence.get("published_candidate")
    require_fields(candidate, ("package_sha256",), hex_id)
    require_fields(candidate, (*generations, "published_at_ns"), count)
    if not (before["transition"] < candidate["transition"] and before["grant_epoch"] < candidate["grant_epoch"]
            and before["package_sha256"] != candidate["package_sha256"]
            and candidate["package_sha256"] == evidence.get("reviewed_package_sha256")):
        raise ValueError("no distinct reviewed candidate generation was observed on disk")

    cancel_writes = evidence.get("cancel_writes")
    require_fields(cancel_writes, ("live_package", "saved_grants", "loader"), count)
    counts = evidence.get("confirm_writes")
    require_fields(counts, ("reload_candidate", "extra_loader_mutations"), count)
    failure = evidence.get("native_result")
    if failure not in ("backend_unknown", "disk_restored", "restored_grants_pending", "recovery_unconfirmed", "unknown"):
        raise ValueError("missing observed native terminal receipt")
    failures = []
    if before != cancel or any(cancel_writes[key] for key in ("live_package", "saved_grants", "loader")):
        failures.append("cancel did not preserve the observed code/state/grants or had live writes")
    if not counts["reload_candidate"]:
        raise ValueError("the Loader failure path was not exercised")
    if counts["reload_candidate"] != 1 or counts["extra_loader_mutations"] != 0:
        failures.append("unexpected replay or Loader mutation")
    if failure != "disk_restored" or final["package_sha256"] != before["package_sha256"]:
        failures.append("UI receipt and fresh disk readback do not both show exact old bytes restored")
    if not (candidate["transition"] < final["transition"] and candidate["grant_epoch"] < final["grant_epoch"]):
        failures.append("recovery is not a new generation beyond the failed candidate")
    if final["loader_plugin_version"] != before["loader_plugin_version"]:
        failures.append("fresh Loader version is not the restored version")
    if any(final[k] != before[k] for k in ("neighbor_disk_sha256", "neighbor_loader_sha256")):
        failures.append("sibling disk or Loader state changed")
    if evidence.get("stale_result_shown_before_refresh") is not False:
        failures.append("stale/unknown candidate result in management or outer picker before Refresh")

    # A fresh Loader catalog and a newer observation time on an old heartbeat
    # do not identify a recovered process. Bind the independent observations to
    # the exact failed reload and its later disk generation before manual review.
    baseline_backend = evidence.get("baseline_backend")
    require_fields(baseline_backend, ("package_sha256", "process_identity_sha256"), hex_id)
    require_fields(baseline_backend, ("started_ns", "heartbeat_observed_ns"), count)
    if (baseline_backend["package_sha256"] != before["package_sha256"]
            or not baseline_backend["started_ns"] < baseline_backend["heartbeat_observed_ns"] <= frames[0]["end_ns"]):
        failures.append("no independently observed baseline instance of the old code")

    require_fields(counts, ("attempt_sha256",), hex_id)
    require_fields(counts, ("reload_at_ns",), count)
    candidate_failure = evidence.get("candidate_failure")
    require_fields(candidate_failure, ("attempt_sha256", "package_sha256"), hex_id)
    require_fields(candidate_failure, ("transition", "failed_at_ns"), count)
    require_fields(candidate_failure, ("kind",), lambda kind: isinstance(kind, str) and bool(kind))
    if (candidate_failure["kind"] not in ("launch_failed", "exited_before_ready")
            or candidate_failure["attempt_sha256"] != counts["attempt_sha256"]
            or candidate_failure["package_sha256"] != candidate["package_sha256"]
            or candidate_failure["transition"] != candidate["transition"]):
        failures.append("no independent terminal failure tied to this candidate reload")
    restored_at = evidence.get("disk_restored_at_ns")
    if not count(restored_at):
        raise ValueError("missing observed disk restoration time")
    if not (events[3]["at_ns"] < candidate["published_at_ns"] < counts["reload_at_ns"]
            < candidate_failure["failed_at_ns"] < restored_at <= frames[-2]["begin_ns"]):
        failures.append("candidate publish, reload, terminal failure and disk restoration are not ordered within Confirm")

    backend = evidence.get("restored_backend")
    require_fields(backend, ("package_sha256", "process_identity_sha256"), hex_id)
    require_fields(backend, ("disk_transition", "started_ns"), count)
    samples = backend.get("heartbeat_samples_ns")
    if (not isinstance(samples, list) or len(samples) != 2 or not all(map(count, samples))
            or not frames[-2]["end_ns"] < samples[0] < samples[1] <= frames[-1]["end_ns"]
            or not restored_at < backend["started_ns"] < samples[0]
            or backend["process_identity_sha256"] == baseline_backend["process_identity_sha256"]
            or backend["disk_transition"] != final["transition"]
            or backend["package_sha256"] != before["package_sha256"]):
        failures.append("no fresh advancing heartbeat from a distinct restored instance in the recovered disk generation")
    if evidence.get("management_telemetry") is not None:
        failures.extend(verify_management_telemetry(evidence["management_telemetry"], failure))
    return {"verdict": "NO_GO" if failures else "REVIEW_READY", "pass": False,
            "problems": failures,
            "limit": "Verify redacted source traces and native frames independently; this checker never issues PASS."}


def check(run):
    run_dir(run)
    frames = []
    for phase in STEPS:
        record = output_path(Path(run) / f"{phase}.json")
        image = output_path(Path(run) / f"{phase}.png")
        frame = json_obj(read_small(record, JSON_LIMIT))
        raw = read_small(image, PNG_LIMIT)
        if not png_ok(raw) or digest(raw) != frame.get("frame_sha256"):
            raise ValueError(f"{phase}: missing original or SHA-256 mismatch")
        frames.append(frame)
    evidence = json_obj(read_small(output_path(Path(run) / "observations.json"), JSON_LIMIT))
    return verify(run, frames, evidence)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("plan", help="print native steps with no device or filesystem I/O")
    cap = sub.add_parser("capture", help="read one frame after supervised real UI input")
    cap.add_argument("run")
    cap.add_argument("phase", choices=STEPS)
    cap.add_argument("--delay", type=int, default=12)
    cap.add_argument("--isolated-fixture", action="store_true")
    blank = sub.add_parser("template", help="print blank observation JSON")
    blank.add_argument("run")
    review = sub.add_parser("check", help="offline read-only check of one captured run")
    review.add_argument("run")
    args = parser.parse_args(argv)
    try:
        if args.command == "plan":
            result = {"device_io": False, "steps": STEPS, "observed_native_actions": ACTIONS, "pass": False}
        elif args.command == "template":
            run_dir(args.run)
            result = template(args.run)
        elif args.command == "capture":
            result = capture(args.run, args.phase, args.delay, args.isolated_fixture)
        else:
            result = check(args.run)
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError, RecursionError) as exc:
        print(json.dumps({"verdict": "UNKNOWN", "pass": False, "reason": str(exc)}, ensure_ascii=False))
        return 2
    print(json.dumps(result, indent=2, ensure_ascii=False))
    return int(result.get("verdict") == "NO_GO")


if __name__ == "__main__":
    sys.exit(main())
