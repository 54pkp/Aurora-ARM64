#!/usr/bin/env python3
"""Odin 3 compositor comparison tool: offline archive analysis & fast physical-screen A/B runner.

Supports two workflows:
1. Legacy offline comparison & ranking over saved JSON archives:
     odin3-compositor-compare.py FILE [FILE ...] [--json] [--ranking]
2. Fast single-command Odin 3 physical-screen A/B comparison between
   Sway Vulkan (`sway-vk`) and KWin Wayland (`kwin`) — no Gamescope:
     odin3-compositor-compare.py --ab-panel --root /tmp/odin3-panel --hz 120 --allow-physical
     odin3-compositor-compare.py --ab-panel --dry-run --hz 120
     odin3-compositor-compare.py --ab-panel --fixture run.json
"""

import argparse
import contextlib
import json
import math
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from statistics import median

from odin3_compare import compare, render

SCRIPT_DIR = Path(__file__).resolve().parent
SCANOUT_SCRIPT = SCRIPT_DIR / "odin3-scanout-test.py"
PANEL_CONNECTOR = Path("/sys/class/drm/card1-DSI-1")
PHASES = ("full", "menu", "resumed")
AB_COMPOSITORS = ("sway-vk", "kwin")
AB_LABELS = {
    "sway-vk": "Sway Vulkan",
    "kwin": "KWin Wayland",
}
FORBIDDEN_ACTIVE_PROCS = frozenset(
    {
        "gamescope",
        "gamescope-wl",
        "kwin_wayland",
        "sway",
        "aurora",
        "steam",
        "steamwebhelper",
        "steamhost",
    }
)
SAFE_CHILD_ENV_KEYS = (
    "PATH",
    "USER",
    "LOGNAME",
    "TERM",
    "LANG",
    "LC_ALL",
    "XDG_SEAT",
    "XDG_SESSION_ID",
    "XDG_SESSION_TYPE",
    "XDG_VTNR",
)
BATTERY_STATUSES = frozenset(
    {"Discharging", "Charging", "Full", "Not charging", "Unknown"}
)
HDR_EOTFS = frozenset({"sdr", "pq_hdr10", "hlg", "unknown"})
FOURCC_BPC = {
    "XR30": 10,
    "XB30": 10,
    "AR30": 10,
    "AB30": 10,
    "XR24": 8,
    "XB24": 8,
    "AR24": 8,
    "AB24": 8,
}


