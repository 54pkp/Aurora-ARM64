"""Keep incomplete observations visible and separate from repeatable conditions."""

import json
from statistics import median

from .inputs import count, flag, metric, require, unpack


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
        if "timed_out" in p and "discarded" in p:
            require(shown + count(p["timed_out"]) + count(p["discarded"]) == p["submitted"],
                    "阶段反馈不守恒")
    for key in ("discarded", "timed_out"):
        require(sum(count(p.get(key, 0)) for p in phases) <= total[key],
                "阶段丢弃或超时超出全程")
    require(sum(p["presented"] for p in phases) <= seen
            and sum(p["submitted"] for p in phases) <= n
            and sum(p["submitted"] - p["presented"] for p in phases) <= drops
            and sum(p["zero"] for p in phases) <= total["zero_copy"]
            and sum(p["presented"] - p["zero"] for p in phases) <= seen - total["zero_copy"]
            and sum(p.get("hardware", 0) for p in phases)
            <= min(total["hw_clock"], total["hw_completion"]), "稳定窗口与全程计数矛盾")


def aligned(p):
    f = p.get("flips")
    planes = p.get("planes", [])
    if not f or len(planes) != 1 or len(planes[0]) != 8:
        return False
    plane, _, rotation, *_ = planes[0]
    masks = ([0], [1]) if rotation == 1 else ([rotation],)
    # Older anonymized summaries omitted the trace plane list.
    return bool(f.get("state") == "aligned" and count(plane, True)
                and all(type(f.get(key)) is int for key in
                        ("expected", "matched", "duplicate", "snapshots"))
                and f.get("planes", [plane]) == [plane]
                and f.get("requested_rotation") in masks
                and f.get("matched") == f.get("expected") == p["presented"]
                and f.get("duplicate") == 0
                and f.get("snapshots") == p.get("observations")
                and count(p.get("observations", 0)) >= 3
                and 2 <= count(f.get("framebuffers", 0)) <= p["presented"])


def consistent(run, p):
    # Only narrow the producer's verdict. A summary cannot reconstruct ownership,
    # the exact FB timeline, or the underlying compositor decision.
    c = run["conditions"]
    if (c["scope"] != "panel" or p.get("verdict") != "primary-consistent"
            or run.get("renderer") == "software" or run.get("software") or run.get("failed")):
        return False
    planes = p.get("planes", [])
    if len(planes) != 1 or len(planes[0]) != 8:
        return False
    plane, fmt, rotation, modifier, w, h, dw, dh = planes[0]
    if type(plane) is not int or plane <= 0 or not isinstance(modifier, str) or not modifier.strip():
        return False
    formats = {
        (10, 10, 10, 0): {"XR30", "XB30"},
        (8, 8, 8, 8): {"AR24", "AB24"},
    }
    if fmt not in formats.get((*c["rgb_bits"], c["alpha_bits"]), set()):
        return False
    if c["trace"] != "off" and not aligned(p):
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


def transition_counts(run):
    """Solve the four disjoint loss buckets before aggregating rounds."""
    total = run["totals"]
    phases = list(run["phases"].values())
    src = run["pacing"]
    losses = [p["submitted"] - p["presented"] for p in phases]
    outside = total["discarded"] + total["timed_out"] - sum(losses)
    other = {"losses": outside, "losses_derived": src.get("outside_losses_derived", False)}
    for key in ("discarded", "timed_out"):
        if key + "_outside_stable" in src:
            other[key] = src[key + "_outside_stable"]

    remaining = [total["discarded"], total["timed_out"]]
    unknown = []
    for p, loss in zip(phases + [other], losses + [outside]):
        p["losses_derived"] = flag(p.get("losses_derived", False))
        if "discarded" not in p and "timed_out" not in p:
            unknown.append((p, loss))
            continue
        if "discarded" not in p or "timed_out" not in p:
            p["losses_derived"] = True
            missing = "discarded" if "discarded" not in p else "timed_out"
            p[missing] = loss - count(p.get("discarded", p.get("timed_out")))
        d, t = count(p["discarded"]), count(p["timed_out"])
        require(d + t == loss, "未呈现计数不守恒")
        remaining[0] -= d
        remaining[1] -= t
    d, t = remaining
    require(min(d, t) >= 0, "分段丢弃或超时超过整轮")
    for p, loss in unknown:
        low, high = max(0, loss - t), min(loss, d)
        if low == high:
            p.update(discarded=low, timed_out=loss - low, losses_derived=True)
        else:
            p.update(discarded=None, timed_out=None, losses_derived=False)

    n = max(0, total["presented"] - 1)
    require(count(src.get("intervals", n)) == n, "整轮间隔数与呈现数不符")
    if "long" in src:
        extra = count(src["long"]) - sum(p["long"] for p in phases)
        capacity = n - sum(max(0, p["presented"] - 1) for p in phases)
        require(0 <= extra <= capacity and count(src.get("long_outside_stable", extra)) == extra,
                "整轮与稳定段长间隔数矛盾")
        other.update(long=src["long"], long_outside_stable=extra)
    else:
        require("long_outside_stable" not in src, "缺少整轮长间隔计数")
    q = src.get("interval_ms")
    if q is not None:
        require(n and isinstance(q, list) and len(q) == 3 and all(metric(v) is not None for v in q)
                and q == sorted(q), "整轮间隔分位数错误")
    other["interval_ms"] = q
    peak = metric(src.get("max_interval_ms"))
    if peak is not None:
        require(n and all(peak >= (p.get("max_interval_ms") or p["interval_ms"][-1] or 0)
                          for p in phases), "整轮峰值小于稳定段间隔或缺少呈现")
        require(q is None or peak >= q[-1], "整轮峰值小于整轮 P99")
    other["max_interval_ms"] = peak
    run["pacing"] = other


