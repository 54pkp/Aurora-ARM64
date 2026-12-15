#!/usr/bin/python3
"""Offline synthetic regressions. No real executable, socket, display or account."""
import contextlib
import importlib.util
import io
import json
from pathlib import Path
import struct
from types import SimpleNamespace
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("nested_fixture", Path(__file__).with_name("fixture.py"))
f = importlib.util.module_from_spec(spec)
spec.loader.exec_module(f)
VULKAN = b" INFO clarion: configured graphics renderer backend: Vulkan (from command line flag (--renderer))\n"
NATIVE = b" INFO clarion::backend::winit: nested native Vulkan WSI renderer initialized\n"
FALLBACK = (b" WARN clarion::backend::winit: nested native Vulkan surface unavailable "
            b"(required Vulkan extension missing: /private/data); falling back to GLES\n")
EXPLICIT = b" INFO clarion: configured graphics renderer backend: Gles (from command line flag (--renderer))\n"
LISTEN = b" INFO clarion: listening on Wayland socket: wayland-0\n"


def wait(condition, timeout, *processes):
    if not condition():
        raise RuntimeError("transition did not arrive")


class Start(unittest.TestCase):
    def test_request_cannot_prove_backend_or_presentation(self):
        self.assertEqual(f.evidence(VULKAN + LISTEN, "vulkan"), "unknown")
        self.assertEqual(f.evidence(b"headless Vulkan backend unavailable; falling back to GLES",
                                    "vulkan"), "unknown")
        self.assertEqual(f.evidence(VULKAN + NATIVE, "vulkan"), "vulkan-init")
        self.assertEqual(f.evidence(FALLBACK, "vulkan"), "gles-requested")
        self.assertEqual(f.actual_renderer("gles-requested", False), "unknown")
        self.assertEqual(f.actual_renderer("gles-requested", True), "gles")
        self.assertEqual(f.actual_renderer("vulkan-init", True), "vulkan")
        self.assertEqual(f.evidence(EXPLICIT, "gles"), "gles-explicit")
        self.assertEqual(f.evidence(FALLBACK + NATIVE, "vulkan"), "conflict")
        self.assertEqual(f.evidence(NATIVE, "gles"), "conflict")
        self.assertTrue(f.retry_gles("gles-requested", True, False))
        self.assertFalse(f.retry_gles("gles-requested", False, False))
        self.assertFalse(f.retry_gles("gles-requested", True, True))
        self.assertFalse(f.retry_gles("vulkan-init", True, False))

    def test_nested_display_cannot_be_outer_path_or_ambiguous(self):
        self.assertEqual(f.display_name(b"\x1b[32m" + LISTEN + b"\x1b[0m", "wayland-1"), "wayland-0")
        for fake in (b"../wayland-9", b"/run/wayland-0", b"wayland-9/bad", b"wayland-00000000"):
            self.assertIsNone(f.display_name(LISTEN.replace(b"wayland-0", fake), "wayland-1"))
        with self.assertRaises(f.Stop):
            f.display_name(LISTEN, "wayland-0")
        with self.assertRaises(f.Stop):
            f.display_name(LISTEN + LISTEN.replace(b"wayland-0", b"wayland-2"), "wayland-1")

    def test_clean_guest_environment(self):
        with patch.dict(f.os.environ, {"DISPLAY": "leak", "WAYLAND_SOCKET": "999",
                                      "SWAYSOCK": "leak", "LD_PRELOAD": "leak"}):
            env = f.aurora_env("wayland-0")
        self.assertEqual(env["WAYLAND_DISPLAY"], "wayland-0")
        self.assertEqual(env["AURORA_WAYLAND_SESSION"], "probe")
        for key in ("DISPLAY", "WAYLAND_SOCKET", "SWAYSOCK", "LD_PRELOAD", "WLR_RENDERER"):
            self.assertNotIn(key, env)
        for key in ("ISOLATED_PROBE", "MENU_PROBE", "PINYIN_FIXTURE", "LANGUAGE_FIXTURE"):
            self.assertEqual(env["AURORA_" + key], "1")

    def nested(self, scenarios):
        report = f.initial()
        logs = {"vulkan": io.BytesIO(), "gles": io.BytesIO()}
        commands = []

        @contextlib.contextmanager
        def start(args, env, log):
            raw, code = scenarios[len(commands)]
            commands.append(args[-1])
            self.assertNotIn("--session", args)
            self.assertEqual(env["WAYLAND_DISPLAY"], "wayland-1")
            log.write(raw)
            yield SimpleNamespace(pid=99, poll=lambda: code)

        check = SimpleNamespace(read=lambda stream: stream.getvalue(), start=start, wait=wait)
        with contextlib.ExitStack() as stack:
            stack.enter_context(patch.object(f, "is_owned_socket", return_value=True))
            stack.enter_context(patch.object(f, "peer", side_effect=lambda *a: contextlib.nullcontext()))
            stack.enter_context(patch.object(f, "request",
                return_value={"winit": {"model": "Winit", "name": "winit"}}))
            _, name, _ = f.open_nested(check, report, stack, SimpleNamespace(processes=[]),
                                       "wayland-1", logs)
        self.assertEqual(name, "wayland-0")
        self.assertEqual(report["presented"], 0)
        self.assertFalse(report["ok"])
        self.assertNotIn("private", json.dumps(report))
        return report, commands

    def test_native_and_automatic_fallback(self):
        info, commands = self.nested([(VULKAN + NATIVE + LISTEN, None)])
        self.assertEqual((commands, info["renderer"], info["fallback"]),
                         (["vulkan"], "vulkan", "none"))
        info, commands = self.nested([(VULKAN + FALLBACK + LISTEN, None)])
        self.assertEqual((commands, info["renderer"], info["fallback"]),
                         (["vulkan"], "gles", "automatic"))

    def test_one_separate_fallback_after_early_exit_only(self):
        info, commands = self.nested([(VULKAN + FALLBACK, 1), (EXPLICIT + LISTEN, None)])
        self.assertEqual((commands, info["renderer"], info["fallback"]),
                         (["vulkan", "gles"], "gles", "separate-retry"))
        self.assertTrue(info["attempts"][0]["exited"])
        for raw in (VULKAN, VULKAN + NATIVE, VULKAN + FALLBACK + LISTEN):
            with self.assertRaises(f.Stop):
                self.nested([(raw, 1)])
        with self.assertRaises(f.Stop):
            self.nested([(VULKAN + LISTEN, None)])


