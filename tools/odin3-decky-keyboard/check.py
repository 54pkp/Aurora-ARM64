#!/usr/bin/env python3
"""Synthetic Decky keyboard test. No Loader, RPC acknowledgements or plugin paths."""
import asyncio
import hashlib
import json
import os
from pathlib import Path
import platform
import stat
import struct
import sys
import tempfile
import zlib

HERE = Path(__file__).resolve().parent
# Only the reviewed package launcher may run outside its own sandbox.
PIN = {
    "start-host": "a0b13e3d2a74955124d906c4fe346a937cf0d04955588f243af4358dac78dae8",
    "bridge.py": "866a7bfbaff4ab96938ca48f71b4b364d52e5b6e7ba9ba62c9b7fc4fe0ae35ee",
}
PROBE_SHA256 = "1d4eddc3ae65e5d55675a12578a3c2e054db33bc0eb2bdf68dbbe8869949c646"
MAX_LINE = 192 * 1024 * 12 + 1
MAX_PNG = 6 * 1024 * 1024
PNG = b"\x89PNG\r\n\x1a\n"
SIZE = (480, 256)


class Failure(Exception):
    pass


def need(test, code):
    if not test:
        raise Failure(code)


def wire(obj):
    return (json.dumps(obj, sort_keys=True, ensure_ascii=True, separators=(",", ":")) + "\n").encode()


def packet(raw):
    def unique(pairs):
        obj = dict(pairs)
        need(len(obj) == len(pairs), "duplicate-key")
        return obj

    def invalid(_):
        raise Failure("invalid-number")

    try:
        obj = json.loads(raw.decode("utf-8"), object_pairs_hook=unique,
                         parse_constant=invalid, parse_float=invalid)
        need(type(obj) is dict, "invalid-object")
        return obj
    except (ValueError, RecursionError):
        raise Failure("invalid-json") from None


def regular(path, limit):
    info = path.lstat()
    need(stat.S_ISREG(info.st_mode) and 0 < info.st_size <= limit, "invalid-file")
    data = path.read_bytes()
    need(len(data) == info.st_size, "file-changed")
    return data


def digest(data):
    return hashlib.sha256(data).hexdigest()


def verify_runtime(host):
    for name, sha in PIN.items():
        need(digest(regular(host / name, 128 * 1024)) == sha, "package-revision-" + name)


HOST_JS_SOURCE_GLOBS = (
    "*.js",
    "*.jsx",
    "*.css",
    "services/*.js",
    "ui/*.js",
    "ui/*.jsx",
)


def verify_host_js_freshness(source_dir, *, require_dist=False):
    """Fail if dist/host.js is older than any Decky JS/JSX/CSS source file."""
    dist_host = source_dir / "dist" / "host.js"
    try:
        dist_info = dist_host.lstat()
    except FileNotFoundError:
        if require_dist:
            raise Failure("missing-host-js") from None
        return False
    need(stat.S_ISREG(dist_info.st_mode) and dist_info.st_size > 0, "invalid-file")
    dist_mtime = dist_info.st_mtime_ns
    for pattern in HOST_JS_SOURCE_GLOBS:
        for src in source_dir.glob(pattern):
            try:
                src_info = src.lstat()
            except FileNotFoundError:
                continue
            if stat.S_ISREG(src_info.st_mode) and src_info.st_mtime_ns > dist_mtime:
                raise Failure("stale-host-js")
    return True


def package(host, expected):
    need(host.name == "decky" and host.parent.name == "libexec"
         and host.is_dir() and not host.is_symlink(), "package-directory")
    need({p.name for p in host.iterdir()} == set(PIN) | {"host.js", "NOTICE"}, "package-contents")
    verify_runtime(host)
    regular(host / "NOTICE", 1024 * 1024)
    script = regular(host / "host.js", 8 * 1024 * 1024)
    actual = digest(script)
    need(expected is None or expected.lower() == actual, "frontend-revision")
    need(b"AuroraDecky" in script and b"keyboard" in script, "missing-keyboard")
    launcher = host / "start-host"
    need(os.access(launcher, os.X_OK), "launcher-permissions")
    return launcher, actual


