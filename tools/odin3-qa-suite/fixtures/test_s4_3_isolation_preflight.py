"""Synthetic preflight and mocked stage composition; never run ARM64/bwrap."""
import contextlib
import copy
import io
import json
import unittest
from unittest import mock

import s4_3_isolation_preflight as qa
import s4_3_network_rehearsal as loopback
import s4_3_product_fixtures as native

PINS = ["run", "--client", "/staged/client", "--client-sha256", "a"*64,
        "--depot", "/staged/depot", "--depot-sha256", "b"*64]


def call(argv):
    output = io.StringIO()
    with contextlib.redirect_stdout(output):
        code = qa.main(argv)
    return code, json.loads(output.getvalue())


def modeled_native():
    report = native.plan()
    report["fixture_status"] = "passed"
    report["artifacts"] = {"client_sha256": "a"*64, "depot_sha256": "b"*64}
    for row, tests in native.TESTS.items():
        report["rows"][row]["fixture_results"] = [
            {"test": name, "fixture_status": "passed", "exit": 0,
             "namespace_ids": {"mnt": 111, "net": 112, "pid": 113}} for _, name, _ in tests
        ]
    return report


class IsolationPreflightTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.loop_receipt = loopback.rehearse()

    def verify_product_not_run(self, report):
        self.assertEqual(report["device_qa"], "not_run")
        self.assertTrue(all(row["product_status"] == "not_run" for row in report["rows"].values()))

    def test_default_plan_has_no_effects(self):
        with mock.patch.object(native, "run", side_effect=AssertionError("launch")), \
                mock.patch.object(loopback, "rehearse", side_effect=AssertionError("socket")):
            code, report = call([])
        self.assertEqual(code, 0)
        self.assertEqual(report["preflight_result"], "not_run")
        self.verify_product_not_run(report)

    def test_local_transport_receipt_is_not_native_or_product_pass(self):
        with mock.patch.object(native, "run", side_effect=AssertionError("native launch")):
            code, report = call(["rehearse"])
        self.assertEqual(code, 0)
        self.assertEqual(report["preflight_result"], "synthetic_only_passed")
        self.assertEqual(report["native"]["fixture_status"], "not_run")
        self.verify_product_not_run(report)
        qa.verify_loopback(report["loopback"])

    def test_native_pins_and_stage_order(self):
        calls = []
        def simulate_native(*args):
            calls.append("native")
            self.assertEqual(args, ("/staged/client", "a"*64, "/staged/depot", "b"*64))
            return modeled_native()
        def simulate_loopback():
            calls.append("loopback")
            return self.loop_receipt
        with mock.patch.object(native, "run", side_effect=simulate_native), \
                mock.patch.object(loopback, "rehearse", side_effect=simulate_loopback):
            code, report = call(PINS)
        self.assertEqual(calls, ["native", "loopback"])
        self.assertEqual(code, 0)
        self.assertEqual(report["preflight_result"], "both_fixture_stages_passed")
        self.verify_product_not_run(report)

    def test_incomplete_pins_or_unavailable_native_never_runs_loopback(self):
        with mock.patch.object(native, "run", side_effect=native.Blocked("unavailable")) as runner, \
                mock.patch.object(loopback, "rehearse", side_effect=AssertionError("fallback")) as transport:
            for argv in (["run"], PINS[:-1] + ["wrong"], ["rehearse", "--client", "/staged/client"]):
                code, report = call(argv)
                self.assertEqual(code, 2)
                self.assertEqual(report["blocked_stage"], "arguments")
            runner.assert_not_called()
            code, report = call(PINS)
            self.assertEqual(code, 2)
            self.assertEqual(report["native"]["fixture_status"], "blocked")
            self.assertEqual(report["loopback"]["fixture_result"], "not_run")
            transport.assert_not_called()
            self.verify_product_not_run(report)

    def test_missing_or_changed_native_witness_stops_without_transport(self):
        for fault in ("pin", "test", "namespace", "product"):
            report = modeled_native()
            case = report["rows"]["L08.11"]["fixture_results"][0]
            if fault == "pin":
                report["artifacts"]["client_sha256"] = "0"*64
            elif fault == "test":
                report["rows"]["L08.11"]["fixture_results"].pop()
            elif fault == "namespace":
                case["namespace_ids"].pop("net")
            else:
                report["rows"]["L08.11"]["product_status"] = "passed"
            with self.subTest(fault=fault), mock.patch.object(native, "run", return_value=report), \
                    mock.patch.object(loopback, "rehearse") as transport:
                code, observed = call(PINS)
                self.assertEqual(code, 2)
                self.assertEqual(observed["blocked_stage"], "native")
                transport.assert_not_called()

    def test_bad_transport_phase_cut_control_or_rollback_never_passes(self):
        for fault in ("phase", "partial", "control", "state", "restore", "target",
                      "remote_hash", "no_save_witness", "invalid_hash"):
            report = copy.deepcopy(self.loop_receipt)
            trace = report["rows"]["G01c.06"]["fixture_evidence"]["fault_trace"]
            if fault == "phase":
                trace["phases"][2]["phase"] = "interrupted"
            elif fault == "partial":
                trace["phases"][1]["received_partial_bytes"] = 1
            elif fault == "control":
                trace["phases"][1]["controls"].pop("content")
            elif fault == "state":
                trace["phases"][1]["state_sha256"] = "0"*64
            elif fault == "restore":
                report["restore_receipt"]["restored"]["state.json"]["sha256"] = "0"*64
            elif fault == "target":
                trace["target"]["route"] = "/other"
            elif fault == "no_save_witness":
                report["rows"]["G01c.06"]["fixture_evidence"]["local_save_unchanged"] = False
            elif fault == "invalid_hash":
                trace["phases"][0]["state_sha256"] = "garbage"
                trace["phases"][1]["state_sha256"] = "garbage"
            else:
                trace["phases"][2]["recovered_complete_sha256"] = "0"*64
            with self.subTest(fault=fault), mock.patch.object(native, "run", return_value=modeled_native()), \
                    mock.patch.object(loopback, "rehearse", return_value=report):
                code, observed = call(PINS)
                self.assertEqual(code, 2)
                self.assertEqual(observed["blocked_stage"], "loopback")
                self.assertEqual(observed["native"]["fixture_status"], "passed")
                self.verify_product_not_run(observed)

    def test_loopback_exception_does_not_emit_raw_paths_or_mark_success(self):
        with mock.patch.object(loopback, "rehearse", side_effect=OSError("/private-data")):
            code, report = call(["rehearse"])
        self.assertEqual(code, 2)
        self.assertEqual(report["blocked_stage"], "loopback")
        self.assertNotIn("private-data", json.dumps(report))
        self.verify_product_not_run(report)


if __name__ == "__main__":
    unittest.main()
