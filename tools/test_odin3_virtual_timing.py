"""Run directly with Python 3. Synthetic input only."""
import json
import os
import runpy
import time
from types import SimpleNamespace
from unittest import mock
import subprocess
import sys
import unittest
from pathlib import Path

MODULE = Path(__file__).resolve().parent / "odin3_compare" / "virtual_timing.py"
diagnose = runpy.run_path(str(MODULE))["diagnose"]


def probe(n=2, hz=60):
    rows = []
    for i in range(n):
        submit = 123456789012345 + i*1_000_000_000//hz
        rows.append([i, "presented", submit, submit+2_000_000, 2_000_000,
                     submit-rows[-1][2] if i else None, 80_000, 10_000, 2_010_000, 0, 0, 0])
    return dict(protocol="wp_presentation", scope="isolated", clock_id=1, hz=hz,
                fullscreen=True, size=[1920, 1080], buffer=[1080, 1920], wl_transform=3,
                rgb_bits=[8]*3, submit_point="before_eglSwapBuffers", ok=True,
                measured=dict(submitted=n, presented=n, discarded=0, timed_out=0),
                columns=("slot state submit_ns present_ns submit_to_present_ns interval_ns "
                         "swap_ns late_ns feedback_delay_ns refresh_ns sequence flags").split(),
                frames=rows)


def scanout(data):
    report = {k: data[k] for k in ("size", "hz", "buffer", "wl_transform", "rgb_bits", "measured")}
    report["phases"] = {}
    for name, start in zip(("full", "menu", "resumed"), (0, 20, 40)):
        ends = [data["frames"][i][3] for i in (start, start+15)]
        report["phases"][name] = dict(window_ns=ends, presented=16, interval_ms=[16.667]*3)
    return dict(report=report, pre_rotate=True, scope="virtual", control_no_menu=False)


