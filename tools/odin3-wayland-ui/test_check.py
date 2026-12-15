"""Offline checks for fixture/key drift. No process or display is opened."""
import json
import re
import runpy
import io
from PIL import Image
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
ui = runpy.run_path(str(HERE / "check.py"))


class Test(unittest.TestCase):
    def test_coverage(self):
        sources = ROOT / "apps/desktop/src/bigpicture/odin"
        probe = (sources / "pinyin_probe.rs").read_text(encoding="utf-8")
        labels = re.findall(r'"ime-([a-z]+)"', probe.split("const STEPS:")[1].split("];")[0])
        self.assertEqual(labels, ui["IME"])
        allowed = {"guide", "quick", "home", "next", "prev", "back", "ime", "lang", "lang-up"}
        names = {"launcher"}
        for route in ui["ROUTES"].values():
            self.assertEqual(route[-1][1], "closed")
            for key, label in route:
                self.assertIn(key, allowed)
                names.add(label)
        self.assertTrue(ui["SHOTS"] <= names)
        self.assertEqual(len(ui["SHOTS"]), 11)

    def test_confirmations(self):
        confirmed = ui["confirmed"]
        self.assertEqual(sum(map(len, ui["ROUTES"].values())), 77)
        for route in ui["ROUTES"].values():
            for _, label in route:
                begin = f"aurora-layer-ui: {label} 101\naurora-layer-probe: {label}\n".encode()
                self.assertFalse(confirmed(begin, label, 100))
                if label == "closed":
                    end = b"aurora-layer-release: unmap 102\naurora-layer-release: destroy 103\n"
                    self.assertFalse(confirmed(begin + b"aurora-layer-release: destroy 103\n", label, 100))
                else:
                    end = f"aurora-layer-present: {label} 103\n".encode()
                    self.assertFalse(confirmed(begin + end.replace(b"103", b"100"), label, 100))
                self.assertTrue(confirmed(begin + end, label, 100))
                self.assertFalse(confirmed(begin + end, label, 102))
                self.assertFalse(confirmed(end + begin, label, 100))
                self.assertFalse(confirmed(begin + end[:-1], label, 100))

    def test_truncated_step_cannot_pass_or_wait_forever(self):
        raw = b"aurora-layer-ui: guide 101\naurora-layer-present: guide 102\n"
        self.assertTrue(ui["confirmed"](raw.ljust(2**18), "guide", 100))
        for prefix in (raw, b""):
            with self.assertRaisesRegex(RuntimeError, "step log limit"):
                ui["confirmed"](prefix.ljust(2**18 + 1), "guide", 100)

    def test_shutdown_audit_is_part_of_the_record(self):
        def sample():
            return dict(ok=False, stage="privacy", steps=77, presented=72, released=5,
                        screens=dict.fromkeys(ui["SHOTS"]), native_wayland=True,
                        focus=dict(initial=False, mapped=True, menu=False, returned=True, presented=2),
                        privacy=dict(bytes=23, log_files=2, matched_files=0, skipped=0))

        for update in (dict(skipped=1), dict(log_files=1), dict(matched_files=1), dict(bytes=0)):
            info = sample()
            info["privacy"].update(update)
            with self.assertRaises(RuntimeError):
                ui["finish_sway"](info)
            self.assertFalse(info["ok"])
            self.assertEqual(info["stage"], "privacy")
            self.assertTrue(info["focus"]["returned"])
        info = sample()
        ui["finish_sway"](info)
        self.assertTrue(info["ok"])

    def test_private_stream(self):
        def scan(raw):
            counts = {"bytes": 0, "matched_files": 0}
            stream = io.BytesIO(raw)
            stream.seek(0, 2)
            ui["scan_private_stream"](stream, counts)
            self.assertEqual(counts["bytes"], len(raw))
            return counts["matched_files"]

        self.assertEqual(scan(b""), 0)
        self.assertEqual(scan(b"shi sh ime-word ime-phrase"), 0)
        for word in ui["SAMPLES"]:
            for value in (word, json.dumps(word, ensure_ascii=True)[1:-1]):
                sample = value.encode().upper()
                self.assertEqual(scan(b"x" * 65535 + sample), 1)
                self.assertEqual(scan(sample + sample), 1)
                self.assertEqual(scan(sample[:-1]), 0)

    def test_only_collects_fixed_stage_labels(self):
        with tempfile.TemporaryFile() as log:
            log.write(b"not a stage\naurora-layer-probe: guide\naurora-layer-probe: x /tmp/data\n")
            log.write(b"prefix aurora-layer-probe: home\naurora-layer-probe: unrelated\n")
            log.flush()
            from unittest.mock import patch
            with patch.object(ui["stages"].__globals__["os"], "pread", create=True,
                              side_effect=lambda fd, n, pos: (log.seek(pos), log.read(n))[1]):
                self.assertEqual(ui["stages"](log), [b"guide"])

    def test_png_dimensions(self):
        def encode(pic):
            out = io.BytesIO()
            pic.save(out, format="PNG")
            return out.getvalue()

        for size in ((1280, 720), (1920, 1080)):
            pic = Image.linear_gradient("L").resize(size).convert("RGB")
            frame = encode(pic)
            self.assertEqual(ui["png"](frame), size)
            for bad in (bytes(1024), frame[:28], frame[:24] + bytes(2048), frame[:-30],
                        encode(Image.new("RGB", size, "black")),
                        encode(Image.new("RGB", (600, 480), "white"))):
                with self.assertRaises(RuntimeError):
                    ui["png"](bad)


if __name__ == "__main__":
    unittest.main()
