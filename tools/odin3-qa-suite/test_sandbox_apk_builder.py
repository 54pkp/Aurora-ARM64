"""Offline unit tests for sandbox_apk_builder (ZIP + binary AXML + DEX 035 + META-INF + cleanup)."""

import contextlib
import hashlib
import io
import json
from pathlib import Path
import struct
import tempfile
import unittest
import zipfile

import sandbox_apk_builder as apk


def armada_store_is_apk(path):
    """Exact mirror of armada_store/shortcuts.py::_is_apk(path)."""
    p = str(path)
    if not p.lower().endswith(".apk"):
        return False
    try:
        with zipfile.ZipFile(p) as zf:
            return "AndroidManifest.xml" in zf.namelist() and zf.testzip() is None
    except (OSError, zipfile.BadZipFile):
        return False


class SandboxApkStructureTests(unittest.TestCase):
    def test_deterministic_apk_passes_full_structural_and_armada_store_checks(self):
        raw_a = apk.build_sandbox_apk_bytes()
        raw_b = apk.build_sandbox_apk_bytes()
        self.assertEqual(raw_a, raw_b)

        info = apk.verify_apk_bytes(raw_a)
        self.assertTrue(info["valid_standalone_apk"])
        self.assertTrue(info["unsigned_sandbox_fixture"])
        self.assertEqual(info["entries"], ["AndroidManifest.xml", "META-INF/MANIFEST.MF", "classes.dex"])

        manifest = info["manifest"]
        self.assertEqual(manifest["package"], "dev.agy.test.sandbox")
        self.assertEqual(manifest["version_code"], 1)
        self.assertEqual(manifest["version_name"], "1.0.0")
        self.assertEqual(manifest["min_sdk"], 24)
        self.assertEqual(manifest["target_sdk"], 34)
        self.assertEqual(manifest["label"], "AGY Test Sandbox")
        self.assertEqual(manifest["element_tags"], ["manifest", "uses-sdk", "application"])
        self.assertEqual(
            manifest["namespaces"],
            [(apk.ANDROID_NAMESPACE_PREFIX, apk.ANDROID_NAMESPACE_URI)],
        )
        self.assertEqual(
            manifest["resource_ids"],
            [res_id for _, res_id in apk.ANDROID_ATTR_RESOURCE_IDS],
        )

        dex = info["dex"]
        self.assertEqual(dex["version"], "035")
        self.assertEqual(dex["file_size"], 140)
        self.assertEqual(dex["map_count"], 2)

        # Stored (uncompressed) ZIP variant also validates cleanly.
        stored_raw = apk.build_sandbox_apk_bytes(compress=False)
        stored_info = apk.verify_apk_bytes(stored_raw)
        self.assertEqual(stored_info["manifest"]["package"], "dev.agy.test.sandbox")

    def test_custom_sandbox_package_and_utf16_cjk_label_roundtrip(self):
        raw = apk.build_sandbox_apk_bytes(
            package="dev.agy.test.p04a03",
            label="AGY 沙盒测试",
            version_code=42,
            version_name="2.3.4-qa",
            min_sdk=26,
            target_sdk=35,
        )
        info = apk.verify_apk_bytes(raw)
        self.assertEqual(info["manifest"]["package"], "dev.agy.test.p04a03")
        self.assertEqual(info["manifest"]["label"], "AGY 沙盒测试")
        self.assertEqual(info["manifest"]["version_code"], 42)
        self.assertEqual(info["manifest"]["version_name"], "2.3.4-qa")
        self.assertEqual(info["manifest"]["min_sdk"], 26)
        self.assertEqual(info["manifest"]["target_sdk"], 35)

    def test_rejects_dummy_bytes_and_corrupted_axml_dex_or_meta_inf(self):
        # Historical QA-AGY007 dummy placeholder bytes must fail verification.
        with self.assertRaisesRegex(apk.ApkFixtureError, "apk.bad_zip"):
            apk.verify_apk_bytes(b"PK\x03\x04agy007-dummy-apk-test")

        # Corrupted binary AXML must fail parse_axml.
        good_axml = apk.build_binary_manifest()
        self.assertEqual(apk.parse_axml(good_axml)["package"], "dev.agy.test.sandbox")
        with self.assertRaisesRegex(apk.ApkFixtureError, "axml.bad_root_header"):
            apk.parse_axml(b"AGY-TEST-APK-PLACEHOLDER")
        with self.assertRaisesRegex(apk.ApkFixtureError, "axml.bad_root_header"):
            apk.parse_axml(good_axml[:-4])

        # Corrupted DEX 035 fails Adler-32 / SHA-1 checks.
        good_dex = bytearray(apk.build_minimal_dex())
        self.assertEqual(apk.verify_dex(good_dex)["version"], "035")
        bad_dex = bytearray(good_dex)
        bad_dex[-1] ^= 0x01
        with self.assertRaisesRegex(apk.ApkFixtureError, "dex.adler32_mismatch"):
            apk.verify_dex(bad_dex)
        # Recompute Adler-32 without updating SHA-1 -> must still catch sha1_mismatch!
        import zlib
        struct.pack_into("<I", bad_dex, 8, zlib.adler32(bad_dex[12:]) & 0xFFFFFFFF)
        with self.assertRaisesRegex(apk.ApkFixtureError, "dex.sha1_mismatch"):
            apk.verify_dex(bad_dex)

        # Tampered META-INF/MANIFEST.MF digest fails verify_meta_inf_manifest.
        meta = apk.build_meta_inf_manifest([("AndroidManifest.xml", good_axml), ("classes.dex", bytes(good_dex))])
        with self.assertRaisesRegex(apk.ApkFixtureError, "meta_inf.digest_mismatch"):
            apk.verify_meta_inf_manifest(meta, {"AndroidManifest.xml": good_axml + b"\x00", "classes.dex": bytes(good_dex)})


