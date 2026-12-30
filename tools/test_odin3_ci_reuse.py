#!/usr/bin/env python3
"""Offline workflow regressions. No repository tokens, real artifacts or build."""
import os
from pathlib import Path
import re
import shutil
import subprocess
import textwrap
import unittest

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github/workflows/linux-arm64.yml"


class SuiteIsolation(unittest.TestCase):
    def test_independent_steps_keep_their_prerequisites(self):
        text = re.split(r"(?m)^  [a-z][a-z0-9-]+:", WORKFLOW.read_text("utf-8").split("  linux-arm64-tests:\n", 1)[1], maxsplit=1)[0]
        for step, prerequisite in [
            ("Run platform-neutral tests", "deps"),
            ("Test the four pure Odin Play scope policies", "deps"),
            ("Exercise suspend and resume with a private D-Bus peer", "deps"),
            ("Check shortcut launch, controller UI and local metadata on ARM64", "sdk"),
        ]:
            body = text.split("      - name: " + step + "\n", 1)[1].split("\n      - ", 1)[0]
            self.assertIn("!cancelled() && steps.%s.outcome == 'success'" % prerequisite, body)
            self.assertNotIn("continue-on-error", body)
        self.assertIn('exit "$failures"', text)
        self.assertIn('exit "$failed"', text)
        self.assertIn("set -eo pipefail", text)

    def test_actual_checked_function_collects_timeout_and_audit_then_continues(self):
        text = WORKFLOW.read_text("utf-8")
        core = textwrap.dedent(re.search(r"(?ms)^          failures=0\n.+?(?=^          core_filters=\()", text).group(0))
        git = shutil.which("git")
        bash = (Path(git).resolve().parents[1] / "bin/bash.exe") if git and os.name == "nt" else shutil.which("bash")
        self.assertTrue(bash and Path(bash).is_file(), "Bash is required for the offline test")
        # Exercise the actual workflow function with a real, short timeout and synthetic commands.
        harness = r'''
set -e -o pipefail
RUNNER_TEMP=. rustlib=. artifacts=unused
mktemp() { echo /dev/null; }
timeout() {
  printf 'budget:%s %s %s %s %s\n' "$tag" "$1" "$2" "$3" "$4"
  case "$tag" in
    hang) command timeout -k 1s 0.1s bash -c 'sleep 5';;
    runbad) return 7;;
    *) printf 'synthetic success\n';;
  esac
}
python3() { printf 'audit:%s\n' "$tag"; if [[ "$tag" == auditbad ]]; then return 9; fi; }
''' + core + r'''
for tag in hang runbad auditbad aurora aurora-extra steamclient-standalone after; do checked "$tag" -- synthetic; done
printf 'after:%s\n' "$failures"
exit "$failures"
'''
        result = subprocess.run([str(bash), "-s"], input=harness, capture_output=True, text=True, timeout=20)
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 1, output)
        for expected in ("hang runner_rc=124 audit_rc=0", "runbad runner_rc=7 audit_rc=0",
                         "auditbad runner_rc=0 audit_rc=9", "audit:aurora",
                         "audit:steamclient-standalone", "audit:after", "after:1"):
            self.assertIn(expected, output)
        budgets = [line for line in output.splitlines() if line.startswith("budget:")]
        self.assertEqual(budgets, [
            "budget:hang -k 15s 3m python3",
            "budget:runbad -k 15s 3m python3",
            "budget:auditbad -k 15s 3m python3",
            "budget:aurora -k 15s 10m python3",
            "budget:aurora-extra -k 15s 3m python3",
            "budget:steamclient-standalone -k 15s 6m cargo",
            "budget:after -k 15s 3m python3",
        ], output)


    def test_m24l_delta_uses_missing_exact_cases_on_correct_existing_targets(self):
        spec = importlib.util.spec_from_file_location("target", ROOT / "tools/odin3-test-target.py")
        target = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(target)
        flat = re.sub(re.escape(chr(92) + "\n") + r"[ \t]*", " ", WORKFLOW.read_text("utf-8"))
        core = re.search(r"(?m)^ +core_filters=\(([^)]+)\)$", flat)
        desktop = re.search(r"(?m)^ +checked aurora -p aurora --bin aurora -- (.+)$", flat)
        self.assertIsNotNone(core)
        self.assertIsNotNone(desktop)
        selectors = {"client": core[1].split(), "aurora": desktop[1].split()}
        proof_spec = importlib.util.spec_from_file_location("proof", ROOT / "tools/odin3-core-results.py")
        proof = importlib.util.module_from_spec(proof_spec)
        proof_spec.loader.exec_module(proof)
        def fixture(names):
            rows = [f"running {len(names)} tests", *(f"test {n} ... ok" for n in names),
                    f"test result: ok. {len(names)} passed; 0 failed; 0 ignored; "
                    "0 measured; 0 filtered out; finished in 0.00s"]
            return io.BytesIO(("\n".join(rows) + "\n").encode())
        expected = {
            "aurora": (
                "app::chat_tab_restore::tests::w52_restore_reader_opt_in_generation_never_revives_or_serializes_position",
                "app::chat_tab_restore::tests::w52_restore_readers_are_dormant_across_reconnect_and_retire_exact_membership",
                "app::client_lifecycle::recording_ui::tests::w52_settings_save_reentry_is_same_job_and_never_restores_cancel_after_suspend",
                "app::client_lifecycle::recording_ui::tests::w52_settings_save_reentry_retires_old_output_owner_or_game",
                "builtin::downloads::capsule_tests::ui_w13_capsule_keeps_network_disk_offline_paused_unknown_and_publish_distinct",
                "builtin::downloads::capsule_tests::ui_w13_capsule_retired_failure_is_owned_bounded_and_never_actionable",
                "builtin::library::launch_hint::tests::w52_compat_missing_preview_keeps_exact_reason_and_pending_separate",
                "builtin::store::m24c_excluded_tags_are_positive_evidence_not_a_descriptor_override",
                "builtin::store::micro::preference_tests::m24_micro_change_stops_cached_permission_and_rejects_queued_old_reply",
                "builtin::store::micro::preference_tests::m24c_current_tag_projection_retires_discovery_and_old_micro_reply",
                "image_cache::tests::w52_scroll_texture_keeps_one_owner_and_never_masks_errors",
                "launch_popup::w52_app_failure_detail_preserves_scoped_terminal_and_filters_unbound_payload",
                "launch_popup::w52_app_failure_technical_toggle_is_read_only_and_retires_on_new_visit",
                "offline_ui::w52_picker_session_notice_distinguishes_expiry_network_and_offline",
                "offline_ui::w52_picker_session_notice_only_uses_fixed_terminal_copy",
                "overlay::w15_managed_game_hud_tests::w52_m24i_retired_native_resource_clears_only_exact_presented_witness",
                "overlay::w52_overlay_capture_lifecycle_uses_actor_and_original_game_never_an_old_window",
                "overlay::w52_overlay_guide_dismissal_never_replays_capture_or_confirm",
                "sized_images::admission_tests::w52_scroll_adjacent_portrait_size_does_not_duplicate_a_live_decode",
            ),
            "client": (
                "chat_policy::tests::w52_chat_policy_edit_is_one_review_exact_connection_and_lane",
                "chat_policy::tests::w52_chat_policy_edit_rejects_changed_hint_offline_and_untrusted_custom_sender",
                "chat_policy::tests::w52_chat_policy_edit_timeout_is_unconfirmed_and_cannot_replay",
                "download::schedule::deferred_time::tests::overnight_and_exact_half_open_boundaries",
                "download::schedule::deferred_time::tests::spring_gap_and_repeated_hour_are_actual_utc_instants",
                "download::schedule::deferred_time::tests::timezone_edit_window_edit_disabled_or_missing_clock",
                "download::schedule::tests::m23_deferred_actor_deadline_binding_revoke_and_same_game_replacement",
                "download::schedule::tests::w52_deferred_automatic_candidate_same_owner_epoch_generation_release_only",
                "download::schedule::tests::w52_window_offer_binds_publisher_app_login_and_release_and_delayed_replacements",
                "session::chat_policy::tests::w52_chat_policy_edit_preserves_every_unselected_wire_field_and_requires_fresh_readback",
                "session::chat_policy::tests::w52_chat_policy_set_ack_never_claims_new_values_or_fakes_success",
                "session::desktop_chat_restore_fixture::tests::w52_dm_restore_actor_reducer_trace_has_typed_boundaries",
                "session::desktop_chat_restore_fixture::tests::w52_dm_restore_rejects_malformed_friend_publication",
                "session::notifications::tests::w52_pending_account_popup_is_revoked_without_replaying_feed",
                "session::store_preferences::tests::m24_store_preference_read_generation_retires_before_or_during_read",
                "session::store_preferences::tests::m24_store_preferences_hint_is_exact_authenticated_and_never_decodes_values",
                "session::w32_stop_review_registry_tests::controlled_exit_current_requires_original_consumed_review_and_same_worker",
                "session::w32_stop_review_registry_tests::w32_stop_review_epoch_rebind_requires_same_live_worker",
                "session::w52_nickname_list_observation_requires_current_friend_scope_value_and_deadline",
                "state::store_preferences_refresh_tests::m24_store_preference_refresh_coalesces_without_delaying_first_deadline",
                "state::store_preferences_refresh_tests::m24_store_preferences_receive_only_on_current_accepted_epoch",
                "state::w32_stop_review_state_tests::controlled_exit_ticket_requires_closing_and_rejects_replay_across_revocation_or_relaunch",
                "state::w32_stop_review_state_tests::m24h_wake_or_remote_occupation_retires_even_a_late_secondary_offer_only",
                "voice::local_monitor::tests::w52_local_mic_actor_claim_is_single_gesture_and_exact_inventory",
                "w52_nickname_request_claim_is_once_and_debug_does_not_reveal_draft",
            ),
        }
        for name, cases in expected.items():
            filters = selectors[name]
            self.assertEqual(len(cases), len(set(cases)))
            args = ["-p", name, * (["--bin", "aurora"] if name == "aurora" else ["--lib"]), "--"]
            _, argv = target.select(ROOT, {name: "synthetic-exe"}, name, [*args, *filters])
            self.assertEqual(argv[:1 + len(filters)], ["synthetic-exe", *filters])
            required = sorted(set(proof.REQUIRED[name]))
            self.assertEqual(proof.check(name, fixture(required)), 0)
            for case in cases:
                with self.subTest(package=name, case=case):
                    # A pre-existing broad selector would already have
                    # covered this exact name; do not duplicate it.
                    self.assertEqual([f for f in filters if f in case], [case])
                    other = "aurora" if name == "client" else "client"
                    self.assertNotIn(case, selectors[other])
                    self.assertEqual(proof.REQUIRED[name].count(case), 1)
                    self.assertNotIn(case, proof.REQUIRED[other])
                    # Neither aggregate success nor an identically prefixed
                    # successor test may stand for this required exact case.
                    with patch("sys.stderr", new_callable=io.StringIO):
                        self.assertEqual(proof.check(name, fixture([n for n in required if n != case])), 1)
                        self.assertEqual(proof.check(name, fixture([
                            n + "_other" if n == case else n for n in required])), 1)
        self.assertEqual(selectors["aurora"].count("bigpicture::"), 1)
        self.assertEqual(selectors["client"].count("collections::local::"), 1)
        self.assertFalse(any(f in target.ISOLATED_CHILD for f in selectors["client"]))
        self.assertIn("--skip", target.select(ROOT, {"client": "synthetic-exe"}, "client",
            ["-p", "client", "--lib", "--", "ipc::right_transport::tests::"])[1])

    def test_desktop_chat_roster_fixture_remains_dev_only(self):
        # Actual manifests in this checkout: do not turn the synthetic
        # roster provider into a production runtime capability.
        def section(text, name):
            match = re.search(r"(?ms)^\[" + re.escape(name) + r"\]\n(.*?)(?=^\[|\Z)", text)
            self.assertIsNotNone(match, name)
            return match[1]
        desktop = (ROOT / "apps/desktop/Cargo.toml").read_text("utf-8")
        client = (ROOT / "crates/client/Cargo.toml").read_text("utf-8")
        dev = section(desktop, "dev-dependencies")
        self.assertRegex(dev, r'(?m)^client\s*=\s*\{[^\n]*features\s*=\s*\["desktop-chat-roster-test"\][^\n]*\}$')
        self.assertNotIn("desktop-chat-roster-test", section(desktop, "dependencies"))
        features = section(client, "features")
        self.assertRegex(features, r'(?m)^desktop-chat-roster-test\s*=\s*\[\s*\]$')
        self.assertNotRegex(features, r'(?m)^default\s*=.*desktop-chat-roster-test')
        source = (ROOT / "crates/client/src/session.rs").read_text("utf-8")
        self.assertRegex(source, r'#\[cfg\(any\(test, all\(debug_assertions, feature = "desktop-chat-roster-test"\)\)\)\]\s*#\[doc\(hidden\)\]\s*pub mod desktop_chat_restore_fixture;')
        workflow = WORKFLOW.read_text("utf-8")
        self.assertNotIn("desktop-chat-roster-test", workflow)
        self.assertIn("ODIN3_TEST_PROFILE: debug", workflow)

    def test_native_synthetic_coverage_uses_the_same_checked_selectors(self):
        def load(name):
            spec = importlib.util.spec_from_file_location(name, ROOT / "tools" / name)
            module = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(module)
            return module

        dispatch = load("odin3-test-target.py")
        audit = load("odin3-core-results.py")
        child = "ipc::right_transport::tests::linux_native_right_isolated_guest"
        flat = re.sub(re.escape(chr(92) + "\n") + r"[ \t]*", " ", WORKFLOW.read_text("utf-8"))
        core = re.search(r"(?m)^ +core_filters=\(([^)]+)\)$", flat)
        sdk = re.search(r"(?m)^ +checked steamclient-default -p steamclient --lib -- (.+)$", flat)
        self.assertIsNotNone(core)
        self.assertIsNotNone(sdk)
        self.assertIn('checked "$pkg" -p "$pkg" --lib -- "${core_filters[@]}"', flat)
        selectors = {"client": core[1].split(), "steamclient-default": sdk[1].split()}
        expected = {
            "client": (
                "ipc::right_transport::tests::linux_native_right_unix_current_process_samples_and_timeout",
                "ipc::right_transport::tests::linux_native_right_unix_layout_change_retires_reader",
                "ipc::right_transport::tests::linux_native_right_unix_revoke_wakes_idle_reader",
                "ipc::right_transport::tests::linux_native_right_unix_sdk_worker_retires_after_revoke",
                "voice::local_monitor::tests::w52_local_mic_handoff_revokes_actor_and_needs_fresh_gesture_after_occupancy",
                "voice::tests::w52_local_monitor_deferred_ring_expires_and_never_replays_retired_invite",
                "voice::tests::w52_monitor_handoff_ring_engine_require_release_and_use_current_output_without_retargeting",
                "pads::odin_gyro::analog_consumer::native_sample_rejects_revoked_settings_before_ttl",
                "pads::odin_gyro::analog_consumer::tests::native_sample_to_real_wire_and_getter_contract_without_transport_io",
                "pads::odin_gyro::analog_consumer::tests::native_physical_or_remapped_pair_wins_through_release",
            ),
            "steamclient-default": (
                "input::native_right::mailbox::tests::latest_once_no_replay_or_post_stop",
                "input::native_right::mailbox::tests::delayed_reply_cannot_revive_seat",
                "input::native_right::mailbox::tests::sdk_does_not_wait_for_worker_io_and_eof_retires_sample",
                "input::native_right::wire::tests::synthetic_reader_end_to_end_release_focus_disconnect_and_replacement",
                "input::native_right::wire::tests::read_round_trip_identity_neutral_manual_and_loss",
            ),
        }

        def fixture(names):
            rows = [f"running {len(names)} tests", *(f"test {n} ... ok" for n in names),
                    f"test result: ok. {len(names)} passed; 0 failed; 0 ignored; "
                    "0 measured; 0 filtered out; finished in 0.00s"]
            return io.BytesIO(("\n".join(rows) + "\n").encode())

        for suite, names in expected.items():
            pkg = "client" if suite == "client" else "steamclient"
            filters = selectors[suite]
            _, argv = dispatch.select(ROOT, {pkg: "synthetic-exe"}, suite, ["-p", pkg, "--lib", "--", *filters])
            self.assertEqual(argv[:1 + len(filters)], ["synthetic-exe", *filters])
            for name in names:
                with self.subTest(suite=suite, name=name):
                    self.assertEqual(filters.count(name), 1)
                    self.assertEqual(audit.REQUIRED[suite].count(name), 1)
            required = audit.REQUIRED[suite]
            self.assertEqual(audit.check(suite, fixture(required)), 0)
            with patch("sys.stderr", new_callable=io.StringIO):
                self.assertEqual(audit.check(suite, fixture([])), 1)
                # A passing row with the same prefix is not the missing exact proof.
                missing = names[0]
                self.assertEqual(audit.check(suite, fixture([
                    missing + "_other" if n == missing else n for n in required])), 1)
            if suite == "client":
                self.assertFalse(any(f in child for f in filters))
                self.assertNotIn(child, required)
                self.assertEqual(argv[1 + len(filters):3 + len(filters)], ["--skip", child])
                args = ["-p", pkg, "--lib", "--"]
                _, broad = dispatch.select(ROOT, {pkg: "synthetic-exe"}, suite, [*args, "ipc::right_transport::tests::"])
                self.assertEqual(broad[2:4], ["--skip", child])
                with self.assertRaises(ValueError):
                    dispatch.select(ROOT, {pkg: "synthetic-exe"}, suite, [*args, child])
                with patch("sys.stderr", new_callable=io.StringIO):
                    self.assertEqual(audit.check(suite, fixture([*required, child])), 1)
            else:
                self.assertNotIn("--skip", argv)


