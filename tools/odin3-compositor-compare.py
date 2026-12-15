#!/usr/bin/env python3
"""离线对照 Odin 3 内屏和隔离测量，输出中文 Markdown 或 JSON。"""

import argparse
import json
import sys
from pathlib import Path

from odin3_compare import compare, render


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
    gaps = dict(full_suite="完整功能", hdr="HDR", controller="手柄", menu="菜单",
                plugins="插件", effects="增强", fallback="回退", per_game_scanout="逐游戏直出",
                physical_path="实体扫描路径", matched_setup="同条件核验")
    lines = ["# 候选证据核验", "",
             f"失败 {result['failed_runs']} 轮，指定游戏 {result['required_games']} 项。"
             "仅作同条件选择，未评总冠军。虚拟反馈和提交等待不能替代实屏输入延迟。",
             "先核验完整功能、HDR 和逐游戏原生直出，再比较实屏计时。只有预设范围内接近时才比较整机能耗。"
             "汇总报告缺少执行顺序，无法据此核实三轮配对。破折号表示未知或无单一选择。", "",
             "| 批次/组 | 输出 Hz | 缓冲方向 | RGBA 位深 | 候选 | 配对轮 | 核验结果 | 条件性选择 |",
             "| --- | --- | --- | --- | --- | --- | --- | --- |"]

    def fmt(x):
        return "—" if x is None else str(x)

    for c in result["cases"]:
        rgba = "/".join(map(fmt, c["rgb_bits"] + [c["alpha_bits"]])) if c["rgb_bits"] else "—"
        reason = status[c["status"]]
        if c["status"] == "evidence_missing":
            reason += "（" + "、".join(gaps[k] for k in c["gaps"]) + "）"
        direction = {0: "原向", 1: "预旋转 90°", 3: "预旋转 270°"}.get(c["wl_transform"])
        fields = [f"{c['source']}/{c['group']}", c["output_hz"], direction, rgba,
                  "、".join(c["candidates"]), c["paired_rounds"], reason, c["choice"]]
        lines.append("| " + " | ".join(map(fmt, fields)) + " |")
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("files", nargs="+", type=Path, help="每个文件为独立批次")
    parser.add_argument("--json", action="store_true", help="输出结构化摘要")
    parser.add_argument("--ranking", action="store_true", help="按优先级核验证据，支持已有 JSON 摘要")
    parser.add_argument("--game", action="append", default=[], help="所需匿名游戏代号，可重复")
    parser.add_argument("--margin-ms", type=float, help="试验前明确指定的时间接近范围")
    args = parser.parse_args()
    if not args.ranking and (args.game or args.margin_ms is not None):
        parser.error("--game 和 --margin-ms 仅用于 --ranking")
    try:
        if args.ranking:
            try:
                from odin3_compare.ranking import assess
            except ModuleNotFoundError as exc:
                raise ValueError("缺少候选核验模块") from exc
            try:
                result = assess([load(p) for p in args.files], games=args.game, margin_ms=args.margin_ms)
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