def unique_keys(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError("输入包含重复字段")
    return obj


def load(path):
    try:
        text = path.read_text(encoding="utf-8-sig")
        return json.loads(text, object_pairs_hook=unique_keys)
    except (OSError, UnicodeError, json.JSONDecodeError, RecursionError) as exc:
        raise ValueError("无法读取 UTF-8 JSON 文件") from exc


def load_fixture(path):
    """Load standard UTF-8 JSON or newline-delimited JSON (one-pass panel log)."""
    try:
        text = path.read_text(encoding="utf-8-sig")
    except (OSError, UnicodeError) as exc:
        raise ValueError(f"无法读取夹具文件: {path.name}") from exc
    stripped = text.strip()
    if not stripped:
        raise ValueError(f"夹具文件为空: {path.name}")
    try:
        return json.loads(stripped, object_pairs_hook=unique_keys)
    except (json.JSONDecodeError, RecursionError):
        pass
    rows = []
    for line in stripped.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            rows.append(json.loads(line, object_pairs_hook=unique_keys))
        except (json.JSONDecodeError, RecursionError) as exc:
            raise ValueError(f"无法解析 JSON/NDJSON 夹具: {path.name}") from exc
    if not rows:
        raise ValueError(f"夹具文件不包含有效记录: {path.name}")
    return {"_ndjson_rows": rows}


def selection_report(result):
    status = {
        "virtual_only": "虚拟输出仅供筛选",
        "diagnostic_only": "预旋转、追踪或对照路径单列",
        "order_unknown": "汇总缺顺序或批次不完整，无法配对",
        "unpaired": "缺基线或位置轮换不完整",
        "evidence_missing": "功能、逐游戏直出或实屏条件待核实",
        "timing_missing": "缺完整帧时间或独立输入至亮屏实测",
        "margin_unknown": "未预先指定时间容差",
        "timing": "比较配对轮次的帧间隔、丢弃与延迟",
        "energy_missing": "时序接近，缺可比的整机能耗窗口",
        "energy": "时序接近，比较整机功率与每帧能耗",
    }
    gaps = dict(
        full_suite="完整功能",
        hdr="HDR",
        controller="手柄",
        menu="菜单",
        plugins="插件",
        effects="增强",
        fallback="回退",
        per_game_scanout="逐游戏直出",
        physical_path="实体扫描路径",
        matched_setup="同条件核验",
    )
    lines = [
        "# 候选证据核验",
        "",
        f"失败 {result['failed_runs']} 轮，指定游戏 {result['required_games']} 项。"
        "仅作同条件选择，未评总冠军。虚拟反馈和提交等待不能替代实屏输入延迟。",
        "先核验完整功能、HDR 和逐游戏原生直出，再比较实屏计时。只有预设范围内接近时才比较整机能耗。"
        "汇总报告缺少执行顺序，无法据此核实三轮配对。破折号表示未知或无单一选择。",
        "",
        "| 批次/组 | 输出 Hz | 缓冲方向 | RGBA 位深 | 候选 | 配对轮 | 核验结果 | 条件性选择 |",
        "| --- | --- | --- | --- | --- | --- | --- | --- |",
    ]

    def fmt(x):
        return "—" if x is None else str(x)

    for c in result["cases"]:
        rgba = (
            "/".join(map(fmt, c["rgb_bits"] + [c["alpha_bits"]]))
            if c["rgb_bits"]
            else "—"
        )
        reason = status[c["status"]]
        if c["status"] == "evidence_missing":
            reason += "（" + "、".join(gaps[k] for k in c["gaps"]) + "）"
        direction = {0: "原向", 1: "预旋转 90°", 3: "预旋转 270°"}.get(
            c["wl_transform"]
        )
        fields = [
            f"{c['source']}/{c['group']}",
            c["output_hz"],
            direction,
            rgba,
            "、".join(c["candidates"]),
            c["paired_rounds"],
            reason,
            c["choice"],
        ]
        lines.append("| " + " | ".join(map(fmt, fields)) + " |")
    return "\n".join(lines)


# ---------------------------------------------------------------------------
# Fast Physical-Screen A/B Runner & Concise Sanitized Summary (Sway VK vs KWin)
# ---------------------------------------------------------------------------


def _is_num(val):
    return type(val) in (int, float) and math.isfinite(val)


def _is_nonneg_int(val):
    return type(val) is int and val >= 0


def _median_clean(values, digits=3):
    clean = [v for v in values if _is_num(v)]
    if not clean:
        return None
    return round(float(median(clean)), digits)


def _fmt_num(val, digits=2):
    if val is None or not _is_num(val):
        return "—"
    if isinstance(val, int):
        return str(val)
    return f"{val:.{digits}f}".rstrip("0").rstrip(".")


def _parse_hz_arg(raw_hz):
    if raw_hz == "both":
        return [60, 120]
    val = int(raw_hz)
    if val not in (60, 120):
        raise ValueError("--hz 仅支持 60、120 或 both")
    return [val]


def build_ab_plan(args, hz_list):
    """Build exact non-destructive execution plan for Sway Vulkan vs KWin Wayland."""
    root_label = str(args.root) if args.root is not None else "<staging-root>"
    plan = []
    step = 0
    for hz in hz_list:
        for round_idx in range(1, args.rounds + 1):
            order = ("sway-vk", "kwin") if round_idx % 2 == 1 else ("kwin", "sway-vk")
            for comp in order:
                step += 1
                lab = args.sway_lab if comp == "sway-vk" else "stock"
                cmd = [
                    "dbus-run-session",
                    "--",
                    "python3",
                    "tools/odin3-scanout-test.py",
                    root_label,
                    comp,
                    "--panel",
                    "--hz",
                    str(hz),
                    "--lab",
                    lab,
                ]
                if args.pre_rotate:
                    cmd.append("--pre-rotate")
                if args.rgba8:
                    cmd.append("--rgba8")
                if args.flips and comp == "sway-vk" and lab != "stock":
                    cmd.append("--flips")
                plan.append(
                    {
                        "step": step,
                        "round": round_idx,
                        "compositor": comp,
                        "variant": lab,
                        "output_hz": hz,
                        "command": cmd,
                    }
                )
    return plan


def _read_backlight_raw():
    paths = list(Path("/sys/class/backlight").glob("*/brightness"))
    if len(paths) != 1:
        return None
    try:
        return int(paths[0].read_text(encoding="ascii").strip())
    except (OSError, ValueError):
        return None


def preflight_live_ab(args):
    """Strictly read-only safety checks before launching physical-screen A/B trials."""
    if not hasattr(os, "geteuid") or not hasattr(os, "getuid"):
        raise ValueError("实体内屏测试仅支持 Linux Odin 3 环境；离线演练请加 --dry-run 或 --fixture")
    if os.geteuid() == 0:
        raise ValueError("请勿以 root 运行实体内屏测试")
    if not (args.allow_physical or os.environ.get("AURORA_ALLOW_PHYSICAL_PROBE") == "1"):
        raise ValueError("实体内屏测试需要显式确认：传入 --allow-physical 或设置 AURORA_ALLOW_PHYSICAL_PROBE=1")
    if os.environ.get("AURORA_ISOLATED_PROBE"):
        raise ValueError("隔离探针环境中禁止执行实体内屏测试")
    if args.root is None:
        raise ValueError("实体内屏测试必须提供私有暂存目录 --root")
    try:
        root = args.root.resolve(strict=True)
    except OSError as exc:
        raise ValueError("无法访问 --root 目录") from exc
    st = root.stat()
    if not root.is_dir() or st.st_uid != os.getuid() or (st.st_mode & 0o077):
        raise ValueError("--root 必须为当前用户独占的 0700 目录")
    for req in ("Aurora", "odin3-present", "odin3-planes", "kwin-panel.json"):
        if not (root / req).exists():
            raise ValueError(f"--root 缺少必需测试文件: {req}")
    if args.sway_lab != "stock":
        lab_so = root / "Aurora/libexec/sway-rotation/libwlroots-0.20.so"
        if not lab_so.is_file():
            raise ValueError("--sway-lab on/off 需要暂存的 libwlroots-0.20.so 试验库")
    if not SCANOUT_SCRIPT.is_file():
        raise ValueError("缺少同目录的 odin3-scanout-test.py")
    if not shutil.which("dbus-run-session"):
        raise ValueError("缺少 dbus-run-session，无法为每次试验创建隔离会话总线")
    if (
        os.environ.get("XDG_SEAT") != "seat0"
        or not os.environ.get("XDG_SESSION_ID")
        or os.environ.get("XDG_SESSION_TYPE") != "wayland"
    ):
        raise ValueError("需要在空闲的 seat0 Wayland 专用登录会话中运行实体内屏测试")
    if len(os.fsencode(root / "panel-XXXXXXXX/run/wayland-kwin-test")) >= 108:
        raise ValueError("--root 路径过长，会导致 KWin Wayland socket 路径超出 108 字节限制")
    connected = []
    with contextlib.suppress(OSError):
        connected = [
            p.parent.name
            for p in Path("/sys/class/drm").glob("card*-*/status")
            if p.read_text(encoding="ascii", errors="ignore").strip() == "connected"
        ]
    if connected != [PANEL_CONNECTOR.name]:
        raise ValueError(f"实体内屏测试要求仅连接内屏 {PANEL_CONNECTOR.name}")
    for proc in Path("/proc").glob("[0-9]*/comm"):
        try:
            comm = proc.read_text(encoding="utf-8", errors="replace").strip()
        except (FileNotFoundError, PermissionError, ProcessLookupError):
            continue
        if comm in FORBIDDEN_ACTIVE_PROCS:
            raise ValueError(f"检测到活动显示或客户端进程 ({comm})，请先在空闲会话运行（本工具不会终止现有会话）")
    return root


def _child_panel_env(home_dir):
    env = {
        k: os.environ[k]
        for k in SAFE_CHILD_ENV_KEYS
        if k in os.environ and os.environ[k]
    }
    env["HOME"] = str(home_dir)
    env["XDG_RUNTIME_DIR"] = str(home_dir / "run")
    env["XDG_CONFIG_HOME"] = str(home_dir / "config")
    env["AURORA_ALLOW_PHYSICAL_PROBE"] = "1"
    return env


def run_live_ab(args, hz_list):
    """Execute paired Sway Vulkan vs KWin Wayland physical trials cleanly and non-destructively."""
    root = preflight_live_ab(args)
    plan = build_ab_plan(args, hz_list)
    brightness_before = _read_backlight_raw()
    raw_trials = []
    failures = []
    for item in plan:
        comp = item["compositor"]
        lab = item["variant"]
        hz = item["output_hz"]
        home_dir = Path(tempfile.mkdtemp(prefix="panel-", dir=root))
        try:
            os.chmod(home_dir, 0o700)
            (home_dir / "run").mkdir(mode=0o700)
            os.chmod(home_dir / "run", 0o700)
            (home_dir / "config").mkdir(mode=0o700)
            os.chmod(home_dir / "config", 0o700)
            cmd = [
                "dbus-run-session",
                "--",
                sys.executable,
                str(SCANOUT_SCRIPT),
                str(root),
                comp,
                "--panel",
                "--hz",
                str(hz),
                "--lab",
                lab,
            ]
            if args.pre_rotate:
                cmd.append("--pre-rotate")
            if args.rgba8:
                cmd.append("--rgba8")
            if args.flips and comp == "sway-vk" and lab != "stock":
                cmd.append("--flips")
            try:
                proc = subprocess.run(
                    cmd,
                    env=_child_panel_env(home_dir),
                    stdin=subprocess.DEVNULL,
                    capture_output=True,
                    text=True,
                    timeout=35,
                    check=False,
                )
            except subprocess.TimeoutExpired:
                failures.append(
                    {
                        "round": item["round"],
                        "compositor": comp,
                        "variant": lab,
                        "output_hz": hz,
                        "exit_code": 124,
                        "reason": "timeout",
                    }
                )
                continue
            if proc.returncode != 0:
                failures.append(
                    {
                        "round": item["round"],
                        "compositor": comp,
                        "variant": lab,
                        "output_hz": hz,
                        "exit_code": proc.returncode,
                        "reason": "nonzero_exit",
                    }
                )
                continue
            try:
                payload = json.loads(proc.stdout, object_pairs_hook=unique_keys)
            except (json.JSONDecodeError, ValueError):
                failures.append(
                    {
                        "round": item["round"],
                        "compositor": comp,
                        "variant": lab,
                        "output_hz": hz,
                        "exit_code": 1,
                        "reason": "invalid_json",
                    }
                )
                continue
            raw_trials.append(payload)
        finally:
            shutil.rmtree(home_dir, ignore_errors=True)
    brightness_after = _read_backlight_raw()
    brightness_restored = (
        brightness_before == brightness_after
        if brightness_before is not None and brightness_after is not None
        else None
    )
    return raw_trials, failures, brightness_restored, plan


def _classify_scanout_mode(verdict, zero, presented, overlay_planes):
    """Distinguish true direct scanout vs GPU compositing vs overlay plane scanout."""
    has_overlay = (overlay_planes is not None and overlay_planes > 0) or (
        verdict == "overlay-present"
    )
    if has_overlay:
        if presented and zero == presented:
            return "overlay-scanout"
        if presented and zero == 0:
            return "gpu-composited+overlay"
        return "overlay-present"
    if verdict == "primary-consistent":
        return "direct-scanout"
    if verdict in ("no-zero-copy", "blended") or (presented and zero == 0):
        return "gpu-composited"
    if verdict == "intermittent":
        return "intermittent"
    return verdict or "unknown"


def _extract_raw_phase_planes(observations, stage):
    records = observations.get(stage, [])
    primary_rows = []
    overlay_rows = []
    max_primary = 0
    max_overlay = 0
    for rec in records:
        plist = rec.get("planes", [])
        prim = [
            p
            for p in plist
            if p.get("type") == "primary"
            and p.get("stable") is True
            and (p.get("panel_crtc") is None or p.get("crtc") == p.get("panel_crtc"))
        ]
        ovl = [
            p
            for p in plist
            if p.get("type") == "overlay"
            and p.get("stable") is True
            and (p.get("panel_crtc") is None or p.get("crtc") == p.get("panel_crtc"))
        ]
        max_primary = max(max_primary, len(prim))
        max_overlay = max(max_overlay, len(ovl))
        primary_rows.extend(prim)
        overlay_rows.extend(ovl)
    fourcc = primary_rows[0].get("fourcc") if primary_rows else None
    rotation = primary_rows[0].get("rotation_mask") if primary_rows else None
    plane_ids = sorted({p["plane"] for p in primary_rows if _is_nonneg_int(p.get("plane"))})
    return {
        "primary_planes": max_primary if records else None,
        "overlay_planes": max_overlay if records else None,
        "plane_fourcc": fourcc,
        "kms_rotation": rotation,
        "plane_ids": plane_ids,
    }


def _extract_summary_phase_planes(phase_entry, verdict):
    primary_list = phase_entry.get("planes")
    primary_count = len(primary_list) if isinstance(primary_list, list) else None
    fourcc = None
    rotation = None
    plane_ids = []
    if isinstance(primary_list, list) and primary_list:
        first = primary_list[0]
        if isinstance(first, (list, tuple)) and len(first) >= 3:
            if _is_nonneg_int(first[0]):
                plane_ids = sorted(
                    {row[0] for row in primary_list if isinstance(row, (list, tuple)) and row and _is_nonneg_int(row[0])}
                )
            if isinstance(first[1], str):
                fourcc = first[1]
            if _is_nonneg_int(first[2]):
                rotation = first[2]
    if "overlay_planes" in phase_entry and isinstance(phase_entry["overlay_planes"], list):
        overlay_count = len(phase_entry["overlay_planes"])
    elif verdict == "primary-consistent":
        overlay_count = 0
    elif verdict == "overlay-present":
        overlay_count = 1
    else:
        overlay_count = None
    return {
        "primary_planes": primary_count,
        "overlay_planes": overlay_count,
        "plane_fourcc": fourcc,
        "kms_rotation": rotation,
        "plane_ids": plane_ids,
    }


def _infer_bpc(drm_hdr, rgb_bits, fourcc):
    if isinstance(drm_hdr, dict) and _is_nonneg_int(drm_hdr.get("max_bpc")):
        return drm_hdr["max_bpc"]
    if (
        isinstance(rgb_bits, list)
        and len(rgb_bits) == 3
        and all(_is_nonneg_int(b) and b > 0 for b in rgb_bits)
    ):
        return max(rgb_bits)
    if isinstance(fourcc, str) and fourcc in FOURCC_BPC:
        return FOURCC_BPC[fourcc]
    return None


def _sanitize_hdr(drm_hdr, rgb_bits, alpha_bits, fourcc, output_hz, panel_timing):
    hdr = drm_hdr if isinstance(drm_hdr, dict) else {}
    supported = hdr.get("hdr_metadata_supported")
    if type(supported) is not bool:
        supported = None
    active = hdr.get("hdr_active")
    if type(active) is not bool:
        active = None
    eotf = hdr.get("eotf") if hdr.get("eotf") in HDR_EOTFS else "unknown"
    colorspace = hdr.get("colorspace")
    if not (
        isinstance(colorspace, str)
        and 0 < len(colorspace) <= 40
        and all(ch.isalnum() or ch in " _.-" for ch in colorspace)
    ):
        colorspace = None
    active_hz = None
    if isinstance(panel_timing, dict) and _is_nonneg_int(panel_timing.get("refresh_mhz")):
        active_hz = round(panel_timing["refresh_mhz"] / 1000.0, 3)
    elif _is_num(output_hz):
        active_hz = float(output_hz)
    return {
        "requested_hz": output_hz if _is_nonneg_int(output_hz) else None,
        "active_hz": active_hz,
        "panel_timing": panel_timing if isinstance(panel_timing, dict) else None,
        "bpc": _infer_bpc(hdr, rgb_bits, fourcc),
        "rgb_bits": rgb_bits if isinstance(rgb_bits, list) and len(rgb_bits) == 3 else None,
        "alpha_bits": alpha_bits if _is_nonneg_int(alpha_bits) else None,
        "plane_fourcc": fourcc if isinstance(fourcc, str) else None,
        "hdr_metadata_supported": supported,
        "hdr_active": active,
        "eotf": eotf,
        "colorspace": colorspace,
    }


def _sanitize_resources(raw_cpu, raw_pss_kib, telemetry):
    tel = telemetry if isinstance(telemetry, dict) else {}
    pss_mib = None
    if isinstance(raw_pss_kib, list):
        valid_pss = [v for v in raw_pss_kib if _is_num(v)]
        if len(valid_pss) == len(raw_pss_kib) and valid_pss:
            pss_mib = round(max(valid_pss) / 1024.0, 2)
    elif _is_num(raw_pss_kib):
        pss_mib = round(float(raw_pss_kib) / 1024.0, 2)

    def _opt_num(key, allow_negative=False):
        v = tel.get(key)
        if not _is_num(v):
            return None
        if not allow_negative and v < 0:
            return None
        return round(float(v), 3)

    cap = tel.get("battery_capacity_pct")
    if not (_is_nonneg_int(cap) and cap <= 100):
        cap = None
    bat_status = tel.get("battery_status")
    if bat_status not in BATTERY_STATUSES:
        bat_status = None
    gpu_src = tel.get("gpu_source")
    if gpu_src not in ("drm", "devfreq", "kgsl"):
        gpu_src = None
    return {
        "compositor_cpu_pct": round(float(raw_cpu), 2) if _is_num(raw_cpu) and raw_cpu >= 0 else None,
        "system_cpu_pct": _opt_num("system_cpu_pct"),
        "gpu_busy_pct": _opt_num("gpu_busy_pct"),
        "gpu_freq_mhz": _opt_num("gpu_freq_mhz"),
        "gpu_source": gpu_src,
        "compositor_pss_mib": pss_mib,
        "compositor_rss_mib": _opt_num("compositor_rss_mib"),
        "system_ram_used_mib": _opt_num("system_ram_used_mib"),
        "system_ram_total_mib": _opt_num("system_ram_total_mib"),
        "battery_power_w": _opt_num("battery_power_w"),
        "battery_voltage_v": _opt_num("battery_voltage_v"),
        "battery_current_ma": _opt_num("battery_current_ma", allow_negative=True),
        "battery_capacity_pct": cap,
        "battery_status": bat_status,
    }


def _normalize_single_trial(raw):
    """Normalize either a raw odin3-scanout-test.py trial or an odin3-panel-report.py run."""
    if not isinstance(raw, dict):
        raise ValueError("单次试验记录必须为 JSON 对象")
    if "scanout" in raw and "report" in raw:
        scope = raw.get("scope")
        if scope != "panel":
            raise ValueError("实体内屏 A/B 摘要仅接受 scope=panel 的实屏记录")
        compositor = raw.get("name")
        variant = raw.get("lab", "stock")
        output_hz = raw.get("output_hz")
        report = raw["report"]
        measured = report["measured"]
        pacing = report.get("pacing", {})
        physical = raw["scanout"].get("physical") or {}
        observations = raw.get("observations") or {}
        res = raw.get("resources") or {}
        tick_hz = raw.get("tick_hz")
        pss_list = [res.get(s, {}).get("pss_kb") for s in PHASES]
        cpu_pct = None
        if (
            _is_nonneg_int(tick_hz)
            and tick_hz > 0
            and all(
                _is_nonneg_int(res.get(s, {}).get(k))
                for s in (PHASES[0], PHASES[-1])
                for k in ("time_ns", "ticks")
            )
        ):
            elapsed = res[PHASES[-1]]["time_ns"] - res[PHASES[0]]["time_ns"]
            delta_ticks = res[PHASES[-1]]["ticks"] - res[PHASES[0]]["ticks"]
            if elapsed > 0 and delta_ticks >= 0:
                cpu_pct = round(delta_ticks * 1e11 / (tick_hz * elapsed), 2)
        phases = {}
        for stage in PHASES:
            p_rep = report["phases"][stage]
            p_phy = physical.get(stage, {})
            verdict = p_phy.get("verdict")
            p_planes = _extract_raw_phase_planes(observations, stage)
            phases[stage] = {
                "verdict": verdict,
                "mode": _classify_scanout_mode(
                    verdict, p_rep["zero"], p_rep["presented"], p_planes["overlay_planes"]
                ),
                "submitted": p_rep["submitted"],
                "presented": p_rep["presented"],
                "zero_copy": p_rep["zero"],
                "discarded": p_rep.get("discarded"),
                "timed_out": p_rep.get("timed_out"),
                "long": p_rep.get("long", 0),
                "interval_ms": p_rep.get("interval_ms"),
                "max_interval_ms": p_rep.get("max_interval_ms"),
                "latency_ms": p_rep.get("latency_ms"),
                **p_planes,
            }
        telemetry = raw.get("telemetry")
        panel_timing = raw.get("panel_timing")
        rgb_bits = report.get("rgb_bits")
        alpha_bits = report.get("alpha_bits")
        atomic = raw.get("log_counts", {}).get("atomic commit failed")
        recovery_src = report
    elif "compositor" in raw and "phases" in raw and "totals" in raw:
        compositor = raw["compositor"]
        variant = raw.get("variant", "stock")
        output_hz = raw.get("output_hz")
        measured = raw["totals"]
        pacing = raw.get("pacing", {})
        cpu_pct = raw.get("cpu_one_core_pct")
        pss_list = raw.get("pss_kib")
        phases = {}
        for stage in PHASES:
            p_entry = raw["phases"][stage]
            verdict = p_entry.get("verdict")
            p_planes = _extract_summary_phase_planes(p_entry, verdict)
            phases[stage] = {
                "verdict": verdict,
                "mode": _classify_scanout_mode(
                    verdict, p_entry["zero"], p_entry["presented"], p_planes["overlay_planes"]
                ),
                "submitted": p_entry["submitted"],
                "presented": p_entry["presented"],
                "zero_copy": p_entry["zero"],
                "discarded": p_entry.get("discarded"),
                "timed_out": p_entry.get("timed_out"),
                "long": p_entry.get("long", 0),
                "interval_ms": p_entry.get("interval_ms"),
                "max_interval_ms": p_entry.get("max_interval_ms"),
                "latency_ms": p_entry.get("latency_ms"),
                **p_planes,
            }
        telemetry = raw.get("telemetry")
        panel_timing = raw.get("panel_timing")
        rgb_bits = raw.get("rgb_bits")
        alpha_bits = raw.get("alpha_bits")
        atomic = raw.get("atomic_failures")
        recovery_src = raw
    else:
        raise ValueError("无法识别的实体内屏夹具记录格式")

    variant = {"enabled": "on", "disabled": "off"}.get(variant, variant)
    full_ids = phases["full"]["plane_ids"]
    resumed_ids = phases["resumed"]["plane_ids"]
    same_primary = (not full_ids or not resumed_ids) or (full_ids == resumed_ids)
    recovered = (
        phases["full"]["mode"] == "direct-scanout"
        and phases["resumed"]["mode"] == "direct-scanout"
        and same_primary
    )
    overall_q = pacing.get("interval_ms")
    if not (isinstance(overall_q, list) and len(overall_q) == 3 and all(_is_num(v) for v in overall_q)):
        overall_q = phases["full"]["interval_ms"]
    max_iv = pacing.get("max_interval_ms")
    if not _is_num(max_iv):
        phase_maxes = [
            phases[s]["max_interval_ms"]
            for s in PHASES
            if _is_num(phases[s].get("max_interval_ms"))
        ]
        max_iv = max(phase_maxes) if phase_maxes else None
    long_total = pacing.get("long")
    if not _is_nonneg_int(long_total):
        long_total = sum(
            phases[s]["long"] for s in PHASES if _is_nonneg_int(phases[s].get("long"))
        )
    fourcc = phases["full"]["plane_fourcc"] or phases["resumed"]["plane_fourcc"]
    return {
        "compositor": compositor,
        "variant": variant,
        "output_hz": output_hz,
        "phases": phases,
        "recovered": recovered,
        "recovery_ms": {
            "opening": recovery_src.get("opening_ms") if _is_num(recovery_src.get("opening_ms")) else None,
            "teardown": recovery_src.get("teardown_ms") if _is_num(recovery_src.get("teardown_ms")) else None,
            "first_zero": recovery_src.get("first_zero_after_close_ms") if _is_num(recovery_src.get("first_zero_after_close_ms")) else None,
            "sustained_zero": recovery_src.get("sustained_zero_after_close_ms") if _is_num(recovery_src.get("sustained_zero_after_close_ms")) else None,
            "paced_zero": recovery_src.get("paced_zero_after_close_ms") if _is_num(recovery_src.get("paced_zero_after_close_ms")) else None,
        },
        "frametime": {
            "overall_p50_p95_p99_ms": overall_q if isinstance(overall_q, list) and len(overall_q) == 3 else [None, None, None],
            "max_interval_ms": round(float(max_iv), 3) if _is_num(max_iv) else None,
            "submitted": measured["submitted"],
            "presented": measured["presented"],
            "discarded": measured["discarded"],
            "timed_out": measured["timed_out"],
            "dropped_total": measured["discarded"] + measured["timed_out"],
            "missed_slots": measured["missed_slots"],
            "long_intervals": long_total,
        },
        "resources": _sanitize_resources(cpu_pct, pss_list, telemetry),
        "display": _sanitize_hdr(
            telemetry.get("drm_hdr") if isinstance(telemetry, dict) else None,
            rgb_bits,
            alpha_bits,
            fourcc,
            output_hz,
            panel_timing,
        ),
        "atomic_failures": atomic if _is_nonneg_int(atomic) else None,
    }


def extract_ab_inputs(docs):
    """Unpack fixture documents (raw trials, panel-report JSON, NDJSON logs, or lists)."""
    raw_trials = []
    failures = []
    brightness_flags = []
    for doc in docs:
        if isinstance(doc, list):
            raw_trials.extend(doc)
        elif isinstance(doc, dict) and "_ndjson_rows" in doc:
            rows = doc["_ndjson_rows"]
            if rows and rows[0].get("start") is True and rows[-1].get("end") is True:
                if "brightness" in rows[0] and "brightness" in rows[-1]:
                    brightness_flags.append(rows[0]["brightness"] == rows[-1]["brightness"])
                body = rows[1:-1]
            else:
                body = rows
            for row in body:
                if isinstance(row, dict) and "trial" in row:
                    raw_trials.append(row["trial"])
                elif isinstance(row, dict) and "error" in row and "opt" in row:
                    comp = str(row["opt"]).split()[0]
                    failures.append({"compositor": comp, "exit_code": row["error"]})
                elif isinstance(row, dict):
                    raw_trials.append(row)
        elif isinstance(doc, dict) and doc.get("schema") == "odin3-ab-panel-v1":
            if "brightness_restored" in doc and doc["brightness_restored"] is not None:
                brightness_flags.append(bool(doc["brightness_restored"]))
            if isinstance(doc.get("raw_trials"), list):
                raw_trials.extend(doc["raw_trials"])
            else:
                raise ValueError("已汇总的 odin3-ab-panel-v1 JSON 不含原始逐轮数据，请直接读取或提供原始夹具")
        elif isinstance(doc, dict) and "runs" in doc:
            if "brightness_restored" in doc and doc["brightness_restored"] is not None:
                brightness_flags.append(bool(doc["brightness_restored"]))
            for run in doc["runs"]:
                if isinstance(run, dict) and "exit_code" in run:
                    failures.append(
                        {"compositor": run.get("compositor"), "exit_code": run["exit_code"]}
                    )
                else:
                    raw_trials.append(run)
        elif isinstance(doc, dict):
            raw_trials.append(doc)
        else:
            raise ValueError("夹具格式无效")
    brightness = all(brightness_flags) if brightness_flags else None
    return raw_trials, failures, brightness


def _consensus(values, fallback="mixed"):
    clean = [v for v in values if v is not None]
    if not clean:
        return None
    uniq = list(dict.fromkeys(clean))
    return uniq[0] if len(uniq) == 1 else fallback


def aggregate_ab_summary(raw_trials, failures, *, mode, synthetic, brightness_restored, plan=None):
    """Aggregate normalized physical trials into concise Sway Vulkan vs KWin Wayland A/B summary."""
    warnings = []
    normalized = []
    excluded_gamescope = 0
    excluded_other = set()
    for raw in raw_trials:
        comp_hint = raw.get("name", raw.get("compositor")) if isinstance(raw, dict) else None
        if comp_hint in ("gamescope", "gamescope-wl"):
            excluded_gamescope += 1
            continue
        if comp_hint not in AB_COMPOSITORS:
            if isinstance(comp_hint, str):
                excluded_other.add(comp_hint)
            continue
        normalized.append(_normalize_single_trial(raw))
    if excluded_gamescope:
        warnings.append(f"已排除 {excluded_gamescope} 轮 Gamescope 记录（仅对照 Sway Vulkan 与 KWin Wayland）")
    if excluded_other:
        warnings.append(
            "已排除非目标合成器记录: " + ", ".join(sorted(excluded_other))
        )
    if brightness_restored is False:
        warnings.append("试验前后屏幕背光亮度不一致")

    grouped = {}
    for trial in normalized:
        key = (trial["output_hz"], trial["compositor"], trial["variant"])
        grouped.setdefault(key, []).append(trial)

    sort_order = {c: i for i, c in enumerate(AB_COMPOSITORS)}
    arms = []
    for (hz, comp, variant), runs in sorted(
        grouped.items(), key=lambda kv: (kv[0][0] or 0, sort_order.get(kv[0][1], 99), kv[0][2])
    ):
        label = AB_LABELS[comp]
        if comp == "sway-vk" and variant != "stock":
            label += f" ({variant})"

        def _agg_phase(stage):
            p_runs = [r["phases"][stage] for r in runs]
            ovl_vals = [p["overlay_planes"] for p in p_runs if p["overlay_planes"] is not None]
            prim_vals = [p["primary_planes"] for p in p_runs if p["primary_planes"] is not None]
            return {
                "mode": _consensus([p["mode"] for p in p_runs], "mixed") or "unknown",
                "verdict": _consensus([p["verdict"] for p in p_runs], "mixed"),
                "direct_runs": sum(p["mode"] == "direct-scanout" for p in p_runs),
                "zero_copy": sum(p["zero_copy"] for p in p_runs),
                "presented": sum(p["presented"] for p in p_runs),
                "primary_planes": max(prim_vals) if prim_vals else None,
                "overlay_planes": max(ovl_vals) if ovl_vals else None,
                "plane_fourcc": _consensus([p["plane_fourcc"] for p in p_runs], "mixed"),
                "kms_rotation": _consensus([p["kms_rotation"] for p in p_runs], None),
            }

        def _agg_quantiles(q_list):
            valid = [q for q in q_list if isinstance(q, list) and len(q) == 3]
            if not valid:
                return [None, None, None]
            return [_median_clean([q[i] for q in valid], 3) for i in range(3)]

        max_ivs = [
            r["frametime"]["max_interval_ms"]
            for r in runs
            if _is_num(r["frametime"]["max_interval_ms"])
        ]
        atomic_vals = [r["atomic_failures"] for r in runs if r["atomic_failures"] is not None]
        res_keys_num = (
            "compositor_cpu_pct",
            "system_cpu_pct",
            "gpu_busy_pct",
            "gpu_freq_mhz",
            "compositor_pss_mib",
            "compositor_rss_mib",
            "system_ram_used_mib",
            "system_ram_total_mib",
            "battery_power_w",
            "battery_voltage_v",
            "battery_current_ma",
        )
        agg_res = {
            k: _median_clean([r["resources"][k] for r in runs], 3 if "power" in k or "voltage" in k else 2)
            for k in res_keys_num
        }
        cap_med = _median_clean([r["resources"]["battery_capacity_pct"] for r in runs], 0)
        agg_res["battery_capacity_pct"] = int(cap_med) if cap_med is not None else None
        agg_res["battery_status"] = _consensus([r["resources"]["battery_status"] for r in runs], "mixed")
        agg_res["gpu_source"] = _consensus([r["resources"]["gpu_source"] for r in runs], None)

        first_disp = runs[0]["display"]
        agg_disp = {
            "requested_hz": hz,
            "active_hz": _median_clean([r["display"]["active_hz"] for r in runs], 3),
            "panel_timing": first_disp["panel_timing"],
            "bpc": _consensus([r["display"]["bpc"] for r in runs], None),
            "rgb_bits": first_disp["rgb_bits"],
            "alpha_bits": first_disp["alpha_bits"],
            "plane_fourcc": _consensus([r["display"]["plane_fourcc"] for r in runs], "mixed"),
            "hdr_metadata_supported": _consensus([r["display"]["hdr_metadata_supported"] for r in runs], None),
            "hdr_active": _consensus([r["display"]["hdr_active"] for r in runs], None),
            "eotf": _consensus([r["display"]["eotf"] for r in runs], "mixed") or "unknown",
            "colorspace": _consensus([r["display"]["colorspace"] for r in runs], "mixed"),
        }

        arms.append(
            {
                "compositor": comp,
                "label": label,
                "variant": variant,
                "output_hz": hz,
                "runs": len(runs),
                "scanout": {
                    "pre_menu": _agg_phase("full"),
                    "menu_open": _agg_phase("menu"),
                    "post_menu": _agg_phase("resumed"),
                    "recovered_runs": sum(r["recovered"] for r in runs),
                    "recovery_ms": {
                        k: _median_clean([r["recovery_ms"][k] for r in runs], 3)
                        for k in ("opening", "teardown", "first_zero", "sustained_zero", "paced_zero")
                    },
                },
                "frametime": {
                    "overall_p50_p95_p99_ms": _agg_quantiles(
                        [r["frametime"]["overall_p50_p95_p99_ms"] for r in runs]
                    ),
                    "max_interval_ms": max(max_ivs) if max_ivs else None,
                    "phases_p50_p95_p99_ms": {
                        stage: _agg_quantiles([r["phases"][stage]["interval_ms"] for r in runs])
                        for stage in PHASES
                    },
                    "submitted": sum(r["frametime"]["submitted"] for r in runs),
                    "presented": sum(r["frametime"]["presented"] for r in runs),
                    "discarded": sum(r["frametime"]["discarded"] for r in runs),
                    "timed_out": sum(r["frametime"]["timed_out"] for r in runs),
                    "dropped_total": sum(r["frametime"]["dropped_total"] for r in runs),
                    "missed_slots": sum(r["frametime"]["missed_slots"] for r in runs),
                    "long_intervals": sum(r["frametime"]["long_intervals"] for r in runs),
                },
                "resources": agg_res,
                "display": agg_disp,
                "atomic_failures": sum(atomic_vals) if atomic_vals else None,
            }
        )

    present_comps = {a["compositor"] for a in arms}
    if present_comps and present_comps != set(AB_COMPOSITORS):
        missing = [AB_LABELS[c] for c in AB_COMPOSITORS if c not in present_comps]
        warnings.append("缺少对照组: " + ", ".join(missing))
    if not arms and not failures:
        raise ValueError("未找到可用于 Sway Vulkan vs KWin Wayland 对照的有效实屏记录")

    out = {
        "schema": "odin3-ab-panel-v1",
        "mode": mode,
        "synthetic": synthetic,
        "gamescope_excluded": True,
        "brightness_restored": brightness_restored,
        "warnings": warnings,
        "failures": failures,
        "arms": arms,
    }
    if plan is not None:
        out["plan"] = plan
    return out


def synthetic_dry_run_trials(hz_list, sway_lab):
    """Built-in synthetic fixture used strictly by `--ab-panel --dry-run` (never real hardware)."""
    trials = []
    for hz in hz_list:
        period = round(1000.0 / hz, 3)
        streak = max(2, hz // 4)
        clock_khz = 277728 if hz == 120 else 138864
        htotal, vtotal = 1170, 1978
        refresh_mhz = (clock_khz * 1_000_000 // htotal + vtotal // 2) // vtotal
        timing = {
            "width": 1080,
            "height": 1920,
            "refresh_mhz": refresh_mhz,
            "clock_khz": clock_khz,
            "htotal": htotal,
            "vtotal": vtotal,
        }
        sway_direct = sway_lab == "on"
        for comp, variant, pre_direct, menu_ovl, cpu, gpu, pss_kb, rss_mib, pwr_w in (
            (
                "sway-vk",
                sway_lab,
                sway_direct,
                False,
                3.8 if sway_direct else 6.4,
                14.5 if sway_direct else 24.0,
                [45056, 48128, 45568],
                56.4,
                3.72 if sway_direct else 4.18,
            ),
            (
                "kwin",
                "stock",
                True,
                True,
                5.4,
                19.0,
                [None, None, None],
                94.2,
                4.05,
            ),
        ):
            n_phase = hz
            sub_total = 5 * hz
            full_verdict = "primary-consistent" if pre_direct else "no-zero-copy"
            menu_verdict = "overlay-present" if menu_ovl else "no-zero-copy"
            full_zero = n_phase if pre_direct else 0
            menu_zero = n_phase if menu_ovl else 0
            zero_total = (sub_total - n_phase) if pre_direct and not menu_ovl else (
                sub_total if pre_direct and menu_ovl else 0
            )
            primary_plane = [31, "XR30", 2, "0x0", 1920, 1080, 1080, 1920]
            overlay_plane = [37, "AR24", 1, "0x0", 1080, 1920, 1080, 1920]
            trials.append(
                {
                    "compositor": comp,
                    "variant": variant,
                    "pre_rotated": False,
                    "output_hz": hz,
                    "panel_timing": timing,
                    "buffer": [1920, 1080],
                    "wl_transform": 0,
                    "rgb_bits": [10, 10, 10],
                    "alpha_bits": 0,
                    "opening_ms": 14.2 if comp == "sway-vk" else 18.6,
                    "teardown_ms": 11.4 if comp == "sway-vk" else 15.1,
                    "first_zero_after_close_ms": round(period * 2, 3) if pre_direct else None,
                    "sustained_zero_after_close_ms": round(period * 2, 3) if pre_direct else None,
                    "paced_zero_after_close_ms": round(period * 2, 3) if pre_direct else None,
                    "streak_frames": streak,
                    "totals": {
                        "submitted": sub_total,
                        "presented": sub_total,
                        "discarded": 0,
                        "timed_out": 0,
                        "missed_slots": 0,
                        "zero_copy": zero_total,
                        "vsync": sub_total,
                        "hw_clock": sub_total,
                        "hw_completion": sub_total,
                    },
                    "pacing": {
                        "intervals": sub_total - 1,
                        "interval_ms": [period, round(period + 0.04, 3), round(period + 0.12, 3)],
                        "max_interval_ms": round(period + 0.25, 3),
                        "long": 0,
                    },
                    "phases": {
                        "full": {
                            "submitted": n_phase,
                            "presented": n_phase,
                            "zero": full_zero,
                            "longest_zero": full_zero,
                            "hardware": n_phase,
                            "long": 0,
                            "interval_ms": [period, round(period + 0.03, 3), round(period + 0.09, 3)],
                            "max_interval_ms": round(period + 0.14, 3),
                            "latency_ms": [round(period * 0.9, 3), round(period * 1.1, 3), round(period * 1.2, 3)],
                            "verdict": full_verdict,
                            "observations": 4,
                            "planes": [primary_plane],
                            "overlay_planes": [],
                        },
                        "menu": {
                            "submitted": n_phase,
                            "presented": n_phase,
                            "zero": menu_zero,
                            "longest_zero": menu_zero,
                            "hardware": n_phase,
                            "long": 0,
                            "interval_ms": [period, round(period + 0.05, 3), round(period + 0.12, 3)],
                            "max_interval_ms": round(period + 0.21, 3),
                            "latency_ms": [round(period * 1.0, 3), round(period * 1.2, 3), round(period * 1.4, 3)],
                            "verdict": menu_verdict,
                            "observations": 4,
                            "planes": [primary_plane],
                            "overlay_planes": [overlay_plane] if menu_ovl else [],
                        },
                        "resumed": {
                            "submitted": n_phase,
                            "presented": n_phase,
                            "zero": full_zero,
                            "longest_zero": full_zero,
                            "hardware": n_phase,
                            "long": 0,
                            "interval_ms": [period, round(period + 0.03, 3), round(period + 0.10, 3)],
                            "max_interval_ms": round(period + 0.16, 3),
                            "latency_ms": [round(period * 0.9, 3), round(period * 1.1, 3), round(period * 1.2, 3)],
                            "verdict": full_verdict,
                            "observations": 4,
                            "planes": [primary_plane],
                            "overlay_planes": [],
                        },
                    },
                    "cpu_one_core_pct": cpu,
                    "pss_kib": pss_kb,
                    "atomic_failures": 0,
                    "telemetry": {
                        "system_cpu_pct": round(cpu + 6.5, 2),
                        "gpu_busy_pct": gpu,
                        "gpu_freq_mhz": 420.0 if hz == 120 else 305.0,
                        "gpu_source": "devfreq",
                        "compositor_rss_mib": rss_mib,
                        "system_ram_used_mib": 2410.0,
                        "system_ram_total_mib": 15488.0,
                        "battery_power_w": pwr_w,
                        "battery_voltage_v": 4.12,
                        "battery_current_ma": round(-pwr_w * 1000.0 / 4.12, 2),
                        "battery_capacity_pct": 82,
                        "battery_status": "Discharging",
                        "drm_hdr": {
                            "hdr_metadata_supported": True,
                            "hdr_active": False,
                            "eotf": "sdr",
                            "colorspace": "Default",
                            "max_bpc": 10,
                            "edid_hdr_eotfs": ["sdr", "pq_hdr10"],
                        },
                    },
                }
            )
    return trials


def _short_scanout_tag(phase_obj):
    mode_map = {
        "direct-scanout": "Direct",
        "gpu-composited": "GPU",
        "overlay-scanout": "Overlay+ZC",
        "gpu-composited+overlay": "GPU+Ovl",
        "overlay-present": "Overlay",
        "intermittent": "Interm",
        "mixed": "Mixed",
    }
    tag = mode_map.get(phase_obj["mode"], phase_obj["mode"])
    p = "?" if phase_obj["primary_planes"] is None else str(phase_obj["primary_planes"])
    o = "?" if phase_obj["overlay_planes"] is None else str(phase_obj["overlay_planes"])
    return f"{tag}({p}P/{o}O)"


def render_ab_markdown(summary):
    """Render concise sanitized Markdown table for Sway Vulkan vs KWin Wayland A/B summary."""
    lines = [
        "# Odin 3 Physical-Screen A/B Summary (Sway Vulkan vs KWin Wayland · No Gamescope)",
        "",
    ]
    if summary.get("synthetic"):
        lines.append(
            "> **Dry-run (synthetic fixture)**: no compositor executed and no DRM/seat touched."
        )
        lines.append("")
    br = summary.get("brightness_restored")
    br_text = "Yes" if br is True else ("No" if br is False else "—")
    lines.append(
        f"Mode: `{summary['mode']}` · Gamescope excluded: `yes` · Brightness restored: `{br_text}`"
    )
    lines.append("")

    if summary.get("arms"):
        lines.extend(
            [
                "| Compositor | Hz / HDR | Scanout (Pre → Menu → Post / Recov) | Frametime P50/P95/P99 ms (Max) | Dropped / Missed / Long | CPU / GPU / RAM | Battery Power |",
                "| --- | --- | --- | --- | --- | --- | --- |",
            ]
        )
        for arm in summary["arms"]:
            disp = arm["display"]
            sc = arm["scanout"]
            ft = arm["frametime"]
            res = arm["resources"]

            hz_str = f"{_fmt_num(disp['active_hz'], 2)} Hz"
            bpc_str = f"{disp['bpc']}bpc" if disp["bpc"] is not None else "—bpc"
            hdr_meta = (
                "yes"
                if disp["hdr_metadata_supported"] is True
                else ("no" if disp["hdr_metadata_supported"] is False else "?")
            )
            eotf_str = disp["eotf"].upper() if disp["eotf"] != "unknown" else "HDR?"
            if disp["hdr_active"] is True:
                eotf_str = f"HDR({disp['eotf']})"
            hz_hdr_cell = f"{hz_str} · {bpc_str} · {eotf_str} (meta:{hdr_meta})"

            rec_ms = sc["recovery_ms"]["sustained_zero"]
            rec_str = (
                f"recov {_fmt_num(rec_ms, 1)}ms"
                if rec_ms is not None
                else f"recov {sc['recovered_runs']}/{arm['runs']}"
            )
            scanout_cell = (
                f"{_short_scanout_tag(sc['pre_menu'])} → "
                f"{_short_scanout_tag(sc['menu_open'])} → "
                f"{_short_scanout_tag(sc['post_menu'])} · {rec_str}"
            )

            q = ft["overall_p50_p95_p99_ms"]
            ft_cell = (
                f"{_fmt_num(q[0], 2)} / {_fmt_num(q[1], 2)} / {_fmt_num(q[2], 2)} "
                f"({_fmt_num(ft['max_interval_ms'], 2)})"
            )
            drop_cell = (
                f"{ft['dropped_total']} ({ft['discarded']}d/{ft['timed_out']}t) / "
                f"{ft['missed_slots']} / {ft['long_intervals']}"
            )

            cpu_s = f"CPU {_fmt_num(res['compositor_cpu_pct'], 1)}%"
            if res["system_cpu_pct"] is not None:
                cpu_s += f"(sys {_fmt_num(res['system_cpu_pct'], 1)}%)"
            gpu_s = f"GPU {_fmt_num(res['gpu_busy_pct'], 1)}%"
            if res["gpu_freq_mhz"] is not None:
                gpu_s += f"@{_fmt_num(res['gpu_freq_mhz'], 0)}MHz"
            if res["compositor_pss_mib"] is not None:
                mem_s = f"PSS {_fmt_num(res['compositor_pss_mib'], 1)}MiB"
            elif res["compositor_rss_mib"] is not None:
                mem_s = f"RSS {_fmt_num(res['compositor_rss_mib'], 1)}MiB"
            else:
                mem_s = "MEM —"
            if res["system_ram_used_mib"] is not None and res["system_ram_total_mib"] is not None:
                mem_s += (
                    f" (sys {_fmt_num(res['system_ram_used_mib'] / 1024.0, 2)}/"
                    f"{_fmt_num(res['system_ram_total_mib'] / 1024.0, 1)}GiB)"
                )
            res_cell = f"{cpu_s} · {gpu_s} · {mem_s}"

            if res["battery_power_w"] is not None:
                pwr_cell = f"{_fmt_num(res['battery_power_w'], 2)} W"
                details = []
                if res["battery_capacity_pct"] is not None:
                    details.append(f"{res['battery_capacity_pct']}%")
                if res["battery_status"]:
                    details.append(res["battery_status"])
                if details:
                    pwr_cell += f" ({', '.join(details)})"
            else:
                pwr_cell = "—"

            lines.append(
                f"| {arm['label']} ({arm['runs']}r) | {hz_hdr_cell} | {scanout_cell} | "
                f"{ft_cell} | {drop_cell} | {res_cell} | {pwr_cell} |"
            )
        lines.append("")

    if summary.get("failures"):
        lines.append("### Failures")
        for f in summary["failures"]:
            lines.append(
                f"- `{f.get('compositor')}` ({f.get('output_hz', '—')} Hz): exit={f.get('exit_code')} ({f.get('reason', 'failed')})"
            )
        lines.append("")

    if summary.get("warnings"):
        lines.append("### Notes")
        for w in summary["warnings"]:
            lines.append(f"- {w}")
        lines.append("")

    if summary.get("plan") and summary["mode"] == "dry-run":
        lines.append("### Planned Commands (Dry-Run)")
        for item in summary["plan"]:
            lines.append(
                f"- Round {item['round']} ({item['compositor']} @ {item['output_hz']} Hz): "
                f"`{' '.join(item['command'])}`"
            )
        lines.append("")

    return "\n".join(lines).strip()


def build_parser():
    parser = argparse.ArgumentParser(
        description="Odin 3 compositor comparison: offline archive analysis & fast physical-screen Sway Vulkan vs KWin Wayland A/B runner (no Gamescope).",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "Examples:\n"
            "  # Dry-run plan + synthetic table/JSON verification (no hardware touched):\n"
            "  python3 tools/odin3-compositor-compare.py --ab-panel --dry-run --hz 120\n\n"
            "  # Parse saved physical-screen fixture(s) offline:\n"
            "  python3 tools/odin3-compositor-compare.py --ab-panel --fixture run.json --json-out summary.json\n\n"
            "  # Single-command Odin 3 physical-screen A/B run (free seat0 Wayland login):\n"
            "  python3 tools/odin3-compositor-compare.py --ab-panel --root /tmp/odin3-panel --hz 120 --sway-lab on --allow-physical\n\n"
            "  # Legacy offline comparison / evidence ranking:\n"
            "  python3 tools/odin3-compositor-compare.py batch1.json batch2.json [--json | --ranking]"
        ),
    )
    parser.add_argument(
        "files",
        nargs="*",
        type=Path,
        help="输入 JSON/NDJSON 批次文件（离线对照模式必需；--ab-panel 模式下作为离线夹具解析）",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="向 stdout 输出纯机器可读 JSON 摘要",
    )
    parser.add_argument(
        "--ranking",
        action="store_true",
        help="按优先级核验证据，支持已有 JSON 摘要（离线模式）",
    )
    parser.add_argument(
        "--game",
        action="append",
        default=[],
        help="所需匿名游戏代号，可重复（仅用于 --ranking）",
    )
    parser.add_argument(
        "--margin-ms",
        type=float,
        help="试验前明确指定的时间接近范围（仅用于 --ranking）",
    )

    ab = parser.add_argument_group(
        "Physical-Screen A/B Mode (Sway Vulkan vs KWin Wayland · No Gamescope)"
    )
    ab.add_argument(
        "--ab-panel",
        action="store_true",
        help="启用 Odin 3 实屏快速 A/B 对照（仅 Sway Vulkan 与 KWin Wayland，排除 Gamescope）",
    )
    ab.add_argument(
        "--root",
        type=Path,
        help="私有 0700 暂存目录（含 Aurora、odin3-present、odin3-planes、kwin-panel.json）",
    )
    ab.add_argument(
        "--hz",
        choices=("60", "120", "both"),
        default=None,
        help="实屏目标刷新率：60、120 或 both（--ab-panel 默认 120）",
    )
    ab.add_argument(
        "--rounds",
        type=int,
        default=None,
        help="每个刷新率的配对 A/B 轮数（默认 1；>=2 时交替 AB/BA 顺序）",
    )
    ab.add_argument(
        "--sway-lab",
        choices=("stock", "on", "off"),
        default=None,
        help="Sway Vulkan wlroots 旋转试验库模式（默认 stock；启用原生横屏直出试验请用 on）",
    )
    ab.add_argument(
        "--pre-rotate",
        action="store_true",
        help="向 odin3-scanout-test.py 传递 --pre-rotate（客户端预旋转缓冲）",
    )
    ab.add_argument(
        "--rgba8",
        action="store_true",
        help="向 odin3-scanout-test.py 传递 --rgba8（要求 RGBA8888 EGL 配置）",
    )
    ab.add_argument(
        "--flips",
        action="store_true",
        help="对 Sway Vulkan 启用逐帧 DRM 翻页关联（需 --sway-lab on/off）",
    )
    ab.add_argument(
        "--allow-physical",
        action="store_true",
        help="显式允许执行实体内屏 A/B 试验（无破坏性操作，不关闭现有会话）",
    )
    ab.add_argument(
        "--dry-run",
        action="store_true",
        help="不启动合成器、不触碰 DRM/seat，输出计划命令并用夹具或内置合成样本验证 JSON/Markdown 输出",
    )
    ab.add_argument(
        "--fixture",
        action="append",
        default=[],
        type=Path,
        help="离线解析已采集的实屏夹具文件（支持原始试验 JSON、panel-report JSON 或 NDJSON，可重复）",
    )
    ab.add_argument(
        "--format",
        choices=("both", "markdown", "json"),
        default=None,
        help="--ab-panel 输出格式：both（短 Markdown 表 + JSON，默认）、markdown 或 json",
    )
    ab.add_argument(
        "--json-out",
        type=Path,
        help="将机器可读 JSON 摘要写入指定文件（--ab-panel 模式）",
    )
    ab.add_argument(
        "--md-out",
        type=Path,
        help="将短 Markdown 摘要表写入指定文件（--ab-panel 模式）",
    )
    return parser


def run_ab_mode(args, parser):
    if args.ranking or args.game or args.margin_ms is not None:
        parser.error("--ranking / --game / --margin-ms 不能与 --ab-panel 同时使用")
    hz_list = _parse_hz_arg(args.hz or "120")
    rounds = 1 if args.rounds is None else args.rounds
    if rounds < 1:
        parser.error("--rounds 必须 >= 1")
    args.rounds = rounds
    args.sway_lab = args.sway_lab or "stock"
    if args.flips and args.sway_lab == "stock":
        parser.error("--flips 需要 --sway-lab on 或 off")

    fixtures = list(args.fixture) + list(args.files)
    plan = build_ab_plan(args, hz_list)

    if fixtures:
        docs = [load_fixture(p) for p in fixtures]
        if (
            len(docs) == 1
            and isinstance(docs[0], dict)
            and docs[0].get("schema") == "odin3-ab-panel-v1"
            and isinstance(docs[0].get("arms"), list)
        ):
            summary = dict(docs[0])
            if args.dry_run:
                summary["mode"] = "dry-run"
                summary["plan"] = plan
        else:
            try:
                raw_trials, failures, brightness_restored = extract_ab_inputs(docs)
                summary = aggregate_ab_summary(
                    raw_trials,
                    failures,
                    mode="dry-run" if args.dry_run else "fixture",
                    synthetic=False,
                    brightness_restored=brightness_restored,
                    plan=plan if args.dry_run else None,
                )
            except (KeyError, TypeError, AttributeError, IndexError, ZeroDivisionError) as exc:
                raise ValueError("实屏夹具缺少必需字段或数据类型无效") from exc
    elif args.dry_run:
        raw_trials = synthetic_dry_run_trials(hz_list, args.sway_lab)
        summary = aggregate_ab_summary(
            raw_trials,
            [],
            mode="dry-run",
            synthetic=True,
            brightness_restored=True,
            plan=plan,
        )
    else:
        raw_trials, failures, brightness_restored, plan = run_live_ab(args, hz_list)
        summary = aggregate_ab_summary(
            raw_trials,
            failures,
            mode="panel",
            synthetic=False,
            brightness_restored=brightness_restored,
            plan=None,
        )

    json_text = json.dumps(summary, ensure_ascii=False, allow_nan=False, indent=2)
    md_text = render_ab_markdown(summary)

    if args.json_out is not None:
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        args.json_out.write_text(json_text + "\n", encoding="utf-8")
    if args.md_out is not None:
        args.md_out.parent.mkdir(parents=True, exist_ok=True)
        args.md_out.write_text(md_text + "\n", encoding="utf-8")

    out_fmt = args.format
    if args.json:
        out_fmt = "json"
    elif out_fmt is None:
        out_fmt = "markdown" if args.json_out is not None else "both"

    if out_fmt == "json":
        print(json_text)
    elif out_fmt == "markdown":
        print(md_text)
    else:
        print(md_text)
        print("\n## Machine-Readable JSON\n")
        print("```json")
        print(json_text)
        print("```")


def main():
    parser = build_parser()
    args = parser.parse_args()

    if args.ab_panel:
        try:
            run_ab_mode(args, parser)
        except ValueError as exc:
            parser.error(str(exc))
        return

    ab_only = (
        args.root is not None
        or args.hz is not None
        or args.rounds is not None
        or args.sway_lab is not None
        or args.pre_rotate
        or args.rgba8
        or args.flips
        or args.allow_physical
        or args.dry_run
        or bool(args.fixture)
        or args.format is not None
        or args.json_out is not None
        or args.md_out is not None
    )
    if ab_only:
        parser.error("--root/--hz/--rounds/--sway-lab/--dry-run/--fixture/--format/--json-out/--md-out 等选项仅用于 --ab-panel")
    if not args.files:
        parser.error("请提供至少一个输入 JSON 文件，或使用 --ab-panel")
    if not args.ranking and (args.game or args.margin_ms is not None):
        parser.error("--game 和 --margin-ms 仅用于 --ranking")
    try:
        if args.ranking:
            try:
                from odin3_compare.ranking import assess
            except ModuleNotFoundError as exc:
                raise ValueError("缺少候选核验模块") from exc
            try:
                result = assess(
                    [load(p) for p in args.files],
                    games=args.game,
                    margin_ms=args.margin_ms,
                )
            except (KeyError, TypeError, AttributeError, IndexError, OverflowError) as exc:
                raise ValueError("核验记录格式无效") from exc
        else:
            result = compare(load(p) for p in args.files)
        if args.json:
            print(json.dumps(result, ensure_ascii=False, allow_nan=False, indent=2))
        else:
            print(selection_report(result) if args.ranking else render(result))
    except ValueError as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    main()
