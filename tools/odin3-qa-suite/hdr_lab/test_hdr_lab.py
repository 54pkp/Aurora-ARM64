"""Synthetic, no device access; fixture consistency is not HDR acceptance."""

from contextlib import redirect_stdout
from io import StringIO
import json
import unittest
from unittest.mock import patch

import hdr_lab


def record(scope="fixture"):
    data = hdr_lab.template()
    data["scope"] = scope
    data["offline"].update(
        base_commit="a" * 40, candidate_commit="b" * 40, evidence_sha256="c" * 64,
        current_takeover_reviewed=True, offline_checks_clean=True, restore_procedure_reviewed=True,
    )
    data["controlled_trial"].update(
        operator_approval_ref="fixture-approval", rollback_evidence_sha256="d" * 64,
        rollback_confirmed=True,
    )
    prefix = None
    for i, name in enumerate(hdr_lab.PHASES):
        item = data[name]
        sample = name + "_window"
        item.update(captured_ns=(i + 1) * 100, window_id=sample,
                    boot_sha256="b" * 64, compositor_sha256="c" * 64,
                    blank_frame_observed=False)
        item["output"].update(
            connector="DSI-1", active=True, mode_hz=120,
            stable_state_sha256=("f" if name == "trial" else "a") * 64,
        )
        item["dri"].update(window_id=sample, evidence_sha256="e" * 64, crtc_id=257, primary_plane_id=47)
        item["scanout"].update(window_id=sample, source_scope=scope, evidence_sha256="f" * 64,
                               result="primary-aligned")
        item["backlight"].update(requested=10, actual=11 if name == "trial" else 10, maximum=255)
        capture = str(i + 1) * 64
        item["journal"].update(capture_sha256=capture, basis_sha256="f" * 64, complete=True,
                               counts={"dpu": 4, "lut": 2, "enc35": 1})
        if prefix is not None:
            item["journal"]["verified_prefix_sha256"] = prefix
        prefix = capture
    data["trial"]["hdr"].update(
        target_nits=650, path_result="plane-lut-consistent", binding_report_sha256="f" * 64,
        measurement_window_id="trial_window", photometer_evidence_sha256="a" * 64,
        peak_cd_m2=655.0, uncertainty_cd_m2=5.0,
    )
    return data


