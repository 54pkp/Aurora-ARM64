"""Offline unit tests for evergreen S0-QA qa_run_wrapper and redline_audit hardening."""

import contextlib
from copy import deepcopy
import hashlib
import io
import json
import os
from pathlib import Path
import tempfile
import time
import types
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
        # Charter Rule 19: passing boot + cases + redlines keeps candidate wave N parked running!
        ok = q.rehearse("none")
        self.assertTrue(ok["ok"])
        self.assertEqual(ok["active"], "wave111")
        self.assertEqual(ok["parked_wave"], "wave111")
        self.assertEqual(ok["latest_verified_wave"], "wave111")
        self.assertFalse(ok["rollback_triggered"])
        self.assertEqual(
            ok["events"],
            ["snapshot", "switch", "case", "redline", "restore.guard", "park_candidate", "promoted.verified"],
        )

        # Rolling waves advance monotonically without hardcoded wave42g.
        ok_custom = q.rehearse("none", baseline_wave="wave112", candidate_wave="wave113")
        self.assertTrue(ok_custom["ok"])
        self.assertEqual(ok_custom["active"], "wave113")
        self.assertFalse(ok_custom["rollback_triggered"])

        # Candidate startup/redline/journal faults roll back strictly to previous_verified_wave.
        for fault in ("switch_error", "redline", "journal"):
            with self.subTest(fault=fault):
                res = q.rehearse(fault)
                self.assertFalse(res["ok"])
                self.assertEqual(res["active"], "wave110")
                self.assertEqual(res["parked_wave"], "wave110")
                self.assertTrue(res["rollback_triggered"])
                self.assertEqual(res["events"][-4:], ["redline", "restore.guard", "rollback", "restored.verified"])

        # Ordinary feature-case failure parks candidate without verifying/promoting/rolling back.
        for fault in ("case_error","case_exception"):
            with self.subTest(fault=fault):
                res=q.rehearse(fault)
                self.assertFalse(res["ok"])
                self.assertEqual(res["active"],"wave111")
                self.assertEqual(res["parked_wave"],"wave111")
                self.assertEqual(res["latest_verified_wave"],"wave110")
                self.assertFalse(res["rollback_triggered"])
                self.assertIn("park_candidate_unverified",res["events"])
                self.assertNotIn("rollback",res["events"])

        # Post-park Tab/Home mismatch on candidate triggers fallback rollback to previous_verified_wave (N-1).
        res_state = q.rehearse("restore_state")
        self.assertFalse(res_state["ok"])
        self.assertEqual(res_state["active"], "wave110")
        self.assertTrue(res_state["rollback_triggered"])
        self.assertIn("rollback", res_state["events"])

        # Unsafe restore guard blocks both park and rollback while still recording redline audit.
        for fault in ("identity", "prompt", "restore_pin"):
            with self.subTest(fault=fault):
                res = q.rehearse(fault)
                self.assertFalse(res["ok"])
                self.assertNotIn("park_candidate", res["events"])
                self.assertNotIn("rollback", res["events"])
                self.assertIn("redline", res["events"])

        for args, expected_rc in ((["plan"], 0), (["rehearse"], 0), (["rehearse", "--fault", "case_exception"], 2)):
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                self.assertEqual(q.main(args), expected_rc)
            self.assertLessEqual(len(out.getvalue().splitlines()), 15)

    def test_w52_portable_stamp_keeps_exact_path_descriptor_and_time_witnesses(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td).resolve()
            path = root / "fixture.bin"
            path.write_bytes(b"original")
            # Force different write time without relying on a sleep or a
            # filesystem-clock granularity. Path and fd still refer to one object.
            original = path.lstat()
            os.utime(path, ns=(original.st_atime_ns, original.st_mtime_ns - 2_000_000_000))
            before = path.lstat()
            with path.open("rb") as f:
                opened = os.fstat(f.fileno())
                pin = q.file_stamp(before, path=path)
                self.assertEqual(pin, q.file_stamp(opened, fd=f.fileno()))
                self.assertEqual(f.read(), b"original")
                self.assertEqual(pin, q.file_stamp(os.fstat(f.fileno()), fd=f.fileno()))
            self.assertEqual(pin, q.file_stamp(path.lstat(), path=path))
            self.assertEqual(q.measure_file_pin(path)["sha256"], hashlib.sha256(b"original").hexdigest())
            root_pin = q.file_stamp(root.lstat(), path=root)
            self.assertEqual(root_pin, q.file_stamp(root.lstat(), path=root))
            # Another object with same bytes, length, and write time must
            # never be accepted as the first object's canonical path stamp.
            other = root / "different.bin"
            other.write_bytes(b"original")
            os.utime(other, ns=(before.st_atime_ns, before.st_mtime_ns))
            self.assertNotEqual(pin, q.file_stamp(other.lstat(), path=other))
            if os.name == "nt":
                with self.assertRaisesRegex(q.Blocked, "^artifact.stamp_identity_changed$"):
                    q.file_stamp(before, path=other)
            else:
                self.assertEqual(pin, (opened.st_dev, opened.st_ino, opened.st_mode,
                    opened.st_nlink, opened.st_size, opened.st_mtime_ns, opened.st_ctime_ns))
            changed = path.lstat()
            os.utime(path, ns=(changed.st_atime_ns, changed.st_mtime_ns - 2_000_000_000))
            self.assertNotEqual(pin, q.file_stamp(path.lstat(), path=path))

    def test_w52_wrapper_retains_change_clock_after_same_size_write_and_restored_mtime(self):
        with tempfile.TemporaryDirectory() as td:
            path = Path(td).resolve() / "fixture.bin"
            path.write_bytes(b"original")
            initial = path.lstat()
            path_before = q.file_stamp(initial, path=path)
            time.sleep(0.025)
            path.write_bytes(b"replaced")
            os.utime(path, ns=(initial.st_atime_ns, initial.st_mtime_ns))
            changed = path.lstat()
            self.assertEqual((changed.st_dev, changed.st_ino, changed.st_size, changed.st_mtime_ns),
                             (initial.st_dev, initial.st_ino, initial.st_size, initial.st_mtime_ns))
            path_after = q.file_stamp(changed, path=path)
            with path.open("rb") as f:
                current = os.fstat(f.fileno())
                self.assertEqual(path_after, q.file_stamp(current, fd=f.fileno()))
                if os.name == "nt":
                    # Exercise missing birthtime explicitly on both interpreters.
                    legacy = types.SimpleNamespace(**{
                        field: getattr(current, field) for field in
                        ("st_dev", "st_ino", "st_mode", "st_nlink", "st_size", "st_mtime_ns",
                         "st_file_attributes", "st_reparse_tag")
                    }, st_ctime_ns=path_after[6])
                    self.assertEqual(path_after, q.file_stamp(legacy, fd=f.fileno()))
                    with self.assertRaisesRegex(q.Blocked, "^artifact.stamp_identity_unavailable$"):
                        q.file_stamp(legacy)
            self.assertEqual(path_before[:-1], path_after[:-1])
            self.assertNotEqual(path_before, path_after)

    def test_w52_windows_stamp_keeps_birth_and_true_change_without_tolerance(self):
        # Exercise the exact Windows compatibility helper with synthetic
        # independent clocks, no global platform monkeypatch and no OS I/O.
        attrs = dict(st_dev=1, st_ino=2, st_mode=0o100600, st_nlink=1,
                     st_size=32, st_mtime_ns=1000, st_birthtime_ns=500,
                     st_file_attributes=32, st_reparse_tag=0)
        creation_alias = types.SimpleNamespace(**attrs, st_ctime_ns=500)
        changed = types.SimpleNamespace(**attrs, st_ctime_ns=1200)
        # On Linux the seven existing stamp fields must retain ctime
        # exactly; the Windows identity helper can still be tested.
        self.assertEqual(q._windows_stat_identity(creation_alias), q._windows_stat_identity(changed))
        for field, value in (("st_ino", 3), ("st_nlink", 2), ("st_size", 33),
                             ("st_mode", 0o100444), ("st_mtime_ns", 1001),
                             ("st_birthtime_ns", 501)):
            altered = types.SimpleNamespace(**{**attrs, field: value}, st_ctime_ns=1200)
            self.assertNotEqual(q._windows_stat_identity(creation_alias), q._windows_stat_identity(altered))
        reparse = types.SimpleNamespace(**{**attrs, "st_file_attributes": 0x420,
                                          "st_reparse_tag": 0xA000000C}, st_ctime_ns=1200)
        with self.assertRaisesRegex(q.Blocked, "^artifact.stamp_identity_unavailable$"):
            q._windows_stat_identity(reparse)
        if os.name == "nt":
            with mock.patch.object(q, "_windows_path_fstat", return_value=changed):
                pin = q.file_stamp(creation_alias, path=Path("synthetic"))
                self.assertEqual(pin, q.file_stamp(changed))
                self.assertIn(500, pin)
                self.assertEqual(pin[-1], 1200)
                # ChangeTime is not discarded or rounded when both values
                # are already descriptor-format observations.
                later = types.SimpleNamespace(**attrs, st_ctime_ns=1201)
                self.assertNotEqual(pin, q.file_stamp(later))
                prior_change = types.SimpleNamespace(**attrs, st_ctime_ns=1199)
                with self.assertRaisesRegex(q.Blocked, "^artifact.stamp_time_changed$"):
                    q.file_stamp(prior_change, path=Path("synthetic"))
            other = types.SimpleNamespace(**{**attrs, "st_ino": 3}, st_ctime_ns=1200)
            with mock.patch.object(q, "_windows_path_fstat", return_value=other):
                with self.assertRaisesRegex(q.Blocked, "^artifact.stamp_identity_changed$"):
                    q.file_stamp(creation_alias, path=Path("synthetic"))
        else:
            self.assertNotEqual(q.file_stamp(creation_alias), q.file_stamp(changed))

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


def _systemd_quote(token):
    escaped = token.replace("\\", "\\\\").replace('"', '\\"')
    if any(c in token for c in (' ', '\t', '"', ';')):
        return f'"{escaped}"'
    return escaped


