"""Tests use only an ephemeral loopback listener and owned temp fixture files."""
import contextlib
import hashlib
import http.client
import json
import os
import socket
import threading
import unittest
from unittest.mock import patch
from xml.etree import ElementTree
from pathlib import Path

from mock_clash import FAKE_TOKEN, HOST, MARKER, MockServer
from sandbox import isolated_fixture


class MockTest(unittest.TestCase):
    def setUp(self):
        self.server = MockServer()
        self.addCleanup(self.server.server_close)
        self.port = self.server.server_address[1]
        runner = threading.Thread(target=self.server.serve_forever, kwargs={"poll_interval": 0.01},
                                  daemon=True)
        runner.start()
        self.addCleanup(runner.join, 3)
        self.addCleanup(self.server.shutdown)

    def request(self, method, path, obj=None, *, auth=True, host=None):
        headers = {"Authorization": f"Bearer {FAKE_TOKEN}"} if auth else {}
        if host is not None:
            headers["Host"] = host
        with contextlib.closing(http.client.HTTPConnection(HOST, self.port, timeout=3)) as client:
            client.request(method, path, body=None if obj is None else json.dumps(obj), headers=headers)
            response = client.getresponse()
            self.assertEqual(response.getheader("X-Agy-Fixture"), MARKER)
            data = response.read()
            if data and response.getheader("Content-Type") == "application/json":
                data = json.loads(data)
            return response.status, data

    def test_scope_and_auth(self):
        self.assertEqual(self.server.server_address, (HOST, self.port))
        self.assertEqual(self.request("GET", "/version", auth=False)[0], 401)
        self.assertEqual(self.request("GET", f"/version?token={FAKE_TOKEN}", auth=False)[0], 401)
        self.assertEqual(self.request("GET", "/version", host="example.invalid")[0], 400)
        self.assertEqual(self.request("GET", "http://example.invalid/version")[0], 400)
        self.assertEqual(self.request("GET", "/version")[1]["version"], "v0.0.0-agy-mock")

    def raw_request(self, method, path, headers, obj=None):
        data = None if obj is None else json.dumps(obj).encode("ascii")
        with contextlib.closing(http.client.HTTPConnection(HOST, self.port, timeout=3)) as client:
            client.putrequest(method, path, skip_host=True)
            for name, value in headers:
                client.putheader(name, value)
            if data is not None:
                client.putheader("Content-Length", str(len(data)))
            client.endheaders(data)
            response = client.getresponse()
            self.assertEqual(response.getheader("X-Agy-Fixture"), MARKER)
            response.read()
            return response.status

    def test_ambiguous_headers_cannot_change_fixture_state(self):
        host = ("Host", f"{HOST}:{self.port}")
        auth = ("Authorization", f"Bearer {FAKE_TOKEN}")
        baseline = [self.request("GET", p) for p in ("/__qa__/state", "/configs")]
        for headers in (
            [host, ("Host", "example.invalid"), auth],
            [host, host, auth],
            [host, auth, ("Authorization", "Bearer synthetic-wrong")],
            [host, auth, auth],
        ):
            with self.subTest(headers=[name for name, _ in headers]):
                self.assertEqual(self.raw_request("PATCH", "/__qa__/config", headers,
                                                 {"status": False, "current": "beta"}), 400)
                self.assertEqual([self.request("GET", p) for p in
                                  ("/__qa__/state", "/configs")], baseline)

    def test_ambiguous_websocket_token_is_refused(self):
        headers = [
            ("Host", f"{HOST}:{self.port}"),
            ("Connection", "Upgrade"), ("Upgrade", "websocket"),
            ("Sec-WebSocket-Version", "13"),
            ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
        ]
        path = f"/traffic?token={FAKE_TOKEN}"
        for ambiguous_path, extra in (
            (path + "&token=", []),
            (path + f"&token={FAKE_TOKEN}", []),
            (path, [("Authorization", f"Bearer {FAKE_TOKEN}")]),
            (path, [("Authorization", "Bearer synthetic-wrong")]),
        ):
            with self.subTest(extra=len(extra)):
                self.assertEqual(self.raw_request("GET", ambiguous_path, headers + extra), 400)

    def test_controller_updates_and_refuses_reload_paths(self):
        self.assertEqual(self.request("PATCH", "/configs", {"mode": "global"})[0], 204)
        self.assertEqual(self.request("GET", "/configs")[1]["mode"], "global")
        self.assertEqual(self.request("PATCH", "/configs", {"allow-lan": True})[0], 400)
        self.assertFalse(self.request("GET", "/configs")[1]["allow-lan"])
        self.assertEqual(self.request("PUT", "/configs", {"path": "/does/not/exist"})[0], 404)
        self.assertEqual(self.request("POST", "/restart", {})[0], 404)
        self.assertEqual(self.request("PUT", "/proxies/AGY", {"name": "AGY-ALT"})[0], 204)
        self.assertEqual(self.request("GET", "/proxies/AGY")[1]["now"], "AGY-ALT")
        self.assertEqual(self.request("GET", "/proxies/DIRECT/delay?url=http://example.invalid")[1],
                         {"delay": 42})
        self.assertEqual(self.request("DELETE", "/connections/agy-connection-1")[0], 204)
        self.assertEqual(len(self.request("GET", "/connections")[1]["connections"]), 1)
        self.assertEqual(self.request("DELETE", "/connections")[0], 204)
        self.assertEqual(self.request("GET", "/connections")[1]["connections"], [])
        self.assertEqual(self.request("POST", "/__qa__/reset")[0], 204)
        self.assertEqual(self.request("GET", "/proxies/AGY")[1]["now"], "DIRECT")
        self.assertEqual(len(self.request("GET", "/connections")[1]["connections"]), 2)

    def test_qa_core_and_profile_are_synthetic(self):
        self.assertEqual(self.request("PATCH", "/__qa__/config", {"status": False, "current": "beta"})[0], 204)
        self.assertEqual(self.request("GET", "/configs")[0], 503)
        self.assertEqual(self.request("GET", "/version")[0], 503)
        config = self.request("GET", "/__qa__/state")[1]["config"]
        self.assertEqual(config["current"], "beta")
        self.assertFalse(config["status"])
        self.assertEqual(self.request("PATCH", "/__qa__/config", {
            "status": True, "allow_remote_access": True})[0], 403)
        self.assertEqual(self.request("GET", "/configs")[0], 503)
        self.assertFalse(self.request("GET", "/__qa__/state")[1]["config"]["allow_remote_access"])
        self.assertEqual(self.request("PATCH", "/__qa__/config", {"status": True})[0], 204)
        self.assertEqual(self.request("GET", "/configs")[0], 200)

    def test_status_and_config_round_trip_restores_all_fixture_views(self):
        # P01a.02-.05 plus fixture-only P01b; not an actual plugin or config edit.
        def snapshot():
            return [self.request("GET", path) for path in
                    ("/__qa__/state", "/version", "/configs", "/connections")]

        with isolated_fixture(self.port) as fixture:
            owned_root = Path(fixture["root"])
            config = Path(fixture["fixture_config"])
            original = config.read_bytes()
            baseline = snapshot()
            self.assertEqual([status for status, _ in baseline], [200, 200, 200, 200])
            self.assertTrue(baseline[0][1]["config"]["status"])
            self.assertEqual(baseline[2][1]["mode"], "rule")
            self.assertEqual(len(baseline[3][1]["connections"]), 2)

            status, imported = self.request("POST", "/__qa__/subscriptions", {"fixture": "beta"})
            self.assertEqual(status, 201)
            self.assertEqual(self.request("PATCH", "/__qa__/config", {"current": "beta"})[0], 204)
            self.assertEqual(self.request("PATCH", "/configs", {"mode": "global"})[0], 204)
            self.assertEqual(self.request("DELETE", "/connections/agy-connection-1")[0], 204)
            self.assertEqual(self.request("PATCH", "/__qa__/config", {"status": False})[0], 204)

            stopped = snapshot()
            self.assertEqual([status for status, _ in stopped], [200, 503, 503, 503])
            self.assertFalse(stopped[0][1]["config"]["status"])
            self.assertEqual(stopped[0][1]["config"]["current"], "beta")
            self.assertIn(imported, stopped[0][1]["subscriptions"])
            self.assertEqual(self.request("PATCH", "/configs", {"mode": "direct"})[0], 503)
            self.assertEqual(snapshot(), stopped)

            self.assertEqual(self.request("PATCH", "/__qa__/config", {"status": True})[0], 204)
            resumed = snapshot()
            self.assertEqual([status for status, _ in resumed], [200, 200, 200, 200])
            self.assertTrue(resumed[0][1]["config"]["status"])
            self.assertEqual(resumed[0][1]["config"]["current"], "beta")
            self.assertEqual(resumed[1], baseline[1])
            self.assertEqual(resumed[2][1]["mode"], "global")
            self.assertEqual([row["id"] for row in resumed[3][1]["connections"]],
                             ["agy-connection-2"])

            self.assertEqual(self.request("POST", "/__qa__/reset")[0], 204)
            self.assertEqual(snapshot(), baseline)
            self.assertEqual(config.read_bytes(), original)
            self.assertEqual(hashlib.sha256(original).hexdigest(), fixture["fixture_sha256"])
        self.assertFalse(owned_root.exists())

    def test_rejected_mixed_config_cannot_partially_change_either_view(self):
        baseline = [self.request("GET", path) for path in
                    ("/__qa__/state", "/version", "/configs", "/connections")]
        for path, patch, status in (
            ("/__qa__/config", {"status": False, "current": "beta"}, 401),
            ("/__qa__/config", {"status": False, "current": "beta", "allow_remote_access": True}, 403),
            ("/__qa__/config", {"status": 0, "current": "beta"}, 400),
            ("/__qa__/config", {"status": False, "current": "missing"}, 400),
            ("/configs", {"mode": "global", "allow-lan": True}, 400),
            ("/configs", {"mode": "missing"}, 400),
        ):
            with self.subTest(path=path, patch=patch, status=status):
                self.assertEqual(self.request("PATCH", path, patch, auth=status != 401)[0], status)
                self.assertEqual([self.request("GET", resource) for resource in
                                  ("/__qa__/state", "/version", "/configs", "/connections")],
                                 baseline)

    def test_subscriptions_import_edit_copy_order_update_delete_and_reset(self):
        status, imported = self.request("POST", "/__qa__/subscriptions", {"fixture": "alpha"})
        self.assertEqual(status, 201)
        item = "/__qa__/subscriptions/" + imported["id"]
        self.assertEqual(self.request("PATCH", item, {"name": "agy-edited"})[1]["name"], "agy-edited")
        self.assertEqual(self.request("POST", item + "/update")[1]["revision"], 1)
        status, copied = self.request("POST", item + "/copy")
        self.assertEqual(status, 201)
        self.assertEqual((copied["fixture"], copied["revision"]), ("alpha", 1))
        snapshot = self.request("GET", "/__qa__/subscriptions")[1]["subscriptions"]
        order = [entry["id"] for entry in reversed(snapshot)]
        self.assertEqual(self.request("PUT", "/__qa__/subscriptions/order", {"ids": order})[0], 204)
        self.assertEqual([entry["id"] for entry in self.request("GET", "/__qa__/subscriptions")[1]["subscriptions"]],
                         order)
        self.assertEqual(self.request("DELETE", item)[0], 204)
        self.assertEqual(self.request("POST", item + "/update")[0], 404)
        self.assertEqual(self.request("POST", "/__qa__/reset")[0], 204)
        self.assertEqual([s["id"] for s in self.request("GET", "/__qa__/subscriptions")[1]["subscriptions"]],
                         ["agy-sub-1", "agy-sub-2"])

    def test_subscription_input_cannot_supply_url_or_opaque_data(self):
        path = "/__qa__/subscriptions"
        start = self.request("GET", path)[1]
        self.assertEqual(self.request("POST", path, {"fixture": "https://example.invalid"})[0], 400)
        self.assertEqual(self.request("POST", path, {"fixture": "alpha", "url": "https://example.invalid"})[0], 404)
        self.assertEqual(self.request("PATCH", path + "/agy-sub-1", {"name": "not-a-fixture-label"})[0], 400)
        self.assertEqual(self.request("PUT", path + "/order", {"ids": ["agy-sub-1"] * 2})[0], 400)
        self.assertEqual(self.request("GET", path)[1], start)
        for _ in range(6):
            self.assertEqual(self.request("POST", path, {"fixture": "beta"})[0], 201)
        self.assertEqual(self.request("POST", path, {"fixture": "beta"})[0], 400)

    def test_geo_revision_uses_no_sources_and_resets(self):
        path = "/__qa__/geo"
        self.assertEqual(self.request("GET", path), (200, {"source": "fixture", "revision": 0}))
        self.assertEqual(self.request("POST", path, auth=False)[0], 401)
        self.assertEqual(self.request("POST", path, {"url": "https://example.invalid"})[0], 404)
        self.assertEqual(self.request("GET", path)[1]["revision"], 0)
        self.assertEqual(self.request("POST", path), (200, {"source": "fixture", "revision": 1}))
        self.assertEqual(self.request("POST", "/__qa__/reset")[0], 204)
        self.assertEqual(self.request("GET", path)[1]["revision"], 0)

    def test_dav_round_trip_restores_synthetic_state_only(self):
        dav = "/__qa__/dav/backup.json"
        view = "/__qa__/backup/snapshot"
        restore = "/__qa__/backup/restore"
        status, listing = self.request("PROPFIND", "/__qa__/dav/")
        self.assertEqual(status, 207)
        self.assertEqual(ElementTree.fromstring(listing).findtext(".//{DAV:}href"), "/__qa__/dav/")
        self.assertEqual(self.request("GET", dav)[0], 404)
        self.assertEqual(self.request("POST", restore, {})[0], 404)
        self.assertEqual(self.request("PATCH", "/__qa__/config", {"current": "beta"})[0], 204)
        self.assertEqual(self.request("PATCH", "/configs", {"mode": "global"})[0], 204)
        self.assertEqual(self.request("POST", "/__qa__/geo")[0], 200)
        status, saved = self.request("GET", view)
        self.assertEqual(status, 200)
        self.assertEqual(self.request("PUT", dav, saved)[0], 201)
        self.assertEqual(self.request("PUT", dav, saved)[0], 204)
        self.assertEqual(self.request("GET", dav), (200, saved))
        status, discarded = self.request("POST", "/__qa__/subscriptions", {"fixture": "alpha"})
        self.assertEqual(status, 201)
        self.assertEqual(self.request("PATCH", "/__qa__/config", {"current": "alpha"})[0], 204)
        self.assertEqual(self.request("PATCH", "/configs", {"mode": "direct"})[0], 204)
        self.assertEqual(self.request("POST", "/__qa__/geo")[0], 200)
        self.assertNotEqual(self.request("GET", view)[1], saved)
        self.assertEqual(self.request("POST", restore, self.request("GET", dav)[1])[0], 204)
        self.assertEqual(self.request("GET", view), (200, saved))
        self.assertEqual(self.request("GET", "/configs")[1]["mode"], "global")
        self.assertEqual(self.request("GET", "/__qa__/geo")[1]["revision"], 1)
        self.assertEqual(self.request("GET", "/__qa__/state")[1]["config"]["current"], "beta")
        self.assertFalse(self.request("GET", "/__qa__/state")[1]["config"]["allow_remote_access"])
        _, fresh = self.request("POST", "/__qa__/subscriptions", {"fixture": "alpha"})
        self.assertNotEqual(fresh["id"], discarded["id"])
        self.assertEqual(self.request("POST", "/__qa__/reset")[0], 204)
        self.assertEqual(self.request("GET", dav)[0], 404)

    def test_bad_dav_requests_preserve_state_and_backup(self):
        dav = "/__qa__/dav/backup.json"
        view = "/__qa__/backup/snapshot"
        restore = "/__qa__/backup/restore"
        _, saved = self.request("GET", view)
        self.assertEqual(self.request("PUT", dav, saved)[0], 201)
        self.assertEqual(self.request("POST", "/__qa__/geo")[0], 200)
        current = self.request("GET", view)
        for method, path, body, auth, expected in (
            ("PROPFIND", "/__qa__/dav/", None, False, 401),
            ("PUT", dav, saved, False, 401),
            ("GET", dav, None, False, 401),
            ("POST", restore, saved, False, 401),
            ("PUT", "/__qa__/dav/other.json", saved, True, 404),
            ("PUT", dav, saved, True, 409),
            ("POST", restore, current[1], True, 409),
            ("POST", restore, {**saved, "controller": "external"}, True, 409),
        ):
            with self.subTest(method=method, path=path, expected=expected):
                self.assertEqual(self.request(method, path, body, auth=auth)[0], expected)
                self.assertEqual(self.request("GET", view), current)
                self.assertEqual(self.request("GET", dav), (200, saved))
        self.assertEqual(self.server.server_address, (HOST, self.port))

    def test_stream_snapshot_and_log_redaction(self):
        status, data = self.request("GET", "/logs?level=info")
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(data), {"type": "info", "payload": "agy fixture: redacted synthetic event"})
        self.assertNotIn(FAKE_TOKEN.encode(), data)
        self.assertEqual(len(self.request("GET", "/traffic")[1].splitlines()), 2)
        self.assertEqual(json.loads(self.request("GET", "/memory")[1])["inuse"], 1048576)

    def test_websocket_handshake_and_bounded_frames(self):
        key = "dGhlIHNhbXBsZSBub25jZQ=="
        request = (f"GET /traffic?token={FAKE_TOKEN} HTTP/1.1\r\n"
                   f"Host: {HOST}:{self.port}\r\n"
                   "Connection: Upgrade\r\nUpgrade: websocket\r\n"
                   f"Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {key}\r\n\r\n")
        with socket.create_connection((HOST, self.port), timeout=3) as sock, sock.makefile("rb") as reader:
            sock.sendall(request.encode("ascii"))
            self.assertIn(b"101", reader.readline())
            response_headers = {}
            for line in iter(reader.readline, b"\r\n"):
                self.assertTrue(line, "handshake ended prematurely")
                field, value = line.strip().split(b":", 1)
                response_headers[field.lower()] = value.strip()
            self.assertEqual(response_headers[b"sec-websocket-accept"], b"s3pPLMBiTxaQ9kYGzzhZRbK+xOo=")
            for row in ({"up": 256, "down": 512}, {"up": 512, "down": 1024}):
                opcode, size = reader.read(2)
                self.assertEqual(opcode, 0x81)
                self.assertEqual(json.loads(reader.read(size)), row)
            self.assertEqual(reader.read(4), b"\x88\x02\x03\xe8")
            self.assertEqual(reader.read(), b"")

    def test_oversized_json_refused(self):
        status, _ = self.request("PATCH", "/configs", {"mode": "x" * 4096})
        self.assertEqual(status, 413)
        self.assertEqual(self.request("GET", "/configs")[1]["mode"], "rule")


