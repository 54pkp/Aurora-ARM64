"""Keep incomplete observations visible and separate from repeatable conditions."""

import json
from statistics import median

from .inputs import count, metric, require, unpack


def validate_counts(total, phases):
    n = count(total["submitted"], True)
    seen = count(total["presented"])
    drops = count(total["discarded"]) + count(total["timed_out"])
    require(seen + drops == n, "提交、呈现、丢弃与超时不守恒")
    count(total["missed_slots"])
    for key in ("zero_copy", "hw_clock", "hw_completion", "vsync"):
        require(count(total[key]) <= seen, "反馈标志计数超过呈现数")
    for p in phases:
        shown = count(p["presented"])
        require(shown <= count(p["submitted"]) and count(p["zero"]) <= shown
                and count(p["long"]) <= max(shown - 1, 0), "阶段计数越界")
        require(count(p.get("longest_zero", 0)) <= p["zero"]
                and count(p.get("hardware", 0)) <= shown, "硬件或连续帧计数越界")
        if "timed_out" in p:
            require(shown + count(p["timed_out"]) + count(p["discarded"]) == p["submitted"],
                    "阶段反馈不守恒")
    for key in ("discarded", "timed_out"):
        require(sum(count(p.get(key, 0)) for p in phases) <= total[key],
                "阶段丢弃或超时超出全程")
    require(sum(p["presented"] for p in phases) <= seen
            and sum(p["submitted"] for p in phases) <= n
            and sum(p["submitted"] - p["presented"] for p in phases) <= drops
            and sum(p["zero"] for p in phases) <= total["zero_copy"]
            and sum(p.get("hardware", 0) for p in phases)
            <= min(total["hw_clock"], total["hw_completion"]), "稳定窗口与全程计数矛盾")


def aligned(p):
    f = p.get("flips")
    return bool(f and f.get("state") == "aligned"
                and f.get("matched") == f.get("expected") == p["presented"]
                and f.get("duplicate") == 0
                and f.get("snapshots") == p.get("observations")
                and count(p.get("observations", 0)) >= 3
                and count(f.get("framebuffers", 0)) >= 2)


def consistent(run, p):
    # Only narrow the producer's verdict. A summary cannot reconstruct ownership,
    # the exact FB timeline, or the underlying compositor decision.
    c = run["conditions"]
    if c["scope"] != "panel" or p.get("verdict") != "primary-consistent":
        return False
    planes = p.get("planes", [])
    if len(planes) != 1 or len(planes[0]) != 8:
        return False
    _, fmt, rotation, modifier, w, h, dw, dh = planes[0]
    formats = {
        (10, 10, 10, 0): {"XR30", "XB30"},
        (8, 8, 8, 8): {"AR24", "AB24"},
    }
    if fmt not in formats.get((*c["rgb_bits"], c["alpha_bits"]), set()):
        return False
    if c["trace"] != "off":
        masks = ([0], [1]) if rotation == 1 else ([rotation],)
        if not aligned(p) or p["flips"].get("requested_rotation") not in masks:
            return False
    if c["output_transform"] is not None:
        expected = 1 if c["wl_transform"] else 1 << c["output_transform"]
        if rotation != expected or c["wl_transform"] not in (0, c["output_transform"]):
            return False
    return bool(run["atomic"] == 0 and not run["totals"]["timed_out"]
                and p["presented"] == p["zero"] == p.get("hardware")
                and p.get("longest_zero", 0) >= run["streak"]
                and run["streak"] == (c["fps"] or c["output_hz"]) // 4
                and count(p.get("observations", 0)) >= 3
                and ("framebuffers" not in p or count(p["framebuffers"]) >= 2)
                and [w, h] == c["buffer"] and [dw, dh] == [1080, 1920]
                and fmt and modifier is not None
                and (rotation == 1 if c["wl_transform"] else rotation in (2, 8)))