def boot():
    source = regular(HERE / "probe.mjs", 32 * 1024).replace(b"\r\n", b"\n")
    need(digest(source) == PROBE_SHA256, "fixture-revision")
    return {"action": "boot", "width": SIZE[0], "height": SIZE[1], "data": {
        "name": "Aurora API2 Test", "version": "0.0.1", "language": "schinese",
        "apps": [], "messages": {}, "game": None, "visible": True, "readOnly": False,
        "source": source.decode("utf-8")}}


def plan():
    """Fixed ordered pairs of host commands and required page acknowledgements."""
    steps = []

    def send(action, data, *messages):
        cmd = {"action": action}
        if data is not None:
            cmd["data"] = data
        steps.append((case, cmd, messages))

    def revoke(i):
        return {"type": "keyboard", "id": i, "cancel": True}

    def marker(code):
        return {"type": "warning", "code": code}

    def check(stage):
        send("emit", {"name": "check_keyboard", "args": [stage]}, marker("ime_" + stage))

    def start(i, value="A😀中", previous=None):
        search = value == "NEXT"
        request = {"type": "keyboard", "id": i, "secret": False, "value": value,
                   "selectionStart": 1, "selectionEnd": 1 if search else 3,
                   "maxLength": 12, "inputType": "search" if search else "text"}
        messages = [request] if previous is None else [revoke(previous), request]
        send("key", "accept", *messages)

    def cancel(i):
        send("input", {"id": i, "cancel": True})

    def stale(i):
        send("input", {"id": i, "value": "STALE", "caret": 1})

    case = "cancel"
    start(1)
    check("zero")  # The native editor retains all in-progress composition.
    check("zero")
    cancel(1)
    stale(1)
    check("zero")

    case = "focus-loss"
    start(2)
    send("key", "down", revoke(2))
    stale(2)
    check("zero")

    case = "reopen"
    start(3, "NEXT")
    start(4, "NEXT", previous=3)
    stale(3)
    check("zero")
    cancel(4)
    check("zero")
    send("key", "up")

    case = "chinese"
    start(5)
    stale(4)  # The next valid reply must still work.
    check("zero")
    check("zero")
    send("input", {"id": 5, "value": "A你好中", "caret": 3})
    check("one")
    stale(5)
    check("one")

    case = "route"
    start(6, "A你好中")
    send("emit", {"name": "check_keyboard", "args": ["route"]}, revoke(6))
    check("routed")
    start(7, "ROUTE")
    stale(6)
    check("routed")
    cancel(7)
    check("routed")

    case = "protected"
    check("guard")
    check("routed")

    case = "hide-dispose"
    send("key", "back")
    start(8)
    send("visible", False, revoke(8))
    stale(8)
    send("visible", True)
    check("restored")
    start(9)
    send("dispose", None, {"type": "disposed", "dismounted": True, "revoked": 9})
    return steps


def check_frame(data):
    need(data.startswith(PNG), "frame-signature")
    pos, pixels = 8, False
    while pos + 12 <= len(data):
        length, kind = struct.unpack_from(">I4s", data, pos)
        end = pos + 8 + length
        need(end + 4 <= len(data), "frame-length")
        need(zlib.crc32(data[pos + 4:end]) == struct.unpack_from(">I", data, end)[0], "frame-crc")
        if pos == 8:
            need(kind == b"IHDR" and length == 13
                 and struct.unpack_from(">II", data, pos + 8) == SIZE, "frame-geometry")
        if kind == b"IDAT" and length:
            pixels = True
        if kind == b"IEND":
            need(pixels and not length and end + 4 == len(data), "frame-end")
            return
        pos = end + 4
    raise Failure("frame-incomplete")


MOUNT = {"type": "mounted", "routeCount": 1, "alwaysRender": False}


def message_hint(item):
    # Limit failure reports to protocol tags and the bridge's exception classes.
    # A JS exception or notification can contain the entire input.
    kind = item.get("type")
    if kind == "error":
        error = item.get("message")
        if error in ("RuntimeError", "TypeError", "ImportError", "ValueError", "KeyError", "OSError"):
            return "bridge-" + error
        return "unclassified-error"
    return kind if kind in ("mounted", "keyboard", "warning", "service", "call", "close", "back") else "other"