import copy
import hashlib
import importlib.util
import io
import json
import sys
from datetime import datetime, timedelta, timezone
from zipfile import ZipFile
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("ci_proof", ROOT / "tools/odin3_ci_reuse.py")
ci = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ci)


def zipped(name, data):
    buffer = io.BytesIO()
    with ZipFile(buffer, "w") as f:
        f.writestr(name, data)
    return buffer.getvalue()


def synthetic_x64():
    # Complete nonsecret runtime fields, not this machine's environment.
    return {
        "role": ci.X64_ROLE, "source": {"sha": "c" * 40, "tree": "b" * 40, "workflow": ci.FLOW},
        "ImageOS": "ubuntu24", "ImageVersion": "20261129.29.1",
        "RUNNER_OS": "Linux", "RUNNER_ARCH": "X64",
        "RUSTFLAGS": "-C link-arg=-Wl,-z,nodelete", "RUSTUP_TOOLCHAIN": None,
        "CARGO_PROFILE_RELEASE_LTO": "off", "CARGO_PROFILE_RELEASE_OPT_LEVEL": "2",
        "CARGO_PROFILE_RELEASE_CODEGEN_UNITS": "16", "CARGO_PROFILE_DEV_DEBUG_ASSERTIONS": None,
        "CARGO_PROFILE_TEST_DEBUG_ASSERTIONS": None,
        "rustc": "rustc 1.101.0", "cargo": "cargo 1.101.0", "rustup": "x86_64-unknown-linux-gnu",
        "packages": ["sample-dev 1.0 amd64 ii"], "cc": "cc synthetic 1", "ld": "ld synthetic 1",
        "actions": {"actions/checkout@v7": "a" * 64},
    }