def inspect(run):
    c, warnings = run["conditions"], run["warnings"]
    unknown = []
    if c["workload"] == "demo":
        return unknown
    for key, label in (("fps", "应用帧率"), ("warmup", "预热"),
                       ("wl_transform", "缓冲方向"), ("output_transform", "输出方向")):
        if c[key] is None:
            unknown.append(label)
    if c["workload"] == "guide" and c["instant"] is None:
        unknown.append("动画")
    if "alpha_bits" in c and c["alpha_bits"] is None:
        unknown.append("透明通道位深")
    if c["fps"] and c["fps"] != c["output_hz"]:
        warnings.append("应用帧率与输出刷新率不同")
    if c["wl_transform"] and c["output_transform"] not in (None, c["wl_transform"]):
        run["separate"] = True
        warnings.append("预旋转方向与输出方向不一致")
    steady = run.get("sustained_zero_after_close_ms")
    if steady is not None and steady > run["first_zero_after_close_ms"]:
        warnings.append("首张零拷贝之后才进入连续恢复，复查丢弃与间隔")
    total = run["totals"]
    validate_counts(total, list(run["phases"].values()))
    if total["timed_out"] or total["missed_slots"]:
        warnings.append("有反馈超时或错过提交时隙")
    if c["scope"] == "panel":
        if run["atomic"] is None:
            warnings.append("缺少原子提交失败计数")
        elif count(run["atomic"]):
            run["separate"] = True
            warnings.append("出现原子提交失败")
    if c.get("trace") == "partial":
        run["separate"] = True
        warnings.append("三阶段翻页追踪不完整")
    for p in run["phases"].values():
        p["consistent"] = consistent(run, p)
        if c["scope"] == "panel":
            if "flips" in p and not aligned(p):
                run["separate"] = True
                warnings.append("翻页证据不足或冲突")
            if (p["zero"] or p.get("verdict") != "no-zero-copy") and not p["consistent"]:
                warnings.append("部分阶段主平面未确认")
        if p["long"]:
            warnings.append("稳定窗口含长间隔，不能只看 P99")
        periods = p.get("refresh_ns")
        if not periods or 0 in periods:
            warnings.append("协议刷新周期缺失或未指定")
        if periods and any(count(t) and abs(t * c["output_hz"] - 1e9) > 1e7 for t in periods):
            run["separate"] = True
            warnings.append("反馈周期偏离目标超过 1%")
        for key in ("interval_ms", "latency_ms"):
            series = p.get(key)
            if series is None or series == [None] * 3:
                warnings.append("缺少阶段帧间隔或提交等待分位数")
                p[key] = [None] * 3
            else:
                require(len(series) == 3 and all(metric(x) is not None for x in series)
                        and sorted(series) == series, "分位数应依次为 P50、P95、P99")
    return unknown


def middle(values):
    valid = [v for v in values if v is not None]
    return round(median(valid), 3) if valid else None


def phase_summary(phases):
    result = {k: sum(p[k] for p in phases) for k in ("submitted", "presented", "zero", "long")}
    result["consistent_runs"] = sum(p["consistent"] for p in phases)
    result["trace_runs"] = sum("flips" in p for p in phases)
    result["aligned_frames"] = sum(p["presented"] for p in phases if aligned(p))
    for k in ("interval_ms", "latency_ms"):
        result[k] = [middle(col) for col in zip(*(p[k] for p in phases))]
        result[k + "_runs"] = sum(p[k][0] is not None for p in phases)
    tails = [p["interval_ms"][2] for p in phases if p["interval_ms"][2] is not None]
    result["p99_range_ms"] = [min(tails), max(tails)] if tails else None
    return result


