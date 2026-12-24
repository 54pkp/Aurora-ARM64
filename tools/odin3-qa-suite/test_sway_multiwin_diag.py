"""Comprehensive offline unit & AST/regex static safety tests for sway_multiwin_diag.py."""

import ast
import contextlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import unittest
from unittest import mock

import sway_multiwin_diag as diag

DIAG_SOURCE_PATH = Path(__file__).resolve().parent / "sway_multiwin_diag.py"


class _FakeProcReader:
    """In-memory `/proc` double for deterministic cross-platform testing."""

    def __init__(self, sway_pid=61791, sway_starttime=668271, boot_id="boot-odin3-test"):
        self.sway_pid = sway_pid
        self.sway_starttime = sway_starttime
        self.boot_id = boot_id
        self.alive_samples = {}  # pid -> {"ppid": int, "comm": str, "env": dict}
        self.sway_env = {
            "WLR_RENDERER": "vulkan",
            "WLR_DRM_NO_MODIFIERS": "0",
            "WLR_ODIN_SCANOUT_ROTATION": "1",
            "WAYLAND_DISPLAY": "wayland-1",
            "SWAYSOCK": f"/run/user/1000/sway-ipc.1000.{sway_pid}.sock",
            "XDG_RUNTIME_DIR": "/run/user/1000",
        }
        self.sway_exe = "/var/home/armada/Applications/.aurora-qa-fast/Aurora-Linux-aarch64/libexec/sway-rotation/sway"
        self.sway_libs = [
            "/var/home/armada/Applications/.aurora-qa-fast/Aurora-Linux-aarch64/libexec/sway-rotation/libwlroots-0.20.so"
        ]

    def current_uid(self):
        return 1000

    def read_boot_id(self):
        return self.boot_id

    def list_pids(self):
        return sorted([self.sway_pid] + list(self.alive_samples.keys()))

    def read_uid(self, pid):
        return 1000

    def read_stat(self, pid):
        if pid == self.sway_pid:
            return {
                "pid": self.sway_pid,
                "comm": "sway",
                "state": "S",
                "ppid": 1,
                "pgrp": self.sway_pid,
                "session": self.sway_pid,
                "starttime": self.sway_starttime,
            }
        info = self.alive_samples.get(pid)
        if info is None:
            return None
        return {
            "pid": pid,
            "comm": info.get("comm", "sample_app"),
            "state": "S",
            "ppid": info.get("ppid", os.getpid()),
            "pgrp": info.get("pgrp", pid),
            "session": pid,
            "starttime": 900000 + pid,
        }

    def read_exe(self, pid):
        if pid == self.sway_pid:
            return self.sway_exe
        if pid in self.alive_samples:
            return "/usr/local/bin/sample_multiwin"
        return None

    def read_cmdline(self, pid):
        if pid == self.sway_pid:
            return [self.sway_exe, "-c", "/run/user/1000/sway.conf"]
        if pid in self.alive_samples:
            return ["/usr/local/bin/sample_multiwin"]
        return []

    def read_environ(self, pid):
        if pid == self.sway_pid:
            return dict(self.sway_env)
        info = self.alive_samples.get(pid)
        return dict(info["env"]) if info else {}

    def read_mapped_libs(self, pid, substrings=("libwlroots",)):
        if pid == self.sway_pid:
            return list(self.sway_libs)
        return []

    def list_runtime_sockets(self, runtime_dir):
        return [
            f"{runtime_dir}/sway-ipc.1000.{self.sway_pid}.sock",
            f"{runtime_dir}/wayland-1",
        ]