async def drive(reader, writer, report):
    report.update(stage="mount", frames=0, commands=0, messages=0)
    counts = dict(opens=0, revoked=0, cancelled=0, chinese_commits=0, stale_ignored=0)

    async def send(cmd):
        writer.write(wire(cmd))
        await writer.drain()

    async def receive(first_frame=False):
        while True:
            raw = await reader.readline()
            if not raw:
                return None
            need(len(raw) <= MAX_LINE and raw.endswith(b"\n"), "line-boundary")
            item = packet(raw)
            if item.get("type") != "frame":
                report["messages"] += 1
                return item
            size = item.get("bytes")
            fields = set(item)
            epoch = item.get("visibilityEpoch")
            shape = fields == {"type", "bytes"} or (
                fields == {"type", "bytes", "visibilityEpoch"}
                and type(epoch) is int and 0 < epoch < 2**64 and epoch % 2 == 0
            )
            need(shape and type(size) is int and 0 < size <= MAX_PNG, "frame-header")
            report["frames"] += 1
            need(report["frames"] <= 256, "excess-frames")
            check_frame(await reader.readexactly(size))
            if first_frame:
                return "snapshot"

    async def expect(expected):
        item = await receive()
        need(item is not None, "early-exit")
        # JSON canonicalisation also distinguishes true from 1.
        if wire(item) != wire(expected):
            report["message_hint"] = message_hint(item)
            raise Failure("unexpected-message")
        if item["type"] == "keyboard":
            counts["revoked" if item.get("cancel") else "opens"] += 1
        elif item["type"] == "disposed" and item.get("revoked") == 9:
            counts["revoked"] += 1

    await send(boot())
    await expect(MOUNT)
    if not report["frames"]:
        report["stage"] = "first-frame"
        need(await receive(first_frame=True) == "snapshot", "missing-first-frame")
    for case, cmd, messages in plan():
        report["stage"] = case
        report["commands"] += 1
        await send(cmd)
        if cmd["action"] == "input":
            reply = cmd["data"]
            if reply.get("cancel"):
                counts["cancelled"] += 1
            elif reply["value"] == "STALE":
                counts["stale_ignored"] += 1
            else:
                counts["chinese_commits"] += 1
        for expected in messages:
            await expect(expected)
    report["stage"] = "shutdown"
    writer.close()
    need(await receive() is None, "message-after-dispose")
    need(report["commands"] == 43 and report["messages"] == 31, "incomplete-test")
    need(counts == dict(opens=9, revoked=5, cancelled=3, chinese_commits=1, stale_ignored=7),
         "session-counts")
    report.update(counts)


