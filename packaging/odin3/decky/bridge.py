#!/usr/bin/python3
"""Private GTK display bridge. Only UTF-8 JSON commands and bounded PNG replies.
No access to accounts, the Loader socket, desktop session or real display.
"""

import base64
import json
import os
import secrets
import struct
import sys
import time
import zlib
from pathlib import Path

# Keep subprocess noise out of the framed output. Only this process holds
# the close-on-exec descriptor. No cookie, URL or plugin output is logged.
wire = os.fdopen(os.dup(1), "wb", buffering=0)
os.dup2(2, 1)
MAX_COMMAND = 8 * 1024 * 1024
MAX_POST = 192 * 1024
MAX_PNG = 6 * 1024 * 1024
_IEND = b"\x00\x00\x00\x00IEND\xaeB\x60\x82"
_PNG_BUF = [0, 0, bytearray()]


def send(meta, payload=b""):
    line = (json.dumps(meta, ensure_ascii=True, separators=(",", ":")) + "\n").encode()
    for data in (line, payload):
        view = memoryview(data)
        while view:
            n = wire.write(view)
            if not n:
                os._exit(1)
            view = view[n:]


def require(value):
    if not value:
        raise RuntimeError("Invalid renderer context")


def _raw_frame(texture, gdk, width, height):
    # GTK 4.10+: request straight RGBA explicitly; stride may exceed width*4.
    try:
        downloader = gdk.TextureDownloader.new(texture)
        downloader.set_format(gdk.MemoryFormat.R8G8B8A8)
        block, stride = downloader.download_bytes()
        raw = block.get_data()
        data = raw if isinstance(raw, bytes) else bytes(raw)
        if stride >= width * 4 and len(data) == stride * height:
            return "rgba", stride, data
    except (AttributeError, TypeError, ValueError, NotImplementedError):
        pass
    # Older GTK: gdk_texture_download uses native-endian premultiplied ARGB32.
    # Some introspection bindings marshal the output buffer by value; do not
    # transmit the sentinel in that case. Use GTK's validated PNG path instead.
    stride = width * 4
    sentinel = b"\x97" * (stride * height)
    buf = bytearray(sentinel)
    try:
        result = texture.download(buf, stride)
        if isinstance(result, (bytes, bytearray)) and len(result) == len(buf):
            buf = result
        elif buf == sentinel:
            return None
        return "argb-native", stride, bytes(buf)
    except (AttributeError, TypeError, ValueError, NotImplementedError):
        return None