class BindingTest(unittest.TestCase):
    def test_loopback_bind_does_not_resolve_server_name(self):
        with patch.object(socket, "getfqdn", side_effect=AssertionError("unexpected name lookup")):
            with MockServer() as server:
                self.assertEqual(server.server_name, HOST)
                self.assertEqual(server.server_address, (HOST, server.server_port))
                self.assertGreater(server.server_port, 0)


class SandboxTest(unittest.TestCase):
    def test_fresh_root_cleanup_and_exact_baseline(self):
        before = {k: os.environ.get(k) for k in ("XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME")}
        with isolated_fixture(19090) as first:
            root = Path(first["root"])
            config = Path(first["fixture_config"])
            data = config.read_bytes()
            digest = hashlib.sha256(data).hexdigest()
            self.assertEqual(first["fixture_sha256"], digest)
            self.assertTrue(root.name.startswith("agy-clash-mock-"))
            self.assertEqual(json.loads(data)["external-controller"], f"{HOST}:19090")
            self.assertEqual(json.loads(data)["secret"], FAKE_TOKEN)
            for directory in first["fixture_env_not_applied"].values():
                self.assertEqual(Path(directory).parent, root)
            self.assertEqual({k: os.environ.get(k) for k in before}, before)
        self.assertFalse(root.exists())
        with isolated_fixture(19090) as second:
            self.assertNotEqual(second["root"], str(root))
            self.assertEqual(second["fixture_sha256"], digest)
            self.assertEqual(Path(second["fixture_config"]).read_bytes(), data)

    def test_fixture_cleans_up_on_error(self):
        root = None
        with self.assertRaisesRegex(RuntimeError, "synthetic failure"):
            with isolated_fixture(19090) as fixture:
                root = Path(fixture["root"])
                raise RuntimeError("synthetic failure")
        self.assertIsNotNone(root)
        self.assertFalse(root.exists())


if __name__ == "__main__":
    unittest.main()
