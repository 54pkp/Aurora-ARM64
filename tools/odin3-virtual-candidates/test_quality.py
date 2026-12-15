"""Offline checks for feedback timing, frame callbacks and renderer evidence."""

import unittest
from types import SimpleNamespace
from unittest.mock import patch

from stages import summarize_stage
from test_summary import group, sample
from test_virtual_candidates import runner, probe, analysis


class Timing(unittest.TestCase):
    def test_round_scope(self):
        base = dict(sample(), round=1)
        for hz in (60, 120):
            a = dict(sample(hz), round=1)
            b = dict(sample(hz, rate=10**9 // hz - 300), round=1)
            g = group(a, b)
            self.assertEqual((g["verified_runs"], len(g["series"])), (2, 2))
        mixed = group(base, dict(sample(rate=0), round=1))
        self.assertEqual((mixed["verified_runs"], len(mixed["observations"])), (1, 1))

    def test_clock_label_must_match_feedback(self):
        for hz in (60, 120):
            for period in (10**9 // hz, 10**9 // hz - 300):
                row = sample(hz, rate=period)
                self.assertEqual(group(row)["verified_runs"], 1)
                exact = row["feedback_clock"] == "matched"
                row["feedback_clock"] = "approximate" if exact else "matched"
                self.assertEqual(group(row)["verified_runs"], 0)

    def test_excluded_copy_does_not_cancel_original(self):
        a = dict(sample(), round=2)
        for other in (dict(a, elapsed=8), dict(a, status="failed"), dict(a, gpu=False)):
            self.assertEqual(group(a, other)["verified_runs"], 1)
        self.assertEqual(group(a, dict(sample(seed=2), round=2))["verified_runs"], 0)

    def test_invalid_round(self):
        for bad in (-1, True, 1.5):
            self.assertEqual(group(dict(sample(), round=bad))["verified_runs"], 0)

    def test_no_display_no_latency(self):
        for seen in (0, 1):
            row = dict(sample(), presented=seen, status="failed", discarded=180-seen, vsync=seen)
            del row["cadence"]
            header = group(row)["runs"][0]["declared"]
            self.assertIsNone(header["interval_ms"])
            self.assertIsNone(header["long"])
            self.assertEqual(header["latency_ms"] is None, seen == 0)

    def test_negative_wait(self):
        row = sample(dropped=[4])
        row["cadence"]["rows"][4][7] = -1
        self.assertEqual(group(row)["verified_runs"], 0)

    def test_half_ns_jitter(self):
        row = sample(dropped=[179])
        # 178 intervals: alternating integer gaps, absolute deviations all 0.5 ns.
        t = 0
        for index, frame in enumerate(row["cadence"]["rows"][:-1]):
            if index:
                frame[3] = 16_666_666 + index % 2
                t += frame[3]
            frame[2] = t
        metrics = group(row)["series"][0]["metrics"]
        self.assertEqual(metrics["jitter_p95_ms"], 0.0000005)

    def test_software_markers_excluded(self):
        for text in ("GL_RENDERER: SwiftShader Device (Subzero)", "using swrast_dri.so"):
            g = group(dict(sample(), probe_log=summarize_stage(text)))
            self.assertTrue(g["software_hint"])
            self.assertEqual(g["verified_runs"], 0)
        title = summarize_stage('xdg_toplevel#4.set_title("SwiftShader")')
        self.assertNotIn("software_renderer", title["signals"])


HEADER = ("Aurora: native Wayland viewport confirmed\n"
          "zwp_linux_buffer_params_v1#1.create_immed(new id wl_buffer#2, 1920, 1080, 0)\n"
          "wl_shm_pool#5.create_buffer(new id wl_buffer#6, 0, 1920, 1080, 7680, 0)\n")
DETACH = "wl_surface#3.attach(nil, 0, 0)\nwl_surface#3.commit()\n"


def frame(cb, surface=3, buffer=2):
    return (f"wl_surface#{surface}.frame(new id wl_callback#{cb})\n"
            f"wl_surface#{surface}.attach(wl_buffer#{buffer}, 0, 0)\n"
            f"wl_surface#{surface}.commit()\nwl_callback#{cb}.done(123)\n")


VALID = HEADER + frame(7) + frame(8)


class Surface(unittest.TestCase):
    def ui(self, start, steady=None):
        proc = SimpleNamespace(pid=1, poll=lambda: None)
        trial = runner.Trial(SimpleNamespace(test="ui", name="wayfire", hz=60), probe,
                             {"gpu": lambda pid: True}, analysis, None)
        trial.logs = {"aurora": object()}
        trial.spawn = lambda *args: proc
        trial.cut = lambda phase: None
        readings = [start.encode(), (start if steady is None else steady).encode()]
        with patch.object(runner, "prefix", side_effect=readings), \
             patch.object(runner, "stats", return_value=(0, None)), \
             patch.object(runner.time, "sleep"), \
             patch.object(runner.time, "monotonic", side_effect=[0, 1, 6]):
            trial.ui(proc, {})
        return trial.out

    def test_still_mapped_static_window(self):
        for dialect in ("#", "@"):
            result = self.ui(VALID.replace("#", dialect))
            self.assertEqual(result["full_size_callbacks"], 2)
            self.assertTrue(result["dma"])

    def test_create_only_and_shm(self):
        with self.assertRaises(runner.Failure):
            self.ui(HEADER + frame(7, buffer=6) + frame(8, buffer=6))

    def test_no_commit(self):
        with self.assertRaises(runner.Failure):
            self.ui(VALID.replace("wl_surface#3.commit()", ""))

    def test_only_protocol_arguments(self):
        trace = HEADER + "".join(f'xdg_toplevel#5.set_title("{s}")\n'
                                 for s in (frame(7) + frame(8)).splitlines())
        with self.assertRaises(runner.Failure):
            self.ui(trace)

    def test_split_surfaces(self):
        with self.assertRaises(runner.Failure):
            self.ui(HEADER + frame(7) + frame(8, surface=10))

    def test_detach_before_commit(self):
        with self.assertRaises(runner.Failure):
            self.ui(VALID.replace("wl_surface#3.commit()\n", DETACH))

    def test_teardown_during_steady_window(self):
        for end in (DETACH, "wl_surface#3.destroy()\n", frame(11, buffer=6)):
            with self.assertRaises(runner.Failure):
                self.ui(VALID, VALID + end)

    def test_late_done_does_not_count_for_new_mapping(self):
        old = frame(7).split("wl_callback#7.done")[0]
        with self.assertRaises(runner.Failure):
            self.ui(HEADER + old + DETACH + frame(8) + "wl_callback#7.done(123)\n")