class FakeSystemdUserManager:
    """In-memory simulator of `systemctl --user` and `systemd-run --user` (including `--collect` unload)."""

    def __init__(self, *, wrap_ansi=False, on_stop=None, on_start=None,
                 collect_race_on_start=False, crash_on_start=False):
        self.units = {}
        self.commands = []
        self.next_pid = 1805000
        self.wrap_ansi = wrap_ansi
        self.on_stop = on_stop
        self.on_start = on_start
        self.collect_race_on_start = collect_race_on_start
        self.crash_on_start = crash_on_start

    def seed_unit(
        self,
        unit,
        *,
        exec_start,
        working_directory=None,
        environment=None,
        environment_files=None,
        transient=True,
        collect=True,
        active_state="active",
        sub_state="running",
        description=None,
        timeout_stop=None,
    ):
        name = q.normalize_systemd_unit_name(unit)
        self.next_pid += 1
        self.units[name] = {
            "id": name,
            "load_state": "loaded",
            "active_state": active_state,
            "sub_state": sub_state,
            "main_pid": self.next_pid if active_state == "active" else 0,
            "transient": transient,
            "collect": collect,
            "exec_start": list(exec_start),
            "working_directory": working_directory,
            "environment": list(environment or []),
            "environment_files": list(environment_files or []),
            "description": description,
            "timeout_stop": timeout_stop,
        }
        return name

    def _format_show(self, name):
        u = self.units.get(name)
        if u is None:
            lines = [
                f"Id={name}",
                "LoadState=not-found",
                "ActiveState=inactive",
                "SubState=dead",
                "MainPID=0",
                "Transient=no",
                "CollectMode=inactive",
                "WorkingDirectory=",
                "Environment=",
                "EnvironmentFiles=",
                "ExecStartEx=",
                "ExecStart=",
                f"Description={name}",
                "TimeoutStopUSec=",
            ]
        else:
            argv_ex = " ".join(_systemd_quote(t) for t in u["exec_start"])
            argv_plain = " ".join(u["exec_start"])
            path = u["exec_start"][0]
            env_str = " ".join(_systemd_quote(e) for e in u["environment"])
            ef_parts = []
            for ef in u["environment_files"]:
                if ef.startswith("-"):
                    ef_parts.append(f"{_systemd_quote(ef[1:])} (ignore_errors=yes)")
                else:
                    ef_parts.append(f"{_systemd_quote(ef)} (ignore_errors=no)")
            lines = [
                f"Id={u['id']}",
                f"LoadState={u['load_state']}",
                f"ActiveState={u['active_state']}",
                f"SubState={u['sub_state']}",
                f"MainPID={u['main_pid']}",
                f"Transient={'yes' if u['transient'] else 'no'}",
                f"CollectMode={'inactive-or-failed' if u['collect'] else 'inactive'}",
                f"WorkingDirectory={u['working_directory'] or ''}",
                f"Environment={env_str}",
                f"EnvironmentFiles={' '.join(ef_parts)}",
                (
                    f"ExecStartEx={{ path={path} ; argv[]={argv_ex} ; flags= ; "
                    f"start_time=[n/a] ; stop_time=[n/a] ; pid={u['main_pid']} ; code=(null) ; status=0/0 }}"
                ),
                (
                    f"ExecStart={{ path={path} ; argv[]={argv_plain} ; ignore_errors=no ; "
                    f"start_time=[n/a] ; stop_time=[n/a] ; pid={u['main_pid']} ; code=(null) ; status=0/0 }}"
                ),
                f"Description={u['description'] or u['id']}",
                f"TimeoutStopUSec={u['timeout_stop'] or ''}",
            ]
        text = "\n".join(lines) + "\n"
        if self.wrap_ansi:
            text = "\x1b[32m" + text.replace("\n", "\x1b[0m\n\x1b[32m") + "\x1b[0m"
        return text

    def __call__(self, argv, timeout=25):
        self.commands.append(list(argv))
        if argv[:2] == ["systemctl", "--user"]:
            action = argv[2]
            unit = q.normalize_systemd_unit_name(argv[3])
            if action == "show":
                return 0, self._format_show(unit), ""
            if action == "stop":
                u = self.units.get(unit)
                if u is None:
                    return 5, "", f"Failed to stop {unit}: Unit {unit} not loaded.\n"
                if self.on_stop is not None:
                    self.on_stop(unit)
                if u["transient"] and u["collect"]:
                    # Exact real-device QA-AGY009 behavior: --collect unloads transient unit on stop!
                    del self.units[unit]
                else:
                    u["active_state"] = "inactive"
                    u["sub_state"] = "dead"
                    u["main_pid"] = 0
                return 0, "", ""
            if action in ("start", "restart"):
                u = self.units.get(unit)
                if u is None:
                    # Exact QA-AGY009 failure: exit code 5 when unit was unloaded!
                    return 5, "", f"Failed to {action} {unit}: Unit {unit} not found.\n"
                if self.collect_race_on_start:
                    self.collect_race_on_start = False
                    del self.units[unit]
                    return 5, "", f"Failed to {action} {unit}: Unit {unit} not found.\n"
                self.next_pid += 1
                u["active_state"] = "active"
                u["sub_state"] = "running"
                u["main_pid"] = self.next_pid
                if self.on_start is not None:
                    self.on_start(unit, list(argv))
                return 0, "", ""
            if action == "reset-failed":
                u = self.units.get(unit)
                if u is None:
                    return 5, "", f"Failed to reset failed state of unit {unit}: Unit {unit} not loaded.\n"
                if u["transient"]:
                    del self.units[unit]
                else:
                    u["active_state"] = "inactive"
                    u["sub_state"] = "dead"
                    u["main_pid"] = 0
                return 0, "", ""
            return 1, "", f"unsupported systemctl action: {action}\n"

        if argv[:2] == ["systemd-run", "--user"]:
            unit_name = None
            collect = False
            cwd = None
            desc = None
            envs = []
            env_files = []
            timeout_stop = None
            idx = 2
            while idx < len(argv):
                tok = argv[idx]
                if tok == "--":
                    idx += 1
                    break
                if tok.startswith("--unit="):
                    unit_name = q.normalize_systemd_unit_name(tok.split("=", 1)[1])
                elif tok == "--collect":
                    collect = True
                elif tok.startswith("--working-directory="):
                    cwd = tok.split("=", 1)[1]
                elif tok.startswith("--description="):
                    desc = tok.split("=", 1)[1]
                elif tok.startswith("--setenv="):
                    envs.append(tok.split("=", 1)[1])
                elif tok.startswith("--property="):
                    prop = tok.split("=", 1)[1]
                    pk, _, pv = prop.partition("=")
                    if pk == "EnvironmentFile":
                        env_files.append(pv)
                    elif pk == "TimeoutStopSec":
                        timeout_stop = pv
                idx += 1
            exec_argv = argv[idx:]
            if not unit_name or not exec_argv:
                return 1, "", "missing unit or command\n"
            if unit_name in self.units:
                return 1, "", f"Failed to start transient service unit: Unit {unit_name} already exists.\n"
            self.seed_unit(
                unit_name,
                exec_start=exec_argv,
                working_directory=cwd,
                environment=envs,
                environment_files=env_files,
                transient=True,
                collect=collect,
                active_state="failed" if self.crash_on_start else "active",
                sub_state="failed" if self.crash_on_start else "running",
                description=desc,
                timeout_stop=timeout_stop,
            )
            if self.on_start is not None:
                self.on_start(unit_name, list(argv))
            return 0, f"Running as unit: {unit_name}\n", ""

        return 127, "", "unexpected command\n"


