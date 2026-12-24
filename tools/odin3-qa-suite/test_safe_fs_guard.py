"""Strict unit tests for permanent QA filesystem delete safety guard (Charter §10 Rule 11)."""

import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

SUITE_DIR = Path(__file__).resolve().parent
if str(SUITE_DIR) not in sys.path:
    sys.path.insert(0, str(SUITE_DIR))

import qa_run_wrapper as wrapper
import safe_fs_guard as guard
import sandbox_apk_builder as apk
from clash_mock import p01_harness, restore_guard


class SafeFsGuardBlacklistTests(unittest.TestCase):
    def test_reexported_from_qa_run_wrapper(self):
        self.assertIs(wrapper.SafetyViolationError, guard.SafetyViolationError)
        self.assertIs(wrapper.assert_safe_delete_path, guard.assert_safe_delete_path)
        self.assertIs(wrapper.assert_no_directory_extra_cleanup, guard.assert_no_directory_extra_cleanup)
        self.assertIs(wrapper.safe_unlink, guard.safe_unlink)
        self.assertIs(wrapper.safe_rmtree, guard.safe_rmtree)
        self.assertEqual(wrapper.FORBIDDEN_DELETE_PREFIXES, guard.FORBIDDEN_DELETE_PREFIXES)

    def test_hard_rejects_all_forbidden_prefixes_and_children(self):
        forbidden_samples = (
            "/var/home/armada/Applications",
            "/var/home/armada/Applications/",
            "/var/home/armada/Applications/PeanutsNative",
            "/var/home/armada/Applications/PeanutsNative.AppImage",
            "/var/home/armada/Applications/PeanutsNative-backups",
            "/var/home/armada/Applications/PeanutsNative-backups/backup-01/data.sav",
            "/var/home/armada/Applications/Aurora",
            "/var/home/armada/Applications/Aurora/aurora",
            "/var/home/armada/Applications/.aurora-qa-fast/Aurora-Linux-aarch64/aurora.wave91",
            # Even explicit agy-test-* filenames MUST be rejected inside blacklisted roots!
            "/var/home/armada/Applications/agy-test-sneaky.apk",
            "/var/home/armada/Applications/PeanutsNative/agy-test-foo.tmp",
            # /home symlink alias & tilde expansion
            "/home/armada/Applications",
            "/home/armada/Applications/PeanutsNative",
            "/home/armada/Applications/PeanutsNative-backups",
            "/home/armada/Applications/Aurora",
            "~/Applications/PeanutsNative",
            "~armada/Applications/Aurora",
            # Steam root & children
            "/var/home/armada/.local/share/Steam",
            "/var/home/armada/.local/share/Steam/userdata/326024970/config/shortcuts.vdf",
            "/var/home/armada/.local/share/Steam/compatibilitytools.d/Luxtorpeda",
            "/var/home/armada/.local/share/Steam/agy-test-sneaky.vdf",
            "/home/armada/.local/share/Steam/steamapps/appmanifest_1281930.acf",
            # peanuts-native user data/saves
            "/var/home/armada/.local/share/peanuts-native",
            "/var/home/armada/.local/share/peanuts-native/saves/slot1.sav",
            "/var/home/armada/.local/share/peanuts-native/agy-test-sneaky.dat",
            "/home/armada/.local/share/peanuts-native/config.json",
            # Removable media / microSD
            "/run/media",
            "/run/media/armada/EG8Y7",
            "/run/media/armada/EG8Y7/steamapps/common/Game/save.bin",
            "/run/media/armada/EG8Y7/agy-test-card.tmp",
        )
        for sample in forbidden_samples:
            for is_dir in (False, True):
                with self.subTest(path=sample, is_dir=is_dir):
                    self.assertTrue(guard.is_forbidden_delete_path(sample))
                    with self.assertRaises(guard.SafetyViolationError):
                        guard.assert_safe_delete_path(sample, is_dir=is_dir)
                    with self.assertRaises(guard.SafetyViolationError):
                        guard.assert_safe_delete_path(Path(sample), is_dir=is_dir)

    def test_hard_rejects_traversal_ancestors_and_symlink_escape(self):
        traversal_and_ancestors = (
            "/",
            "/var",
            "/var/home",
            "/var/home/armada",
            "/home",
            "/home/armada",
            "/var/home/armada/.local",
            "/var/home/armada/.local/share",
            "/run",
            "/tmp/../var/home/armada/Applications/PeanutsNative",
            "/tmp/agy-run/../../var/home/armada/.local/share/Steam",
            "/tmp/agy-run/../../run/media/armada/EG8Y7",
            "/tmp/agy-run/../other",
            "/var/home/armada/./Applications/PeanutsNative-backups",
            "agy-test-relative.apk",
            "",
            "/tmp/agy-bad\x00name",
        )
        for sample in traversal_and_ancestors:
            with self.subTest(path=sample):
                with self.assertRaises(guard.SafetyViolationError):
                    guard.assert_safe_delete_path(sample, is_dir=False)
                with self.assertRaises(guard.SafetyViolationError):
                    guard.assert_safe_delete_path(sample, is_dir=True)

        # Symlink inside /tmp pointing to blacklisted directory MUST be blocked!
        with mock.patch.object(
            os.path,
            "realpath",
            return_value="/var/home/armada/Applications/PeanutsNative-backups",
        ):
            with self.assertRaises(guard.SafetyViolationError):
                guard.assert_safe_delete_path("/tmp/agy-qa-symlink-trap", is_dir=True)
            with self.assertRaises(guard.SafetyViolationError):
                guard.assert_safe_delete_path("/tmp/agy-qa-symlink-trap", is_dir=False)

        # Symlink inside /tmp escaping anywhere outside /tmp MUST be blocked!
        with mock.patch.object(
            os.path,
            "realpath",
            return_value="/var/home/armada/Documents/user-notes.txt",
        ):
            with self.assertRaises(guard.SafetyViolationError):
                guard.assert_safe_delete_path("/tmp/agy-escape-link", is_dir=False)

    def test_hard_rejects_protected_tmp_infra_paths(self):
        for infra in (
            "/tmp",
            "/tmp/",
            "/tmp/agy-qa-suite",
            "/tmp/agy-qa-suite/qa_run_wrapper.py",
            "/tmp/agy-w3-tools",
            "/tmp/agy-w3-tools/helper.py",
            "/tmp/aurora-qa-state.json",
            "/tmp/agy-qa-inhibit.pids",
        ):
            with self.subTest(path=infra):
                with self.assertRaises(guard.SafetyViolationError):
                    guard.assert_safe_delete_path(infra, is_dir=True)
                with self.assertRaises(guard.SafetyViolationError):
                    guard.assert_safe_delete_path(infra, is_dir=False)

    def test_hard_rejects_any_directory_removed_extra_cleanup(self):
        for target in (
            "/tmp/agy-qa-work",
            "/tmp/agy-qa-work/extra.tmp",
            "/var/home/armada/Applications",
            "/var/home/armada/.local/share/peanuts-native",
        ):
            with self.subTest(target=target):
                with self.assertRaises(guard.SafetyViolationError):
                    guard.assert_safe_delete_path(target, removed_extra=True)
                with self.assertRaises(guard.SafetyViolationError):
                    guard.assert_safe_delete_path(target, reason="removed_extra")
                with self.assertRaises(guard.SafetyViolationError):
                    guard.assert_safe_delete_path(target, reason="rel_not_in_orig")
                with self.assertRaises(guard.SafetyViolationError):
                    guard.assert_no_directory_extra_cleanup(target)

    def test_default_deny_arbitrary_non_tmp_paths(self):
        denied_non_tmp = (
            ("/var/home/armada/Documents/save.dat", False),
            ("/var/home/armada/.config/melonDS", True),
            ("/var/home/armada/.config/steaminrust/app-config/553420.json", False),
            ("/var/home/armada/user-file.apk", False),
            ("/var/home/armada/agy-test-dir", True),  # Directories outside /tmp NEVER allowed
            ("/etc/armada/panel.conf", False),
            ("/home/armada/homebrew/settings/loader.json", False),
        )
        for sample, is_dir in denied_non_tmp:
            with self.subTest(path=sample, is_dir=is_dir):
                with self.assertRaises(guard.SafetyViolationError):
                    guard.assert_safe_delete_path(sample, is_dir=is_dir)