def diagnostic_tags(data):
    """Expose only known categories, never process output, pages or host paths."""
    tags = {
        "sandbox": (b"bwrap:", b"bubblewrap", b"namespace"),
        "permissions": (b"permission denied", b"operation not permitted"),
        "missing-file": (b"no such file", b"not found"),
        "broadway": (b"broadway", b"cannot open display"),
        "bus": (b"dbus", b"d-bus"),
        "fonts": (b"fontconfig", b"pango"),
        # Static diagnoses only. Keep even synthetic CI stderr private.
        "bus-proxy": (b"xdg-dbus-proxy", b"dbus proxy"),
        "bus-exit": (b"dbus-run-session: child",),
        "bwrap-error": (b"bwrap: ",),
        "glib-fatal": (b"glib-error", b"glib-gio-error", b"g_error", b"** error"),
        "child-signal": (b"signal 6", b"signal 11", b"signal 5"),
        "bus-config": (b"configuration file", b"auth failed", b"busconfig"),
        "launcher-abort": (b"unexpectedly", b"aborted", b"abort trap"),
        "assertion": (b"assertion", b"release_assert", b"assert failed"),
        "socket": (b"connect(", b"connection refused", b"socket"),
        "child-io": (b"failed to read", b"failed to write", b"short read", b"broken pipe"),
        "child-exec": (b"execvp", b"cannot execute", b"failed to execute", b"exec "),
        "library": (b"shared object", b"shared libraries", b"symbol lookup"),
        "namespace-policy": (b"no permissions", b"user namespaces", b"userns", b"unshare"),
        "uid-map": (b"uid_map", b"gid_map", b"uid map", b"gid map"),
        "resource-limit": (b"limit", b"no space", b"out of memory", b"cannot allocate"),
        "invalid": (b"invalid argument", b"bad file descriptor", b"invalid option"),
        "conflict": (b"already exists", b"file exists", b"not a directory", b"is a directory"),
        "read-only": (b"read-only", b"read only"),
        "mount": (b"mount", b"bind ", b"mkdir", b"symlink", b"source path"),
        "seccomp": (b"seccomp", b"prctl"),
        "network-namespace": (b"loopback", b"netlink", b"network namespace"),
        "path-dev": (b"/dev/", b"/proc/"),
        "path-lib": (b"/lib64", b"/lib/", b"/usr/lib"),
        "path-sys": (b"/sys/",),
        "path-etc": (b"/etc/",),
        "path-usr-bin": (b"/usr/bin", b"/usr/sbin"),
        "path-run": (b"/run/", b"/tmp/run"),
        "path-home": (b"/tmp/home",),
        "path-var": (b"/var/",),
        "flatpak": (b"flatpak",),
        "python": (b"traceback", b"importerror", b"typelib"),
        "webkit": (b"webkit", b"webprocess"),
        "gtk": (b"gtk-", b"gdk-"),
        "renderer": (b"egl", b"dmabuf", b"gbm", b"vulkan"),
    }
    text = data.lower()
    return sorted(name for name, hints in tags.items() if any(h in text for h in hints))


async def diagnostics(pipe):
    first = bytearray()
    while chunk := await pipe.read(8192):
        if len(first) < 32768:
            first.extend(chunk[:32768-len(first)])
    return diagnostic_tags(first)


async def run_package(host, expected, report, *, tcg=False):
    report["stage"] = "preflight"
    need(sys.platform == "linux" and platform.machine() in ("aarch64", "arm64")
         and os.getuid() == os.geteuid() != 0, "requires-unprivileged-arm64-linux")
    boot()
    launcher, report["host_js_sha256"] = package(host.absolute(), expected)
    report["stage"] = "launch"
    proc = await asyncio.create_subprocess_exec(
        str(launcher), cwd="/", env={"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8"},
        close_fds=True, stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE, limit=MAX_LINE)
    diagnostic = asyncio.create_task(diagnostics(proc.stderr))
    report["webkit"] = "failed"
    limit = 96 if tcg else 24
    clock = asyncio.get_running_loop().time
    start = clock()
    try:
        await asyncio.wait_for(drive(proc.stdout, proc.stdin, report), limit)
        if tcg:
            elapsed = clock() - start
            report["tcg"] = dict(timeout_s=limit, elapsed_ms=int(elapsed * 1000),
                                 over_native=elapsed >= 24)
            need(elapsed < limit, "timeout")
        need(await asyncio.wait_for(proc.wait(), 2) == 0, "renderer-exit")
    finally:
        proc.stdin.close()
        if proc.returncode is None:
            try:
                proc.kill()
            except ProcessLookupError:
                pass
            # Never call communicate() while the private stderr reader is active.
            async def drain():
                while await proc.stdout.read(65536):
                    pass
                await proc.wait()
            await asyncio.wait_for(drain(), 3)
        try:
            tags = await asyncio.wait_for(diagnostic, 2)
        except asyncio.TimeoutError:
            tags = ["diagnostics-timeout"]
        if proc.returncode:
            report["renderer_status"] = proc.returncode
        if tags:
            report["runtime_hints"] = tags
    report.update(webkit="passed", checks=list(dict.fromkeys(case for case, _, _ in plan())),
                  protected_fields=13, protected_requests=0)


