"""Read only known measurement formats. Never copy logs or process identifiers."""

import re
import runpy
from functools import lru_cache
from math import isfinite
from pathlib import Path

STAGES = ("full", "menu", "resumed")
NAMES = {
    "kwin", "sway", "sway-vk", "weston", "weston-vk",
    "cage", "cage-vk", "wayfire", "jay-virtual",
}


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def count(n, positive=False):
    require(type(n) is int and n >= int(positive), "计数须为有效整数")
    return n


def metric(n):
    if n is not None:
        require(type(n) in (float, int) and isfinite(n) and n >= 0, "指标无效")
    return n


def flag(v):
    require(type(v) is bool, "缺少开关条件或类型错误")
    return v


def candidate(name, variant):
    require(name in NAMES, "无法识别合成器")
    variant = {"enabled": "on", "disabled": "off"}.get(variant, variant)
    require(variant in ("stock", "on", "off"), "未知旋转试验配置")
    require(variant == "stock" or name.startswith("sway"), "试验库仅适用于 Sway")
    return {"compositor": name, "variant": variant, "warnings": [], "separate": False}


def resources(raw):
    points = [raw.get("resources", {}).get(k, {}) for k in STAGES]
    pss = [p.get("pss_kb") for p in points]
    first, _, last = points
    tick = raw.get("tick_hz")
    if not tick or any(p.get(k) is None for p in (first, last)
                       for k in ("ticks", "time_ns")):
        return pss, None
    elapsed = count(last["time_ns"]) - count(first["time_ns"])
    delta = count(last["ticks"]) - count(first["ticks"])
    if elapsed <= 0 or delta < 0:
        return pss, None
    return pss, delta * 1e11 / (count(tick, True) * elapsed)


@lru_cache(maxsize=1)
def evidence_reader():
    # The collector exposes a pure classifier. run_path doesn't enter its CLI.
    path = Path(__file__).resolve().parents[1] / "odin3-scanout-test.py"
    return runpy.run_path(str(path))["evidence"]


def scanout(raw):
    """Adapt a timed scanout-test result to the panel summary's shape."""
    scope = raw["scope"]
    scan = raw["scanout"]
    require(scope in ("panel", "virtual") and scan["scope"] == scope,
            "显示环境与直出记录不一致")
    physical = scan["physical"]
    require(isinstance(physical, dict) if scope == "panel" else physical is None,
            "虚拟屏不能含实体直出记录，内屏必须提供物理证据字段")
    report = raw["report"]
    require(report["size"] == [1920, 1080], "只支持全屏 1920×1080 探针")
    control = raw.get("control_no_menu", False)
    require(report.get("control_no_menu", control) is control, "菜单对照开关矛盾")
    if physical is not None:
        # Recheck routing, sample windows, scene and FB changes. Per-frame
        # trace keys have been removed by the collector, so verify those separately.
        checked = evidence_reader()(raw)["physical"]
    pss, cpu = resources(raw)
    row = dict(report, compositor=raw["name"], variant=raw["lab"],
               pre_rotated=raw["pre_rotate"], output_hz=raw["output_hz"],
               fps=report["hz"], totals=report["measured"], phases={},
               control_no_menu=raw.get("control_no_menu", False),
               pss_kib=pss, cpu_one_core_pct=cpu,
               atomic_failures=raw.get("log_counts", {}).get("atomic commit failed"),
               software=raw.get("log_counts", {}).get("llvmpipe", 0))
    require("panel_timing" not in report, "活动模式应来自内屏记录")
    if "panel_timing" in raw:
        row["panel_timing"] = raw["panel_timing"]
    if scope == "virtual" and "output" in raw:
        mode = raw["output"]
        require([mode["width"], mode["height"]] == [1080, 1920]
                and mode["rotation"] == 270 and mode["hz"] == row["output_hz"],
                "实测虚拟输出与目标模式矛盾")
        row["output_transform"] = 3
    for stage in STAGES:
        phase = dict(report["phases"][stage])
        if physical is not None:
            state = physical[stage]
            obs = raw["observations"][stage]
            phase["panel_crtcs"] = {p.get("panel_crtc") for o in obs for p in o["planes"]
                                     if p["type"] == "primary" and p["stable"]}
            phase.update(verdict=state["verdict"], observations=len(obs),
                         framebuffers=state.get("framebuffers"),
                         planes=[list(p) for p in {
                             (p["plane"], p["fourcc"], p["rotation_mask"],
                              p.get("modifier"), *p["buffer"], *p["destination"])
                             for o in obs for p in o["planes"]
                             if p["type"] == "primary" and p["stable"] and p.get("buffer")
                         }])
            if state.get("flip_trace") is not None:
                phase["flips"] = state["flip_trace"]
            check = checked[stage]
            if state["verdict"] == "primary-consistent" and (
                    state["samples"] != check["samples"]
                    or state.get("framebuffers") != check["framebuffers"]
                    or False in (state.get("scene_direct") or [])
                    or check["verdict"] != "primary-consistent"):
                phase["verdict"] = "conflicting"
        row["phases"][stage] = phase
    return row


