"""Offline generated samples for timing.py. None of these arrays are device data."""

import json
import math
import unittest

from timing import analyze_intervals


def synthetic(count, positions, hz=60):
    values = [1000 / hz] * count
    for i in positions:
        values[i] *= 2
    return values


class TimingTest(unittest.TestCase):
    def test_strict_threshold_and_nearest_rank(self):
        for hz, threshold in ((60, 25), (120, 12.5)):
            with self.subTest(hz=hz):
                above = math.nextafter(threshold, math.inf)
                result = analyze_intervals([threshold, above, 1], hz)
                self.assertEqual(result["threshold_ms"], threshold)
                self.assertEqual(result["long_indices"], [1])
                self.assertEqual(result["interval_ms"], [threshold, above, above])

    def test_bursts_are_not_one_interval_cycles(self):
        result = analyze_intervals(synthetic(20, range(6)), 60)
        self.assertEqual(result["bursts"], [{"start": 0, "length": 6}])
        self.assertEqual(result["periodicity"]["status"], "insufficient")
        self.assertEqual(result["periodicity"]["start_gaps"], [])

    def test_same_aggregate_different_order(self):
        # Identical empirical distributions can hide very different spacing.
        samples = [
            [10, 35, 59, 85, 110, 135, 160],
            [2, 16, 30, 47, 52, 97, 151],
            [0, 1, 2, 3, 176, 177, 178],
        ]
        runs = [analyze_intervals(synthetic(179, s), 60) for s in samples]
        for r in runs:
            self.assertEqual(r["interval_ms"], runs[0]["interval_ms"])
            self.assertEqual(r["long"], 7)
            json.dumps(r, allow_nan=False)
        self.assertEqual(runs[0]["periodicity"]["period_intervals"], 25)
        self.assertEqual(runs[0]["periodicity"]["status"], "candidate")
        self.assertEqual(runs[1]["periodicity"]["status"], "irregular")
        self.assertEqual(runs[2]["periodicity"]["status"], "insufficient")
        self.assertEqual(runs[2]["bursts"], [
            {"start": 0, "length": 4}, {"start": 176, "length": 3}
        ])
        self.assertEqual(runs[2]["edges"], {
            "width": 17, "head_long": 4, "middle_long": 0, "tail_long": 3
        })

    def test_120hz_burst_starts(self):
        positions = [i + j for i in range(4, 359, 50) for j in (0, 1)]
        result = analyze_intervals(synthetic(359, positions, 120), 120)
        self.assertEqual(result["periodicity"]["period_intervals"], 50)
        self.assertEqual(result["long"], 16)
        self.assertEqual(len(result["bursts"]), 8)

    def test_short_cycles_require_exact_repeat(self):
        exact = analyze_intervals(synthetic(20, [0, 4, 8, 12, 16]), 60)
        self.assertEqual(exact["periodicity"]["period_intervals"], 4)
        jitter = analyze_intervals(synthetic(20, [0, 4, 8, 13, 16]), 60)
        self.assertEqual(jitter["periodicity"]["status"], "irregular")

    def test_skip_warmup_before_indexing(self):
        data = [88, 0] + synthetic(20, [1, 2, 17, 18])
        result = analyze_intervals(iter(data), 60, warmup=2)
        self.assertEqual(result["count"], 20)
        self.assertEqual(result["nonpositive"], 0)
        self.assertEqual(result["long_indices"], [1, 2, 17, 18])
        self.assertEqual(result["edges"], {
            "width": 2, "head_long": 1, "middle_long": 2, "tail_long": 1
        })

    def test_invalid_clock_suppresses_pattern(self):
        data = synthetic(40, [2, 7, 12, 17, 22])
        data[:2] = [0, -4.5]
        result = analyze_intervals(data, 60)
        self.assertEqual(result["nonpositive_indices"], [0, 1])
        self.assertEqual(result["long"], 5)
        self.assertEqual(result["periodicity"]["status"], "invalid-clock")
        self.assertIsNone(result["periodicity"]["period_intervals"])

    def test_empty_single_and_smooth_series(self):
        empty = analyze_intervals([17], 60, warmup=1)
        self.assertEqual(empty["count"], 0)
        self.assertIsNone(empty["interval_ms"])
        self.assertIsNone(empty["max_ms"])
        self.assertIsNone(analyze_intervals([32], 60)["edges"])
        smooth = analyze_intervals([8.333] * 359, 120)
        self.assertEqual(smooth["long"], 0)
        self.assertEqual(smooth["warnings"], [])

    def test_refuse_invalid_arguments(self):
        for hz in (0, -60, True, "60", None, math.inf, math.nan, 5e-324, 10**999):
            with self.subTest(hz=hz), self.assertRaises(ValueError):
                analyze_intervals([16], hz)
        for data in (None, 2, b"abc", "abc", {16}, {}, [None], [True], ["8"],
                     [math.nan], [math.inf], [-math.inf], [10**999]):
            with self.subTest(data=data), self.assertRaises(ValueError):
                analyze_intervals(data, 60)
        for warm in (-1, 1.0, True, 2):
            with self.subTest(warm=warm), self.assertRaises(ValueError):
                analyze_intervals([16], 60, warmup=warm)


if __name__ == "__main__":
    unittest.main()
