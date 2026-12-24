"""Synthetic parent/child barrier and fail-closed receipt tests."""
import contextlib
import copy
import io
import json
import os
import unittest
from unittest import mock

import s4_3_independent_witness as witness
import s4_3_network_rehearsal as loopback

ROW = "L08.11"
MODE = "run"
NONCE = "1"*32
PID = os.getpid() + 1


class IndependentWitnessTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.receipt = loopback.rehearse((ROW,))
        cls.event = {"row": ROW, "mode": MODE, "nonce": NONCE, "pid": PID,
                     "observation": cls.receipt["rows"][ROW]["fixture_evidence"]["fault_trace"]["phases"][1]}

    def test_plan_no_listener_or_process(self):
        with mock.patch.object(loopback, "LocalService", side_effect=AssertionError("listener")), \
                mock.patch.object(witness.subprocess, "Popen", side_effect=AssertionError("process")):
            self.assertEqual(witness.plan()["witness_result"], "not_run")
            with self.assertRaises(Exception):
                witness.command("bad", NONCE, MODE)

    def test_actual_independent_control_during_held_fault_in_all_six_cases(self):
        report, rc = witness.run()
        self.assertEqual(rc, 0)
        self.assertEqual(report["witness_result"], "independent_loopback_witness_passed")
        self.assertEqual(report["external_management_status"], "not_run")
        self.assertEqual(report["native_status"], "not_run")
        self.assertEqual(report["device_qa"], "not_run")
        ids = set()
        self.assertEqual(len(report["cases"]), 6)
        for entry in report["cases"]:
            self.assertEqual(entry["product_status"], "not_run")
            self.assertEqual(entry["fixture_status"], "passed")
            evidence = entry["parent_loopback_witness"]
            self.assertEqual(evidence["checkpoints_sha256"], dict.fromkeys(("before", "during", "after"), witness.PARENT_CONTROL))
            self.assertEqual(evidence["control_history"], [["/control", "full"]] * 3)
            self.assertEqual(evidence["worker_exit"], 0)
            self.assertEqual(evidence["held_fault_event_sha256"], evidence["receipt"]["witness_event_sha256"])
            ids.add(evidence["receipt"]["fixture_run_id"])
        self.assertEqual(len(ids), 6)

    def test_stale_or_wrong_boundary_rejected(self):
        record = self.event
        self.assertEqual(witness.validate_boundary(witness.encoded(record), ROW, NONCE, MODE, PID), record)
        for changes in ({"row": "G01c.06"}, {"mode": "abort"}, {"nonce": "2"*32}, {"pid": os.getpid()},
                        {"observation": {**record["observation"], "received_partial_bytes": 0}},
                        {"observation": {**record["observation"], "phase": "recovered"}}):
            with self.subTest(changes=changes), self.assertRaises(Exception):
                witness.validate_boundary(witness.encoded({**record, **changes}), ROW, NONCE, MODE, PID)

    def test_final_must_correlate_exact_fault_event(self):
        receipt = copy.deepcopy(self.receipt)
        event = self.event
        event_digest = witness.digest(witness.encoded(event))
        receipt["witness_event_sha256"] = event_digest
        envelope = {"row": ROW, "mode": MODE, "worker_nonce": NONCE, "worker_pid": PID, "receipt": receipt}
        self.assertEqual(witness.verify_followthrough(witness.encoded(envelope), ROW,NONCE,MODE,PID,event,event_digest), receipt)
        receipt["witness_event_sha256"] = "0"*64
        with self.assertRaises(Exception):
            witness.verify_followthrough(witness.encoded(envelope),ROW,NONCE,MODE,PID,event,event_digest)

    def test_fault_callback_occurs_inside_active_fault_and_requires_ack_return(self):
        probes = []
        original = loopback.LocalService
        services = []
        def factory(name):
            obj = original(name)
            services.append(obj)
            return obj
        def observe(row, phase):
            self.assertEqual(row, ROW)
            self.assertEqual(phase["phase"], "interrupted")
            self.assertEqual(services[0].fault_snapshot(), {"/chunks/b": "cut"})
            probes.append(phase)
        with mock.patch.object(loopback, "LocalService", side_effect=factory):
            loopback.rehearse((ROW,), fault_observer=observe)
        self.assertEqual(len(probes), 1)
        self.assertTrue(all(service.server is None for service in services))

    def test_wrong_ack_exits_while_held_fault_restores_fixture(self):
        import io
        from types import SimpleNamespace
        # Real private loopback scenario reaches its held event; the stale
        # acknowledgement must fail before normal publication and restore.
        bad_ack = witness.encoded(witness.ack(NONCE, "0"*64, witness.PARENT_CONTROL))
        output = io.BytesIO()
        with mock.patch.object(witness.sys, "stdin", SimpleNamespace(buffer=io.BytesIO(bad_ack))), \
                mock.patch.object(witness.sys, "stdout", SimpleNamespace(buffer=output)):
            self.assertEqual(witness.worker_main([ROW, NONCE, MODE]), 2)
        lines = output.getvalue().splitlines(keepends=True)
        self.assertEqual(len(lines), 1)  # Held-fault event only; no success receipt.
        event = witness.decode_event(lines[0])
        self.assertEqual(event["observation"]["phase"], "interrupted")
        witness.matrix.require_no_leftover()

    def test_failed_barrier_prefers_eof_and_only_kills_on_bounded_timeout(self):
        child = mock.MagicMock()
        reader = mock.MagicMock()
        reader.is_alive.return_value = False
        witness.close_failed_barrier(child, reader)
        child.communicate.assert_called_once_with(timeout=3)
        child.kill.assert_not_called()
        child.reset_mock()
        child.communicate.side_effect = witness.subprocess.TimeoutExpired("owned worker", 3)
        child.poll.return_value = None
        witness.close_failed_barrier(child, reader)
        child.kill.assert_called_once_with()
        child.wait.assert_called_once_with(timeout=3)

    def test_failure_stops_remaining_cases_without_product_promotion(self):
        with mock.patch.object(witness, "run_case", side_effect=RuntimeError("failed")) as run:
            report, rc = witness.run()
        self.assertEqual(rc, 2)
        self.assertEqual(run.call_count, 1)
        self.assertEqual(report["cases"][0]["cleanup"], "unproven")
        self.assertTrue(all(case["fixture_status"] == "not_run" for case in report["cases"][1:]))
        self.assertTrue(all(case["product_status"] == "not_run" for case in report["cases"]))


