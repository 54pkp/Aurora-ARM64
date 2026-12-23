"""Offline tests; no /proc, service, UNIX sockets, or device actions."""
import contextlib
import io
import json
import os
from pathlib import Path
import unittest
from unittest.mock import patch

import verify_display as helper

SWAY = 101
QA = 102
SOURCE = 103
XWAYLAND = 104
CTX = {"XDG_RUNTIME_DIR": "/run/user/1050", "SWAYSOCK": "/run/user/1050/sway-ipc.1050.101.sock",
       "WAYLAND_DISPLAY": "wayland-7"}


class Fixture:
    uid = 1050

    def __init__(self):
        self.procs = {
            SWAY: helper.Process(self.uid, 10, 44000, "/usr/bin/sway"),
            QA: helper.Process(self.uid, 11, 45000, "/qa/aurora"),
            SOURCE: helper.Process(self.uid, SWAY, 46000, "/usr/bin/test-fixture"),
            XWAYLAND: helper.Process(self.uid, SWAY, 47000, "/usr/bin/Xwayland"),
        }
        self.envs = {SWAY: {"DISPLAY": ":17"}, QA: dict(CTX), SOURCE: dict(CTX, DISPLAY=":17")}
        self.identities = {"sway-ipc.1050.101.sock": (SWAY, self.uid), "wayland-7": (SWAY, self.uid)}
        self.x11 = {111, 112}
        self.owned = {SWAY: {111, 112}, XWAYLAND: {112}}
        self.paths = ("unchanged",)

    def process(self, pid):
        return self.procs[pid]

    def env(self, pid):
        return self.envs[pid].copy()

    def filesystem(self, root, ipc, wayland, x11):
        return self.paths

    def peer(self, path):
        return self.identities[path.name]

    def x11_listeners(self, path):
        return self.x11.copy()

    def socket_inodes(self, pid):
        return self.owned[pid].copy()


