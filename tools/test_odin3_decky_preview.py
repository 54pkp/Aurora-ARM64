"""Offline preview tests. The child is a Python pipe peer, never WebKit or a plugin."""

import asyncio
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import runpy
import sys
import tempfile
import unittest

preview = runpy.run_path(str(Path(__file__).with_name("odin3-decky-preview.py")))
DATA = preview["DATA"]
NPU = preview["NPU"]

# No JavaScript, installed assets, display, network, or inherited user environment.
PEER = r"""
import json, struct, sys, time, zlib
mode = sys.argv[1]
def read():
    return json.loads(sys.stdin.buffer.readline())
def emit(kind, **data):
    line = json.dumps(dict(type=kind, **data)).encode() + b"\n"
    sys.stdout.buffer.write(line)
    sys.stdout.buffer.flush()
def chunk(tag, value):
    return struct.pack(">I",len(value)) + tag + value + struct.pack(">I",zlib.crc32(tag+value))
def frame():
    header = struct.pack(">IIBBBBB", 590,694,8,0,0,0,0)
    raw = (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header)
           + chunk(b"IDAT", zlib.compress(bytes(591*694))) + chunk(b"IEND", b""))
    emit("frame", bytes=len(raw))
    sys.stdout.buffer.write(raw[:20])
    sys.stdout.buffer.flush()
    time.sleep(.01)
    sys.stdout.buffer.write(raw[20:])
    sys.stdout.buffer.flush()
if mode == "blocked":
    time.sleep(10)
    sys.exit(1)
assert read()["action"] == "boot"
print("untrusted-stderr", file=sys.stderr)
if mode == "early":
    sys.exit(0)
if mode == "hang":
    time.sleep(10)
if mode == "large":
    emit("frame", bytes=99999999)
elif mode == "partial":
    emit("frame", bytes=100)
    sys.exit(1)
elif mode == "error":
    emit("error", message="untrusted-message")
elif mode == "bad":
    emit("unknown-private-event")
else:
    if mode != "unmounted": emit("mounted")
    emit("warning", message="untrusted-message")
    if mode == "reject":
        emit("call", id=1, method="untrusted-method", args=["untrusted-arg"])
        assert read()["data"] == {"id":1,"error":"Unavailable in isolated preview"}
    if mode == "rpc":
        emit("service", id=1, method="get_compat_tools", args={})
        assert read()["data"] == {"id":1,"result":[]}
        emit("call", id=2, method="check_updates", args=[False])
        assert read()["data"] == {"id":2,"result":None}
        for secret in [True, False]:
            emit("keyboard", id=3, secret=secret, inputType="text", value="")
            answer=read()
            assert answer["action"] == "input"
            if secret:
                assert answer["data"] == {"id":3,"cancel":True}
            else:
                assert answer["data"]["caret"] == 3
    frame()
    if mode == "keys":
        assert read()["action"] == "key"
        frame()
        assert read()["action"] == "pointer"
        frame()
assert read()["action"] == "dispose"
if mode == "slow_exit":
    time.sleep(15)
if mode == "flood":
    sys.stdout.buffer.write(bytes(3*1024*1024))
    sys.stdout.buffer.flush()
if mode == "nonzero":
    sys.exit(7)
"""