class Provenance(unittest.TestCase):
    def test_peer_credentials(self):
        class Peer:
            def __enter__(self):
                return self

            def __exit__(self, *args):
                pass

            def settimeout(self, t):
                pass

            def connect(self, path):
                pass

            def getsockopt(self, *args):
                return self.credentials

        fake = Peer()
        process = SimpleNamespace(pid=57, poll=lambda: None)
        with contextlib.ExitStack() as stack:
            stack.enter_context(patch.object(f, "is_owned_socket", return_value=True))
            stack.enter_context(patch.object(f.socket, "SO_PEERCRED", 17, create=True))
            stack.enter_context(patch.object(f.socket, "AF_UNIX", 1, create=True))
            stack.enter_context(patch.object(f.socket, "socket", return_value=fake))
            fake.credentials = struct.pack("3i", 57, f.UID, 1)
            with f.peer(f.RUN / "wayland-0", process):
                pass
            for pid, uid in ((57, 0), (58, f.UID)):
                fake.credentials = struct.pack("3i", pid, uid, 1)
                with self.assertRaises(f.Stop), f.peer(f.RUN / "wayland-0", process):
                    pass

    def test_two_window_identities(self):
        client = dict(type="con", pid=17, visible=True, rect=dict(width=30, height=20))
        tree = {"nodes": [{"floating_nodes": [client]}]}
        self.assertTrue(f.host_window(tree, 17))
        self.assertFalse(f.host_window(tree, 18))
        client["visible"] = False
        self.assertFalse(f.host_window(tree, 17))
        data = b'{"Ok":{"Windows":[{"pid":800,"title":"/private/data"}]}}\n'
        windows = f.clarion_reply(data, "Windows")
        self.assertEqual(windows[0]["pid"], 800)
        for invalid in (data[:-1], b'{"Err":"/private/data"}\n', b'{"Ok":{"Windows":{}}}\n',
                        b'{"Ok":{"Layers":[]}}\n', b"x"*2**20 + b"\n"):
            with self.assertRaises(f.Stop):
                f.clarion_reply(invalid, "Windows")

    def test_capabilities_are_not_feedback(self):
        result = f.capabilities(b"interface: 'wp_presentation', version: 1\n"
                                b"interface: 'zwlr_layer_shell_v1', version: 4\n"
                                b"xdg_wm_base\n/private/data")
        self.assertTrue(result["wp_presentation"] and result["zwlr_layer_shell_v1"])
        self.assertFalse(result["xdg_wm_base"])
        self.assertNotIn("private", json.dumps(result))



