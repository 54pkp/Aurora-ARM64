"""Offline unit tests for p04_store_real_ui (P04a.02/.03, P04b.01-.06, P03a.04/.05, P03b.04)."""

import contextlib
from copy import deepcopy
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

_HERE = Path(__file__).resolve().parent
if str(_HERE) not in sys.path:
    sys.path.insert(0, str(_HERE))

import p04_store_real_ui as p04
import sandbox_apk_builder as apk_builder


def _valid_p04a02():
    return {
        "plugin": p04.STORE_PLUGIN,
        "section": "Android Apps",
        "osk_opened": True,
        "osk_alive_ms": 1520,
        "typed_value": "firefox",
        "ime_preedit": "",
        "enter_dispatched": True,
        "osk_closed_after_enter": True,
        "input_value_after_enter": "firefox",
        "submit_triggered": True,
        "dispatched_query": "firefox",
        "page_left_categories": True,
        "still_on_category_home": False,
        "search_completed": True,
        "auth_loop": False,
        "error_banner": None,
        "dom_events": ["keydown", "keypress", "search", "submit", "keyup"],
        "results": [
            {"name": "Firefox Browser", "package": "org.mozilla.firefox"},
            {"name": "Firefox Focus", "package": "org.mozilla.focus"},
        ],
        "explicit_empty_state": False,
        "b_cancel": {
            "osk_reopened": True,
            "typed_before_cancel": "firefoxzzzz",
            "osk_closed_after_b": True,
            "value_after_b": "firefox",
            "submitted_on_cancel": False,
        },
    }


def _valid_p04b_bundle(staged_apk_path=None):
    user_sentinel = {
        "appid": 0x80000101,
        "plugin": "user",
        "source_plugin": "",
        "app": "user-existing-sentinel",
        "name": "User Existing Entry",
        "exe": "/usr/bin/true",
        "launch_options": "",
    }
    created = {
        "appid": 0x8000A001,
        "plugin": p04.STORE_PLUGIN,
        "source_plugin": p04.STORE_PLUGIN,
        "app": p04.DEFAULT_APK_PACKAGE,
        "name": "AGY Test P04a03 Store",
        "exe": "/usr/bin/armada-android-launch",
        "launch_options": "STEAM_COMPAT_DATA_PATH=/var/tmp/agy %command% --package dev.agy.test.p04a03",
    }
    vdf_sha = "a" * 64
    return {
        "baseline_user_shortcuts": [deepcopy(user_sentinel)],
        "created_shortcut": deepcopy(created),
        "after_create_shortcuts": [deepcopy(user_sentinel), deepcopy(created)],
        "launch_obs": {
            "appid": created["appid"],
            "app": created["app"],
            "launch_dispatched": True,
            "active": True,
            "session_id": "agy-test-sess-101",
            "launch_options": created["launch_options"],
            "error": None,
            "steam_vdf_unchanged": True,
        },
        "exit_obs": {
            "appid": created["appid"],
            "session_id": "agy-test-sess-101",
            "exited_cleanly": True,
            "process_alive_after": False,
            "running_game_after": None,
            "screen_after": "Tab",
            "modal_after": None,
            "exit_code": 0,
        },
        "reload_obs": {
            "plugin": p04.STORE_PLUGIN,
            "reload_requested": True,
            "reload_completed": True,
            "auth_loop": False,
            "permission_timeout": False,
            "loader_connected": True,
            "decky_pid_before": 1976,
            "decky_pid_after": 1976,
            "pending_reloads_after": [],
            "shortcuts_reconciled": True,
            "steam_vdf_unchanged": True,
        },
        "after_reload_shortcuts": [deepcopy(user_sentinel), deepcopy(created)],
        "switch_obs": {
            "from_appid": created["appid"],
            "to_appid": 0x8000A002,
            "from_app": created["app"],
            "to_app": "dev.agy.test.p04b06",
            "from_session_id": "agy-test-sess-102",
            "to_session_id": "agy-test-sess-103",
            "from_retired_or_backgrounded": True,
            "to_active": True,
            "stale_from_binding_leaked": False,
            "unexpected_desktop_switch": False,
            "final_clean_exit": True,
            "running_game_after": None,
            "steam_vdf_unchanged": True,
        },
        "after_uninstall_shortcuts": [deepcopy(user_sentinel)],
        "uninstall_obs": {
            "uninstall_succeeded": True,
            "app_removed": True,
            "steam_vdf_unchanged": True,
            "error": None,
        },
        "final_shortcuts": [deepcopy(user_sentinel)],
        "final_installed_sandbox_apps": [],
        "staged_apk_paths": [staged_apk_path] if staged_apk_path else [],
        "vdf_sha_before": vdf_sha,
        "vdf_sha_after": vdf_sha,
    }


