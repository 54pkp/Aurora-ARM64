"""Summary invariants. No device, session, or graphics libraries needed."""

import json
import runpy
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
panel = runpy.run_path(str(ROOT / "tools/odin3-panel-report.py"))


class PanelEvidence(unittest.TestCase):
    def test_panel_data_requires_a_whole_run_and_a_physical_backend(self):
        summary = panel["overview"]
        for row in [
            [{"start": True}],
            [{"start": True}, {"end": True}],
            [{"start": True}, {"trial": {"scope": "virtual"}}, {"end": True}],
        ]:
            with self.subTest(row=row), self.assertRaises(ValueError):
                summary(b"\n".join(json.dumps(x).encode() for x in row))

    def test_internal_recording_matches_its_claims(self):
        data = json.loads((ROOT / "docs/odin3-internal-panel.json").read_bytes())
        self.assertEqual(data["phase_order"], list(panel["PHASES"]))
        self.assertTrue(data["brightness_restored"])
        self.assertEqual(
            [s["compositor"] for s in data["runs"] if "exit_code" in s], ["kwin"]
        )
        trials = [s for s in data["runs"] if "phases" in s]
        self.assertEqual(len(trials), 11)
        direct = 0
        flips = 0
        totals = [0, 0, 0]
        for row in trials:
            self.assertEqual(row["atomic_failures"], 0)
            phases = [row["phases"][k] for k in panel["PHASES"]]
            qualified = row["pre_rotated"] or row["variant"] == "on"
            self.assertEqual(phases[1]["zero"], 0)
            for i, phase in enumerate(phases):
                self.assertEqual(phase["observations"], 4)
                if "flips" in phase:
                    f = phase["flips"]
                    self.assertEqual(f["state"], "aligned")
                    self.assertEqual(f["matched"], phase["presented"])
                    self.assertEqual(f["duplicate"], 0)
                    flips += f["matched"]
                if not qualified:
                    self.assertEqual(phase["zero"], 0)
                    continue
                totals[i] += phase["presented"]
                if i != 1:
                    self.assertEqual(phase["verdict"], "primary-consistent")
                    self.assertEqual(phase["zero"], phase["presented"])
                    self.assertEqual(phase["hardware"], phase["presented"])
                    self.assertGreaterEqual(phase["longest_zero"], row["streak_frames"])
                    self.assertTrue(phase["planes"])
                    for plane in phase["planes"]:
                        self.assertEqual(plane[2], 1 if row["pre_rotated"] else 8)
                        self.assertEqual(plane[4:6], row["buffer"])
                        self.assertEqual(plane[6:], [1080, 1920])
            if qualified:
                direct += 1
                self.assertGreaterEqual(
                    row["sustained_zero_after_close_ms"],
                    row["first_zero_after_close_ms"],
                )
        self.assertEqual((direct, flips, totals), (6, 2340, [889, 635, 1284]))


if __name__ == "__main__":
    unittest.main()
