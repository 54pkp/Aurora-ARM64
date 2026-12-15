"""Offline discovery and read-only binding checks for both supported layouts."""

import importlib.util
import io
import shutil
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch


RUNNER = "odin3-virtual-candidates.py"
CANDIDATES = (RUNNER, "virtual_analysis.py", "timing.py", "stages.py")
PROBE = "odin3-wayland-probe.py"
MATRIX = "odin3-wayland-matrix.py"
PAIR = (PROBE, MATRIX)
SPEC = importlib.util.spec_from_file_location("candidate_layout", Path(__file__).with_name(RUNNER))
runner = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(runner)


def files(folder, names):
    folder.mkdir(parents=True, exist_ok=True)
    for name in names:
        (folder / name).touch()


class LayoutTests(unittest.TestCase):
    def setUp(self):
        workspace = tempfile.TemporaryDirectory()
        self.addCleanup(workspace.cleanup)
        self.root = Path(workspace.name).resolve()
        self.tools = self.root / "tools"
        self.here = self.tools / "odin3-virtual-candidates"
        files(self.here, CANDIDATES)

    def check_outer(self, here, expected):
        args = SimpleNamespace(name="wayfire", test="present")
        answer = SimpleNamespace(
            returncode=0, stdout=b'{"name":"wayfire","test":"present","scope":"virtual"}'
        )
        with patch.object(runner, "HERE", here), patch.object(
            runner.runpy, "run_path", return_value={}
        ) as load, patch.object(runner, "command", return_value=["stub"]) as command, patch.object(
            runner.subprocess, "run", return_value=answer
        ) as run, redirect_stdout(io.StringIO()):
            if expected is None:
                with self.assertRaises(runner.Failure):
                    runner.outer(args)
                load.assert_not_called()
                command.assert_not_called()
                run.assert_not_called()
            else:
                self.assertEqual(runner.outer(args), 0)
                load.assert_called_once_with(str(expected / PROBE))
                command.assert_called_once_with(args, expected, load.return_value)
                self.assertEqual(run.call_args.args[0], command.return_value)

    def test_repository_layout_uses_parent_pair(self):
        files(self.tools, PAIR)
        self.assertEqual(runner.resolve_tools(self.here), self.tools)
        self.check_outer(self.here, self.tools)

    def test_six_files_in_an_arbitrary_directory(self):
        flat = self.root / "staged release"
        files(flat, CANDIDATES + PAIR)
        self.assertEqual(runner.resolve_tools(flat), flat)
        self.check_outer(flat, flat)

    def test_actual_six_scripts_bind_to_the_same_sandbox_paths(self):
        source = runner.HERE
        shared = runner.resolve_tools(source)
        flat = self.root / "flat scripts"
        flat.mkdir()
        for name in CANDIDATES + PAIR:
            shutil.copyfile((source if name in CANDIDATES else shared) / name, flat / name)
        self.assertEqual(len(list(flat.iterdir())), 6)

        package = self.root / "package"
        files(package / "fedora/usr/bin", ("wayfire",))
        files(package, ("odin3-present",))
        destinations = {
            RUNNER: "/candidate.py", PROBE: "/probe.py", MATRIX: "/matrix.py",
            "virtual_analysis.py": "/virtual_analysis.py",
            "timing.py": "/timing.py", "stages.py": "/stages.py",
        }
        for folder in (source, flat):
            with self.subTest(folder=folder.name):
                spec = importlib.util.spec_from_file_location("isolated_runner", folder / RUNNER)
                entry = importlib.util.module_from_spec(spec)
                spec.loader.exec_module(entry)
                args = entry.parse([str(package), "wayfire", "present", "--hz", "120"])
                tools = entry.resolve_tools(entry.HERE)
                with patch.object(entry.os, "access", return_value=True):
                    cmd = entry.command(args, tools, {"isolation": lambda: ["bwrap"]})
                bindings = {cmd[i + 2]: Path(cmd[i + 1])
                            for i, item in enumerate(cmd) if item == "--ro-bind"}
                for name, destination in destinations.items():
                    expected = folder if name in CANDIDATES or folder == flat else shared
                    self.assertEqual(bindings[destination], expected / name)
                self.assertEqual(cmd[-4:], ["wayfire", "present", "--hz", "120"])

    def test_complete_siblings_win_over_parent(self):
        files(self.tools, PAIR)
        files(self.here, PAIR)
        self.assertEqual(runner.resolve_tools(self.here), self.here)
        self.check_outer(self.here, self.here)

    def test_partial_siblings_never_mix_with_parent(self):
        files(self.tools, PAIR)
        for name in PAIR:
            with self.subTest(name=name):
                (self.here / name).touch()
                with self.assertRaises(runner.Failure):
                    runner.resolve_tools(self.here)
                self.check_outer(self.here, None)
                (self.here / name).unlink()

    def test_missing_or_incomplete_parent(self):
        with self.assertRaises(runner.Failure):
            runner.resolve_tools(self.here)
        for name in PAIR:
            with self.subTest(name=name):
                (self.tools / name).touch()
                with self.assertRaises(runner.Failure):
                    runner.resolve_tools(self.here)
                (self.tools / name).unlink()

    def test_parent_lookup_requires_exact_directory_name(self):
        files(self.tools, PAIR)
        for name in ("other", "odin3-virtual-candidates-copy", "virtual-candidates"):
            with self.subTest(name=name):
                wrong = self.tools / name
                files(wrong, CANDIDATES)
                with self.assertRaises(runner.Failure):
                    runner.resolve_tools(wrong)

    def test_directory_is_not_a_script(self):
        files(self.tools, PAIR)
        (self.here / MATRIX).mkdir()
        (self.here / PROBE).touch()
        with self.assertRaises(runner.Failure):
            runner.resolve_tools(self.here)

    def test_links_in_either_pair_are_rejected(self):
        for folder in (self.tools, self.here):
            for name in PAIR:
                with self.subTest(folder=folder.name, name=name):
                    files(self.tools, PAIR)
                    files(folder, PAIR)
                    link = folder / name
                    link.unlink()
                    target = self.root / "regular.py"
                    target.touch()
                    self.make_link(link, target)
                    with self.assertRaises(runner.Failure):
                        runner.resolve_tools(self.here)
                    link.unlink()

    def test_dangling_sibling_does_not_enable_fallback(self):
        files(self.tools, PAIR)
        for name in PAIR:
            with self.subTest(name=name):
                link = self.here / name
                self.make_link(link, self.root / "missing.py")
                self.check_outer(self.here, None)
                link.unlink()

    def test_invalid_script_directory(self):
        files(self.tools, PAIR)
        for path in (self.here / PROBE, self.here / RUNNER, self.here / ".." / self.here.name):
            with self.subTest(path=path), self.assertRaises(runner.Failure):
                runner.resolve_tools(path)

    def test_linked_script_directory(self):
        files(self.here, PAIR)
        link = self.root / "alias"
        self.make_link(link, self.here)
        with self.assertRaises(runner.Failure):
            runner.resolve_tools(link)

    def test_lookup_error_does_not_enable_fallback(self):
        files(self.tools, PAIR)
        with patch.object(Path, "lstat", side_effect=PermissionError):
            with self.assertRaises(runner.Failure):
                runner.resolve_tools(self.here)

    def make_link(self, path, target):
        try:
            path.symlink_to(target, target_is_directory=target.is_dir())
        except (NotImplementedError, PermissionError):
            self.skipTest("Symbolic links are unavailable")
        except OSError as exc:
            if getattr(exc, "winerror", None) != 1314:
                raise
            self.skipTest("Creating symbolic links requires a Windows privilege")


if __name__ == "__main__":
    unittest.main()
