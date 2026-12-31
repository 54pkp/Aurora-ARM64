"""Offline tests for the adjacent first-party bridge callbacks only."""
import ast
import json
from pathlib import Path
import textwrap
from types import SimpleNamespace as NS
import unittest


here = Path(__file__).resolve().parent
path = here / "bridge.py"
source = path.read_text(encoding="utf-8-sig")
main = next(n for n in ast.parse(source).body if isinstance(n, ast.FunctionDef) and n.name == "main")
names = {"message", "receive", "show_done", "snapshot_done", "capture", "schedule", "stop", "settle", "terminated", "policy"}
callbacks = [n for n in main.body if isinstance(n, ast.FunctionDef) and n.name in names]
if not names.issubset({n.name for n in callbacks}):
    raise RuntimeError("bridge callbacks have changed")
snippet = """def synthetic(buf, boot):
    started = stopping = changed = drawing = scheduled = False
    visible = True
    visibility_epoch = 0
    paint_epoch = 0
    snapshot_epoch = 0
    terminal = None
    last = 0.0
    prev_frame = None
    draw_start = 0.0
    interval_ms = 8
    host_document = "https://aurora.invalid/"
    document_sealed = False
    source_token = "test-token"
    def begin_snapshot():
        nonlocal drawing, snapshot_epoch
        drawing = True
        snapshot_epoch = visibility_epoch
"""
for callback in callbacks:
    snippet += textwrap.indent(ast.get_source_segment(source, callback), "    ") + "\n"
snippet += "    return message, receive, snapshot_done, begin_snapshot, lambda: drawing, terminated, lambda: terminal, policy, capture\n"
compiled = compile(snippet, "isolated-bridge-callbacks", "exec")
dispose_line = b'{"action":"dispose"}\n'


class FakeWeb:
    def __init__(self, trace):
        self.trace = trace
        self.pending = []
        self.finished = 0

    def get_snapshot(self, region, options, cancellable, callback):
        self.trace.append(("get_snapshot",))
        self.pending.append(callback)

    def complete_snapshot(self, payload=b"png"):
        callback = self.pending.pop(0)
        web = self

        def finish(result):
            web.finished += 1
            web.trace.append(("finish",))

            def encode():
                web.trace.append(("encode",))
                return NS(get_data=lambda: payload)

            return NS(get_width=lambda: 320, get_height=lambda: 240, save_to_png_bytes=encode)

        callback(NS(get_snapshot_finish=finish), object())


