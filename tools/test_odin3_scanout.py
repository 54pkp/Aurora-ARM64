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
    def test_guide_window_after_noisy_startup_requires_full_feedback(self):
        limit = scan["MENU_LOG_LIMIT"]
        startup = b"x" * limit + b"\n"
        frame = b"aurora-layer-ui: guide 110\naurora-layer-present: guide 120\n"
        log = mock.Mock()
        raw = startup + frame
        read = lambda fd, length, offset: raw[offset:offset + length]
        with mock.patch.object(os, "pread", read, create=True):
            with self.assertRaisesRegex(RuntimeError, "exceeded budget"):
                scan["menu_text"](log, 0)
            text = scan["menu_text"](log, len(startup))
        first = scan["first_guide"]
        self.assertEqual(first(text, 100, 128), 120)
        self.assertIsNone(first(text.rstrip(), 100, 128))
        for start, now in ((121, 125), (99, 119)):
            with self.assertRaisesRegex(RuntimeError, "presentation clock"):
                first(text, start, now)

    def test_guide_wait_does_not_promote_ui_or_swap_or_leak_diagnostics(self):
        trace = (
            "aurora-layer-ui: guide 110\naurora-layer-step: ack\n"
            "aurora-layer-step: swap\naurora-layer: /private/marker\n"
            "aurora-layer-step: untrusted_label\naurora-layer-present: quick 140\n"
        )
        report = scan["menu_progress"](trace, 0, True)
        self.assertEqual(report["ui"], 1)
        self.assertEqual(report["present"], 0)
        self.assertEqual(report["steps"]["ack"], 1)
        self.assertEqual(report["steps"]["swap"], 1)
        self.assertEqual(report["layer_error"], 1)
        self.assertNotIn("private", json.dumps(report))
        self.assertNotIn("untrusted_label", json.dumps(report))
        self.assertIsNone(scan["first_guide"](trace, 100, 160))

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

    def test_flip_snapshot_requires_unique_client_explanation(self):
        keys = [
            (1, 10_000_000), (2, 18_333_000), (3, 26_666_000),
            (4, 35_000_000), (5, 43_333_000),
        ]
        without_second = [keys[0], *keys[2:]]
        rows = [
            {"planes": [dict(panel_crtc=118, crtc=118, plane=47, type="primary",
                             stable=True, fb=fb, t_ns=t, rotation_mask=8)]}
            for t, fb in ((14_000_000, 201), (28_000_000, 202), (36_000_000, 201))
        ]

        def raw(second):
            attrs = [(47, 201, 8), second, (47, 202, 8), (47, 201, 8), (47, 202, 8)]
            return "".join(f"Odin flip {seq} {t} 118 {plane} {fb} {rot}\n"
                           for (seq, t), (plane, fb, rot) in zip(keys, attrs))

        def joined(feedback, log, hz=120):
            return scan["join_flips"](rows, feedback, scan["parse_flips"](log), hz)

        # A second possible explanation is ambiguous even without its feedback.
        for feedback in (keys, without_second):
            with self.subTest(feedback=len(feedback)):
                result = joined(feedback, raw((47, 201, 8)))
                self.assertEqual(result["matched"], len(feedback))
                self.assertEqual(result["snapshots"], 2)
                self.assertEqual(result["state"], "unconfirmed")

        # Different FB, plane or rotation rules out the intervening completion.
        for other in ((47, 203, 8), (48, 201, 8), (47, 201, 2)):
            with self.subTest(other=other):
                result = joined(without_second, raw(other))
                self.assertEqual(result["snapshots"], 3)
                self.assertEqual(result["state"], "aligned")

        # A duplicate or time collision on the non-client side cannot rule it out.
        distinct = raw((47, 203, 8))
        for extra in ("Odin flip 2 18333000 118 47 204 8\n",
                      "Odin flip 20 18333000 118 48 204 8\n"):
            with self.subTest(extra=extra):
                result = joined(without_second, distinct + extra)
                self.assertEqual(result["snapshots"], 2)
                self.assertEqual(result["state"], "unconfirmed")
        # Identical seq/ns on another output are harmless when the sampled
        # panel identity is consistent, not when the observations disagree.
        two_outputs = (distinct + "Odin flip 1 10000000 119 47 201 8\n"
                       "Odin flip 2 18333000 119 47 201 8\n")
        result = joined(without_second, two_outputs)
        self.assertEqual((result["state"], result["matched"], result["snapshots"]),
                         ("aligned", 4, 3))
        mixed = [
            rows[0],
            {"planes": [dict(rows[1]["planes"][0], panel_crtc=119, crtc=119)]},
            rows[2],
        ]
        parsed = scan["parse_flips"](two_outputs)
        self.assertEqual(scan["join_flips"](mixed, without_second, parsed, 120)["state"],
                         "incomplete")
        result = joined(without_second, "")
        self.assertEqual((result["state"], result["matched"], result["snapshots"]),
                         ("incomplete", 0, 0))
        self.assertEqual(joined(without_second, two_outputs, hz=0)["state"], "incomplete")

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

        untraced = scan["evidence"](trial)["physical"]["full"]
        self.assertEqual(untraced["verdict"], "primary-consistent")
        self.assertNotIn("flip_trace", untraced)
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

    def test_feedback_straddling_close_and_transition_losses(self):
        data = sample()
        # An earlier submission is shown after closure, ahead of row 180.
        data["frames"][179] = [2_999_000_000, "presented", 3_001_000_000,
                               2_000_000, 16_666_667, 15]
        # The gap from 149 to 152 straddles the menu's stable end at 2.5 s.
        data["frames"][150][1:] = ["discarded", None, None, None, None]
        data["frames"][151][1:] = ["timeout", None, None, None, None]
        report = self.measure(data)
        self.assertEqual(report["first_zero_by_present_after_close_ms"], 1)
        self.assertEqual(report["first_inflight_zero_after_close_ms"], 1)
        self.assertEqual(report["first_zero_after_close_ms"], 2)
        self.assertEqual(report["sustained_zero_after_close_ms"], 2)
        pace = report["pacing"]
        self.assertEqual((pace["long"], pace["long_outside_stable"]), (3, 2))
        self.assertEqual(pace["discarded_outside_stable"], 1)
        self.assertEqual(pace["timed_out_outside_stable"], 1)
        self.assertEqual(pace["max_interval_ms"], 50)
        menu = report["phases"]["menu"]
        self.assertEqual((menu["discarded"], menu["timed_out"]), (1, 0))
        self.assertEqual(menu["max_interval_ms"], 33.333)
        shown = [row[2] for row in data["frames"] if row[1] == "presented"]
        self.assertEqual(pace["interval_ms"],
                         scan["percentiles"]([b-a for a, b in zip(shown, shown[1:])]))

    def test_inflight_zero_alone_never_proves_a_new_submission(self):
        data = sample()
        data["frames"][179] = [2_998_000_000, "presented", 3_000_000_000,
                               2_000_000, 16_666_667, 15]
        for row in data["frames"][180:]:
            row[5] = 7
        report = self.measure(data)
        self.assertEqual(report["first_zero_by_present_after_close_ms"], 0)
        self.assertEqual(report["first_inflight_zero_after_close_ms"], 0)
        self.assertIsNone(report["first_zero_after_close_ms"])
        self.assertIsNone(report["sustained_zero_after_close_ms"])

    def test_unrecorded_slots_are_not_assumed_gapless(self):
        report = self.measure(sample())
        self.assertIsNone(report["zero_copy_interruption"])
        self.assertIsNone(report["paced_zero_after_close_ms"])
        self.assertIsNone(report["pacing"]["missed_slots_between"])
        self.assertEqual(report["first_zero_by_present_after_close_ms"], 2)
        self.assertIsNone(report["first_inflight_zero_after_close_ms"])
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
        self.assertIsNone(report["first_zero_by_present_after_close_ms"])
        self.assertIsNone(report["first_inflight_zero_after_close_ms"])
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

    def test_flags_and_feedback_counts_must_agree(self):
        data = sample()
        data["measured"].update(presented=299, discarded=1, timed_out=0, zero_copy=180,
                                hw_clock=299, hw_completion=299, vsync=299)
        self.assertGreater(self.measure(data)["phases"]["resumed"]["zero"], 0)
        for row in data["frames"]:
            if row[1] == "presented":
                row[5] = 7
        with self.subTest(counter="zero_copy"), self.assertRaises(RuntimeError):
            self.measure(data)
        data["measured"]["zero_copy"] = 0
        self.assertIsNone(self.measure(data)["first_zero_after_close_ms"])
        for field in ("ok", "fullscreen"):
            with self.subTest(field=field), self.assertRaises(RuntimeError):
                self.measure(dict(data, **{field: "false"}))
        for invalid in (-1, 2**32+15, True):
            with self.subTest(flags=invalid), self.assertRaises(RuntimeError):
                bogus = sample()
                for row in bogus["frames"][180:]:
                    row[5] = invalid
                self.measure(bogus)

    def test_boolean_and_float_timestamps_are_not_integers(self):
        for key, value in (("discarded", True), ("timed_out", False),
                           ("submitted", 300.0), ("presented", 299.0)):
            bad = sample()
            bad["measured"][key] = value
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                self.measure(bad)
        for index in (0, 2, 3):
            bad = sample()
            bad["frames"][0][index] = float(bad["frames"][0][index])
            with self.subTest(column=index), self.assertRaises(RuntimeError):
                self.measure(bad)
        bad = sample()
        bad["clock_id"] = True
        with self.assertRaises(RuntimeError):
            self.measure(bad)

    def test_interval_chain_detects_missing_presentation(self):
        data = sample()
        data["columns"].append("interval_ns")
        previous = None
        for row in data["frames"]:
            stamp = row[2]
            row.append(None if previous is None or stamp is None else stamp - previous)
            if stamp is not None:
                previous = stamp
        self.assertEqual(self.measure(data)["phases"]["menu"]["discarded"], 1)
        del data["frames"][210]
        data["measured"]["submitted"] -= 1
        with self.assertRaises(RuntimeError):
            self.measure(data)

    def test_snapshot_times_and_flip_order_must_advance(self):
        def classify(seqs, samples):
            keys = [[seq, (i + 1) * 8_333_000] for i, seq in enumerate(seqs)]
            raw = "".join(f"Odin flip {seq} {stamp} 257 68 {10+i%2} 8\n"
                          for i, (seq, stamp) in enumerate(keys))
            rows = [dict(planes=[dict(panel_crtc=257, crtc=257, plane=68,
                         type="primary", stable=True, fb=10+i%2,
                         t_ns=keys[i][1]+1000, rotation_mask=8)]) for i in samples]
            return scan["join_flips"](rows, keys, scan["parse_flips"](raw), 120)["state"]

        normal = [1, 2, 3, 4, 5]
        self.assertEqual(classify([2**32-2, 2**32-1, 1, 2, 3], [0, 1, 2]), "aligned")
        self.assertEqual(classify(normal, [0, 1, 2]), "aligned")
        self.assertNotEqual(classify(normal, [0, 1, 1]), "aligned")
        self.assertNotEqual(classify(normal, [0, 2, 1]), "aligned")
        self.assertNotEqual(classify([1, 2, 9, 4, 5], [0, 1, 2]), "aligned")

    def test_same_feedback_count_cannot_hide_out_of_phase_flip(self):
        keys = [[i, i * 16_666_000] for i in range(1, 18)]
        flips = {(7, n, t): (68, 10+n%2, 8) for n, t in keys}
        rows = [dict(scene=dict(direct=True, failed=0), planes=[dict(
            panel_crtc=7, crtc=7, plane=68, type="primary", stable=True, fb=10+n%2,
            t_ns=t, rotation_mask=8, buffer=[1920, 1080], source_xywh=[0, 0, 1920, 1080],
            origin=[0, 0], destination=[1080, 1920], fourcc="XR24",
        )]) for n, t in keys[3:6]]
        phase = dict(window_ns=[keys[0][1], keys[15][1]], presented=16, zero=16,
                     longest_zero=16, hardware=16, timed_out=0, _feedback=keys[:16])
        report = dict(hz=60, buffer=[1920, 1080], wl_transform=0, streak_frames=15,
                      phases=dict.fromkeys(scan["PHASES"], phase))
        trial = dict(scope="panel", report=report,
                     observations=dict.fromkeys(scan["PHASES"], rows))

        def verdict():
            return scan["evidence"](trial, flips)["physical"]["full"]["verdict"]

        self.assertEqual(verdict(), "primary-consistent")
        phase["_feedback"] = [[None, keys[0][1]], *keys[1:16]]
        self.assertEqual(verdict(), "trace-incomplete")
        phase["_feedback"] = keys[:16]
        phase.update(submitted=17, discarded=1)
        self.assertEqual(verdict(), "insufficient")
        phase.update(submitted=16, discarded=0)
        phase["_feedback"] = keys[:15] + keys[16:]
        self.assertNotEqual(verdict(), "primary-consistent")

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

    def test_panel_mode_uses_advertised_millihertz_and_checks_active_timing(self):
        mode = dict(width=1080, height=1920, htotal=1200, vtotal=2000,
                    clock_khz=288384, refresh_mhz=120160)
        low = dict(mode, clock_khz=144192, refresh_mhz=60080)
        snapshot = dict(active=mode, advertised=[low, mode])
        self.assertEqual(scan["observed_mode"](snapshot), mode)
        self.assertEqual(scan["verify_panel_mode"](mode, mode, 120), mode)
        self.assertEqual(scan["verify_panel_mode"](low, low, 60), low)
        other = dict(mode, clock_khz=288000, refresh_mhz=120000)
        for after, hz in ((low, 120), (mode, 60), (other, 120), (dict(mode, vtotal=0), 120),
                          (dict(mode, clock_khz=120), 120), (dict(mode, serial=1234), 120)):
            with self.subTest(hz=hz, after=after), self.assertRaises(RuntimeError):
                scan["verify_panel_mode"](mode, after, hz)
        with self.assertRaises(RuntimeError):
            scan["observed_mode"](dict(snapshot, active=other))
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            self.assertIsNone(scan["panel_rate"](root, 120))
            path = root / "panel-modes.json"
            path.write_text(json.dumps(snapshot))
            self.assertEqual(scan["panel_rate"](root, 60), 60080)
            self.assertEqual(scan["panel_rate"](root, 120), 120160)
            path.write_text(json.dumps(dict(snapshot, advertised=[mode, other])))
            for hz in (60, 120):
                with self.assertRaises(RuntimeError):
                    scan["panel_rate"](root, hz)

    def test_panel_display_sync_waits_for_the_authenticated_compositor(self):
        peer = mock.Mock()
        pack = scan["struct"].pack
        reply = pack("=III", 2, 12 << 16, 77)
        peer.recv.side_effect = [reply[:5], reply[5:]]
        scan["sync_display"](peer, time.monotonic() + 7)
        peer.sendall.assert_called_once_with(pack("=III", 1, 12 << 16, 2))
        for bad in (b"", pack("=III", 1, 12 << 16, 2)):
            peer.recv.side_effect = [bad]
            with self.assertRaises(RuntimeError):
                scan["sync_display"](peer, time.monotonic() + 7)

    def test_panel_display_sync_and_mode_probes_use_existing_deadlines(self):
        peer = mock.Mock()
        peer.recv.return_value = b"x"
        with mock.patch.object(time, "monotonic", side_effect=[6, 6.5, 7]):
            with self.assertRaisesRegex(RuntimeError, "startup deadline"):
                scan["sync_display"](peer, 7)
        self.assertEqual(peer.settimeout.call_args_list, [mock.call(1), mock.call(0.5)])
        server = mock.Mock()
        server.poll.return_value = None
        with mock.patch.object(time, "monotonic", side_effect=[0, 0.5, 1.99]), \
             mock.patch.object(time, "sleep") as sleep, \
             mock.patch.object(scan["subprocess"], "run") as helper:
            helper.return_value = mock.Mock(returncode=1, stderr=b"", stdout=b"")
            with self.assertRaisesRegex(RuntimeError, "active timing unavailable"):
                scan["initial_panel_mode"](Path("synthetic"), 120, server)
            sleep.assert_not_called()
            self.assertEqual(helper.call_count, 1)
            self.assertEqual(helper.call_args.kwargs["timeout"], 1.5)

    def test_panel_start_requires_two_fresh_matching_modes_and_strict_end(self):
        mode = dict(width=1080, height=1920, htotal=1200, vtotal=2000,
                    clock_khz=288384, refresh_mhz=120160)
        other = dict(mode, clock_khz=288000, refresh_mhz=120000)
        low = dict(mode, clock_khz=144192, refresh_mhz=60080)
        record = lambda active: mock.Mock(returncode=0, stderr=b"", stdout=json.dumps(
            dict(active=active, advertised=[mode, other, low])).encode())
        unavailable = mock.Mock(returncode=1, stderr=b"", stdout=b"")
        server = mock.Mock()
        server.poll.return_value = None
        root = Path("synthetic")
        with mock.patch.object(scan["time"], "sleep"), mock.patch.object(
            scan["subprocess"], "run",
            side_effect=[unavailable, record(low), record(mode), unavailable,
                         record(other), record(mode), record(mode), unavailable],
        ) as probe:
            self.assertEqual(scan["initial_panel_mode"](root, 120, server), mode)
            self.assertEqual(probe.call_count, 7)
            with self.assertRaises(scan["PanelNotReady"]):
                scan["active_panel_mode"](root)
            self.assertEqual(probe.call_count, 8)

    def test_panel_start_does_not_ignore_denial_bad_data_or_exit(self):
        server = mock.Mock()
        server.poll.return_value = None
        with mock.patch.object(scan["time"], "sleep"), mock.patch.object(scan["subprocess"], "run") as probe:
            for code, stderr, out, attempts in [
                (1, b"open DRM: private text", b"", 1),
                (2, b"private text", b"", 1),
                (1, b"", b"", 16),
                (0, b"", b"{}", 1),
            ]:
                probe.reset_mock()
                probe.return_value = mock.Mock(returncode=code, stderr=stderr, stdout=out)
                with self.assertRaises((RuntimeError, KeyError)) as error:
                    scan["initial_panel_mode"](Path("synthetic"), 120, server)
                self.assertNotIn("private text", str(error.exception))
                self.assertEqual(probe.call_count, attempts)
            probe.reset_mock()
            server.poll.return_value = 1
            with self.assertRaisesRegex(RuntimeError, "compositor exited"):
                scan["initial_panel_mode"](Path("synthetic"), 120, server)
            probe.assert_not_called()

    def test_kwin_preserves_desktop_timing_and_requests_a_native_rate(self):
        original = {"connectorName": "DSI-1", "transform": "Rotated270", "highDynamicRange": True,
                    "mode": {"flags": 1, "cvt": {"clock": 288384, "hdisplay": 1080, "vdisplay": 1920,
                                                  "htotal": 1200, "vtotal": 2000}}}
        with tempfile.TemporaryDirectory() as d:
            old = Path(d) / "source"
            new = Path(d) / "private"
            source = json.dumps([dict(name="outputs", data=[original])])
            old.write_text(source)
            scan["seed_kwin"](old, new, 60, 0.7, native_mhz=60080)
            data = json.loads(new.read_text())[0]["data"][0]
            self.assertEqual(old.read_text(), source)
            self.assertEqual(data["mode"], dict(width=1080, height=1920, refreshRate=60080))
            self.assertTrue(data["highDynamicRange"])
            for flags in (2, 8, 16, True, None):
                original["mode"]["flags"] = flags
                old.write_text(json.dumps([dict(name="outputs", data=[original])]))
                with self.assertRaises(RuntimeError):
                    scan["seed_kwin"](old, Path(d) / "invalid", 60, 0.7)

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


