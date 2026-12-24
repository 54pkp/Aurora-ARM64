"""Unit tests for the real-UI loopback YAML subscription + WebDAV server."""
import base64
import contextlib
import hashlib
import http.client
import io
import json
import socket
import threading
import unittest
from unittest.mock import patch
from xml.etree import ElementTree

from live_server import (
    LiveLoopbackServer,
    WEBDAV_COLLECTION,
    WEBDAV_DEFAULT_OBJECT,
    build_zip_bytes,
    main as live_main,
)
import live_server
import mock_clash
from mock_clash import FAKE_TOKEN, HOST, MARKER
from p01_harness import (
    extract_content_disposition_filename,
    parse_minimal_mihomo_yaml_contract,
    validate_webdav_zip_bytes,
)
from redaction import (
    WEBDAV_FAKE_PASS,
    WEBDAV_FAKE_USER,
    assert_redacted,
)


def _basic_header(user: str = WEBDAV_FAKE_USER, passwd: str = WEBDAV_FAKE_PASS) -> str:
    token = base64.b64encode(f"{user}:{passwd}".encode("utf-8")).decode("ascii")
    return f"Basic {token}"


class LiveServerBindingTest(unittest.TestCase):
    def test_loopback_bind_no_dns_lookup_and_rejects_non_synthetic_creds(self):
        with patch.object(socket, "getfqdn", side_effect=AssertionError("unexpected DNS lookup")):
            with LiveLoopbackServer() as srv:
                self.assertEqual(srv.server_name, HOST)
                self.assertEqual(srv.server_address, (HOST, srv.server_port))
                self.assertGreater(srv.server_port, 0)
                manifest = srv.manifest()
                assert_redacted(manifest)
                self.assertEqual(manifest["product_status"], "NOT_TESTED")
        with self.assertRaises(ValueError):
            LiveLoopbackServer(webdav_user="realuser", webdav_pass=WEBDAV_FAKE_PASS)
        with self.assertRaises(ValueError):
            LiveLoopbackServer(webdav_user=WEBDAV_FAKE_USER, webdav_pass="realpass")


