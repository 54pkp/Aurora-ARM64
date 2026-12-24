"""No SSH, no compositor, no real Steam/NPU data or power actions. Python-only tests."""
import contextlib
import hashlib
import io
import os
import random
import json
import sys
import tempfile
import types
import unittest
from pathlib import Path
from unittest import mock

import capture_tour as ct
import inhibit_guard as guard
import qa_common as common
import redline_audit as audit
import vision


class FakePad:
    """A deliberately small alternate UI: success requires actual observed state, not turn counts."""
    def __init__(self, startup="home"):
        self.screen, self.i, self.card = startup, 0, False
        self.inputs = []

    def frame(self):
        s, i = self.screen, self.i
        if s == "drawer":
            return {"area.drawer", "focus.menu-"+("home", "library", "settings", "power")[i]}
        if s == "settings":
            return {"area.settings-rail", "settings."+ct.SETTINGS[i]}
        if s == "library":
            result = {"area.library", "library."+ct.LIBRARY[i]}
            if self.card and ct.LIBRARY[i] == "all-games":
                result.add("focus.fixture-card")
            return result
        if s == "detail":
            return {"game.detail", "focus.detail-gear"} if i else {"game.detail"}
        if s == "gear":
            return {"area.gear-menu", "focus.gear-properties"} if i else {"area.gear-menu"}
        if s == "props":
            return {"area.property-rail", "properties."+ct.PROPERTIES[i]}
        if s == "qam":
            return {"area.qam", "qam."+ct.QAM[i]}
        if s == "picker":
            return {"startup.picker", "focus.qa-account"}
        if s == "power":
            return {"power.modal"}
        return {s}

    def go(self, state):
        self.screen, self.i, self.card = state, 0, False

    def press(self, k):
        s = self.screen
        self.inputs.append((s, k))
        if k == "Guide" and s in ("home", "detail", "settings"):
            return self.go("drawer")
        if s == "home" and k == "QAM":
            return self.go("qam")
        if s == "qam" and k == "QAM" or s == "power" and k == "B":
            return self.go("home")
        if s == "picker" and k == "A":
            return self.go("home")
        if s == "drawer" and k == "A":
            return self.go(("home", "library", "settings", "power")[self.i])
        if s == "library":
            if k in ("Down", "Up"):
                self.card = True
                return
            if k == "A" and "focus.fixture-card" in self.frame():
                return self.go("detail")
        if s == "detail" and k in ("Left", "Right") or s == "gear" and k in ("Down", "Up"):
            self.i = 1
            return
        if s == "detail" and self.i and k == "A":
            return self.go("gear")
        if s == "gear" and self.i and k == "A":
            return self.go("props")
        if s == "props" and k == "B":
            return self.go("detail")
        counts = {"drawer": 4, "settings": len(ct.SETTINGS), "library": len(ct.LIBRARY),
                  "props": len(ct.PROPERTIES), "qam": len(ct.QAM)}
        if s in counts and k in ("Down", "Up", "RB", "LB"):
            self.i = (self.i + (-1 if k in ("Up", "LB") else 1)) % counts[s]
            self.card = False
            return
        raise AssertionError((s, self.i, k))


def tour(pad, **opts):
    values = {"allow_qa_account": False, "picker_wait": 0, "batch_size": 6, "out": "tour", "jpeg_over_kb": 400}
    values.update(opts)
    required, optional = ct.labels(ct.plan())
    t = ct.Tour(pad, {"landmarks": dict.fromkeys(required+optional, 1)}, types.SimpleNamespace(**values))
    t.is_label = lambda frame, name: name in frame
    return t


