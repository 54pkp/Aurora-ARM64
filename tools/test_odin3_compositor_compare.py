"""Offline comparison tests. Synthetic changes stay in memory."""

import copy
import json
import subprocess
import sys
import unittest
from pathlib import Path
from unittest.mock import patch

if __package__:
    from .odin3_compare import compare, power, render
else:
    from odin3_compare import compare, power, render


ROOT = Path(__file__).resolve().parents[1]
PANEL = ROOT / "docs/odin3-internal-panel.json"
VIRTUAL = ROOT / "docs/odin3-compositor-samples.json"
CLI = ROOT / "tools/odin3-compositor-compare.py"
PROTOCOL = {"fps": 120, "warmup": 30, "instant": False, "output_transform": 3}


def rows(result):
    return [row for group in result["groups"] for row in group["rows"]]


def single_panel(variant="stock", pre_rotated=False):
    doc = json.loads(PANEL.read_bytes())
    doc["runs"] = [
        run
        for run in doc["runs"]
        if run["compositor"] == "sway-vk"
        and run["variant"] == variant
        and run["pre_rotated"] == pre_rotated
        and run["output_hz"] == 120
        and run["alpha_bits"] == 0
    ]
    return doc


def virtual_probe():
    """Simulate a virtual backend that reports ZERO_COPY and hardware flags."""
    run = single_panel(pre_rotated=True)["runs"][0]
    report = {
        key: run[key]
        for key in (
            "buffer",
            "wl_transform",
            "rgb_bits",
            "alpha_bits",
            "phases",
            "streak_frames",
            "opening_ms",
            "teardown_ms",
            "first_zero_after_close_ms",
            "sustained_zero_after_close_ms",
        )
    }
    report.update(hz=120, size=[1920, 1080], measured=run["totals"])
    for phase in report["phases"].values():
        for key in ("verdict", "observations", "planes"):
            del phase[key]
        phase.update(
            refresh_ns=[8_333_333],
            discarded=phase["submitted"] - phase["presented"],
            timed_out=0,
        )
    return {
        "scope": "virtual",
        "name": "sway-vk",
        "lab": "stock",
        "pre_rotate": True,
        "output_hz": 120,
        "control_no_menu": False,
        "report": report,
        "scanout": {"scope": "virtual", "physical": None},
        "tick_hz": 100,
        "resources": {
            stage: {"time_ns": i * 1_000_000_000, "ticks": i, "pss_kb": None}
            for i, stage in enumerate(("full", "menu", "resumed"), 1)
        },
        "log_counts": {"atomic commit failed": 0, "llvmpipe": 0},
    }


def panel_probe():
    """Reconstruct the raw observation structure with synthetic IDs and times."""
    trial = virtual_probe()
    physical = {}
    trial.update(
        scope="panel",
        name="kwin",
        observations={},
        scanout={"scope": "panel", "physical": physical},
    )
    source = single_panel(pre_rotated=True)["runs"][0]
    for i, (stage, phase) in enumerate(source["phases"].items(), 1):
        start = i * 2_000_000_000
        trial["report"]["phases"][stage]["window_ns"] = [start, start + 500_000_000]
        plane, fmt, rotation, modifier, w, h, dw, dh = phase["planes"][0]
        records = trial["observations"][stage] = []
        for j in range(4):
            primary = {
                "panel_crtc": 1,
                "crtc": 1,
                "type": "primary",
                "stable": True,
                "plane": plane,
                "fourcc": fmt,
                "modifier": modifier,
                "rotation_mask": rotation,
                "buffer": [w, h],
                "destination": [dw, dh],
                "origin": [0, 0],
                "source_xywh": [0, 0, w, h],
                "fb": 100 + j % 2,
                "t_ns": start + j * 20_000_000,
            }
            records.append({"planes": [primary], "scene": None})
        physical[stage] = {
            "verdict": phase["verdict"],
            "samples": ["pre-rotated-primary"] * 4,
            "framebuffers": 2,
            "scene_direct": None,
        }
    return trial


