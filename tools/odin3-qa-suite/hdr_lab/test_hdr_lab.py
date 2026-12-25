"""Synthetic, no device access; fixture consistency is not HDR acceptance."""

from contextlib import redirect_stdout
from io import StringIO
import json
import unittest
from unittest.mock import patch

import hdr_lab


def record(scope="fixture"):
    data = hdr_lab.template()
    data["scope"] = scope
    data["offline"].update(
        base_commit="a" * 40, candidate_commit="b" * 40, evidence_sha256="c" * 64,
        current_takeover_reviewed=True, offline_checks_clean=True, restore_procedure_reviewed=True,
    )
    data["controlled_trial"].update(
        operator_approval_ref="fixture-approval", rollback_evidence_sha256="d" * 64,
        rollback_confirmed=True,
    )
    prefix = None
    for i, name in enumerate(hdr_lab.PHASES):
        item = data[name]
        sample = name + "_window"
        item.update(captured_ns=(i + 1) * 100, window_id=sample,
                    boot_sha256="b" * 64, compositor_sha256="c" * 64,
                    blank_frame_observed=False)
        item["output"].update(
            connector="DSI-1", active=True, mode_hz=120,
            stable_state_sha256=("f" if name == "trial" else "a") * 64,
        )
        item["dri"].update(window_id=sample, evidence_sha256="e" * 64, crtc_id=257, primary_plane_id=47)
        item["scanout"].update(window_id=sample, source_scope=scope, evidence_sha256="f" * 64,
                               result="primary-aligned")
        item["backlight"].update(requested=10, actual=11 if name == "trial" else 10, maximum=255)
        capture = str(i + 1) * 64
        item["journal"].update(capture_sha256=capture, basis_sha256="f" * 64, complete=True,
                               counts={"dpu": 4, "lut": 2, "enc35": 1})
        if prefix is not None:
            item["journal"]["verified_prefix_sha256"] = prefix
        prefix = capture
    data["trial"]["hdr"].update(
        target_nits=650, path_result="plane-lut-consistent", binding_report_sha256="f" * 64,
        measurement_window_id="trial_window", photometer_evidence_sha256="a" * 64,
        peak_cd_m2=655.0, uncertainty_cd_m2=5.0,
    )
    return data