def declaration(key, *sources):
    values = [s[key] for s in sources if key in s and s[key] is not None]
    if key == "warmup":
        values = [v["submitted"] if isinstance(v, dict) else v for v in values]
    for value in values:
        if key == "instant":
            flag(value)
        else:
            count(value, positive=key == "fps")
        require(value == values[0], "采样条件相互矛盾 " + key)
    return values[0] if values else None


def controls(run, scope, workload, *sources):
    """Keep protocol/build identifiers separate without exporting arbitrary metadata."""
    for s in sources:
        require(s.get("scope", scope) == scope and s.get("workload", workload) == workload,
                "显示环境或负载与测量格式不符")
    tags = {}
    for key in ("version", "client_version", "probe_version", "compositor_version", "build_id"):
        values = [s[key] for s in sources if s.get(key) is not None]
        if values:
            require(all(v == values[0] for v in values) and isinstance(values[0], str)
                    and re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9.+_~-]{0,79}", values[0]),
                    "版本标识冲突或格式不符")
            tags[key] = values[0]
    run["compositor_version"] = tags.pop("compositor_version", None)
    return tags


def timed(row, scope, *sources):
    run = candidate(row["compositor"], row["variant"])
    require(row.get("scope", scope) == scope, "测量记录的显示环境矛盾")
    if scope == "panel":
        require(run["compositor"] in ("kwin", "sway", "sway-vk"), "不支持此内屏后端")
    # Sway records the requested renderer in the candidate name. KWin does
    # not. Its actual renderer can be supplied from an independent observation.
    renderers = {s["renderer"] for s in (row,) + sources if s.get("renderer") is not None}
    if run["compositor"].startswith("sway"):
        renderers.add("vulkan" if run["compositor"] == "sway-vk" else "gles2")
    require(len(renderers) <= 1 and renderers <= {"gles2", "vulkan", "gl", "software"},
            "渲染器与后端不符或类型未知")
    run["renderer"] = next(iter(renderers), None)
    if any(s.get("status", "ok") != "ok" for s in (row,) + sources):
        run["separate"] = True
        run["warnings"].append("探针未成功，排除直出与性能对照")
        run["failed"] = True
    if run["renderer"] == "software":
        run["separate"] = True
        run["warnings"].append("软件渲染，排除性能对照")
    if run["compositor"] == "kwin" and not run["renderer"]:
        run["warnings"].append("KWin 实际渲染器未记录，按轮列出")
        run["separate"] = True
    control = flag(row.get("control_no_menu", False))
    require(not control or scope == "virtual", "内屏没有无菜单对照模式")
    options = (row,) + sources
    workload = "control" if control else "guide"
    tags = controls(run, scope, workload, *options)
    declaration("output_hz", *options)
    declaration("wl_transform", *options)
    for s in options:
        require(s.get("pre_rotated", row["pre_rotated"]) is row["pre_rotated"]
                and s.get("buffer", row["buffer"]) == row["buffer"]
                and s.get("rgb_bits", row["rgb_bits"]) == row["rgb_bits"]
                and s.get("alpha_bits", row.get("alpha_bits")) == row.get("alpha_bits"),
                "缓冲尺寸、位深或预旋转声明矛盾")
    fps = declaration("fps", *options, {"fps": row.get("hz")})
    warmup = declaration("warmup", *options)
    instant = None if control else declaration("instant", *options)
    transform = declaration("output_transform", *options)
    require(transform in (None, 1, 3), "输出须为旋转的竖屏时序")
    wl = count(row["wl_transform"])
    require(wl in (0, 1, 3) and flag(row["pre_rotated"]) == bool(wl),
            "客户端预旋转标记矛盾")
    require(row["buffer"] == ([1080, 1920] if wl else [1920, 1080]), "缓冲尺寸与方向不符")
    bits = row["rgb_bits"]
    require(len(bits) == 3 and all(count(b, True) <= 32 for b in bits), "RGB 位深错误")
    alpha = row.get("alpha_bits")
    if alpha is not None:
        count(alpha)
    phases = {s: dict(row["phases"][s]) for s in STAGES}
    traced = sum("flips" in phases[s] for s in STAGES)
    require(scope == "panel" or not traced, "虚拟输出不能包含 DRM 翻页")
    require(not traced or run["variant"] != "stock", "逐帧翻页追踪仅适用于试验 Sway")
    trace = "on" if traced == 3 else "partial" if traced else "off"
    conditions = dict(scope=scope, workload=workload, versions=tags,
                      streak_frames=count(row["streak_frames"], True),
                      output_hz=count(row["output_hz"], True), fps=fps,
                      warmup=warmup, submitted=count(row["totals"]["submitted"], True),
                      buffer=row["buffer"], wl_transform=wl, output_transform=transform,
                      rgb_bits=bits, alpha_bits=alpha, instant=instant, trace=trace)
    if "panel_timing" in row:
        src = row["panel_timing"]
        require(scope == "panel" and isinstance(src, dict), "需要实体内屏活动模式")
        mode = {k: count(src[k], True) for k in
                ("width", "height", "refresh_mhz", "clock_khz", "htotal", "vtotal")}
        h, v = mode["htotal"], mode["vtotal"]
        # Mirror the physical collector's KMS field widths, even for exact rates.
        require((mode["width"], mode["height"]) == (1080, 1920)
                and 1080 <= h <= 65535 and 1920 <= v <= 65535
                and conditions["output_hz"] in (60, 120)
                and all(value < 2**32 for value in mode.values())
                and abs(mode["refresh_mhz"] - conditions["output_hz"] * 1000) < 500
                and mode["refresh_mhz"] == (mode["clock_khz"] * 1000000 // h + v // 2) // v,
                "内屏活动模式与目标或像素时钟不符")
        conditions["panel_timing"] = mode
    pss = row.get("pss_kib")
    if pss is not None:
        require(isinstance(pss, list) and len(pss) == 3, "PSS 需要三个采样位置")
        pss = [metric(v) for v in pss]
    run.update(conditions=conditions, totals=row["totals"], phases=phases,
               pss=max(pss) if pss and None not in pss else None,
               cpu=metric(row.get("cpu_one_core_pct")),
               atomic=row.get("atomic_failures"), streak=count(row["streak_frames"], True))
    run["software"] = any(s.get("software") for s in options)
    if run["software"]:
        run["separate"] = True
        run["warnings"].append("检测到软件渲染线索，排除性能对照")
    for key in ("opening_ms", "teardown_ms", "first_zero_after_close_ms",
                "sustained_zero_after_close_ms"):
        run[key] = metric(row.get(key))
    require(not control or run["opening_ms"] is None, "无菜单条件却记录了打开时间")
    if control:
        run["first_zero_after_close_ms"] = run["sustained_zero_after_close_ms"] = None
    first = run["first_zero_after_close_ms"]
    sustained = run["sustained_zero_after_close_ms"]
    require(sustained is None or (first is not None and first <= sustained),
            "持续恢复不能早于首帧恢复")
    run["pacing"] = row.get("pacing", {})
    require(isinstance(run["pacing"], dict), "整轮间隔记录无效")
    by_present = "first_zero_by_present_after_close_ms"
    inflight = "first_inflight_zero_after_close_ms"
    paced = "paced_zero_after_close_ms"
    for key in (by_present, inflight, paced):
        run[key] = None if control else metric(row.get(key))
    interruption = None if control else row.get("zero_copy_interruption")
    if interruption is not None:
        full, menu = phases["full"], phases["menu"]
        require(full["zero"] == full["submitted"] > 0 and menu["presented"] == menu["submitted"] > 0
                and menu["zero"] == (0 if flag(interruption) else menu["presented"]),
                "菜单零拷贝中断标记与阶段计数不符")
    run["zero_copy_interruption"] = interruption
    if not control and by_present in row and first is not None:
        require(run[by_present] is not None and run[by_present] <= first, "首个呈现时间矛盾")
    if not control and inflight in row:
        prior = run[inflight]
        require(by_present in row and run[by_present] == (first if prior is None else prior),
                "在途零拷贝与首个呈现时间不符")
    require(run[paced] is None or (sustained is not None and sustained <= run[paced]),
            "连续按节拍恢复不能早于持续恢复")
    return run


def matrix(row, archive=None):
    require("panel_timing" not in row, "虚拟矩阵不能带内屏活动模式")
    run = candidate(row["name"], row.get("lab", "stock"))
    demo = "ready_ui_ms" in row
    extra = row.get("comparison", {})
    tags = controls(run, "virtual", "demo" if demo else "egl", row, extra)
    renderer = extra.get("renderer", row.get("renderer"))
    require(renderer == row.get("renderer", renderer)
            and renderer in (None, "gles2", "gl", "vulkan", "software", "llvmpipe"),
            "矩阵渲染器声明冲突或未知")
    run["renderer"] = renderer
    if renderer in ("software", "llvmpipe") or row.get("software") or extra.get("software"):
        run["separate"] = True
        run["warnings"].append("软件渲染，排除性能对照")
    elif renderer and run["compositor"].startswith("sway"):
        require(renderer == ("vulkan" if run["compositor"] == "sway-vk" else "gles2"),
                "矩阵渲染器与 Sway 后端不符")
    if archive not in (None, "lab_smoke"):
        require(demo == (archive == "demo_60Hz"), "演示与 EGL 档案不符")
    if row.get("gpu") is not True or row.get("unexpected") != []:
        run["separate"] = True
        run["warnings"].append("GPU 或隔离检查异常，排除性能对照")
    if demo:
        require(not any(k in row for k in ("submitted", "presented", "interval")),
                "演示启动与 EGL 采样不能混用")
        hz = declaration("output_hz", row, extra, {"output_hz": row.get("hz")},
                         {"output_hz": 60 if archive == "demo_60Hz" else None})
        require(hz != 0 and all(s.get("rot", False) is False
                                and s.get("buffer", [1920, 1080]) == [1920, 1080]
                                for s in (row, extra)), "演示只支持未旋转的全尺寸窗口")
        for field in ("output_transform", "wl_transform"):
            declaration(field, row, extra, {field: 0})
        run.update(ready_ui_ms=metric(row["ready_ui_ms"]), pss=metric(row.get("pss_kib")),
                   flags="".join(c for c in "plachsdtifgvx" if c in row.get("flags", "")),
                   native=all(row.get(k) is True for k in ("native", "dma", "app_gpu", "stopped")))
        run["native"] = (run["native"] and not run["separate"]
                         and run["ready_ui_ms"] is not None and row.get("status", "ok") == "ok")
        if not run["native"]:
            run["separate"] = True
            run["warnings"].append("原生窗口、DMA-BUF、GPU 或退出验证未通过")
        run["conditions"] = dict(scope="virtual", workload="demo", output_hz=hz, versions=tags,
                                 series=archive,
                                 fps=declaration("fps", row, extra),
                                 warmup=declaration("warmup", row, extra), submitted=None,
                                 wl_transform=0, output_transform=0, buffer=[1920, 1080])
        return run
    require(row["status"] == "ok", "EGL 探针未成功完成")
    hz = count(row["hz"], True)
    rotated = flag(row["rot"])
    wl = declaration("wl_transform", row, extra, {} if rotated else {"wl_transform": 0})
    require(wl is None or count(wl) in (0, 1, 3), "未知缓冲方向")
    require(rotated or not wl, "未旋转的输出不能声明预旋转测试")
    if archive in ("paced_60Hz", "matched_rotation_120Hz"):
        require((hz, rotated) == ((60, False) if archive == "paced_60Hz" else (120, True)),
                "历史档案与实际频率或输出旋转矛盾")
    buffer = row.get("buffer", extra.get("buffer", [1920, 1080] if wl == 0 else None))
    require(extra.get("buffer", buffer) == buffer and extra.get("rot", rotated) is rotated,
            "矩阵缓冲或旋转声明冲突")
    require(buffer in (None, [1080, 1920], [1920, 1080]), "EGL 缓冲尺寸错误")
    if wl is not None:
        require(buffer == ([1080, 1920] if wl else [1920, 1080]), "EGL 缓冲与变换矛盾")
    # These two historical series have a published warm-up and rotation protocol.
    # New matrix rows must declare their own parameters.
    published = archive in ("paced_60Hz", "matched_rotation_120Hz")
    defaults = {"warmup": hz // 2} if published else {}
    if not rotated or published:
        defaults["output_transform"] = 1 if rotated else 0
    for key in ("fps", "output_hz"):
        declaration(key, row, extra, {key: hz})
    transform = declaration("output_transform", row, extra, defaults)
    require(not rotated or transform in (None, 1, 3), "旋转输出变换值不符")
    conditions = dict(scope="virtual", workload="egl", output_hz=hz, fps=hz, series=archive,
                      warmup=declaration("warmup", row, extra, defaults),
                      submitted=count(row["submitted"], True), buffer=buffer,
                      wl_transform=wl, output_transform=transform)
    conditions["versions"] = tags
    for key in ("clock_id", "swap_interval_min", "alpha_bits"):
        conditions[key] = declaration(key, row, extra)
    bits = row.get("rgb_bits", extra.get("rgb_bits"))
    if bits is not None:
        require(bits == extra.get("rgb_bits", bits) and len(bits) == 3
                and all(count(b, True) <= 32 for b in bits), "矩阵 RGB 位深错误")
        conditions["rgb_bits"] = bits
    long_count = row.get("long", 0) if row["presented"] < 2 else row["long"]
    run.update(conditions=conditions, totals=row, pss=metric(row.get("pss")),
               cpu=metric(row.get("cpu")), phases={"full": {
                   "presented": row["presented"], "submitted": row["submitted"],
                   "zero": row["zero_copy"], "long": long_count,
                   "refresh_ns": row.get("reported_ns"), "interval_ms": row.get("interval"),
                   "latency_ms": row.get("submit_to_present")}})
    if row.get("nonpositive"):
        run["separate"] = True
        run["warnings"].append("呈现时钟出现非正间隔")
    return run


def unpack(doc, warnings, failures, source):
    if isinstance(doc, dict) and "runs" in doc:
        require(doc.get("scope", "panel") == "panel", "内屏摘要环境不符")
        require(doc["phase_order"] == list(STAGES) and doc["percentiles"] == [50, 95, 99],
                "内屏阶段或分位数顺序不符")
        require(doc["planes_columns"] == [
            "id", "format", "kms_rotation", "modifier", "width", "height",
            "dst_width", "dst_height"], "内屏平面列顺序不符")
        if doc.get("brightness_restored") is not True:
            warnings.append(f"批次 {source} 未确认亮度恢复")
        for r in doc["runs"]:
            if "exit_code" in r:
                require(r["compositor"] in NAMES, "未知失败候选")
                failures.append(dict(source=source, compositor=r["compositor"],
                                     exit_code=count(r["exit_code"], True)))
            else:
                yield timed(r, "panel", r.get("comparison", {}), doc.get("comparison", {}), doc)
        return
    if isinstance(doc, dict) and any(k in doc for k in (
            "demo_60Hz", "paced_60Hz", "matched_rotation_120Hz", "lab_smoke")):
        for name in ("demo_60Hz", "paced_60Hz"):
            for batch in doc.get(name, []):
                for row in batch:
                    yield matrix(row, name)
        for name in ("matched_rotation_120Hz", "lab_smoke"):
            for row in doc.get(name, []):
                yield matrix(row, name)
        if "existing_gamescope_session_only" in doc:
            warnings.append("Gamescope 平面快照没有同负载帧序列，已排除")
        return
    for raw in doc if isinstance(doc, list) else [doc]:
        if "scanout" in raw:
            yield timed(scanout(raw), raw["scope"], raw, raw["report"], raw.get("comparison", {}))
        elif "name" in raw and ("ready_ui_ms" in raw or "rot" in raw):
            yield matrix(raw)
        else:
            raise ValueError("无法识别测量记录，请使用内屏摘要、隔离矩阵或三阶段探针结果")
