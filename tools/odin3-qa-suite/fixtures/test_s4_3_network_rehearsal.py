"""Only loopback/synthetic state; never start Aurora or contact Steam."""
import contextlib
import io
import json
import socket
import unittest
from unittest import mock

import s4_3_network_rehearsal as s4
from fixture_gate import FixtureGate


class ScopedNetworkTests(unittest.TestCase):
    def test_plan_does_not_open_socket_or_fixture(self):
        with mock.patch("socket.socket", side_effect=AssertionError("socket")), \
                mock.patch.object(s4, "FixtureGate", side_effect=AssertionError("fixture")):
            output = io.StringIO()
            with contextlib.redirect_stdout(output):
                self.assertEqual(s4.main([]), 0)
        report = json.loads(output.getvalue())
        self.assertEqual(report["device_qa"], "not_run")
        self.assertEqual(report["fixture_result"], "not_run")
        self.assertEqual(set(report["rows"]), {"L08.11", "L11.08", "G01c.06"})

    def test_all_three_fixture_boundaries_and_cleanup(self):
        # Literal IPv4 only; the rehearsal must not even ask a resolver.
        with mock.patch("socket.getaddrinfo", side_effect=AssertionError("DNS")), \
                mock.patch("socket.gethostbyaddr", side_effect=AssertionError("reverse DNS")), \
                mock.patch("socket.gethostbyname", side_effect=AssertionError("DNS")), \
                mock.patch("socket.getfqdn", side_effect=AssertionError("DNS")):
            report = s4.rehearse()
        self.assertEqual(report["fixture_result"], "passed")
        self.assertEqual(report["fixture_cleanup"], "baseline_verified_and_root_removed")
        self.assertEqual(report["device_qa"], "not_run")
        for details in report["rows"].values():
            self.assertEqual(details["product_status"], "not_run")
        evidence = report["rows"]["L08.11"]["fixture_evidence"]
        self.assertEqual(evidence["committed_before_fault"], 1)
        self.assertTrue(evidence["verified_prefix_requested_once"])
        self.assertEqual(evidence["whole_sha256"], s4.sha(b"".join(s4.CHUNKS.values())))
        evidence = report["rows"]["L11.08"]["fixture_evidence"]
        self.assertEqual(evidence["before_revision"], 1)
        self.assertEqual(evidence["after_revision"], 2)
        self.assertNotEqual(evidence["old_sha256"], evidence["new_sha256"])
        self.assertTrue(evidence["old_retained_on_failure"])
        evidence = report["rows"]["G01c.06"]["fixture_evidence"]
        self.assertTrue(evidence["content_service_alive_during_cloud_fault"])
        self.assertTrue(evidence["local_save_unchanged"])

    def test_cut_is_reversed_even_on_exception(self):
        with s4.LocalService("content") as service:
            with self.assertRaisesRegex(ValueError, "simulated exception"):
                with service.fault("/chunks/a", "cut"):
                    with self.assertRaises(s4.TransportLost) as failure:
                        service.fetch("/chunks/a")
                    self.assertEqual(failure.exception.partial_size, len(s4.CHUNKS["/chunks/a"]) // 2)
                    raise ValueError("simulated exception")
            self.assertEqual(service.fetch("/chunks/a"), s4.CHUNKS["/chunks/a"])
        self.assertIsNone(service.server)

    def test_cloud_disconnect_only_targets_one_route(self):
        with s4.LocalService("content") as content, s4.LocalService("cloud") as cloud:
            self.assertEqual(content.server.server_address[0], "127.0.0.1")
            self.assertEqual(cloud.server.server_address[0], "127.0.0.1")
            self.assertNotEqual(content.server.server_address[1], cloud.server.server_address[1])
            with cloud.fault("/cloud/save", "disconnect"):
                with self.assertRaises(s4.TransportLost):
                    cloud.fetch("/cloud/save")
                self.assertEqual(cloud.fetch("/status"), b"cloud-alive")
                self.assertEqual(content.fetch("/control"), b"content-alive")
            self.assertEqual(cloud.fetch("/cloud/save"), s4.CLOUD_SAVE)

    def test_nonfixture_destination_and_nested_fault_are_rejected(self):
        with self.assertRaises(s4.FixtureError):
            s4.LocalService("https://example.invalid")
        # This call must fail before any socket construction.
        with mock.patch("socket.socket", side_effect=AssertionError("unexpected socket")):
            with self.assertRaises(s4.FixtureError):
                s4._LocalHTTP("example.invalid", 80, timeout=1).connect()
        with s4.LocalService("content") as content:
            with self.assertRaises(s4.FixtureError):
                content.fetch("https://example.invalid/real-save")
            with self.assertRaises(s4.FixtureError):
                with content.fault("/unknown", "cut"):
                    pass
            with content.fault("/chunks/b", "cut"):
                with self.assertRaises(s4.FixtureError):
                    with content.fault("/chunks/b", "cut"):
                        pass
                with self.assertRaises(s4.TransportLost):
                    content.fetch("/chunks/b")

    def test_missing_nonce_does_not_reach_fixture(self):
        with s4.LocalService("content") as content:
            conn = s4._LocalHTTP(s4.HOST, content.server.server_address[1], timeout=1)
            try:
                conn.request("GET", "/control", headers={"X-AGY-Fixture": "not-this-run"})
                reply = conn.getresponse()
                self.assertEqual(reply.status, 404)
                self.assertEqual(reply.read(), b"")
                self.assertEqual(content.history, [])
            finally:
                conn.close()

    def test_fixture_cleanup_and_transport_cleanup_on_error(self):
        gate_root = None
        service = s4.LocalService("content")
        with self.assertRaisesRegex(ValueError, "abort"):
            with FixtureGate() as run:
                gate_root = run.root
                state = run.read_json("state.json")
                state["only_fixture"] = True
                run.write_json("state.json", state)
                with service:
                    raise ValueError("abort")
        self.assertIsNotNone(gate_root)
        self.assertFalse(gate_root.exists())
        self.assertIsNone(service.server)

    def test_failure_never_promotes_any_product_status(self):
        with mock.patch.object(s4, "rehearse", side_effect=OSError("no listener")):
            output = io.StringIO()
            with contextlib.redirect_stdout(output):
                self.assertEqual(s4.main(["rehearse"]), 2)
        report = json.loads(output.getvalue())
        self.assertEqual(report["fixture_result"], "blocked")
        self.assertEqual(report["device_qa"], "not_run")
        self.assertTrue(all(r["product_status"] == "not_run" for r in report["rows"].values()))


if __name__ == "__main__":
    unittest.main()
