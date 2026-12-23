#!/usr/bin/env python3
"""Unit tests for tools/odin3_compositor_bench.py (stdlib unittest only)."""

from __future__ import annotations

import io
import json
import sys
import tempfile
import unittest
from bisect import bisect_right
from contextlib import redirect_stdout
from pathlib import Path
from unittest import mock

# Allow running from repository root or tools/ directory.
TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import odin3_compositor_bench as bench  # noqa: E402


class PlaneClassificationTests(unittest.TestCase):
    def test_sway_vulkan_real_sample_is_hardware_direct_scanout(self) -> None:
        sample = {
            "t_ns": 123456789000,
            "plane": 42,
            "type": "primary",
            "crtc": 118,
            "fb": 201,
            "stable": True,
            "rotation_mask": 8,
            "source_xywh": [0.0, 0.0, 1920.0, 1080.0],
            "destination": [1080, 1920],
            "origin": [0, 0],
            "panel_crtc": 118,
            "zpos": 0,
            "alpha": 65535,
            "pixel_blend_mode": 0,
            "buffer": [1920, 1080],
            "fourcc": "XR24",
            "modifier": "0x0800000000000001",
            "qcom_compressed": True,
        }
        self.assertEqual(bench.classify_plane_sample(sample), "hardware_direct_scanout")

    def test_kwin_wayland_real_sample_is_gpu_rotated_composite(self) -> None:
        sample = {
            "t_ns": 123456800000,
            "plane": 42,
            "type": "primary",
            "crtc": 118,
            "fb": 305,
            "stable": True,
            "rotation_mask": 1,
            "destination": [1080, 1920],
            "panel_crtc": 118,
            "buffer": [1080, 1920],
            "fourcc": "AR30",
            "modifier": "0x0",
            "qcom_compressed": False,
        }
        self.assertEqual(bench.classify_plane_sample(sample), "gpu_rotated_composite")

    def test_other_scanout_edge_cases(self) -> None:
        # Unstable plane
        self.assertEqual(
            bench.classify_plane_sample(
                {
                    "type": "primary",
                    "stable": False,
                    "rotation_mask": 8,
                    "buffer": [1920, 1080],
                    "destination": [1080, 1920],
                }
            ),
            "other_scanout",
        )
        # Overlay plane must not be classified as primary direct scanout
        self.assertEqual(
            bench.classify_plane_sample(
                {
                    "type": "overlay",
                    "stable": True,
                    "rotation_mask": 8,
                    "buffer": [1920, 1080],
                    "destination": [1080, 1920],
                }
            ),
            "other_scanout",
        )
        # External 4K display or unexpected rotation/buffer
        self.assertEqual(
            bench.classify_plane_sample(
                {
                    "type": "primary",
                    "stable": True,
                    "rotation_mask": 1,
                    "buffer": [3840, 2160],
                    "destination": [3840, 2160],
                }
            ),
            "other_scanout",
        )
        # Wrong destination for rotation_mask == 8
        self.assertEqual(
            bench.classify_plane_sample(
                {
                    "type": "primary",
                    "stable": True,
                    "rotation_mask": 8,
                    "buffer": [1920, 1080],
                    "destination": [1920, 1080],
                }
            ),
            "other_scanout",
        )
        # Empty dict
        self.assertEqual(bench.classify_plane_sample({}), "other_scanout")

    def test_parse_planes_output_ndjson_and_array(self) -> None:
        ndjson = (
            '{"plane":42,"type":"primary","crtc":118,"fb":201,"panel_crtc":118,"rotation_mask":8,"buffer":[1920,1080],"destination":[1080,1920]}\n'
            '{"plane":48,"type":"overlay","crtc":118,"fb":210,"panel_crtc":118,"rotation_mask":1,"buffer":[360,1920],"destination":[360,1920]}\n'
        )
        records = bench.parse_planes_output(ndjson)
        self.assertEqual(len(records), 2)
        primary, has_overlay = bench.select_primary_panel_plane(records)
        self.assertIsNotNone(primary)
        assert primary is not None
        self.assertEqual(primary["plane"], 42)
        self.assertTrue(has_overlay)

        arr = json.dumps([records[0]])
        parsed_arr = bench.parse_planes_output(arr)
        self.assertEqual(len(parsed_arr), 1)
        primary2, has_overlay2 = bench.select_primary_panel_plane(parsed_arr)
        self.assertIsNotNone(primary2)
        self.assertFalse(has_overlay2)


class FrametimeStatsTests(unittest.TestCase):
    def test_edge_cases_empty_single_and_two_samples(self) -> None:
        empty = bench.compute_frametime_stats([], 60.0)
        self.assertEqual(empty["count"], 0)
        self.assertIsNone(empty["p50_ms"])
        self.assertIsNone(empty["p95_ms"])
        self.assertIsNone(empty["p99_ms"])
        self.assertIsNone(empty["max_ms"])
        self.assertEqual(empty["effective_fps"], 0.0)
        self.assertEqual(empty["dropped_frames"], 0)
        self.assertEqual(empty["drop_pct"], 0.0)

        single = bench.compute_frametime_stats([1_000_000_000], 60.0)
        self.assertEqual(single["count"], 0)
        self.assertIsNone(single["p50_ms"])
        self.assertEqual(single["dropped_frames"], 0)

        two = bench.compute_frametime_stats([1_000_000_000, 1_016_666_667], 60.0)
        self.assertEqual(two["count"], 1)
        self.assertAlmostEqual(two["p50_ms"], 16.666667, places=4)
        self.assertAlmostEqual(two["p95_ms"], 16.666667, places=4)
        self.assertAlmostEqual(two["p99_ms"], 16.666667, places=4)
        self.assertAlmostEqual(two["max_ms"], 16.666667, places=4)
        self.assertAlmostEqual(two["effective_fps"], 60.0, places=2)
        self.assertEqual(two["dropped_frames"], 0)
        self.assertEqual(two["drop_pct"], 0.0)

    def test_60hz_percentiles_and_dropped_frames(self) -> None:
        # 100 intervals: 92 frames at 16.67 ms, 6 frames at 20.0 ms (not dropped),
        # 2 frames at 33.33 ms (> 25.0 ms drop threshold for 60 Hz).
        intervals_ns = (
            [16_670_000] * 92
            + [20_000_000] * 6
            + [33_330_000] * 2
        )
        timestamps = [0]
        for dt_ns in intervals_ns:
            timestamps.append(timestamps[-1] + dt_ns)

        stats = bench.compute_frametime_stats(timestamps, 60.0)
        self.assertEqual(stats["count"], 100)
        self.assertAlmostEqual(stats["p50_ms"], 16.67, places=2)
        self.assertAlmostEqual(stats["p95_ms"], 20.0, places=1)
        self.assertAlmostEqual(stats["p99_ms"], 33.33, places=2)
        self.assertAlmostEqual(stats["max_ms"], 33.33, places=2)
        self.assertEqual(stats["dropped_frames"], 2)
        self.assertAlmostEqual(stats["drop_pct"], 2.0, places=3)
        self.assertGreater(stats["effective_fps"], 55.0)
        self.assertLess(stats["effective_fps"], 60.0)

    def test_120hz_percentiles_and_dropped_frames(self) -> None:
        # 120 Hz frame budget = 8.333 ms, drop threshold = 12.5 ms.
        # 90 frames at 8.333 ms, 6 frames at 10.0 ms (not dropped), 4 frames at 16.667 ms (dropped).
        intervals_ns = (
            [8_333_333] * 90
            + [10_000_000] * 6
            + [16_666_667] * 4
        )
        timestamps = [100_000_000]
        for dt_ns in intervals_ns:
            timestamps.append(timestamps[-1] + dt_ns)

        stats = bench.compute_frametime_stats(timestamps, 120.0)
        self.assertEqual(stats["count"], 100)
        self.assertAlmostEqual(stats["p50_ms"], 8.333333, places=3)
        self.assertAlmostEqual(stats["p95_ms"], 10.0, places=2)
        self.assertAlmostEqual(stats["p99_ms"], 16.666667, places=3)
        self.assertAlmostEqual(stats["max_ms"], 16.666667, places=3)
        self.assertEqual(stats["dropped_frames"], 4)
        self.assertAlmostEqual(stats["drop_pct"], 4.0, places=3)
        self.assertGreater(stats["effective_fps"], 110.0)
        self.assertLess(stats["effective_fps"], 120.0)

    def test_ignores_duplicate_and_non_increasing_timestamps(self) -> None:
        timestamps = [1_000_000_000, 1_000_000_000, 999_000_000, 1_008_333_333, 1_016_666_666]
        stats = bench.compute_frametime_stats(timestamps, 120.0)
        self.assertEqual(stats["count"], 2)
        self.assertAlmostEqual(stats["p50_ms"], 8.333333, places=3)
        self.assertEqual(stats["dropped_frames"], 0)


