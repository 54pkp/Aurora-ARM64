"""Offline unit tests for evergreen S0-QA qa_run_wrapper and redline_audit hardening."""

import contextlib
from copy import deepcopy
import hashlib
import io
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest import mock

import qa_run_wrapper as q
import redline_audit as audit


class AnsiAndRedlineHardeningTests(unittest.TestCase):
    def test_strip_ansi_handles_csi_osc_charset_and_preserves_utf8(self):
        colored = (
            "\x1b]0;Odin3 QA\x07"
            "\x1b[1;32mINFO\x1b[0m \x1b(B状态正常 "
            "\x1b]8;;https://example.invalid\x1b\\link\x1b]8;;\x1b\\ "
            "\x1b[?25l\x1b[2Kdone\x1b="
        )
        self.assertEqual(q.strip_ansi(colored), "INFO 状态正常 link done")
        self.assertEqual(q.sanitize_log_lines("\x1b[31mline1\x1b[0m\r\nline2\rline3"), ["line1", "line2", "line3"])
        with self.assertRaisesRegex(q.Blocked, "ansi.not_string"):
            q.strip_ansi(b"bytes")

    def test_redline_audit_strips_ansi_and_supports_704_vdf_count(self):
        self.assertTrue(audit.display_error("\x1b[31mLUT load skipped\x1b[0m", 6))
        self.assertTrue(audit.display_error("\x1b[1;31mlut_skip\x1b[0m", 6))
        self.assertTrue(audit.display_error("\x1b[33mlut_timeout\x1b[0m", 6))
        self.assertTrue(audit.display_error("\x1b[31mdpu_plane_atomic_update\x1b[0m failed", 6))
        self.assertFalse(audit.display_error("\x1b[32mdpu enc35 0 errors\x1b[0m", 6))

        lines = [json.dumps({"__CURSOR": "c1", "MESSAGE": "\x1b[32mboot ok\x1b[0m", "PRIORITY": "6"})]
        lines_after = lines + [json.dumps({"__CURSOR": "c2", "MESSAGE": "\x1b[32msteady\x1b[0m", "PRIORITY": "6"})]
        hashes_704 = {str(i): "a" * 64 for i in range(audit.ODIN3_FULL_VDF_COUNT)}
        snap_a = {
            "version": 2,
            "boot": "boot-704",
            "begin": 10.0,
            "end": 11.0,
            "kernel": {"ok": True, "data": audit.parse_kernel(lines)},
            "guards": {"ok": True, "data": {"wrappers_with_sleep": {"systemd": True, "kde": True}}},
            "vdf": {"ok": True, "data": {"scope": ["s"], "hashes": dict(hashes_704)}},
            "npu_snapshot": {"ok": True, "data": {"root": [1, 2], "hashes": {"preset": "b" * 64}}},
        }
        snap_b = dict(
            snap_a,
            begin=12.0,
            end=13.0,
            kernel={"ok": True, "data": audit.parse_kernel(lines_after, 1)},
        )
        watch = {"boot": "boot-704", "path": str(audit.NPU), "root": [1, 2], "start": 9.0, "end": 14.0,
                 "complete": True, "events": 0}
        report_704 = audit.compare(snap_a, snap_b, watch, require_full_vdf=True, expected_vdf_count=704)
        self.assertEqual(report_704["overall"], "PASS")
        self.assertEqual(report_704["checks"]["vdf"]["status"], "PASS")
        # Under default legacy 289 count, 704 != 289 stays strict UNKNOWN unless 704 is specified.
        report_default = audit.compare(snap_a, snap_b, watch, require_full_vdf=True)
        self.assertEqual(report_default["checks"]["vdf"]["status"], "UNKNOWN")


