"""Isolated synthetic switch and recovery tests. No application is started."""

import errno
import os
import stat
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
from trial import run_trial, _Tree as Tree


class Trial(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="bundle-test-")
        self.addCleanup(temp.cleanup)
        self.parent = Path(temp.name).resolve(strict=True)
        self.sandbox = self.parent / "odin3-bundle-trial-UnitTest-1"

    def run_dir(self):
        (root,) = self.sandbox.iterdir()
        self.assertRegex(root.name, "^run-[0-9a-f]{16}$")
        return root

    def check_old(self, root):
        self.assertEqual(
            (root / "old/Aurora/aurora.fixture").read_bytes(),
            b"fixture old aurora.fixture\n",
        )
        self.assertEqual(
            (root / "old/Aurora/libexec/aurora-html-helper.fixture").read_bytes(),
            b"fixture old libexec/aurora-html-helper.fixture\n",
        )
        self.assertEqual((root / "profile/account.fixture").read_bytes(), b"synthetic-id\n")
        self.assertEqual((root / "profile/settings.fixture").read_bytes(), b"zh-CN\n")

    def test_all_cases_and_preserved_fixtures(self):
        report = run_trial(self.sandbox)
        self.assertEqual(report["scope"], "synthetic")
        self.assertIs(report["executed"], False)
        self.assertEqual(report["rollback"], "old")
        for key in ("old_preserved", "account_preserved", "settings_preserved",
                    "resources_released"):
            self.assertIs(report[key], True)
        self.assertEqual(
            [(row["case"], row["active"], row["result"]) for row in report["scenarios"]],
            [
                ("baseline", "old", "ready"),
                ("no-space", "old", "partial-ignored"),
                ("corrupt", "old", "rejected"),
                ("interrupted-before", "old", "pending-ignored"),
                ("interrupted-after", "old", "restored"),
                ("abnormal-exit", "old", "restored"),
                ("old-unavailable", "desktop", "desktop-fallback"),
                ("retry", "new", "confirmed"),
                ("web-unavailable", "new", "local-library"),
                ("explicit-rollback", "old", "confirmed"),
            ],
        )
        self.assertNotIn(str(self.parent), str(report))
        root = self.run_dir()
        self.check_old(root)
        self.assertEqual((root / "current").read_bytes(), b"old\n")
        self.assertEqual((root / "confirmed").read_bytes(), b"old\n")
        self.assertEqual((root / "partial/Aurora/aurora.fixture").read_bytes(), b"fixt")
        self.assertEqual((root / "damaged/Aurora/aurora.fixture").read_bytes(),
                         b"damaged fixture\n")
        self.assertEqual((root / "new/Aurora/aurora.fixture").read_bytes(),
                         b"fixture new aurora.fixture\n")
        (interrupted,) = root.glob("current.pending-*")
        self.assertEqual(interrupted.read_bytes(), b"new\n")
        if os.name == "posix":
            self.assertEqual(stat.S_IMODE(self.sandbox.stat().st_mode), 0o700)
            self.assertEqual(stat.S_IMODE(root.stat().st_mode), 0o700)
            self.assertFalse((root / "old/Aurora/aurora.fixture").stat().st_mode & 0o111)

    def test_damage_to_generated_tar_stops_before_new_version(self):
        write = Tree.write

        def corrupt(tree, path, data):
            if path.name == "new.tar.gz":
                data = data[:-1]
            write(tree, path, data)

        with mock.patch.object(Tree, "write", corrupt), self.assertRaises(ValueError):
            run_trial(self.sandbox)
        root = self.run_dir()
        self.check_old(root)
        self.assertFalse((root / "new").exists())
        self.assertEqual((root / "current").read_bytes(), b"old\n")
        self.assertEqual((root / "confirmed").read_bytes(), b"old\n")

    def test_never_reuses_directory_or_file(self):
        self.sandbox.mkdir()
        sentinel = self.sandbox / "sentinel"
        sentinel.write_bytes(b"untouched")
        other = self.parent / "odin3-bundle-trial-file"
        other.write_bytes(b"untouched")
        for path in (self.sandbox, other):
            with self.assertRaises(ValueError):
                run_trial(path)
        self.assertEqual(list(self.sandbox.iterdir()), [sentinel])
        self.assertEqual(sentinel.read_bytes(), other.read_bytes())

    def test_invalid_inputs_rejected_before_filesystem_access(self):
        invalid = [
            "odin3-bundle-trial-relative", "", None, b"bytes", "A:relative",
            "//invalid.example/share/odin3-bundle-trial-UNC",
            r"\\?\C:\odin3-bundle-trial-device", r"\\.\C:\odin3-bundle-trial-device",
            self.parent / ".." / self.sandbox.name,
            self.parent / "unsafe." / self.sandbox.name,
            self.parent / "NUL" / self.sandbox.name,
            self.parent / "stream:alternate" / self.sandbox.name,
            self.parent / "odin3-bundle-trial-", self.parent / "odin3-bundle-trial-a_b",
            self.parent / "odin3-bundle-trial-name:stream",
            self.parent / "odin3-bundle-trial-娴嬭瘯",
            self.parent / "misnamed", self.parent,
        ]
        if os.name == "posix":
            invalid.extend("/" + p + "/" + self.sandbox.name for p in ("dev", "proc", "sys"))
        with mock.patch.object(Tree, "__init__", side_effect=AssertionError("touched disk")):
            for path in invalid:
                with self.subTest(path=path), self.assertRaises(ValueError):
                    run_trial(path)

    def test_missing_parents_are_not_created(self):
        missing = self.parent / "missing"
        with self.assertRaises(ValueError):
            run_trial(missing / self.sandbox.name)
        self.assertFalse(missing.exists())

    def test_ancestor_symlink(self):
        real = self.parent / "real"
        real.mkdir()
        alias = self.parent / "alias"
        try:
            alias.symlink_to(real, target_is_directory=True)
        except (NotImplementedError, OSError):
            self.skipTest("directory symlink creation unavailable")
        with self.assertRaises(ValueError):
            run_trial(alias / self.sandbox.name)
        self.assertEqual(list(real.iterdir()), [])

    def test_ancestor_reparse_point_even_if_reported_directory(self):
        parent = self.parent / "junction"
        parent.mkdir()
        original = os.lstat

        def reparse(path, **kwargs):
            if Path(path).name == parent.name:
                return SimpleNamespace(st_mode=stat.S_IFDIR,
                                       st_file_attributes=stat.FILE_ATTRIBUTE_REPARSE_POINT)
            return original(path, **kwargs)

        with mock.patch.object(os, "lstat", reparse), self.assertRaises(ValueError):
            run_trial(parent / self.sandbox.name)
        self.assertEqual(list(parent.iterdir()), [])

    def test_atomic_create_loses_race_without_adopting_the_directory(self):
        original = os.mkdir

        def race(path, *args, **kwargs):
            if Path(path).name == self.sandbox.name:
                original(path, *args, **kwargs)
            return original(path, *args, **kwargs)

        with mock.patch.object(os, "mkdir", race), self.assertRaises(ValueError):
            run_trial(self.sandbox)
        self.assertEqual(list(self.sandbox.iterdir()), [])

    def test_same_directory_atomic_switches_only(self):
        moves = []
        replace = os.replace

        def observe(src, dst, **kwargs):
            source = self.run_dir() / src
            marker = self.run_dir() / dst
            self.assertEqual(source.parent, marker.parent)
            self.assertEqual(marker.parent, self.run_dir())
            self.assertIn(marker.name, ("current", "confirmed"))
            self.assertTrue(source.name.startswith(marker.name + ".pending-"))
            self.assertEqual(kwargs["src_dir_fd"], kwargs["dst_dir_fd"])
            before, after = marker.read_bytes(), source.read_bytes()
            self.assertEqual({before, after}, {b"old\n", b"new\n"})
            replace(src, dst, **kwargs)
            self.assertFalse(source.exists())
            self.assertEqual(marker.read_bytes(), after)
            moves.append(marker.name)

        with mock.patch.object(os, "replace", observe):
            run_trial(self.sandbox)
        self.assertEqual(moves.count("current"), 8)
        self.assertEqual(moves.count("confirmed"), 2)

    def test_failure_while_confirming_new_version_restores_old(self):
        original = os.replace

        def refuse_confirmation(src, dst, **kw):
            if Path(dst).name == "confirmed":
                raise OSError(errno.EACCES, "simulated failure")
            original(src, dst, **kw)

        with mock.patch.object(os, "replace", refuse_confirmation), self.assertRaises(ValueError):
            run_trial(self.sandbox)
        root = self.run_dir()
        self.check_old(root)
        for marker in ("current", "confirmed"):
            self.assertEqual((root / marker).read_bytes(), b"old\n")

    def test_denied_replace_keeps_old_pointer_and_bytes(self):
        refused = OSError(errno.EACCES, "private path must not leak")
        with mock.patch.object(os, "replace", side_effect=refused):
            with self.assertRaises(ValueError) as caught:
                run_trial(self.sandbox)
        self.assertNotIn("private", str(caught.exception))
        root = self.run_dir()
        self.check_old(root)
        self.assertEqual((root / "current").read_bytes(), b"old\n")
        self.assertEqual((root / "confirmed").read_bytes(), b"old\n")

    def test_real_io_error_is_not_treated_as_an_expected_scenario(self):
        write = Tree.write

        def full(tree, path, data):
            if path.name.startswith("current.pending-"):
                with mock.patch.object(os, "fsync", side_effect=OSError(errno.ENOSPC, "full")):
                    return write(tree, path, data)
            return write(tree, path, data)

        with mock.patch.object(Tree, "write", full), self.assertRaises(ValueError):
            run_trial(self.sandbox)
        root = self.run_dir()
        self.check_old(root)
        self.assertEqual((root / "current").read_bytes(), b"old\n")

    def test_bad_marker_cannot_select_a_path_or_program(self):
        read = Tree.read

        def tamper(tree, path):
            if path.name == "current":
                return b"../../outside\n"
            return read(tree, path)

        with mock.patch.object(Tree, "read", tamper), self.assertRaisesRegex(
            ValueError, "unknown trial marker"
        ):
            run_trial(self.sandbox)

    def test_profile_corruption_cannot_report_success(self):
        read = Tree.read

        def tamper(tree, path):
            if path.name == "settings.fixture":
                return b"corrupt\n"
            return read(tree, path)

        with mock.patch.object(Tree, "read", tamper), self.assertRaisesRegex(
            ValueError, "profile fixture changed"
        ):
            run_trial(self.sandbox)


if __name__ == "__main__":
    unittest.main()
