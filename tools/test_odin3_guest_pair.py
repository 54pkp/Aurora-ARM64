"""Inert PE bytes and synthetic receipts only. Never load the guest."""
import hashlib
import io
import sys
import json
from pathlib import Path
import runpy
import struct
import tempfile
from types import SimpleNamespace
from unittest.mock import patch
import unittest

pair = runpy.run_path(str(Path(__file__).with_name("odin3-guest-pair.py")))
X86, X64 = pair["NAMES"]
REVISION = "a" * 40


def digest(raw):
    return hashlib.sha256(raw).hexdigest()


def image(bits):
    # Blank executable section with no instructions, imports or exports.
    raw = bytearray(1024)
    raw[:2] = b"MZ"
    struct.pack_into("<I", raw, 60, 64)
    cpu, magic, optional = (0x14c, 0x10b, 224) if bits == 32 else (0x8664, 0x20b, 240)
    struct.pack_into("<4sHH12xHHH", raw, 64, b"PE\0\0", cpu, 1, optional, 0x2002, magic)
    struct.pack_into("<II12xI", raw, 88 + optional + 16, 512, 512, 0x60000020)
    return bytes(raw)


def sources():
    return {"schema": "aurora.steamclient.sources.v1", "files": {
        X86: dict(build_id="12.2", revision=REVISION, crate="crates/steamclient", profile="release",
                  features=["odin-standalone"], target="i686-pc-windows-msvc", sha256=digest(image(32))),
        X64: dict(build_id="12.2", revision=REVISION, crate="crates/steamclient", profile="release",
                  features=["odin-standalone"], target="x86_64-pc-windows-msvc", sha256=digest(image(64))),
    }}


