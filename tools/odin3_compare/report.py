"""Chinese Markdown. Only values from the sanitized summary reach the report."""

from .inputs import STAGES

WORKLOADS = {"demo": "Aurora 演示", "egl": "定步 EGL", "guide": "EGL 与 Guide 菜单",
             "control": "EGL 无菜单对照"}
VARIANTS = {"stock": "", "on": " · 试验开", "off": " · 试验关"}


def fmt(value):
    if value is None:
        return "—"
    return str(value) if isinstance(value, int) else f"{value:.3f}".rstrip("0").rstrip(".")


def name(row):
    backend = {"sway": "Sway GLES2", "sway-vk": "Sway Vulkan", "kwin": "KWin"}
    label = backend.get(row["compositor"], row["compositor"])
    if row["renderer"] and not row["compositor"].startswith("sway"):
        label += " " + row["renderer"]
    if row["compositor_version"]:
        label += " `" + row["compositor_version"] + "`"
    return label + VARIANTS[row["variant"]]


def conditions(c):
    if c["workload"] == "demo":
        return "原生窗口、DMA-BUF、GPU 与退出合计通过轮数。启动计时截至两次全尺寸回调。"
    fields = [f"目标 {fmt(c['fps'])} 帧/秒", f"预热 {fmt(c['warmup'])} 帧",
              f"每轮提交 {c['submitted']}", f"输出变换 {fmt(c['output_transform'])}",
              f"缓冲变换 {fmt(c['wl_transform'])}"]
    fields.append(f"标称输出周期 {fmt(1000 / c['output_hz'])} ms")
    if c["scope"] == "panel":
        mode = c.get("panel_timing")
        fields.append(f"KMS 活动模式 {mode['refresh_mhz'] / 1000:.3f} Hz，"
                      f"{mode['clock_khz']} kHz，时序总计 {mode['htotal']}×{mode['vtotal']}"
                      if mode else "KMS 活动模式未记录")
    if c["fps"]:
        fields.append(f"长间隔阈值 > {fmt(1500 / c['fps'])} ms")
    if c["buffer"]:
        fields.append("×".join(map(str, c["buffer"])))
    if "rgb_bits" in c:
        fields.append("RGBA " + "/".join(map(fmt, [*c["rgb_bits"], c["alpha_bits"]])))
    if "trace" in c:
        fields.append(f"持续门槛 {c['streak_frames']} 帧")
        fields.append({"on": "逐帧追踪", "partial": "追踪不全", "off": "无逐帧追踪"}[c["trace"]])
    for key, label in (("clock_id", "反馈时钟"), ("swap_interval_min", "最小交换间隔")):
        if c.get(key) is not None:
            fields.append(f"{label} {c[key]}")
    if c.get("instant") is not None:
        fields.append("即时开关" if c["instant"] else "保留动画")
    return " · ".join(fields)


def table(lines, labels, records):
    lines.extend(["", "| " + " | ".join(labels) + " |", "|" + " --- |" * len(labels)])
    lines.extend("| " + " | ".join(map(str, row)) + " |" for row in records)
    lines.append("")


def phase_values(r, key, index=None):
    values = [r["phases"][s][key] for s in STAGES if s in r["phases"]]
    return " / ".join(fmt(v if index is None or v is None else v[index]) for v in values)


def transitions(lines, rows):
    def split(d, t, derived):
        return f"{fmt(d)}/{fmt(t)}" + ("（推算）" if derived and d is not None else "")

    records = []
    for r in rows:
        p = r["pacing"]
        losses = " · ".join(split(s["discarded"], s["timed_out"], s["losses_derived_runs"])
                            for s in (r["phases"][key] for key in STAGES))
        outside = split(p["discarded_outside_stable"], p["timed_out_outside_stable"],
                        p["outside_losses_derived_runs"])
        tails = " / ".join(fmt(v) for v in p["interval_ms"][1:])
        records.append([name(r), losses, p["losses_outside_stable"], outside,
                        f"{tails}（{p['interval_ms_runs']}/{r['runs']}）",
                        fmt(p["long"]), fmt(p["long_outside_stable"]),
                        fmt(p["max_interval_ms"]), phase_values(r, "max_interval_ms")])
    table(lines, ["后端", "三段丢弃/超时", "段外未呈现", "段外丢弃/超时",
                  "整轮 P95/P99 ms（有效轮）", "整轮长间隔", "段外及跨界长间隔", "整轮最大间隔 ms", "三段最大间隔 ms"], records)


