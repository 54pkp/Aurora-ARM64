#!/usr/bin/env python3
"""Odin 3 Vulkan WSI smoke test on a disposable Wayland output.

Only the verified native library, shaders and runtime graph data are bound
read-only. No user profiles, vendor DLLs, display sockets or input devices
are passed to the test client. Nothing is installed or modified.
"""

import argparse
import contextlib
import hashlib
import json
import os
import re
import runpy
import socket
import subprocess
import sys
import tempfile
import time
from collections import Counter
from pathlib import Path

SCRIPT = Path(__file__).resolve()
SO = "lib/libVkLayer_LSFG_SGSR.so"
MANIFEST = "8654113f3280f3b321666ee86dc0ceaffc6906957aa570c1b149b6198dc4ed61"
LIBRARY = "be8faed9c06b7bda35c64ba2979c0c098162b5e6ff293a3d7e28b2be8c32d1d4"
APP_ID = "999901"
LAYER = Path("/app/runtime")
LIVE = Path("/tmp/lsfg-sgsr-live")


def require(ok, reason):
    if not ok:
        raise RuntimeError(reason)


def trusted(path, limit):
    require(
        path.is_file()
        and path.resolve(strict=True) == path
        and path.stat().st_size <= limit,
        "unexpected runtime file",
    )
    return path.read_bytes()


def verified_assets(home):
    folder = home / ".local/share/lsfg-vk-sgsr"
    active = json.loads(trusted(folder / "active.json", 65536))
    version = active.get("active_version")
    require(
        isinstance(version, str) and re.fullmatch("[a-f0-9]{12}", version),
        "invalid active version",
    )
    base = folder / "versions" / version
    require(str(base / SO) == active.get("layer_so"), "unexpected library path")
    data = trusted(base / "runtime-manifest.json", 131072)
    require(hashlib.sha256(data).hexdigest() == MANIFEST, "runtime version changed")
    files = json.loads(data)["files"]
    require(files[SO]["sha256"] == LIBRARY, "unexpected layer build")
    for name, item in files.items():
        if name != SO and not (
            name.startswith("share/lsfg-vk-sgsr/")
            and (
                name.endswith((".spv", ".bin"))
                or Path(name).name in ("packed-flow", "reuse-endpoint-colors")
            )
        ):
            continue
        src = base / name
        blob = trusted(src, 64 * 1024 * 1024)
        require(
            len(blob) == item["size"]
            and hashlib.sha256(blob).hexdigest() == item["sha256"],
            "runtime content changed",
        )
        yield src, LAYER / name


def outer(args):
    tools = runpy.run_path(str(SCRIPT.with_name("odin3-wayland-probe.py")))
    cmd = tools["isolation"]()
    root = args.root.resolve(strict=True)
    require(
        root.stat().st_uid == os.geteuid() and not root.stat().st_mode & 0o077,
        "use a private staging directory",
    )
    for path, dst in [
        (SCRIPT, "/app/layer.py"),
        (root / "odin3-scanout-test.py", "/app/test.py"),
        (root / "odin3-wayland-probe.py", "/app/odin3-wayland-probe.py"),
        (root / "Aurora", "/app/Aurora"),
    ]:
        require(path.resolve(strict=True) == path, "unexpected staging path")
        cmd += ["--ro-bind", str(path), str(dst)]
    if args.screens:
        grim = root / "grim"
        require(grim.is_file() and not grim.is_symlink(), "missing test capture tool")
        evidence = tempfile.mkdtemp(prefix="menu-probe-", dir=root)
        print(Path(evidence).name, file=sys.stderr, flush=True)
        cmd += ["--ro-bind", str(grim), "/app/grim", "--bind", evidence, "/evidence"]
    for path, dst in verified_assets(Path.home()):
        cmd += ["--ro-bind", str(path), str(dst)]
    env = {
        "HOME": "/tmp/home",
        "XDG_RUNTIME_DIR": "/tmp/run",
        "XDG_CONFIG_HOME": "/tmp/home/.config",
        "XDG_SESSION_TYPE": "wayland",
        "USER": "probe",
        "LC_ALL": "C.UTF-8",
        "PATH": "/usr/bin:/bin",
        "AURORA_ISOLATED_PROBE": "1",
        "KWIN_RENDER_NODES": "/dev/dri/renderD128",
        "QT_QPA_PLATFORM": "wayland",
        "DISABLE_LSFG_SGSR": "1",
        "VK_DRIVER_FILES": "/usr/share/vulkan/icd.d/freedreno_icd.aarch64.json",
    }
    for name, value in env.items():
        cmd += ["--setenv", name, value]
    boot = """set -eu
umask 077
mkdir -p /tmp/run /tmp/home/.config /tmp/work /var/tmp /var/lib/dbus
dbus-uuidgen --ensure=/etc/machine-id
echo "probe:x:$(id -u):$(id -g)::/tmp/home:/bin/sh" > /etc/passwd
echo "probe:x:$(id -g):" > /etc/group
cd /tmp/work
exec dbus-run-session -- /usr/bin/python3 -I -B /app/layer.py "$@"
"""
    cmd += [
        "/bin/sh",
        "-c",
        boot,
        "probe",
        "/app",
        args.compositor,
        args.mode,
        "--child",
        "--hz",
        str(args.hz),
        "--frames",
        str(args.frames),
    ]
    if args.drawer:
        cmd += ["--drawer"]
    if args.switch:
        cmd += ["--switch"]
    if args.screens:
        cmd += ["--screens"]
    if args.kwin_fullscreen:
        cmd += ["--kwin-fullscreen"]
    return subprocess.run(cmd, timeout=40, check=False).returncode