class SandboxApkSafetyAndLifecycleTests(unittest.TestCase):
    def test_rejects_production_packages_and_unsafe_filenames(self):
        for bad_pkg in ("com.google.android.gms", "org.mozilla.firefox", "dev.agy", "123.agy.test", "dev..agy"):
            with self.subTest(package=bad_pkg):
                with self.assertRaises(apk.ApkFixtureError):
                    apk.build_sandbox_apk_bytes(package=bad_pkg)

        for bad_name in ("firefox.apk", "sample.apk", "agy-test-sample.zip", "agy-test-.apk", "../agy-test-a.apk"):
            with self.subTest(name=bad_name):
                with self.assertRaises(apk.ApkFixtureError):
                    apk.validate_sandbox_filename(bad_name)

    def test_context_manager_creates_verified_apk_and_cleans_up_100_percent(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td).resolve()
            # Normal exit cleanup
            with apk.SandboxApkContext(root, filename="agy-test-p04a03.apk") as receipt:
                target = Path(receipt["path"])
                self.assertTrue(target.is_file())
                self.assertTrue(armada_store_is_apk(target))
                self.assertEqual(receipt["manifest"]["package"], "dev.agy.test.sandbox")
                # Exclusive creation refuses overwriting an existing file.
                with self.assertRaisesRegex(apk.ApkFixtureError, "apk.target_already_exists"):
                    apk.create_sandbox_apk(target)
            self.assertFalse(target.exists())

            # Exception inside with-block STILL guarantees 100% cleanup.
            exc_target = root / "agy-test-exc.apk"
            with self.assertRaisesRegex(RuntimeError, "simulated-qa-abort"):
                with apk.SandboxApkContext(root, filename="agy-test-exc.apk"):
                    self.assertTrue(exc_target.is_file())
                    raise RuntimeError("simulated-qa-abort")
            self.assertFalse(exc_target.exists())

    def test_cli_build_verify_cleanup_roundtrip(self):
        with tempfile.TemporaryDirectory() as td:
            target = Path(td).resolve() / "agy-test-cli.apk"
            out_build = io.StringIO()
            with contextlib.redirect_stdout(out_build):
                self.assertEqual(apk.main(["build", "--out", str(target)]), 0)
            built = json.loads(out_build.getvalue())
            self.assertEqual(built["manifest"]["package"], "dev.agy.test.sandbox")
            self.assertTrue(armada_store_is_apk(target))

            out_verify = io.StringIO()
            with contextlib.redirect_stdout(out_verify):
                self.assertEqual(apk.main(["verify", str(target)]), 0)
            verified = json.loads(out_verify.getvalue())
            self.assertEqual(verified["sha256"], built["sha256"])

            # Wrong expected SHA refuses cleanup.
            out_bad_clean = io.StringIO()
            with contextlib.redirect_stdout(out_bad_clean):
                self.assertEqual(apk.main(["cleanup", str(target), "--expected-sha256", "0" * 64]), 2)
            self.assertTrue(target.exists())

            # Exact SHA cleans up 100%.
            out_clean = io.StringIO()
            with contextlib.redirect_stdout(out_clean):
                self.assertEqual(apk.main(["cleanup", str(target), "--expected-sha256", built["sha256"]]), 0)
            cleaned = json.loads(out_clean.getvalue())
            self.assertTrue(cleaned["removed"])
            self.assertFalse(target.exists())


if __name__ == "__main__":
    unittest.main()