class ScopedWitnessTests(unittest.TestCase):
    def test_cli_runs_only_the_selected_fixed_case_and_cannot_claim_matrix(self):
        evidence = {"receipt": {"fixture_run_id": "0" * 32, "fixture_cleanup": "verified"}}
        for mode, row in witness.CASES:
            with self.subTest(mode=mode, row=row):
                out = io.StringIO()
                with mock.patch.object(witness, "run_case", return_value=evidence) as worker, \
                        mock.patch.object(witness.matrix, "require_no_leftover") as leftover, \
                        contextlib.redirect_stdout(out):
                    self.assertEqual(witness.main(["run-one", "--row", row, "--mode", mode]), 0)
                worker.assert_called_once_with(mode, row)
                self.assertEqual(leftover.call_count, 2)
                report = json.loads(out.getvalue())
                self.assertEqual(report["schema"], "agy.s4-3.scoped-independent-witness.v1")
                self.assertEqual(report["witness_result"], "scoped_independent_loopback_witness_passed")
                self.assertEqual(report["selection"], {"row": row, "mode": mode})
                self.assertEqual(len(report["cases"]), 6)
                for entry in report["cases"]:
                    chosen = (entry["mode"], entry["row"]) == (mode, row)
                    self.assertEqual(entry["fixture_status"], "passed" if chosen else "not_run")
                    self.assertEqual(entry["product_status"], "not_run")
                for field in ("native_status", "external_management_status", "device_qa"):
                    self.assertEqual(report[field], "not_run")

    def test_full_run_keeps_the_existing_six_case_gate(self):
        evidence = [{"receipt": {"fixture_run_id": f"{i:032x}", "fixture_cleanup": "verified"}}
                    for i in range(len(witness.CASES))]
        with mock.patch.object(witness, "run_case", side_effect=evidence) as worker, \
                mock.patch.object(witness.matrix, "require_no_leftover"):
            report, rc = witness.run()
        self.assertEqual(rc, 0)
        self.assertEqual(worker.call_args_list, [mock.call(mode, row) for mode, row in witness.CASES])
        self.assertEqual(report["schema"], "agy.s4-3.independent-witness.v1")
        self.assertEqual(report["witness_result"], "independent_loopback_witness_passed")

    def test_cli_rejects_invalid_selections_without_worker_or_filesystem_preflight(self):
        for args in (["run-one"], ["run-one", "--row", ROW], ["run-one", "--mode", MODE],
                     ["run-one", "--row", "other", "--mode", MODE],
                     ["run-one", "--row", ROW, "--mode", "other"],
                     ["plan", "--row", ROW], ["run", "--mode", MODE],
                     ["run-one", "--r", ROW, "--mode", MODE]):
            with self.subTest(args=args), mock.patch.object(witness, "run") as run, \
                    contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as error:
                witness.main(args)
            self.assertEqual(error.exception.code, 2)
            run.assert_not_called()

    def test_scoped_failure_leaves_all_other_cases_unrun(self):
        with mock.patch.object(witness.matrix, "require_no_leftover"), \
                mock.patch.object(witness, "run_case", side_effect=RuntimeError("failed")) as worker:
            report, rc = witness.run(selection=("abort", "G01c.06"))
        self.assertEqual(rc, 2)
        worker.assert_called_once_with("abort", "G01c.06")
        self.assertEqual(report["witness_result"], "blocked")
        self.assertEqual([x["fixture_status"] for x in report["cases"]].count("not_run"), 5)
        blocked = next(x for x in report["cases"] if (x["mode"], x["row"]) == ("abort", "G01c.06"))
        self.assertEqual(blocked["fixture_status"], "blocked")
        self.assertEqual(blocked["cleanup"], "unproven")


if __name__ == "__main__":
    unittest.main()
