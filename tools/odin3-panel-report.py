#!/usr/bin/env python3
"""Summarize one physical run without copying titles, PID, logs or boot time."""

import argparse
import hashlib
import json
import math
from pathlib import Path

PHASES = ("full", "menu", "resumed")
BATTERY_STATUSES = frozenset(
    {"Discharging", "Charging", "Full", "Not charging", "Unknown"}
)
GPU_SOURCES = frozenset({"drm", "devfreq", "kgsl"})
HDR_EOTFS = frozenset({"sdr", "pq_hdr10", "hlg", "unknown"})


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def count(n):
    return type(n) is int and n >= 0


def ms(n):
    return count(n) or (type(n) is float and math.isfinite(n) and n >= 0)


def finite_num(n):
    return type(n) in (int, float) and math.isfinite(n)


def archive_telemetry(trial, result):
    """Preserve strictly whitelisted numeric/enum host telemetry, never raw paths or logs."""
    src = trial.get("telemetry")
    if src is None:
        return
    require(isinstance(src, dict), "invalid telemetry summary")
    out = {}
    for key in (
        "system_cpu_pct",
        "gpu_busy_pct",
        "gpu_freq_mhz",
        "compositor_rss_mib",
        "system_ram_used_mib",
        "system_ram_total_mib",
        "battery_power_w",
        "battery_voltage_v",
    ):
        if key in src:
            val = src[key]
            require(val is None or ms(val), f"invalid telemetry field: {key}")
            out[key] = val
    if "battery_current_ma" in src:
        val = src["battery_current_ma"]
        require(val is None or finite_num(val), "invalid battery current")
        out["battery_current_ma"] = val
    if "battery_capacity_pct" in src:
        val = src["battery_capacity_pct"]
        require(val is None or (count(val) and val <= 100), "invalid battery capacity")
        out["battery_capacity_pct"] = val
    if "battery_status" in src:
        val = src["battery_status"]
        require(val is None or val in BATTERY_STATUSES, "invalid battery status")
        out["battery_status"] = val
    if "gpu_source" in src:
        val = src["gpu_source"]
        require(val is None or val in GPU_SOURCES, "invalid gpu telemetry source")
        out["gpu_source"] = val
    if "drm_hdr" in src and src["drm_hdr"] is not None:
        hdr = src["drm_hdr"]
        require(isinstance(hdr, dict), "invalid drm hdr telemetry")
        clean_hdr = {}
        for flag_key in ("hdr_metadata_supported", "hdr_active"):
            if flag_key in hdr:
                val = hdr[flag_key]
                require(val is None or type(val) is bool, f"invalid {flag_key}")
                clean_hdr[flag_key] = val
        if "eotf" in hdr:
            val = hdr["eotf"]
            require(val in HDR_EOTFS, "invalid hdr eotf")
            clean_hdr["eotf"] = val
        if "max_bpc" in hdr:
            val = hdr["max_bpc"]
            require(val is None or (count(val) and 6 <= val <= 16), "invalid max_bpc")
            clean_hdr["max_bpc"] = val
        if "colorspace" in hdr:
            val = hdr["colorspace"]
            require(
                val is None
                or (
                    isinstance(val, str)
                    and 0 < len(val) <= 40
                    and all(ch.isalnum() or ch in " _.-" for ch in val)
                ),
                "invalid colorspace",
            )
            clean_hdr["colorspace"] = val
        if "edid_hdr_eotfs" in hdr:
            val = hdr["edid_hdr_eotfs"]
            require(
                val is None
                or (isinstance(val, list) and all(e in HDR_EOTFS for e in val)),
                "invalid edid_hdr_eotfs",
            )
            clean_hdr["edid_hdr_eotfs"] = val
        out["drm_hdr"] = clean_hdr
    result["telemetry"] = out


def intervals(src, dst):
    if "interval_ms" in src:
        q = src["interval_ms"]
        require(isinstance(q, list) and len(q) == 3 and all(map(ms, q))
                and q == sorted(q), "invalid display percentiles")
        dst["interval_ms"] = q
    if "max_interval_ms" in src:
        peak = src["max_interval_ms"]
        require(ms(peak) and peak >= dst.get("interval_ms", [0])[-1], "invalid display peak")
        dst["max_interval_ms"] = peak


