#!/usr/bin/env python3
"""Tests for tools/odin3-1to1-overlay.py using synthetic images only."""

import json
import runpy
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import numpy as np
from PIL import Image

TOOLS = Path(__file__).resolve().parent
TOOL = TOOLS / "odin3-1to1-overlay.py"
overlay = runpy.run_path(str(TOOL))
analyze_arrays = overlay["analyze_arrays"]
align = overlay["align"]
diff_mask_at = overlay["diff_mask_at"]
hotspots = overlay["hotspots"]
write_diff_png = overlay["write_diff_png"]
PASS_THRESHOLD_PERCENT = overlay["PASS_THRESHOLD_PERCENT"]
DEFAULT_TOLERANCE = overlay["DEFAULT_TOLERANCE"]
DEFAULT_MAX_SHIFT = overlay["DEFAULT_MAX_SHIFT"]


def canvas(width=96, height=64, value=60):
    return np.full((height, width, 3), value, dtype=np.uint8)


def save_png(array, path):
    Image.fromarray(array, "RGB").save(path)


def shifted(image, dx, dy):
    """Return a copy of image shifted right by dx and down by dy (zeros outside)."""
    height, width = image.shape[:2]
    out = np.zeros_like(image)
    ys = slice(max(0, dy), min(height, height + dy))
    xs = slice(max(0, dx), min(width, width + dx))
    ysrc = slice(max(0, -dy), min(height, height - dy))
    xsrc = slice(max(0, -dx), min(width, width - dx))
    out[ys, xs] = image[ysrc, xsrc]
    return out