class Routing(unittest.TestCase):
    def test_dry_run_inert_complete_grouping(self):
        stdout = io.StringIO()
        with mock.patch.object(ct, "device_only", side_effect=AssertionError("device access")), \
             mock.patch.object(ct.subprocess, "run", side_effect=AssertionError("process")), \
             mock.patch.object(ct, "save_json", side_effect=AssertionError("file write")), \
             contextlib.redirect_stdout(stdout):
            self.assertEqual(ct.main(["--dry-run", "--batch-size", "6"]), 0)
        p = json.loads(stdout.getvalue())
        self.assertFalse(p["device_io"])
        self.assertEqual([len(x) for x in p["capture_batches"]], [6, 6, 6, 6, 6, 5])
        self.assertEqual(p["count"], 35)
        self.assertEqual((len(ct.SETTINGS), len(ct.LIBRARY), len(ct.PROPERTIES), len(ct.QAM)), (14, 5, 5, 7))

    def test_full_route_synthetic_no_power_action(self):
        device = FakePad()
        t = tour(device)
        seen = []
        def capture(n):
            self.assertIn(n, device.frame())
            seen.append(n)
        t.capture = capture
        t.persist = mock.Mock()
        self.assertEqual(t.run(ct.plan()), 0)
        self.assertEqual(len(set(seen)), 35)
        self.assertEqual(device.screen, "home")
        self.assertEqual([k for s, k in device.inputs if s == "power"], ["B"])
        self.assertTrue(all(k in ct.CAP for _, k in device.inputs))

    def test_picker_no_permission_no_input(self):
        d = FakePad("picker")
        with self.assertRaises(ct.Stop):
            tour(d).startup()
        self.assertFalse(d.inputs)

    def test_picker_authorized_dedicated_fixture_only(self):
        d = FakePad("picker")
        tour(d, allow_qa_account=True).startup()
        self.assertEqual(d.inputs, [("picker", "A")])
        d = FakePad("unknown")
        with self.assertRaises(ct.Stop):
            tour(d, allow_qa_account=True).startup()
        self.assertFalse(d.inputs)

    def test_ambiguous_confirm_sends_nothing(self):
        d = mock.Mock()
        d.frame.return_value = {"area.drawer", "focus.menu-home", "focus.menu-power"}
        with self.assertRaises(ct.Stop):
            tour(d).confirm("area.drawer", "focus.menu-home", "home")
        d.press.assert_not_called()

    def test_policies_fail_closed(self):
        t = tour(FakePad())
        with self.assertRaises(ct.Stop):
            t.send("A", "power.modal")
        with self.assertRaises(ct.Stop):
            t.send("A", "game.detail")
        with self.assertRaises(ct.Stop):
            t.seek("area.drawer", "focus.menu-power", ("Down",), 4, False)
        with self.assertRaises(ValueError):
            ct.public_plan([("press", "home", "F9", "home")], 6)

    def test_unavailable_target_no_capture_or_input(self):
        d = FakePad()
        t = tour(d)
        del t.p["qam.decky"]
        t.seek("area.qam", "qam.decky", ("RB",), 8, True)
        t.capture("qam.decky")
        self.assertEqual(t.items[0]["status"], "not_verified")
        self.assertFalse(d.inputs)

    def test_gamepad_transport_only(self):
        args = ["as", "1", "Gamepad:Button:South"]
        with mock.patch.object(ct.subprocess, "run") as run, mock.patch.object(ct.time, "sleep"):
            ct.Device(.1).press("A")
            self.assertEqual(run.call_args.args[0], ct.BUS+args)
            with self.assertRaises(ct.Stop):
                ct.Device(.1).press("F9")
            self.assertEqual(run.call_count, 1)


