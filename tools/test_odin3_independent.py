"""Offline tests for the independent runner; never invoke Cargo or a real suite."""
import contextlib
from dataclasses import replace as replace_step
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import types
import unittest
from unittest import mock

import odin3_independent as runner


BASE, HEAD = "a" * 40, "b" * 40
RUST_OK = "test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.12s\n"
RUST_ZERO = RUST_OK.replace("2 passed", "0 passed")
RUST_FAILED = RUST_OK.replace("ok. 2 passed; 0 failed", "FAILED. 1 passed; 1 failed")
PY_OK = "Ran 3 tests in 0.015s\n\nOK\n"
DECKY_OK = json.dumps(
    {"touch": "passed", "wire": "passed", "arm64": "not-built", "webkit": "not-run"}
) + "\n"


def passed_case(name):
    return f"test fixture::tests::{name} ... ok\n"


class EvidenceTests(unittest.TestCase):
    def test_zero_ignored_missing_named_and_failed_are_not_green(self):
        for raw in ("", RUST_ZERO, RUST_ZERO.replace("0 ignored", "9 ignored"),
                    RUST_OK + RUST_FAILED, passed_case("critical") + RUST_OK.replace("ok.", "FAILED."),
                    RUST_OK + "test fixture::critical ... ignored\n"):
            with self.subTest(raw=raw), self.assertRaises(runner.Blocked):
                runner.need_rust_cases(raw, "critical")
        self.assertEqual(runner.need_rust_cases(passed_case("critical") + RUST_OK, "critical"),
                         {"rust_passed": 2})

    def test_decky_requires_real_rust_cases_and_full_wire_receipt(self):
        for raw in (RUST_OK, RUST_ZERO + DECKY_OK, RUST_OK + DECKY_OK.replace("passed", "skipped")):
            with self.subTest(raw=raw), self.assertRaises((runner.Blocked, ValueError)):
                runner.decky_wire_receipt(raw)
        self.assertEqual(runner.decky_wire_receipt(RUST_OK + DECKY_OK)["wire"], "passed")
        self.assertEqual(runner.decky_wire_receipt(RUST_OK + DECKY_OK)["webkit"], "not-run")

    def test_resume_requires_actual_named_private_bus_witnesses(self):
        real = "".join(passed_case(s) for s in (
            "dropped_bus_resyncs_and_owner_change_invalidates",
            "setup_preserves_cycle_before_awake_snapshot",
        ))
        self.assertEqual(runner.resume_receipt(PY_OK + real + RUST_OK)["rust_passed"], 2)
        for raw in (PY_OK + RUST_OK, PY_OK + real + RUST_ZERO, real + RUST_OK,
                    PY_OK.replace("3 tests", "0 tests") + real + RUST_OK):
            with self.subTest(raw=raw), self.assertRaises(runner.Blocked):
                runner.resume_receipt(raw)

    def test_executable_proof_rejects_target_mismatch(self):
        with tempfile.TemporaryDirectory(prefix="odin3-proof-") as d:
            f = Path(d) / "test-bin"
            elf = bytearray(128)
            elf[:6] = b"\x7fELF\x02\x01"
            elf[18:20] = (183).to_bytes(2, "little")
            f.write_bytes(elf)
            self.assertEqual(runner.build_receipt(f, "", windows=False)["native_target"],
                             runner.ARM_TARGET)
            with self.assertRaises(runner.Blocked):
                runner.build_receipt(f, "", windows=True)
            pe = bytearray(128)
            pe[:2] = b"MZ"
            pe[60:64] = (64).to_bytes(4, "little")
            pe[64:70] = b"PE\0\0\x64\x86"
            f.write_bytes(pe)
            self.assertEqual(runner.build_receipt(f, "", windows=True)["native_target"],
                             runner.WIN_TARGET)
            pe[68:70] = (0xaa64).to_bytes(2, "little")
            f.write_bytes(pe)
            with self.assertRaises(runner.Blocked):
                runner.build_receipt(f, "", windows=True)

    def test_render_requires_nonempty_one_to_one_receipts_and_png_framing(self):
        def png(width):
            return (b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR" + width.to_bytes(4, "big")
                    + (1080).to_bytes(4, "big") + b"\0" * 13
                    + b"\0\0\0\0IEND\xaeB\x60\x82")

        with tempfile.TemporaryDirectory(prefix="odin3-scenes-") as d:
            root = Path(d)
            names = sorted(runner.MINIMUM_SCENES)
            log = "".join(f"{n}: 1920x1080 => {root / (n + '.png')}\n" for n in names)
            for n in names:
                (root / (n + ".png")).write_bytes(png(1920))
            self.assertEqual(runner.render_receipt(root, log)["synthetic_scene_count"], len(names))
            for bad in ("", log + log, log.replace("1920x1080", "1x1")):
                with self.subTest(bad=bad), self.assertRaises(runner.Blocked):
                    runner.render_receipt(root, bad)
            (root / (names[-1] + ".png")).write_bytes(png(1919))
            with self.assertRaisesRegex(runner.Blocked, "invalid 1920x1080"):
                runner.render_receipt(root, log)


