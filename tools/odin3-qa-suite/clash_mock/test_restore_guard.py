"""Unit tests for 100% byte-exact opaque snapshot and restoration guard."""
import os
from pathlib import Path
import tempfile
import types
import unittest
from unittest import mock

from redaction import assert_redacted
from restore_guard import (
    ByteExactRestoreGuard,
    RestoreVerificationError,
    snapshot_target,
)


class RestoreGuardTest(unittest.TestCase):
    def test_directory_full_mutation_and_byte_exact_restore(self):
        with tempfile.TemporaryDirectory(prefix="agy-rg-") as tmp:
            root = Path(tmp) / "settings"
            subs = root / "subscriptions"
            empty_dir = root / "empty_keep"
            subs.mkdir(parents=True)
            empty_dir.mkdir()
            orig_cfg = b'{"current":"user-sub","secret":"CANARY-SECRET-001"}\n'
            orig_sub = b"mode: rule\n# CANARY-SUB-BODY-001\nrules:\n  - MATCH,DIRECT\n"
            (root / "config.json").write_bytes(orig_cfg)
            (subs / "CANARY-PROVIDER-NAME.yaml").write_bytes(orig_sub)
            (root / "readonly.dat").write_bytes(b"\x00\x01\x02\xffbinary")

            before = snapshot_target(root)
            with ByteExactRestoreGuard({"settings": root}, backup_parent=Path(tmp) / "bak") as guard:
                backup_path = guard._backup_root
                self.assertIsNotNone(backup_path)
                self.assertTrue(backup_path.exists())

                # Mutate existing, delete existing, add agy-test files, swap file/dir types.
                (root / "config.json").write_bytes(b'{"current":"agy-test-sub-1"}\n')
                (subs / "CANARY-PROVIDER-NAME.yaml").unlink()
                (subs / "agy-test-sub-1.yaml").write_bytes(b"mode: rule\n")
                (root / "extra_dir" / "nested").mkdir(parents=True)
                (root / "extra_dir" / "nested" / "junk.tmp").write_bytes(b"junk")
                (root / "readonly.dat").unlink()
                (root / "readonly.dat").mkdir()
                (root / "readonly.dat" / "inside.txt").write_bytes(b"dir-replaced-file")
                empty_dir.rmdir()
                empty_dir.write_bytes(b"file-replaced-dir")

                self.assertFalse(guard.verify_unchanged("settings"))

            # Post-exit: 100% byte-exact restoration and backup cleaned up!
            self.assertFalse(backup_path.exists())
            self.assertEqual((root / "config.json").read_bytes(), orig_cfg)
            self.assertEqual((subs / "CANARY-PROVIDER-NAME.yaml").read_bytes(), orig_sub)
            self.assertEqual((root / "readonly.dat").read_bytes(), b"\x00\x01\x02\xffbinary")
            self.assertTrue(empty_dir.is_dir())
            self.assertFalse((subs / "agy-test-sub-1.yaml").exists())
            self.assertFalse((root / "extra_dir").exists())
            after = snapshot_target(root)
            self.assertEqual(after.tree_sha256, before.tree_sha256)
            self.assertEqual(after.file_count, before.file_count)
            self.assertEqual(after.total_bytes, before.total_bytes)

            # Public receipt must leak ZERO private filenames or secret contents.
            receipt = guard.public_receipt()
            self.assertTrue(receipt["restored"])
            self.assertTrue(receipt["all_byte_exact"])
            assert_redacted(
                receipt,
                extra_forbidden=("CANARY-SECRET-001", "CANARY-SUB-BODY-001", "CANARY-PROVIDER-NAME"),
            )

    def test_restores_on_exception_and_removes_initially_absent_targets(self):
        with tempfile.TemporaryDirectory(prefix="agy-rg-exc-") as tmp:
            existing = Path(tmp) / "running_config.yaml"
            absent_file = Path(tmp) / "created_during_test.yaml"
            absent_dir = Path(tmp) / "created_dir"
            orig_bytes = b"original-running-config-bytes\n"
            existing.write_bytes(orig_bytes)

            with self.assertRaisesRegex(RuntimeError, "simulated ui abort"):
                with ByteExactRestoreGuard(
                    {"running": existing, "absent_file": absent_file, "absent_dir": absent_dir}
                ) as guard:
                    existing.write_bytes(b"mutated-bytes")
                    absent_file.write_bytes(b"should-be-removed")
                    absent_dir.mkdir()
                    (absent_dir / "temp.txt").write_bytes(b"temp")
                    raise RuntimeError("simulated ui abort")

            self.assertEqual(existing.read_bytes(), orig_bytes)
            self.assertFalse(absent_file.exists())
            self.assertFalse(absent_dir.exists())
            self.assertTrue(guard.public_receipt()["all_byte_exact"])

    def test_geo_update_verify_and_byte_exact_restore(self):
        with tempfile.TemporaryDirectory(prefix="agy-rg-geo-") as tmp:
            runtime = Path(tmp) / "runtime"
            runtime.mkdir()
            orig_geo = {
                "GeoIP.metadb": b"ORIG-GEOIP-METADB-V1",
                "ASN.mmdb": b"ORIG-ASN-MMDB-V1",
                "GeoIP.dat": b"ORIG-GEOIP-DAT-V1",
                "GeoSite.dat": b"ORIG-GEOSITE-DAT-V1",
                "BundleMRS.7z": b"ORIG-BUNDLE-V1",
            }
            for name, content in orig_geo.items():
                (runtime / name).write_bytes(content)

            with ByteExactRestoreGuard({"runtime": runtime}) as guard:
                for name in orig_geo:
                    (runtime / name).write_bytes(b"UPDATED-GEO-V2-" + name.encode("ascii"))
                geo_receipt = guard.verify_geo_files_updated("runtime")
                self.assertEqual(geo_receipt["geo_files_present"], 5)
                self.assertEqual(geo_receipt["geo_files_non_empty"], 5)
                self.assertTrue(geo_receipt["all_present_non_empty"])
                self.assertEqual(geo_receipt["changed_or_added_count"], 5)
                assert_redacted(geo_receipt)

            for name, content in orig_geo.items():
                self.assertEqual((runtime / name).read_bytes(), content)
            self.assertTrue(guard.public_receipt()["all_byte_exact"])

    def test_refuses_symlink_target_and_does_not_follow_injected_symlink(self):
        with tempfile.TemporaryDirectory(prefix="agy-rg-link-") as tmp:
            root = Path(tmp) / "target"
            outside = Path(tmp) / "outside.txt"
            root.mkdir()
            outside.write_bytes(b"DO-NOT-TOUCH-OUTSIDE")
            (root / "base.txt").write_bytes(b"base")

            # Test symlink target root refusal (use Windows reparse-bit fallback if symlinks need admin).
            link_target = Path(tmp) / "symlink_root"
            try:
                link_target.symlink_to(root, target_is_directory=True)
            except OSError:
                self.assertEqual(os.name, "nt")
                info = types.SimpleNamespace(st_mode=root.stat().st_mode, st_file_attributes=0x400)
                with mock.patch.object(Path, "lstat", return_value=info):
                    with self.assertRaisesRegex(ValueError, "symlink"):
                        snapshot_target(root)
            else:
                with self.assertRaisesRegex(ValueError, "symlink"):
                    ByteExactRestoreGuard({"root": link_target})
                # Inject a symlink inside target dir during guard and ensure outside file survives restore!
                with ByteExactRestoreGuard({"root": root}):
                    (root / "evil_link.txt").symlink_to(outside)
                self.assertFalse((root / "evil_link.txt").exists())
                self.assertEqual(outside.read_bytes(), b"DO-NOT-TOUCH-OUTSIDE")

    def test_verification_error_when_post_restore_mismatches(self):
        with tempfile.TemporaryDirectory(prefix="agy-rg-err-") as tmp:
            f = Path(tmp) / "item.bin"
            f.write_bytes(b"orig")
            guard = ByteExactRestoreGuard({"item": f}, auto_cleanup_backup=False)
            guard.capture_baseline()
            try:
                f.write_bytes(b"mutated")
                # Simulate disk corruption right after restore_single writes.
                orig_restore_single = guard._restore_single

                def sabotage(target, baseline, slot_dir):
                    orig_restore_single(target, baseline, slot_dir)
                    target.write_bytes(b"corrupted-after-write")

                with mock.patch.object(guard, "_restore_single", side_effect=sabotage):
                    with self.assertRaises(RestoreVerificationError):
                        guard.restore_all()
            finally:
                guard.cleanup_backup()


if __name__ == "__main__":
    unittest.main()
