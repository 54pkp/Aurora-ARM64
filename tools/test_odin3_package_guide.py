"""Run with python3 -I -B tools/test_odin3_package_guide.py."""

import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


TOOL = Path(__file__).with_name("odin3-package-guide.py").resolve()
SHA = "0123456789abcdef" * 2 + "01234567"
ROOT = "https://github.com/54pkp/Aurora-ARM64"
EN = "README.md"
ZH = "README.zh-CN.md"


class GuideTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.out = self.root / "package guides"
        self.out.mkdir()

    def generate(self, sha=SHA, out=None, *, success=True):
        result = subprocess.run(
            [
                sys.executable, "-I", "-B", str(TOOL),
                "--sha", sha, "--out", str(out if out is not None else self.out),
            ],
            cwd=self.root, capture_output=True, timeout=10,
        )
        self.assertEqual(result.returncode, 0 if success else 2, result.stderr)
        self.assertNotIn(b"Traceback", result.stderr)

    def test_two_reproducible_utf8_files(self):
        self.generate()
        self.assertEqual({p.name for p in self.out.iterdir()}, {EN, ZH})
        other = self.root / "second"
        other.mkdir()
        self.generate(out=other)
        for name in (EN, ZH):
            raw = (self.out / name).read_bytes()
            self.assertEqual(raw, (other / name).read_bytes())
            self.assertLess(len(raw), 4096)
            self.assertTrue(raw.startswith(b"# ") and raw.endswith(b"\n"))
            self.assertNotIn(b"\r", raw)
            self.assertIn(SHA, raw.decode("utf-8"))

    def test_local_language_switch_and_pinned_online_links(self):
        self.generate()
        for name, peer, label, section in (
            (EN, ZH, "简体中文", "upstream-overview"),
            (ZH, EN, "English", "上游项目"),
        ):
            text = (self.out / name).read_text("utf-8")
            self.assertIn(f"[{label}]({peer})", text)
            self.assertNotIn("![", text)
            self.assertNotIn("<", text)
            links = re.findall(r"\]\(([^)]+)\)", text)
            blob = f"{ROOT}/blob/{SHA}/"
            self.assertCountEqual(links, [
                peer, f"{ROOT}/tree/{SHA}", blob + name, blob + name + "#" + section,
                blob + "docs/odin3-wayland.zh-CN.md",
                blob + "docs/odin3-decky-host.zh-CN.md",
            ])

    def test_preview_commands_and_runtime_notes_match(self):
        self.generate()
        for name, lang, notes in (
            (EN, "en", ("offline", "temporary preferences", "block remote artwork", "falls back")),
            (ZH, "zh-CN", ("离线", "临时设置", "停用在线封面", "没有有效选择")),
        ):
            text = (self.out / name).read_text("utf-8")
            self.assertEqual(re.findall(r"```sh\n(.*?)\n```", text, re.S), [
                "sha256sum -c Aurora-Linux-aarch64.tar.gz.sha256 &&\n"
                "tar -xzf Aurora-Linux-aarch64.tar.gz &&\ncd Aurora-Linux-aarch64",
                "./aurora --separate --demo --no-local --no-auto-login "
                f"--lang={lang} --steam-deck=window",
            ])
            for phrase in (
                "`cd Aurora`", "`./launch-aurora --no-auto-login`", "`./launch-aurora`",
                f"`./launch-aurora --lang={lang}`", "Noto Sans CJK SC", "fc-match",
                "Sway", "WebKitGTK 4.1", "4.0", "WebKitGTK 6.0", "GTK 4 Broadway",
                "SDL3", "libxkbcommon-x11.so.0", "Bubblewrap", "Decky Loader", *notes,
            ):
                self.assertIn(phrase, text)
            self.assertNotIn("sudo ", text)

    def test_invalid_sha_rejected_before_output(self):
        for sha in ("", SHA[:7], SHA + "0", "0" * 40, SHA.upper(), "g" * 40, SHA + "\n", "a" * 39 + "/"):
            with self.subTest(sha=sha):
                self.generate(sha, success=False)
                self.assertEqual(list(self.out.iterdir()), [])

    def test_missing_file_and_nonempty_destination_rejected(self):
        missing = self.root / "missing"
        self.generate(out=missing, success=False)
        self.assertFalse(missing.exists())
        existing = self.out / ZH
        existing.write_bytes(b"preserve")
        self.generate(out=existing, success=False)
        self.generate(success=False)
        self.assertEqual(list(self.out.iterdir()), [existing])
        self.assertEqual(existing.read_bytes(), b"preserve")

    def test_unrelated_file_not_accepted_as_empty_directory(self):
        sentinel = self.out / ".keep"
        sentinel.write_bytes(b"existing")
        self.generate(success=False)
        self.assertEqual(list(self.out.iterdir()), [sentinel])
        self.assertEqual(sentinel.read_bytes(), b"existing")

    def test_output_link_rejected(self):
        link = self.root / "alias"
        try:
            link.symlink_to(self.out, target_is_directory=True)
        except (OSError, NotImplementedError):
            self.skipTest("cannot create a temporary directory link on this host")
        self.generate(out=link, success=False)
        self.assertEqual(list(self.out.iterdir()), [])


if __name__ == "__main__":
    unittest.main()
