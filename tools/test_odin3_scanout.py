"""Regression tests using only generated timestamps, archives and KWin data."""

import io
import json
import os
import runpy
import tarfile
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

tools = Path(__file__).resolve().parent
scan = runpy.run_path(str(tools / "odin3-scanout-test.py"))
bundle = runpy.run_path(str(tools / "odin3-bundle.py"))


def sample():
    # The first composition is shown on a plane. A discarded buffer while the
    # layer is present has no clock. The first buffer after release is direct.
    rows = []
    for i in range(300):
        at = i * 1_000_000_000 // 60
        shown = i != 120
        rows.append(
            [
                at,
                "presented" if shown else "discarded",
                at + 2_000_000 if shown else None,
                2_000_000 if shown else None,
                16_666_667 if shown else None,
                (0x0F if i < 60 or i >= 180 else 7) if shown else None,
            ]
        )
    return {
        "columns": [
            "submit_ns",
            "state",
            "present_ns",
            "submit_to_present_ns",
            "refresh_ns",
            "flags",
        ],
        "ok": True,
        "fullscreen": True,
        "clock_id": 1,
        "hz": 60,
        "size": [1920, 1080],
        "buffer": [1920, 1080],
        "wl_transform": 0,
        "measured": {"submitted": len(rows)},
        "swap_interval_min": 0,
        "rgb_bits": [8, 8, 8],
        "frames": rows,
    }


class Trial(unittest.TestCase):
    def test_idle_percent_and_thread_lifetimes(self):
        old = (
            {"time_ns": 100, "ticks": 123},
            {"1": ("main", 200, 4, 1), "2": ("old", 600, 1, 5)},
        )
        new = (
            {"time_ns": 2_000_000_100, "ticks": 125},
            {"1": ("main", 750, 20, 2), "3": ("new", 600, 6, 0)},
        )
        with mock.patch.object(os, "sysconf", return_value=100, create=True):
            info = scan["utilization"](old, new)
        self.assertEqual(info["one_core_pct"], 1.0)
        self.assertEqual(info["churn"], [1, 1])
        self.assertEqual(info["voluntary"], 16)
        self.assertEqual(info["involuntary"], 1)
        self.assertEqual(info["sampled_ns"], 550)
        with self.assertRaises(RuntimeError):
            scan["utilization"](new, old)

    def test_stress_not_on_panel(self):
        for option in ("--stress", "--pages", "--lsfg", "--screens"):
            with (
                self.subTest(option=option),
                mock.patch.object(os, "geteuid", return_value=1000, create=True),
                mock.patch("sys.argv", ["probe", ".", "sway", "--panel", option]),
                self.assertRaisesRegex(RuntimeError, "virtual"),
            ):
                scan["main"]()

    def measure(self, data):
        with mock.patch.object(time, "CLOCK_MONOTONIC", 1, create=True):
            return scan["summarize"](
                data, [1_000_000_000, 1_050_000_000, 2_600_000_000, 3_000_000_000]
            )

    def test_phase_separation(self):
        report = self.measure(sample())
        full, menu, resumed = report["phases"].values()
        self.assertEqual(full["zero"], full["presented"])
        self.assertEqual(menu["zero"], 0)
        self.assertEqual(menu["discarded"], 1)
        self.assertEqual(menu["long"], 1)
        self.assertEqual(resumed["zero"], resumed["presented"])
        self.assertEqual(report["first_zero_after_close_ms"], 2)
        self.assertEqual(report["opening_ms"], 50)
        self.assertEqual(report["teardown_ms"], 400)

    def test_never_infer_scanout_from_hardware_clock(self):
        data = sample()
        for row in data["frames"]:
            if row[-1] is not None:
                row[-1] = 7
        report = self.measure(data)
        self.assertIsNone(report["first_zero_after_close_ms"])
        self.assertTrue(
            all(d["hardware"] and not d["zero"] for d in report["phases"].values())
        )

    def test_reject_missing_or_incomparable_data(self):
        for field, value in (
            ("clock_id", 4),
            ("fullscreen", False),
            ("frames", []),
            ("size", [1280, 720]),
        ):
            with self.subTest(field=field), self.assertRaises(RuntimeError):
                self.measure(dict(sample(), **{field: value}))

    def test_kwin_seed_is_private_and_one_to_one(self):
        with tempfile.TemporaryDirectory() as d:
            old = Path(d) / "desktop"
            new = Path(d) / "test"
            old.write_text(
                json.dumps(
                    [
                        {
                            "name": "outputs",
                            "data": [
                                {
                                    "connectorName": "DSI-1",
                                    "transform": "Rotated270",
                                    "scale": 1.35,
                                    "mode": {
                                        "width": 1080,
                                        "height": 1920,
                                        "refreshRate": 120000,
                                    },
                                    "highDynamicRange": True,
                                    "brightness": 0.4,
                                }
                            ],
                        }
                    ]
                )
            )
            snapshot = old.read_bytes()
            scan["seed_kwin"](old, new, 60, 0.25)
            self.assertEqual(old.read_bytes(), snapshot)
            panel = json.loads(new.read_bytes())[0]["data"][0]
            self.assertTrue(panel["highDynamicRange"])
            self.assertEqual(panel["scale"], 1)
            self.assertEqual(panel["mode"]["refreshRate"], 60000)
            self.assertEqual(panel["brightness"], 0.25)
            with self.assertRaises(FileExistsError):
                scan["seed_kwin"](old, new, 120, 0.3)

    def test_running_desktop_is_never_a_test_seat(self):
        with mock.patch.dict(os.environ, {}, clear=True):
            with self.assertRaisesRegex(RuntimeError, "opt-in"):
                scan["check_panel"](None)
            os.environ.update(
                AURORA_ALLOW_PHYSICAL_PROBE="1",
                XDG_SEAT="seat0",
                XDG_SESSION_TYPE="wayland",
                XDG_SESSION_ID="1",
                WAYLAND_DISPLAY="wayland-0",
            )
            with self.assertRaisesRegex(RuntimeError, "clean session"):
                scan["check_panel"](None)

    def test_bundle_rejects_untrusted_members(self):
        for name, link in [
            ("Aurora/webkit/../escape", None),
            ("Aurora/webkit/x", "../../escape"),
            ("Aurora/webkit/x", "/tmp/out"),
            ("Aurora/webkit/steamclient.so", None),
        ]:
            with self.subTest(name=name, link=link), tempfile.TemporaryDirectory() as d:
                p = Path(d) / "source.tgz"
                with tarfile.open(p, "w:gz") as source:
                    m = tarfile.TarInfo(name)
                    if link:
                        m.type = tarfile.SYMTYPE
                        m.linkname = link
                    source.addfile(m)
                with p.open("rb") as fp:
                    expected = bundle["digest"](fp)
                with tarfile.open(fileobj=io.BytesIO(), mode="w") as dest:
                    with self.assertRaisesRegex(ValueError, "checksum"):
                        bundle["add"](dest, {}, (p, "0" * 64), "Aurora", "", True)
                    with self.assertRaises(ValueError):
                        bundle["add"](dest, {}, (p, expected), "Aurora", "", True)


if __name__ == "__main__":
    unittest.main()
