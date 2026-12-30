"""Offline tests for the independent runner; never invoke Cargo or a real suite."""
import contextlib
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
        with mock.patch.dict(os.environ, {
            "GH_TOKEN": "synthetic-token", "AURORA_HEADLESS_SETTINGS_STATE_FILE": "real-user.json",
            "DBUS_SESSION_BUS_ADDRESS": "fake-live", "CARGO_NET_OFFLINE": "false",
            "ODIN3_DECKY_CHECK_TARGET_DIR": "foreign", "RUSTFLAGS": "foreign", "PATH": "compiler",
        }, clear=True):
            env = runner.child_environment(Path("scratch"))
        for key in ("GH_TOKEN", "AURORA_HEADLESS_SETTINGS_STATE_FILE", "DBUS_SESSION_BUS_ADDRESS",
                    "ODIN3_DECKY_CHECK_TARGET_DIR", "RUSTFLAGS"):
            self.assertNotIn(key, env)
        self.assertEqual(env["CARGO_NET_OFFLINE"], "true")
        self.assertEqual(env["TMP"], "scratch")
        self.assertEqual(env["PATH"], "compiler")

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

    def test_controls_are_not_the_tested_checkout(self):
        with mock.patch.object(subprocess, "run") as git, self.assertRaisesRegex(
            runner.Blocked, "control checkout"
        ):
            runner.validate_source(Path(runner.__file__).resolve().parent.parent, BASE, HEAD)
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
                planned[suite] = runner.plan(suite, root, logs, "native-python")
            decky, decky_env = planned["decky"]
            self.assertEqual(decky[1].argv[-2:], [runner.DECKY + "/check.py", "--local-only"])
            self.assertEqual(decky[2].argv[-2:], ["--bin", "odin3-host-check"])
            self.assertIn(runner.ARM_TARGET, decky[2].argv)
            self.assertEqual(decky_env["HOST_CHECK_ROOT"], str(root))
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
                with mock.patch.dict(os.environ, env, clear=True), contextlib.redirect_stdout(output), \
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


if __name__ == "__main__":
    unittest.main()
