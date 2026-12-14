#!/usr/bin/env python3
"""Verify a trusted, unpacked Aurora build on a virtual KWin or Sway display.

The GUI sees no real home, display socket, input, KMS node, system bus or
external network. Only print protocol counts, never the Wayland trace. No
systemd user units, display manager configuration or session switches.
"""

import argparse
import json
import os
import re
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def seed_virtual_kwin(target, hz, rotate=True):
    """Only for a new disposable Virtual-0, never for a KMS connector."""
    if hz not in (60, 120):
        raise ValueError("unsupported virtual KWin clock")
    w, h = (1080, 1920) if rotate else (1920, 1080)
    # KWin 6.8 ships a 60 Hz Preferred virtual mode; Generated | Custom
    # adds a second mode and makes VirtualOutput::applyChanges set its timer.
    mode = {
        "basic": {"width": w, "height": h, "refreshRate": hz * 1000},
        "flags": 10 if hz == 120 else 1,
    }
    output = {
        "connectorName": "Virtual-0",
        "autoRotation": "Never",
        "scale": 1,
        "transform": "Rotated270" if rotate else "Normal",
        "mode": mode,
    }
    if hz != 60:
        output["customModes"] = [mode]
    layout = {
        "enabled": True,
        "outputIndex": 0,
        "position": {"x": 0, "y": 0},
        "priority": 0,
        "replicationSource": "",
    }
    with target.open("x", encoding="utf8") as f:
        json.dump(
            [
                {"name": "outputs", "data": [output]},
                {"name": "setups", "data": [{"lidClosed": False, "outputs": [layout]}]},
            ],
            f,
        )


def check_virtual_mode(output, hz, rotate=True):
    """A listed 120 Hz mode does not imply the compositor selected it."""
    w, h = (1080, 1920) if rotate else (1920, 1080)
    rotation = "270°" if rotate else "normal"
    modes = re.findall(
        r"width: (\d+) px, height: (\d+) px, refresh: (\d+\.\d+) Hz,\s+flags: ([^\n]+)",
        output,
    )
    current = [
        (width, height, rate)
        for width, height, rate, flags in modes
        if "current" in flags.replace(",", " ").split()
    ]
    if (
        current != [(str(w), str(h), f"{hz}.000")]
        or f"output_transform: {rotation}," not in output
        or "logical_width: 1920, logical_height: 1080" not in output
    ):
        raise RuntimeError(f"unexpected virtual display mode: {current}")
    return {"width": w, "height": h, "hz": hz, "rotation": 270 if rotate else 0}


def read_virtual_mode(socket, hz, rotate=True):
    result = subprocess.run(
        ["/usr/bin/wayland-info"],
        env=dict(os.environ, WAYLAND_DISPLAY=socket),
        text=True,
        capture_output=True,
        timeout=3,
        check=True,
    )
    return check_virtual_mode(result.stdout, hz, rotate)