def archive_pacing(report, result):
    # Keep aggregate durations and counts only. Older runs did not record
    # every field. Neither a missing loss count nor an unknown peak is zero.
    totals = result["totals"]
    stages = list(result["phases"].values())
    for key in ("presented", "submitted", "discarded", "timed_out", "zero"):
        total = totals["zero_copy" if key == "zero" else key]
        require(sum(p.get(key, 0) for p in stages) <= total, "overlapping phases")
    require(sum(p["submitted"] - p["presented"] for p in stages)
            <= totals["discarded"] + totals["timed_out"], "overlapping feedback losses")
    if "hz" in report:
        require(type(report["hz"]) is int and report["hz"] in (60, 120),
                "unsupported submission rate")
        result["hz"] = report["hz"]
    if "pacing" not in report:
        return
    src = report["pacing"]
    require(isinstance(src, dict), "invalid pacing summary")
    out = {}
    intervals(src, out)
    n = totals["presented"] - 1
    outside = n - sum(p["presented"] - 1 for p in stages)
    for key in ("intervals", "long", "long_outside_stable", "long_duration_ns",
                "discarded_outside_stable", "timed_out_outside_stable"):
        if key in src:
            require(count(src[key]), "invalid pacing count")
            out[key] = src[key]
    require(out.get("intervals", n) == n, "broken presentation chain")
    if "long" in out or "long_outside_stable" in out:
        extra = out.get("long", -1) - sum(p["long"] for p in stages)
        require(0 <= extra <= outside and out.get("long_outside_stable", extra) == extra,
                "inconsistent long intervals")
        if "long_duration_ns" in out and "hz" in result:
            duration, hz = out["long_duration_ns"], result["hz"]
            require((duration == 0 if out["long"] == 0 else
                     duration * hz > out["long"] * 1_500_000_000), "invalid long duration")
    for key in ("discarded", "timed_out"):
        name = key + "_outside_stable"
        known = all(key in p for p in stages)
        if name in out:
            require(known and out[name] + sum(p[key] for p in stages) == totals[key],
                    "inconsistent feedback losses")
        elif known:
            out[name] = totals[key] - sum(p[key] for p in stages)
            out["outside_losses_derived"] = True
    if "max_interval_ms" in out:
        require(all(out["max_interval_ms"] >= p.get("max_interval_ms", p["interval_ms"][-1])
                    for p in stages), "peak shorter than a stable interval")
    if "long_excess_ms" in src:
        require(ms(src["long_excess_ms"]), "invalid long interval excess")
        out["long_excess_ms"] = src["long_excess_ms"]
    if "missed_slots_between" in src:
        skipped = src["missed_slots_between"]
        require(skipped is None or (count(skipped) and skipped <= totals["missed_slots"]),
                "invalid skipped slots")
        out["missed_slots_between"] = skipped
    result["pacing"] = out


