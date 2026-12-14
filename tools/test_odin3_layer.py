"""Wayland trace and layer tests without a display, driver or real home."""

import json
import os
import runpy
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

methods = runpy.run_path(str(Path(__file__).with_name("odin3-layer-test.py")))
clock = methods["attach_clock"]
Switch = methods["SwitchTrial"]


class Layer(unittest.TestCase):
    def test_modern_and_classic_timestamps(self):
        traces = [
            "".join(
                f"[{ts}] -> wl_surface#7.attach(wl_buffer#23, 0, 0)\n" for ts in times
            )
            for times in (
                [f"12:12:{i * 0.01:09.6f}" for i in range(80)],
                [f"{i * 10:.3f}" for i in range(80)],
            )
        ]
        for raw in traces:
            self.assertEqual(
                clock(raw), {"count": 47, "hz": 100.0, "ms": [10.0, 10.0, 10.0]}
            )
            self.assertIsNone(clock(raw + raw))
            self.assertIsNone(clock(raw[:100]))
            trace = methods["inspect_trace"](raw)
            self.assertEqual(trace["attaches"], 80)
            self.assertEqual(trace["feedback"], 0)

    def test_no_success_from_library_mapping_alone(self):
        check = methods["checks"]
        record = {
            "exit": 0,
            "mode": "both",
            "frames_requested": 120,
            "game_layer": True,
            "server_layer_absent": True,
            "trace": {
                "faults": {"llvmpipe": 0},
                "dmabuf": {"1920x1080": 3},
                "attaches": 234,
            },
            "status": {},
        }
        self.assertFalse(all(check(record).values()))
        record["status"].update(
            fg_backend="odin",
            fg_active=True,
            sgsr_active=True,
            actual_gen_frames=100,
            render_width=1280,
            render_height=720,
            output_width=1920,
            output_height=1080,
        )
        self.assertTrue(all(check(record).values()))
        record["trace"]["attaches"] = 120
        self.assertFalse(check(record)["submission"])
        record["trace"]["dmabuf"]["1280x720"] = 3
        self.assertFalse(check(record)["output_size"])
        record["transitions"] = []
        self.assertFalse(check(record)["hot_reload"])

    def test_focus_needs_one_visible_fullscreen_game(self):
        check = methods["game_focused"]
        leaf = {"pid": 789, "focused": True, "visible": True, "fullscreen_mode": 1}
        tree = {"nodes": [{"floating_nodes": [leaf]}]}
        self.assertTrue(check(tree, 789))
        self.assertFalse(check(tree, 100))
        self.assertFalse(check({"nodes": [leaf, leaf]}, 789))
        for field in ["visible", "focused", "fullscreen_mode"]:
            self.assertFalse(check(dict(leaf, **{field: 0}), 789))

    def test_return_requires_following_frames_and_focus_evidence(self):
        check = methods["checks"]
        r = {
            "mode": "off",
            "frames_requested": 120,
            "game_layer": False,
            "server_layer_absent": True,
            "exit": 0,
            "trace": {"faults": {}, "attaches": 120, "dmabuf": {"1920x1080": 3}},
            "status": {},
            "compositor": "sway-vk",
            "drawer": [[k, 20] for k in ("system", "decky", "lsfg", "decky", "closed")],
        }
        self.assertFalse(check(r)["resumed_submissions"])
        r.update(attaches_after_close=90, game_focus=[True, False])
        self.assertFalse(check(r)["game_focused"])
        r.update(game_focus=[True, True], inotify=[2, 3, 3, 2])
        self.assertFalse(check(r)["watch_lifetime"])
        r["inotify"] = [2, 3, 2, 2]
        self.assertTrue(all(check(r).values()))
        r["compositor"] = "kwin"
        r["game_focus"] = [False, True]
        self.assertFalse(check(r)["game_focused"])

    def test_hot_reload_is_driven_by_fresh_reports(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder).resolve()
            with patch.dict(Switch.tick.__globals__, LIVE=root):
                profile = root / "999901.json"
                profile.write_text(
                    json.dumps(
                        {"multiplier": 2, "fg_enabled": True, "other": "preserve"}
                    )
                )
                report = root / "status-999901.json"
                switch = Switch()
                switch.tick(1)
                self.assertFalse(switch.readings)
                for step, (on, value) in enumerate(Switch.steps):
                    current = json.loads(profile.read_bytes())
                    self.assertEqual(current["fg_enabled"], on)
                    self.assertEqual(current["other"], "preserve")
                    if value:
                        self.assertEqual(current["multiplier"], value)
                    report.write_text(
                        json.dumps(
                            {
                                "app_id": "999901",
                                "multiplier": value or 1,
                                "fg_active": on,
                                "sgsr_active": True,
                                "output_width": 1920,
                                "output_height": 1080,
                            }
                        )
                    )
                    # Give consecutive frames distinct modification times even
                    # on filesystems with coarse timestamps.
                    os.utime(report, (100 + step, 100 + step))
                    switch.tick(2 + step)
                    self.assertEqual(len(switch.readings), step + 1)
                    switch.tick(2.9 + step)
                    self.assertEqual(len(switch.readings), step + 1)


if __name__ == "__main__":
    unittest.main()
