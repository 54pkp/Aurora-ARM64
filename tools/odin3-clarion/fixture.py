#!/usr/bin/python3
"""One-shot, networkless Fedora ARM64 CI guest. Never run on a user display."""
import contextlib
import json
import os
from pathlib import Path
import re
import runpy
import socket
import stat
import struct
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace

RUN = Path("/tmp/run")
OUT = Path("/evidence")
APP = Path("/app/Aurora-Linux-aarch64/launch-aurora")
UID = 12121
LIMIT = 8 * 1024**2
ROUTES = (("quick", 4), ("menu", 7), ("tabs", 5), ("pinyin", 25), ("languages", 36))
SWAY = """xwayland disable
swaybg_command -
default_border none
output HEADLESS-1 mode 1280x720@60Hz scale 1
"""
KDL = """hotkey-overlay { skip-at-startup; }
xwayland-satellite { off; }
animations { off; }
layout {
    gaps 0
    default-column-width { proportion 1.0; }
    focus-ring { off; }
}
"""
ANSI = re.compile(rb"\x1b\[[0-9;]*m")
DISPLAY = re.compile(rb"listening on Wayland socket: (wayland-[0-9]{1,6})(?=\s|$)")
HINTS = {
    "event-loop": (b"recreationattempt", b"eventloop can't be recreated",
                   b"event loop cannot be recreated", b"event loop already"),
    "render-failed": (b"winit renderer failed",),
    "vulkan-device": (b"no suitable vulkan", b"vulkan physical device"),
    "vulkan-extension": (b"required vulkan extension missing",),
    "egl": (b"eglinitialize", b"egl_bad_", b"egl_not_initialized", b"egl error"),
    "loader": (b"shared libraries", b"symbol lookup error"),
    "permission": (b"permission denied", b"operation not permitted"),
    "panic": (b"panicked at", b"thread panicked"),
    "timeout": (b"timed out",),
    "protocol": (b"protocol error", b"wayland error"),
    "layer-error": (b"aurora-layer:",),
    "keyboard-error": (b"ime-failed",),
}
COUNTS = ("entries", "profile_files", "log_files", "bytes", "matched_files", "skipped")


class Stop(RuntimeError):
    """Only local literal status codes. Never include a child message."""


def require(ok, code):
    if not ok:
        raise Stop(code)


def boundary():
    require(sys.platform == "linux" and os.getuid() == os.geteuid() == UID
            and os.uname().machine == "aarch64" and Path("/.dockerenv").is_file()
            and Path.cwd() == Path("/app") and OUT.is_dir() and not OUT.is_symlink()
            and {p.name for p in Path("/sys/class/net").iterdir()} == {"lo"}
            and not any(os.path.lexists(p) for p in (
                "/dev/dri", "/dev/input", "/run/dbus/system_bus_socket", "/tmp/home",
                "/tmp/run", "/evidence/result.json")), "boundary")


def base_env():
    # No inherited desktop, launcher, session bus, Wayland FD, or loader settings.
    return dict(PATH="/usr/bin:/bin", HOME="/tmp/home", XDG_RUNTIME_DIR=str(RUN),
                LANG="C.UTF-8", XDG_SESSION_TYPE="wayland", LIBGL_ALWAYS_SOFTWARE="1",
                XKB_DEFAULT_LAYOUT="us", NO_COLOR="1", RUST_BACKTRACE="0",
                DBUS_SESSION_BUS_ADDRESS="unix:path=/tmp/run/bus")


def aurora_env(display):
    return dict(base_env(), WAYLAND_DISPLAY=display, AURORA_WAYLAND_SESSION="probe",
                AURORA_ISOLATED_PROBE="1", AURORA_MENU_PROBE="1",
                AURORA_PINYIN_FIXTURE="1", AURORA_LANGUAGE_FIXTURE="1")


def evidence(raw, request):
    """Distinguish selection, Winit initialization and an attempted fallback."""
    data = ANSI.sub(b"", raw)
    native = b"nested native Vulkan WSI renderer initialized" in data
    fallback = bool(re.search(rb"nested native Vulkan surface unavailable \(.{0,8192}?\); "
                              rb"falling back to GLES", data, re.S))
    explicit = b"configured graphics renderer backend: Gles (from command line flag (--renderer))" in data
    if native and fallback or request == "gles" and (native or fallback) or request == "vulkan" and explicit:
        return "conflict"
    if request == "vulkan":
        return "vulkan-init" if native else "gles-requested" if fallback else "unknown"
    return "gles-explicit" if request == "gles" and explicit else "unknown"


