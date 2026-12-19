"""Offline regressions for the anonymous D3D11 teardown evidence."""
import runpy
import unittest
from pathlib import Path


evidence = runpy.run_path(str(Path(__file__).with_name("odin3-compat-test.py")))["d3d_evidence"]
TITLE = "d3d11 presented=180 feature=b000 wayland=1 x11=0"


class D3DTeardownTest(unittest.TestCase):
    def test_three_independent_receipts(self):
        lines = ["odin-stage: presented-180", "odin-stage: released", "odin-stage: destroyed"]
        for i in range(4):
            result = evidence("\r\n".join(lines[:i]), set(), [])
            for j, key in enumerate(("presented_180", "after_release", "after_destroy_window")):
                self.assertEqual(result[key], "observed" if j < i else "unknown")

    def test_old_title_does_not_prove_teardown(self):
        result = evidence("", {TITLE}, [{"name": TITLE}, {"name": "launcher"}])
        self.assertEqual(result["presented_180"], "observed")
        self.assertEqual(result["after_release"], "unknown")
        self.assertEqual(result["after_destroy_window"], "unknown")
        self.assertEqual(result["sample_windows_after_exit"], 1)

    def test_stdout_loss_and_forced_stop_are_unknown(self):
        self.assertEqual(evidence("", set(), None), {
            "presented_180": "unknown", "after_release": "unknown",
            "after_destroy_window": "unknown", "sample_windows_after_exit": None,
        })

    def test_exact_lines_and_separate_surface_evidence(self):
        result = evidence("noise odin-stage: released\nodin-stage: destroyed",
                          {TITLE.replace("180", "1800")}, [{"name": "Odin D3D11"}])
        self.assertEqual(result["presented_180"], "unknown")
        self.assertEqual(result["after_release"], "unknown")
        self.assertEqual(result["after_destroy_window"], "observed")
        self.assertEqual(result["sample_windows_after_exit"], 1)
        self.assertEqual(evidence(TITLE, set(), [{"name": "wineconsole"}])["sample_windows_after_exit"], 0)
