#!/usr/bin/env python3
"""Summarize one physical run without copying titles, PID, logs or boot time."""

import argparse
import hashlib
import json
from pathlib import Path

PHASES = ("full", "menu", "resumed")


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def summarize(trial):
    require(
        trial["scope"] == "panel" and trial["scanout"]["scope"] == "panel",
        "physical run required",
    )
    require(
        trial["name"] in ("sway", "sway-vk", "kwin")
        and trial["lab"] in ("stock", "on", "off"),
        "unknown display",
    )
    report = trial["report"]
    result = {
        "compositor": trial["name"],
        "variant": trial["lab"],
        "pre_rotated": trial["pre_rotate"],
        "output_hz": trial["output_hz"],
    }
    for key in (
        "buffer",
        "wl_transform",
        "rgb_bits",
        "alpha_bits",
        "opening_ms",
        "teardown_ms",
        "first_zero_after_close_ms",
        "sustained_zero_after_close_ms",
        "streak_frames",
    ):
        result[key] = report[key]
    measured = report["measured"]
    require(
        measured["presented"] + measured["discarded"] + measured["timed_out"]
        == measured["submitted"],
        "incomplete presentation counts",
    )
    result["totals"] = {
        key: measured[key]
        for key in (
            "submitted",
            "presented",
            "discarded",
            "timed_out",
            "missed_slots",
            "zero_copy",
            "vsync",
            "hw_clock",
            "hw_completion",
        )
    }
    require(
        result["totals"]["zero_copy"] <= measured["presented"],
        "inconsistent zero-copy counts",
    )
    phases = {}
    st = trial["scanout"]["physical"]
    for stage in PHASES:
        entry = report["phases"][stage]
        status = st[stage]
        records = trial["observations"][stage]
        trace = status.get("flip_trace")
        require(
            len(records) == len(status["samples"]) and records,
            "different observation counts",
        )
        require(
            0 <= entry["zero"] <= entry["presented"]
            and entry["longest_zero"] <= entry["zero"],
            "invalid zero-copy phase",
        )
        stats = {
            k: entry[k]
            for k in (
                "submitted",
                "presented",
                "zero",
                "longest_zero",
                "hardware",
                "long",
                "interval_ms",
                "latency_ms",
            )
        }
        stats["verdict"] = status["verdict"]
        if status["verdict"] == "primary-consistent":
            require(
                entry["presented"] == entry["hardware"] == entry["zero"]
                and entry["longest_zero"] >= report["streak_frames"]
                and status["framebuffers"] >= 2,
                "insufficient direct evidence",
            )
        if trace:
            if trace["state"] == "aligned":
                require(
                    trace["matched"] == trace["expected"] == entry["presented"]
                    and not trace["duplicate"],
                    "incomplete DRM matches",
                )
            stats["flips"] = {
                key: trace.get(key)
                for key in (
                    "state",
                    "matched",
                    "expected",
                    "snapshots",
                    "duplicate",
                    "framebuffers",
                    "requested_rotation",
                )
            }
        stats["observations"] = len(records)
        stats["planes"] = sorted(
            {
                (
                    p["plane"],
                    p["fourcc"],
                    p["rotation_mask"],
                    p["modifier"],
                    *p["buffer"],
                    *p["destination"],
                )
                for v in records
                for p in v["planes"]
                if p["type"] == "primary" and p["stable"]
            }
        )
        phases[stage] = stats
    require(
        sum(v["presented"] for v in phases.values()) <= measured["presented"],
        "overlapping phases",
    )
    result["phases"] = phases
    obs = [trial["resources"][k] for k in PHASES]
    start, end = obs[0], obs[-1]
    elapsed = end["time_ns"] - start["time_ns"]
    require(elapsed > 0 and end["ticks"] >= start["ticks"], "nonmonotonic CPU samples")
    result["cpu_one_core_pct"] = round(
        (end["ticks"] - start["ticks"]) * 1e11 / (trial["tick_hz"] * elapsed), 2
    )
    result["pss_kib"] = [p["pss_kb"] for p in obs]
    result["atomic_failures"] = trial["log_counts"]["atomic commit failed"]
    return result


def overview(raw):
    rows = [json.loads(s) for s in raw.splitlines() if s.strip()]
    require(
        len(rows) > 2 and rows[0].get("start") is True and rows[-1].get("end") is True,
        "incomplete one-pass log",
    )
    runs = []
    for row in rows[1:-1]:
        if "trial" in row:
            runs.append(summarize(row["trial"]))
        else:
            name = row["opt"].split()[0]
            require(
                name in ("sway", "sway-vk", "kwin")
                and isinstance(row.get("error"), int),
                "unidentified failed trial",
            )
            runs.append({"compositor": name, "exit_code": row["error"]})
    return {
        "input_sha256": hashlib.sha256(raw).hexdigest(),
        "seconds": rows[-1]["secs"],
        "brightness_restored": rows[0]["brightness"] == rows[-1]["brightness"],
        "phase_order": PHASES,
        "planes_columns": [
            "id",
            "format",
            "kms_rotation",
            "modifier",
            "width",
            "height",
            "dst_width",
            "dst_height",
        ],
        "percentiles": [50, 95, 99],
        "latency_ms": "probe submission to presentation, not end-to-end input",
        "runs": runs,
    }


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("path", type=Path)
    args = ap.parse_args()
    print(
        json.dumps(
            overview(args.path.read_bytes()),
            indent=2,
            ensure_ascii=False,
            allow_nan=False,
        )
    )


if __name__ == "__main__":
    main()
