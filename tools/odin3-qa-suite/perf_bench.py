#!/usr/bin/env python3
"""Run on Odin 3 in Balanced mode. Select/exercise the requested screen yourself.
CPU% is per core; UI FPS is callback throughput, not measured GPU scanout.
home-idle settles 5 s before sampling. Near-zero DSI means <=1 IRQ/s.
Use a duration >=5 s for active scenarios; missing active trace records fail.
"""
import argparse
import json
import math
import os
from pathlib import Path
import re
import sys
import time

MODES = ("home-idle", "home-scroll", "library-scroll", "qam-system", "qam-decky", "decky-plugin")
LINE = re.compile(r"aurora-perf: fps=([\d.]+) avg_cpu_ms=([\d.]+) p95_cpu_ms=([\d.]+) shapes=(\d+) vertices=(\d+) screen=(\S+)")

def process_stat(line):
    # Field 2 is parenthesized and can itself contain spaces and right parentheses.
    tail = line[line.rindex(")") + 1:].split()
    return int(tail[19]), int(tail[11]) + int(tail[12])

def interrupts(raw):
    rows = raw.splitlines()
    cpus = rows[0].split()
    if not cpus or not all(re.fullmatch(r"CPU\d+", c) for c in cpus):
        raise ValueError("no CPU columns in /proc/interrupts")
    totals = {}
    for row in rows[1:]:
        if re.search(r"\bdsi_isr\b", row, re.I):
            irq, values = row.split(":", 1)
            counts = values.split()[:len(cpus)]
            if len(counts) != len(cpus) or not all(c.isdigit() for c in counts):
                raise ValueError("malformed dsi_isr counters")
            totals[irq.strip()] = sum(map(int, counts))
    if not totals:
        raise ValueError("dsi_isr unavailable")
    return tuple(cpus), totals

def read_trace(lines):
    records, blank = [], 0
    for row in lines:
        blank += row.count("blank-frame deadline tripped")
        if "aurora-perf:" not in row:
            continue
        match = LINE.search(row)
        if not match:
            raise ValueError("malformed aurora-perf line")
        fps, avg, p95 = map(float, match.groups()[:3])
        if not all(math.isfinite(x) and x >= 0 for x in (fps, avg, p95)):
            raise ValueError("non-finite metric")
        records.append((fps, avg, p95, match[6]))
    return records, blank

def assess(mode, cpu, hz, records, blank):
    errors = []
    if blank:
        errors.append("blank-frame deadline tripped")
    if mode == "home-idle":
        if cpu >= 3:
            errors.append("CPU must be <3%")
        if hz > 1:
            errors.append("DSI must be <=1 Hz")
        # An event-driven idle UI may produce no frame (and thus no trace line).
    else:
        if len(records) < 2:
            errors.append("need at least two fresh trace windows")
        if any(screen != "bigpicture" for _, _, _, screen in records):
            errors.append("trace includes non-Big-Picture UI")
        if any(fps < 60 for fps, _, _, _ in records):
            errors.append("one or more windows <60 FPS")
        if mode in ("home-scroll", "library-scroll") and any(avg > 4 for _, avg, _, _ in records):
            errors.append("one or more windows >4 ms")
    return errors

