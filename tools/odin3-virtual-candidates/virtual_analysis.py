"""Offline helpers for the virtual matrix. No subprocess, path or display access."""

import math
import re
from collections import Counter
from statistics import median

from stages import dma_callbacks, summarize_stage
from timing import analyze_intervals


def inspect_mode(text):
    """Read active modes, not advertised/preferred modes, from wayland-info."""
    modes = re.findall(
        r"width: (\d+) px, height: (\d+) px, refresh: (\d+\.\d+) Hz,\s+flags: ([^\n]+)",
        text,
    )
    return {
        "current": [[int(w), int(h), float(rate)] for w, h, rate, flags in modes
                    if "current" in flags.replace(",", " ").split()],
        "transform": re.findall(r"output_transform: (normal|\d+°),", text),
        "logical": [[int(w), int(h)] for w, h in re.findall(
            r"logical_width: (\d+), logical_height: (\d+)", text)],
    }


def matches(mode, hz):
    return (mode["current"] == [[1920, 1080, hz]]
            and mode["transform"] == ["normal"]
            and mode["logical"] in ([], [[1920, 1080]]))


def segment(blob, boundaries, *, truncated=False):
    """Boundaries are absolute end offsets. A split line belongs to its closing stage."""
    result = {}
    start = 0
    for index, (label, offset) in enumerate(boundaries):
        end = min(len(blob), offset)
        if index != len(boundaries) - 1 or truncated:
            end = blob.rfind(b"\n", start, end) + 1
            end = max(start, end)
        summary = summarize_stage(blob[start:end].decode("utf-8", "replace"))
        if truncated and offset > len(blob):
            summary["truncated"] = True
        result[label] = summary
        start = end
    return result


def percentiles(values):
    ordered = sorted(v for v in values if v is not None)
    return [round(ordered[math.ceil(len(ordered) * q / 100) - 1] / 1e6, 3)
            for q in (50, 95, 99)] if ordered else None


def check(ok):
    if not ok:
        raise ValueError("inconsistent presentation data")