class LiveServerTest(unittest.TestCase):
    def setUp(self):
        self.server = LiveLoopbackServer()
        self.addCleanup(self.server.server_close)
        self.port = self.server.server_port
        self.thread = threading.Thread(
            target=self.server.serve_forever, kwargs={"poll_interval": 0.01}, daemon=True
        )
        self.thread.start()
        self.addCleanup(self.thread.join, 3)
        self.addCleanup(self.server.shutdown)

    def _req(self, method, path, body=None, headers=None):
        req_headers = dict(headers or {})
        raw_body = body
        if isinstance(body, dict):
            raw_body = json.dumps(body).encode("utf-8")
            req_headers.setdefault("Content-Type", "application/json")
        with contextlib.closing(http.client.HTTPConnection(HOST, self.port, timeout=3)) as conn:
            conn.request(method, path, body=raw_body, headers=req_headers)
            resp = conn.getresponse()
            self.assertEqual(resp.getheader("X-Agy-Fixture"), MARKER)
            data = resp.read()
            return resp.status, resp.headers, data

    def _raw(self, method, path, header_pairs, body=None):
        with contextlib.closing(http.client.HTTPConnection(HOST, self.port, timeout=3)) as conn:
            conn.putrequest(method, path, skip_host=True)
            for name, value in header_pairs:
                conn.putheader(name, value)
            if body is not None:
                conn.putheader("Content-Length", str(len(body)))
            conn.endheaders(body)
            resp = conn.getresponse()
            self.assertEqual(resp.getheader("X-Agy-Fixture"), MARKER)
            data = resp.read()
            return resp.status, data

    def _ctrl(self, method, subpath, body=None, *, auth=True):
        headers = {"Authorization": f"Bearer {FAKE_TOKEN}"} if auth else {}
        status, _, data = self._req(method, "/__qa__/live" + subpath, body=body, headers=headers)
        return status, json.loads(data) if data else None

    def test_origin_and_header_hardening(self):
        host = ("Host", f"{HOST}:{self.port}")
        self.assertEqual(
            self._raw("GET", "/agy-test-sub-1.yaml", [("Host", "example.invalid")])[0], 400
        )
        self.assertEqual(
            self._raw("GET", "/agy-test-sub-1.yaml", [host, ("Host", "example.invalid")])[0], 400
        )
        self.assertEqual(
            self._raw("GET", "http://example.invalid/agy-test-sub-1.yaml", [host])[0], 400
        )
        self.assertEqual(
            self._raw(
                "GET",
                WEBDAV_DEFAULT_OBJECT,
                [host, ("Authorization", _basic_header()), ("Authorization", _basic_header())],
            )[0],
            400,
        )
        self.assertEqual(
            self._req("GET", "/agy-test-sub-1.yaml?token=leak123")[0], 400
        )
        self.assertEqual(
            self._req("GET", "/sub/../etc/passwd")[0], 400
        )
        # Transfer-Encoding + Content-Length smuggling rejected
        self.assertEqual(
            self._raw(
                "PUT",
                WEBDAV_DEFAULT_OBJECT,
                [
                    host,
                    ("Authorization", _basic_header()),
                    ("Transfer-Encoding", "chunked"),
                ],
                body=b"0\r\n\r\n",
            )[0],
            400,
        )

    def test_subscription_yaml_routes_revisions_and_faults(self):
        # Both /<slug>.yaml and /sub/<slug>.yaml work without auth (matching real Decky Clash).
        st1, hdr1, body1 = self._req(
            "GET",
            "/agy-test-sub-1.yaml",
            headers={"User-Agent": "mihomo/1.19.31 clash.meta/1.19.31 DeckyClash/1.3.4"},
        )
        self.assertEqual(st1, 200)
        self.assertEqual(hdr1.get("Content-Type"), "text/yaml; charset=utf-8")
        self.assertEqual(
            extract_content_disposition_filename(
                hdr1.get("Content-Disposition"), f"http://{HOST}:{self.port}/agy-test-sub-1.yaml"
            ),
            "agy-test-sub-1",
        )
        parsed1 = parse_minimal_mihomo_yaml_contract(body1.decode("utf-8"))
        self.assertEqual(parsed1["proxy_groups"], ["AGY-TEST-SUB-1"])
        self.assertEqual(parsed1["merged_rules_count"], 4)

        # Prefixed /sub/ and .yml alias yield identical bytes.
        st1b, _, body1b = self._req("GET", "/sub/agy-test-sub-1.yml")
        self.assertEqual(st1b, 200)
        self.assertEqual(body1b, body1)

        # HEAD returns headers with zero body.
        st_head, hdr_head, body_head = self._req("HEAD", "/agy-test-sub-1.yaml")
        self.assertEqual(st_head, 200)
        self.assertEqual(body_head, b"")
        self.assertEqual(int(hdr_head.get("Content-Length")), len(body1))

        # Second profile has distinct proxy group for P01a.05 profile switch observability.
        st2, _, body2 = self._req("GET", "/agy-test-sub-2.yaml")
        self.assertEqual(st2, 200)
        parsed2 = parse_minimal_mihomo_yaml_contract(body2.decode("utf-8"))
        self.assertEqual(parsed2["proxy_groups"], ["AGY-TEST-SUB-2"])
        self.assertNotEqual(body1, body2)

        # Unknown / non-agy-test paths return 404.
        self.assertEqual(self._req("GET", "/real-user-sub.yaml")[0], 404)
        self.assertEqual(self._req("GET", "/sub/agy-test-unregistered.yaml")[0], 404)

        # Reserved deterministic negative URLs.
        self.assertEqual(self._req("GET", "/sub/agy-test-fail-500.yaml")[0], 500)
        self.assertEqual(self._req("GET", "/sub/agy-test-fail-404.yaml")[0], 404)
        st_bad, _, bad_yaml = self._req("GET", "/sub/agy-test-invalid-yaml.yaml")
        self.assertEqual(st_bad, 200)
        with self.assertRaises(AssertionError):
            parse_minimal_mihomo_yaml_contract(bad_yaml.decode("utf-8"))

        # Authenticated control plane: bump revision v1 -> v2, then inject 500 and invalid_yaml.
        self.assertEqual(self._ctrl("GET", "/status", auth=False)[0], 401)
        self.assertEqual(
            self._ctrl("POST", "/subs/revision", {"slug": "agy-test-sub-1", "revision": 2})[0], 200
        )
        st_v2, hdr_v2, body_v2 = self._req("GET", "/agy-test-sub-1.yaml")
        self.assertEqual(st_v2, 200)
        self.assertEqual(hdr_v2.get("X-Agy-Sub-Revision"), "2")
        self.assertNotEqual(body_v2, body1)
        self.assertIn(b"agy-test-sub-1-alpha-v2.invalid", body_v2)

        self.assertEqual(
            self._ctrl("POST", "/subs/fault", {"slug": "agy-test-sub-1", "fault": "http_500"})[0],
            200,
        )
        self.assertEqual(self._req("GET", "/agy-test-sub-1.yaml")[0], 500)
        self.assertEqual(
            self._ctrl("POST", "/subs/fault", {"slug": "agy-test-sub-1", "fault": "invalid_yaml"})[0],
            200,
        )
        st_inv, _, inv_bytes = self._req("GET", "/agy-test-sub-1.yaml")
        self.assertEqual(st_inv, 200)
        self.assertIn(b":::agy-clash-mock-invalid-yaml:::", inv_bytes)

        # Register custom agy-test-* slug.
        self.assertEqual(
            self._ctrl("POST", "/subs/register", {"slug": "agy-test-custom", "profile": "beta"})[0],
            201,
        )
        self.assertEqual(self._req("GET", "/agy-test-custom.yaml")[0], 200)

    def test_webdav_propfind_put_get_negative_fixtures_and_memory_wipe(self):
        # Missing or wrong Basic auth returns 401 with Basic challenge.
        st_noauth, hdr_noauth, _ = self._req("PROPFIND", WEBDAV_COLLECTION, headers={"Depth": "0"})
        self.assertEqual(st_noauth, 401)
        self.assertIn("Basic", hdr_noauth.get("WWW-Authenticate", ""))
        self.assertEqual(
            self._req(
                "PROPFIND",
                WEBDAV_COLLECTION,
                headers={"Depth": "0", "Authorization": _basic_header(WEBDAV_FAKE_USER, "wrong")},
            )[0],
            401,
        )

        auth_hdr = {"Authorization": _basic_header()}
        # OPTIONS and MKCOL
        st_opt, hdr_opt, _ = self._req("OPTIONS", WEBDAV_COLLECTION, headers=auth_hdr)
        self.assertEqual(st_opt, 200)
        self.assertEqual(hdr_opt.get("DAV"), "1")
        self.assertEqual(self._req("MKCOL", WEBDAV_COLLECTION, headers=auth_hdr)[0], 405)

        # PROPFIND Depth 0 -> 207 valid DAV XML; Depth infinity -> 400.
        st_pf, _, xml_pf = self._req(
            "PROPFIND", WEBDAV_COLLECTION, headers={**auth_hdr, "Depth": "0"}
        )
        self.assertEqual(st_pf, 207)
        root = ElementTree.fromstring(xml_pf)
        self.assertEqual(root.findtext(".//{DAV:}href"), WEBDAV_COLLECTION)
        assert_redacted(xml_pf)
        self.assertEqual(
            self._req("PROPFIND", WEBDAV_COLLECTION, headers={**auth_hdr, "Depth": "infinity"})[0],
            400,
        )

        # GET before PUT -> 404.
        self.assertEqual(self._req("GET", WEBDAV_DEFAULT_OBJECT, headers=auth_hdr)[0], 404)

        # PUT zip containing sensitive canary content; verify exact round-trip & ZERO leak in audit!
        canary_zip = build_zip_bytes({
            "config.json": b'{"secret":"CANARY-WEBDAV-SECRET-XYZ","current":"sub1"}',
            "subscriptions/CANARY-PROVIDER-FILE.yaml": b"https://secret-provider.example/sub?token=abc\n",
        })
        st_put1, _, _ = self._req("PUT", WEBDAV_DEFAULT_OBJECT, body=canary_zip, headers=auth_hdr)
        self.assertEqual(st_put1, 201)
        # Second PUT overwrites with 204.
        st_put2, _, _ = self._req("PUT", WEBDAV_DEFAULT_OBJECT, body=canary_zip, headers=auth_hdr)
        self.assertEqual(st_put2, 204)

        # PROPFIND Depth 1 lists synthetic object path without contents.
        st_pf1, _, xml_pf1 = self._req(
            "PROPFIND", WEBDAV_COLLECTION, headers={**auth_hdr, "Depth": "1"}
        )
        self.assertEqual(st_pf1, 207)
        hrefs = [el.text for el in ElementTree.fromstring(xml_pf1).findall(".//{DAV:}href")]
        self.assertIn(WEBDAV_DEFAULT_OBJECT, hrefs)

        # PUT fault=500 must NOT overwrite stored good backup!
        self.assertEqual(self._ctrl("POST", "/webdav/fault", {"put_status": 500})[0], 200)
        self.assertEqual(
            self._req("PUT", WEBDAV_DEFAULT_OBJECT, body=b"should-not-overwrite", headers=auth_hdr)[0],
            500,
        )
        self.assertEqual(self._ctrl("POST", "/webdav/fault", {"put_status": 201})[0], 200)

        # GET returns exact original zip bytes.
        st_get, hdr_get, got_bytes = self._req("GET", WEBDAV_DEFAULT_OBJECT, headers=auth_hdr)
        self.assertEqual(st_get, 200)
        self.assertEqual(hdr_get.get("Content-Type"), "application/zip")
        self.assertEqual(got_bytes, canary_zip)
        self.assertEqual(hashlib.sha256(got_bytes).hexdigest(), hashlib.sha256(canary_zip).hexdigest())

        # Negative restore fault modes & reserved negative fixtures.
        for fault, err_pattern in (
            ("not_zip", "not a zip archive"),
            ("traversal", "Unsafe path in backup"),
            ("absolute", "Absolute path in backup"),
            ("backslash", "Unsafe path in backup"),
            ("corrupt", "not a zip archive|Corrupt zip"),
        ):
            with self.subTest(fault=fault):
                self.assertEqual(self._ctrl("POST", "/webdav/fault", {"get_fault": fault})[0], 200)
                st_neg, _, neg_bytes = self._req("GET", WEBDAV_DEFAULT_OBJECT, headers=auth_hdr)
                self.assertEqual(st_neg, 200)
                with self.assertRaisesRegex(ValueError, err_pattern):
                    validate_webdav_zip_bytes(neg_bytes)
        self.assertEqual(self._ctrl("POST", "/webdav/fault", {"get_fault": "none"})[0], 200)
        # Original good zip is still intact!
        self.assertEqual(self._req("GET", WEBDAV_DEFAULT_OBJECT, headers=auth_hdr)[2], canary_zip)

        # Reserved negative object URLs work directly and cannot be overwritten.
        self.assertEqual(
            self._req("PUT", "/webdav/agy-test-bad-traversal.zip", body=b"x", headers=auth_hdr)[0],
            403,
        )
        self.assertEqual(
            self._req("GET", "/webdav/agy-test-missing.zip", headers=auth_hdr)[0], 404
        )
        st_trv, _, trv_bytes = self._req("GET", "/webdav/agy-test-bad-traversal.zip", headers=auth_hdr)
        self.assertEqual(st_trv, 200)
        with self.assertRaisesRegex(ValueError, "Unsafe path in backup"):
            validate_webdav_zip_bytes(trv_bytes)

        # Chunked transfer-encoding PUT works cleanly.
        chunk_body = (
            f"{len(canary_zip):x}\r\n".encode("ascii") + canary_zip + b"\r\n0\r\n\r\n"
        )
        with contextlib.closing(http.client.HTTPConnection(HOST, self.port, timeout=3)) as conn:
            conn.putrequest("PUT", "/webdav/agy-test-chunked.zip")
            conn.putheader("Authorization", _basic_header())
            conn.putheader("Transfer-Encoding", "chunked")
            conn.endheaders(chunk_body)
            resp = conn.getresponse()
            resp.read()
            self.assertEqual(resp.status, 201)
        self.assertEqual(
            self._req("GET", "/webdav/agy-test-chunked.zip", headers=auth_hdr)[2], canary_zip
        )

        # Audit + status MUST NOT leak uploaded zip secret, URL, or provider filename!
        st_status, status_obj = self._ctrl("GET", "/status")
        st_audit, audit_obj = self._ctrl("GET", "/audit")
        self.assertEqual((st_status, st_audit), (200, 200))
        assert_redacted(
            {"status": status_obj, "audit": audit_obj},
            extra_forbidden=(
                "CANARY-WEBDAV-SECRET-XYZ",
                "CANARY-PROVIDER-FILE",
                "secret-provider.example",
            ),
        )
        stored_meta = status_obj["webdav"]["stored_objects"]["agy-test-backup.zip"]
        self.assertTrue(stored_meta["zip_valid"])
        self.assertTrue(stored_meta["zip_crc_ok"])
        self.assertEqual(stored_meta["zip_member_count"], 2)

        # DELETE removes object; reset wipes everything from memory.
        self.assertEqual(self._req("DELETE", "/webdav/agy-test-chunked.zip", headers=auth_hdr)[0], 204)
        self.assertEqual(self._req("GET", "/webdav/agy-test-chunked.zip", headers=auth_hdr)[0], 404)
        self.assertEqual(self._ctrl("POST", "/reset")[0], 204)
        self.assertEqual(self.server.state.webdav_objects, {})
        self.assertEqual(self._req("GET", WEBDAV_DEFAULT_OBJECT, headers=auth_hdr)[0], 404)

    def test_cli_manifest_redacted(self):
        stdout = io.StringIO()
        with patch.object(LiveLoopbackServer, "serve_forever", side_effect=KeyboardInterrupt):
            with contextlib.redirect_stdout(stdout):
                rc = live_main(["--port", "0"])
        self.assertEqual(rc, 0)
        manifest = json.loads(stdout.getvalue())
        assert_redacted(manifest)
        self.assertEqual(manifest["host"], HOST)
        self.assertEqual(manifest["product_status"], "NOT_TESTED")

    def test_payload_size_limits_propfind_faults_and_close_wipes_ram(self):
        auth_hdr = {"Authorization": _basic_header()}
        # Oversized control JSON rejected with 413.
        st_ctrl_big, _ = self._ctrl(
            "POST", "/subs/register", {"slug": "agy-test-" + ("a" * 5000)}
        )
        self.assertEqual(st_ctrl_big, 413)

        # Oversized WebDAV PUT (both Content-Length and chunked) rejected with 413.
        with patch.object(live_server, "MAX_WEBDAV_BODY", 64):
            self.assertEqual(
                self._req("PUT", WEBDAV_DEFAULT_OBJECT, body=b"x" * 65, headers=auth_hdr)[0],
                413,
            )
            chunked_big = b"41\r\n" + (b"y" * 65) + b"\r\n0\r\n\r\n"
            with contextlib.closing(http.client.HTTPConnection(HOST, self.port, timeout=3)) as conn:
                conn.putrequest("PUT", WEBDAV_DEFAULT_OBJECT)
                conn.putheader("Authorization", _basic_header())
                conn.putheader("Transfer-Encoding", "chunked")
                conn.endheaders(chunked_big)
                resp = conn.getresponse()
                resp.read()
                self.assertEqual(resp.status, 413)

        # PROPFIND fault injection (401 and 500) works cleanly and recovers to 207.
        for code in (401, 500):
            self.assertEqual(self._ctrl("POST", "/webdav/fault", {"propfind_status": code})[0], 200)
            self.assertEqual(
                self._req("PROPFIND", WEBDAV_COLLECTION, headers={**auth_hdr, "Depth": "0"})[0],
                code,
            )
        self.assertEqual(self._ctrl("POST", "/webdav/fault", {"propfind_status": 207})[0], 200)
        self.assertEqual(
            self._req("PROPFIND", WEBDAV_COLLECTION, headers={**auth_hdr, "Depth": "0"})[0],
            207,
        )

        # Standalone server_close wipes retained in-memory zip buffers without needing /reset.
        with LiveLoopbackServer() as ephemeral:
            ephemeral.state.webdav_objects["agy-test-backup.zip"] = b"zip-in-ram"
            ephemeral.state.webdav_meta["agy-test-backup.zip"] = {"size": 10}
        self.assertEqual(ephemeral.state.webdav_objects, {})
        self.assertEqual(ephemeral.state.webdav_meta, {})

    def test_mock_clash_mode_live_entrypoint(self):
        stdout = io.StringIO()
        with patch("sys.argv", ["mock_clash.py", "--mode", "live", "--port", "0"]), \
             patch.object(LiveLoopbackServer, "serve_forever", side_effect=KeyboardInterrupt), \
             contextlib.redirect_stdout(stdout):
            with self.assertRaises(SystemExit) as ctx:
                mock_clash.main()
        self.assertEqual(ctx.exception.code, 0)
        manifest = json.loads(stdout.getvalue())
        assert_redacted(manifest)
        self.assertEqual(manifest["mode"], "live-loopback")


if __name__ == "__main__":
    unittest.main()