class TransientSystemdAndAppRonRestoreTests(unittest.TestCase):
    def test_collect_transient_unit_stop_unloads_and_recreates_idempotently_no_rc5(self):
        fake = FakeSystemdUserManager(wrap_ansi=True)
        orig_exec = ["/run/user/1000/agy-qa-sway/run-aurora.sh", "--profile", "Odin 3; QA"]
        orig_env = [
            "WAYLAND_DISPLAY=wayland-1",
            'AURORA_LABEL=Odin 3 "QA"',
            "SWAYSOCK=/run/user/1000/sway-ipc.1000.61791.sock",
        ]
        orig_ef = ["/run/user/1000/agy-qa-sway/aurora.env", "-/etc/aurora/optional.env"]
        fake.seed_unit(
            "agy-qa-aurora",
            exec_start=orig_exec,
            working_directory="/var/home/armada/Applications",
            environment=orig_env,
            environment_files=orig_ef,
            transient=True,
            collect=True,
            description="Aurora QA Session",
            timeout_stop="25s",
        )
        initial_pid = fake.units["agy-qa-aurora.service"]["main_pid"]

        # Confirm the exact QA-AGY009 failure mode: stopping a --collect unit unloads it so raw start returns rc=5.
        captured_before = q.capture_systemd_unit_spec("agy-qa-aurora", runner=fake)
        self.assertEqual(captured_before["exec_start"], orig_exec)
        self.assertEqual(captured_before["working_directory"], "/var/home/armada/Applications")
        self.assertEqual(captured_before["environment"], orig_env)
        self.assertEqual(captured_before["environment_files"], orig_ef)
        self.assertTrue(captured_before["collect"])
        self.assertEqual(captured_before["properties"], ["TimeoutStopSec=25s"])

        # Restart via qa_run_wrapper: stop unloads --collect unit, then systemd-run --user recreates with rc=0!
        res = q.restart_systemd_unit("agy-qa-aurora", runner=fake)
        self.assertTrue(res["ok"])
        self.assertEqual(res["restart_rc"], 0)
        self.assertTrue(res["recreated"])
        self.assertEqual(res["method"], "systemd-run")
        self.assertTrue(res["stop"]["unloaded"])
        self.assertEqual(
            res["start"]["command"],
            [
                "systemd-run",
                "--user",
                "--unit=agy-qa-aurora",
                "--collect",
                "--description=Aurora QA Session",
                "--working-directory=/var/home/armada/Applications",
                "--setenv=WAYLAND_DISPLAY=wayland-1",
                '--setenv=AURORA_LABEL=Odin 3 "QA"',
                "--setenv=SWAYSOCK=/run/user/1000/sway-ipc.1000.61791.sock",
                "--property=EnvironmentFile=/run/user/1000/agy-qa-sway/aurora.env",
                "--property=EnvironmentFile=-/etc/aurora/optional.env",
                "--property=TimeoutStopSec=25s",
                "--",
                "/run/user/1000/agy-qa-sway/run-aurora.sh",
                "--profile",
                "Odin 3; QA",
            ],
        )
        recreated_unit = fake.units["agy-qa-aurora.service"]
        self.assertNotEqual(recreated_unit["main_pid"], initial_pid)
        self.assertEqual(recreated_unit["exec_start"], orig_exec)
        self.assertEqual(recreated_unit["working_directory"], "/var/home/armada/Applications")
        self.assertEqual(recreated_unit["environment"], orig_env)
        self.assertEqual(recreated_unit["environment_files"], orig_ef)
        self.assertTrue(recreated_unit["collect"])

        # Idempotency check 1: calling start_or_recreate while already active is a clean rc=0 no-op (no "already exists").
        res_noop = q.start_or_recreate_systemd_unit(res["spec"], force_recreate=False, runner=fake)
        self.assertEqual(res_noop["restart_rc"], 0)
        self.assertEqual(res_noop["method"], "already-active")
        self.assertFalse(res_noop["recreated"])

        # Idempotency check 2: force_recreate=True stops (unloading --collect) and recreates cleanly with rc=0.
        res_force = q.start_or_recreate_systemd_unit(res["spec"], force_recreate=True, runner=fake)
        self.assertEqual(res_force["restart_rc"], 0)
        self.assertEqual(res_force["method"], "systemd-run")
        self.assertTrue(res_force["recreated"])

        # Idempotency check 3: unit already stopped externally -> raw systemctl start WOULD be rc=5,
        # but wrapper handles stop rc=5 + recreates via systemd-run with restart_rc=0.
        self.assertEqual(fake(["systemctl", "--user", "stop", "agy-qa-aurora.service"])[0], 0)
        self.assertEqual(fake(["systemctl", "--user", "start", "agy-qa-aurora.service"])[0], 5)
        res_after_external_stop = q.restart_systemd_unit(
            "agy-qa-aurora.service",
            unit_spec=captured_before,
            runner=fake,
        )
        self.assertEqual(res_after_external_stop["stop"]["stop_rc"], 5)
        self.assertEqual(res_after_external_stop["restart_rc"], 0)
        self.assertTrue(res_after_external_stop["recreated"])
        self.assertEqual(res_after_external_stop["method"], "systemd-run")

    def test_systemd_failed_transient_reset_and_start_rc5_race_fallback(self):
        # A: Failed non-collect transient unit -> reset-failed unloads it -> systemd-run recreates with rc=0.
        fake_failed = FakeSystemdUserManager()
        fake_failed.seed_unit(
            "agy-qa-aurora",
            exec_start=["/run/user/1000/agy-qa-sway/run-aurora.sh"],
            transient=True,
            collect=False,
            active_state="failed",
            sub_state="failed",
        )
        spec = q.capture_systemd_unit_spec("agy-qa-aurora", runner=fake_failed)
        res = q.start_or_recreate_systemd_unit(spec, force_recreate=False, runner=fake_failed)
        self.assertEqual(res["restart_rc"], 0)
        self.assertTrue(res["recreated"])
        self.assertEqual(res["actions"], ["reset-failed", "systemd-run"])

        # B: Race where unit was loaded/inactive during `show` but collected before `systemctl start` (rc=5)
        # -> immediately falls back to `systemd-run --user` with rc=0.
        fake_race = FakeSystemdUserManager(collect_race_on_start=True)
        fake_race.seed_unit(
            "agy-qa-aurora",
            exec_start=["/run/user/1000/agy-qa-sway/run-aurora.sh"],
            transient=True,
            collect=False,
            active_state="inactive",
            sub_state="dead",
        )
        res_race = q.start_or_recreate_systemd_unit(spec, force_recreate=False, runner=fake_race)
        self.assertEqual(res_race["restart_rc"], 0)
        self.assertTrue(res_race["recreated"])
        self.assertEqual(res_race["method"], "systemd-run")
        self.assertEqual(res_race["actions"], ["systemctl-start", "systemd-run"])

        # C: Persistent non-transient unit starts cleanly via `systemctl --user start`.
        fake_persist = FakeSystemdUserManager()
        fake_persist.seed_unit(
            "aurora-persistent",
            exec_start=["/usr/bin/aurora"],
            transient=False,
            collect=False,
            active_state="active",
        )
        res_persist = q.restart_systemd_unit("aurora-persistent", runner=fake_persist)
        self.assertEqual(res_persist["restart_rc"], 0)
        self.assertFalse(res_persist["recreated"])
        self.assertEqual(res_persist["method"], "systemctl-start")

        # D: Missing spec on already-unloaded unit fails closed; crash on start fails loudly.
        empty_mgr = FakeSystemdUserManager()
        with self.assertRaisesRegex(q.Blocked, "systemd.unit_not_found"):
            q.restart_systemd_unit("agy-qa-aurora", runner=empty_mgr)
        crash_mgr = FakeSystemdUserManager(crash_on_start=True)
        with self.assertRaisesRegex(q.Blocked, "systemd.unit_not_active"):
            q.start_or_recreate_systemd_unit(spec, runner=crash_mgr)

    def test_systemd_parsers_and_spec_validation_reject_unsafe_inputs(self):
        # Unquoted ExecStart fallback works too.
        plain = "{ path=/run/user/1000/run.sh ; argv[]=/run/user/1000/run.sh --fast ; ignore_errors=no }"
        self.assertEqual(q.parse_systemd_exec_start(plain), ["/run/user/1000/run.sh", "--fast"])
        # Multiple ExecStart blocks and malformed quotes are rejected.
        with self.assertRaisesRegex(q.Blocked, "systemd.multiple_exec_start"):
            q.parse_systemd_exec_start("{ path=/bin/a ; argv[]=/bin/a } { path=/bin/b ; argv[]=/bin/b }")
        with self.assertRaisesRegex(q.Blocked, "systemd.malformed_quoted_tokens"):
            q.parse_systemd_environment('FOO="unterminated')
        # Invalid unit names and unsafe paths/commands are rejected.
        for bad_unit in ("", "../evil", "--unit", "foo.scope", "bad unit"):
            with self.subTest(bad_unit=bad_unit):
                with self.assertRaises(q.Blocked):
                    q.normalize_systemd_unit_name(bad_unit)
        with self.assertRaisesRegex(q.Blocked, "systemd.invalid_exec_start"):
            q.check_systemd_unit_spec({"unit": "agy-qa-aurora", "exec_start": ["relative/run.sh"]})
        with self.assertRaisesRegex(q.Blocked, "systemd.invalid_working_directory"):
            q.check_systemd_unit_spec({
                "unit": "agy-qa-aurora",
                "exec_start": ["/bin/true"],
                "working_directory": "/var/home/../etc",
            })
        with self.assertRaisesRegex(q.Blocked, "systemd.invalid_command"):
            q._run_systemd_cmd(["systemctl", "--system", "stop", "agy-qa-aurora.service"])
        with self.assertRaisesRegex(q.Blocked, "systemd.invalid_command"):
            q._run_systemd_cmd(["sh", "--user", "-c", "true"])

    def test_qa_agy008_stop_then_restore_app_ron_then_recreate_and_verify_sha(self):
        with tempfile.TemporaryDirectory() as td:
            base = Path(td).resolve()
            app_ron = base / "steaminrust" / "app.ron"
            app_ron.parent.mkdir()
            bak_dir = base / "durable-backups"
            bak_dir.mkdir(mode=0o700)
            app_ron_bak = bak_dir / "app.ron.orig"

            orig_bytes = b'(version: 42, display: "wayland", theme: "steam_dark", layout: "home")\n'
            baseline_sha = hashlib.sha256(orig_bytes).hexdigest()
            app_ron.write_bytes(orig_bytes)

            # Volatile temp root MUST be refused before durable mock.
            with self.assertRaisesRegex(q.Blocked, "backup.volatile_root"):
                q.seal_app_ron_backup(app_ron, app_ron_bak)

            with mock.patch.object(q, "volatile_backup_root", return_value=False), \
                 mock.patch.object(q, "verified_backup_mount", return_value=None):
                sealed = q.seal_app_ron_backup(app_ron, app_ron_bak)
                self.assertEqual(sealed["sha256"], baseline_sha)
                self.assertEqual(sealed["size"], len(orig_bytes))
                # Exclusive O_CREAT|O_EXCL refuses overwriting existing sealed backup.
                with self.assertRaisesRegex(q.Blocked, "backup.already_exists"):
                    q.seal_app_ron_backup(app_ron, app_ron_bak)

                # Simulate live QA run mutating app.ron on disk.
                app_ron.write_bytes(b'(version: 42, display: "xwayland", dirty: true)\n')

                timeline = []
                clobber_bytes = b'(version: 42, clobbered_by_graceful_shutdown: true)\n'
                alive_polls = iter([True, False])

                def simulate_aurora_shutdown_clobber(_unit):
                    # Exact QA-AGY008 root cause: Aurora flushes its dirty state to app.ron on SIGTERM!
                    app_ron.write_bytes(clobber_bytes)
                    timeline.append("aurora_shutdown_clobbered_app_ron")

                def simulate_aurora_startup(_unit, _cmd):
                    # By the time Aurora starts again, app.ron MUST already hold the restored original bytes!
                    self.assertEqual(app_ron.read_bytes(), orig_bytes)
                    timeline.append("aurora_started_with_restored_app_ron")

                def verify_clobber_present_before_app_ron_restore():
                    self.assertEqual(app_ron.read_bytes(), clobber_bytes)
                    timeline.append("post_stop_hook_saw_shutdown_clobber")

                fake = FakeSystemdUserManager(
                    on_stop=simulate_aurora_shutdown_clobber,
                    on_start=simulate_aurora_startup,
                )
                fake.seed_unit(
                    "agy-qa-aurora",
                    exec_start=["/run/user/1000/agy-qa-sway/run-aurora.sh"],
                    working_directory="/var/home/armada",
                    environment=["WAYLAND_DISPLAY=wayland-1", "AURORA_ODIN_SESSION=1"],
                    transient=True,
                    collect=True,
                )

                outcome = q.restore_aurora_and_app_ron(
                    "agy-qa-aurora.service",
                    app_ron_path=app_ron,
                    app_ron_backup_path=app_ron_bak,
                    app_ron_baseline_sha256=baseline_sha,
                    post_stop_restore=verify_clobber_present_before_app_ron_restore,
                    runner=fake,
                    sleep_fn=lambda _s: None,
                    is_process_alive=lambda: next(alive_polls, False),
                )

                self.assertTrue(outcome["ok"])
                self.assertEqual(outcome["restart_rc"], 0)
                self.assertTrue(outcome["unit_recreated"])
                self.assertEqual(outcome["unit_method"], "systemd-run")
                self.assertTrue(outcome["app_ron_sha_match"])
                self.assertEqual(outcome["app_ron"]["actual_sha256"], baseline_sha)
                self.assertEqual(app_ron.read_bytes(), orig_bytes)
                self.assertEqual(
                    outcome["events"],
                    ["stop_aurora", "post_stop_restore", "restore_app_ron", "start_aurora", "verify_app_ron"],
                )
                self.assertEqual(
                    timeline,
                    [
                        "aurora_shutdown_clobbered_app_ron",
                        "post_stop_hook_saw_shutdown_clobber",
                        "aurora_started_with_restored_app_ron",
                    ],
                )
                q.check_restoration(outcome["restoration"])

    def test_app_ron_restore_fails_loudly_on_post_start_mismatch_corrupt_backup_or_stop_timeout(self):
        with tempfile.TemporaryDirectory() as td:
            base = Path(td).resolve()
            app_ron = base / "app.ron"
            app_ron_bak = base / "app.ron.orig"
            orig_bytes = b'(version: 42, baseline: true)\n'
            baseline_sha = hashlib.sha256(orig_bytes).hexdigest()
            app_ron.write_bytes(orig_bytes)

            with mock.patch.object(q, "volatile_backup_root", return_value=False), \
                 mock.patch.object(q, "verified_backup_mount", return_value=None):
                q.seal_app_ron_backup(app_ron, app_ron_bak)

            # 1. Post-start mutation of app.ron MUST fail loudly with app_ron_sha_match=False!
            def mutate_on_start(_unit, _cmd):
                app_ron.write_bytes(b'(version: 42, mutated_after_start: true)\n')

            fake_mut = FakeSystemdUserManager(on_start=mutate_on_start)
            fake_mut.seed_unit(
                "agy-qa-aurora",
                exec_start=["/run/user/1000/agy-qa-sway/run-aurora.sh"],
                transient=True,
                collect=True,
            )
            with self.assertRaisesRegex(q.Blocked, r"^restore\.app_ron_sha_mismatch$") as ctx:
                q.restore_aurora_and_app_ron(
                    "agy-qa-aurora",
                    app_ron_path=app_ron,
                    app_ron_backup_path=app_ron_bak,
                    app_ron_baseline_sha256=baseline_sha,
                    runner=fake_mut,
                    sleep_fn=lambda _s: None,
                )
            self.assertFalse(ctx.exception.details["app_ron_sha_match"])
            self.assertEqual(ctx.exception.details["expected_sha256"], baseline_sha)
            self.assertNotEqual(ctx.exception.details["actual_sha256"], baseline_sha)

            # 2. Aurora refuses to exit -> stop timeout fails loudly BEFORE overwriting app.ron!
            dirty = b'(dirty_while_still_running: true)\n'
            app_ron.write_bytes(dirty)
            fake_stuck = FakeSystemdUserManager()
            fake_stuck.seed_unit(
                "agy-qa-aurora",
                exec_start=["/run/user/1000/agy-qa-sway/run-aurora.sh"],
                transient=True,
                collect=True,
            )
            ticks = iter([0.0, 0.5, 1.5])
            with self.assertRaisesRegex(q.Blocked, r"^systemd\.stop_timeout$"):
                q.restore_aurora_and_app_ron(
                    "agy-qa-aurora",
                    app_ron_path=app_ron,
                    app_ron_backup_path=app_ron_bak,
                    app_ron_baseline_sha256=baseline_sha,
                    runner=fake_stuck,
                    wait_timeout=1.0,
                    sleep_fn=lambda _s: None,
                    monotonic_fn=lambda: next(ticks, 99.0),
                    is_process_alive=lambda: True,
                )
            self.assertEqual(app_ron.read_bytes(), dirty)

            # 3. Corrupt backup is caught BEFORE stopping Aurora (zero `stop` command sent!).
            app_ron_bak.write_bytes(b'(corrupted_backup: true)\n')
            fake_live = FakeSystemdUserManager()
            fake_live.seed_unit(
                "agy-qa-aurora",
                exec_start=["/run/user/1000/agy-qa-sway/run-aurora.sh"],
                transient=True,
                collect=True,
            )
            with self.assertRaisesRegex(q.Blocked, r"^restore\.app_ron_backup_corrupt$"):
                q.restore_aurora_and_app_ron(
                    "agy-qa-aurora",
                    app_ron_path=app_ron,
                    app_ron_backup_path=app_ron_bak,
                    app_ron_baseline_sha256=baseline_sha,
                    runner=fake_live,
                )
            self.assertEqual(fake_live.commands, [])

            # 4. Symlink / reparse point at app.ron target is rejected.
            app_ron_bak.write_bytes(orig_bytes)
            reparse_stat = types.SimpleNamespace(st_mode=app_ron.stat().st_mode, st_file_attributes=0x400)
            orig_lstat = Path.lstat

            def fake_lstat(path_obj):
                if path_obj.resolve() == app_ron.resolve():
                    return reparse_stat
                return orig_lstat(path_obj)

            with mock.patch.object(Path, "lstat", fake_lstat):
                with self.assertRaisesRegex(q.Blocked, r"^backup\.path_kind$"):
                    q.restore_app_ron_from_backup(app_ron, app_ron_bak, baseline_sha)

    def test_restoration_validation_redline_audit_and_cli_integration(self):
        # check_restoration enforces restart_rc == 0 and app_ron_sha_match is True when present.
        q.check_restoration({
            "complete": True,
            "in_flight": False,
            "restart_rc": 0,
            "app_ron_sha_match": True,
            "unit_recreated": True,
            "unit_method": "systemd-run",
        })
        with self.assertRaisesRegex(q.Blocked, r"^restore\.restart_failed$"):
            q.check_restoration({"complete": True, "in_flight": False, "restart_rc": 5})
        with self.assertRaisesRegex(q.Blocked, r"^restore\.app_ron_sha_mismatch$"):
            q.check_restoration({"complete": True, "in_flight": False, "app_ron_sha_match": False})

        with tempfile.TemporaryDirectory() as td:
            base = Path(td).resolve()
            app_ron = base / "app.ron"
            app_ron_bak = base / "app.ron.orig"
            spec_file = base / "unit_spec.json"
            orig_bytes = b'(version: 99, qa: "cli")\n'
            app_ron.write_bytes(orig_bytes)
            baseline_sha = hashlib.sha256(orig_bytes).hexdigest()

            fake = FakeSystemdUserManager(
                on_stop=lambda _u: app_ron.write_bytes(b'(shutdown_clobber: true)\n'),
            )
            fake.seed_unit(
                "agy-qa-aurora",
                exec_start=["/run/user/1000/agy-qa-sway/run-aurora.sh"],
                working_directory="/var/home/armada",
                environment=["WAYLAND_DISPLAY=wayland-1"],
                transient=True,
                collect=True,
            )

            with mock.patch.object(q, "_default_systemd_runner", side_effect=fake), \
                 mock.patch.object(q, "volatile_backup_root", return_value=False), \
                 mock.patch.object(q, "verified_backup_mount", return_value=None):
                out_cap = io.StringIO()
                with contextlib.redirect_stdout(out_cap):
                    self.assertEqual(q.main(["capture-unit", "--unit", "agy-qa-aurora"]), 0)
                spec_file.write_text(out_cap.getvalue(), encoding="utf-8")

                out_bak = io.StringIO()
                with contextlib.redirect_stdout(out_bak):
                    self.assertEqual(
                        q.main(["backup-app-ron", "--app-ron", str(app_ron), "--backup", str(app_ron_bak)]),
                        0,
                    )
                self.assertEqual(json.loads(out_bak.getvalue())["sha256"], baseline_sha)

                out_res = io.StringIO()
                with contextlib.redirect_stdout(out_res):
                    rc = q.main([
                        "restore-unit",
                        "--unit", "agy-qa-aurora",
                        "--unit-spec", str(spec_file),
                        "--app-ron", str(app_ron),
                        "--app-ron-backup", str(app_ron_bak),
                        "--app-ron-sha256", baseline_sha,
                    ])
                self.assertEqual(rc, 0)
                payload = json.loads(out_res.getvalue())
                self.assertEqual(payload["restart_rc"], 0)
                self.assertTrue(payload["unit_recreated"])
                self.assertTrue(payload["app_ron_sha_match"])
                self.assertEqual(app_ron.read_bytes(), orig_bytes)

                # CLI restore-unit fails loudly (rc=2) if post-start app.ron mismatches baseline.
                fake.on_start = lambda _u, _c: app_ron.write_bytes(b'(bad_after_start: true)\n')
                out_fail = io.StringIO()
                with contextlib.redirect_stdout(out_fail):
                    rc_fail = q.main([
                        "restore-unit",
                        "--unit", "agy-qa-aurora",
                        "--unit-spec", str(spec_file),
                        "--app-ron", str(app_ron),
                        "--app-ron-backup", str(app_ron_bak),
                        "--app-ron-sha256", baseline_sha,
                    ])
                self.assertEqual(rc_fail, 2)
                self.assertIn("BLOCKED: restore.app_ron_sha_mismatch", out_fail.getvalue())

            # audit_s0_redlines surfaces both app_ron_sha_match and restart_rc within 15-line budget.
            ident = {
                "boot_id": "c2c2c2c2-a1a1-4321-a123-123456789aba",
                "sway_pid": 61791,
                "sway_starttime": 12345,
                "session": "qa-test",
            }
            manifests = {
                "all_ok": True,
                "manifests": {
                    "vdf": {"ok": True, "matched": 704, "total": 704, "expected_count": 704},
                    "userdata": {"ok": True, "matched": 4085, "total": 4085, "expected_count": 4085},
                    "saves": {"ok": True, "matched": 421, "total": 421, "expected_count": 421},
                },
            }
            ok_rep = q.audit_s0_redlines(
                ident, ident,
                manifest_results=manifests,
                kernel_before_text="ok\n",
                kernel_after_text="ok\n",
                app_ron_before_sha256=baseline_sha,
                app_ron_after_sha256=baseline_sha,
                restart_rc=0,
            )
            self.assertTrue(ok_rep["all_ok"])
            self.assertTrue(ok_rep["app_ron_sha_match"])
            self.assertEqual(ok_rep["restart_rc"], 0)
            self.assertLessEqual(len(ok_rep["summary_lines"]), 15)

            bad_sha_rep = q.audit_s0_redlines(
                ident, ident,
                manifest_results=manifests,
                kernel_before_text="ok\n",
                kernel_after_text="ok\n",
                app_ron_before_sha256=baseline_sha,
                app_ron_after_sha256="1" * 64,
                restart_rc=0,
            )
            self.assertFalse(bad_sha_rep["all_ok"])
            self.assertFalse(bad_sha_rep["app_ron_sha_match"])
            self.assertEqual(bad_sha_rep["checks"]["app_ron"]["status"], "FAIL")

            bad_rc_rep = q.audit_s0_redlines(
                ident, ident,
                manifest_results=manifests,
                kernel_before_text="ok\n",
                kernel_after_text="ok\n",
                app_ron_before_sha256=baseline_sha,
                app_ron_after_sha256=baseline_sha,
                restart_rc=5,
            )
            self.assertFalse(bad_rc_rep["all_ok"])
            self.assertEqual(bad_rc_rep["checks"]["unit_restart"]["status"], "FAIL")

            # CLI audit-redlines --app-ron-before-sha + --app-ron + --restart-rc
            root = base / "src"
            mdir = base / "m"
            root.mkdir()
            mdir.mkdir()
            for rel, content, mname in (
                ("a.vdf", b"a", "vdf.sha"),
                ("u.bin", b"u", "ud.sha"),
                ("s.sav", b"s", "sav.sha"),
            ):
                (root / rel).write_bytes(content)
                (mdir / mname).write_text(f"{hashlib.sha256(content).hexdigest()}  {rel}\n", encoding="utf-8")
            bi = mdir / "bi.json"
            kb = mdir / "kb.log"
            bi.write_text(json.dumps(ident), encoding="utf-8")
            kb.write_text("ok\n", encoding="utf-8")
            app_ron.write_bytes(orig_bytes)
            base_args = [
                "audit-redlines",
                "--before-identity", str(bi),
                "--after-identity", str(bi),
                "--vdf", str(mdir / "vdf.sha"), "--vdf-count", "1",
                "--userdata", str(mdir / "ud.sha"), "--userdata-count", "1",
                "--saves", str(mdir / "sav.sha"), "--saves-count", "1",
                "--root-dir", str(root),
                "--kernel-before", str(kb),
                "--kernel-after", str(kb),
                "--app-ron-before-sha", baseline_sha,
                "--app-ron", str(app_ron),
            ]
            out_ok = io.StringIO()
            with contextlib.redirect_stdout(out_ok):
                self.assertEqual(q.main(base_args + ["--restart-rc", "0"]), 0)
            self.assertIn("app_ron_sha_match=true", out_ok.getvalue())
            self.assertIn("restart_rc=0", out_ok.getvalue())
            out_bad_rc = io.StringIO()
            with contextlib.redirect_stdout(out_bad_rc):
                self.assertEqual(q.main(base_args + ["--restart-rc", "5"]), 2)
            self.assertIn("unit_restart: FAIL (restart_rc=5)", out_bad_rc.getvalue())

        # run_workflow rejects an adapter whose restore reports restart_rc=5 or app_ron_sha_match=False.
        for bad_restoration, expected_err in (
            ({"complete": True, "in_flight": False, "restart_rc": 5}, "restore.restart_failed"),
            ({"complete": True, "in_flight": False, "app_ron_sha_match": False}, "restore.app_ron_sha_mismatch"),
        ):
            with self.subTest(expected_err=expected_err):
                data = q.example()
                plan, receipt = data["plan"], data["receipt"]
                adapter = q._SyntheticAdapter(plan, receipt, "none")
                adapter.restore = lambda _b, _g, _r=bad_restoration: dict(_r)
                res = q.run_workflow(plan, adapter, backup=q._SyntheticBackup(plan))
                self.assertFalse(res["ok"])
                self.assertIn(expected_err, res["errors"])