class RunnerTests(unittest.TestCase):
    def test_independent_diagnostics_survive_warning_floods(self):
        raw = ("error[E0433]: failed to resolve\n"
               r"  --> src\..\..\apps\desktop\src\bigpicture\osk.rs:53:21" "\n"
               "error[E0433]: failed to resolve\n  --> src/../../apps/desktop/src/bigpicture/osk.rs:53:21\n"
               "error: lifetime may not live long enough\n --> src/view.rs:13:2\n"
               "error: untrusted ::warning::\n --> %0A::add-mask::x.rs:1:2\n"
               + "warning: old API\n" * 300)
        self.assertEqual(runner.rust_error_sites(raw),
                         ["E0433 src/../../apps/desktop/src/bigpicture/osk.rs:53:21",
                          "error src/view.rs:13:2"])
        self.assertEqual(runner.rust_error_sites("warning: old API\n --> src/unused.rs:1:2\n"), [])

    def test_native_replay_uses_supported_no_run_options(self):
        workflow = Path(__file__).resolve().parents[1] / ".github/workflows/linux-arm64.yml"
        text = workflow.read_text(encoding="utf-8")
        # Both preview targets must reach rustc. cargo test rejects cargo check's --keep-going.
        blocks = [part.split("]", 1)[0] for part in text.split("test_cmd = [")[1:]]
        self.assertEqual(len(blocks), 2)
        for cmd in blocks:
            self.assertIn('"--no-run"', cmd)
            self.assertIn('"--message-format=json-render-diagnostics"', cmd)
            self.assertNotIn('"--keep-going"', cmd)

    def test_native_platforms(self):
        self.assertTrue(runner.platform_matches("decky", "Linux", "aarch64"))
        self.assertTrue(runner.platform_matches("resume", "Linux", "ARM64"))
        self.assertTrue(runner.platform_matches("headless", "Windows", "AMD64"))
        for suite, sys_name, arch in (
            ("resume", "Windows", "ARM64"), ("decky", "Linux", "x86_64"),
            ("headless", "Linux", "x86_64"), ("headless", "Windows", "ARM64"),
        ):
            self.assertFalse(runner.platform_matches(suite, sys_name, arch))

    def test_environment_does_not_inherit_fixture_accounts_or_online_switches(self):
        with mock.patch.object(os, "environ", {
            "GH_TOKEN": "synthetic-token", "AURORA_HEADLESS_SETTINGS_STATE_FILE": "real-user.json",
            "DBUS_SESSION_BUS_ADDRESS": "fake-live", "CARGO_NET_OFFLINE": "false",
            "ODIN3_DECKY_CHECK_TARGET_DIR": "foreign", "RUSTFLAGS": "foreign", "PATH": "compiler",
        }):
            env = runner.child_environment(Path("scratch"))
        for key in ("GH_TOKEN", "AURORA_HEADLESS_SETTINGS_STATE_FILE", "DBUS_SESSION_BUS_ADDRESS",
                    "ODIN3_DECKY_CHECK_TARGET_DIR", "RUSTFLAGS"):
            self.assertNotIn(key, env)
        self.assertEqual(env["CARGO_NET_OFFLINE"], "true")
        self.assertEqual(env["TMP"], "scratch")
        self.assertEqual(env["PATH"], "compiler")

    @mock.patch.object(runner, "os", types.SimpleNamespace(environ={}))
    def test_exact_git_root_commits_and_clean_checkout(self):
        with tempfile.TemporaryDirectory(prefix="odin3-native-source-") as d:
            src = Path(d).resolve()

            def responses(head=HEAD, status="", top=None):
                return [subprocess.CompletedProcess([], 0, stdout=x, stderr="")
                        for x in (str(top or src), BASE, head, status)]

            with mock.patch.object(subprocess, "run", side_effect=responses()) as git:
                self.assertEqual(runner.validate_source(src, BASE, HEAD), src)
                self.assertEqual(git.call_args.kwargs["cwd"], src)
            for values, msg in (
                (responses(head=BASE), "does not match"),
                (responses(status="?? other-file"), "dirty"),
                (responses(top=src.parent), "top level"),
            ):
                with mock.patch.object(subprocess, "run", side_effect=values), self.assertRaisesRegex(
                    runner.Blocked, msg
                ):
                    runner.validate_source(src, BASE, HEAD)
            with mock.patch.object(subprocess, "run") as git, self.assertRaisesRegex(
                runner.Blocked, "full 40-digit"
            ):
                runner.validate_source(src, BASE[:8], HEAD)
            git.assert_not_called()

    @mock.patch.object(runner, "os", types.SimpleNamespace(environ={}))
    def test_controls_are_not_the_tested_checkout(self):
        with mock.patch.object(subprocess, "run") as git, self.assertRaisesRegex(
            runner.Blocked, "control checkout"
        ):
            runner.validate_source(Path(runner.__file__).resolve().parent.parent, BASE, HEAD)
        git.assert_not_called()

    def test_native_git_override_is_rejected_before_any_git_child(self):
        with tempfile.TemporaryDirectory(prefix="odin3-git-injected-") as d:
            injected = types.SimpleNamespace(environ={"GIT_CONFIG_COUNT": "0"})
            with mock.patch.object(runner, "os", injected), mock.patch.object(
                subprocess, "run"
            ) as git, self.assertRaisesRegex(runner.Blocked, "Git worktree/config overrides"):
                runner.validate_source(Path(d).resolve(), BASE, HEAD)
            git.assert_not_called()

    def test_selector_is_sibling_and_must_return_known_unique_names(self):
        good = types.SimpleNamespace(
            __file__=str(Path(runner.__file__).with_name("odin3_impact.py")),
            independent=mock.Mock(return_value=["resume", "decky"]),
        )
        with mock.patch.object(runner.importlib, "import_module", return_value=good):
            self.assertEqual(runner.selected_suites(Path("source"), BASE, HEAD), ["resume", "decky"])
            good.independent.assert_called_once_with(Path("source"), BASE, HEAD)
            for names in (["decky", "decky"], ["invented"], "decky", [None], {}):
                good.independent.return_value = names
                with self.subTest(names=names), self.assertRaises(runner.Blocked):
                    runner.selected_suites(Path("source"), BASE, HEAD)
            good.__file__ = str(Path(runner.__file__).parent / "other" / "odin3_impact.py")
            with self.assertRaisesRegex(runner.Blocked, "control tree"):
                runner.selected_suites(Path("source"), BASE, HEAD)

    def test_launch_logs_native_elapsed_exit_and_pass_evidence(self):
        with tempfile.TemporaryDirectory(prefix="odin3-stage-") as d:
            root = Path(d).resolve()
            code = f"print({('    Finished test profile [unoptimized] target(s) in 1m 2.5s' + chr(10) + RUST_OK)!r})"
            good = runner.Step("fake-pass", [sys.executable, "-I", "-B", "-c", code], 20,
                               runner.need_rust_cases)
            row = runner.run_step(good, root, root, runner.child_environment(root))
            self.assertEqual(row["status"], "passed")
            self.assertEqual(row["exit_code"], 0)
            self.assertEqual(row["cargo_reported_build_s"], [62.5])
            self.assertEqual(row["libtest_reported_run_s"], [0.12])
            self.assertIn("2 passed", Path(row["log"]).read_text())
            self.assertGreaterEqual(row["elapsed_s"], 0)
            bad = runner.Step("fake-fail", [sys.executable, "-I", "-B", "-c",
                f"print({RUST_FAILED!r}); raise SystemExit(7)"], 20, runner.need_rust_cases)
            row = runner.run_step(bad, root, root, runner.child_environment(root))
            self.assertEqual((row["status"], row["exit_code"]), ("failed", 7))
            self.assertEqual(row["libtest_passed_failed_ignored"], [[1, 1, 0]])
            missing = runner.Step("fake-missing", [str(root / "missing-binary")], 20, lambda _: {})
            self.assertEqual(runner.run_step(missing, root, root, {})["status"], "failed")

    def test_timeout_remains_failure_even_if_child_produces_success_like_text(self):
        with tempfile.TemporaryDirectory(prefix="odin3-timeout-") as d:
            root = Path(d).resolve()
            child = mock.Mock(pid=1234)
            child.wait.side_effect = [subprocess.TimeoutExpired(cmd="synthetic", timeout=2), -9]
            plan = runner.Step("fake-timeout", ["synthetic"], 2, lambda _: {"pretend": True})
            def synthetic_child(*args, stdout, **kwargs):
                stdout.write(RUST_OK.encode("ascii"))
                stdout.flush()
                return child

            with mock.patch.object(runner.subprocess, "Popen", side_effect=synthetic_child), \
                    mock.patch.object(runner, "timeout_cleanup", return_value="owned-group-stopped") as cleanup:
                row = runner.run_step(plan, root, root, {})
            cleanup.assert_called_once_with(child)
            self.assertEqual(row["status"], "timed_out")
            self.assertEqual(row["exit_code"], -9)
            self.assertNotIn("evidence", row)
            self.assertIn("2 passed", Path(row["log"]).read_text())

    def test_existing_stage_log_is_never_read_as_new_evidence(self):
        with tempfile.TemporaryDirectory(prefix="odin3-existing-stage-") as d:
            root = Path(d).resolve()
            existing = root / "already.log"
            existing.write_text(RUST_OK)
            step = runner.Step("already", ["must-not-start"], 2, runner.need_rust_cases)
            with mock.patch.object(runner.subprocess, "Popen") as start:
                row = runner.run_step(step, root, root, {})
            start.assert_not_called()
            self.assertEqual(row["status"], "failed")
            self.assertNotIn("libtest_passed_failed_ignored", row)
            self.assertEqual(existing.read_text(), RUST_OK)

    def test_failure_blocks_only_dependent_steps(self):
        steps = [
            runner.Step("build", [], 1, lambda s: {}),
            runner.Step("render", [], 1, lambda s: {}, ("build",)),
            runner.Step("other-check", [], 1, lambda s: {}),
        ]
        with mock.patch.object(runner, "run_step", side_effect=(
            {"name": "build", "status": "failed"}, {"name": "other-check", "status": "passed"},
        )) as run:
            got = runner.execute_plan(steps, Path("source"), Path("logs"), {})
        self.assertEqual([r["status"] for r in got], ["failed", "not_run", "passed"])
        self.assertEqual(got[1]["blocked_by"], ["build"])
        self.assertEqual(run.call_count, 2)
        with self.assertRaises(runner.Blocked):
            runner.execute_plan([], Path("source"), Path("logs"), {})

    def test_actual_commands_follow_tested_source_not_the_control_tree(self):
        with tempfile.TemporaryDirectory(prefix="odin3-plans-") as d:
            root = Path(d).resolve() / "source"
            required = ("Cargo.lock", runner.RESUME, "vendor/epaint/Cargo.toml",
                        runner.DECKY + "/test_check.py", runner.DECKY + "/check.py",
                        *(f"{project}/{name}" for project in (runner.DECKY, runner.HEADLESS)
                          for name in ("Cargo.toml", "Cargo.lock")))
            for name in required:
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.touch()
            planned = {}
            for suite in runner.SUITES:
                logs = Path(d).resolve() / suite
                logs.mkdir()
                with mock.patch.object(runner, "windows_headless_toolchain",
                                       side_effect=lambda root, scratch, env: ("native-cargo", env)):
                    planned[suite] = runner.plan(suite, root, logs, "native-python")
            decky, decky_env = planned["decky"]
            self.assertEqual([step.name for step in decky], [
                "decky-keyboard-source", "decky-keyboard-self-test", "python-contract",
                "touch-wire", "decky-frontend-build", "arm-host-build",
            ])
            check_source, self_test, _, touch, frontend, host = decky
            for step, mode in ((check_source, "--check-source"), (self_test, "--self-test")):
                self.assertEqual(step.argv, ["native-python", "-I", "-B", runner.DECKY_KEYBOARD, mode])
                self.assertFalse(step.needs)
            self.assertEqual(touch.argv[-2:], [runner.DECKY + "/check.py", "--local-only"])
            self.assertEqual(frontend.argv[0], "node")
            self.assertEqual(host.argv[-2:], ["--bin", "odin3-host-check"])
            self.assertIn(runner.ARM_TARGET, host.argv)
            self.assertEqual(host.needs, ("decky-frontend-build",))
            self.assertEqual(decky_env["HOST_CHECK_ROOT"], str(root))
            self.assertNotIn("HOST_CHECK_JS", decky_env)
            resume, _ = planned["resume"]
            self.assertEqual(resume[0].argv, ["native-python", "-B", runner.RESUME])
            headless, headless_env = planned["headless"]
            self.assertIn(runner.WIN_TARGET, headless[0].argv)
            self.assertIn("--offline", headless[0].argv)
            self.assertIn("--locked", headless[0].argv)
            self.assertEqual(headless[2].argv[1], "--all")
            self.assertEqual(headless[3].argv[1], "controller-calibration-diagnostic")
            self.assertEqual(headless[3].needs, ("headless-build",))
            self.assertEqual(headless_env["AURORA_HEADLESS_RENDER_ONLY"], "1")
            self.assertNotIn("--fixture-dir", headless[2].argv)

    def test_decky_keyboard_receipts_distinguish_source_and_simulation(self):
        base = dict(test="odin3-decky-keyboard", stage="complete", ok=True, webkit="not-run")
        source = {**base, "host_js_fresh": False}
        simulation = {**base, "valid_streams": 2, "rejected_streams": 3,
                      "commands": 4, "messages": 5}
        self.assertEqual(runner.decky_keyboard_receipt(json.dumps(source), source=True),
                         {"host_js_fresh": False, "webkit": "not-run"})
        self.assertEqual(runner.decky_keyboard_receipt(json.dumps(simulation), source=False),
                         {"valid_streams": 2, "rejected_streams": 3,
                          "commands": 4, "messages": 5, "webkit": "not-run"})
        for broken, is_source in (
            ({**source, "ok": False}, True), ({**source, "webkit": "passed"}, True),
            ({**source, "stage": "source"}, True), (simulation, True),
            (source, False), ({**simulation, "valid_streams": 0}, False),
            ({**simulation, "rejected_streams": True}, False),
        ):
            with self.subTest(broken=broken, is_source=is_source), self.assertRaises(runner.Blocked):
                runner.decky_keyboard_receipt(json.dumps(broken), source=is_source)

    def test_decky_keyboard_failure_is_early_independent_and_not_green(self):
        with tempfile.TemporaryDirectory(prefix="odin3-keyboard-plan-") as d:
            root = Path(d).resolve() / "source"
            logs = Path(d).resolve() / "logs"
            logs.mkdir()
            for name in ("Cargo.toml", "Cargo.lock", "check.py", "test_check.py"):
                write_fixture(root / runner.DECKY / name)
            write_fixture(root / "vendor/epaint/Cargo.toml")
            steps, env = runner.plan("decky", root, logs, sys.executable)
            source, self_test, contract = steps[:3]
            self.assertEqual([source.name, self_test.name, contract.name],
                             ["decky-keyboard-source", "decky-keyboard-self-test", "python-contract"])
            # Missing checker fails locally in both steps and never prevents
            # an unrelated check. Don't start a real Node or Cargo command.
            contract_probe = replace_step(contract, argv=[
                sys.executable, "-I", "-B", "-c", "print('Ran 1 test in 0.0s\\nOK')",
            ])
            rows = runner.execute_plan([source, self_test, contract_probe], root, logs, env)
            self.assertEqual([row["status"] for row in rows], ["failed", "failed", "passed"])
            self.assertIn(runner.DECKY_KEYBOARD, rows[0]["detail"])
            self.assertIn(runner.DECKY_KEYBOARD, rows[1]["detail"])
            self.assertEqual(rows[2]["evidence"]["python_passed"], 1)

    def test_cli_differentiates_unaffected_wrong_platform_outside_ci_and_failure(self):
        payloads = (
            ([], "Linux", "aarch64", {}, "unaffected", 0),
            (["resume"], "Windows", "AMD64", {}, "not_applicable", 0),
            (["resume"], "Linux", "aarch64", {}, "blocked", 2),
            (["resume"], "Linux", "aarch64", {"CI": "true", "GITHUB_ACTIONS": "true"}, "failed", 1),
            (["resume"], "Linux", "aarch64", {"CI": "true", "GITHUB_ACTIONS": "true"}, "passed", 0),
        )
        for selected, system, machine, env, state, expected_code in payloads:
            with self.subTest(state=state), tempfile.TemporaryDirectory(prefix="odin3-result-") as d:
                top = Path(d).resolve()
                src, logs = top / "source", top / "logs"
                output = io.StringIO()
                with mock.patch.object(os, "environ", env), contextlib.redirect_stdout(output), \
                        mock.patch.object(runner, "validate_source", return_value=src), \
                        mock.patch.object(runner, "selected_suites", return_value=selected), \
                        mock.patch.object(runner.platform, "system", return_value=system), \
                        mock.patch.object(runner.platform, "machine", return_value=machine), \
                        mock.patch.object(runner, "plan", return_value=([], {})) as plan, \
                        mock.patch.object(runner, "execute_plan", return_value=[
                            {"name": "synthetic test double", "status": state},
                        ]) as execute:
                    code = runner.main(["--root", str(src), "--base", BASE, "--head", HEAD,
                                        "--suite", "resume", "--log-dir", str(logs)])
                self.assertEqual(code, expected_code)
                report = json.loads(output.getvalue())
                self.assertEqual(report["status"], state)
                self.assertEqual(report, json.loads((logs / "result.json").read_text()))
                self.assertEqual(plan.called, state in {"passed", "failed"})
                self.assertEqual(execute.called, plan.called)

    def test_existing_and_checkout_output_paths_are_not_overwritten(self):
        with tempfile.TemporaryDirectory(prefix="odin3-output-") as d:
            root = Path(d).resolve()
            src = root / "source"
            src.mkdir()
            with self.assertRaises(runner.Blocked):
                runner.fresh_logs(src, "decky", src / "logs")
            known = root / "existing"
            known.mkdir()
            existing = known / "result.json"
            existing.write_text("original")
            with self.assertRaises(FileExistsError):
                runner.fresh_logs(src, "decky", known)
            self.assertEqual(existing.read_text(), "original")


