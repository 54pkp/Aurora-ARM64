"""Synthetic offline regression cases. No installed plugin or runtime required."""

import contextlib
import io
import json
import runpy
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

TOOL = Path(__file__).with_name("odin3-decky-audit.py")
MODULE = runpy.run_path(str(TOOL))
audit = MODULE["audit"]
scan = MODULE["scan"]

HEADER = f"""
const manifest = {{name: 'Test + Panel'}};
const API_VERSION = 2;
const link = window.{MODULE['INIT']};
let bridge;
try {{ bridge = link.connect(API_VERSION, manifest.name); }}
catch {{ bridge = link.connect(1, manifest.name); }}
"""


def inspect(body):
    return audit((HEADER + body).encode())


class FrontendTests(unittest.TestCase):
    def test_connections_and_first_reference(self):
        result = inspect("""
          const request = bridge.call;
          request('get_demo', false);
          request('get_demo', true);
          bridge.call("set_demo");
          DFL.Router?.MainRunningApp;
          SP_JSX.jsx(DFL.ButtonItem, {});
          window.SteamClient?.Settings.GetCurrentLanguage();
        """)
        self.assertEqual(result["name"], "Test + Panel")
        self.assertEqual(result["connect"], [
            {"line": 6, "target": "Test + Panel", "version": 2},
            {"line": 7, "target": "Test + Panel", "version": 1},
        ])
        f = result["first_line"]
        self.assertEqual(f["rpc"], {"get_demo": 10, "set_demo": 12})
        self.assertEqual(f["dfl"], {"DFL.Router.MainRunningApp": 13, "DFL.ButtonItem": 14})
        self.assertEqual(f["steam"], {"SteamClient.Settings.GetCurrentLanguage": 15})
        self.assertEqual(f["runtime"], {"SP_JSX.jsx": 14})
        self.assertIsNone(result["inference"])

    def test_skip_literals_comments_and_non_api_calls(self):
        result = inspect(r"""
          const call = bridge.call;
          // call('from_comment')
          /* DFL.Fake
             call('multiline') */
          const pattern = /DFL.Hidden|call('regex')/;
          const text = "call('text') \" DFL.Title";
          let tpl = `call('template') ${fn({key: `${DFL.Field}`})}`;
          Object.prototype.toString.call('other');
          call("real");
        """)
        f = result["first_line"]
        self.assertEqual(set(f["rpc"]), {"real"})
        self.assertEqual(set(f["dfl"]), {"DFL.Field"})

    def test_factories_and_unresolved_dynamic_names(self):
        result = inspect("""
          const callable = bridge.callable;
          function wrap(name) {
            const fn = callable(name);
            return fn;
          }
          const actions = {run: wrap("read_status")};
          callable('another');
          callable(name);
          callable("prefix_" + variable);
          callable('https://invalid.invalid/');
          const api = {};
          api.setMode(7);
        """)
        f = result["first_line"]
        self.assertEqual(set(f["rpc"]), {"read_status", "another"})
        self.assertEqual(len(f["unresolved"]), 3)
        self.assertNotIn("invalid.invalid", json.dumps(result))

    def test_cross_plugin_and_loader_are_separate(self):
        f = inspect("""
          const target = 'Other Panel';
          const peer = link.connect(2, target);
          const backend = window.DeckyBackend;
          peer.call("patch", []);
          const forwarded = peer.callable;
          forwarded("inspect");
          bridge.call("read");
          backend.call("loader/action", target);
        """)["first_line"]
        self.assertEqual(set(f["rpc"]), {"read"})
        self.assertEqual(set(f["cross_plugin"]), {"Other Panel.patch", "Other Panel.inspect"})
        self.assertEqual(set(f["loader_routes"]), {"loader/action"})

    def test_events_routes_lifetime_and_io(self):
        f = inspect("""
          const hook = bridge.routerHook;
          const listen = bridge.addEventListener;
          listen("ready", handler);
          window.addEventListener("focus", handler);
          hook.addRoute("/test", view);
          DFL.Router.Navigate("/test/child");
          const pages = [{route: "/test/" + flavor}];
          function onDismount() {hook.removeRoute("/test");}
          new WebSocket('ws://invalid.invalid/');
          setTimeout(fn, 1000);
        """)["first_line"]
        self.assertEqual(set(f["events"]), {"addEventListener ready"})
        self.assertEqual(set(f["routes"]), {
            "addRoute /test", "removeRoute /test", "Navigate /test/child", "page /test/*",
        })
        self.assertIn("new WebSocket", f["io"])
        self.assertIn("onDismount", f["lifecycle"])
        self.assertIn("setTimeout", f["lifecycle"])
        self.assertNotIn("invalid.invalid", json.dumps(f))

    def test_exact_digest_required_for_inference(self):
        raw = (HEADER + "bridge.call('read'); bridge.call('write');").encode()
        digest = audit(raw)["sha256"]
        review = ("Test + Panel", 2, "read", "", "")
        with patch.dict(MODULE["REVIEWS"], {digest: review}, clear=True):
            inference = audit(raw)["inference"]
            self.assertEqual(inference["startup_read_candidates"], ["read"])
            self.assertEqual(inference["other_rpc_needs_review"], ["write"])
            self.assertIsNone(audit(raw + b"\n")["inference"])

    def test_partial_names_are_not_literal_routes_or_events(self):
        f = inspect("""
          const hook = bridge.routerHook;
          const listen = bridge.addEventListener;
          const backend = window.DeckyBackend;
          hook.addRoute("/view/" + id, render);
          listen("event_" + id, handler);
          backend.call("loader/" + operation, id);
        """)["first_line"]
        self.assertEqual(set(f["routes"]), {"addRoute ?"})
        self.assertEqual(set(f["events"]), {"addEventListener ?"})
        self.assertEqual(set(f["loader_routes"]), {"?"})

    def test_invalid_input(self):
        for raw in [b"\xff", b"/*", b"'unterminated", b"`unterminated"]:
            with self.subTest(raw=raw), self.assertRaises(ValueError):
                audit(raw)


