"""Deterministic offline unittest suite for S2-4 Armada Emulation (P03a.04, P03a.05, P03b.04)."""

import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import types
import unittest
from unittest import mock

import p03_emul_real_ui as p03
from p03_emul_real_ui import (
    ConsentRequiredError,
    DEFAULT_TARGET_APP,
    EmulFixtureError,
    EmulationSandbox,
    NEIGHBOR_APP,
    PLUGIN_NAME,
    ReloadPolicyError,
    SOURCE,
    UNINSTALLED_APP,
    main,
    plan,
    rehearse,
    validate_launch_options,
    validate_loader_reload_call,
)


class P03EmulationOfflineTests(unittest.TestCase):
    def setUp(self) -> None:
        for name in ("socket.socket", "subprocess.Popen", "os.system"):
            patcher = mock.patch(name, side_effect=AssertionError("forbidden live action: " + name))
            patcher.start()
            self.addCleanup(patcher.stop)

    # --- P03a.04: Replace ---

    def test_p03a04_replace_happy_path_preserves_shortcut_config_and_neighbors(self) -> None:
        with EmulationSandbox() as box:
            root = box.root
            before = box.read_state()
            target_bin = box.apps_dir / "AGYTestMelonDS.AppImage"
            target_desktop = box.desktop_dir / f"{DEFAULT_TARGET_APP}.desktop"
            target_cfg = box.config_dir / "melonds/melonDS.toml"
            neighbor_bin = box.apps_dir / "AGYTestSRM.AppImage"
            cfg_before = target_cfg.read_bytes()
            neighbor_before = neighbor_bin.read_bytes()

            job = box.begin_replace(DEFAULT_TARGET_APP, "1.2.0-alt")
            self.assertEqual(job["operation"], "replace")
            self.assertEqual(job["phase"], "downloading")
            self.assertEqual(len(box.staging_entries()), 1)

            settled = box.settle_job(job["id"])
            self.assertEqual(settled["phase"], "done")
            self.assertEqual(box.staging_entries(), [])
            self.assertEqual(box.consent_prompts_shown, [])

            after = box.read_state()
            expected_sha = box.feed[(DEFAULT_TARGET_APP, "1.2.0-alt", "alt-build")]["sha256"]
            self.assertEqual(hashlib.sha256(target_bin.read_bytes()).hexdigest(), expected_sha)
            self.assertIn("X-Armada-Version=1.2.0-alt", target_desktop.read_text(encoding="utf-8"))
            self.assertEqual(after["entries"][DEFAULT_TARGET_APP]["version"], "1.2.0-alt")
            self.assertEqual(after["shortcuts"][DEFAULT_TARGET_APP], 424242)
            self.assertEqual(after["shortcut_details"][DEFAULT_TARGET_APP], before["shortcut_details"][DEFAULT_TARGET_APP])
            self.assertEqual(after["user_shortcuts"], before["user_shortcuts"])
            self.assertEqual(target_cfg.read_bytes(), cfg_before)
            self.assertEqual(neighbor_bin.read_bytes(), neighbor_before)
            self.assertEqual(len(after["pendingReloads"]), 1)
            self.assertEqual(after["pendingReloads"][0]["reason"], "replace")
            if os.name == "posix":
                self.assertEqual(target_bin.stat().st_mode & 0o777, 0o755)
        self.assertFalse(root.exists())

    def test_p03a04_replace_bad_sha_and_cancel_retain_exact_v1_then_retry_succeeds(self) -> None:
        with EmulationSandbox() as box:
            before_manifest = box.tree_manifest()
            # 1. Bad SHA fails closed.
            bad = box.begin_replace(DEFAULT_TARGET_APP, "1.2.0-alt", corrupt_download=True)
            bad_done = box.settle_job(bad["id"])
            self.assertEqual(bad_done["phase"], "error")
            self.assertEqual(bad_done["error"], "sha256_mismatch")
            self.assertEqual(box.staging_entries(), [])
            self.assertEqual(box.tree_manifest(), before_manifest)

            # Terminal job cannot be re-settled or cancelled.
            with self.assertRaisesRegex(EmulFixtureError, "terminal"):
                box.settle_job(bad["id"])
            with self.assertRaisesRegex(EmulFixtureError, "terminal"):
                box.cancel_job(bad["id"])

            # 2. Mid-flight cancel cleans staging and preserves v1.0.0.
            cjob = box.begin_replace(DEFAULT_TARGET_APP, "1.2.0-alt")
            with self.assertRaisesRegex(EmulFixtureError, "another active job"):
                box.begin_replace(DEFAULT_TARGET_APP, "1.2.0-alt")
            cancelled = box.cancel_job(cjob["id"])
            self.assertEqual(cancelled["phase"], "cancelled")
            self.assertEqual(box.staging_entries(), [])
            self.assertEqual(box.tree_manifest(), before_manifest)

            # 3. Clean retry succeeds.
            good = box.begin_replace(DEFAULT_TARGET_APP, "1.2.0-alt")
            done = box.settle_job(good["id"])
            self.assertEqual(done["phase"], "done")
            self.assertEqual(box.read_state()["entries"][DEFAULT_TARGET_APP]["version"], "1.2.0-alt")

    def test_p03a04_rejects_uninstalled_unknown_or_invalid_app_id(self) -> None:
        with EmulationSandbox() as box:
            before = box.tree_manifest()
            for bad_app, pattern in (
                (UNINSTALLED_APP, "not installed"),
                ("agy-test-emu-unknown", "unknown catalog"),
                ("../escape", "invalid synthetic emulator id"),
            ):
                with self.subTest(app=bad_app), self.assertRaisesRegex(EmulFixtureError, pattern):
                    box.begin_replace(bad_app, "1.0.0", variant="release")
            self.assertEqual(box.tree_manifest(), before)

    # --- P03a.05: Update ---

    def test_p03a05_check_updates_and_targeted_update_leaves_sibling_untouched(self) -> None:
        with EmulationSandbox() as box:
            neighbor_bin = box.apps_dir / "AGYTestSRM.AppImage"
            neighbor_before = neighbor_bin.read_bytes()
            neighbor_entry_before = box.read_state()["entries"][NEIGHBOR_APP]

            feed = box.check_updates(force=True)
            self.assertEqual(feed["device_qa"], "not_run")
            self.assertEqual(feed["update_badge_count"], 2)
            self.assertEqual([row["app_id"] for row in feed["updates"]], [DEFAULT_TARGET_APP, NEIGHBOR_APP])

            job = box.begin_update(DEFAULT_TARGET_APP)
            done = box.settle_job(job["id"])
            self.assertEqual(done["phase"], "done")
            self.assertEqual(box.read_state()["entries"][DEFAULT_TARGET_APP]["version"], "1.1.0")
            self.assertEqual(box.read_state()["entries"][NEIGHBOR_APP], neighbor_entry_before)
            self.assertEqual(neighbor_bin.read_bytes(), neighbor_before)

            after_feed = box.check_updates(force=False)
            self.assertEqual(after_feed["update_badge_count"], 1)
            self.assertEqual([row["app_id"] for row in after_feed["updates"]], [NEIGHBOR_APP])

            # Updating an already-latest app fails closed without writes.
            manifest_after = box.tree_manifest()
            with self.assertRaisesRegex(EmulFixtureError, "already at target version"):
                box.begin_update(DEFAULT_TARGET_APP)
            self.assertEqual(box.tree_manifest(), manifest_after)

    def test_p03a05_update_bad_sha_and_cancel_keep_v1_then_retry_succeeds(self) -> None:
        with EmulationSandbox() as box:
            before = box.tree_manifest()
            bad = box.begin_update(DEFAULT_TARGET_APP, corrupt_download=True)
            self.assertEqual(box.settle_job(bad["id"])["phase"], "error")
            self.assertEqual(box.tree_manifest(), before)

            cjob = box.begin_update(DEFAULT_TARGET_APP)
            self.assertEqual(box.cancel_job(cjob["id"])["phase"], "cancelled")
            self.assertEqual(box.tree_manifest(), before)

            retry = box.begin_update(DEFAULT_TARGET_APP)
            self.assertEqual(box.settle_job(retry["id"])["phase"], "done")
            self.assertEqual(box.read_state()["entries"][DEFAULT_TARGET_APP]["version"], "1.1.0")

    # --- P03b.04: Reload Entry ---

    def test_p03b04_reload_entry_queued_and_error_retain_pending_until_import_verified(self) -> None:
        with EmulationSandbox() as box:
            done = box.settle_job(box.begin_update(DEFAULT_TARGET_APP)["id"])
            nonce = done["reload_nonce"]
            self.assertTrue(nonce.startswith("agy-p03-reload-"))

            # 1. Queued-only null reply does NOT prove reload -> pendingReloads retained.
            box.loader.set_next_reload_behavior("queued_only")
            queued = box.trigger_reload_entry(
                DEFAULT_TARGET_APP,
                expected_view=box.view_token,
                expected_generation=box.view_generation,
            )
            self.assertFalse(queued["pending_cleared"])
            self.assertEqual(queued["loader_reply"]["outcome"], "queued_unverified")
            self.assertFalse(queued["loader_reply"]["backend_health_verified"])
            self.assertEqual(len(box.get_status()["pendingReloads"]), 1)

            # Direct clear_reload refuses unverified receipt or wrong nonce.
            with self.assertRaisesRegex(EmulFixtureError, "verified loader/import_plugin"):
                box.clear_reload(DEFAULT_TARGET_APP, nonce, verified_receipt=queued["loader_reply"])
            with self.assertRaisesRegex(EmulFixtureError, "nonce mismatch"):
                box.clear_reload(
                    DEFAULT_TARGET_APP,
                    "agy-p03-reload-wrong",
                    verified_receipt={
                        "outcome": "verified",
                        "import_observed": True,
                        "backend_health_verified": True,
                    },
                )

            # 2. Loader RPC error retains pendingReloads without corrupting disk state.
            manifest_mid = box.tree_manifest()
            box.loader.set_next_reload_behavior("rpc_error")
            errored = box.trigger_reload_entry(DEFAULT_TARGET_APP)
            self.assertFalse(errored["pending_cleared"])
            self.assertEqual(errored["loader_reply"]["outcome"], "rpc_error")
            self.assertEqual(box.tree_manifest(), manifest_mid)

            # 3. Verified loader/import_plugin advances epoch and clears pendingReloads.
            epoch_before = box.loader.plugin_epochs[PLUGIN_NAME]
            verified = box.trigger_reload_entry(
                DEFAULT_TARGET_APP,
                expected_view=box.view_token,
                expected_generation=box.view_generation,
            )
            self.assertTrue(verified["pending_cleared"])
            self.assertEqual(verified["pending_reloads_after"], [])
            self.assertEqual(verified["loader_reply"]["plugin_epoch"], epoch_before + 1)

    def test_p03b04_reload_policy_blocks_npu_foreign_plugins_and_stale_views(self) -> None:
        for route, args, msg in (
            ("utilities/install_plugin", ["Vela"], "not allowlisted"),
            ("loader/reload_plugin", ["Odin3 NPU Power"], "permanently locked"),
            ("loader/reload_plugin", ["custom-npu-helper"], "permanently locked"),
            ("loader/reload_plugin", ["Vela"], "only reload Armada Emulation"),
            ("loader/reload_plugin", ["/run/vela-npu/power/mode"], "forbidden NPU power path"),
            ("loader/reload_plugin", [PLUGIN_NAME, "extra"], "exactly one"),
        ):
            with self.subTest(route=route, args=args), self.assertRaisesRegex(ReloadPolicyError, msg):
                validate_loader_reload_call(route, args)

        with EmulationSandbox() as box:
            box.settle_job(box.begin_update(DEFAULT_TARGET_APP)["id"])
            old_view, old_gen = box.view_token, box.view_generation
            with self.assertRaises(ReloadPolicyError):
                box.trigger_reload_entry(DEFAULT_TARGET_APP, plugin_target="Odin3 NPU Power")
            self.assertEqual(box.loader.calls, [])

            # View generation change cancels stale reload request.
            box.advance_view_generation(close_view=False)
            with self.assertRaisesRegex(EmulFixtureError, "stale view generation"):
                box.trigger_reload_entry(
                    DEFAULT_TARGET_APP, expected_view=old_view, expected_generation=old_gen
                )
            self.assertEqual(box.loader.calls, [])

            # Closed view refuses reload entirely.
            box.advance_view_generation(close_view=True)
            with self.assertRaisesRegex(EmulFixtureError, "view is closed"):
                box.trigger_reload_entry(DEFAULT_TARGET_APP)
            self.assertEqual(box.loader.calls, [])

    def test_p03b04_chained_update_replace_and_multi_app_pending_reload_isolation(self) -> None:
        with EmulationSandbox() as box:
            # Update target (1.0.0 -> 1.1.0), then replace target (1.1.0 -> 1.2.0-alt),
            # and also update neighbor (2.5.0 -> 2.5.1) so two distinct pendingReloads exist.
            u_target = box.settle_job(box.begin_update(DEFAULT_TARGET_APP)["id"])
            self.assertEqual(u_target["phase"], "done")
            r_target = box.settle_job(box.begin_replace(DEFAULT_TARGET_APP, "1.2.0-alt")["id"])
            self.assertEqual(r_target["phase"], "done")
            u_neighbor = box.settle_job(box.begin_update(NEIGHBOR_APP)["id"])
            self.assertEqual(u_neighbor["phase"], "done")

            pending_before = box.get_status()["pendingReloads"]
            self.assertEqual(len(pending_before), 2)
            # Target's earlier update reload was superseded by its replace reload (no duplicate per app).
            target_entries = [row for row in pending_before if row["app_id"] == DEFAULT_TARGET_APP]
            self.assertEqual(len(target_entries), 1)
            self.assertEqual(target_entries[0]["nonce"], r_target["reload_nonce"])

            # Reloading DEFAULT_TARGET_APP clears ONLY its own entry and retains NEIGHBOR_APP.
            reloaded = box.trigger_reload_entry(DEFAULT_TARGET_APP)
            self.assertTrue(reloaded["pending_cleared"])
            remaining = reloaded["pending_reloads_after"]
            self.assertEqual(len(remaining), 1)
            self.assertEqual(remaining[0]["app_id"], NEIGHBOR_APP)
            self.assertEqual(remaining[0]["nonce"], u_neighbor["reload_nonce"])

    # --- Steam-parity vs strict consent & launch options ---

    def test_strict_consent_mode_requires_one_shot_view_bound_approvals(self) -> None:
        with EmulationSandbox(strict_consent=True) as box:
            with self.assertRaises(ConsentRequiredError):
                box.begin_update(DEFAULT_TARGET_APP)
            self.assertEqual(len(box.consent_prompts_shown), 1)

            # Approval granted before view generation bump is invalidated.
            box.approve_once("update_app", DEFAULT_TARGET_APP)
            box.advance_view_generation(close_view=False)
            with self.assertRaises(ConsentRequiredError):
                box.begin_update(DEFAULT_TARGET_APP)

            # Fresh approval succeeds once, then is consumed.
            box.approve_once("update_app", DEFAULT_TARGET_APP)
            job = box.begin_update(DEFAULT_TARGET_APP)
            self.assertEqual(box.settle_job(job["id"])["phase"], "done")
            with self.assertRaises(ConsentRequiredError):
                box.trigger_reload_entry(DEFAULT_TARGET_APP)

            box.approve_once("reload_plugin", PLUGIN_NAME)
            reloaded = box.trigger_reload_entry(DEFAULT_TARGET_APP)
            self.assertTrue(reloaded["pending_cleared"])

    def test_launch_options_steam_parity_and_strict_wrapper_guards(self) -> None:
        vela_cmd = "~/.local/share/vela/bin/vela-launch VELA_NPUSR=1 /usr/libexec/armada/armada-game-launch %command% --fs"
        words = validate_launch_options(vela_cmd, strict_wrappers=False)
        self.assertIn("%command%", words)
        with self.assertRaisesRegex(EmulFixtureError, "strict mode"):
            validate_launch_options(vela_cmd, strict_wrappers=True)

        strict_ok = "/usr/libexec/armada/armada-game-launch %command% --fs"
        self.assertIn("%command%", validate_launch_options(strict_ok, strict_wrappers=True))

        for bad, pattern in (
            ("plain --no-command", "%command%"),
            ("/usr/bin/steam.sh %command%", "steam wrapper recursion"),
            ("bad\x00arg %command%", "control characters"),
            ("echo /run/vela-npu/power/mode %command%", "forbidden NPU power path"),
        ):
            with self.subTest(bad=bad), self.assertRaisesRegex(EmulFixtureError, pattern):
                validate_launch_options(bad, strict_wrappers=False)

    def test_reparse_or_symlink_staging_entry_is_rejected(self) -> None:
        with EmulationSandbox() as box:
            job = box.begin_update(DEFAULT_TARGET_APP)
            staging_path = box.staging_dir / job["staging_file"]
            real_lstat = Path.lstat
            fake_reparse = types.SimpleNamespace(
                st_mode=staging_path.stat().st_mode,
                st_nlink=1,
                st_size=staging_path.stat().st_size,
                st_file_attributes=0x400,
            )

            def patched_lstat(self_path: Path):
                if self_path == staging_path:
                    return fake_reparse
                return real_lstat(self_path)

            with mock.patch.object(Path, "lstat", patched_lstat):
                with self.assertRaisesRegex(EmulFixtureError, "symlink, reparse point"):
                    box.settle_job(job["id"])

    # --- End-to-end rehearsal & CLI ---

    def test_rehearse_and_cli_default_and_strict_never_promote_device_qa(self) -> None:
        p = plan()
        self.assertEqual(p["source"], SOURCE)
        self.assertEqual(p["device_qa"], "not_run")
        self.assertEqual(p["product_status"], "not_run")
        self.assertEqual(set(p["rows"]), {"P03a.04", "P03a.05", "P03b.04"})

        for strict in (False, True):
            with self.subTest(strict=strict):
                report = rehearse(strict_consent=strict)
                self.assertEqual(report["fixture_status"], "pass")
                self.assertEqual(report["device_qa"], "not_run")
                self.assertEqual(report["product_status"], "not_run")
                for row in ("P03a.04", "P03a.05", "P03b.04"):
                    self.assertEqual(report["rows"][row]["fixture_result"], "pass")
                    self.assertEqual(report["rows"][row]["product_status"], "not_run")
                    self.assertEqual(report["rows"][row]["consent_prompts"], 0)

        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(main(["rehearse", "--row", "P03a.04", "--row", "P03b.04"]), 0)
        cli_report = json.loads(out.getvalue())
        self.assertEqual(cli_report["rows"]["P03a.04"]["fixture_result"], "pass")
        self.assertEqual(cli_report["rows"]["P03a.05"]["fixture_result"], "not_run")
        self.assertEqual(cli_report["rows"]["P03b.04"]["fixture_result"], "pass")

        err_out = io.StringIO()
        with contextlib.redirect_stdout(err_out), mock.patch.object(
            p03, "rehearse", side_effect=EmulFixtureError("synthetic fault")
        ):
            self.assertEqual(main(["rehearse"]), 2)
        blocked = json.loads(err_out.getvalue())
        self.assertEqual(blocked["fixture_status"], "blocked")
        self.assertEqual(blocked["device_qa"], "not_run")


if __name__ == "__main__":
    unittest.main()