class LocalGitHub(ci.GitHub):
    """Data only: real archive-digest code via a local, synthetic stdout pipe."""
    def __init__(self):
        self.now = datetime(2026, 1, 3, 12, tzinfo=timezone.utc)
        self.c = dict(repo="org/aurora", repo_id=33, sha="c" * 40, tree="b" * 40, workflow=ci.FLOW, workflow_sha="c" * 40)
        repo = dict(id=33, full_name=self.c["repo"])
        actor = dict(login="maintainer", id=42)
        self.r = dict(id=120, workflow_id=7, head_branch="int/aurora-ui-w52-candidate", path=ci.FLOW,
                      repository=repo.copy(), head_repository=repo.copy(), actor=actor.copy(), triggering_actor=actor.copy(),
                      head_sha=self.c["sha"], event="workflow_dispatch", status="completed", conclusion="success",
                      run_attempt=1, created_at=(self.now - timedelta(minutes=8)).isoformat())
        self.r["updated_at"] = (self.now - timedelta(minutes=3)).isoformat()
        self.pushes = [dict(self.r, id=222, event="push", head_branch=ci.MAIN, status="in_progress",
                            created_at=(self.now-timedelta(minutes=1)).isoformat())]
        self.runs = [self.r]
        self.perm = dict(user=actor.copy(), permission="write")
        self.workflow = WORKFLOW.read_text("utf-8")
        self.jobs = [dict(name=role, id=400+i, run_id=120, head_sha=self.c["sha"], run_attempt=1, status="completed",
                          conclusion="success", steps=[dict(name=n, status="completed", conclusion="skipped" if n in ci.OMIT else "success")
                                                      for n in sorted(ci.formal(self.workflow, role))]) for i, role in enumerate(ci.CHECKS)]
        self.files = {}
        self.archives = []
        def add(i, n, data):
            self.files[i] = data
            self.archives.append(dict(name=n, id=i, digest="sha256:" + ci.digest(data), expired=False,
                                 expires_at=(self.now + timedelta(hours=3)).isoformat(), size_in_bytes=len(data),
                                 workflow_run=dict(id=120, repository_id=33, head_repository_id=33,
                                                   head_branch=self.r["head_branch"], head_sha=self.c["sha"])))
        for i, n in enumerate(ci.ARTIFACTS, 700):
            add(i, n, zipped("original.txt", n.encode()))
        self.e = dict(GITHUB_REF_NAME=self.r["head_branch"], GITHUB_REF="refs/heads/" + self.r["head_branch"],
                      GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_RUN_ID="120", SOURCE_ACTOR_ID="42",
                      SOURCE_INPUTS='{"virtual_displays":"false"}',
                      SOURCE_RUNTIME=ci.compact({r: hashlib.sha256(r.encode()).hexdigest() for r in ci.ROLES}),
                      SOURCE_X64_COMPONENTS=ci.compact(ci.x64_components(synthetic_x64())),
                      SOURCE_ARTIFACTS=ci.compact({a["name"]: str(a["id"]) + ":" + a["digest"][7:] for a in self.archives}))
        self.manifest = ci.pack(self.c, self.e)
        add(999, ci.RECEIPT, zipped("provenance.json", ci.compact(self.manifest).encode()))
        self.extra = 0

    def read(self, path):
        if path == "actions/workflows/linux-arm64.yml":
            return dict(id=7, path=ci.FLOW, state="active")
        if path == "collaborators/maintainer/permission":
            return self.perm
        if path == f"actions/workflows/7/runs?event=workflow_dispatch&head_sha={self.c['sha']}&per_page=100":
            return dict(workflow_runs=self.runs, total_count=len(self.runs) + self.extra)
        if path == f"actions/workflows/7/runs?event=push&head_sha={self.c['sha']}&per_page=100":
            return dict(workflow_runs=self.pushes, total_count=len(self.pushes))
        if path == "actions/runs/120/artifacts?per_page=100":
            return dict(artifacts=self.archives, total_count=len(self.archives))
        if path == "actions/runs/120/attempts/1/jobs?per_page=100":
            return dict(jobs=self.jobs, total_count=len(self.jobs))
        raise AssertionError("unexpected API path")

    def argv(self, path):
        match = re.fullmatch(r"actions/artifacts/([0-9]+)/zip", path)
        assert match
        data = self.files[int(match[1])]
        return [sys.executable, "-I", "-B", "-c", "import sys;sys.stdout.buffer.write(bytes.fromhex(sys.argv[1]))", data.hex()]

    def lookup(self):
        return ci.lookup(self, self.c, self.now, self.workflow, 222)


class ArmRegressionPreview(unittest.TestCase):
    GUARD = "Classify ARM regression preview"
    GUARD_ROLES = ("steamclient-guest-cache", "linux-arm64-tests")
    PREVIEW_GATE = "steps.arm_regression_preview.outputs.enabled != 'true'"

    @staticmethod
    def bash():
        git = shutil.which("git")
        return (Path(git).resolve().parents[1] / "bin/bash.exe") if git and os.name == "nt" else shutil.which("bash")

    def test_exact_dispatch_ref_classifiers(self):
        workflow = WORKFLOW.read_text("utf-8")
        bash = self.bash()
        self.assertTrue(bash and Path(bash).is_file(), "Bash is required for the offline test")
        scripts = []
        for role in self.GUARD_ROLES:
            body = ci.section(workflow, role)
            matches = re.findall(
                rf"(?m)^      - name: {re.escape(self.GUARD)}\n"
                r"        id: arm_regression_preview\n        shell: bash\n"
                r"        run: \|\n((?:          .*\n)+)(?=^      - |\Z)", body
            )
            self.assertEqual(len(matches), 1, role)
            scripts.append(textwrap.dedent(matches[0]))
        self.assertEqual(scripts[0], scripts[1])
        # On Windows Git Bash there is no /dev/stdout file. Only redirect the
        # real GITHUB_OUTPUT append to inherited stdout to avoid scratch files.
        redirect = '>> "$GITHUB_OUTPUT"'
        self.assertEqual(scripts[0].count(redirect), 1)
        script = scripts[0].replace(redirect, '>&1')

        for event, ref, expected in (
            ("workflow_dispatch", "refs/heads/qa/aurora-arm-tests-w52-1", True),
            ("workflow_dispatch", "refs/heads/qa/aurora-arm-tests-X-1", True),
            ("workflow_dispatch", "refs/heads/qa/aurora-arm-tests-", True),
            ("workflow_dispatch", "refs/heads/main", False),
            ("workflow_dispatch", "refs/heads/codex/linux-arm64", False),
            ("workflow_dispatch", "refs/heads/int/aurora-ui-w52-candidate", False),
            ("workflow_dispatch", "refs/heads/qa/aurora-arm-tests", False),
            ("workflow_dispatch", "refs/heads/qa/aurora-arm-tests2-w52", False),
            ("workflow_dispatch", "refs/heads/qa/aurora-arm-test-w52", False),
            ("workflow_dispatch", "refs/heads/QA/aurora-arm-tests-w52", False),
            ("workflow_dispatch", "refs/heads/qa/aurora-ARM-tests-w52", False),
            ("workflow_dispatch", "refs/heads/other/qa/aurora-arm-tests-w52", False),
            ("workflow_dispatch", "refs/tags/qa/aurora-arm-tests-w52", False),
            ("workflow_dispatch", "refs/pull/52/merge", False),
            ("push", "refs/heads/qa/aurora-arm-tests-w52", False),
            ("push", "refs/heads/codex/linux-arm64", False),
            ("pull_request", "refs/heads/qa/aurora-arm-tests-w52", False),
        ):
            with self.subTest(event=event, ref=ref):
                env = dict(os.environ, GITHUB_EVENT_NAME=event, GITHUB_REF=ref)
                result = subprocess.run([str(bash), "-s"], input=script, env=env, capture_output=True,
                                        text=True, timeout=10)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.splitlines(), ["enabled=true" if expected else "enabled=false"])

    def test_preview_guards_only_cache_packaging_and_nonformal_path(self):
        workflow = WORKFLOW.read_text("utf-8")
        lookup = ci.section(workflow, "steamclient-guest-cache")
        self.assertIn("arm_regression_preview: ${{ steps.arm_regression_preview.outputs.enabled }}", lookup)
        self.assertEqual(lookup.count(self.PREVIEW_GATE), 5)
        self.assertIn(f"      - if: {self.PREVIEW_GATE}\n        uses: actions/checkout@v7", lookup)
        self.assertIn(f"        if: {self.PREVIEW_GATE} && github.event_name == 'workflow_dispatch'", lookup)
        for step in ("key", "lookup", "lookup_linux_x64"):
            self.assertIn(f"      - id: {step}\n        if: {self.PREVIEW_GATE}\n", lookup)
        for role in ("steamclient-guest", "steamclient-linux-x64", "linux-arm64"):
            self.assertRegex(ci.section(workflow, role), (
                r"(?m)^    if: .*needs\.steamclient-guest-cache\.result == 'success'"
                r" && needs\.steamclient-guest-cache\.outputs\.arm_regression_preview != 'true'"
            ))
        arm_tests = ci.section(workflow, "linux-arm64-tests")
        self.assertEqual(arm_tests.count(self.PREVIEW_GATE), 1)
        self.assertIn(f"      - if: {self.PREVIEW_GATE}\n        uses: Swatinem/rust-cache@v2", arm_tests)
        self.assertIn("if: always() && !cancelled() && needs.promotion-decision.outputs.reuse != 'true'", arm_tests)
        self.assertNotIn("actions/cache/save@", arm_tests)
        self.assertNotIn("actions/upload-artifact@", arm_tests)
        self.assertIn("needs.steamclient-guest-cache.outputs.candidate == 'true'", ci.section(workflow, "promotion-record"))
        self.assertIn("github.event_name == 'push' && github.ref == 'refs/heads/codex/linux-arm64'",
                      ci.section(workflow, "promotion-source"))

    def test_formal_promotion_requires_one_named_success_per_preview_guard(self):
        source = LocalGitHub()
        self.assertEqual(source.lookup()["run_id"], source.r["id"])
        historical_title = (
            'Run if [[ "$GITHUB_EVENT_NAME" == workflow_dispatch '
            '&& "$GITHUB_REF" == refs/heads/qa/aurora-arm-tests-* ]]; then'
        )
        for role in self.GUARD_ROLES:
            self.assertIn(self.GUARD, ci.formal(source.workflow, role))
            self.assertNotIn(self.GUARD, ci.OMIT)
            job = next(j for j in source.jobs if j["name"] == role)
            rows = job["steps"]
            guard, = (s for s in rows if s["name"] == self.GUARD)
            remaining = [s for s in rows if s is not guard]
            missing = "missing, failed or skipped formal step: " + self.GUARD
            skipped = "unapproved skipped formal step"
            for case, changed, reason in (
                ("old unnamed skip", remaining + [dict(guard, name=historical_title, conclusion="skipped")], skipped),
                ("named skip", remaining + [dict(guard, conclusion="skipped")], skipped),
                ("failed guard", remaining + [dict(guard, conclusion="failure")], "unsuccessful step"),
                ("missing guard", remaining, missing),
                ("duplicate guard", rows + [guard.copy()], missing),
                ("similar name", remaining + [dict(guard, name=self.GUARD + " (other)")], missing),
                ("unexpected skipped step", rows + [dict(guard, name="Unexpected formal check", conclusion="skipped")], skipped),
            ):
                with self.subTest(role=role, case=case), patch.dict(job, steps=changed):
                    with self.assertRaisesRegex(ci.Ineligible, re.escape(reason)):
                        source.lookup()

    def test_same_sha_preview_cannot_supply_or_displace_formal_evidence(self):
        source = LocalGitHub()
        preview = dict(source.r, id=119, head_branch="qa/aurora-arm-tests-w52-1")
        self.assertEqual(preview["head_sha"], source.r["head_sha"])
        self.assertFalse(ci.candidate(preview["head_branch"]))
        env = dict(source.e, GITHUB_REF_NAME=preview["head_branch"], GITHUB_REF="refs/heads/" + preview["head_branch"],
                   GITHUB_RUN_ID=str(preview["id"]), GITHUB_RUN_ATTEMPT="1")
        with self.assertRaisesRegex(ci.Ineligible, "not a candidate"):
            ci.pack(source.c, env)
        with patch.dict(os.environ, env), patch.object(ci, "output") as output:
            ci.main(["eligible"])
            output.assert_not_called()
        source.runs = [preview]
        with self.assertRaisesRegex(ci.Ineligible, "missing, repeated or ambiguous candidate"):
            source.lookup()
        source.runs = [preview, source.r]
        self.assertEqual(source.lookup()["run_id"], source.r["id"])
        with patch.dict(source.r, conclusion="failure"):
            with self.assertRaisesRegex(ci.Ineligible, "candidate did not pass"):
                source.lookup()