def aggregate(runs):
    first = runs[0]
    warnings = list(dict.fromkeys(w for r in runs for w in r["warnings"]))
    valid = [r["pss"] / 1024 for r in runs if r["pss"] is not None]
    if len(valid) != len(runs):
        warnings.append("PSS 缺失，保留其他指标，禁止补零")
    row = dict(compositor=first["compositor"], variant=first["variant"], runs=len(runs),
               renderer=first.get("renderer"),
               pss_runs=len(valid), pss_mib=middle(valid), warnings=warnings,
               presented=None, submitted=None)
    if "native" in first:
        row["native_runs"] = sum(r["native"] for r in runs)
        row["flags"] = sorted({r["flags"] for r in runs})
        row["ready_ui_ms"] = middle(r["ready_ui_ms"] for r in runs)
        if len(row["flags"]) > 1:
            warnings.append("各轮公布协议有差异")
        return row
    for k in ("submitted", "presented", "discarded", "timed_out", "missed_slots", "zero_copy"):
        row[k] = sum(r["totals"][k] for r in runs)
    row["phases"] = {k: phase_summary([r["phases"][k] for r in runs])
                     for k in first["phases"]}
    for k in ("cpu", "opening_ms", "teardown_ms", "first_zero_after_close_ms",
              "sustained_zero_after_close_ms"):
        if k in first:
            row[k] = middle(r[k] for r in runs)
            row[k + "_runs"] = sum(r[k] is not None for r in runs)
    if row["cpu_runs"] < len(runs):
        warnings.append("CPU 采样不全")
    if "resumed" in row["phases"]:
        row["recovered_runs"] = sum(r["phases"]["full"]["consistent"]
                                    and r["phases"]["resumed"]["consistent"] for r in runs)
        if row["recovered_runs"] and row["sustained_zero_after_close_ms_runs"] < len(runs):
            warnings.append("缺少持续零拷贝恢复时间")
        if first["conditions"]["workload"] == "guide" and row["opening_ms_runs"] < len(runs):
            warnings.append("菜单首帧计时不全")
    return row


def compare(documents):
    result = {"groups": [], "failures": [], "warnings": []}
    warnings = result["warnings"]
    for source, doc in enumerate(documents, 1):
        buckets = {}
        try:
            for i, run in enumerate(unpack(doc, warnings, result["failures"], source), 1):
                missing = inspect(run)
                c = run["conditions"]
                key = json.dumps(c, sort_keys=True)
                group = buckets.setdefault(key, dict(source=source, conditions=c,
                                                      unknown=missing, rows={}))
                # Missing controls and biased observations stay as single runs.
                separate = missing or run["separate"]
                candidate = (run["compositor"], run["variant"], run.get("renderer"),
                             i if separate else None)
                group["rows"].setdefault(candidate, []).append(run)
        except (KeyError, IndexError, TypeError, AttributeError, OverflowError) as exc:
            raise ValueError(f"批次 {source} 格式、单位或必需字段不正确") from exc
        require(buckets or any(f["source"] == source for f in result["failures"]),
                "输入没有测量记录")
        for group in buckets.values():
            group["rows"] = [aggregate(r) for r in group["rows"].values()]
            n = {r["runs"] for r in group["rows"]}
            group["warnings"] = []
            if min(n) < 3:
                group["warnings"].append("不足三轮，仅作观察")
            if len(n) > 1:
                group["warnings"].append("各候选轮数不等")
            candidates = {(r["compositor"], r["variant"], r["renderer"]) for r in group["rows"]}
            if len(candidates) == 1:
                group["warnings"].append("无同条件对照")
            elif group["conditions"]["scope"] == "panel" and not any(
                    r["compositor"] == "kwin" for r in group["rows"]):
                group["warnings"].append("本组缺 KWin 基线")
            if group["unknown"]:
                group["warnings"].append("条件缺项，逐轮列出")
            if group["conditions"].get("trace", "off") != "off":
                group["warnings"].append("带翻页追踪，仅核验证据")
            result["groups"].append(group)
    require(result["groups"] or result["failures"], "没有输入")
    if result["failures"]:
        warnings.append("失败轮次单列，退出码无法证明失败原因或直出能力")
    if any(g["conditions"]["scope"] == "panel" for g in result["groups"]):
        if not any(g["conditions"]["scope"] == "panel"
                   and any(r["compositor"] == "kwin" for r in g["rows"]) for g in result["groups"]):
            warnings.append("缺少 KWin 内屏有效基线，不能据此比较实屏性能")
    return result