def sample(args):
    if args.pid <= 0 or not math.isfinite(args.duration) or args.duration <= 0:
        raise ValueError("positive pid and duration required")
    proc = Path("/proc") / str(args.pid) / "stat"
    irq = Path("/proc/interrupts")
    hz_ticks = os.sysconf("SC_CLK_TCK")
    if args.mode == "home-idle":
        time.sleep(5)
    with args.log.open("rb") as log:
        # Ignore old runs. A partial line that already started isn't fresh evidence.
        log.seek(0, os.SEEK_END)
        if log.tell():
            log.seek(-1, os.SEEK_END)
            skip = log.read(1) != b"\n"
        else:
            skip = False
        stat0 = os.fstat(log.fileno())
        start_id, ticks0 = process_stat(proc.read_text())
        cpus, irq0 = interrupts(irq.read_text())
        t0 = time.monotonic()
        blank, records = 0, []
        pending = b""
        # Tail the log over the exact same interval as the proc counter deltas.
        while True:
            remaining = t0 + args.duration - time.monotonic()
            if remaining > 0:
                time.sleep(min(.2, remaining))
            st = args.log.stat()
            if not os.path.samestat(st, stat0) or st.st_size < log.tell():
                raise ValueError("log rotated/truncated")
            while True:
                data = log.read(65536)
                if not data:
                    break
                pieces = (pending + data).split(b"\n")
                pending = pieces.pop()
                if len(pending) > 1048576:
                    raise ValueError("overlong unfinished log line")
                if skip and pieces:
                    pieces.pop(0)
                    skip = False
                rec, n = read_trace(x.decode("utf-8", "replace") for x in pieces)
                records.extend(rec)
                blank += n
            if time.monotonic() >= t0 + args.duration:
                break
        if pending and not skip:
            raise ValueError("unfinished final log line")
        sid, ticks = process_stat(proc.read_text())
        cpus1, irq1 = interrupts(irq.read_text())
        span = time.monotonic() - t0
    if sid != start_id or ticks < ticks0:
        raise ValueError("process changed or counters reset")
    if cpus != cpus1 or irq1.keys() != irq0.keys() or any(irq1[k] < irq0[k] for k in irq0):
        raise ValueError("interrupt source changed or counters reset")
    cpu = 100 * (ticks - ticks0) / hz_ticks / span
    hz = sum(irq1[k] - irq0[k] for k in irq0) / span
    errors = assess(args.mode, cpu, hz, records, blank)
    return dict(mode=args.mode, duration_s=span, cpu_pct=cpu, dsi_hz=hz, trace_windows=len(records),
                min_fps=min((r[0] for r in records), default=None),
                max_avg_cpu_ms=max((r[1] for r in records), default=None),
                max_p95_cpu_ms=max((r[2] for r in records), default=None),
                blank_frame_deadlines=blank, passed=not errors, errors=errors)

def self_test():
    assert process_stat("31 (hello ) name) " + " ".join(["S"] + ["0"]*10 + ["20","10"] + ["0"]*6 + ["123"])) == (123,30)
    assert interrupts(" CPU0 CPU1\n31: 14 15 GPIO dsi_isr\n") == (("CPU0","CPU1"), {"31":29})
    try:
        interrupts(" CPU0\n")
    except ValueError:
        pass
    else:
        raise AssertionError("missing DSI accepted")
    rows, blank = read_trace(["aurora-perf: fps=60 avg_cpu_ms=4 p95_cpu_ms=5 shapes=9 vertices=45 screen=bigpicture"]*2)
    for mode in MODES:
        assert not assess(mode, 2.9, 0.5, rows, blank)
        assert assess(mode, 2.9, 0.5, rows, 1)
    assert assess("home-idle", 3.0, 0, [], 0) and assess("home-idle", 0, 1.1, [], 0)
    assert assess("library-scroll", 0, 60, [(59,3,5,"bigpicture")]*2, 0)
    assert assess("home-scroll", 0, 60, [(61,4.1,5,"bigpicture")]*2, 0)
    assert assess("decky-plugin", 0, 60, [], 0)
    print("PASS synthetic proc, trace, boundary and missing-evidence checks")

def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--mode", choices=MODES)
    p.add_argument("--pid", type=int)
    p.add_argument("--log", type=Path)
    p.add_argument("--duration", type=float, default=10)
    p.add_argument("--json-out", type=Path)
    p.add_argument("--self-test", action="store_true")
    args = p.parse_args()
    if args.self_test:
        self_test()
        return 0
    if args.pid is None or args.log is None or args.mode is None:
        p.error("--pid, --log and --mode are required")
    try:
        result = sample(args)
    except (OSError, ValueError, IndexError, KeyError) as exc:
        result = dict(mode=args.mode, passed=False, errors=[str(exc)])
    output = json.dumps(result, sort_keys=True, allow_nan=False)
    print(output)
    if args.json_out:
        args.json_out.write_text(output + "\n", encoding="utf-8")
    return 0 if result["passed"] else 1

if __name__ == "__main__":
    sys.exit(main())