def _valid_p03a04():
    return {
        "plugin": p04.EMULATION_PLUGIN,
        "app": "agy-test-emu-alpha",
        "old_version": "1.1.0",
        "new_version": "1.2.0",
        "old_sha256": "1" * 64,
        "bad_candidate_sha256": "2" * 64,
        "expected_new_sha256": "3" * 64,
        "actual_new_sha256": "3" * 64,
        "bad_sha_rejected": True,
        "version_after_bad_sha": "1.1.0",
        "sha_after_bad_sha": "1" * 64,
        "replace_succeeded": True,
        "version_after_replace": "1.2.0",
        "desktop_exec_matches": True,
        "queue_apps": ["agy-test-emu-alpha"],
        "pending_tasks_after": 0,
        "shortcut_appid_before": 424242,
        "shortcut_appid_after": 424242,
        "unrelated_entries_unchanged": True,
        "cleanup_verified": True,
    }


def _valid_p03a05():
    return {
        "plugin": p04.EMULATION_PLUGIN,
        "app": "agy-test-emu-alpha",
        "from_version": "1.0.0",
        "to_version": "1.1.0",
        "old_sha256": "4" * 64,
        "expected_new_sha256": "5" * 64,
        "actual_new_sha256": "5" * 64,
        "failed_attempt": {
            "outcome": "failed",
            "version_after_failure": "1.0.0",
            "sha_after_failure": "4" * 64,
        },
        "queue_apps": ["agy-test-emu-alpha"],
        "pending_tasks_after": 0,
        "update_succeeded": True,
        "version_after_update": "1.1.0",
        "desktop_exec_matches": True,
        "unrelated_entries_unchanged": True,
        "cleanup_verified": True,
    }


def _valid_p03b04():
    return {
        "plugin": p04.EMULATION_PLUGIN,
        "pending_reloads_before": ["agy-test-emu-alpha"],
        "pending_reloads_after": [],
        "clear_reload_called_before_settle": False,
        "reload_triggered": True,
        "reload_settled": True,
        "clear_reload_executed": True,
        "unrelated_shortcuts_unchanged": True,
        "live_loader_restarted": False,
    }


class _OfflineTestBase(unittest.TestCase):
    def setUp(self):
        for name in ("socket.socket", "subprocess.Popen", "os.system"):
            patch = mock.patch(name, side_effect=AssertionError("forbidden live action: " + name))
            patch.start()
            self.addCleanup(patch.stop)


