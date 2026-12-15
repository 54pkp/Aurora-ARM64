"""Offline contract tests. All display, device and child-process boundaries are mocked."""

import importlib.util
import io
import json
import runpy
import sys
import tempfile
import unittest
from contextlib import ExitStack, redirect_stderr, redirect_stdout
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import virtual_analysis as analysis

HERE = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("candidate", HERE / "odin3-virtual-candidates.py")
runner = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(runner)
TOOLS = runner.resolve_tools(HERE)
probe = runpy.run_path(str(TOOLS / "odin3-wayland-probe.py"))
matrix = runpy.run_path(str(TOOLS / "odin3-wayland-matrix.py"))

COLUMNS = ("slot state submit_ns present_ns submit_to_present_ns interval_ns swap_ns "
           "late_ns feedback_delay_ns refresh_ns sequence flags").split()


def synthetic(hz=60, *, dropped=(), missed=(), long_at=(), rate=0):
    n, warmup = hz * 3, hz // 2
    start = 123_456_789_123
    rows = []
    previous = None
    for i in range(n):
        slot = i + warmup + sum(1 for m in missed if m <= i)
        submit = start + (slot - warmup) * 1_000_000_000 // hz
        if i in dropped:
            rows.append([slot, "discarded", submit, None, None, None,
                         1000, 200, 100_000, None, None, None])
        else:
            latency = 2_000_000 + (10**9 // hz if i in long_at else 0)
            presented = submit + latency
            interval = presented - previous if previous is not None else None
            rows.append([slot, "presented", submit, presented, latency, interval,
                         1000, 200, latency + 17, rate, i + 1, 1])
            previous = presented
    return dict(protocol="wp_presentation", scope="isolated", hz=hz, ok=True, fullscreen=True,
                size=[1920, 1080], buffer=[1920, 1080], wl_transform=0,
                warmup=dict(submitted=warmup, missed_slots=0), submit_point="before_eglSwapBuffers",
                measured=dict(submitted=n, presented=n - len(dropped), discarded=len(dropped),
                              timed_out=0, missed_slots=len(missed), zero_copy=0, hw_clock=0,
                              hw_completion=0, vsync=n - len(dropped)),
                columns=COLUMNS, frames=rows, rgb_bits=[8, 8, 8], alpha_bits=8, clock_id=1,
                swap_interval_min=0)


def mode(hz):
    return f"""logical_width: 1920, logical_height: 1080
subpixel_orientation: unknown, output_transform: normal,
width: 1920 px, height: 1080 px, refresh: {hz}.000 Hz,
    flags: current preferred
width: 1920 px, height: 1080 px, refresh: {180 - hz}.000 Hz,
    flags: none
"""


class Timing(unittest.TestCase):
    def test_distinguish_drops_missed_slots_and_latency(self):
        data = synthetic(dropped=[4], missed=[7], long_at=[9])
        r = analysis.present_summary(data, 60)
        self.assertEqual((r["long"], r["nonpositive"], r["cadence"]["count"]), (3, 0, 178))
        drop, miss, late = r["cadence"]["events"]
        self.assertEqual([e["to_row"] for e in (drop, miss, late)], [5, 7, 9])
        self.assertEqual((drop["discarded_between"], drop["missed_between"]), (1, 0))
        self.assertEqual((miss["discarded_between"], miss["missed_between"]), (0, 1))
        self.assertEqual(late["latency_delta_ns"], 10**9 // 60)
        self.assertEqual(late["feedback_after_present_ns"], [17, 17])
        self.assertEqual(r["cadence"]["adjacent_long_submit"], 1)
        self.assertEqual(r["feedback_clock"], "unspecified")
        self.assertNotIn("123456789123", json.dumps(r))

        self.assertEqual(r["cadence"]["rows"][4][1], "discarded")
        self.assertIsNone(r["cadence"]["rows"][4][3])
        self.assertEqual(r["cadence"]["rows"][0][2], 0)
        self.assertNotIn("short_tick_model_intervals", r["cadence"])

    def test_integer_timer_hypothesis(self):
        # Synthetic 16 ms clock, rounded up to next tick. No real trace is simulated.
        doc = synthetic()
        previous = None
        for r in doc["frames"]:
            r[3] = ((r[2] + 15_999_999) // 16_000_000) * 16_000_000
            r[4] = r[3] - r[2]
            r[5] = r[3] - previous if previous is not None else None
            r[8] = r[4] + 17
            previous = r[3]
        c = analysis.present_summary(doc, 60)["cadence"]
        self.assertEqual(c["short_tick_model_intervals"], 24.0)
        self.assertEqual(c["periodicity"]["period_intervals"], 24.0)
        self.assertEqual(c["adjacent_long_submit"], 0)
        self.assertEqual(c["periodicity"]["status"], "candidate")

    def test_active_mode_not_merely_listed(self):
        for hz in (60, 120):
            text = mode(hz)
            self.assertTrue(analysis.matches(analysis.inspect_mode(text), hz))
            self.assertFalse(analysis.matches(analysis.inspect_mode(text), 180 - hz))
            for bad in ("normal", "current", "logical_width: 1920,", "height: 1080 px"):
                replacement = "logical_width: 800," if bad.startswith("logical") else "unknown"
                self.assertFalse(analysis.matches(analysis.inspect_mode(text.replace(bad, replacement)), hz))
            self.assertFalse(analysis.matches(analysis.inspect_mode(text * 2), hz))

    def test_120_and_clock(self):
        for rate, verdict in [(0, "unspecified"), (8333333, "matched"),
                              (8333000, "approximate"), (16666666, "mismatch")]:
            row = analysis.present_summary(synthetic(120, rate=rate), 120)
            self.assertEqual(row["feedback_clock"], verdict)
            self.assertEqual((row["warmup"], row["submitted"], row["long"]), (60, 360, 0))
            self.assertEqual(row["interval"], [8.333, 8.333, 8.333])

    def test_reject_inconsistent_or_wrong_scope(self):
        for path, bad in [(("scope",), "physical_opt_in"), (("wl_transform",), 3),
                          (("warmup", "submitted"), 0), (("measured", "missed_slots"), 1),
                          (("frames", 2, 5), 111), (("frames", 0, 11), 8),
                          (("frames", 3, 0), 0), (("frames", 3, 4), -55)]:
            data = synthetic()
            obj = data
            for part in path[:-1]:
                obj = obj[part]
            obj[path[-1]] = bad
            with self.subTest(path=path), self.assertRaises(ValueError):
                analysis.present_summary(data, 60)

    def test_reject_non_numeric_metadata_and_discarded_flags(self):
        for field, value in (("rgb_bits", [8, "bad", 8]), ("alpha_bits", False),
                             ("clock_id", "private"), ("swap_interval_min", [])):
            with self.subTest(field=field), self.assertRaises(ValueError):
                analysis.present_summary(dict(synthetic(), **{field: value}), 60)
        for key in ("refresh_ns", "sequence", "flags"):
            doc = synthetic(dropped=(4,))
            doc["frames"][4][COLUMNS.index(key)] = 123
            with self.subTest(field=key), self.assertRaises(ValueError):
                analysis.present_summary(doc, 60)

    def test_segment_half_line_and_truncation(self):
        text = b"init\nEGL_BAD_SURFACE\nEGL_BAD_SURFACE"
        report = analysis.segment(text, [("map", 12), ("steady", 24), ("exit", len(text))])
        self.assertEqual([s["legacy_bad_surface_hits"] for s in report.values()], [0, 1, 1])
        partial = analysis.segment(text[:12], [("map", 22)], truncated=True)
        self.assertTrue(partial["map"]["truncated"])
        self.assertEqual(partial["map"]["lines"], 1)

    @unittest.skipUnless((TOOLS / "odin3_compare/__init__.py").is_file(), "repository report only")
    def test_compare_success_and_nested_separation(self):
        with patch.object(sys, "path", [str(TOOLS)] + sys.path):
            from odin3_compare import compare
            row = dict(analysis.present_summary(synthetic(), 60), name="wayfire",
                       gpu=True, unexpected=[], status="ok", scope="virtual", lab="stock")
            result = compare([[row, row, row]])
            self.assertEqual(result["groups"][0]["rows"][0]["presented"], 540)
            self.assertEqual(result["groups"][0]["conditions"]["warmup"], 30)
            with self.assertRaises(ValueError):
                compare([dict(name="niri", test="nested", ready_ui_ms=12, scope="virtual")])
            with self.assertRaises(ValueError):
                compare([dict(row, status="review")])


class Isolation(unittest.TestCase):
    def test_cli_restrictions(self):
        for args in ("niri present", "cosmic ui", "weston nested", "labwc ui --hz 120",
                     "wayfire present --panel", "wayfire present --rotate", "niri nested --game",
                     "wayfire present --screens", "wayfire present --hz 90"):
            with redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                runner.parse(["."] + args.split())

    @patch.object(runner.os, "access", return_value=True)
    def test_staging_read_only(self, _access):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            for path in ("fedora/usr/bin/wayfire", "fedora/usr/bin/labwc", "fedora/usr/bin/niri",
                         "fedora/usr/bin/weston", "fedora/usr/bin/cosmic-comp", "odin3-present",
                         "Aurora-Linux-aarch64/launch-aurora", "Aurora-Linux-aarch64/aurora",
                         "Aurora-Linux-aarch64/libexec/odin3-shell-graphics"):
                target = root / path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.touch(mode=0o700)
            for name in runner.BIN:
                for test in (["nested"] if name in ("niri", "cosmic") else ["ui", "present"]):
                    args = runner.parse([tmp, name, test])
                    jail = ["bwrap", "--clearenv", "--unshare-all", "--dev-bind",
                            "/dev/dri/renderD128", "/dev/dri/renderD128"]
                    cmd = runner.command(args, TOOLS, {"isolation": lambda: jail.copy()})
                    self.assertEqual(cmd[:len(jail)], jail)
                    self.assertNotIn("--bind", cmd)
                    self.assertEqual(cmd.count("--dev-bind"), 1)
                    self.assertIn("/timing.py", cmd)
                    self.assertIn("/stages.py", cmd)
                    self.assertIn("/virtual_analysis.py", cmd)
                    self.assertIn("/tmp/home", cmd)
                    self.assertNotIn("WAYLAND_DISPLAY", cmd)
                    self.assertNotIn("AURORA_ALLOW_PHYSICAL_PROBE", cmd)
                    self.assertEqual("/app/odin3-present" in cmd, test == "present")
                    self.assertEqual(runner.AURORA + "/aurora" in cmd, test != "present")
                    self.assertNotIn(str(root), cmd)
            with self.assertRaises(runner.Failure):
                runner.command(runner.parse([tmp, "wayfire", "present"]), root, {})

    def test_labwc_headless_only(self):
        with patch.object(Path, "mkdir"), patch.object(Path, "write_text"), patch.dict(
                runner.os.environ, {}, clear=True):
            cmd, env = runner.prepare(matrix, "labwc", 120)
        self.assertEqual(cmd, ["/app/fedora/usr/bin/labwc", "-C", "/tmp/home/.config/labwc"])
        self.assertEqual(env["WLR_BACKENDS"], "headless")
        self.assertEqual(env["WLR_RENDER_DRM_DEVICE"], "/dev/dri/renderD128")
        self.assertEqual(env["WLR_XWAYLAND"], "/nonexistent")

    def test_reject_before_matrix_load(self):
        with patch.object(runner.runpy, "run_path", return_value={
                "check_isolation": lambda: None}) as load, patch.dict(runner.os.environ, {}, clear=True):
            with self.assertRaises(runner.Failure):
                runner.inside(runner.parse(["/app", "niri", "nested"]))
            load.assert_called_once_with("/probe.py")

    def test_inside_uses_shared_guard_before_loading_matrix(self):
        env = dict(HOME="/tmp/home", XDG_RUNTIME_DIR="/tmp/run",
                   XDG_CONFIG_HOME="/tmp/home/.config", AURORA_ISOLATED_PROBE="1")
        forbidden = ("/dev/input", "/home", "/var/home", "/run/user",
                     "/run/dbus/system_bus_socket")
        invalid = ("DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "HOME",
                   "AURORA_ISOLATED_PROBE", "XDG_CONFIG_HOME", "XDG_RUNTIME_DIR",
                   "AURORA_ALLOW_PHYSICAL_PROBE", "AURORA_PROBE_PRE_ROTATE", "AURORA_PROBE_HOLD")
        for case in (None, *invalid, *forbidden, "extra_render", "no_render", "card*", "wayland-*"):
            with self.subTest(case=case), ExitStack() as mocks:
                flags = dict(env)
                if case in invalid:
                    flags[case] = "unexpected"
                devices = [Path("renderD128")]
                if case == "extra_render":
                    devices.append(Path("renderD129"))
                mocks.enter_context(patch.dict(runner.os.environ, flags, clear=True))
                mocks.enter_context(patch.dict(probe["check_isolation"].__globals__,
                                               {"__file__": "/probe.py"}))
                mocks.enter_context(patch.object(Path, "exists", lambda p: p.as_posix() == case))
                mocks.enter_context(patch.object(Path, "is_char_device", return_value=case != "no_render"))
                mocks.enter_context(patch.object(Path, "glob", lambda p, glob: [p] if glob == case else []))
                mocks.enter_context(patch.object(Path, "iterdir", return_value=devices))
                mocks.enter_context(patch.object(sys, "path", list(sys.path)))
                load = mocks.enter_context(patch.object(runner.runpy, "run_path", side_effect=[probe, matrix]))
                trial = mocks.enter_context(patch.object(runner, "Trial"))
                args = runner.parse(["/app", "wayfire", "present"])
                if case is None:
                    runner.inside(args)
                    self.assertEqual([call.args[0] for call in load.call_args_list],
                                     ["/probe.py", "/matrix.py"])
                    trial.return_value.run.assert_called_once_with()
                else:
                    with self.assertRaises((runner.Failure, SystemExit)):
                        runner.inside(args)
                    load.assert_called_once_with("/probe.py")
                    trial.assert_not_called()

    def test_pss_denied_not_zero(self):
        with patch.object(Path, "read_text", side_effect=PermissionError):
            self.assertEqual(runner.stats(12), (None, None))

    def test_randr_wrong_display(self):
        get = SimpleNamespace(returncode=0, stdout='[{"name":"HDMI-A-1"}]')
        with patch.object(runner, "tool", return_value=get) as tool:
            with self.assertRaises(runner.Failure):
                runner.select_mode({}, mode(60), 60, {}, analysis)
            tool.assert_called_once()


class Lifecycle(unittest.TestCase):
    """Drive Trial.run using in-memory files and stub processes, including failure paths."""

    def trial(self, name="cosmic", inject=None):
        logs, children = {}, {}
        ui = name in ("niri", "cosmic")
        args = runner.parse(["/app", name, "nested" if ui else "present"])
        trace = b"Aurora: native Wayland viewport confirmed\n"
        trace += b"zwp_linux_buffer_params_v1#1.create_immed(new id wl_buffer#2, 1920, 1080, 0)\n"
        trace += (b"wl_surface#3.frame(new id wl_callback#4)\nwl_surface#3.attach(wl_buffer#2, 0, 0)\n"
                  b"wl_surface#3.commit()\nwl_callback#4.done(123)\n") * 2

        class Process:
            returncode = None

            def __init__(self, role):
                self.role, self.pid = role, len(children) + 2
                children[role] = self

            def poll(self):
                return self.returncode

            def terminate(self):
                self.returncode = -15
                if inject == "stop" and self.role == "aurora":
                    logs["inner"].write(b"EGL_BAD_SURFACE\n")
                if self.role == "inner":
                    logs["inner"].write(b"ended")

            def wait(self, _timeout):
                return self.returncode

        def spawn(role, cmd, env):
            log = logs[role] = io.BytesIO()
            log.fileno = lambda: role
            trial.logs[role] = log
            trial.ends[role] = []
            if role == "aurora":
                self.assertEqual(env["WAYLAND_DISPLAY"], "wayland-2")
                self.assertEqual(env["AURORA_KWIN_SESSION"], "probe")
                log.write(trace)
            if role == "inner":
                self.assertEqual(env["WAYLAND_DISPLAY"], "wayland-1")
                log.write(b"startup\n")
            return Process(role)

        def sleep(interval):
            if interval == 1.65 and inject == "steady":
                logs["inner"].write(b"private text EGL_BAD_SURFACE EGL_BAD_SURFACE\n")

        def wait(proc, env):
            if inject == "startup" and proc.role == "inner":
                raise runner.Failure("server_not_ready")
            return dict(env, WAYLAND_DISPLAY=f"wayland-{proc.pid - 1}"), mode(60)

        def process_names():
            return {1: "steam"} if inject == "steam" else {}

        with ExitStack() as stack, redirect_stdout(io.StringIO()) as buf:
            trial = runner.Trial(args, dict(probe, processes=process_names),
                                 dict(matrix, gpu=lambda pid: True), analysis, stack)
            trial.spawn = spawn
            trial.procs = children
            data = synthetic()
            if inject == "negative":
                # A single 1 ns error leaves every rounded percentile positive.
                first, second = data["frames"][:2]
                first[3] = first[2] - 1
                first[4] = -1
                second[5] = second[3] - first[3]
            fake = SimpleNamespace(stdout=json.dumps(data).encode(), stderr=b"", returncode=0)
            stack.enter_context(patch.object(runner, "prepare", return_value=([], {})))
            stack.enter_context(patch.object(runner, "wait_socket", side_effect=wait))
            stack.enter_context(patch.object(runner, "info", return_value=mode(120 if inject == "mode" else 60)))
            stack.enter_context(patch.object(runner, "select_mode", return_value=mode(60)))
            stack.enter_context(patch.object(runner, "stats", return_value=(1, None)))
            stack.enter_context(patch.object(runner, "prefix", side_effect=lambda f: f.getvalue()))
            stack.enter_context(patch.object(runner.time, "sleep", side_effect=sleep))
            stack.enter_context(patch.object(runner.subprocess, "run", return_value=fake))
            stack.enter_context(patch.object(runner.os, "fstat", side_effect=lambda role:
                                             SimpleNamespace(st_size=len(logs[role].getvalue()))))
            code = trial.run()
            self.assertNotIn("private text", buf.getvalue())
            self.assertTrue(all(p.returncode == -15 for p in children.values()))
            return code, json.loads(buf.getvalue())

    def test_nested_separate_surface_events(self):
        for trigger, stage, hits in [("steady", "ui_steady", 2), ("stop", "aurora_stop", 1)]:
            code, record = self.trial(inject=trigger)
            self.assertEqual((code, record["status"]), (2, "review"))
            self.assertTrue(record["workload_completed"])
            self.assertEqual(record["full_size_callbacks"], 2)
            inner = record["stages"]["inner"]
            self.assertEqual(inner[stage]["legacy_bad_surface_hits"], hits)
            self.assertEqual(inner[stage]["errors"]["egl_bad_surface"], 1)
            self.assertEqual([k for k, v in inner.items() if v["errors"]], [stage])
            self.assertEqual(inner["inner_stop"]["lines"], 1)
            self.assertNotIn("host_stop", inner)
            self.assertNotIn("ready_ui_ms", record)

    def test_nested_normal(self):
        code, record = self.trial(name="niri")
        self.assertEqual((code, record["status"]), (0, "ok"))
        self.assertEqual(list(record["exits"]), ["aurora", "inner", "host"])
        self.assertTrue(record["host_gpu"])
        self.assertIsNone(record["physical"])
        self.assertNotIn("interval", record)

    def test_failure_still_reaps_host_and_child(self):
        code, record = self.trial(inject="startup")
        self.assertEqual((code, record["failed_at"]), (1, "inner_startup"))
        self.assertEqual(list(record["exits"]), ["inner", "host"])
        self.assertFalse(record["workload_completed"])

    def test_isolated_negative_delay_fails_despite_positive_median(self):
        code, record = self.trial(name="wayfire", inject="negative")
        self.assertEqual((code, record["negative_delay"]), (1, 1))
        self.assertGreater(record["submit_to_present"][0], 0)
        self.assertIn("invalid_presentation_delay", record["errors"])

    def test_present_path_and_final_checks(self):
        code, record = self.trial(name="wayfire")
        self.assertEqual((code, record["status"], record["presented"]), (0, "ok", 180))
        self.assertIsNone(record["pss"])
        code, record = self.trial(name="labwc", inject="mode")
        self.assertEqual((code, record["failed_at"]), (1, "post_check"))
        self.assertIn("mode_changed", record["errors"])
        code, record = self.trial(name="wayfire", inject="steam")
        self.assertEqual((code, record["unexpected"]), (1, ["steam"]))


if __name__ == "__main__":
    unittest.main()
