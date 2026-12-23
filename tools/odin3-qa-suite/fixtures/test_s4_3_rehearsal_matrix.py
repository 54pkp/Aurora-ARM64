"""Matrix boundary tests; real child calls only reviewed synthetic loopback code."""
import copy
import json
import os
import subprocess
import unittest
from unittest import mock

import s4_3_rehearsal_matrix as matrix
import s4_3_network_rehearsal as loopback
from s4_3_isolation_preflight import verify_loopback

ROW = matrix.CASE_IDS[0]
NONCE = "a"*32
PID = os.getpid()+1


class MatrixTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.receipts = {row: loopback.rehearse((row,)) for row in matrix.CASE_IDS}

    def test_plan_and_invalid_case_do_not_launch(self):
        with mock.patch.object(matrix.subprocess, "Popen", side_effect=AssertionError("launch")), \
                mock.patch.object(loopback, "FixtureGate", side_effect=AssertionError("fixture")):
            self.assertEqual(matrix.plan()["matrix_result"], "not_run")
            with self.assertRaises(Exception):
                matrix.command("https://example.invalid", NONCE)
            with self.assertRaises(Exception):
                loopback.rehearse(("unknown",))

    def test_actual_workers_all_three_cases(self):
        report, rc = matrix.run()
        self.assertEqual(rc, 0)
        self.assertEqual(report["matrix_result"], "synthetic_workers_passed")
        self.assertEqual(report["native_status"], "not_run")
        self.assertEqual(report["device_qa"], "not_run")
        ids = set()
        for row, entry in report["rows"].items():
            self.assertEqual(entry["worker_status"], "completed")
            self.assertEqual(entry["product_status"], "not_run")
            self.assertIs(entry["worker_identity_verified"], True)
            self.assertEqual(entry["worker_exit"], 0)
            verify_loopback(entry["receipt"], (row,))
            ids.add(entry["receipt"]["fixture_run_id"])
        self.assertEqual(len(ids), 3)

    def test_exact_fixed_worker_command(self):
        cmd = matrix.command(ROW, NONCE)
        self.assertEqual(cmd[1:6], ["-I", "-S", "-B", "-c", matrix.BOOTSTRAP])
        self.assertEqual(cmd[-2:], [ROW, NONCE])
        with self.assertRaises(Exception):
            matrix.command(ROW, "shell && bad")

    def test_worker_receipt_binding_and_replay(self):
        record = {"row": ROW, "worker_nonce": NONCE, "worker_pid": PID, "receipt": self.receipts[ROW]}
        encode = lambda value: json.dumps(value).encode()
        self.assertEqual(matrix.validate_worker(encode(record), ROW, NONCE, PID), self.receipts[ROW])
        for bad in (dict(record, worker_pid=os.getpid()), dict(record, row=matrix.CASE_IDS[1]),
                    dict(record, worker_nonce="b"*32), dict(record, receipt=self.receipts[matrix.CASE_IDS[1]]),
                    dict(record, extra=True)):
            with self.assertRaises(Exception):
                matrix.validate_worker(encode(bad), ROW, NONCE, PID)
        for invalid in (b"", b"{" * (matrix.RECEIPT_LIMIT+1), b'{"row": "wrong", "row": "'+ROW.encode()+b'"}'):
            with self.assertRaises(Exception):
                matrix.validate_worker(invalid, ROW, NONCE, PID)

    def test_wrong_or_missing_actual_request_history_rejected(self):
        for fault in ("extra", "mode", "missing"):
            receipt = copy.deepcopy(self.receipts[ROW])
            records = receipt["rows"][ROW]["fixture_evidence"]["request_history"]
            if fault == "extra":
                records["cloud"].append(["/status", "full"])
            elif fault == "mode":
                records["content"][2][1] = "full"
            else:
                records.pop("content")
            with self.assertRaises(Exception):
                verify_loopback(receipt, (ROW,))

    def test_failure_preserves_previous_not_run_stops_new_worker(self):
        with mock.patch.object(matrix, "run_worker",
                               side_effect=[self.receipts[ROW], RuntimeError("unverified")]) as worker:
            report, rc = matrix.run()
        self.assertEqual(rc, 2)
        self.assertEqual(worker.call_count, 2)
        self.assertEqual(report["rows"][ROW]["worker_status"], "completed")
        self.assertEqual(report["rows"][matrix.CASE_IDS[1]]["cleanup"], "unproven")
        self.assertEqual(report["rows"][matrix.CASE_IDS[2]]["worker_status"], "not_run")
        self.assertTrue(all(row["product_status"] == "not_run" for row in report["rows"].values()))

    def test_existing_unverified_fixture_blocks_before_worker_and_after_receipt(self):
        from types import SimpleNamespace
        leftover = SimpleNamespace(name="agy-test-run-unknown")
        for snapshots, calls in (([[leftover]], 0), ([[], [leftover]], 1)):
            with self.subTest(calls=calls), mock.patch.object(matrix, "DIR") as parent, \
                    mock.patch.object(matrix, "run_worker", return_value=self.receipts[ROW]) as worker:
                parent.iterdir.side_effect = snapshots
                report, rc = matrix.run()
                self.assertEqual(rc, 2)
                self.assertEqual(worker.call_count, calls)
                row = report["rows"][ROW]
                self.assertEqual(row["blocked_reason"], "unverified fixture root remains")
                self.assertEqual(row["cleanup"], "unproven")
                self.assertNotIn("receipt", row)
                self.assertEqual(report["rows"][matrix.CASE_IDS[1]]["worker_status"], "not_run")

    def test_timeout_kills_only_owned_worker_and_never_admits_receipt(self):
        child = mock.MagicMock()
        child.__enter__.return_value = child
        child.communicate.side_effect = [subprocess.TimeoutExpired("owned", 30), (b"", b"")]
        with mock.patch.object(matrix.subprocess, "Popen", return_value=child) as launch:
            with self.assertRaisesRegex(RuntimeError, "owned worker timeout"):
                matrix.run_worker(ROW)
        child.kill.assert_called_once_with()
        self.assertEqual(child.communicate.call_count, 2)
        self.assertEqual(launch.call_args.kwargs["shell"], False)
        self.assertEqual(launch.call_args.kwargs["close_fds"], True)


if __name__ == "__main__":
    unittest.main()
