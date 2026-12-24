"""End-to-end loopback contract tests covering all 10 P01a.05 + P01b SSoT items."""
import base64
import contextlib
import hashlib
import http.client
import json
from pathlib import Path
import shutil
import tempfile
import unittest
import urllib.error
import urllib.request

from mock_clash import FAKE_TOKEN, HOST
from p01_harness import (
    LiveLoopbackSession,
    P01_LIVE_ITEM_IDS,
    create_settings_zip_bytes,
    extract_content_disposition_filename,
    parse_minimal_mihomo_yaml_contract,
    replace_settings_from_zip_bytes,
)
from redaction import WEBDAV_FAKE_PASS, WEBDAV_FAKE_USER, assert_redacted
from restore_guard import snapshot_target

MIHOMO_UA = (
    "mihomo/1.19.31 clash.meta/1.19.31 clash-verge/2.5.0 "
    "mihomo.party/v1.9.5 FlClash/v0.8.93 DeckyClash/1.3.4"
)


class P01LoopbackEndToEndTest(unittest.TestCase):
    def test_ten_ssot_items_registered(self):
        self.assertEqual(
            P01_LIVE_ITEM_IDS,
            (
                "P01a.05",
                "P01b.01",
                "P01b.02",
                "P01b.03",
                "P01b.04",
                "P01b.05",
                "P01b.06",
                "P01b.07",
                "P01b.09",
                "P01b.10",
            ),
        )

    def test_full_ten_item_real_plugin_protocol_loopback_and_exact_restore(self):
        canary_sub_name = "CANARY-REAL-PROVIDER"
        canary_secret = "CANARY-MIHOMO-SECRET-DO-NOT-LEAK"
        canary_url = "https://canary-airport.example/api/v1/subscribe?token=canaryTok999"

        with tempfile.TemporaryDirectory(prefix="agy-p01-e2e-") as tmp:
            settings_dir = Path(tmp) / "decky-clash-settings"
            subs_dir = settings_dir / "subscriptions"
            runtime_dir = Path(tmp) / "decky-clash-runtime"
            subs_dir.mkdir(parents=True)
            runtime_dir.mkdir(parents=True)

            # Seed realistic baseline user settings & Geo runtime files.
            baseline_cfg = {
                "current": canary_sub_name,
                "secret": canary_secret,
                "subscriptions": {canary_sub_name: canary_url},
                "override_dns": True,
                "enhanced_mode": "redir-host",
                "allow_remote_access": False,
                "skip_steam_download": True,
                "webdav_url": "",
                "webdav_username": "",
                "webdav_password": "",
            }
            (settings_dir / "config.json").write_text(
                json.dumps(baseline_cfg, indent=2) + "\n", encoding="utf-8"
            )
            (subs_dir / f"{canary_sub_name}.yaml").write_bytes(
                b"# canary baseline user subscription\nmode: rule\nrules:\n  - MATCH,DIRECT\n"
            )
            geo_seed = {
                "GeoIP.metadb": b"S0-GEOIP-METADB-BYTES",
                "ASN.mmdb": b"S0-ASN-MMDB-BYTES",
                "GeoIP.dat": b"S0-GEOIP-DAT-BYTES",
                "GeoSite.dat": b"S0-GEOSITE-DAT-BYTES",
                "BundleMRS.7z": b"S0-BUNDLE-MRS-BYTES",
            }
            for fname, content in geo_seed.items():
                (runtime_dir / fname).write_bytes(content)

            s0_settings = snapshot_target(settings_dir)
            s0_runtime = snapshot_target(runtime_dir)

            basic_auth = "Basic " + base64.b64encode(
                f"{WEBDAV_FAKE_USER}:{WEBDAV_FAKE_PASS}".encode("utf-8")
            ).decode("ascii")

            def download_sub_like_plugin(url: str):
                req = urllib.request.Request(url, headers={"User-Agent": MIHOMO_UA})
                with urllib.request.urlopen(req, timeout=3) as resp:
                    self.assertEqual(resp.status, 200)
                    name = extract_content_disposition_filename(
                        resp.headers.get("Content-Disposition"), url
                    )
                    raw = resp.read()
                parsed = parse_minimal_mihomo_yaml_contract(raw.decode("utf-8"))
                return name, raw, parsed

            def webdav_req(port: int, method: str, path: str, body=None, extra_headers=None):
                headers = {"Authorization": basic_auth}
                if extra_headers:
                    headers.update(extra_headers)
                with contextlib.closing(http.client.HTTPConnection(HOST, port, timeout=3)) as conn:
                    conn.request(method, path, body=body, headers=headers)
                    resp = conn.getresponse()
                    return resp.status, resp.read()

            def ctrl_post(port: int, subpath: str, payload: dict):
                raw = json.dumps(payload).encode("utf-8")
                headers = {
                    "Authorization": f"Bearer {FAKE_TOKEN}",
                    "Content-Type": "application/json",
                }
                with contextlib.closing(http.client.HTTPConnection(HOST, port, timeout=3)) as conn:
                    conn.request("POST", "/__qa__/live" + subpath, body=raw, headers=headers)
                    resp = conn.getresponse()
                    resp.read()
                    return resp.status

            with LiveLoopbackSession(
                restore_targets={"settings": settings_dir, "runtime": runtime_dir},
                backup_parent=Path(tmp) / "backups",
            ) as session:
                cfg = json.loads((settings_dir / "config.json").read_text(encoding="utf-8"))

                # --- P01b.01: Import agy-test-sub-1 via real urllib.request + Mihomo UA ---
                sub1_url = session.sub_url("agy-test-sub-1")
                name1, raw1, meta1 = download_sub_like_plugin(sub1_url)
                self.assertEqual(name1, "agy-test-sub-1")
                self.assertEqual(meta1["proxy_groups"], ["AGY-TEST-SUB-1"])
                (subs_dir / f"{name1}.yaml").write_bytes(raw1)
                cfg["subscriptions"][name1] = sub1_url

                # --- P01b.02: Edit subscription name and URL ---
                edited_url = session.sub_url("agy-test-sub-edited")
                shutil.move(str(subs_dir / f"{name1}.yaml"), str(subs_dir / "agy-test-sub-1-edit.yaml"))
                cfg["subscriptions"].pop(name1)
                cfg["subscriptions"]["agy-test-sub-1-edit"] = edited_url
                _, raw_edited, _ = download_sub_like_plugin(edited_url)
                (subs_dir / "agy-test-sub-1-edit.yaml").write_bytes(raw_edited)

                # --- P01b.03: Duplicate subscription ---
                shutil.copyfile(
                    subs_dir / "agy-test-sub-1-edit.yaml",
                    subs_dir / "agy-test-sub-1-edit_0.yaml",
                )
                cfg["subscriptions"]["agy-test-sub-1-edit_0"] = edited_url

                # --- P01b.04: Reorder subscriptions ---
                reordered_keys = list(reversed(list(cfg["subscriptions"].keys())))
                cfg["subscriptions"] = {k: cfg["subscriptions"][k] for k in reordered_keys}
                (settings_dir / "config.json").write_text(json.dumps(cfg), encoding="utf-8")
                self.assertEqual(
                    list(json.loads((settings_dir / "config.json").read_text())["subscriptions"]),
                    reordered_keys,
                )

                # --- P01a.05: Import second isolated config & switch active profiles ---
                sub2_url = session.sub_url("agy-test-sub-2")
                name2, raw2, meta2 = download_sub_like_plugin(sub2_url)
                self.assertEqual(name2, "agy-test-sub-2")
                self.assertEqual(meta2["proxy_groups"], ["AGY-TEST-SUB-2"])
                (subs_dir / f"{name2}.yaml").write_bytes(raw2)
                cfg["subscriptions"][name2] = sub2_url
                cfg["current"] = "agy-test-sub-1-edit"
                active_a = parse_minimal_mihomo_yaml_contract(
                    (subs_dir / f"{cfg['current']}.yaml").read_text(encoding="utf-8")
                )
                cfg["current"] = name2
                active_b = parse_minimal_mihomo_yaml_contract(
                    (subs_dir / f"{cfg['current']}.yaml").read_text(encoding="utf-8")
                )
                self.assertNotEqual(active_a["proxy_groups"], active_b["proxy_groups"])

                # --- P01b.05: Update subscription v1 -> v2, then HTTP 500 & invalid YAML rollback ---
                self.assertEqual(
                    ctrl_post(session.port, "/subs/revision", {"slug": "agy-test-sub-2", "revision": 2}),
                    200,
                )
                _, raw2_v2, meta2_v2 = download_sub_like_plugin(sub2_url)
                self.assertNotEqual(raw2_v2, raw2)
                self.assertIn("agy-test-sub-2-beta-v2.invalid", meta2_v2["rules"][0])
                (subs_dir / f"{name2}.yaml").write_bytes(raw2_v2)
                v2_sha = hashlib.sha256(raw2_v2).hexdigest()

                # HTTP 500 failure must keep v2 untouched.
                self.assertEqual(
                    ctrl_post(session.port, "/subs/fault", {"slug": "agy-test-sub-2", "fault": "http_500"}),
                    200,
                )
                with self.assertRaises(urllib.error.HTTPError) as http_err:
                    download_sub_like_plugin(sub2_url)
                self.assertEqual(http_err.exception.code, 500)
                self.assertEqual(
                    hashlib.sha256((subs_dir / f"{name2}.yaml").read_bytes()).hexdigest(), v2_sha
                )

                # Invalid YAML must fail config validation and keep v2 untouched.
                self.assertEqual(
                    ctrl_post(session.port, "/subs/fault", {"slug": "agy-test-sub-2", "fault": "invalid_yaml"}),
                    200,
                )
                with self.assertRaises(AssertionError):
                    download_sub_like_plugin(sub2_url)
                self.assertEqual(
                    hashlib.sha256((subs_dir / f"{name2}.yaml").read_bytes()).hexdigest(), v2_sha
                )
                ctrl_post(session.port, "/subs/fault", {"slug": "agy-test-sub-2", "fault": "none"})

                # --- P01b.06: Delete all agy-test-* subscriptions ---
                for test_key in [k for k in list(cfg["subscriptions"]) if k.startswith("agy-test-")]:
                    cfg["subscriptions"].pop(test_key)
                    (subs_dir / f"{test_key}.yaml").unlink()
                cfg["current"] = canary_sub_name
                (settings_dir / "config.json").write_text(json.dumps(cfg), encoding="utf-8")
                self.assertEqual(list(cfg["subscriptions"].keys()), [canary_sub_name])

                # --- P01b.07: Geo data update verification before restore ---
                for fname in geo_seed:
                    (runtime_dir / fname).write_bytes(b"UPDATED-GEO-BYTES-" + fname.encode("ascii"))
                geo_check = session.guard.verify_geo_files_updated("runtime")
                self.assertTrue(geo_check["all_present_non_empty"])
                self.assertEqual(geo_check["changed_or_added_count"], 5)

                # --- P01b.09: WebDAV PROPFIND (207) + PUT (201) + fault 500 ---
                st_pf, _ = webdav_req(session.port, "PROPFIND", "/webdav/", extra_headers={"Depth": "0"})
                self.assertEqual(st_pf, 207)
                zip_payload = create_settings_zip_bytes(settings_dir)
                st_put, _ = webdav_req(session.port, "PUT", "/webdav/agy-test-backup.zip", body=zip_payload)
                self.assertEqual(st_put, 201)
                self.assertEqual(ctrl_post(session.port, "/webdav/fault", {"put_status": 500}), 200)
                st_put_500, _ = webdav_req(session.port, "PUT", "/webdav/agy-test-backup.zip", body=b"bad")
                self.assertEqual(st_put_500, 500)
                ctrl_post(session.port, "/webdav/fault", {"put_status": 201})

                # --- P01b.10: WebDAV negative restore rejections + good restore ---
                (settings_dir / "mutated-before-restore.tmp").write_bytes(b"transient")
                pre_neg_snap = snapshot_target(settings_dir)
                for fault in ("http_404", "not_zip", "traversal", "absolute", "backslash", "corrupt"):
                    self.assertEqual(ctrl_post(session.port, "/webdav/fault", {"get_fault": fault}), 200)
                    st_get, body_get = webdav_req(session.port, "GET", "/webdav/agy-test-backup.zip")
                    if fault == "http_404":
                        self.assertEqual(st_get, 404)
                    else:
                        self.assertEqual(st_get, 200)
                        with self.assertRaises(ValueError):
                            replace_settings_from_zip_bytes(settings_dir, body_get)
                    self.assertEqual(snapshot_target(settings_dir).tree_sha256, pre_neg_snap.tree_sha256)
                    self.assertFalse((Path(tmp) / "agy-test-escape.txt").exists())

                # Restore normal backup from loopback WebDAV.
                self.assertEqual(ctrl_post(session.port, "/webdav/fault", {"get_fault": "none"}), 200)
                st_ok, body_ok = webdav_req(session.port, "GET", "/webdav/agy-test-backup.zip")
                self.assertEqual(st_ok, 200)
                self.assertEqual(body_ok, zip_payload)
                replace_settings_from_zip_bytes(settings_dir, body_ok)
                self.assertFalse((settings_dir / "mutated-before-restore.tmp").exists())

                # Verify strict zero-leak receipt BEFORE session exit!
                receipt = session.verify_redacted_receipt(
                    extra_forbidden=(canary_sub_name, canary_secret, canary_url, "canaryTok999"),
                )
                self.assertEqual(receipt["product_status"], "NOT_TESTED")
                self.assertGreaterEqual(len(receipt["audit"]), 10)

            # After session exit: 100% original S0 bytes restored for BOTH settings & runtime!
            self.assertEqual(snapshot_target(settings_dir).tree_sha256, s0_settings.tree_sha256)
            self.assertEqual(snapshot_target(runtime_dir).tree_sha256, s0_runtime.tree_sha256)
            for fname, orig_bytes in geo_seed.items():
                self.assertEqual((runtime_dir / fname).read_bytes(), orig_bytes)
            final_receipt = session.guard.public_receipt()
            self.assertTrue(final_receipt["all_byte_exact"])
            assert_redacted(
                final_receipt,
                extra_forbidden=(canary_sub_name, canary_secret, canary_url, "canaryTok999"),
            )


if __name__ == "__main__":
    unittest.main()