class SafeFsGuardAllowlistTests(unittest.TestCase):
    def test_allows_tmp_subpaths_and_explicit_agy_test_single_file(self):
        self.assertEqual(
            guard.assert_safe_delete_path("/tmp/agy-qa-run-94", is_dir=True),
            "/tmp/agy-qa-run-94",
        )
        self.assertEqual(
            guard.assert_safe_delete_path("/tmp/agy-qa-run-94/shot.png", is_dir=False),
            "/tmp/agy-qa-run-94/shot.png",
        )
        # Explicit single agy-test-* file outside /tmp and outside all forbidden prefixes
        target = "/var/home/armada/agy-test-w94.apk"
        self.assertEqual(
            guard.assert_safe_delete_path(target, is_dir=False, created_files=[target]),
            target,
        )
        # Exact filename mismatch against created_files MUST be rejected!
        with self.assertRaises(guard.SafetyViolationError):
            guard.assert_safe_delete_path(
                "/var/home/armada/agy-test-other.apk",
                is_dir=False,
                created_files=[target],
            )
        # Directory deletion with agy-test-* outside /tmp MUST still be rejected!
        with self.assertRaises(guard.SafetyViolationError):
            guard.assert_safe_delete_path(
                "/var/home/armada/agy-test-dir",
                is_dir=True,
                created_files=["/var/home/armada/agy-test-dir"],
            )

    def test_safe_unlink_and_safe_rmtree_in_tempdir(self):
        with tempfile.TemporaryDirectory(prefix="agy-guard-ut-") as td:
            root = Path(td) / "work"
            root.mkdir()
            f = root / "agy-test-item.tmp"
            f.write_bytes(b"ok")

            # safe_unlink removes exact single file
            self.assertTrue(guard.safe_unlink(f, created_files=[f], allow_host_tempdir=True))
            self.assertFalse(f.exists())
            self.assertFalse(guard.safe_unlink(f, allow_host_tempdir=True, missing_ok=True))

            # safe_unlink refuses directory
            with self.assertRaises(guard.SafetyViolationError):
                guard.safe_unlink(root, allow_host_tempdir=True)

            # safe_rmtree removes temp dir cleanly
            self.assertTrue(guard.safe_rmtree(root, allow_host_tempdir=True))
            self.assertFalse(root.exists())