class P04a02OskSearchTests(_OfflineTestBase):
    def test_firefox_osk_enter_submit_and_b_cancel_pass(self):
        res = p04.verify_p04a02_osk_enter_search(_valid_p04a02())
        self.assertEqual(res["row"], "P04a.02")
        self.assertEqual(res["status"], "pass")
        self.assertEqual(res["device_qa"], "not_run")
        self.assertEqual(res["query"], "firefox")
        self.assertEqual(res["result_count"], 2)
        self.assertEqual(res["matched_hits"], 2)
        self.assertTrue(res["dom_events_verified"])
        self.assertTrue(res["b_cancel_verified"])

        # Real-UI observed mode reports device_qa="observed".
        live = p04.verify_p04a02_osk_enter_search(_valid_p04a02(), evidence_mode="real_ui_observed")
        self.assertEqual(live["device_qa"], "observed")

    def test_explicit_empty_state_requires_opt_in_and_flag(self):
        obs = _valid_p04a02()
        obs["results"] = []
        obs["explicit_empty_state"] = True
        with self.assertRaisesRegex(p04.RealUiAssertionError, "p04a02.no_search_results"):
            p04.verify_p04a02_osk_enter_search(obs)
        ok = p04.verify_p04a02_osk_enter_search(obs, allow_empty_state=True)
        self.assertEqual(ok["result_count"], 0)
        self.assertTrue(ok["explicit_empty_state"])

    def test_historical_regressions_fail_closed(self):
        cases = (
            ({"osk_alive_ms": 658}, "p04a02.osk_closed_prematurely"),
            ({"osk_alive_ms": True}, "p04a02.osk_closed_prematurely"),
            ({"ime_preedit": "g 1/2"}, "p04a02.ime_preedit_stuck"),
            ({"submit_triggered": False}, "p04a02.submit_not_triggered"),
            ({"still_on_category_home": True}, "p04a02.still_on_category_home"),
            ({"page_left_categories": False}, "p04a02.still_on_category_home"),
            ({"dispatched_query": "chrome"}, "p04a02.dispatched_query_mismatch"),
            ({"results": [{"name": "Chromium", "package": "org.chromium"}]}, "p04a02.no_matching_query_result"),
            ({"dom_events": ["keydown", "keyup"]}, "p04a02.missing_enter_submit_event"),
            ({"auth_loop": True}, "p04a02.auth_loop_detected"),
            ({"error_banner": "Error: unavailable"}, "p04a02.error_banner_present"),
        )
        for patch, expected_err in cases:
            with self.subTest(patch=patch):
                obs = _valid_p04a02()
                obs.update(patch)
                with self.assertRaisesRegex(p04.RealUiAssertionError, expected_err):
                    p04.verify_p04a02_osk_enter_search(obs)

    def test_b_cancel_regressions_fail_closed(self):
        for bc_patch, expected_err in (
            ({"value_after_b": "firefoxzzzz"}, "p04a02.b_cancel_value_not_restored"),
            ({"submitted_on_cancel": True}, "p04a02.b_cancel_triggered_submit"),
            ({"typed_before_cancel": "firefox"}, "p04a02.b_cancel_unmodified_text"),
            ({"osk_closed_after_b": False}, "p04a02.b_cancel_osk_not_closed"),
        ):
            with self.subTest(bc_patch=bc_patch):
                obs = _valid_p04a02()
                obs["b_cancel"].update(bc_patch)
                with self.assertRaisesRegex(p04.RealUiAssertionError, expected_err):
                    p04.verify_p04a02_osk_enter_search(obs)