def archive_close(report, result):
    by_present = "first_zero_by_present_after_close_ms"
    inflight = "first_inflight_zero_after_close_ms"
    first = "first_zero_after_close_ms"
    steady = "sustained_zero_after_close_ms"
    paced = "paced_zero_after_close_ms"
    for key in (by_present, inflight, first, steady, paced):
        if key in report:
            require(report[key] is None or ms(report[key]), "invalid close time")
            result[key] = report[key]
    for earlier, later in ((first, steady), (steady, paced)):
        if result.get(later) is not None:
            require(result.get(earlier) is not None and result[earlier] <= result[later],
                    "invalid post-close ordering")
    # A zero-copy flip may already be in flight at the observation boundary.
    # The submission-qualified metrics must never be filled from that clock.
    if by_present in report and result[first] is not None:
        require(result[by_present] is not None and result[by_present] <= result[first],
                "missing or late first presentation")
    if inflight in report:
        before = result[inflight]
        after = result[first]
        require(by_present in result and
                result[by_present] == (before if before is not None else after) and
                (before is None or after is None or before <= after),
                "inconsistent zero-copy anchors")
    if "zero_copy_interruption" in report:
        flag = report["zero_copy_interruption"]
        require(flag is None or type(flag) is bool, "invalid interruption flag")
        if flag is not None:
            full, menu = (result["phases"][k] for k in ("full", "menu"))
            require(full["zero"] == full["submitted"] and menu["presented"] == menu["submitted"]
                    and menu["zero"] == (0 if flag else menu["presented"]),
                    "unproven interruption status")
        result["zero_copy_interruption"] = flag
    if "control_no_menu" in report:
        require(type(report["control_no_menu"]) is bool, "invalid control flag")
        result["control_no_menu"] = report["control_no_menu"]
        if result["control_no_menu"]:
            require(all(result.get(k) is None for k in
                        (by_present, inflight, first, steady, paced, "zero_copy_interruption",
                         "opening_ms", "teardown_ms")), "control with menu timestamps")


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
    if "panel_timing" in trial:
        mode = trial["panel_timing"]
        require(isinstance(mode, dict) and mode.keys() == {
                    "width", "height", "refresh_mhz", "clock_khz", "htotal", "vtotal"
                } and all(count(n) and 0 < n < 2**32 for n in mode.values()),
                "invalid panel timing")
        h, v = mode["htotal"], mode["vtotal"]
        require((mode["width"], mode["height"]) == (1080, 1920)
                and 1080 <= h <= 65535 and 1920 <= v <= 65535
                and mode["refresh_mhz"] == (mode["clock_khz"] * 1_000_000 // h + v // 2) // v
                and result["output_hz"] in (60, 120)
                and abs(mode["refresh_mhz"] - result["output_hz"] * 1000) < 500,
                "active panel timing differs from the requested output")
        result["panel_timing"] = mode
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
        all(count(measured[k]) for k in
            ("submitted", "presented", "discarded", "timed_out", "zero_copy", "missed_slots"))
        and measured["presented"] + measured["discarded"] + measured["timed_out"]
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
            all(count(entry[k]) for k in ("submitted", "presented", "long", "zero", "longest_zero"))
            and entry["long"] < entry["presented"] <= entry["submitted"]
            and entry["longest_zero"] <= entry["zero"] <= entry["presented"],
            "invalid phase counts",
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
                "latency_ms",
            )
        }
        require("interval_ms" in entry, "missing phase percentiles")
        intervals(entry, stats)
        # wp_presentation refresh periods, never the absolute presentation times.
        if "refresh_ns" in entry:
            periods = entry["refresh_ns"]
            require(isinstance(periods, list) and 0 < len(periods) <= entry["presented"]
                    and all(count(t) and t < 2**32 for t in periods)
                    and periods == sorted(set(periods)), "invalid refresh periods")
            stats["refresh_ns"] = periods
        losses = stats["submitted"] - stats["presented"]
        for key in ("discarded", "timed_out"):
            if key in entry:
                require(count(entry[key]) and entry[key] <= losses, "invalid phase loss count")
                stats[key] = entry[key]
        if "discarded" in stats and "timed_out" in stats:
            require(stats["discarded"] + stats["timed_out"] == losses, "incomplete phase counts")
        else:
            # Legacy totals can force an exact split. Leave ambiguous loss
            # types absent, e.g. one missing sample with both types possible.
            lo = max(0, losses - measured["timed_out"])
            hi = min(losses, measured["discarded"])
            dropped = stats.get("discarded", lo if lo == hi else None)
            if "timed_out" in stats:
                dropped = losses - stats["timed_out"]
            if dropped is not None:
                stats.update(discarded=dropped, timed_out=losses - dropped, losses_derived=True)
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
        stats["overlay_planes"] = sorted(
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
                if p["type"] == "overlay"
                and p["stable"]
                and (p.get("panel_crtc") is None or p.get("crtc") == p.get("panel_crtc"))
                and p.get("buffer")
                and p.get("destination")
            }
        )
        phases[stage] = stats
    result["phases"] = phases
    archive_pacing(report, result)
    archive_close(report, result)
    archive_telemetry(trial, result)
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