class PanelGeometryRegression(unittest.TestCase):
    """Synthetic snapshots from both buffer orientations."""

    @staticmethod
    def row(pre=False):
        buffer = [1080, 1920] if pre else [1920, 1080]
        return dict(
            crtc=7, panel_crtc=7, plane=68, type="primary", stable=True,
            fb=11, t_ns=16_666_000, buffer=buffer, source_xywh=[0., 0., *buffer],
            origin=[0, 0], destination=[1080, 1920], fourcc="XR24",
            rotation_mask=1 if pre else 8,
        )

    @staticmethod
    def sample(row, transform=0, *others):
        return scan["panel_sample"](
            [row, *others], row["buffer"], transform, [1, 20_000_000]
        )

    def test_panel_geometry_routes_and_other_crtc(self):
        for pre, transform, mask in ((False, 0, 8), (False, 0, 2),
                                     (True, 1, 1), (True, 3, 1)):
            row = dict(self.row(pre), rotation_mask=mask)
            external = dict(row, crtc=8, plane=69, fb=12)
            with self.subTest(transform=transform, mask=mask):
                kind, tag = self.sample(row, transform, external)
                self.assertEqual(kind, "pre-rotated-primary" if pre else "rotated-primary")
                self.assertEqual(tag, (7, 68, mask, "XR24", None, 11))
                self.assertIsNone(self.sample(external, transform)[1])
                self.assertIsNone(self.sample(row, 0 if pre else 1)[1])
                for change in (dict(origin=[1, 0]), dict(destination=[1920, 1080]),
                               dict(source_xywh=[0.125, 0, *row["buffer"]]),
                               dict(rotation_mask=8 if pre else 1)):
                    self.assertIsNone(self.sample(dict(row, **change), transform)[1])

    def test_panel_rejects_impossible_identity_or_geometry(self):
        row = self.row()
        for change in (dict(crtc=True, panel_crtc=1), dict(plane=0),
                       dict(fb=-1), dict(stable="false"), dict(origin=[False, 0]),
                       dict(source_xywh=[False, 0, 1920, 1080])):
            with self.subTest(change=change):
                self.assertIsNone(self.sample(dict(row, **change))[1])
        with self.subTest(transform=False):
            self.assertIsNone(self.sample(row, False)[1])
        with self.subTest(rotation_mask=True):
            self.assertIsNone(self.sample(dict(self.row(True), rotation_mask=True), 1)[1])
        with self.subTest(duplicate_plane_across_outputs=True):
            self.assertIsNone(self.sample(row, 0, dict(row, crtc=8))[1])

    def test_panel_missing_geometry_cannot_identify_primary(self):
        for key in ("plane", "type", "t_ns", "source_xywh", "destination", "rotation_mask"):
            with self.subTest(key=key):
                row = self.row()
                del row[key]
                self.assertIsNone(self.sample(row)[1])

    def aligned_trial(self, pre):
        row = self.row(pre)
        keys = [[n, n * 16_666_000] for n in range(1, 17)]
        flips = {(7, n, t): (68, 10 + n % 2, 0 if pre else 8) for n, t in keys}
        records = [dict(scene=None, planes=[dict(row, fb=10 + n % 2, t_ns=t)])
                   for n, t in keys[:3]]
        phase = dict(window_ns=[keys[0][1], keys[-1][1]], zero=16, presented=16,
                     longest_zero=16, hardware=16, timed_out=0, _feedback=keys)
        report = dict(hz=60, size=[1920, 1080], buffer=row["buffer"],
                      wl_transform=1 if pre else 0, streak_frames=15,
                      phases=dict.fromkeys(scan["PHASES"], phase))
        return dict(scope="panel", pre_rotate=pre, report=report,
                    observations=dict.fromkeys(scan["PHASES"], records)), flips

    def test_explicit_pre_rotation_must_match_measured_route(self):
        for pre in (False, True):
            trial, flips = self.aligned_trial(pre)
            for trace in (None, flips):
                with self.subTest(pre=pre, trace=trace is not None):
                    trial["pre_rotate"] = pre
                    evidence = scan["evidence"](trial, trace)["physical"]["full"]
                    self.assertEqual(evidence["verdict"], "primary-consistent")
                    trial["pre_rotate"] = not pre
                    evidence = scan["evidence"](trial, trace)["physical"]["full"]
                    self.assertNotEqual(evidence["verdict"], "primary-consistent")

    def test_chronological_panel_observations_required(self):
        for order in ((0, 1, 0), (1, 0, 2), (0, 0, 1)):
            trial, flips = self.aligned_trial(False)
            rows = trial["observations"]["full"]
            trial["observations"]["full"] = [rows[i] for i in order]
            for trace in (None, flips):
                with self.subTest(order=order, trace=trace is not None):
                    evidence = scan["evidence"](trial, trace)["physical"]["full"]
                    self.assertNotEqual(evidence["verdict"], "primary-consistent")

    def test_wrong_output_cannot_supply_panel_flip_or_geometry(self):
        for pre in (False, True):
            trial, flips = self.aligned_trial(pre)
            wrong = {(8, n, t): tag for (_, n, t), tag in flips.items()}
            with self.subTest(pre=pre, wrong="flip"):
                stage = scan["evidence"](trial, wrong)["physical"]["full"]
                self.assertNotEqual(stage["verdict"], "primary-consistent")
            for record in trial["observations"]["full"]:
                primary = record["planes"][0]
                record["planes"].append(dict(primary, crtc=8, plane=69))
                primary["destination"] = [1080, 1919]
            with self.subTest(pre=pre, wrong="geometry"):
                stage = scan["evidence"](trial, flips)["physical"]["full"]
                self.assertNotEqual(stage["verdict"], "primary-consistent")

    @mock.patch.object(time, "CLOCK_MONOTONIC", 1, create=True)
    def test_menu_cycle_needs_independent_feedback_in_each_phase(self):
        for pre in (False, True):
            with self.subTest(pre=pre):
                data = sample()
                data.update(buffer=self.row(pre)["buffer"], wl_transform=1 if pre else 0)
                data["columns"].append("sequence")
                for n, row in enumerate(data["frames"], 1):
                    row.append(n)
                    row[0] -= row[0] % 1000
                    row[1:6] = ["presented", row[0]+2_000_000, 2_000_000, 16_666_667, row[5] or 7]
                edges = [1_000_000_000, 1_050_000_000, 2_600_000_000, 3_000_000_000]
                report = scan["summarize"](data, edges, collect_keys=True)
                self.assertIs(report["zero_copy_interruption"], True)
                observations, flips = {}, {}
                for name, phase in report["phases"].items():
                    direct = name != "menu"
                    plane = self.row(pre or not direct)
                    keys = phase["_feedback"]
                    for n, stamp in keys:
                        flips[7, n, stamp] = (68, 10+n%2, 8 if direct and not pre else 0)
                    observations[name] = [
                        dict(scene=dict(direct=direct),
                             planes=[dict(plane, t_ns=stamp, fb=10+n%2)])
                        for n, stamp in keys[:3]
                    ]
                trial = dict(scope="panel", report=report, pre_rotate=pre,
                             observations=observations)

                def verdicts():
                    stages = scan["evidence"](trial, flips)["physical"]
                    return [stages[name]["verdict"] for name in scan["PHASES"]]

                self.assertEqual(verdicts(), ["primary-consistent", "no-zero-copy",
                                              "primary-consistent"])
                n, stamp = report["phases"]["resumed"]["_feedback"][-1]
                flips[8, n, stamp] = flips.pop((7, n, stamp))
                self.assertEqual(verdicts()[-1], "trace-incomplete")
                flips[7, n, stamp] = flips.pop((8, n, stamp))
                for row in data["frames"]:
                    row[5] = 7
                trial["report"] = scan["summarize"](data, edges, collect_keys=True)
                self.assertEqual(verdicts(), ["no-zero-copy"] * 3)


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
                if isinstance(mode, tuple):
                    mode, content = mode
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

    def test_voice_notice_checks_ci_and_private_copy_exactly(self):
        name = bundle["VOICE_NOTICE"]
        original = (tools.parent / "crates/voice/LICENSE").read_bytes().replace(b"\r\n", b"\n")
        base = {"aurora": 0o755, **self.host}
        with tempfile.TemporaryDirectory() as folder:
            legacy = self.component(folder, self.root, base)
            bundle["check_aurora"](legacy[0])
            valid = self.component(folder, self.root, {**base, name: (0o644, original)})
            bundle["check_aurora"](valid[0])
            stream = io.BytesIO()
            with tarfile.open(fileobj=stream, mode="w") as out:
                bundle["add"](out, {}, valid, self.root, "")
            stream.seek(0)
            with tarfile.open(fileobj=stream, mode="r:") as out:
                member = out.getmember("Aurora/" + name)
                self.assertEqual(member.mode, 0o644)
                self.assertEqual(out.extractfile(member).read(), original)
            for extra in ({name: (0o755, original)},
                          {name: (0o644, original[:-1] + b"x")},
                          {name: (0o644, b"")},
                          {name + ".extra": (0o644, original)}):
                bad = self.component(folder, self.root, {**base, **extra})
                with self.assertRaises(ValueError):
                    bundle["check_aurora"](bad[0])
                with tarfile.open(fileobj=io.BytesIO(), mode="w") as out:
                    with self.assertRaises(ValueError):
                        bundle["add"](out, {}, bad, self.root, "")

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


