"""Offline synthetic clocks and presentation records. No sysfs reads."""

import unittest

if __package__:
    from .odin3_compare.power import sample
    from .odin3_compare.power_window import audit_window
else:
    from odin3_compare.power import sample
    from odin3_compare.power_window import audit_window


def simulate(values, lag=0, cost=0):
    now = 10
    i = 0
    trace = []

    def read():
        nonlocal now, i
        if i % 4 in (1, 2):
            now += cost
        i += 1
        return values[i - 1]

    def sleep(delay):
        nonlocal now
        now += delay + (lag if i % 4 in (1, 2) else 0)

    result = sample(read, len(values) - 1, lambda: now, sleep, trace=trace)
    return result, trace


def records():
    result, points = simulate([-2, -4, -6])
    capture = dict(round_id="local", clock_id=1, midpoints_ns=points, summary=result,
                   actual_brightness=[[t, 90] for t in points])
    frames = [["presented", t - 1, t] for t in points]
    frames.insert(1, ["discarded", points[0] + 1, None])
    probe = dict(protocol="wp_presentation", scope="physical_opt_in", clock_id=1,
                 round_id="local", ok=True, fullscreen=True, frames=frames,
                 columns=["state", "submit_ns", "present_ns"],
                 measured=dict(submitted=4, presented=3, discarded=1, timed_out=0))
    return probe, capture


class PowerReplay(unittest.TestCase):
    def test_partial_plateau_keeps_energy(self):
        result, times = simulate([4]*60 + [8])
        self.assertEqual(result["energy_j"], 242)
        self.assertEqual(result["unchanged_intervals"], 59)
        self.assertEqual(result["longest_unchanged_s"], 59)
        self.assertEqual(len(times), 61)
        self.assertNotIn("midpoints_ns", result)
        self.assertTrue(any("等值" in w for w in result["warnings"]))

    def test_disjoint_plateaus_and_elapsed_time(self):
        result, _ = simulate([4, 4, 12, 12]*15 + [4], lag=0.5)
        self.assertEqual(result["unchanged_intervals"], 30)
        self.assertEqual(result["longest_unchanged_s"], 1.5)
        self.assertEqual(result["interval_s"], [0.5, 1.5])
        self.assertEqual(result["max_midpoint_lag_ms"], 500)
        self.assertEqual(result["energy_j"], 420)
        self.assertEqual(simulate([4, 4, 12, 12]*15 + [4])[0]["energy_j"], 480)

    def test_read_cost_and_finite_inputs(self):
        result, trace = simulate([-2, -4, -6], cost=0.24)
        self.assertEqual(result["max_read_ms"], 240)
        self.assertEqual(trace[1], 11_120_000_000)
        for value in (False, 0, float("inf"), float("nan"), -1):
            with self.subTest(value=value), self.assertRaises(ValueError):
                simulate([2, value])

    def test_clock_regression_does_not_publish_partial_trace(self):
        times = iter([0, 0, 0, -0.25, 1, 1])
        trace = []
        with self.assertRaises(ValueError):
            sample(lambda: 4, 1, times.__next__, lambda _: None, trace=trace)
        self.assertEqual(trace, [])

    def test_half_open_presentation_window(self):
        result = audit_window(*records())
        self.assertEqual(result["presented"], 2)
        self.assertEqual(result["brightness_raw"], 90)
        self.assertNotIn("local", str(result))
        self.assertNotIn("energy_j", result)
        self.assertTrue(any("不足" in w for w in result["warnings"]))

    def test_mismatched_sources(self):
        probe, capture = records()
        for change in (dict(scope="isolated"), dict(clock_id=True), dict(round_id="other"),
                       dict(ok=False), dict(fullscreen=False), dict(columns=[])):
            with self.subTest(change=change), self.assertRaises(ValueError):
                audit_window({**probe, **change}, capture)
        with self.assertRaises(ValueError):
            audit_window({"brightness_restored": True, "seconds": 91.7}, capture["summary"])

    def test_missing_or_changing_brightness(self):
        probe, capture = records()
        a, b, c = capture["actual_brightness"]
        for light in ([a, c], [a, [b[0], 80], c], [b, c], [a, b], []):
            with self.subTest(light=light), self.assertRaises(ValueError):
                audit_window(probe, dict(capture, actual_brightness=light))

    def test_shifted_or_partial_windows(self):
        probe, capture = records()
        a, b, c = capture["midpoints_ns"]
        for points in ([a, b], [a, b, c - 10**8], [a, b + 10**8, c], [a, a, c]):
            with self.assertRaises(ValueError):
                audit_window(probe, dict(capture, midpoints_ns=points))
        probe["frames"][0][2] += 1
        with self.assertRaises(ValueError):
            audit_window(probe, capture)

    def test_120hz_probe_does_not_cover_a_minute(self):
        probe, capture = records()
        result, points = simulate([4]*61)
        capture.update(summary=result, midpoints_ns=points, actual_brightness=[[t, 90] for t in points])
        probe["frames"] = [["presented", t - 1, t] for t in
                           (points[0] + i*10**9//120 for i in range(7200))]
        probe["measured"].update(submitted=7200, presented=7200, discarded=0)
        with self.assertRaisesRegex(ValueError, "超出正式呈现范围"):
            audit_window(probe, capture)

    def test_invalid_feedback(self):
        for row in (["timeout", 10_000_000_001, None], ["discarded", 10_000_000_001, 11],
                    ["presented", 10_000_000_001, 11_000_000_000]):
            probe, capture = records()
            probe["frames"][1] = row
            with self.assertRaises(ValueError):
                audit_window(probe, capture)


if __name__ == "__main__":
    unittest.main()