class Inputs(unittest.TestCase):
    def setUp(self):
        private = tempfile.TemporaryDirectory()
        self.addCleanup(private.cleanup)
        self.root = Path(private.name)
        self.file = self.root / "sample.mjs"
        self.file.write_bytes(b"placeholder")
        self.item = dict(file=self.file.name, name=NPU, version="test",
                         sha256=hashlib.sha256(self.file.read_bytes()).hexdigest())
        self.manifest = self.root / "inventory.json"
        self.args = ["--check", "--root", str(self.root), "--manifest", str(self.manifest)]

    def check(self, success, items=None):
        self.manifest.write_text(json.dumps(items or [self.item]), encoding="utf8")
        with contextlib.redirect_stdout(io.StringIO()) as out:
            code = preview["main"](self.args)
        self.assertEqual(code, 0 if success else 2)
        self.assertNotIn(str(self.root), out.getvalue())
        self.assertNotIn(self.file.name, out.getvalue())
        self.assertNotIn(self.item["sha256"], out.getvalue())
        return json.loads(out.getvalue())

    def test_check_only_and_legacy_inventory(self):
        self.assertEqual(self.check(True), {"count": 1, "status": "checked"})
        folder = self.root / "Original" / "dist"
        folder.mkdir(parents=True)
        (folder / "index.js").write_bytes(self.file.read_bytes())
        self.check(True, [["Original", self.item["sha256"], NPU, "test", []]])

    def test_changed_content_and_duplicate_json(self):
        self.file.write_bytes(b"changed")
        self.check(False)
        for raw in [b'{"x":0,"x":1}', b"NaN", b"1e999", b"\xff"]:
            with self.assertRaises(ValueError):
                preview["decode"](raw)

    def test_reject_unsafe_input(self):
        for file in ("../index.js", "/index.js", "C:/index.js", "//share/index.js", "a\\b.js"):
            self.check(False, [dict(self.item, file=file)])
        for step in ["dispose", {"x": 591, "y": 1}, ["boot", {}], {"x": False, "y": 0}]:
            self.check(False, [dict(self.item, steps=[step])])
        self.check(False, [dict(self.item, name="services")])
        self.check(False, [dict(self.item, sha256="invalid")])

    def test_symlink(self):
        link = self.root / "alias.js"
        try:
            link.symlink_to(self.file)
        except OSError:
            self.skipTest("symlink creation unavailable")
        self.check(False, [dict(self.item, file=link.name)])

    def test_fixture_and_context_consistency(self):
        names, _, context = preview["load_data"](DATA)
        self.assertEqual(len(names), 10)
        self.check(True)
        entry = next(preview["entries"](self.root, self.manifest))
        self.assertIs(preview["boot"](entry, context)["readOnly"], True)
        for file in DATA.glob("*.json"):
            (self.root / file.name).write_bytes(file.read_bytes())
        path = self.root / "context.json"
        for bad in [dict(context, account="private"), dict(context, game={"appid": 99, "display_name": "test"})]:
            path.write_text(json.dumps(bad), encoding="utf8")
            with self.assertRaises(ValueError):
                preview["load_data"](self.root)

    def test_data_cannot_enable_writes_for_npu_or_services(self):
        for table, method in [(NPU, "set_npu_profile"), ("services", "set_setting"),
                              ("Decky Clash ARM64", "restore_subscriptions"),
                              ("Vela", "reset_model"), ("LSFG-VK + SGSR", "set_profile")]:
            for file in DATA.glob("*.json"):
                data = json.loads(file.read_bytes())
                if file.name == "fixtures.json":
                    data[table][method] = True
                if file.name == "arguments.json":
                    data[table][method] = [[True]] if table == NPU else [{}]
                (self.root / file.name).write_text(json.dumps(data), encoding="utf8")
            with self.assertRaises(ValueError):
                preview["load_data"](self.root)

    def test_method_kind_and_exact_json_types(self):
        _, allowed, _ = preview["load_data"](DATA)
        def resolve(method, args, kind="call", panel="Armada Store"):
            msg = dict(id=1, method=method, args=args, type=kind)
            return preview["reply"](msg, panel, allowed)
        self.assertIsNone(resolve("check_updates", [False])["result"])
        for args in ([0], [True], [None], [], {}, None):
            self.assertIn("error", resolve("check_updates", args))
        self.assertIn("error", resolve("get_resolution", {"appid": 11}))
        self.assertIn("error", resolve("get_resolution", {"appid": 11.0}, "service"))
        self.assertIn("error", resolve("get_resolution", {"appid": 11, "x": 0}, "service"))
        self.assertEqual(resolve("get_resolution", {"appid": 11}, "service")["result"], "Default")
        self.assertIn("error", resolve("set_npu_profile", [], panel=NPU))
        self.assertIn("error", resolve("get_npu_status", []))
        self.assertIn("result", resolve("get_npu_status", [], panel=NPU))

    def test_npu_and_clash_cannot_borrow_another_read_boundary(self):
        _, allowed, _ = preview["load_data"](DATA)
        for name in (NPU, "odin3-npu-power", "Odin3NpuPower", "Decky Clash ARM64", "decky-clash"):
            msg = dict(id=1, type="service", method="get_resolution", args={"appid": 11})
            self.assertIn("error", preview["reply"](msg, name, allowed))
        name = "odin3-npu-power"
        msg = dict(id=2, type="call", method="write", args=[])
        self.assertIn("error", preview["reply"](msg, name, {(name, "write", b"[]"): True}))

    def test_subscription_backup_dry_run_stays_in_memory_and_redacts_values(self):
        items = {"synthetic-label": {"enabled": True, "entry": "not-for-reporting"}}
        before = json.dumps(items, sort_keys=True)
        archive = preview["subscription_archive"](items)
        self.assertTrue(preview["compare_subscription_archive"](archive, items))
        self.assertFalse(preview["compare_subscription_archive"](archive, {}))
        with self.assertRaises(ValueError):
            preview["compare_subscription_archive"](b'{"format":true,"subscriptions":{}}', items)
        msg = dict(id=1, type="call", method="get_subscription_list", args=[])
        seen = {}
        preview["observe"]("Decky Clash ARM64", msg, items, seen)
        self.assertEqual(seen, {"clash_archive": "nonempty_fixture_roundtrip"})
        self.assertEqual(before, json.dumps(items, sort_keys=True))

    def test_lsfg_global_never_masquerades_as_an_app_snapshot(self):
        panel, method = "LSFG-VK + SGSR", "get_panel_state"
        msg = dict(id=1, type="call", method=method, args=[11])
        _, allowed, _ = preview["load_data"](DATA)
        self.assertIn("error", preview["reply"](msg, panel, allowed))
        for file in DATA.glob("*.json"):
            data = json.loads(file.read_bytes())
            if file.name == "fixtures.json":
                data[panel][method] = {"by_app": {
                    "0": {"app_id": 0, "profile": {"odin_model": "global-stub"}},
                    "11": {"app_id": 11, "profile": {"odin_model": "off"}, "has_app_override": False}}}
            (self.root / file.name).write_text(json.dumps(data), encoding="utf8")
        _, allowed, _ = preview["load_data"](self.root)
        seen = {}
        for scope in (0, 11):
            msg["args"] = [scope]
            value = preview["reply"](msg, panel, allowed)["result"]
            self.assertEqual(value["app_id"], scope)
            preview["observe"](panel, msg, value, seen)
        self.assertEqual(seen, {"lsfg_global_model": "reported", "lsfg_app_model": "off",
                                "lsfg_app_override": "not_set"})

    def test_paused_is_not_liveness_and_resolution_is_not_a_reset(self):
        msg = dict(id=1, type="call", method="game_state", args=["11", "Default", ""])
        seen = {}
        preview["observe"]("Vela", msg, {"ok": True, "data": {"paused_all": False, "running": False,
                                                               "model": "sample-name"}}, seen)
        self.assertEqual(seen, {"vela_global_pause": "not_paused", "vela_app_model": "reported"})
        res = dict(id=2, type="service", method="get_resolution", args={"appid": 11})
        preview["observe"]("Vela", res, None, seen)
        self.assertEqual(seen["app_resolution"], "no_override")
        self.assertNotIn("reset", seen)
        for bad in ("any", "0001x2", "65536x1", True, 0):
            self.assertFalse(preview["resolution_value"](bad))
        for good in ("Default", "Native", None, "1200x800"):
            self.assertTrue(preview["resolution_value"](good))

    def test_unknown_arguments_are_private(self):
        with contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(preview["main"](["--root", "private", "--bad-flag"]), 2)
        self.assertEqual(json.loads(out.getvalue()), {"status": "invalid_or_unavailable"})

    def test_png_rejects_invalid_data(self):
        for raw in [b"bad", b"\x89PNG\r\n\x1a\n" + bytes(32)]:
            with self.assertRaises(ValueError):
                preview["validate_png"](raw)


