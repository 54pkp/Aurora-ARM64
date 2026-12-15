#!/usr/bin/env python3
"""Protect the published acceptance totals and the rest of the README."""

import re
import runpy
import unittest
from contextlib import redirect_stderr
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


class Progress(unittest.TestCase):
    def test_only_current_items_count(self):
        data = render(base, sample)
        self.assertIn("1/10（10.0%）", data)
        self.assertIn("| **合计** | 10 | 1 | 0 | 9 | 0 |", data)
        self.assertIn("1 条历史", data)
        self.assertEqual(data, render(data, sample))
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
        data = render(base, sample + "\n| W02 | 明确不支持 | 示例 | 证据 |")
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

    def test_check_fails_without_writing(self):
        with TemporaryDirectory() as name:
            readme = Path(name) / "README.md"
            plan = Path(name) / "checklist.md"
            readme.write_bytes(base.encode())
            plan.write_bytes(sample.encode())
            main = progress["main"]
            with (
                patch.dict(main.__globals__, README=readme, PLAN=plan),
                patch("sys.argv", ["progress", "--check"]),redirect_stderr(StringIO()),
                self.assertRaises(SystemExit) as result,
            ):
                main()
            self.assertEqual(result.exception.code, 2)
            self.assertEqual(readme.read_bytes(), base.encode())

    def test_odin_fork_links(self):
        root = progress["ROOT"]
        fork = (
            progress["README"]
            .read_text(encoding="utf-8")
            .split("## Upstream overview", 1)[0]
        )
        targets = re.findall(r"\]\(([^ )#]+)(?:#[^)]*)?\)", fork)
        for target in targets:
            if "://" not in target:
                self.assertTrue((root / target).is_file(), target)


if __name__ == "__main__":
    unittest.main()
