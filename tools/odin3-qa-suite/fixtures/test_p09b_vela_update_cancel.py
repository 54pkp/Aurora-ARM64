"""Deterministic offline unittest suite for S2-1 Vela (P09b.06, P09b.07, P09b.08)."""

import contextlib
import io
import json
from pathlib import Path
import shutil
import types
import unittest
from unittest import mock

import p09b_vela_update_cancel as p09b
from p09b_vela_update_cancel import (
    BoundInstallPromptModal,
    INSTALL_PROMPT_DEADLINE_MS,
    NEW_VERSION,
    OLD_VERSION,
    PASSIVE_OBSERVER_CAP,
    PLUGIN_NAME,
    PassivePromptObserver,
    SOURCE,
    UNBOUND_INSTALL_ROUTES,
    VelaFixtureError,
    VelaSandbox,
    build_vela_plugin_zip,
    check_generic_bridge_route,
    main,
    plan,
    rehearse,
    tree_file_manifest,
)


class P09bVelaOfflineTests(unittest.TestCase):
    def setUp(self) -> None:
        for name in ("socket.socket", "subprocess.Popen", "os.system"):
            patcher = mock.patch(name, side_effect=AssertionError("forbidden live action: " + name))
            patcher.start()
            self.addCleanup(patcher.stop)

    # --- P09b.07: Prepare ZIP verification, Unbound Bridge Gate, Passive Observer & Bound Cancel ---

    def test_p09b07_prepare_verifies_zip_sha256_without_touching_live_vela(self) -> None:
        with VelaSandbox() as box:
            root = box.root
            prepared = box.prepare_update_zip(box.upgrade_zip_bytes)
            self.assertTrue(prepared["prepared"])
            self.assertEqual(prepared["candidate_version"], NEW_VERSION)
            self.assertEqual(prepared["installed_version_still"], OLD_VERSION)
            self.assertEqual(prepared["live_filesystem_writes"], 0)
            self.assertEqual(tree_file_manifest(box.vela_dir), box.baseline_vela_manifest)
            self.assertEqual(tree_file_manifest(box.settings_dir), box.baseline_settings_manifest)
            box.assert_redlines_intact()
        self.assertFalse(root.exists())

    def test_p09b07_prepare_rejects_bad_digest_corrupt_traversal_symlink_and_npu_zip(self) -> None:
        with VelaSandbox() as box:
            # 1. Digest mismatch.
            tampered_zip = build_vela_plugin_zip("0.32.2")
            with self.assertRaises(VelaFixtureError) as ctx:
                box.prepare_update_zip(tampered_zip)
            self.assertEqual(ctx.exception.code, "DigestMismatch")

            # 2. Corrupt ZIP bytes (with matching expected_digest so archive check runs).
            bad_bytes = b"not-a-valid-zip-payload-at-all!"
            with self.assertRaises(VelaFixtureError) as ctx:
                box.prepare_update_zip(bad_bytes, expected_digest=p09b._sha256_bytes(bad_bytes))
            self.assertEqual(ctx.exception.code, "CorruptPackage")

            # 3. Path traversal entry inside ZIP.
            trav_zip = build_vela_plugin_zip(NEW_VERSION, extra_entries={"Vela/../escape.txt": b"nope"})
            with self.assertRaises(VelaFixtureError) as ctx:
                box.prepare_update_zip(trav_zip, expected_digest=p09b._sha256_bytes(trav_zip))
            self.assertEqual(ctx.exception.code, "UnsafeFileType")

            # 4. Symlink entry inside ZIP.
            sym_zip = build_vela_plugin_zip(NEW_VERSION, symlink_entry="Vela/evil-link")
            with self.assertRaises(VelaFixtureError) as ctx:
                box.prepare_update_zip(sym_zip, expected_digest=p09b._sha256_bytes(sym_zip))
            self.assertEqual(ctx.exception.code, "UnsafeFileType")

            # 5. Corrupt plugin.json manifest.
            bad_manifest_zip = build_vela_plugin_zip(NEW_VERSION, corrupt_manifest=True)
            with self.assertRaises(VelaFixtureError) as ctx:
                box.prepare_update_zip(bad_manifest_zip, expected_digest=p09b._sha256_bytes(bad_manifest_zip))
            self.assertEqual(ctx.exception.code, "CorruptManifest")

            # 6. NPU-locked plugin name inside ZIP permanently denied.
            npu_zip = build_vela_plugin_zip("0.2.0", plugin_name="Odin3 NPU Power", top_dir="Odin3NpuPower")
            with self.assertRaises(VelaFixtureError) as ctx:
                box.prepare_update_zip(npu_zip, expected_digest=p09b._sha256_bytes(npu_zip))
            self.assertEqual(ctx.exception.code, "ReadOnlyLocked")

            self.assertEqual(tree_file_manifest(box.vela_dir), box.baseline_vela_manifest)
            box.assert_redlines_intact()

    def test_p09b07_unbound_install_routes_denied_in_both_consent_modes(self) -> None:
        for strict in (False, True):
            for route in sorted(UNBOUND_INSTALL_ROUTES):
                with self.subTest(strict=strict, route=route):
                    with self.assertRaises(VelaFixtureError) as ctx:
                        check_generic_bridge_route(route, strict_consent=strict)
                    self.assertEqual(ctx.exception.code, "UnboundInstallRouteDenied")

    def test_p09b07_passive_observer_cap_retire_and_no_rearm(self) -> None:
        obs = PassivePromptObserver(view=42, generation=1)
        armed = obs.arm()
        self.assertEqual(armed["phase"], "armed")
        self.assertFalse(armed["gate_open"])
        self.assertFalse(armed["ownership_proven"])

        # Sample valid 5-field shape and invalid shape, up to and past cap=32.
        obs.observe_discarded(["Vela", "0.32.1", "req-1", "deadbeef", 0], active_rpc=True)
        obs.observe_discarded(["Vela", "0.32.1"], active_rpc=False)
        for idx in range(PASSIVE_OBSERVER_CAP + 5):
            obs.observe_discarded(["Vela", "0.32.1", f"req-{idx}", "h", 0], active_rpc=False)
        self.assertEqual(obs.total, PASSIVE_OBSERVER_CAP)
        self.assertEqual(obs.five_field_shape, PASSIVE_OBSERVER_CAP - 1)
        self.assertEqual(obs.during_rpc, 1)

        retired = obs.retire("scope_end", tail_unassigned=0)
        self.assertEqual(retired["phase"], "retired")
        self.assertTrue(retired["capped"])
        self.assertFalse(retired["gate_open"])
        self.assertFalse(retired["ownership_proven"])
        self.assertEqual([r["seq"] for r in obs.records], list(range(1, len(obs.records) + 1)))

        # Cannot re-arm or sample after retire.
        with self.assertRaises(VelaFixtureError) as ctx:
            obs.arm()
        self.assertEqual(ctx.exception.code, "ObserverAlreadyUsed")
        self.assertIsNone(obs.observe_discarded(["Vela", "0.32.1", "late", "h", 0]))

        # Context-change tail accounting vs session_lost unknown tail.
        obs2 = PassivePromptObserver(view=43, generation=2)
        obs2.arm()
        obs2.observe_discarded(["Vela", "0.32.1", "req", "h", 0], active_rpc=True)
        r2 = obs2.retire("context_changed", tail_unassigned=2)
        self.assertTrue(r2["tail_known"])
        self.assertEqual(r2["tail_unassigned"], 2)

        obs3 = PassivePromptObserver(view=44, generation=3)
        obs3.arm()
        r3 = obs3.retire("session_lost")
        self.assertFalse(r3["tail_known"])

    def test_p09b07_bound_native_b_cancel_receipt_and_all_negative_controls(self) -> None:
        modal = BoundInstallPromptModal()

        # Negative 1: no active modal -> B does not emit cancel.
        no_modal = modal.press_b(view=7001, generation=3, owner=1000)
        self.assertFalse(no_modal["modal_was_active"])
        self.assertFalse(no_modal["b_consumed"])
        self.assertEqual(no_modal["cancel_calls"], 0)

        # Open bound modal and verify default focus is Cancel.
        opened = modal.open_bound_prompt(
            view=7001, generation=3, owner=1000, request_id="fixture-p09b07-prompt", rpc_id=19, started_ms=500
        )
        self.assertEqual(opened["focused"], "Cancel")

        # Negative 2: wrong view, generation, owner, or request_id rejected with 0 RPCs.
        for bad_kwargs in (
            dict(view=7002, generation=3, owner=1000, request_id="fixture-p09b07-prompt"),
            dict(view=7001, generation=4, owner=1000, request_id="fixture-p09b07-prompt"),
            dict(view=7001, generation=3, owner=2000, request_id="fixture-p09b07-prompt"),
            dict(view=7001, generation=3, owner=1000, request_id="other-request"),
        ):
            with self.subTest(bad=bad_kwargs):
                res = modal.press_b(**bad_kwargs, now_ms=1000)
                self.assertEqual(res["outcome"], "WrongBindingRejected")
                self.assertFalse(res["b_consumed"])
                self.assertEqual(modal.cancel_calls, 0)
        self.assertTrue(modal.is_active)

        # Positive: exact bound B press emits ONE cancel RPC and validates exact null ACK.
        res = modal.press_b(
            view=7001, generation=3, owner=1000, request_id="fixture-p09b07-prompt", now_ms=2500
        )
        self.assertEqual(res["outcome"], "Cancelled")
        self.assertTrue(res["b_consumed"])
        self.assertTrue(res["modal_retired"])
        self.assertEqual(res["request"], {
            "type": 0,
            "id": 19,
            "route": "utilities/cancel_plugin_install",
            "args": ["fixture-p09b07-prompt"],
        })
        self.assertEqual(res["receipt"], {"type": 1, "id": 19, "result": None})
        self.assertEqual((modal.cancel_calls, modal.confirm_calls, modal.install_calls), (1, 0, 0))

        # Negative 3: repeat B press after consume sends 0 extra RPCs.
        repeat = modal.press_b(
            view=7001, generation=3, owner=1000, request_id="fixture-p09b07-prompt", now_ms=2600
        )
        self.assertEqual(repeat["outcome"], "NoModalNavigation")
        self.assertEqual(modal.cancel_calls, 1)

        # Negative 4: teardown retires modal so late B sends 0 RPCs.
        modal.open_bound_prompt(view=7001, generation=4, owner=1000, request_id="req-2", rpc_id=20, started_ms=0)
        modal.teardown()
        after_td = modal.press_b(view=7001, generation=4, owner=1000, request_id="req-2", now_ms=500)
        self.assertEqual(after_td["outcome"], "NoModalNavigation")
        self.assertEqual(modal.cancel_calls, 1)

        # Negative 5: 30s deadline expiry retires modal with 0 RPCs.
        modal.open_bound_prompt(view=7001, generation=5, owner=1000, request_id="req-3", rpc_id=21, started_ms=100)
        expired = modal.press_b(
            view=7001, generation=5, owner=1000, request_id="req-3",
            now_ms=100 + INSTALL_PROMPT_DEADLINE_MS + 1,
        )
        self.assertEqual(expired["outcome"], "DeadlineExpired")
        self.assertEqual(modal.cancel_calls, 1)

        # Negative 6: non-null or wrong-id ACK must NOT report Cancelled.
        for bad_ack in (
            None,
            {"type": 1, "id": 22},
            {"type": 1, "id": 22, "result": True},
            {"type": 1, "id": 22, "result": 0},
            {"type": 1, "id": 999, "result": None},
            {"type": -1, "id": 22, "result": None},
        ):
            with self.subTest(bad_ack=bad_ack):
                m = BoundInstallPromptModal()
                m.open_bound_prompt(view=7001, generation=6, owner=1000, request_id="req-ack", rpc_id=22, started_ms=0)
                out = m.press_b(
                    view=7001, generation=6, owner=1000, request_id="req-ack", now_ms=1000,
                    rpc_responder=lambda _req, reply=bad_ack: reply,
                )
                self.assertEqual(out["outcome"], "CancelUnconfirmed")
                self.assertEqual(m.cancel_calls, 1)

    # --- P09b.06: Backup + Staged Upgrade + Lossless Migration ---

    def test_p09b06_upgrade_backup_and_lossless_migration_v1_to_v2_with_idempotency(self) -> None:
        with VelaSandbox() as box:
            # Cancel at review writes nothing.
            cancelled = box.stage_upgrade_with_migration(box.upgrade_zip_bytes, confirm=False)
            self.assertTrue(cancelled["cancelled_at_review"])
            self.assertEqual(cancelled["filesystem_writes"], 0)
            self.assertEqual(tree_file_manifest(box.vela_dir), box.baseline_vela_manifest)
            self.assertEqual(tree_file_manifest(box.settings_dir), box.baseline_settings_manifest)

            # Confirmed upgrade + migration.
            res = box.stage_upgrade_with_migration(box.upgrade_zip_bytes, confirm=True)
            self.assertTrue(res["committed"])
            self.assertEqual(res["active_version"], NEW_VERSION)
            self.assertEqual(res["transition_count"], 2)
            self.assertEqual(res["grant_epoch"], 2)
            self.assertEqual(res["grants_revoked"], 1)
            self.assertFalse(res["backend_health_verified"])
            self.assertEqual(res["migration"]["from_schema"], 1)
            self.assertEqual(res["migration"]["to_schema"], 2)
            self.assertEqual(res["migration"]["preserved_games"], ["3447040", "553420"])

            # Verify ui_settings migrated cleanly while preserving all user prefs and per-game files.
            ui = json.loads((box.settings_dir / "ui_settings.json").read_text(encoding="utf-8"))
            self.assertEqual(ui["schema_version"], 2)
            self.assertEqual(ui["paused_all"], False)
            self.assertEqual(ui["npu_power_mode"], "auto")
            self.assertEqual(ui["telemetry_hz"], 60)
            self.assertEqual(ui["migrated_from_version"], OLD_VERSION)
            for rel in ("live/553420.json", "live/3447040.json", "gamecfg/npusr.ini", "gamecfg/npufg.ini"):
                self.assertEqual(tree_file_manifest(box.settings_dir)[rel], box.baseline_settings_manifest[rel])

            # Grants ledger advanced epoch and cleared old 0.25.1 grants.
            grants = box.read_grants()
            self.assertEqual(grants["epoch"], 2)
            self.assertEqual(grants["records"], [])

            # Re-running migration on v2 is a strict no-op.
            manifest_v2 = tree_file_manifest(box.settings_dir)
            noop = box.migrate_settings_v1_to_v2()
            self.assertTrue(noop["idempotent_noop"])
            self.assertEqual(tree_file_manifest(box.settings_dir), manifest_v2)

            # Explicit Loader readback verifies version consistency.
            readback = box.reconcile_loader_readback(NEW_VERSION)
            self.assertTrue(readback["backend_health_verified"])
            box.assert_redlines_intact()

    def test_p09b06_mid_migration_and_post_swap_faults_compensate_to_exact_v1_baseline(self) -> None:
        for fault_flag, expected_code in (
            ("inject_migration_fault", "MigrationFault"),
            ("inject_post_swap_fault", "PostSwapVerifyFailed"),
        ):
            with self.subTest(fault=fault_flag), VelaSandbox() as box:
                res = box.stage_upgrade_with_migration(
                    box.upgrade_zip_bytes, confirm=True, **{fault_flag: True}
                )
                self.assertFalse(res["committed"])
                self.assertTrue(res["compensated_disk_restored"])
                self.assertEqual(res["fault_code"], expected_code)
                self.assertEqual(res["active_version"], OLD_VERSION)
                self.assertEqual(tree_file_manifest(box.vela_dir), box.baseline_vela_manifest)
                self.assertEqual(tree_file_manifest(box.settings_dir), box.baseline_settings_manifest)
                # Grants and staging state remain at baseline generation 1.
                self.assertEqual(box.read_grants()["epoch"], 1)
                self.assertEqual(box.read_staging_state()["plugins"][PLUGIN_NAME]["transition_count"], 1)
                box.assert_redlines_intact()

    # --- P09b.08: Rollback from Verified Backup ---

    def test_p09b08_rollback_restores_exact_0251_plugin_and_v1_settings_and_advances_epochs(self) -> None:
        with VelaSandbox() as box:
            # Before upgrade, rollback fails closed with NoRollbackBackup.
            with self.assertRaises(VelaFixtureError) as ctx:
                box.review_rollback()
            self.assertEqual(ctx.exception.code, "NoRollbackBackup")

            upgraded = box.stage_upgrade_with_migration(box.upgrade_zip_bytes, confirm=True)
            v2_plugin_manifest = tree_file_manifest(box.vela_dir)
            v2_settings_manifest = tree_file_manifest(box.settings_dir)

            # Cancel at rollback review writes nothing and keeps 0.32.1 v2 intact.
            review = box.review_rollback()
            self.assertEqual(review["default_focus"], "Cancel")
            self.assertEqual(review["target_version"], OLD_VERSION)
            cancelled = box.commit_rollback(confirm=False)
            self.assertTrue(cancelled["cancelled_at_review"])
            self.assertEqual(tree_file_manifest(box.vela_dir), v2_plugin_manifest)
            self.assertEqual(tree_file_manifest(box.settings_dir), v2_settings_manifest)

            # Stale transition_count or grant_epoch rejected fail-closed.
            for bad_args in (
                dict(expected_transition=1, expected_grant_epoch=upgraded["grant_epoch"]),
                dict(expected_transition=upgraded["transition_count"], expected_grant_epoch=1),
            ):
                with self.subTest(bad_args=bad_args), self.assertRaises(VelaFixtureError) as ctx:
                    box.commit_rollback(confirm=True, **bad_args)
                self.assertEqual(ctx.exception.code, "PreconditionChanged")

            # Confirmed rollback restores exact 0.25.1 plugin bytes and exact v1 settings bytes.
            rb = box.commit_rollback(
                confirm=True,
                expected_transition=upgraded["transition_count"],
                expected_grant_epoch=upgraded["grant_epoch"],
            )
            self.assertTrue(rb["rolled_back"])
            self.assertEqual(rb["native_result"], "disk_restored")
            self.assertEqual(rb["active_version"], OLD_VERSION)
            self.assertFalse(rb["backend_health_verified"])
            self.assertEqual(rb["transition_count"], 3)
            self.assertEqual(rb["grant_epoch"], 3)
            self.assertEqual(tree_file_manifest(box.vela_dir), box.baseline_vela_manifest)
            self.assertEqual(tree_file_manifest(box.settings_dir), box.baseline_settings_manifest)

            # Mismatched Loader readback keeps backend_health_verified=False; exact match verifies True.
            stale_rb = box.reconcile_loader_readback(NEW_VERSION)
            self.assertFalse(stale_rb["backend_health_verified"])
            ok_rb = box.reconcile_loader_readback(OLD_VERSION)
            self.assertTrue(ok_rb["backend_health_verified"])

            # Consumed backup cannot be re-rolled back.
            with self.assertRaises(VelaFixtureError) as ctx:
                box.commit_rollback(confirm=True)
            self.assertEqual(ctx.exception.code, "NoRollbackBackup")
            box.assert_redlines_intact()

    def test_p09b08_tampered_or_missing_backup_state_corrupt_and_npu_lock_fail_closed(self) -> None:
        # 1. Tampered plugin backup -> DigestMismatch, live 0.32.1 untouched.
        with VelaSandbox() as box:
            upgraded = box.stage_upgrade_with_migration(box.upgrade_zip_bytes, confirm=True)
            v2_plugin = tree_file_manifest(box.vela_dir)
            bak_file = box.backups_dir / upgraded["backup_id"] / "plugin" / "main.py"
            bak_file.write_bytes(b"# tampered backup\n")
            with self.assertRaises(VelaFixtureError) as ctx:
                box.commit_rollback(confirm=True)
            self.assertEqual(ctx.exception.code, "DigestMismatch")
            self.assertEqual(tree_file_manifest(box.vela_dir), v2_plugin)

        # 2. Tampered settings backup -> DigestMismatch, live v2 settings untouched.
        with VelaSandbox() as box:
            upgraded = box.stage_upgrade_with_migration(box.upgrade_zip_bytes, confirm=True)
            v2_settings = tree_file_manifest(box.settings_dir)
            bak_cfg = box.backups_dir / upgraded["backup_id"] / "settings" / "ui_settings.json"
            bak_cfg.write_bytes(b'{"tampered": true}\n')
            with self.assertRaises(VelaFixtureError) as ctx:
                box.commit_rollback(confirm=True)
            self.assertEqual(ctx.exception.code, "DigestMismatch")
            self.assertEqual(tree_file_manifest(box.settings_dir), v2_settings)

        # 3. Missing backup directory -> BackupMissing.
        with VelaSandbox() as box:
            upgraded = box.stage_upgrade_with_migration(box.upgrade_zip_bytes, confirm=True)
            shutil.rmtree(box.backups_dir / upgraded["backup_id"])
            with self.assertRaises(VelaFixtureError) as ctx:
                box.commit_rollback(confirm=True)
            self.assertEqual(ctx.exception.code, "BackupMissing")

        # 4. Corrupt state.json -> StateCorrupt.
        with VelaSandbox() as box:
            (box.staging_dir / "state.json").write_bytes(b"{corrupt")
            with self.assertRaises(VelaFixtureError) as ctx:
                box.review_rollback()
            self.assertEqual(ctx.exception.code, "StateCorrupt")

        # 5. Odin3 NPU Power rollback -> ReadOnlyLocked.
        with VelaSandbox() as box:
            with self.assertRaises(VelaFixtureError) as ctx:
                box.review_rollback(plugin_name="Odin3 NPU Power")
            self.assertEqual(ctx.exception.code, "ReadOnlyLocked")

        # 6. Reparse/symlink entry inside backup fails closed (UnsafeFileType).
        with VelaSandbox() as box:
            upgraded = box.stage_upgrade_with_migration(box.upgrade_zip_bytes, confirm=True)
            bak_file = box.backups_dir / upgraded["backup_id"] / "plugin" / "main.py"
            real_lstat = Path.lstat
            fake_reparse = types.SimpleNamespace(
                st_mode=bak_file.stat().st_mode,
                st_nlink=1,
                st_size=bak_file.stat().st_size,
                st_file_attributes=0x400,
            )

            def patched_lstat(self_path: Path):
                if self_path == bak_file:
                    return fake_reparse
                return real_lstat(self_path)

            with mock.patch.object(Path, "lstat", patched_lstat):
                with self.assertRaises(VelaFixtureError) as ctx:
                    box.commit_rollback(confirm=True)
                self.assertEqual(ctx.exception.code, "UnsafeFileType")

    def test_p09b06_p09b08_review_upgrade_and_custom_user_settings_roundtrip(self) -> None:
        with VelaSandbox() as box:
            # Customize user settings before upgrade (non-default paused_all/power/per-game profile).
            ui_path = box.settings_dir / "ui_settings.json"
            ui_path.write_bytes(p09b._canonical_json_bytes({
                "schema_version": 1,
                "paused_all": True,
                "npu_power_mode": "perf",
                "telemetry_hz": 120,
            }))
            game_path = box.settings_dir / "live" / "553420.json"
            game_path.write_bytes(p09b._canonical_json_bytes({
                "appid": 553420, "model": "cunny_hq", "in_res": "600p", "npuexact": 0,
            }))
            custom_settings_before = tree_file_manifest(box.settings_dir)

            # Read-only StagePreview reports Cancel default focus with zero disk writes.
            preview = box.review_upgrade(box.upgrade_zip_bytes)
            self.assertEqual(preview["operation"], "upgrade")
            self.assertEqual(preview["default_focus"], "Cancel")
            self.assertTrue(preview["will_create_backup"])
            self.assertTrue(preview["will_invalidate_grants"])
            self.assertEqual(tree_file_manifest(box.settings_dir), custom_settings_before)

            # Upgrade + migration preserves every custom setting into v2.
            upgraded = box.stage_upgrade_with_migration(box.upgrade_zip_bytes, confirm=True)
            self.assertTrue(upgraded["committed"])
            ui_v2 = json.loads(ui_path.read_text(encoding="utf-8"))
            self.assertEqual(ui_v2["schema_version"], 2)
            self.assertTrue(ui_v2["paused_all"])
            self.assertEqual(ui_v2["npu_power_mode"], "perf")
            self.assertEqual(ui_v2["telemetry_hz"], 120)
            self.assertEqual(json.loads(game_path.read_text(encoding="utf-8"))["model"], "cunny_hq")

            # Rollback restores exact pre-update custom v1 settings byte-for-byte.
            rb = box.commit_rollback(confirm=True)
            self.assertTrue(rb["rolled_back"])
            self.assertEqual(tree_file_manifest(box.settings_dir), custom_settings_before)
            box.assert_redlines_intact()

    # --- End-to-end rehearsal & CLI ---

    def test_rehearse_and_cli_cover_all_three_rows_and_never_promote_device_qa(self) -> None:
        p = plan()
        self.assertEqual(p["source"], SOURCE)
        self.assertEqual(p["device_qa"], "not_run")
        self.assertEqual(p["product_status"], "not_run")
        self.assertEqual(set(p["rows"]), {"P09b.06", "P09b.07", "P09b.08"})

        for strict in (False, True):
            with self.subTest(strict=strict):
                report = rehearse(strict_consent=strict)
                self.assertEqual(report["fixture_status"], "pass")
                self.assertEqual(report["device_qa"], "not_run")
                self.assertEqual(report["product_status"], "not_run")
                for row in ("P09b.06", "P09b.07", "P09b.08"):
                    self.assertEqual(report["rows"][row]["fixture_result"], "pass")
                    self.assertEqual(report["rows"][row]["product_status"], "not_run")
                    self.assertTrue(report["rows"][row]["npu_power_zero_writes"])

        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(main(["rehearse", "--row", "P09b.07", "--strict-consent"]), 0)
        cli = json.loads(out.getvalue())
        self.assertEqual(cli["rows"]["P09b.07"]["fixture_result"], "pass")
        self.assertEqual(cli["rows"]["P09b.06"]["fixture_result"], "not_run")
        self.assertEqual(cli["rows"]["P09b.08"]["fixture_result"], "not_run")

        err_out = io.StringIO()
        with contextlib.redirect_stdout(err_out), mock.patch.object(
            p09b, "rehearse", side_effect=VelaFixtureError("SyntheticBlock", "blocked")
        ):
            self.assertEqual(main(["rehearse"]), 2)
        blocked = json.loads(err_out.getvalue())
        self.assertEqual(blocked["fixture_status"], "blocked")
        self.assertEqual(blocked["error_code"], "SyntheticBlock")
        self.assertEqual(blocked["device_qa"], "not_run")


if __name__ == "__main__":
    unittest.main()