def window(focused=True, **kw):
    data = dict(id=1700000000123456, pid=52, is_focused=focused, is_minimized=False,
                layout={"window_size": [1280, 720]}, title="/private/data", app_id="secret")
    data.update(kw)
    return data


def menu(**kw):
    data = dict(namespace="aurora-game-menu", output="winit", layer="Overlay",
                keyboard_interactivity="Exclusive")
    data.update(kw)
    return data


class Focus(unittest.TestCase):
    def setUp(self):
        self.info = f.initial()
        self.data = {"Windows": [window()], "Layers": []}
        self.calls = []

        def ask(query):
            self.calls.append(query)
            raw = json.dumps({"Ok": {query: self.data[query]}}).encode() + b"\n"
            return f.clarion_reply(raw, query)

        self.inner = f.InnerFocus(self.info, ask, 51, lambda pid: 51)

    def test_same_window_focus_with_independent_ipc_updates(self):
        self.data["Windows"] = []
        self.assertFalse(self.inner.sample(False))
        self.data["Windows"] = [window()]
        self.assertTrue(self.inner.sample(False))
        self.data["Layers"] = [menu()]
        self.assertFalse(self.inner.sample(True))
        self.assertEqual(self.info["focus"]["pending"], "defocus")
        self.data["Windows"] = [window(False, title="another title")]
        self.assertTrue(self.inner.sample(True))
        self.data["Layers"] = []
        self.assertFalse(self.inner.sample(False))
        self.assertEqual(self.info["focus"]["pending"], "focus")
        self.data["Windows"] = [window()]
        self.assertTrue(self.inner.sample(False))
        self.assertNotIn("pending", self.info["focus"])
        self.assertEqual(self.calls, ["Layers", "Windows", "Layers"] * 6)
        for token in ("1700000000123456", "private", "secret", "title", "pid"):
            self.assertNotIn(token, json.dumps(self.info))

    def test_torn_layer_sample_cannot_prove_handoff_or_return(self):
        self.assertTrue(self.inner.sample(False))
        for visible in (True, False):
            items = [menu()]
            sequence = iter([[] if visible else items, [window(not visible)],
                             items if visible else []])
            self.inner.read = lambda _: next(sequence)
            self.assertFalse(self.inner.sample(visible))
            self.assertEqual(self.info["focus"]["pending"], "layer-transition")

    def test_unmapped_role_is_pending_only_during_teardown(self):
        self.assertTrue(self.inner.sample(False))
        reset = [menu(layer="Background", keyboard_interactivity="None")]
        for before, after in ((reset, reset), (reset, []), ([], reset), ([menu()], reset)):
            sequence = iter([before, [window()], after])
            self.inner.read = lambda _: next(sequence)
            self.assertFalse(self.inner.sample(False, closing=True))
            self.assertEqual(self.info["focus"]["pending"], "layer-destroy")
        self.assertTrue(self.info["focus"]["unmap_reset_seen"])
        for args in (([window(False)], False), ([window()], True)):
            rows, expected = args
            sequence = iter([[], rows, []])
            self.inner.read = lambda _: next(sequence)
            self.assertEqual(self.inner.sample(False, closing=True), expected)
        self.assertNotIn("pending", self.info["focus"])

    def test_unmap_does_not_hide_wrong_identity_or_keyboard(self):
        self.assertTrue(self.inner.sample(False))
        reset = menu(layer="Background", keyboard_interactivity="None")
        self.data["Layers"] = [reset]
        for visible in (True, False):
            with self.assertRaisesRegex(f.Stop, "layer-identity"):
                self.inner.sample(visible)
        self.data["Windows"] = [window(id=31)]
        with self.assertRaisesRegex(f.Stop, "window-replaced"):
            self.inner.sample(False, closing=True)
        self.data["Windows"] = [window()]
        for bad in (dict(reset, namespace="other"), dict(reset, output="other"),
                    dict(reset, layer="Top"), dict(reset, keyboard_interactivity="Exclusive"),
                    dict(reset, keyboard_interactivity=None), menu(keyboard_interactivity="None")):
            self.data["Layers"] = [bad]
            with self.assertRaises(f.Stop):
                self.inner.sample(False, closing=True)

    def test_invalid_and_replaced_clients(self):
        self.assertTrue(self.inner.sample(False))
        for bad in ([], [window(), window(id=4)], [window(id=123)], [window(pid=53)],
                    [window(is_minimized=True)], [window(pid=True)], [window(pid=None)],
                    [window(id=True)], [window(id=-1)], [window(id=2**64)],
                    [window(is_focused=1)], [window(is_minimized=0)], [{}],
                    [window(layout={"window_size": [0, 600]})],
                    [window(layout={"window_size": [800, True]})]):
            self.data["Windows"] = bad
            with self.subTest(bad=bad), self.assertRaises(f.Stop) as err:
                self.inner.sample(False)
            self.assertEqual(f.reason(err.exception), str(err.exception))
        self.data["Windows"] = [window()]
        self.inner.session_id = lambda _: 61
        with self.assertRaisesRegex(f.Stop, "window-owner"):
            self.inner.sample(False)

        def gone(pid):
            raise ProcessLookupError("/private/data")

        self.inner.session_id = gone
        with self.assertRaisesRegex(f.Stop, "window-owner"):
            self.inner.sample(False)

    def test_exact_exclusive_layer_required(self):
        self.assertTrue(self.inner.sample(False))
        self.data["Windows"] = [window(False)]
        self.assertFalse(self.inner.sample(True))
        for wrong in ([menu(namespace="aurora-game-keyboard")], [menu(layer="Top")],
                      [menu(output="HEADLESS-1")], [menu(keyboard_interactivity="None")],
                      [menu(keyboard_interactivity="OnDemand")], [menu(), menu()],
                      [{"output": "winit"}], [None]):
            self.data["Layers"] = wrong
            with self.subTest(wrong=wrong), self.assertRaises(f.Stop):
                self.inner.sample(True)

    def test_final_authority_requires_all_observed_states(self):
        good = dict(initial=True, final=True, exclusive_unfocused=72, restored=5)
        self.assertTrue(f.focus_complete(good))
        for change in (dict(initial=1), dict(final=False), dict(exclusive_unfocused=71),
                       dict(restored=4), dict(restored=5.0), dict(pending="focus")):
            self.assertFalse(f.focus_complete(dict(good, **change)))


