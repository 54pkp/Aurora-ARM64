import contextlib
import io
import gzip
import struct
import json
import runpy
from pathlib import Path
import unittest

run = runpy.run_path(str(Path(__file__).with_name("run.py")))


class Check(unittest.TestCase):
    def simulate(self, mutate=lambda name, row: None):
        stages = run["Results"]("a" * 64)
        with contextlib.redirect_stdout(io.StringIO()):
            for name in run["STEPS"]:
                row = {"package": {"ok": True, "digest": "a"*64}, "blank": {"ok": True},
                       "keyboard": {"ok": True, "commands": 43, "messages": 31, "protected_fields": 13,
                                    "protected_requests": 0},
                       "gallery": {"ok": True, "steps": 14, "frames": 14, "disposed": True,
                                   "host_js_sha256": "a"*64},
                       "handoff": {"ok": True, "steps": 7, "frames": 6, "disposed": True,
                                   "host_js_sha256": "a"*64},
                       "loader": {"ok": True, "cases": 5, "mount_budget_s": 48, "native_mount_budget_s": 12,
                                  "durations_ms": [19] * 5, "first_review_ms": [17] * 5,
                                  "over_native": [False] * 5, "frame_over_native": True}}.get(name)
                payload = b""
                if row is not None:
                    mutate(name, row)
                    payload = b" " + json.dumps(row).encode()
                stages.accept(b"AURORA-VM " + name.encode() + payload + b"\r\n")
        return stages

    def test_arm64_image_and_efi_header(self):
        image = runpy.run_path(str(Path(__file__).with_name("image.py")))["image"]
        uncompressed = bytes(56) + b"ARM\x64" + bytes(64)
        self.assertEqual(image(uncompressed), uncompressed)
        body = gzip.compress(uncompressed)
        header = b"MZ\0\0zimg" + struct.pack("<II", 64, len(body)) + bytes(8) + b"gzip" + bytes(36)
        self.assertEqual(image(header + body + b"trailer"), uncompressed)
        for invalid in (header + body[:-1], bytes(72), header[:24] + b"???!" + header[28:] + body):
            with self.assertRaises(ValueError):
                image(invalid)

    def test_requires_complete_ordered_results(self):
        empty = run["Results"]("a" * 64)
        empty.accept(b"Untrusted kernel output")
        self.assertFalse(empty.finished())
        with self.assertRaises(ValueError):
            empty.accept(b"AURORA-VM complete\r\n")
        good = self.simulate()
        self.assertTrue(good.success and good.finished())
        with self.assertRaises(ValueError):
            good.accept(b"AURORA-VM complete\r\n")

    def test_gallery_requires_valid_steps_frames_disposal_and_package(self):
        index = run["STEPS"].index("start-gallery")
        self.assertEqual(run["STEPS"][index-1:index+3], ("keyboard", "start-gallery", "gallery", "start-loader"))
        for field, value in (("ok", 1), ("steps", 13), ("steps", 14.0), ("frames", 0),
                             ("frames", 13), ("frames", 161), ("frames", True), ("frames", 1.0), ("disposed", False),
                             ("disposed", 1), ("host_js_sha256", "b"*64), ("unexpected", "extra")):
            with self.subTest(field=field, value=value):
                changed = self.simulate(lambda name, row: row.update({field: value}) if name == "gallery" else None)
                self.assertFalse(changed.success)
        for field in ("ok", "steps", "frames", "disposed", "host_js_sha256"):
            with self.subTest(missing=field):
                changed = self.simulate(lambda name, row: row.pop(field) if name == "gallery" else None)
                self.assertFalse(changed.success)

    def test_handoff_must_check_six_rings_and_dispose(self):
        self.assertEqual(run["STEPS"][-4:], ("loader", "start-handoff", "handoff", "complete"))
        for field, value in (("steps", 6), ("steps", 7.0), ("frames", 5), ("frames", 161),
                             ("frames", True), ("disposed", 1), ("host_js_sha256", "b"*64)):
            with self.subTest(field=field, value=value):
                changed = self.simulate(lambda name, row: row.update({field: value}) if name == "handoff" else None)
                self.assertFalse(changed.success)

    def test_loader_serial_is_bounded_and_uses_only_fixed_failure_labels(self):
        for reason in ("bridge-no-receipt", "bridge-invalid-receipt", "bridge-webkit-terminated",
                       "bridge-dispose-failed"):
            payload = {"ok": False, "failure": "renderer or disposal", "stage": "replayed_call",
                       "bridge": reason, "replay-control": "ok", "replay-runtime": "renderer",
                       "controller-ms": 16789, "first-review-ms": 15810, "replay-acks": 2,
                       "replay-calls": 0, "replay-services": 0, "ignored": "private",
                       "renderer": "private", "replay-queued-ms": "private"}
            packet = b"AURORA-VM loader " + json.dumps(payload).encode() + b"\r\n"
            self.assertLess(len(packet), 2048)
            results = run["Results"]("a" * 64)
            results.index = run["STEPS"].index("loader")
            with contextlib.redirect_stdout(io.StringIO()) as output:
                results.accept(packet)
            self.assertFalse(results.success)
            self.assertIn(reason, output.getvalue())
            self.assertNotIn("private", output.getvalue())
            self.assertNotIn("private", str(run["loader_wire"](payload)))
            self.assertEqual(results.index, run["STEPS"].index("start-handoff"))

    def test_loader_rejects_untyped_timings_and_extra_success_text(self):
        for key, value in [("cases", 5.0), ("durations_ms", [1]*4), ("first_review_ms", [True]*5),
                           ("over_native", ["private"]*5), ("extra", "private"), ("frame_over_native", 0)]:
            with self.subTest(key=key):
                result = self.simulate(lambda n, r: r.update({key: value}) if n == "loader" else None)
                self.assertTrue(result.finished())
                self.assertFalse(result.success)

    def test_missing_loader_frame_timing_is_a_reported_failure(self):
        from types import SimpleNamespace
        guest = runpy.run_path(str(Path(__file__).with_name("guest.py")))
        proc = SimpleNamespace(returncode=0, stdout=b"{}", stderr=b"first-review-ms=3\n"*5)
        item = {"elapsed_ms": 4, "tcg": {"over_native": False, "native_mount_budget_s": 12,
                                        "mount_budget_s": 48}, "frame": {}}
        report = guest["loader_result"](proc, {"verify_result": lambda _: [item] * 5})
        self.assertEqual(report, {"ok": False, "failure": "invalid-loader-report"})

    def test_partial_failure_and_fixture_mismatch(self):
        for name, override in (("blank", {"ok": 1}), ("loader", {"cases": 4}),
                               ("keyboard", {"protected_requests": 1}),
                               ("keyboard", {"commands": 42}), ("package", {"digest": "b"*64})):
            with self.subTest(name=name, override=override):
                changed = self.simulate(lambda key, row: row.update(override) if key == name else None)
                self.assertFalse(changed.success)


if __name__ == "__main__":
    unittest.main()