class RollingBackupCleanupTests(unittest.TestCase):
    def _make_dir_with_payload(self, root, name, files, mtime_sec):
        d = root / name
        d.mkdir(parents=True, exist_ok=True)
        total = 0
        for rel, content in files.items():
            f = d / rel
            f.parent.mkdir(parents=True, exist_ok=True)
            f.write_bytes(content)
            total += len(content)
        os.utime(d, (mtime_sec, mtime_sec))
        return d, total

    def test_keeps_newest_two_agy_dirs_prunes_older_and_logs_freed_space(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td).resolve() / ".local" / "share" / "aurora-qa-backups"
            root.mkdir(parents=True)

            d1, sz1 = self._make_dir_with_payload(
                root, "agy010-w88-run", {"report.json": b"a" * 1024, "trees/app.ron": b"b" * 2048}, 1_700_000_100
            )
            d2, sz2 = self._make_dir_with_payload(
                root, "agy011-w89-run", {"report.json": b"c" * 4096}, 1_700_000_200
            )
            d3, sz3 = self._make_dir_with_payload(
                root, "agy012-w90-run", {"report.json": b"d" * 512, "sub/a.bin": b"e" * 512}, 1_700_000_300
            )
            d4, _sz4 = self._make_dir_with_payload(
                root, "agy013-w90-run", {"report.json": b"f" * 256}, 1_700_000_400
            )
            d5, _sz5 = self._make_dir_with_payload(
                root, "agy014-w92-run", {"report.json": b"g" * 128}, 1_700_000_500
            )

            # Dry run reports what would be pruned without removing anything.
            dry_logs = []
            dry_res = q.prune_rolling_qa_backups(root, keep=2, dry_run=True, logger=dry_logs.append)
            self.assertTrue(dry_res["ok"])
            self.assertEqual(dry_res["freed_bytes"], 0)
            self.assertEqual(dry_res["would_free_bytes"], sz1 + sz2 + sz3)
            self.assertEqual([x["name"] for x in dry_res["kept"]], ["agy014-w92-run", "agy013-w90-run"])
            self.assertEqual(
                {x["name"] for x in dry_res["pruned"]},
                {"agy012-w90-run", "agy011-w89-run", "agy010-w88-run"},
            )
            for p in (d1, d2, d3, d4, d5):
                self.assertTrue(p.exists())
            self.assertTrue(any("dry-run would prune" in line for line in dry_logs))

            # Real run keeps ONLY the newest 2 agy* dirs and prunes the 3 older ones.
            logged = []
            res = q.prune_rolling_qa_backups(root, logger=logged.append)
            self.assertTrue(res["ok"])
            self.assertTrue(res["exists"])
            self.assertEqual(res["keep"], 2)
            self.assertEqual([x["name"] for x in res["kept"]], ["agy014-w92-run", "agy013-w90-run"])
            self.assertEqual(
                [x["name"] for x in res["pruned"]],
                ["agy012-w90-run", "agy011-w89-run", "agy010-w88-run"],
            )
            expected_freed = sz1 + sz2 + sz3
            self.assertEqual(res["freed_bytes"], expected_freed)
            self.assertEqual(res["pruned_count"], 3)
            self.assertEqual(res["kept_count"], 2)
            self.assertTrue(d4.is_dir())
            self.assertTrue(d5.is_dir())
            self.assertFalse(d1.exists())
            self.assertFalse(d2.exists())
            self.assertFalse(d3.exists())

            # Logs contain every pruned path and exact freed byte count, with zero ANSI escapes.
            joined = "\n".join(logged)
            self.assertEqual(joined, "\n".join(res["log_lines"]))
            self.assertEqual(joined, q.strip_ansi(joined))
            for pruned_dir in (d1, d2, d3):
                self.assertIn(str(pruned_dir), joined)
            self.assertIn(f"({expected_freed} bytes)", joined)
            self.assertIn("kept=2 pruned=3", joined)

    def test_preserves_all_protected_patterns_and_non_agy_entries_even_when_oldest(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td).resolve() / "aurora-qa-backups"
            root.mkdir()

            protected_names = [
                "s0",
                "baseline",
                "orig",
                "qa-dsh45",
                "agy013-baseline",
                "agy-s0-save",
                "agy009-orig",
                "agy-qa-dsh45-anchor",
                "agy015-BASELINE",
                "agy-S0-UPPER",
                "agy-OrIg-backup",
                "agy-QA-DSH45-ref",
                "S0-master",
                "BASELINE-wave42g",
                "ORIG-steamos",
                "QA-DSH45-keep",
                "AGY001-S0-ORIG",
            ]
            # Also verify exact pure-uppercase / mixed-case name classification independent of NTFS case folding.
            for exact_variant in (
                "S0", "BASELINE", "ORIG", "QA-DSH45",
                "agy013-BASELINE", "agy-S0-save", "AGY-S0-SAVE", "agy-ORIG", "agy-QA-DSH45",
            ):
                self.assertTrue(q.is_protected_backup_name(exact_variant))
                self.assertFalse(q.is_prunable_agy_backup_name(exact_variant))
            non_agy_names = [
                "wave42g-manual",
                "steam-vdf-archive",
                "custom-backup",
                "AGY-manual-uppercase",
            ]
            # Give protected and non-agy directories ancient timestamps so they would be first to go if unguarded.
            ancient_ts = 1_500_000_000
            for idx, name in enumerate(protected_names + non_agy_names):
                self._make_dir_with_payload(root, name, {"keep.bin": b"precious"}, ancient_ts + idx)

            # Top-level regular files starting with agy* must also never be deleted.
            top_file = root / "agy-index.json"
            top_file.write_text('{"ok": true}\n', encoding="utf-8")

            # Add 3 normal prunable agy* dirs -> only the oldest 1 should be pruned.
            old_agy, old_sz = self._make_dir_with_payload(root, "agy001-old", {"x.bin": b"x" * 100}, 1_700_000_001)
            new_agy1, _ = self._make_dir_with_payload(root, "agy002-mid", {"x.bin": b"y" * 100}, 1_700_000_002)
            new_agy2, _ = self._make_dir_with_payload(root, "agy003-new", {"x.bin": b"z" * 100}, 1_700_000_003)

            res = q.prune_rolling_qa_backups(root, keep=2)
            self.assertTrue(res["ok"])
            self.assertEqual([x["name"] for x in res["pruned"]], ["agy001-old"])
            self.assertEqual([x["name"] for x in res["kept"]], ["agy003-new", "agy002-mid"])
            self.assertEqual(res["freed_bytes"], old_sz)
            self.assertFalse(old_agy.exists())
            self.assertTrue(new_agy1.is_dir())
            self.assertTrue(new_agy2.is_dir())
            self.assertTrue(top_file.is_file())

            preserved_by_name = {row["name"]: row for row in res["preserved"]}
            for name in protected_names:
                self.assertTrue((root / name).is_dir(), f"protected dir must never be deleted: {name}")
                self.assertEqual(preserved_by_name[name]["reason"], "protected_pattern")
                self.assertTrue(q.is_protected_backup_name(name))
                self.assertFalse(q.is_prunable_agy_backup_name(name))
            for name in non_agy_names:
                self.assertTrue((root / name).is_dir(), f"non-agy dir must never be deleted: {name}")
                self.assertEqual(preserved_by_name[name]["reason"], "non_agy")
                self.assertFalse(q.is_prunable_agy_backup_name(name))
            self.assertEqual(preserved_by_name["agy-index.json"]["reason"], "not_directory")

            # Even with keep=0, EVERY protected and non-agy directory MUST still survive!
            res0 = q.prune_rolling_qa_backups(root, keep=0)
            self.assertEqual({x["name"] for x in res0["pruned"]}, {"agy002-mid", "agy003-new"})
            for name in protected_names + non_agy_names:
                self.assertTrue((root / name).is_dir())
            self.assertTrue(top_file.is_file())

    def test_symlink_escape_guards_never_delete_symlinks_or_external_targets(self):
        with tempfile.TemporaryDirectory() as td:
            base = Path(td).resolve()
            outside = base / "outside-important"
            outside.mkdir()
            precious = outside / "localconfig.vdf"
            precious.write_bytes(b"MUST-SURVIVE")

            root = base / "aurora-qa-backups"
            root.mkdir()
            self._make_dir_with_payload(root, "agy010-new1", {"a": b"1"}, 1_700_000_500)
            self._make_dir_with_payload(root, "agy011-new2", {"a": b"2"}, 1_700_000_600)
            sneaky_stamp = 1_700_000_100
            sneaky_dir, _ = self._make_dir_with_payload(root, "agy001-sneaky", {"a": b"3"}, sneaky_stamp)
            clean_old, clean_sz = self._make_dir_with_payload(root, "agy002-clean", {"a": b"4" * 64}, 1_700_000_200)

            top_link = root / "agy000-top-link"
            nested_link = sneaky_dir / "escape"
            root_link = base / "symlink-backup-root"

            try:
                top_link.symlink_to(outside, target_is_directory=True)
                nested_link.symlink_to(outside, target_is_directory=True)
                root_link.symlink_to(root, target_is_directory=True)
                symlinks_real = True
            except OSError:
                symlinks_real = False

            if symlinks_real:
                # Creating the nested directory entry updates its parent's mtime.
                # Re-establish the fixture age, not the production sort order.
                os.utime(sneaky_dir, (sneaky_stamp, sneaky_stamp))
                self.assertLess(sneaky_dir.stat().st_mtime_ns, clean_old.stat().st_mtime_ns)
                # Symlink backup_root itself MUST be rejected.
                with self.assertRaisesRegex(q.Blocked, r"^backup_cleanup\.symlink_root$"):
                    q.prune_rolling_qa_backups(root_link)

                res = q.prune_rolling_qa_backups(root, keep=2)
                self.assertTrue(res["ok"])
                # Clean old agy* dir is pruned; escaping top-level symlink and dir containing escaping symlink survive!
                self.assertEqual([x["name"] for x in res["kept"]], ["agy011-new2", "agy010-new1"])
                self.assertEqual([x["name"] for x in res["pruned"]], ["agy002-clean"])
                self.assertEqual(res["freed_bytes"], clean_sz)
                self.assertFalse(clean_old.exists())
                self.assertTrue(top_link.is_symlink())
                self.assertTrue(sneaky_dir.is_dir())
                self.assertTrue(nested_link.is_symlink())
                self.assertEqual(precious.read_bytes(), b"MUST-SURVIVE")
                reasons = {row["name"]: row["reason"] for row in res["preserved"]}
                self.assertEqual(reasons["agy000-top-link"], "symlink_escape")
                self.assertEqual(reasons["agy001-sneaky"], "contains_escaping_symlink")
            else:
                # Fallback when OS blocks symlinks: verify reparse-point attribute guard blocks deletion.
                reparse_stat = types.SimpleNamespace(st_mode=sneaky_dir.stat().st_mode, st_file_attributes=0x400)
                orig_lstat = Path.lstat
                with mock.patch.object(
                    Path, "lstat",
                    lambda p: reparse_stat if p.resolve() == root.resolve() else orig_lstat(p),
                ):
                    with self.assertRaisesRegex(q.Blocked, r"^backup_cleanup\.symlink_root$"):
                        q.prune_rolling_qa_backups(root)

    def test_missing_empty_dirs_cli_and_post_restore_integration(self):
        with tempfile.TemporaryDirectory() as td:
            base = Path(td).resolve()
            missing = base / "does-not-exist" / "aurora-qa-backups"
            res_missing = q.prune_rolling_qa_backups(missing)
            self.assertTrue(res_missing["ok"])
            self.assertFalse(res_missing["exists"])
            self.assertEqual(res_missing["freed_bytes"], 0)
            self.assertEqual(res_missing["pruned"], [])
            self.assertEqual(res_missing["kept"], [])

            empty = base / "empty-backups"
            empty.mkdir()
            res_empty = q.prune_rolling_qa_backups(empty)
            self.assertTrue(res_empty["ok"])
            self.assertTrue(res_empty["exists"])
            self.assertEqual(res_empty["freed_bytes"], 0)
            self.assertEqual(res_empty["pruned"], [])

            # Invalid keep or traversal root rejected fail-closed.
            with self.assertRaisesRegex(q.Blocked, r"^backup_cleanup\.invalid_keep$"):
                q.prune_rolling_qa_backups(empty, keep=-1)
            with self.assertRaisesRegex(q.Blocked, r"^backup_cleanup\.invalid_keep$"):
                q.prune_rolling_qa_backups(empty, keep=True)
            with self.assertRaisesRegex(q.Blocked, r"^backup_cleanup\.unsafe_root$"):
                q.prune_rolling_qa_backups(base / ".." / "escape")

            # default_qa_backup_root resolves to <home>/.local/share/aurora-qa-backups.
            self.assertEqual(
                q.default_qa_backup_root(base),
                base / ".local" / "share" / "aurora-qa-backups",
            )

            # CLI cleanup-backups --json and post-restore restore_aurora_and_app_ron integration.
            bak_root = base / "qa-bak"
            bak_root.mkdir()
            self._make_dir_with_payload(bak_root, "agy001-a", {"f": b"1" * 100}, 1_700_000_001)
            self._make_dir_with_payload(bak_root, "agy002-b", {"f": b"2" * 200}, 1_700_000_002)
            self._make_dir_with_payload(bak_root, "agy003-c", {"f": b"3" * 300}, 1_700_000_003)
            self._make_dir_with_payload(bak_root, "agy000-baseline", {"f": b"4" * 400}, 1_600_000_000)

            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                rc = q.main(["cleanup-backups", "--backup-root", str(bak_root), "--keep", "2", "--json"])
            self.assertEqual(rc, 0)
            cli_payload = json.loads(out.getvalue())
            self.assertEqual([x["name"] for x in cli_payload["pruned"]], ["agy001-a"])
            self.assertEqual(cli_payload["freed_bytes"], 100)
            self.assertTrue((bak_root / "agy000-baseline").is_dir())

            # Hooked after restore_aurora_and_app_ron: add one more agy dir -> oldest gets pruned automatically!
            self._make_dir_with_payload(bak_root, "agy004-d", {"f": b"5" * 500}, 1_700_000_004)
            fake = FakeSystemdUserManager()
            fake.seed_unit(
                "agy-qa-aurora",
                exec_start=["/run/user/1000/agy-qa-sway/run-aurora.sh"],
                transient=True,
                collect=True,
            )
            restore_res = q.restore_aurora_and_app_ron(
                "agy-qa-aurora",
                runner=fake,
                sleep_fn=lambda _s: None,
                cleanup_backup_root=bak_root,
                cleanup_keep=2,
            )
            self.assertTrue(restore_res["ok"])
            self.assertIn("cleanup_backups", restore_res["events"])
            self.assertEqual([x["name"] for x in restore_res["backup_cleanup"]["pruned"]], ["agy002-b"])
            self.assertEqual(restore_res["backup_cleanup"]["freed_bytes"], 200)
            self.assertTrue((bak_root / "agy000-baseline").is_dir())
            self.assertTrue((bak_root / "agy003-c").is_dir())
            self.assertTrue((bak_root / "agy004-d").is_dir())

            # Equal-mtime deterministic name tie-breaker + logging.Logger compatibility.
            import logging
            tie_root = base / "tie-bak"
            tie_root.mkdir()
            for name in ("agy001-t", "agy002-t", "agy003-t"):
                self._make_dir_with_payload(tie_root, name, {"f": b"z" * 10}, 1_700_000_999)
            log_records = []

            class _ListHandler(logging.Handler):
                def emit(self, record):
                    log_records.append(record.getMessage())

            py_logger = logging.getLogger("qa_run_wrapper.test_cleanup")
            py_logger.setLevel(logging.INFO)
            py_logger.propagate = False
            handler = _ListHandler()
            py_logger.addHandler(handler)
            try:
                tie_res = q.prune_rolling_qa_backups(tie_root, keep=2, logger=py_logger)
            finally:
                py_logger.removeHandler(handler)
            self.assertEqual([x["name"] for x in tie_res["kept"]], ["agy003-t", "agy002-t"])
            self.assertEqual([x["name"] for x in tie_res["pruned"]], ["agy001-t"])
            self.assertEqual(len(log_records), len(tie_res["log_lines"]))
            self.assertTrue(any("agy001-t" in msg and "10 B" in msg for msg in log_records))


