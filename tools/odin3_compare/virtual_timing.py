"""Offline wp_presentation timing. Feed odin3-present JSON on stdin, or
{"probe": <same JSON>, "scanout": <matching virtual scanout-test result>}.
No paths, labels, absolute times or raw records are returned. All durations
are signed ns. Rank examples describe the same pair, never marginal quantiles.
"""
import json
import sys

NS = 1_000_000_000
FIELDS = set("state slot submit_ns present_ns submit_to_present_ns interval_ns "
             "late_ns swap_ns feedback_delay_ns refresh_ns".split())


def require(condition):
    if not condition:
        raise ValueError("inconsistent virtual timing input")


def integer(value):
    return type(value) is int and -(2**63) <= value < 2**63


def presentations(probe):
    require(probe.get("scope") == "isolated" and probe.get("ok") is True
            and probe.get("protocol") == "wp_presentation"
            and probe.get("submit_point") == "before_eglSwapBuffers"
            and integer(probe["clock_id"]) and probe["clock_id"] == 1  # Linux MONOTONIC
            and integer(probe["hz"]) and probe["hz"] in (60, 120))
    cols, rows, counts = probe["columns"], probe["frames"], probe["measured"]
    require(isinstance(cols, list) and all(isinstance(k, str) for k in cols) and FIELDS <= set(cols) and len(cols) == len(set(cols)))
    require(isinstance(rows, list) and 2 <= len(rows) <= 7200)
    shown = []
    slot = submit = -1
    max_swap = max_submit = 0
    for i, values in enumerate(rows):
        require(isinstance(values, list) and len(values) == len(cols))
        r = dict(zip(cols, values))
        require(all(integer(r[k]) for k in ("slot", "submit_ns", "late_ns", "swap_ns", "feedback_delay_ns")))
        require(r["slot"] > slot and r["submit_ns"] > submit and r["swap_ns"] >= 0
                and r["feedback_delay_ns"] >= 0)
        if i:
            max_submit = max(max_submit, r["submit_ns"] - submit)
        slot, submit = r["slot"], r["submit_ns"]
        if r["state"] == "discarded":
            require(all(r[k] is None for k in ("present_ns", "submit_to_present_ns", "interval_ns", "refresh_ns")))
            max_swap = max(max_swap, r["swap_ns"])
            continue
        require(r["state"] == "presented" and integer(r["present_ns"]) and r["present_ns"] >= submit
                and integer(r["submit_to_present_ns"]) and r["submit_to_present_ns"] == r["present_ns"] - submit
                and integer(r["refresh_ns"]) and 0 <= r["refresh_ns"] < 2**32)
        if shown:
            require(integer(r["interval_ns"]) and r["interval_ns"] > 0
                    and r["interval_ns"] == r["present_ns"] - shown[-1]["present_ns"])
        else:
            require(r["interval_ns"] is None)
        shown.append(dict(r, index=i, max_submit=max_submit, prior_swap=max_swap))
        max_submit, max_swap = 0, r["swap_ns"]
    expected = dict(submitted=len(rows), presented=len(shown), discarded=len(rows)-len(shown), timed_out=0)
    require(len(shown) >= 2 and all(integer(counts[k]) and counts[k] == n for k, n in expected.items()))
    return shown


def pair(a, b, hz):
    # The two reads around late_ns and submit_ns are distinct. Keep their
    # residual explicit. Swap duration overlaps the wait and is NOT additive.
    scheduled = b["slot"] * NS // hz - a["slot"] * NS // hz
    late = b["late_ns"] - a["late_ns"]
    submit = b["submit_ns"] - a["submit_ns"]
    wait = b["submit_to_present_ns"] - a["submit_to_present_ns"]
    return dict(interval_ns=b["interval_ns"], scheduled_ns=scheduled, delta_late_ns=late,
                sampling_residual_ns=submit-scheduled-late, submit_gap_ns=submit,
                delta_wait_ns=wait, swap_ns=[a["swap_ns"], b["swap_ns"]],
                wait_ns=[a["submit_to_present_ns"], b["submit_to_present_ns"]],
                delta_feedback_tail_ns=b["feedback_delay_ns"]-a["feedback_delay_ns"]-wait,
                max_prior_swap_ns=b["prior_swap"], max_submit_step_ns=b["max_submit"],
                discarded_between=b["index"]-a["index"]-1,
                skipped_slots=b["slot"]-a["slot"]-(b["index"]-a["index"]))


