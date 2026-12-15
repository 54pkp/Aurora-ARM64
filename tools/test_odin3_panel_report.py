"""Summary invariants. No device, session, or graphics libraries needed."""

import json
import runpy
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
panel = runpy.run_path(str(ROOT / "tools/odin3-panel-report.py"))


def example_trial():
    # Synthetic 120 Hz totals with one loss inside the menu, two outside.
    names = panel["PHASES"]
    phases = {}
    for name in names:
        menu = name == "menu"
        peak = 16.667 if menu else 8.333
        phases[name] = dict(
            submitted=31 if menu else 30, presented=30, discarded=int(menu), timed_out=0,
            zero=0 if menu else 30, longest_zero=0 if menu else 30, hardware=30,
            long=int(menu), interval_ms=[8.333, 8.333, peak], max_interval_ms=peak,
            latency_ms=[3, 4, 5], window_ns=[123, 456], _feedback=[[1, 123]],
            spacing={"long_events": [{"present_ns": 123, "path": "private-marker"}]},
        )
    report = dict(
        hz=120, buffer=[1080, 1920], wl_transform=1, rgb_bits=[8]*3, alpha_bits=8,
        opening_ms=20, teardown_ms=30, first_zero_after_close_ms=9.787,
        first_zero_by_present_after_close_ms=1.465, first_inflight_zero_after_close_ms=1.465,
        sustained_zero_after_close_ms=9.787, paced_zero_after_close_ms=9.787,
        zero_copy_interruption=None, streak_frames=30, phases=phases,
        measured=dict(submitted=123, presented=120, discarded=2, timed_out=1,
                      missed_slots=0, zero_copy=71, vsync=120, hw_clock=120, hw_completion=120),
        pacing=dict(intervals=119, interval_ms=[8.333, 8.333, 16.667],
                    max_interval_ms=25, long=2, long_outside_stable=1,
                    long_duration_ns=41_666_667, long_excess_ms=25, missed_slots_between=0,
                    discarded_outside_stable=1, timed_out_outside_stable=1,
                    long_events=[{"label": "private-marker"}]),
    )
    physical = {k: dict(samples=[{}], verdict="insufficient") for k in names}
    return dict(
        name="sway-vk", scope="panel", lab="on", pre_rotate=True, output_hz=120,
        report=report, scanout=dict(scope="panel", physical=physical),
        observations={k: [{"planes": []}] for k in names},
        resources={k: dict(time_ns=i*10**9, ticks=i, pss_kb=50) for i, k in enumerate(names)},
        tick_hz=100, log_counts={"atomic commit failed": 0}, title="private-marker",
    )