class P04a03ApkStageAndImportTests(_OfflineTestBase):
    def test_stage_generates_valid_offline_apk_and_cleans_up_100_percent(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td).resolve()
            preexisting = root / "unrelated-user-note.txt"
            preexisting.write_text("keep-me", encoding="utf-8")

            stage = p04.P04a03ApkStage(root)
            with stage as receipt:
                apk_path = Path(receipt["path"])
                self.assertTrue(apk_path.is_file())
                self.assertTrue(p04.armada_store_is_apk(apk_path))
                self.assertTrue(p04.is_valid_standalone_apk(apk_path))
                self.assertEqual(receipt["manifest"]["package"], p04.DEFAULT_APK_PACKAGE)
                self.assertEqual(receipt["filename"], p04.DEFAULT_APK_FILENAME)

                # While APK still exists on disk, verify_p04a03_apk_import must refuse if cleanup claims absent.
                fake_clean = {
                    "staged_apk_path": receipt["path"],
                    "staged_apk_absent": True,
                    "baseline_dir_restored": True,
                    "leftover_entries": [],
                    "imported_app_removed": True,
                }
                import_obs = {
                    "plugin": p04.STORE_PLUGIN,
                    "picker_opened": True,
                    "selected_filename": receipt["filename"],
                    "selected_path": receipt["path"],
                    "import_method": "import_android",
                    "rejected_invalid_apk": False,
                    "error": None,
                    "auth_loop": False,
                    "import_succeeded": True,
                    "imported_package": receipt["manifest"]["package"],
                    "imported_label": receipt["manifest"]["label"],
                }
                with self.assertRaisesRegex(p04.RealUiAssertionError, "p04a03.staged_apk_still_exists_on_disk"):
                    p04.verify_p04a03_apk_import(receipt, import_obs, fake_clean)

            # After exiting context manager, staged APK is 100% gone and preexisting file untouched.
            self.assertFalse(apk_path.exists())
            self.assertEqual(preexisting.read_text(encoding="utf-8"), "keep-me")
            verdict = p04.verify_p04a03_apk_import(receipt, import_obs, stage.cleanup_receipt)
            self.assertEqual(verdict["row"], "P04a.03")
            self.assertEqual(verdict["status"], "pass")
            self.assertTrue(verdict["cleanup_verified"])
            self.assertEqual(verdict["apk_sha256"], receipt["sha256"])

    def test_exception_inside_stage_still_guarantees_100_percent_cleanup(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td).resolve()
            stage = p04.P04a03ApkStage(root, filename="agy-test-exc-p04a03.apk")
            with self.assertRaisesRegex(RuntimeError, "simulated-picker-crash"):
                with stage as receipt:
                    self.assertTrue(Path(receipt["path"]).is_file())
                    raise RuntimeError("simulated-picker-crash")
            self.assertFalse(stage.path.exists())

    def test_rejects_dummy_apk_and_qa_agy007_error_and_unsafe_paths(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td).resolve()
            # Historical qa-agy007 dummy APK fails armada_store_is_apk & is_valid_standalone_apk.
            dummy = root / "agy-test-dummy.apk"
            dummy.write_bytes(b"PK\x03\x04agy007-dummy-apk-test")
            self.assertFalse(p04.armada_store_is_apk(dummy))
            self.assertFalse(p04.is_valid_standalone_apk(dummy))
            dummy.unlink()

            # Unsafe staging directory inside simulated steam/userdata or decky-shortcuts is refused.
            bad_dir = root / "Steam" / "userdata"
            bad_dir.mkdir(parents=True)
            with self.assertRaisesRegex(p04.RealUiAssertionError, "stage.forbidden_production_dir"):
                p04.P04a03ApkStage(bad_dir)

            bad_store_dir = root / "armada-store"
            bad_store_dir.mkdir()
            with self.assertRaisesRegex(p04.RealUiAssertionError, "stage.forbidden_production_dir"):
                p04.P04a03ApkStage(bad_store_dir)

            # Non-sandbox filename/package refused.
            with self.assertRaisesRegex(p04.RealUiAssertionError, "p04a03.invalid_filename"):
                p04.P04a03ApkStage(root, filename="firefox.apk")
            with self.assertRaisesRegex(p04.RealUiAssertionError, "p04a03.invalid_package"):
                p04.P04a03ApkStage(root, package="org.mozilla.firefox")

            # Leftover artifact in staging dir fails cleanup check.
            stage = p04.P04a03ApkStage(root, filename="agy-test-leftover.apk")
            receipt = stage.stage()
            leftover = root / "stray-temp.tmp"
            leftover.write_text("stray", encoding="utf-8")
            try:
                with self.assertRaisesRegex(p04.RealUiAssertionError, "p04a03.leftover_files_after_cleanup"):
                    stage.cleanup()
                # Even though leftover raised, staged APK was already removed safely.
                self.assertFalse(stage.path.exists())
            finally:
                leftover.unlink()

            # qa-agy007 "Choose a valid standalone APK" error observation fails closed.
            clean_receipt = {
                "staged_apk_path": receipt["path"],
                "staged_apk_absent": True,
                "baseline_dir_restored": True,
                "leftover_entries": [],
                "imported_app_removed": True,
            }
            bad_obs = {
                "plugin": p04.STORE_PLUGIN,
                "picker_opened": True,
                "selected_filename": receipt["filename"],
                "import_method": "import_android",
                "rejected_invalid_apk": True,
                "error": "Exception: Choose a valid standalone APK",
                "auth_loop": False,
                "import_succeeded": False,
                "imported_package": None,
            }
            with self.assertRaisesRegex(p04.RealUiAssertionError, "p04a03.dummy_apk_rejected"):
                p04.verify_p04a03_apk_import(receipt, bad_obs, clean_receipt)

    def test_allow_moved_and_imported_copies_cleanup(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td).resolve()
            stage_dir = root / "stage"
            import_dir = root / "sandbox-imports"
            stage_dir.mkdir()
            import_dir.mkdir()

            stage = p04.P04a03ApkStage(stage_dir, filename="agy-test-move.apk")
            receipt = stage.stage()
            moved = import_dir / "agy-test-move.apk"
            Path(receipt["path"]).replace(moved)
            self.assertTrue(moved.is_file())
            self.assertFalse(Path(receipt["path"]).exists())

            # Without allow_moved=True, missing staged APK fails closed.
            with self.assertRaisesRegex(p04.RealUiAssertionError, "p04a03.staged_apk_missing_unexpectedly"):
                stage.cleanup()

            clean = stage.cleanup(allow_moved=True, imported_copies=[moved])
            self.assertTrue(clean["staged_apk_absent"])
            self.assertTrue(clean["already_absent"])
            self.assertFalse(moved.exists())


