"""Wayland trace and layer tests without a display, driver or real home."""

import json
import os
import runpy
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

methods = runpy.run_path(str(Path(__file__).with_name("odin3-layer-test.py")))
scan = runpy.run_path(str(Path(__file__).with_name("odin3-scanout-test.py")))
clock = methods["attach_clock"]
Switch = methods["SwitchTrial"]


class Layer(unittest.TestCase):
    def test_modern_and_classic_timestamps(self):
        traces = [
            "".join(
                f"[{ts}] -> wl_surface#7.attach(wl_buffer#23, 0, 0)\n" for ts in times
            )
            for times in (
                [f"12:12:{i * 0.01:09.6f}" for i in range(80)],
                [f"{i * 10:.3f}" for i in range(80)],
            )
        ]
        for raw in traces:
            self.assertEqual(
                clock(raw), {"count": 47, "hz": 100.0, "ms": [10.0, 10.0, 10.0]}
            )
            self.assertIsNone(clock(raw + raw))
            self.assertIsNone(clock(raw[:100]))
            trace = methods["inspect_trace"](raw)
            self.assertEqual(trace["attaches"], 80)
            self.assertEqual(trace["feedback"], 0)

    def test_no_success_from_library_mapping_alone(self):
        check = methods["checks"]
        record = {
            "exit": 0,
            "mode": "both",
            "frames_requested": 120,
            "game_layer": True,
            "server_layer_absent": True,
            "trace": {
                "faults": {"llvmpipe": 0},
                "dmabuf": {"1920x1080": 3},
                "attaches": 234,
            },
            "status": {},
        }
        self.assertFalse(all(check(record).values()))
        record["status"].update(
            fg_backend="odin",
            fg_active=True,
            sgsr_active=True,
            actual_gen_frames=100,
            render_width=1280,
            render_height=720,
            output_width=1920,
            output_height=1080,
        )
        self.assertTrue(all(check(record).values()))
        record["trace"]["attaches"] = 120
        self.assertFalse(check(record)["submission"])
        record["trace"]["dmabuf"]["1280x720"] = 3
        self.assertFalse(check(record)["output_size"])
        record["transitions"] = []
        self.assertFalse(check(record)["hot_reload"])

    def test_focus_needs_one_visible_fullscreen_game(self):
        check = methods["game_focused"]
        leaf = {"pid": 789, "focused": True, "visible": True, "fullscreen_mode": 1}
        tree = {"nodes": [{"floating_nodes": [leaf]}]}
        self.assertTrue(check(tree, 789))
        self.assertFalse(check(tree, 100))
        self.assertFalse(check({"nodes": [leaf, leaf]}, 789))
        for field in ["visible", "focused", "fullscreen_mode"]:
            self.assertFalse(check(dict(leaf, **{field: 0}), 789))

    def test_return_requires_following_frames_and_focus_evidence(self):
        check = methods["checks"]
        r = {
            "scope": "virtual",
            "mode": "both",
            "frames_requested": 420,
            "game_layer": True,
            "server_layer_absent": True,
            "exit": 0,
            "trace": {"faults": {}, "attaches": 820, "dmabuf": {"1920x1080": 3}},
            "status": {
                "fg_backend": "odin",
                "fg_active": True,
                "sgsr_active": True,
                "actual_gen_frames": 400,
                "render_width": 1280,
                "render_height": 720,
                "output_width": 1920,
                "output_height": 1080,
            },
            "compositor": "sway-vk",
            "drawer": [[label, 20] for _, label in scan["DECKY_ROUTE"]],
        }
        self.assertFalse(check(r)["resumed_submissions"])
        r.update(attaches_after_close=90, game_focus=[True, False])
        self.assertFalse(check(r)["game_focused"])
        base = {"fd": 36, "children": 0}
        r.update(game_focus=[True, True], drawer_resources=[base, base])
        self.assertFalse(check(r)["fixtures_unchanged"])
        r["fixtures_unchanged"] = True
        self.assertTrue(all(check(r).values()))
        for leaked in [dict(base, fd=37), dict(base, children=1), {}]:
            trial = dict(r, drawer_resources=[base, leaked])
            self.assertFalse(check(trial)["resources_released"])
        no_children = dict(base, children=None)
        self.assertTrue(check(dict(r, drawer_resources=[no_children] * 2))["resources_released"])
        self.assertFalse(check(dict(r, scope="panel"))["virtual_layer"])
        self.assertFalse(check(dict(r, status={}))["generated"])
        skipped = [event for event in r["drawer"] if event[0] != "plugin-changed"]
        self.assertFalse(check(dict(r, drawer=skipped))["live_drawer"])
        r["compositor"] = "kwin"
        r["game_focus"] = [False, True]
        self.assertFalse(check(r)["game_focused"])

    def test_hot_reload_is_driven_by_fresh_reports(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder).resolve()
            with patch.dict(Switch.tick.__globals__, LIVE=root):
                profile = root / "999901.json"
                profile.write_text(
                    json.dumps(
                        {"multiplier": 2, "fg_enabled": True, "other": "preserve"}
                    )
                )
                report = root / "status-999901.json"
                switch = Switch()
                switch.tick(1)
                self.assertFalse(switch.readings)
                for step, (on, value) in enumerate(Switch.steps):
                    current = json.loads(profile.read_bytes())
                    self.assertEqual(current["fg_enabled"], on)
                    self.assertEqual(current["other"], "preserve")
                    if value:
                        self.assertEqual(current["multiplier"], value)
                    report.write_text(
                        json.dumps(
                            {
                                "app_id": "999901",
                                "multiplier": value or 1,
                                "fg_active": on,
                                "sgsr_active": True,
                                "output_width": 1920,
                                "output_height": 1080,
                            }
                        )
                    )
                    # Give consecutive frames distinct modification times even
                    # on filesystems with coarse timestamps.
                    os.utime(report, (100 + step, 100 + step))
                    switch.tick(2 + step)
                    self.assertEqual(len(switch.readings), step + 1)
                    switch.tick(2.9 + step)
                    self.assertEqual(len(switch.readings), step + 1)