class Timing(unittest.TestCase):
    def test_equal_intervals_different_sources(self):
        for pre in (False, True):
            a = probe()
            b = a["frames"][1]
            delta = 19_440_000 - b[5]
            b[3] += delta
            b[5] += delta
            if pre:
                b[2] += delta
                b[7] += delta-11
            else:
                b[4] += delta
                b[8] += delta
            result = diagnose(a)["measured"]
            p = result["p99"]
            self.assertEqual(p["interval_ns"], 19_440_000)
            self.assertEqual(p["delta_wait_ns"], 0 if pre else delta)
            self.assertEqual(p["sampling_residual_ns"], 11 if pre else 0)
            self.assertEqual(p["submit_gap_ns"] + p["delta_wait_ns"], p["interval_ns"])
            self.assertEqual(p["delta_feedback_tail_ns"], 0)
            self.assertEqual(result["over_1_5_submission_periods"], 0)
            self.assertEqual(result["slot_offset_span_ns"], delta)

    def test_signed_wait_change_swap_is_not_additive(self):
        data = probe()
        a, b = data["frames"]
        a[6] = 18_000_000
        b[2] += 2_000_000
        b[4] -= 2_000_000
        b[7] += 2_000_000
        p = diagnose(data)["measured"]["p95"]
        self.assertEqual((p["submit_gap_ns"], p["delta_wait_ns"]), (18_666_666, -2_000_000))
        self.assertEqual(p["max_prior_swap_ns"], 18_000_000)
        self.assertEqual(p["interval_ns"], 16_666_666)

    def test_discard_is_not_skipped_slot(self):
        d = probe(3, 120)
        a, b, c = d["frames"]
        b[1], b[3:6], b[6], b[9:] = "discarded", [None]*3, 6_000_000, [None]*3
        c[5] = c[3]-a[3]
        d["measured"].update(presented=2, discarded=1)
        p = diagnose(d)["measured"]["p99"]
        self.assertEqual((p["discarded_between"], p["skipped_slots"]), (1, 0))
        self.assertEqual((p["max_submit_step_ns"], p["max_prior_swap_ns"]), (8_333_333, 6_000_000))
        del d["frames"][1]
        d["measured"].update(submitted=2, discarded=0)
        p = diagnose(d)["measured"]["p99"]
        self.assertEqual((p["discarded_between"], p["skipped_slots"]), (0, 1))

    def test_strict_long_gap_and_unspecified_refresh(self):
        for ns in (12_500_000, 12_500_001):
            d = probe(hz=120)
            b = d["frames"][1]
            for field in (3, 4, 8):
                b[field] += ns-b[5]
            b[5] = ns
            s = diagnose(d)["measured"]
            self.assertEqual(s["over_1_5_submission_periods"], ns > 12_500_000)
            self.assertIsNone(s["reported_period_ns"])
            for r in d["frames"]:
                r[9] = 8_333_333
            self.assertEqual(diagnose(d)["measured"]["reported_period_ns"], 8_333_333)
            b[9] = 8_333_334
            self.assertIsNone(diagnose(d)["measured"]["reported_period_ns"])

    def test_pair_same_run_and_control(self):
        d = probe(60)
        s = scanout(d)
        self.assertNotIn("menu", diagnose(d))
        self.assertEqual(diagnose(d, s)["menu"]["intervals"], 15)
        s["control_no_menu"] = s["report"]["control_no_menu"] = True
        self.assertNotIn("menu", diagnose(d, s))
        self.assertIn("control", diagnose(d, s))

    def test_menu_tail_below_long_threshold_and_boundary_excluded(self):
        d = probe(60)
        s = scanout(d)
        for i, extra in [(20, 10_000_000), (26, 2_773_333)]:
            for r in d["frames"][i:]:
                for k in (3, 4, 8):
                    r[k] += extra
            d["frames"][i][5] += extra
        for name, i in (("menu", 20), ("resumed", 40)):
            s["report"]["phases"][name]["window_ns"] = [d["frames"][j][3] for j in (i, i+15)]
        s["report"]["phases"]["menu"]["interval_ms"] = [16.667, 19.44, 19.44]
        result = diagnose(d, s)
        self.assertEqual(result["measured"]["over_1_5_submission_periods"], 1)
        self.assertEqual(result["menu"]["over_1_5_submission_periods"], 0)
        self.assertEqual(result["menu"]["p99"]["delta_wait_ns"], 2_773_333)

    def test_no_mismatched_phases(self):
        d = probe(60)
        for key, bad in [("presented", 15), ("interval_ms", [16.667, 16.667, 19.44]),
                         ("window_ns", [1, 2]), ("window_ns", scanout(d)["report"]["phases"]["full"]["window_ns"])]:
            s = scanout(d)
            s["report"]["phases"]["menu"][key] = bad
            with self.subTest(key=key), self.assertRaises(ValueError):
                diagnose(d, s)

    def test_invalid_or_partial_trace(self):
        for field, value in [("clock_id", True), ("clock_id", 0), ("scope", "physical_opt_in"),
                             ("ok", False), ("submit_point", "after"), ("wl_transform", 0)]:
            with self.subTest(field=field), self.assertRaises(ValueError):
                diagnose(dict(probe(), **{field: value}))
        for idx, bad in [(0, 0), (1, "timeout"), (4, 8), (5, 1), (6, -1), (7, True)]:
            d = probe()
            d["frames"][1][idx] = bad
            with self.assertRaises(ValueError):
                diagnose(d)
        d = probe()
        d["columns"].append("slot")
        with self.assertRaises(ValueError):
            diagnose(d)

    def test_replay_only_after_private_scanout(self):
        scan = runpy.run_path(str(MODULE.parents[1] / "odin3-scanout-test.py"))
        for hz in (60, 120):
            for control in (False, True):
                data = probe(hz*5, hz)
                data.update(swap_interval_min=0)
                base = data["frames"][0][2]
                edges = [base + delta*1_000_000 for delta in (1300, 1310, 2700, 2710)]
                args = SimpleNamespace(control=control, pre_rotate=True)
                with mock.patch.object(time, "CLOCK_MONOTONIC", 1, create=True):
                    report = scan["summarize"](data, edges, control=control)
                detail = scan["explain_timing"](data, report, args)
                self.assertEqual(detail["control" if control else "menu"]["intervals"],
                                 report["phases"]["menu"]["presented"]-1)
                self.assertNotIn(str(base), json.dumps(detail))
                data["scope"] = "physical_opt_in"
                with self.assertRaises(ValueError):
                    scan["explain_timing"](data, report, args)

    def test_cli_refuses_live_or_untimed_measurements(self):
        scan = runpy.run_path(str(MODULE.parents[1] / "odin3-scanout-test.py"))
        for extra in (["--panel"], ["--rehearse", "--stress"], ["--rehearse", "--pages"]):
            with (mock.patch.object(os, "geteuid", return_value=1000, create=True),
                  mock.patch("sys.argv", ["test", "fixture", "sway-vk", "--explain-timing", *extra]),
                  self.assertRaisesRegex(RuntimeError, "pacing controls")):
                scan["main"]()

    def test_worst_is_independent_of_the_percentile(self):
        data = probe(101)
        last = data["frames"][-1]
        for index in (3, 4, 5, 8):
            last[index] += 16_666_667
        summary = diagnose(data)["measured"]
        self.assertLess(summary["p99"]["interval_ns"], 17_000_000)
        self.assertGreater(summary["worst"]["interval_ns"], 33_000_000)
        self.assertEqual(summary["over_1_5_submission_periods"], 1)
        self.assertEqual(summary["worst"]["delta_wait_ns"], 16_666_667)

    def test_cli_redacts_and_rejects_summaries(self):
        d = probe(60)
        d["note"] = "PRIVATE_CANARY"
        for payload, ok in [(d, True), (dict(probe=d, scanout=scanout(d)), True),
                            (scanout(d), False), ({"scope": d["note"]}, False)]:
            run = subprocess.run([sys.executable, "-I", "-B", str(MODULE)], capture_output=True,
                                 input=json.dumps(payload).encode(), timeout=10)
            self.assertEqual(run.returncode == 0, ok)
            for secret in (b"123456789012345", b"PRIVATE_CANARY", b"Traceback"):
                self.assertNotIn(secret, run.stdout + run.stderr)
            if ok:
                self.assertEqual(json.loads(run.stdout)["measured"]["p99"]["rank"], 59)


if __name__ == "__main__":
    unittest.main()