def snapshot(epoch=None):
    def chunk(kind, body):
        return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))

    header = struct.pack(">IIBBBBB", *SIZE, 8, 0, 0, 0, 0)
    body = zlib.compress(bytes((SIZE[0] + 1) * SIZE[1]))
    image = PNG + chunk(b"IHDR", header) + chunk(b"IDAT", body) + chunk(b"IEND", b"")
    meta = {"type": "frame", "bytes": len(image)}
    if epoch is not None:
        meta["visibilityEpoch"] = epoch
    return wire(meta) + image


async def simulate(report):
    """Only memory streams. No helper startup, package access or JS execution."""
    report["stage"] = "self-test"
    diagnostic = asyncio.StreamReader()
    diagnostic.feed_data(b"bwrap: permission denied /private-path\n" + bytes(40000) + b"glib Gtk-")
    diagnostic.feed_eof()
    need(await diagnostics(diagnostic) == ["bwrap-error", "permissions", "sandbox"], "diagnostic-redaction")
    need(diagnostic_tags(b"bwrap: Can't make symlink /usr/lib/a-data: Read-only file system")
         == ["bwrap-error", "mount", "path-lib", "read-only", "sandbox"], "mount-diagnostic-redaction")
    need(diagnostic_tags(b"bwrap: setting up uid map: Invalid argument")
         == ["bwrap-error", "invalid", "sandbox", "uid-map"], "namespace-diagnostic-redaction")
    need(message_hint({"type": "error", "message": "RuntimeError"}) == "bridge-RuntimeError",
         "exception-class")
    need(message_hint({"type": "error", "message": "sensitive"}) == "unclassified-error"
         and message_hint({"type": ["sensitive"]}) == "other", "message-redaction")
    steps = plan()
    # Independent digest of the ordered keyboard exchange, including the
    # extra old-ID reply before the valid Chinese commit.
    need(digest(wire(steps)) == "d055eabea81cdfbd040f6fe1519c00e9537267c3d3550a5296a68ee4334b3367",
         "recording-revision")
    commands = [wire(boot())] + [wire(cmd) for _, cmd, _ in steps]
    pages = [wire(MOUNT)] + [wire(m) for _, _, messages in steps for m in messages]
    snap = snapshot()

    class Sink:
        def __init__(self):
            self.output = []

        def write(self, data):
            self.output.append(data)

        async def drain(self):
            pass

        def close(self):
            pass

    async def run(data):
        reader = asyncio.StreamReader(limit=MAX_LINE)
        reader.feed_data(data)
        reader.feed_eof()
        sink, counts = Sink(), {}
        await drive(reader, sink, counts)
        need(sink.output == commands, "command-order")
        return counts

    normal = pages[0] + snap + b"".join(pages[1:])
    valid = [normal, snap + b"".join(pages), snap.join(pages) + snap,
             normal.replace(snap, snapshot(2))]
    for data in valid:
        counts = await run(data)
        need(counts["frames"] > 0, "missing-frame")
    guard = wire({"type": "warning", "code": "ime_guard"})
    leak = wire({"type": "keyboard", "id": 10, "secret": False, "value": "SYNTHETIC_ONLY"})
    request = pages[1]
    bad = [
        normal.replace(guard, leak + guard),
        normal.replace(guard, wire({"type": "service", "id": 1})),
        normal.replace(guard, wire({"type": "call", "id": 1})),
        normal.replace(request, b"", 1),
        normal.replace(request, request * 2, 1),
        normal.replace(request, pages[3], 1),
        normal.replace(request, request.replace(b'"id":1', b'"id":true'), 1),
        normal.replace(request, request.replace(b'"id":1', b'"id":1,"id":1'), 1),
        normal.replace(request, request.replace(b'"id":1', b'"id":NaN'), 1),
        normal.replace(request, request.replace(b'"selectionEnd":3', b'"selectionEnd":2'), 1),
        normal.replace(pages[-1], b""),
        normal.replace(pages[-1], pages[-1].replace(b'true', b'false')),
        normal.replace(pages[-1], pages[-1].replace(b'9', b'8')),
        normal.replace(pages[-1], pages[-1].replace(b'9', b'true')),
        normal + pages[-1],
        normal + leak,
        normal.replace(snap, b""),
        normal.replace(snap, snap[:-1] + b"!"),
        pages[0] + snap[:-1],
        pages[0] + wire({"type": "frame", "bytes": MAX_PNG + 1}),
        *[normal.replace(snap, snapshot(epoch)) for epoch in (0, 1, -2, 2.0, "2", True, 2**64)],
        b"x" * (MAX_LINE + 1) + b"\n",
    ]
    for i, data in enumerate(bad):
        try:
            await run(data)
        except (Failure, asyncio.IncompleteReadError, ValueError):
            continue
        raise Failure("invalid-stream-accepted-" + str(i))
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "dist").mkdir()
        (root / "services").mkdir()
        (root / "ui").mkdir()
        src = root / "host.jsx"
        svc = root / "services" / "collections.js"
        ui_src = root / "ui" / "tabs.jsx"
        bundle = root / "dist" / "host.js"
        src.write_text("// host\n", encoding="utf-8")
        svc.write_text("// svc\n", encoding="utf-8")
        ui_src.write_text("// ui\n", encoding="utf-8")
        bundle.write_text("// bundle\n", encoding="utf-8")
        os.utime(src, ns=(1_000_000_000, 1_000_000_000))
        os.utime(svc, ns=(1_000_000_000, 1_000_000_000))
        os.utime(ui_src, ns=(1_000_000_000, 1_000_000_000))
        os.utime(bundle, ns=(2_000_000_000, 2_000_000_000))
        need(verify_host_js_freshness(root, require_dist=True), "freshness-valid")
        os.utime(ui_src, ns=(3_000_000_000, 3_000_000_000))
        try:
            verify_host_js_freshness(root, require_dist=True)
        except Failure as exc:
            need(str(exc) == "stale-host-js", "freshness-error-code")
        else:
            raise Failure("stale-host-js-accepted")
    report.update(valid_streams=len(valid), rejected_streams=len(bad),
                  commands=counts["commands"], messages=counts["messages"])