class Promotion(unittest.TestCase):
    def setUp(self):
        self.source = LocalGitHub()

    def test_exact_full_first_dispatch_and_five_original_archives(self):
        p = self.source.lookup()
        self.assertEqual(p["run_id"], 120)
        self.assertEqual(p["runtime"], self.source.manifest["runtime"])
        self.assertEqual(p["runtime_x64_components"], self.source.manifest["runtime_x64_components"])
        self.assertEqual(set(p["artifacts"]), set(ci.ARTIFACTS) | {ci.RECEIPT})
        for n in ci.ARTIFACTS:
            self.assertEqual(p["artifacts"][n], self.source.manifest["artifacts"][n])

    def test_branch_and_effective_inputs(self):
        self.assertTrue(ci.candidate("int/aurora-cum-w101-rc"))
        for b in ("int/aurora-x-w51-rc", "int/aurora-x-w52-", "int/aurora-ui-w52-a/child", "refs/pull/1/merge", "main"):
            self.assertFalse(ci.candidate(b), b)
        for raw in ('{}', '{"virtual_displays":true}', '{"virtual_displays":0}',
                    '{"virtual_displays":false,"other":null}'):
            with self.assertRaises(ci.Ineligible):
                ci.pack(self.source.c, dict(self.source.e, SOURCE_INPUTS=raw))

    def test_failures_reruns_cancel_wrong_identity_and_access(self):
        for patchset in ({"head_sha":"0"*40}, {"path":".github/workflows/other.yml"}, {"workflow_id":8},
                         {"event":"pull_request"}, {"run_attempt":2}, {"conclusion":"cancelled"},
                         {"conclusion":"failure"}, {"status":"in_progress"},
                         {"repository":{"id":31,"full_name":"fork/aurora"}}, {"head_repository":{"id":31,"full_name":"fork/aurora"}},
                         {"created_at":(self.source.now-timedelta(days=1)).isoformat()}):
            with self.subTest(patchset=patchset), patch.dict(self.source.r, patchset), self.assertRaises(ci.Ineligible):
                self.source.lookup()
        with patch.dict(self.source.perm, permission="read"), self.assertRaises(ci.Ineligible):
            self.source.lookup()
        with patch.object(self.source, "read", side_effect=PermissionError("private")), self.assertRaises(PermissionError):
            self.source.lookup()

    def test_first_failure_cannot_be_hidden_by_a_second_dispatch_or_pagination(self):
        self.source.runs.insert(0, dict(self.source.r, id=119, conclusion="failure"))
        with self.assertRaises(ci.Ineligible):
            self.source.lookup()
        self.source.runs.pop(0)
        self.source.extra = 1
        with self.assertRaises(ci.Ineligible):
            self.source.lookup()

    def test_previous_failed_main_push_or_concurrent_candidate_requires_full_run(self):
        src = self.source
        with patch.dict(src.r, updated_at=src.now.isoformat()), self.assertRaises(ci.Ineligible):
            src.lookup()
        src.pushes.append(dict(src.pushes[0], id=219, status="completed", conclusion="failure"))
        with self.assertRaises(ci.Ineligible):
            src.lookup()

    def test_no_skip_for_formal_jobs_and_checks(self):
        job = next(j for j in self.source.jobs if j["name"] == "linux-arm64-tests")
        row = next(s for s in job["steps"] if s["name"] == "Exercise suspend and resume with a private D-Bus peer")
        for concl in ("skipped", "failure", "cancelled"):
            with patch.dict(row, conclusion=concl), self.assertRaises(ci.Ineligible):
                self.source.lookup()
        with patch.dict(job, steps=[s for s in job["steps"] if s != row]), self.assertRaises(ci.Ineligible):
            self.source.lookup()
        self.source.jobs = [j for j in self.source.jobs if j["name"] != "steamclient-guest"]
        with self.assertRaises(ci.Ineligible):
            self.source.lookup()

    def test_expired_replaced_duplicate_or_wrong_run_artifacts(self):
        a = self.source.archives[0]
        for edit in ({"id":303}, {"expired":True}, {"digest":"unknown"},
                     {"expires_at":(self.source.now-timedelta(seconds=1)).isoformat()},
                     {"workflow_run":dict(a["workflow_run"], id=121)}):
            with self.subTest(edit=edit), patch.dict(a, edit), self.assertRaises(ci.Ineligible):
                self.source.lookup()
        self.source.archives.append(a.copy())
        with self.assertRaises(ci.Ineligible):
            self.source.lookup()

    def test_missing_parent_can_only_be_recovered_from_the_same_original_id(self):
        a = self.source.archives[0]
        detail = copy.deepcopy(a)
        del a["workflow_run"]
        underlying = self.source.read
        def read(path):
            if path == "actions/artifacts/700":
                return detail
            return underlying(path)
        with patch.object(self.source, "read", side_effect=read):
            self.assertEqual(self.source.lookup()["artifacts"][ci.ARTIFACTS[0]]["id"], 700)
            with patch.dict(detail, id=701), self.assertRaises(ci.Ineligible):
                self.source.lookup()

    def test_workflow_revision_must_be_the_checked_out_sha(self):
        e = dict(GITHUB_REPOSITORY="org/aurora", GITHUB_REPOSITORY_ID="33", GITHUB_REF="refs/heads/"+ci.MAIN,
                 GITHUB_SERVER_URL="https://github.com", GITHUB_API_URL="https://api.github.com", GITHUB_RUN_ATTEMPT="1",
                 GITHUB_WORKFLOW_REF="org/aurora/"+ci.FLOW+"@refs/heads/"+ci.MAIN, GITHUB_SHA="c"*40, GITHUB_WORKFLOW_SHA="c"*40)
        with patch.dict(os.environ,e), patch.object(ci,"tree",return_value={"sha":"c"*40,"tree":"b"*40,"workflow":ci.FLOW}):
            self.assertEqual(ci.local_context(), self.source.c)
            with patch.dict(os.environ,GITHUB_WORKFLOW_SHA="a"*40), self.assertRaises(ci.Ineligible):
                ci.local_context()

    def test_tampered_original_archive_and_wrong_receipt_member(self):
        a = self.source.archives[0]
        data = self.source.files[a["id"]]
        with patch.dict(self.source.files, {a["id"]: data[:-1]+bytes([data[-1]^1])}), self.assertRaises(ci.Ineligible):
            self.source.lookup()
        bad = zipped("../outside", ci.compact(self.source.manifest).encode())
        a = self.source.archives[-1]
        with patch.dict(self.source.files, {999:bad}), patch.dict(a, size_in_bytes=len(bad), digest="sha256:"+ci.digest(bad)), self.assertRaises(ci.Ineligible):
            self.source.lookup()

    def test_manifest_and_cross_platform_runtime_must_match_exactly(self):
        src = self.source
        archives = ci.artifacts_by_name(src.archives, src.c, src.r, src.now)
        for edit in ({"tree":"0"*40}, {"workflow_sha":"d"*40}, {"workflow":"other"}, {"inputs":{}}, {"attempt":True}, {"runtime":{}},
                     {"artifacts":{}}, {"run_id":321}, {"actor_id":911}):
            with patch.dict(src.manifest, edit), self.assertRaises(ci.Ineligible):
                ci.verify_manifest(src.manifest, src.c, src.r, archives)
        original = src.manifest["runtime"]
        components = src.manifest["runtime_x64_components"]
        ci.same_runtime(original, original.copy(), components, components.copy())
        for replacement in ({}, dict(original, **{ci.ROLES[0]:"b"*64}), dict(original, unexpected="f"*64)):
            with self.assertRaises(ci.Ineligible):
                ci.same_runtime(original, replacement, components, components)
        for malformed in (None, {}, dict(components, unknown="a"*64), dict(components, source="invalid")):
            with patch.dict(src.manifest, runtime_x64_components=malformed), self.assertRaises(ci.Ineligible):
                ci.verify_manifest(src.manifest, src.c, src.r, archives)
            with self.assertRaises(ci.Ineligible):
                ci.same_runtime(original, original, components, malformed)
        with patch.dict(src.e, SOURCE_X64_COMPONENTS="{}"), self.assertRaises(ci.Ineligible):
            ci.pack(src.c, src.e)

    def test_x64_component_differences_are_classified_and_never_reuse(self):
        data = synthetic_x64()
        hashes = {r: ci.digest(r.encode()) for r in ci.ROLES}
        hashes[ci.X64_ROLE] = ci.digest(ci.compact(data).encode())
        components = ci.x64_components(data)
        ci.same_runtime(hashes, hashes.copy(), components, ci.x64_components(copy.deepcopy(data)))
        for key, changed, expected in [
            ("source", dict(data["source"], tree="e" * 40), "source"),
            ("ImageVersion", "20261130.1", "runner"),
            ("RUSTFLAGS", "synthetic-private-marker", "config"),
            ("rustup", "aarch64-unknown-linux-gnu", "rust_toolchain"),
            ("rustc", "rustc synthetic changed", "rust_toolchain"),
            ("packages", ["sample-dev 2.0 amd64 ii"], "packages"),
            ("cc", "cc synthetic 2", "native_tools"),
            ("actions", {"actions/checkout@v7": "b" * 64}, "actions"),
        ]:
            with self.subTest(key=key):
                new = dict(data, **{key: changed})
                new_components = ci.x64_components(new)
                new_hashes = dict(hashes, **{ci.X64_ROLE: ci.digest(ci.compact(new).encode())})
                self.assertNotEqual(hashes, new_hashes)
                self.assertEqual([n for n in components if components[n] != new_components[n]], [expected])
                with self.assertRaisesRegex(ci.Ineligible, "roles=steamclient-linux-x64; x64 components=" + expected) as error:
                    ci.same_runtime(hashes, new_hashes, components, new_components)
                self.assertNotIn("synthetic-private-marker", str(error.exception))
                self.assertNotIn(new_hashes[ci.X64_ROLE], str(error.exception))
                if expected == "packages":
                    self.assertEqual(ci.promotion_kind(hashes, new_hashes, components, new_components), "arm-tests")
                else:
                    with self.assertRaises(ci.Ineligible):
                        ci.promotion_kind(hashes, new_hashes, components, new_components)
        self.assertEqual(ci.promotion_kind(hashes, hashes, components, components), "whole")
        # Diagnostic equality cannot override the complete original digest.
        with self.assertRaisesRegex(ci.Ineligible, "x64 components=unresolved"):
            ci.same_runtime(hashes, dict(hashes, **{ci.X64_ROLE: "f"*64}), components, components)
        # Sidecar disagreement cannot trust a claimed matching aggregate either.
        with self.assertRaises(ci.Ineligible):
            ci.same_runtime(hashes, hashes, components, dict(components, config="e"*64))
        with self.assertRaises(ci.Ineligible):
            ci.x64_components(dict(data, omitted_future_field="unknown"))
        packages = dict(components, packages="e"*64)
        x64 = dict(hashes, **{ci.X64_ROLE: "f"*64})
        for h, comp in [
            (hashes, packages), (x64, components), (x64, dict(packages, config="d"*64)),
            (dict(x64, **{ci.ARM_TESTS_ROLE:"c"*64}), packages),
            (dict(x64, **{"linux-arm64":"c"*64}), packages),
            (dict(x64, **{"steamclient-guest":"c"*64}), packages),
            ({ci.ARM_TESTS_ROLE:hashes[ci.ARM_TESTS_ROLE]}, packages),
            (x64, {}), (x64, dict(packages, extra="d"*64)), (x64, dict(packages, packages="bad")),
        ]:
            with self.subTest(h=h, comp=comp), self.assertRaises(ci.Ineligible):
                ci.promotion_kind(hashes, h, components, comp)

    def test_x64_runtime_output_keeps_original_aggregate(self):
        data = synthetic_x64()
        with patch.dict(os.environ, GITHUB_EVENT_NAME="push"), patch.object(ci, "runtime", return_value=data), patch.object(ci, "output") as out:
            ci.main(["runtime", ci.X64_ROLE])
        self.assertEqual(out.call_args_list, [
            unittest.mock.call("x64_components", ci.compact(ci.x64_components(data))),
            unittest.mock.call("identity", ci.digest(ci.compact(data).encode())),
        ])

    def test_workflow_keeps_full_fallback_and_matching_nonbuilding_probes(self):
        t = self.source.workflow
        self.assertIn("permissions:\n  contents: read\n  actions: read\n", t)
        for r in ci.ROLES:
            original = ci.section(t, r)
            probe = ci.section(t, "promotion-probe-"+r)
            uses = lambda s: set(re.findall(r"^\s+(?:- )?uses: ([\w./@-]+)\s*$",s,re.M))
            self.assertEqual(uses(original),uses(probe),r)
            if r == ci.X64_ROLE:
                self.assertEqual(probe.count("cargo build --release --locked"), 1)
                guarded = probe.split("      - name: " + ci.X64_BUILD + "\n", 1)[1].split("      - ", 1)[0]
                self.assertIn("if: steps.byte_preflight.outputs.build == 'true'", guarded)
                self.assertNotRegex(probe.replace(guarded, ""), r"(?:cargo (build|test)|npm ci|node build)")
            else:
                self.assertNotRegex(probe, r"(?:cargo (build|test)|npm ci|node build)")
            self.assertIn("rustup toolchain install", probe)
        for r in ("steamclient-guest-cache","linux-arm64-tests"):
            self.assertIn("needs.promotion-decision.outputs.reuse != 'true'",ci.section(t,r))


    def test_x64_producer_probe_measure_same_actual_build_inputs(self):
        t = self.source.workflow
        producer = ci.section(t, ci.X64_ROLE)
        probe = ci.section(t, "promotion-probe-" + ci.X64_ROLE)
        def environment(body):
            return body.split("    env:\n", 1)[1].split("    outputs:\n", 1)[0]
        self.assertEqual(environment(producer), environment(probe))
        self.assertIn('RUSTFLAGS: "-C link-arg=-Wl,-z,nodelete"', environment(producer))
        def before_capture(body):
            return body.split("    steps:\n", 1)[1].split("      - name:", 2)[:2]
        self.assertEqual(before_capture(producer), before_capture(probe))
        self.assertIn("runs-on: ubuntu-24.04", producer)
        self.assertIn("runs-on: ubuntu-24.04", probe)
        build = producer.split("      - name: Build odin-standalone Linux x86_64 steamclient.so\n", 1)[1].split("      - ", 1)[0]
        self.assertNotIn("RUSTFLAGS:", build)  # actual build inherits measured job env
        self.assertIn("cargo build --release --locked --lib -p steamclient --no-default-features --features odin-standalone", build)
        self.assertIn("SOURCE_X64_COMPONENTS:", ci.section(t, "promotion-record"))
        self.assertIn("CURRENT_X64_COMPONENTS:", ci.section(t, "promotion-decision"))
        for body in (producer, probe):
            self.assertIn("outputs.x64_components", body)
            self.assertIn("tools/odin3_ci_reuse.py runtime steamclient-linux-x64", body)

    def test_x64_mismatch_decision_never_enables_reuse_or_contacts_api(self):
        src = self.source
        proof = src.lookup()
        current = dict(proof["runtime"], **{ci.X64_ROLE: "f"*64})
        # Every non-package mismatch still rejects before final API lookup.
        components = dict(proof["runtime_x64_components"], config="e"*64)
        e = {"SOURCE_PROOF": ci.compact(proof), "CURRENT_RUNTIME": ci.compact(current),
             "CURRENT_X64_COMPONENTS": ci.compact(components),
             "GITHUB_EVENT_NAME": "push", "GITHUB_REF": "refs/heads/" + ci.MAIN}
        with patch.dict(os.environ, e), patch.object(ci, "local_context", return_value=src.c), \
             patch.object(ci, "GitHub") as remote, patch.object(ci, "output") as out:
            with self.assertRaisesRegex(ci.Ineligible, "x64 components=config"):
                ci.main(["decide"])
            remote.assert_not_called()
            out.assert_not_called()

    def split_env(self, proof):
        return {"SOURCE_PROOF": ci.compact(proof),
                "CURRENT_RUNTIME": ci.compact(dict(proof.get("runtime", {}), **{ci.X64_ROLE: "f"*64})),
                "CURRENT_X64_COMPONENTS": ci.compact(dict(proof.get("runtime_x64_components", {}), packages="e"*64)),
                "GITHUB_EVENT_NAME": "push", "GITHUB_REF": "refs/heads/" + ci.MAIN,
                "GITHUB_RUN_ATTEMPT": "1", "CURRENT_X64_BYTE_RECEIPT": "",
                "GITHUB_STEP_SUMMARY": "unused", "GITHUB_RUN_ID": "222"}

    def split_decision(self, proof, error=None, env=None, summary_error=False):
        from unittest.mock import mock_open
        src = self.source
        class Frozen(datetime):
            @classmethod
            def now(cls, tz=None):
                return src.now
        e = self.split_env(proof)
        if env:
            e.update(env)
        writer = mock_open()
        if summary_error:
            writer().write.side_effect = OSError("synthetic summary failure")
        def publish(name, value):
            self.assertTrue(writer().write.called)  # output is last
        with patch.dict(os.environ, e), patch.object(ci, "local_context", return_value=src.c), \
             patch.object(ci, "GitHub", return_value=src), patch.object(ci, "datetime", Frozen), \
             patch.object(ci, "output", side_effect=publish) as out, patch("builtins.open", writer):
            if error:
                with self.assertRaises(error):
                    ci.main(["decide"])
                out.assert_not_called()
                return
            ci.main(["decide"])
            out.assert_called_once_with("reuse_arm_tests", "true")
            summary = writer().write.call_args[0][0]
            self.assertIn("run 120, attempt 1", summary)
            self.assertIn(f"/actions/runs/120/job/{proof['arm_tests_job_id']}", summary)
            self.assertIn("Production roles and artifact validation run normally", summary)
            self.assertNotIn("/artifacts/", summary)

    def test_only_packages_can_reuse_independent_verified_arm_tests(self):
        src = self.source
        proof = src.lookup()
        job = next(j for j in src.jobs if j["name"] == ci.ARM_TESTS_ROLE)
        self.assertEqual(proof["arm_tests_job_id"], job["id"])
        self.split_decision(proof)
        # The original whole-reuse check still rejects this exact mismatch.
        e = self.split_env(proof)
        with self.assertRaisesRegex(ci.Ineligible, "x64 components=packages"):
            ci.same_runtime(proof["runtime"], json.loads(e["CURRENT_RUNTIME"]),
                            proof["runtime_x64_components"], json.loads(e["CURRENT_X64_COMPONENTS"]))

    def test_partial_requires_all_source_roles_and_full_formal_test_job_again(self):
        src = self.source
        proof = src.lookup()  # original fully verified before a later fault
        arm = next(j for j in src.jobs if j["name"] == ci.ARM_TESTS_ROLE)
        other = next(j for j in src.jobs if j["name"] == "steamclient-linux-x64")
        full = next(s for s in arm["steps"] if s["name"] == "Check shortcut launch, controller UI and local metadata on ARM64")
        for target, change in [
            (arm, {"id":arm["id"]+100}), (arm, {"conclusion":"failure"}),
            (arm, {"run_attempt":2}), (arm, {"head_sha":"0"*40}),
            (full, {"conclusion":"skipped"}), (full, {"conclusion":"failure"}),
            (arm, {"steps":[s for s in arm["steps"] if s is not full]}),
            (other, {"conclusion":"failure"}), (other, {"id":arm["id"]}),
        ]:
            with self.subTest(change=change), patch.dict(target, change):
                self.split_decision(proof, ci.Ineligible)
        with patch.object(src, "jobs", src.jobs+[arm.copy()]):
            self.split_decision(proof, ci.Ineligible)

    def test_partial_fails_closed_for_final_proof_manifest_and_inventory(self):
        src = self.source
        proof = src.lookup()
        for key in ("arm_tests_job_id", "runtime_x64_components", "runtime", "artifacts"):
            bad = dict(proof)
            del bad[key]
            with self.subTest(key=key):
                self.split_decision(bad, (ci.Ineligible, KeyError))
        incorrect = dict(proof, arm_tests_job_id=9999)
        self.split_decision(incorrect, ci.Ineligible)
        # A still identical ARM runtime cannot reuse an expired or changed
        # source archive, a corrupt original provenance, or an invalid role.
        art = src.archives[0]
        for change in ({"expired":True}, {"digest":"sha256:"+"f"*64},
                       {"expires_at":(src.now-timedelta(seconds=1)).isoformat()}):
            with patch.dict(art, change):
                self.split_decision(proof, ci.Ineligible)
        manifest = src.files[999]
        with patch.dict(src.files, {999:manifest[:-1]+bytes([manifest[-1]^1])}):
            self.split_decision(proof, ci.Ineligible)
        with patch.dict(src.r, created_at=(src.now-timedelta(hours=13)).isoformat()):
            self.split_decision(proof, ci.Ineligible)
        self.split_decision(proof, OSError, summary_error=True)

    def test_partial_rechecks_inventory_after_job_and_manifest_and_keeps_whole_legacy_proof(self):
        src = self.source
        proof = src.lookup()
        underlying = src.read
        count = 0
        def changed_after_final_role_check(path):
            nonlocal count
            value = underlying(path)
            if path == "actions/runs/120/artifacts?per_page=100":
                count += 1
                if count == 2:  # final inventory, after the repeated job/manifest checks
                    value = copy.deepcopy(value)
                    value["artifacts"][0]["expired"] = True
            return value
        with patch.object(src, "read", side_effect=changed_after_final_role_check):
            self.split_decision(proof, ci.Ineligible)
        self.assertEqual(count, 2)
        arm = next(j for j in src.jobs if j["name"] == ci.ARM_TESTS_ROLE)
        original_id = arm.pop("id")
        try:
            legacy = src.lookup()  # prior whole-reuse proof still recognized
            self.assertNotIn("arm_tests_job_id", legacy)
            ci.same_runtime(legacy["runtime"], legacy["runtime"],
                            legacy["runtime_x64_components"], legacy["runtime_x64_components"])
            self.split_decision(legacy, ci.Ineligible)
        finally:
            arm["id"] = original_id

    def test_partial_never_authorizes_preview_or_unknown_probe_and_only_gates_arm(self):
        src = self.source
        proof = src.lookup()
        for e in [
            {"GITHUB_EVENT_NAME":"workflow_dispatch", "GITHUB_REF":"refs/heads/qa/aurora-arm-tests-w52-check"},
            {"GITHUB_REF":"refs/heads/other"},
            {"CURRENT_RUNTIME":ci.compact(dict(proof["runtime"], **{ci.ARM_TESTS_ROLE:""}))},
            {"CURRENT_X64_COMPONENTS":"{}"},
        ]:
            self.split_decision(proof, ci.Ineligible, env=e)
        t = src.workflow
        arm = ci.section(t, ci.ARM_TESTS_ROLE)
        self.assertEqual(t.count("needs.promotion-decision.outputs.reuse_arm_tests"), 1)
        self.assertIn("always() && !cancelled()", arm)
        self.assertIn("needs.promotion-decision.outputs.reuse != 'true'", arm)
        for gate in ("github.event_name != 'push'", "github.ref != 'refs/heads/codex/linux-arm64'",
                     "github.run_attempt != '1'", "needs.promotion-decision.result != 'success'",
                     "needs.promotion-decision.outputs.reuse_arm_tests != 'true'"):
            self.assertIn(gate, arm)
        decision = ci.section(t, "promotion-decision")
        for role in ci.ROLES:
            self.assertIn(f"needs.promotion-probe-{role}.result == 'success'", decision)
            self.assertIn(f"needs.promotion-probe-{role}.outputs.identity", decision)
        self.assertIn("reuse_arm_tests: ${{ steps.decide.outputs.reuse_arm_tests }}", decision)
        for role in ("steamclient-guest-cache", "steamclient-guest", ci.X64_ROLE, "linux-arm64", "promotion-record"):
            self.assertNotIn("reuse_arm_tests", ci.section(t, role))
        ci.independent_arm_tests(t)
        for changed in (arm.replace("needs: [promotion-decision]", "needs: [promotion-decision, steamclient-linux-x64]"),
                        arm.replace("uses: actions/checkout@v7", "uses: actions/download-artifact@v7"),
                        arm.replace("needs.promotion-decision.outputs.reuse", "needs.steamclient-linux-x64.outputs.reuse"),
                        arm.replace("needs.promotion-decision.outputs.reuse", "needs['steamclient-linux-x64'].outputs.reuse"),
                        arm.replace("uses: actions/checkout@v7", "uses: actions/checkout@v7\n      - uses: owner/unknown@v1 # unknown"),
                        arm+"          echo odin3-steamclient-linux-x64\n"):
            with self.assertRaises(ci.Ineligible):
                ci.independent_arm_tests(t.replace(arm, changed))

    def test_mainline_receipt_links_original_ids_without_new_artifacts(self):
        from unittest.mock import mock_open
        src = self.source
        proof = src.lookup()
        class Frozen(datetime):
            @classmethod
            def now(cls, tz=None):
                return src.now
        expected_env = {"SOURCE_PROOF": ci.compact(proof), "CURRENT_RUNTIME": ci.compact(proof["runtime"]),
                        "CURRENT_X64_COMPONENTS": ci.compact(proof["runtime_x64_components"]),
                        "GITHUB_EVENT_NAME":"push", "GITHUB_REF":"refs/heads/"+ci.MAIN, "GITHUB_RUN_ATTEMPT":"1",
                        "CURRENT_X64_BYTE_RECEIPT":"", "GITHUB_STEP_SUMMARY":"unused", "GITHUB_RUN_ID":"222"}
        writer = mock_open()
        with patch.dict(os.environ, expected_env), patch.object(ci,"local_context",return_value=src.c), \
             patch.object(ci,"GitHub",return_value=src), patch.object(ci,"datetime",Frozen), \
             patch.object(ci,"output") as output, patch("builtins.open",writer):
            ci.main(["decide"])
        output.assert_called_once_with("reuse","true")
        summary = writer().write.call_args[0][0]
        for n,a in proof["artifacts"].items():
            self.assertIn("/actions/runs/120/artifacts/%d" % a["id"],summary)
            self.assertIn(a["sha256"],summary)