class StaticSafetyAuditTests(unittest.TestCase):
    def test_ast_zero_unlink_remove_rmtree_and_tmp_write_confinement(self):
        source = DIAG_SOURCE_PATH.read_text(encoding="utf-8")
        result = diag.static_safety_audit(source)
        self.assertTrue(result["ok"], f"static_safety_audit failed: {result['violations']}")
        self.assertEqual(result["violations"], [])

        # Independent AST verification confirming 0 calls/attrs to deletion APIs anywhere.
        tree = ast.parse(source)
        forbidden = {"unlink", "remove", "rmtree", "rmdir", "removedirs", "send2trash"}
        found_attrs = []
        found_calls = []
        for node in ast.walk(tree):
            if isinstance(node, ast.Attribute) and node.attr in forbidden:
                found_attrs.append((node.lineno, node.attr))
            if isinstance(node, ast.Call):
                fn = node.func
                name = fn.id if isinstance(fn, ast.Name) else (fn.attr if isinstance(fn, ast.Attribute) else "")
                if name in forbidden:
                    found_calls.append((node.lineno, name))
        self.assertEqual(found_attrs, [])
        self.assertEqual(found_calls, [])

    def test_regex_zero_non_tmp_deletions_and_zero_hardcoded_games(self):
        source = DIAG_SOURCE_PATH.read_text(encoding="utf-8")
        forbidden_patterns = (
            r"\bos\s*\.\s*(?:unlink|remove|rmdir|removedirs|system|popen)\b",
            r"\bshutil\s*\.\s*(?:rmtree|move|copy|copy2|copyfile|copytree)\b",
            r"\.\s*(?:unlink|rmtree|rmdir|removedirs)\s*\(",
            r"shell\s*=\s*True",
            r"\bpeanuts\b",
            r"\bpeanuts_?native\b",
            r"\bmegabonk\b",
            r"\bstardew\b",
            r"\bhollow\s*knight\b",
            r"\bceleste\b",
            r"steamapps/common/[A-Za-z0-9]",
            r"\bappid\s*[:=]\s*\d{4,}",
        )
        for pat in forbidden_patterns:
            with self.subTest(pattern=pat):
                self.assertIsNone(re.search(pat, source, re.I), f"forbidden pattern matched: {pat}")

    def test_static_audit_detects_synthetic_unsafe_code(self):
        malicious_snippets = {
            "os_unlink": 'import os\nos.unlink("/var/home/armada/save.dat")\n',
            "os_remove": 'import os\nos.remove("/var/home/armada/Applications/x")\n',
            "shutil_rmtree": 'import shutil\nshutil.rmtree("/var/home/armada/Applications/foo")\n',
            "from_shutil_rmtree": 'from shutil import rmtree\nrmtree("/tmp/x")\n',
            "path_unlink": 'from pathlib import Path\nPath("/var/home/armada/a").unlink()\n',
            "write_open_outside_sink": 'open("/var/home/armada/bad.txt", "w")\n',
            "makedirs_outside_sink": 'import os\nos.makedirs("/var/home/armada/dir", exist_ok=True)\n',
            "path_write_text_outside_sink": 'from pathlib import Path\nPath("/var/home/armada/a").write_text("x")\n',
            "subprocess_rm": 'import subprocess\nsubprocess.run(["rm", "-rf", "/var/home/armada/a"])\n',
            "shell_true": 'import subprocess\nsubprocess.run("echo hi", shell=True)\n',
            "os_kill_sway": 'import os\nos.kill(61791, 9)\n',
            "os_killpg_elsewhere": 'import os\ndef rogue():\n    os.killpg(61791, 9)\n',
            "hardcoded_steamapps": 'PATH = "/var/home/armada/.local/share/Steam/steamapps/common/DemoGame"\n',
        }
        for label, snippet in malicious_snippets.items():
            with self.subTest(label=label):
                res = diag.static_safety_audit(snippet)
                self.assertFalse(res["ok"], f"audit failed to catch {label}")
                self.assertTrue(res["violations"])


class OutputConfinementAndSwaySafetyTests(unittest.TestCase):
    def test_tmp_output_dir_confinement_accepts_valid_and_rejects_unsafe(self):
        good = diag.make_default_output_dir(suffix="ab12")
        self.assertTrue(good.startswith("/tmp/agy-sway-multiwin-diag-"))
        self.assertEqual(str(diag.validate_tmp_output_dir(good, check_real_fs=False)), good)

        bad_paths = (
            "",
            "/tmp",
            "/tmp/",
            "/tmp/other-dir",
            "/tmp/agy-sway-multiwin-diag-ok/nested",
            "/tmp/agy-sway-multiwin-diag-ok/../../var/home/armada/Applications",
            "/var/home/armada/Applications/diag",
            "/var/home/armada/agy-sway-multiwin-diag-1",
            "/home/armada/agy-sway-multiwin-diag-1",
            "/etc/agy-sway-multiwin-diag-1",
            "relative/agy-sway-multiwin-diag-1",
            "/tmp\\agy-sway-multiwin-diag-1",
            "/tmp/agy-sway-multiwin-diag-bad\x00name",
        )
        for bad in bad_paths:
            with self.subTest(path=bad):
                with self.assertRaises(diag.SafetyError):
                    diag.validate_tmp_output_dir(bad, check_real_fs=False)

        sink = diag._MemoryOutputDir("/tmp/agy-sway-multiwin-diag-unit-01")
        for bad_name in ("../escape.json", "sub/file.png", "", ".hidden", "bad name.png"):
            with self.subTest(filename=bad_name):
                with self.assertRaises(diag.SafetyError):
                    sink.safe_file_path(bad_name)

    def test_terminate_spawned_sample_refuses_sway_pid_and_unsafe_pids(self):
        sway = {"pid": 61791, "pgrp": 61791}
        for bad_pid in (61791, 1, 0, -5, os.getpid()):
            with self.subTest(pid=bad_pid):
                proc = mock.Mock(pid=bad_pid)
                proc.poll.return_value = None
                with self.assertRaises(diag.SafetyError):
                    diag.terminate_spawned_sample(proc, sway)
                proc.terminate.assert_not_called()
                proc.kill.assert_not_called()

    def test_sway_client_refuses_destructive_commands(self):
        run_mock = mock.Mock()
        client = diag.SwayClient(
            {"name": "swaymsg", "path": "/usr/bin/swaymsg", "extra_lib_dirs": []},
            {"PATH": "/usr/bin"},
            swaysock="/run/user/1000/sway-ipc.1000.61791.sock",
            run_fn=run_mock,
        )
        for bad_cmd in ("exit", "[con_id=10] kill", "reload", "KILL"):
            with self.subTest(cmd=bad_cmd):
                with self.assertRaises(diag.SafetyError):
                    client.run_safe_command(bad_cmd)
        run_mock.assert_not_called()

    def test_posix_terminate_never_signals_sway_process_group(self):
        sway = {"pid": 61791, "pgrp": 61791}
        killpg_mock = mock.Mock()
        proc = mock.Mock(pid=72001)
        proc.poll.return_value = None
        proc.wait.return_value = 0

        # If child somehow shared Sway's pgrp, refuse killpg and only terminate child handle.
        with mock.patch.object(diag.os, "name", "posix"):
            res = diag.terminate_spawned_sample(
                proc,
                sway,
                grace_sec=0.5,
                getpgid_fn=lambda p: 61791 if p == 72001 else 100,
                killpg_fn=killpg_mock,
            )
        killpg_mock.assert_not_called()
        proc.terminate.assert_called_once()
        self.assertFalse(res["pgid"])

        # Isolated session group (child_pgid == child_pid != sway_pgrp) uses killpg safely.
        proc2 = mock.Mock(pid=72002)
        proc2.poll.return_value = None
        proc2.wait.return_value = 0
        with mock.patch.object(diag.os, "name", "posix"):
            res2 = diag.terminate_spawned_sample(
                proc2,
                sway,
                grace_sec=0.5,
                getpgid_fn=lambda p: 72002 if p == 72002 else 100,
                killpg_fn=killpg_mock,
            )
        killpg_mock.assert_called_once_with(72002, diag.signal.SIGTERM)
        self.assertTrue(res2["pgid"])

    def test_sway_continuity_detects_sway_restart_or_boot_change(self):
        reader = _FakeProcReader(sway_pid=61791, sway_starttime=668271, boot_id="boot-A")
        before = diag.discover_live_sway(reader, {})
        self.assertIsNotNone(before)
        self.assertEqual(before["pid"], 61791)
        self.assertTrue(diag.verify_sway_continuity(reader, before, "boot-A")["sway_alive_and_unchanged"])

        reader.sway_starttime = 999999
        self.assertFalse(diag.verify_sway_continuity(reader, before, "boot-A")["sway_alive_and_unchanged"])

        reader.sway_starttime = 668271
        reader.boot_id = "boot-B"
        self.assertFalse(diag.verify_sway_continuity(reader, before, "boot-A")["sway_alive_and_unchanged"])

    def test_grim_client_falls_back_when_named_output_fails(self):
        valid_png = diag.make_synthetic_png(1920, 1080)
        calls = []

        def fake_run(cmd, **kwargs):
            calls.append(cmd)
            if "-o" in cmd:
                return subprocess.CompletedProcess(cmd, 1, b"", b"unknown output")
            return subprocess.CompletedProcess(cmd, 0, valid_png, b"")

        sink = diag._MemoryOutputDir("/tmp/agy-sway-multiwin-diag-grim-01")
        client = diag.GrimClient(
            {"name": "grim", "path": "/usr/bin/grim", "extra_lib_dirs": []},
            {},
            wayland_display="wayland-1",
            run_fn=fake_run,
        )
        res = client.capture_to(sink, "fallback.png", "DSI-1")
        self.assertTrue(res["ok"])
        self.assertFalse(res["used_output_flag"])
        self.assertEqual(res["width"], 1920)
        self.assertEqual(res["height"], 1080)
        self.assertEqual(len(calls), 2)


