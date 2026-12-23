"""Offline tests from annotated fixtures; nothing opens a plugin or a device."""
import contextlib
import io
import json
from pathlib import Path
import tempfile
import unittest

import permission_watch as watch


def clean_window():
    return {"expected_frames": 3, "segments": [[1, 1, "loading"], [2, 3, "page"]]}


def clean_evidence():
    return {"schema": 1, "source": "synthetic",
            "evidence_basis": "annotated_frames",
            "pages": {name: {"open": clean_window(), "reopen": clean_window()}
                      for name in watch.PAGE_IDS}}


FIXTURE = Path(__file__).with_name("fixtures") / "permission_watch_qa_dsh36.json"


class PermissionWatch(unittest.TestCase):
    def test_six_of_six_requires_both_loaded_windows(self):
        sample = clean_evidence()
        self.assertEqual(watch.evaluate(sample)["status"], "PASS")
        del sample["pages"]["Armada Store"]["reopen"]
        out = watch.evaluate(sample)
        self.assertEqual(out["status"], "UNKNOWN")
        self.assertEqual(out["pages_loaded_reopened_zero_gate"], 5)
        self.assertFalse(out["six_of_six_zero_gate"])

    def test_loading_alone_does_not_count_as_loaded(self):
        sample = clean_evidence()
        sample["pages"]["Vela"]["open"]["segments"] = [[1, 3, "loading"]]
        self.assertEqual(watch.evaluate(sample)["pages"]["Vela"]["status"], "UNKNOWN")

    def test_old_confirm_and_collection_distinct_consecutive_dedup(self):
        out = watch.classify_window({"expected_frames": 9, "segments": [
            [1, 2, "legacy_confirm"], [3, 3, "legacy_confirm"],
            [4, 4, "inline_notice"], [5, 6, "collection_access"],
            [7, 7, "page"], [8, 9, "collection_access"],
        ]})
        self.assertEqual(out["status"], "GATE_OBSERVED")
        self.assertEqual(out["observed_gate_episodes"], {
            "legacy_confirm": 1, "collection_access": 2,
        })
        self.assertEqual(out["frame_counts"]["inline_notice"], 1)

    def test_inline_notice_does_not_count_as_gate(self):
        sample = clean_evidence()
        sample["pages"]["Wine Cellar"]["open"]["segments"] = [[1, 3, "inline_notice"]]
        out = watch.evaluate(sample)
        self.assertEqual(out["status"], "PASS")
        self.assertEqual(out["observed_gates"], 0)

    def test_missing_middle_and_trailing_frames_are_unknown(self):
        for runs in ([[1, 1, "loading"], [3, 3, "page"]], [[1, 2, "page"]]):
            with self.subTest(runs=runs):
                out = watch.classify_window({"expected_frames": 3, "segments": runs})
                self.assertEqual(out["status"], "UNKNOWN")
                self.assertEqual(out["frame_counts"]["missing"], 1)

    def test_coinciding_frame_count_does_not_hide_unrecorded_interval(self):
        window = clean_window()
        window["gaps"] = ["recorder restarted"]
        self.assertEqual(watch.classify_window(window)["status"], "UNKNOWN")

    def test_unrecognized_operating_state_is_unknown(self):
        sample = clean_evidence()
        sample["pages"]["Vela"]["open"]["segments"] = [[1, 1, "unexpected"], [2, 3, "page"]]
        out = watch.evaluate(sample)
        self.assertEqual(out["status"], "UNKNOWN")
        self.assertEqual(out["pages"]["Vela"]["open"]["frame_counts"]["unknown"], 1)

    def test_overlap_and_bool_index_do_not_qualify(self):
        for runs in ([[1, 2, "page"], [2, 3, "page"]], [[True, 3, "page"]]):
            with self.subTest(runs=runs):
                out = watch.classify_window({"expected_frames": 3, "segments": runs})
                self.assertEqual(out["status"], "UNKNOWN")
                self.assertIn("invalid_or_overlapping_frame_range", out["issues"])

    def test_a_gap_does_not_prove_a_second_presentation(self):
        out = watch.classify_window({"expected_frames": 5, "segments": [
            [1, 2, "collection_access"], [4, 5, "collection_access"],
        ]})
        self.assertEqual(out["status"], "UNKNOWN")
        self.assertEqual(out["observed_gate_episodes"]["collection_access"], 1)

    def test_historical_dsh36_one_gate_58_frames_not_six_of_six(self):
        out = watch.evaluate(json.loads(FIXTURE.read_text(encoding="utf-8")))
        self.assertEqual((out["status"], out["pages_loaded_reopened_zero_gate"],
                          out["observed_gates"]), ("FAIL", 5, 1))
        self.assertEqual(out["legacy_template"], {"frames": 227, "suspect_frames": 0})
        self.assertFalse(out["six_of_six_zero_gate"])
        self.assertFalse(out["coverage_complete"])
        vela = out["pages"]["Vela"]
        self.assertEqual(vela["open"]["status"], "UNKNOWN")
        self.assertEqual(vela["open"]["frame_counts"]["collection_access"], 58)
        self.assertEqual(vela["reopen"]["status"], "SKIPPED_AFTER_GATE")
        self.assertTrue(out["pages"]["Wine Cellar"]["open"]["reviewed_inline_notice"])

    def test_cli_replay_and_no_overwrite(self):
        with tempfile.TemporaryDirectory() as temp:
            dest = Path(temp) / "replay.json"
            argv = [str(FIXTURE), "--out", str(dest)]
            self.assertEqual(watch.main(argv), 1)
            saved = dest.read_bytes()
            self.assertEqual(json.loads(saved)["observed_gates"], 1)
            with self.assertRaises(SystemExit) as error, contextlib.redirect_stderr(io.StringIO()):
                watch.main(argv)
            self.assertEqual(error.exception.code, 2)
            self.assertEqual(dest.read_bytes(), saved)

    def test_cli_duplicate_keys_return_unknown(self):
        with tempfile.TemporaryDirectory() as temp:
            bad = Path(temp) / "bad.json"
            bad.write_text('{"schema": 2, "schema": 1}', encoding="utf-8")
            with contextlib.redirect_stdout(io.StringIO()) as stdout:
                self.assertEqual(watch.main([str(bad)]), 2)
        self.assertIn("duplicate JSON key", json.loads(stdout.getvalue())["error"])


if __name__ == "__main__":
    unittest.main()