class Playback(unittest.TestCase):
    def play(self, issue=""):
        plan = {name: [("button", "guide")] + [("button", "step")]*(count - 2)
                      + [("button", "closed")] for name, count in f.ROUTES}
        if issue == "changed-plan":
            plan["tabs"].pop(1)
        visible = False
        self.info = f.initial()

        def exercise(state, log, app, guard, callback, progress):
            nonlocal visible
            for route, steps in plan.items():
                for _, target in steps:
                    if issue == "missing-present" and state["steps"] == 20:
                        raise RuntimeError("transition did not arrive")
                    state["steps"] += 1
                    if target == "closed":
                        visible = issue == "layer-leak"
                        state["released"] += int(issue != "missing-destroy")
                    else:
                        visible = issue != "wrong-display"
                        state["presented"] += 1
                    callback("unexpected" if issue == "wrong-target" else target)
                progress(route, len(steps))

        check = SimpleNamespace(ROUTES=plan, wait=wait, exercise=exercise)
        reset_seen = False

        def ask(query):
            nonlocal reset_seen
            if query == "Layers":
                if (issue in ("reset", "reset-stuck") and not visible
                        and self.info["focus"]["exclusive_unfocused"] == 9
                        and (not reset_seen or issue == "reset-stuck")):
                    reset_seen = True
                    return [menu(layer="Background", keyboard_interactivity="None")]
                return [menu()] if visible else []
            return [window(not visible)]

        inner = f.InnerFocus(self.info, ask, 51, lambda _: 51)
        self.assertTrue(inner.sample(False))
        if issue in ("reset", "reset-stuck"):
            check.wait = lambda predicate, *args: wait(lambda: predicate() or predicate(), *args)
        f.playback(check, self.info, None, None, None, inner)

    def test_second_close_requires_removal_and_same_window_focus(self):
        self.play("reset")
        self.assertTrue(self.info["focus"]["unmap_reset_seen"])
        self.assertEqual((self.info["steps"], self.info["presented"], self.info["released"]), (77, 72, 5))
        self.assertEqual(self.info["focus"]["restored"], 5)
        self.assertEqual(self.info["focus"]["exclusive_unfocused"], 72)
        with self.assertRaisesRegex(RuntimeError, "transition did not arrive"):
            self.play("reset-stuck")
        self.assertEqual((self.info["steps"], self.info["presented"], self.info["released"]), (11, 9, 2))
        self.assertEqual(self.info["focus"]["restored"], 1)
        self.assertEqual(self.info["focus"]["pending"], "layer-destroy")

    def test_all_77_and_five_teardowns(self):
        self.play()
        keys = ("routes", "steps", "presented", "released", "layer_opens")
        self.assertEqual([self.info[key] for key in keys], [5, 77, 72, 5, 5])
        self.assertNotIn("route", self.info)
        self.assertEqual(self.info["focus"]["exclusive_unfocused"], 72)
        self.assertEqual(self.info["focus"]["restored"], 5)

    def test_incomplete_or_wrong_target_is_never_success(self):
        for case in ("missing-destroy", "wrong-target", "layer-leak", "changed-plan",
                     "wrong-display", "missing-present"):
            with self.subTest(case=case), self.assertRaises(RuntimeError):
                self.play(case)
        self.assertEqual(self.info["steps"], 20)
        self.assertEqual(self.info["route"], "pinyin")
        self.assertEqual(self.info["route_step"], 5)