def fixture(mode):
    layers = Path.home() / ".local/share/vulkan/implicit_layer.d"
    layers.mkdir(mode=0o700, parents=True)
    manifest = {
        "file_format_version": "1.2.0",
        "layer": {
            "name": "VK_LAYER_LSFG_SGSR",
            "type": "GLOBAL",
            "library_path": str(LAYER / SO),
            "api_version": "1.3.275",
            "implementation_version": "1",
            "description": "Isolated Vulkan test",
            "functions": {
                "vkGetInstanceProcAddr": "lsfgsgsr_GetInstanceProcAddr",
                "vkGetDeviceProcAddr": "lsfgsgsr_GetDeviceProcAddr",
            },
            "disable_environment": {"DISABLE_LSFG_SGSR": "1"},
        },
    }
    (layers / "VkLayer_LSFG_SGSR.json").write_text(json.dumps(manifest))
    LIVE.mkdir(mode=0o700)
    fg = mode in ("odin", "both")
    scale = mode in ("sgsr", "both")
    profile = {
        "schema_version": 3,
        "fg_enabled": fg,
        "multiplier": 2,
        "fg_backend": "odin",
        "odin_model": "r38_h1",
        "performance_mode": True,
        "fp16_enabled": True,
        "flow_scale": 0.75,
        "passthrough_only": mode == "pass",
        "uncapped_present": False,
        "smooth_divisor_pacing": False,
        "low_latency_pacing": False,
        "phase_fifo_pacing": False,
        "sgsr_enabled": scale,
        "sgsr_sharpness": 1.0,
        "sgsr_edge_dir": True,
        "scale_mode": "720p" if scale else "off",
        "pipeline_order": "post_fg",
        "vela_override_sgsr": False,
        "panel_width": 1920,
        "panel_height": 1080,
        "cpu_boost_enabled": False,
        "thermal_target_c": None,
        "steam_tamer_enabled": False,
    }
    (LIVE / (APP_ID + ".json")).write_text(json.dumps(profile))


def report_status():
    f = LIVE / ("status-" + APP_ID + ".json")
    if not f.is_file():
        return {}
    data = json.loads(trusted(f, 131072))
    require(data.get("app_id") == APP_ID, "wrong report")
    keys = (
        "render_width",
        "render_height",
        "output_width",
        "output_height",
        "native_fps",
        "output_fps",
        "output_frametime_p95_ms",
        "sgsr_active",
        "fg_active",
        "fg_backend",
        "odin_model",
        "passthrough_active",
        "multiplier",
        "actual_gen_frames",
        "expected_gen_frames",
        "wsi_present_mode",
        "deadline_missed_gen_frames",
        "present_dropped_gen_frames",
        "direct_endpoints",
        "endpoint_blits",
    )
    return {k: data[k] for k in keys if k in data}