def summarize(shown, hz):
    ordered = sorted(zip(shown, shown[1:]), key=lambda ab: ab[1]["interval_ns"])
    gaps = [b["interval_ns"] for _, b in ordered]
    refresh = {x["refresh_ns"] for x in shown}
    period = next(iter(refresh)) if len(refresh) == 1 and 0 not in refresh else None
    # Spread against the client's absolute slot grid, not a physical vblank phase.
    offsets = [r["present_ns"] - r["slot"]*NS//hz for r in shown]
    result = dict(slot_offset_span_ns=max(offsets)-min(offsets),
                  intervals=len(gaps), over_1_5_submission_periods=sum(g*hz > 3*NS//2 for g in gaps),
                  reported_period_ns=period, max_interval_ns=gaps[-1])
    for q in (50, 95, 99, 100):
        rank = (len(gaps)*q + 99)//100
        a, b = ordered[rank-1]
        key = "worst" if q == 100 else f"p{q}"
        result[key] = dict(pair(a, b, hz), rank=rank, ties=gaps.count(b["interval_ns"]))
    return result


def diagnose(probe, scanout=None):
    shown = presentations(probe)
    hz = probe["hz"]
    route = (probe["buffer"], probe["wl_transform"])
    require(probe["fullscreen"] is True and probe["size"] == [1920, 1080]
            and integer(route[1]) and route in (([1920, 1080], 0), ([1080, 1920], 1), ([1080, 1920], 3)))
    bits = probe.get("rgb_bits")
    require(isinstance(bits, list) and len(bits) == 3 and all(integer(v) and 0 <= v <= 64 for v in bits))
    depth = bits[0] if bits in ([8]*3, [10]*3) else None
    result = dict(rgb_depth=depth, wl_transform=route[1], scope="virtual", submission_hz=hz, measured=summarize(shown, hz),
                  presented=len(shown), discarded=probe["measured"]["discarded"])
    if scanout is None:
        return result
    # Existing scanout summaries store first/last presentation timestamps.
    # Match actual endpoints rather than guessing phase order from elapsed time.
    report = scanout["report"]
    require(scanout["scope"] == "virtual" and all(report[k] == probe[k] for k in
            ("measured", "hz", "size", "buffer", "wl_transform", "rgb_bits")))
    require(scanout["pre_rotate"] is (route[1] != 0))
    control = scanout["control_no_menu"]
    require(type(control) is bool and report.get("control_no_menu", False) is control)
    positions = {r["present_ns"]: i for i, r in enumerate(shown)}
    last = -1
    for phase in ("full", "menu", "resumed"):
        stage = report["phases"][phase]
        start, end = stage["window_ns"]
        require(integer(start) and integer(end) and start in positions and end in positions)
        lo, hi = positions[start], positions[end]
        require(last < lo < hi and integer(stage["presented"])
                and hi-lo+1 == stage["presented"] >= hz//4)
        summary = summarize(shown[lo:hi+1], hz)
        require(stage["interval_ms"] == [round(summary[q]["interval_ns"]/1e6, 3)
                                         for q in ("p50", "p95", "p99")])
        result["control" if control and phase == "menu" else phase] = summary
        last = hi
    return result


def unique_object(items):
    obj = dict(items)
    require(len(items) == len(obj))
    return obj


def main():
    try:
        payload = sys.stdin.buffer.read(4_194_305)
        require(len(payload) <= 4_194_304)
        data = json.loads(payload, object_pairs_hook=unique_object)
        result = diagnose(data["probe"], data["scanout"]) if "probe" in data else diagnose(data)
    except (ValueError, TypeError, KeyError, AttributeError, RecursionError):
        sys.exit("Expected an isolated, complete odin3-present trace and optional matching virtual scanout result.")
    print(json.dumps(result, sort_keys=True))


if __name__ == "__main__":
    main()
