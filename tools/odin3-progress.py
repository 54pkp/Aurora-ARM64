#!/usr/bin/env python3
"""Regenerate only the bounded acceptance summary in the Odin fork README."""

import argparse
import re
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PLAN = ROOT / "docs/odin3-game-mode.zh-CN.md"
README = ROOT / "README.md"
BEGIN = "<!-- odin3-progress:begin -->"
END = "<!-- odin3-progress:end -->"
STATES = ("实机已验证", "开发中", "未测", "缺口", "明确不支持")
MODULES = {
    "A": "构建、会话与回退",
    "W": "Wayland、直出与 HDR",
    "C": "账号、离线与中文",
    "L": "首页、游戏库与安装",
    "G": "游戏启动、叠加层与云存档",
    "I": "手柄与游戏内键盘",
    "S": "系统、性能与休眠",
    "N": "商店、社交与社区",
    "D": "Decky Loader 与界面宿主",
    "P": "插件功能与跨插件配合",
}


def parse(source):
    counts = {key: Counter() for key in (*MODULES, "B")}
    seen = set()
    for line in source.splitlines():
        line = line.lstrip()
        if not line.startswith("|"):
            continue
        cells = [x.strip() for x in line.split("|")]
        if len(cells) < 3 or not re.match(r"^[A-Za-z]+[0-9]", cells[1]):
            continue
        key = cells[1]
        status = cells[2].split(" · ")[-1]
        if (
            not re.fullmatch(r"[A-Z][0-9]{2}[a-z]?", key)
            or key in seen
            or key[0] not in counts
            or status not in STATES
            or len(cells) < 6
        ):
            raise ValueError(
                f"Unrecognized or duplicate checklist row {key} ({status})"
            )
        seen.add(key)
        # The controller block has its own row within the G section.
        module = "I" if key[0] == "G" and 7 <= int(key[1:3]) <= 11 else key[0]
        counts[module][status] += 1
    if any(not count for count in counts.values()):
        raise ValueError("An entire module is missing from the checklist")
    return counts


def summary(source):
    groups = parse(source)
    total = sum((groups[key] for key in MODULES), Counter())
    size = sum(total.values())
    verified = total[STATES[0]]
    columns = STATES if total[STATES[-1]] else STATES[:-1]
    lines = [
        BEGIN,
        "",
        f"**整体验收进度为 {verified}/{size}（{verified / size:.1%}）。** "
        f"另有 {total['开发中']} 项开发中，{total['未测']} 项待测，{total['缺口']} 项存在已知缺口。"
        + (f"明确不支持的项目有 {total[STATES[-1]]} 项。" if total[STATES[-1]] else ""),
        "",
        "| 模块 | 合计 | " + " | ".join(columns) + " |",
        "| --- |" + " ---: |" * (len(columns) + 1),
    ]

    def row(title, counts):
        numbers = [sum(counts.values()), *(counts[k] for k in columns)]
        return "| " + title + " | " + " | ".join(map(str, numbers)) + " |"

    for module, title in MODULES.items():
        lines.append(row(title, groups[module]))
    lines.extend(
        (
            row("**合计**", total),
            "",
            (
                "按[游戏模式验收清单](docs/odin3-game-mode.zh-CN.md)逐行等权统计。"
                "只有整行通过才计入分子，含明确标注的掌机隔离测试。"
                f"另列的 {sum(groups['B'].values())} 条历史基线与构建记录不参与计算。"
                "该比例衡量验证覆盖率，无法推算剩余工时或可玩游戏比例。"
            ),
            "",
            END,
        )
    )
    return "\n".join(lines)


def render(original, source):
    if original.count(BEGIN) != 1 or original.count(END) != 1:
        raise ValueError("Expected one README summary block")
    before, tail = original.split(BEGIN)
    _, after = tail.split(END)
    return before + summary(source) + after


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="fail on a stale README")
    args = parser.parse_args()
    text = README.read_text(encoding="utf8")
    refreshed = render(text, PLAN.read_text(encoding="utf8"))
    if args.check and refreshed != text:
        parser.error("README progress is stale. Run python tools/odin3-progress.py")
    if not args.check and refreshed != text:
        README.write_bytes(refreshed.encode("utf8"))
    print(refreshed.split(BEGIN)[1].strip().splitlines()[0])


if __name__ == "__main__":
    main()