class SuiteIntegrationAndStaticGuardTests(unittest.TestCase):
    def test_clash_and_apk_modules_refuse_forbidden_paths(self):
        for forbidden in (
            "/var/home/armada/Applications",
            "/var/home/armada/Applications/PeanutsNative-backups",
            "/var/home/armada/.local/share/Steam",
            "/var/home/armada/.local/share/peanuts-native",
            "/run/media/armada/EG8Y7",
        ):
            with self.subTest(forbidden=forbidden):
                with self.assertRaises(guard.SafetyViolationError):
                    restore_guard.ByteExactRestoreGuard({"bad": forbidden})
                with self.assertRaises(guard.SafetyViolationError):
                    p01_harness.replace_settings_from_zip_bytes(forbidden, b"PK\x05\x06" + b"\x00" * 18)
                with self.assertRaises(guard.SafetyViolationError):
                    apk.cleanup_sandbox_apk(f"{forbidden}/agy-test-bad.apk")
                with self.assertRaises(guard.SafetyViolationError):
                    apk.create_sandbox_apk(f"{forbidden}/agy-test-bad.apk")

    def test_no_unguarded_removed_extra_in_qa_suite(self):
        """Static regression guard: zero files in tools/odin3-qa-suite may perform `removed_extra` cleanup."""
        for py in sorted(SUITE_DIR.rglob("*.py")):
            if py.name in ("safe_fs_guard.py", "test_safe_fs_guard.py"):
                continue
            text = py.read_text(encoding="utf-8")
            self.assertNotIn(
                "removed_extra",
                text,
                f"Forbidden directory-level 'removed_extra' logic detected in {py}",
            )


if __name__ == "__main__":
    unittest.main()