def summarize_counts(parts):
    # No partial sum or partial maximum masquerading as a complete set of runs.
    result = {"losses_derived_runs": sum(p["losses_derived"] for p in parts)}
    for key in ("discarded", "timed_out", "max_interval_ms"):
        values = [p.get(key) for p in parts]
        combine = max if key == "max_interval_ms" else sum
        result[key] = None if None in values else combine(values)
    return result


def pacing_summary(runs):
    parts = [r["pacing"] for r in runs]
    stats = summarize_counts(parts)
    quantiles = [p["interval_ms"] for p in parts if p["interval_ms"] is not None]
    result = dict(interval_ms=[middle(col) for col in zip(*quantiles)] or [None] * 3,
                  interval_ms_runs=len(quantiles),
                  losses_outside_stable=sum(p["losses"] for p in parts),
                  discarded_outside_stable=stats["discarded"],
                  timed_out_outside_stable=stats["timed_out"],
                  outside_losses_derived_runs=stats["losses_derived_runs"],
                  max_interval_ms=stats["max_interval_ms"])
    for key in ("long", "long_outside_stable"):
        result[key] = sum(p[key] for p in parts) if all(key in p for p in parts) else None
    return result


def inspect(run):
    c, warnings = run["conditions"], run["warnings"]
    unknown = []
    if c["workload"] == "demo":
        return ["输出刷新率"] if c["output_hz"] is None else []
    for key, label in (("fps", "应用帧率"), ("warmup", "预热"),
                       ("wl_transform", "缓冲方向"), ("output_transform", "输出方向")):
        if c[key] is None:
            unknown.append(label)
    if c["workload"] == "guide" and c["instant"] is None:
        unknown.append("动画")
    if "rgb_bits" in c and c["alpha_bits"] is None:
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
    if c["warmup"] == 0:
        warnings.append("未预热，可能包含首帧开销")
    if c["workload"] == "guide":
        if not total["zero_copy"]:
            run["first_inflight_zero_after_close_ms"] = None
            run["first_zero_by_present_after_close_ms"] = None
        if run["first_zero_after_close_ms"] is not None and not total["zero_copy"]:
            run["first_zero_after_close_ms"] = None
            warnings.append("无零拷贝帧，排除首帧恢复时间")
        if steady is not None and total["zero_copy"] < run["streak"]:
            run["sustained_zero_after_close_ms"] = run["paced_zero_after_close_ms"] = None
            warnings.append("连续帧数量不足，排除持续恢复时间")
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
        if not periods:
            warnings.append("摘要未记录协议刷新周期，不能用标称周期补齐")
        elif 0 in periods:
            warnings.append("协议刷新周期含 0，表示未指定，不能视为 0 ms")
        if periods and any(count(t) and abs(t * c["output_hz"] - 1e9) > 1e7 for t in periods):
            run["separate"] = True
            warnings.append("反馈周期偏离目标超过 1%")
        for key in ("interval_ms", "latency_ms"):
            series = p.get(key)
            if p["presented"] < (2 if key == "interval_ms" else 1):
                run["separate"] = True
                warnings.append("呈现帧数不足，相应分位数不计入统计")
                p[key] = [None] * 3
            elif series is None or series == [None] * 3:
                warnings.append("缺少阶段帧间隔或提交等待分位数")
                p[key] = [None] * 3
            else:
                require(len(series) == 3 and all(metric(x) is not None for x in series)
                        and sorted(series) == series, "分位数应依次为 P50、P95、P99")
        peak = metric(p.get("max_interval_ms"))
        if peak is not None:
            require(p["presented"] >= 2 and peak >= (p["interval_ms"][-1] or 0),
                    "阶段峰值小于 P99 或缺少呈现")
    if "pacing" in run:
        transition_counts(run)
    if c["scope"] == "panel":
        ids = {plane[0] for p in run["phases"].values() for plane in p.get("planes", [])}
        crtcs = {v for p in run["phases"].values() for v in p.get("panel_crtcs", ())}
        if len(ids) > 1 or len(crtcs) > 1 or None in crtcs:
            run["separate"] = True
            run["phases"]["resumed"]["consistent"] = False
            warnings.append("主平面或显示控制器不一致，不能确认原路径恢复")
    return unknown


