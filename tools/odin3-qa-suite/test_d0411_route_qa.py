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
        "baseline_backend": {"package_sha256": "1" * 64, "process_identity_sha256": "a" * 64,
                             "started_ns": 0, "heartbeat_observed_ns": 2},
        "cancel_writes": {"live_package": 0, "saved_grants": 0, "loader": 0},
        "reviewed_package_sha256": "7" * 64,
        "published_candidate": {"package_sha256": "7" * 64, "transition": 6, "grant_epoch": 11,
                                "published_at_ns": 36},
        "confirm_writes": {"reload_candidate": 1, "extra_loader_mutations": 0,
                           "attempt_sha256": "c" * 64, "reload_at_ns": 37},
        "native_result": "disk_restored", "stale_result_shown_before_refresh": False,
        "candidate_failure": {"attempt_sha256": "c" * 64, "package_sha256": "7" * 64,
                              "transition": 6, "failed_at_ns": 38, "kind": "exited_before_ready"},
        "disk_restored_at_ns": 39,
        "refreshed": dict(disk, transition=7, grant_epoch=12, saved_grants_sha256="8" * 64),
        "restored_backend": {"package_sha256": "1" * 64, "process_identity_sha256": "b" * 64,
                             "disk_transition": 7, "started_ns": 40, "heartbeat_samples_ns": [45, 49]},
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
        self.assertEqual(len(qa.verify(RUN, frames, evidence)["problems"]), 3)

    def test_old_process_with_new_heartbeat_times_is_no_go(self):
        for change in ({"started_ns": 0}, {"process_identity_sha256": "a" * 64}):
            with self.subTest(change=change):
                frames, evidence = fixture()
                evidence["restored_backend"].update(change)
                result = qa.verify(RUN, frames, evidence)
                self.assertEqual(result["verdict"], "NO_GO")
                self.assertIn("distinct restored instance", result["problems"][0])

    def test_wrong_baseline_or_restored_disk_generation_is_no_go(self):
        frames, evidence = fixture()
        evidence["baseline_backend"]["package_sha256"] = "7" * 64
        evidence["restored_backend"]["disk_transition"] = 6
        result = qa.verify(RUN, frames, evidence)
        self.assertEqual(result["verdict"], "NO_GO")
        self.assertEqual(len(result["problems"]), 2)

    def test_candidate_failure_must_match_the_single_reload_and_terminal_kind(self):
        changes = ({"attempt_sha256": "0" * 64}, {"package_sha256": "b" * 64},
                   {"transition": 5}, {"kind": "ack_only"}, {"kind": "timeout"})
        for change in changes:
            with self.subTest(change=change):
                frames, evidence = fixture()
                evidence["candidate_failure"].update(change)
                result = qa.verify(RUN, frames, evidence)
                self.assertEqual(result["verdict"], "NO_GO")
                self.assertIn("failure tied", result["problems"][0])

    def test_failure_before_reload_or_restore_after_outcome_is_no_go(self):
        frames, evidence = fixture()
        evidence["candidate_failure"]["failed_at_ns"] = 37
        self.assertEqual(qa.verify(RUN, frames, evidence)["verdict"], "NO_GO")
        frames, evidence = fixture()
        evidence["disk_restored_at_ns"] = frames[-2]["end_ns"]
        self.assertEqual(qa.verify(RUN, frames, evidence)["verdict"], "NO_GO")

    def test_legacy_or_missing_start_witness_is_unknown(self):
        for missing in ("schema", "start", "terminal"):
            with self.subTest(missing=missing):
                frames, evidence = fixture()
                if missing == "schema":
                    evidence["schema"] = 1
                    evidence["candidate_backend_failed"] = True
                elif missing == "start":
                    evidence["restored_backend"]["started_ns"] = None
                else:
                    evidence["candidate_failure"]["kind"] = None
                with patch.object(qa, "check", side_effect=lambda run: qa.verify(run, frames, evidence)):
                    out = io.StringIO()
                    with contextlib.redirect_stdout(out):
                        self.assertEqual(qa.main(["check", RUN]), 2)
                    self.assertEqual(json.loads(out.getvalue())["verdict"], "UNKNOWN")

    def test_reviewed_digest_must_match_published_code(self):
        frames, evidence = fixture()
        evidence["reviewed_package_sha256"] = "5" * 64
        with self.assertRaisesRegex(ValueError, "reviewed candidate"):
            qa.verify(RUN, frames, evidence)

    @staticmethod
    def telemetry_fixture():
        def entry(route, notice, *, op=None, connected=True, reconcile=False,
                  inconsistent=0, quarantined=0, backend_verified=False, synced=False):
            return {
                "open": True, "route": route, "notice": notice,
                "stage_operation": op, "stage_synced": synced,
                "pending_upgrade_reconcile": reconcile, "refresh_error": None,
                "loader_health": {
                    "connected": connected,
                    "loader_version": "v3.3.1" if connected else None,
                    "version_supported": connected,
                    "total_plugins": 2 if connected else 0,
                    "enabled_plugins": 2 if connected else 0,
                    "disabled_plugins": 0, "hidden_plugins": 0,
                    "inconsistent_count": inconsistent,
                    "quarantined_count": quarantined,
                    "backend_health_verified": backend_verified,
                },
            }
        return {
            "baseline": entry("catalog_list", "ready"),
            "review-cancel": entry("stage_review", "ready", op="upgrade"),
            "cancelled": entry("plugin_detail", "ready"),
            "review-confirm": entry("stage_review", "ready", op="upgrade"),
            "outcome": entry("catalog_list", "disk_restored", connected=False, reconcile=True, quarantined=1),
            "refreshed": entry("catalog_list", "disk_restored", connected=True, reconcile=True, quarantined=1),
        }

    def test_management_telemetry_valid_stays_review_ready_not_pass(self):
        frames, evidence = fixture()
        evidence["management_telemetry"] = self.telemetry_fixture()
        result = qa.verify(RUN, frames, evidence)
        self.assertEqual(result["verdict"], "REVIEW_READY")
        self.assertFalse(result["pass"])

    def test_management_telemetry_rejects_false_backend_health_and_inconsistency(self):
        cases = (
            ("refreshed", {"loader_health": {"backend_health_verified": True}}, "backend_health_verified"),
            ("refreshed", {"loader_health": {"inconsistent_count": 1}}, "clean read-only Loader"),
            ("baseline", {"route": "plugin_detail"}, "baseline management telemetry"),
            ("review-cancel", {"stage_operation": "rollback"}, "review-cancel telemetry"),
            ("cancelled", {"pending_upgrade_reconcile": True}, "cancelled management telemetry"),
            ("outcome", {"notice": "backend_unknown"}, "outcome management telemetry"),
        )
        for phase, patch_dict, expected_text in cases:
            with self.subTest(phase=phase, patch=patch_dict):
                frames, evidence = fixture()
                tel = self.telemetry_fixture()
                for key, val in patch_dict.items():
                    if key == "loader_health":
                        tel[phase]["loader_health"].update(val)
                    else:
                        tel[phase][key] = val
                evidence["management_telemetry"] = tel
                result = qa.verify(RUN, frames, evidence)
                self.assertEqual(result["verdict"], "NO_GO")
                self.assertTrue(any(expected_text in p for p in result["problems"]), result["problems"])

    def test_management_telemetry_malformed_is_unknown(self):
        frames, evidence = fixture()
        tel = self.telemetry_fixture()
        del tel["refreshed"]
        evidence["management_telemetry"] = tel
        with self.assertRaisesRegex(ValueError, "management_telemetry"):
            qa.verify(RUN, frames, evidence)


if __name__ == "__main__":
    unittest.main()