class PanelEvidence(unittest.TestCase):
    def test_refresh_periods_survive_without_feedback_timestamps(self):
        trial = example_trial()
        phase = trial["report"]["phases"]["menu"]
        self.assertNotIn("refresh_ns", panel["summarize"](trial)["phases"]["menu"])
        phase["refresh_ns"] = [0, 8333333]
        out = panel["summarize"](trial)["phases"]["menu"]
        self.assertEqual(out["refresh_ns"], [0, 8333333])
        self.assertFalse({"window_ns", "_feedback", "spacing"} & out.keys())
        for bad in ([], [True], [-1], [2**32], [1.0], [1, 1], [2, 1], list(range(31))):
            phase["refresh_ns"] = bad
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                panel["summarize"](trial)

    def test_only_verified_progressive_panel_timing_is_retained(self):
        mode = dict(width=1080, height=1920, refresh_mhz=120160,
                    clock_khz=288384, htotal=1200, vtotal=2000)
        self.assertNotIn("panel_timing", panel["summarize"](example_trial()))
        good = dict(example_trial(), panel_timing=mode)
        self.assertEqual(panel["summarize"](good)["panel_timing"], mode)
        for changed in (dict(refresh_mhz=120000), dict(vtotal=0), dict(hz=120),
                        dict(refresh_mhz=60080, clock_khz=144192)):
            with self.assertRaises(ValueError):
                panel["summarize"](dict(good, panel_timing=dict(mode, **changed)))

    def test_aggregate_pacing_and_close_evidence_without_raw_events(self):
        rows = [{"start": True, "brightness": 5}, {"trial": example_trial()},
                {"end": True, "brightness": 5, "secs": 1}]
        raw = b"\n".join(json.dumps(x).encode() for x in rows)
        result = panel["overview"](raw)
        archive = json.dumps(result, allow_nan=False)
        for key in ("private-marker", "long_events", "_feedback", "window_ns", "present_ns"):
            self.assertNotIn(key, archive)
        run, = result["runs"]
        self.assertEqual(run["hz"], 120)
        self.assertEqual(run["first_zero_by_present_after_close_ms"], 1.465)
        self.assertEqual(run["first_inflight_zero_after_close_ms"], 1.465)
        self.assertEqual(run["first_zero_after_close_ms"], 9.787)
        self.assertIsNone(run["zero_copy_interruption"])
        self.assertEqual(run["phases"]["menu"]["max_interval_ms"], 16.667)
        pace = run["pacing"]
        self.assertEqual(pace["max_interval_ms"], 25)
        self.assertEqual(pace["interval_ms"], [8.333, 8.333, 16.667])
        for key in ("discarded", "timed_out", "long"):
            stable = sum(p[key] for p in run["phases"].values())
            total = pace["long"] if key == "long" else run["totals"][key]
            self.assertEqual(stable + pace[key + "_outside_stable"], total)

    def test_old_runs_omit_unknown_evidence(self):
        trial = example_trial()
        report = trial["report"]
        for key in ("first_zero_by_present_after_close_ms", "first_inflight_zero_after_close_ms",
                    "paced_zero_after_close_ms", "zero_copy_interruption", "hz"):
            del report[key]
        for phase in report["phases"].values():
            for key in ("max_interval_ms", "discarded", "timed_out"):
                del phase[key]
        for key in ("max_interval_ms", "interval_ms", "discarded_outside_stable",
                    "timed_out_outside_stable"):
            del report["pacing"][key]
        run = panel["summarize"](trial)
        self.assertEqual(run["pacing"]["long"], 2)
        self.assertNotIn("max_interval_ms", run["pacing"])
        self.assertNotIn("discarded", run["phases"]["menu"])
        self.assertNotIn("first_inflight_zero_after_close_ms", run)
        self.assertNotIn("discarded_outside_stable", run["pacing"])
        report["measured"].update(discarded=3, timed_out=0)
        forced = panel["summarize"](trial)
        menu = forced["phases"]["menu"]
        self.assertTrue(menu["losses_derived"])
        self.assertEqual((menu["discarded"], menu["timed_out"]), (1, 0))
        self.assertTrue(forced["pacing"]["outside_losses_derived"])
        self.assertEqual(forced["pacing"]["discarded_outside_stable"], 2)
        del report["pacing"]
        self.assertNotIn("pacing", panel["summarize"](trial))

    def test_archive_rejects_inconsistent_aggregates_and_untrusted_metadata(self):
        for path, value in (
            ("pacing.intervals", 120), ("pacing.long_outside_stable", 2),
            ("pacing.discarded_outside_stable", 0), ("pacing.timed_out_outside_stable", True),
            ("pacing.interval_ms", [8, 9, "private-marker"]), ("pacing.max_interval_ms", 10),
            ("pacing.long_duration_ns", 1), ("pacing.long_excess_ms", float("nan")), ("pacing.missed_slots_between", 1),
            ("phases.menu.discarded", 0), ("phases.full.long", -1),
            ("first_zero_after_close_ms", 1), ("first_inflight_zero_after_close_ms", 0),
            ("first_zero_by_present_after_close_ms", "private-marker"),
            ("control_no_menu", True), ("zero_copy_interruption", 1),
            ("zero_copy_interruption", True),
        ):
            trial = example_trial()
            target = trial["report"]
            *prefix, key = path.split(".")
            for part in prefix:
                target = target[part]
            target[key] = value
            with self.subTest(path=path), self.assertRaises(ValueError):
                panel["summarize"](trial)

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
