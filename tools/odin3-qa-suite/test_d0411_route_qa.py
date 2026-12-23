import contextlib
import copy
import io
import json
import unittest
from unittest.mock import patch

import d0411_route_qa as qa

RUN = "d0411-fixture"


def fixture():
    frame_ids = "abcdef"
    frames = [
        {"run": RUN, "phase": phase, "source": "grim:DSI-1", "boot_sha256": "9" * 64,
         "begin_ns": 10 * i + 1, "end_ns": 10 * i + 2, "frame_sha256": frame_ids[i] * 64}
        for i, phase in enumerate(qa.STEPS)
    ]
    disk = {"package_sha256": "1" * 64, "neighbor_disk_sha256": "2" * 64,
            "neighbor_loader_sha256": "3" * 64, "saved_grants_sha256": "4" * 64,
            "transition": 5, "grant_epoch": 10, "loader_plugin_version": "1.0.0"}
    evidence = qa.template(RUN)
    evidence.update({
        "boot_sha256": frames[0]["boot_sha256"], "binary_sha256": "a" * 64, "commit": "b" * 40,
        "ui_trace_sha256": "c" * 64, "loader_trace_sha256": "d" * 64, "disk_trace_sha256": "e" * 64,
        "heartbeat_trace_sha256": "f" * 64,
        "ui_actions": [{"action": action, "at_ns": 10 * i + 5} for i, action in enumerate(qa.ACTIONS)],
        "baseline": disk, "cancelled": copy.deepcopy(disk),
        "cancel_writes": {"live_package": 0, "saved_grants": 0, "loader": 0},
        "reviewed_package_sha256": "7" * 64,
        "published_candidate": {"package_sha256": "7" * 64, "transition": 6, "grant_epoch": 11},
        "confirm_writes": {"reload_candidate": 1, "extra_loader_mutations": 0}, "native_result": "disk_restored",
        "stale_result_shown_before_refresh": False, "candidate_backend_failed": True,
        "refreshed": dict(disk, transition=7, grant_epoch=12, saved_grants_sha256="8" * 64),
        "restored_backend": {"package_sha256": "1" * 64, "process_identity_sha256": "b" * 64,
                             "heartbeat_samples_ns": [45, 49]},
    })
    return frames, evidence


class NativeEvidenceTests(unittest.TestCase):
    def test_dry_plan_and_blank_template_never_use_device(self):
        for args in (["plan"], ["template", RUN]):
            with patch.object(qa, "device_only", side_effect=AssertionError("live device touched")):
                out = io.StringIO()
                with contextlib.redirect_stdout(out):
                    self.assertEqual(qa.main(args), 0)
                self.assertIsInstance(json.loads(out.getvalue()), dict)

    def test_complete_observations_are_review_ready_not_a_pass(self):
        verified = qa.verify(RUN, *fixture())
        self.assertEqual(verified["verdict"], "REVIEW_READY")
        self.assertFalse(verified["pass"])

    def test_capture_requires_explicit_fixture(self):
        with patch.object(qa, "device_only", side_effect=AssertionError("live device touched")):
            with self.assertRaisesRegex(ValueError, "isolated-fixture"):
                qa.capture(RUN, "baseline", 2, False)

    def test_missing_frames_mixed_boot_and_bad_input_timing_rejected(self):
        for fault in ("missing", "boot", "timing", "wrong-action"):
            with self.subTest(fault=fault):
                frames, evidence = fixture()
                if fault == "missing":
                    frames.pop()
                elif fault == "boot":
                    frames[3]["boot_sha256"] = "0" * 64
                elif fault == "timing":
                    evidence["ui_actions"][3]["at_ns"] = frames[3]["begin_ns"]
                else:
                    evidence["ui_actions"][3]["action"] = "hover"
                with self.assertRaises(ValueError):
                    qa.verify(RUN, frames, evidence)

    def test_cancel_transient_write_is_not_noop_even_when_bytes_match(self):
        frames, evidence = fixture()
        evidence["cancel_writes"]["saved_grants"] = 1
        self.assertEqual(qa.verify(RUN, frames, evidence)["verdict"], "NO_GO")

    def test_late_stale_snapshot_or_replay_is_no_go(self):
        frames, evidence = fixture()
        evidence["stale_result_shown_before_refresh"] = True
        evidence["confirm_writes"]["reload_candidate"] = 2
        result = qa.verify(RUN, frames, evidence)
        self.assertEqual(result["verdict"], "NO_GO")
        self.assertEqual(len(result["problems"]), 2)

    def test_disk_receipt_without_fresh_code_health_is_not_ready(self):
        frames, evidence = fixture()
        evidence["restored_backend"]["heartbeat_samples_ns"] = [3, 6]
        self.assertEqual(qa.verify(RUN, frames, evidence)["verdict"], "NO_GO")
        evidence["restored_backend"] = None
        with self.assertRaises(ValueError):
            qa.verify(RUN, frames, evidence)

    def test_wrong_code_or_same_generation_fails_even_when_version_matches(self):
        frames, evidence = fixture()
        evidence["refreshed"]["package_sha256"] = "7" * 64
        evidence["refreshed"]["transition"] = 6
        self.assertEqual(len(qa.verify(RUN, frames, evidence)["problems"]), 2)

    def test_reviewed_digest_must_match_published_code(self):
        frames, evidence = fixture()
        evidence["reviewed_package_sha256"] = "5" * 64
        with self.assertRaisesRegex(ValueError, "reviewed candidate"):
            qa.verify(RUN, frames, evidence)


if __name__ == "__main__":
    unittest.main()