class FreshX64Bytes(unittest.TestCase):
    def setUp(self):
        self.source = LocalGitHub()
        self.raw = {ci.X64_NAME: b"synthetic ELF x64", ci.GUEST_NAMES[0]: b"synthetic PE 32",
                    ci.GUEST_NAMES[1]: b"synthetic PE 64"}
        self.replace_artifact(ci.X64_ARTIFACT, self.input_zip((ci.X64_NAME,), "steamclient-x64.sha256"))
        self.replace_artifact(ci.GUEST_ARTIFACT, self.input_zip(ci.GUEST_NAMES, "guest-pair.sha256"))
        self.replace_artifact(ci.PACKAGE_ARTIFACT, self.package_zip())
        src = self.source
        src.e["SOURCE_ARTIFACTS"] = ci.compact({a["name"]: str(a["id"]) + ":" + a["digest"][7:]
                                               for a in src.archives if a["name"] != ci.RECEIPT})
        src.manifest = ci.pack(src.c, src.e)
        self.replace_artifact(ci.RECEIPT, zipped("provenance.json", ci.compact(src.manifest).encode()))
        self.current_jobs = []
        for i, role in enumerate(ci.ROLES):
            label = ci.PROBE_PREFIX + role
            self.current_jobs.append(dict(name=label, id=600+i, run_id=222, head_sha=src.c["sha"], run_attempt=1,
                 status="completed", conclusion="success",
                 steps=[dict(name=n, status="completed", conclusion="success") for n in sorted(ci.formal(src.workflow,label))]))

    def replace_artifact(self, name, raw):
        a = next(a for a in self.source.archives if a["name"] == name)
        self.source.files[a["id"]] = raw
        a.update(digest="sha256:" + ci.digest(raw), size_in_bytes=len(raw))

    @staticmethod
    def zip_members(raw):
        b = io.BytesIO()
        with ZipFile(b, "w") as archive:
            for name, data in raw.items():
                archive.writestr(name, data)
        return b.getvalue()

    @staticmethod
    def sidecar(raw, names):
        return "".join(f"{ci.digest(raw[name])}  {name}\n" for name in names).encode("ascii")

    def input_zip(self, names, manifest):
        raw = {name:self.raw[name] for name in names}
        raw[manifest] = self.sidecar(raw, names)
        return self.zip_members(raw)

    def package_zip(self, changed=None, extra=None):
        import gzip
        import tarfile
        members = {ci.PACKAGE_ARTIFACT + "/" + n:self.raw[n] for n in ci.GUEST_NAMES}
        members[ci.PACKAGE_ARTIFACT + "/libexec/steamclient/x86_64/steamclient.so"] = self.raw[ci.X64_NAME]
        members[ci.PACKAGE_ARTIFACT + "/aurora"] = b"synthetic ARM output"
        members.update(changed or {})
        b = io.BytesIO()
        with tarfile.open(fileobj=b, mode="w") as archive:
            for name, raw in members.items():
                entry = tarfile.TarInfo(name)
                entry.size = len(raw)
                archive.addfile(entry, io.BytesIO(raw))
            if extra:
                archive.addfile(extra, io.BytesIO(b""))
        raw = {ci.PACKAGE_NAME:gzip.compress(b.getvalue())}
        raw[ci.PACKAGE_NAME + ".sha256"] = self.sidecar(raw, (ci.PACKAGE_NAME,))
        return self.zip_members(raw)

    def inventory(self):
        src = self.source
        return ci.inventory_for(src, src.c, src.r, src.now)

    def fresh(self):
        raw = self.raw[ci.X64_NAME]
        return {"sha256":ci.digest(raw), "size":len(raw)}

    def test_actual_original_package_contains_exact_signed_inputs(self):
        ci.exact_package_inputs(self.source, self.inventory(), self.fresh())
        for name in ci.GUEST_NAMES:
            self.replace_artifact(ci.PACKAGE_ARTIFACT,
                self.package_zip({ci.PACKAGE_ARTIFACT + "/" + name:b"rebuilt different timestamp/GUID"}))
            with self.assertRaisesRegex(ci.Ineligible, "signed package input bytes differ"):
                ci.exact_package_inputs(self.source, self.inventory(), self.fresh())
        self.replace_artifact(ci.PACKAGE_ARTIFACT, self.package_zip())
        for fresh in (dict(self.fresh(), sha256="f"*64), dict(self.fresh(), size=1)):
            with self.assertRaisesRegex(ci.Ineligible, "fresh x64 bytes differ"):
                ci.exact_package_inputs(self.source, self.inventory(), fresh)

    def test_package_rejects_alias_links_wrong_sidecar_and_missing_members(self):
        import tarfile
        for path, kind in ((ci.PACKAGE_ARTIFACT + "/../x", tarfile.REGTYPE),
                           (ci.PACKAGE_ARTIFACT + "/link", tarfile.SYMTYPE),
                           (ci.PACKAGE_ARTIFACT + "/" + ci.GUEST_NAMES[0], tarfile.REGTYPE)):
            entry = tarfile.TarInfo(path)
            entry.type = kind
            self.replace_artifact(ci.PACKAGE_ARTIFACT, self.package_zip(extra=entry))
            with self.assertRaises(ci.Ineligible):
                ci.exact_package_inputs(self.source, self.inventory(), self.fresh())
        self.replace_artifact(ci.X64_ARTIFACT, self.zip_members({ci.X64_NAME:self.raw[ci.X64_NAME],
                             "steamclient-x64.sha256":b"wrong"}))
        with self.assertRaisesRegex(ci.Ineligible, "inner digest manifest"):
            ci.original_x64(self.source, self.inventory())
        with self.assertRaises(ci.Ineligible):
            ci.archive_members(zipped("../x", b"bytes"), {"x":10})
        with self.assertRaises(ci.Ineligible):
            ci.archive_members(zipped("x", b"too long"), {"x":2})

    def proof_env(self, receipt=None):
        src = self.source
        p = src.lookup()
        now = dict(p["runtime"], **{ci.X64_ROLE:"f"*64})
        components = dict(p["runtime_x64_components"], packages="e"*64)
        proof = ci.fresh_context(src.c,p,now,components,222)
        proof.update(self.fresh())
        if receipt:
            proof.update(receipt)
        return dict(SOURCE_PROOF=ci.compact(p),CURRENT_RUNTIME=ci.compact(now),
                    CURRENT_X64_COMPONENTS=ci.compact(components), CURRENT_X64_BYTE_RECEIPT=ci.compact(proof),
                    GITHUB_EVENT_NAME="push",GITHUB_REF="refs/heads/"+ci.MAIN,GITHUB_RUN_ATTEMPT="1",
                    GITHUB_RUN_ID="222",GITHUB_STEP_SUMMARY="unused")

    def decide(self, env, expected, current_rows=None):
        from unittest.mock import mock_open
        src = self.source
        normal_read = src.read
        rows = self.current_jobs if current_rows is None else current_rows
        def read(path):
            if path == "actions/runs/222/attempts/1/jobs?per_page=100":
                return dict(jobs=rows,total_count=len(rows))
            return normal_read(path)
        class Frozen(datetime):
            @classmethod
            def now(cls,tz=None):
                return src.now
        writer = mock_open()
        with patch.dict(os.environ,env), patch.object(src,"read",side_effect=read), \
             patch.object(ci,"local_context",return_value=src.c), patch.object(ci,"GitHub",return_value=src), \
             patch.object(ci,"datetime",Frozen), patch.object(ci,"output") as out, patch("builtins.open",writer):
            if isinstance(expected, (type, tuple)):
                with self.assertRaises(expected):
                    ci.main(["decide"])
                out.assert_not_called()
                writer.assert_not_called()
                return
            ci.main(["decide"])
            out.assert_called_once_with(expected,"true")
            return writer().write.call_args[0][0]

    def test_new_full_decision_requires_fresh_bound_receipt_and_completed_probes(self):
        e = self.proof_env()
        summary = self.decide(e,"reuse")
        self.assertIn("byte-identical",summary)
        self.assertIn("no rebuilt guest output",summary)
        for changed in ({"sha256":"f"*64},{"size":1}):
            with self.subTest(changed=changed):
                self.decide(self.proof_env(changed),"reuse_arm_tests")
        # Source/caller/attempt binding and malformed proofs are not a
        # merely missing x64 byte-equality result.
        for changed in ({"source_id":121},{"attempt":2},{"current_id":223}):
            with self.subTest(changed=changed):
                self.decide(self.proof_env(changed),ci.Ineligible)
        self.decide(dict(e,CURRENT_X64_BYTE_RECEIPT=""),"reuse_arm_tests")
        self.decide(dict(e,GITHUB_RUN_ATTEMPT="2"),ci.Ineligible)
        self.decide(dict(e,CURRENT_X64_BYTE_RECEIPT="invalid"),json.JSONDecodeError)
        rows = copy.deepcopy(self.current_jobs)
        x64 = next(j for j in rows if j["name"]==ci.PROBE_PREFIX+ci.X64_ROLE)
        x64["steps"] = [s for s in x64["steps"] if s["name"] != ci.X64_VERIFY]
        self.decide(e,"reuse_arm_tests",rows)
        self.decide(e,ci.Ineligible,self.current_jobs+[dict(name="steamclient-guest",status="in_progress")])
        self.decide(e,ci.Ineligible,self.current_jobs+[self.current_jobs[0].copy()])
        with patch.dict(self.source.perm,{"permission":"read"}):
            self.decide(e,ci.Ineligible)

    def all_decisions(self):
        e = self.proof_env()
        p = json.loads(e["SOURCE_PROOF"])
        return (
            ("whole", dict(e, CURRENT_RUNTIME=ci.compact(p["runtime"]),
                          CURRENT_X64_COMPONENTS=ci.compact(p["runtime_x64_components"]),
                          CURRENT_X64_BYTE_RECEIPT=""), "reuse"),
            ("arm-tests", dict(e, CURRENT_X64_BYTE_RECEIPT=""), "reuse_arm_tests"),
            ("x64-byte", e, "reuse"),
        )

    def test_all_reuse_exits_require_original_source_and_authority_after_lookup(self):
        src = self.source
        for kind, env, expected in self.all_decisions():
            with self.subTest(kind=kind, change="valid"):
                self.decide(env, expected)
            with self.subTest(kind=kind, change="revoked"), patch.dict(src.perm, permission="read"):
                self.decide(env, ci.Ineligible)
            # Even if a different actor is currently trusted and both
            # actor/triggering IDs agree, it is not the original author.
            swapped = dict(login="maintainer", id=88)
            with self.subTest(kind=kind, change="actor"), patch.dict(src.r, actor=swapped, triggering_actor=swapped), \
                 patch.dict(src.perm, user=swapped):
                self.decide(env, ci.Ineligible)
            with self.subTest(kind=kind, change="caller"), patch.dict(src.pushes[0], actor=swapped):
                self.decide(env, ci.Ineligible)
            with self.subTest(kind=kind, change="source"), patch.dict(src.r, updated_at=(src.now-timedelta(minutes=4)).isoformat()):
                self.decide(env, ci.Ineligible)
            with self.subTest(kind=kind, change="permission identity"), patch.dict(src.perm, user=swapped):
                self.decide(env, ci.Ineligible)
            normal_read = src.read
            def api_error(path):
                if path == "collaborators/maintainer/permission":
                    raise OSError("synthetic permission query failure")
                return normal_read(path)
            with self.subTest(kind=kind, change="API unknown"), patch.object(src, "read", side_effect=api_error):
                self.decide(env, OSError)
            art = src.archives[0]
            with self.subTest(kind=kind, change="artifact"), patch.dict(art, expired=True):
                self.decide(env, ci.Ineligible)

    def test_all_reuse_exits_recheck_late_revocation_and_manifest_integrity(self):
        src = self.source
        for kind, env, _ in self.all_decisions():
            normal_read = src.read
            checks = 0
            def late_revoke(path):
                nonlocal checks
                value = normal_read(path)
                if path == "collaborators/maintainer/permission":
                    checks += 1
                    if checks >= 2:
                        return dict(value, permission="read")
                return value
            with self.subTest(kind=kind, change="late revoke"), patch.object(src, "read", side_effect=late_revoke):
                self.decide(env, ci.Ineligible)
            self.assertGreaterEqual(checks, 2)
            normal_archive = src.archive
            def missing_manifest(record, **kwargs):
                if record["id"] == 999:
                    raise OSError("synthetic provenance query failure")
                return normal_archive(record, **kwargs)
            with self.subTest(kind=kind, change="manifest API"), patch.object(src, "archive", side_effect=missing_manifest):
                self.decide(env, OSError)
            manifest = src.files[999]
            with self.subTest(kind=kind, change="manifest digest"), \
                 patch.dict(src.files, {999:manifest[:-1]+bytes([manifest[-1]^1])}):
                self.decide(env, ci.Ineligible)

    def test_x64_only_missing_proof_never_downgrades_non_x64_or_integrity_failure(self):
        src = self.source
        env = self.proof_env()
        rows = copy.deepcopy(self.current_jobs)
        x64 = next(j for j in rows if j["name"] == ci.PROBE_PREFIX+ci.X64_ROLE)
        x64["steps"] = [s for s in x64["steps"] if s["name"] != ci.X64_VERIFY]
        self.decide(env,"reuse_arm_tests",rows)  # narrow valid miss
        other = next(j for j in rows if j["name"] == ci.PROBE_PREFIX+ci.ARM_TESTS_ROLE)
        other["steps"] = other["steps"][1:]
        self.decide(env,ci.Ineligible,rows)  # independent probe also missing
        normal_archive = src.archive
        def lost_source_archive(record, **kwargs):
            if record["id"] == self.inventory()[ci.GUEST_ARTIFACT]["id"]:
                raise OSError("synthetic original guest archive unavailable")
            return normal_archive(record, **kwargs)
        with patch.object(src, "archive", side_effect=lost_source_archive):
            self.decide(env,OSError)
        # A mismatched fresh x64 byte receipt cannot hide a later failure
        # reading a different original, immutable archive.
        mismatch = self.proof_env({"sha256":"f"*64})
        other_id = self.inventory()["Odin3-Decky-Host-Check"]["id"]
        def late_archive_error(record, **kwargs):
            if record["id"] == other_id:
                raise OSError("synthetic other source archive unavailable")
            return normal_archive(record, **kwargs)
        with patch.object(src, "archive", side_effect=late_archive_error):
            self.decide(mismatch,OSError)
        normal_read = src.read
        # Authorization/API failure during the common gate on the ARM-only
        # fallback must never be hidden by the optional x64 miss either.
        count = 0
        def late_api_error(path):
            nonlocal count
            value = normal_read(path)
            if path == "collaborators/maintainer/permission":
                count += 1
                if count >= 3:
                    raise OSError("synthetic final authorization unavailable")
            return value
        with patch.object(src, "read", side_effect=late_api_error):
            self.decide(dict(env,CURRENT_X64_BYTE_RECEIPT=""),OSError)
        self.assertGreaterEqual(count,3)

    def test_probe_receipt_only_after_actual_raw_byte_equality(self):
        src = self.source
        e = self.proof_env()
        class Frozen(datetime):
            @classmethod
            def now(cls,tz=None):
                return src.now
        with patch.dict(os.environ,e),patch.object(ci,"local_context",return_value=src.c), \
             patch.object(ci,"GitHub",return_value=src),patch.object(ci,"datetime",Frozen), \
             patch.object(ci,"local_fresh_bytes",return_value=self.raw[ci.X64_NAME]),patch.object(ci,"output") as out:
            ci.main(["x64-receipt"])
            out.assert_called_once_with("byte_receipt",e["CURRENT_X64_BYTE_RECEIPT"])
        with patch.dict(os.environ,e),patch.object(ci,"local_context",return_value=src.c), \
             patch.object(ci,"GitHub",return_value=src),patch.object(ci,"datetime",Frozen), \
             patch.object(ci,"local_fresh_bytes",return_value=b"different ELF"),patch.object(ci,"output") as out:
            with self.assertRaisesRegex(ci.Ineligible,"raw bytes are not identical"):
                ci.main(["x64-receipt"])
            out.assert_not_called()

    def test_fresh_probe_actual_path_is_conditioned_and_production_validation_unchanged(self):
        t = self.source.workflow
        producer = ci.section(t,ci.X64_ROLE)
        probe = ci.section(t,ci.PROBE_PREFIX+ci.X64_ROLE)
        def body(job,name):
            return job.split("      - name: "+name+"\n",1)[1].split("      - ",1)[0].split("        run:",1)[1]
        self.assertEqual(body(producer,"Build odin-standalone Linux x86_64 steamclient.so"),
                         body(probe,ci.X64_BUILD))
        self.assertEqual(body(producer,"Verify Linux x86_64 ELF headers, exports, and stage steamclient.so"),
                         body(probe,ci.X64_VERIFY))
        for role in ci.ROLES:
            if role != ci.X64_ROLE:
                self.assertIn("promotion-probe-"+role,probe)
        self.assertIn("CURRENT_X64_BYTE_RECEIPT",ci.section(t,"promotion-decision"))
        e = self.proof_env()
        with patch.dict(os.environ,e),patch.object(ci,"local_context",return_value=self.source.c), \
             patch.object(ci,"output") as out,patch.object(ci,"GitHub") as remote:
            ci.main(["x64-preflight"])
            out.assert_called_once_with("build","true")
            remote.assert_not_called()
        with patch.dict(os.environ,dict(e,CURRENT_X64_COMPONENTS="{}")), \
             patch.object(ci,"local_context",return_value=self.source.c),patch.object(ci,"output") as out:
            with self.assertRaises(ci.Ineligible):
                ci.main(["x64-preflight"])
            out.assert_not_called()


