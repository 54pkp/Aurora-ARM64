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
                       "keyboard": {"ok": True, "commands": 43, "messages": 32, "protected_fields": 13,
                                    "protected_requests": 0},
                       "loader": {"ok": True, "cases": 5}}.get(name)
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

    def test_partial_failure_and_fixture_mismatch(self):
        for name, override in (("blank", {"ok": 1}), ("loader", {"cases": 4}),
                               ("keyboard", {"protected_requests": 1}),
                               ("keyboard", {"commands": 42}), ("package", {"digest": "b"*64})):
            with self.subTest(name=name, override=override):
                changed = self.simulate(lambda key, row: row.update(override) if key == name else None)
                self.assertFalse(changed.success)


if __name__ == "__main__":
    unittest.main()