class RollingWaveAndSwayStackingTests(unittest.TestCase):
    def test_abolishes_hardcoded_wave42g_pin_and_supports_monotonic_waves(self):
        # STEPS and workflow_plan must never prescribe rolling back to hardcoded wave42g.
        for step in q.STEPS:
            self.assertNotIn("restore wave42g", step)
            self.assertNotIn("baseline wave42g", step)

        data = q.example(baseline_wave="wave110", candidate_wave="wave111")
        plan = data["plan"]
        q.check_plan(plan)
        wf = q.workflow_plan(plan)
        self.assertEqual(wf["previous_verified_wave"], "wave110")
        self.assertEqual(wf["candidate_wave"], "wave111")
        self.assertTrue(wf["promote_on_pass"])
        self.assertNotIn("wave42g", json.dumps(wf))

        # Identical baseline and candidate waves are still rejected.
        same = deepcopy(plan)
        same["candidate"]["wave"] = same["baseline"]["wave"]
        with self.assertRaisesRegex(q.Blocked, r"^plan\.waves$"):
            q.check_plan(same)

        # Explicit opt-in non-promoting plan still validates when restored == baseline.
        non_promote = q.example(baseline_wave="wave110", candidate_wave="wave111", promote_on_pass=False)
        backup = q._SyntheticBackup(non_promote["plan"])
        backup.capture()
        lines = q.validate(non_promote["plan"], non_promote["receipt"], backup=backup)
        self.assertIn("parked=wave110", lines[1])

    def test_detect_latest_verified_wave_priority_and_monotonic_sorting(self):
        reviewed=["wave110","wave110b","wave112"]
        explicit=q.detect_latest_verified_wave(baseline_wave="aurora.wave112",verified_waves=reviewed,
                    running_exe="/reviewed/aurora.wave113")
        self.assertEqual(explicit,{"wave":"wave112","source":"verified_waves"})
        auto=q.detect_latest_verified_wave(baseline_wave="auto",verified_waves=reviewed)
        self.assertEqual(auto,{"wave":"wave112","source":"verified_waves"})
        self.assertEqual(q.detect_latest_verified_wave(verified_waves=["wave110","wave110b"])["wave"],"wave110b")
        for kwargs,reason in (
            ({"baseline_wave":"wave42g","verified_waves":reviewed},"wave.unverified_or_legacy_wave"),
            ({"baseline_wave":"wave110","verified_waves":reviewed},"wave.explicit_not_latest_verified"),
            ({"baseline_wave":"wave113","verified_waves":reviewed},"wave.explicit_not_latest_verified"),
            ({"baseline_wave":"wave112"},"wave.verified_receipt_required"),
            ({"running_exe":"/reviewed/aurora.wave112"},"wave.verified_receipt_required"),
            ({"running_exe":"/reviewed/aurora.wave110","verified_waves":reviewed},"wave.running_wave_behind_verified"),
            ({"verified_waves":["wave109","wave112"]},"wave.unverified_or_legacy_wave"),
            ({"verified_waves":["wave110","wave110"]},"wave.duplicate_verified_wave"),
            ({"staged_dir":"not-read","verified_waves":reviewed},"wave.staged_dir_not_verification"),
            ({},"wave.verified_receipt_required")):
            with self.subTest(kwargs=kwargs),self.assertRaisesRegex(q.Blocked,reason):
                q.detect_latest_verified_wave(**kwargs)
        # Real file names (even valid content) are not reviewed receipts.
        with tempfile.TemporaryDirectory() as td:
            sdir=Path(td)
            (sdir/"aurora.wave999").write_bytes(b"unverified")
            with self.assertRaisesRegex(q.Blocked,"wave.staged_dir_not_verification"):
                q.detect_latest_verified_wave(staged_dir=sdir)
            out=io.StringIO()
            with contextlib.redirect_stdout(out):
                rc=q.main(["resolve-baseline-wave","--staged-dir",str(sdir)])
            self.assertEqual(rc,2)
            self.assertIn("wave.staged_dir_not_verification",out.getvalue())

    def test_pinned_b3_rolling_receipt_and_case_only_action(self):
        rows=[dict(wave="wave111",binary_sha256="a"*64,evidence_sha256="b"*64,
                   boot_ok=True,redlines_ok=True)]
        checks=dict(candidate_boot_ok=True,cases_ok=False,redlines_ok=True,app_ron_restored_ok=True,
                    dsi_120hz_ok=True,fs_guard_ok=True,sway_stacking_ok=True)
        receipt=dict(schema="odin3-rolling-wave-v1",verified_waves=rows,
            verified_waves_sha256=q.digest(rows),previous_verified_wave="wave111",candidate_wave="wave112",
            candidate_sha256="c"*64,candidate_evidence_sha256="d"*64,candidate_checks=checks,
            wave_decision=q.decide_post_qa_wave_action(previous_verified_wave="wave111",candidate_wave="wave112",**checks))
        self.assertEqual(receipt["wave_decision"],dict(action="keep_candidate_unverified",parked_wave="wave112",
                         latest_verified_wave="wave111",previous_verified_wave="wave111",
                         rollback_triggered=False,reasons=["cases_failed"]))
        self.assertEqual(q.verified_wave_names_from_receipt(receipt),["wave111"])
        with tempfile.TemporaryDirectory() as td:
            f=Path(td)/"review.json";raw=json.dumps(receipt).encode();f.write_bytes(raw)
            expected_sha=hashlib.sha256(raw).hexdigest()
            for pin,rc in ((expected_sha,0),("f"*64,2)):
                with contextlib.redirect_stdout(io.StringIO()) as out:
                    actual=q.main(["resolve-baseline-wave","--verified-receipt",str(f),
                                   "--verified-receipt-sha256",pin])
                self.assertEqual(actual,rc)
                if rc==0:self.assertEqual(json.loads(out.getvalue()),{"wave":"wave111","source":"verified_waves"})
        for field,value,reason in (("verified_waves_sha256","0"*64,"inventory_hash"),
                                   ("candidate_evidence_sha256","0"*64,"candidate_binding"),
                                   ("verified_waves",[dict(rows[0],boot_ok=False)],"inventory_hash"),
                                   ("wave_decision",dict(receipt["wave_decision"],action="rollback_to_previous"),"decision_mismatch")):
            with self.subTest(field=field),self.assertRaisesRegex(q.Blocked,reason):
                q.verified_wave_names_from_receipt(dict(receipt,**{field:value}))
        good=deepcopy(receipt);good["candidate_checks"]["cases_ok"]=True
        good["wave_decision"]=q.decide_post_qa_wave_action(previous_verified_wave="wave111",candidate_wave="wave112",**good["candidate_checks"])
        self.assertEqual(q.verified_wave_names_from_receipt(good),["wave111","wave112"])

    def test_decide_post_qa_wave_action_keeps_candidate_on_pass_and_rolls_back_only_on_failure(self):
        keep = q.decide_post_qa_wave_action(
            previous_verified_wave="wave110",
            candidate_wave="wave111",
            candidate_boot_ok=True,
            cases_ok=True,
            redlines_ok=True,
            app_ron_restored_ok=True,
            dsi_120hz_ok=True,
            fs_guard_ok=True,
            sway_stacking_ok=True,
        )
        self.assertEqual(keep["action"], "keep_candidate")
        self.assertEqual(keep["parked_wave"], "wave111")
        self.assertEqual(keep["latest_verified_wave"], "wave111")
        self.assertFalse(keep["rollback_triggered"])
        self.assertEqual(keep["reasons"], [])

        for field, expected_reason in (
            ("candidate_boot_ok", "candidate_boot_failed"),
            ("cases_ok", "cases_failed"),
            ("redlines_ok", "redlines_failed"),
            ("app_ron_restored_ok", "app_ron_restore_failed"),
            ("dsi_120hz_ok", "dsi_120hz_failed"),
            ("fs_guard_ok", "fs_guard_failed"),
            ("sway_stacking_ok", "sway_stacking_failed"),
        ):
            with self.subTest(field=field):
                kwargs = dict(
                    previous_verified_wave="wave110",
                    candidate_wave="wave111",
                    candidate_boot_ok=True,
                    cases_ok=True,
                    redlines_ok=True,
                    app_ron_restored_ok=True,
                    dsi_120hz_ok=True,
                    fs_guard_ok=True,
                    sway_stacking_ok=True,
                )
                kwargs[field] = False
                rb = q.decide_post_qa_wave_action(**kwargs)
                case_only=field=="cases_ok"
                self.assertEqual(rb["action"],"keep_candidate_unverified" if case_only else "rollback_to_previous")
                self.assertEqual(rb["parked_wave"],"wave111" if case_only else "wave110")
                self.assertEqual(rb["latest_verified_wave"],"wave110")
                self.assertEqual(rb["rollback_triggered"],not case_only)
                self.assertEqual(rb["reasons"],[expected_reason])
        for prev,cand in (("wave42g","wave112"),("wave110","wave110"),("wave112","wave111"),("wave112b","wave112a")):
            with self.subTest(prev=prev,cand=cand),self.assertRaises(q.Blocked):
                q.decide_post_qa_wave_action(previous_verified_wave=prev,candidate_wave=cand,
                    candidate_boot_ok=True,cases_ok=True,redlines_ok=True)
        with self.assertRaisesRegex(q.Blocked,"missing_or_unverified"):
            q.decide_post_qa_wave_action(previous_verified_wave="wave110",candidate_wave="wave111",
                    candidate_boot_ok=True,cases_ok=None,redlines_ok=True)

    def _make_sway_tree(self, ws_layout, ws_nodes):
        return {
            "type": "root",
            "nodes": [
                {
                    "type": "output",
                    "name": "DSI-1", "active": True, "current_workspace": "1",
                    "nodes": [
                        {
                            "type": "workspace", "output": "DSI-1",
                            "name": "1",
                            "id": 3,
                            "layout": ws_layout,
                            "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
                            "nodes": ws_nodes,
                            "floating_nodes": [],
                        }
                    ],
                    "floating_nodes": [],
                }
            ],
            "floating_nodes": [],
        }

    def test_assert_stacking_no_split_screen_and_redline_cli_integration(self):
        launcher_hidden = {
            "type": "con", "id": 7, "pid": 57, "shell": "xdg_shell",
            "app_id": "SteamInRust", "visible": False, "focused": False,
            "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
            "nodes": [], "floating_nodes": [],
        }
        game_full = {
            "type": "con", "id": 8, "pid": 201, "shell": "xwayland",
            "window_properties": {"class": "steam_app_1299360"},
            "visible": True, "focused": True, "fullscreen_mode": 0,
            "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
            "nodes": [], "floating_nodes": [],
        }
        placeholder_1x1 = {
            "type": "con", "id": 9, "pid": 202, "shell": "xwayland",
            "visible": True, "focused": False,
            "rect": {"x": 0, "y": 0, "width": 1, "height": 1},
            "nodes": [], "floating_nodes": [],
        }

        # 1. Healthy stacking layout + full 1920px game passes cleanly (1x1 placeholder ignored).
        healthy = self._make_sway_tree("stacked", [launcher_hidden, game_full, placeholder_1x1])
        res = q.assert_stacking_no_split_screen(healthy, require_visible_game=True)
        self.assertTrue(res["ok"])
        self.assertEqual(res["layout"], "stacked")
        self.assertEqual(len(res["visible_games"]), 1)
        self.assertEqual(res["visible_games"][0]["rect"]["width"], 1920)
        with self.assertRaisesRegex(q.Blocked, "invalid_expected_width"):
            q.assert_stacking_no_split_screen(healthy, expected_width=960)
        with self.assertRaisesRegex(q.Blocked, "invalid_expected_height"):
            q.assert_stacking_no_split_screen(healthy, expected_height=540)

        # 2. splith / splitv workspace 1 HARD-FAILS immediately.
        for bad_layout in ("splith", "splitv", "stacking", None):
            with self.subTest(bad_layout=bad_layout):
                with self.assertRaisesRegex(q.Blocked, r"^sway_tree\.workspace_not_stacking$"):
                    q.assert_stacking_no_split_screen(self._make_sway_tree(bad_layout, [game_full]))

        # Raw Sway 1.12 output has no workspace.visible. A stacked child
        # cannot compensate for a split root even with one full-size view.
        wrapper = {"id": 1173, "type": "con", "layout": "stacked", "nodes": [game_full]}
        with self.assertRaisesRegex(q.Blocked, "workspace_not_stacking"):
            q.assert_stacking_no_split_screen(self._make_sway_tree("splith", [wrapper]))
        strict = self._make_sway_tree("stacked", [wrapper])
        self.assertTrue(q.assert_stacking_no_split_screen(strict, require_visible_game=True)["ok"])
        strict["nodes"][0]["current_workspace"] = "2"
        with self.assertRaisesRegex(q.Blocked, "workspace_hidden"):
            q.assert_stacking_no_split_screen(strict)

        # 3. 960x1080 half-screen split game or launcher HARD-FAILS even if workspace says stacking.
        game_split = deepcopy(game_full)
        game_split["rect"]["width"] = 960
        with self.assertRaisesRegex(q.Blocked, r"^sway_tree\.split_screen_detected$"):
            q.assert_stacking_no_split_screen(self._make_sway_tree("stacked", [game_split]))

        launcher_split = deepcopy(launcher_hidden)
        launcher_split["visible"] = True
        launcher_split["rect"]["width"] = 960
        with self.assertRaisesRegex(q.Blocked, r"^sway_tree\.split_screen_detected$"):
            q.assert_stacking_no_split_screen(self._make_sway_tree("stacked", [launcher_split, game_full]))

        # 4. Nested split container inside stacking workspace 1 HARD-FAILS.
        nested_split = self._make_sway_tree(
            "stacked",
            [{"type": "con", "id": 42, "layout": "splith", "nodes": [game_full], "floating_nodes": []}],
        )
        with self.assertRaisesRegex(q.Blocked, r"^sway_tree\.nested_split_container$"):
            q.assert_stacking_no_split_screen(nested_split)

        # 5. require_visible_game fails when only Aurora Home is visible.
        launcher_visible = deepcopy(launcher_hidden)
        launcher_visible["visible"] = True
        with self.assertRaisesRegex(q.Blocked, r"^sway_tree\.no_visible_game$"):
            q.assert_stacking_no_split_screen(
                self._make_sway_tree("stacked", [launcher_visible]),
                require_visible_game=True,
            )

        # 6. CLI check-sway-tree + audit-redlines end-to-end with DSI 120Hz, FS_GUARD=0, stacking & wave_decision.
        with tempfile.TemporaryDirectory() as td:
            base = Path(td)
            tree_ok = base / "tree_ok.json"
            tree_bad = base / "tree_bad.json"
            tree_ok.write_text(json.dumps(healthy), encoding="utf-8")
            tree_bad.write_text(json.dumps(self._make_sway_tree("splith", [game_split])), encoding="utf-8")

            out_ok = io.StringIO()
            with contextlib.redirect_stdout(out_ok):
                self.assertEqual(q.main(["check-sway-tree", str(tree_ok), "--require-visible-game"]), 0)
            self.assertTrue(json.loads(out_ok.getvalue())["ok"])

            out_bad = io.StringIO()
            with contextlib.redirect_stdout(out_bad):
                self.assertEqual(q.main(["check-sway-tree", str(tree_bad)]), 2)
            self.assertIn("sway_tree.workspace_not_stacking", out_bad.getvalue())

            # Full audit-redlines decision -> keep candidate wave111 when all pass, rollback to wave110 when tree splits.
            ident = {
                "boot_id": "c2c2c2c2-a1a1-4321-a123-123456789aba",
                "sway_pid": 61791,
                "sway_starttime": 12345,
                "session": "qa-test",
            }
            manifests = {
                "all_ok": True,
                "manifests": {
                    "vdf": {"ok": True, "matched": 704, "total": 704, "expected_count": 704},
                    "userdata": {"ok": True, "matched": 4085, "total": 4085, "expected_count": 4085},
                    "saves": {"ok": True, "matched": 421, "total": 421, "expected_count": 421},
                    "boot": {"ok": True, "matched": 10, "total": 10, "expected_count": 10},
                },
            }
            rep_pass = q.audit_s0_redlines(
                ident, ident,
                manifest_results=manifests,
                kernel_before_text="ok\n",
                kernel_after_text="ok\n",
                dsi_refresh_mhz=120000,
                fs_guard=0,
                sway_tree=healthy,
                require_visible_game=True,
                previous_verified_wave="wave110",
                candidate_wave="wave111",
            )
            self.assertTrue(rep_pass["all_ok"])
            self.assertEqual(rep_pass["wave_decision"]["action"], "keep_candidate")
            self.assertEqual(rep_pass["wave_decision"]["parked_wave"], "wave111")
            self.assertFalse(rep_pass["wave_decision"]["rollback_triggered"])
            self.assertLessEqual(len(rep_pass["summary_lines"]), 15)

            rep_split = q.audit_s0_redlines(
                ident, ident,
                manifest_results=manifests,
                kernel_before_text="ok\n",
                kernel_after_text="ok\n",
                dsi_refresh_mhz=120000,
                fs_guard=0,
                sway_tree=self._make_sway_tree("splith", [game_split]),
                previous_verified_wave="wave110",
                candidate_wave="wave111",
            )
            self.assertFalse(rep_split["all_ok"])
            self.assertEqual(rep_split["checks"]["sway_stacking"]["status"], "FAIL")
            self.assertEqual(rep_split["wave_decision"]["action"], "rollback_to_previous")
            self.assertEqual(rep_split["wave_decision"]["parked_wave"], "wave110")
            self.assertTrue(rep_split["wave_decision"]["rollback_triggered"])