def _png_rgba(frame, width, height):
    fmt, stride, data = frame

    def chunk(tag, payload):
        return (struct.pack(">I", len(payload)) + tag + payload
                + struct.pack(">I", zlib.crc32(payload, zlib.crc32(tag)) & 0xffffffff))

    size = width * 4
    row_len = size + 1
    if _PNG_BUF[0] != width or _PNG_BUF[1] != height:
        _PNG_BUF[0] = width
        _PNG_BUF[1] = height
        _PNG_BUF[2] = bytearray(row_len * height)
    stream = _PNG_BUF[2]
    if fmt == "rgba":
        with memoryview(data) as mv, memoryview(stream) as smv:
            src = 0
            dst = 1
            for _ in range(height):
                smv[dst:dst + size] = mv[src:src + size]
                src += stride
                dst += row_len
            idat = zlib.compress(smv, 1)
    else:
        for y in range(height):
            row = data[y * stride:y * stride + size]
            if sys.byteorder == "little":
                b, g, r, a = row[0::4], row[1::4], row[2::4], row[3::4]
            else:
                a, r, g, b = row[0::4], row[1::4], row[2::4], row[3::4]
            rgba = bytearray(size)
            if a.count(255) == width:
                rgba[0::4], rgba[1::4], rgba[2::4] = r, g, b
            else:
                for c, plane in enumerate((r, g, b)):
                    rgba[c::4] = bytes(min(255, (v * 255 + alpha // 2) // alpha)
                                       if alpha else 0 for v, alpha in zip(plane, a))
            rgba[3::4] = a
            offset = y * row_len + 1  # PNG row filter 0.
            stream[offset:offset + size] = rgba
        with memoryview(stream) as smv:
            idat = zlib.compress(smv, 1)
    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", idat) + _IEND)


def main():
    require(os.environ.get("AURORA_DECKY_PRIVATE") == "1")
    require(
        os.environ.get("HOME") == "/tmp/home"
        and os.environ.get("XDG_RUNTIME_DIR") == "/tmp/run"
    )
    require(os.environ.get("GDK_BACKEND") == "broadway")
    require(
        not any(
            Path(p).exists()
            for p in ("/run/dbus/system_bus_socket", "/dev/input", "/dev/dri", "/home")
        )
    )
    import gi

    gi.require_version("WebKit", "6.0")
    gi.require_version("Gtk", "4.0")
    from gi.repository import Gdk, GLib, Gtk, WebKit

    loop = GLib.MainLoop()
    buf = bytearray()
    while b"\n" not in buf and len(buf) <= MAX_COMMAND:
        part = os.read(0, 65536)
        if not part:
            return
        buf.extend(part)
    require(len(buf) <= MAX_COMMAND)
    line, _, buf = buf.partition(b"\n")
    first = json.loads(line)
    require(first["action"] == "boot" and isinstance(first["data"], dict))
    boot = first["data"]
    width, height = first["width"], first["height"]
    require(260 <= width <= 1920 and 200 <= height <= 1200)
    require(isinstance(boot["source"], str) and isinstance(boot["name"], str))
    window = Gtk.Window()
    window.set_decorated(False)
    window.set_default_size(width, height)
    window.set_resizable(False)
    # Use an ephemeral WebKit data store in addition to the private HOME.
    # The content manager (and its single script message handler) is private
    # to this WebView instance and is never shared with another view.
    manager = WebKit.UserContentManager()
    web = WebKit.WebView(network_session=WebKit.NetworkSession.new_ephemeral(),
                         user_content_manager=manager)
    web.set_size_request(width, height)
    window.set_child(web)
    settings = web.get_settings()
    settings.set_enable_webgl(False)
    settings.set_enable_media(False)
    settings.set_enable_media_stream(False)
    settings.set_javascript_can_open_windows_automatically(False)
    settings.set_allow_file_access_from_file_urls(False)
    settings.set_allow_universal_access_from_file_urls(False)
    web.connect("permission-request", lambda w, q: (q.deny(), True)[1])
    web.connect("run-file-chooser", lambda w, q: (q.cancel(), True)[1])
    web.connect("script-dialog", lambda *_: True)
    # A successful process exit is the renderer's final completion signal.
    # Keep failures out of the wire, which may already contain a partial PNG.
    # 72 missing receipt, 73 malformed receipt, 74 WebKit exited, 75 bridge I/O.
    terminal = None

    def settle(status):
        nonlocal terminal
        if terminal is None:
            terminal = status
            loop.quit()
        return False

    def terminated(*_):
        settle(74)

    web.connect("web-process-terminated", terminated)
    started = False
    stopping = False
    host_document = "https://aurora.invalid/"
    document_sealed = False
    source_token = secrets.token_hex(16)
    visible = boot.get("visible", True) is not False
    visibility_epoch = 0
    paint_epoch = 0
    snapshot_epoch = 0
    changed = False
    drawing = False
    scheduled = False
    prev_frame = None
    draw_start = 0.0
    interval_ms = 8

    def snapshot_done(view, result, epoch=None):
        nonlocal changed, drawing, prev_frame, interval_ms
        if epoch is None:
            epoch = snapshot_epoch
        try:
            # Finish the async operation, even when the WebView terminated
            # earlier in the same GLib dispatch. No new frame after settlement.
            texture = view.get_snapshot_finish(result)
            if stopping or terminal is not None:
                return
            if not visible or epoch != visibility_epoch:
                changed = True
            else:
                if (texture.get_width(), texture.get_height()) != (width, height):
                    send({"type": "error", "message": "Invalid frame size"})
                    settle(75)
                    return
                try:
                    frame = _raw_frame(texture, Gdk, width, height)
                except GLib.Error:
                    frame = None
                if frame is None:
                    png = bytes(texture.save_to_png_bytes().get_data())
                    require(0 < len(png) <= MAX_PNG)
                    frame = ("png", 0, png)
                if (epoch, frame) != prev_frame:
                    if frame[0] != "png":
                        png = _png_rgba(frame, width, height)
                    require(0 < len(png) <= MAX_PNG)
                    header = {"type": "frame", "bytes": len(png)}
                    if epoch != 0:
                        header["visibilityEpoch"] = epoch
                    send(header, png)
                    prev_frame = (epoch, frame)
        except OSError:
            # quit() alone does not fence other already-dispatched callbacks.
            # A partial frame cannot be followed by another wire message.
            settle(75)
            return
        except (ValueError, RuntimeError, TypeError, KeyError, GLib.Error):
            if not stopping and terminal is None:
                try:
                    send({"type": "error", "message": "Snapshot unavailable"})
                except OSError:
                    pass
                settle(75)
            return
        finally:
            drawing = False
            interval_ms = max(1, 8 - int((time.monotonic() - draw_start) * 1000))
        if changed and visible:
            schedule()

    def capture():
        nonlocal changed, drawing, scheduled, draw_start, snapshot_epoch
        scheduled = False
        if (drawing or stopping or terminal is not None or not changed
                or not visible or paint_epoch != visibility_epoch):
            return False
        changed = False
        drawing = True
        epoch = visibility_epoch
        snapshot_epoch = epoch
        draw_start = time.monotonic()
        web.get_snapshot(
            WebKit.SnapshotRegion.VISIBLE,
            WebKit.SnapshotOptions.NONE,
            None,
            lambda view, result, snap_epoch=epoch: snapshot_done(
                view, result, snap_epoch
            ),
        )
        return False

    def schedule():
        nonlocal changed, scheduled, interval_ms
        changed = True
        if (visible and paint_epoch == visibility_epoch and not scheduled
                and not drawing and not stopping and terminal is None):
            scheduled = True
            # Coalesce only dirty pages (120 Hz / 8 ms budget). No periodic screenshot or JS timer.
            delay = 8 if draw_start <= 0.0 else max(1, 8 - int((time.monotonic() - draw_start) * 1000))
            interval_ms = delay
            GLib.timeout_add(delay, capture)

    allowed = {
        "reply",
        "emit",
        "visible",
        "key",
        "pointer",
        "input",
        "dispose",
        "update",
        "bridge",
    }

    def evaluate(action, data, done=None):
        raw = json.dumps(
            data, ensure_ascii=True, separators=(",", ":"), allow_nan=False
        )
        script = "window.AuroraDecky." + action + "(" + raw + ");void 0"
        web.evaluate_javascript(script, -1, None, None, None, done)

    def show_done(view, result, epoch):
        nonlocal paint_epoch
        try:
            # SetView restores focus in a JS microtask. Do not start a
            # current-visit snapshot before that script has completed.
            view.evaluate_javascript_finish(result)
        except (RuntimeError, TypeError, GLib.Error):
            if not stopping and terminal is None and visible and epoch == visibility_epoch:
                settle(75)
            return
        if stopping or terminal is not None or not visible or epoch != visibility_epoch:
            return
        paint_epoch = epoch
        # A visit needs one real receipt even if no pixels changed.
        schedule()

    def stop():
        nonlocal stopping
        if stopping or terminal is not None:
            return False
        stopping = True
        evaluate("dispose", None)
        GLib.timeout_add(500, lambda: settle(72))
        return False

    def receive(_channel, condition):
        nonlocal buf, visible, visibility_epoch
        if stopping or terminal is not None:
            return False
        try:
            if condition:
                part = os.read(0, 65536)
                if not part:
                    # EOF also retires the page. Give pending RPCs the same
                    # bounded disposal window as a normal shutdown.
                    return stop()
                buf.extend(part)
            if len(buf) > MAX_COMMAND:
                raise ValueError()
            while b"\n" in buf:
                line, _, buf = buf.partition(b"\n")
                event = json.loads(line)
                op = event["action"]
                if op not in allowed:
                    raise ValueError()
                if op == "dispose":
                    return stop()
                if op == "visible":
                    requested = event.get("data")
                    require(type(requested) is bool)
                    was_visible = visible
                    visible = requested
                    if visible != was_visible:
                        visibility_epoch += 1
                    if visible and not was_visible:
                        evaluate(op, requested, lambda view, result, epoch=visibility_epoch:
                                 show_done(view, result, epoch))
                    else:
                        evaluate(op, requested)
                    continue
                evaluate(op, event.get("data"))
        except (OSError, ValueError, RuntimeError, TypeError, KeyError, GLib.Error):
            settle(75)
            return False
        return True

    def message(_handler, value):
        nonlocal started
        if terminal is not None:
            return
        try:
            raw = value.to_string()
            if len(raw) > MAX_POST:
                return
            item = json.loads(raw)
            # Only the host-generated top-level document can present this
            # per-run token (printed into the nonce'd inline script below).
            # A frame, another document or a stale callback that cannot prove
            # its source is dropped without any reply or dispatch.
            if not isinstance(item, dict) or item.get("__aurora_host") != source_token:
                return
            item.pop("__aurora_host")
            kind = item["type"]
            if stopping:
                if kind == "disposed":
                    # One fixed, drain-only receipt. Never forward a plugin
                    # message, warning, frame or call after the closing fence.
                    revoked = item.get("revoked")
                    if (set(item) == {"type", "dismounted", "revoked"}
                            and type(item["dismounted"]) is bool
                            and (revoked is None or
                                 type(revoked) is int and 0 < revoked < 2**53)):
                        send({"type": "disposed", "dismounted": item["dismounted"],
                              "revoked": revoked})
                        settle(0)
                    else:
                        settle(73)
                return
            if not started and kind != "ready":
                return
            if kind == "ready" and not started:
                started = True
                evaluate("boot", boot)
                boot.clear()
                # The first read may contain both boot and dispose. Do not
                # let stdin EOF preempt the JS cleanup acknowledgement.
                if buf and not receive(None, None):
                    return
                GLib.io_add_watch(0, GLib.IO_IN | GLib.IO_HUP | GLib.IO_ERR, receive)
            elif kind == "dirty":
                schedule()
            elif kind in (
                "call",
                "cancel",
                "service",
                "back",
                "close",
                "keyboard",
                "mounted",
                "error",
                "warning",
                "bridge_open",
                "bridge_send",
                "bridge_close",
                "storage_sync",
            ):
                send(item)
        except (OSError, ValueError, RuntimeError, TypeError, KeyError, GLib.Error):
            settle(75)

    manager.connect("script-message-received::aurora", message)
    require(manager.register_script_message_handler("aurora", None))

    def policy(_view, decision, kind):
        nonlocal document_sealed
        if kind == WebKit.PolicyDecisionType.NEW_WINDOW_ACTION:
            decision.ignore()
            return True
        if kind != WebKit.PolicyDecisionType.NAVIGATION_ACTION:
            return False
        if document_sealed or started:
            decision.ignore()
            return True
        # Exactly one navigation is ever allowed: the host-generated document
        # that load_html() below is about to load. A redirect, link, subframe,
        # remote embed or script navigation is a second decision and is denied.
        try:
            uri = decision.get_navigation_action().get_request().get_uri() or ""
        except (AttributeError, TypeError, ValueError):
            uri = ""
        if uri != host_document:
            decision.ignore()
            return True
        document_sealed = True
        return False

    web.connect("decide-policy", policy)
    # window.open()/target=_blank never gets a second WebView; the
    # NEW_WINDOW_ACTION decision above already denies it.
    web.connect("create", lambda *_: None)
    nonce = secrets.token_hex(16)
    js = base64.b64encode(Path("/app/host.js").read_bytes()).decode("ascii")
    csp = f"default-src 'none'; script-src 'nonce-{nonce}' blob:; img-src data: blob:; style-src 'unsafe-inline'; font-src data:; frame-src 'none'; child-src 'none'; worker-src 'none'; base-uri 'none'; form-action 'none'; object-src 'none'"
    html = f"""<!doctype html><html><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="{csp}"></head>
    <body><div id="root"></div><div id="toast" hidden></div>
    <script nonce="{nonce}">window.__AURORA_HOST_TOKEN={json.dumps(source_token)};</script>
    <script nonce="{nonce}" src="data:text/javascript;base64,{js}"></script></body></html>"""
    window.present()
    web.load_html(html, host_document)
    loop.run()
    window.destroy()
    return terminal if terminal is not None else 75


if __name__ == "__main__":
    try:
        sys.exit(main())
    except BrokenPipeError:
        pass
    except (OSError, ValueError, RuntimeError, TypeError, KeyError, ImportError) as error:
        send({"type": "error", "message": type(error).__name__})
        sys.exit(1)