class Privacy(unittest.TestCase):
    def test_error_and_hints_do_not_echo_content(self):
        private = "/not/a/path " + "private-marker"
        for exc in (f.Stop(private), ValueError(private), RuntimeError(private), OSError(private)):
            self.assertNotIn("private", f.reason(exc))
        self.assertEqual(f.reason(RuntimeError("keyboard privacy")), "privacy-hit")
        self.assertEqual(f.hints(b"shared libraries " + private.encode()), ["loader"])

    def test_main_refuses_before_import_or_side_effects(self):
        capture = io.StringIO()
        with contextlib.ExitStack() as stack:
            stack.enter_context(patch.object(f.sys, "argv", ["fixture.py"]))
            stack.enter_context(patch.object(f, "boundary", side_effect=f.Stop("boundary")))
            load = stack.enter_context(patch.object(f.runpy, "run_path"))
            stack.enter_context(contextlib.redirect_stdout(capture))
            self.assertEqual(f.main(), 1)
            load.assert_not_called()
        self.assertEqual(json.loads(capture.getvalue())["failure"], "boundary")

    def test_audit_counts_only_and_required(self):
        class Log(io.BytesIO):
            def fileno(self):
                return 123

        @contextlib.contextmanager
        def audit(info, *streams):
            try:
                yield
            finally:
                counts = dict.fromkeys(f.COUNTS, 0)
                counts.update(log_files=len(streams), matched_files=matches, unexpected="/private/data")
                info["privacy"] = counts
                if matches:
                    raise RuntimeError("keyboard privacy")

        def trial(check, info, logs):
            info.update(renderer="gles", host_ready=True, clarion_ready=True,
                        host_window=True, native_wayland=True, client_in_clarion=True,
                        steps=77, presented=72, released=5, routes=5, layer_opens=5,
                        focus=dict(initial=True, exclusive_unfocused=72, restored=restored, final=True))
            logs["app"].write(b"aurora-layer-ui: step 123\n"*77)
            logs["app"].write(b"aurora-layer-present: step 123\n"*present)
            logs["app"].write(b"aurora-layer-release: unmap 123\n"*10 + b"/private/data\n")
            logs["vulkan"].write(FALLBACK)

        checker = SimpleNamespace(PORT=f.RUN / "aurora-menu-probe", RUN=f.RUN,
                                  APP=f.APP.parent, audit_private_home=audit,
                                  read=lambda stream: stream.getvalue())
        with contextlib.ExitStack() as stack:
            stack.enter_context(patch.object(f, "nested_trial", side_effect=trial))
            stack.enter_context(patch.object(f.tempfile, "TemporaryFile", side_effect=lambda **kw: Log()))
            stack.enter_context(patch.object(f.os, "fstat", return_value=SimpleNamespace(st_size=42)))
            for matches, present, restored in ((0, 72, 5), (1, 72, 5), (0, 71, 5), (0, 72, 4)):
                info = f.initial()
                if matches:
                    with self.assertRaisesRegex(RuntimeError, "^keyboard privacy$"):
                        f.run(checker, info)
                elif restored != 5:
                    with self.assertRaisesRegex(f.Stop, "^focus-incomplete$"):
                        f.run(checker, info)
                elif present != 72:
                    with self.assertRaisesRegex(f.Stop, "^incomplete-replay$"):
                        f.run(checker, info)
                else:
                    f.run(checker, info)
                self.assertNotIn("private", json.dumps(info))
                self.assertEqual(info["privacy"]["matched_files"], matches)
                self.assertEqual(info["events"]["present"], present)
                self.assertEqual(info["ok"], not matches and present == 72 and restored == 5)