class BinaryDiscoveryAndRc127FixTests(unittest.TestCase):
    def test_swaymsg_discovery_exact_priority_order_without_path(self):
        c0 = "/usr/bin/swaymsg"
        c1 = "/var/home/armada/Applications/.aurora-qa-fast/Aurora-Linux-aarch64/libexec/sway-rotation/swaymsg"
        c2 = "/var/home/armada/Applications/Aurora/libexec/sway-rotation/swaymsg"
        self.assertEqual(diag.SWAYMSG_CANDIDATES[:3], (c0, c1, c2))

        # Priority 1: /usr/bin/swaymsg wins when all exist.
        r0 = diag.discover_tool(
            "swaymsg",
            diag.SWAYMSG_CANDIDATES,
            path_env="",
            exists_exec_fn=lambda p: p in (c0, c1, c2),
            which_fn=lambda *a, **k: None,
            is_dir_fn=lambda d: True,
        )
        self.assertEqual(r0["path"], c0)
        self.assertEqual(r0["extra_lib_dirs"], [])

        # Priority 2: .aurora-qa-fast sway-rotation/swaymsg wins when /usr/bin/swaymsg absent.
        r1 = diag.discover_tool(
            "swaymsg",
            diag.SWAYMSG_CANDIDATES,
            path_env="",
            exists_exec_fn=lambda p: p in (c1, c2),
            which_fn=lambda *a, **k: None,
            is_dir_fn=lambda d: d.endswith("sway-rotation"),
        )
        self.assertEqual(r1["path"], c1)
        self.assertEqual(
            r1["extra_lib_dirs"],
            ["/var/home/armada/Applications/.aurora-qa-fast/Aurora-Linux-aarch64/libexec/sway-rotation"],
        )

        # Priority 3: formal Aurora sway-rotation/swaymsg wins when first two absent.
        r2 = diag.discover_tool(
            "swaymsg",
            diag.SWAYMSG_CANDIDATES,
            path_env="",
            exists_exec_fn=lambda p: p == c2,
            which_fn=lambda *a, **k: None,
            is_dir_fn=lambda d: d.endswith("sway-rotation"),
        )
        self.assertEqual(r2["path"], c2)
        env = diag.build_tool_env({"LD_LIBRARY_PATH": "/usr/lib64"}, r2, swaysock="/run/user/1000/sway.sock")
        self.assertTrue(env["LD_LIBRARY_PATH"].startswith("/var/home/armada/Applications/Aurora/libexec/sway-rotation:"))
        self.assertEqual(env["SWAYSOCK"], "/run/user/1000/sway.sock")

    def test_grim_discovery_includes_staging_f44_and_lib64(self):
        staged = "/var/home/armada/Applications/.aurora-staging-grim-f44/usr/bin/grim"
        self.assertIn(staged, diag.GRIM_CANDIDATES)

        res = diag.discover_tool(
            "grim",
            diag.GRIM_CANDIDATES,
            path_env="",
            exists_exec_fn=lambda p: p == staged,
            which_fn=lambda *a, **k: None,
            is_dir_fn=lambda d: d == "/var/home/armada/Applications/.aurora-staging-grim-f44/usr/lib64",
        )
        self.assertEqual(res["path"], staged)
        self.assertEqual(
            res["extra_lib_dirs"],
            ["/var/home/armada/Applications/.aurora-staging-grim-f44/usr/lib64"],
        )

    def test_missing_swaymsg_or_grim_fails_cleanly_with_zero_side_effects(self):
        qa_swaymsg = diag.SWAYMSG_CANDIDATES[1]
        staged_grim = diag.GRIM_CANDIDATES[1]

        for label, avail in (
            ("missing_swaymsg", {staged_grim}),
            ("missing_grim", {qa_swaymsg}),
            ("missing_both", set()),
        ):
            with self.subTest(label=label):
                out_factory = mock.Mock(side_effect=AssertionError("output dir must not be created"))
                run_fn = mock.Mock(side_effect=AssertionError("subprocess.run must not be called"))
                popen_fn = mock.Mock(side_effect=AssertionError("Popen must not be called"))
                with self.assertRaises(diag.MissingToolError) as ctx:
                    diag.run_diagnostic(
                        sample_exec="/usr/local/bin/sample_multiwin",
                        out_dir_path="/tmp/agy-sway-multiwin-diag-should-not-exist",
                        base_env={"HOME": "/var/home/armada", "PATH": ""},
                        proc_reader=_FakeProcReader(),
                        exists_exec_fn=lambda p, a=avail: p in a or p == "/usr/local/bin/sample_multiwin",
                        which_fn=lambda *a, **k: None,
                        run_fn=run_fn,
                        popen_fn=popen_fn,
                        out_dir_factory=out_factory,
                    )
                self.assertEqual(ctx.exception.code, "missing_required_tools")
                out_factory.assert_not_called()
                run_fn.assert_not_called()
                popen_fn.assert_not_called()

        # Also test CLI exit code 2 and JSON stderr output when binaries missing.
        stderr = io.StringIO()
        with mock.patch.object(diag, "is_executable_file", return_value=False), \
             mock.patch.object(diag, "_shutil_which", return_value=None), \
             contextlib.redirect_stderr(stderr):
            rc = diag.main(["--sample-exec", "/usr/local/bin/sample_multiwin"])
        self.assertEqual(rc, 2)
        payload = json.loads(stderr.getvalue())
        self.assertFalse(payload["ok"])
        self.assertEqual(payload["error_code"], "missing_required_tools")

    def test_swaymsg_rc127_produces_clear_error_code(self):
        fake_run = mock.Mock(return_value=subprocess.CompletedProcess(["swaymsg"], 127, b"", b"not found"))
        client = diag.SwayClient(
            {"name": "swaymsg", "path": "/usr/bin/swaymsg", "extra_lib_dirs": []},
            {},
            swaysock="/run/user/1000/sway.sock",
            run_fn=fake_run,
        )
        with self.assertRaises(diag.DiagError) as ctx:
            client.get_tree()
        self.assertEqual(ctx.exception.code, "swaymsg_rc127")


