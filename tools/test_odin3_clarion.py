"""Synthetic records only. Run directly with Python 3."""
import io
import json
import runpy
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

module = runpy.run_path(str(Path(__file__).parent / "odin3_compare" / "clarion.py"))
diagnose = module["diagnose"]
SECRET = "/private/account/display-serial"


def row(n, **changes):
    seq = range(max(1, n - 239), n + 1)
    result = dict(
        output=SECRET, output_generation=7, refresh_interval_ms=10.0, variable_refresh_rate=False,
        redraws=n, submitted=n, no_damage=0, skipped=0, presentations=n,
        fixed_refresh_presentations=n, late_presentations=0,
        continuous_active_intervals=n, continuous_active_long_intervals=0,
        continuous_active_long_interval_samples=[], continuous_active_long_interval_samples_overwritten=0,
        cpu_frame_work_ms={"p95": 999},
        cpu_frame_work_samples=[dict(sequence=i, wall_time_ms=i) for i in seq],
        compositor_main_thread_cpu_scope="compositor_main_thread_between_output_presentations",
        compositor_main_thread_cpu_samples=[dict(sequence=i, cpu_time_ms=0.5) for i in seq],
        compositor_main_thread_cpu_samples_overwritten=max(0, n - 240),
        compositor_main_thread_cpu_unavailable_intervals=0,
        gpu_frame_work_scope="native_output_command_buffer",
        gpu_frame_work_samples=[dict(redraw_sequence=i, gpu_time_ms=0.25) for i in seq],
        gpu_frame_work_samples_overwritten=max(0, n - 240),
    )
    result.update(changes)
    return result


def capture(*rows):
    return dict(format_version=1, polls=[
        dict(identity=dict(pid=6, start_ticks=2, exe_device=9, exe_inode=1, boot_id=SECRET),
             error=None, monotonic_ns=i, outputs=[r]) for i, r in enumerate(rows)])


def cli(raw, valid=True):
    stdout = io.StringIO()
    with patch("sys.stdin", SimpleNamespace(buffer=io.BytesIO(raw))), patch("sys.stdout", stdout):
        try:
            module["main"]()
        except SystemExit as e:
            if valid or SECRET in str(e) or stdout.getvalue():
                raise
            return
    if not valid:
        raise AssertionError("accepted invalid input")
    return stdout.getvalue()