class HdrLabTests(unittest.TestCase):
    def test_plan_is_staged_and_template_unknown(self):
        plan = hdr_lab.plan()
        self.assertEqual([row["name"] for row in plan["stages"]],
                         ["offline", "read-only baseline", "controlled device test"])
        report, code = hdr_lab.review(hdr_lab.template())
        self.assertEqual((report["status"], code), ("BLOCKED", 2))
        self.assertIn("trial.hdr.peak_cd_m2", report["unverified_fields"])
        self.assertIsNone(report["error_deltas"]["baseline_to_trial"]["dpu"])
        self.assertFalse(report["device_actions_performed"])

    def test_fixture_not_promoted_and_historical_counts_not_errors(self):
        report, code = hdr_lab.review(record())
        self.assertEqual((report["status"], code), ("FIXTURE_ONLY", 2))
        self.assertEqual(report["error_deltas"]["baseline_to_trial"],
                         {"dpu": 0, "lut": 0, "enc35": 0})
        self.assertEqual(report["error_deltas"]["trial_to_restored"],
                         {"dpu": 0, "lut": 0, "enc35": 0})

    def test_structurally_complete_panel_only_goes_to_manual_review(self):
        report, code = hdr_lab.review(record("panel"))
        self.assertEqual((report["status"], code), ("MANUAL_REVIEW_REQUIRED", 0))
        self.assertEqual(report["device_acceptance"], "not_verified")
        self.assertEqual(report["measured_lower_cd_m2"], 650)

    def test_instrument_is_required_not_configuration(self):
        data = record("panel")
        data["trial"]["hdr"]["peak_cd_m2"] = None
        report, code = hdr_lab.review(data)
        self.assertEqual((report["status"], code), ("BLOCKED", 2))
        self.assertIn("trial.hdr.peak_cd_m2", report["unverified_fields"])
        self.assertIsNone(report["measured_lower_cd_m2"])

    def test_optical_uncertainty_cannot_be_ignored(self):
        data = record("panel")
        data["trial"]["hdr"]["peak_cd_m2"] = 654.9
        report, code = hdr_lab.review(data)
        self.assertEqual((report["status"], code), ("STOP", 1))
        self.assertIn("trial.measured_lower_bound_below_650", report["stop_reasons"])

    def test_mismatched_windows_or_offline_fixture_cannot_supply_panel_evidence(self):
        for group, key, value, expected in (
            ("dri", "window_id", "old", "trial.dri_wrong_window"),
            ("scanout", "window_id", "other", "trial.scanout_wrong_window"),
            ("scanout", "source_scope", "fixture", "trial.scanout_scope_mismatch"),
            ("hdr", "measurement_window_id", "other", "trial.photometer_wrong_window"),
            ("hdr", "binding_report_sha256", "a" * 64, "trial.lut_and_scanout_reports_differ"),
        ):
            with self.subTest(group=group, key=key):
                data = record("panel")
                data["trial"][group][key] = value
                report, code = hdr_lab.review(data)
                self.assertEqual((report["status"], code), ("BLOCKED", 2))
                self.assertIn(expected, report["evidence_gaps"])

    def test_each_new_error_and_counter_reset_stops(self):
        for key in hdr_lab.ERRORS:
            for delta in (-1, 1):
                with self.subTest(key=key, delta=delta):
                    data = record()
                    data["trial"]["journal"]["counts"][key] += delta
                    data["restored"]["journal"]["counts"][key] += delta
                    report, code = hdr_lab.review(data)
                    self.assertEqual((report["status"], code), ("STOP", 1))
                    self.assertEqual(report["error_deltas"]["baseline_to_trial"][key], delta)

    def test_hard_gate_retains_errors_during_restore(self):
        data = record()
        data["restored"]["journal"]["counts"]["enc35"] += 1
        report, code = hdr_lab.review(data)
        self.assertEqual((report["status"], code), ("STOP", 1))
        self.assertIn("trial_to_restored.enc35_new_error", report["stop_reasons"])

    def test_prefix_or_basis_mismatch_and_partial_journal_are_unknown(self):
        for key, value in (("verified_prefix_sha256", "c" * 64), ("complete", False),
                           ("basis_sha256", "c" * 64)):
            with self.subTest(key=key):
                data = record()
                data["trial"]["journal"][key] = value
                report, code = hdr_lab.review(data)
                self.assertEqual((report["status"], code), ("BLOCKED", 2))
                self.assertIn("baseline_to_trial.journal_continuity_unproven", report["evidence_gaps"])
                self.assertIsNone(report["error_deltas"]["baseline_to_trial"]["enc35"])

    def test_reboot_compositor_replacement_and_nonmonotonic_are_stop(self):
        for key, value in (("boot_sha256", "d" * 64), ("compositor_sha256", "e" * 64), ("captured_ns", 100)):
            with self.subTest(key=key):
                data = record()
                data["trial"][key] = value
                report, code = hdr_lab.review(data)
                self.assertEqual((report["status"], code), ("STOP", 1))

    def test_rollback_drift_is_stop(self):
        for group, key, value in (("backlight", "actual", 20), ("backlight", "requested", 20),
                                  ("output", "stable_state_sha256", "b" * 64)):
            with self.subTest(group=group, key=key):
                data = record()
                data["restored"][group][key] = value
                report, code = hdr_lab.review(data)
                self.assertEqual((report["status"], code), ("STOP", 1))

    def test_mode_scanout_and_blank_frame_hard_stops(self):
        for group, key, value in (
            ("output", "mode_hz", 60), ("output", "connector", "other"),
            ("scanout", "result", "composited"), ("dri", "primary_plane_id", None),
            (None, "blank_frame_observed", True),
        ):
            with self.subTest(group=group, key=key):
                data = record()
                target = data["trial"][group] if group is not None else data["trial"]
                target[key] = value
                report, code = hdr_lab.review(data)
                self.assertEqual((report["status"], code), ("BLOCKED", 2) if value is None else ("STOP", 1))

    def test_strict_evidence_parser(self):
        schema = hdr_lab.SCHEMA
        for raw in (b"\xff", b"[]", b"{}", b"x" * (hdr_lab.MAX_BYTES + 1),
                    ('{"schema":"%s","scope":"a","scope":"b"}' % schema).encode(),
                    ('{"schema":"%s","value":NaN}' % schema).encode(),
                    ('{"schema":"%s","value":999999999999999999999}' % schema).encode()):
            with self.subTest(data=raw[:30]), self.assertRaises(hdr_lab.EvidenceError):
                hdr_lab.parse(raw)
        evidence = hdr_lab.parse(json.dumps(record("panel")).encode("utf-8"))
        evidence["trial"]["journal"]["counts"]["dpu"] = True
        with self.assertRaises(hdr_lab.EvidenceError):
            hdr_lab.review(evidence)

    def test_cli_status_and_no_file_write(self):
        output = StringIO()
        with patch.object(hdr_lab, "read_saved", return_value=record()), redirect_stdout(output):
            code = hdr_lab.main(["validate", "fixture"])
        self.assertEqual((json.loads(output.getvalue())["status"], code), ("FIXTURE_ONLY", 2))

    def test_explicit_unc_is_refused_before_resolution(self):
        with patch.object(hdr_lab, "Path") as resolver:
            with self.assertRaises(hdr_lab.EvidenceError):
                hdr_lab.read_saved(r"\\server\share\evidence.json")
            resolver.assert_not_called()


if __name__ == "__main__":
    unittest.main()