def attach_clock(raw):
    # WAYLAND_DEBUG records client actions. These samples
    # include queueing and are not presentation feedback or input latency.
    # Newer clients use a wall-clock prefix, older builds print ms.
    # Drop the measurement when the clock moves backwards.
    values = []
    for stamp in re.findall(
        r"(?m)^\[\s*((?:\d\d:\d\d:)?\d+\.\d+)\][^\n]*?wl_surface[#@]\d+\.attach\(wl_buffer",
        raw,
    ):
        if ":" in stamp:
            h, m, s = stamp.split(":")
            values.append(1000 * (int(h) * 3600 + int(m) * 60 + float(s)))
        else:
            values.append(float(stamp))
    if len(values) < 48:
        return None
    stamps = values[30:-2]
    steps = [stamps[i] - stamps[i - 1] for i in range(1, len(stamps))]
    if min(steps) < 0 or stamps[0] >= stamps[-1]:
        return None
    steps.sort()
    return {
        "count": len(steps),
        "hz": round(1000 * len(steps) / (stamps[-1] - stamps[0]), 3),
        "ms": [round(steps[(len(steps) * p - 1) // 100], 3) for p in [50, 95, 99]],
    }


def inspect_trace(raw):
    sizes = Counter()
    for w, h in re.findall(
        r"zwp_linux_buffer_params_v1[#@]\d+\.create(?:_immed)?\((?:new id wl_buffer[#@]\d+,\s*)?(\d+),\s*(\d+),",
        raw,
    ):
        sizes[w + "x" + h] += 1
    return {
        "dmabuf": dict(sizes),
        "attach_clock": attach_clock(raw),
        "frame_requests": len(re.findall(r"wl_surface[#@]\d+\.frame\(", raw)),
        "fifo": len(re.findall(r"wp_fifo_v1[#@]\d+\.set_barrier\(", raw)),
        "commits": len(re.findall(r"wl_surface[#@]\d+\.commit\(", raw)),
        "attaches": len(re.findall(r"wl_surface[#@]\d+\.attach\(wl_buffer", raw)),
        "feedback": len(
            re.findall(r"wp_presentation_feedback[#@]\d+\.presented\(", raw)
        ),
        "faults": {
            k: raw.lower().count(k)
            for k in ("failed", "error", "llvmpipe", "device lost", "out of date")
        },
    }


def game_focused(tree, pid):
    # A layer-shell surface isn't a normal leaf in the Sway tree. Only query
    # the game before opening the layer and after its worker has exited.
    def leaves(node):
        if node.get("pid") == pid:
            yield node
        for child in node.get("nodes", []) + node.get("floating_nodes", []):
            yield from leaves(child)

    matches = list(leaves(tree))
    if len(matches) != 1:
        return False
    game = matches[0]
    return (
        game.get("focused") is True
        and game.get("fullscreen_mode") in (1, 2)
        and game.get("visible") is True
    )


def sway_focus(pid):
    (ipc,) = Path("/tmp/run").glob("sway-ipc.*.sock")
    require(ipc.is_socket() and not ipc.is_symlink(), "bad IPC socket")
    tree = json.loads(
        subprocess.check_output(
            [
                "/app/Aurora/libexec/sway/swaymsg",
                "-s",
                str(ipc),
                "-r",
                "-t",
                "get_tree",
            ],
            stderr=subprocess.DEVNULL,
            timeout=1,
        )
    )
    return game_focused(tree, pid)


def kwin_probe(pid, phase, log, *, configure=False):
    # run only in sandbox_check()'s private D-Bus session. The query lives
    # in the anonymous tmpfs and emits no window titles or identifiers.
    require(
        SCRIPT == Path("/app/layer.py")
        and os.environ.get("DBUS_SESSION_BUS_ADDRESS", "").startswith(
            "unix:path=/tmp/"
        ),
        "not a private bus",
    )

    def api(path, *args):
        return subprocess.check_output(
            [
                "/usr/bin/busctl",
                "--user",
                "--timeout=2s",
                "call",
                "org.kde.KWin",
                path,
                *args,
            ],
            text=True,
            timeout=3,
        ).strip()

    if configure:
        require(
            Path("/proc", str(pid), "exe").resolve(strict=True)
            == Path("/usr/bin/vkcube").resolve(strict=True),
            "not the disposable test client",
        )
    change = (
        f"if (client && client.pid === {int(pid)} && client.active) client.fullScreen = true;"
        if configure
        else ""
    )
    tag = f"aurora-check-{int(phase)}"
    script = Path("/tmp/work", tag + ".js")
    with script.open("x") as f:
        f.write(f"""const client = workspace.activeWindow;
{change}
console.warn("{tag}=" + (client && client.pid === {int(pid)} && client.active && !client.minimized ? 'yes' : 'no') + "," + (client && client.fullScreen ? 'yes' : 'no'));
""")
    offset = os.fstat(log.fileno()).st_size
    interface = "org.kde.kwin.Scripting"
    serial = api("/Scripting", interface, "loadScript", "ss", str(script), tag)
    require(re.fullmatch(r"i \d+", serial), "KWin could not load private probe")
    api("/Scripting/Script" + serial[2:], "org.kde.kwin.Script", "run")
    try:
        raw = os.pread(log.fileno(), 65536, offset).decode("utf-8", "replace")
        match = re.search(tag + r"=(yes|no),(yes|no)", raw)
        require(match, "missing private KWin focus marker")
        return [v == "yes" for v in match.groups()]
    finally:
        api("/Scripting", interface, "unloadScript", "s", tag)
        script.unlink()


class LiveDrawer:
    def __init__(self, display, tools, stack, args, server_log):
        self.server_log = server_log
        self.configure_fullscreen = args.kwin_fullscreen
        self.display = display
        self.screens = args.screens
        self.kwin = args.compositor == "kwin"
        self.focus = []
        self.kwin_fullscreen = []
        self.closed_at = None
        # The Decky fixture never supplies a synthetic Vulkan status. Wait for
        # a real layer report and separately protect its disposable profile.
        probe = Path("/tmp/run/aurora-menu-probe")
        require(not probe.exists() and not report_status(), "unexpected previous data")
        self.check_plugin = tools["decky_fixture"]()
        self.profile = LIVE / (APP_ID + ".json")
        self.profile_before = self.profile_state()
        self.unchanged = False
        self.log = stack.enter_context(tempfile.TemporaryFile())  # noqa: SIM115 - ExitStack owns the log until the child exits
        self.tools = tools
        self.app = stack.enter_context(
            tools["running"](
                ["/app/Aurora/launch-aurora"],
                env=dict(
                    os.environ,
                    WAYLAND_DISPLAY=display,
                    AURORA_MENU_PROBE="1",
                    AURORA_WAYLAND_SESSION="probe",
                    AURORA_DECKY_FIXTURE="1",
                ),
                stdout=subprocess.DEVNULL,
                stderr=self.log,
            )
        )
        tools["ready"](lambda: probe.is_socket() and self.app.poll() is None, 6)
        time.sleep(0.5)
        self.pad = stack.enter_context(socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM))
        self.pad.settimeout(1)
        self.pad.connect(str(probe))
        self.events = []
        self.resources = []
        self.warming = False

    def profile_state(self):
        return self.profile.stat().st_mtime_ns, trusted(self.profile, 131072)

    def observe(self, pid):
        if self.kwin:
            focused, fullscreen = kwin_probe(pid, len(self.focus), self.server_log)
            self.focus.append(focused)
            self.kwin_fullscreen.append(fullscreen)
        else:
            self.focus.append(sway_focus(pid))

    def capture(self, label):
        if self.screens:
            subprocess.run(
                ["/app/grim", "-o", "HEADLESS-1", f"/evidence/{label}.png"],
                env=dict(os.environ, WAYLAND_DISPLAY=self.display),
                capture_output=True,
                timeout=2,
                check=True,
            )

    def tick(self, game, output):
        if self.events:
            return
        status = report_status()
        if (
            not status.get("fg_active")
            or not status.get("sgsr_active")
            or not status.get("actual_gen_frames")
        ):
            return
        if self.configure_fullscreen:
            kwin_probe(game.pid, 2, self.server_log, configure=True)
            time.sleep(0.25)
        self.observe(game.pid)
        before = self.tools["decky_usage"](self.app.pid)
        self.resources.append(before)
        for key, label in self.tools["DECKY_ROUTE"]:
            self.send(key, label, game)
            time.sleep(0.28)
            if label in ("plugin", "plugin-changed"):
                self.capture(label)

        def released():
            for comm in Path("/proc", str(self.app.pid), "task").glob("*/comm"):
                with contextlib.suppress(FileNotFoundError, ProcessLookupError):
                    if comm.read_text().strip() == "odin-layer":
                        return False
            return True

        self.tools["ready"](released, 1)
        self.resources.append(
            self.tools["ready"](
                lambda: self.tools["decky_released"](self.app.pid, before), 4
            )
        )
        self.observe(game.pid)
        self.capture("returned")
        self.closed_at = os.fstat(output.fileno()).st_size
        require(
            self.app.poll() is None and game.poll() is None,
            "client stopped on menu close",
        )
        require(
            SO not in Path("/proc", str(self.app.pid), "maps").read_text(),
            "layer in launcher",
        )
        self.check_plugin()
        require(self.profile_state() == self.profile_before, "Vulkan profile changed")
        self.unchanged = True

    def send(self, key, label, game):
        offset = os.fstat(self.log.fileno()).st_size
        start = time.monotonic_ns()
        self.pad.send(key.encode("ascii"))
        prefix = "ui" if label == "closed" else "present"
        pattern = re.compile(rf"aurora-layer-{prefix}: {label} (\d+)\n".encode("ascii"))

        def ack():
            require(game.poll() is None and self.app.poll() is None, "early exit")
            raw = os.pread(self.log.fileno(), 2**18, offset)
            at = pattern.search(raw)
            if at and int(at[1]) >= start:
                return int(at[1])

        try:
            timestamp = self.tools["ready"](ack, 9 if label == "plugin" else 1.5)
            if label == "plugin":
                self.warming = b"aurora-layer-ui: plugin-pending " in os.pread(
                    self.log.fileno(), 2**18, offset
                )
        except RuntimeError as error:
            raise RuntimeError(
                f"missing live drawer acknowledgement: {label}"
            ) from error
        self.events.append([label, round((timestamp - start) / 1e6, 3)])


class SwitchTrial:
    # Within the anonymous /tmp only. Drive updates by observed layer state,
    # not by a presumed startup or shader compilation time.
    steps = ((True, 2), (False, None), (True, 3), (True, 2))

    def __init__(self):
        self.readings = []
        self.last = None
        self.sent = 0.0

    def tick(self, elapsed):
        if len(self.readings) == len(self.steps):
            return
        path = LIVE / ("status-" + APP_ID + ".json")
        if not path.is_file():
            return
        modified = path.stat().st_mtime_ns
        if modified == self.last or elapsed - self.sent < 0.45:
            return
        self.last = modified
        data = report_status()
        fg, mult = self.steps[len(self.readings)]
        if (
            data.get("fg_active") is not fg
            or not data.get("sgsr_active")
            or (mult and data.get("multiplier") != mult)
        ):
            return
        self.readings.append(
            {
                "s": round(elapsed, 3),
                "fg": fg,
                "multiplier": data.get("multiplier"),
                "output_width": data.get("output_width"),
                "output_height": data.get("output_height"),
            }
        )
        if len(self.readings) < len(self.steps):
            on, amount = self.steps[len(self.readings)]
            profile = LIVE / (APP_ID + ".json")
            draft = json.loads(trusted(profile, 131072))
            draft["fg_enabled"] = on
            if amount:
                draft["multiplier"] = amount
            temporary = profile.with_suffix(".next")
            with temporary.open("x") as f:
                json.dump(draft, f)
            os.replace(temporary, profile)
            self.sent = elapsed


def checks(result):
    mode = result["mode"]
    enabled = mode != "off"
    scaling = mode in ("sgsr", "both")
    frames = mode in ("odin", "both")
    trace = result["trace"]
    data = result["status"]
    n = result["frames_requested"]
    # The final few frames can still be queued when vkcube exits. Check for
    # actual extra client submissions, not an exact multiple or a display rate.
    answers = {
        "client_exit": result["exit"] == 0,
        "mapping": result["game_layer"] == enabled and result["server_layer_absent"],
        "submission": trace["attaches"] > n
        if frames
        else n * 0.9 <= trace["attaches"] <= n,
        "output_size": set(trace["dmabuf"]) == {"1920x1080"},
        "no_driver_errors": not any(trace["faults"].values()),
    }
    if frames or scaling:
        answers["active_flags"] = (
            data.get("fg_active") is frames and data.get("sgsr_active") is scaling
        )
        answers["layer_size"] = [
            data.get("render_width"),
            data.get("render_height"),
        ] == ([1280, 720] if scaling else [1920, 1080]) and [
            data.get("output_width"),
            data.get("output_height"),
        ] == [1920, 1080]
    if frames:
        answers["generated"] = (
            data.get("fg_backend") == "odin" and data.get("actual_gen_frames", 0) > 0
        )
    if mode in ("off", "pass"):
        answers["no_effects"] = not data.get("sgsr_active") and not data.get(
            "fg_active"
        )
    if result.get("transitions") is not None:
        seen = result["transitions"]
        answers["hot_reload"] = len(seen) == len(SwitchTrial.steps) and all(
            [x["output_width"], x["output_height"]] == [1920, 1080]
            and x["fg"] is on
            and (not on or x["multiplier"] == multiplier)
            for x, (on, multiplier) in zip(seen, SwitchTrial.steps, strict=True)
        )
    if "drawer" in result:
        answers["virtual_layer"] = mode == "both" and result.get("scope") == "virtual"
        samples = result.get("drawer_resources", [])
        answers["resources_released"] = (
            len(samples) == 2
            and all(
                isinstance(sample, dict)
                and type(sample.get("fd")) is int
                and sample["fd"] > 0
                and "children" in sample
                for sample in samples
            )
            and samples[1]["fd"] <= samples[0]["fd"]
            and (
                all(s["children"] is None for s in samples)
                or (
                    all(type(s["children"]) is int for s in samples)
                    and 0 <= samples[1]["children"] <= samples[0]["children"]
                )
            )
        )
        answers["fixtures_unchanged"] = result.get("fixtures_unchanged") is True
        answers["game_focused"] = result.get("game_focus") == [True, True]
        if result.get("requested_fullscreen"):
            answers["kwin_fullscreen"] = result.get("kwin_fullscreen") == [True, True]
        answers["resumed_submissions"] = result.get("attaches_after_close", 0) >= 30
        answers["live_drawer"] = [a[0] for a in result["drawer"]] == [
            "system",
            "decky",
            "plugin",
            "plugin-changed",
            "decky",
            "closed",
        ]
    return answers


def child(args):
    require(
        SCRIPT == Path("/app/layer.py") and args.root == Path("/app"), "not private"
    )
    tools = runpy.run_path("/app/test.py")
    tools["sandbox_check"]()
    require(
        not os.environ.get("DISPLAY") and not os.environ.get("WAYLAND_DISPLAY"),
        "not an empty display",
    )
    require(
        hashlib.sha256(trusted(LAYER / SO, 8 * 1024 * 1024)).hexdigest() == LIBRARY,
        "wrong layer",
    )
    fixture(args.mode)
    args.panel = False
    args.lab = "stock"
    env = dict(os.environ)
    if args.drawer and args.compositor == "kwin":
        env.update(
            QT_FORCE_STDERR_LOGGING="1",
            QT_LOGGING_RULES="js.warning=true",
            QT_MESSAGE_PATTERN="%{message}",
        )
    launch = tools["compositor"](args, args.root, env)
    with (
        tempfile.TemporaryFile() as log,
        tempfile.TemporaryFile() as output,
        tools["running"](launch, env=env, stdout=log, stderr=log) as server,
        contextlib.ExitStack() as stack,
    ):
        socket = tools["ready"](
            lambda: tools["verified_socket"](Path("/tmp/run"), server), 6
        )
        mode = None
        if args.compositor == "kwin":
            mode = tools["virtual_tools"]()["read_virtual_mode"](socket.name, args.hz)
        env = dict(
            os.environ,
            WAYLAND_DISPLAY=socket.name,
            WAYLAND_DEBUG="client",
            SteamAppId=APP_ID,
            STEAM_COMPAT_APP_ID=APP_ID,
        )
        drawer = (
            LiveDrawer(socket.name, tools, stack, args, log) if args.drawer else None
        )
        if args.mode != "off":
            env.pop("DISABLE_LSFG_SGSR")
        start = time.monotonic()
        cmd = [
            "/usr/bin/vkcube",
            "--wsi",
            "wayland",
            "--width",
            "1920",
            "--height",
            "1080",
            "--suppress_popups",
            "--c",
            str(args.frames),
        ]
        mapped = False
        records = 0
        switching = SwitchTrial() if args.switch else None
        with tools["running"](cmd, env=env, stdout=output, stderr=output) as game:
            while game.poll() is None:
                require(server.poll() is None, "compositor exited")
                elapsed = time.monotonic() - start
                require(elapsed < 29, "client timeout")
                if drawer:
                    drawer.tick(game, output)
                if switching:
                    switching.tick(elapsed)
                if not mapped:
                    try:
                        mapped = SO in Path("/proc", str(game.pid), "maps").read_text()
                    except (FileNotFoundError, ProcessLookupError):
                        pass
                records += 1
                time.sleep(0.08)
            code = game.returncode
        elapsed = time.monotonic() - start
        raw = os.pread(output.fileno(), 12 * 1024 * 1024, 0).decode("utf-8", "replace")
        clean = SO not in Path("/proc", str(server.pid), "maps").read_text()
        result = {
            "scope": "virtual",
            "compositor": args.compositor,
            "hz": args.hz,
            "mode": args.mode,
            "exit": code,
            "game_layer": mapped,
            "server_layer_absent": clean,
            "polls": records,
            "frames_requested": args.frames,
            "elapsed_s": round(elapsed, 3),
            "output": mode,
            "trace": inspect_trace(raw),
            "status": report_status(),
        }
        if drawer:
            result["drawer"] = drawer.events
            result["game_focus"] = drawer.focus
            result["drawer_resources"] = drawer.resources
            result["fixtures_unchanged"] = drawer.unchanged
            result["warming"] = drawer.warming
            if drawer.kwin:
                result["kwin_fullscreen"] = drawer.kwin_fullscreen
                result["requested_fullscreen"] = drawer.configure_fullscreen
            if drawer.closed_at is not None:
                after = os.pread(
                    output.fileno(), 12 * 1024 * 1024, drawer.closed_at
                ).decode("utf-8", "replace")
                result["attaches_after_close"] = inspect_trace(after)["attaches"]
        if switching:
            result["transitions"] = switching.readings
        result["checks"] = checks(result)
        print(json.dumps(result), flush=True)
        return 0 if all(result["checks"].values()) else 1


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("root", type=Path)
    parser.add_argument("compositor", choices=["sway", "sway-vk", "kwin"])
    parser.add_argument("mode", choices=["off", "pass", "sgsr", "odin", "both"])
    parser.add_argument("--child", action="store_true")
    parser.add_argument("--switch", action="store_true")
    parser.add_argument(
        "--drawer", "--decky", "--lsfg",
        action="store_true",
        help="open the synthetic Decky plugin while sampling the real Vulkan layer",
    )
    parser.add_argument(
        "--kwin-fullscreen",
        action="store_true",
        help="match Sway fullscreen policy for only the isolated vkcube window",
    )
    parser.add_argument(
        "--screens",
        action="store_true",
        help="only the synthetic drawer on private Sway HEADLESS-1",
    )
    parser.add_argument("--hz", type=int, choices=[50, 60, 100, 120], default=120)
    parser.add_argument("--frames", type=int, default=180)
    args = parser.parse_args()
    require(
        os.geteuid() != 0 and 60 <= args.frames <= 600,
        "unprivileged bounded testing only",
    )
    require(
        not args.screens or (args.drawer and args.compositor.startswith("sway")),
        "screens require a Sway drawer trial",
    )
    require(
        not args.kwin_fullscreen or (args.drawer and args.compositor == "kwin"),
        "only for a KWin drawer trial",
    )
    require(
        args.hz in (60, 120) or args.compositor != "kwin",
        "KWin virtual mode needs 60 or 120 Hz",
    )
    require(
        not (args.switch or args.drawer)
        or (
            not (args.switch and args.drawer)
            and args.mode == "both"
            and 360 <= args.frames <= 480
            and args.hz >= 60
        ),
        "use a combined test of 360-480 frames at >=60 Hz",
    )
    return child(args) if args.child else outer(args)


if __name__ == "__main__":
    sys.exit(main())