class Sw08WorkflowIntegrationTests(unittest.TestCase):
    def fixture(self):
        from test_sway_overlay_gate import meta_for,packet_for
        data=q.example();p=data["plan"];r=data["receipt"]
        p["cases"]=["G11.01","P05b.03","isolated-unit"]
        p["sw08_expectations"]={"G11.01":[dict(id="osk-1",overlay="osk")],"P05b.03":[]}
        meta=meta_for(run=p["run"],identity=p["identity"],case="G11.01",event="osk-1")
        witness=packet_for(meta)
        r["cases"]=[dict(id="G11.01",exit=0,evidence_sha256="1"*64,sw08=[witness]),
                    dict(id="P05b.03",exit=0,evidence_sha256="2"*64,sw08=[]),
                    dict(id="isolated-unit",exit=0,evidence_sha256="3"*64)]
        r["plan_sha256"]=q.digest(p)
        backup=q._SyntheticBackup(p);r["backup_sha256"]=backup.capture()
        return p,r,backup
    def test_wrapper_real_receipt_validation_scoped_to_overlay_tickets(self):
        p,r,backup=self.fixture()
        self.assertIn("SYNTHETIC_CONSISTENT",q.validate(p,r,backup=backup))
        for changed,reason in ((lambda p,r:r["cases"][0].pop("sw08"),"case.shape"),
                               (lambda p,r:r["cases"][0].update(sw08=[]),"missing_or_extra_mapping"),
                               (lambda p,r:r["cases"][0]["sw08"][0]["tree"]["blob"].update(raw="{}"),"raw_sha"),
                               (lambda p,r:r["cases"][0]["sw08"][0]["before"]["meta"].update(case="G11.02"),"case_binding"),
                               (lambda p,r:r["cases"][1].update(sw08=[r["cases"][0]["sw08"][0]]),"missing_or_extra_mapping")):
            bad=deepcopy(r);changed(p,bad)
            with self.subTest(reason=reason),self.assertRaisesRegex(q.Blocked,reason):
                q.validate(p,bad,backup=backup)
        no_plan=deepcopy(p);no_plan.pop("sw08_expectations")
        with self.assertRaisesRegex(q.Blocked,"sw08.plan_expectations"):q.check_plan(no_plan)
        q.check_case(dict(id="G110.01",exit=0,evidence_sha256="1"*64),"G110.01")
        q.check_case(dict(id="N07.08",exit=0,evidence_sha256="2"*64),"N07.08")
    def test_sw08_case_missing_cannot_promote_and_does_not_rollback_healthy_candidate(self):
        p,r,backup=self.fixture();p["cases"]=["G11.01"];p["sw08_expectations"].pop("P05b.03")
        r["cases"]=[dict(id="G11.01",exit=0,evidence_sha256="1"*64,sw08=[])]
        backup=q._SyntheticBackup(p)
        adapter=q._SyntheticAdapter(p,r,"none")
        res=q.run_workflow(p,adapter,backup=backup)
        self.assertFalse(res["ok"])
        self.assertIn("sw08.missing_or_extra_mapping",res["errors"])
        self.assertEqual(res["parked_wave"],p["candidate"]["wave"])
        self.assertEqual(res["latest_verified_wave"],p["baseline"]["wave"])
        self.assertFalse(res["rollback_triggered"])
    def test_wrapper_cli_check_sway_overlay_uses_real_gate(self):
        from unittest import mock
        p,r,_=self.fixture();w=r["cases"][0]["sw08"][0];meta=w["before"]["meta"]
        with mock.patch.object(q,"load",side_effect=[w,meta]),contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(q.main(["check-sway-overlay","--receipt","ignored","--expected","ignored"]),0)
            payload=json.loads(out.getvalue());self.assertEqual(payload["window"]["rect"],
                {"x":0,"y":0,"width":1920,"height":1080});self.assertFalse(payload["product_pass"])


if __name__ == "__main__":
    unittest.main()
