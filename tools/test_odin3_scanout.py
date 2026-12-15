"""Regression tests using only generated timestamps, archives and KWin data."""

import io
import json
import os
import runpy
import tarfile
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

tools = Path(__file__).resolve().parent
scan = runpy.run_path(str(tools / "odin3-scanout-test.py"))
bundle = runpy.run_path(str(tools / "odin3-bundle.py"))


def sample():
    # The first composition is shown on a plane. A discarded buffer while the
    # layer is present has no clock. The first buffer after release is direct.
    rows = []
    for i in range(300):
        at = i * 1_000_000_000 // 60
        shown = i != 120
        rows.append(
            [
                at,
                "presented" if shown else "discarded",
                at + 2_000_000 if shown else None,
                2_000_000 if shown else None,
                16_666_667 if shown else None,
                (0x0F if i < 60 or i >= 180 else 7) if shown else None,
            ]
        )
    return {
        "columns": [
            "submit_ns",
            "state",
            "present_ns",
            "submit_to_present_ns",
            "refresh_ns",
            "flags",
        ],
        "ok": True,
        "fullscreen": True,
        "clock_id": 1,
        "hz": 60,
        "size": [1920, 1080],
        "buffer": [1920, 1080],
        "wl_transform": 0,
        "measured": {"submitted": len(rows)},
        "swap_interval_min": 0,
        "rgb_bits": [8, 8, 8],
        "frames": rows,
    }