class P04bShortcutLifecycleTests(_OfflineTestBase):
    def test_full_p04b_lifecycle_and_command_placeholder_parity(self):
        with tempfile.TemporaryDirectory() as td:
            absent_apk = str(Path(td).resolve() / "agy-test-cleaned.apk")
            bundle = _valid_p04b_bundle(staged_apk_path=absent_apk)

            # Default mode (strict_consent=False) accepts Steam-parity %command% launch options.
            verdict = p04.verify_p04b_lifecycle(bundle)
            self.assertEqual(verdict["status"], "pass")
            self.assertEqual(verdict["rows"], ("P04b.01", "P04b.02", "P04b.03", "P04b.04", "P04b.05", "P04b.06"))
            self.assertTrue(verdict["results"]["P04b.01"]["uses_command_placeholder"])
            self.assertTrue(verdict["cleanup"]["cleanup_complete"])
            self.assertTrue(verdict["cleanup"]["vdf_sha_verified"])

            # Strict mode (AURORA_DECKY_STRICT_CONSENT=1 parity) rejects %command%.
            with self.assertRaisesRegex(p04.RealUiAssertionError, "strict_consent_rejects_command_placeholder"):
                p04.verify_p04b_lifecycle(bundle, strict_consent=True)

            # Without %command%, strict mode passes too.
            no_cmd = deepcopy(bundle)
            no_cmd["created_shortcut"]["launch_options"] = "--package dev.agy.test.p04a03"
            no_cmd["after_create_shortcuts"][1]["launch_options"] = "--package dev.agy.test.p04a03"
            no_cmd["after_reload_shortcuts"][1]["launch_options"] = "--package dev.agy.test.p04a03"
            no_cmd["launch_obs"]["launch_options"] = "--package dev.agy.test.p04a03"
            strict_verdict = p04.verify_p04b_lifecycle(no_cmd, strict_consent=True)
            self.assertFalse(strict_verdict["results"]["P04b.01"]["uses_command_placeholder"])

    def test_launch_options_security_guards_fail_closed(self):
        for bad_opt, expected_err in (
            ("echo hi; rm -rf /", "shortcut.invalid_launch_options"),
            ("$(id) %command%", "shortcut.invalid_launch_options"),
            ("%command% %command%", "shortcut.duplicate_command_placeholder"),
            ("/usr/bin/steam.sh %command%", "shortcut.steam_wrapper_recursion"),
            ("steam %command%", "shortcut.steam_wrapper_recursion"),
            ("--path ../secret %command%", "shortcut.invalid_launch_options"),
            ("prefix%command%", "shortcut.invalid_launch_options"),
            ("unclosed 'quote", "shortcut.invalid_launch_options"),
            ("bad\x00nul", "shortcut.invalid_launch_options"),
        ):
            with self.subTest(launch_options=bad_opt):
                with self.assertRaisesRegex(p04.RealUiAssertionError, expected_err):
                    p04.validate_shortcut_launch_options(bad_opt)

    def test_p04b_negative_cases_fail_closed(self):
        # P04b.01: non-sandbox app, bad appid, forbidden exe, mutated VDF, lost user shortcut.
        b = _valid_p04b_bundle()
        b["created_shortcut"]["app"] = "org.mozilla.firefox"
        with self.assertRaisesRegex(p04.RealUiAssertionError, "p04b01.non_sandbox_app"):
            p04.verify_p04b_lifecycle(b)

        b = _valid_p04b_bundle()
        b["created_shortcut"]["exe"] = "/bin/bash"
        with self.assertRaisesRegex(p04.RealUiAssertionError, "p04b01.invalid_exe"):
            p04.verify_p04b_lifecycle(b)

        b = _valid_p04b_bundle()
        b["create_steam_vdf_unchanged"] = False
        with self.assertRaisesRegex(p04.RealUiAssertionError, "p04b01.steam_vdf_mutated"):
            p04.verify_p04b_lifecycle(b)

        # P04b.02: invalid_launch_options_error (historical TypeError regression) fails closed.
        b = _valid_p04b_bundle()
        b["launch_obs"]["invalid_launch_options_error"] = True
        with self.assertRaisesRegex(p04.RealUiAssertionError, "p04b02.invalid_launch_options_error"):
            p04.verify_p04b_lifecycle(b)

        # P04b.03: orphan process or Unknown screen after exit fails closed.
        b = _valid_p04b_bundle()
        b["exit_obs"]["process_alive_after"] = True
        with self.assertRaisesRegex(p04.RealUiAssertionError, "p04b03.orphan_process_alive"):
            p04.verify_p04b_lifecycle(b)

        b = _valid_p04b_bundle()
        b["exit_obs"]["screen_after"] = "Unknown"
        with self.assertRaisesRegex(p04.RealUiAssertionError, "p04b03.unverified_screen_after_exit"):
            p04.verify_p04b_lifecycle(b)

        # P04b.04: losing or mutating user sentinel shortcut fails closed.
        b = _valid_p04b_bundle()
        b["after_uninstall_shortcuts"] = []
        with self.assertRaisesRegex(p04.RealUiAssertionError, "p04b04.user_shortcut_lost"):
            p04.verify_p04b_lifecycle(b)

        b = _valid_p04b_bundle()
        b["after_uninstall_shortcuts"][0]["name"] = "Tampered Name"
        with self.assertRaisesRegex(p04.RealUiAssertionError, "p04b04.user_shortcut_mutated"):
            p04.verify_p04b_lifecycle(b)

        b = _valid_p04b_bundle()
        b["after_uninstall_shortcuts"].append(deepcopy(b["created_shortcut"]))
        with self.assertRaisesRegex(p04.RealUiAssertionError, "p04b04.target_shortcut_still_present"):
            p04.verify_p04b_lifecycle(b)

        # P04b.05: auth loop, permission timeout, pending reloads, or Decky PID drift fails closed.
        b = _valid_p04b_bundle()
        b["reload_obs"]["auth_loop"] = True
        with self.assertRaisesRegex(p04.RealUiAssertionError, "p04b05.auth_loop_detected"):
            p04.verify_p04b_lifecycle(b)

        b = _valid_p04b_bundle()
        b["reload_obs"]["permission_timeout"] = True
        with self.assertRaisesRegex(p04.RealUiAssertionError, "p04b05.permission_timeout"):
            p04.verify_p04b_lifecycle(b)

        b = _valid_p04b_bundle()
        b["reload_obs"]["decky_pid_after"] = 9999
        with self.assertRaisesRegex(p04.RealUiAssertionError, "p04b05.unexpected_decky_pid_change"):
            p04.verify_p04b_lifecycle(b)

        # P04b.06: unexpected desktop switch, stale binding leak, or same-appid switch fails closed.
        b = _valid_p04b_bundle()
        b["switch_obs"]["unexpected_desktop_switch"] = True
        with self.assertRaisesRegex(p04.RealUiAssertionError, "p04b06.unexpected_desktop_switch"):
            p04.verify_p04b_lifecycle(b)

        b = _valid_p04b_bundle()
        b["switch_obs"]["stale_from_binding_leaked"] = True
        with self.assertRaisesRegex(p04.RealUiAssertionError, "p04b06.stale_binding_leaked"):
            p04.verify_p04b_lifecycle(b)

        b = _valid_p04b_bundle()
        b["switch_obs"]["to_appid"] = b["switch_obs"]["from_appid"]
        with self.assertRaisesRegex(p04.RealUiAssertionError, "p04b06.same_appid_switch"):
            p04.verify_p04b_lifecycle(b)

        # Final cleanup: leftover sandbox shortcut, sandbox app, APK on disk, or VDF drift fails closed.
        b = _valid_p04b_bundle()
        leftover_shortcut = deepcopy(b["created_shortcut"])
        leftover_shortcut["appid"] = 0x8000A002
        leftover_shortcut["app"] = "dev.agy.test.p04b06"
        b["final_shortcuts"].append(leftover_shortcut)
        with self.assertRaisesRegex(p04.RealUiAssertionError, "p04b.cleanup.sandbox_shortcut_remained"):
            p04.verify_p04b_lifecycle(b)
        b = _valid_p04b_bundle()
        b["final_installed_sandbox_apps"] = [p04.DEFAULT_APK_PACKAGE]
        with self.assertRaisesRegex(p04.RealUiAssertionError, "p04b.cleanup.sandbox_apps_remained"):
            p04.verify_p04b_lifecycle(b)

        b = _valid_p04b_bundle()
        b["vdf_sha_after"] = "b" * 64
        with self.assertRaisesRegex(p04.RealUiAssertionError, "p04b.cleanup.vdf_sha_mismatch"):
            p04.verify_p04b_lifecycle(b)

        with tempfile.TemporaryDirectory() as td:
            leftover_apk = Path(td).resolve() / "agy-test-still-here.apk"
            apk_builder.create_sandbox_apk(leftover_apk)
            try:
                b = _valid_p04b_bundle(staged_apk_path=str(leftover_apk))
                with self.assertRaisesRegex(p04.RealUiAssertionError, "p04b.cleanup.staged_apk_still_exists"):
                    p04.verify_p04b_lifecycle(b)
            finally:
                apk_builder.cleanup_sandbox_apk(leftover_apk)


