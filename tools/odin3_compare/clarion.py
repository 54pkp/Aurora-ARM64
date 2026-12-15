"""Offline Clarion frame-timings JSON on stdin. No IPC or device access.

A CLI array reports recent independent rings (at most 240 events each) and
lifetime counters. A verify-frame-budget v1 report uses only its recorded
polls for (baseline, final] deltas. Never infer scanout or input latency.
"""
import json
import math
import sys

PROJECTION = {"projected_refresh_hz", "sampling_scope", "frames", "gpu_timestamp_coverage_complete",
              "cpu_wall_coverage_complete", "owner_thread_cpu_coverage_complete"}
LIMIT = 8 * 1024 * 1024
ACTIVE = "continuous_active_intervals"
LONG = "continuous_active_long_intervals"
MAIN = "compositor_main_thread_cpu"
MISSING = MAIN + "_unavailable_intervals"
COUNTERS = ("redraws", "submitted", "no_damage", "skipped", "presentations",
            "fixed_refresh_presentations", "late_presentations", ACTIVE, LONG, MISSING)


def check(ok):
    if not ok:
        raise ValueError("invalid frame timings")


def uint(n):
    check(type(n) is int and 0 <= n < 2**64)
    return n


def duration(x):
    check(type(x) in (int, float) and math.isfinite(x) and x >= 0)
    return x


def unique(pairs):
    obj = dict(pairs)
    check(len(pairs) == len(obj))
    return obj


def snapshots(data):
    if isinstance(data, list):
        return [data]
    check(type(data["format_version"]) is int and data["format_version"] == 1)
    polls = data["polls"]
    check(isinstance(polls, list) and len(polls) >= 2)
    metadata = data.get("metadata", {})
    for key in ("baseline_snapshot", "final_snapshot"):
        if key in data:
            check(data[key] == polls[0 if key == "baseline_snapshot" else -1])
    versions = [metadata.get("version_" + side) for side in ("before", "after")]
    if all(isinstance(v, dict) for v in versions):
        check(versions[0].get("compositor") == versions[1].get("compositor"))
    services = [metadata.get("service_" + side, {}) for side in ("before", "after")]
    if any(s.get("scoped_to_socket_peer") for s in services):
        check(all(s.get("scoped_to_socket_peer") is True for s in services))
        for key in ("InvocationID", "ExecMainStartTimestampMonotonic"):
            check(services[0]["properties"][key] == services[1]["properties"][key])
    previous, owner = -1, None
    for poll in polls:
        ident = poll["identity"]
        check(poll["error"] is None and not ident.get("error"))
        check(uint(poll["monotonic_ns"]) > previous)
        previous = poll["monotonic_ns"]
        key = tuple(uint(ident[k]) for k in ("pid", "start_ticks", "exe_device", "exe_inode"))
        check(key[0] and isinstance(ident["boot_id"], str) and ident["boot_id"].strip())
        current = (key, ident["boot_id"])
        check(owner is None or current == owner)
        owner = current
    return [poll["outputs"] for poll in polls]


def index(outputs):
    check(isinstance(outputs, list) and 1 <= len(outputs) <= 64)
    rows, generations = {}, set()
    for row in outputs:
        check(isinstance(row, dict) and not PROJECTION.intersection(row))
        name = row["output"]
        check(isinstance(name, str) and name.strip() and name not in rows)
        generation = uint(row["output_generation"])
        check(generation and generation not in generations)
        generations.add(generation)
        rows[name] = row
    return rows