def middle(values):
    valid = [v for v in values if v is not None]
    return round(median(valid), 3) if valid else None


def phase_summary(phases):
    result = {k: sum(p[k] for p in phases) for k in ("submitted", "presented", "zero", "long")}
    if "losses_derived" in phases[0]:
        result.update(summarize_counts(phases))
    result["consistent_runs"] = sum(p["consistent"] for p in phases)
    result["trace_runs"] = sum("flips" in p for p in phases)
    result["aligned_frames"] = sum(p["presented"] for p in phases if aligned(p))
    for k in ("interval_ms", "latency_ms"):
        result[k] = [middle(col) for col in zip(*(p[k] for p in phases))]
        result[k + "_runs"] = sum(p[k][0] is not None for p in phases)
    tails = [p["interval_ms"][2] for p in phases if p["interval_ms"][2] is not None]
    result["p99_range_ms"] = [min(tails), max(tails)] if tails else None
    return result


def menu_path(run):
    """One deduplicated ID alone says nothing about the menu's scanout path."""
    menu = run["phases"]["menu"]
    if menu["zero"]:
        return menu["consistent"]
    planes = menu.get("planes", [])
    if (menu.get("verdict") != "no-zero-copy" or not menu["presented"]
            or type(menu.get("observations")) is not int or menu["observations"] < 3
            or len(planes) != 1 or len(planes[0]) != 8):
        return False
    plane, fmt, rotation, modifier, w, h, dw, dh = planes[0]
    # The compositor may present a portrait menu over a landscape workload.
    transform = run["conditions"]["output_transform"]
    return (all(type(x) is int for x in (plane, rotation, w, h, dw, dh))
            and 0 < plane < 2**32 and isinstance(fmt, str) and len(fmt.strip()) == 4
            and isinstance(modifier, str) and bool(modifier.strip())
            and (dw, dh) == (1080, 1920)
            and ((w, h, rotation) == (1080, 1920, 1)
                 or ((w, h) == (1920, 1080) and rotation in (2, 8)
                     and (transform is None or rotation == 1 << transform))))


def aggregate(runs):
    first = runs[0]
    warnings = list(dict.fromkeys(w for r in runs for w in r["warnings"]))
    valid = [r["pss"] / 1024 for r in runs if r["pss"] is not None]
    if len(valid) != len(runs):
        warnings.append("PSS 缺失，保留其他指标，禁止补零")
    row = dict(compositor=first["compositor"], variant=first["variant"], runs=len(runs),
               renderer=first.get("renderer"), compositor_version=first["compositor_version"],
               landscape_consistent_runs=None,
               pss_runs=len(valid), pss_mib=middle(valid), warnings=warnings,
               presented=None, submitted=None)
    if "native" in first:
        row["native_runs"] = sum(r["native"] for r in runs)
        row["flags"] = sorted({r["flags"] for r in runs})
        row["ready_ui_ms_runs"] = sum(r["ready_ui_ms"] is not None for r in runs)
        row["ready_ui_ms"] = middle(r["ready_ui_ms"] for r in runs)
        if len(row["flags"]) > 1:
            warnings.append("各轮公布协议有差异")
        return row
    for k in ("submitted", "presented", "discarded", "timed_out", "missed_slots", "zero_copy"):
        row[k] = sum(r["totals"][k] for r in runs)
    row["phases"] = {k: phase_summary([r["phases"][k] for r in runs])
                     for k in first["phases"]}
    for k in ("cpu", "opening_ms", "teardown_ms", "first_zero_after_close_ms",
              "sustained_zero_after_close_ms", "first_zero_by_present_after_close_ms",
              "first_inflight_zero_after_close_ms", "paced_zero_after_close_ms"):
        if k in first:
            row[k] = middle(r[k] for r in runs)
            row[k + "_runs"] = sum(r[k] is not None for r in runs)
    if row["cpu_runs"] < len(runs):
        warnings.append("CPU 采样不全")
    if "resumed" in row["phases"]:
        row["pacing"] = pacing_summary(runs)
        row["zero_copy_interruption_runs"] = sum(r["zero_copy_interruption"] is True for r in runs)
        row["menu_all_zero_copy_runs"] = sum(r["zero_copy_interruption"] is False for r in runs)
        row["recovered_runs"] = sum(r["phases"]["full"]["consistent"]
                                    and menu_path(r)
                                    and (r["conditions"]["trace"] == "off"
                                         or aligned(r["phases"]["menu"]))
                                    and r["phases"]["resumed"]["consistent"] for r in runs)
        c = first["conditions"]
        if c["scope"] == "panel" and not c["wl_transform"] and c["output_transform"] is not None:
            row["landscape_consistent_runs"] = row["recovered_runs"]
        if row["recovered_runs"] and row["sustained_zero_after_close_ms_runs"] < len(runs):
            warnings.append("缺少持续零拷贝恢复时间")
        if first["conditions"]["workload"] == "guide" and row["opening_ms_runs"] < len(runs):
            warnings.append("菜单首帧计时不全")
    return row