class PipeTests(unittest.TestCase):
    def peer(self, mode, steps=(), directory=None, timeout=3):
        _, allowed, _ = preview["load_data"](DATA)
        argv = [sys.executable, "-I", "-B", "-c", PEER, mode]
        payload = preview["command"]("boot", {"source": "placeholder" * 30000})
        row = asyncio.run(preview["render"](
            0, argv, payload, "Armada Store", steps, allowed, directory, timeout, .08, True))
        self.assertNotIn("untrusted", json.dumps(row))
        self.assertNotIn("placeholder", json.dumps(row))
        return row

    def test_fragmented_frame_rpc_and_keyboard(self):
        row = self.peer("rpc")
        self.assertEqual(row["status"], "ok")
        self.assertEqual((row["frames"], row["call"], row["service"], row["edits"]), (1,1,1,1))
        self.assertGreaterEqual(row["first_frame_ms"], row["mount_ms"])
        self.assertGreaterEqual(row["total_ms"], row["first_frame_ms"])
        self.assertTrue(row["clean_exit"])

    def test_unknown_is_rejected_without_details(self):
        row = self.peer("reject")
        self.assertEqual(row["status"], "failed")
        self.assertEqual(row["rejected"], 1)
        self.assertTrue(row["clean_exit"])

    def test_missing_registration_does_not_pass(self):
        row = self.peer("unmounted", timeout=.35)
        self.assertFalse(row["registered"])
        self.assertEqual(row["status"], "timeout")

    def test_burst_at_dispose_is_drained(self):
        self.assertEqual(self.peer("flood")["status"], "ok")

    def test_exit_failure(self):
        self.assertEqual(self.peer("nonzero")["status"], "exit_failed")
        self.assertEqual(self.peer("slow_exit")["status"], "exit_failed")

    def test_no_abort_after_stdin_has_already_closed(self):
        class ClosedPipe:
            def write(self, _):
                raise BrokenPipeError()

            def is_closing(self):
                return True

            @property
            def transport(self):
                raise AssertionError("closed stream no longer owns a transport")

        class Peer:
            stdin = ClosedPipe()
            returncode = 1

            async def wait(self):
                return self.returncode

        async def exercise():
            peer = Peer()
            peer.stdout = asyncio.StreamReader()
            peer.stdout.feed_eof()
            self.assertFalse(await preview["shutdown"](peer))

        asyncio.run(exercise())

    def test_timeout_during_read_and_write(self):
        for mode in ("hang", "blocked"):
            with self.subTest(mode=mode):
                row = self.peer(mode, timeout=.2)
                self.assertEqual(row["status"], "timeout")
                self.assertFalse(row["clean_exit"])

    def test_protocol_failure_or_early_exit(self):
        for mode in ("large", "partial", "bad", "early", "error"):
            with self.subTest(mode=mode):
                self.assertNotEqual(self.peer(mode)["status"], "ok")

    def test_optional_private_frames(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            row = self.peer("keys", [("key","down"), ("pointer",{"x":1,"y":1})], path)
            self.assertEqual(row["status"], "ok")
            self.assertEqual(len(list(path.glob("*.png"))), 3)
            png = path / "00-00.png"
            if os.name == "posix":
                self.assertEqual(png.stat().st_mode & 0o777, 0o600)
            with self.assertRaises(FileExistsError):
                preview["save"](path, 0, 0, b"not a replacement")


if __name__ == "__main__":
    unittest.main()