class PanelComparison(unittest.TestCase):
    def test_legacy_outside_loss_is_inferred_but_peak_is_unknown(self):
        result = compare([json.loads(PANEL.read_bytes())])
        trial, = [r for r in rows(result) if r["phases"]["resumed"]["submitted"] == 214
                  and r["phases"]["resumed"]["presented"] == 213]
        p = trial["pacing"]
        self.assertEqual(trial["phases"]["resumed"]["discarded"], 1)
        self.assertEqual((p["discarded_outside_stable"], p["timed_out_outside_stable"]), (5, 0))
        self.assertEqual(p["outside_losses_derived_runs"], 1)
        self.assertIsNone(p["long"])
        self.assertIsNone(p["max_interval_ms"])
        self.assertIn("5/0（推算）", render(result))

    def test_raw_timing_is_panel_only_and_sanitized(self):
        mode = dict(width=1080, height=1920, htotal=1250, vtotal=2000,
                    clock_khz=300410, refresh_mhz=120164)
        raw = panel_probe()
        raw["panel_timing"] = dict(mode, time_ns="private-marker")
        self.assertEqual(compare([raw])["groups"][0]["conditions"]["panel_timing"], mode)
        with self.assertRaises(ValueError):
            compare([dict(virtual_probe(), panel_timing=mode)])

    def test_failed_trial_is_not_a_compositor_score(self):
        result = compare([json.loads(PANEL.read_bytes())])
        scores = rows(result)
        self.assertEqual([r["compositor"] for r in result["failures"]], ["kwin"])
        self.assertNotIn("kwin", {r["compositor"] for r in scores})
        self.assertEqual(sum(r["runs"] for r in scores), 11)
        self.assertEqual(sum(r["submitted"] for r in scores), 6000)
        self.assertEqual(sum(r["presented"] for r in scores), 5987)
        for stage, expected in (("full", 6), ("menu", 0), ("resumed", 6)):
            self.assertEqual(
                sum(r["phases"][stage]["consistent_runs"] for r in scores), expected
            )

    def test_coverage_does_not_confuse_untraced_runs_with_negative_controls(self):
        result = compare([json.loads(PANEL.read_bytes())])
        phases = [p for row in rows(result) for p in row["phases"].values()]
        self.assertEqual(sum(p["aligned_frames"] for p in phases), 2340)
        self.assertEqual(sum(p["trace_runs"] for p in phases), 15)
        self.assertEqual(sum(p["presented"] for p in phases), 4682)
        report = render(result)
        self.assertIn("12 次发生在稳定窗口之外", report)
        self.assertIn("9.307 / 159.077", report)
        self.assertIn("首张零拷贝", report)

    def test_missing_pss_keeps_the_complete_presentation_run(self):
        for pss in ([None] * 3, [1024, None, 2048]):
            with self.subTest(pss=pss):
                doc = single_panel()
                doc["runs"][0].update(compositor="kwin", pss_kib=pss)
                result = compare([doc])
                self.assertFalse(result["failures"])
                (score,) = rows(result)
                self.assertEqual((score["runs"], score["presented"]), (1, 600))
                self.assertEqual(score["pss_runs"], 0)
                self.assertIsNone(score["pss_mib"])
                self.assertIn("PSS", " ".join(score["warnings"]))

    def test_raw_panel_retains_cpu_and_scanout_when_pss_is_unreadable(self):
        trial = panel_probe()
        (score,) = rows(compare([trial]))
        self.assertEqual(score["cpu"], 1.0)
        self.assertEqual(score["pss_runs"], 0)
        self.assertEqual(score["recovered_runs"], 1)
        for change in ({"scene_direct": [False]}, {"framebuffers": 1}):
            with self.subTest(change=change):
                other = copy.deepcopy(trial)
                other["scanout"]["physical"]["resumed"].update(change)
                (score,) = rows(compare([other]))
                self.assertEqual(score["recovered_runs"], 0)
                self.assertEqual(score["phases"]["full"]["consistent_runs"], 1)
        trial["log_counts"]["atomic commit failed"] = 1
        (score,) = rows(compare([trial]))
        self.assertEqual(score["phases"]["full"]["consistent_runs"], 0)

    def test_undeclared_conditions_never_create_a_replicated_measurement(self):
        doc = single_panel()
        doc["runs"].append(copy.deepcopy(doc["runs"][0]))
        before = copy.deepcopy(doc)
        result = compare([doc])
        self.assertEqual(doc, before)
        self.assertEqual([r["runs"] for r in rows(result)], [1, 1])
        self.assertTrue(result["groups"][0]["unknown"])

    def test_raw_observations_can_disprove_a_stale_positive_verdict(self):
        for conflict in ("overlay", "late", "single_fb", "composited"):
            with self.subTest(conflict=conflict):
                trial = panel_probe()
                observations = trial["observations"]["resumed"]
                planes = observations[0]["planes"]
                if conflict == "overlay":
                    planes.append(dict(planes[0], type="overlay", plane=64))
                elif conflict == "late":
                    planes[0]["t_ns"] += 1_000_000_000
                elif conflict == "single_fb":
                    for obs in observations:
                        obs["planes"][0]["fb"] = 100
                else:
                    observations[0]["scene"] = {"direct": False, "failed": 0}
                (score,) = rows(compare([trial]))
                self.assertEqual(score["recovered_runs"], 0)
                self.assertEqual(score["phases"]["full"]["consistent_runs"], 1)

    def test_pss_denominator_uses_only_complete_three_point_samples(self):
        doc = single_panel()
        doc["comparison"] = PROTOCOL.copy()
        run = doc["runs"][0]
        run["pss_kib"] = [1024, 2048, 1024]
        doc["runs"].append(dict(run, pss_kib=[8192, 8192, None]))
        (score,) = rows(compare([doc]))
        self.assertEqual((score["runs"], score["presented"]), (2, 1200))
        self.assertEqual((score["pss_runs"], score["pss_mib"]), (1, 2))

    def test_trace_disagreement_downgrades_only_the_affected_phase(self):
        doc = single_panel("on")
        doc["runs"][0]["phases"]["resumed"]["flips"]["matched"] -= 1
        (score,) = rows(compare([doc]))
        self.assertEqual(score["phases"]["full"]["consistent_runs"], 1)
        self.assertEqual(score["phases"]["resumed"]["consistent_runs"], 0)
        self.assertTrue(score["warnings"])

    def test_traced_and_untraced_runs_are_separate(self):
        doc = single_panel("on")
        doc["comparison"] = PROTOCOL.copy()
        other = copy.deepcopy(doc["runs"][0])
        for phase in other["phases"].values():
            del phase["flips"]
        doc["runs"].append(other)
        result = compare([doc])
        self.assertEqual(len(result["groups"]), 2)
        self.assertEqual([r["runs"] for r in rows(result)], [1, 1])
        self.assertEqual(
            {g["conditions"]["trace"] for g in result["groups"]}, {"off", "on"}
        )

    def test_missing_or_different_conditions_do_not_pool_rounds(self):
        doc = single_panel()
        run = doc["runs"][0]
        for change in ({}, {"instant": True}, {"warmup": 0}, {"output_transform": 1}):
            doc["runs"].append(dict(run, comparison={**PROTOCOL, **change}))
        groups = compare([doc])["groups"]
        self.assertEqual(len(groups), 5)
        self.assertEqual(
            {g["conditions"]["warmup"] for g in groups}, {None, 0, 30}
        )

    def test_conflicting_declared_and_recorded_conditions_are_rejected(self):
        doc = single_panel()
        doc["comparison"] = PROTOCOL.copy()
        doc["runs"][0]["comparison"] = {"warmup": 60}
        with self.assertRaises(ValueError):
            compare([doc])
        trial = virtual_probe()
        trial["comparison"] = {"fps": 60}
        with self.assertRaises(ValueError):
            compare([trial])

    def test_renderer_unknown_or_changed_is_not_pooled_for_kwin(self):
        doc = single_panel()
        doc["comparison"] = PROTOCOL.copy()
        run = doc["runs"][0]
        run["compositor"] = "kwin"
        doc["runs"] = [
            dict(run, comparison=more)
            for more in ({}, {}, {"renderer": "gl"}, {"renderer": "gl"}, {"renderer": "gles2"})
        ]
        result = compare([doc])
        self.assertEqual(
            [(r["renderer"], r["runs"]) for r in rows(result)],
            [(None, 1), (None, 1), ("gl", 2), ("gles2", 1)],
        )

    def test_first_zero_cannot_follow_sustained_recovery(self):
        doc = single_panel("on")
        doc["runs"][0]["sustained_zero_after_close_ms"] = 0
        with self.assertRaises(ValueError):
            compare([doc])

    def test_inconsistent_totals_and_invalid_counts_are_rejected(self):
        for key, value in (
            ("presented", 599),
            ("zero_copy", 601),
            ("missed_slots", -1),
            ("timed_out", False),
        ):
            with self.subTest(key=key), self.assertRaises(ValueError):
                doc = single_panel()
                doc["runs"][0]["totals"][key] = value
                compare([doc])
        with self.assertRaises(ValueError):
            compare([{"compositor": "kwin", "presented": 600}])

    def test_unknown_plane_layout_and_impossible_phase_counts_are_rejected(self):
        doc = single_panel()
        columns = doc["planes_columns"]
        columns[4], columns[5] = columns[5], columns[4]
        with self.assertRaises(ValueError):
            compare([doc])
        doc = single_panel()
        phase = doc["runs"][0]["phases"]["menu"]
        phase["presented"] = phase["submitted"] + 1
        with self.assertRaises(ValueError):
            compare([doc])

    def test_bad_pixel_format_cannot_confirm_a_ten_bit_scanout(self):
        doc = single_panel("on")
        doc["runs"][0]["phases"]["full"]["planes"][0][1] = "XR24"
        (score,) = rows(compare([doc]))
        self.assertEqual(score["phases"]["full"]["consistent_runs"], 0)
        self.assertEqual(score["phases"]["resumed"]["consistent_runs"], 1)

    def test_discarded_frame_cannot_cover_a_phase_timeout(self):
        trial = panel_probe()
        phase = trial["report"]["phases"]["resumed"]
        phase["submitted"] += 1
        phase["timed_out"] += 1
        with self.assertRaises(ValueError):
            compare([trial])