class HdrLabTests(unittest.TestCase):
    def test_plan_is_staged_and_template_unknown(self):
        plan = hdr_lab.plan()
        self.assertEqual([row["name"] for row in plan["stages"]],
                         ["offline", "read-only baseline", "controlled device test"])
        report, code = hdr_lab.review(hdr_lab.template())
        self.assertEqual((report["status"], code), ("BLOCKED", 2))
        self.assertIn("trial.hdr.peak_cd_m2", report["unverified_fields"])
        self.assertIsNone(report["error_deltas"]["baseline_to_trial"]["dpu"])
        self.assertFalse(report["device_actions_performed"])

    def test_fixture_not_promoted_and_historical_counts_not_errors(self):
        report, code = hdr_lab.review(record())
        self.assertEqual((report["status"], code), ("FIXTURE_ONLY", 2))
        self.assertEqual(report["error_deltas"]["baseline_to_trial"],
                         {"dpu": 0, "lut": 0, "enc35": 0})
        self.assertEqual(report["error_deltas"]["trial_to_restored"],
                         {"dpu": 0, "lut": 0, "enc35": 0})

    def test_structurally_complete_panel_only_goes_to_manual_review(self):
        report, code = hdr_lab.review(record("panel"))
        self.assertEqual((report["status"], code), ("MANUAL_REVIEW_REQUIRED", 0))
        self.assertEqual(report["device_acceptance"], "not_verified")
        self.assertEqual(report["measured_lower_cd_m2"], 650)

    def test_instrument_is_required_not_configuration(self):
        data = record("panel")
        data["trial"]["hdr"]["peak_cd_m2"] = None
        report, code = hdr_lab.review(data)
        self.assertEqual((report["status"], code), ("BLOCKED", 2))
        self.assertIn("trial.hdr.peak_cd_m2", report["unverified_fields"])
        self.assertIsNone(report["measured_lower_cd_m2"])

    def test_optical_uncertainty_cannot_be_ignored(self):
        data = record("panel")
        data["trial"]["hdr"]["peak_cd_m2"] = 654.9
        report, code = hdr_lab.review(data)
        self.assertEqual((report["status"], code), ("STOP", 1))
        self.assertIn("trial.measured_lower_bound_below_650", report["stop_reasons"])

    def test_mismatched_windows_or_offline_fixture_cannot_supply_panel_evidence(self):
        for group, key, value, expected in (
            ("dri", "window_id", "old", "trial.dri_wrong_window"),
            ("scanout", "window_id", "other", "trial.scanout_wrong_window"),
            ("scanout", "source_scope", "fixture", "trial.scanout_scope_mismatch"),
            ("hdr", "measurement_window_id", "other", "trial.photometer_wrong_window"),
            ("hdr", "binding_report_sha256", "a" * 64, "trial.lut_and_scanout_reports_differ"),
        ):
            with self.subTest(group=group, key=key):
                data = record("panel")
                data["trial"][group][key] = value
                report, code = hdr_lab.review(data)
                self.assertEqual((report["status"], code), ("BLOCKED", 2))
                self.assertIn(expected, report["evidence_gaps"])

    def test_each_new_error_and_counter_reset_stops(self):
        for key in hdr_lab.ERRORS:
            for delta in (-1, 1):
                with self.subTest(key=key, delta=delta):
                    data = record()
                    data["trial"]["journal"]["counts"][key] += delta
                    data["restored"]["journal"]["counts"][key] += delta
                    report, code = hdr_lab.review(data)
                    self.assertEqual((report["status"], code), ("STOP", 1))
                    self.assertEqual(report["error_deltas"]["baseline_to_trial"][key], delta)

    def test_hard_gate_retains_errors_during_restore(self):
        data = record()
        data["restored"]["journal"]["counts"]["enc35"] += 1
        report, code = hdr_lab.review(data)
        self.assertEqual((report["status"], code), ("STOP", 1))
        self.assertIn("trial_to_restored.enc35_new_error", report["stop_reasons"])

    def test_prefix_or_basis_mismatch_and_partial_journal_are_unknown(self):
        for key, value in (("verified_prefix_sha256", "c" * 64), ("complete", False),
                           ("basis_sha256", "c" * 64)):
            with self.subTest(key=key):
                data = record()
                data["trial"]["journal"][key] = value
                report, code = hdr_lab.review(data)
                self.assertEqual((report["status"], code), ("BLOCKED", 2))
                self.assertIn("baseline_to_trial.journal_continuity_unproven", report["evidence_gaps"])
                self.assertIsNone(report["error_deltas"]["baseline_to_trial"]["enc35"])

    def test_reboot_compositor_replacement_and_nonmonotonic_are_stop(self):
        for key, value in (("boot_sha256", "d" * 64), ("compositor_sha256", "e" * 64), ("captured_ns", 100)):
            with self.subTest(key=key):
                data = record()
                data["trial"][key] = value
                report, code = hdr_lab.review(data)
                self.assertEqual((report["status"], code), ("STOP", 1))

    def test_rollback_drift_is_stop(self):
        for group, key, value in (("backlight", "actual", 20), ("backlight", "requested", 20),
                                  ("output", "stable_state_sha256", "b" * 64)):
            with self.subTest(group=group, key=key):
                data = record()
                data["restored"][group][key] = value
                report, code = hdr_lab.review(data)
                self.assertEqual((report["status"], code), ("STOP", 1))

    def test_mode_scanout_and_blank_frame_hard_stops(self):
        for group, key, value in (
            ("output", "mode_hz", 60), ("output", "connector", "other"),
            ("scanout", "result", "composited"), ("dri", "primary_plane_id", None),
            (None, "blank_frame_observed", True),
        ):
            with self.subTest(group=group, key=key):
                data = record()
                target = data["trial"][group] if group is not None else data["trial"]
                target[key] = value
                report, code = hdr_lab.review(data)
                self.assertEqual((report["status"], code), ("BLOCKED", 2) if value is None else ("STOP", 1))

    def test_strict_evidence_parser(self):
        schema = hdr_lab.SCHEMA
        for raw in (b"\xff", b"[]", b"{}", b"x" * (hdr_lab.MAX_BYTES + 1),
                    ('{"schema":"%s","scope":"a","scope":"b"}' % schema).encode(),
                    ('{"schema":"%s","value":NaN}' % schema).encode(),
                    ('{"schema":"%s","value":999999999999999999999}' % schema).encode()):
            with self.subTest(data=raw[:30]), self.assertRaises(hdr_lab.EvidenceError):
                hdr_lab.parse(raw)
        evidence = hdr_lab.parse(json.dumps(record("panel")).encode("utf-8"))
        evidence["trial"]["journal"]["counts"]["dpu"] = True
        with self.assertRaises(hdr_lab.EvidenceError):
            hdr_lab.review(evidence)

    def test_cli_status_and_no_file_write(self):
        output = StringIO()
        with patch.object(hdr_lab, "read_saved", return_value=record()), redirect_stdout(output):
            code = hdr_lab.main(["validate", "fixture"])
        self.assertEqual((json.loads(output.getvalue())["status"], code), ("FIXTURE_ONLY", 2))

    def test_explicit_unc_is_refused_before_resolution(self):
        with patch.object(hdr_lab, "Path") as resolver:
            with self.assertRaises(hdr_lab.EvidenceError):
                hdr_lab.read_saved(r"\\server\share\evidence.json")
            resolver.assert_not_called()


def stage3_report(*, switched_sway=False, aborted=False, trial_refresh_mhz=120000, dual_iface_ok=True):
    wlr_stock = "1" * 64
    wlr_lab = "2" * 64
    core_base = {"dpu_plane_atomic_update": 15, "lut_skip": 1, "lut_timeout": 0, "enc35": 0}
    core_delta = {
        "dpu_plane_atomic_update": 0,
        "lut_skip": 0,
        "lut_timeout": 1 if aborted else 0,
        "enc35": 1 if aborted else 0,
    }
    ext_delta = {k: 0 for k in hdr_lab.STAGE3_EXTENDED_ERROR_KEYS}
    latest_core = {k: core_base[k] + core_delta[k] for k in core_base}
    dsi_base = {"name": "DSI-1", "active": True, "power": True, "width": 1080, "height": 1920, "refresh_mhz": 120000, "hdr": False}
    dsi_trial = dict(dsi_base, refresh_mhz=trial_refresh_mhz, hdr=True)
    rep = {
        "schema": hdr_lab.STAGE3_SCHEMA,
        "s0_baseline": {
            "boot_id": "synthetic-boot-id-0001",
            "sway": {"wlroots_sha256": wlr_stock},
            "kernel_counts": {"core": dict(core_base), "extended": dict(ext_delta)},
        },
        "step1_static_and_120hz_baseline": {
            "color_caps": {"panel_crtc": 257, "connector": 36, "dsi_lut_candidate": True},
            "panel_modes": {"active": {"width": 1080, "height": 1920, "refresh_mhz": 120000}, "exact_1080x1920_120hz": True},
            "sway_outputs_baseline": {"dsi1": dsi_base, "other_active_outputs": [], "internal_only": True},
            "home_planes": {"primary_planes": [47], "direct_scanout_ok": True},
            "baseline_game_planes": {"primary_planes": [47], "direct_scanout_ok": True},
        },
        "step2_optin_650nit_stress": {
            "lab_sway": (
                {"switched": True, "status": {"wlroots_sha256": wlr_lab}}
                if switched_sway else {"switched": False, "reason": "stock_sway_kept"}
            ),
            "sway_outputs_optin": {"dsi1": dsi_trial, "other_active_outputs": [], "internal_only": True},
            "dsi_hdr_active": True,
            "etc_pq_lut": {"valid": True},
            "game_stress": {
                "dual_iface_ok": dual_iface_ok,
                "resumed_planes": {"primary_planes": [47], "direct_scanout_ok": dual_iface_ok},
            },
        },
        "step3_rollback_and_redlines": {
            "app_ron_restored_exact": True,
            "tab_home_ok": True,
            "runner_restored_exact": True,
            "step3_120hz_direct_scanout_ok": True,
            "sway_final": {
                "wlroots_sha256": wlr_stock,
                "outputs": {"dsi1": dsi_base, "other_active_outputs": [], "internal_only": True},
            },
            "post_panel_modes": {"active": {"width": 1080, "height": 1920, "refresh_mhz": 120000}, "exact_1080x1920_120hz": True},
            "post_home_planes": {"primary_planes": [47], "direct_scanout_ok": True},
            "redlines": {
                **dict.fromkeys(hdr_lab.STAGE3_REDLINE_BOOL_KEYS, True),
                "manifests_same": dict.fromkeys(hdr_lab.STAGE3_MANIFEST_KEYS, True),
                "kernel_core_delta": core_delta,
                "kernel_extended_delta": ext_delta,
                "zero_panel_dpu_errors": not aborted,
                "all_ok": not aborted,
            },
        },
        "watchdog": {
            "aborted": aborted,
            "latest": {"core": latest_core, "extended": dict(ext_delta)},
        },
    }

    return add_rolling_wave(rep, redlines_ok=not aborted)