class QcomBattmgrPowerTests(unittest.TestCase):
    def test_odin3_full_idle_filters_bogus_72w_power_now(self) -> None:
        # Real AYN Odin 3 qcom,sm8750-pmic-glink uevent fixture at Full/idle.
        uevent = "\n".join(
            [
                "POWER_SUPPLY_NAME=battery",
                "POWER_SUPPLY_TYPE=Battery",
                "POWER_SUPPLY_STATUS=Full",
                "POWER_SUPPLY_CAPACITY=100",
                "POWER_SUPPLY_TEMP=295",
                "POWER_SUPPLY_VOLTAGE_NOW=4376839",
                "POWER_SUPPLY_CURRENT_NOW=-610",
                "POWER_SUPPLY_POWER_NOW=72433729",
            ]
        )
        parsed = bench.parse_battery_uevent(uevent)
        self.assertEqual(parsed["capacity_pct"], 100)
        self.assertEqual(parsed["status"], "Full")
        self.assertAlmostEqual(parsed["temp_c"], 29.5, places=2)
        self.assertAlmostEqual(parsed["vi_w"], 0.00267, places=4)
        self.assertAlmostEqual(parsed["raw_power_w"], 72.433729, places=4)
        self.assertIsNone(parsed["power_w"])
        self.assertTrue(parsed["idle_full"])
        self.assertTrue(parsed["bogus_power_filtered"])
        self.assertEqual(parsed["power_source"], "filtered_bogus_idle")

    def test_odin3_discharging_bogus_70w_falls_back_to_vi(self) -> None:
        uevent = "\n".join(
            [
                "POWER_SUPPLY_NAME=battery",
                "POWER_SUPPLY_STATUS=Discharging",
                "POWER_SUPPLY_CAPACITY=84",
                "POWER_SUPPLY_TEMP=342",
                "POWER_SUPPLY_VOLTAGE_NOW=3900000",
                "POWER_SUPPLY_CURRENT_NOW=1500000",
                "POWER_SUPPLY_POWER_NOW=70000000",
            ]
        )
        parsed = bench.parse_battery_uevent(uevent)
        self.assertEqual(parsed["capacity_pct"], 84)
        self.assertEqual(parsed["status"], "Discharging")
        self.assertAlmostEqual(parsed["temp_c"], 34.2, places=2)
        self.assertAlmostEqual(parsed["vi_w"], 5.85, places=3)
        self.assertAlmostEqual(parsed["power_w"], 5.85, places=3)
        self.assertFalse(parsed["idle_full"])
        self.assertTrue(parsed["bogus_power_filtered"])
        self.assertEqual(parsed["power_source"], "vi_fallback")

    def test_plausible_power_now_is_preserved(self) -> None:
        uevent = "\n".join(
            [
                "POWER_SUPPLY_STATUS=Discharging",
                "POWER_SUPPLY_CAPACITY=65",
                "POWER_SUPPLY_TEMP=360",
                "POWER_SUPPLY_VOLTAGE_NOW=3850000",
                "POWER_SUPPLY_CURRENT_NOW=-2100000",
                "POWER_SUPPLY_POWER_NOW=8100000",
            ]
        )
        parsed = bench.parse_battery_uevent(uevent)
        self.assertAlmostEqual(parsed["power_w"], 8.1, places=3)
        self.assertFalse(parsed["bogus_power_filtered"])
        self.assertFalse(parsed["idle_full"])
        self.assertEqual(parsed["power_source"], "power_now")


