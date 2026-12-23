#!/usr/bin/env python3
"""Publish the bilingual acceptance summary and optionally set its reporting time."""

import argparse
import re
from collections import Counter
from datetime import datetime, timedelta
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PLAN = ROOT / "docs/odin3-game-mode.zh-CN.md"
README = ROOT / "README.md"
README_ZH = ROOT / "README.zh-CN.md"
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
EN_MODULES = {
    "A": "Builds, sessions and rollback",
    "W": "Wayland, direct scanout and HDR",
    "C": "Accounts, offline mode and Chinese support",
    "L": "Home, library and installation",
    "G": "Game launch, overlay and cloud saves",
    "I": "Controllers and in-game keyboard",
    "S": "System controls, performance and suspend",
    "N": "Store, social features and community",
    "D": "Decky Loader and plugin UI host",
    "P": "Plugin features and interoperability",
}
EN_STATES = dict(zip(STATES, ("Verified", "In development", "Untested", "Known gaps", "Unsupported")))


FEATURES = ROOT / "docs/odin3-features.zh-CN.md"
FEATURE_STATES = ("通过", "失败", "受阻", "未测", "不支持")


def module_for(key):
    return "I" if key[0] == "G" and 7 <= int(key[1:3]) <= 11 else key[0]


def parse_features(source, ledger):
    parents = set(re.findall(r"^\s*\|\s*([AC-Z]\d{2}[a-z]?)\s*\|", source, re.M))
    anchors = {re.sub(r"[^\w -]", "", s.lower()).replace(" ", "-")
               for s in re.findall(r"^## (.+)$", source, re.M)}
    groups = {key: Counter() for key in MODULES}
    seen, labels, covered = set(), set(), Counter()
    for number, line in enumerate(ledger.splitlines(), 1):
        line = line.strip()
        if not line.startswith("|") or line.startswith(("| 功能编号 |", "| --- |")):
            continue
        fields = [x.strip() for x in line.strip("|").split("|")]
        if len(fields) != 4 or not line.endswith("|"):
            raise ValueError(f"Malformed feature row at line {number}")
        key, label, status, reference = fields
        parent, _, suffix = key.partition(".")
        if (parent not in parents or not re.fullmatch(r"[0-9]{2,}", suffix)
                or suffix != f"{int(suffix):02d}" or not int(suffix)
                or key in seen or not label or (parent, label) in labels
                or status not in FEATURE_STATES):
            raise ValueError(f"Invalid or duplicate feature at line {number}: {key}")
        link = re.fullmatch(r"\[[^\]]+\]\(odin3-game-mode\.zh-CN\.md#([^)]+)\)(?: · (.+))?", reference)
        if not link or link[1] not in anchors or (
                status in ("失败", "受阻", "不支持") and not link[2]):
            raise ValueError(f"Invalid feature evidence or missing reason: {key}")
        # Keep historical references to this checklist valid without checking other documents.
        for anchor in re.findall(
                r"\[[^\]]+\]\((?:\./)?odin3-game-mode\.zh-CN\.md#([^)]*)\)", link[2] or ""):
            if anchor not in anchors:
                raise ValueError(f"Invalid feature note anchor at line {number}: {key} #{anchor}")
        seen.add(key)
        labels.add((parent, label))
        covered[parent] += 1
        groups[module_for(parent)][status] += 1
    if parents != set(covered):
        raise ValueError(f"Missing feature breakdown: {sorted(parents - set(covered))}")
    for parent, count in covered.items():
        if any(f"{parent}.{i:02d}" not in seen for i in range(1, count + 1)):
            raise ValueError(f"Gap in feature numbering: {parent}")
    return groups


def feature_summary(source, ledger, locale):
    groups = parse_features(source, ledger)
    totals = sum(groups.values(), Counter())
    passed, failed, blocked, pending, excluded = (totals[k] for k in FEATURE_STATES)
    scope = passed + failed + blocked + pending
    if not scope:
        raise ValueError("No in-scope features")
    en = locale == "en"
    names = EN_MODULES if en else MODULES
    headings = (["Module", "In scope", "Passed", "Failed", "Blocked", "Untested", "Excluded"]
                if en else ["模块", "计入范围", "通过", "失败", "受阻", "未测", "排除"])
    if en:
        intro = (f"**Feature checks passed: {passed}/{scope} ({passed / scope:.1%}).** "
                 f"{failed} failed, {blocked} blocked, {pending} untested. "
                 f"{excluded} unsupported checks are excluded.")
        note = ("[Feature evidence](docs/odin3-features.zh-CN.md) tracks the latest documented "
                "result across builds. Each in-scope check counts once. A saved setting and "
                "its effect in a running game are separate checks. Scenario verdicts remain independent.")
    else:
        intro = (f"**小功能验收通过 {passed}/{scope}（{passed / scope:.1%}）。** "
                 f"{failed} 项失败，{blocked} 项受阻，{pending} 项未测。另有 {excluded} 项明确不支持，单独列出。")
        note = ("[逐项证据](docs/odin3-features.zh-CN.md)按历次构建的最新已知结果回填。"
                "范围内每项等权，设置保存与游戏内生效分别计数。原场景结论独立保留。")

    def row(label, counts):
        values = [counts[k] for k in FEATURE_STATES]
        return "| " + label + " | " + " | ".join(map(str, [sum(values[:-1]), *values])) + " |"

    lines = [("### Feature acceptance" if en else "### 小功能验收"), "", intro, "", "| " + " | ".join(headings) + " |", "| --- |" + " ---: |" * 6]
    lines.extend(row(names[key], groups[key]) for key in MODULES)
    lines.extend([row("**Total**" if en else "**合计**", totals), "", note, "",
                  "### Scenario acceptance" if en else "### 完整场景验收", ""])
    return lines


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
        module = module_for(key)
        counts[module][status] += 1
    if any(not count for count in counts.values()):
        raise ValueError("An entire module is missing from the checklist")
    return counts


