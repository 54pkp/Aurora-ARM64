"""Test the offline build driver with inert bytes. No child process is launched."""

import json
import os
import runpy
import shutil
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

driver = runpy.run_path(str(Path(__file__).with_name("check.py")))
Invalid = driver["Prerequisite"]
BIN = driver["BIN"]
TARGET = driver["TARGET"]


def input_reload_receipt():
    def load(phase, writes, revoked, **extra):
        return dict(phase=phase, id=1, writes=writes, revoked=revoked, dismounted=True,
                    wire=dict(connections=1, inventories=1, disabled_checks=1, calls=0,
                              acknowledgements=2, emitted=0, closed=True), **extra)
    return dict(case="input_reload", dismounted=True, loads=[
        load("retired", 0, 1), load("reopened", 1, None, stale_rejected=True, replay_ignored=True)
    ])


class PreflightTests(unittest.TestCase):
    def test_input_reload_needs_two_complete_distinct_generations(self):
        verify = driver["verify_input_reload"]
        case = input_reload_receipt()
        verify(case)
        retired, reopened = case["loads"]
        for node, change in (
            (case, {"loads": [retired]}), (case, {"loads": [retired, retired]}),
            (case, {"loads": [reopened, retired]}), (retired, {"revoked": None}),
            (retired, {"revoked": True}), (retired, {"writes": 1}),
            (retired, {"dismounted": False}), (reopened, {"id": 2}),
            (reopened, {"id": True}), (retired, {"id": 2}),
            (reopened, {"revoked": 1}), (reopened, {"writes": 2}), (reopened, {"writes": True}),
            (reopened, {"stale_rejected": 1}), (reopened, {"replay_ignored": False}),
            (reopened, {"dismounted": 1}), (retired["wire"], {"connections": 2}),
            (reopened["wire"], {"calls": 1}), (reopened["wire"], {"closed": 1}),
        ):
            with self.subTest(change=change), patch.dict(node, change), self.assertRaises(ValueError):
                verify(case)
        del reopened["revoked"]  # absent is not the confirmed null receipt
        with self.assertRaises(ValueError):
            verify(case)

    def test_input_reload_failure_preserves_only_fixed_phase(self):
        result = SimpleNamespace(stdout=b'{"failure":"input request missing"}', returncode=1,
            stderr=b"running-case=input_reload\ninput-load=retired\ninput-load=reopened\ninput-load=private\n")
        self.assertEqual(driver["failed_case"](result), dict(status="failed", stage="input_reload",
                         failure="input request missing", code=1, input_load="reopened"))

    def test_exit_and_all_markers_required(self):
        verify = driver["verify_namespace"]
        ok = b"python\ngi\ngtk\nwebkit\n"
        verify(SimpleNamespace(stdout=ok, stderr=b"", returncode=0))
        for code, out, err, message in (
            (1, b"", b"Creating new namespace failed", "private namespace"),
            (1, b"", b"Operation not permitted", "permission denied"),
            (1, b"", b"execvp: No such file or directory", "runtime file"),
            (1, b"", b"exit", "interpreter"),
            (1, b"python\n", b"", "Python GI"),
            (1, b"python\ngi\n", b"", "GTK4"),
            (1, b"python\ngi\ngtk\n", b"", "WebKit 6.0"),
            (1, ok, b"", "unexpected"),
            (0, b"bad marker", b"", "unexpected"),
        ):
            with self.subTest(code=code, out=out, message=message):
                with self.assertRaisesRegex(Invalid, message) as failure:
                    verify(SimpleNamespace(stdout=out, stderr=err + b" private data", returncode=code))
                self.assertNotIn("private data", str(failure.exception))


    def test_failed_case_keeps_only_known_fixture_labels(self):
        result = SimpleNamespace(
            stdout=b'{"failure":"controller watchdog","extra":"private"}',
            stderr=b"private\nrunning-case=pending_shutdown\nrunning-case=deny_then_allow\n",
            returncode=1,
        )
        self.assertEqual(driver["failed_case"](result), {
            "status": "failed", "stage": "deny_then_allow", "failure": "controller watchdog", "code": 1,
        })
        for out in (b'invalid private', b'{"failure":"private"}', b'{"failure":["private"]}'):
            result.stdout = out
            self.assertNotIn("private", str(driver["failed_case"](result)))

    def test_replay_diagnostics_belong_to_last_case_only(self):
        result = SimpleNamespace(stdout=b'{"failure":"renderer or disposal"}', returncode=1,
            stderr=(b"running-case=replayed_service\nreplay-calls=8\ncancel-frame-ms=322\n"
                    b"running-case=replayed_call\nfirst-review-ms=15810\ncontroller-ms=16789\n"
                    b"renderer status: Some(Err(Exited))\n"))
        old = driver["failed_case"](result)
        self.assertEqual(old, dict(status="failed", stage="replayed_call", failure="renderer or disposal",
                                  renderer="Some(Err(Exited))", code=1,
                                  **{"controller-ms": 16789, "first-review-ms": 15810}))
        result.stderr += (b"replay-runtime=renderer\nreplay-control=ok\nreplay-queued-ms=15\n"
                          b"replay-calls=0\nreplay-services=0\nreplay-acks=2\n"
                          b"cancel-ms=999\nreplay-calls=private\nreplay-runtime=private\n")
        self.assertEqual(driver["failed_case"](result), {**old, "replay-runtime": "renderer",
            "replay-control": "ok", "replay-queued-ms": 15, "replay-calls": 0,
            "replay-services": 0, "replay-acks": 2})

    def test_only_current_fixed_bridge_exit_is_reported(self):
        for code, label in [(72, "bridge-no-receipt"), (73, "bridge-invalid-receipt"),
                            (74, "bridge-webkit-terminated"), (75, "bridge-dispose-failed"),
                            (0, None), (1, None), ("74 private", None)]:
            proc = SimpleNamespace(stdout=b'{"failure":"renderer or disposal"}', returncode=1,
                stderr=(b"running-case=deny_then_allow\nbridge-exit=73\nrunning-case=replayed_call\n"
                        + f"bridge-exit={code}\n".encode()))
            self.assertEqual(driver["failed_case"](proc).get("bridge"), label)

    def test_bridge_exit_is_retained_on_parallel_loader_failure(self):
        for failure in ("failed wire accounting", "renderer or disposal"):
            proc = SimpleNamespace(stdout=json.dumps({"failure": failure}).encode(), returncode=1,
                stderr=(b"running-case=replayed_service\nbridge-exit=72\n"
                        b"renderer status: Some(Err(Bridge(72)))\n"))
            result = driver["failed_case"](proc)
            self.assertEqual(result["bridge"], "bridge-no-receipt")
            if failure == "renderer or disposal":
                self.assertEqual(result["renderer"], "Some(Err(Bridge(72)))")
            proc.stderr += b"bridge-exit=75\n"
            self.assertNotIn("bridge", driver["failed_case"](proc))

    def test_expired_review_does_not_report_a_queued_replay(self):
        result = SimpleNamespace(stdout=b'{"failure":"replay review expired"}', returncode=1,
            stderr=(b"running-case=replayed_service\nreplay-control=replay review expired\n"
                    b"replay-queued-ms=-1\nreplay-acks=99999999\n"))
        self.assertEqual(driver["failed_case"](result), {
            "status": "failed", "stage": "replayed_service", "failure": "replay review expired",
            "code": 1, "replay-control": "replay review expired",
        })

    def test_cancel_timing_is_scoped_and_never_includes_raw_messages(self):
        result = SimpleNamespace(
            stdout=b'{"failure":"renderer or disposal"}', returncode=1,
            stderr=(b"running-case=replayed_service\ncancel-frame-ms=999\n"
                    b"running-case=watchdog_cancel\nfirst-review-ms=37742\n"
                    b"cancel-ms=37800\ncancel-frame-ms=private\ncancel-back-ms=12345678\n"
                    b"renderer status: Some(Err(Exited))\ncontroller-ms=39759\n"),
        )
        self.assertEqual(driver["failed_case"](result), {
            "status": "failed", "stage": "watchdog_cancel", "failure": "renderer or disposal",
            "code": 1, "renderer": "Some(Err(Exited))", "first-review-ms": 37742,
            "cancel-ms": 37800, "controller-ms": 39759,
        })


class DriverTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.repo = Path(tmp.name).resolve()
        self.source = self.repo / "packaging/odin3/decky"
        self.host = self.repo / "dist/Aurora/libexec/decky"
        self.out = self.repo / "synthetic"
        self.args = SimpleNamespace(host=self.host, out=self.out)
        self.host.mkdir(parents=True)
        (self.source / "dist").mkdir(parents=True)
        self.payload = {
            "start-host": b"--unshare-all --clearenv --die-with-parent",
            "bridge.py": b"synthetic bridge",
            "host.js": b"AuroraDecky fixture",
            "NOTICE": b"synthetic notice",
        }
        for name, data in self.payload.items():
            folder = (
                self.source / "dist" if name in ("host.js", "NOTICE") else self.source
            )
            (folder / name).write_bytes(data)
            (self.host / name).write_bytes(data)

    def test_packaged_and_local_frontend_must_agree(self):
        get = driver["roots"]
        self.assertEqual(
            get(self.repo, self.args, self.source / "dist")[1], self.payload
        )
        local = SimpleNamespace(host=None, out=self.out)
        self.assertEqual(get(self.repo, local, self.source / "dist")[1], self.payload)
        extra = self.host / "extra"
        extra.write_bytes(b"not shipped")
        with self.assertRaises(Invalid):
            get(self.repo, self.args, self.source / "dist")
        extra.unlink()
        for name, data in self.payload.items():
            item = self.host / name
            item.write_bytes(data + b" stale")
            with self.subTest(name=name), self.assertRaises(Invalid):
                get(self.repo, self.args, self.source / "dist")
            item.write_bytes(data)
        (self.source / "dist/host.js").unlink()
        with self.assertRaises(Invalid):
            get(self.repo, self.args, self.source / "dist")

    def test_rebuild_is_private_and_refuses_mismatched_node_modules(self):
        for directory in ("ui", "services"):
            (self.source / directory).mkdir()
        (self.source / "ui/focus.js").write_bytes(b"fresh source")
        locale = b'{"zh-CN":{"Back":"return"}}'
        (self.source / "ui/translations.json").write_bytes(locale)
        (self.source / "ui/local-settings.json").write_bytes(b"{}")
        (self.source / "services/translations.json").write_bytes(b"{}")
        (self.source / "build.mjs").write_bytes(b"synthetic frontend builder")
        lock = {}
        for name in (
            "esbuild",
            "react",
            "react-dom",
            "scheduler",
            "@esbuild/linux-arm64",
        ):
            rel = "node_modules/" + name
            lock[rel] = {"version": "1.0.0"}
            package = self.source / rel
            package.mkdir(parents=True)
            (package / "package.json").write_text(json.dumps(lock[rel]))
        (self.source / "package-lock.json").write_text(json.dumps({"packages": lock}))
        self.out.mkdir()
        with (
            patch.object(shutil, "which", return_value="node"),
            patch.object(subprocess, "run") as run,
        ):
            dest = driver["frontend"](self.repo, self.out)
            self.assertEqual(dest, self.out / "dist")
            self.assertFalse(dest.exists())
            self.assertEqual((self.out / "ui/focus.js").read_bytes(), b"fresh source")
            self.assertEqual((self.out / "ui/translations.json").read_bytes(), locale)
            self.assertFalse((self.out / "ui/local-settings.json").exists())
            self.assertFalse((self.out / "services/translations.json").exists())
            self.assertEqual(
                (self.source / "dist/host.js").read_bytes(), self.payload["host.js"]
            )
            self.assertEqual(run.call_args.args[0], ["node", "build.mjs"])
            self.assertEqual(run.call_args.kwargs["cwd"], self.out)
            self.assertEqual(run.call_args.kwargs["env"]["npm_config_offline"], "true")
            (self.source / "node_modules/esbuild/package.json").write_bytes(
                b'{"version":"2"}'
            )
            with self.assertRaises(Invalid):
                driver["frontend"](self.repo, self.repo / "different")
            self.assertEqual(run.call_count, 1)

    def test_protect_sources_artifacts_and_existing_directories(self):
        for name in ("apps/out", "tools/out", "dist/test", "packaging/test", "dist"):
            self.args.out = self.repo / name
            with self.subTest(name=name), self.assertRaises(Invalid):
                driver["roots"](self.repo, self.args, self.source / "dist")

    def test_reject_non_file_empty_and_oversize_content(self):
        for item in (self.host, self.out):
            with self.assertRaises(Invalid):
                driver["regular"](item)
        self.out.write_bytes(b"")
        with self.assertRaises(Invalid):
            driver["regular"](self.out)
        self.out.write_bytes(b"123")
        with self.assertRaises(Invalid):
            driver["regular"](self.out, limit=2)

    def test_cargo_cache_is_separate_and_local_mode_cannot_stage_or_build_for_arm(self):
        location = driver["build_directory"]
        target = self.repo / "target"
        with patch.dict(os.environ, {"CARGO_TARGET_DIR": str(target)}):
            key = "ODIN3_DECKY_CHECK_TARGET_DIR"
            os.environ.pop(key, None)
            expected = target / "odin-decky-check-build"
            self.assertEqual(location(self.repo), expected)
            wire_receipts = "\n".join(
                json.dumps(
                    {
                        "case": case,
                        "wire": {
                            "connections": 1,
                            "inventories": 1 + calls,
                            "disabled_checks": 1 + calls,
                            "calls": calls,
                            "acknowledgements": 2 + 3 * calls,
                            "emitted": 2 * calls,
                            "closed": True,
                        },
                    }
                )
                for calls, case in enumerate(
                    ("wire_only_rejected", "wire_only_approved")
                )
            ).encode()
            with patch.object(
                subprocess,
                "run",
                side_effect=[
                    SimpleNamespace(stdout=None),
                    SimpleNamespace(stdout=wire_receipts),
                ],
            ) as run:
                driver["build"](self.repo)
            self.assertEqual(run.call_count, 2)
            self.assertEqual(run.call_args_list[1].kwargs["stdout"], subprocess.PIPE)
            for step, arg in zip(run.call_args_list, ("test", "run")):
                argv = step.args[0]
                self.assertIn(arg, argv)
                self.assertTrue({"--locked", "--offline"} <= set(argv))
                self.assertNotIn("--target", argv)
                self.assertEqual(step.kwargs["env"]["CARGO_TARGET_DIR"], str(expected))
            for denied in (
                self.repo,
                target,
                target / "release",
                target / TARGET / "debug",
            ):
                os.environ[key] = str(denied)
                with self.assertRaises(Invalid):
                    location(self.repo)

    def test_wrong_architecture_or_live_loader_marker_fails(self):
        header = b"\x7fELF\x02\x01" + bytes(12)
        arm = header + (183).to_bytes(2, "little")
        driver["verify_elf"](arm)
        for data in (
            header + b"\x3e\x00",
            arm + b"/auth/token",
            arm + b"127.0.0.1:1337",
        ):
            with self.assertRaises(Invalid):
                driver["verify_elf"](data)

    def test_archive_is_deterministic_and_rejects_changed_inputs(self):
        stage = driver["stage"]
        with self.assertRaises(Invalid):
            stage(b"missing fixture", self.payload, self.out)
        self.assertFalse(self.out.exists())
        exe = (driver["HERE"] / "start-host").read_bytes() + b"".join(
            self.payload.values()
        )
        one, first = stage(exe, self.payload, self.out)
        _, second = stage(
            exe, dict(reversed(self.payload.items())), self.repo / "alternate"
        )
        self.assertEqual(first, second)
        with tarfile.open(self.out / (BIN + ".tar.gz")) as archive:
            self.assertEqual(len(archive.getmembers()), 7)
            for entry in archive:
                self.assertTrue(entry.isfile())
                self.assertEqual(
                    archive.extractfile(entry).read(), (one / entry.name).read_bytes()
                )
                self.assertEqual(entry.mtime, 0)
                expected = (
                    0o755
                    if entry.name == BIN or entry.name.endswith("/start-host")
                    else 0o644
                )
                self.assertEqual(entry.mode, expected)

    def test_reports_cannot_pass_by_count_alone(self):
        verify = driver["verify_result"]

        def idle(name, **kwargs):
            return dict(
                case=name,
                dismounted=True,
                pending_revoked=True,
                wire={
                    "connections": 1,
                    "inventories": 1,
                    "disabled_checks": 1,
                    "calls": 0,
                    "acknowledgements": 2,
                    "emitted": 0,
                    "closed": True,
                },
                **kwargs,
            )

        good = {
            "case": "deny_then_allow",
            "dismounted": True,
            "approved": 1,
            "rejected": 1,
            "reopened_id_isolated": True,
            "replays_ignored": 2,
            "back": True,
            "frame": {"size": [480, 256], "label": "确认回执事件"},
            "wire": {
                "connections": 1,
                "inventories": 2,
                "disabled_checks": 2,
                "calls": 1,
                "acknowledgements": 5,
                "emitted": 2,
                "closed": True,
            },
        }
        cases = [
            idle("pending_shutdown"),
            good,
            idle("replayed_call", rejected_duplicate="call"),
            idle("replayed_service", rejected_duplicate="service"),
            idle("watchdog_cancel", watchdog=True, back=True,
                 cancel_frame={"size": [480, 256], "cancelled": True}),
            input_reload_receipt(),
        ]
        with self.assertRaisesRegex(ValueError, "missing service replay frame"):
            verify({"passed": True, "cases": cases})
        cases[3]["pending_frame"] = {"pending": True, "size": [480, 256]}
        verify({"passed": True, "cases": cases})
        for broken in ([], [{}] * 6, cases[:5], cases[::-1]):
            with self.assertRaises(ValueError):
                verify({"passed": True, "cases": broken})
        for node, change in [
            (good, {"back": False}),
            (good["wire"], {"acknowledgements": 4}),
            (good["wire"], {"connections": True}),
            (cases[5], {"loads": cases[5]["loads"][:1]}),
            (cases[2], {"pending_revoked": False}),
            (cases[2], {"pending_frame": cases[3]["pending_frame"]}),
            (cases[3]["pending_frame"], {"pending": 1}),
            (cases[3]["pending_frame"], {"size": [480, 255]}),
            (cases[2], {"rejected_duplicate": "service"}),
            (cases[3]["wire"], {"calls": 1}),
            (cases[0]["wire"], {"calls": 1}),
            (cases[3], {"dismounted": False}),
            (cases[4], {"watchdog": False}),
            (cases[4], {"cancel_frame": None}),
            (cases[4]["cancel_frame"], {"size": [480, 255]}),
            (cases[4]["cancel_frame"], {"cancelled": 1}),
            (cases[4]["wire"], {"calls": 1}),
            (good["frame"], {"label": "�"}),
        ]:
            with patch.dict(node, change), self.assertRaises(ValueError):
                verify({"passed": True, "cases": cases})


if __name__ == "__main__":
    unittest.main()