class P03EmulationSandboxAssertionTests(_OfflineTestBase):
    def test_p03a04_replace_pass_and_negative_guards(self):
        res = p04.assert_p03a04_emulation_replace(_valid_p03a04())
        self.assertEqual(res["row"], "P03a.04")
        self.assertEqual(res["status"], "pass")
        self.assertTrue(res["bad_sha_guard_verified"])

        for patch, err in (
            ({"app": "melonDS"}, "p03a04.non_sandbox_emulator"),
            ({"bad_sha_rejected": False}, "p03a04.bad_sha_not_rejected"),
            ({"sha_after_bad_sha": "2" * 64}, "p03a04.old_binary_corrupted_on_bad_sha"),
            ({"actual_new_sha256": "f" * 64}, "p03a04.new_sha_mismatch"),
            ({"shortcut_appid_after": 999999}, "p03a04.shortcut_not_preserved"),
            ({"queue_apps": ["agy-test-emu-alpha", "Steam ROM Manager"]}, "p03a04.foreign_app_in_queue"),
            ({"cleanup_verified": False}, "p03a04.cleanup_not_verified"),
        ):
            with self.subTest(patch=patch):
                obs = _valid_p03a04()
                obs.update(patch)
                with self.assertRaisesRegex(p04.RealUiAssertionError, err):
                    p04.assert_p03a04_emulation_replace(obs)

    def test_p03a05_update_pass_and_negative_guards(self):
        res = p04.assert_p03a05_emulation_update(_valid_p03a05())
        self.assertEqual(res["row"], "P03a.05")
        self.assertEqual(res["status"], "pass")
        self.assertTrue(res["rollback_verified"])

        for patch, err in (
            ({"app": "Steam ROM Manager"}, "p03a05.non_sandbox_emulator"),
            ({"from_version": "1.2.0", "to_version": "1.1.0"}, "p03a05.update_not_monotonic"),
            ({"failed_attempt": {"outcome": "failed", "version_after_failure": "1.1.0", "sha_after_failure": "4" * 64}},
             "p03a05.version_lost_on_failure"),
            ({"desktop_exec_matches": False}, "p03a05.desktop_exec_mismatch"),
            ({"unrelated_entries_unchanged": False}, "p03a05.unrelated_entries_mutated"),
            ({"pending_tasks_after": 1}, "p03a05.pending_tasks_not_drained"),
        ):
            with self.subTest(patch=patch):
                obs = _valid_p03a05()
                obs.update(patch)
                with self.assertRaisesRegex(p04.RealUiAssertionError, err):
                    p04.assert_p03a05_emulation_update(obs)

    def test_p03b04_reload_race_fence_settled_unsettled_and_modes(self):
        res = p04.assert_p03b04_emulation_reload(_valid_p03b04())
        self.assertEqual(res["row"], "P03b.04")
        self.assertEqual(res["status"], "pass")
        self.assertEqual(res["device_qa"], "not_run")
        self.assertEqual(res["cleared_targets"], ["agy-test-emu-alpha"])

        # Unsettled reload retains pending_reloads fail-closed (race fence).
        unsettled = {
            "plugin": p04.EMULATION_PLUGIN,
            "pending_reloads_before": ["agy-test-emu-alpha"],
            "pending_reloads_after": ["agy-test-emu-alpha"],
            "clear_reload_called_before_settle": False,
            "reload_triggered": True,
            "reload_settled": False,
            "clear_reload_executed": False,
            "unrelated_shortcuts_unchanged": True,
            "live_loader_restarted": False,
        }
        with self.assertRaisesRegex(p04.RealUiAssertionError, "p03b04.reload_not_settled"):
            p04.assert_p03b04_emulation_reload(unsettled)
        retained = p04.assert_p03b04_emulation_reload(unsettled, require_settled=False)
        self.assertEqual(retained["status"], "retained_unsettled")
        self.assertEqual(retained["pending_after"], ["agy-test-emu-alpha"])

        # Real-UI observed mode checks loader health & zero auth loop.
        live_obs = dict(_valid_p03b04(), loader_healthy_after=True, auth_loop=False)
        live_res = p04.assert_p03b04_emulation_reload(live_obs, evidence_mode="real_ui_observed")
        self.assertEqual(live_res["device_qa"], "observed")

        for patch, err in (
            ({"clear_reload_called_before_settle": True}, "p03b04.clear_before_settle"),
            ({"pending_reloads_before": ["melonDS"]}, "p03b04.non_sandbox_reload_target"),
            ({"pending_reloads_after": ["agy-test-emu-alpha"]}, "p03b04.pending_reloads_not_cleared"),
            ({"live_loader_restarted": True}, "p03b04.sandbox_touched_live_loader"),
            ({"unrelated_shortcuts_unchanged": False}, "p03b04.unrelated_shortcuts_mutated"),
        ):
            with self.subTest(patch=patch):
                obs = _valid_p03b04()
                obs.update(patch)
                with self.assertRaisesRegex(p04.RealUiAssertionError, err):
                    p04.assert_p03b04_emulation_reload(obs)


