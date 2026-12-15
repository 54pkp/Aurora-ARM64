"""Offline SDK-shape fixtures only. No external processes or graphics devices."""

import json
import unittest

import summary
from stages import summarize_stage
import test_virtual_candidates as fixture
from test_virtual_candidates import mode, synthetic
from virtual_analysis import inspect_mode, present_summary


def sample(hz=60, *, seed=0, rate=None, **options):
    raw = synthetic(hz, rate=10**9 // hz if rate is None else rate, **options)
    # Independent traces can share quantiles. Vary a measured swap, not the percentiles.
    raw["frames"][0][6] += seed
    data = present_summary(raw, hz)
    blank = summarize_stage("")
    server = {name: blank.copy() for name in ("server_startup", "present", "post_check", "server_stop")}
    return dict(data, name="wayfire", test="present", scope="virtual", physical=None,
                requested_hz=hz, gpu=True, workload_completed=True, stopped=True,
                unexpected=[], errors=[], lab="stock", status="ok",
                stages={"server": server}, probe_log=blank, exits={"server": -15},
                server_mode=inspect_mode(mode(hz)), final_mode=inspect_mode(mode(hz)))


def report(*rows):
    return summary.summarize([[json.dumps(row) for row in rows]])


def group(*rows):
    result = report(*rows)
    assert not result["invalid"] and len(result["groups"]) == 1
    return result["groups"][0]


class Jsonl(unittest.TestCase):
    def test_sdk_lifecycle(self):
        # Exercise real collector output assembly with the in-memory process boundary.
        code, row = fixture.Lifecycle().trial(name="wayfire")
        self.assertEqual(code, 0)
        g = group(row)
        self.assertEqual(g["verified_runs"], 0)  # fixture reports zero refresh
        self.assertEqual(g["series"], [])
        self.assertEqual(g["observations"][0]["metrics"]["presented"], 180)
        self.assertFalse(g["observations"][0]["verified"])
        for name in ("cosmic", "niri"):
            _, nested = fixture.Lifecycle().trial(name=name)
            g = group(nested)
            self.assertEqual(g["environment"], "nested")
            self.assertEqual(g["series"], [])
            self.assertEqual(g["runs"][0]["callbacks"], 2)

    def test_invalid_lines_do_not_poison_valid_rows_or_echo_input(self):
        valid = json.dumps(sample()).encode()
        result = summary.summarize([[b"\xef\xbb\xbf" + valid, " ", "private data", b"\xff",
                                     '{"name":"a","name":"b"}', "[]",
                                     '{"name":"bad","hz":NaN}', '{"test":"ui","v":1e999}',
                                     '{"name":"private-tag","test":"private-user","errors":["secret"]}']])
        self.assertEqual([r["line"] for r in result["invalid"]], [3, 4, 5, 6, 7, 8])
        self.assertEqual(result["attempts"], 2)
        text = json.dumps(result) + summary.render(result)
        self.assertNotIn("private", text)
        self.assertNotIn("secret", text)

    def test_bad_lines_still_leave_counts_unknown(self):
        failed = dict(scope="virtual", status="failed", name="wayfire", test="present",
                      requested_hz=120, errors=["sandbox_failed"])
        result = report(failed, failed)
        g = result["groups"][0]
        self.assertEqual(g["input_statuses"]["failed"], 2)
        self.assertEqual(g["statuses"]["failed"], 1)
        self.assertEqual(g["duplicate_lines"], [2])
        self.assertIsNone(g["runs"][0]["declared"]["submitted"])
        self.assertIn("未知", summary.render(result))

    def test_status_and_duplicate_evidence(self):
        row = sample()
        changed = dict(row, elapsed=999)
        g = group(row, row, changed, dict(row, status="review"), dict(row, status="failed"))
        self.assertEqual(g["statuses"], dict(ok=2, failed=1, review=1, unknown=0))
        self.assertEqual(g["verified_runs"], 1)
        self.assertEqual(g["duplicate_lines"], [2])
        self.assertEqual(g["series"][0]["lines"], [1])
        self.assertTrue(g["series"][0]["limited"])

    def test_split_batches_cases_colors_and_refresh(self):
        a, b, c = sample(), sample(120), sample(seed=1)
        records = [a, b, dict(a, name="labwc"), dict(a, name="weston"),
                   dict(c, clock_id=4), dict(sample(seed=2), rgb_bits=[10]*3, alpha_bits=0),
                   dict(sample(seed=3), swap_interval_min=1),
                   dict(a, test="ui"), dict(a, test="nested"),
                   dict(a, scope="panel", physical={"direct": True})]
        result = summary.summarize([[json.dumps(r) for r in records], [json.dumps(a)]])
        self.assertEqual(len(result["groups"]), 8)
        self.assertEqual(len(result["groups"][0]["series"]), 4)
        self.assertEqual(result["groups"][-1]["source"], 2)
        for g in result["groups"]:
            if g["environment"] != "virtual" or g["test"] != "present":
                self.assertFalse(g["series"])
        self.assertNotIn("direct", json.dumps(result))

    def test_numbered_round_conflict(self):
        same = [dict(sample(seed=n), round=1) for n in (1, 2)]
        g = group(*same, dict(sample(seed=3), round=1, alpha_bits=0))
        self.assertEqual(g["verified_runs"], 1)
        self.assertEqual(g["series"][0]["lines"], [3])

    def test_three_round_counts_no_cross_boundary_interval(self):
        rows = [sample(seed=n, dropped=[n + 1]) for n in range(3)]
        series = group(*rows)["series"][0]
        m = series["metrics"]
        self.assertFalse(series["limited"])
        self.assertEqual((m["submitted"], m["presented"], m["intervals"]), (540, 537, 534))
        self.assertEqual((m["discarded"], m["long"], m["timed_out"]), (3, 3, 0))
        self.assertEqual(m["discard_pct"], 0.5556)
        self.assertEqual(m["latency_ms"], [2, 2, 2])

    def test_only_presented_samples(self):
        m = group(sample(dropped=[0, 179]))["series"][0]["metrics"]
        self.assertEqual((m["presented"], m["intervals"], m["long"]), (178, 177, 0))
        m = group(sample(dropped=[4], missed=[7], long_at=[9]))["series"][0]["metrics"]
        self.assertEqual((m["long"], m["missed_slots"], m["discarded"]), (3, 1, 1))
        self.assertEqual(group(sample(missed=[0]))["verified_runs"], 1)

    def test_short_runs_show_drops_but_warn_about_tails(self):
        result = report(sample(dropped=range(178)))
        series = result["groups"][0]["series"][0]
        self.assertEqual(series["short_runs"], 1)
        self.assertEqual(series["metrics"]["intervals"], 1)
        self.assertIn("不足 100 个间隔", summary.render(result))

    def test_nearest_rank_per_run_then_median(self):
        runs = []
        for delay in (1, 2, 100):
            row = sample()
            row["submit_to_present"] = [delay] * 3
            for frame in row["cadence"]["rows"]:
                frame[4] = delay * 1_000_000
                frame[7] = frame[4] + 17
            runs.append(row)
        self.assertEqual(group(*runs)["series"][0]["metrics"]["latency_ms"], [2, 2, 2])

    def test_integer_long_interval_threshold(self):
        for hz in (60, 120):
            for delta in (-1, 0, 1):
                row = sample(hz)
                prev, last = row["cadence"]["rows"][-2:]
                last[3] = 1_500_000_000 // hz + delta
                last[4] = last[3] - (last[2] - prev[2]) + prev[4]
                last[7] = last[4] + 17
                expected = int(delta > 0)
                row["long"] = row["cadence"]["long"] = expected
                with self.subTest(hz=hz, delta=delta):
                    self.assertEqual(group(row)["series"][0]["metrics"]["long"], expected)

    def test_fixed_offset_is_not_jitter(self):
        raw = sample()
        for i, frame in enumerate(raw["cadence"]["rows"]):
            frame[2] = i * 16_000_000
            frame[3] = 16_000_000 if i else None
        raw["interval"] = [16, 16, 16]
        self.assertEqual(group(raw)["series"][0]["metrics"]["jitter_p95_ms"], 0)

    def test_no_series_with_missing_or_inconsistent_evidence(self):
        base = sample()
        for changes in (dict(gpu=False), dict(physical={}), dict(errors=["bad"]), dict(software=1),
                        dict(renderer="llvmpipe"), dict(workload_completed=False), dict(stopped=False),
                        dict(unexpected=["steam"]), dict(exits={"server": 1}), dict(exit_code=1),
                        dict(hz=120), dict(rot=True), dict(buffer=[1080, 1920]), dict(lab="unknown"),
                        dict(warmup=0), dict(negative_delay=1), dict(vsync=181),
                        dict(submitted=181), dict(presented=0), dict(timed_out=1), dict(long=22),
                        dict(ready_ui_ms=0, test="ui"), dict(test="nested"), dict(name="cosmic"),
                        dict(final_mode=inspect_mode(mode(120))), dict(server_mode=None),
                        dict(reported_ns=[0]), dict(swap_interval_min=None), dict(rgb_bits=None),
                        dict(cadence=None), dict(stages={"server": True}), dict(probe_log={}),
                        dict(submit_to_present=[0, 0, 0]), dict(interval=[2, 1, 0])):
            with self.subTest(changes=changes):
                self.assertFalse(group(dict(base, **changes))["series"])

    def test_missing_raw_rows_preserves_only_reported_fields(self):
        row = sample()
        del row["cadence"], row["submit_to_present"]
        run = group(row)["runs"][0]
        self.assertIsNone(run["metrics"])
        self.assertIsNone(run["declared"]["latency_ms"])
        self.assertEqual(run["declared"]["presented"], 180)
        self.assertFalse(run["verified"])

    def test_log_evidence_and_malformed_trace(self):
        for log in ("llvmpipe", "EGL_BAD_SURFACE", "ERROR: gpu"):
            row = sample()
            row["stages"]["server"]["present"] = summarize_stage(log)
            self.assertFalse(group(row)["series"])
        for key, val in (("nonpositive", 1), ("long", 1), ("count", 2), ("warmup", 30),
                         ("columns", ["slot"]), ("rows", [])):
            self.assertFalse(group(dict(sample(), cadence=dict(sample()["cadence"], **{key: val})))["series"])
        for i, column, bad in ((0, 3, 1), (1, 3, -1), (4, 4, 0), (4, 8, 0), (6, 2, 0)):
            row = sample(dropped=[4])
            row["cadence"]["rows"][i][column] = bad
            self.assertFalse(group(row)["series"])

    def test_unbalanced_candidates_and_different_renderer(self):
        first = sample()
        runs = [first, sample(seed=1), dict(first, name="weston"),
                dict(sample(seed=2), renderer="gles2")]
        result = report(*runs)
        g = result["groups"][0]
        self.assertEqual([s["candidates"] for s in g["series"]], [2, 1])
        self.assertFalse(g["series"][0]["balanced"])
        self.assertIsNone(g["series"][1]["balanced"])
        self.assertIn("重复轮数不等", summary.render(result))

    def test_software_group_cannot_join_gpu_runs(self):
        result = report(sample(), dict(sample(seed=1), renderer="llvmpipe"))
        self.assertEqual(len(result["groups"]), 2)
        first, second = result["groups"]
        self.assertEqual(first["verified_runs"], 1)
        self.assertTrue(second["software_hint"])
        self.assertFalse(second["series"] or second["observations"])

    def test_unknown_period_kept_apart(self):
        g = group(sample(), sample(rate=0), sample(rate=8333333))
        self.assertEqual(g["verified_runs"], 1)
        self.assertEqual(len(g["series"]), 1)
        self.assertFalse(g["observations"][0]["verified"])
        self.assertIn("未指定", summary.render(report(sample(rate=0))))


if __name__ == "__main__":
    unittest.main()