class DynamicShaAndHelperTests(unittest.TestCase):
    def test_check_helper_dynamic_sha_never_blocks_on_stale_pin(self):
        with tempfile.TemporaryDirectory() as td:
            helper = Path(td) / "decky_common.py"
            payload = b"def read_snapshot(path):\n    return {'screen': 'Tab'}\n"
            helper.write_bytes(payload)
            expected_sha = hashlib.sha256(payload).hexdigest()
            self.assertNotEqual(expected_sha, q.LEGACY_DECKY_COMMON_REFERENCE)

            info = q.inspect_helper(helper)
            self.assertEqual(info["mode"], "dynamic")
            self.assertEqual(info["sha256"], expected_sha)
            self.assertEqual(info["size"], len(payload))
            self.assertTrue(info["syntax_ok"])
            self.assertFalse(info["executed"])
            self.assertFalse(info["matches_legacy_reference"])

            # Explicit pin succeeds on exact match and blocks on mismatch.
            pinned = q.inspect_helper(helper, expected_sha256=expected_sha)
            self.assertEqual(pinned["mode"], "explicit_pin")
            with self.assertRaisesRegex(q.Blocked, "helper.sha256_mismatch"):
                q.inspect_helper(helper, expected_sha256="b" * 64)

            # Invalid Python syntax is rejected without executing.
            bad = Path(td) / "broken.py"
            bad.write_text("def broken(:\n", encoding="utf-8")
            with self.assertRaisesRegex(q.Blocked, "helper.invalid_python"):
                q.inspect_helper(bad)

            # CLI check-helper works dynamically.
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                self.assertEqual(q.main(["check-helper", str(helper)]), 0)
            cli_info = json.loads(out.getvalue())
            self.assertEqual(cli_info["sha256"], expected_sha)
            self.assertEqual(cli_info["mode"], "dynamic")

    def test_workflow_accepts_dynamic_helper_sha_and_honors_optional_explicit_pin(self):
        data = q.example()
        plan, receipt = data["plan"], data["receipt"]
        fresh_sha = "c" * 64
        self.assertNotEqual(fresh_sha, q.LEGACY_DECKY_COMMON_REFERENCE)
        adapter = q._SyntheticAdapter(plan, receipt, "none", helper_sha=fresh_sha)
        backup = q._SyntheticBackup(plan)
        result = q.run_workflow(plan, adapter, backup=backup)
        self.assertTrue(result["ok"])
        self.assertEqual(result["receipt"]["helper_sha256"], fresh_sha)

        # If a plan explicitly opts into helper_sha256, mismatch blocks before switch.
        plan_pinned = deepcopy(plan)
        plan_pinned["helper_sha256"] = "d" * 64
        adapter2 = q._SyntheticAdapter(plan_pinned, receipt, "none", helper_sha=fresh_sha)
        adapter2.switch = mock.Mock(wraps=adapter2.switch)
        res2 = q.run_workflow(plan_pinned, adapter2, backup=q._SyntheticBackup(plan_pinned))
        self.assertFalse(res2["ok"])
        self.assertEqual(res2["errors"], ["helper.sha256_mismatch"])
        adapter2.switch.assert_not_called()

    def test_measure_file_pin_dynamic_regular_file(self):
        with tempfile.TemporaryDirectory() as td:
            f = Path(td) / "aurora.wave89"
            data = b"\x7fELF-synthetic-wave89"
            f.write_bytes(data)
            pin = q.measure_file_pin(f, require_executable=False)
            self.assertEqual(pin["sha256"], hashlib.sha256(data).hexdigest())
            self.assertEqual(pin["size"], len(data))
            self.assertRegex(pin["mode"], r"^0o[0-7]{3}$")