def close_time(row, key):
    value, valid = row[key], row[key + "_runs"]
    return fmt(value) + (f"（{valid}/{row['runs']}）" if 0 < valid < row["runs"] else "")


def metrics(lines, rows, c):
    if c["workload"] == "demo":
        table(lines, ["后端", "通过/轮", "公布协议", "启动 ms（有效轮）", "PSS MiB（有效轮）"],
              [(name(r), f"{r['native_runs']}/{r['runs']}", "、".join(r["flags"]),
                f"{fmt(r['ready_ui_ms'])}（{r['ready_ui_ms_runs']}）", pss(r)) for r in rows])
        return
    timed = c["workload"] != "egl"
    if timed:
        panel = c["scope"] == "panel"
        labels = ["后端", "轮", "零拷贝/呈现（三段）"]
        if panel:
            labels += ["主平面一致轮（三段）", "同平面恢复轮", "普通横屏方向已核轮", "翻页匹配帧"]
        if c["workload"] == "guide":
            labels += ["按呈现首帧/其中在途 ms", "按新提交首帧/持续 ms", "按节拍持续 ms",
                       "菜单中断/全零拷贝/未知轮"]
        records = []
        for r in rows:
            phases = [r["phases"][s] for s in STAGES]
            zero = " · ".join(f"{p['zero']}/{p['presented']}" for p in phases)
            values = [name(r), r["runs"], zero]
            if panel:
                values += [phase_values(r, "consistent_runs"), r["recovered_runs"],
                           fmt(r["landscape_consistent_runs"]),
                           sum(p["aligned_frames"] for p in phases) if c["trace"] != "off" else "—"]
            if c["workload"] == "guide":
                interrupted = r["zero_copy_interruption_runs"]
                kept = r["menu_all_zero_copy_runs"]
                values += [close_time(r, "first_zero_by_present_after_close_ms") + " / "
                           + close_time(r, "first_inflight_zero_after_close_ms"),
                           close_time(r, "first_zero_after_close_ms") + " / "
                           + close_time(r, "sustained_zero_after_close_ms"),
                           close_time(r, "paced_zero_after_close_ms"),
                           f"{interrupted}/{kept}/{r['runs'] - interrupted - kept}"]
            records.append(values)
        table(lines, labels, records)
        transitions(lines, rows)
    table(lines, ["后端", "阶段呈现数", "间隔有效轮", "间隔 P95 ms", "间隔 P99 ms",
                  "单轮最高 P99 ms", "长间隔数"],
          [(name(r), phase_values(r, "presented"), phase_values(r, "interval_ms_runs"),
            phase_values(r, "interval_ms", 1), phase_values(r, "interval_ms", 2),
            phase_values(r, "p99_range_ms", 1), phase_values(r, "long")) for r in rows])
    labels = ["后端", "轮", "呈现/提交", "丢弃/超时/漏时隙", "提交到呈现 P95 ms", "等待有效轮"]
    if c["workload"] == "guide":
        labels += ["开菜单 ms"]
    labels += ["CPU %", "PSS MiB（有效轮）"]
    records = []
    for r in rows:
        values = [name(r), r["runs"], f"{r['presented']}/{r['submitted']}",
                  f"{r['discarded']}/{r['timed_out']}/{r['missed_slots']}",
                  phase_values(r, "latency_ms", 1), phase_values(r, "latency_ms_runs")]
        if c["workload"] == "guide":
            values.append(fmt(r["opening_ms"]))
        records.append(values + [fmt(r["cpu"]), pss(r)])
    table(lines, labels, records)


def pss(row):
    return f"{fmt(row['pss_mib'])}（{row['pss_runs']}/{row['runs']}）"


def coverage(lines, groups):
    # Coverage only. Never average timings across different configurations.
    for batch in sorted({g["source"] for g in groups}):
        rows = [r for g in groups if g["source"] == batch for r in g["rows"]]
        n = sum(r["submitted"] for r in rows)
        shown = sum(r["presented"] for r in rows)
        phases = [p for r in rows for p in r["phases"].values()]
        outside = n - shown - sum(p["submitted"] - p["presented"] for p in phases)
        lines.extend([
            f"批次 {batch} 共 {sum(r['runs'] for r in rows)} 轮，呈现 {shown}/{n}。"
            f"丢弃 {sum(r['discarded'] for r in rows)}，超时 {sum(r['timed_out'] for r in rows)}，"
            f"其中 {outside} 次发生在稳定窗口之外。"
            f"全屏和恢复均与同一主平面一致的有 {sum(r['recovered_runs'] for r in rows)} 轮。",
            ""])


