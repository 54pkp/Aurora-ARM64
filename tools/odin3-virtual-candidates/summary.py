#!/usr/bin/env python3
"""Offline, diagnostic-only summaries of virtual candidate JSONL. Never select a winner."""

import argparse
import hashlib
import json
import math
import sys
from collections import Counter
from pathlib import Path
from statistics import median

NAMES = {"wayfire", "labwc", "weston", "niri", "cosmic", "kwin", "cage", "cage-vk",
         "sway", "sway-vk", "weston-vk", "jay-virtual"}
STATUS = ("ok", "failed", "review", "unknown")
COUNTS = ("submitted", "presented", "discarded", "timed_out", "missed_slots")
QUANTILES = ("latency_ms", "interval_ms")
MISSING = object()


def integer(value):
    return value if type(value) is int and 0 <= value < 2**63 else None


def number(value):
    return value if type(value) in (int, float) and 0 <= value < 1e12 else None


def label(value, allowed):
    return value if isinstance(value, str) and value in allowed else "unknown"


def unique(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError
        result[key] = value
    return result


def digest(value):
    encoded = json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False)
    return hashlib.sha256(encoded.encode("ascii")).digest()


def quantiles(series):
    """Nearest ranks, one run only. Convert nanoseconds after selection."""
    if not series:
        return None
    ordered = sorted(series)
    # An even sample can have a half-nanosecond median absolute deviation.
    return [round(ordered[math.ceil(q * len(series) / 100) - 1] / 1e6, 7)
            for q in (50, 95, 99)]


def declared(row):
    """Unverified headers survive as diagnostics, never as pooled frame evidence."""
    out = {key: integer(row.get(key)) for key in (*COUNTS, "long")}
    for key, field in zip(QUANTILES, ("submit_to_present", "interval")):
        series = row.get(field)
        out[key] = (series if isinstance(series, list) and len(series) == 3
                    and all(number(x) is not None for x in series)
                    and sorted(series) == series else None)
    if out["presented"] == 0:
        out["latency_ms"] = None
    if out["presented"] in (0, 1):
        out["interval_ms"] = out["long"] = None
    return out


def check(ok):
    if not ok:
        raise ValueError


