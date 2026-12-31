"""Unit tests for Wave 92 bridge.py 120Hz (8ms) pacing, zero-copy PNG reuse, and check.py pin invariants."""
import ast
import hashlib
import importlib.util
import json
from pathlib import Path
import struct
import sys
import tempfile
import textwrap
from types import SimpleNamespace as NS
import unittest
import zlib

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parents[1]
DECKY_DIR = REPO_ROOT / "packaging" / "odin3" / "decky"
BRIDGE_PATH = DECKY_DIR / "bridge.py"
FOCUS_PATH = DECKY_DIR / "ui" / "focus.js"
CHECK_PATH = HERE / "check.py"


def _load_check_module():
    spec = importlib.util.spec_from_file_location("odin3_decky_keyboard_check", CHECK_PATH)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _parse_bridge():
    raw = BRIDGE_PATH.read_bytes()
    source = raw.decode("utf-8")
    tree = ast.parse(source)
    return raw, source, tree


def _extract_png_helpers():
    _, source, tree = _parse_bridge()
    wanted_assigns = {"_IEND", "_PNG_BUF"}
    wanted_funcs = {"_raw_frame", "_png_rgba"}
    parts = []
    for node in tree.body:
        if isinstance(node, ast.Assign):
            targets = {t.id for t in node.targets if isinstance(t, ast.Name)}
            if targets & wanted_assigns:
                parts.append(ast.get_source_segment(source, node))
        elif isinstance(node, ast.FunctionDef) and node.name in wanted_funcs:
            parts.append(ast.get_source_segment(source, node))
    env = {"struct": struct, "zlib": zlib, "sys": sys}
    exec(compile("\n\n".join(parts), "isolated-bridge-png", "exec"), env)
    return env


def _extract_pacing_harness():
    _, source, tree = _parse_bridge()
    main_fn = next(
        n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name == "main"
    )
    interval_init = None
    for stmt in main_fn.body:
        if isinstance(stmt, ast.Assign):
            for target in stmt.targets:
                if isinstance(target, ast.Name) and target.id == "interval_ms":
                    interval_init = ast.literal_eval(stmt.value)
    names = {"message", "snapshot_done", "capture", "schedule", "stop", "settle", "terminated"}
    callbacks = [
        n for n in main_fn.body if isinstance(n, ast.FunctionDef) and n.name in names
    ]
    snippet = f"""def synthetic(buf, boot):
    started = stopping = changed = drawing = scheduled = False
    visible = True
    visibility_epoch = 0
    paint_epoch = 0
    snapshot_epoch = 0
    terminal = None
    prev_frame = None
    draw_start = 0.0
    interval_ms = {interval_init!r}
    host_document = "https://aurora.invalid/"
    document_sealed = False
    source_token = "test-token"
"""
    for callback in callbacks:
        snippet += textwrap.indent(ast.get_source_segment(source, callback), "    ") + "\n"
    snippet += (
        "    return message, snapshot_done, capture, schedule, "
        "lambda: interval_ms, lambda: draw_start, lambda: drawing\n"
    )
    return interval_init, compile(snippet, "isolated-bridge-pacing", "exec")


def _decode_png_scanlines(png_bytes):
    assert png_bytes.startswith(b"\x89PNG\r\n\x1a\n")
    pos = 8
    ihdr = None
    idat = bytearray()
    saw_iend = False
    while pos + 12 <= len(png_bytes):
        length, tag = struct.unpack_from(">I4s", png_bytes, pos)
        end = pos + 8 + length
        body = png_bytes[pos + 8:end]
        crc = struct.unpack_from(">I", png_bytes, end)[0]
        assert crc == (zlib.crc32(tag + body) & 0xFFFFFFFF), f"CRC mismatch on {tag}"
        if tag == b"IHDR":
            ihdr = struct.unpack(">IIBBBBB", body)
        elif tag == b"IDAT":
            idat.extend(body)
        elif tag == b"IEND":
            assert length == 0 and end + 4 == len(png_bytes)
            saw_iend = True
            break
        pos = end + 4
    assert ihdr is not None and saw_iend
    width, height, bit_depth, color_type, compression, flt, interlace = ihdr
    assert (bit_depth, color_type, compression, flt, interlace) == (8, 6, 0, 0, 0)
    raw = zlib.decompress(bytes(idat))
    row_len = width * 4 + 1
    assert len(raw) == row_len * height
    rows = []
    for y in range(height):
        start = y * row_len
        assert raw[start] == 0, f"unexpected filter byte at row {y}"
        rows.append(raw[start + 1:start + row_len])
    return width, height, b"".join(rows)