class OverlayTests(unittest.TestCase):
    def test_identical_images_score_zero(self):
        image = canvas()
        result = analyze_arrays(image, image.copy())
        self.assertEqual(result["offset"], [0, 0])
        self.assertEqual(result["diff_pixels"], 0)
        self.assertEqual(result["diff_percent"], 0.0)
        self.assertTrue(result["within_threshold"])
        self.assertIsNone(result["diff_bbox"])
        self.assertIsNone(result["hotspot_bbox"])
        self.assertEqual(result["hotspots"], [])

    def test_defaults_and_help_are_documented(self):
        self.assertEqual(DEFAULT_TOLERANCE, 16)
        self.assertEqual(DEFAULT_MAX_SHIFT, 8)
        self.assertEqual(PASS_THRESHOLD_PERCENT, 1.0)
        help_text = subprocess.run(
            [sys.executable, "-X", "utf8", "-B", str(TOOL), "--help"],
            capture_output=True, text=True, encoding="utf8",
        ).stdout
        self.assertIn("--tolerance", help_text)
        self.assertIn("--max-shift", help_text)
        self.assertIn("default 16", help_text)
        self.assertIn("<= 1.0", help_text)

    def test_tolerance_boundary(self):
        base = canvas(value=100)
        odin = base.copy()
        odin[15:25, 20:32] = 108  # 10 x 12 = 120 pixels, channel difference 8
        strict = analyze_arrays(base, odin, tolerance=7)
        equal = analyze_arrays(base, odin, tolerance=8)
        loose = analyze_arrays(base, odin, tolerance=16)
        self.assertEqual(strict["diff_pixels"], 120)
        self.assertEqual(strict["diff_percent"], round(120 / (96 * 64) * 100, 4))
        self.assertEqual(equal["diff_pixels"], 0)  # 8 is not > 8
        self.assertEqual(loose["diff_pixels"], 0)

    def test_hotspot_bbox_and_percent(self):
        base = canvas(value=40)
        odin = base.copy()
        odin[10:30, 20:40] = 240  # 400 pixels
        result = analyze_arrays(base, odin, tolerance=16)
        self.assertEqual(result["diff_pixels"], 400)
        self.assertEqual(result["diff_bbox"], [20, 10, 40, 30])
        self.assertEqual(result["hotspot_bbox"], [20, 10, 40, 30])
        self.assertEqual(result["hotspots"][0]["pixels"], 400)
        self.assertEqual(result["hotspots"][0]["share"], 1.0)
        self.assertEqual(result["diff_percent"], round(400 / (96 * 64) * 100, 4))
        self.assertFalse(result["within_threshold"])

    def test_alignment_search_recovers_shift(self):
        rng = np.random.default_rng(20261220)
        official = rng.integers(0, 256, size=(64, 96, 3), dtype=np.uint8)
        odin = shifted(official, 3, -2)
        result = analyze_arrays(official, odin, max_shift=8)
        self.assertEqual(result["offset"], [-3, 2])
        self.assertEqual(result["diff_pixels"], 0)
        self.assertEqual(result["diff_percent"], 0.0)
        self.assertEqual(result["compared_pixels"], 93 * 62)
        self.assertTrue(result["within_threshold"])
        # A bounded search cannot reach the true shift and must stay inside its range.
        bounded = analyze_arrays(official, odin, max_shift=2)
        self.assertLessEqual(abs(bounded["offset"][0]), 2)
        self.assertLessEqual(abs(bounded["offset"][1]), 2)
        self.assertGreater(bounded["diff_pixels"], 0)

    def test_max_shift_zero_keeps_offset_zero(self):
        rng = np.random.default_rng(7)
        official = rng.integers(0, 256, size=(64, 96, 3), dtype=np.uint8)
        odin = shifted(official, 1, 0)
        result = analyze_arrays(official, odin, max_shift=0)
        self.assertEqual(result["offset"], [0, 0])
        self.assertEqual(result["compared_pixels"], 96 * 64)
        self.assertGreater(result["diff_pixels"], 0)

    def test_multiple_hotspots_primary_is_largest(self):
        base = canvas(value=30)
        odin = base.copy()
        odin[10:30, 10:30] = 220  # 400 pixels, the primary hotspot
        odin[40:48, 70:78] = 220  # 64 pixels, a second hotspot
        result = analyze_arrays(base, odin, block=16, hotspot_min_share=0.10)
        self.assertEqual(result["diff_pixels"], 464)
        self.assertEqual(result["diff_bbox"], [10, 10, 78, 48])
        self.assertEqual(result["hotspot_bbox"], [10, 10, 30, 30])
        self.assertEqual(result["hotspots"][0]["pixels"], 400)
        self.assertGreaterEqual(len(result["hotspots"]), 2)
        self.assertEqual(result["hotspots"][1]["bbox"], [70, 40, 78, 48])
        self.assertEqual(result["hotspots"][1]["pixels"], 64)

    def test_hotspots_fall_back_to_overall_bbox(self):
        mask = np.zeros((64, 96), dtype=bool)
        mask[5, 7] = True
        mask[60, 90] = True
        found = hotspots(mask, block=16, min_share=0.5)
        self.assertEqual(len(found), 1)
        self.assertEqual(found[0]["bbox"], [7, 5, 91, 61])
        self.assertEqual(found[0]["pixels"], 2)

    def test_one_percent_boundary(self):
        base = canvas(100, 100, value=50)
        at_limit = base.copy()
        at_limit[0, 0:100] = 250  # 100 of 10,000 pixels = exactly 1.0%
        at_limit_result = analyze_arrays(base, at_limit, max_shift=0)
        self.assertEqual(at_limit_result["diff_pixels"], 100)
        self.assertEqual(at_limit_result["diff_percent"], 1.0)
        self.assertTrue(at_limit_result["within_threshold"])
        over = base.copy()
        over[0, 0:100] = 250
        over[1, 0] = 250  # 101 pixels = 1.01%
        over_result = analyze_arrays(base, over, max_shift=0)
        self.assertEqual(over_result["diff_pixels"], 101)
        self.assertEqual(over_result["diff_percent"], 1.01)
        self.assertFalse(over_result["within_threshold"])

    def test_size_mismatch_and_bad_parameters_rejected(self):
        with self.assertRaises(ValueError) as caught:
            analyze_arrays(canvas(96, 64), canvas(64, 64))
        self.assertIn("same resolution", str(caught.exception))
        with self.assertRaises(ValueError):
            analyze_arrays(canvas(), canvas(), tolerance=256)
        with self.assertRaises(ValueError):
            analyze_arrays(canvas(), canvas(), max_shift=-1)
        with self.assertRaises(ValueError):
            analyze_arrays(canvas(), canvas(), hotspot_min_share=1.5)

    def test_cli_end_to_end_writes_json_and_png(self):
        with tempfile.TemporaryDirectory() as temporary:
            tmp = Path(temporary)
            official = canvas(128, 96, value=70)
            odin = official.copy()
            odin[20:32, 30:42] = 240  # 144 of 12,288 pixels = 1.1719%
            official_path = tmp / "official.png"
            odin_path = tmp / "odin3.png"
            save_png(official, official_path)
            save_png(odin, odin_path)
            diff_path = tmp / "diff.png"
            blend_path = tmp / "blend.png"
            json_path = tmp / "result.json"
            proc = subprocess.run(
                [
                    sys.executable, "-X", "utf8", "-B", str(TOOL),
                    str(official_path), str(odin_path),
                    "--tolerance", "16", "--max-shift", "2",
                    "--out-diff", str(diff_path),
                    "--out-blend", str(blend_path),
                    "--json-out", str(json_path),
                ],
                capture_output=True, text=True, encoding="utf8",
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            data = json.loads(json_path.read_text(encoding="utf8"))
            self.assertEqual(data["width"], 128)
            self.assertEqual(data["height"], 96)
            self.assertEqual(data["tolerance"], 16)
            self.assertEqual(data["offset"], [0, 0])
            self.assertEqual(data["diff_pixels"], 144)
            self.assertEqual(data["compared_pixels"], 128 * 96)
            self.assertEqual(data["diff_percent"], round(144 / (128 * 96) * 100, 4))
            self.assertFalse(data["within_threshold"])
            self.assertEqual(data["diff_bbox"], [30, 20, 42, 32])
            self.assertEqual(data["hotspot_bbox"], [30, 20, 42, 32])
            self.assertIn("diff_percent=", proc.stdout)
            self.assertTrue(diff_path.exists())
            self.assertTrue(blend_path.exists())
            with Image.open(diff_path) as image:
                self.assertEqual(image.size, (128, 96))
                rgb = np.asarray(image.convert("RGB"))
            red_r, red_g, red_b = (int(v) for v in rgb[25, 35])
            self.assertGreater(red_r, 200)
            self.assertLess(red_g, 120)
            grey_r, grey_g, grey_b = (int(v) for v in rgb[5, 5])
            self.assertLessEqual(abs(grey_r - grey_g), 2)
            self.assertLessEqual(abs(grey_g - grey_b), 2)

    def test_cli_rejects_size_mismatch(self):
        with tempfile.TemporaryDirectory() as temporary:
            tmp = Path(temporary)
            save_png(canvas(96, 64), tmp / "a.png")
            save_png(canvas(64, 64), tmp / "b.png")
            proc = subprocess.run(
                [sys.executable, "-X", "utf8", "-B", str(TOOL), str(tmp / "a.png"), str(tmp / "b.png"),
                 "--out-diff", str(tmp / "diff.png")],
                capture_output=True, text=True, encoding="utf8",
            )
            self.assertEqual(proc.returncode, 2)
            self.assertIn("image sizes differ", proc.stderr)


if __name__ == "__main__":
    unittest.main()