class Decky(unittest.TestCase):
    def test_virtual_only_aliases_and_shared_route(self):
        main = scan["main"]
        expected = (
            ("quick", "system"), ("prev", "decky"), ("plugin", "plugin"),
            ("activate", "plugin-changed"), ("back", "decky"), ("back", "closed"),
        )
        self.assertEqual(scan["DECKY_ROUTE"], expected)
        for option in ("--decky", "--lsfg"):
            def sandbox(root, args):
                self.assertTrue(args.stress and args.pages and args.decky)
                forwarded = scan["switches"](args)
                self.assertIn("--decky", forwarded)
                self.assertNotIn("--lsfg", forwarded)
                return ["isolated-test"]

            with (
                patch.object(os, "geteuid", return_value=1000, create=True),
                patch.dict(main.__globals__, sandbox=sandbox),
                patch.object(scan["subprocess"], "run") as run,
            ):
                with patch("sys.argv", ["probe", ".", "sway", "--panel", option]):
                    with self.assertRaisesRegex(RuntimeError, "virtual"):
                        main()
                run.assert_not_called()
                with patch("sys.argv", ["probe", ".", "sway", "--rehearse", option]):
                    main()
                run.assert_called_once_with(["isolated-test"], check=False, timeout=60)

    def test_layer_aliases_keep_real_vulkan_conditions(self):
        main = methods["main"]
        for option in ("--drawer", "--decky", "--lsfg"):
            with (
                patch.object(os, "geteuid", return_value=1000, create=True),
                patch.dict(main.__globals__, outer=lambda args: args.drawer),
                patch("sys.argv", ["probe", ".", "kwin", "both", option, "--frames", "420"]),
            ):
                self.assertTrue(main())
                for args in (
                    ["probe", ".", "kwin", "off", option, "--frames", "420"],
                    ["probe", ".", "kwin", "both", option, "--frames", "420", "--switch"],
                    ["probe", ".", "kwin", "both", option],
                ):
                    with patch("sys.argv", args), self.assertRaises(RuntimeError):
                        main()

    def test_nested_runtime_requires_host_and_readable_outer_mounts(self):
        verify = scan["decky_runtime"]
        accessed = set()

        def access(path, mode):
            accessed.add(path.as_posix())
            return path.as_posix() != "/etc/ld.so.cache"

        with (
            patch.dict(os.environ, HOME="/tmp/home"),
            patch.object(Path, "is_file", return_value=True),
            patch.object(Path, "is_dir", return_value=True),
            patch.object(os, "access", side_effect=access) as readable,
        ):
            with self.assertRaisesRegex(RuntimeError, "ld.so.cache"):
                verify()
            self.assertTrue({"/usr", "/etc/fonts"} <= accessed)
            readable.side_effect = None
            readable.return_value = True
            verify()
            checked = {call.args[0].as_posix() for call in readable.call_args_list}
            for name in ("host.js", "bridge.py", "start-host"):
                self.assertIn("/app/Aurora/libexec/decky/" + name, checked)

    def test_drawer_waits_for_actual_vulkan_generation(self):
        drawer = methods["LiveDrawer"].__new__(methods["LiveDrawer"])
        drawer.events = []
        drawer.configure_fullscreen = False
        drawer.observe = Mock()
        for incomplete in (
            {},
            {"fg_active": True, "sgsr_active": True, "actual_gen_frames": 0},
            {"fg_active": False, "sgsr_active": True, "actual_gen_frames": 5},
            {"fg_active": True, "sgsr_active": False, "actual_gen_frames": 5},
        ):
            with patch.dict(drawer.tick.__globals__, report_status=lambda: incomplete):
                drawer.tick(Mock(), Mock())
        drawer.observe.assert_not_called()

    def test_drawer_waits_for_child_and_descriptor_release(self):
        released = scan["decky_released"]
        base = {"fd": 36, "children": 0}
        for after in (dict(base, fd=37), dict(base, children=1), dict(base, children=None)):
            with patch.dict(released.__globals__, decky_usage=lambda pid: after):
                self.assertIsNone(released(42, base))
        with patch.dict(released.__globals__, decky_usage=lambda pid: base):
            self.assertEqual(released(42, base), base)

    def test_synthetic_esm_is_the_only_fixture_and_must_stay_unchanged(self):
        fixture = scan["decky_fixture"]
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            with (
                patch.object(Path, "home", return_value=root),
                patch.dict(fixture.__globals__, sandbox_check=Mock(), decky_runtime=Mock()),
            ):
                verify = fixture()
                with self.assertRaises(FileExistsError):
                    fixture()
            plugin = root / "homebrew/plugins/aurora-probe"
            self.assertEqual(
                {file for file in root.rglob("*") if file.is_file()},
                {plugin / n for n in ("plugin.json", "package.json", "dist/index.js")},
            )
            self.assertEqual(json.loads((plugin / "plugin.json").read_bytes()),
                             {"name": "Aurora Probe", "api_version": 1, "flags": []})
            self.assertEqual(json.loads((plugin / "package.json").read_bytes()),
                             {"version": "1.0.0", "type": "module"})
            entry = plugin / "dist/index.js"
            source = entry.read_bytes()
            for value in (b"export default function", b"window.SP_REACT", b"window.DFL",
                          b"ButtonItem", b"onClick", b"setChanged(true)"):
                self.assertIn(value, source)
            verify()
            entry.write_bytes(source + b" ")
            with self.assertRaisesRegex(RuntimeError, "changed"):
                verify()

    def test_nonisolated_home_is_rejected_before_writing(self):
        with tempfile.TemporaryDirectory() as folder, patch.object(
            Path, "home", return_value=Path(folder)
        ):
            with self.assertRaisesRegex(RuntimeError, "disposable"):
                scan["decky_fixture"]()
            self.assertFalse(list(Path(folder).iterdir()))

    def test_pending_never_counts_as_a_presented_plugin(self):
        drawer = methods["LiveDrawer"].__new__(methods["LiveDrawer"])
        drawer.pad = Mock()
        drawer.app = Mock()
        drawer.app.poll.return_value = None
        drawer.events = []
        drawer.warming = False
        pending = b"aurora-layer-ui: plugin-pending 150\n"

        def wait(ack, seconds):
            self.assertEqual(seconds, 9)
            self.assertIsNone(ack())
            return ack()

        drawer.tools = {"ready": wait}
        with (
            tempfile.TemporaryFile() as drawer.log,
            patch.object(os, "pread", create=True, side_effect=[
                pending, pending + b"aurora-layer-present: plugin 200\n", pending
            ]),
            patch.object(methods["time"], "monotonic_ns", return_value=100),
        ):
            drawer.send("plugin", "plugin", drawer.app)
        self.assertTrue(drawer.warming)
        self.assertEqual(drawer.events[0][0], "plugin")
        drawer.pad.send.assert_called_once_with(b"plugin")


if __name__ == "__main__":
    unittest.main()