class DirectoryTests(unittest.TestCase):
    def test_no_recursion_stable_order_and_no_evaluation(self):
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory)
            with self.assertRaises(ValueError):
                scan(base)
            (base / "nested").mkdir()
            (base / "nested" / "bad.js").write_bytes(b"\xff")
            (base / "z.js").write_text("throw new Error('must never run')", encoding="utf8")
            (base / "A.js").write_bytes(b"\xef\xbb\xbf" + HEADER.encode())
            report = scan(base)
            self.assertEqual([p["name"] for p in report["plugins"]], ["Test + Panel", None])
            self.assertEqual(report, scan(base))
            with self.assertRaises(ValueError):
                scan(base, verify_nine=True)
            with patch.object(sys, "argv", [str(TOOL), directory]):
                with contextlib.redirect_stdout(io.StringIO()) as out:
                    MODULE["main"]()
                self.assertEqual(json.loads(out.getvalue()), report)

    def test_strict_mode_rejects_duplicate_or_changed_bytes(self):
        raw = HEADER.encode()
        digest = audit(raw)["sha256"]
        review = ("Test + Panel", 0, "", "", "")
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory)
            with patch.dict(MODULE["REVIEWS"], {digest: review}, clear=True):
                sample = base / "a.js"
                sample.write_bytes(raw)
                self.assertEqual(len(scan(base, verify_nine=True)["plugins"]), 1)
                sample.write_bytes(raw + b"\n")
                with self.assertRaises(ValueError):
                    scan(base, verify_nine=True)
                sample.write_bytes(raw)
                (base / "b.js").write_bytes(raw)
                with self.assertRaises(ValueError):
                    scan(base, verify_nine=True)

    def test_size_limit(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "large.js"
            with path.open("wb") as handle:
                handle.truncate(MODULE["MAX_SIZE"] + 1)
            with self.assertRaises(ValueError):
                scan(path.parent)


if __name__ == "__main__":
    unittest.main()