class PixelsAndOutput(unittest.TestCase):
    def test_ppm_keeps_whitespace_pixel_and_rejects_wrong_size(self):
        with mock.patch.object(vision, "NATIVE", (2, 1)):
            f = vision.parse_ppm(b"P6\n2 1\n255\n\x0a\x20\x00abc")
            self.assertEqual(f, (2, 1, b"\n \x00abc"))
            p = vision.png(f)
            self.assertEqual(p[:8], b"\x89PNG\r\n\x1a\n")
            self.assertEqual(p[16:24], b"\0\0\0\x02\0\0\0\x01")
            with self.assertRaises(ValueError):
                vision.parse_ppm(b"P6\n1 1\n255\nabc")

    def test_crop_and_matching(self):
        f = (8, 8, bytes(range(192)))
        m = vision.learn(f, (0, 0, 8, 8), 2)
        self.assertTrue(vision.matches(f, [m]))
        self.assertFalse(vision.matches((8, 8, bytes(192)), [m]))
        with self.assertRaises(ValueError):
            vision.sample(f, (4, 0, 8, 8))
        with self.assertRaises(ValueError):
            vision.learn((8, 8, bytes(192)), (0, 0, 8, 8), 2)

    def test_retains_original_jpeg_same_frame_fallback_batches(self):
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(common, "qa_root", return_value=Path(tmp)):
            (Path(tmp)/"tour").mkdir()
            t = tour(FakePad(), jpeg_over_kb=1)
            frame = (8, 8, bytes(range(192)))
            t.expect = lambda *args: frame
            def compress(path, threshold):
                self.assertEqual(threshold, 1000)
                if path.name.startswith("01-"):
                    jpg = path.with_suffix(".jpg")
                    jpg.write_bytes(b"jpeg")
                    return jpg
                return path
            with mock.patch.object(vision, "png", return_value=b"x"*2000), \
                 mock.patch.object(ct, "compress_png_to_jpeg", side_effect=compress):
                t.capture("settings.general")
                t.capture("settings.system")
            self.assertTrue(t.items[0]["delivery"].endswith(".jpg"))
            self.assertEqual(t.items[0]["jpeg_quality"], 90)
            self.assertEqual(t.items[1]["delivery"], t.items[1]["original"])
            self.assertTrue((Path(tmp)/"tour"/t.items[0]["original"]).exists())
            t.persist("partial")
            batch = common.read_json(Path(tmp)/"tour"/"batch-01.json")
            self.assertEqual(len(batch), 2)
            self.assertEqual(common.read_json(Path(tmp)/"tour"/"manifest.json")["state"], "partial")

    def test_output_rejects_escape_and_absolute(self):
        with self.assertRaises(ValueError):
            common.output_path("../not-under-qa")
        with self.assertRaises(ValueError):
            common.output_path(str(Path.cwd()/"unexpected"))