class SyntheticGuest(unittest.TestCase):
    def simulate(self, issue=""):
        class Log(io.BytesIO):
            def fileno(self):
                return 15

        def proc(pid):
            return SimpleNamespace(pid=pid, poll=lambda: None)

        @contextlib.contextmanager
        def start(argv, env, log):
            if argv[0] == "/app/clarion":
                self.assertEqual(env["WAYLAND_DISPLAY"], "wayland-1")
                log.write(VULKAN + NATIVE + LISTEN)
                yield proc(45)
            else:
                yield proc(43 if argv[0].endswith("sway") else 42)

        @contextlib.contextmanager
        def application(env, log):
            self.assertEqual(env["WAYLAND_DISPLAY"], "wayland-0")
            log.write(b"Aurora: native Wayland viewport confirmed\n")
            yield proc(51)

        def ask(path, nested, query):
            self.assertEqual(path.name, "clarion.wayland-0.45.sock")
            self.assertEqual(nested.pid, 45)
            focused = not active
            win = window(focused)
            if issue == "stolen" and tick == 24:
                win["is_focused"] = True
            elif issue == "reopen" and tick == 4:
                win["id"] += 1
            elif issue == "close-unfocused" and tick == 11:
                win["is_focused"] = False
            elif issue == "outer-only":
                win["is_focused"] = False
            return {"Outputs": {"winit": {"model": "Winit", "name": "winit"}},
                    "Windows": [win], "Layers": [menu()]*active}[query]

        active = tick = 0
        plan = {name: [("key", "guide")] + [("key", "step")]*(n-2)
                      + [("key", "closed")] for name, n in f.ROUTES}

        def exercise(state, log, app, guard, capture, progress):
            nonlocal active, tick
            for name, route in plan.items():
                for _, label in route:
                    guard.poll()
                    tick += 1
                    active = int(label != "closed")
                    state["steps"] += 1
                    state["presented" if active else "released"] += 1
                    capture(label)
                progress(name, len(route))

        checker = SimpleNamespace(start=start, PORT=f.RUN/"aurora-menu-probe",
                                  wait=wait, read=lambda log: log.getvalue(),
                                  exercise=exercise, ROUTES=plan)
        streams = {k: Log() for k in ("app", "host", "registry", "bus", "gles", "vulkan")}
        report = f.initial()
        with contextlib.ExitStack() as stack:
            def mock(obj, key, **kwargs):
                return stack.enter_context(patch.object(obj, key, create=True, **kwargs))
            mock(f.os, "getsid", return_value=51)
            mock(f.os, "fstat", return_value=SimpleNamespace(st_size=123))
            mock(f, "peer", side_effect=lambda *a: contextlib.nullcontext())
            mock(f, "mapped_by_sway", return_value=True)
            mock(f, "single_socket", return_value=f.RUN / "wayland-1")
            mock(f, "request", side_effect=ask)
            mock(f, "is_owned_socket", return_value=True)
            mock(f, "application", side_effect=application)
            mock(f.time, "sleep", side_effect=AssertionError("fixed delay"))
            mock(f.subprocess, "Popen", side_effect=AssertionError("unexpected launch"))
            registry = mock(f.subprocess, "run", return_value=SimpleNamespace(returncode=0))
            mock(Path, "mkdir")
            mock(Path, "write_text")
            f.nested_trial(checker, report, streams)
            registry.assert_called_once()
            self.assertEqual(registry.call_args.args[0], ["/usr/bin/wayland-info"])
        self.assertEqual((report["steps"], report["presented"], report["released"]), (77,72,5))
        self.assertTrue(report["client_in_clarion"] and report["host_window"])
        self.assertTrue(f.focus_complete(report["focus"]))
        self.assertFalse(report["ok"])  # Privacy audit has not run.
        self.assertEqual(report["stage"], "privacy")

    def test_complete_guest_wiring_without_subprocesses_or_files(self):
        self.simulate()

    def test_outer_mapping_does_not_mask_stolen_focus_or_window_replacement(self):
        for issue, code in (("stolen", "menu-focus-lost"), ("reopen", "window-replaced"),
                            ("close-unfocused", "transition did not arrive"),
                            ("outer-only", "transition did not arrive")):
            with self.subTest(issue=issue), self.assertRaisesRegex(RuntimeError, code):
                self.simulate(issue)


if __name__ == "__main__":
    unittest.main()