def render(result):
    lines = ["# Odin 3 合成器同机对照", "",
             "先核验功能完整性。窗口探针未验收手柄、菜单焦点、插件、HDR 或真实游戏，虚拟结果不能替代 KWin 内屏基线。",
             "再核验普通横屏缓冲在实体内屏的直出与菜单恢复。仅在同条件下比较帧间隔、丢弃和延迟，提交等待不能替代输入至亮屏。",
             "功能通过且帧时间与延迟接近时，再在相同亮度和热状态下比较平均功耗，并用整机能耗除以同期呈现帧数，计算每帧能耗。当前缺少这些实测数据，暂不排名。",
             "三段依次为全屏、菜单稳定、关闭恢复。呈现总数含过渡期。阶段呈现数包括缺少分位数的轮次。"
             "间隔取同轮同阶段相邻两次呈现的时间差，100 次呈现最多提供 99 个间隔。",
             "P95、P99 取各有效轮分位数的中位数。单轮最高 P99 也可能漏掉少量长帧，不能当作最长间隔。"
             "长间隔数累计各轮超过 1.5 个应用周期的次数。",
             "标称输出周期按目标刷新率换算，协议刷新周期由后端反馈。提交到呈现从交换缓冲前算至呈现。"
             "破折号表示缺失或不适用。", ""]
    if any(g["conditions"]["workload"] in ("guide", "control") for g in result["groups"]):
        lines += ["丢弃/超时标注推算时，至少一轮由计数守恒得到。段外按提交划分。整轮间隔还包含跨界间隔，"
                  "不能直接归因于菜单。整轮长间隔取各轮总和，最大间隔取各轮最大值，缺轮不合计。",
                  "零拷贝时间从检测到菜单关闭算起，取各项有效轮中位数，括号标注部分覆盖。在途帧在关闭前开始交换、关闭后呈现。"
                  "新提交只取关闭后开始交换的帧。持续值为连续序列起点，按节拍还要求时隙连续且无长间隔。"
                  "菜单未证实中断时，不能把这些时间当作恢复耗时。", ""]
    for f in result["failures"]:
        lines.append(f"- 批次 {f['source']} 的 {f['compositor']} 失败，退出码 {f['exit_code']}，未计分。")
    lines.extend("- " + w + "。" for w in result["warnings"])
    lines.append("")
    for scope in ("panel", "virtual"):
        groups = [g for g in result["groups"] if g["conditions"]["scope"] == scope]
        if not groups:
            continue
        if scope == "panel":
            lines += ["## 实体内屏", "",
                      "内屏呈现反馈仍不能测出输入到亮屏的延迟。"
                      "主平面一致仅表示采集器判据与现有摘要吻合，仍需核验实际缓冲归属、四角与触摸。"
                      "三阶段 PSS 取完整三点的最大值。", ""]
            coverage(lines, groups)
        else:
            lines += ["## 隔离虚拟屏", "",
                      "虚拟后端的反馈时钟和调度方式可能不同。间隔更整齐或提交等待更短，均不能证明实体内屏输入延迟更低。"
                      "虚拟零拷贝和硬件标志不能证明实体直出。"
                      "演示 PSS 取界面稳定后，定步 EGL 取退出后，菜单试验取完整三点最大值。", ""]
        for i, g in enumerate(groups, 1):
            c = g["conditions"]
            workload = WORKLOADS[c["workload"]]
            if c.get("series") == "lab_smoke":
                workload += " · 私有库冒烟"
            lines.extend([f"### 第 {i} 组 · 批次 {g['source']} · {workload} · {fmt(c['output_hz'])} Hz",
                          "", conditions(c), ""])
            if c["versions"]:
                lines.append("版本 " + " · ".join(f"`{k}={v}`" for k, v in c["versions"].items()) + "。")
            if g["unknown"]:
                lines.append("未记录" + "、".join(g["unknown"]) + "。")
            if g["warnings"]:
                lines.append("。".join(g["warnings"]) + "。")
            metrics(lines, g["rows"], c)
            notes = {}
            for row in g["rows"]:
                for note in row["warnings"]:
                    notes.setdefault(note, []).append(name(row))
            for note, candidates in notes.items():
                who = "本组" if len(candidates) == len(g["rows"]) else "、".join(candidates)
                lines.append(f"- {who}　{note}。")
            lines.append("")
    return "\n".join(lines).replace("\n\n\n", "\n\n").strip()