class FourCaseControlHelpersTests(unittest.TestCase):
    def test_case1_tree_extraction_and_ubwc_alignment_metrics(self):
        tree = {
            "id": 1,
            "type": "root",
            "nodes": [
                {
                    "id": 2,
                    "type": "output",
                    "name": "DSI-1",
                    "nodes": [
                        {
                            "id": 3,
                            "type": "workspace",
                            "name": "1",
                            "layout": "splith",
                            "nodes": [
                                {
                                    "id": 101,
                                    "type": "con",
                                    "pid": 8001,
                                    "name": "Primary",
                                    "app_id": "generic.multi",
                                    "shell": "xdg_shell",
                                    "rect": {"x": 0, "y": 0, "width": 960, "height": 1080},
                                    "fullscreen_mode": 0,
                                    "focused": True,
                                    "visible": True,
                                    "nodes": [],
                                    "floating_nodes": [],
                                },
                                {
                                    "id": 102,
                                    "type": "con",
                                    "pid": 8002,
                                    "name": "Popup",
                                    "window": 4194305,
                                    "window_properties": {"class": "AuxTool", "instance": "aux"},
                                    "shell": "xwayland",
                                    "rect": {"x": 960, "y": 0, "width": 638, "height": 540},
                                    "fullscreen_mode": 0,
                                    "focused": False,
                                    "visible": True,
                                    "nodes": [],
                                    "floating_nodes": [],
                                },
                            ],
                            "floating_nodes": [],
                        }
                    ],
                    "floating_nodes": [],
                }
            ],
            "floating_nodes": [],
        }
        wins = diag.extract_sway_windows(tree)
        self.assertEqual(len(wins), 2)
        self.assertEqual(wins[0]["output"], "DSI-1")
        self.assertEqual(wins[0]["workspace"], "1")
        self.assertEqual(wins[0]["parent_layout"], "splith")
        self.assertEqual(wins[1]["window_class"], "AuxTool")

        matched = diag.match_sample_windows(wins, [8001, 8002], pre_con_ids=set())
        self.assertEqual(len(matched), 2)
        primary = diag.select_primary_window(matched)
        self.assertEqual(primary["con_id"], 101)

        tiled_align = diag.compute_ubwc_alignment({"x": 0, "y": 0, "width": 638, "height": 540})
        self.assertFalse(tiled_align["is_1920x1080"])
        self.assertFalse(tiled_align["aligned_64px_width"])
        self.assertEqual(tiled_align["width_mod_64"], 62)

        fs_align = diag.compute_ubwc_alignment({"x": 0, "y": 0, "width": 1920, "height": 1080})
        self.assertTrue(fs_align["is_1920x1080"])
        self.assertTrue(fs_align["aligned_64px_width"])
        self.assertEqual(fs_align["width_mod_64"], 0)

    def test_case2_strip_vk_overlay_removes_injection_preserves_other_layers(self):
        base = {
            "WAYLAND_DISPLAY": "wayland-1",
            "AURORA_VK_OVERLAY": "1",
            "AURORA_OVERLAY_PORT": "43210",
            "AURORA_OVERLAY_TOKEN": "top-secret-tok",
            "VK_ADD_IMPLICIT_LAYER_PATH": "/tmp/aurora_overlay:/usr/share/vulkan/implicit_layer.d",
            "LD_PRELOAD": "/opt/lib/libVkLayer_aurora_overlay.so:/usr/lib64/libcustom.so",
        }
        stripped, diff = diag.build_strip_vk_overlay_env(base)
        self.assertNotIn("AURORA_VK_OVERLAY", stripped)
        self.assertNotIn("AURORA_OVERLAY_PORT", stripped)
        self.assertNotIn("AURORA_OVERLAY_TOKEN", stripped)
        self.assertEqual(stripped["VK_ADD_IMPLICIT_LAYER_PATH"], "/usr/share/vulkan/implicit_layer.d")
        self.assertEqual(stripped["LD_PRELOAD"], "/usr/lib64/libcustom.so")
        self.assertEqual(stripped["DISABLE_AURORA_OVERLAY"], "1")
        self.assertEqual(stripped["AURORA_DISABLE_OVERLAY"], "1")
        self.assertIn("AURORA_VK_OVERLAY", diff["removed_keys"])
        self.assertTrue(diag.verify_strip_vk_overlay_applied(stripped)["verified"])

        # Residual overlay var must fail verification.
        dirty = dict(stripped, AURORA_VK_OVERLAY="1")
        self.assertFalse(diag.verify_strip_vk_overlay_applied(dirty)["verified"])

    def test_case3_sway_audit_and_tu_debug_noubwc_idempotent_merge(self):
        env_empty, diff1 = diag.build_tu_debug_noubwc_env({"WAYLAND_DISPLAY": "wayland-1"})
        self.assertEqual(env_empty["TU_DEBUG"], "noubwc")
        self.assertFalse(diff1["already_present"])
        self.assertTrue(diag.verify_tu_debug_noubwc_applied(env_empty)["verified"])

        env_merge, diff2 = diag.build_tu_debug_noubwc_env({"TU_DEBUG": "sysmem,noconform"})
        self.assertEqual(env_merge["TU_DEBUG"], "sysmem,noconform,noubwc")
        self.assertFalse(diff2["already_present"])

        env_dup, diff3 = diag.build_tu_debug_noubwc_env({"TU_DEBUG": "noubwc,sysmem"})
        self.assertEqual(env_dup["TU_DEBUG"], "noubwc,sysmem")
        self.assertTrue(diff3["already_present"])

        self.assertFalse(diag.verify_tu_debug_noubwc_applied({"TU_DEBUG": "sysmem"})["verified"])

        sway_id = {
            "pid": 61791,
            "starttime": 668271,
            "exe": "/var/home/armada/Applications/Aurora/libexec/sway-rotation/sway",
            "wlroots_libs": ["/var/home/armada/Applications/Aurora/libexec/sway-rotation/libwlroots-0.20.so"],
            "environ": {"WLR_RENDERER": "vulkan", "WLR_DRM_NO_MODIFIERS": "1", "AURORA_OVERLAY_TOKEN": "secret"},
        }
        audit = diag.audit_live_sway_environment(
            sway_id,
            [{"name": "DSI-1", "active": True, "focused": True, "transform": "90",
              "current_mode": {"width": 1080, "height": 1920, "refresh": 120000}}],
        )
        self.assertTrue(audit["available"])
        self.assertEqual(audit["wlr_renderer"], "vulkan")
        self.assertEqual(audit["wlr_drm_no_modifiers"], "1")
        self.assertTrue(audit["wlr_drm_no_modifiers_enabled"])
        self.assertTrue(audit["live_sway_untouched"])

    def test_case4_gamescope_readonly_extraction_and_comparison_table(self):
        fake_files = {
            "/usr/share/wayland-sessions/gamescope-session-plus@steam.desktop": (
                "[Desktop Entry]\n"
                "Name=Steam Big Picture\n"
                "Exec=env ENABLE_GAMESCOPE_WSI=1 gamescope --prefer-vk-device 5143:4305 --rt\n"
            ),
            "/usr/share/gamescope-session-plus/sessions.d/steam": (
                "# Official session settings\n"
                'export SDL_VIDEODRIVER="x11"\n'
                "export TU_DEBUG=noconform # inline comment\n"
                "export STEAM_API_KEY=must-redact\n"
                'GAMESCOPECMD="gamescope --force-composition --xwayland-count 2"\n'
            ),
            "/usr/lib/systemd/user/gamescope-session-plus@.service": (
                "[Service]\n"
                'Environment="DXVK_HDR=1" GAMESCOPE_NV12_COLORSPACE=k_EStreamColorspace_BT601\n'
            ),
            "/usr/lib/environment.d/90-turnip.conf": "MESA_SHADER_CACHE_MAX_SIZE=2G\n",
        }
        gs = diag.collect_gamescope_readonly_sources(
            read_file_fn=lambda p: fake_files.get(p),
            list_dir_fn=lambda d: ["90-turnip.conf", "10-unrelated.conf"] if d == "/usr/lib/environment.d" else [],
        )
        self.assertEqual(len(gs["sources_found"]), 4)
        self.assertIn("ENABLE_GAMESCOPE_WSI", gs["env_by_key"])
        self.assertEqual(gs["env_by_key"]["TU_DEBUG"][0]["value"], "noconform")
        self.assertEqual(gs["env_by_key"]["STEAM_API_KEY"][0]["value"], "<redacted>")
        self.assertIn("--force-composition", gs["gamescope_flags"])
        self.assertIn("--rt", gs["gamescope_flags"])

        table = diag.build_env_comparison_table(
            gs,
            sway_env={"WLR_RENDERER": "vulkan", "TU_DEBUG": "noubwc"},
            sample_env={"SDL_VIDEODRIVER": "x11", "WLR_RENDERER": "vulkan"},
        )
        by_key = {row["key"]: row for row in table}
        self.assertEqual(by_key["ENABLE_GAMESCOPE_WSI"]["status"], "gamescope_only")
        self.assertEqual(by_key["WLR_RENDERER"]["status"], "sway_or_sample_only")
        self.assertEqual(by_key["SDL_VIDEODRIVER"]["status"], "partial_match")
        self.assertEqual(by_key["TU_DEBUG"]["status"], "mismatch")

        md = diag.render_env_comparison_markdown(table, gs)
        self.assertIn("| `ENABLE_GAMESCOPE_WSI` |", md)
        self.assertIn("| `WLR_RENDERER` |", md)