class VirtualComparison(unittest.TestCase):
    def test_history_separates_orientation_workload_and_sample_size(self):
        result = compare([json.loads(VIRTUAL.read_bytes())])
        self.assertEqual(sum(r["runs"] for r in rows(result)), 24 + 24 + 8 + 12)
        counts = {}
        for group in result["groups"]:
            c = group["conditions"]
            self.assertEqual(c["scope"], "virtual")
            if c["submitted"] is None:
                continue
            key = (c["fps"], c["submitted"], c["wl_transform"], c["warmup"])
            counts[key] = counts.get(key, 0) + sum(r["runs"] for r in group["rows"])
        self.assertEqual(
            counts,
            {
                (60, 180, 0, 30): 24,
                (120, 360, 0, 60): 4,
                (120, 360, 1, 60): 4,
                (120, 360, 0, None): 4,
                (120, 360, 1, None): 4,
            },
        )

    def test_virtual_archive_clock_and_workload_are_checked(self):
        doc = json.loads(VIRTUAL.read_bytes())
        doc["paced_60Hz"][0][0]["hz"] = 120
        with self.assertRaises(ValueError):
            compare([doc])
        doc = json.loads(VIRTUAL.read_bytes())
        result = compare([doc])
        sizes = [sum(r["runs"] for r in group["rows"])
                 for group in result["groups"] if group["conditions"]["workload"] == "demo"]
        self.assertEqual(sizes, [24, 4])

    def test_virtual_flags_cannot_prove_physical_scanout(self):
        trial = virtual_probe()
        self.assertGreater(trial["report"]["measured"]["zero_copy"], 0)
        result = compare([trial, single_panel(pre_rotated=True)])
        groups = {g["conditions"]["scope"]: g for g in result["groups"]}
        self.assertEqual(set(groups), {"virtual", "panel"})
        for scope, expected in (("virtual", 0), ("panel", 1)):
            (score,) = groups[scope]["rows"]
            self.assertEqual(score["phases"]["full"]["consistent_runs"], expected)

    def test_app_clock_and_output_rate_are_independent(self):
        trial = virtual_probe()
        trial["output_hz"] = 100
        for phase in trial["report"]["phases"].values():
            phase["refresh_ns"] = [10_000_000]
        (group,) = compare([trial])["groups"]
        c = group["conditions"]
        self.assertEqual((c["output_hz"], c["fps"]), (100, 120))
        self.assertTrue(group["rows"][0]["warnings"])

    def test_virtual_mode_and_menu_declarations_must_agree(self):
        trial = virtual_probe()
        trial["name"] = "kwin"
        trial["output"] = {"width": 1080, "height": 1920, "rotation": 270, "hz": 120}
        (group,) = compare([trial])["groups"]
        self.assertEqual(group["conditions"]["output_transform"], 3)
        for key, bad in (("hz", 60), ("rotation", 90)):
            with self.subTest(key=key), self.assertRaises(ValueError):
                compare([dict(trial, output={**trial["output"], key: bad})])
        trial["report"]["control_no_menu"] = True
        with self.assertRaises(ValueError):
            compare([trial])

    def test_only_explicitly_batched_trials_can_pool(self):
        trial = virtual_probe()
        trial["comparison"] = PROTOCOL.copy()
        other = copy.deepcopy(trial)
        other["report"]["opening_ms"] += 0.5
        self.assertEqual(len(compare([trial, other])["groups"]), 2)
        (score,) = rows(compare([[trial, other]]))
        self.assertEqual(score["runs"], 2)
        control = copy.deepcopy(trial)
        control["control_no_menu"] = True
        control["report"].update(
            control_no_menu=True, opening_ms=None, teardown_ms=None
        )
        groups = compare([[trial, control]])["groups"]
        self.assertEqual(
            {g["conditions"]["workload"] for g in groups}, {"guide", "control"}
        )

    def test_unrelated_probe_metadata_stays_private(self):
        trial = virtual_probe()
        marker = "not-for-the-report"
        trial["log"] = marker
        trial["report"]["window_title"] = marker
        result = compare([trial])
        self.assertNotIn(marker, json.dumps(result, allow_nan=False))
        self.assertNotIn(marker, render(result))

    def test_chinese_report_mentions_measurement_limits(self):
        documents = [json.loads(path.read_bytes()) for path in (VIRTUAL, PANEL)]
        report = render(compare(documents)).lower()
        for term in ("虚拟", "直出", "延迟", "功耗", "pss", "kwin"):
            self.assertIn(term, report)