class CompareAndRubricTests(unittest.TestCase):
    def _make_report(
        self,
        compositor: str,
        *,
        scenario: str = "idle",
        hz: float = 120.0,
        duration_s: float = 30.0,
        source: str = "drm_vblank_ioctl",
        count: int = 3600,
        game: str | None = None,
        game_samples: int = 300,
        direct_pct: float = 100.0,
        fourcc: str = "XR24",
        modifier: str = "0x0",
        qcom_compressed: bool = True,
        p50: float = 8.33,
        p95: float = 8.50,
        p99: float = 8.70,
        drop_pct: float = 0.0,
        cpu_pct: float = 3.2,
        rss_mb: float = 64.0,
        power_w: float = 6.2,
        cpu_c: float = 51.0,
        gpu_c: float = 47.0,
        functional_checks: dict[str, bool] | None = None,
    ) -> dict[str, object]:
        rep: dict[str, object] = {
            "schema_version": 1,
            "compositor": compositor,
            "scenario": scenario,
            "target_hz": hz,
            "duration_s": duration_s,
            "scanout": {
                "total_samples": 300,
                "hardware_direct_scanout": int(3 * direct_pct),
                "gpu_rotated_composite": int(3 * (100.0 - direct_pct)),
                "other_scanout": 0,
                "direct_scanout_pct": direct_pct,
                "fourcc": fourcc,
                "modifier": modifier,
                "qcom_compressed": qcom_compressed,
            },
            "frametime": {
                "source": source,
                "semantics": "fb_change" if source == "planes_fb_changes" else "vblank",
                "span_s": duration_s,
                "count": count,
                "p50_ms": p50,
                "p95_ms": p95,
                "p99_ms": p99,
                "max_ms": p99 + 1.0,
                "effective_fps": 1000.0 / p50,
                "dropped_frames": int(36 * drop_pct),
                "drop_pct": drop_pct,
            },
            "process": {
                "compositor": {
                    "name": compositor,
                    "samples": 300,
                    "avg_cpu_pct": cpu_pct,
                    "max_cpu_pct": cpu_pct + 2.0,
                    "avg_rss_mb": rss_mb,
                    "max_rss_mb": rss_mb + 4.0,
                },
                "game": (
                    {"name": game, "samples": game_samples} if game is not None else None
                ),
            },
            "power": {
                "samples": 300,
                "valid_power_samples": 300,
                "bogus_filtered_samples": 0,
                "idle_full_samples": 0,
                "avg_power_w": power_w,
            },
            "thermals": {
                "samples": 300,
                "avg_cpu_c": cpu_c,
                "max_cpu_c": cpu_c + 2.0,
                "avg_gpu_c": gpu_c,
                "max_gpu_c": gpu_c + 2.0,
                "max_soc_c": max(cpu_c, gpu_c) + 2.0,
            },
        }
        if functional_checks is not None:
            rep["functional_checks"] = functional_checks
        return rep

    def test_rubric_tier1_functionality_beats_frametime_and_power(self) -> None:
        complete = self._make_report(
            "sway-vulkan",
            p99=9.2,
            power_w=7.5,
            functional_checks={"direct_scanout": True, "hdr": True, "input": True},
        )
        incomplete = self._make_report(
            "gamescope",
            p95=8.35,
            p99=8.4,
            power_w=5.1,
            functional_checks={"direct_scanout": True, "hdr": False, "input": True},
        )
        ranking = bench.rank_reports([incomplete, complete])
        self.assertEqual(ranking["winner"]["compositor"], "sway-vulkan")
        self.assertIn("Functionality completeness", ranking["deciding_tier"])

    def test_rubric_tier2_frametime_beats_power_when_functionality_tied(self) -> None:
        sway = self._make_report(
            "sway-vulkan",
            direct_pct=100.0,
            p50=8.33,
            p95=8.55,
            p99=8.80,
            drop_pct=0.1,
            power_w=6.8,
            functional_checks={"input": True, "audio": True},
        )
        kwin = self._make_report(
            "kwin_wayland",
            direct_pct=0.0,
            fourcc="AR30",
            qcom_compressed=False,
            p50=8.45,
            p95=10.80,
            p99=14.90,
            drop_pct=3.5,
            power_w=5.9,
            functional_checks={"input": True, "audio": True},
        )
        ranking = bench.rank_reports([kwin, sway])
        self.assertEqual(ranking["winner"]["compositor"], "sway-vulkan")
        self.assertIn("Frametime & latency", ranking["deciding_tier"])

    def test_rubric_tier3_lower_power_breaks_frametime_tie(self) -> None:
        low_power = self._make_report(
            "sway-vulkan",
            direct_pct=100.0,
            p50=8.33,
            p95=8.50,
            p99=8.70,
            drop_pct=0.0,
            power_w=5.4,
        )
        high_power = self._make_report(
            "gamescope",
            direct_pct=98.0,
            p50=8.34,
            p95=8.52,
            p99=8.85,
            drop_pct=0.1,
            power_w=6.9,
        )
        ranking = bench.rank_reports([high_power, low_power])
        self.assertEqual(ranking["winner"]["compositor"], "sway-vulkan")
        self.assertIn("Lower power consumption", ranking["deciding_tier"])

    def _assert_incomparable(self, reports: list[dict[str, object]], reason: str) -> None:
        ranking = bench.rank_reports(reports)
        self.assertIsNone(ranking["winner"])
        self.assertEqual(ranking["deciding_tier"], "Incomparable")
        self.assertEqual(ranking["ordered"], reports)
        self.assertEqual(ranking["comparisons"], [])
        self.assertTrue(any(reason in issue for issue in ranking["incomparable_reasons"]))
        markdown = bench.compare_reports_markdown(reports)
        self.assertIn("Incomparable (no winner)", markdown)
        self.assertIn(reason, markdown)
        self.assertNotIn("**Winner:**", markdown)
        self.assertNotIn("**Ranking:**", markdown)
        for report in reports:
            self.assertIn(f"| {report['compositor']} |", markdown)

    def test_equal_workload_hz_and_source_with_minor_duration_jitter_can_rank(self) -> None:
        a = self._make_report("sway-vulkan", scenario="tunic", game="TUNIC")
        b = self._make_report(
            "kwin", scenario="tunic", game="TUNIC", duration_s=30.25,
            count=bench.MIN_COMPARE_FRAME_INTERVALS, power_w=8.2,
        )
        self.assertIs(bench.rank_reports([b, a])["winner"], a)

    def _collect_csv_report(
        self, root: Path, compositor: str, column: str, span_s: int,
        *, process_seen: bool = True, isolated_tail: bool = False,
        observed_span_s: int | None = None, transport: str = "csv",
        scenario: str = "tunic",
    ) -> Path:
        path = root / f"{compositor}.{transport}"
        second = 1_000_000_000
        start, end = 100 * second, 130 * second
        frames = [start + i * second // 120 for i in range(120 * span_s + 1)]
        if isolated_tail:
            frames.append(end)
        text = (
            column + "\n" + "\n".join(map(str, frames)) if transport == "csv"
            else "\n".join(f"{column}={ns}" for ns in frames)
        )
        path.write_text(text, encoding="utf-8")
        coverage_args = []
        if observed_span_s is not None:
            # An independent observer can see every frame even when the export
            # omits rows, or see zero new frames while its heartbeats continue.
            seen = [start + i * second // 120 for i in range(120 * observed_span_s + 1)]
            if isolated_tail and observed_span_s < 30:
                seen.append(end)
            beats = [start - second // 2, *range(start, end + 1, second), end + second // 2]
            coverage_path = root / f"{compositor}.coverage.json"
            coverage_path.write_text(json.dumps({
                "clock": "CLOCK_MONOTONIC", "boot_id": "test-boot", "source": transport,
                "semantics": "vblank" if column == "vblank_ns" else "present",
                "heartbeats": [[ns, bisect_right(seen, ns), 0] for ns in beats],
            }), encoding="utf-8")
            coverage_args = ["--frametime-coverage", str(coverage_path)]
        out_path = root / f"{compositor}.json"
        # Stub the whole observation window; don't poll the host or wait 30 seconds.
        with mock.patch.object(
            bench.time, "monotonic", side_effect=[100.0, 130.0]
        ), mock.patch.object(bench.time, "monotonic_ns", side_effect=[start, end]), mock.patch.object(
            bench.time, "sleep"
        ), mock.patch.object(bench, "_running_boot_id", return_value="test-boot"), mock.patch.object(
            bench, "_poll_planes_bin", return_value=[]
        ), mock.patch.object(
            bench, "_poll_ps", return_value="TUNIC 12.0 1024" if process_seen else ""
        ):
            self.assertEqual(
                bench.main([
                    "--collect", "--compositor", compositor, "--scenario", scenario,
                    *([] if scenario == "idle" else ["--game-proc", "TUNIC"]),
                    "--seconds", "30",
                    "--frametime-csv" if transport == "csv" else "--frametime-log", str(path),
                    *coverage_args,
                    "--battery-uevent", str(root / "missing-uevent"),
                    "--thermal-root", str(root / "missing-thermal"), "--out", str(out_path),
                ]),
                0,
            )
        return out_path

    def test_csv_transport_keeps_vblank_and_present_semantics_distinct(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            pair = [
                self._collect_csv_report(root, "sway", "vblank_ns", 30),
                self._collect_csv_report(root, "kwin", "presented_ns", 30),
            ]
            reports = [json.loads(path.read_text(encoding="utf-8")) for path in pair]
            self.assertEqual([r["frametime"]["source"] for r in reports], ["csv", "csv"])
            self.assertEqual(
                [r["frametime"]["semantics"] for r in reports], ["vblank", "present"]
            )
            self.assertEqual([r["frametime"]["span_s"] for r in reports], [30.0, 30.0])
            self.assertEqual([r["process"]["game"]["samples"] for r in reports], [1, 1])
            stream = io.StringIO()
            with redirect_stdout(stream):
                self.assertEqual(bench.main(["--compare", *(str(path) for path in pair)]), 0)
            self.assertIn("different frametime.semantics", stream.getvalue())
            self._assert_incomparable(reports, "different frametime.semantics")

    def test_same_game_name_with_zero_missing_or_boolean_samples_cannot_rank(self) -> None:
        a = self._make_report("sway", scenario="tunic", game="TUNIC")
        with tempfile.TemporaryDirectory() as tmp:
            path = self._collect_csv_report(Path(tmp), "kwin", "presented_ns", 30, process_seen=False)
            b = json.loads(path.read_text(encoding="utf-8"))
            self.assertEqual(b["process"]["game"]["name"], "TUNIC")
            self.assertEqual(b["process"]["game"]["samples"], 0)
            self._assert_incomparable([a, b], "positive process.game.samples")
        for sample in (0, None, True):
            with self.subTest(sample=sample):
                b = self._make_report("kwin", scenario="tunic", game="TUNIC")
                if sample is None:
                    del b["process"]["game"]["samples"]  # type: ignore[index]
                else:
                    b["process"]["game"]["samples"] = sample  # type: ignore[index]
                self._assert_incomparable([a, b], "positive process.game.samples")
        b = self._make_report("kwin", scenario="tunic", game=None)
        self._assert_incomparable([a, b], "process.game.name")

    def test_matching_collection_durations_do_not_hide_short_csv_clip(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            full_path = self._collect_csv_report(root, "sway", "presented_ns", 30)
            short_path = self._collect_csv_report(root, "kwin", "presented_ns", 2)
            a, b = [json.loads(path.read_text(encoding="utf-8")) for path in (full_path, short_path)]
            self.assertEqual(a["duration_s"], b["duration_s"])
            self.assertGreaterEqual(b["frametime"]["count"], bench.MIN_COMPARE_FRAME_INTERVALS)
            self.assertEqual(b["frametime"]["span_s"], 2.0)
            self._assert_incomparable([a, b], "frametime.span_s 2 s outside duration_s 30 s")
            # Even if both clips are equally short, report metadata cannot make them whole runs.
            a["frametime"] = b["frametime"].copy()
            self._assert_incomparable([a, b], "frametime.span_s 2 s outside duration_s 30 s")

    def test_short_csv_with_isolated_tail_displays_but_cannot_rank_without_coverage(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            paths = [
                self._collect_csv_report(root, "full", "presented_ns", 30),
                self._collect_csv_report(root, "tailed-clip", "presented_ns", 2, isolated_tail=True),
            ]
            a, b = [json.loads(path.read_text(encoding="utf-8")) for path in paths]
            self.assertEqual(a["duration_s"], b["duration_s"])
            self.assertEqual(b["frametime"]["span_s"], 30.0)
            self.assertEqual(b["frametime"]["count"], 241)
            self.assertEqual(b["frametime"]["max_ms"], 28000.0)
            self.assertAlmostEqual(b["frametime"]["drop_pct"], 100 / 241)
            self._assert_incomparable([a, b], "verified continuous same-window frametime coverage")
            self._assert_incomparable([a, a], "verified continuous same-window frametime coverage")
            self.assertIn("tailed-clip", bench.compare_reports_markdown([a, b]))

    def test_complete_imports_rank_with_matching_continuous_same_window_evidence(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for transport in ("csv", "frametime_log"):
                with self.subTest(transport=transport):
                    paths = [
                        self._collect_csv_report(root, name, "presented_ns", 30,
                                                 observed_span_s=30, transport=transport)
                        for name in ("a", "b")
                    ]
                    reports = [json.loads(path.read_text(encoding="utf-8")) for path in paths]
                    self.assertEqual([r["frametime"]["count"] for r in reports], [3600, 3600])
                    self.assertTrue(all("coverage" in r["frametime"] for r in reports))
                    reports[0]["power"]["avg_power_w"] = 4.0
                    reports[1]["power"]["avg_power_w"] = 6.0
                    self.assertIs(bench.rank_reports(reports)["winner"], reports[0])
                    stdout = io.StringIO()
                    with redirect_stdout(stdout):
                        self.assertEqual(bench.main(["--compare", *(str(path) for path in paths)]), 0)
                    self.assertNotIn("Incomparable", stdout.getvalue())
                    self.assertIn("**Ranking:**", stdout.getvalue())

    def test_same_long_gap_is_eligible_only_if_observer_confirms_no_frames_were_missing(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            specs = [("complete", 30, False, 30), ("lost", 2, True, 30), ("stalled", 2, True, 2)]
            paths = [
                self._collect_csv_report(root, name, "presented_ns", span,
                                         isolated_tail=tail, observed_span_s=observed)
                for name, span, tail, observed in specs
            ]
            full, lost, stalled = [json.loads(path.read_text(encoding="utf-8")) for path in paths]
            self.assertNotIn("coverage", lost["frametime"])
            self.assertEqual(lost["frametime"]["max_ms"], stalled["frametime"]["max_ms"])
            self.assertEqual(stalled["frametime"]["max_ms"], 28000.0)
            self.assertEqual(stalled["frametime"]["dropped_frames"], 1)
            self._assert_incomparable([full, lost], "verified continuous same-window frametime coverage")
            self.assertNotEqual(bench.rank_reports([full, stalled])["deciding_tier"], "Incomparable")

    def test_verified_28s_stall_loses_before_power(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for transport in ("csv", "frametime_log"):
                with self.subTest(transport=transport):
                    full_path = self._collect_csv_report(
                        root, "smooth", "presented_ns", 30, observed_span_s=30, transport=transport,
                    )
                    stall_path = self._collect_csv_report(
                        root, "stalled", "presented_ns", 2,
                        isolated_tail=True, observed_span_s=2, transport=transport,
                    )
                    full, stalled = [
                        json.loads(p.read_text(encoding="utf-8")) for p in (full_path, stall_path)
                    ]
                    sf, lf = full["frametime"], stalled["frametime"]
                    self.assertIn("coverage", lf)
                    self.assertEqual(lf["span_s"], 30.0)
                    self.assertEqual(lf["max_ms"], 28000.0)
                    self.assertLess(lf["drop_pct"] - sf["drop_pct"], bench.FRAMETIME_DROP_TIE_PCT)
                    for percentile in ("p50_ms", "p95_ms", "p99_ms"):
                        self.assertEqual(sf[percentile], lf[percentile])
                    full["power"]["avg_power_w"] = 6.0
                    stalled["power"]["avg_power_w"] = 4.0
                    full_path.write_text(json.dumps(full), encoding="utf-8")
                    stall_path.write_text(json.dumps(stalled), encoding="utf-8")
                    for pair in ([stalled, full], [full, stalled]):
                        result = bench.rank_reports(pair)
                        winner = result["winner"]
                        self.assertEqual(winner and winner["compositor"], "smooth")
                        self.assertIn("maximum frame interval", result["deciding_tier"])
                    stdout = io.StringIO()
                    with redirect_stdout(stdout):
                        self.assertEqual(bench.main(["--compare", str(stall_path), str(full_path)]), 0)
                    self.assertIn("**Winner:** **smooth**", stdout.getvalue())
                    lf["max_ms"] = sf["max_ms"]
                    self._assert_incomparable([full, stalled], "verified continuous same-window frametime coverage")

    def test_verified_idle_vblank_without_a_game_still_ranks(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            paths = [
                self._collect_csv_report(
                    root, name, "vblank_ns", 30,
                    observed_span_s=30, scenario="idle", process_seen=False,
                )
                for name in ("idle-a", "idle-b")
            ]
            a, b = [json.loads(p.read_text(encoding="utf-8")) for p in paths]
            for report in (a, b):
                self.assertIsNone(report["process"]["game"])
                self.assertIn("coverage", report["frametime"])
            a["power"]["avg_power_w"] = 4.0
            b["power"]["avg_power_w"] = 6.0
            result = bench.rank_reports([b, a])
            self.assertIs(result["winner"], a)
            self.assertEqual(result["deciding_tier"], "Lower power consumption")

    def test_missing_or_invalid_max_interval_cannot_fall_through_to_power(self) -> None:
        full = self._make_report("sway", power_w=6.0)
        for value in (None, 0.0, 7.0, 30001.0, float("inf"), True):
            with self.subTest(value=value):
                cheap = self._make_report("kwin", power_w=4.0)
                if value is None:
                    del cheap["frametime"]["max_ms"]
                else:
                    cheap["frametime"]["max_ms"] = value
                self._assert_incomparable([full, cheap], "frametime.max_ms")

    def test_malformed_stale_or_inconsistent_import_coverage_does_not_rank(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = self._collect_csv_report(Path(tmp), "full", "presented_ns", 30, observed_span_s=30)
            raw = path.read_text(encoding="utf-8")
            a = json.loads(raw)
            for failure in ("wrong_boot", "wrong_window", "missed_heartbeat", "lost_event",
                            "boolean_count", "modified_stats"):
                with self.subTest(failure=failure):
                    b = json.loads(raw)
                    ft = b["frametime"]
                    capture = ft["coverage"]["capture"]
                    beats = capture["heartbeats"]
                    if failure == "wrong_boot":
                        capture["boot_id"] = "stale-boot"
                    elif failure == "wrong_window":
                        b["collection_window"]["end_ns"] += 1_000_000_000
                    elif failure == "missed_heartbeat":
                        del beats[10]
                    elif failure == "lost_event":
                        beats[10][2] = 1
                    elif failure == "boolean_count":
                        beats[0][1] = False
                    else:
                        ft["p99_ms"] += 1.0
                    self._assert_incomparable([a, b], "verified continuous same-window frametime coverage")

    def test_spans_must_match_even_when_both_approximately_cover_their_run(self) -> None:
        a = self._make_report("sway", duration_s=30.0)
        b = self._make_report("kwin", duration_s=30.0)
        a["frametime"]["span_s"] = 28.6  # type: ignore[index]
        b["frametime"]["span_s"] = 31.4  # type: ignore[index]
        self._assert_incomparable([a, b], "different frametime.span_s")

    def test_explicit_idle_without_game_samples_still_ranks(self) -> None:
        a = self._make_report("sway", scenario="idle")
        b = self._make_report("kwin", scenario="idle", power_w=8.2)
        self.assertIs(bench.rank_reports([b, a])["winner"], a)

    def test_imports_with_generic_or_missing_source_semantics_do_not_rank(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            a_path = self._collect_csv_report(root, "sway", "timestamp_ns", 30)
            b_path = self._collect_csv_report(root, "kwin", "timestamp_ns", 30)
            a, b = [json.loads(path.read_text(encoding="utf-8")) for path in (a_path, b_path)]
            self.assertIsNone(a["frametime"]["semantics"])
            del b["frametime"]["semantics"]
            self._assert_incomparable([a, b], "unambiguous frametime.semantics")

    def test_idle_and_tunic_remain_visible_but_have_no_winner(self) -> None:
        idle = self._make_report("sway-vulkan", scenario="idle", power_w=5.85)
        tunic = self._make_report("kwin", scenario="tunic", game="TUNIC", power_w=6.95)
        self._assert_incomparable([idle, tunic], "different scenario")
        markdown = bench.compare_reports_markdown([idle, tunic])
        self.assertIn("5.85 W", markdown)
        self.assertIn("6.95 W", markdown)
        self.assertIn("8.33 / 8.50 / 8.70", markdown)

    def test_same_scenario_does_not_hide_different_recorded_games(self) -> None:
        a = self._make_report("sway-vulkan", scenario="game", game="TUNIC")
        b = self._make_report("kwin", scenario="game", game="VVVVVV")
        self._assert_incomparable([a, b], "different game workload")

    def test_refresh_source_and_duration_mismatch_veto_the_whole_set(self) -> None:
        comparable = [self._make_report("sway-vulkan"), self._make_report("kwin")]
        for reason, incompatible in (
            ("target_hz", self._make_report("60hz", hz=60.0)),
            ("frametime.source", self._make_report("fb", source="planes_fb_changes")),
            ("duration_s", self._make_report("short", duration_s=5.0)),
        ):
            with self.subTest(reason=reason):
                self._assert_incomparable([*comparable, incompatible], reason)

    def test_missing_conditions_do_not_fall_through_to_functional_or_power_rubric(self) -> None:
        a = self._make_report("sway-vulkan")
        for field in ("scenario", "target_hz", "duration_s", "source", "span_s", "count"):
            with self.subTest(field=field):
                b = self._make_report(
                    "kwin", power_w=4.0, functional_checks={"input": False}
                )
                if field in {"source", "span_s", "count"}:
                    frametime = b["frametime"]
                    assert isinstance(frametime, dict)
                    del frametime[field]
                else:
                    del b[field]
                reason = "valid frame intervals" if field == "count" else field
                self._assert_incomparable([a, b], reason)

    def test_default_scenario_is_not_evidence_of_a_fixed_workload(self) -> None:
        a = self._make_report("sway-vulkan", scenario="default")
        b = self._make_report("kwin", scenario="default")
        self._assert_incomparable([a, b], "explicit scenario")

    def test_sparse_or_invalid_frame_data_gives_no_verdict(self) -> None:
        a = self._make_report("sway-vulkan")
        sparse = self._make_report("kwin", count=bench.MIN_COMPARE_FRAME_INTERVALS - 1)
        self._assert_incomparable([a, sparse], "valid frame intervals")
        invalid = self._make_report("kwin", p99=float("nan"))
        self._assert_incomparable([a, invalid], "valid frametime percentiles")

    def test_compare_markdown_table_and_cli_output(self) -> None:
        sway = self._make_report(
            "sway-vulkan",
            scenario="hollow-knight-120hz",
            game="Hollow Knight",
            hz=120.0,
            direct_pct=99.5,
            fourcc="XR24",
            modifier="0x0800000000000001",
            qcom_compressed=True,
            p50=8.33,
            p95=8.60,
            p99=9.10,
            drop_pct=0.2,
            cpu_pct=2.8,
            rss_mb=58.5,
            power_w=5.85,
            cpu_c=48.2,
            gpu_c=44.6,
        )
        kwin = self._make_report(
            "kwin_wayland",
            scenario="hollow-knight-120hz",
            game="Hollow Knight",
            hz=120.0,
            direct_pct=0.0,
            fourcc="AR30",
            modifier="0x0",
            qcom_compressed=False,
            p50=8.42,
            p95=11.20,
            p99=16.80,
            drop_pct=4.5,
            cpu_pct=8.4,
            rss_mb=142.0,
            power_w=6.95,
            cpu_c=54.0,
            gpu_c=50.5,
        )

        with tempfile.TemporaryDirectory() as tmpdir:
            tmp = Path(tmpdir)
            a_path = tmp / "sway.json"
            b_path = tmp / "kwin.json"
            md_path = tmp / "ab_report.md"
            a_path.write_text(json.dumps(sway), encoding="utf-8")
            b_path.write_text(json.dumps(kwin), encoding="utf-8")

            stdout_buf = io.StringIO()
            with redirect_stdout(stdout_buf):
                rc = bench.main(
                    ["--compare", str(a_path), str(b_path), "--markdown", str(md_path)]
                )

            self.assertEqual(rc, 0)
            md_text = md_path.read_text(encoding="utf-8")
            self.assertEqual(md_text, stdout_buf.getvalue())

            # Verify required columns and key values
            for expected in (
                "| Compositor | Scenario | Refresh Hz | Direct Scanout % | FourCC / Modifier | Frametime P50 / P95 / P99 (ms) | Dropped Frames % | Compositor CPU / RSS | Real Battery Power (W) | Thermal (C) |",
                "sway-vulkan",
                "kwin_wayland",
                "hollow-knight-120hz",
                "99.5%",
                "0.0%",
                "XR24 / 0x0800000000000001 / UBWC",
                "AR30 / 0x0",
                "5.85 W",
                "6.95 W",
                "CPU 48.2 / GPU 44.6",
                "Functionality completeness > Frametime & latency > Lower power consumption",
                "**Winner:** **sway-vulkan**",
            ):
                self.assertIn(expected, md_text)


class HelperParsingTests(unittest.TestCase):
    def test_parse_ps_output_matches_compositor_and_game(self) -> None:
        ps_text = "\n".join(
            [
                "sway             2.4  58368",
                "kwin_wayland     7.5 145408",
                "HollowKnight.x8 45.2 912384",
            ]
        )
        sway_stat = bench.parse_ps_output(ps_text, ("sway",))
        self.assertIsNotNone(sway_stat)
        assert sway_stat is not None
        self.assertAlmostEqual(sway_stat["cpu_pct"], 2.4, places=2)
        self.assertAlmostEqual(sway_stat["rss_mb"], 57.0, places=2)

        self.assertIsNone(bench.parse_ps_output(ps_text, ("nonexistent",)))

    def test_parse_frametime_csv_formats(self) -> None:
        with tempfile.TemporaryDirectory() as tmpdir:
            tmp = Path(tmpdir)
            ns_csv = tmp / "vblank.csv"
            ns_csv.write_text("t_ns\n1000000000\n1008333333\n1016666666\n", encoding="utf-8")
            self.assertEqual(
                bench.parse_frametime_csv(ns_csv),
                [1000000000, 1008333333, 1016666666],
            )

            ms_csv = tmp / "dt.csv"
            ms_csv.write_text("frametime_ms\n8.333\n16.667\n", encoding="utf-8")
            ts = bench.parse_frametime_csv(ms_csv)
            self.assertEqual(len(ts), 3)
            stats = bench.compute_frametime_stats(ts, 120.0)
            self.assertEqual(stats["count"], 2)
            self.assertEqual(stats["dropped_frames"], 1)
            self.assertAlmostEqual(stats["dropped_frame_pct"], 50.0, places=3)


class VblankAndPresentationLogTests(unittest.TestCase):
    def test_drm_vblank_ioctl_pack_unpack_and_delta_calculation(self) -> None:
        # Verify CRTC flag encoding for primary (0), secondary (1), and high CRTC (2).
        self.assertEqual(bench.drm_vblank_request_type(0), bench.DRM_VBLANK_RELATIVE)
        self.assertEqual(
            bench.drm_vblank_request_type(1),
            bench.DRM_VBLANK_RELATIVE | bench.DRM_VBLANK_SECONDARY,
        )
        self.assertEqual(
            bench.drm_vblank_request_type(2),
            bench.DRM_VBLANK_RELATIVE | (2 << bench.DRM_VBLANK_HIGH_CRTC_SHIFT),
        )

        # Simulate 64-bit ARM64 (LP64: =IIqq, 24 bytes) DRM_IOCTL_WAIT_VBLANK replies at 120 Hz.
        import struct

        req_buf = bench.pack_drm_vblank_request(crtc_index=0, sequence=1, fmt="=IIqq")
        self.assertEqual(len(req_buf), 24)

        # 5 frames at ~8.333 ms + 1 dropped frame at 16.667 ms.
        replies_sec_usec = [
            (100, 0),
            (100, 8333),
            (100, 16667),
            (100, 25000),
            (100, 33333),
            (100, 50000),  # 16.667 ms > 12.5 ms threshold at 120 Hz -> dropped
        ]
        timestamps_ns: list[int] = []
        for seq, (sec, usec) in enumerate(replies_sec_usec, start=10):
            raw = struct.pack("=IIqq", 0, seq, sec, usec)
            decoded = bench.unpack_drm_vblank_reply(raw, fmt="=IIqq")
            self.assertEqual(decoded["sequence"], seq)
            timestamps_ns.append(decoded["timestamp_ns"])

        stats = bench.compute_frametime_stats(timestamps_ns, 120.0)
        self.assertEqual(stats["count"], 5)
        self.assertAlmostEqual(stats["p50_ms"], 8.333, places=2)
        self.assertAlmostEqual(stats["max_ms"], 16.667, places=2)
        self.assertEqual(stats["dropped_frames"], 1)
        self.assertAlmostEqual(stats["drop_pct"], 20.0, places=2)
        self.assertAlmostEqual(stats["dropped_frame_pct"], 20.0, places=2)

    def test_parse_wp_presentation_and_compositor_logs_60hz_and_120hz(self) -> None:
        # WAYLAND_DEBUG=1 wp_presentation_feedback.presented log with discarded & noise lines.
        wp_log = "\n".join(
            [
                "[1000.001] wl_surface@12.commit()",
                "[1000.010] wp_presentation_feedback@40.presented(0, 500, 0, 16666667, 0, 1, 7)",
                "[1000.026] wp_presentation_feedback@41.presented(0, 500, 16666667, 16666667, 0, 2, 7)",
                "[1000.030] wp_presentation_feedback@42.discarded()",
                "[1000.060] wp_presentation_feedback@43.presented(0, 500, 50000000, 16666667, 0, 4, 7)",
                "[1000.076] wp_presentation_feedback@44.presented(0, 500, 66666667, 16666667, 0, 5, 7)",
            ]
        )
        ts_60 = bench.parse_frametime_log_text(wp_log)
        self.assertEqual(len(ts_60), 4)
        stats_60 = bench.compute_frametime_stats(ts_60, 60.0)
        self.assertEqual(stats_60["count"], 3)
        self.assertEqual(stats_60["dropped_frames"], 1)  # 33.33 ms > 25.0 ms at 60 Hz
        self.assertAlmostEqual(stats_60["dropped_frame_pct"], 100.0 / 3.0, places=2)
        self.assertAlmostEqual(stats_60["p50_ms"], 16.6667, places=2)
        self.assertAlmostEqual(stats_60["max_ms"], 33.3333, places=2)

        # Key-value & NDJSON compositor frame-event log at 120 Hz.
        kv_log = "\n".join(
            [
                '{"event":"presented","tv_sec":10,"tv_nsec":0}',
                '{"event":"discarded","tv_sec":10,"tv_nsec":4000000}',
                '{"event":"presented","tv_sec":10,"tv_nsec":8333333}',
                "presented tv_sec=10 tv_nsec=16666666 refresh=8333333",
                "vblank seq=4 tv_sec=10 tv_usec=33333",  # 16.666 ms > 12.5 ms -> dropped
            ]
        )
        ts_120 = bench.parse_frametime_log_text(kv_log)
        self.assertEqual(len(ts_120), 4)
        stats_120 = bench.compute_frametime_stats(ts_120, 120.0)
        self.assertEqual(stats_120["count"], 3)
        self.assertEqual(stats_120["dropped_frames"], 1)
        self.assertAlmostEqual(stats_120["p50_ms"], 8.333, places=2)

    def test_log_semantics_require_evidence_for_the_samples_actually_used(self) -> None:
        mixed = '{"event":"presented","t_ns":0}\n{"event":"vblank","t_ns":8333333}'
        generic_first = '{"t_ns":0,"presented_ns":999}\n{"t_ns":8333333,"presented_ns":1000}'
        for log_text in (mixed, generic_first):
            with self.subTest(log=log_text):
                times, semantics = bench._parse_frametime_log_sample(log_text)
                self.assertEqual(times, [0, 8333333])
                self.assertIsNone(semantics)

    def test_sysfs_vblank_parser_and_graceful_degradation(self) -> None:
        self.assertEqual(bench.parse_drm_vblank_sysfs_text("4210\n"), (4210, None))
        self.assertEqual(
            bench.parse_drm_vblank_sysfs_text("crtc 0: vblank 9876 tv_sec=12 tv_usec=345678"),
            (9876, 12_345_678_000),
        )

        # Non-existent /dev/dri device must degrade gracefully without crashing.
        sampler = bench.DrmVblankSampler(
            0.02,
            vblank_device="/nonexistent/dri/card99",
            vblank_crtc=0,
        )
        sampler.start()
        ts, src, dev = sampler.stop_and_collect()
        self.assertEqual(ts, [])
        self.assertIsNone(src)
        self.assertIsNone(dev)

    def test_collect_live_report_with_frametime_log_populates_schema_v1(self) -> None:
        with tempfile.TemporaryDirectory() as tmpdir:
            tmp = Path(tmpdir)
            log_path = tmp / "wp_presentation.log"
            log_path.write_text(
                "\n".join(
                    [
                        "[1.000] wp_presentation_feedback@1.presented(0, 10, 0, 8333333, 0, 1, 7)",
                        "[1.008] wp_presentation_feedback@2.presented(0, 10, 8333333, 8333333, 0, 2, 7)",
                        "[1.016] wp_presentation_feedback@3.presented(0, 10, 16666666, 8333333, 0, 3, 7)",
                        "[1.025] wp_presentation_feedback@4.presented(0, 10, 25000000, 8333333, 0, 4, 7)",
                    ]
                ),
                encoding="utf-8",
            )
            out_path = tmp / "report.json"
            rc = bench.main(
                [
                    "--collect",
                    "--compositor",
                    "sway-vulkan",
                    "--scenario",
                    "vblank-test",
                    "--seconds",
                    "0",
                    "--hz",
                    "120",
                    "--planes-bin",
                    str(tmp / "missing-planes-bin"),
                    "--frametime-log",
                    str(log_path),
                    "--battery-uevent",
                    str(tmp / "missing-uevent"),
                    "--thermal-root",
                    str(tmp / "missing-thermal"),
                    "--out",
                    str(out_path),
                ]
            )
            self.assertEqual(rc, 0)
            rep = json.loads(out_path.read_text(encoding="utf-8"))
            self.assertEqual(rep["schema_version"], 1)
            ft = rep["frametime"]
            self.assertEqual(ft["source"], "frametime_log")
            self.assertEqual(ft["semantics"], "present")
            self.assertEqual(ft["span_s"], 0.025)
            self.assertEqual(ft["count"], 3)
            self.assertIsNotNone(ft["p50_ms"])
            self.assertIsNotNone(ft["p95_ms"])
            self.assertIsNotNone(ft["p99_ms"])
            self.assertIsNotNone(ft["max_ms"])
            self.assertEqual(ft["dropped_frame_pct"], 0.0)


class CompareFrametimeTieBreakTests(unittest.TestCase):
    def _base_report(
        self,
        compositor: str,
        *,
        p50: float = 8.33,
        p95: float = 8.50,
        p99: float = 8.80,
        drop_pct: float = 0.2,
        power_w: float = 6.0,
        direct_pct: float = 100.0,
        count: int = 3600,
    ) -> dict[str, object]:
        return {
            "schema_version": 1,
            "compositor": compositor,
            "scenario": "idle",
            "target_hz": 120.0,
            "duration_s": 30.0,
            "scanout": {"direct_scanout_pct": direct_pct},
            "frametime": {
                "source": "drm_vblank_ioctl",
                "semantics": "vblank",
                "span_s": 30.0,
                "count": count,
                "p50_ms": p50,
                "p95_ms": p95,
                "p99_ms": p99,
                "max_ms": p99 + 0.5,
                "drop_pct": drop_pct,
                "dropped_frame_pct": drop_pct,
            },
            "process": {"compositor": {"avg_cpu_pct": 3.0, "avg_rss_mb": 60.0}},
            "power": {"avg_power_w": power_w},
            "thermals": {"avg_cpu_c": 50.0, "avg_gpu_c": 46.0},
        }

    def test_p99_breaks_dropped_frame_tie_before_power(self) -> None:
        # drop_pct diff = 0.2 <= 0.5 (tied), but p99 diff = 2.4 ms > 1.0 ms.
        # Even with higher power, lower P99 must win under Tier 2.
        better_p99 = self._base_report("sway-vulkan", p99=8.9, drop_pct=0.2, power_w=7.2)
        worse_p99 = self._base_report("gamescope", p99=11.3, drop_pct=0.0, power_w=5.5)
        ranking = bench.rank_reports([worse_p99, better_p99])
        self.assertEqual(ranking["winner"]["compositor"], "sway-vulkan")
        self.assertIn("P99 frametime", ranking["deciding_tier"])

    def test_p95_breaks_p99_and_drop_tie(self) -> None:
        # drop_pct and p99 are within tolerance; p95 differs by 1.8 ms > 1.0 ms.
        better_p95 = self._base_report("sway-vulkan", p95=8.6, p99=10.5, drop_pct=0.1, power_w=6.8)
        worse_p95 = self._base_report("kwin_wayland", p95=10.4, p99=10.9, drop_pct=0.1, power_w=5.9)
        ranking = bench.rank_reports([worse_p95, better_p95])
        self.assertEqual(ranking["winner"]["compositor"], "sway-vulkan")
        self.assertIn("P95 frametime", ranking["deciding_tier"])

    def test_fine_grained_p99_tie_break_when_all_tiers_within_tolerance(self) -> None:
        # Everything within tolerance (drop_pct identical, p99 diff 0.35 ms <= 1.0, power diff 0.05 W <= 0.2).
        a = self._base_report("sway-vulkan", p99=8.60, drop_pct=0.0, power_w=6.05)
        b = self._base_report("gamescope", p99=8.95, drop_pct=0.0, power_w=6.00)
        ranking = bench.rank_reports([b, a])
        self.assertEqual(ranking["winner"]["compositor"], "sway-vulkan")
        self.assertIn("P99 tie-break", ranking["deciding_tier"])

    def test_dropped_frame_pct_alias(self) -> None:
        # Report with only `dropped_frame_pct` (no `drop_pct`) is still compared cleanly.
        real_a = self._base_report("sway-vulkan", drop_pct=0.5, power_w=6.5)
        del real_a["frametime"]["drop_pct"]  # type: ignore[index]
        real_b = self._base_report("kwin_wayland", drop_pct=2.5, power_w=5.5)
        del real_b["frametime"]["drop_pct"]  # type: ignore[index]
        ranking = bench.rank_reports([real_b, real_a])
        self.assertEqual(ranking["winner"]["compositor"], "sway-vulkan")
        self.assertIn("dropped frames", ranking["deciding_tier"])

    def test_empty_count_blocks_ranking_instead_of_falling_through_to_power(self) -> None:
        empty_ft = self._base_report("kwin_wayland", drop_pct=0.0, power_w=6.5, count=0)
        real_ft = self._base_report("sway-vulkan", drop_pct=1.5, power_w=5.5, count=3600)
        ranking = bench.rank_reports([empty_ft, real_ft])
        self.assertIsNone(ranking["winner"])
        self.assertEqual(ranking["deciding_tier"], "Incomparable")
        self.assertIsNone(bench._frametime_metric(empty_ft, "drop_pct"))


if __name__ == "__main__":
    unittest.main()