class ClarionTest(unittest.TestCase):
    def test_private_deterministic(self):
        a = row(20, title=SECRET, account=SECRET, presentation_error_ms={"last": -1.2})
        b = row(3, output="second", output_generation=8)
        result = cli(json.dumps([a, b]).encode())
        self.assertEqual(result, cli(json.dumps([b, a]).encode()))
        self.assertNotIn(SECRET, result)
        self.assertNotIn("latency", result)
        self.assertEqual(json.loads(result)["outputs"][0]["redraw_wall"]["p95_ms"], 19)

    def test_recent_only(self):
        report = diagnose([row(300)])
        self.assertEqual(report["scope"], "recent_rings_lifetime_counts")
        self.assertEqual(report["outputs"][0]["redraw_wall"]["p95_ms"], 288)

    def test_overlap_deltas(self):
        report = cli(json.dumps(capture(row(10), row(200), row(300))).encode())
        self.assertNotIn(SECRET, report)
        out = json.loads(report)["outputs"][0]
        self.assertEqual(out["counts"]["redraws"], 290)
        self.assertEqual(out["redraw_wall"]["p95_ms"], 286)
        self.assertEqual(out["gpu_native_command"]["p95_ms"], 0.25)

    def test_gaps_and_empty(self):
        out = diagnose(capture(row(10), row(300)))["outputs"][0]
        self.assertEqual(out["redraw_wall"], dict(expected=290, observed=240, status="incomplete"))
        out = diagnose(capture(row(7), row(7)))["outputs"][0]
        self.assertEqual(out["active_main_cpu"]["status"], "empty")

    def test_gpu_not_submission(self):
        r = row(3, submitted=2, skipped=1)
        r["gpu_frame_work_samples"].pop()
        out = diagnose([r])["outputs"][0]
        self.assertNotIn("p95_ms", out["gpu_native_command"])
        self.assertEqual(out["redraw_wall"]["p95_ms"], 3)
        for scope in (None, "upload"):
            out = diagnose([row(3, gpu_frame_work_scope=scope)])["outputs"][0]
            self.assertEqual(out["gpu_native_command"]["status"], "unavailable")

    def test_null_cpu(self):
        r = row(3, compositor_main_thread_cpu_unavailable_intervals=1)
        r["compositor_main_thread_cpu_samples"][0]["cpu_time_ms"] = None
        self.assertNotIn("p95_ms", diagnose([r])["outputs"][0]["active_main_cpu"])
        r["compositor_main_thread_cpu_unavailable_intervals"] = 0
        self.assertRaises(ValueError, diagnose, [r])

    def test_long_record_and_no_feedback(self):
        sample = dict(sequence=1, interval_ms=16, refresh_interval_ms=10, presentation_time_ns=6543210)
        r = row(4, continuous_active_long_intervals=1, continuous_active_long_interval_samples=[sample])
        out = diagnose([r])["outputs"][0]
        self.assertEqual(out["long_interval_records"]["status"], "covered")
        self.assertNotIn("6543210", json.dumps(out))
        sample["interval_ms"] = 15
        self.assertRaises(ValueError, diagnose, [r])
        self.assertIsNone(diagnose([row(0, variable_refresh_rate=True)])["outputs"][0]["fixed_period_ms"])

    def test_identity(self):
        for change in (dict(output_generation=8), dict(output_generation=None), dict(output="new"),
                       dict(refresh_interval_ms=5), dict(variable_refresh_rate=True)):
            self.assertRaises(ValueError, diagnose, capture(row(3), row(3, **change)))
        for change in (dict(error=SECRET), dict(monotonic_ns=0), dict(outputs=[])):
            data = capture(row(1), row(2))
            data["polls"][1].update(change)
            cli(json.dumps(data).encode(), False)
        data = capture(row(1), row(2))
        data["polls"][1]["identity"]["start_ticks"] += 1
        self.assertRaises(ValueError, diagnose, data)

    def test_ambiguity(self):
        r = row(3)
        r["cpu_frame_work_samples"][1]["sequence"] = 1
        self.assertRaises(ValueError, diagnose, [r])
        r = row(3)
        r["cpu_frame_work_samples"][0]["wall_time_ms"] = 7
        self.assertRaises(ValueError, diagnose, capture(row(2), r))
        for data in ([row(1), row(1)], [row(2, submitted=True)], capture(row(2), row(1)),
                     [row(1, projected_refresh_hz=120, gpu_timestamp_coverage_complete=True)]):
            self.assertRaises(ValueError, diagnose, data)

    def test_large_gap(self):
        end = 2**64 - 1
        out = diagnose(capture(row(1), row(end)))["outputs"][0]
        self.assertEqual(out["redraw_wall"]["expected"], end - 1)
        self.assertNotIn("p95_ms", out["redraw_wall"])

    def test_recorded_scope_change(self):
        data = capture(row(1), row(2))
        data["metadata"] = dict(version_before={"compositor": "a"}, version_after={"compositor": "b"})
        self.assertRaises(ValueError, diagnose, data)
        data["metadata"] = dict(service_before={"scoped_to_socket_peer": True})
        self.assertRaises(ValueError, diagnose, data)
        data["metadata"] = {}
        data["baseline_snapshot"] = data["polls"][-1]
        self.assertRaises(ValueError, diagnose, data)

    def test_bad_stdin(self):
        for raw in (b"[]", b"[][]", b'{"Ok":{"FrameTimings":[]}}', b'{"a":1,"a":2}',
                    b"[" * 3000, b"\xff", b" " * (module["LIMIT"] + 1), b"1" * 5000):
            cli(raw, False)
        good = json.dumps([row(1)]).encode()
        cli(good.replace(b'"redraws": 1', b'"redraws": 1, "redraws": 1'), False)
        for number in (b"NaN", b"Infinity", b"1e600"):
            cli(json.dumps([row(1)]).encode().replace(b"999", number), False)


if __name__ == "__main__":
    unittest.main()