class ReadOnlyPower(unittest.TestCase):
    def test_declared_sensor_units_and_discharge_only(self):
        values = dict(type="Battery", status="Discharging", current_now="-1500000",
                      voltage_now="4000000", power_now="6000000")
        path = Path("synthetic")
        with patch.object(Path, "read_text", lambda p, **_: values[p.name]):
            self.assertEqual(power.reading(path, "power-uw"), 6)
            self.assertEqual(power.reading(path, "current-ua-voltage-uv"), -6)
            for attr, bad in (("status", "Charging"), ("status", "Full"),
                              ("type", "USB"), ("power_now", "0"), ("power_now", "bad")):
                with self.subTest(attr=attr), patch.dict(values, {attr: bad}):
                    with self.assertRaises(ValueError):
                        power.reading(path, "power-uw")

    def simulate(self, values, delay=0):
        at = 0
        waits = []

        def sleep(seconds):
            nonlocal at
            waits.append(seconds)
            at += seconds + delay

        result = power.sample(iter(values).__next__, len(values) - 1, lambda: at, sleep)
        self.assertEqual(len(waits), len(values) - 1)
        self.assertTrue(all(t > 0 for t in waits))
        return result

    def test_energy_uses_real_elapsed_intervals(self):
        # Simulated delayed wakeups at 1.1 and 2.1 seconds.
        result = self.simulate([-2, -4, -6], delay=0.1)
        self.assertAlmostEqual(result["energy_j"], 8.3)
        self.assertEqual(result["seconds"], 2.1)
        self.assertEqual(result["samples"], 3)
        self.assertAlmostEqual(result["average_w"], 8.3 / 2.1, places=5)
        self.assertTrue(result["warnings"])

    def test_interrupted_or_mixed_sign_window_is_invalid(self):
        with self.assertRaises(ValueError):
            self.simulate([-2, 2])
        with self.assertRaises(ValueError):
            self.simulate([2, 2], delay=2)
        with self.assertRaises(ValueError):
            self.simulate([2])
        self.assertGreater(len(self.simulate([2, 2])["warnings"]), 2)


