"""Offline fixture and isolation tests (no Steam install or account needed)."""
import importlib.util
import json
import os
import socket
import tempfile
import threading
import unittest
from pathlib import Path
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("fixture", Path(__file__).with_name("odin3-g11-g13-probe.py"))
p = importlib.util.module_from_spec(spec)
spec.loader.exec_module(p)


class ProbeTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.token = "b" * 32
        self.fx = p.Fixture(self.root, self.token)
        self.assertEqual(self.fx.answer((p.TAG+" "+self.token+"\n").encode()), ("isolated-v1 "+self.token+"\n").encode())

    def req(self, t, **fields):
        env = dict(pid=50, token=self.token, req=dict(t=t, **fields))
        return json.loads(self.fx.answer(json.dumps(env).encode()+b"\n"))

    def test_quarantines_inherited_steam_and_paths(self):
        with patch.dict(os.environ, STEAMINRUST_IPC="forbidden", SteamUser="forbidden",
                        STEAMINRUST_STEAMCLIENT_LOG="forbidden", XDG_CONFIG_HOME="forbidden"):
            env = p.sandbox(self.root, 1234, self.token)
        for key in ("SteamUser", "STEAMINRUST_STEAMCLIENT_LOG"):
            self.assertNotIn(key, env)
        self.assertEqual(env["STEAMINRUST_IPC"], "tcp:127.0.0.1:1234|"+self.token)
        for key in ("XDG_CONFIG_HOME","XDG_DATA_HOME","XDG_RUNTIME_DIR","HOME","APPDATA","TEMP"):
            self.assertEqual(Path(env[key]).parent, self.root)
        self.assertFalse(self.fx.hello()["overlay_enabled"])

    def test_legacy_or_missing_probe_is_never_executed(self):
        old = self.root/"probe.exe"
        old.write_bytes(b"legacy")
        with patch.object(p.subprocess, "run", side_effect=AssertionError("must not launch")):
            for path in (old, self.root/"missing"):
                self.assertEqual(p.run(path)["status"], "not_run")
        old.write_bytes(b"x"*65533 + p.TAG.encode())
        self.assertTrue(p.has_marker(old))

    def test_actual_loopback_rejects_unbound_input(self):
        fixture = p.Fixture(self.root,self.token)
        with p.Server(fixture) as server:
            self.assertEqual(server.server_address[0], "127.0.0.1")
            th = threading.Thread(target=server.handle_request)
            th.start()
            with socket.create_connection(server.server_address, timeout=2) as conn:
                conn.sendall(b'{"token":"other","pid":2,"req":{"t":"Hello"}}\n')
                self.assertEqual(json.loads(conn.makefile("rb").readline())["t"],"Err")
            th.join(2)
            self.assertTrue(fixture.reject)
            self.assertIsNone(fixture.pid)
        with self.assertRaises(ValueError):
            self.req("Unexpected")

    def test_keyboard_rect_submit_cancel_and_stale_ids(self):
        self.req("TextInputOpen", request_id=1, kind="Floating", rect=[100,200,320,48])
        with self.assertRaises(ValueError):
            self.req("TextInputDismiss", request_id=2)
        self.req("TextInputDismiss", request_id=1)
        with self.assertRaises(ValueError):
            self.req("TextInputOpen", request_id=1, kind="Floating", rect=[100,200,320,48])
        for idx,name in enumerate(["submit","cancel"], 2):
            self.req("TextInputOpen", request_id=idx, kind="Modal", rect=None, char_max=32,
                     description="fixture-"+name, existing_text="keep-original")
            ev, = self.req("Poll")["events"]
            self.assertEqual((ev["request_id"],ev["submitted"]), (idx,name=="submit"))
            self.assertEqual(ev["text"],"拼音候选" if name=="submit" else "discard")
        self.assertEqual(self.fx.seen, {"floating","submit","cancel"})

    def test_stats_and_board_state_are_required(self):
        self.req("Hello")
        with self.assertRaises(ValueError):
            self.req("StoreStats",stats=[[7,0],[8,19]],crc=17,reset=False)
        self.assertTrue(self.req("StoreStats",stats=[[7,1],[8,19]],crc=17,reset=False)["synced"])
        args = dict(lb=73, request=0, start=1, end=1, users=[])
        with self.assertRaises(ValueError):
            self.req("LbEntries",**args)
        self.req("LbFind", name="PROBE_LB", create=False)
        self.req("LbUpload",lb=73,method=2,score=37,details=[11])
        self.assertEqual(self.req("LbEntries",**args)["entries"][0]["score"],37)

    def test_inventory_is_stateful_and_refuses_unexpected_items(self):
        self.assertEqual(self.req("Inventory", All=None)["items"][0]["quantity"],3)
        with self.assertRaises(ValueError):
            self.req("Inventory",Consume={"item":999,"quantity":1})
        ops=[("Drop",{"def":12},4),("Consume",{"item":7001,"quantity":1},3),
             ("Exchange",{"generate":14,"destroy":[[7001,1]]},1),
             ("Modify",[[7001,"probe",{"Str":"yes"}]],2)]
        for op,val,qty in ops:
            item,=self.req("Inventory", **{op:val})["items"]
            self.assertEqual(item["quantity"],qty)
        self.assertEqual(item["props"],[["probe","yes"]])
        self.assertEqual(self.fx.stock,2)

    def test_host_and_guest_evidence_are_independent(self):
        rows = {x: True for x in p.ROWS}
        output = (p.TAG+" "+json.dumps(rows)+"\n").encode()
        self.assertEqual(p.combine(output,0,self.fx)["status"],"failed")
        self.fx.seen.update(rows)
        self.assertEqual(p.combine(output,0,self.fx)["status"],"passed")
        for invalid in (b"", output+output, output.replace(b"true",b"1"), output.replace(b"true",b"false")):
            self.assertEqual(p.combine(invalid,0,self.fx)["status"],"failed")
        self.assertEqual(p.combine(output,9,self.fx)["status"],"failed")
        self.fx.reject=True
        self.assertEqual(p.combine(output,0,self.fx)["status"],"failed")

if __name__ == "__main__":
    unittest.main()