class BridgePacingAndPinTests(unittest.TestCase):
    def test_bridge_lf_only_and_check_pin_matches(self):
        raw = BRIDGE_PATH.read_bytes()
        self.assertNotIn(b"\r", raw, "bridge.py must use LF line endings only")
        check = _load_check_module()
        actual = hashlib.sha256(raw).hexdigest()
        self.assertEqual(actual, check.PIN["bridge.py"])
        check.verify_runtime(DECKY_DIR)

    def test_verify_runtime_rejects_tampered_bridge_copy(self):
        check = _load_check_module()
        with tempfile.TemporaryDirectory() as tmp:
            host = Path(tmp)
            for name in ("start-host", "bridge.py"):
                (host / name).write_bytes((DECKY_DIR / name).read_bytes())
            check.verify_runtime(host)
            with (host / "bridge.py").open("ab") as copy:
                copy.write(b"\n")
            with self.assertRaisesRegex(check.Failure, r"^package-revision-bridge\.py$"):
                check.verify_runtime(host)

    def test_png_rgba_uses_zlib_level_1_never_level_0(self):
        _, _, tree = _parse_bridge()
        png_fn = next(
            n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name == "_png_rgba"
        )
        compress_levels = []
        for node in ast.walk(png_fn):
            if (
                isinstance(node, ast.Call)
                and isinstance(node.func, ast.Attribute)
                and node.func.attr == "compress"
            ):
                if len(node.args) >= 2:
                    compress_levels.append(ast.literal_eval(node.args[1]))
                for kw in node.keywords:
                    if kw.arg == "level":
                        compress_levels.append(ast.literal_eval(kw.value))
        self.assertTrue(compress_levels, "expected zlib.compress call in _png_rgba")
        for level in compress_levels:
            self.assertEqual(level, 1, "zlib level must be 1 (level=0 is strictly forbidden)")

    def test_png_rgba_valid_png_reuses_buffer_and_handles_stride_and_argb(self):
        env = _extract_png_helpers()
        _png_rgba = env["_png_rgba"]
        _raw_frame = env["_raw_frame"]
        _PNG_BUF = env["_PNG_BUF"]
        check = _load_check_module()

        # 1. Verify check.check_frame accepts _png_rgba output at check.SIZE (480x256).
        w, h = check.SIZE
        stride = w * 4 + 16
        row_a = bytes((x * 7 + 13) & 0xFF for x in range(w * 4))
        padded_a = b"".join(row_a + b"\xEE" * 16 for _ in range(h))
        png_a = _png_rgba(("rgba", stride, padded_a), w, h)
        check.check_frame(png_a)
        dw, dh, pixels_a = _decode_png_scanlines(png_a)
        self.assertEqual((dw, dh), (w, h))
        self.assertEqual(pixels_a, row_a * h)
        buf_id = id(_PNG_BUF[2])

        # 2. Second call with same (w, h) must reuse _PNG_BUF[2] without stale bytes.
        row_b = bytes((x * 3 + 91) & 0xFF for x in range(w * 4))
        tight_b = row_b * h
        png_b = _png_rgba(("rgba", w * 4, tight_b), w, h)
        check.check_frame(png_b)
        self.assertEqual(id(_PNG_BUF[2]), buf_id, "_PNG_BUF[2] should be reused for identical (w, h)")
        _, _, pixels_b = _decode_png_scanlines(png_b)
        self.assertEqual(pixels_b, tight_b)

        # 3. Different dimensions allocate a fresh buffer and decode cleanly.
        w2, h2 = 8, 4
        pixels_c = bytes((i * 11 + 5) & 0xFF for i in range(w2 * h2 * 4))
        png_c = _png_rgba(("rgba", w2 * 4, pixels_c), w2, h2)
        self.assertEqual((_PNG_BUF[0], _PNG_BUF[1]), (w2, h2))
        self.assertNotEqual(id(_PNG_BUF[2]), buf_id)
        self.assertEqual(_decode_png_scanlines(png_c), (w2, h2, pixels_c))

        # 4. argb-native fallback path (both opaque fast path and premultiplied alpha).
        if sys.byteorder == "little":
            opaque_row = bytes([30, 20, 10, 255, 60, 50, 40, 255])  # BGRA -> RGBA
            semi_row = bytes([50, 25, 100, 128, 0, 0, 0, 0])
        else:
            opaque_row = bytes([255, 10, 20, 30, 255, 40, 50, 60])  # ARGB -> RGBA
            semi_row = bytes([128, 100, 25, 50, 0, 0, 0, 0])
        png_argb = _png_rgba(("argb-native", 8, opaque_row + semi_row), 2, 2)
        _, _, argb_pixels = _decode_png_scanlines(png_argb)
        self.assertEqual(
            argb_pixels[:8],
            bytes([10, 20, 30, 255, 40, 50, 60, 255]),
        )
        # Unpremultiplied semi-transparent pixel: round(v * 255 / 128)
        self.assertEqual(
            argb_pixels[8:],
            bytes([
                min(255, (100 * 255 + 64) // 128),
                min(255, (25 * 255 + 64) // 128),
                min(255, (50 * 255 + 64) // 128),
                128,
                0, 0, 0, 0,
            ]),
        )

        # 5. _raw_frame avoids extra bytes() copy when block.get_data() is already bytes.
        raw_bytes = b"\x11\x22\x33\x44" * 4

        class FakeDownloader:
            def __init__(self, payload):
                self._payload = payload

            def set_format(self, fmt):
                pass

            def download_bytes(self):
                return NS(get_data=lambda: self._payload), 8

        fake_gdk_bytes = NS(
            MemoryFormat=NS(R8G8B8A8=1),
            TextureDownloader=NS(new=lambda _tex: FakeDownloader(raw_bytes)),
        )
        fmt, out_stride, out_data = _raw_frame(object(), fake_gdk_bytes, 2, 2)
        self.assertEqual((fmt, out_stride), ("rgba", 8))
        self.assertIs(out_data, raw_bytes)

        raw_ba = bytearray(raw_bytes)
        fake_gdk_ba = NS(
            MemoryFormat=NS(R8G8B8A8=1),
            TextureDownloader=NS(new=lambda _tex: FakeDownloader(raw_ba)),
        )
        fmt2, out_stride2, out_data2 = _raw_frame(object(), fake_gdk_ba, 2, 2)
        self.assertEqual((fmt2, out_stride2, out_data2), ("rgba", 8, raw_bytes))
        self.assertIsInstance(out_data2, bytes)

    def _make_harness(self, *, encode_hook=None, raw_hook=None):
        interval_init, compiled = _extract_pacing_harness()
        clock = [10.0]
        timers = []
        sent = []
        snapshots = []

        def timeout_add(delay, callback):
            timers.append((delay, callback))

        def get_snapshot(region, options, cancellable, cb):
            snapshots.append(cb)

        fake_glib = NS(
            IO_IN=1, IO_HUP=2, IO_ERR=4, Error=RuntimeError,
            timeout_add=timeout_add,
            io_add_watch=lambda *args: None,
        )
        fake_webkit = NS(
            SnapshotRegion=NS(VISIBLE=0),
            SnapshotOptions=NS(NONE=0),
        )
        env = dict(
            GLib=fake_glib,
            loop=NS(quit=lambda: None),
            os=NS(read=lambda *_: b""),
            time=NS(monotonic=lambda: clock[0]),
            json=json,
            MAX_POST=192 * 1024,
            MAX_COMMAND=8 * 1024 * 1024,
            MAX_PNG=6 * 1024 * 1024,
            width=4,
            height=2,
            require=lambda ok: None if ok else (_ for _ in ()).throw(RuntimeError("require")),
            evaluate=lambda *args: None,
            receive=lambda *args: True,
            send=lambda item, payload=b"": sent.append((item, payload)),
            _raw_frame=raw_hook or (lambda *_: ("rgba", 16, b"\x01" * 32)),
            _png_rgba=encode_hook or (lambda *_: b"png-frame"),
            Gdk=None,
            WebKit=fake_webkit,
            web=NS(get_snapshot=get_snapshot),
        )
        exec(compiled, env)
        message, snapshot_done, capture, schedule, get_interval, get_draw_start, get_drawing = (
            env["synthetic"](bytearray(), {"name": "Pacing"})
        )
        return NS(
            interval_init=interval_init,
            clock=clock,
            timers=timers,
            sent=sent,
            snapshots=snapshots,
            message=message,
            snapshot_done=snapshot_done,
            capture=capture,
            schedule=schedule,
            get_interval=get_interval,
            get_draw_start=get_draw_start,
            get_drawing=get_drawing,
        )

    def test_pacing_8ms_120hz_budget_heavy_yield_idle_wakeup_and_160hz_ceiling(self):
        h = self._make_harness()
        self.assertEqual(h.interval_init, 8)
        self.assertEqual(h.get_interval(), 8)

        frame_seq = [0]

        def finish_current_frame(draw_ms):
            frame_seq[0] += 1
            h.clock[0] += draw_ms / 1000.0
            cb = h.snapshots.pop(0)
            tex = NS(get_width=lambda: 4, get_height=lambda: 2)
            cb(NS(get_snapshot_finish=lambda _: tex), object())

        # Initial dirty before first draw (draw_start == 0.0): coalesce at 8ms (120Hz).
        h.schedule()
        self.assertEqual(len(h.timers), 1)
        delay, cb = h.timers.pop(0)
        self.assertEqual(delay, 8)

        # Normal 3.2ms draw with pending dirty -> remaining budget = max(1, 8 - 3) = 5ms (~8.2ms total period).
        h.clock[0] += delay / 1000.0
        cb()
        h.schedule()  # dirty while drawing
        finish_current_frame(3.2)
        delay, cb = h.timers.pop(0)
        self.assertEqual(delay, 5)
        self.assertEqual(h.get_interval(), 5)

        # Very fast 1.2ms draw -> remaining budget = max(1, 8 - 1) = 7ms (~8.2ms period, 120Hz native).
        h.clock[0] += delay / 1000.0
        cb()
        h.schedule()
        finish_current_frame(1.2)
        delay, cb = h.timers.pop(0)
        self.assertEqual(delay, 7)

        # Near-budget 7.2ms draw -> remaining budget = max(1, 8 - 7) = 1ms.
        h.clock[0] += delay / 1000.0
        cb()
        h.schedule()
        finish_current_frame(7.2)
        delay, cb = h.timers.pop(0)
        self.assertEqual(delay, 1)

        # Heavy 12.2ms draw -> yields 1ms floor instead of double-waiting.
        h.clock[0] += delay / 1000.0
        cb()
        h.schedule()
        finish_current_frame(12.2)
        delay, cb = h.timers.pop(0)
        self.assertEqual(delay, 1)

        # Complete frame cleanly, stay idle -> 0 timers, 0 frames, 0 power; dirty later wakes in 1ms.
        h.clock[0] += delay / 1000.0
        cb()
        finish_current_frame(3.2)
        self.assertEqual(h.timers, [])
        sent_before_idle = len(h.sent)
        h.clock[0] += 5.0
        self.assertEqual(h.timers, [])
        self.assertEqual(h.snapshots, [])
        self.assertEqual(len(h.sent), sent_before_idle)
        h.schedule()
        delay, cb = h.timers.pop(0)
        self.assertEqual(delay, 1)

        # Verify 120Hz native throughput is unlocked and renderer.rs 160 frames/sec ceiling is never exceeded.
        for draw_ms in (0, 1, 1.2, 3.2, 4.2, 7.2, 8, 12, 18, 25):
            with self.subTest(draw_ms=draw_ms):
                sim = self._make_harness()
                delivery_times = []
                sim.schedule()
                for _ in range(200):
                    delay, cap = sim.timers.pop(0)
                    sim.clock[0] += delay / 1000.0
                    cap()
                    sim.schedule()  # continuously dirty
                    sim.clock[0] += draw_ms / 1000.0
                    cb = sim.snapshots.pop(0)
                    tex = NS(get_width=lambda: 4, get_height=lambda: 2)
                    cb(NS(get_snapshot_finish=lambda _: tex), object())
                    delivery_times.append(sim.clock[0])
                max_in_window = 0
                for i, t0 in enumerate(delivery_times):
                    in_window = sum(1 for t in delivery_times[i:] if t - t0 < 1.0)
                    if in_window > max_in_window:
                        max_in_window = in_window
                    self.assertLessEqual(
                        in_window,
                        160,
                        f"exceeded 160 frames/s for draw_ms={draw_ms}: {in_window}",
                    )
                if draw_ms in (0, 1.2, 3.2, 4.2, 7.2):
                    self.assertGreaterEqual(
                        max_in_window,
                        120,
                        f"expected >=120 frames/s for draw_ms={draw_ms}, got {max_in_window}",
                    )

    def test_idle_static_page_emits_zero_frames_and_coalesces_dirty(self):
        h = self._make_harness()
        # Before any dirty notification: zero timers and zero frames.
        self.assertEqual(h.timers, [])
        self.assertEqual(h.sent, [])

        # Multiple dirty signals before capture coalesce into a single 8ms timer.
        h.schedule()
        h.schedule()
        h.schedule()
        self.assertEqual(len(h.timers), 1)
        delay, cap = h.timers.pop(0)
        self.assertEqual(delay, 8)

        # Render the single dirty frame; once static, no follow-up timer is scheduled.
        h.clock[0] += delay / 1000.0
        cap()
        h.clock[0] += 0.002
        tex = NS(get_width=lambda: 4, get_height=lambda: 2)
        h.snapshots.pop(0)(NS(get_snapshot_finish=lambda _: tex), object())
        self.assertEqual(len(h.sent), 1)
        self.assertEqual(h.timers, [])
        self.assertFalse(h.get_drawing())

        # Long static idle period emits 0 additional frames and schedules 0 timers.
        h.clock[0] += 60.0
        self.assertEqual(len(h.sent), 1)
        self.assertEqual(h.timers, [])
        self.assertEqual(h.snapshots, [])

    def test_identical_frame_skips_png_encode_and_send(self):
        encoded = []
        payload = [b"\xAA" * 32]

        def raw_hook(*_):
            return ("rgba", 16, payload[0])

        def encode_hook(frame, w, h):
            encoded.append((frame, w, h))
            return b"encoded-" + bytes([len(encoded)])

        h = self._make_harness(encode_hook=encode_hook, raw_hook=raw_hook)
        tex = NS(get_width=lambda: 4, get_height=lambda: 2)
        view = NS(get_snapshot_finish=lambda _: tex)

        # Frame 1: encodes and sends.
        h.schedule()
        _, cap = h.timers.pop(0)
        cap()
        h.snapshots.pop(0)(view, object())
        self.assertEqual(len(encoded), 1)
        self.assertEqual(len(h.sent), 1)

        # Frame 2 (identical pixels): skips _png_rgba and skips wire send.
        h.schedule()
        _, cap = h.timers.pop(0)
        cap()
        h.snapshots.pop(0)(view, object())
        self.assertEqual(len(encoded), 1)
        self.assertEqual(len(h.sent), 1)

        # Frame 3 (changed pixels): encodes and sends again.
        payload[0] = b"\xBB" * 32
        h.schedule()
        _, cap = h.timers.pop(0)
        cap()
        h.snapshots.pop(0)(view, object())
        self.assertEqual(len(encoded), 2)
        self.assertEqual(len(h.sent), 2)

    def test_focus_js_lf_only_and_reflow_guards_present(self):
        raw = FOCUS_PATH.read_bytes()
        self.assertNotIn(b"\r", raw, "focus.js must use LF line endings only")
        text = raw.decode("utf-8")

        # focus(): scrollIntoView precedes flushSync.
        focus_start = text.index("export function focus(node)")
        focus_end = text.index("export function takeFocus(root)")
        focus_body = text[focus_start:focus_end]
        self.assertLess(
            focus_body.index("node.scrollIntoView("),
            focus_body.index("flushSync("),
        )

        # focusFirst(): scrollIntoView precedes flushSync.
        ff_start = text.index("export function focusFirst()")
        ff_end = text.index("let recoveryPending = false;")
        ff_body = text[ff_start:ff_end]
        self.assertLess(
            ff_body.index("active.scrollIntoView("),
            ff_body.index("flushSync("),
        )

        # scroll(): checks !(extent > 0) before calling getComputedStyle.
        scroll_start = text.index("function scroll(node, delta, horizontal = false)")
        scroll_end = text.index("function clipped(node)")
        scroll_body = text[scroll_start:scroll_end]
        self.assertLess(
            scroll_body.index("if (!(extent > 0)) continue;"),
            scroll_body.index("getComputedStyle(parent)"),
        )

        # neighbor(): instantiates per-call local gridCache and rectCache.
        nb_start = text.index("function neighbor(root, from, key)")
        nb_body = text[nb_start:scroll_start]
        self.assertIn("const gridCache = new Map();", nb_body)
        self.assertIn("const rectCache = new Map();", nb_body)


if __name__ == "__main__":
    unittest.main()