class VerifyTests(unittest.TestCase):
    def setUp(self):
        self.reader = Fixture()

    def verify(self, **kwargs):
        return helper.verify(self.reader, SWAY, QA, **kwargs)

    def test_verified_only_and_parent_env_unchanged(self):
        prior = os.environ.get("DISPLAY")
        val, report = self.verify()
        self.assertEqual(val, ":17")
        self.assertEqual(report["status"], "DISPLAY_VERIFIED_ONLY")
        self.assertEqual(report["w40b02_disposition"], "FAIL")
        self.assertEqual(os.environ.get("DISPLAY"), prior)
        self.assertNotIn("DISPLAY", report)
        self.assertFalse(report["qa_display_already_matches"])

    def test_optional_donor_must_match_all_three_context_keys(self):
        del self.reader.envs[SWAY]["DISPLAY"]
        self.assertEqual(self.verify(source_pid=SOURCE)[0], ":17")
        for key in CTX:
            with self.subTest(key=key), patch.dict(self.reader.envs[SOURCE], {key: "different"}):
                with self.assertRaisesRegex(helper.Blocked, "same display context"):
                    self.verify(source_pid=SOURCE)

    def test_wrong_compositor_and_foreign_peer_refused(self):
        with patch.dict(self.reader.procs, {SWAY: helper.Process(Fixture.uid, 10, 44000, "/usr/bin/other")}):
            with self.assertRaisesRegex(helper.Blocked, "compositor executable"):
                self.verify()
        for name in self.reader.identities:
            for wrong in ((SWAY + 5, Fixture.uid), (SWAY, Fixture.uid + 1)):
                with self.subTest(name=name, wrong=wrong), patch.dict(self.reader.identities, {name: wrong}):
                    with self.assertRaisesRegex(helper.Blocked, "both QA display"):
                        self.verify()

    def test_existing_display_mismatch_never_overridden(self):
        self.reader.envs[QA]["DISPLAY"] = ":9"
        with self.assertRaisesRegex(helper.Blocked, "never override"):
            self.verify()
        self.reader.envs[QA]["DISPLAY"] = ":17"
        self.assertTrue(self.verify()[1]["qa_display_already_matches"])

    def test_missing_or_forwarded_display_refused(self):
        for val in ("", "localhost:10.0", ":1.0", ":004", ":3\nTOKEN=private"):
            with self.subTest(val=val), patch.dict(self.reader.envs[SWAY], {"DISPLAY": val}):
                with self.assertRaisesRegex(helper.Blocked, "local DISPLAY"):
                    self.verify()

    def test_missing_and_unscoped_context_refused(self):
        for bad in ("", "/tmp/fake.sock", "/run/user/1050/../fake/sway-ipc.1050.101.sock"):
            with self.subTest(bad=bad), patch.dict(self.reader.envs[QA], {"SWAYSOCK": bad}):
                with self.assertRaises(helper.Blocked):
                    self.verify()

    def test_x11_both_listeners_owned_and_optional_child_bound(self):
        self.reader.owned[SWAY] = {111}
        with self.assertRaisesRegex(helper.Blocked, "listener ownership"):
            self.verify()
        self.assertEqual(self.verify(xwayland_pid=XWAYLAND)[0], ":17")
        self.reader.procs[XWAYLAND] = helper.Process(Fixture.uid, 88, 47000, "/usr/bin/Xwayland")
        with self.assertRaisesRegex(helper.Blocked, "direct child"):
            self.verify(xwayland_pid=XWAYLAND)

    def test_pid_reuse_and_socket_replacement_refused(self):
        with patch.object(self.reader, "process", side_effect=[
            self.reader.procs[SWAY], self.reader.procs[QA], self.reader.procs[SWAY]._replace(start=99999),
        ]):
            with self.assertRaisesRegex(helper.Blocked, "changed during"):
                self.verify()
        with patch.object(self.reader, "filesystem", side_effect=[("first",), ("replacement",)]):
            with self.assertRaisesRegex(helper.Blocked, "changed during"):
                self.verify()

    def test_cli_emits_only_display_and_blocked_has_empty_stdout(self):
        argv = ["--sway-pid", str(SWAY), "--qa-pid", str(QA), "--emit-display"]
        out, err = io.StringIO(), io.StringIO()
        with patch.object(helper, "Linux", return_value=self.reader), contextlib.redirect_stderr(err):
            with contextlib.redirect_stdout(out):
                self.assertEqual(helper.main(argv), 0)
            self.assertEqual(out.getvalue(), ":17\n")
            report = io.StringIO()
            with contextlib.redirect_stdout(report):
                self.assertEqual(helper.main(argv[:-1]), 0)
            self.assertEqual(json.loads(report.getvalue())["w40b02_disposition"], "FAIL")
            self.reader.envs[SWAY]["DISPLAY"] = "private-value"
            blocked = io.StringIO()
            with contextlib.redirect_stdout(blocked):
                self.assertEqual(helper.main(argv), 2)
            self.assertFalse(blocked.getvalue())
            self.assertNotIn("private-value", err.getvalue())


class ParseTests(unittest.TestCase):
    def test_env_whitelist_and_duplicate(self):
        raw = b"DISPLAY=:17\0XAUTHORITY=private-path\0API_TOKEN=private-secret\0WAYLAND_DISPLAY=wayland-7\0"
        self.assertEqual(helper.selected_env(raw), {"DISPLAY": ":17", "WAYLAND_DISPLAY": "wayland-7"})
        with self.assertRaisesRegex(helper.Blocked, "duplicate"):
            helper.selected_env(raw + b"DISPLAY=:11\0")

    def test_exact_listeners_no_lookalike_or_connected_socket(self):
        path = "/tmp/.X11-unix/X17"
        header = "Num RefCount Protocol Flags Type St Inode Path\n"
        row = "0000: 00000002 00000000 00010000 0001 01 "
        raw = header + row + "11 " + path + "\n" + row + "12 @" + path + "\n" + row + "91 " + path + "0\n"
        self.assertEqual(helper.listeners(raw, path), {11, 12})
        with self.assertRaisesRegex(helper.Blocked, "ambiguous"):
            helper.listeners(raw + row + "33 " + path + "\n", path)
        with self.assertRaisesRegex(helper.Blocked, "missing"):
            helper.listeners(raw.replace("00010000 0001 01", "00000000 0001 03"), path)

    def test_acceptance_template_starts_unverified(self):
        evidence = json.loads(Path(__file__).with_name("acceptance-template.json").read_text(encoding="utf-8"))
        self.assertEqual(evidence["w40b02_disposition"], "FAIL")
        self.assertEqual({p["expected_shell"] for p in evidence["cases"]}, {"xdg_shell", "xwayland"})
        self.assertTrue(all(p["observed_shell"] is None and not p["attempted"] for p in evidence["cases"]))


if __name__ == "__main__":
    unittest.main()