def metric(rows, counter, field, value, scope=None):
    """Keep baseline records to catch conflicting overlaps. No range allocation."""
    gpu = field == "gpu_frame_work"
    seq = "redraw_sequence" if gpu else "sequence"
    end = rows[-1][counter]
    start = rows[0][counter] if len(rows) > 1 else max(0, end - 240)
    records = {}
    supported = True
    for row in rows:
        samples = row.get(field + "_samples", [])
        check(isinstance(samples, list) and len(samples) <= 240)
        if scope and row.get(field + "_scope") != scope:
            if not (gpu and not records and not samples and row.get(field + "_scope") is None):
                supported = False
        last = 0 if gpu else max(0, row[counter] - 240)
        for sample in samples:
            n = uint(sample[seq])
            check(last < n <= row[counter])
            last = n
            x = sample[value]
            if x is not None or field != MAIN:
                duration(x)
            if field == "continuous_active_long_interval":
                period = duration(sample["refresh_interval_ms"])
                check(period > 0 and x > 1.5 * period and uint(sample["presentation_time_ns"]))
                x = (x, period, sample["presentation_time_ns"])
            check(n not in records or records[n] == x)
            records[n] = x
    values = [v for n, v in records.items() if n > start]
    expected = end - start
    result = {"expected": expected, "observed": len(values)}
    if field == MAIN:
        unavailable = rows[-1][MISSING]
        if len(rows) > 1:
            unavailable -= rows[0][MISSING]
        missing = values.count(None)
        hidden = expected - len(values) + (start if len(rows) == 1 else 0)
        check(missing <= unavailable <= missing + hidden)
    if not supported or (gpu and not records):
        result["status"] = "unavailable"
    elif not expected:
        result["status"] = "empty"
    elif len(values) != expected or None in values:
        result["status"] = "incomplete"
    else:
        result["status"] = "covered"
        if counter != LONG:
            result["p95_ms"] = round(sorted(values)[(95 * expected - 1) // 100], 6)
    return result


def summarize_output(rows):
    first = rows[0]
    period = first["refresh_interval_ms"]
    if period is not None:
        check(duration(period) > 0)
    prev = dict.fromkeys(COUNTERS, 0)
    for row in rows:
        check(row["output_generation"] == first["output_generation"])
        check(type(row["variable_refresh_rate"]) is bool
              and row["variable_refresh_rate"] == first["variable_refresh_rate"])
        current = row["refresh_interval_ms"]
        check((None if current is None else duration(current)) == period)
        d = {k: uint(row[k]) - prev[k] for k in COUNTERS}
        check(min(d.values()) >= 0 and d["redraws"] == d["submitted"] + d["no_damage"] + d["skipped"])
        check(d["late_presentations"] <= d["fixed_refresh_presentations"] <= d["presentations"])
        check(max(d[LONG], d[MISSING]) <= d[ACTIVE] <= d["presentations"])
        for field, counter in ((MAIN, ACTIVE), ("continuous_active_long_interval", LONG)):
            key = field + "_samples_overwritten"
            if key in row:
                check(uint(row[key]) == max(0, row[counter] - 240))
        if "gpu_frame_work_samples_overwritten" in row:
            check(uint(row["gpu_frame_work_samples_overwritten"]) <= max(0, row["redraws"] - 240))
        prev = row
    counts = {k: rows[-1][k] - (first[k] if len(rows) > 1 else 0) for k in COUNTERS}
    fixed = period is not None and not first["variable_refresh_rate"]
    return {
        "fixed_period_ms": period if fixed else None,
        "counts": counts,
        "redraw_wall": metric(rows, "redraws", "cpu_frame_work", "wall_time_ms"),
        "active_main_cpu": metric(rows, ACTIVE, MAIN, "cpu_time_ms",
                                  "compositor_main_thread_between_output_presentations"),
        "gpu_native_command": metric(rows, "redraws", "gpu_frame_work", "gpu_time_ms",
                                     "native_output_command_buffer"),
        "long_interval_records": metric(rows, LONG, "continuous_active_long_interval", "interval_ms"),
    }


def diagnose(data):
    polls = [index(outputs) for outputs in snapshots(data)]
    check(all(p.keys() == polls[0].keys() for p in polls))
    return {
        "scope": "recent_rings_lifetime_counts" if len(polls) == 1 else "poll_deltas",
        "snapshots": len(polls),
        "outputs": [summarize_output([p[name] for p in polls]) for name in sorted(polls[0])],
    }


def main():
    try:
        raw = sys.stdin.buffer.read(LIMIT + 1)
        check(len(raw) <= LIMIT)
        data = json.loads(raw, object_pairs_hook=unique, parse_float=finite_float, parse_int=bounded_int,
                          parse_constant=finite_float)
        result = diagnose(data)
    except (ValueError, TypeError, KeyError, AttributeError, OverflowError, RecursionError, OSError):
        sys.exit("Expected consistent Clarion frame-timings JSON or a v1 capture.")
    print(json.dumps(result, sort_keys=True, allow_nan=False))


def bounded_int(text):
    check(len(text) <= 21)
    return int(text)


def finite_float(text):
    value = float(text)
    check(math.isfinite(value))
    return value


if __name__ == "__main__":
    main()