def timing_observed(run):
    """Coverage for the untraced physical baseline, never a feature or performance pass."""
    c = run["conditions"]
    return (c["scope"] == "panel" and c["trace"] == "off" and not run["separate"]
            and run["atomic"] == 0 and c["warmup"] and not run["totals"]["timed_out"]
            and all(p["interval_ms"][0] is not None and p["latency_ms"][0] is not None
                    and p.get("refresh_ns") and 0 not in p["refresh_ns"]
                    for p in run["phases"].values()))


def compare(documents):
    result = {"groups": [], "failures": [], "warnings": []}
    warnings = result["warnings"]
    for source, doc in enumerate(documents, 1):
        buckets = {}
        try:
            for i, run in enumerate(unpack(doc, warnings, result["failures"], source), 1):
                missing = inspect(run)
                c = run["conditions"]
                run["baseline_observed"] = (run["compositor"] == "kwin" and not missing
                                            and bool(timing_observed(run)))
                key = json.dumps(c, sort_keys=True)
                group = buckets.setdefault(key, dict(source=source, conditions=c,
                                                      unknown=missing, rows={}))
                # Missing controls and biased observations stay as single runs.
                separate = missing or run["separate"]
                candidate = (run["compositor"], run["variant"], run.get("renderer"),
                             run["compositor_version"], i if separate else None)
                group["rows"].setdefault(candidate, []).append(run)
        except (KeyError, IndexError, TypeError, AttributeError, OverflowError) as exc:
            raise ValueError(f"批次 {source} 格式、单位或必需字段不正确") from exc
        require(buckets or any(f["source"] == source for f in result["failures"]),
                "输入没有测量记录")
        for group in buckets.values():
            baseline = sum(r["baseline_observed"] for runs in group["rows"].values() for r in runs)
            group["rows"] = [aggregate(r) for r in group["rows"].values()]
            n = {r["runs"] for r in group["rows"]}
            group["warnings"] = []
            c = group["conditions"]
            if not c["versions"] or any(not r["compositor_version"] for r in group["rows"]):
                group["warnings"].append("版本记录不全，批内中位数仅供描述")
            if c["scope"] == "panel" and c["wl_transform"]:
                group["warnings"].append("客户端预旋转，仅验证该缓冲路径，不代表普通横屏原生直出")
            if min(n) < 3:
                group["warnings"].append("不足三轮，仅作观察")
            if len(n) > 1:
                group["warnings"].append("各候选轮数不等")
            candidates = {(r["compositor"], r["variant"], r["renderer"]) for r in group["rows"]}
            if len(candidates) == 1:
                group["warnings"].append("无同条件对照")
            if c["scope"] == "panel":
                group["kwin_timing_runs"] = baseline
                if not baseline:
                    group["warnings"].append("本组缺同条件、无追踪且三段计时齐全的 KWin 内屏基线")
            if group["unknown"]:
                group["warnings"].append("条件缺项，逐轮列出")
            if group["conditions"].get("trace", "off") != "off":
                group["warnings"].append("带翻页追踪，仅核验证据")
            result["groups"].append(group)
    require(result["groups"] or result["failures"], "没有输入")
    if result["failures"]:
        warnings.append("失败轮次单列，退出码无法证明失败原因或直出能力")
    if any(g["conditions"]["scope"] == "panel" for g in result["groups"]):
        if not any(g.get("kwin_timing_runs") for g in result["groups"]):
            warnings.append("缺少 KWin 内屏有效基线，不能据此比较实屏性能")
    return result