def check_virtual_feedback(refresh, hz):
    if set(refresh) != {1_000_000_000 // hz}:
        raise RuntimeError(f"wrong presentation clock for {hz} Hz")


def seed_launcher(hz, rotate):
    target = Path(os.environ["XDG_CONFIG_HOME"]) / "aurora-odin" / "kwin"
    target.mkdir(parents=True, exist_ok=True, mode=0o700)
    seed_virtual_kwin(target / "kwinoutputconfig.json", hz, rotate)


def isolation():
    cmd = [
        "/usr/bin/bwrap",
        "--die-with-parent",
        "--new-session",
        "--unshare-all",
        "--clearenv",
        "--ro-bind",
        "/usr",
        "/usr",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--tmpfs",
        "/tmp",
        "--tmpfs",
        "/run",
        "--dir",
        "/var",
        "--dir",
        "/etc",
        "--dir",
        "/sys",
        "--dir",
        "/app",
    ]
    # The Armada kernel has no /dev/udmabuf. Without a render node KWin
    # accepts clients but has no compositor and stops after the first commit.
    # Bind only a render-only node, never a card, connector or input device.
    device = Path("/dev/dri/renderD128")
    node = Path("/sys/class/drm") / device.name
    controller = node.resolve().parent.parent
    if not device.is_char_device() or not controller.name.endswith(
        ".display-controller"
    ):
        raise SystemExit("Odin render device unavailable")
    dev = device.stat().st_rdev
    dev_id = f"{os.major(dev)}:{os.minor(dev)}"
    cmd += [
        "--dev-bind",
        str(device),
        str(device),
        "--ro-bind",
        str(controller),
        str(controller),
        "--symlink",
        str(node.resolve()),
        str(node),
        "--symlink",
        str(node.resolve()),
        "/sys/dev/char/" + dev_id,
        "--dir",
        "/sys/bus/platform",
        "--dir",
        "/sys/bus/platform/drivers/msm_dpu",
    ]
    for name in ("bin", "lib", "lib64", "sbin"):
        cmd += ["--symlink", "usr/" + name, "/" + name]
    for path in (
        "/etc/fonts",
        "/etc/ld.so.cache",
        "/etc/localtime",
        "/etc/os-release",
        "/etc/xdg",
        "/var/cache/fontconfig",
    ):
        if os.path.exists(path):
            cmd += ["--ro-bind", path, path]
    return cmd


def bind_graphics(cmd, package, destination):
    name = "libexec/odin3-shell-graphics"
    path = package / name
    # Pre-isolation packages do not source this helper.
    if path.exists():
        if not path.is_file() or path.resolve(strict=True) != path:
            raise SystemExit("Invalid shell graphics helper")
        cmd += ["--ro-bind", str(path), str(Path(destination) / name)]


def sandbox(package, sway=None, renderer="gles2", hz=120):
    cmd = isolation()
    device = Path("/dev/dri/renderD128")
    bind_graphics(cmd, package, "/app")
    for name in ("aurora", "launch-aurora", "start-aurora-wayland"):
        path = package / name
        if path.is_symlink() or not path.is_file() or not os.access(path, os.X_OK):
            raise SystemExit("Missing regular executable: " + name)
        cmd += ["--ro-bind", str(path), "/app/" + name]
    cmd += ["--ro-bind", str(Path(__file__).resolve()), "/probe.py"]
    env = {
        "HOME": "/tmp/home",
        "XDG_RUNTIME_DIR": "/tmp/run",
        "XDG_CONFIG_HOME": "/tmp/home/.config",
        "USER": "probe",
        "LC_ALL": "C.UTF-8",
        "PATH": "/usr/bin:/bin",
        "XDG_SESSION_TYPE": "wayland",
        "AURORA_ISOLATED_PROBE": "1",
        "AURORA_PROBE_HZ": str(hz),
        "KWIN_RENDER_NODES": str(device),
        "LP_NUM_THREADS": "2",
        "QT_QPA_PLATFORM": "wayland",
        "DISABLE_LSFG_SGSR": "1",
    }
    if sway is not None:
        for name in ("sway", "swaymsg"):
            binary = sway / name
            if (
                binary.is_symlink()
                or not binary.is_file()
                or not os.access(binary, os.X_OK)
            ):
                raise SystemExit("Missing Sway executable: " + name)
            cmd += ["--ro-bind", str(binary), "/app/" + name]
        env.update(
            WLR_BACKENDS="headless",
            WLR_HEADLESS_OUTPUTS="1",
            WLR_RENDERER=renderer,
            WLR_RENDER_DRM_DEVICE=str(device),
            VK_DRIVER_FILES="/usr/share/vulkan/icd.d/freedreno_icd.aarch64.json",
        )
    for k, v in env.items():
        cmd += ["--setenv", k, v]
    cmd += [
        "/bin/sh",
        "-ec",
        """
        umask 077
        mkdir -p /tmp/run /tmp/home/.config /tmp/work /var/tmp /var/lib/dbus
        dbus-uuidgen --ensure=/etc/machine-id
        echo "probe:x:$(id -u):$(id -g)::/tmp/home:/bin/sh" > /etc/passwd
        echo "probe:x:$(id -g):" > /etc/group
        cd /tmp/work
        exec dbus-run-session -- /usr/bin/python3 /probe.py --inside
    """,
    ]
    try:
        return subprocess.run(cmd, timeout=35, check=False).returncode
    except subprocess.TimeoutExpired:
        print("Virtual session exceeded the time limit", file=sys.stderr)
        return 1


def processes():
    result = {}
    for path in Path("/proc").glob("[0-9]*"):
        try:
            result[int(path.name)] = (path / "comm").read_text().strip()
        except OSError:
            continue
    return result


def metrics(trace):
    sizes = re.findall(r"xdg_toplevel[#@]\d+\.configure\((\d+, \d+)", trace)
    # A registry roundtrip also produces wl_callback.done. Only count frame
    # callbacks requested for the surface which committed a full-sized buffer.
    sizes_by_id, pending, frame, waiting = {}, {}, {}, set()
    rendered = 0
    dmabuf = False
    for line in trace.splitlines():
        if m := re.search(
            r"create_buffer\(new id wl_buffer[#@](\d+), \d+, (\d+), (\d+),", line
        ):
            sizes_by_id[m[1]] = (m[2], m[3])
        elif m := re.search(
            r"create_immed\(new id wl_buffer[#@](\d+), (\d+), (\d+),", line
        ):
            sizes_by_id[m[1]] = (m[2], m[3])
            dmabuf |= (m[2], m[3]) == ("1920", "1080")
        elif m := re.search(
            r"wl_surface[#@](\d+)\.frame\(new id wl_callback[#@](\d+)", line
        ):
            frame[m[1]] = m[2]
        elif m := re.search(r"wl_surface[#@](\d+)\.attach\(wl_buffer[#@](\d+)", line):
            pending[m[1]] = sizes_by_id.get(m[2])
        elif m := re.search(r"wl_surface[#@](\d+)\.commit\(\)", line):
            callback = frame.pop(m[1], None)
            if pending.pop(m[1], None) == ("1920", "1080") and callback:
                waiting.add(callback)
        elif (m := re.search(r"wl_callback[#@](\d+)\.done\(", line)) and m[
            1
        ] in waiting:
            waiting.remove(m[1])
            rendered += 1
    return {
        "full_size_frame_callbacks": rendered,
        "full_size_dmabuf": dmabuf,
        "native": "Aurora: native Wayland viewport confirmed" in trace,
        "title": 'set_title("Aurora")' in trace,
        "fullscreen_requested": ".set_fullscreen(" in trace,
        "configured_sizes": sorted(set(sizes))[:6],
        "buffers": trace.count("attach(wl_buffer"),
        "commits": trace.count(".commit()"),
        "callbacks": len(re.findall(r"wl_callback[#@]\d+\.done\(", trace)),
    }


def sway_test():
    renderer = os.environ["WLR_RENDERER"]
    hz = int(os.environ["AURORA_PROBE_HZ"])
    if renderer not in ("gles2", "vulkan") or hz not in (60, 120):
        raise SystemExit("Invalid virtual display")
    config = Path("/tmp/probe.conf")
    config.write_text(
        "xwayland disable\n"
        "swaybg_command -\n"
        "default_border none\n"
        f"output HEADLESS-1 mode 1080x1920@{hz}Hz transform 270 scale 1\n"
    )
    prohibited = {
        "steam",
        "steamhost",
        "steamwebhelper",
        "Xwayland",
        "aurora-pad",
        "plasmashell",
        "gamescope",
        "kwin_wayland",
    }
    runtime = Path("/tmp/run")
    info = {"renderer": renderer, "requested_hz": hz}
    app = None
    sock = None
    passed = False

    def ipc(kind):
        data = subprocess.check_output(
            ["/app/swaymsg", "-s", str(sock), "-r", "-t", kind],
            stderr=subprocess.DEVNULL,
            timeout=2,
        )
        return json.loads(data)

    def windows(node):
        if node.get("pid") == app.pid:
            yield node
        for child in node.get("nodes", []) + node.get("floating_nodes", []):
            yield from windows(child)

    with tempfile.TemporaryFile() as trace, tempfile.TemporaryFile() as log:
        sway = subprocess.Popen(
            ["/app/sway", "-d", "-c", str(config)], stdout=log, stderr=subprocess.STDOUT
        )
        try:
            deadline = time.monotonic() + 16
            while time.monotonic() < deadline and sway.poll() is None:
                time.sleep(0.1)
                sock = next(runtime.glob("sway-ipc.*.sock"), None)
                display = next(
                    (p for p in runtime.glob("wayland-*") if p.is_socket()), None
                )
                if sock and display:
                    break
            else:
                return 1
            (output,) = ipc("get_outputs")
            mode = output["current_mode"]
            rect = output["rect"]
            info.update(
                virtual=output["name"] == "HEADLESS-1",
                transform=output["transform"],
                mode=mode,
                logical=[rect["width"], rect["height"]],
            )
            if not (
                info["virtual"]
                and info["transform"] == "270"
                and info["logical"] == [1920, 1080]
                and mode["width"] == 1080
                and mode["height"] == 1920
                and mode["refresh"] == hz * 1000
            ):
                return 1
            # Older Aurora builds use this variable name even for Weston.
            env = dict(
                os.environ,
                WAYLAND_DISPLAY=display.name,
                AURORA_KWIN_SESSION="probe",
                WAYLAND_DEBUG="client",
            )
            app = subprocess.Popen(
                ["/app/launch-aurora"], stdout=trace, stderr=subprocess.STDOUT, env=env
            )
            mapped_at = None
            while (
                time.monotonic() < deadline
                and app.poll() is None
                and sway.poll() is None
            ):
                time.sleep(0.25)
                if prohibited.intersection(processes().values()):
                    info["unexpected_process"] = True
                    break
                info.update(
                    metrics(
                        os.pread(trace.fileno(), 4 * 1024 * 1024, 0).decode(
                            errors="replace"
                        )
                    )
                )
                if not (
                    info["native"]
                    and info["title"]
                    and info["fullscreen_requested"]
                    and "1920, 1080" in info["configured_sizes"]
                    and info["full_size_frame_callbacks"] >= 2
                    and info["full_size_dmabuf"]
                ):
                    continue
                views = list(windows(ipc("get_tree")))
                if len(views) != 1:
                    continue
                view = views[0]
                info.update(
                    shell=view.get("shell"),
                    focused=view.get("focused"),
                    fullscreen=bool(view.get("fullscreen_mode")),
                )
                if info["shell"] != "xdg_shell" or not (
                    info["focused"] and info["fullscreen"]
                ):
                    continue
                if mapped_at is None:
                    mapped_at = time.monotonic()
                elif time.monotonic() - mapped_at >= 2:
                    passed = True
                    break
        finally:
            if app is not None and app.poll() is None:
                app.terminate()
                app.wait(timeout=3)
            if sock and sway.poll() is None:
                subprocess.run(
                    ["/app/swaymsg", "-s", str(sock), "exit"],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    timeout=2,
                    check=False,
                )
            try:
                info["exit"] = sway.wait(timeout=3)
            except subprocess.TimeoutExpired:
                sway.terminate()
                sway.wait(timeout=2)
                passed = False
            info["clean_exit"] = not ({"sway", "aurora"} | prohibited).intersection(
                processes().values()
            )
            events = (
                os.pread(log.fileno(), 2 * 1024 * 1024, 0)
                .decode(errors="replace")
                .splitlines()
            )
            info["gpu"] = any("adreno" in e.lower() for e in events)
            info["software"] = any(
                "llvmpipe" in e.lower() or "lavapipe" in e.lower() for e in events
            )
            info["errors"] = sum("[ERROR]" in e for e in events)
            print(json.dumps(info, sort_keys=True))
    return int(
        not (
            passed
            and info["clean_exit"]
            and info["exit"] == 0
            and info["gpu"]
            and not info["software"]
            and info["errors"] == 0
        )
    )


def check_isolation():
    # --inside must never become a way to launch from a real desktop.
    if (
        os.environ.get("AURORA_ISOLATED_PROBE") != "1"
        or Path(__file__) != Path("/probe.py")
        or os.environ.get("HOME") != "/tmp/home"
        or os.environ.get("DISPLAY")
        or os.environ.get("WAYLAND_DISPLAY")
        or list(Path("/dev/dri").glob("card*"))
        or not Path("/dev/dri/renderD128").is_char_device()
        or any(
            Path(p).exists()
            for p in (
                "/dev/input",
                "/run/dbus/system_bus_socket",
                "/run/user",
                "/home",
                "/var/home",
            )
        )
    ):
        raise SystemExit("Isolation check failed")


def inside():
    check_isolation()
    if Path("/app/sway").is_file():
        return sway_test()
    blocked = {
        "steam",
        "steamhost",
        "steamwebhelper",
        "Xwayland",
        "aurora-pad",
        "plasmashell",
        "gamescope",
    }
    env = dict(os.environ, WAYLAND_DEBUG="client")
    hz = int(os.environ["AURORA_PROBE_HZ"])
    seed_launcher(hz, False)
    info = {}
    passed = False
    with tempfile.TemporaryFile() as trace:
        proc = subprocess.Popen(
            ["/app/start-aurora-wayland", "--virtual"],
            env=env,
            stdout=trace,
            stderr=subprocess.STDOUT,
        )
        try:
            deadline = time.monotonic() + 22
            mapped_at = None
            while time.monotonic() < deadline and proc.poll() is None:
                time.sleep(0.25)
                ps = processes()
                if blocked.intersection(ps.values()):
                    info["unexpected_process"] = True
                    break
                info.update(
                    metrics(
                        os.pread(trace.fileno(), 4 * 1024 * 1024, 0).decode(
                            errors="replace"
                        )
                    )
                )
                if not (
                    info["native"]
                    and info["title"]
                    and info["fullscreen_requested"]
                    and "1920, 1080" in info["configured_sizes"]
                    and info["full_size_frame_callbacks"] >= 2
                ):
                    continue
                clients = [pid for pid, name in ps.items() if name == "aurora"]
                if len(clients) != 1 or ps.get(proc.pid) != "kwin_wayland":
                    continue
                entries = (
                    Path("/proc", str(clients[0]), "environ").read_bytes().split(b"\0")
                )
                info["isolated"] = (
                    b"AURORA_WAYLAND_PROBE=1" in entries
                    and b"WAYLAND_DISPLAY=aurora-odin-0" in entries
                    and not any(x.startswith(b"DISPLAY=") for x in entries)
                )
                if not info["isolated"]:
                    break
                if mapped_at is None:
                    mapped_at = time.monotonic()
                if time.monotonic() - mapped_at >= 2:
                    info["output"] = read_virtual_mode("aurora-odin-0", hz, False)
                    passed = True
                    break
        finally:
            # Only the child in this private PID namespace is a termination target.
            for pid, name in processes().items():
                if name == "aurora" and Path(
                    "/proc", str(pid), "exe"
                ).resolve() == Path("/app/aurora"):
                    try:
                        os.kill(pid, signal.SIGTERM)
                    except ProcessLookupError:
                        pass
            try:
                info["kwin_after_sigterm"] = proc.wait(timeout=4)
            except subprocess.TimeoutExpired:
                proc.terminate()
                passed = False
                proc.wait(timeout=2)
            info["clean_exit"] = not (
                {"kwin_wayland", "aurora"} | blocked
            ).intersection(processes().values())
            print(json.dumps(info, sort_keys=True))
    return int(not (passed and info["clean_exit"]))


if __name__ == "__main__":
    if sys.argv[1:] == ["--inside"]:
        sys.exit(inside())
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("package", type=Path)
    parser.add_argument(
        "--sway", type=Path, help="Unpacked Sway directory with sway and swaymsg"
    )
    parser.add_argument("--renderer", choices=["gles2", "vulkan"], default="gles2")
    parser.add_argument("--hz", type=int, choices=[60, 120], default=120)
    args = parser.parse_args()
    sys.exit(
        sandbox(
            args.package.resolve(),
            args.sway and args.sway.resolve(),
            args.renderer,
            args.hz,
        )
    )