class EndToEndDiagnosticPipelineTests(unittest.TestCase):
    def _make_harness(self, *, multi_window=True, open_windows=True):
        reader = _FakeProcReader(sway_pid=61791, sway_starttime=668271)
        qa_swaymsg = diag.SWAYMSG_CANDIDATES[1]
        staged_grim = diag.GRIM_CANDIDATES[1]
        sample_exec = "/usr/local/bin/sample_multiwin"
        png_bytes = diag.make_synthetic_png(1920, 1080)
        state = {"next_pid": 71001, "fullscreen": False, "ipc_log": [], "spawned": []}

        class FakePopen:
            def __init__(self, cmd, **kwargs):
                self.pid = state["next_pid"]
                state["next_pid"] += 1
                self.cmd = list(cmd)
                self.env = dict(kwargs.get("env") or {})
                self.cwd = kwargs.get("cwd")
                self._rc = None
                reader.alive_samples[self.pid] = {"ppid": os.getpid(), "comm": "sample_multiwin", "env": self.env}
                state["spawned"].append(self)

            def poll(self):
                return self._rc

            def terminate(self):
                self._rc = 0
                reader.alive_samples.pop(self.pid, None)

            def kill(self):
                self._rc = -9
                reader.alive_samples.pop(self.pid, None)

            def wait(self, timeout=None):
                if self._rc is None:
                    self._rc = 0
                reader.alive_samples.pop(self.pid, None)
                return self._rc

        def fake_run(cmd, **kwargs):
            if cmd[0] == staged_grim:
                return subprocess.CompletedProcess(cmd, 0, stdout=png_bytes, stderr=b"")
            if cmd[0] == qa_swaymsg:
                if "get_outputs" in cmd:
                    outputs = [
                        {
                            "name": "DSI-1",
                            "active": True,
                            "focused": True,
                            "transform": "90",
                            "scale": 1.0,
                            "current_mode": {"width": 1080, "height": 1920, "refresh": 120000},
                            "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
                        }
                    ]
                    return subprocess.CompletedProcess(cmd, 0, stdout=json.dumps(outputs).encode(), stderr=b"")
                if "get_tree" in cmd:
                    nodes = []
                    if open_windows:
                        for spid in sorted(reader.alive_samples):
                            r1 = (
                                {"x": 0, "y": 0, "width": 1920, "height": 1080}
                                if state["fullscreen"]
                                else {"x": 0, "y": 0, "width": 960, "height": 1080}
                            )
                            nodes.append(
                                {
                                    "id": 500 + (spid % 100),
                                    "type": "con",
                                    "pid": spid,
                                    "name": "MainWindow",
                                    "app_id": "generic.multiwin",
                                    "shell": "xdg_shell",
                                    "rect": r1,
                                    "fullscreen_mode": 1 if state["fullscreen"] else 0,
                                    "focused": True,
                                    "visible": True,
                                    "nodes": [],
                                    "floating_nodes": [],
                                }
                            )
                            if multi_window:
                                nodes.append(
                                    {
                                        "id": 600 + (spid % 100),
                                        "type": "con",
                                        "pid": spid,
                                        "name": "SideWindow",
                                        "app_id": "generic.multiwin",
                                        "shell": "xdg_shell",
                                        "rect": {"x": 960, "y": 0, "width": 960, "height": 1080},
                                        "fullscreen_mode": 0,
                                        "focused": False,
                                        "visible": True,
                                        "nodes": [],
                                        "floating_nodes": [],
                                    }
                                )
                    tree = {
                        "id": 1,
                        "type": "root",
                        "nodes": [
                            {
                                "id": 2,
                                "type": "output",
                                "name": "DSI-1",
                                "nodes": [
                                    {
                                        "id": 3,
                                        "type": "workspace",
                                        "name": "1",
                                        "layout": "splith",
                                        "nodes": nodes,
                                        "floating_nodes": [],
                                    }
                                ],
                                "floating_nodes": [],
                            }
                        ],
                        "floating_nodes": [],
                    }
                    return subprocess.CompletedProcess(cmd, 0, stdout=json.dumps(tree).encode(), stderr=b"")
                if "--" in cmd:
                    action = cmd[-1]
                    state["ipc_log"].append(action)
                    if "fullscreen enable" in action:
                        state["fullscreen"] = True
                    elif "fullscreen disable" in action:
                        state["fullscreen"] = False
                    return subprocess.CompletedProcess(cmd, 0, stdout=b'[{"success": true}]', stderr=b"")
            return subprocess.CompletedProcess(cmd, 1, stdout=b"", stderr=b"unexpected")

        return reader, qa_swaymsg, staged_grim, sample_exec, state, FakePopen, fake_run

    def test_full_four_case_pipeline_preserves_sway_and_confines_all_writes(self):
        reader, qa_swaymsg, staged_grim, sample_exec, state, FakePopen, fake_run = self._make_harness()
        sinks = []

        def sink_factory(path_str):
            s = diag._MemoryOutputDir(path_str)
            sinks.append(s)
            return s

        gs_files = {
            "/usr/share/gamescope-session-plus/sessions.d/steam": (
                "export ENABLE_GAMESCOPE_WSI=1\n"
                "export SDL_VIDEODRIVER=x11\n"
            )
        }
        report = diag.run_diagnostic(
            sample_exec=sample_exec,
            sample_args=("--demo",),
            out_dir_path="/tmp/agy-sway-multiwin-diag-e2e-001",
            settle_sec=0.0,
            window_wait_sec=0.1,
            base_env={
                "HOME": "/var/home/armada",
                "PATH": "",
                "AURORA_VK_OVERLAY": "1",
                "AURORA_OVERLAY_TOKEN": "super-secret-value",
                "VK_ADD_IMPLICIT_LAYER_PATH": "/var/home/armada/.cache/aurora_overlay:/usr/share/vulkan/implicit_layer.d",
            },
            proc_reader=reader,
            exists_exec_fn=lambda p: p in (qa_swaymsg, staged_grim, sample_exec),
            which_fn=lambda *a, **k: None,
            is_dir_fn=lambda d: True,
            run_fn=fake_run,
            popen_fn=FakePopen,
            sleep_fn=lambda _: None,
            read_file_fn=lambda p: gs_files.get(p),
            list_dir_fn=lambda _: [],
            out_dir_factory=sink_factory,
        )

        self.assertTrue(report["ok"])
        self.assertTrue(report["sway_continuity"]["sway_alive_and_unchanged"])
        self.assertEqual(report["sway_continuity"]["sway_pid"], 61791)
        self.assertEqual(len(state["spawned"]), 3)
        self.assertEqual(reader.alive_samples, {})

        # Baseline + Case 1 (fullscreen enable 1920x1080 + disable restore)
        self.assertTrue(report["baseline"]["multi_window_detected"])
        self.assertEqual(report["baseline"]["screenshot"]["width"], 1920)
        c1 = report["cases"]["case1_fullscreen_1920x1080"]
        self.assertEqual(c1["status"], "completed")
        self.assertTrue(c1["matched_1920x1080"])
        self.assertEqual(c1["alignment_before"]["width"], 960)
        self.assertEqual(c1["alignment_after"]["width"], 1920)
        self.assertTrue(any("fullscreen enable" in a for a in state["ipc_log"]))
        self.assertTrue(any("fullscreen disable" in a for a in state["ipc_log"]))

        # Case 2 (vk_overlay stripped & verified)
        c2 = report["cases"]["case2_strip_vk_overlay"]
        self.assertEqual(c2["status"], "completed")
        self.assertTrue(c2["env_verification"]["verified"])
        self.assertNotIn("AURORA_VK_OVERLAY", state["spawned"][1].env)
        self.assertEqual(state["spawned"][1].env["DISABLE_AURORA_OVERLAY"], "1")

        # Case 3 (live Sway WLR audit + TU_DEBUG=noubwc single-process probe)
        c3 = report["cases"]["case3_sway_audit_and_noubwc"]
        self.assertEqual(c3["sway_audit"]["wlr_renderer"], "vulkan")
        self.assertEqual(c3["sway_audit"]["wlr_drm_no_modifiers"], "0")
        self.assertTrue(c3["tu_debug_noubwc_probe"]["env_verification"]["verified"])
        self.assertEqual(state["spawned"][2].env["TU_DEBUG"], "noubwc")

        # Case 4 (official Gamescope readonly env comparison table)
        c4 = report["cases"]["case4_gamescope_env_table"]
        self.assertEqual(c4["status"], "completed")
        self.assertEqual(len(c4["sources_found"]), 1)

        # Every single persisted file is strictly inside /tmp/agy-sway-multiwin-diag-e2e-001/
        sink = sinks[0]
        self.assertTrue(sink.written_files)
        for path in sink.written_files:
            self.assertTrue(path.startswith("/tmp/agy-sway-multiwin-diag-e2e-001/"))
            self.assertNotIn("/var/home", path)
        for spawned in state["spawned"]:
            self.assertEqual(spawned.cwd, "/tmp/agy-sway-multiwin-diag-e2e-001")

        # Confirm secret redaction in saved baseline_environ.json.
        saved_env = json.loads(
            sink.files["/tmp/agy-sway-multiwin-diag-e2e-001/baseline_environ.json"].decode("utf-8")
        )
        first_pid = str(state["spawned"][0].pid)
        self.assertEqual(saved_env[first_pid]["AURORA_OVERLAY_TOKEN"], "<redacted>")

    def test_audit_only_runs_without_spawning_sample(self):
        reader, qa_swaymsg, staged_grim, _, _, _, fake_run = self._make_harness()
        popen_mock = mock.Mock(side_effect=AssertionError("audit-only must never spawn a sample"))
        sinks = []
        report = diag.run_diagnostic(
            sample_exec=None,
            audit_only=True,
            out_dir_path="/tmp/agy-sway-multiwin-diag-audit-001",
            base_env={"HOME": "/var/home/armada", "PATH": ""},
            proc_reader=reader,
            exists_exec_fn=lambda p: p in (qa_swaymsg, staged_grim),
            which_fn=lambda *a, **k: None,
            is_dir_fn=lambda d: True,
            run_fn=fake_run,
            popen_fn=popen_mock,
            read_file_fn=lambda _: None,
            list_dir_fn=lambda _: [],
            out_dir_factory=lambda p: sinks.append(diag._MemoryOutputDir(p)) or sinks[-1],
        )
        self.assertTrue(report["ok"])
        self.assertTrue(report["audit_only"])
        self.assertEqual(report["baseline"]["status"], "readonly_captured")
        self.assertEqual(report["cases"]["case3_sway_audit_and_noubwc"]["sway_audit"]["wlr_renderer"], "vulkan")
        popen_mock.assert_not_called()

    def test_case1_no_window_gracefully_skips_and_runs_remaining_cases(self):
        reader, qa_swaymsg, staged_grim, sample_exec, state, FakePopen, fake_run = self._make_harness(
            open_windows=False
        )
        sinks = []
        report = diag.run_diagnostic(
            sample_exec=sample_exec,
            out_dir_path="/tmp/agy-sway-multiwin-diag-nowin-001",
            settle_sec=0.0,
            window_wait_sec=0.0,
            base_env={"HOME": "/var/home/armada", "PATH": ""},
            proc_reader=reader,
            exists_exec_fn=lambda p: p in (qa_swaymsg, staged_grim, sample_exec),
            which_fn=lambda *a, **k: None,
            is_dir_fn=lambda d: True,
            run_fn=fake_run,
            popen_fn=FakePopen,
            sleep_fn=lambda _: None,
            read_file_fn=lambda _: None,
            list_dir_fn=lambda _: [],
            out_dir_factory=lambda p: sinks.append(diag._MemoryOutputDir(p)) or sinks[-1],
        )
        self.assertEqual(report["cases"]["case1_fullscreen_1920x1080"]["status"], "skipped_no_window")
        self.assertEqual(report["cases"]["case2_strip_vk_overlay"]["status"], "completed")
        self.assertEqual(report["cases"]["case3_sway_audit_and_noubwc"]["tu_debug_noubwc_probe"]["status"], "completed")
        self.assertEqual(report["cases"]["case4_gamescope_env_table"]["status"], "completed")
        self.assertEqual(reader.alive_samples, {})

    def test_cli_self_test_and_dry_run_modes(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(diag.main(["--self-test"]), 0)
        self.assertTrue(json.loads(out.getvalue())["ok"])

        out2 = io.StringIO()
        with contextlib.redirect_stdout(out2):
            self.assertEqual(diag.main(["--dry-run", "--sample-exec", "/usr/local/bin/any_app"]), 0)
        plan = json.loads(out2.getvalue())
        self.assertTrue(plan["dry_run"])
        self.assertEqual(plan["side_effects"], 0)
        self.assertEqual(len(plan["planned_cases"]), 5)

        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            self.assertEqual(diag.main(["--dry-run", "--out-dir", "/var/home/armada/forbidden"]), 2)
        self.assertEqual(json.loads(err.getvalue())["error_code"], "forbidden_write_prefix")

    def test_subprocess_self_test_exits_zero(self):
        proc = subprocess.run(
            [sys.executable, "-B", str(DIAG_SOURCE_PATH), "--self-test"],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=20,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        payload = json.loads(proc.stdout)
        self.assertTrue(payload["ok"])
        self.assertEqual(payload["static_audit_violations"], 0)
        self.assertEqual(payload["cases_verified"], 4)


if __name__ == "__main__":
    unittest.main()