class FivePillarRedlineAuditTests(unittest.TestCase):
    def _write_manifest(self, root, manifest_file, rel_files, *, wrap_ansi=False):
        lines = []
        for rel, content in rel_files:
            full = root / rel
            full.parent.mkdir(parents=True, exist_ok=True)
            full.write_bytes(content)
            h = hashlib.sha256(content).hexdigest()
            line = f"{h}  {rel}"
            if wrap_ansi:
                line = f"\x1b[32m{h}\x1b[0m  {rel}"
            lines.append(line)
        manifest_file.write_text("\n".join(lines) + "\n", encoding="utf-8")

    def test_manifest_bundle_enforces_canonical_704_4085_421_defaults_and_detects_tamper(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td) / "src"
            mdir = Path(td) / "manifests"
            root.mkdir()
            mdir.mkdir()
            vdf_m = mdir / "vdf.sha256"
            ud_m = mdir / "userdata.sha256"
            sav_m = mdir / "saves.sha256"
            self._write_manifest(root, vdf_m, [("cfg/localconfig.vdf", b"vdf1"), ("cfg/shortcuts.vdf", b"vdf2")], wrap_ansi=True)
            self._write_manifest(root, ud_m, [("ud/u1.bin", b"u1"), ("ud/u2.bin", b"u2"), ("ud/empty.tmp", b"")])
            self._write_manifest(root, sav_m, [("saves/s1.sav", b"s1")])

            # Empty executable artifacts are still rejected by measure_file_pin(..., allow_empty=False).
            with self.assertRaisesRegex(q.Blocked, "artifact.size_out_of_bounds"):
                q.measure_file_pin(root / "ud/empty.tmp", require_executable=False, allow_empty=False)

            # Under canonical defaults (704/4085/421), a truncated manifest MUST fail count_ok.
            strict_default = q.verify_manifest_bundle({"vdf": vdf_m, "userdata": ud_m, "saves": sav_m}, root_dir=root)
            self.assertFalse(strict_default["all_ok"])
            self.assertEqual(strict_default["manifests"]["vdf"]["expected_count"], 704)
            self.assertEqual(strict_default["manifests"]["userdata"]["expected_count"], 4085)
            self.assertEqual(strict_default["manifests"]["saves"]["expected_count"], 421)
            self.assertFalse(strict_default["manifests"]["vdf"]["count_ok"])

            # With matching explicit expected_counts, ANSI-wrapped manifest passes cleanly.
            ok_bundle = q.verify_manifest_bundle(
                {"vdf": vdf_m, "userdata": ud_m, "saves": sav_m},
                expected_counts={"vdf": 2, "userdata": 3, "saves": 1},
                root_dir=root,
            )
            self.assertTrue(ok_bundle["all_ok"])
            self.assertEqual(ok_bundle["manifests"]["vdf"]["matched"], 2)

            # Mutating 1 byte of a VDF immediately fails verification.
            (root / "cfg/localconfig.vdf").write_bytes(b"vdfX")
            bad_bundle = q.verify_manifest_bundle(
                {"vdf": vdf_m, "userdata": ud_m, "saves": sav_m},
                expected_counts={"vdf": 2, "userdata": 3, "saves": 1},
                root_dir=root,
            )
            self.assertFalse(bad_bundle["all_ok"])
            self.assertEqual(bad_bundle["manifests"]["vdf"]["fail_lines"], 1)

    def test_sway_continuity_dynamic_pid_and_ansi_pgrep(self):
        before = {
            "boot_id": "11111111-2222-4333-8444-555555555555",
            "sway_pid": 99123,
            "sway_starttime": 887766,
            "session": "qa-live",
        }
        after = dict(before)
        res = q.check_sway_continuity(before, after, observed_pids_text="\x1b[36m99123\x1b[0m\r\n")
        self.assertTrue(res["ok"])
        self.assertEqual(res["observed_pids"], [99123])

        # Drift in PID, starttime, or multiple live Sway PIDs fails cleanly.
        res_pid = q.check_sway_continuity(before, dict(after, sway_pid=99124))
        self.assertFalse(res_pid["ok"])
        self.assertIn("sway_pid_changed", res_pid["reasons"])
        res_multi = q.check_sway_continuity(before, after, observed_pids_text="99123\n99999\n")
        self.assertFalse(res_multi["ok"])
        self.assertIn("live_sway_pid_mismatch", res_multi["reasons"])

    def test_kernel_dpu_comparison_strips_ansi_and_checks_deltas(self):
        base_log = "\x1b[2mboot ok\x1b[0m\n\x1b[32mdpu enc35 0 errors\x1b[0m\nold dpu_plane_atomic_update\n"
        clean_after = base_log + "\x1b[32msteady frame\x1b[0m\n"
        ok = q.compare_kernel_dpu(base_log, clean_after, before_cursor="cur-1", after_cursor="cur-2")
        self.assertTrue(ok["ok"])
        self.assertEqual(ok["status"], "PASS")
        self.assertEqual(ok["deltas"], dict.fromkeys(q.DPU_FIELDS, 0))

        # New ANSI-colored lut_skip / enc35 fault fails immediately.
        for bad_line, field in (
            ("\x1b[31mmsm_dpu: dpu_plane_atomic_update timeout\x1b[0m", "dpu_plane_atomic_update"),
            ("\x1b[31mlut_skip\x1b[0m", "lut_skip"),
            ("\x1b[31mpipe LUT load timed out\x1b[0m", "lut_timeout"),
            ("\x1b[31m[drm] ERROR: enc35 fault\x1b[0m", "enc35"),
        ):
            with self.subTest(field=field):
                bad = q.compare_kernel_dpu(base_log, base_log + bad_line + "\n",
                                           before_cursor="cur-1", after_cursor="cur-2")
                self.assertFalse(bad["ok"])
                self.assertEqual(bad["status"], "FAIL")
                self.assertEqual(bad["deltas"][field], 1)

        # Truncated journal or non-continuous window returns UNKNOWN (never PASS).
        trunc = q.compare_kernel_dpu(base_log, "boot ok\n")
        self.assertEqual(trunc["status"], "UNKNOWN")
        self.assertEqual(trunc["reason"], "dpu.journal_truncated")
        noncont = q.compare_kernel_dpu(base_log, clean_after, continuous=False)
        self.assertEqual(noncont["status"], "UNKNOWN")

    def test_audit_s0_redlines_cli_and_15_line_summary_budget(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td) / "src"
            mdir = Path(td) / "m"
            root.mkdir()
            mdir.mkdir()
            vdf_m, ud_m, sav_m = mdir / "vdf.sha", mdir / "ud.sha", mdir / "sav.sha"
            self._write_manifest(root, vdf_m, [("a.vdf", b"a")])
            self._write_manifest(root, ud_m, [("u.bin", b"u")])
            self._write_manifest(root, sav_m, [("s.sav", b"s")])
            ident = {
                "boot_id": "c2c2c2c2-a1a1-4321-a123-123456789aba",
                "sway_pid": 61791,
                "sway_starttime": 12345,
                "session": "qa-test",
            }
            bi = mdir / "before_id.json"
            ai = mdir / "after_id.json"
            kb = mdir / "kb.log"
            ka = mdir / "ka.log"
            sp = mdir / "sway.txt"
            bi.write_text(json.dumps(ident), encoding="utf-8")
            ai.write_text(json.dumps(ident), encoding="utf-8")
            kb.write_text("\x1b[32mok\x1b[0m\n", encoding="utf-8")
            ka.write_text("\x1b[32mok\x1b[0m\nsteady\n", encoding="utf-8")
            sp.write_text("\x1b[36m61791\x1b[0m\n", encoding="utf-8")

            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                rc = q.main([
                    "audit-redlines",
                    "--before-identity", str(bi),
                    "--after-identity", str(ai),
                    "--vdf", str(vdf_m), "--vdf-count", "1",
                    "--userdata", str(ud_m), "--userdata-count", "1",
                    "--saves", str(sav_m), "--saves-count", "1",
                    "--root-dir", str(root),
                    "--kernel-before", str(kb),
                    "--kernel-after", str(ka),
                    "--sway-pids", str(sp),
                ])
            self.assertEqual(rc, 0)
            lines = out.getvalue().splitlines()
            self.assertLessEqual(len(lines), 15)
            self.assertTrue(lines[0].startswith("S0_REDLINES=PASS"))
            self.assertEqual("\n".join(lines), q.strip_ansi("\n".join(lines)))