def write_fixture(path, content="fixture"):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    return path


class IndependentEnvironmentTests(unittest.TestCase):
    def decky_plan(self, top):
        root = top / "source"
        source = root / runner.DECKY_SOURCE
        for name in (runner.DECKY + "/Cargo.toml", runner.DECKY + "/Cargo.lock",
                     runner.DECKY + "/test_check.py", runner.DECKY + "/check.py",
                     "vendor/epaint/Cargo.toml"):
            write_fixture(root / name)
        for name in ("build.mjs", "package.json", "host.jsx", "start-host", "bridge.py",
                     "ui/translations.json", "services/bridge.js", "dist/host.js"):
            write_fixture(source / name)
        packages = {}
        for name in runner.DECKY_FRONTEND_PACKAGES:
            rel = "node_modules/" + name
            packages[rel] = {"version": "1.2.3"}
            write_fixture(source / rel / "package.json", json.dumps(packages[rel]))
        write_fixture(source / "package-lock.json", json.dumps({"packages": packages}))
        logs = top / "logs"
        logs.mkdir()
        with mock.patch.object(os, "environ", {**os.environ, "HOST_CHECK_LAUNCHER": "foreign",
                                          "HOST_CHECK_BRIDGE": "foreign",
                                          "HOST_CHECK_JS": "foreign"}):
            steps, env = runner.plan("decky", root, logs, sys.executable)
        native = [step for step in steps
                  if step.name in {"decky-frontend-build", "arm-host-build"}]
        return root, logs, native, env

    def test_decky_uses_fresh_target_frontend_and_preserves_real_exit_failure(self):
        with tempfile.TemporaryDirectory(prefix="odin3-decky-plan-") as d:
            root, logs, (frontend, host), env = self.decky_plan(Path(d).resolve())
            self.assertTrue(all(key not in env for key in
                                ("HOST_CHECK_LAUNCHER", "HOST_CHECK_BRIDGE", "HOST_CHECK_JS")))
            # Exercise actual plan, prep, and child environment. Python stand-ins
            # witness stage arguments without invoking Node, Cargo, or a host.
            fake_frontend = (
                "import os; from pathlib import Path; "
                "assert os.environ['npm_config_offline']=='true'; "
                "assert Path('build.mjs').read_bytes()==b'fixture'; "
                "assert Path('node_modules/@esbuild/linux-arm64/package.json').is_file(); "
                "assert not Path('dist').exists(); Path('dist').mkdir(); "
                "Path('dist/host.js').write_bytes(b'AuroraDecky fresh'); "
                "Path('dist/NOTICE').write_bytes(b'license')"
            )
            fake_host = (
                "import os,sys; from pathlib import Path; "
                "assert Path(os.environ['HOST_CHECK_ROOT'])==Path.cwd(); "
                "assert Path(os.environ['HOST_CHECK_LAUNCHER'])==Path.cwd()/" + repr(runner.DECKY_SOURCE + "/start-host") + "; "
                "assert Path(os.environ['HOST_CHECK_BRIDGE'])==Path.cwd()/" + repr(runner.DECKY_SOURCE + "/bridge.py") + "; "
                "assert Path(os.environ['HOST_CHECK_JS']).read_bytes()==b'AuroraDecky fresh'; "
                "print('error[E0433]: synthetic witness for a separate compile failure'); sys.exit(101)"
            )
            rows = runner.execute_plan([
                replace_step(frontend, argv=[sys.executable, "-I", "-B", "-c", fake_frontend]),
                replace_step(host, argv=[sys.executable, "-I", "-B", "-c", fake_host]),
            ], root, logs, env)
            self.assertEqual([row["status"] for row in rows], ["passed", "failed"])
            self.assertEqual(rows[0]["evidence"]["host_js_bytes"], len(b"AuroraDecky fresh"))
            self.assertEqual(rows[1]["exit_code"], 101)
            self.assertIn("error[E0433]", (logs / "arm-host-build.log").read_text())
            self.assertEqual((root / runner.DECKY_SOURCE / "dist/host.js").read_text(), "fixture")
            self.assertNotIn("HOST_CHECK_JS", env)

    def test_decky_stale_cache_blocks_only_dependent_arm_build(self):
        with tempfile.TemporaryDirectory(prefix="odin3-decky-invalid-") as d:
            root, logs, steps, env = self.decky_plan(Path(d).resolve())
            write_fixture(root / runner.DECKY_SOURCE / "node_modules/react/package.json",
                          '{"version":"different-from-lock"}')
            with mock.patch.object(subprocess, "Popen") as launch:
                rows = runner.execute_plan(steps, root, logs, env)
            launch.assert_not_called()
            self.assertEqual([row["status"] for row in rows], ["failed", "not_run"])
            self.assertIn("differs from lock: react", rows[0]["detail"])
            self.assertEqual(rows[1]["blocked_by"], ["decky-frontend-build"])

    def test_decky_missing_fresh_output_cannot_fall_back_to_checkout(self):
        with tempfile.TemporaryDirectory(prefix="odin3-decky-no-output-") as d:
            top = Path(d).resolve()
            root, _, _, _ = self.decky_plan(top)
            work = top / "empty-frontend"
            work.mkdir()
            with self.assertRaisesRegex(runner.Blocked, "dist/host.js"):
                runner.decky_host_environment(root, work)

    def windows_fixture(self, top):
        root = top / "source"
        scratch = top / "logs with space"
        root.mkdir()
        scratch.mkdir()
        pf = top / "Program Files (x86)"
        system = top / "Windows"
        install = top / "VS Build Tools"
        tools = install / "VC/Tools/MSVC/14.42.99"
        x64 = tools / "bin/Hostx64/x64"
        gnu, sdk, rust = top / "GNU/bin", top / "Windows SDK/bin/x64", top / "Rustup/bin"
        for path in (pf / "Microsoft Visual Studio/Installer/vswhere.exe",
                     system / "System32/cmd.exe", install / "VC/Auxiliary/Build/vcvars64.bat",
                     x64 / "link.exe", x64 / "cl.exe", gnu / "link.exe", rust / "cargo.exe",
                     root / "cargo.exe", sdk / "rc.exe"):
            write_fixture(path)
        raw = os.pathsep.join(("", str(gnu), str(sdk), "relative", str(root)))
        output = "\n".join((
            "Path=" + raw, "VCToolsInstallDir=" + str(tools), "LIB=fixture-lib",
            "INCLUDE=fixture-include", "LIBPATH=fixture-libpath", "NOT_ALLOWED=fake",
        ))
        inherited = {"PROGRAMFILES(X86)": str(pf), "SYSTEMROOT": str(system),
                     "PATH": os.pathsep.join((str(gnu), str(rust))),
                     "RUSTUP_TOOLCHAIN": "stable-x86_64-pc-windows-msvc",
                     runner.MSVC_LINKER: str(gnu / "link.exe")}
        return root, scratch, install, x64, sdk, rust, output, inherited

    def test_windows_uses_installed_x64_linker_sdk_and_rustup_not_gnu_or_source(self):
        with tempfile.TemporaryDirectory(prefix="odin3-msvc-fixture-") as d:
            root, scratch, install, x64, sdk, rust, output, env = self.windows_fixture(Path(d).resolve())
            locator = subprocess.CompletedProcess([], 0, stdout=str(install) + "\r\n")
            setup = subprocess.CompletedProcess([], 0, stdout=output)
            with mock.patch.object(subprocess, "run", side_effect=(locator, setup)) as launch:
                cargo, actual = runner.windows_headless_toolchain(root, scratch, env)
            self.assertEqual(cargo, str(rust / "cargo.exe"))
            self.assertEqual(actual[runner.MSVC_LINKER], str(x64 / "link.exe"))
            paths = actual["PATH"].split(os.pathsep)
            self.assertEqual(paths[0], str(x64))
            self.assertIn(str(sdk), paths)
            self.assertIn(str(rust), paths)
            self.assertNotIn(str(root), paths)
            self.assertNotIn("relative", paths)
            self.assertEqual(actual["LIB"], "fixture-lib")
            self.assertEqual(actual["INCLUDE"], "fixture-include")
            self.assertEqual(actual["RUSTUP_TOOLCHAIN"], env["RUSTUP_TOOLCHAIN"])
            self.assertNotIn("NOT_ALLOWED", actual)
            self.assertEqual(launch.call_args_list[0].args[0][0],
                             str(Path(env["PROGRAMFILES(X86)"]) /
                                 "Microsoft Visual Studio/Installer/vswhere.exe"))
            self.assertEqual(launch.call_args_list[1].kwargs["cwd"], scratch)
            self.assertEqual(launch.call_args_list[1].kwargs["env"]["AURORA_INDEPENDENT_VCVARS"],
                             str(install / "VC/Auxiliary/Build/vcvars64.bat"))
            self.assertEqual(launch.call_args_list[1].kwargs["env"]["VSCMD_SKIP_SENDTELEMETRY"], "1")
            self.assertNotIn("AURORA_INDEPENDENT_VCVARS", actual)

    def test_windows_does_not_fall_back_to_gnu_if_selected_toolset_has_no_link(self):
        with tempfile.TemporaryDirectory(prefix="odin3-msvc-invalid-") as d:
            root, scratch, install, x64, _, _, output, env = self.windows_fixture(Path(d).resolve())
            # Give setup a real-looking different version that has no MSVC linker;
            # GNU link.exe is still present on PATH.
            actual_toolset = str(x64.parent.parent.parent)
            missing = str(x64.parent.parent.parent.with_name("14.00.00"))
            result = (subprocess.CompletedProcess([], 0, stdout=str(install)),
                      subprocess.CompletedProcess([], 0, stdout=output.replace(actual_toolset, missing)))
            with mock.patch.object(subprocess, "run", side_effect=result):
                with self.assertRaisesRegex(runner.Blocked, "link.exe"):
                    runner.windows_headless_toolchain(root, scratch, env)


if __name__ == "__main__":
    unittest.main()