def add_rolling_wave(rep, *, prev="wave111", candidate="wave112", decision=None, **checks):
    """Build a synthetic saved rolling-wave receipt; never touch the device."""
    wrapper = hdr_lab._rolling_wrapper_policy()
    verified = [
        {"wave": "wave110", "binary_sha256": "a" * 64, "evidence_sha256": "1" * 64,
         "boot_ok": True, "redlines_ok": True},
        {"wave": prev, "binary_sha256": "b" * 64, "evidence_sha256": "2" * 64,
         "boot_ok": True, "redlines_ok": True},
    ]
    verified = [v for v in verified if v["wave"] != prev] + [verified[-1]]
    checks_full = dict.fromkeys(hdr_lab.ROLLING_WAVE_CHECKS, True)
    checks_full.update(checks)
    if decision is None:
        decision = wrapper.decide_post_qa_wave_action(
            previous_verified_wave=prev, candidate_wave=candidate, **checks_full)
    rep["rolling_wave"] = {
        "schema": hdr_lab.ROLLING_WAVE_SCHEMA,
        "verified_waves": verified, "verified_waves_sha256": wrapper.digest(verified),
        "previous_verified_wave": prev, "candidate_wave": candidate,
        "candidate_sha256": "c" * 64, "candidate_evidence_sha256": "3" * 64,
        "candidate_checks": checks_full, "wave_decision": decision,
    }
    prefix = "/var/home/armada/Applications/.aurora-qa-fast/aurora."
    rep["s0_baseline"].update(aurora_exe=prefix + prev, aurora_sha256="b" * 64)
    parked = decision["parked_wave"]
    rep["step3_rollback_and_redlines"].update(
        restored_exe=prefix + parked,
        restored_sha256=("c" if parked == candidate else "b") * 64,
    )
    return rep


