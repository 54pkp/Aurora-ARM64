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


if __name__ == "__main__":
    unittest.main()