class XcbAutoTiming(unittest.TestCase):
    """Pure input-shaped data: a test of joins and provenance, not a device run."""
    def fixture(self):
        target = {"xid": 42, "container": 98, "pid": 730, "output": "DSI-1", "refresh_mhz": 120000}
        stamps = [96_667_000, 105_000_000, 113_333_000, 121_666_000]
        samples = []
        for i in range(8):
            begin = 100_000_000 + i * 4_000_000
            k = i // 2
            samples.append(dict(begin_ns=begin, end_ns=begin+200000, crtc=118, plane_count=1,
                primary_plane_id=47, primary_fb_id=40+k, seq=(0xfffffffd+k)&0xffffffff,
                vblank_ns=stamps[k], clock="CLOCK_MONOTONIC", output="DSI-1",
                source="odin3-planes", vblank_source="drm_wait_vblank"))
        frames = [dict(source="xcb_present", kind="pixmap", xid=42, mode="flip", serial=i,
                       msc=0xfffffffd+i, seq=0xfffffffd+i, ust=at//1000, present_ns=at,
                       received_ns=at+600000, clock="X11_UST", output="DSI-1")
                  for i, at in enumerate(stamps) if i]
        return dict(target_before=target, target_after=target.copy(), schema=2,
                    target_kind="probe", feedback_source="xcb_present", kms_source="odin3-planes",
                    capture_error=None, discarded=0, snapshots=samples, feedback=frames,
                    vblanks=scan["xwl_auto_kms"](samples,target))

    def test_unique_three_way_timing_is_not_legacy_zero_copy(self):
        e = self.fixture()
        self.assertEqual(scan["xwl_alignment"](e), dict(state="xcb-kms-timing-aligned",
                         matched=3, expected=3, alignment_rate=1.0))
        self.assertTrue(all("flags" not in r for r in e["feedback"]))

    def boundary_fixture(self):
        e = self.fixture()
        # Two 4 ms polls per 120 Hz vblank. On entry to a new sequence the
        # first poll still sees the preceding fb; only the second sees the flip.
        for row, fb in zip(e["snapshots"], [268, 268, 268, 264, 264, 268, 268, 264]):
            row["primary_fb_id"] = fb
        return e

    def test_120hz_same_seq_boundary_flip_matches_one_feedback_per_completion(self):
        e = self.boundary_fixture()
        e["vblanks"] = scan["xwl_auto_kms"](e["snapshots"], e["target_before"])
        self.assertEqual([v["fb_id"] for v in e["vblanks"]], [264, 268, 264])
        self.assertEqual(scan["xwl_alignment"](e), dict(state="xcb-kms-timing-aligned",
                         matched=3, expected=3, alignment_rate=1.0))

    def test_same_seq_boundary_flip_rejects_conflicting_states(self):
        for field, delta in (("crtc", 1), ("primary_plane_id", 1), ("vblank_ns", 1000)):
            with self.subTest(field=field):
                e = self.boundary_fixture()
                e["snapshots"][3][field] += delta
                with self.assertRaisesRegex(RuntimeError, "same vblank has conflicting KMS states"):
                    scan["xwl_auto_kms"](e["snapshots"], e["target_before"])
                self.assertNotEqual(scan["xwl_alignment"](e)["state"], "xcb-kms-timing-aligned")

        for second_fb in (268, 999):  # A->B->A and A->B->C
            with self.subTest(second_fb=second_fb):
                e = self.boundary_fixture()
                rows = e["snapshots"]
                rows.insert(4, dict(rows[3], begin_ns=112_500_000, end_ns=112_700_000,
                                    primary_fb_id=second_fb))
                with self.assertRaisesRegex(RuntimeError, "same vblank has conflicting KMS states"):
                    scan["xwl_auto_kms"](rows, e["target_before"])
                self.assertNotEqual(scan["xwl_alignment"](e)["state"], "xcb-kms-timing-aligned")

        for i in (0, 2):  # No preceding seq, or first fb did not carry over.
            with self.subTest(sample=i):
                e = self.boundary_fixture()
                e["snapshots"][i]["primary_fb_id"] = 999
                with self.assertRaisesRegex(RuntimeError, "same vblank has conflicting KMS states"):
                    scan["xwl_auto_kms"](e["snapshots"], e["target_before"])

    def front_porch_fixture(self, seq=22_162_500):
        # Synthetic copy of the 120-Hz polling pattern, not a hardware run.
        e = self.fixture()
        sample = e["snapshots"][0]
        frame = e["feedback"][0]
        def stamp(k):
            return 1_000_000_000 + 8_333_000 * k

        polls = [(-1, 4_160_000, 268), (0, 160_000, 264), (0, 4_160_000, 264),
                 (0, 8_160_000, 268), (1, 160_000, 268), (1, 4_160_000, 268),
                 (2, 160_000, 264), (2, 4_160_000, 264)]
        e["snapshots"] = [
            dict(sample, seq=(seq + k) & 0xffffffff, vblank_ns=stamp(k),
                 begin_ns=stamp(k) + delay, end_ns=stamp(k) + delay + 100_000, primary_fb_id=fb)
            for k, delay, fb in polls
        ]
        e["feedback"] = [
            dict(frame, seq=seq+k, msc=seq+k, serial=k, ust=stamp(k)//1000,
                 present_ns=stamp(k), received_ns=stamp(k) + 600_000) for k in range(3)
        ]
        # Expected KMS completions are independent of the normalizer under test.
        e["vblanks"] = [
            dict(seq=(seq+k) & 0xffffffff, vblank_ns=stamp(k), crtc=sample["crtc"],
                 plane_id=sample["primary_plane_id"], fb_id=fb, source="drm_wait_vblank")
            for k, fb in enumerate((264, 268, 264))
        ]
        return e

    def test_front_porch_flip_belongs_to_next_vblank(self):
        for seq in (22_162_500, 0xffffffff):
            with self.subTest(seq=seq):
                e = self.front_porch_fixture(seq)
                self.assertEqual(scan["xwl_auto_kms"](e["snapshots"], e["target_before"]), e["vblanks"])
                self.assertEqual(scan["xwl_alignment"](e), dict(state="xcb-kms-timing-aligned",
                                 matched=3, expected=3, alignment_rate=1.0))

    def test_front_porch_two_poll_120hz_chain_passes(self):
        # Exact 120 Hz / 4 ms polling chain (e.g. vkcube idx=17..22):
        # seq N has 3 polls ending in front-porch flip 264->268;
        # seq N+1 has only 2 polls (dt=3.984 ms fb=268, dt=7.986 ms fb=264 at 95.8%);
        # seq N+2 immediately confirms fb=264.
        e = self.front_porch_fixture(22_271_381)
        sample = e["snapshots"][0]
        def stamp(k):
            return 1_000_000_000 + 8_333_000 * k
        polls = [
            (-1, 3_984_000, 268),
            (0, 160_000, 264), (0, 3_984_000, 264), (0, 7_986_000, 268),
            (1, 3_984_000, 268), (1, 7_986_000, 264),
            (2, 3_984_000, 264),
        ]
        e["snapshots"] = [
            dict(sample, seq=(22_271_381 + k) & 0xffffffff, vblank_ns=stamp(k),
                 begin_ns=stamp(k) + delay, end_ns=stamp(k) + delay + 100_000, primary_fb_id=fb)
            for k, delay, fb in polls
        ]
        self.assertEqual(scan["xwl_auto_kms"](e["snapshots"], e["target_before"]), e["vblanks"])
        self.assertEqual(scan["xwl_alignment"](e), dict(state="xcb-kms-timing-aligned",
                         matched=3, expected=3, alignment_rate=1.0))

    def test_front_porch_needs_stability_timing_and_immediate_confirmation(self):
        for cause in ("bogus", "mismatch", "no-next", "early", "bounce", "third-fb",
                      "extra-poll", "crtc", "primary_plane_id", "vblank_ns"):
            with self.subTest(cause=cause):
                e = self.front_porch_fixture()
                rows = e["snapshots"]
                porch = rows[3]
                if cause == "bogus":
                    porch["primary_fb_id"] = 999
                elif cause == "mismatch":
                    rows[4]["primary_fb_id"] = 999
                elif cause == "no-next":
                    del rows[4:]
                elif cause == "early":
                    # Even with two identical leading samples, +4.16 ms is mid-cycle.
                    for i in (2, 3):
                        rows[i]["begin_ns"] -= (i-1) * 2_000_000
                        rows[i]["end_ns"] -= (i-1) * 2_000_000
                elif cause in ("bounce", "third-fb", "extra-poll"):
                    fb = {"bounce": 264, "third-fb": 999, "extra-poll": 268}[cause]
                    rows.insert(4, dict(porch, primary_fb_id=fb, begin_ns=porch["begin_ns"] + 120_000,
                                        end_ns=porch["end_ns"] + 120_000))
                else:
                    porch[cause] += 1000 if cause == "vblank_ns" else 1
                with self.assertRaisesRegex(RuntimeError, "same vblank has conflicting KMS states"):
                    scan["xwl_auto_kms"](rows, e["target_before"])
                self.assertNotEqual(scan["xwl_alignment"](e)["state"], "xcb-kms-timing-aligned")

    def test_front_porch_alignment_requires_nearby_observed_next_vblank(self):
        e = self.front_porch_fixture()
        # The fb is confirmed and all timestamps agree across the two
        # sources, but the *actual* next vblank is over 15% of a cycle away.
        shift = 1_200_000
        for row in e["snapshots"][4:]:
            for key in ("vblank_ns", "begin_ns", "end_ns"):
                row[key] += shift
        for v, f in zip(e["vblanks"][1:], e["feedback"][1:]):
            v["vblank_ns"] += shift
            f["ust"] += shift // 1000
            f["present_ns"] += shift
            f["received_ns"] += shift
        self.assertEqual(scan["xwl_auto_kms"](e["snapshots"], e["target_before"]), e["vblanks"])
        self.assertEqual(scan["xwl_alignment"](e)["state"], "unconfirmed")

    def test_false_flip_or_stale_clocks_never_certify(self):
        for table, field, value in [
                ("feedback","mode","copy"),("feedback","xid",43),("feedback","ust",1),
                ("feedback","received_ns",900_000_000),("feedback","msc",0),
                ("feedback","clock","CLOCK_REALTIME"),("feedback","source","wp_presentation"),
                ("vblanks","fb_id",999),("vblanks","source","sway"),
                ("snapshots","vblank_ns",1),("snapshots","plane_count",2),
                ("snapshots","seq",18),("snapshots","begin_ns",83_000_000),
                ("snapshots","source","debugfs"),("snapshots","primary_fb_id",999)]:
            with self.subTest(table=table,field=field):
                e = self.fixture()
                e[table][1][field] = value
                self.assertNotEqual(scan["xwl_alignment"](e)["state"],"xcb-kms-timing-aligned")

    def test_unavailable_is_never_a_pass(self):
        e = self.fixture()
        for key, value in (("target_after", None), ("capture_error", "no non-master KMS fd"),
                           ("discarded", 1), ("feedback", []), ("vblanks", [])):
            with self.subTest(key=key):
                self.assertNotEqual(scan["xwl_alignment"](dict(e, **{key:value}))["state"],
                                    "xcb-kms-timing-aligned")
        e["feedback"][0]["flags"] = 15
        e["feedback"][0]["mode"] = "copy"
        self.assertNotEqual(scan["xwl_alignment"](e)["state"],"xcb-kms-timing-aligned")


if __name__ == "__main__":
    unittest.main()