class LifecycleAndByteBackupTests(unittest.TestCase):
    def assert_blocked(self, expect, change):
        data = q.example()
        p, r = data["plan"], data["receipt"]
        change(p, r)
        backup = q._SyntheticBackup(p)
        backup.capture()
        with self.assertRaisesRegex(q.Blocked, expect):
            q.validate(p, r, backup=backup)

    def test_example_uses_704_4085_421_and_validates_synthetic(self):
        data = q.example()
        p, r = data["plan"], data["receipt"]
        self.assertEqual(p["vdf_count"], 704)
        self.assertEqual(p["backup"]["userdata_count"], 4085)
        self.assertEqual(p["backup"]["saves_count"], 421)
        backup = q._SyntheticBackup(p)
        backup.capture()
        lines = q.validate(p, r, backup=backup)
        self.assertEqual(lines[0], "SYNTHETIC_CONSISTENT")
        self.assertLessEqual(len(lines), 15)
        self.assertIn("VDF:704 userdata:4085 saves:421", lines[2])

    def test_rejects_unknown_screen_ansi_screen_and_missing_backup(self):
        for screen in (None, "", " ", "Unknown", "UNKNOWN", "\x1b[32mTab\x1b[0m"):
            with self.subTest(screen=screen):
                self.assert_blocked(
                    "switched.screen_unverified",
                    lambda p, r: r["switched"]["state"].update(screen=screen),
                )
        data = q.example()
        with self.assertRaisesRegex(q.Blocked, r"^backup\.required$"):
            q.validate(data["plan"], data["receipt"])

    def test_rejects_vdf_userdata_saves_and_dpu_regressions(self):
        self.assert_blocked("after.redline.vdf_count", lambda p, r: r["redline_after"].update(vdf_count=703))
        self.assert_blocked("after.redline.userdata_count", lambda p, r: r["redline_after"].update(userdata_count=4084))
        self.assert_blocked("after.redline.saves_count", lambda p, r: r["redline_after"].update(saves_count=420))
        self.assert_blocked("redline.changed", lambda p, r: r["redline_after"].update(saves_digest="1" * 64))
        self.assert_blocked("dpu.nonzero", lambda p, r: r["dpu"]["counts"].update(lut_skip=1))

    def test_rehearsal_fault_matrix_and_cli_bounds(self):
        ok = q.rehearse("none")
        self.assertTrue(ok["ok"])
        self.assertEqual(ok["active"], "wave42g")
        self.assertEqual(ok["events"], ["snapshot", "switch", "case", "restore.guard",
                                        "restore", "redline", "restored.verified"])

        for fault in ("switch_error", "case_error", "case_exception"):
            with self.subTest(fault=fault):
                res = q.rehearse(fault)
                self.assertFalse(res["ok"])
                self.assertEqual(res["active"], "wave42g")
                self.assertEqual(res["events"][-4:], ["restore.guard", "restore", "redline", "restored.verified"])

        for fault in ("identity", "prompt", "restore_pin"):
            with self.subTest(fault=fault):
                res = q.rehearse(fault)
                self.assertFalse(res["ok"])
                self.assertNotIn("restore", res["events"])
                self.assertIn("redline", res["events"])

        for args, expected_rc in ((["plan"], 0), (["rehearse"], 0), (["rehearse", "--fault", "case_exception"], 2)):
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                self.assertEqual(q.main(args), expected_rc)
            self.assertLessEqual(len(out.getvalue().splitlines()), 15)

    def test_byte_backup_rejects_volatile_root_and_verifies_roundtrip(self):
        with tempfile.TemporaryDirectory() as td:
            base = Path(td).resolve()
            src = base / "source"
            bak = base / "durable-bak"
            src.mkdir()
            bak.mkdir(mode=0o700)
            (src / "config").mkdir()
            (src / "saves").mkdir()
            f_vdf = src / "config" / "localconfig.vdf"
            f_ud = src / "config" / "userdata.dat"
            f_sav = src / "saves" / "slot1.sav"
            f_vdf.write_bytes(b"vdf-bytes")
            f_ud.write_bytes(b"userdata-bytes")
            f_sav.write_bytes(b"save-bytes")
            inv = {
                "schema": 1,
                "files": [
                    {"path": "config/localconfig.vdf", "kinds": ["vdf"],
                     "sha256": hashlib.sha256(b"vdf-bytes").hexdigest(), "size": 9},
                    {"path": "config/userdata.dat", "kinds": ["userdata"],
                     "sha256": hashlib.sha256(b"userdata-bytes").hexdigest(), "size": 14},
                    {"path": "saves/slot1.sav", "kinds": ["saves"],
                     "sha256": hashlib.sha256(b"save-bytes").hexdigest(), "size": 10},
                ],
            }
            data = q.example()
            plan = data["plan"]
            plan["vdf_count"] = 1
            plan["backup"] = {
                "inventory_sha256": q.digest(inv),
                "userdata_count": 1,
                "saves_count": 1,
            }

            # Temp directory itself MUST be rejected as volatile root!
            with self.assertRaisesRegex(q.Blocked, "backup.volatile_root"):
                q.ByteBackup(plan, inv, src, bak)

            # With durable-root check mocked for temp fixture, full capture/drift/restore cycle works.
            with mock.patch.object(q, "volatile_backup_root", return_value=False), \
                 mock.patch.object(q, "verified_backup_mount", return_value=None):
                store = q.ByteBackup(plan, inv, src, bak)
                token = store.capture()
                self.assertEqual(store.verify(), token)
                # Mutate source -> verify() blocks, verify_snapshot() still passes restore-guard.
                f_vdf.write_bytes(b"vdf-DRIFT")
                with self.assertRaisesRegex(q.Blocked, "backup.original_bytes_mismatch"):
                    store.verify()
                self.assertEqual(store.verify_snapshot(), token)
                # Restore original bytes -> verify() succeeds again.
                f_vdf.write_bytes(b"vdf-bytes")
                self.assertEqual(store.verify(), token)


if __name__ == "__main__":
    unittest.main()