class RehearsalAndCliTests(_OfflineTestBase):
    def test_cli_rehearse_stage_cleanup_and_verify_evidence(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(p04.main(["rehearse"]), 0)
        summary = json.loads(out.getvalue())
        self.assertEqual(summary["status"], "pass")
        self.assertEqual(summary["device_qa"], "not_run")
        self.assertEqual(
            summary["rows"],
            [
                "P04a.02", "P04a.03",
                "P04b.01", "P04b.02", "P04b.03", "P04b.04", "P04b.05", "P04b.06",
                "P03a.04", "P03a.05", "P03b.04",
            ],
        )

        with tempfile.TemporaryDirectory() as td:
            root = Path(td).resolve()
            # stage-apk -> verify on disk -> wrong-sha cleanup fails -> exact-sha cleanup removes 100%.
            st_out = io.StringIO()
            with contextlib.redirect_stdout(st_out):
                self.assertEqual(p04.main(["stage-apk", "--dir", str(root)]), 0)
            staged = json.loads(st_out.getvalue())
            staged_path = Path(staged["path"])
            self.assertTrue(staged_path.is_file())
            self.assertTrue(p04.is_valid_standalone_apk(staged_path))

            bad_cl = io.StringIO()
            with contextlib.redirect_stdout(bad_cl):
                self.assertEqual(p04.main(["cleanup-apk", str(staged_path), "--expected-sha256", "0" * 64]), 2)
            self.assertTrue(staged_path.exists())

            ok_cl = io.StringIO()
            with contextlib.redirect_stdout(ok_cl):
                self.assertEqual(p04.main(["cleanup-apk", str(staged_path), "--expected-sha256", staged["sha256"]]), 0)
            self.assertFalse(staged_path.exists())

            # verify-evidence CLI for P04b default (pass) vs --strict-consent (exit 2).
            ev_file = root / "p04b-evidence.json"
            ev_file.write_text(json.dumps(_valid_p04b_bundle(staged_apk_path=str(staged_path))), encoding="utf-8")

            ve_ok = io.StringIO()
            with contextlib.redirect_stdout(ve_ok):
                self.assertEqual(p04.main(["verify-evidence", "--row", "P04b", "--file", str(ev_file)]), 0)
            self.assertEqual(json.loads(ve_ok.getvalue())["status"], "pass")

            ve_strict = io.StringIO()
            with contextlib.redirect_stdout(ve_strict):
                self.assertEqual(
                    p04.main(["verify-evidence", "--row", "P04b", "--file", str(ev_file), "--strict-consent"]),
                    2,
                )
            self.assertIn("strict_consent_rejects_command_placeholder", json.loads(ve_strict.getvalue())["error"])

            # verify-evidence CLI for P04a.02, P03a.04, P03a.05, P03b.04.
            for row, payload in (
                ("P04a.02", _valid_p04a02()),
                ("P03a.04", _valid_p03a04()),
                ("P03a.05", _valid_p03a05()),
                ("P03b.04", _valid_p03b04()),
            ):
                with self.subTest(row=row):
                    f = root / f"{row.lower().replace('.', '_')}.json"
                    f.write_text(json.dumps(payload), encoding="utf-8")
                    buf = io.StringIO()
                    with contextlib.redirect_stdout(buf):
                        self.assertEqual(p04.main(["verify-evidence", "--row", row, "--file", str(f)]), 0)
                    parsed = json.loads(buf.getvalue())
                    self.assertEqual(parsed["row"], row)
                    self.assertEqual(parsed["status"], "pass")


if __name__ == "__main__":
    unittest.main()