class Arm64QaIsolation(unittest.TestCase):
    package = "Verify native binaries and package"
    demo = "Verify the demo window without a Steam account"
    wayland = "Verify native Wayland using a private headless compositor"
    color = "Verify offline Odin color tables without DRM or a session"
    aurora = "Upload original Aurora-Linux-aarch64"
    play = "Build the standalone Odin Play scope probe without running it"
    play_upload = "Upload the standalone Odin Play scope probe for QA"
    decky = "Check the Decky bridge against an in-memory Loader and build the ARM64 test"
    decky_upload = "Upload the independent Decky test for handheld validation"

    def test_original_qa_receipts_at_each_failure_boundary(self):
        workflow = WORKFLOW.read_text("utf-8")
        job = ci.section(workflow, "linux-arm64")
        self.assertNotIn("continue-on-error:", job)
        self.assertLess(job.index("name: Build the isolated Decky host"), job.index("name: " + self.package))
        tail = job[job.index("      - name: " + self.package + "\n"):]
        steps = []
        for block in re.split(r"(?m)^      - ", tail)[1:]:
            self.assertTrue(block.startswith("name: "), block.splitlines()[0])
            name = block.splitlines()[0][len("name: "):]
            optional = name in (self.demo, self.wayland)
            # A new always()/failure()/continue-on-error bypass must fail the test,
            # not silently acquire implicit-success semantics in this simulation.
            self.assertEqual(re.findall(r"(?m)^        if:(.*)$", block),
                             [" github.event_name == 'workflow_dispatch' && inputs.virtual_displays"] if optional else [])
            upload = re.findall(r"(?m)^        id: (qa[234])$", block)
            if upload:
                self.assertIn("        uses: actions/upload-artifact@v7\n", block)
                self.assertIn("          if-no-files-found: error", block)
            steps.append((name, optional, upload))
        self.assertEqual([s[0] for s in steps], [self.package, self.demo, self.wayland, self.color, self.aurora,
                                                 self.play, self.play_upload, self.decky, self.decky_upload])
        for gate in ('ldd "$file"', 'sha256sum -c guest-pair.sha256', 'sha256sum -c steamclient-x64.sha256',
                     'stage-host "dist/$name/libexec/decky"', '--check-aurora "$name.tar.gz"',
                     '--sandbox "$box" --allow-ci-guests'):
            self.assertIn(gate, tail.split("      - name: ", 2)[1])
        # Walk the actual ordered workflow. With no status override, a failed or
        # cancelled step cannot complete an upload, and later steps never run.
        for virtual in (False, True):
            for stop, receipts in ((None, ["qa2", "qa4", "qa3"]), (self.package, []),
                                   (self.demo, []), (self.wayland, []), (self.color, []), (self.aurora, []),
                                   (self.play, ["qa2"]), (self.play_upload, ["qa2"]),
                                   (self.decky, ["qa2", "qa4"]), (self.decky_upload, ["qa2", "qa4"])):
                if not virtual and stop in (self.demo, self.wayland):
                    continue
                with self.subTest(virtual=virtual, stop=stop):
                    seen = []
                    for name, optional, upload in steps:
                        if optional and not virtual:
                            continue
                        if name == stop:
                            break
                        seen.extend(upload)
                    self.assertEqual(seen, receipts)

    def test_qa_receipts_never_promote_an_incomplete_decky_check(self):
        source = LocalGitHub()
        job = next(j for j in source.jobs if j["name"] == "linux-arm64")
        rows = {r["name"]: r for r in job["steps"]}
        record = ci.section(source.workflow, "promotion-record")
        self.assertIn("always() && !cancelled()", record)
        self.assertIn("needs.linux-arm64.result == 'success'", record)
        for outcome in ("failure", "cancelled", "skipped"):
            with self.subTest(outcome=outcome), patch.dict(rows[self.decky], conclusion=outcome), \
                    patch.dict(rows[self.decky_upload], conclusion="skipped"), self.assertRaises(ci.Ineligible):
                ci.verify_jobs(source.jobs, source.r, source.workflow)
        for terminal in ("failure", "cancelled"):
            with self.subTest(terminal=terminal), patch.dict(job, conclusion=terminal), self.assertRaises(ci.Ineligible):
                source.lookup()
        source.archives = [a for a in source.archives if a["name"] != "Odin3-Decky-Host-Check"]
        with self.assertRaises(ci.Ineligible):
            source.lookup()


if __name__ == "__main__":
    unittest.main()
