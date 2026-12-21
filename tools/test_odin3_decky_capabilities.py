"""Synthetic tests only. No renderer or plugin is loaded."""
import contextlib
import io
import json
import re
import runpy
import tempfile
import unittest
from pathlib import Path

TOOLS = Path(__file__).resolve().parent
cap = runpy.run_path(str(TOOLS / "odin3-decky-capabilities.py"))
matrix = cap["matrix"]


def sample(char="a"):
    evidence = {k: {} for k in "api dfl steam runtime routes events lifecycle io rpc cross_plugin loader_routes unresolved".split()}
    return dict(name="synthetic-"+char, sha256=char*64, first_line=evidence, inference=None, connect=[])


def audit(*rows):
    return dict(schema=1, mode="static", plugins=list(rows))


def frame(i=0):
    return dict(id=i, status="ok", registered=True, frames=1, clean_exit=True, steps=0,
                call=0, service=0, errors=0, rejected=0, warnings=0)


class Tests(unittest.TestCase):
    def setUp(self):
        self.a = sample()
        self.data = audit(self.a)
        self.order = [dict(name=self.a["name"], sha256="a"*64)]
        self.preview = dict(status="ok", results=[frame()])

    def test_plan(self):
        probes = matrix()["probes"]
        expected = {"D%02d" % i for i in range(1, 7)}
        expected.update("P%02d%s" % (i, c) for i, suffix in enumerate(
            ("ab", "abc", "ab", "ab", "ab", "abcde", " ", " ", "ab", " "), 1) for c in suffix.strip() or [""])
        self.assertEqual({row["id"] for row in probes}, expected)
        self.assertEqual(len(probes), 27)
        for row in probes:
            self.assertEqual(row["backend_write"], "prohibited" if row["id"] == "P07" else "unknown")
            self.assertEqual(row["live_read"], "unknown")

    def test_all_decky_ledger_rows_have_an_acceptance_probe(self):
        ledger = (TOOLS.parent / "docs/odin3-game-mode.zh-CN.md").read_text(encoding="utf-8")
        keys = re.findall(r"^\| ([DP][0-9]{2}[a-z]?) +\|", ledger, re.MULTILINE)
        self.assertCountEqual(keys, [probe["id"] for probe in matrix()["probes"]])

    def test_unknown_and_preflight(self):
        self.a["first_line"]["rpc"]["get_everything"] = 9
        report = matrix(self.data, self.order, dict(status="checked", count=1))
        self.assertEqual(report["subjects"][0]["ui"], "unknown")
        self.assertIsNone(report["subjects"][0]["candidate_reads"])

    def test_identity_not_file_order(self):
        b = sample("b")
        order = [["ignored", "b"*64, b["name"], "v", None]]
        rows = matrix(audit(self.a, b), order, self.preview)["subjects"]
        self.assertEqual([r["ui"] for r in rows], ["unknown", "isolated_frames"])
        for key in ("name", "sha256"):
            with self.assertRaises((KeyError, ValueError)):
                matrix(self.data, [dict(self.order[0], **{key: "c"*64})], self.preview)

    def test_ambiguous_and_bad_ids(self):
        with self.assertRaises(ValueError):
            matrix(audit(self.a, self.a))
        for ids in ([0, 0], [0, 2], [False, 1]):
            with self.assertRaises(ValueError):
                matrix(self.data, self.order*2, dict(status="ok", results=list(map(frame, ids))))

    def test_render_is_not_data_or_permission(self):
        self.preview["results"][0].update(call=3, service=2)
        row = matrix(self.data, self.order, self.preview)["subjects"][0]
        self.assertEqual(row["previews"][0]["simulated_requests"], 5)
        self.assertEqual((row["live_read"], row["backend_write"]), ("unknown", "unknown"))

    def test_synthetic_state_is_scoped_and_never_proves_a_live_write(self):
        name = "Vela"
        data = audit(dict(self.a, name=name))
        order = [dict(self.order[0], name=name)]
        item = dict(frame(), call=1, fixture_state={"vela_global_pause": "not_paused", "vela_app_model": "off"})
        report = matrix(data, order, dict(status="ok", results=[item]))
        row = report["subjects"][0]
        self.assertEqual(row["previews"][0]["fixture_state"], item["fixture_state"])
        self.assertEqual((row["live_read"], row["backend_write"]), ("unknown", "unknown"))
        for change in [dict(call=0), dict(fixture_state={"clash_archive": "empty_fixture_roundtrip"}),
                       dict(fixture_state={"vela_app_model": "sample/private"}),
                       dict(fixture_state={"app_resolution": "default"})]:
            with self.assertRaises(ValueError):
                matrix(data, order, dict(status="ok", results=[dict(item, **change)]))

    def test_contradictions(self):
        for delta in [dict(frames=True), dict(frames=0), dict(clean_exit=False),
                      dict(registered=False), dict(errors=1), dict(rejected=1, call=1)]:
            with self.assertRaises(ValueError):
                matrix(self.data, self.order, dict(status="ok", results=[dict(frame(), **delta)]))

    def test_preserve_multiple_runs_and_prioritize_failure(self):
        late = dict(frame(1), status="failed", rejected=1, call=1)
        report = matrix(audit(sample("b"), self.a), self.order*2, dict(status="failed", results=[late, frame()]))
        self.assertEqual(report["next_checks"][0]["audit_index"], 1)
        self.assertEqual(report["subjects"][1]["ui"], "review_failed_run")
        self.assertEqual(len(report["subjects"][1]["previews"]), 2)

    def test_signals_and_redaction(self):
        ev = self.a["first_line"]
        ev["steam"]["SteamClient.Apps.GetResolutionOverrideForApp"] = 1
        ev["io"]["new WebSocket"] = 2
        ev["cross_plugin"]["sensitive.call"] = 3
        ev["rpc"]["get_npu_status"] = 4
        report = matrix(self.data)
        self.assertEqual(report["next_checks"][0]["priority"], 1)
        self.assertIn("P07", report["subjects"][0]["suggested_probes"])
        self.assertIn("D03", report["subjects"][0]["suggested_probes"])
        for token in ("sensitive", "synthetic-a", "a"*64, "get_npu_status"):
            self.assertNotIn(token, json.dumps(report))

    def test_snapshot_scope_and_possible_writes(self):
        ev = self.a["first_line"]
        ev["steam"].update({"SteamClient.Apps.GetAvailableCompatTools": 2,
                            "unrelated.GetResolutionOverrideForApp": 3,
                            "SteamClient.Apps.SetAppResolutionOverride": 4})
        row = matrix(self.data)["subjects"][0]
        self.assertEqual(row["host_read_candidates"], ["get_compat_tools"])
        self.assertIn("possible_side_effect", row["static_signals"])
        self.assertEqual(row["backend_write"], "unknown")

    def test_reviewed_caution_does_not_become_read(self):
        self.a["first_line"]["rpc"].update(get_panel_state=1)
        self.a["inference"] = dict(startup_read_candidates=[], startup_caution=["get_panel_state"],
                                   optional_preview=[], other_rpc_needs_review=[], conditional_effects=[])
        report = matrix(self.data, self.order, self.preview)
        self.assertEqual(report["subjects"][0]["candidate_reads"], 0)
        self.assertEqual(report["next_checks"][0]["reason"], "isolate_and_review_boundary")
        self.a["inference"]["startup_read_candidates"].append("unseen")
        with self.assertRaises(ValueError):
            matrix(self.data)

    def test_failed_mount_distinct_from_exit_failure(self):
        rows = [dict(frame(), registered=False, status="timeout"),
                dict(frame(1), status="exit_failed", clean_exit=False)]
        result = matrix(self.data, self.order*2, dict(status="failed", results=rows))
        runs = result["subjects"][0]["previews"]
        self.assertFalse(runs[0]["registered"])
        self.assertEqual(runs[0]["frames"], 1)
        self.assertFalse(runs[1]["clean_exit"])
        self.assertEqual(result["subjects"][0]["ui"], "review_failed_run")

    def test_cli_does_not_print_private_inputs(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "sensitive"
            path.write_text('{"schema":1,"schema":1}', encoding="utf8")
            stream = io.StringIO()
            with contextlib.redirect_stderr(stream), contextlib.redirect_stdout(stream):
                self.assertEqual(cap["main"](["--audit", str(path)]), 2)
            self.assertNotIn("sensitive", stream.getvalue())


if __name__ == "__main__":
    unittest.main()