def frames(row, hz):
    """Rebuild intervals from the SDK's relative submission times, across dropped rows."""
    cadence = row["cadence"]
    cols, rows = cadence["columns"], cadence["rows"]
    check(cols == ["slot", "state", "submit_offset_ns", "interval_ns", "submit_to_present_ns",
                   "late_ns", "swap_ns", "feedback_delay_ns", "refresh_ns"])
    check(isinstance(rows, list) and 0 < len(rows) <= 7200)
    check(integer(cadence.get("hz")) == hz and integer(cadence.get("warmup")) == 0)
    latency, intervals, refresh = [], [], set()
    discarded = timeouts = 0
    prev_present = prev_slot = prev_submit = None
    for i, values in enumerate(rows):
        check(isinstance(values, list) and len(values) == len(cols))
        item = dict(zip(cols, values))
        slot, submit = integer(item["slot"]), integer(item["submit_offset_ns"])
        check(slot is not None and submit is not None)
        check(type(item["late_ns"]) is int and integer(item["swap_ns"]) is not None)
        wait = item["feedback_delay_ns"]
        check(wait is None if item["state"] == "timeout" else integer(wait) is not None)
        if i == 0:
            first_slot = slot
            check(submit == 0)
        else:
            check(slot > prev_slot and submit > prev_submit)
        prev_slot, prev_submit = slot, submit
        gap, delay = item["interval_ns"], item["submit_to_present_ns"]
        if item["state"] != "presented":
            check(item["state"] in ("discarded", "timeout"))
            check(gap is None and delay is None and item["refresh_ns"] is None)
            discarded += item["state"] == "discarded"
            timeouts += item["state"] == "timeout"
            continue
        check(integer(delay) is not None and integer(item["refresh_ns"]) is not None)
        presented = submit + delay
        if prev_present is None:
            check(gap is None)
        else:
            check(integer(gap) is not None and gap == presented - prev_present > 0)
            intervals.append(gap)
        prev_present = presented
        latency.append(delay)
        refresh.add(item["refresh_ns"])
    count = dict(submitted=len(rows), presented=len(latency), discarded=discarded,
                 timed_out=timeouts, intervals=len(intervals),
                 long=sum(t * hz > 1_500_000_000 for t in intervals))
    # The first measured slot can already be late. The last warmup slot is not exported.
    missed = integer(row.get("missed_slots"))
    if missed is not None:
        check(prev_slot - first_slot + 1 - len(rows) <= missed
              <= prev_slot + 1 - hz // 2 - len(rows))
    check(first_slot >= hz // 2)
    center = median(intervals) if intervals else None
    deviations = [abs(t - center) for t in intervals]
    return dict(count, missed_slots=missed, latency_ms=quantiles(latency),
                interval_ms=quantiles(intervals),
                jitter_p95_ms=quantiles(deviations)[1] if deviations else None,
                refresh_ns=sorted(refresh))


def mode(value, hz):
    return (isinstance(value, dict) and value.get("current") == [[1920, 1080, hz]]
            and value.get("transform") == ["normal"]
            and value.get("logical") in ([], [[1920, 1080]]))


def diagnostic_signals(row):
    """Read fixed counters only. Never copy messages, titles, or paths."""
    renderer = row.get("renderer")
    software = bool(row.get("software") or row.get("software_renderer"))
    if isinstance(renderer, str):
        software |= any(t in renderer.lower() for t in ("software", "llvmpipe", "lavapipe",
                                                         "swrast", "softpipe", "swiftshader"))
    if isinstance(row.get("errors"), list):
        software |= "software_renderer_seen" in row["errors"]
    stages = row.get("stages")
    logs = []
    fault = not isinstance(stages, dict) or not stages
    if isinstance(stages, dict):
        for phases in stages.values():
            if not isinstance(phases, dict) or not phases:
                fault = True
                continue
            logs.extend(phases.values())
    if "probe_log" in row:
        logs.append(row["probe_log"])
    for log in logs:
        if not isinstance(log, dict) or not isinstance(log.get("signals"), dict):
            fault = True
            continue
        signals = log["signals"]
        software |= bool(signals.get("software_renderer"))
        fault |= bool(log.get("errors") != {} or log.get("truncated") is not False
                      or signals.get("error_level"))
    return software, fault


def classify(row):
    """Separate attempted workload / target refresh from evidence of the active mode."""
    name = label(row.get("name"), NAMES)
    workload = label(row.get("test"), ("ui", "nested", "present"))
    hz = integer(row.get("requested_hz", row.get("hz")))
    lab = label(row.get("lab"), ("stock", "enabled", "disabled"))
    if (row.get("scope") != "virtual" or row.get("physical") is not None
            or "scanout" in row or "panel" in row):
        env = "outside"
    elif (workload == "nested" or name in ("niri", "cosmic")
          or "inner_mode" in row or "host_mode" in row or row.get("nested")):
        env = "nested"
    else:
        env = "virtual"
    software, fault = diagnostic_signals(row)
    return (env, workload, hz, name, lab, software), fault


def analyze(row, line, key, fault):
    env, test, hz, name, lab, software = key
    status = label(row.get("status"), STATUS)
    issues = []
    result = dict(line=line, status=status, issues=issues, verified=False, metrics=None,
                  round=integer(row.get("round")), observed_hz=None)
    if "round" in row and result["round"] is None:
        issues.append("轮号非法")
    if status != "ok":
        issues.append("状态非成功")
    if row.get("failed_at") in ("startup", "ui_startup", "ui_steady", "post_check", "present",
                                "inner_startup", "host_startup", "server_startup"):
        issues.append("失败阶段 " + row["failed_at"])
    if env != "virtual":
        issues.append("仅嵌套功能" if env == "nested" else "非本工具虚拟记录或环境未知")
    if name == "unknown" or test == "unknown" or hz not in (60, 120) or lab == "unknown":
        issues.append("候选、负载、频率或版本未知")
    if row.get("physical", MISSING) is not None:
        issues.append("缺少虚拟范围确认")
    if any(row.get(k) is not True for k in ("workload_completed", "gpu", "stopped")):
        issues.append("负载、渲染节点或退出未确认")
    if (row.get("unexpected") != [] or row.get("errors") != []
            or row.get("failed_at") or row.get("probe_error") or row.get("probe_failure")):
        issues.append("隔离或错误状态异常或缺失")
    for field in ("exit_code", "returncode", "rc"):
        if field in row and integer(row[field]) != 0:
            issues.append("退出码非零或不明")
            break
    exits = row.get("exits")
    if (not isinstance(exits, dict) or not exits
            or any(type(code) is not int or code not in (0, -15) for code in exits.values())):
        issues.append("回收码未知或异常")
    if software:
        issues.append("软件渲染线索")
    if fault:
        issues.append("日志错误或截断")
    active = row.get("host_mode" if env == "nested" else "server_mode")
    for f in (60, 120):
        if mode(active, f):
            result["observed_hz"] = f
    if hz is None or result["observed_hz"] != hz:
        issues.append("实际模式未知或不符")
    if test in ("ui", "nested"):
        if test == "nested" and row.get("host_gpu") is not True:
            issues.append("宿主渲染节点未确认")
        result["ready_ui_ms"] = number(row.get("ready_ui_ms"))
        result["diagnostic_ui_ms"] = number(row.get("diagnostic_ui_ms"))
        result["callbacks"] = integer(row.get("full_size_callbacks"))
        result["dma_callbacks"] = integer(row.get("dma_callbacks"))
        if not 2 <= (result["dma_callbacks"] or 0) <= (result["callbacks"] or 0):
            issues.append("DMA-BUF 提交回调未关联或不足")
        if (not all(row.get(k) is True for k in ("native", "dma", "app_gpu"))
                or (result["callbacks"] or 0) < 2):
            issues.append("客户端全尺寸回调未确认")
        return result
    if test != "present" or env != "virtual":
        return result
    header = result["declared"] = declared(row)
    renderer = label(row.get("renderer"), ("gl", "gles2", "vulkan"))
    if "renderer" in row and renderer == "unknown":
        issues.append("渲染器标记异常")
    if name not in ("wayfire", "weston", "labwc") or lab != "stock":
        issues.append("非当前采集器独立计时配置")
    if hz not in (60, 120):
        return result
    if (row.get("hz") != hz or row.get("requested_hz") != hz or row.get("warmup") != hz // 2
            or row.get("rot") is not False or integer(row.get("wl_transform")) != 0
            or row.get("buffer") != [1920, 1080] or not mode(row.get("final_mode"), hz)):
        issues.append("预热、帧率、方向、缓冲或最终模式异常")
    bits = row.get("rgb_bits")
    if (not isinstance(bits, list) or len(bits) != 3
            or any(integer(b) is None or not 8 <= b <= 32 for b in bits)
            or integer(row.get("alpha_bits")) is None or row["alpha_bits"] > 32
            or integer(row.get("clock_id")) is None or integer(row.get("swap_interval_min")) is None):
        issues.append("色深、时钟或交换条件未知")
    stages = row.get("stages")
    server = stages.get("server") if isinstance(stages, dict) else None
    if (not isinstance(server, dict)
            or not {"server_startup", "present", "post_check", "server_stop"}.issubset(server)
            or set(stages) != {"server"} or not row.get("probe_log")
            or not isinstance(exits, dict) or set(exits) != {"server"}):
        issues.append("缺少独立进程证据")
    if any(row.get(k) for k in ("negative_delay", "nonpositive")):
        issues.append("时间异常")
    try:
        data = frames(row, hz)
    except (KeyError, ValueError, TypeError, IndexError, OverflowError):
        issues.append("逐帧记录缺失或矛盾")
        return result
    result["metrics"] = data
    cadence = row["cadence"]
    if (integer(cadence.get("count")) != data["intervals"]
            or integer(cadence.get("long")) != data["long"]
            or integer(cadence.get("nonpositive")) != 0):
        issues.append("间隔摘要与逐帧数据矛盾或缺失")
    for k, field in zip(QUANTILES, ("submit_to_present", "interval")):
        if field in row and (not header[k] or not data[k] or
                             any(abs(a - b) > 0.000501 for a, b in zip(header[k], data[k]))):
            issues.append("分位数与逐帧数据矛盾")
            break
    if any(header[k] is None or header[k] != data[k] for k in (*COUNTS, "long")):
        issues.append("计数缺失或不守恒")
    if data["submitted"] != hz * 3 or data["presented"] < 2 or data["timed_out"]:
        issues.append("样本不足或有超时")
    for field in ("zero_copy", "hw_clock", "hw_completion", "vsync"):
        n = integer(row.get(field))
        if n is None or n > data["presented"]:
            issues.append("反馈标记缺失或超出呈现数")
            break
    refresh = data["refresh_ns"]
    # Reuse the collector's one-nanosecond tolerance, before rounding to milliseconds.
    approx = any(abs(t * hz - 1_000_000_000) > hz for t in refresh)
    expected = "approximate" if approx else "matched"
    unspecified = refresh == [0] and row.get("feedback_clock") == "unspecified"
    if (not refresh or row.get("reported_ns") != refresh or (not unspecified and (
            any(abs(t * hz - 1_000_000_000) > 10_000_000 for t in refresh)
            or row.get("feedback_clock") != expected))):
        issues.append("反馈周期未知或与目标不符")
    if not issues:
        result["verified"] = not unspecified
        if unspecified:
            issues.append("协议未指定周期，仅作观察")
        result["conditions"] = dict(renderer=renderer, rgb_bits=bits, alpha_bits=row["alpha_bits"],
                                    clock_id=row["clock_id"], swap_interval_min=row["swap_interval_min"],
                                    warmup=row["warmup"], buffer=row["buffer"], refresh_ns=refresh)
    return result


def pool(runs):
    first = runs[0]
    totals = {k: sum(r["metrics"][k] for r in runs) for k in (*COUNTS, "intervals", "long")}
    for key in QUANTILES:
        totals[key] = [median(col) for col in zip(*(r["metrics"][key] for r in runs))]
    totals["jitter_p95_ms"] = median(r["metrics"]["jitter_p95_ms"] for r in runs)
    totals["discard_pct"] = round(100 * totals["discarded"] / totals["submitted"], 4)
    totals["long_pct"] = round(100 * totals["long"] / totals["intervals"], 4)
    return dict(conditions=first["conditions"], verified=first["verified"],
                lines=[r["line"] for r in runs],
                runs=len(runs), metrics=totals, limited=len(runs) < 3,
                short_runs=sum(r["metrics"]["intervals"] < 100 for r in runs))


def summarize(streams):
    """Each iterable of UTF-8 lines is an independent batch. Never join files implicitly."""
    groups, invalid = [], []
    for source, stream in enumerate(streams, 1):
        buckets = {}
        seen = set()
        rounds = {}
        for line, text in enumerate(stream, 1):
            if not text.strip():
                continue
            try:
                if isinstance(text, bytes):
                    text = text.decode("utf-8-sig")
                row = json.loads(text.lstrip("\ufeff"), object_pairs_hook=unique)
                check(isinstance(row, dict) and ("name" in row or "test" in row))
                fingerprint = digest(row)  # also rejects Infinity and NaN
                key, fault = classify(row)
                run = analyze(row, line, key, fault)
            except (UnicodeError, ValueError, KeyError, TypeError, OverflowError, RecursionError):
                invalid.append(dict(source=source, line=line))
                continue
            env, test, hz, name, lab, software = key
            group = buckets.setdefault(key, dict(
                source=source, environment=env, test=test, requested_hz=hz, name=name, lab=lab,
                software_hint=software, runs=[], duplicate_lines=[], series=[],
                observations=[], input_statuses=dict.fromkeys(STATUS, 0)))
            group["input_statuses"][run["status"]] += 1
            if fingerprint in seen:
                group["duplicate_lines"].append(line)
                continue
            seen.add(fingerprint)
            if "conditions" in run:
                # Keep differing statuses visible even if the same frame trace reappears.
                sequence = (key, digest(row["cadence"]["rows"]))
                if sequence in seen:
                    run["issues"].append("重复帧序列，排除计时")
                    run.pop("conditions")
                    run["verified"] = False
                seen.add(sequence)
            # Excluded traces cannot invalidate an eligible run. Use the exact pool key,
            # including the reported clock, to keep observations and timed runs separate.
            if "conditions" in run and run["round"] is not None:
                variant = digest(run["conditions"])
                prior = rounds.setdefault((key, variant, run["round"]), run)
                if prior is not run:
                    for item in (prior, run):
                        if "轮号冲突" not in item["issues"]:
                            item["issues"].append("轮号冲突")
                        item["verified"] = False
                        item.pop("conditions", None)
            group["runs"].append(run)

        peers = {}
        for group in buckets.values():
            counts = Counter(r["status"] for r in group["runs"])
            group["statuses"] = {k: counts[k] for k in STATUS}
            series = {}
            for run in group["runs"]:
                if "conditions" in run:
                    series.setdefault(digest(run["conditions"]), []).append(run)
            for conditions, runs in series.items():
                pooled = pool(runs)
                if pooled["verified"]:
                    group["series"].append(pooled)
                    peers.setdefault((group["requested_hz"], conditions), []).append(pooled)
                else:
                    group["observations"].append(pooled)
            group["attempts"] = len(group["runs"])
            group["verified_runs"] = sum(s["runs"] for s in group["series"])
            groups.append(group)
        for index, matches in enumerate(peers.values(), 1):
            for item in matches:
                item["condition_id"] = index
                item["candidates"] = len(matches)
                item["balanced"] = len({s["runs"] for s in matches}) == 1 if len(matches) > 1 else None
    statuses = {k: sum(g["statuses"][k] for g in groups) for k in STATUS}
    return dict(groups=groups, invalid=invalid, statuses=statuses, attempts=sum(statuses.values()),
                duplicates=sum(len(g["duplicate_lines"]) for g in groups))


def show(value):
    if value is None or value == "unknown":
        return "未知"
    if isinstance(value, list):
        return "/".join(show(x) for x in value)
    if isinstance(value, float):
        return f"{value:.8f}".rstrip("0").rstrip(".")
    return str(value)


def render(report):
    lines = [
        "# 虚拟合成器测量汇总", "",
        "按输入批次、环境、负载、请求频率与候选分组。各后端虚拟时钟不同，"
        "不评定冠军、实体直出、实屏延迟或游戏帧率。",
        "",
        f"共 {report['attempts']} 条去重记录，重复 {report['duplicates']} 条，"
        f"格式异常 {len(report['invalid'])} 条。成功数沿用采集器状态，另列可核验计时轮数。",
        f"成功 {report['statuses']['ok']}，失败 {report['statuses']['failed']}，"
        f"复核 {report['statuses']['review']}，未知 {report['statuses']['unknown']}。",
    ]
    if report["invalid"]:
        lines.append("异常行（批次/行） " + "、".join(
            f"{r['source']}/{r['line']}" for r in report["invalid"]))
    overview = sorted(
        ((g, series) for g in report["groups"] for series in g["series"]),
        key=lambda item: (item[0]["source"], item[1]["condition_id"], item[0]["name"]))
    if overview:
        lines += ["", "## 同条件虚拟计时", "",
                  "同批次、同条件号的行共享计时设置。延迟和抖动为毫秒，均取每轮对应分位数的中位数。"
                  "同一设置不能证明不同虚拟后端的时钟可比。", "",
                  "|批次/条件|候选|Hz|轮数|呈现/提交|延迟 P50/P95/P99|抖动 P95|丢弃率|长间隔率|样本限制|",
                  "|---|---|---|---|---|---|---|---|---|---|"]
        for g, series in overview:
            metrics = series["metrics"]
            cautions = []
            if series["limited"]:
                cautions.append("不足三轮")
            if series["short_runs"]:
                cautions.append("存在不足 100 个间隔的轮次")
            if series["candidates"] < 2:
                cautions.append("无同条件对照")
            elif not series["balanced"]:
                cautions.append("轮数不等")
            lines.append(f"|{g['source']}/{series['condition_id']}|{g['name']}|{g['requested_hz']}|"
                         f"{series['runs']}|{metrics['presented']}/{metrics['submitted']}|"
                         f"{show(metrics['latency_ms'])}|{show(metrics['jitter_p95_ms'])}|"
                         f"{metrics['discard_pct']}%|{metrics['long_pct']}%|{'，'.join(cautions) or '见下表'}|")
    for g in report["groups"]:
        env = {"nested": "嵌套", "virtual": "独立虚拟", "outside": "非虚拟或未知"}[g["environment"]]
        if g["software_hint"]:
            env += " · 软件渲染线索"
        total = g["statuses"]
        lines += ["", f"## 批次 {g['source']} · {env} · {show(g['test'])} · "
                  f"请求 {show(g['requested_hz'])} Hz · {show(g['name'])} · {show(g['lab'])}", "",
                  f"去重 {g['attempts']} 轮，成功 {total['ok']}，失败 {total['failed']}，"
                  f"复核 {total['review']}，未知 {total['unknown']}，可核验计时 {g['verified_runs']} 轮。"]
        if g["duplicate_lines"]:
            lines.append("重复记录已排除，行号 " + show(g["duplicate_lines"]))
        if g["test"] in ("ui", "nested"):
            lines += ["", "|行|状态|宿主或输出 Hz|界面就绪 ms|全尺寸回调|备注|",
                      "|---|---|---|---|---|---|"]
            for run in g["runs"]:
                notes = "，".join(run["issues"]) or "仅功能"
                lines.append(f"|{run['line']}|{show(run['status'])}|{show(run['observed_hz'])}|"
                             f"{show(run['ready_ui_ms'])}|{show(run['callbacks'])}|{notes}|")
            continue
        lines += ["", "提交至呈现延迟和帧间隔按 P50/P95/P99，抖动按间隔相对本轮中位数的绝对偏差 P95。"
                  "均为毫秒。汇总行取每轮分位数的中位数。", "",
                  "|行或组|状态|实际 Hz|提交/呈现/间隔|丢弃/超时/漏时隙/长间隔|延迟|间隔|抖动|备注|",
                  "|---|---|---|---|---|---|---|---|---|"]

        def timing_row(title, state, hz, metrics, notes):
            stats = metrics or {}
            samples = [stats.get(k) for k in ("submitted", "presented", "intervals")]
            drops = [stats.get(k) for k in ("discarded", "timed_out", "missed_slots", "long")]
            lines.append(f"|{title}|{state}|{show(hz)}|{show(samples)}|{show(drops)}|"
                         f"{show(stats.get('latency_ms'))}|{show(stats.get('interval_ms'))}|"
                         f"{show(stats.get('jitter_p95_ms'))}|{notes}|")

        for run in g["runs"]:
            notes = run["issues"].copy()
            if not run["metrics"] and run.get("declared"):
                notes.append("仅原报值")
            timing_row(run["line"], show(run["status"]), run["observed_hz"],
                       run["metrics"] or run.get("declared"), "，".join(notes) or "逐帧已核对")
        for series in g["series"] + g["observations"]:
            c = series["conditions"]
            notes = (f"RGBA {show(c['rgb_bits'])}/{c['alpha_bits']}，时钟 {c['clock_id']}，"
                     f"最小交换间隔 {c['swap_interval_min']}，周期 {show(c['refresh_ns'])} ns，"
                     f"渲染器 {show(c['renderer'])}，丢弃率 {series['metrics']['discard_pct']}%，"
                     f"长间隔率 {series['metrics']['long_pct']}%")
            if not series["verified"]:
                notes += "，反馈周期未指定，仅观察"
            elif series["candidates"] < 2:
                notes += "，无同条件对照"
            elif not series["balanced"]:
                notes += "，各候选重复轮数不等"
            if series["limited"]:
                notes += "，不足三轮"
            if series["short_runs"]:
                notes += "，存在不足 100 个间隔的轮次"
            title = "条件 " + str(series["condition_id"]) if series["verified"] else "观察"
            timing_row(title + "，行 " + show(series["lines"]), f"合计 {series['runs']} 轮",
                       g["requested_hz"], series["metrics"], notes)
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("files", nargs="+", type=Path, help="one independent JSONL batch per file")
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()

    def batches():
        for path in args.files:
            with path.open("rb") as stream:
                yield stream

    try:
        report = summarize(batches())
    except OSError:
        parser.error("无法读取输入文件")
    print(json.dumps(report, ensure_ascii=False, allow_nan=False, indent=2)
          if args.json else render(report))
    return 1 if report["invalid"] or not report["attempts"] else 0


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    sys.exit(main())