class StateAndDelivery(unittest.TestCase):
    def test_bounded_redacted_snapshot_and_transient_replacement(self):
        with tempfile.TemporaryDirectory() as td:
            p = Path(td)/"qa.json"
            p.write_text('{"screen":')
            self.assertIsNone(common.read_qa_state(p))
            sample = {"screen":"Settings","focused_label":"<redacted>","modal":None,
                      "focused_id":"0x0123","running_game":{"name":"not exported"}}
            def publish(_):
                p.write_text(json.dumps(sample, indent=1))
            with mock.patch.object(common.time, "sleep", side_effect=publish):
                state = common.wait_for_qa_state(p, lambda v: v["screen"] == "Settings")
            self.assertEqual(state["focused_label"], "<redacted>")
            self.assertNotIn("running_game", state)
            self.assertIsNone(common.wait_for_qa_state(p, lambda _: False, timeout_s=0))
            for bad in (b"{", b"\xff", b"[]", b"{}", b"\n"*11 + b'{"screen":"Settings"}',
                        b'{"screen":"Home","tab":42}', b" " * 8192 + b"{}"):
                p.write_bytes(bad)
                self.assertIsNone(common.read_qa_state(p))

    def test_state_path_scope_and_links(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            p = root/"state.json"
            p.write_text('{"screen":"Tab"}')
            for denied in ("relative.json", root/".."/"state.json", root/"untouched.vdf",
                           Path(root.anchor)/"outside-qa.json"):
                with self.assertRaises(ValueError):
                    common.read_qa_state(denied)
            link = root/"symlink.json"
            try:
                link.symlink_to(p)
            except OSError:
                # Windows can prohibit real symlinks even for temp fixtures. Check
                # the same guard with a reparse bit injected into metadata.
                self.assertEqual(os.name, "nt")
                info = types.SimpleNamespace(st_mode=p.stat().st_mode, st_file_attributes=0x400)
                with mock.patch.object(Path, "lstat", return_value=info), self.assertRaises(ValueError):
                    common.read_qa_state(p)
            else:
                with self.assertRaises(ValueError):
                    common.read_qa_state(link)

    def test_rapid_state_change_uses_location_not_secrets(self):
        a={"screen":"Tab","tab":"Home","focused_id":"0x1","running_game":{"name":"unused"}}
        b=dict(a, focused_id="0x2")
        def poll(path, pred, timeout_s, poll_s):
            self.assertEqual((str(path),timeout_s,poll_s),("qa.json",.35,.01))
            self.assertFalse(pred(dict(a, running_game=None)))
            self.assertTrue(pred(b))
            return b
        with mock.patch.object(ct, "read_qa_state", return_value=a), \
             mock.patch.object(ct, "wait_for_qa_state", side_effect=poll) as w, \
             mock.patch.object(ct.subprocess, "run") as bus:
            ct.Device(.35,"qa.json").press("Right")
            self.assertEqual(w.call_count,1)
            self.assertEqual(bus.call_count,1)

    def test_changed_focus_only_cannot_confirm_destination(self):
        old = {"screen":"Tab","tab":"Library","focused_id":"first","modal":None}
        before = vision.ui_location(old)
        wrong = dict(old, focused_id="second")
        self.assertFalse(vision.transition_observed(before, wrong, ("home",)))
        self.assertTrue(vision.transition_observed(before, wrong))
        self.assertTrue(vision.transition_observed(before, dict(old, tab="Home"), ("home",)))
        self.assertFalse(vision.transition_observed(before, dict(old, tab="Home", modal="osk"), ("home",)))

    def test_dry_mode_with_state_never_opens_or_injects(self):
        with mock.patch.object(ct,"read_qa_state",side_effect=AssertionError), \
             mock.patch.object(ct.subprocess,"run",side_effect=AssertionError), \
             contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(ct.main(["--qa-state-file","ignored.json","--dry-run"]),0)

    def test_native_jpeg_or_png_fallback(self):
        import importlib.util
        with tempfile.TemporaryDirectory() as td:
            p = Path(td)/"screen.png"
            rgb = random.Random(9).randbytes(450000)+bytes(1920*1080*3-450000)
            raw = vision.png((1920,1080,rgb))
            self.assertGreater(len(raw),400000)
            p.write_bytes(raw)
            with mock.patch.object(vision,"encode_delivery_jpeg",side_effect=AssertionError):
                self.assertEqual(common.compress_png_to_jpeg(p, len(raw)),p)
            has_pillow = importlib.util.find_spec("PIL") is not None
            if has_pillow or vision.shutil.which("ffmpeg"):
                result = common.compress_png_to_jpeg(p)
                self.assertEqual(result,p.with_suffix(".jpg"))
                self.assertTrue(result.read_bytes().startswith(b"\xff\xd8"))
                if has_pillow:
                    from PIL import Image
                    with Image.open(result) as img:
                        self.assertEqual((img.format, img.size),("JPEG",(1920,1080)))
                self.assertEqual(p.read_bytes(),raw)
                result.unlink()
            with mock.patch.dict(sys.modules, {"PIL":None}), mock.patch.object(vision.shutil,"which",return_value=None):
                self.assertEqual(common.compress_png_to_jpeg(p),p)
            self.assertFalse(p.with_suffix(".jpg").exists())
            self.assertEqual(p.read_bytes(),raw)

    def test_decky_management_telemetry_is_read_only_and_bounded(self):
        valid = {
            "open": True, "route": "stage_review", "notice": "ready",
            "stage_operation": "upgrade", "stage_synced": False,
            "pending_upgrade_reconcile": False, "refresh_error": None,
            "loader_health": {
                "connected": True, "loader_version": "v3.3.1", "version_supported": True,
                "total_plugins": 8, "enabled_plugins": 7, "disabled_plugins": 1,
                "hidden_plugins": 1, "inconsistent_count": 0, "quarantined_count": 0,
                "backend_health_verified": False,
            },
            "unexpected_secret": "must_be_dropped",
        }
        with tempfile.TemporaryDirectory() as td:
            p = Path(td) / "qa.json"
            payload = {"screen": "InGameQam", "tab": "Decky", "focused_id": "0x1",
                       "focused_label": "Cancel", "modal": "quick_access",
                       "decky_management": valid}
            p.write_text(json.dumps(payload), encoding="utf-8")
            # read_qa_state keeps its exact 5-key location contract.
            loc = common.read_qa_state(p)
            self.assertEqual(set(loc), {"screen", "tab", "focused_id", "focused_label", "modal"})
            # Dedicated helper parses and strips unknown keys.
            tel = common.read_decky_management_telemetry(p)
            self.assertIsNotNone(tel)
            self.assertNotIn("unexpected_secret", tel)
            self.assertEqual(tel["route"], "stage_review")
            self.assertFalse(tel["loader_health"]["backend_health_verified"])
            # Reject invalid routes, paths in version, bool-as-int counts, or missing section.
            for mutated in (
                dict(valid, route="arbitrary"),
                dict(valid, notice="BAD/PATH"),
                dict(valid, stage_operation="shell"),
                dict(valid, loader_health=dict(valid["loader_health"], loader_version="/etc/passwd")),
                dict(valid, loader_health=dict(valid["loader_health"], inconsistent_count=True)),
            ):
                p.write_text(json.dumps(dict(payload, decky_management=mutated)), encoding="utf-8")
                self.assertIsNone(common.read_decky_management_telemetry(p))
            p.write_text(json.dumps({"screen": "Tab"}), encoding="utf-8")
            self.assertIsNone(common.read_decky_management_telemetry(p))


class GuardTests(unittest.TestCase):
    def test_both_independent_bounded_wrappers(self):
        commands = guard.commands(37)
        self.assertEqual([x[0] for x in commands], ["systemd", "kde"])
        self.assertIn("--what=idle:sleep", commands[0][1])
        self.assertIn("--power", commands[1][1])
        self.assertTrue(all(cmd[-2:] == ["sleep", "37"] for _, cmd in commands))

    def test_one_missing_lock_is_not_success(self):
        with mock.patch.object(guard, "read_state", return_value={"systemd": [123, 4], "kde": [125, 6]}), \
             mock.patch.object(guard, "owner_supervisor", return_value=True), \
             mock.patch.object(guard, "has_sleep", side_effect=[True, False]):
            self.assertFalse(guard.status()["held"])

    def test_stale_identity_release_no_signal_and_acquire_idempotent(self):
        with mock.patch.object(guard, "read_state", return_value={}), \
             mock.patch.object(guard, "owner_supervisor", return_value=False), \
             mock.patch.object(guard, "status", return_value={"held": True, "supervisor_owned": False}), \
             mock.patch.object(guard.subprocess, "Popen") as spawn, \
             mock.patch.object(guard.os, "pidfd_open", create=True) as pidfd:
            self.assertTrue(guard.release())
            self.assertTrue(guard.acquire(60))
            spawn.assert_not_called()
            pidfd.assert_not_called()

    def test_partial_acquisition_rolls_back_own_group(self):
        wrapper = mock.Mock(pid=123)
        wrapper.poll.return_value = None
        fake_lock = types.SimpleNamespace(flock=lambda *a: None, LOCK_EX=1, LOCK_NB=2)
        record = mock.MagicMock()
        record.__enter__.return_value = mock.MagicMock()
        with mock.patch.dict(sys.modules, {"fcntl": fake_lock}), mock.patch.object(guard, "record", return_value=record), \
             mock.patch.object(guard.signal, "signal"), mock.patch.object(guard.signal, "SIGHUP", 1, create=True), \
             mock.patch.object(guard.subprocess, "Popen", side_effect=[wrapper, FileNotFoundError("kde-inhibit")]), \
             mock.patch.object(guard.os, "killpg", create=True) as kill:
            with self.assertRaises(FileNotFoundError):
                guard.hold(60)
            kill.assert_called_once_with(123, guard.signal.SIGTERM)
            wrapper.wait.assert_called_once_with(timeout=2)


class Redlines(unittest.TestCase):
    @staticmethod
    def row(c, m):
        return json.dumps({"__CURSOR": c, "MESSAGE": m, "PRIORITY": "6"})
    def fixture(self):
        lines = [self.row("1", "boot"), self.row("2", "dpu underrun")]
        a = {"boot": "boot-A", "begin": 12, "end": 13,
             "kernel": {"data": audit.parse_kernel(lines)},
             "guards": {"data": {"wrappers_with_sleep": {"systemd": True, "kde": True}}},
             "vdf": {"data": {"scope": ["fixture"], "hashes": {"0:qa.vdf": "same"}}}}
        b = dict(a, begin=18, end=19, kernel={"data": audit.parse_kernel(lines+[self.row("3", "quiet")], 2)})
        w = {"boot": "boot-A", "path": str(audit.NPU), "start": 10, "end": 20, "events": 0, "complete": True}
        return a, b, w

    def test_same_boot_zero_delta_and_npu_observed_only(self):
        a, b, w = self.fixture()
        self.assertEqual(audit.compare(a, b, w)["overall"], "PASS")
        self.assertEqual(audit.compare(a, b)["checks"]["npu"]["status"], "UNKNOWN")
        w["events"] = 1
        self.assertEqual(audit.compare(a, b, w)["checks"]["npu"]["status"], "FAIL")

    def test_missing_window_rotation_reboot(self):
        a, b, w = self.fixture()
        w["start"] = 16
        self.assertEqual(audit.compare(a, b, w)["checks"]["npu"]["status"], "UNKNOWN")
        b["kernel"]["data"]["prefix"] = "rotated"
        self.assertEqual(audit.compare(a, b, w)["checks"]["dpu"]["status"], "UNKNOWN")
        b["boot"] = "boot-B"
        self.assertEqual(audit.compare(a, b, w)["checks"]["boot"]["status"], "UNKNOWN")

    def test_hot_switch_display_signatures_delta_and_benign_neighbours(self):
        baseline = [self.row("0", "dpu: earlier underrun")]
        positives = ["LUT load skipped", "pipe LUT load timed out", "msm_dpu enc35 crtc257 fault",
                     "wait for commit done returned -110", "[drm] ERROR: enc35"]
        negatives = ["LUT load complete", "pipe LUT loaded", "enc35 crtc257 ready",
                     "dpu enc35 0 errors", "dpu errors=0", "wait for commit done returned 0",
                     "wait for commit done returned -1100", "enc350 ready"]
        rows = list(baseline)
        for i, line in enumerate(negatives + positives, 1):
            with self.subTest(line=line):
                before = audit.parse_kernel(rows)
                rows.append(self.row(str(i), line))
                after = audit.parse_kernel(rows, len(rows) - 1)
                self.assertEqual(after["prefix"], before["chain"])
                self.assertEqual(after["errors"] - before["errors"], int(line in positives))

    def test_detects_new_display_errors_not_historical_errors(self):
        a, b, w = self.fixture()
        b["kernel"]["data"]["errors"] += 1
        self.assertEqual(audit.compare(a, b, w)["checks"]["dpu"]["status"], "FAIL")
        with self.assertRaises(ValueError):
            audit.parse_kernel([])

    def test_sha256_content_add_remove_and_empty_scope(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with self.assertRaises(ValueError):
                audit.vdfs([root])
            f = root/"fixture.vdf"
            f.write_bytes(b"qa-only")
            before = audit.vdfs([root])
            self.assertEqual(before["hashes"]["0:fixture.vdf"], hashlib.sha256(b"qa-only").hexdigest())
            f.unlink()
            (root/"other.vdf").write_bytes(b"changed")
            a, b, w = self.fixture()
            a["vdf"], b["vdf"] = {"data": before}, {"data": audit.vdfs([root])}
            self.assertEqual(audit.compare(a, b, w)["checks"]["vdf"]["status"], "FAIL")

    def test_inotify_overflow_and_partial_event(self):
        encoded = audit.EVENT.pack(1, 0x8, 0, 0)+audit.EVENT.pack(-1, 0x4000, 0, 0)
        self.assertEqual(audit.decode_events(encoded), (1, True))
        with self.assertRaises(ValueError):
            audit.decode_events(encoded[:-1])


if __name__ == "__main__":
    unittest.main()
