"""Unit tests for strict Clash QA redaction and synthetic YAML safety."""
import base64
import unittest

from live_server import render_synthetic_yaml
from mock_clash import FAKE_TOKEN, HOST
from redaction import (
    RedactionViolation,
    WEBDAV_FAKE_BASIC,
    WEBDAV_FAKE_PASS,
    WEBDAV_FAKE_USER,
    assert_redacted,
    assert_synthetic_yaml_safe,
    redact_text,
    redact_url,
    scan_text_for_leaks,
)


class RedactionTest(unittest.TestCase):
    def test_allows_safe_loopback_and_placeholders(self):
        safe_payload = {
            "controller": f"http://{HOST}:19090/version",
            "sub_url": f"http://{HOST}:18080/agy-test-sub-1.yaml",
            "webdav_url": f"http://{HOST}:18080/webdav/agy-test-backup.zip",
            "redacted_dav": {"webdav_url": "<REDACTED:external-url>"},
            "marker": "DOMAIN,agy-test-sub-1-alpha-v1.invalid,AGY-TEST-SUB-1",
            "auth_ok": True,
            "secret": "<redacted>",
            "webdav_password": "",
            "webdav_username": None,
            "note": "Authorization: <REDACTED:auth>",
        }
        assert_redacted(safe_payload)

    def test_catches_external_subscription_and_proxy_uris_without_echoing(self):
        samples = [
            "https://sub.real-provider.example/api/v1/client/subscribe?token=realSecret999",
            "http://192.168.1.42:8080/my-sub.yaml",
            "http://127.0.0.1.evil.example/sub.yaml",
            "http://127.0.0.1@evil.example/sub.yaml",
            "http://[::1]:18080/sub.yaml",
            "vmess://eyJhZGQiOiIxLjIuMy40IiwidWlkIjoic2VjcmV0In0=",
            "vless://11111111-2222-3333-4444-555555555555@node.example:443",
            "trojan://topsecretpassword@node.example:443#HK",
            "ss://YWVzLTI1Ni1nY206c2VjcmV0@node.example:8388",
            "hysteria2://supersecret@node.example:443",
            "hy2://supersecret@node.example:443",
            "tuic://uuid:pass@node.example:443",
            f"http://user:pass@{HOST}:18080/webdav/agy-test-backup.zip",
            f"http://{HOST}:18080/sub/agy-test-sub-1.yaml?token=leak12345",
        ]
        for sample in samples:
            with self.subTest(sample_prefix=sample[:16]):
                with self.assertRaises(RedactionViolation) as ctx:
                    assert_redacted(sample)
                # Exception text must never echo the raw leaked sample.
                self.assertNotIn(sample, str(ctx.exception))
                self.assertNotIn("realSecret999", str(ctx.exception))
                self.assertNotIn("topsecretpassword", str(ctx.exception))
                self.assertNotIn("leak12345", str(ctx.exception))

    def test_catches_auth_headers_tokens_and_secret_fields(self):
        real_basic = base64.b64encode(b"alice:myRealPassword").decode("ascii")
        dirty_cases = [
            "Authorization: Bearer super-real-token-123456",
            f"Authorization: Basic {real_basic}",
            f"leaked bearer {FAKE_TOKEN}",
            f"leaked user {WEBDAV_FAKE_USER}",
            f"leaked pass {WEBDAV_FAKE_PASS}",
            f"leaked basic {WEBDAV_FAKE_BASIC}",
            '{"secret": "my-real-mihomo-secret"}',
            '{"webdav_password": "real-dav-password"}',
            '{"webdav_url": "https://dav.realcloud.example/backup.zip"}',
            "secret: real_yaml_secret_value\n",
            "private-key: AAAA_REAL_WG_KEY_BBBB\n",
            "obfs-password: real-obfs-value\n",
            "password=real_inline_secret",
        ]
        for sample in dirty_cases:
            with self.subTest(kind=sample[:24]):
                with self.assertRaises(RedactionViolation) as ctx:
                    assert_redacted(sample)
                self.assertNotIn("my-real-mihomo-secret", str(ctx.exception))
                self.assertNotIn("real-dav-password", str(ctx.exception))
                self.assertNotIn("myRealPassword", str(ctx.exception))
                self.assertNotIn(FAKE_TOKEN, str(ctx.exception))
                self.assertNotIn(WEBDAV_FAKE_PASS, str(ctx.exception))

    def test_extra_forbidden_and_allowed_urls(self):
        text = "Downloading geo from https://github.com/MetaCubeX/meta-rules-dat/releases/download/latest/geoip.dat"
        self.assertTrue(scan_text_for_leaks(text))
        assert_redacted(
            text,
            allowed_urls=("https://github.com/MetaCubeX/meta-rules-dat/",),
        )
        with self.assertRaises(RedactionViolation) as ctx:
            assert_redacted(
                {"note": "provider canary-brand-xyz"},
                extra_forbidden=("canary-brand-xyz",),
            )
        self.assertNotIn("canary-brand-xyz", str(ctx.exception))

    def test_redact_text_and_redact_url_produce_clean_output(self):
        dirty = (
            f"GET https://airport.example/sub?token=abc123 "
            f"Authorization: Bearer {FAKE_TOKEN} "
            f"webdav_password: {WEBDAV_FAKE_PASS} "
            f"vmess://eyJhZGQiOiIxLjEuMS4xIn0= "
            f"http://u:p@{HOST}:9090/x "
            f"http://{HOST}:18080/agy-test-sub-1.yaml"
        )
        cleaned = redact_text(dirty)
        assert_redacted(cleaned)
        self.assertIn(f"http://{HOST}:18080/agy-test-sub-1.yaml", cleaned)
        self.assertEqual(
            redact_url(f"http://{HOST}:18080/sub/agy-test-sub-1.yaml?token=secret"),
            f"http://{HOST}:18080/sub/agy-test-sub-1.yaml",
        )
        self.assertEqual(
            redact_url("https://provider.example/sub.yaml"),
            "<REDACTED:external-url>",
        )
        self.assertEqual(
            redact_url(f"http://u:p@{HOST}:18080/webdav/"),
            "<REDACTED:url-userinfo>",
        )

    def test_synthetic_yaml_safety_validator(self):
        valid = render_synthetic_yaml("agy-test-sub-1", profile="alpha", revision=1)
        assert_synthetic_yaml_safe(valid)

        bad_yamls = [
            valid.replace("allow-lan: false", "allow-lan: true"),
            valid.replace("mixed-port: 0", "mixed-port: 7890"),
            valid + "external-controller: 0.0.0.0:9090\n",
            valid + "  - server: 1.2.3.4\n",
            valid + "# https://real.provider.example/sub\n",
            valid.replace("MATCH,DIRECT", "MATCH,PROXY"),
        ]
        for idx, candidate in enumerate(bad_yamls):
            with self.subTest(idx=idx):
                with self.assertRaises(AssertionError):
                    assert_synthetic_yaml_safe(candidate)


if __name__ == "__main__":
    unittest.main()