async def main(argv):
    report = {"test": "odin3-decky-keyboard", "webkit": "not-run", "stage": "arguments"}
    status = 0
    try:
        if argv == ["--self-test"]:
            await simulate(report)
        elif argv == ["--check-source"]:
            report["stage"] = "source"
            source_dir = HERE.parents[1] / "packaging/odin3/decky"
            verify_runtime(source_dir)
            report["host_js_fresh"] = verify_host_js_freshness(source_dir, require_dist=False)
        elif argv == ["--check-freshness"]:
            report["stage"] = "freshness"
            source_dir = HERE.parents[1] / "packaging/odin3/decky"
            verify_runtime(source_dir)
            report["host_js_fresh"] = verify_host_js_freshness(source_dir, require_dist=True)
        elif len(argv) == 2 and argv[0] == "--check-package":
            report["stage"] = "package"
            _, report["host_js_sha256"] = package(Path(argv[1]), None)
        elif len(argv) == 5 and argv[0] == "--host" and (
                argv[2] == "--host-js-sha256" and argv[4] == "--tcg"):
            await run_package(Path(argv[1]), argv[3], report, tcg=True)
        elif len(argv) in (2, 4) and argv[0] == "--host" and (
                len(argv) == 2 or argv[2] == "--host-js-sha256"):
            await run_package(Path(argv[1]), argv[3] if len(argv) == 4 else None, report)
        else:
            raise Failure("use --self-test, --check-source, --check-package <libexec/decky> or --host <libexec/decky> [--host-js-sha256 <digest> [--tcg]]")
        report["stage"] = "complete"
    except (Failure, asyncio.TimeoutError, OSError, ValueError, EOFError) as exc:
        status = 2 if report["stage"] in ("arguments", "preflight", "launch") else 1
        report["error"] = (str(exc) if isinstance(exc, Failure) else
                           "timeout" if isinstance(exc, asyncio.TimeoutError) else "transport-or-file")
    report["ok"] = status == 0
    print(json.dumps(report, sort_keys=True))
    return status


if __name__ == "__main__":
    sys.exit(asyncio.run(main(sys.argv[1:])))