class Bridge(unittest.TestCase):
    def start(self, buffered=b""):
        self.trace = trace = []

        def record(*event):
            trace.append(event)

        def require(ok):
            if not ok:
                raise RuntimeError("invalid frame")

        self.timers = []
        self.show_callbacks = []
        self.defer_show = False

        def evaluate(action, data, done=None):
            record(action)
            if done is not None:
                if self.defer_show:
                    self.show_callbacks.append(done)
                else:
                    done(NS(evaluate_javascript_finish=lambda result: None), object())

        def timeout_add(delay, callback):
            record("timeout", delay)
            self.timers.append(callback)

        fake_glib = NS(
            IO_IN=1, IO_HUP=2, IO_ERR=4, Error=RuntimeError,
            timeout_add=timeout_add,
            io_add_watch=lambda *args: record("watch"),
        )
        fake_webkit = NS(
            PolicyDecisionType=NS(NEW_WINDOW_ACTION=1, NAVIGATION_ACTION=2, RESPONSE=3),
            SnapshotRegion=NS(VISIBLE=0),
            SnapshotOptions=NS(NONE=0),
        )
        self.web = FakeWeb(trace)
        env = dict(
            GLib=fake_glib, loop=NS(quit=lambda: record("quit")),
            os=NS(read=lambda fd, size: dispose_line), time=NS(monotonic=lambda: 10.0),
            json=json, MAX_POST=192 * 1024, MAX_COMMAND=8 * 1024 * 1024,
            MAX_PNG=6 * 1024 * 1024, width=320, height=240, require=require,
            evaluate=evaluate, allowed={"dispose", "emit", "bridge", "visible"},
            send=lambda item, payload=b"": record("send", item, payload),
            web=self.web,
            _raw_frame=lambda *_: None,
            _png_rgba=lambda *_: b"",
            Gdk=None,
            WebKit=fake_webkit,
        )
        self.env = env
        exec(compiled, env)
        (self.message, self.receive, self.finish, self.begin, self.drawing,
         self.terminated, self.status, self.policy, self.capture) = env["synthetic"](
            bytearray(buffered), {"name": "Fixture"}
        )

    TOKEN = "test-token"

    def post(self, kind, **data):
        payload = dict(type=kind, **data)
        payload.setdefault("__aurora_host", self.TOKEN)
        raw = json.dumps(payload)
        self.message(None, NS(to_string=lambda: raw))

    def snapshot(self):
        def encode():
            self.trace.append(("encode",))
            return NS(get_data=lambda: b"png")

        texture = NS(get_width=lambda: 320, get_height=lambda: 240, save_to_png_bytes=encode)
        self.finish(NS(get_snapshot_finish=lambda result: texture), object())

    def test_pre_ready_messages_are_ignored_then_live_calls_work(self):
        self.start()
        self.post("call", id=1)
        self.post("service", id=2)
        self.post("dirty")
        self.post("disposed")
        self.assertEqual(self.trace, [])
        self.post("ready")
        self.post("ready")
        self.post("call", id=3)
        self.assertEqual(self.trace, [
            ("boot",), ("watch",), ("send", {"type": "call", "id": 3}, b"")
        ])

    def test_stopping_discards_queue_until_disposed(self):
        self.start()
        self.post("ready")
        self.assertFalse(self.receive(None, 1))
        self.assertEqual(self.trace, [("boot",), ("watch",), ("dispose",), ("timeout", 500)])
        before = list(self.trace)
        for kind in ("call", "cancel", "service", "back", "close", "keyboard",
                     "mounted", "error", "warning", "dirty", "ready",
                     "bridge_open", "bridge_send", "bridge_close"):
            with self.subTest(kind=kind):
                self.trace[:] = before
                self.post(kind)
                self.assertEqual(self.trace, before)
        self.post("disposed")
        self.assertEqual(self.trace[-1], ("quit",))
        self.assertEqual(self.trace.count(("quit",)), 1)

    def test_terminal_receipt_is_only_available_while_draining(self):
        self.start()
        self.post("ready")
        self.post("disposed", dismounted=True, revoked=9)
        self.assertEqual(self.trace, [("boot",), ("watch",)])
        self.receive(None, 1)
        self.post("keyboard", id=9, cancel=True)
        self.post("warning", code="stale")
        self.post("disposed", dismounted=True, revoked=9)
        self.assertEqual(self.trace[-2:], [
            ("send", {"type": "disposed", "dismounted": True, "revoked": 9}, b""),
            ("quit",),
        ])
        self.assertEqual(sum(row[0] == "send" for row in self.trace), 1)

    def test_receipt_does_not_forward_return_values_or_malformed_ids(self):
        for data in [dict(dismounted=1, revoked=None),
                     dict(dismounted=True, revoked=None, text="secret"),
                     *(dict(dismounted=True, revoked=v) for v in
                       (0, -1, True, "9", 1.1, 2**53, {}, []))]:
            with self.subTest(data=data):
                self.start()
                self.post("ready")
                self.receive(None, 1)
                self.post("disposed", **data)
                self.assertEqual(self.trace[-1], ("quit",))
                self.assertFalse(any(row[0] == "send" for row in self.trace))

    def test_coalesced_close_gets_ack_without_installing_stdin_watch(self):
        self.start(dispose_line)
        self.post("ready")
        self.post("disposed")
        self.assertEqual(self.trace, [("boot",), ("dispose",), ("timeout", 500), ("quit",)])

    def test_in_flight_snapshot_is_discarded_during_shutdown(self):
        self.start()
        self.post("ready")
        self.begin()
        self.assertTrue(self.drawing())
        self.assertFalse(self.receive(None, 1))
        before = list(self.trace)
        self.snapshot()
        self.assertFalse(self.drawing())
        self.assertEqual(self.trace, before)
        self.post("disposed")
        self.assertEqual(self.trace, before + [("quit",)])

    def test_live_snapshot_still_reaches_wire_once(self):
        self.start()
        self.post("ready")
        self.begin()
        self.snapshot()
        self.assertFalse(self.drawing())
        self.assertEqual(self.trace, [
            ("boot",), ("watch",), ("encode",),
            ("send", {"type": "frame", "bytes": 3}, b"png"),
        ])

    def test_bridge_messages_are_forwarded_and_bridge_action_reaches_the_page(self):
        self.start()
        self.post("ready")
        self.post("bridge_open", id=1, url="ws://localhost:8887/")
        self.post("bridge_send", id=1, data='{"type":"RequestState","available_compat_tools":[]}')
        self.post("bridge_close", id=1)
        self.assertEqual(self.trace, [
            ("boot",), ("watch",),
            ("send", {"type": "bridge_open", "id": 1, "url": "ws://localhost:8887/"}, b""),
            ("send", {"type": "bridge_send", "id": 1, "data": '{"type":"RequestState","available_compat_tools":[]}'}, b""),
            ("send", {"type": "bridge_close", "id": 1}, b""),
        ])
        self.env["os"].read = lambda *_: b'{"action":"bridge","data":{"id":1,"event":"open"}}\n'
        self.assertTrue(self.receive(None, 1))
        self.assertEqual(self.trace[-1], ("bridge",))


    def test_eof_retires_the_view_and_rejects_late_commands(self):
        self.start()
        self.post("ready")
        self.env["os"].read = lambda *_: b""
        self.assertFalse(self.receive(None, 1))
        self.env["os"].read = lambda *_: b'{"action":"emit"}\n'
        self.assertFalse(self.receive(None, 1))
        self.post("call", id=4)
        self.post("disposed")
        self.assertEqual(self.trace, [
            ("boot",), ("watch",), ("dispose",), ("timeout", 500), ("quit",)
        ])

    def test_partial_frame_write_failure_does_not_send_an_error_frame(self):
        self.start()
        self.post("ready")
        self.begin()

        def broken(*args):
            self.trace.append(("write",))
            raise BrokenPipeError()

        self.env["send"] = broken
        self.snapshot()
        self.assertFalse(self.drawing())
        self.assertEqual(self.trace, [
            ("boot",), ("watch",), ("encode",), ("write",), ("quit",)
        ])

    def test_snapshot_after_web_process_termination_cannot_encode_or_send(self):
        self.start()
        self.post("ready")
        self.begin()
        self.terminated()
        closed = list(self.trace)
        self.snapshot()
        self.post("call", id=8)
        self.assertFalse(self.receive(None, 1))
        self.assertEqual(self.trace, closed)
        self.assertFalse(self.drawing())
        self.assertEqual(self.status(), 74)

    def test_broken_frame_is_terminal_before_queued_dispose_and_call(self):
        self.start()
        self.post("ready")
        self.begin()
        send = self.env["send"]

        def broken(*_):
            raise BrokenPipeError()

        self.env["send"] = broken
        self.snapshot()
        self.env["send"] = send
        self.post("call", id=7)
        self.assertFalse(self.receive(None, 1))
        self.post("disposed", dismounted=True, revoked=None)
        self.assertEqual(self.status(), 75)
        self.assertEqual(self.trace, [("boot",), ("watch",), ("encode",), ("quit",)])

    def test_cancelled_snapshot_does_not_interrupt_dispose(self):
        self.start(dispose_line)
        self.post("ready")
        self.begin()

        def cancelled(_):
            raise RuntimeError()

        self.finish(NS(get_snapshot_finish=cancelled), object())
        self.assertFalse(self.drawing())
        self.assertEqual(self.trace, [("boot",), ("dispose",), ("timeout", 500)])

    def test_duplicate_request_then_dispose_ack_is_terminal_and_forwarded_once(self):
        self.start()
        self.post("ready")
        self.post("call", id=1)
        self.post("call", id=1)
        # Native duplicate detection must still see both messages.
        self.assertEqual([row[1]["id"] for row in self.trace if row[0] == "send"], [1, 1])
        self.assertFalse(self.receive(None, 1))
        self.assertIsNone(self.status())
        self.post("disposed", dismounted=True, revoked=None)
        self.assertEqual(self.status(), 0)
        terminal = list(self.trace)
        self.post("disposed", dismounted=True, revoked=None)
        self.post("service", id=2)
        self.terminated()
        self.assertFalse(self.timers[0]())
        self.assertEqual(self.status(), 0)
        self.assertEqual(self.trace, terminal)
        self.assertEqual(terminal[-2:], [
            ("send", {"type": "disposed", "dismounted": True, "revoked": None}, b""),
            ("quit",),
        ])

    def test_dispose_timeout_malformed_and_termination_cannot_turn_into_success(self):
        for code in (72, 73, 74):
            with self.subTest(code=code):
                self.start(dispose_line)
                self.post("ready")
                if code == 72:
                    self.assertFalse(self.timers[0]())
                elif code == 73:
                    self.post("disposed", dismounted="yes", revoked=None)
                else:
                    self.terminated()
                self.post("disposed", dismounted=True, revoked=None)
                self.assertFalse(self.receive(None, 1))
                self.assertFalse(self.timers[0]())
                self.assertEqual(self.status(), code)
                self.assertEqual(self.trace, [("boot",), ("dispose",), ("timeout", 500), ("quit",)])

    def test_dispose_pipe_failure_is_not_a_clean_exit(self):
        self.start(dispose_line)
        self.post("ready")

        def broken(*_):
            raise BrokenPipeError()

        self.env["send"] = broken
        self.post("disposed", dismounted=True, revoked=None)
        self.assertEqual(self.status(), 75)
        self.assertEqual(self.trace.count(("quit",)), 1)

    def test_invalid_action_cannot_forward_trailing_emit(self):
        self.start(b'{"action":"invalid"}\n{"action":"emit"}\n')
        self.post("ready")
        self.assertEqual(self.trace, [("boot",), ("quit",)])

    def test_hidden_view_skips_snapshots_and_resumes_when_visible(self):
        self.start()
        self.post("ready")
        self.env["os"].read = lambda *_: b'{"action":"visible","data":false}\n'
        self.assertTrue(self.receive(None, 1))
        before = list(self.trace)
        self.post("dirty")
        self.assertEqual(self.trace, before)
        self.assertEqual(self.timers, [])
        self.begin()
        self.snapshot()
        self.assertFalse(self.drawing())
        self.assertEqual(self.trace, before)
        self.env["os"].read = lambda *_: b'{"action":"visible","data":true}\n'
        self.assertTrue(self.receive(None, 1))
        self.assertEqual(self.trace[-2][0], "visible")
        self.assertEqual(self.trace[-1], ("timeout", 8))
        self.assertEqual(len(self.timers), 1)

    def test_visible_visit_waits_for_restore_and_emits_identical_frame_once(self):
        self.start()
        self.post("ready")
        self.post("dirty")
        self.assertFalse(self.timers.pop(0)())
        self.web.complete_snapshot(b"same")
        self.defer_show = True
        for visible in (False, True, False, True):
            command = {"action": "visible", "data": visible}
            self.env["os"].read = lambda *_: json.dumps(command).encode() + b"\n"
            self.assertTrue(self.receive(None, 1))
        self.post("dirty")
        self.assertEqual(self.timers, [])
        self.assertFalse(self.capture())
        stale, current = self.show_callbacks
        web = NS(evaluate_javascript_finish=lambda result: None)
        stale(web, object())
        self.assertEqual(self.timers, [])
        current(web, object())
        self.assertEqual(len(self.timers), 1)
        self.assertFalse(self.timers.pop(0)())
        self.web.complete_snapshot(b"same")
        self.post("dirty")
        self.assertFalse(self.timers.pop(0)())
        self.web.complete_snapshot(b"same")
        self.assertEqual([row for row in self.trace if row[0] == "send"], [
            ("send", {"type": "frame", "bytes": 4}, b"same"),
            ("send", {"type": "frame", "bytes": 4, "visibilityEpoch": 4}, b"same"),
        ])
        self.assertEqual(self.timers, [])

    def test_failed_restore_is_terminal_only_for_the_current_visit(self):
        self.start()
        self.post("ready")
        self.defer_show = True
        for visible in (False, True, False, True):
            command = {"action": "visible", "data": visible}
            self.env["os"].read = lambda *_: json.dumps(command).encode() + b"\n"
            self.assertTrue(self.receive(None, 1))
        stale, current = self.show_callbacks
        finished = []

        def fail(result):
            finished.append(result)
            raise RuntimeError("restore failed")

        view = NS(evaluate_javascript_finish=fail)
        stale(view, "stale")
        self.assertIsNone(self.status())
        self.post("dirty")
        self.assertEqual(self.timers, [])
        current(view, "current")
        self.assertEqual(finished, ["stale", "current"])
        self.assertEqual(self.status(), 75)
        self.assertEqual(self.trace.count(("quit",)), 1)
        self.assertFalse(self.capture())
        self.assertEqual(self.web.pending, [])
        self.assertFalse(any(row[0] == "send" for row in self.trace))

    def test_invalid_visibility_does_not_begin_a_restore(self):
        for value in (1, 0, None, "false", {}, []):
            with self.subTest(value=value):
                self.start()
                self.post("ready")
                self.defer_show = True
                command = {"action": "visible", "data": value}
                self.env["os"].read = lambda *_: json.dumps(command).encode() + b"\n"
                self.assertFalse(self.receive(None, 1))
                self.assertIsNotNone(self.status())
                self.assertNotIn(("visible",), self.trace)
                self.assertEqual(self.show_callbacks, [])
                self.assertEqual(self.timers, [])

    def test_inflight_snapshot_cannot_cross_visibility_epoch(self):
        self.start()
        self.post("ready")

        # Start an in-flight snapshot in the initial visible epoch.
        self.post("dirty")
        self.assertEqual(len(self.timers), 1)
        self.assertFalse(self.timers.pop(0)())
        self.assertTrue(self.drawing())
        self.assertEqual(len(self.web.pending), 1)

        # Hide and immediately re-show while the old snapshot is still in flight.
        self.env["os"].read = lambda *_: b'{"action":"visible","data":false}\n'
        self.assertTrue(self.receive(None, 1))
        self.env["os"].read = lambda *_: b'{"action":"visible","data":true}\n'
        self.assertTrue(self.receive(None, 1))
        # Single-frame in-flight holds: no second capture starts before finish.
        self.assertEqual(len(self.web.pending), 1)
        self.assertEqual(self.timers, [])

        # Old callback must still call finish, emit 0 frames, not write prev_frame,
        # and schedule exactly one catch-up capture for the new visibility epoch.
        self.web.complete_snapshot(b"stale-png")
        self.assertEqual(self.web.finished, 1)
        self.assertFalse(self.drawing())
        self.assertEqual([row for row in self.trace if row[0] == "send"], [])
        self.assertNotIn(("encode",), self.trace)
        self.assertEqual(len(self.timers), 1)

        # Run the single catch-up capture; re-entrant capture() while drawing is a no-op.
        self.assertFalse(self.timers.pop(0)())
        self.assertTrue(self.drawing())
        self.assertEqual(len(self.web.pending), 1)
        self.assertFalse(self.capture())
        self.assertEqual(len(self.web.pending), 1)

        # Completing the new-epoch snapshot with the same bytes emits once (proving
        # the stale snapshot did not pollute prev_frame) and does not reschedule.
        self.web.complete_snapshot(b"stale-png")
        self.assertEqual(self.web.finished, 2)
        self.assertFalse(self.drawing())
        self.assertEqual(self.timers, [])
        self.assertEqual(
            [row for row in self.trace if row[0] == "send"],
            [("send", {"type": "frame", "bytes": 9, "visibilityEpoch": 2}, b"stale-png")],
        )

        # Deduplication in the same epoch still suppresses identical frames,
        # while a changed frame reaches the wire normally.
        self.post("dirty")
        self.assertFalse(self.timers.pop(0)())
        self.web.complete_snapshot(b"stale-png")
        self.assertEqual(self.web.finished, 3)
        self.assertEqual(len([row for row in self.trace if row[0] == "send"]), 1)

        self.post("dirty")
        self.assertFalse(self.timers.pop(0)())
        self.web.complete_snapshot(b"fresh-png")
        self.assertEqual(self.web.finished, 4)
        self.assertEqual(
            [row for row in self.trace if row[0] == "send"][-1],
            ("send", {"type": "frame", "bytes": 9, "visibilityEpoch": 2}, b"fresh-png"),
        )

        # Shutdown while an in-flight snapshot crosses visibility epochs: callback
        # still finishes, emits nothing, schedules no catch-up capture, and disposes cleanly.
        self.post("dirty")
        self.assertFalse(self.timers.pop(0)())
        self.assertEqual(len(self.web.pending), 1)
        self.env["os"].read = lambda *_: b'{"action":"visible","data":false}\n'
        self.assertTrue(self.receive(None, 1))
        self.env["os"].read = lambda *_: b'{"action":"visible","data":true}\n'
        self.assertTrue(self.receive(None, 1))
        self.env["os"].read = lambda *_: dispose_line
        self.assertFalse(self.receive(None, 1))
        timers_at_dispose = len(self.timers)
        sends_at_dispose = len([row for row in self.trace if row[0] == "send"])
        self.web.complete_snapshot(b"closing-png")
        self.assertEqual(self.web.finished, 5)
        self.assertFalse(self.drawing())
        self.assertEqual(len(self.timers), timers_at_dispose)
        self.assertEqual(len([row for row in self.trace if row[0] == "send"]), sends_at_dispose)
        self.post("disposed", dismounted=True, revoked=None)
        self.assertEqual(self.status(), 0)
        self.assertEqual(self.trace[-1], ("quit",))

    def test_storage_sync_forwarded_while_live_and_dropped_when_stopping(self):
        self.start()
        self.post("ready")
        self.post("storage_sync", action="storage_sync", op="set", key="theme", val="dark")
        self.assertEqual(self.trace[-1], (
            "send",
            {"type": "storage_sync", "action": "storage_sync", "op": "set", "key": "theme", "val": "dark"},
            b"",
        ))
        self.assertFalse(self.receive(None, 1))
        before = list(self.trace)
        self.post("storage_sync", action="storage_sync", op="clear", key=None, val=None)
        self.assertEqual(self.trace, before)

    def test_messages_without_the_per_document_token_are_never_dispatched(self):
        self.start()
        self.post("ready", __aurora_host="wrong")
        self.post("call", id=1, __aurora_host=None)
        self.post("dirty", __aurora_host="")
        self.assertEqual(self.trace, [])
        self.post("ready")
        before = list(self.trace)
        self.post("call", id=2, __aurora_host="another-document")
        self.post("disposed", dismounted=True, revoked=None, __aurora_host="wrong")
        self.assertEqual(self.trace, before)
        # The accepted message is forwarded without the transport-only token.
        self.post("call", id=3)
        self.assertEqual(self.trace[-1], ("send", {"type": "call", "id": 3}, b""))

    def test_only_the_host_document_may_navigate_once(self):
        self.start()
        K = self.env["WebKit"].PolicyDecisionType

        class Decision:
            def __init__(self, uri):
                self.uri = uri
                self.ignored = False
            def ignore(self):
                self.ignored = True
            def get_navigation_action(self):
                if self.uri is None:
                    raise AttributeError("no navigation action")
                return NS(get_request=lambda: NS(get_uri=lambda: self.uri))

        # A foreign navigation is denied and does not consume the one slot.
        d = Decision("https://evil.example/")
        self.assertTrue(self.policy(None, d, K.NAVIGATION_ACTION))
        self.assertTrue(d.ignored)
        # The single allowed navigation is the host document itself.
        d = Decision("https://aurora.invalid/")
        self.assertFalse(self.policy(None, d, K.NAVIGATION_ACTION))
        self.assertFalse(d.ignored)
        # Everything a document could try afterwards is denied: redirect,
        # link, subframe, reload, unknown action and file/about URLs.
        for uri in ("https://aurora.invalid/", "https://evil.example/",
                    "about:blank", "file:///etc/passwd", None):
            with self.subTest(uri=uri):
                d = Decision(uri)
                self.assertTrue(self.policy(None, d, K.NAVIGATION_ACTION))
                self.assertTrue(d.ignored)
        # Popups/new windows never get a document, even to the host origin.
        d = Decision("https://aurora.invalid/")
        self.assertTrue(self.policy(None, d, K.NEW_WINDOW_ACTION))
        self.assertTrue(d.ignored)
        # Other decisions are left to WebKit's default handler.
        d = Decision("https://aurora.invalid/")
        self.assertFalse(self.policy(None, d, K.RESPONSE))
        self.assertFalse(d.ignored)

    def test_source_locks_frames_and_prints_the_document_token(self):
        self.assertIn("frame-src 'none'", source)
        self.assertIn("child-src 'none'", source)
        self.assertIn("worker-src 'none'", source)
        self.assertIn("window.__AURORA_HOST_TOKEN=", source)
        self.assertIn("user_content_manager=manager", source)


if __name__ == "__main__":
    unittest.main()