def present_summary(data, hz):
    """Keep the existing matrix fields. Add per-event evidence without absolute timestamps."""
    check(data["protocol"] == "wp_presentation" and data["scope"] == "isolated"
          and data["fullscreen"] is True and data["ok"] is True
          and data["size"] == data["buffer"] == [1920, 1080] and data["wl_transform"] == 0
          and data["hz"] == hz and hz in (60, 120) and data["warmup"]["submitted"] == hz // 2
          and data["submit_point"] == "before_eglSwapBuffers")
    bits = data["rgb_bits"]
    check(isinstance(bits, list) and len(bits) == 3
          and all(type(b) is int and 8 <= b <= 32 for b in bits))
    check(type(data["alpha_bits"]) is int and 0 <= data["alpha_bits"] <= 32)
    check(type(data["clock_id"]) is int and type(data["swap_interval_min"]) is int)
    check(type(data["warmup"]["missed_slots"]) is int and data["warmup"]["missed_slots"] >= 0)
    columns = data["columns"]
    check(len(columns) == len(set(columns))
          and len(data["frames"]) == data["measured"]["submitted"] == hz * 3)
    rows = []
    for values in data["frames"]:
        check(len(values) == len(columns))
        row = dict(zip(columns, values))
        check(row["state"] in ("presented", "discarded", "timeout"))
        for key in ("submit_ns", "swap_ns", "late_ns", "slot"):
            check(type(row[key]) is int)
        check(not rows or row["slot"] > rows[-1]["slot"])
        check(type(row["feedback_delay_ns"]) is int or row["state"] == "timeout")
        rows.append(row)

    counts = Counter(r["state"] for r in rows)
    keys = ("submitted", "presented", "discarded", "timed_out", "missed_slots",
            "zero_copy", "hw_clock", "hw_completion", "vsync")
    result = {k: data["measured"][k] for k in keys}
    check(all(type(v) is int and v >= 0 for v in result.values()))
    check(result["presented"] == counts["presented"] > 1
          and result["discarded"] == counts["discarded"]
          and result["timed_out"] == counts["timeout"] == 0)
    # A discarded submission does not end a presentation interval.
    pairs = []
    previous = None
    for i, r in enumerate(rows):
        if r["state"] != "presented":
            check(all(r[k] is None for k in ("interval_ns", "present_ns", "submit_to_present_ns",
                                             "refresh_ns", "sequence", "flags")))
            continue
        check(all(type(r[k]) is int for k in ("present_ns", "refresh_ns", "feedback_delay_ns",
                                              "submit_to_present_ns", "sequence", "flags")))
        check(r["present_ns"] - r["submit_ns"] == r["submit_to_present_ns"])
        if previous is None:
            check(r["interval_ns"] is None)
        else:
            check(type(r["interval_ns"]) is int
                  and r["interval_ns"] == r["present_ns"] - rows[previous]["present_ns"])
            pairs.append((previous, i))
        previous = i
    for key, mask in (("vsync", 1), ("hw_clock", 2), ("hw_completion", 4), ("zero_copy", 8)):
        check(result[key] == sum(bool(r["flags"] & mask) for r in rows if r["state"] == "presented"))
    check(result["missed_slots"] == rows[-1]["slot"] + 1
          - data["warmup"]["missed_slots"] - hz // 2 - len(rows))

    # Percentiles conceal isolated negative delays. Retain the affected rows for diagnosis.
    result["negative_delay"] = sum(r["submit_to_present_ns"] < 0
                                   for r in rows if r["state"] == "presented")
    intervals = [rows[i]["interval_ns"] for _, i in pairs]
    cadence = analyze_intervals([v / 1e6 for v in intervals], hz)
    events = []
    for j in cadence["long_indices"]:
        a, b = pairs[j]
        left, right = rows[a], rows[b]
        gap = right["submit_ns"] - left["submit_ns"]
        # Interval = submission gap + change in submit-to-present delay.
        latency_delta = right["submit_to_present_ns"] - left["submit_to_present_ns"]
        check(gap + latency_delta == intervals[j])
        events.append({
            "interval_index": j, "from_row": a, "to_row": b,
            "interval_ns": intervals[j], "submit_gap_ns": gap,
            "discarded_between": b - a - 1, "missed_between": right["slot"] - left["slot"] - (b - a),
            "latency_delta_ns": latency_delta,
            "late_ns": [left["late_ns"], right["late_ns"]],
            "swap_ns": [left["swap_ns"], right["swap_ns"]],
            "feedback_after_present_ns": [
                r["feedback_delay_ns"] - r["submit_to_present_ns"] for r in (left, right)],
            "sequence_delta": (right["sequence"] - left["sequence"]
                               if right["sequence"] and left["sequence"] else None),
        })
    cadence["events"] = events
    # Preserve ordered evidence for alternative offline hypotheses. No absolute timestamps,
    # DRM object ids, process data or display serials leave the sandbox.
    cadence["columns"] = ["slot", "state", "submit_offset_ns", "interval_ns",
                           "submit_to_present_ns", "late_ns", "swap_ns",
                           "feedback_delay_ns", "refresh_ns"]
    cadence["rows"] = [
        [r["slot"], r["state"], r["submit_ns"] - rows[0]["submit_ns"], r["interval_ns"],
         r["submit_to_present_ns"], r["late_ns"], r["swap_ns"],
         r["feedback_delay_ns"], r["refresh_ns"]]
        for r in rows
    ]
    cadence["submit_gap_ms"] = percentiles(
        b["submit_ns"] - a["submit_ns"] for a, b in zip(rows, rows[1:]))
    cadence["adjacent_long_submit"] = sum(
        (b["submit_ns"] - a["submit_ns"]) * hz > 1_500_000_000
        for a, b in zip(rows, rows[1:]))
    # Estimate the spacing in *intervals* implied by a short modal timer tick.
    # Exclude skipped slots, discards and extreme intervals from the estimate.
    quiet = [v for v, (a, b) in zip(intervals, pairs)
             if b == a + 1 and rows[b]["slot"] - rows[a]["slot"] == 1
             and 0.5e9 <= v * hz <= 1.5e9]
    if (quiet and not cadence["nonpositive"] and not result["negative_delay"]
            and not result["discarded"] and not result["missed_slots"]):
        typical = median(quiet)
        cadence["ordinary_median_ms"] = round(typical / 1e6, 6)
        drift = 1e9 / hz - typical
        cadence["short_tick_model_intervals"] = (
            round(typical / drift, 2) if drift > 0 and typical / drift <= len(intervals) else None)
    refresh = sorted({r["refresh_ns"] for r in rows if r["state"] == "presented"})
    check(all(v >= 0 for v in refresh))
    # Tolerate integer microsecond rounding but keep off-target feedback separate.
    mismatch = any(v and abs(v * hz - 1e9) > 1e7 for v in refresh)
    rounded = any(v and abs(v - 1e9 / hz) > 1 for v in refresh)
    for key in ("interval", "submit_to_present", "late", "swap", "feedback_delay"):
        result[key] = percentiles(r[key + "_ns"] for r in rows)
    result.update(
        hz=hz, rot=False, wl_transform=0, buffer=[1920, 1080], warmup=hz // 2,
        rgb_bits=data["rgb_bits"], alpha_bits=data["alpha_bits"], clock_id=data["clock_id"],
        swap_interval_min=data["swap_interval_min"], reported_ns=refresh,
        feedback_clock=("mismatch" if mismatch else "unspecified" if 0 in refresh
                        else "approximate" if rounded else "matched"),
        long=cadence["long"], nonpositive=cadence["nonpositive"], cadence=cadence,
    )
    return result