class Pair(unittest.TestCase):
    def test_reject_mixed_attempts_and_non_standalone_builds(self):
        record = pair["build_record"](sources(), REVISION)
        self.assertEqual(record["schema"], "aurora.steamclient.build.v1")
        for key, value in [("build_id", "12.1"), ("revision", "b"*40), ("profile", "debug"),
                           ("crate", "crates/steamhost"), ("features", []),
                           ("target", "i686-pc-windows-gnu"), ("sha256", digest(image(64)))]:
            data = sources()
            data["files"][X86][key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                pair["build_record"](data, REVISION)

    def test_wrong_width_or_truncated_body(self):
        for bits in (32, 64):
            raw = image(bits)
            verify = pair["validate_image"]
            verify(raw, len(raw), bits)
            for bad in (image(96-bits), raw[:-1], raw[:200], b"wrong"):
                with self.assertRaises(ValueError):
                    verify(bad, len(bad), bits)


class Directory(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve()
        for name, bits in ((X86, 32), (X64, 64)):
            (self.root / name).write_bytes(image(bits))

    def test_directory_must_be_exact(self):
        for unexpected in ("steamclient.dll", "extra.DLL", "steamhost.exe", "subdir"):
            with self.subTest(extra=unexpected):
                path = self.root / unexpected
                path.mkdir() if unexpected == "subdir" else path.write_bytes(b"unused")
                try:
                    with self.assertRaisesRegex(ValueError, "unexpected guest entry"):
                        with pair["directory"](self.root, {X86, X64}):
                            self.fail("unexpected contents accepted")
                finally:
                    path.rmdir() if path.is_dir() else path.unlink()
        with self.assertRaisesRegex(ValueError, "missing guest entry"):
            with pair["directory"](self.root, {X86, X64, "source.json"}):
                self.fail("incomplete input accepted")

    def test_no_linked_path_or_file(self):
        original = Path.lstat
        for selected, changed in [(self.root.parent, dict(st_file_attributes=1024)),
                                  (self.root, dict(st_mode=0o120777)),
                                  (self.root/X86, dict(st_mode=0o120777)),
                                  (self.root/X86, dict(st_file_attributes=1024)),
                                  (self.root/X64, dict(st_nlink=2))]:
            def fake(path):
                if path == selected:
                    return SimpleNamespace(**dict({"st_mode": 0o100644}, **changed))
                return original(path)
            with self.subTest(attrs=changed), patch.object(Path, "lstat", fake), self.assertRaises(ValueError):
                with pair["directory"](self.root, {X86, X64}) as folder:
                    for name in (X86, X64):
                        pair["snapshot"](folder, name, sources()["files"][name]["sha256"], 1024)

    def test_digest_covers_bytes_after_header(self):
        raw = image(64) + bytes(200000)
        (self.root/X64).write_bytes(raw)
        with pair["directory"](self.root, {X86, X64}) as folder:
            head, length = pair["snapshot"](folder, X64, digest(raw), len(raw))
            self.assertEqual(length, len(raw))
            self.assertEqual(len(head), pair["MAX_HEAD"])
            with self.assertRaisesRegex(ValueError, "digest mismatch"):
                pair["snapshot"](folder, X64, digest(raw[:-1] + b"x"), len(raw))

    def prepare(self, data=None):
        raw = json.dumps(data or sources()).encode()
        (self.root / "source.json").write_bytes(raw)
        return digest(raw)

    def invoke(self, pin, *opts):
        stdout = SimpleNamespace(buffer=io.BytesIO())
        with patch.object(sys, "stdout", stdout), patch.object(sys, "stderr", io.StringIO()) as err:
            code = pair["main"]([str(self.root), "--revision", REVISION, "--source-sha256", pin, *opts])
        return code, stdout.buffer.getvalue(), err.getvalue()

    def test_round_trip_and_pinned_existing_json_bytes(self):
        pin = self.prepare()
        code, raw, err = self.invoke(pin, "--emit-build")
        self.assertEqual((code, err), (0, ""))
        self.assertTrue(raw.endswith(b"\n") and b"\r" not in raw)
        status = json.loads(self.invoke(pin)[1])
        self.assertEqual((status["build_record"], status["build_sha256"]), ("derived", digest(raw)))
        # A pinned pre-existing document may have different formatting.
        stored = json.dumps(json.loads(raw), indent=2).encode()
        (self.root / "build.json").write_bytes(stored)
        self.assertEqual(self.invoke(pin)[0], 1)
        self.assertEqual(self.invoke(pin, "--build-sha256", digest(raw))[0], 1)
        status = json.loads(self.invoke(pin, "--build-sha256", digest(stored))[1])
        self.assertEqual((status["build_record"], status["build_sha256"]), ("checked", digest(stored)))
        self.assertEqual((status["runtime"], status["provenance"]), ("unverified", "unverified"))

    def test_reject_ambiguous_or_unpinned_records(self):
        pin = self.prepare()
        self.assertEqual(self.invoke("b" * 64)[:2], (1, b""))
        source = self.root / "source.json"
        malformed = b'{"files":{},' + source.read_bytes()[1:]
        source.write_bytes(malformed)
        self.assertEqual(self.invoke(digest(malformed))[:2], (1, b""))
        self.prepare()
        for field, invalid in [("standalone", 1), ("revision", "c"*40), ("crate", "private-content")]:
            build = pair["build_record"](sources(), REVISION)
            build[field] = invalid
            raw = json.dumps(build).encode()
            (self.root / "build.json").write_bytes(raw)
            code, out, err = self.invoke(pin, "--build-sha256", digest(raw))
            self.assertEqual((code, out), (1, b""))
            self.assertNotIn("private-content", err)
            self.assertNotIn(str(self.root), err)

    def test_host_receipt_bridge_does_not_grant_admission(self):
        pin = self.prepare()
        raw = self.invoke(pin, "--emit-build")[1]
        build = json.loads(raw)
        client = pair["client"]
        # Supply a synthetic mapping. No use of the environment or Cargo.
        host = client["host_inputs"]({
            "GITHUB_EVENT_NAME": "workflow_dispatch", "GITHUB_REF": "refs/heads/codex/linux-arm64",
            "GITHUB_SHA": REVISION, "CLIENT_BUILD": digest(raw),
            "AURORA_ODIN_GUEST32_SHA256": digest(image(32)),
            "AURORA_ODIN_GUEST64_SHA256": digest(image(64)),
        })
        self.assertEqual(host["files"], build["files"])
        self.assertEqual(host["revision"], build["revision"])
        (self.root / "build.json").write_bytes(raw)
        # Exercise the existing consumer's build validation. It must then
        # stop at the missing acceptance.json, never manufacture a pass.
        with self.assertRaises(FileNotFoundError) as missing:
            client["admission"]((self.root, host["build_sha256"], "b"*64, "c"*64), "d"*64)
        self.assertEqual(Path(missing.exception.filename).name, "acceptance.json")

    def test_require_both_dlls_even_if_a_source_receipt_exists(self):
        pin = self.prepare()
        for name in (X86, X64):
            path = self.root/name
            raw = path.read_bytes()
            path.unlink()
            self.assertEqual(self.invoke(pin, "--emit-build")[:2], (1, b""))
            path.write_bytes(raw)

    def test_consistently_rehashed_swapped_images_still_fail(self):
        source = sources()
        for name, bits in ((X86, 64), (X64, 32)):
            raw = image(bits)
            (self.root / name).write_bytes(raw)
            source["files"][name]["sha256"] = digest(raw)
        pin = self.prepare(source)
        self.assertEqual(self.invoke(pin, "--emit-build")[:2], (1, b""))

    def test_report_first_failed_stage_without_path_or_raw_data(self):
        pin = self.prepare()
        path = self.root/X64
        path.write_bytes(b"private-content")
        _, out, error = self.invoke(pin)
        self.assertEqual(out, b"")
        self.assertIn(X64 + " file or SHA256", error)
        data = sources()
        data["files"][X64]["sha256"] = digest(path.read_bytes())
        _, out, error = self.invoke(self.prepare(data))
        self.assertEqual(out, b"")
        self.assertIn(X64 + " PE architecture", error)
        self.assertNotIn("private-content", error)
        self.assertNotIn(str(self.root), error)

    def test_completed_x86_hash_does_not_hide_an_in_place_rebuild(self):
        pin = self.prepare()
        verify = pair["validate_image"]
        def rebuild(head, size, bits):
            verify(head, size, bits)
            if bits == 64:
                (self.root / X86).write_bytes(b"next build")
        with patch.dict(pair["verify"].__globals__, validate_image=rebuild):
            self.assertEqual(self.invoke(pin, "--emit-build")[:2], (1, b""))

    def test_receipts_are_optional_but_never_interchangeable(self):
        source_pin = self.prepare()
        raw = self.invoke(source_pin, "--emit-build")[1]
        (self.root / "build.json").write_bytes(raw)
        build = json.loads(raw)
        archive_pin = digest(b"synthetic archive")
        common = dict(build_sha256=digest(raw), files=build["files"], host_sha256=digest(b"synthetic host"))
        host = dict(common, schema="aurora.steamclient.host.v1", revision=REVISION, aurora_sha256=archive_pin)
        acceptance = dict(common, schema="aurora.steamclient.acceptance.v1", offline={X86: "passed", X64: "passed"})

        def inspect():
            pins = []
            for name, obj in (("acceptance.json", acceptance), ("host.json", host)):
                data = json.dumps(obj).encode()
                (self.root / name).write_bytes(data)
                pins.append(digest(data))
            return self.invoke(source_pin, "--build-sha256", digest(raw), "--receipt-pins", *pins, archive_pin)

        result = json.loads(inspect()[1])
        self.assertEqual((result["receipts"], result["runtime"]), ("cross-checked", "unverified"))
        for row, field in [(host, "revision"), (host, "aurora_sha256"), (acceptance, "build_sha256"),
                           (acceptance, "host_sha256"), (acceptance["offline"], X86)]:
            old = row[field]
            row[field] = "b" * len(old)
            self.assertEqual(inspect()[:2], (1, b""))
            row[field] = old

    def test_matching_receipts_cannot_name_a_guest_as_the_host(self):
        pin = self.prepare()
        raw = self.invoke(pin, "--emit-build")[1]
        (self.root / "build.json").write_bytes(raw)
        files = json.loads(raw)["files"]
        common = dict(build_sha256=digest(raw), files=files, host_sha256=files[X64])
        accept = json.dumps(dict(common, schema="aurora.steamclient.acceptance.v1",
                                 offline=dict.fromkeys(files, "passed"))).encode()
        host = json.dumps(dict(common, schema="aurora.steamclient.host.v1",
                               revision=REVISION, aurora_sha256="d"*64)).encode()
        (self.root / "acceptance.json").write_bytes(accept)
        (self.root / "host.json").write_bytes(host)
        code, out, err = self.invoke(pin, "--build-sha256", digest(raw), "--receipt-pins",
                                     digest(accept), digest(host), "d"*64)
        self.assertEqual((code, out), (1, b""))
        self.assertIn("receipts", err)

    def test_digest_arguments_cannot_override_earlier_pins(self):
        pin = self.prepare()
        with self.assertRaises(SystemExit) as rejected:
            self.invoke("d"*64, "--source-sha256", pin)
        self.assertEqual(rejected.exception.code, 2)


if __name__ == "__main__":
    unittest.main()
