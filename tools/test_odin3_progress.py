#!/usr/bin/env python3
"""Protect the published acceptance totals and the rest of the README."""

import re
import runpy
import unittest
import xml.etree.ElementTree as ET
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

progress = runpy.run_path(str(Path(__file__).with_name("odin3-progress.py")))
parse = progress["parse"]
render = progress["render"]
begin, end = progress["BEGIN"], progress["END"]
base = f"引言\n{begin}\n旧数据\n{end}\n## Upstream\n"
sample = (
    "\n".join(
        f"| {key} | 未测 | 示例 | 证据 |"
        for key in ("A01", "W01", "C01", "L01", "G01a", "G07", "S01", "N01", "D01")
    )
    + "\n| P01a | 测试插件 · 实机已验证 | 示例 | 证据 |\n| B01 | 实机已验证 | 历史 | 证据 |"
)


sample = "## Evidence\n" + sample
sample_features = "\n".join(
    f"| {key}.01 | 示例 | 未测 | [记录](odin3-game-mode.zh-CN.md#evidence) |"
    for key in re.findall(r"^\| ([AC-Z]\d+[a-z]?) ", sample, re.M)
)


def with_feature_note(note):
    return sample_features.replace("#evidence) |", f"#evidence) · {note} |", 1)


class Progress(unittest.TestCase):
    def test_feature_inventory_and_historical_exclusions(self):
        source = progress["PLAN"].read_text(encoding="utf8")
        ledger = progress["FEATURES"].read_text(encoding="utf8")
        groups = progress["parse_features"](source, ledger)
        parents = re.findall(r"^\| ([AC-Z]\d\d[a-z]?) \|", source, re.M)
        self.assertEqual(len(parents), 118)
        self.assertEqual(set(parents), set(re.findall(r"^\| (\w+)\.\d+ ", ledger, re.M)))
        self.assertNotRegex(ledger, r"(?m)^\| B\d{2}\.")
        self.assertEqual(sum(sum(group.values()) for group in groups.values()),
                         len(re.findall(r"^\| \w+\.\d+ ", ledger, re.M)))
        anchors = {re.sub(r"[^\w -]", "", h.lower()).replace(" ", "-")
                   for h in re.findall(r"^## (.+)$", ledger, re.M)}
        for link in re.findall(r"\]\(#([^)]+)\)", ledger):
            self.assertIn(link, anchors)

    def test_feature_results_are_independent(self):
        ledger = sample_features.replace("G07.01 | 示例 | 未测", "G07.01 | 示例 | 通过")
        ledger += "\n| G07.02 | 另一操作 | 不支持 | [记录](odin3-game-mode.zh-CN.md#evidence) · 上游排除 |"
        data = render(base, sample, "zh-CN", ledger)
        self.assertIn("小功能验收通过 1/10（10.0%）", data)
        self.assertIn("整体验收进度为 1/10（10.0%）", data)
        self.assertIn("| 手柄与游戏内键盘 | 1 | 1 | 0 | 0 | 0 | 1 |", data)
        self.assertIn("| 插件功能与跨插件配合 | 1 | 0 | 0 | 0 | 1 | 0 |", data)
        self.assertEqual(data, render(data, sample, "zh-CN", ledger))
        self.assertIn("0/10 (0.0%)", render(base, sample, "en", sample_features))

    def test_feature_validation(self):
        lines = sample_features.splitlines()
        for bad in (lines[:-1], lines + lines[:1],
                    lines + [lines[0].replace(".01", ".02")]):
            with self.assertRaises(ValueError):
                progress["parse_features"](sample, "\n".join(bad))
        for old, new in (("A01.01", "B01.01"), ("A01.01", "A01.00"), ("A01.01", "A01.02"),
                         ("A01.01", "A99.01"), ("未测", "未知"),
                         ("未测", "失败"), ("未测", "受阻"), ("未测", "不支持"),
                         ("#evidence", "#missing"), ("[记录]", "")):
            with self.subTest(new=new), self.assertRaises(ValueError):
                progress["parse_features"](sample, sample_features.replace(old, new, 1))

    def test_feature_note_rejects_invalid_same_plan_anchor(self):
        for anchor in ("missing", ""):
            note = f"[history](odin3-game-mode.zh-CN.md#{anchor})"
            ledger = with_feature_note(note)
            with self.subTest(anchor=anchor), self.assertRaisesRegex(
                    ValueError, r"A01\.01.*#" + anchor):
                progress["parse_features"](sample, ledger)

    def test_feature_note_accepts_valid_same_plan_anchors_without_double_counting(self):
        ledger = with_feature_note("[history](odin3-game-mode.zh-CN.md#historical-evidence)")
        self.assertEqual(
            progress["parse_features"]("## Historical Evidence\n" + sample, ledger),
            progress["parse_features"](sample, sample_features),
        )

    def test_feature_note_ignores_other_link_destinations(self):
        ledger = with_feature_note(
            "[external](https://example.invalid/odin3-game-mode.zh-CN.md#missing) "
            "[separate report](odin3-other-report.md#missing) "
            "[whole plan](odin3-game-mode.zh-CN.md)"
        )
        self.assertEqual(
            progress["parse_features"](sample, ledger),
            progress["parse_features"](sample, sample_features),
        )

    def test_feature_rows_match_between_readmes(self):
        source = progress["PLAN"].read_text(encoding="utf8")
        ledger = progress["FEATURES"].read_text(encoding="utf8")
        def numbers(locale):
            data = render(base, source, locale, ledger)
            return [line.split("|")[2:] for line in data.splitlines()
                    if line.startswith("| ") and re.search(r"\| [0-9]+ \|", line)]
        self.assertEqual(len(numbers("en")), 2 * (len(progress["MODULES"]) + 1))
        self.assertEqual(numbers("en"), numbers("zh-CN"))

    def test_report_time_converts_both_headers_across_year_boundary(self):
        stamp = progress["stamp"]
        utc = progress["report_time"]("2026-12-31T16:02Z")
        for locale, title, date in (
            ("en", "Development preview", "31 Dec 2026, 16:02 UTC"),
            ("zh-CN", "开发预览", "2027-01-01 00:02（北京时间）"),
        ):
            suffix = " · [Links](#info)\n" + base
            original = f"**{title} · old**" + suffix
            updated = stamp(original, locale, utc)
            self.assertEqual(updated, f"**{title} · {date}**" + suffix)
            self.assertEqual(updated, stamp(updated, locale, utc))
            for malformed in (base, original + original):
                with self.assertRaises(ValueError):
                    stamp(malformed, locale, utc)
        for bad in ("2026-12-15T18:34", "2026-02-29T00:00Z", "2026-12-15T18:33+08:00"):
            with self.assertRaises(ValueError):
                progress["report_time"](bad)

    def test_as_of_checks_even_when_totals_are_unchanged(self):
        main = progress["main"]
        with TemporaryDirectory() as name:
            folder = Path(name)
            plan, en, zh = (folder / item for item in ("plan", "en", "zh"))
            plan.write_bytes(sample.encode())
            features = folder / "features"
            features.write_bytes(sample_features.encode())
            for path, title in ((en, "Development preview"), (zh, "开发预览")):
                path.write_bytes((f"**{title} · old**\n" + base).encode())
            argv = ["progress", "--as-of", "2026-12-15T11:37Z"]
            with (patch.dict(main.__globals__, README=en, README_ZH=zh, PLAN=plan, FEATURES=features),
                  patch("sys.argv", argv), redirect_stdout(StringIO()),
                  redirect_stderr(StringIO())):
                main()
                self.assertIn("11:37 UTC", en.read_text(encoding="utf8"))
                self.assertIn("19:37（北京时间）", zh.read_text(encoding="utf8"))
                argv.append("--check")
                main()
                zh.write_bytes(zh.read_bytes().replace(b"19:37", b"18:37"))
                before = (en.read_bytes(), zh.read_bytes())
                with self.assertRaises(SystemExit):
                    main()
                self.assertEqual((en.read_bytes(), zh.read_bytes()), before)

    def test_only_current_items_count(self):
        data = render(base, sample, "zh-CN")
        self.assertIn("1/10（10.0%）", data)
        self.assertIn("| **合计** | 10 | 1 | 0 | 9 | 0 |", data)
        self.assertIn("1 条历史", data)
        self.assertEqual(data, render(data, sample, "zh-CN"))
        self.assertEqual(data.split(begin)[0], "引言\n")
        self.assertEqual(data.split(end)[1], "\n## Upstream\n")

    def test_game_and_input_boundaries(self):
        groups = parse(
            sample
            + "\n    | G11b | 缺口 | 示例 | 证据 |\n| G12 | 开发中 | 示例 | 证据 |"
        )
        self.assertEqual(groups["G"], {"未测": 1, "开发中": 1})
        self.assertEqual(groups["I"], {"未测": 1, "缺口": 1})

    def test_unsupported_is_never_a_pass(self):
        data = render(base, sample + "\n| W02 | 明确不支持 | 示例 | 证据 |", "zh-CN")
        self.assertIn("1/11（9.1%）", data)
        self.assertIn("| **合计** | 11 | 1 | 0 | 9 | 0 | 1 |", data)
        self.assertIn("明确不支持的项目有 1 项", data)

    def test_reject_malformed_or_duplicate(self):
        for key in ("W01", "G01a", "G2", "g02", "G01B", "X99", "AG01", "S007"):
            with self.subTest(key=key), self.assertRaises(ValueError):
                parse(sample + f"\n| {key} | 未测 | 示例 | 证据 |")
        for table in (
            "",
            sample.replace(" | 未测 |", " | 通过 |"),
            sample.split("\n| P01a")[0],
        ):
            with self.assertRaises(ValueError):
                parse(table)

    def test_invalid_markers(self):
        for block in ("", base * 2, end + begin, begin):
            with self.assertRaises(ValueError):
                render(block, sample)

    def test_same_acceptance_totals_in_both_languages(self):
        for extra in ("", "\n| W02 | 明确不支持 | 示例 | 证据 |"):
            en = render(base, sample + extra)
            zh = render(base, sample + extra, "zh-CN")
            self.assertNotIn("合计", en)
            self.assertIn("acceptance checks passed", en)
            self.assertEqual(en, render(en, sample + extra))
            self.assertEqual("Unsupported" in en, bool(extra))
            def rows(text):
                return [row.split("|")[2:] for row in text.splitlines()
                        if row.startswith("| ") and re.search(r"\| [0-9]+ \|", row)]
            self.assertEqual(len(rows(en)), len(progress["MODULES"]) + 1)
            self.assertEqual(rows(en), rows(zh))
        with self.assertRaises(ValueError):
            render(base, sample, "unknown")

    def test_check_fails_for_either_stale_file_and_never_writes(self):
        with TemporaryDirectory() as name:
            folder = Path(name)
            plan = folder / "checklist.md"
            plan.write_bytes(sample.encode())
            features = folder / "features"
            features.write_bytes(sample_features.encode())
            main = progress["main"]
            en, zh = folder / "README.md", folder / "README.zh-CN.md"
            with patch.dict(main.__globals__, README=en, README_ZH=zh, PLAN=plan, FEATURES=features):
                for stale in (en, zh):
                    en.write_bytes(render(base, sample, ledger=sample_features).encode())
                    zh.write_bytes(render(base, sample, "zh-CN", sample_features).encode())
                    stale.write_bytes(base.encode())
                    before = (en.read_bytes(), zh.read_bytes())
                    with (self.subTest(stale=stale.name),
                          patch("sys.argv", ["progress", "--check"]),
                          redirect_stdout(StringIO()), redirect_stderr(StringIO()) as err,
                          self.assertRaises(SystemExit) as result):
                        main()
                    self.assertEqual(result.exception.code, 2)
                    self.assertIn(stale.name, err.getvalue())
                    self.assertEqual((en.read_bytes(), zh.read_bytes()), before)
                    with patch("sys.argv", ["progress"]), redirect_stdout(StringIO()):
                        main()
                    self.assertEqual(en.read_bytes(), render(base, sample, ledger=sample_features).encode())
                    self.assertEqual(zh.read_bytes(), render(base, sample, "zh-CN", sample_features).encode())

    def test_missing_marker_does_not_cause_a_partial_update(self):
        with TemporaryDirectory() as name:
            folder = Path(name)
            en, zh, plan = (folder / n for n in ("README.md", "README.zh-CN.md", "plan.md"))
            en.write_bytes(base.encode())
            zh.write_bytes(b"unmarked")
            plan.write_bytes(sample.encode())
            features = folder / "features"
            features.write_bytes(sample_features.encode())
            main = progress["main"]
            with (patch.dict(main.__globals__, README=en, README_ZH=zh, PLAN=plan, FEATURES=features),
                  patch("sys.argv", ["progress"]), redirect_stdout(StringIO()),
                  self.assertRaises(ValueError)):
                main()
            self.assertEqual(en.read_bytes(), base.encode())
            self.assertEqual(zh.read_bytes(), b"unmarked")

    def test_readme_language_links_and_local_assets(self):
        root = progress["ROOT"]
        pages = [progress["README"], progress["README_ZH"]]
        targets = []
        for page, peer, caption in ((pages[0], pages[1], "简体中文"), (pages[1], pages[0], "English")):
            text = page.read_text(encoding="utf-8")
            header = text.split("\n# ", 1)[0]
            self.assertIn(f'href="{peer.name}"', header)
            self.assertIn(f'alt="{caption}"', header)
            switch = re.search(r'src="(docs/media/readme-[^"]+\.svg)"', header)
            self.assertIsNotNone(switch)
            svg = ET.parse(root / switch[1]).getroot()
            self.assertEqual(svg.tag, "{http://www.w3.org/2000/svg}svg")
            self.assertIn(caption, "".join(svg.itertext()))
            anchors = {re.sub(r"[^\w -]", "", title.lower()).replace(" ", "-")
                       for title in re.findall(r"^#+ +(.+)$", text, re.MULTILINE)}
            links = re.findall(r'(?:\]\(|(?:href|src)=")([^"\s)]+)', text)
            self.assertGreater(len(links), 20)
            for target in links:
                if target.startswith("#"):
                    self.assertIn(target[1:], anchors)
                elif "://" not in target:
                    path = target.partition("#")[0]
                    self.assertTrue((root / path).is_file(), path)
            targets.append(set(t for t in links if not t.startswith("#") and t != peer.name and t != switch[1]))
        # Both languages should link to the same upstream sources and evidence.
        self.assertEqual(targets[0], targets[1])


if __name__ == "__main__":
    unittest.main()