class Stage3ContractTests(unittest.TestCase):
    def test_stage3_constants_match_hdr_lab_contract(self):
        plan = hdr_lab.plan()
        self.assertEqual(plan["connector"], "DSI-1")
        self.assertEqual(plan["mode_hz"], 120)
        self.assertEqual(plan["target_nits"], 650)
        self.assertEqual(hdr_lab.PHASES, ("baseline", "trial", "restored"))
        self.assertEqual(tuple(hdr_lab.STAGE3_CORE_ERROR_MAP), hdr_lab.ERRORS)
        self.assertEqual(hdr_lab.STAGE3_CORE_ERROR_MAP["lut"], ("lut_skip", "lut_timeout"))

    def test_map_stage3_core_counts_aggregates_lut_and_rejects_invalid(self):
        counts = hdr_lab.map_stage3_core_counts({
            "dpu_plane_atomic_update": 15,
            "lut_skip": 2,
            "lut_timeout": 3,
            "enc35": 1,
        })
        self.assertEqual(counts, {"dpu": 15, "lut": 5, "enc35": 1})
        for bad in (
            None,
            {"dpu_plane_atomic_update": 0, "lut_skip": 0, "enc35": 0},
            {"dpu_plane_atomic_update": True, "lut_skip": 0, "lut_timeout": 0, "enc35": 0},
            {"dpu_plane_atomic_update": -1, "lut_skip": 0, "lut_timeout": 0, "enc35": 0},
        ):
            with self.subTest(bad=bad), self.assertRaises(hdr_lab.EvidenceError):
                hdr_lab.map_stage3_core_counts(bad)

    def test_clean_stage3_report_maps_honestly_to_blocked_never_pass(self):
        ev = hdr_lab.from_stage3_report(stage3_report(), scope="panel")
        self.assertEqual(ev["baseline"]["journal"]["counts"], {"dpu": 15, "lut": 1, "enc35": 0})
        self.assertEqual(ev["restored"]["journal"]["counts"], {"dpu": 15, "lut": 1, "enc35": 0})
        self.assertEqual(ev["trial"]["hdr"]["target_nits"], 650)
        self.assertEqual(ev["trial"]["hdr"]["path_result"], "unverified")
        self.assertIsNone(ev["trial"]["hdr"]["peak_cd_m2"])
        self.assertIsNone(ev["baseline"]["backlight"]["actual"])
        self.assertIsNone(ev["trial"]["journal"]["verified_prefix_sha256"])

        report, code = hdr_lab.review(ev)
        self.assertEqual((report["status"], code), ("BLOCKED", 2))
        self.assertEqual(report["stop_reasons"], [])
        self.assertEqual(report["device_acceptance"], "not_verified")
        self.assertFalse(report["device_actions_performed"])
        self.assertIn("trial.hdr.peak_cd_m2", report["unverified_fields"])
        self.assertIn("trial.no_same_window_plane_lut_evidence", report["evidence_gaps"])
        self.assertIn("baseline_to_trial.journal_continuity_unproven", report["evidence_gaps"])

    def test_stage3_hard_failures_map_to_stop(self):
        cases = (
            ("watchdog_kernel_abort", {"aborted": True}, "controlled_trial.rollback_confirmed"),
            ("mode_drop_60hz", {"trial_refresh_mhz": 60000}, "trial.mode_not_120hz"),
            ("lost_direct_scanout", {"dual_iface_ok": False}, "trial.direct_scanout_lost"),
            ("compositor_swapped", {"switched_sway": True}, "baseline_to_trial.compositor_sha256_changed"),
        )
        for name, kwargs, expected_stop in cases:
            with self.subTest(case=name):
                ev = hdr_lab.from_stage3_report(stage3_report(**kwargs), scope="panel")
                report, code = hdr_lab.review(ev)
                self.assertEqual((report["status"], code), ("STOP", 1))
                self.assertIn(expected_stop, report["stop_reasons"])

    def test_from_stage3_report_rejects_wrong_schema_or_scope(self):
        with self.assertRaises(hdr_lab.EvidenceError):
            hdr_lab.from_stage3_report({"schema": "other"})
        with self.assertRaises(hdr_lab.EvidenceError):
            hdr_lab.from_stage3_report(stage3_report(), scope="live")

    def test_stage3_contract_summary_and_cli_cover_all_ssot_invariants(self):
        out = StringIO()
        with redirect_stdout(out):
            code = hdr_lab.main(["stage3-contract"])
        self.assertEqual(code, 0)
        contract = json.loads(out.getvalue())
        self.assertEqual(contract["runner_schema"], "stage3-hdr-lab-v1")
        self.assertEqual(contract["evidence_schema"], "odin3-hdr-lab-evidence-v1")
        self.assertFalse(contract["device_actions_performed"])
        self.assertEqual(contract["panel_mode"], {
            "width": 1080, "height": 1920, "refresh_mhz": 120000, "mode_hz": 120,
        })
        self.assertEqual(contract["lut"]["bytes"], 82720)
        self.assertEqual(contract["lut"]["entries_1d"], 257)
        self.assertEqual(contract["lut"]["entries_3d"], 17 ** 3)
        self.assertEqual(contract["lut"]["pq_650_peak_u32"], 46200 * 65537)
        self.assertEqual(contract["lut"]["etc_path"], "/etc/aurora/odin3/dsi650-pq.lut")
        self.assertEqual(
            [(row["id"], row["report_section"]) for row in contract["steps"]],
            [
                ("S0", "s0_baseline"),
                ("Step 1", "step1_static_and_120hz_baseline"),
                ("Step 2", "step2_optin_650nit_stress"),
                ("Step 3", "step3_rollback_and_redlines"),
            ],
        )
        self.assertEqual(contract["clauses"], ["S03.05", "W06.05", "W17.10", "W21.05"])
        self.assertEqual(
            contract["safety_guards"]["default_off_fail_closed_gates"],
            ["unset_both", "only_gate", "only_nits", "wrong_nits"],
        )
        self.assertEqual(
            contract["safety_guards"]["step2_scoped_optin_env"],
            {"WLR_ODIN_DSI_HDR": "1", "ARMADA_HDR_NITS": "650", "ENABLE_HDR_WSI": "1"},
        )
        self.assertTrue(contract["safety_guards"]["baseline_hdr_must_be_off"])
        self.assertTrue(contract["safety_guards"]["restored_hdr_must_be_off"])
        self.assertIsNone(contract["safety_guards"]["rollback_baseline_wave"])
        self.assertEqual(contract["safety_guards"]["rolling_wave"]["schema"], hdr_lab.ROLLING_WAVE_SCHEMA)
        self.assertEqual(contract["safety_guards"]["rolling_wave"]["minimum_wave_number"], 110)
        for flag in ("--step1-only", "--skip-step1-game", "--self-test", "--expected-lut-sha256",
                     "--sway-lab-dir", "--watchdog-interval", "--baseline-appid", "--stress-appid"):
            self.assertIn(flag, contract["cli"]["options"])

    def test_rolling_contract_cli_reads_saved_json_and_reports_missing_and_wrong_parked(self):
        for mode, status, expected_code in (
            ("clean", "BLOCKED", 2), ("missing", "BLOCKED", 2), ("wrong_parked", "STOP", 1),
        ):
            with self.subTest(mode=mode):
                rep = stage3_report()
                if mode == "missing":
                    rep.pop("rolling_wave")
                elif mode == "wrong_parked":
                    rep["step3_rollback_and_redlines"]["restored_sha256"] = "a" * 64
                raw = json.dumps(rep).encode("utf-8")
                out = StringIO()
                with patch.object(hdr_lab, "_read_saved_bytes", return_value=raw) as read, redirect_stdout(out):
                    code = hdr_lab.main(["review-stage3", "saved-report.json", "--scope", "panel"])
                read.assert_called_once_with("saved-report.json", max_bytes=hdr_lab.STAGE3_MAX_BYTES)
                parsed = json.loads(out.getvalue())
                self.assertEqual((parsed["status"], code), (status, expected_code))
                self.assertFalse(parsed["device_actions_performed"])
                self.assertEqual(parsed["device_acceptance"], "not_verified")

    def test_rolling_policy_uses_actual_latest_and_no_dynamic_device_actions(self):
        for prev, cand in (("wave111", "wave112"), ("wave120", "wave121"),
                           ("wave120a", "wave120b"), ("wave999", "wave1000")):
            with self.subTest(prev=prev, candidate=cand):
                rep = add_rolling_wave(stage3_report(), prev=prev, candidate=cand)
                # Ordering in manifest is not a privilege or priority override.
                row = rep["rolling_wave"]
                row["verified_waves"].reverse()
                row["verified_waves_sha256"] = hdr_lab._rolling_wrapper_policy().digest(row["verified_waves"])
                res, code = hdr_lab.review_stage3(rep, scope="panel")
                self.assertEqual((res["status"], code), ("BLOCKED", 2))
                rolling = res["stage3_summary"]["rolling_wave"]
                self.assertEqual(rolling["previous_verified_wave"], prev)
                self.assertEqual(rolling["expected_parked_wave"], cand)
                self.assertEqual(rolling["decision"]["action"], "keep_candidate")
                self.assertTrue(rolling["receipt_verified"])
                self.assertFalse(res["device_actions_performed"])
                self.assertEqual(res["device_acceptance"], "not_verified")

    def test_rolling_policy_failure_reverts_only_to_proven_predecessor_and_stays_stop(self):
        for gate in ("candidate_boot_ok", "redlines_ok", "app_ron_restored_ok",
                     "dsi_120hz_ok", "fs_guard_ok", "sway_stacking_ok"):
            with self.subTest(gate=gate):
                rep = add_rolling_wave(stage3_report(), **{gate: False})
                res, code = hdr_lab.review_stage3(rep)
                rolling = res["stage3_summary"]["rolling_wave"]
                self.assertEqual((res["status"], code), ("STOP", 1))
                self.assertIn("stage3.rolling.candidate_failed", res["stop_reasons"])
                self.assertTrue(rolling["receipt_verified"])
                self.assertTrue(rolling["decision"]["rollback_triggered"])
                self.assertEqual(rolling["observed_parked_wave"], "wave111")
                self.assertEqual(rolling["decision"]["latest_verified_wave"], "wave111")

    def test_rolling_missing_evidence_never_confirms_rollback(self):
        for mut, reason in (
            (lambda r: r.pop("rolling_wave"), "manifest_missing"),
            (lambda r: r["rolling_wave"].pop("verified_waves_sha256"), "manifest_fields_missing"),
            (lambda r: r["rolling_wave"]["candidate_checks"].pop("candidate_boot_ok"), "candidate_checks_missing"),
            (lambda r: r["s0_baseline"].pop("aurora_sha256"), "baseline_readback_missing"),
            (lambda r: r["step3_rollback_and_redlines"].pop("restored_sha256"), "parked_readback_missing"),
            (lambda r: r["step3_rollback_and_redlines"]["redlines"]["manifests_same"].pop("saves"), "restored_manifests_missing"),
        ):
            with self.subTest(reason=reason):
                rep = stage3_report()
                mut(rep)
                res, code = hdr_lab.review_stage3(rep)
                self.assertEqual((res["status"], code), ("BLOCKED", 2))
                self.assertIn("stage3.rolling." + reason, res["evidence_gaps"])
                self.assertIsNone(res["stage3_summary"]["rolling_wave"]["receipt_verified"])
                self.assertIsNone(hdr_lab.from_stage3_report(rep)["controlled_trial"]["rollback_confirmed"])

    def test_rolling_invalid_or_downgrade_stops(self):
        def replace_manifest(rep, mutate):
            row = rep["rolling_wave"]
            mutate(row["verified_waves"])
            row["verified_waves_sha256"] = hdr_lab._rolling_wrapper_policy().digest(row["verified_waves"])
        for mut, reason in (
            (lambda r: r["rolling_wave"].update(verified_waves_sha256="f" * 64), "manifest_digest_mismatch"),
            (lambda r: replace_manifest(r, lambda items: items[0].update(wave="wave42g")), "obsolete_verified_wave"),
            (lambda r: replace_manifest(r, lambda items: items.append(dict(items[-1]))), "duplicate_verified_wave"),
            (lambda r: replace_manifest(r, lambda items: items[-1].update(redlines_ok=False)), "unverified_manifest_wave"),
            (lambda r: replace_manifest(r, lambda items: items[-1].update(evidence_sha256="0" * 64)), "invalid_verified_entry_pin"),
            (lambda r: r["rolling_wave"].update(previous_verified_wave="wave110"), "previous_not_latest_verified"),
            (lambda r: r["rolling_wave"].update(candidate_wave="wave109"), "candidate_downgrade_or_reuse"),
            (lambda r: r["rolling_wave"].update(candidate_wave="wave111"), "candidate_downgrade_or_reuse"),
            (lambda r: r["rolling_wave"].update(candidate_wave="wave0112"), "invalid_wave"),
            (lambda r: r["rolling_wave"].update(candidate_sha256="b" * 64), "candidate_binary_reused"),
            (lambda r: r["rolling_wave"].update(candidate_sha256="a" * 64), "candidate_binary_reused"),
            (lambda r: r["rolling_wave"].update(candidate_evidence_sha256="2" * 64), "candidate_evidence_reused"),
            (lambda r: replace_manifest(r, lambda items: items[0].update(binary_sha256=items[-1]["binary_sha256"])), "duplicate_verified_pin"),
            (lambda r: r["rolling_wave"]["candidate_checks"].update(cases_ok="true"), "invalid_candidate_checks"),
            (lambda r: r["rolling_wave"]["wave_decision"].update(parked_wave="wave42g"), "decision_mismatch"),
            (lambda r: r["s0_baseline"].update(aurora_sha256="f" * 64), "baseline_pin_mismatch"),
            (lambda r: r["step3_rollback_and_redlines"].update(restored_sha256="b" * 64), "parked_pin_mismatch"),
            (lambda r: r["step3_rollback_and_redlines"].update(restored_exe="/var/home/armada/Applications/Aurora/aurora.wave112"), "invalid_observed_wave"),
            (lambda r: r["step3_rollback_and_redlines"].update(restored_exe="/var/home/armada/Applications/Aurora/.aurora-qa-fast/aurora.wave112"), "invalid_observed_wave"),
            (lambda r: r["step3_rollback_and_redlines"].update(restored_wave42g=True), "obsolete_restore"),
        ):
            with self.subTest(reason=reason):
                rep = stage3_report()
                mut(rep)
                res, code = hdr_lab.review_stage3(rep)
                self.assertEqual((res["status"], code), ("STOP", 1))
                self.assertIn("stage3.rolling." + reason, res["stop_reasons"])
                self.assertFalse(res["stage3_summary"]["rolling_wave"]["receipt_verified"])

    def test_rolling_case_only_failure_is_never_rollback_or_promotion(self):
        # Simulate the B2 wrapper contract at this cross-worktree seam. The
        # historical wrapper in pre-merge slot-13 returned rollback on cases
        # alone; that result is explicitly denied below.
        decision = dict(action="keep_candidate_unverified", parked_wave="wave112",
                        latest_verified_wave="wave111", previous_verified_wave="wave111",
                        rollback_triggered=False, reasons=["cases_failed"])
        rep = add_rolling_wave(stage3_report(), cases_ok=False, decision=decision)
        wrapper = hdr_lab._rolling_wrapper_policy()
        with patch.object(wrapper, "decide_post_qa_wave_action", return_value=decision):
            res, code = hdr_lab.review_stage3(rep)
        self.assertEqual((res["status"], code), ("BLOCKED", 2))
        self.assertIn("stage3.rolling.case_only_unverified", res["evidence_gaps"])
        self.assertEqual(res["stage3_summary"]["rolling_wave"]["decision"], decision)
        stale = dict(action="rollback_to_previous", parked_wave="wave111", latest_verified_wave="wave111",
                     previous_verified_wave="wave111", rollback_triggered=True, reasons=["cases_failed"])
        rep2 = add_rolling_wave(stage3_report(), cases_ok=False, decision=stale)
        with patch.object(wrapper, "decide_post_qa_wave_action", return_value=stale):
            res2, code2 = hdr_lab.review_stage3(rep2)
        self.assertEqual((res2["status"], code2), ("STOP", 1))
        self.assertIn("stage3.rolling.case_only_rollback_forbidden", res2["stop_reasons"])

    def test_premature_hdr_and_default_off_preflight_guards_stop(self):
        # Premature HDR active during Step 1 baseline MUST STOP even in raw review(from_stage3_report)
        rep = stage3_report()
        rep["step1_static_and_120hz_baseline"]["sway_outputs_baseline"]["dsi1"]["hdr"] = True
        ev = hdr_lab.from_stage3_report(rep, scope="panel")
        raw_res, raw_code = hdr_lab.review(ev)
        self.assertEqual((raw_res["status"], raw_code), ("STOP", 1))
        self.assertIn("offline.offline_checks_clean", raw_res["stop_reasons"])
        s3_res, s3_code = hdr_lab.review_stage3(rep, scope="panel")
        self.assertEqual((s3_res["status"], s3_code), ("STOP", 1))
        self.assertIn("stage3.step1.premature_hdr_active", s3_res["stop_reasons"])

        # Each fail-closed default-off gate MUST hold; failing any one triggers STOP
        for broken_gate in hdr_lab.STAGE3_DEFAULT_OFF_GATES:
            with self.subTest(broken_gate=broken_gate):
                rep = stage3_report()
                checks = {k: True for k in hdr_lab.STAGE3_DEFAULT_OFF_GATES}
                checks[broken_gate] = False
                rep["step1_static_and_120hz_baseline"]["default_off_gate_audit"] = {
                    "fail_closed_checks": checks,
                    "optin_export_valid": True,
                    "all_ok": False,
                }
                res, code = hdr_lab.review_stage3(rep, scope="panel")
                self.assertEqual((res["status"], code), ("STOP", 1))
                self.assertIn("stage3.step1.default_off_gate_failed", res["stop_reasons"])
                self.assertFalse(res["stage3_summary"]["default_off_gate_ok"])

        # Missing default-off audit when hdr_aurora_bin is present is an explicit gap (BLOCKED)
        rep = stage3_report()
        rep["step1_static_and_120hz_baseline"]["hdr_aurora_bin"] = "/tmp/aurora.hdr-lab"
        res, code = hdr_lab.review_stage3(rep, scope="panel")
        self.assertEqual((res["status"], code), ("BLOCKED", 2))
        self.assertIn("stage3.step1.default_off_gate_missing", res["evidence_gaps"])

        # HDR not restored back to SDR in Step 3 MUST STOP
        for mutate in (
            lambda r: r["step3_rollback_and_redlines"].__setitem__("hdr_restored_sdr", False),
            lambda r: r["step3_rollback_and_redlines"]["sway_final"]["outputs"]["dsi1"].__setitem__("hdr", True),
        ):
            rep = stage3_report()
            mutate(rep)
            res, code = hdr_lab.review_stage3(rep, scope="panel")
            self.assertEqual((res["status"], code), ("STOP", 1))
            self.assertIn("stage3.step3.hdr_not_restored_sdr", res["stop_reasons"])
            self.assertFalse(res["stage3_summary"]["hdr_restored_sdr"])

    def test_step1_only_dry_baseline_is_blocked_cleanly_not_pass_or_stop(self):
        rep = stage3_report()
        rep["step2_optin_650nit_stress"] = {}
        rep["step1_static_and_120hz_baseline"]["default_off_gate_audit"] = {
            "fail_closed_checks": {k: True for k in hdr_lab.STAGE3_DEFAULT_OFF_GATES},
            "optin_export_valid": True,
            "all_ok": True,
        }
        rep["step1_static_and_120hz_baseline"]["baseline_120hz_ok"] = True
        rep["step3_rollback_and_redlines"]["hdr_restored_sdr"] = True
        rep["errors"] = []
        res, code = hdr_lab.review_stage3(rep, scope="panel")
        self.assertEqual((res["status"], code), ("BLOCKED", 2))
        self.assertEqual(res["stop_reasons"], [])
        self.assertIn("stage3.step2.skipped_or_step1_only", res["evidence_gaps"])
        self.assertEqual(res["stage3_summary"]["mode"], "step1-only")
        self.assertEqual(res["stage3_summary"]["steps_present"], ["S0", "Step 1", "Step 3"])
        self.assertTrue(res["stage3_summary"]["default_off_gate_ok"])
        self.assertTrue(res["stage3_summary"]["hdr_restored_sdr"])

    def test_stage3_display_vblank_redlines_lut_and_coexistence_stops(self):
        cases = (
            (
                "external_output_active",
                lambda r: r["step1_static_and_120hz_baseline"]["sway_outputs_baseline"].update(
                    other_active_outputs=["DP-1"], internal_only=False
                ),
                "baseline.wrong_connector",
            ),
            (
                "panel_power_off",
                lambda r: r["step2_optin_650nit_stress"]["sway_outputs_optin"]["dsi1"].__setitem__("power", False),
                "trial.output_inactive",
            ),
            (
                "wrong_panel_resolution",
                lambda r: r["step1_static_and_120hz_baseline"]["panel_modes"]["active"].update(width=720, height=1280),
                "stage3.step1.panel_mode_not_1080x1920_120hz",
            ),
            (
                "step1_vblank_drop",
                lambda r: r["step1_static_and_120hz_baseline"].__setitem__("home_vblank_120hz", {"hz_120_ok": False}),
                "stage3.step1.home_vblank_not_120hz",
            ),
            (
                "step2_full_planes_lost_even_if_dual_flag_true",
                lambda r: r["step2_optin_650nit_stress"]["game_stress"].__setitem__(
                    "full_planes", {"primary_planes": [47], "direct_scanout_ok": False}
                ),
                "trial.direct_scanout_lost",
            ),
            (
                "step2_lut_unsafe_perms",
                lambda r: r["step2_optin_650nit_stress"].__setitem__(
                    "etc_pq_lut", {"present": True, "safe_owner_and_mode": False, "valid": False}
                ),
                "stage3.step2.lut_unsafe_permissions",
            ),
            (
                "step2_lut_wrong_bytes",
                lambda r: r["step2_optin_650nit_stress"]["etc_pq_lut"].__setitem__("bytes", 4096),
                "stage3.step2.lut_wrong_size",
            ),
            (
                "step2_vela_power_ro_modified",
                lambda r: r["step2_optin_650nit_stress"].__setitem__(
                    "w2105_framegen_coexistence", {"vela_power_ro_unchanged": False, "dual_framegen_conflict": False}
                ),
                "stage3.step2.vela_power_ro_modified",
            ),
            (
                "step2_dual_framegen_conflict",
                lambda r: r["step2_optin_650nit_stress"].__setitem__(
                    "w2105_framegen_coexistence", {"vela_power_ro_unchanged": True, "dual_framegen_conflict": True}
                ),
                "stage3.step2.dual_framegen_conflict",
            ),
            (
                "step3_post_vblank_drop",
                lambda r: r["step3_rollback_and_redlines"].__setitem__("post_home_vblank_120hz", {"hz_120_ok": False}),
                "stage3.step3.post_vblank_not_120hz",
            ),
            (
                "step3_app_ron_not_restored",
                lambda r: r["step3_rollback_and_redlines"].__setitem__("app_ron_restored_exact", False),
                "stage3.step3.app_ron_not_restored",
            ),
            (
                "step3_vela_power_redline_failed",
                lambda r: r["step3_rollback_and_redlines"]["redlines"].__setitem__("vela_power_ro_zero_writes", False),
                "stage3.step3.redline_failed.vela_power_ro_zero_writes",
            ),
            (
                "step3_manifests_changed",
                lambda r: r["step3_rollback_and_redlines"]["redlines"].__setitem__(
                    "manifests_same", {"vdf": True, "userdata": False, "boot": True, "saves": True}
                ),
                "stage3.step3.manifests_changed",
            ),
            (
                "step3_extended_kernel_error",
                lambda r: r["step3_rollback_and_redlines"]["redlines"]["kernel_extended_delta"].__setitem__("dpu_underrun", 1),
                "stage3.step3.extended_kernel_error.dpu_underrun",
            ),
            (
                "watchdog_extended_nonzero",
                lambda r: r["watchdog"].__setitem__("extended_zero", False),
                "stage3.watchdog.extended_error_delta",
            ),
            (
                "runner_errors_present",
                lambda r: r.__setitem__("errors", ["SafetyStop('FORBIDDEN_LABEL_BLOCKED')"]),
                "stage3.runner_errors_present",
            ),
            (
                "missing_step3_with_kernel_abort",
                lambda r: (
                    r.__setitem__("step3_rollback_and_redlines", {}),
                    r.__setitem__("errors", ["KERNEL_ABORT:enc35"]),
                ),
                "stage3.watchdog_kernel_abort",
            ),
        )
        for name, mutate, expected_stop in cases:
            with self.subTest(case=name):
                rep = stage3_report()
                mutate(rep)
                res, code = hdr_lab.review_stage3(rep, scope="panel")
                self.assertEqual((res["status"], code), ("STOP", 1))
                self.assertIn(expected_stop, res["stop_reasons"])

    def test_stage3_clause_verdicts_allow_safe_fallback_and_block_false_pass(self):
        # Honest SAFE_FALLBACK_NO_FALSE_PASS stays BLOCKED (not STOP) when HDR was not active
        rep = stage3_report()
        rep["step2_optin_650nit_stress"]["dsi_hdr_active"] = False
        rep["step2_optin_650nit_stress"]["etc_pq_lut"] = {"present": False, "valid": False}
        rep["clause_verdicts"] = {c: "SAFE_FALLBACK_NO_FALSE_PASS" for c in hdr_lab.STAGE3_CLAUSES}
        res, code = hdr_lab.review_stage3(rep, scope="panel")
        self.assertEqual((res["status"], code), ("BLOCKED", 2))
        self.assertEqual(res["stop_reasons"], [])

        # Forged PASS while dsi_hdr_active=False MUST STOP
        rep_fp = stage3_report()
        rep_fp["step2_optin_650nit_stress"]["dsi_hdr_active"] = False
        rep_fp["clause_verdicts"] = {"S03.05": "PASS"}
        res_fp, code_fp = hdr_lab.review_stage3(rep_fp, scope="panel")
        self.assertEqual((res_fp["status"], code_fp), ("STOP", 1))
        self.assertIn("stage3.clause_false_pass.S03.05", res_fp["stop_reasons"])

        # Forged W21.05 PASS while fg_active=False MUST STOP
        rep_fg = stage3_report()
        rep_fg["step2_optin_650nit_stress"]["w2105_framegen_coexistence"] = {
            "fg_active": False, "vela_power_ro_unchanged": True, "dual_framegen_conflict": False,
        }
        rep_fg["clause_verdicts"] = {"W21.05": "PASS"}
        res_fg, code_fg = hdr_lab.review_stage3(rep_fg, scope="panel")
        self.assertEqual((res_fg["status"], code_fg), ("STOP", 1))
        self.assertIn("stage3.clause_false_pass.W21.05", res_fg["stop_reasons"])

        # FAIL / FAIL_SCANOUT_REGRESSION / ABORTED_RESTORED / unknown verdict MUST STOP
        for verdict, expected in (
            ("FAIL", "stage3.clause_failed.W06.05.FAIL"),
            ("FAIL_SCANOUT_REGRESSION", "stage3.clause_failed.W06.05.FAIL_SCANOUT_REGRESSION"),
            ("ABORTED_RESTORED", "stage3.clause_failed.W06.05.ABORTED_RESTORED"),
            ("INVENTED_VERDICT", "stage3.unknown_clause_verdict.W06.05"),
        ):
            with self.subTest(verdict=verdict):
                rep_bad = stage3_report()
                rep_bad["clause_verdicts"] = {"W06.05": verdict}
                res_bad, code_bad = hdr_lab.review_stage3(rep_bad, scope="panel")
                self.assertEqual((res_bad["status"], code_bad), ("STOP", 1))
                self.assertIn(expected, res_bad["stop_reasons"])

    def test_stage3_cli_parser_and_unc_guard(self):
        # Clean saved Stage 3 report -> BLOCKED (exit 2), never device actions or acceptance
        out = StringIO()
        with patch.object(hdr_lab, "read_saved_stage3", return_value=stage3_report()), redirect_stdout(out):
            code = hdr_lab.main(["review-stage3", "saved-report.json", "--scope", "panel"])
        parsed = json.loads(out.getvalue())
        self.assertEqual((parsed["status"], code), ("BLOCKED", 2))
        self.assertFalse(parsed["device_actions_performed"])
        self.assertEqual(parsed["device_acceptance"], "not_verified")

        # Aborted Stage 3 report -> STOP (exit 1)
        out2 = StringIO()
        with patch.object(hdr_lab, "read_saved_stage3", return_value=stage3_report(aborted=True)), redirect_stdout(out2):
            code2 = hdr_lab.main(["review-stage3", "aborted.json", "--scope", "panel"])
        self.assertEqual((json.loads(out2.getvalue())["status"], code2), ("STOP", 1))

        # Unreadable file -> INVALID (exit 2)
        out3 = StringIO()
        with patch.object(hdr_lab, "read_saved_stage3", side_effect=OSError("missing")), redirect_stdout(out3):
            code3 = hdr_lab.main(["review-stage3", "missing.json"])
        self.assertEqual((json.loads(out3.getvalue())["status"], code3), ("INVALID", 2))

        # Strict JSON parser & UNC refusal before Path resolution
        for bad in (
            b"\xff",
            b"{}",
            b"x" * (hdr_lab.STAGE3_MAX_BYTES + 1),
            b'{"schema":"stage3-hdr-lab-v1","a":1,"a":2}',
            b'{"schema":"stage3-hdr-lab-v1","x":NaN}',
            b'{"schema":"odin3-hdr-lab-evidence-v1"}',
        ):
            with self.subTest(bad=bad[:32]), self.assertRaises(hdr_lab.EvidenceError):
                hdr_lab.parse_stage3(bad)
        for unc in (r"\\server\share\report.json", "//server/share/report.json"):
            with patch.object(hdr_lab, "Path") as resolver:
                with self.assertRaises(hdr_lab.EvidenceError):
                    hdr_lab.read_saved_stage3(unc)
                resolver.assert_not_called()


if __name__ == "__main__":
    unittest.main()
