"""Offline audit of one docs/benchmarks-linux.sh CSV. No session or process access."""

import csv
import json
import math
import statistics
import sys

HEADER = "client,run,signin_window_s,main_window_s,pss_mb,processes,cpu_pct_of_core".split(",")


def _number(text, *, integer=False):
    if text in ("", "timeout"):
        return None
    value = int(text) if integer else float(text)
    return value if math.isfinite(value) and value > 0 else None


def _summary(values):
    known = [v for v in values if v is not None]
    return {"n": len(known), "median": statistics.median(known) if known else None}


def desktop_csv(lines):
    """Describe reported proxy signals, never infer cold start or full session costs."""
    reader = csv.reader(lines, strict=True)
    if next(reader, None) != HEADER:
        raise ValueError("需要单批 Linux 桌面基准 CSV")
    seen, groups = set(), {}
    for fields in reader:
        if fields == ["done"]:
            if next(reader, None) is not None:
                raise ValueError("请分批分析")
            break
        client, trial, first, main, pss, processes, cpu = fields
        trial = int(trial)
        if client not in ("steam", "aurora") or trial < 0 or (client, trial) in seen:
            raise ValueError("客户端或轮次无效、重复")
        seen.add((client, trial))
        if trial == 0:
            continue
        first, main = _number(first), _number(main)
        # Both timeout branches set t2=t0. The 45 s settle wait then has no
        # observed main-window anchor, even if the later counters are positive.
        if first is not None and main is not None and main < first:
            first = main = None
        count = _number(processes, integer=True) if main is not None else None
        groups.setdefault(client, []).append(dict(
            first_signal_s=first, main_signal_s=main, reported_processes=count,
            reported_pss_mib=_number(pss, integer=True) if count else None,
            reported_cpu_one_core_pct=_number(cpu) if count else None,
        ))
    if not groups:
        raise ValueError("没有非预热轮次")
    result = {}
    for client, rows in groups.items():
        result[client] = dict(
            runs=len(rows),
            signal="XWayland 可见窗口" if client == "aurora" else "原生窗口日志标记",
            reported={key: _summary(r[key] for r in rows) for key in rows[0]},
            cold_start_s=None, first_present_s=None, session_pss_mib=None,
            session_cpu_one_core_pct=None, wakeups=None,
        )
    return dict(scope="desktop_linux", clients=result, warnings=[
        "排除预热轮。主窗口超时或计时矛盾时排除其后的驻留数据。每项 n 为有效记录数。",
        "两个客户端采用不同窗口信号和墙钟计时，无法证明冷启动、实际呈现或可交互。",
        "进程树、PSS 和单核 CPU 仅复算原表。无法核实进程更替、读取缺失和实际时间窗。",
        "旧工具读取失败可能补零，零值无法区分缺失与真实空闲，按未知处理。",
    ])


if __name__ == "__main__":
    try:
        print(json.dumps(desktop_csv(sys.stdin), ensure_ascii=False, allow_nan=False, indent=2))
    except (ValueError, csv.Error, OverflowError):
        sys.exit("无法核验单批桌面 CSV")