def display_name(raw, outer):
    names = set(DISPLAY.findall(ANSI.sub(b"", raw)))
    require(len(names) <= 1, "ambiguous-display")
    if not names:
        return None
    name = names.pop().decode("ascii")
    require(name != outer, "outer-display")
    return name


def actual_renderer(marker, winit_ready):
    require(marker != "conflict", "renderer-conflict")
    if not winit_ready:
        return "unknown"
    return {"vulkan-init": "vulkan", "gles-requested": "gles",
            "gles-explicit": "gles"}.get(marker, "unknown")


def retry_gles(marker, exited, listening):
    # A failed in-process fallback can leave Winit unable to create another loop.
    # Never retry a live process, a completed startup, or an Aurora protocol failure.
    return marker == "gles-requested" and exited and not listening


def hints(raw):
    lower = raw.lower()
    return [tag for tag, terms in HINTS.items() if any(term in lower for term in terms)]


def is_owned_socket(path):
    try:
        st = path.lstat()
        return stat.S_ISSOCK(st.st_mode) and st.st_uid == UID
    except FileNotFoundError:
        return False


@contextlib.contextmanager
def peer(path, process):
    require(path.parent == RUN and is_owned_socket(path), "socket-identity")
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as conn:
        conn.settimeout(3)
        conn.connect(str(path))
        pid, uid, _ = struct.unpack("3i", conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
        require(process.poll() is None and pid == process.pid and uid == UID, "socket-peer")
        yield conn


def single_socket(pattern):
    found = [p for p in RUN.iterdir() if re.fullmatch(pattern, p.name) and is_owned_socket(p)]
    require(len(found) <= 1, "ambiguous-socket")
    return found[0] if found else None


def receive(conn, n):
    data = bytearray()
    while len(data) < n:
        part = conn.recv(n - len(data))
        require(part, "short-ipc")
        data.extend(part)
    return data


def host_window(tree, child_pid):
    pending = [tree]
    for _ in range(1024):
        if not pending:
            return False
        node = pending.pop()
        rect = node.get("rect") or {}
        if (node.get("type") == "con" and type(node.get("pid")) is int
                and node["pid"] == child_pid and node.get("visible") is not False
                and rect.get("width", 0) > 0 and rect.get("height", 0) > 0):
            return True
        pending.extend(node.get("nodes", []))
        pending.extend(node.get("floating_nodes", []))
    raise Stop("host-tree-limit")


def mapped_by_sway(host, nested):
    path = single_socket(r"sway-ipc\.[0-9]+\.[0-9]+\.sock")
    if path is None:
        return False
    header = struct.Struct("=6sII")
    with peer(path, host) as conn:
        conn.sendall(header.pack(b"i3-ipc", 0, 4))  # read-only GET_TREE
        magic, n, kind = header.unpack(receive(conn, header.size))
        require(magic == b"i3-ipc" and kind == 4 and 0 < n <= 2**20, "host-ipc")
        return host_window(json.loads(receive(conn, n)), nested.pid)


def clarion_reply(data, query):
    require(len(data) <= 2**20 and data.endswith(b"\n"), "clarion-size")
    msg = json.loads(data)
    require(isinstance(msg, dict) and set(msg) == {"Ok"} and isinstance(msg["Ok"], dict)
            and set(msg["Ok"]) == {query}, "clarion-ipc")
    value = msg["Ok"][query]
    require(isinstance(value, dict if query == "Outputs" else list), "clarion-schema")
    return value


def request(path, nested, query):
    require(query in ("Outputs", "Windows", "Layers"), "query")
    with peer(path, nested) as conn:
        conn.sendall(json.dumps(query).encode("ascii") + b"\n")
        with conn.makefile("rb") as stream:
            return clarion_reply(stream.readline(2**20 + 1), query)


def menu_layer(layers, *, closing=False):
    # This dedicated Winit guest runs no other layer-shell clients. Layers has
    # no PID, owner ID or focused field. Refuse ambiguous or unrelated layers.
    if not layers:
        return False
    require(len(layers) == 1 and isinstance(layers[0], dict), "layer-count")
    layer = layers[0]
    require(layer.get("namespace") == "aurora-game-menu" and layer.get("output") == "winit",
            "layer-identity")
    # Null-buffer commit resets Smithay's cached role before layer_destroyed
    # removes the map entry. It is still present, never proof of teardown.
    if closing and layer.get("layer") == "Background" and layer.get("keyboard_interactivity") == "None":
        return None
    require(layer.get("layer") == "Overlay", "layer-identity")
    require(layer.get("keyboard_interactivity") == "Exclusive", "layer-keyboard")
    return True


class InnerFocus:
    """Bind the first Clarion toplevel to the isolated application session."""
    def __init__(self, report, read, leader, session_id):
        self.report = report
        self.read = read
        self.leader = leader
        self.session_id = session_id
        self.identity = None

    def sample(self, menu, *, closing=False):
        # Layers is read at idle, Windows from the event-stream cache. Bracket
        # the focus read and retry a transition only on actual IPC evidence.
        before = menu_layer(self.read("Layers"), closing=closing and not menu)
        windows = self.read("Windows")
        after = menu_layer(self.read("Layers"), closing=closing and not menu)
        self.report["client_windows"] = len(windows)
        self.report["client_credentials"] = sum(isinstance(w, dict)
                                                and type(w.get("pid")) is int for w in windows)
        focus = self.report["focus"]
        if not windows:
            require(self.identity is None, "window-lost")
            focus["pending"] = "map"
            return False
        require(len(windows) == 1 and isinstance(windows[0], dict), "window-count")
        window = windows[0]
        wid, pid = window.get("id"), window.get("pid")
        focused = window.get("is_focused")
        require(type(wid) is int and 0 <= wid < 2**64 and type(pid) is int and 1 < pid < 2**31
                and type(focused) is bool and type(window.get("is_minimized")) is bool,
                "window-schema")
        require(not window["is_minimized"], "window-minimized")
        layout = window.get("layout")
        size = layout.get("window_size") if isinstance(layout, dict) else None
        require(isinstance(size, list) and len(size) == 2
                and all(type(n) is int and 0 < n < 2**31 for n in size), "window-geometry")
        try:
            sid = self.session_id(pid)
        except ProcessLookupError:
            raise Stop("window-owner") from None
        require(type(sid) is int and sid == self.leader, "window-owner")
        if self.identity is None:
            require(not menu, "window-unbound")
            self.identity = wid, pid
        require(self.identity == (wid, pid), "window-replaced")
        if before is None or after is None:
            focus["unmap_reset_seen"] = True
            focus["pending"] = "layer-destroy"
        elif before != after:
            focus["pending"] = "layer-transition"
        elif menu != after:
            focus["pending"] = "layer-open" if menu else "layer-close"
        elif focused == menu:
            focus["pending"] = "defocus" if menu else "focus"
        else:
            focus.pop("pending", None)
            return True
        return False


def focus_complete(focus):
    return (focus.get("initial") is True and focus.get("final") is True
            and type(focus.get("exclusive_unfocused")) is int and focus["exclusive_unfocused"] == 72
            and type(focus.get("restored")) is int and focus["restored"] == 5
            and "pending" not in focus)


def capabilities(data):
    interfaces = set(re.findall(rb"(?m)^[ \t]*interface:\s*['\"]([a-z0-9_]+)['\"]", data))
    return {name: name.encode("ascii") in interfaces
            for name in ("xdg_wm_base", "zwlr_layer_shell_v1", "wp_presentation", "wl_shm")}


class Watch:
    """Also guard outer processes while check.exercise waits on the client."""
    def __init__(self, logs):
        self.logs = logs
        self.processes = []
        self.end = time.monotonic() + 360

    def poll(self):
        require(time.monotonic() < self.end, "total-timeout")
        require(all(os.fstat(f.fileno()).st_size <= LIMIT for f in self.logs), "log-limit")
        require(all(p.poll() is None for p in self.processes), "child-exit")
        return None


@contextlib.contextmanager
def application(env, log):
    # A new SID lets us recognize a launcher that forks instead of exec'ing.
    with subprocess.Popen([str(APP)], stdin=subprocess.DEVNULL, stdout=log,
                          stderr=subprocess.STDOUT, env=env, start_new_session=True) as app:
        try:
            yield app
        finally:
            if app.poll() is None:
                app.terminate()
                try:
                    app.wait(4)
                except subprocess.TimeoutExpired:
                    app.kill()
                    app.wait()


def open_nested(check, report, stack, watch, outer, logs):
    for requested in ("vulkan", "gles"):
        log = logs[requested]
        attempt = {"requested": requested, "marker": "unknown", "listening": False}
        report["attempts"].append(attempt)
        report["stage"] = "clarion"
        env = dict(base_env(), WAYLAND_DISPLAY=outer, CLARION_DISABLE_SYSTEM_MANAGER_NOTIFY="1",
                   RUST_LOG="clarion=info", WINIT_UNIX_BACKEND="wayland")
        child = stack.enter_context(check.start(
            ["/app/clarion", "--config", str(RUN / "config.kdl"), "--renderer", requested],
            env, log))

        def startup():
            raw = check.read(log)
            attempt["marker"] = evidence(raw, requested)
            return child.poll() is not None or display_name(raw, outer) is not None

        check.wait(startup, 45, watch)
        raw = check.read(log)
        name = display_name(raw, outer)
        marker = attempt["marker"] = evidence(raw, requested)
        attempt["listening"] = bool(name)
        status = child.poll()
        if status is not None:
            attempt["exited"] = True
            if type(status) is int and -255 <= status <= 255:
                attempt["status"] = status
            if requested == "vulkan" and retry_gles(marker, True, bool(name)):
                report["fallback"] = "separate-retry"
                continue
            raise Stop("clarion-exit")
        require(name is not None, "missing-socket-log")
        if marker == "gles-requested":
            report["fallback"] = "automatic"
        watch.processes.append(child)
        report["stage"] = "nested-identity"
        ipc = RUN / f"clarion.{name}.{child.pid}.sock"
        check.wait(lambda: is_owned_socket(RUN / name) and is_owned_socket(ipc), 10, watch)
        with peer(RUN / name, child):
            pass
        outputs = request(ipc, child, "Outputs")
        output = outputs.get("winit", {})
        require(set(outputs) == {"winit"} and output.get("model") == "Winit"
                and output.get("name") == "winit", "not-winit")
        report["clarion_ready"] = True
        report["renderer"] = actual_renderer(marker, True)
        require(report["renderer"] != "unknown", "missing-renderer-proof")
        return child, name, ipc
    raise Stop("clarion-exit")


def playback(check, report, app, guard, log, inner):
    require(tuple((name, len(seq)) for name, seq in check.ROUTES.items()) == ROUTES
            and all(seq[0][1] == "guide" and seq[-1][1] == "closed"
                    and all(label != "closed" for _, label in seq[:-1])
                    for seq in check.ROUTES.values()), "route-schema")
    targets = [label for seq in check.ROUTES.values() for _, label in seq]
    state = dict(steps=0, presented=0, released=0)
    focus = report["focus"]
    cursor = 0
    routes = 0

    def observe(target):
        nonlocal cursor
        require(cursor < len(targets) and target == targets[cursor]
                and state["steps"] == cursor + 1, "transition-order")
        # check.exercise calls this after each fresh presentation or complete
        # teardown, before its inter-input pacing. No outer-window focus proxy.
        if target == "closed":
            require(state["released"] == routes + 1, "incomplete-replay")
            check.wait(lambda: inner.sample(False, closing=True), 5, app, guard)
            focus["restored"] += 1
        else:
            if target == "guide":
                check.wait(lambda: inner.sample(True), 5, app, guard)
                report["layer_opens"] += 1
            else:
                require(inner.sample(True), "menu-focus-lost")
            focus["exclusive_unfocused"] += 1
        cursor += 1

    def complete(route, count):
        nonlocal routes
        require(routes < len(ROUTES) and ROUTES[routes] == (route, count)
                and cursor == sum(n for _, n in ROUTES[:routes + 1]), "route-order")
        require(focus["restored"] == routes + 1
                and focus["exclusive_unfocused"] == cursor - routes - 1, "focus-incomplete")
        routes += 1
        report["routes"] = routes

    report["stage"] = "replay"
    try:
        # No capture utility is run. check.exercise gates each step on fresh,
        # ordered UI + presentation, or UI + unmap + destroy on close.
        check.exercise(state, log, app, guard, observe, progress=complete)
        require((cursor, routes, report["layer_opens"], state["steps"],
                 state["presented"], state["released"]) == (77, 5, 5, 77, 72, 5),
                "incomplete-replay")
    finally:
        for key in ("steps", "presented", "released"):
            if type(state[key]) is int and 0 <= state[key] <= 77:
                report[key] = state[key]
        if routes < len(ROUTES):
            report["route"] = ROUTES[routes][0]
            report["route_step"] = min(ROUTES[routes][1], 1 + cursor - sum(n for _, n in ROUTES[:routes]))


def nested_trial(check, report, logs):
    RUN.mkdir(mode=0o700)
    (RUN / "sway.conf").write_text(SWAY, encoding="ascii")
    (RUN / "config.kdl").write_text(KDL, encoding="ascii")
    watch = Watch(logs.values())
    with contextlib.ExitStack() as stack:
        report["stage"] = "private-bus"
        bus = stack.enter_context(check.start(
            ["/usr/bin/dbus-daemon", "--session", "--nofork", "--nopidfile",
             "--address=unix:path=/tmp/run/bus"], base_env(), logs["bus"]))
        watch.processes.append(bus)
        check.wait(lambda: is_owned_socket(RUN / "bus"), 10, watch)
        report["stage"] = "host"
        host = stack.enter_context(check.start(
            ["/ci/sway", "-c", str(RUN / "sway.conf")],
            dict(base_env(), WLR_BACKENDS="headless", WLR_HEADLESS_OUTPUTS="1",
                 WLR_RENDERER="pixman", WLR_LIBINPUT_NO_DEVICES="1"), logs["host"]))
        watch.processes.append(host)
        report["stage"] = "host-socket"
        check.wait(lambda: single_socket(r"wayland-[0-9]+"), 15, watch)
        outer = single_socket(r"wayland-[0-9]+")
        report["stage"] = "host-peer"
        with peer(outer, host):
            pass
        report["host_ready"] = True
        nested, name, ipc = open_nested(check, report, stack, watch, outer.name, logs)
        report["stage"] = "registry"
        # Diagnostic only. Presentation is proved by the release client below.
        try:
            res = subprocess.run(["/usr/bin/wayland-info"], env=dict(base_env(), WAYLAND_DISPLAY=name),
                                 stdin=subprocess.DEVNULL, stdout=logs["registry"],
                                 stderr=subprocess.STDOUT, timeout=12)
            if res.returncode == 0:
                report["globals"] = capabilities(check.read(logs["registry"]))
        except (OSError, subprocess.TimeoutExpired):
            pass
        watch.poll()
        report["stage"] = "outer-window"
        report["host_window_before_app"] = mapped_by_sway(host, nested)
        report["stage"] = "aurora"
        log = logs["app"]
        app = stack.enter_context(application(aurora_env(name), log))
        check.wait(lambda: b"Aurora: native Wayland viewport confirmed" in check.read(log),
                   40, app, watch)
        report["native_wayland"] = True

        inner = InnerFocus(report, lambda query: request(ipc, nested, query), app.pid, os.getsid)
        report["stage"] = "client-identity"
        check.wait(lambda: inner.sample(False), 15, app, watch)
        report["client_in_clarion"] = True
        report["focus"]["initial"] = True
        report["stage"] = "outer-window"
        check.wait(lambda: mapped_by_sway(host, nested), 15, app, watch)
        report["host_window"] = True
        report["stage"] = "probe"
        check.wait(lambda: is_owned_socket(check.PORT), 10, app, watch)
        require(inner.sample(False), "initial-focus-lost")
        watch.poll()
        playback(check, report, app, watch, log, inner)
        report["stage"] = "final-identity"
        require(inner.sample(False) and mapped_by_sway(host, nested), "window-lost")
        report["focus"]["final"] = True
        watch.poll()
        report["stage"] = "privacy"


def initial():
    return dict(schema=1, mode="clarion-nested", physical=False, ok=False, stage="boundary",
                renderer="unknown", fallback="none", attempts=[], host_ready=False,
                clarion_ready=False, host_window=False, native_wayland=False,
                client_in_clarion=False, layer_opens=0, routes=0, steps=0,
                presented=0, released=0, globals={},
                focus=dict(initial=False, exclusive_unfocused=0, restored=0, final=False))


def run(check, report):
    require(check.PORT == RUN / "aurora-menu-probe" and check.RUN == RUN
            and check.APP == APP.parent, "protocol-boundary")
    with contextlib.ExitStack() as stack:
        logs = {tag: stack.enter_context(tempfile.TemporaryFile(dir="/tmp"))
                for tag in ("bus", "host", "vulkan", "gles", "registry", "app")}
        audit = {}
        try:
            with check.audit_private_home(audit, *logs.values()):
                nested_trial(check, report, logs)
        finally:
            counts = audit.get("privacy", {})
            report["privacy"] = {k: counts[k] for k in COUNTS
                                 if type(counts.get(k)) is int and 0 <= counts[k] <= 2**32}
            report["hints"] = {k: hints(check.read(f)) for k, f in logs.items() if k != "registry"}
            raw = check.read(logs["app"])
            report["events"] = {k: len(re.findall(rb"^aurora-layer-" + k.encode("ascii")
                                                  + rb": [a-z-]+ [0-9]{1,20}\r?\n", raw, re.M))
                                for k in ("ui", "present", "release")}
            require(all(os.fstat(f.fileno()).st_size <= LIMIT for f in logs.values()), "log-limit")
        require(len(report["privacy"]) == len(COUNTS) and counts["matched_files"] == 0
                and counts["log_files"] == len(logs) and counts["skipped"] == 0, "privacy-incomplete")
        require(focus_complete(report["focus"]), "focus-incomplete")
        # Never promote a configured backend, a mapped window or a bare
        # probe message to a successful presentation run.
        require(report["renderer"] in ("vulkan", "gles")
                and all(report[k] is True for k in ("host_ready", "clarion_ready",
                     "host_window", "native_wayland", "client_in_clarion"))
                and (report["steps"], report["presented"], report["released"],
                     report["routes"], report["layer_opens"]) == (77, 72, 5, 5, 5)
                and all(report["events"][k] >= n for k, n in
                        (("ui", 77), ("present", 72), ("release", 10))), "incomplete-replay")
    report.update(stage="complete", ok=True)


CODES = set("""
boundary ambiguous-display outer-display renderer-conflict socket-identity socket-peer
ambiguous-socket short-ipc host-tree-limit host-ipc clarion-size clarion-ipc clarion-schema
query total-timeout log-limit child-exit clarion-exit missing-socket-log not-winit
missing-renderer-proof route-schema transition-order route-order incomplete-replay window-lost
protocol-boundary privacy-incomplete window-count window-schema window-minimized window-geometry
window-owner window-replaced window-unbound layer-count layer-identity layer-keyboard
initial-focus-lost menu-focus-lost focus-incomplete
""".split())


def reason(exc):
    if type(exc) is Stop and str(exc) in CODES:
        return str(exc)
    if isinstance(exc, RuntimeError):
        return {"transition did not arrive": "timeout", "application stopped": "child-exit",
                "ended before completion": "child-exit", "keyboard privacy": "privacy-hit",
                "privacy boundary": "privacy-boundary", "privacy scan limit": "privacy-limit"
                }.get(str(exc), "protocol")
    if isinstance(exc, (TimeoutError, subprocess.TimeoutExpired)):
        return "timeout"
    if isinstance(exc, FileNotFoundError):
        return "missing-component"
    if isinstance(exc, PermissionError):
        return "permission"
    if isinstance(exc, (OSError, subprocess.SubprocessError)):
        return "transport"
    if isinstance(exc, ImportError):
        return "import"
    if isinstance(exc, (KeyError, TypeError, ValueError)):
        return "schema"
    return "internal"


def main():
    report = initial()
    publish = False
    try:
        require(len(sys.argv) == 1, "boundary")
        boundary()
        publish = True
        os.umask(0o077)
        report["stage"] = "protocol"
        check = SimpleNamespace(**runpy.run_path("/ci/check.py", run_name="_probe_helpers"))
        run(check, report)
    except Exception as exc:
        report.update(ok=False, failure=reason(exc))
        if isinstance(exc, OSError) and type(exc.errno) is int:
            report["errno"] = exc.errno
        frame = exc.__traceback__
        while frame is not None:
            if frame.tb_frame.f_code.co_filename == __file__:
                report["step_line"] = frame.tb_lineno
            frame = frame.tb_next
    line = json.dumps(report, sort_keys=True, separators=(",", ":"), allow_nan=False)
    if len(line) > 4096 or "/" in line or "\\" in line:
        report = {"ok": False, "failure": "report-boundary"}
        line = json.dumps(report)
    if publish:
        try:
            with (OUT / "result.json").open("x", encoding="ascii") as out:
                out.write(line + "\n")
        except OSError:
            report.update(ok=False, failure="evidence")
            line = json.dumps(report, sort_keys=True, separators=(",", ":"))
    print(line, flush=True)
    return 0 if report["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