class Trial(unittest.TestCase):
    def test_idle_percent_and_thread_lifetimes(self):
        old = (
            {"time_ns": 100, "ticks": 123},
            {"1": ("main", 200, 4, 1), "2": ("old", 600, 1, 5)},
        )
        new = (
            {"time_ns": 2_000_000_100, "ticks": 125},
            {"1": ("main", 750, 20, 2), "3": ("new", 600, 6, 0)},
        )
        with mock.patch.object(os, "sysconf", return_value=100, create=True):
            info = scan["utilization"](old, new)
        self.assertEqual(info["one_core_pct"], 1.0)
        self.assertEqual(info["churn"], [1, 1])
        self.assertEqual(info["voluntary"], 16)
        self.assertEqual(info["involuntary"], 1)
        self.assertEqual(info["sampled_ns"], 550)
        with self.assertRaises(RuntimeError):
            scan["utilization"](new, old)

    def test_keyboard_fixture_checks_only_the_disposable_home_and_stderr(self):
        import tempfile
        from pathlib import Path

        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "preferences"
            path.write_bytes(b"ok")
            check = scan["check_keyboard_privacy"]
            self.assertEqual(check(Path(root), b"ok"), 1)
            with self.assertRaisesRegex(RuntimeError, "keyboard sample"):
                check(Path(root), b"NIHAO")
            for text in ["你好游戏库", r"\u4f60\u597d\u5b9e", "youxiku"]:
                path.write_bytes(b"x" * 65534 + text.encode())
                with self.assertRaisesRegex(RuntimeError, "keyboard sample"):
                    check(Path(root), b"ok")

    def test_optional_pss_does_not_discard_panel_feedback(self):
        with tempfile.TemporaryDirectory() as temp:
            proc = Path(temp)
            base = proc / "47"
            base.mkdir()
            (base / "stat").write_text(
                "47 (example ) (compositor) S " + "0 " * 10 + "9 12 0 0\n"
            )
            (base / "smaps_rollup").write_text("Pss: 4321 kB\n")
            self.assertEqual(scan["resources"](47, proc)["pss_kb"], 4321)
            with mock.patch.object(
                Path,
                "read_text",
                side_effect=[(base / "stat").read_text(), PermissionError()],
            ):
                usage = scan["resources"](47, proc)
            self.assertIsNone(usage["pss_kb"])
            self.assertEqual(usage["ticks"], 21)
            with self.assertRaises(FileNotFoundError):
                scan["resources"](48, proc)

    def test_keyboard_window_focus_is_separate_from_field_focus(self):
        match = scan["native_focus"]
        client = {
            "pid": 33,
            "app_id": "org.aurora.Odin3Present",
            "shell": "xdg_shell",
            "focused": True,
            "fullscreen_mode": 1,
            "visible": True,
        }
        self.assertTrue(match({"nodes": [client]}, 33))
        self.assertFalse(match({"nodes": [client], "floating_nodes": [client]}, 33))
        for k, v in {
            "pid": 44,
            "app_id": "other",
            "shell": "xwayland",
            "focused": False,
            "fullscreen_mode": 0,
            "visible": False,
        }.items():
            with self.subTest(k=k):
                self.assertFalse(match({"nodes": [{**client, k: v}]}, 33))

    def test_stress_not_on_panel(self):
        for option in (
            "--stress",
            "--pages",
            "--lsfg",
            "--screens",
            "--control",
            "--color",
            "--language",
            "--pinyin",
            "--text=submit",
            "--late-field",
            "--before-menu",
            "--virtual-hz=60",
        ):
            with (
                self.subTest(option=option),
                mock.patch.object(os, "geteuid", return_value=1000, create=True),
                mock.patch("sys.argv", ["probe", ".", "sway", "--panel", option]),
                self.assertRaisesRegex(RuntimeError, "virtual"),
            ):
                scan["main"]()

    def measure(self, data):
        with mock.patch.object(time, "CLOCK_MONOTONIC", 1, create=True):
            return scan["summarize"](
                data, [1_000_000_000, 1_050_000_000, 2_600_000_000, 3_000_000_000]
            )

    def test_release_marks_do_not_count_resource_teardown_as_visible_time(self):
        measure = scan["release_metrics"]
        trace = "aurora-layer-ui: closed 1001000\naurora-layer-release: unmap 1201000\naurora-layer-release: destroy 3201000\n"
        self.assertIsNone(measure("", 1000, 4001000))
        self.assertIsNone(measure("aurora-layer-ui: closed 1001000", 1000, 4001000))
        self.assertEqual(
            measure(trace, 1000, 4001000),
            {
                "back_to_ui_ms": 1,
                "back_to_unmap_flush_ms": 1.2,
                "egl_and_destroy_ms": 2,
                "exit_and_poll_ms": 0.8,
            },
        )
        for invalid in (
            trace * 2,
            trace.replace("unmap", "bad"),
            trace.replace("1201000", "3202000"),
            trace.replace("3201000", "4201000"),
            trace.replace("1001000", "999"),
            trace.partition("\n")[2],
        ):
            with self.assertRaises(RuntimeError):
                measure(invalid, 1000, 4001000)

    def test_long_gap_is_submit_span_plus_wait_change(self):
        row = self.measure(sample())["phases"]["menu"]
        info = row["spacing"]
        self.assertEqual(info["swap_ms"], [None] * 3)
        self.assertEqual(info["long_submit"], 0)
        self.assertEqual(row["long"], 1)
        (event,) = info["long_events"]
        self.assertEqual(event["omitted"], 1)
        self.assertEqual(event["change_ns"], 0)
        self.assertLess(event["slowest_submit_ns"], 17_000_000)
        self.assertEqual(event["display_ns"], event["submit_ns"])
        self.assertFalse(info["long_truncated"])

    def test_post_submit_wait_and_slow_submit_are_independent(self):
        commits = [
            {
                "state": "presented",
                "submit_ns": sub * 1_000_000,
                "present_ns": show * 1_000_000,
                "swap_ns": 44_000,
            }
            for sub, show in [(1, 3), (17, 35), (49, 61), (65, 77)]
        ]
        info = scan["spacing"](commits, 60)
        self.assertEqual(info["swap_ms"], [0.044] * 3)
        self.assertEqual(info["long_submit"], 1)
        e1, e2 = info["long_events"]
        self.assertEqual(e1["change_ns"], 16_000_000)
        self.assertEqual(e2["change_ns"], -6_000_000)
        for event in (e1, e2):
            self.assertEqual(event["omitted"], 0)
            self.assertEqual(
                event["display_ns"], event["submit_ns"] + event["change_ns"]
            )

    def test_sustained_requires_distinct_consecutive_presentations(self):
        trial = sample()
        # The frame at 3s is a one-off. Drop the next update before the
        # uninterrupted run. First zero and sustained recovery are distinct.
        trial["frames"][181][5] = 7
        result = self.measure(trial)
        self.assertEqual(result["first_zero_after_close_ms"], 2)
        self.assertAlmostEqual(
            result["sustained_zero_after_close_ms"], 35.333, places=3
        )
        rows = [
            {"state": "presented", "flags": 15, "present_ns": t}
            for t in [1, 1, 1, 2, 3, 4]
        ]
        self.assertEqual(scan["zero_runs"](rows, 5), (4, None))
        rows[3] = {"state": "discarded"}
        self.assertEqual(scan["zero_runs"](rows, 3), (2, None))
        self.assertIsNone(scan["evidence"]({"scope": "virtual"})["physical"])

    def test_internal_crtc_and_rotation_must_match_in_window(self):
        panel = scan["panel_sample"]
        row = {
            "crtc": 3,
            "stable": True,
            "panel_crtc": 3,
            "plane": 77,
            "type": "primary",
            "fb": 12,
            "fourcc": "XR24",
            "t_ns": 100,
            "source_xywh": [0, 0, 1920, 1080],
            "buffer": [1920, 1080],
            "rotation_mask": 8,
            "origin": [0, 0],
            "destination": [1080, 1920],
        }

        def kind(**extra):
            return panel(
                [dict(row, **extra), dict(row, crtc=4, plane=98)],
                [1920, 1080],
                0,
                [80, 110],
            )[0]

        self.assertEqual(kind(), "rotated-primary")
        self.assertEqual(kind(type="overlay"), "overlay")
        self.assertEqual(kind(alpha=32767), "blended")
        self.assertEqual(
            panel([row, dict(row, plane=89, fb=279)], [1920, 1080], 0, [80, 110])[0],
            "multiple-primaries",
        )
        self.assertEqual(
            panel(
                [row, dict(row, plane=92, type="cursor")], [1920, 1080], 0, [80, 110]
            )[0],
            "rotated-primary",
        )
        self.assertEqual(kind(panel_crtc=0), "unknown")
        self.assertEqual(kind(t_ns=120), "unknown")
        self.assertEqual(kind(stable=False), "unknown")
        self.assertEqual(kind(rotation_mask=1), "different")
        self.assertEqual(kind(origin=[0, 20]), "different")
        self.assertEqual(kind(buffer=[1280, 720]), "different")
        self.assertEqual(kind(source_xywh=[0, 0, 1600, 900]), "different")
        upright = dict(
            row, source_xywh=[0, 0, 1080, 1920], buffer=[1080, 1920], rotation_mask=1
        )
        self.assertEqual(
            panel([upright], [1080, 1920], 3, [80, 110])[0], "pre-rotated-primary"
        )
        self.assertEqual(panel([upright], [1080, 1920], 0, [80, 110])[0], "different")

    def test_sustained_feedback_and_multiple_distinct_fbs_required(self):
        report = self.measure(sample())
        observations = {}
        for name, phase in report["phases"].items():
            observations[name] = [
                {
                    "planes": [
                        {
                            "crtc": 1,
                            "stable": True,
                            "panel_crtc": 1,
                            "plane": 70,
                            "type": "primary",
                            "fb": n,
                            "t_ns": phase["window_ns"][0] + n * 20000000,
                            "source_xywh": [0, 0, 1920, 1080],
                            "buffer": [1920, 1080],
                            "rotation_mask": 8,
                            "fourcc": "AR24",
                            "origin": [0, 0],
                            "destination": [1080, 1920],
                        }
                    ],
                    "scene": {"direct": True},
                }
                for n in [1, 2, 3, 4]
            ]

        def phases():
            return scan["evidence"](
                {"scope": "panel", "report": report, "observations": observations}
            )["physical"]

        self.assertEqual(phases()["full"]["verdict"], "primary-consistent")
        self.assertEqual(phases()["menu"]["verdict"], "no-zero-copy")
        for sample_ in observations["full"]:
            sample_["planes"][0]["fb"] = 42
        self.assertEqual(phases()["full"]["verdict"], "insufficient")
        observations["resumed"][0]["scene"]["direct"] = False
        self.assertEqual(phases()["resumed"]["verdict"], "conflicting")
        observations["resumed"][0]["planes"][0]["type"] = "overlay"
        self.assertEqual(phases()["resumed"]["verdict"], "overlay-present")

    @unittest.skipUnless(hasattr(os, "pread"), "pread requires Unix")
    def test_log_has_transitions_not_frame_counts(self):
        with tempfile.TemporaryFile() as f:
            f.write(
                b"[DEBUG] [wlr] [types/scene/wlr_scene.c:2465] Direct scan-out enabled\n"
            )
            f.write(
                b"Odin primary 89 committed rotation mask 0x8 (1920x1080 -> 1080x1920)\n"
            )
            f.flush()
            state = scan["trace_summary"](f)
            self.assertTrue(state["direct"])
            self.assertEqual(state["rotation"], [89, 8])
            f.write(b"[types/scene/wlr_scene.c:2465] Direct scan-out disabled\n")
            f.flush()
            state = scan["trace_summary"](f)
            self.assertFalse(state["direct"])
            self.assertEqual(state["transitions"], 2)

    def test_flip_diagnostics_cannot_be_enabled_for_stock_or_virtual(self):
        for args in (
            ["--panel"],
            ["--rehearse", "--lab", "on"],
            ["--headless", "--lab", "off"],
        ):
            with (
                self.subTest(args=args),
                mock.patch.object(os, "geteuid", return_value=1000, create=True),
                mock.patch("sys.argv", ["probe", ".", "sway", "--flips", *args]),
                self.assertRaisesRegex(RuntimeError, "flip correlation"),
            ):
                scan["main"]()

    def test_match_unique_hardware_completions_in_time_and_sequence(self):
        parse = scan["parse_flips"]
        join = scan["join_flips"]
        # The same sequence counter can occur on different outputs and can
        # wrap. FB identifiers alone are reused and aren't evidence.
        raw = "".join(
            f"[drm.c:42] Odin flip {i} {i * 10000000} 257 68 {10 + i % 3} 8\n"
            for i in range(1, 6)
        )
        raw += "Odin flip 1 10000000 14 68 99 8\n"
        keys = [[i, i * 10000000] for i in range(1, 6)]
        flips = parse(raw)
        readings = [
            {
                "planes": [
                    {
                        "panel_crtc": 257,
                        "crtc": 257,
                        "plane": 68,
                        "type": "primary",
                        "stable": True,
                        "fb": 10 + i % 3,
                        "t_ns": i * 10000000 + 1000,
                        "rotation_mask": 8,
                    }
                ]
            }
            for i in range(1, 5)
        ]
        result = join(readings, keys, flips, 100)
        self.assertEqual(result["state"], "aligned")
        self.assertEqual(
            join(readings, keys + [[2, 68000000]], flips, 100)["state"], "conflicting"
        )
        self.assertEqual(
            join(readings, keys + [[27, 20000000]], flips, 100)["state"], "conflicting"
        )
        self.assertEqual(
            (result["matched"], result["snapshots"], result["framebuffers"]), (5, 4, 3)
        )
        self.assertEqual(join(readings, keys, {}, 100)["state"], "incomplete")
        self.assertEqual(
            join(readings, keys + keys[:1], flips, 100)["state"], "conflicting"
        )
        self.assertEqual(
            join(readings, keys, parse(raw + raw), 100)["state"], "conflicting"
        )
        self.assertEqual(
            join(readings, keys[:-1] + [[5, 50000001]], flips, 100)["state"],
            "incomplete",
        )
        self.assertEqual(
            join(readings, keys, parse(raw.replace(" 68 11 8", " 89 11 8")), 100)[
                "state"
            ],
            "conflicting",
        )
        self.assertEqual(
            join(readings, keys, parse(raw.replace(" 68 11 8", " 68 11 2")), 100)[
                "state"
            ],
            "conflicting",
        )
        readings[0]["planes"][0]["fb"] = 12
        self.assertEqual(join(readings, keys, flips, 100)["state"], "aligned")
        readings[0]["planes"][0]["fb"] = 10
        self.assertEqual(join(readings, keys, flips, 100)["state"], "unconfirmed")
        readings[0]["planes"][0]["panel_crtc"] = 14
        self.assertEqual(join(readings, keys, flips, 100)["state"], "incomplete")
        self.assertEqual(
            parse(
                "TEST_ONLY 6 2000000 257 68 11 8\nOdin flip 0 10000000 257 68 11 8\nOdin flip 1 123 257 68 11 8\n"
            ),
            {},
        )

    @mock.patch.object(time, "CLOCK_MONOTONIC", 1, create=True)
    def test_flip_join_is_optional_and_cannot_upgrade_a_failing_phase(self):
        data = sample()
        data["columns"].append("sequence")
        for i, row in enumerate(data["frames"]):
            row.append(i + 1)
        edges = [950000000, 1050000000, 2900000000, 3000000000]
        result = scan["summarize"](data, edges, collect_keys=True)
        for stage in scan["PHASES"]:
            phase = result["phases"][stage]
            self.assertEqual(len(phase["_feedback"]), phase["presented"])
        self.assertNotIn("_feedback", scan["summarize"](data, edges)["phases"]["menu"])
        trial = {
            "scope": "panel",
            "report": result,
            "observations": {p: [] for p in scan["PHASES"]},
        }
        self.assertEqual(
            scan["evidence"](trial, {})["physical"]["menu"]["verdict"], "no-zero-copy"
        )
        self.assertIsNone(scan["evidence"]({"scope": "virtual"}, {})["physical"])

    def test_flip_snapshot_cannot_skip_an_unmatched_panel_flip(self):
        # At 42 ms the most recent panel flip is #5, not client frame #4.
        stamps = [i * 8_333_000 for i in range(1, 9)]
        keys = [[i, t] for i, t in enumerate(stamps, 1) if i != 5]
        raw = "".join(f"Odin flip {i} {t} 257 68 {10+i} 8\n"
                      for i, t in enumerate(stamps, 1))
        rows = [
            {"planes": [dict(panel_crtc=257, crtc=257, plane=68, type="primary",
                             stable=True, fb=10+i, t_ns=stamps[i-1]+1000, rotation_mask=8)]}
            for i in (2, 5, 7)
        ]

        def state(more=""):
            return scan["join_flips"](rows, keys, scan["parse_flips"](raw + more), 120)["state"]

        middle = rows[1]["planes"][0]
        middle["fb"] = 14
        self.assertEqual(state(), "unconfirmed")
        middle["fb"] = 16  # adjacent next client frame is still allowed
        self.assertEqual(state(), "aligned")
        self.assertEqual(state("Odin flip 2 17000000 257 68 99 8\n"), "conflicting")
        self.assertEqual(state("Odin flip 20 16666000 257 68 99 8\n"), "conflicting")
        self.assertEqual(state("Odin flip 2 16666000 258 68 99 8\n"), "aligned")

    def test_partial_feedback_never_proves_all_presentations(self):
        keys = [[n, n * 16_666_000] for n in range(1, 17)]
        flips = {(7, n, t): (68, 10+n%2, 8) for n, t in keys}
        records = [dict(scene=None, planes=[dict(
            crtc=7, panel_crtc=7, plane=68, type="primary", stable=True, fb=10+n%2,
            t_ns=t, buffer=[1920, 1080], source_xywh=[0, 0, 1920, 1080],
            origin=[0, 0], destination=[1080, 1920], fourcc="XR24", rotation_mask=8,
        )]) for n, t in keys[:3]]
        phase = dict(window_ns=[keys[0][1], keys[-1][1]], zero=16, presented=16,
                     longest_zero=16, hardware=16, timed_out=0, _feedback=keys)
        report = dict(hz=60, buffer=[1920, 1080], wl_transform=0, streak_frames=15,
                      phases=dict.fromkeys(scan["PHASES"], phase))
        trial = dict(scope="panel", report=report,
                     observations=dict.fromkeys(scan["PHASES"], records))

        def verdict():
            return scan["evidence"](trial, flips)["physical"]["full"]["verdict"]

        self.assertEqual(verdict(), "primary-consistent")
        phase["_feedback"] = keys[:-1]
        self.assertEqual(verdict(), "trace-incomplete")

    def test_pacing_covers_transition_and_distinguishes_slots(self):
        for hz in (60, 120):
            data = sample()
            data["columns"].append("slot")
            rows = []
            for i in range(5 * hz):
                slot = i + int(i > 3 * hz)
                at = slot * 1_000_000_000 // hz
                rows.append([at, "presented", at + 2_000_000, 2_000_000,
                             1_000_000_000 // hz, 15 if i < hz or i >= 3*hz else 7, slot])
            data.update(hz=hz, frames=rows, measured={"submitted": len(rows)})
            report = self.measure(data)
            self.assertIs(report["zero_copy_interruption"], True)
            info = report["pacing"]
            self.assertEqual(info["intervals"], len(rows) - 1)
            self.assertEqual((info["long"], info["long_outside_stable"]), (1, 1))
            self.assertEqual(info["missed_slots_between"], 1)
            self.assertEqual(info["long_duration_ns"], 2_000_000_000 // hz)
            self.assertEqual(info["long_excess_ms"], round(1000 / hz, 3))
            self.assertEqual(report["first_zero_after_close_ms"], 2)
            self.assertEqual(report["sustained_zero_after_close_ms"], 2)
            self.assertEqual(report["paced_zero_after_close_ms"], round(2 + 2000 / hz, 3))
            self.assertEqual(sum(p["discarded"] for p in report["phases"].values()), 0)

    def test_unrecorded_slots_are_not_assumed_gapless(self):
        report = self.measure(sample())
        self.assertIsNone(report["zero_copy_interruption"])
        self.assertIsNone(report["paced_zero_after_close_ms"])
        self.assertIsNone(report["pacing"]["missed_slots_between"])
        self.assertEqual(report["pacing"]["long_outside_stable"], 0)
        self.assertEqual(report["pacing"]["long"], 1)

    def test_zero_pacing_threshold_is_strict(self):
        for hz in (60, 120):
            limit = 1_500_000_000 // hz
            for extra in (-1, 0, 1):
                rows = [dict(state="presented", flags=15, slot=i, present_ns=t)
                        for i, t in enumerate((1, 1+limit+extra))]
                _, start = scan["zero_runs"](rows, 2, paced_hz=hz)
                self.assertEqual(start, None if extra > 0 else 1)

            # A missed submission slot is independently sufficient to break
            # the paced streak even when the observed gap is below threshold.
            rows = [dict(state="presented", flags=15, slot=s, present_ns=1 + i*10**9//hz)
                    for i, s in enumerate((1, 3, 4))]
            self.assertEqual(scan["zero_runs"](rows, 2), (3, 1))
            self.assertEqual(scan["zero_runs"](rows, 2, paced_hz=hz), (2, 1 + 10**9//hz))

    @mock.patch.object(time, "CLOCK_MONOTONIC", 1, create=True)
    def test_control_never_claims_menu_recovery(self):
        data = sample()
        for row in data["frames"]:
            if row[1] == "presented":
                row[5] = 15
        edges = [10**9, 10**9, 2_700_000_000, 3_000_000_000]
        report = scan["summarize"](data, edges, control=True)
        self.assertTrue(report["control_no_menu"])
        self.assertIsNone(report["zero_copy_interruption"])
        for row in data["frames"]:
            if row[1] == "discarded":
                row[1:] = ["presented", row[0]+2_000_000, 2_000_000, 16_666_667, 15]
        self.assertIs(self.measure(data)["zero_copy_interruption"], False)
        for field in ("opening_ms", "teardown_ms", "first_zero_after_close_ms",
                      "sustained_zero_after_close_ms", "paced_zero_after_close_ms"):
            self.assertIsNone(report[field])
        self.assertGreater(report["phases"]["resumed"]["zero"], 0)

    def test_invalid_clock_cannot_create_recovery(self):
        for index in (180, 240):
            data = sample()
            row = data["frames"][index]
            row[2:4] = [row[0] - 1, -1]
            with self.assertRaises(RuntimeError):
                self.measure(data)

    def test_phase_separation(self):
        report = self.measure(sample())
        full, menu, resumed = report["phases"].values()
        self.assertEqual(full["zero"], full["presented"])
        self.assertEqual(menu["zero"], 0)
        self.assertEqual(menu["discarded"], 1)
        self.assertEqual(menu["long"], 1)
        self.assertEqual(resumed["zero"], resumed["presented"])
        self.assertEqual(report["first_zero_after_close_ms"], 2)
        self.assertEqual(report["opening_ms"], 50)
        self.assertEqual(report["teardown_ms"], 400)

    def test_never_infer_scanout_from_hardware_clock(self):
        data = sample()
        for row in data["frames"]:
            if row[-1] is not None:
                row[-1] = 7
        report = self.measure(data)
        self.assertIsNone(report["first_zero_after_close_ms"])
        self.assertTrue(
            all(d["hardware"] and not d["zero"] for d in report["phases"].values())
        )

    def test_reject_missing_or_incomparable_data(self):
        for field, value in (
            ("clock_id", 4),
            ("fullscreen", False),
            ("frames", []),
            ("size", [1280, 720]),
        ):
            with self.subTest(field=field), self.assertRaises(RuntimeError):
                self.measure(dict(sample(), **{field: value}))

    def test_virtual_kwin_only_seeds_approved_modes(self):
        probe = scan["virtual_tools"]()
        with tempfile.TemporaryDirectory() as d:
            out = Path(d) / "test"
            with self.assertRaises(ValueError):
                probe["seed_virtual_kwin"](out, 100)
            self.assertFalse(out.exists())
            for hz in (60, 120):
                for rotate in (False, True):
                    probe["seed_virtual_kwin"](out, hz, rotate)
                    panel = json.loads(out.read_bytes())[0]["data"][0]
                    self.assertEqual(panel["connectorName"], "Virtual-0")
                    self.assertEqual(
                        panel["mode"]["basic"]["width"], 1080 if rotate else 1920
                    )
                    self.assertEqual(panel["mode"]["basic"]["refreshRate"], hz * 1000)
                    self.assertEqual(
                        panel["transform"], "Rotated270" if rotate else "Normal"
                    )
                    self.assertEqual(
                        panel.get("customModes", []),
                        [panel["mode"]] if hz == 120 else [],
                    )
                    with self.assertRaises(FileExistsError):
                        probe["seed_virtual_kwin"](out, 60)
                    out.unlink()

    def test_virtual_kwin_rejects_listed_but_inactive_refresh(self):
        probe = scan["virtual_tools"]()
        example = """logical_width: 1920, logical_height: 1080
subpixel_orientation: unknown, output_transform: 270°,
width: 1080 px, height: 1920 px, refresh: 60.000 Hz,
    flags: current preferred
width: 1080 px, height: 1920 px, refresh: 120.000 Hz,
    flags: none
"""
        mode = probe["check_virtual_mode"]
        self.assertEqual(mode(example, 60)["rotation"], 270)
        with self.assertRaises(RuntimeError):
            mode(example, 120)
        fixed = example.replace("current preferred", "preferred").replace(
            "none", "current"
        )
        self.assertEqual(mode(fixed, 120)["hz"], 120)
        for bad in ("270°", "logical_width: 1920", "height: 1920", "current"):
            with self.assertRaises(RuntimeError):
                mode(fixed.replace(bad, "?"), 120)
        for bad in ([], [16666666], [8333333, 16666666]):
            with self.assertRaises(RuntimeError):
                probe["check_virtual_feedback"](bad, 120)
        probe["check_virtual_feedback"]([8333333, 8333333], 120)

    def test_kwin_seed_is_private_and_one_to_one(self):
        with tempfile.TemporaryDirectory() as d:
            old = Path(d) / "desktop"
            new = Path(d) / "test"
            old.write_text(
                json.dumps(
                    [
                        {
                            "name": "outputs",
                            "data": [
                                {
                                    "connectorName": "DSI-1",
                                    "transform": "Rotated270",
                                    "scale": 1.35,
                                    "mode": {
                                        "width": 1080,
                                        "height": 1920,
                                        "refreshRate": 120000,
                                    },
                                    "highDynamicRange": True,
                                    "brightness": 0.4,
                                }
                            ],
                        }
                    ]
                )
            )
            snapshot = old.read_bytes()
            scan["seed_kwin"](old, new, 60, 0.25)
            self.assertEqual(old.read_bytes(), snapshot)
            panel = json.loads(new.read_bytes())[0]["data"][0]
            self.assertTrue(panel["highDynamicRange"])
            self.assertEqual(panel["scale"], 1)
            self.assertEqual(panel["mode"]["refreshRate"], 60000)
            self.assertEqual(panel["brightness"], 0.25)
            with self.assertRaises(FileExistsError):
                scan["seed_kwin"](old, new, 120, 0.3)
            nested = json.loads(snapshot)
            output = nested[0]["data"][0]
            output["mode"] = {"basic": output["mode"], "flags": 1}
            old.write_text(json.dumps(nested))
            scan["seed_kwin"](old, Path(d) / "nested", 60, 0.75)
            mode = json.loads((Path(d) / "nested").read_bytes())[0]["data"][0]["mode"]
            self.assertEqual(mode["basic"]["refreshRate"], 60000)
            self.assertNotIn("refreshRate", mode)

    def test_jay_virtual_cannot_be_used_as_a_panel_or_change_other_backends(self):
        for args in (
            ["jay-virtual", "--panel", "--jay-sha256", "a" * 64],
            ["jay-virtual", "--rehearse"],
            ["jay-virtual", "--rehearse", "--jay-sha256", "a" * 64, "--lab", "on"],
            ["kwin", "--rehearse", "--jay-sha256", "a" * 64],
        ):
            with (
                self.subTest(args=args),
                mock.patch.object(os, "geteuid", return_value=1000, create=True),
                mock.patch("sys.argv", ["trial", "private", *args]),
                self.assertRaisesRegex(RuntimeError, "Jay"),
            ):
                scan["main"]()
        with tempfile.TemporaryDirectory() as d:
            destination = Path(d)
            (destination / "jay-virtual").write_bytes(b"invalid artifact")
            cmd = []
            with self.assertRaisesRegex(RuntimeError, "unexpected Jay lab artifact"):
                scan["bind_jay"](cmd, destination, "0" * 64)
            self.assertEqual(cmd, [])

    def test_jay_checks_parent_and_both_commands(self):
        with (
            tempfile.TemporaryDirectory() as d,
            mock.patch.object(os, "readlink", return_value="/app/jay-virtual") as link,
        ):
            proc = Path(d)
            for pid in ("10", "11"):
                (proc / pid).mkdir()
                (proc / pid / "cmdline").write_bytes(
                    b"/app/jay-virtual\0run\0--backends\0headless\0"
                )
            (proc / "11" / "status").write_text("Name:\tjay\nPPid:\t10\n")
            self.assertTrue(scan["jay_child"](10, 11, proc))
            self.assertFalse(scan["jay_child"](9, 11, proc))
            link.return_value = "/app/something-else"
            self.assertFalse(scan["jay_child"](10, 11, proc))
            link.return_value = "/app/jay-virtual"
            (proc / "11" / "cmdline").write_bytes(
                b"/app/jay-virtual\0run\0--backends\0metal\0"
            )
            self.assertFalse(scan["jay_child"](10, 11, proc))
        self.assertEqual(
            scan["evidence"]({"scope": "virtual", "report": {"zero_copy": 120}}),
            {"scope": "virtual", "physical": None},
        )

    def test_running_desktop_is_never_a_test_seat(self):
        with mock.patch.dict(os.environ, {}, clear=True):
            with self.assertRaisesRegex(RuntimeError, "opt-in"):
                scan["check_panel"](None)
            os.environ.update(
                AURORA_ALLOW_PHYSICAL_PROBE="1",
                XDG_SEAT="seat0",
                XDG_SESSION_TYPE="wayland",
                XDG_SESSION_ID="1",
                WAYLAND_DISPLAY="wayland-0",
            )
            with self.assertRaisesRegex(RuntimeError, "clean session"):
                scan["check_panel"](None)

    def test_bundle_rejects_untrusted_members(self):
        for name, link in [
            ("Aurora/webkit/../escape", None),
            ("Aurora/webkit/x", "../../escape"),
            ("Aurora/webkit/x", "/tmp/out"),
            ("Aurora/webkit/steamclient.so", None),
        ]:
            with self.subTest(name=name, link=link), tempfile.TemporaryDirectory() as d:
                p = Path(d) / "source.tgz"
                with tarfile.open(p, "w:gz") as source:
                    m = tarfile.TarInfo(name)
                    if link:
                        m.type = tarfile.SYMTYPE
                        m.linkname = link
                    source.addfile(m)
                with p.open("rb") as fp:
                    expected = bundle["digest"](fp)
                with tarfile.open(fileobj=io.BytesIO(), mode="w") as dest:
                    with self.assertRaisesRegex(ValueError, "checksum"):
                        bundle["add"](dest, {}, (p, "0" * 64), "Aurora", "", True)
                    with self.assertRaises(ValueError):
                        bundle["add"](dest, {}, (p, expected), "Aurora", "", True)


class Bundle(unittest.TestCase):
    root = "Aurora-Linux-aarch64"
    host = {
        "libexec/decky/start-host": 0o755,
        "libexec/decky/bridge.py": 0o644,
        "libexec/decky/host.js": 0o644,
        "libexec/decky/NOTICE": 0o644,
    }

    def component(self, folder, prefix, files):
        from pathlib import PurePosixPath

        path = Path(folder) / (prefix + ".tgz")
        with tarfile.open(path, "w:gz") as archive:
            directories = set()
            for name, mode in files.items():
                file = PurePosixPath(prefix, name)
                for parent in reversed(file.parents):
                    if not parent.parts or parent in directories:
                        continue
                    directories.add(parent)
                    item = tarfile.TarInfo(str(parent))
                    item.type, item.mode = tarfile.DIRTYPE, 0o755
                    archive.addfile(item)
                content = str(file).encode()
                item = tarfile.TarInfo(str(file))
                item.mode, item.size = mode, len(content)
                archive.addfile(item, io.BytesIO(content))
        with path.open("rb") as stream:
            return path, bundle["digest"](stream)

    def test_bundle_uses_only_the_current_host_with_original_modes(self):
        from types import SimpleNamespace

        base = {
            name: 0o755
            for name in (
                "aurora", "launch-aurora", "aurora-html-helper",
                "libexec/aurora-html-helper",
                "start-aurora-sway",
                "start-aurora-wayland",
            )
        }
        base.update({"LICENSE": 0o644, "PINYIN-NOTICE.txt": 0o644})
        with tempfile.TemporaryDirectory() as folder:
            args = SimpleNamespace(
                output=Path(folder) / "bundle.tgz",
                aurora=self.component(folder, self.root, {**base, **self.host}),
                sway=self.component(
                    folder,
                    "Sway-Odin3-aarch64",
                    {"sway": 0o755, "swaymsg": 0o755, "LICENSE": 0o644},
                ),
                lab=None,
                webkit=self.component(folder, "Aurora", {
                    "webkit/usr/libexec/webkit2gtk-4.1/WebKitWebProcess": 0o755,
                    "libexec/decky/host.js": 0o644,
                    "libexec/decky/profile.json": 0o644,
                }),
            )
            bundle["check_aurora"](args.aurora[0])
            with mock.patch("builtins.print"):
                bundle["build"](args)
            with tarfile.open(args.output) as archive:
                files = {
                    item.name.removeprefix("Aurora/"): item.mode
                    for item in archive
                    if item.isfile() and item.name.startswith("Aurora/libexec/decky/")
                }
                self.assertEqual(files, self.host)
                for name in self.host:
                    data = archive.extractfile(f"Aurora/{name}").read()
                    self.assertEqual(data, f"{self.root}/{name}".encode())

            # An old application needs explicit opt-in and must never inherit
            # the web runtime donor's renderer or private profile.
            args.aurora = self.component(folder, self.root, base)
            args.output = Path(folder) / "legacy.tgz"
            with self.assertRaisesRegex(ValueError, "Decky"):
                bundle["build"](args)
            self.assertFalse(args.output.exists())
            self.assertFalse(args.output.with_suffix(".tgz.sha256").exists())
            args.legacy_no_decky = True
            with mock.patch("builtins.print"):
                bundle["build"](args)
            with tarfile.open(args.output) as archive:
                self.assertFalse(any("/decky" in name for name in archive.getnames()))

    def test_bundle_rejects_incomplete_unsafe_or_private_content(self):
        def entries():
            for name, mode in {"aurora": 0o755, **self.host}.items():
                item = tarfile.TarInfo(f"{self.root}/{name}")
                item.mode, item.size = mode, 1
                yield item
            for suffix in ("", "/libexec", "/libexec/decky"):
                name = self.root + suffix
                item = tarfile.TarInfo(name)
                item.type = tarfile.DIRTYPE
                yield item

        def reject(items):
            for legacy in (False, True):
                with self.assertRaises(ValueError):
                    list(bundle["aurora_payload"](items, legacy_no_decky=legacy))

        for name in self.host:
            with self.subTest(name=name):
                files = list(entries())
                target = next(
                    member for member in files if member.name == f"{self.root}/{name}"
                )
                reject([member for member in files if member is not target])
                reject(files + [target])
                for field, value in (
                    ("size", 0), ("type", tarfile.SYMTYPE), ("type", tarfile.LNKTYPE),
                    ("type", tarfile.DIRTYPE),
                    ("mode", target.mode ^ 0o111),
                    ("mode", target.mode | 0o002),
                ):
                    previous = getattr(target, field)
                    setattr(target, field, value)
                    reject(files)
                    setattr(target, field, previous)
        for extra in (
            "libexec/decky/dist/host.js", "libexec/decky/node_modules/react/index.js",
            "libexec/decky/profile.json", "libexec/decky/host.js.map",
            "decky-samples/example.js", "profile/Preferences", "node_modules/asset",
        ):
            with self.subTest(extra=extra):
                reject([*entries(), tarfile.TarInfo(f"{self.root}/{extra}")])


if __name__ == "__main__":
    unittest.main()