def summary(source, locale="en", ledger=None):
    if locale not in ("en", "zh-CN"):
        raise ValueError(f"Unsupported README language {locale}")
    groups = parse(source)
    total = sum((groups[key] for key in MODULES), Counter())
    size = sum(total.values())
    verified = total[STATES[0]]
    columns = STATES if total[STATES[-1]] else STATES[:-1]
    baselines = sum(groups["B"].values())
    if locale == "en":
        intro = (
            f"**{verified}/{size} acceptance checks passed ({verified / size:.1%}).** "
            f"{total['开发中']} in development, {total['未测']} untested and "
            f"{total['缺口']} with known gaps."
        )
        if total[STATES[-1]]:
            intro += f" Unsupported items total {total[STATES[-1]]}."
        labels = ["Module", "Total", *(EN_STATES[key] for key in columns)]
        names = EN_MODULES
        note = (
            "Each row of the [acceptance checklist](docs/odin3-game-mode.zh-CN.md) "
            "has equal weight. This retains the original verdict for each scenario, including "
            "isolated device tests where specified. "
            f"The {baselines} historical baselines and build records are excluded. "
            "This percentage measures verification coverage. It cannot predict the "
            "remaining work or the share of games that will run."
        )
    else:
        intro = (
            f"**整体验收进度为 {verified}/{size}（{verified / size:.1%}）。** "
            f"另有 {total['开发中']} 项开发中，{total['未测']} 项待测，{total['缺口']} 项存在已知缺口。"
        )
        if total[STATES[-1]]:
            intro += f"明确不支持的项目有 {total[STATES[-1]]} 项。"
        labels = ["模块", "合计", *columns]
        names = MODULES
        note = (
            "按[游戏模式验收清单](docs/odin3-game-mode.zh-CN.md)逐行等权统计。"
            "按原场景的验收范围和状态计数，含明确标注的掌机隔离测试。"
            f"另列的 {baselines} 条历史基线与构建记录不参与计算。"
            "该比例衡量验证覆盖率，无法推算剩余工时或可玩游戏比例。"
        )

    def row(title, counts):
        numbers = [sum(counts.values()), *(counts[k] for k in columns)]
        return "| " + title + " | " + " | ".join(map(str, numbers)) + " |"

    lines = [
        BEGIN,
        "",
        *(feature_summary(source, ledger, locale) if ledger is not None else []),
        intro,
        "",
        "| " + " | ".join(labels) + " |",
        "| --- |" + " ---: |" * (len(labels) - 1),
    ]
    lines.extend(row(names[key], groups[key]) for key in MODULES)
    lines.extend((row(f"**{labels[1]}**", total), "", note, "", END))
    return "\n".join(lines)


def render(original, source, locale="en", ledger=None):
    if original.count(BEGIN) != 1 or original.count(END) != 1:
        raise ValueError("Expected one README summary block")
    before, tail = original.split(BEGIN)
    _, after = tail.split(END)
    return before + summary(source, locale, ledger) + after


# Use English month names independently of the publisher's system locale.
MONTHS = "Jan Feb Mar Apr May Jun Jul Aug Sep Oct Nov Dec".split()
PREVIEW = {"en": "Development preview", "zh-CN": "开发预览"}


def report_time(value):
    if not re.fullmatch(r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}Z", value):
        raise ValueError("Expected a UTC minute in YYYY-MM-DDTHH:MMZ format")
    return datetime.strptime(value, "%Y-%m-%dT%H:%MZ")


def stamp(text, locale, utc):
    prefix = f"**{PREVIEW[locale]} · "
    if locale == "en":
        label = f"{utc.day} {MONTHS[utc.month - 1]} {utc.year}, {utc:%H:%M} UTC"
    else:
        label = f"{utc + timedelta(hours=8):%Y-%m-%d %H:%M}（北京时间）"
    pattern = "^" + re.escape(prefix) + r"[^*\n]+\*\*"
    result, count = re.subn(pattern, f"{prefix}{label}**", text, flags=re.MULTILINE)
    if count != 1:
        raise ValueError(f"Expected one {locale} preview timestamp")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="fail if either README is stale")
    parser.add_argument("--as-of", type=report_time, metavar="YYYY-MM-DDTHH:MMZ",
                        help="publish or check the same UTC minute in both page headers")
    args = parser.parse_args()
    source = PLAN.read_text(encoding="utf8")
    ledger = FEATURES.read_text(encoding="utf8")
    changes = {}
    # Validate both blocks before modifying either file.
    for locale, path in (("en", README), ("zh-CN", README_ZH)):
        text = path.read_text(encoding="utf8")
        refreshed = render(text, source, locale, ledger)
        if args.as_of is not None:
            refreshed = stamp(refreshed, locale, args.as_of)
        if refreshed != text:
            changes[path] = refreshed
        for line in refreshed.split(BEGIN)[1].split(END)[0].splitlines():
            if line.startswith("**"):
                print(path.name, line)
    if args.check and changes:
        stale = ", ".join(path.name for path in changes)
        option = f" --as-of {args.as_of:%Y-%m-%dT%H:%MZ}" if args.as_of else ""
        parser.error(f"Stale progress in {stale}. Run python tools/odin3-progress.py{option}")
    if not args.check:
        for path, data in changes.items():
            path.write_bytes(data.encode("utf8"))


if __name__ == "__main__":
    main()
