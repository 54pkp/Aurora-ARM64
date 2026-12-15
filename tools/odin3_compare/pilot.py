"""Dry-run only. Generate the fixed panel pilot or audit its redacted JSON receipts."""
import argparse
import hashlib
import json
import re
import sys

from .inputs import STAGES, require
from .plan import PILOT, _unique, build_plan, validate_plan
from .ranking import _arm, _balanced
from .summary import compare

PREFLIGHT = ("authorization_confirmed", "free_dedicated_seat", "private_home_and_bus",
             "internal_panel_only", "no_other_clients", "rollback_available")
END = ("baseline_rechecked", "brightness_restored", "mode_restored", "session_clean")
EXTRA = ("menu_visible", "focus_returned", "independent_kms", "clean_exit")


def _same(a, b):
    return json.dumps(a, sort_keys=True, allow_nan=False) == json.dumps(b, sort_keys=True, allow_nan=False)


def generate(batch):
    require(isinstance(batch, str) and re.fullmatch("[0-9a-f]{32}", batch), "匿名批次编号无效")
    plan = build_plan(stage="pilot")
    validate_plan(plan, stage="pilot")
    block, = plan["blocks"]
    order = [arm for row in block["rounds"] for arm in row]
    require(_balanced(order, set(PILOT)), "轮换失衡")
    slots = []
    for i, arm in enumerate(order):
        token = hashlib.sha256(f'{batch}/{block["batch"]}/{i+1}/{arm}'.encode()).hexdigest()[:32]
        slots.append(dict(trial=i+1, round=i//3+1, position=i%3+1, arm=arm, pilot_id=token))
    return dict(kind="odin3-pilot-v1", dry_run=True, batch=batch, targets=block["targets"],
                slots=slots, preflight=dict.fromkeys((*PREFLIGHT, *plan["match_within_block"])),
                checks={s["pilot_id"]: dict.fromkeys((*plan["verify_per_trial"], *EXTRA, "interrupted")) for s in slots},
                round_end=[dict(round=i, last_id=slots[3*i-1]["pilot_id"], **dict.fromkeys(END))
                           for i in range(1, 4)],
                archive=None)


def _missing(data, fields):
    return [k for k in fields if not isinstance(data, dict) or data.get(k) is not True]


class _Blocked(ValueError):
    pass


def _trial(archive, row, slot, targets, reference):
    def check(ok, reason):
        if not ok:
            raise _Blocked(reason)

    check(isinstance(row, dict) and "exit_code" not in row, "未完成")
    check(row.get("pilot_id") == slot["pilot_id"] and _arm(row) == slot["arm"], "槽位不符")
    if "selection" in row:
        e = row["selection"]
        check(e.get("pilot_id") == slot["pilot_id"] and _same(e.get("trial"), slot["trial"])
                and e.get("role") == "main" and e.get("trace") is False
                and e.get("controls_verified") is True and isinstance(e.get("block"), str)
                and e["block"].strip() and e["block"] == reference.setdefault("block", e["block"])
                and e.get("effect_profile") == targets["enhancement"], "补充证据不符")
    # Keep single-run evidence local. An aggregate can hide a failed slot.
    for src in (archive, archive.get("comparison", {}), row.get("comparison", {}), row):
        check(src.get("status", "ok") == "ok" and not src.get("software")
                and src.get("enhancement", "off") == "off" and src.get("trace", "off") == "off",
                "条件不符")
    group, = compare([dict(archive, runs=[row])])["groups"]
    c = group["conditions"]
    result, = group["rows"]
    keys = ("scope", "workload", "instant", "warmup", "output_hz", "fps", "buffer",
            "output_transform", "wl_transform", "rgb_bits", "alpha_bits", "submitted", "streak_frames")
    check(not group["unknown"] and all(_same(c[k], targets[k]) for k in keys)
            and c["trace"] == "off",
            "条件不符")
    mode = c["panel_timing"]
    check(max(mode["htotal"], mode["vtotal"]) <= 65535
            and all(c["versions"].get(k) for k in ("client_version", "probe_version"))
            and result["compositor_version"] and result["renderer"] not in (None, "software"),
            "缺模式或版本")
    build = [result["renderer"], result["compositor_version"]]
    check(c == reference.setdefault("conditions", c)
            and build == reference.setdefault(slot["arm"], build), "版本或模式漂移")
    phases = row["phases"]
    check(type(row.get("atomic_failures")) is int and row["atomic_failures"] == 0
            and not result["timed_out"] and row.get("opening_ms") is not None
            and row.get("teardown_ms") is not None
            and all(p["submitted"] == p["presented"] == p["hardware"] >= 2
                    and p.get("refresh_ns") and all(abs(t * c["output_hz"] - 10**9) <= 10**7
                                                    for t in p["refresh_ns"])
                    and result["phases"][k]["interval_ms_runs"]
                    and result["phases"][k]["latency_ms_runs"]
                    for k, p in ((s, phases[s]) for s in STAGES)), "呈现证据不足")
    menu = phases["menu"]
    check(type(menu.get("observations")) is int and menu["observations"] >= 3
            and len(menu["planes"]) == 1 and len(menu["planes"][0]) == 8
            and menu["planes"][0][-2:] == [1080, 1920], "菜单观测不足")
    plane, fmt, rotation, modifier, w, h, _, _ = menu["planes"][0]
    check(type(plane) is int and 0 < plane < 2**32 and type(rotation) is int
            and isinstance(fmt, str) and len(fmt.strip()) == 4
            and isinstance(modifier, str) and modifier.strip()
            and (w, h, rotation) in ((1080, 1920, 1), (1920, 1080, 8)), "菜单观测不足")
    interruption = row.get("zero_copy_interruption")
    direct = bool(result["landscape_consistent_runs"] == 1 and (
        (interruption is True and menu["verdict"] == "no-zero-copy"
         and row.get("paced_zero_after_close_ms") is not None)
        or (interruption is False and result["phases"]["menu"]["consistent_runs"] == 1)))
    return dict(scanout_ready=direct, zero_copy_interruption=interruption,
                consistent={k: result["phases"][k]["consistent_runs"] == 1 for k in STAGES})


def audit(batch, form):
    expected = generate(batch)
    require(isinstance(form, dict) and all(_same(form.get(k), expected[k]) for k in
            ("kind", "dry_run", "batch", "targets", "slots")), "计划与固定轮换不符")
    checks, ends = form["checks"], form["round_end"]
    require(isinstance(checks, dict) and checks.keys() == expected["checks"].keys()
            and isinstance(ends, list) and len(ends) == 3, "回执集合不符")
    archive = form.get("archive") or {}
    rows = archive.get("runs", [])
    require(isinstance(rows, list), "归档行无效")
    preflight = _missing(form.get("preflight"), expected["preflight"])
    blockers = []
    if len(rows) != 9:
        blockers.append("trial_count")
    if archive.get("brightness_restored") is not True:
        blockers.append("brightness_restored")
    rounds, reference = [], {}
    for i, end in enumerate(ends):
        require(isinstance(end, dict) and _same(end.get("round"), i+1)
                and end.get("last_id") == expected["round_end"][i]["last_id"], "轮次不符")
        trials = []
        for slot in expected["slots"][3*i:3*i+3]:
            token = slot["pilot_id"]
            fields = expected["checks"][token]
            check = checks[token]
            missing = _missing(check, [k for k in fields if k != "interrupted"])
            interrupted = check.get("interrupted") if isinstance(check, dict) else None
            if interrupted is not False:
                missing.append("interrupted" if interrupted is True else "interrupt_unknown")
            try:
                status = _trial(archive, rows[slot["trial"]-1], slot, expected["targets"], reference)
            except (ValueError, TypeError, AttributeError, KeyError, IndexError, OverflowError) as exc:
                missing.append(str(exc) if isinstance(exc, _Blocked) else "trial_evidence")
                status = dict(scanout_ready=False, zero_copy_interruption=None, consistent=None)
            if missing:
                status["scanout_ready"] = False
            trials.append(dict(**slot, blockers=missing, **status))
        gaps = _missing(end, END)
        ready = not preflight and not gaps and not any(t["blockers"] for t in trials)
        rounds.append(dict(round=i+1, trials=trials, blockers=gaps, capture_ready=ready,
                           scanout_ready=ready and all(t["scanout_ready"] for t in trials)))
    ready = not blockers and all(r["capture_ready"] for r in rounds)
    return dict(dry_run=True, preflight_missing=preflight, blockers=blockers, rounds=rounds,
                capture_ready=ready, scanout_ready=ready and all(r["scanout_ready"] for r in rounds))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--batch", required=True)
    parser.add_argument("--check", action="store_true", help="audit completed form on stdin")
    args = parser.parse_args()
    try:
        if args.check:
            result = audit(args.batch, json.load(sys.stdin, object_pairs_hook=_unique))
        else:
            result = generate(args.batch)
    except (ValueError, TypeError, KeyError, IndexError, AttributeError, RecursionError):
        parser.error("计划或回执格式无效，请核对批次、轮换和字段")
    print(json.dumps(result, indent=2, allow_nan=False))
    if args.check and not result["capture_ready"]:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
