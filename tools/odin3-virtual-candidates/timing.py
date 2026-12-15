"""Describe one ordered series of presentation gaps, without inferring its cause."""

import math
from collections.abc import Iterable, Mapping, Set
from statistics import median


def _number(value):
    if type(value) in (int, float):
        try:
            if math.isfinite(value):
                return value
        except OverflowError:
            pass
    raise ValueError("数值须为有限实数")


def _periodicity(starts, invalid):
    # Consecutive long intervals form one event. A burst is not a 1-frame cycle.
    gaps = [b - a for a, b in zip(starts, starts[1:])]
    result = {"status": "insufficient", "start_gaps": gaps, "period_intervals": None}
    if invalid:
        result["status"] = "invalid-clock"
    elif len(gaps) >= 4:
        center = median(gaps)
        tolerance = 1 if center >= 10 else 0
        if all(abs(gap - center) <= tolerance for gap in gaps):
            result.update(status="candidate", period_intervals=center)
        else:
            result["status"] = "irregular"
    return result


def analyze_intervals(intervals_ms, hz, *, warmup=0):
    """Analyze one run. Indices are zero-based after skipping warmup intervals.

    Supply adjacent *presented* intervals, never sorted values or percentiles.
    odin3-present already excludes warmup, so pass warmup=0 for its output.
    Long means strictly above 1.5 target periods. An invalid clock suppresses
    pattern inference but its nonpositive values remain visible in counts.
    """
    if _number(hz) <= 0 or not math.isfinite(1500 / hz):
        raise ValueError("目标帧率必须为有效正数")
    if type(warmup) is not int or warmup < 0:
        raise ValueError("预热间隔数必须为非负整数")
    if not isinstance(intervals_ms, Iterable) or isinstance(
        intervals_ms, (str, bytes, bytearray, Mapping, Set)
    ):
        raise ValueError("需要按时间排序的呈现间隔")
    values = [_number(x) for x in intervals_ms]
    if warmup > len(values):
        raise ValueError("预热间隔数超过输入长度")
    measured = values[warmup:]
    count = len(measured)
    threshold = 1500 / hz
    indices = [i for i, t in enumerate(measured) if t > threshold]
    invalid = [i for i, t in enumerate(measured) if t <= 0]

    runs = []
    for i in indices:
        if runs and runs[-1]["start"] + runs[-1]["length"] == i:
            runs[-1]["length"] += 1
        else:
            runs.append({"start": i, "length": 1})
    bursts = [run for run in runs if run["length"] >= 2]
    periodicity = _periodicity([run["start"] for run in runs], invalid)

    # Disjoint first/last 10% windows. A short series has no useful edge bands.
    width = count // 10
    edges = None
    if width:
        head = sum(i < width for i in indices)
        tail = sum(i >= count - width for i in indices)
        edges = {
            "width": width,
            "head_long": head,
            "middle_long": len(indices) - head - tail,
            "tail_long": tail,
        }

    warnings = []
    if invalid:
        warnings.append("呈现时钟出现非正间隔，暂停周期判断")
    if not width:
        warnings.append("不足 10 个间隔，未划分首尾窗口")
    if bursts:
        warnings.append("有连续长间隔，周期判断按每段起点计数")
    if indices and edges and not edges["middle_long"]:
        warnings.append("长间隔仅在首尾窗口出现")
    if periodicity["status"] == "candidate":
        warnings.append("长间隔起点近似等距，需独立复测，不能据此归因")

    ordered = sorted(measured)
    return {
        "hz": hz,
        "warmup": warmup,
        "count": count,
        "threshold_ms": threshold,
        "interval_ms": [
            ordered[math.ceil(q * count / 100) - 1] for q in (50, 95, 99)
        ] if count else None,
        "max_ms": max(measured, default=None),
        "long": len(indices),
        "long_indices": indices,
        "nonpositive": len(invalid),
        "nonpositive_indices": invalid,
        "bursts": bursts,
        "periodicity": periodicity,
        "edges": edges,
        "warnings": warnings,
    }