class CommandLine(unittest.TestCase):
    def run_cli(self, *args):
        return subprocess.run(
            [sys.executable, "-B", "-X", "utf8", CLI, *args],
            capture_output=True,
            encoding="utf-8",
            timeout=10,
        )

    def test_json_output_and_invalid_input(self):
        good = self.run_cli("--json", PANEL, VIRTUAL)
        self.assertEqual(good.returncode, 0, good.stderr)
        self.assertEqual(json.loads(good.stdout)["failures"][0]["compositor"], "kwin")
        bad = self.run_cli(__file__)
        self.assertEqual(bad.returncode, 2, bad.stderr)
        self.assertNotIn("Traceback", bad.stderr)


class SyntheticComparison(unittest.TestCase):
    """Constructed counters only. No archived runs or device access."""

    @staticmethod
    def egl(**changes):
        row = dict(name="sway-vk", gpu=True, unexpected=[], status="ok", hz=60,
                   rot=False, warmup=30, submitted=180, presented=180, discarded=0,
                   timed_out=0, missed_slots=0, zero_copy=0, hw_clock=0, hw_completion=0,
                   vsync=0, long=0, reported_ns=[16666667], interval=[16, 17, 18],
                   submit_to_present=[2, 3, 4], pss=8192, cpu=1)
        return {**row, **changes}

    @staticmethod
    def panel():
        stages = ["full", "menu", "resumed"]
        phases = {}
        for s in stages:
            direct = s != "menu"
            rotation = 8 if direct else 1
            phases[s] = dict(
                submitted=60, presented=60, zero=60 if direct else 0, long=0, hardware=60,
                longest_zero=60 if direct else 0, observations=4, refresh_ns=[8333333],
                interval_ms=[8, 9, 10], latency_ms=[3, 4, 5],
                verdict="primary-consistent" if direct else "no-zero-copy",
                planes=[[47, "XR30" if direct else "XR24", rotation, "0x1",
                         1920 if direct else 1080, 1080 if direct else 1920, 1080, 1920]],
                flips=dict(state="aligned", matched=60, expected=60, duplicate=0, snapshots=4,
                           framebuffers=3, planes=[47], requested_rotation=[rotation]),
            )
        totals = dict(submitted=180, presented=180, discarded=0, timed_out=0,
                      missed_slots=0, zero_copy=120, hw_clock=180, hw_completion=180, vsync=180)
        trial = dict(compositor="sway-vk", variant="on", output_hz=120, pre_rotated=False,
                     buffer=[1920, 1080], wl_transform=0, rgb_bits=[10]*3, alpha_bits=0,
                     streak_frames=30, phases=phases, totals=totals, atomic_failures=0)
        return dict(phase_order=stages, percentiles=[50, 95, 99], brightness_restored=True,
                    planes_columns=["id", "format", "kms_rotation", "modifier", "width",
                                    "height", "dst_width", "dst_height"],
                    comparison=PROTOCOL.copy(), runs=[trial])

    def test_distinguish_unresolved_and_reported_losses(self):
        doc = self.panel()
        r = doc["runs"][0]
        r["totals"].update(submitted=182, timed_out=1, discarded=1)
        r["phases"]["resumed"]["submitted"] += 1
        p = rows(compare([doc]))[0]["pacing"]
        self.assertEqual(p["losses_outside_stable"], 1)
        self.assertIsNone(p["discarded_outside_stable"])
        self.assertIsNone(p["timed_out_outside_stable"])
        r["pacing"] = dict(discarded_outside_stable=0, timed_out_outside_stable=1)
        row = rows(compare([doc]))[0]
        self.assertEqual(row["phases"]["resumed"]["discarded"], 1)
        self.assertEqual(row["pacing"]["outside_losses_derived_runs"], 0)
        r["phases"]["resumed"]["timed_out"] = 1
        with self.assertRaises(ValueError):
            compare([doc])

    def test_inflight_is_not_post_close_submission(self):
        doc = self.panel()
        r = doc["runs"][0]
        r.update(first_zero_by_present_after_close_ms=0, first_inflight_zero_after_close_ms=0,
                 zero_copy_interruption=True, hz=120)
        row = rows(compare([doc]))[0]
        self.assertEqual(row["first_inflight_zero_after_close_ms"], 0)
        self.assertIsNone(row["first_zero_after_close_ms"])
        self.assertEqual(row["zero_copy_interruption_runs"], 1)
        r.update(first_zero_after_close_ms=5, sustained_zero_after_close_ms=9,
                 paced_zero_after_close_ms=14)
        row = rows(compare([doc]))[0]
        self.assertEqual(row["paced_zero_after_close_ms"], 14)
        self.assertEqual(row["recovered_runs"], 1)
        for key, bad in (("first_inflight_zero_after_close_ms", 1),
                         ("paced_zero_after_close_ms", 8), ("zero_copy_interruption", False),
                         ("hz", 60)):
            with self.subTest(key=key), self.assertRaises(ValueError):
                compare([dict(doc, runs=[dict(r, **{key: bad})])])

    def test_whole_pacing_requires_whole_evidence(self):
        doc = self.panel()
        r = doc["runs"][0]
        for p in r["phases"].values():
            p.update(max_interval_ms=11, discarded=0, timed_out=0)
        r["pacing"] = dict(intervals=179, long=1, long_outside_stable=1, max_interval_ms=20,
                           interval_ms=[8, 9, 11], long_events=[{"present_ns": "private-marker"}])
        result = compare([doc])
        p = rows(result)[0]["pacing"]
        self.assertEqual((p["long"], p["long_outside_stable"], p["max_interval_ms"]), (1, 1, 20))
        self.assertNotIn("private-marker", json.dumps(result) + render(result))
        for bad in (dict(max_interval_ms=10), dict(long_outside_stable=0),
                    dict(intervals=180), dict(long=True), dict(discarded_outside_stable=1)):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                compare([dict(doc, runs=[dict(r, pacing={**r["pacing"], **bad})])])
        doc["runs"].append(dict(r, pacing={"long": 0}))
        p = rows(compare([doc]))[0]["pacing"]
        self.assertIsNone(p["max_interval_ms"])
        self.assertEqual((p["interval_ms_runs"], p["long"]), (1, 1))
        doc["runs"][1]["pacing"] = {}
        self.assertIsNone(rows(compare([doc]))[0]["pacing"]["long"])

    def test_panel_timing_groups_and_validates_clocks(self):
        mode = dict(width=1080, height=1920, htotal=1250, vtotal=2000,
                    clock_khz=300410, refresh_mhz=120164)
        doc = self.panel()
        r = doc["runs"][0]
        exact = dict(mode, clock_khz=300000, refresh_mhz=120000)
        doc["runs"].extend(dict(r, panel_timing=m) for m in (mode, mode, exact))
        result = compare([doc])
        self.assertEqual([item["runs"] for item in rows(result)], [1, 2, 1])
        self.assertNotIn("panel_timing", result["groups"][0]["conditions"])
        self.assertIn("120.164 Hz", render(result))
        for bad in (dict(width=1920), dict(height=1080), dict(htotal=1079), dict(vtotal=1919),
                    dict(refresh_mhz=120163), dict(clock_khz=True), dict(clock_khz=0),
                    dict(clock_khz=301250, refresh_mhz=120500), dict(clock_khz=300410.0)):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                compare([dict(doc, runs=[dict(r, panel_timing={**mode, **bad})])])
        with self.assertRaises(ValueError):
            compare([dict(doc, runs=[dict(r, panel_timing={})])])

    def test_panel_timing_rejects_out_of_range_exact_rates(self):
        doc = self.panel()
        row = doc["runs"][0]
        for h, v, hz in ((65535, 2000, 120), (1250, 65535, 60),
                         (65536, 2000, 120), (1250, 65536, 120), (1250, 2000, 90)):
            with self.subTest(h=h, v=v, hz=hz):
                row.update(output_hz=hz, panel_timing=dict(
                    width=1080, height=1920, htotal=h, vtotal=v,
                    clock_khz=h * v * hz // 1000, refresh_mhz=hz * 1000))
                if max(h, v) == 65535:
                    self.assertEqual(compare([doc])["groups"][0]["conditions"]["panel_timing"],
                                     row["panel_timing"])
                else:
                    with self.assertRaises(ValueError):
                        compare([doc])

    def test_virtual_feedback_is_not_panel_latency(self):
        kwin = self.egl(name="kwin", interval=[16.667]*3, reported_ns=[16666666])
        sway = self.egl(reported_ns=[0], interval=[16.667, 16.7, 16.8])
        report = render(compare([[kwin, sway], self.panel()]))
        for text in ("隔离虚拟屏", "实体内屏", "标称输出周期 16.667 ms",
                     "协议刷新周期含 0", "提交到呈现 P95 ms", "不能证明实体内屏输入延迟更低"):
            self.assertIn(text, report)
        missing = render(compare([self.egl(reported_ns=None)]))
        self.assertIn("未记录协议刷新周期", missing)
        self.assertNotIn("协议刷新周期含 0", missing)

    def test_threshold_follows_app_not_output(self):
        doc = self.panel()
        doc["runs"][0]["output_hz"] = 60
        for phase in doc["runs"][0]["phases"].values():
            phase["refresh_ns"] = [16_666_667]
        report = render(compare([doc]))
        self.assertIn("标称输出周期 16.667 ms", report)
        self.assertIn("长间隔阈值 > 12.5 ms", report)

    def test_p99_can_miss_one_long_interval_in_a_hundred(self):
        # Nearest rank 99 of 100 stays at 16 ms even with one 32 ms interval.
        trial = self.egl(submitted=101, presented=101, interval=[16]*3, long=1)
        result = compare([trial])
        before = copy.deepcopy(result)
        report = render(result)
        self.assertEqual(result, before)
        self.assertIn("单轮最高 P99", report)
        self.assertIn("漏掉少量长帧", report)
        self.assertIn("长间隔阈值 > 25 ms", report)
        self.assertIn("| 101 | 1 | 16 | 16 | 16 | 1 |", report)

    def test_highest_run_p99_and_missing_percentiles(self):
        normal = self.egl(interval=[16]*3)
        tail = self.egl(interval=[16, 16, 32], long=2)
        report = render(compare([[normal, normal, tail]]))
        self.assertIn("| 540 | 3 | 16 | 16 | 32 | 2 |", report)
        missing = render(compare([dict(tail, interval=None)]))
        self.assertIn("| 180 | 0 | — | — | — | 2 |", missing)

    def test_empty_round_does_not_pollute_latency(self):
        empty = self.egl(presented=0, discarded=180, interval=[600]*3,
                         submit_to_present=[500]*3)
        result = compare([[self.egl(), empty]])
        a, b = rows(result)
        self.assertEqual(a["phases"]["full"]["latency_ms"][1], 3)
        self.assertEqual(b["discarded"], 180)
        self.assertEqual(b["phases"]["full"]["latency_ms_runs"], 0)
        self.assertEqual(b["phases"]["full"]["interval_ms"], [None]*3)
        self.assertIn("等待有效轮", render(result))
        self.assertNotIn("251.5", render(result))

    def test_one_frame_has_no_interval(self):
        trial = self.egl(presented=1, discarded=179)
        del trial["long"]
        p = rows(compare([trial]))[0]["phases"]["full"]
        self.assertEqual((p["interval_ms_runs"], p["latency_ms_runs"]), (0, 1))

    def test_demo_needs_gpu_isolation_and_ready_time(self):
        ok = dict(name="wayfire", ready_ui_ms=10, gpu=True, native=True, dma=True,
                  app_gpu=True, stopped=True, unexpected=[])
        self.assertEqual(rows(compare([ok]))[0]["native_runs"], 1)
        for bad in (dict(gpu=False), dict(unexpected=["other"]), dict(ready_ui_ms=None),
                    dict(status="failed"), dict(renderer="software")):
            self.assertEqual(rows(compare([{**ok, **bad}]))[0]["native_runs"], 0)
        self.assertEqual(compare([ok])["groups"][0]["conditions"]["output_hz"], None)
        self.assertIn("120 Hz", render(compare([dict(ok, hz=120)])))
        with self.assertRaises(ValueError):
            compare([dict(ok, rot=True)])

    def test_contradictory_matrix(self):
        for change in (dict(scope="panel"), dict(fps=30), dict(output_hz=120),
                       dict(renderer="gles2"), dict(ready_ui_ms=10),
                       dict(comparison={"workload": "demo"}), dict(wl_transform=1)):
            with self.subTest(change=change), self.assertRaises(ValueError):
                compare([self.egl(**change)])

    def test_versions_formats_and_warmup(self):
        a = self.egl(version="v1", compositor_version="a")
        samples = [a, a, dict(a, version="v2"), dict(a, compositor_version="b"),
                   dict(a, warmup=0), dict(a, rgb_bits=[8]*3, alpha_bits=8),
                   dict(a, rgb_bits=[10]*3, alpha_bits=0), self.egl()]
        result = compare([samples])
        self.assertEqual(sorted(r["runs"] for r in rows(result)), [1]*6 + [2])
        for text in ("未预热", "版本记录不全", "version=v2", "整机能耗", "暂不排名"):
            self.assertIn(text, render(result))
        with self.assertRaises(ValueError):
            compare([dict(a, comparison={"version": "v2"})])

    def test_primary_trace_identity(self):
        doc = self.panel()
        self.assertEqual(rows(compare([doc]))[0]["landscape_consistent_runs"], 1)
        self.assertIn("同平面恢复轮", render(compare([doc])))
        for change in (dict(planes=[89]), dict(requested_rotation=[2]),
                       dict(framebuffers=61), dict(duplicate=False)):
            trial = copy.deepcopy(doc)
            trial["runs"][0]["phases"]["resumed"]["flips"].update(change)
            score = rows(compare([trial]))[0]
            self.assertEqual(score["recovered_runs"], 0)
            self.assertEqual(score["phases"]["resumed"]["aligned_frames"], 0)
        p = doc["runs"][0]["phases"]["resumed"]
        p["planes"][0][0] = 89
        p["flips"]["planes"] = [89]
        self.assertEqual(rows(compare([doc]))[0]["recovered_runs"], 0)

    def test_menu_and_failure_block_recovery(self):
        for bad in (dict(status="failed"), dict(software=1), dict(atomic_failures=1)):
            doc = self.panel()
            doc["runs"][0].update(bad)
            self.assertEqual(rows(compare([doc]))[0]["recovered_runs"], 0)
        doc = self.panel()
        menu = doc["runs"][0]["phases"]["menu"]
        menu["flips"]["matched"] -= 1
        self.assertEqual(rows(compare([doc]))[0]["recovered_runs"], 0)
        menu["flips"]["matched"] += 1
        menu["panel_crtcs"] = [1, 2]
        self.assertEqual(rows(compare([doc]))[0]["recovered_runs"], 0)

    def test_pre_rotation_never_counts_as_landscape_evidence(self):
        doc = self.panel()
        trial = doc["runs"][0]
        trial.update(pre_rotated=True, wl_transform=3, buffer=[1080, 1920])
        for phase in trial["phases"].values():
            phase["planes"][0][2] = 1
            phase["planes"][0][4:6] = [1080, 1920]
            phase["flips"]["requested_rotation"] = [0]
        result = compare([doc])
        score = rows(result)[0]
        self.assertEqual(score["recovered_runs"], 1)
        self.assertIsNone(score["landscape_consistent_runs"])
        self.assertIn("客户端预旋转", render(result))

    def test_incomplete_kwin_is_not_a_timing_baseline(self):
        doc = self.panel()
        trial = doc["runs"][0]
        trial.update(compositor="kwin", variant="stock", renderer="gl")
        for phase in trial["phases"].values():
            del phase["flips"]
        self.assertEqual(compare([doc])["groups"][0]["kwin_timing_runs"], 1)
        trial["phases"]["menu"]["latency_ms"] = None
        result = compare([doc])
        self.assertEqual(result["groups"][0]["kwin_timing_runs"], 0)
        self.assertIn("缺少 KWin 内屏有效基线", render(result))
        self.assertEqual(rows(result)[0]["presented"], 180)

    def test_legacy_and_partial_timing(self):
        doc = self.panel()
        for phase in doc["runs"][0]["phases"].values():
            del phase["flips"]["planes"]
        self.assertEqual(rows(compare([doc]))[0]["recovered_runs"], 1)
        a = self.egl()
        score = rows(compare([[a, dict(a, submit_to_present=None)]]))[0]
        self.assertEqual(score["phases"]["full"]["latency_ms_runs"], 1)
        self.assertEqual(score["runs"], 2)

    def test_trace_scope_and_reverse_conservation(self):
        doc = self.panel()
        doc["runs"][0]["variant"] = "stock"
        with self.assertRaises(ValueError):
            compare([doc])
        doc = self.panel()
        doc["runs"][0]["totals"]["zero_copy"] = 180
        with self.assertRaises(ValueError):
            compare([doc])

    def test_control_or_no_zero_frames_cannot_supply_recovery_time(self):
        row = self.panel()["runs"][0]
        for p in row["phases"].values():
            del p["flips"]
            p.update(zero=0, longest_zero=0)
        row["totals"]["zero_copy"] = 0
        report = dict(row, size=[1920, 1080], measured=row["totals"], hz=120,
                      first_zero_after_close_ms=3, sustained_zero_after_close_ms=100)
        raw = dict(scope="virtual", name="sway-vk", lab="stock", pre_rotate=False,
                   output_hz=120, report=report, comparison=PROTOCOL.copy(),
                   scanout=dict(scope="virtual", physical=None))
        for control in (True, False):
            score = rows(compare([dict(raw, control_no_menu=control)]))[0]
            self.assertIsNone(score["first_zero_after_close_ms"])
            self.assertIsNone(score["sustained_zero_after_close_ms"])
        self.assertEqual(report["first_zero_after_close_ms"], 3)


if __name__ == "__main__":
    unittest.main()
