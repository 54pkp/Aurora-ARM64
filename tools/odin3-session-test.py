"""Exercise the actual Rust session supervisor in the Odin test namespace.

Run through odin3-wayland-matrix.py. No synthetic input, network or account.
The raw protocol trace never leaves the disposable private /tmp.
"""

import json
import os
import re
import subprocess
import tempfile
import time
from pathlib import Path

runtime = Path("/tmp/run")
root = Path("/app/Aurora-Linux-aarch64")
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


def ipc(socket, kind):
    return json.loads(
        subprocess.check_output(
            [str(root / "libexec/sway/swaymsg"), "-s", str(socket), "-r", "-t", kind],
            stderr=subprocess.DEVNULL,
            timeout=2,
        )
    )


def windows(node):
    if node.get("pid"):
        yield node
    for child in node.get("nodes", []) + node.get("floating_nodes", []):
        yield from windows(child)


def trace(log):
    return os.pread(log.fileno(), 4096 * 1024, 0).decode(errors="replace")


def require(condition, reason):
    if not condition:
        raise RuntimeError(reason)


def proc(pid, field):
    return Path("/proc", str(pid), field)


def ticks(pid):
    parts = proc(pid, "stat").read_text().rsplit(")", 1)[1].split()
    return int(parts[11]) + int(parts[12])


def game_transition(args, info, sock, app, log):
    (display,) = [p for p in runtime.glob("wayland-*") if p.is_socket()]
    offset = len(trace(log))
    with tempfile.TemporaryFile() as output, tempfile.TemporaryFile() as debug:
        game = subprocess.Popen(
            ["/app/odin3-present", str(args.hz), str(args.hz * 2), "15"],
            env=dict(os.environ, WAYLAND_DISPLAY=display.name, WAYLAND_DEBUG="client"),
            stdout=output,
            stderr=debug,
        )
        try:
            time.sleep(0.6)
            views = list(windows(ipc(sock, "get_tree")))
            info["during"] = [
                [
                    v.get("app_id"),
                    v["fullscreen_mode"],
                    v["focused"],
                    v["rect"]["width"],
                    v["rect"]["height"],
                ]
                for v in views
            ]
            info["game_focus"] = any(
                v["pid"] == game.pid and v["focused"] and v["fullscreen_mode"]
                for v in views
            )
            rc = game.wait(6)
            raw = trace(output)
            report = json.loads(raw or "{}")
            info["game_presented"] = report.get("measured", {}).get("presented", 0)
            info["game_status"] = report.get("error", rc)
            if rc:
                info["aurora_requests"] = trace(log)[offset:].count(".set_fullscreen(")
                info["game_configs"] = re.findall(
                    r"xdg_toplevel[#@]\d+\.configure\((\d+, \d+)", trace(debug)
                )[:8]
            time.sleep(0.45)
            views = list(windows(ipc(sock, "get_tree")))
            info["returned"] = any(
                v["pid"] == app and v["focused"] and v["fullscreen_mode"] for v in views
            )
            require(
                rc == 0
                and info["game_presented"]
                and info["game_focus"]
                and info["returned"],
                "fullscreen transition failed",
            )
        finally:
            if game.poll() is None:
                game.terminate()
                game.wait(2)


def run(args, probe):
    if Path(__file__) != Path("/session.py"):
        raise SystemExit("Run via the private compositor matrix")
    probe["check_isolation"]()
    names = probe["processes"]
    cmd = [str(root / "start-aurora-sway"), "--virtual"]
    if args.hz == 60:
        cmd.append("--60hz")
    if args.rotate:
        cmd.append("--reverse")
    if args.lab != "stock":
        cmd.append("--lab-on" if args.lab == "enabled" else "--lab-off")
    if args.name.endswith("-vk"):
        cmd.append("--vulkan")
    info = {"name": args.name, "lab": args.lab, "stop": args.stop}
    ok = False
    with tempfile.TemporaryFile() as log:
        # An existing graphical session must be rejected before a socket or
        # compositor is created. Test the refusal against a dummy address.
        nested = subprocess.run(
            cmd,
            env=dict(os.environ, WAYLAND_DISPLAY="wayland-existing"),
            capture_output=True,
            timeout=3,
            check=False,
        )
        require(
            nested.returncode != 0 and b"refusing to replace" in nested.stderr,
            "nested session accepted",
        )
        require(not list(runtime.glob("aurora-sway-*")), "unexpected runtime directory")
        parent = subprocess.Popen(
            cmd,
            stdout=log,
            stderr=subprocess.STDOUT,
            env=dict(os.environ, WAYLAND_DEBUG="client"),
        )
        try:
            deadline = time.monotonic() + 15
            while parent.poll() is None and time.monotonic() < deadline:
                time.sleep(0.12)
                running = names()
                require(
                    not prohibited.intersection(running.values()), "unexpected service"
                )
                raw = trace(log)
                metrics = probe["metrics"](raw)
                if metrics["full_size_frame_callbacks"] < 2:
                    continue
                require(
                    "aurora-sway: display ownership verified" in raw,
                    "missing display verification",
                )
                (sock,) = runtime.glob("sway-ipc.*.sock")
                (display,) = ipc(sock, "get_outputs")
                views = list(windows(ipc(sock, "get_tree")))
                if (
                    len(views) != 1
                    or not views[0]["focused"]
                    or not views[0]["fullscreen_mode"]
                ):
                    continue
                (view,) = views
                app = view["pid"]
                (server,) = [p for p, n in running.items() if n == "sway"]
                require(
                    proc(app, "exe").resolve() == root / "aurora" and app != parent.pid,
                    "foreign viewport",
                )
                require(
                    view["shell"] == "xdg_shell"
                    and metrics["native"]
                    and metrics["full_size_dmabuf"],
                    "missing native DMA-BUF",
                )
                mode = display["current_mode"]
                transform = "270" if args.rotate else "90"
                require(
                    display["name"] == "HEADLESS-1"
                    and display["transform"] == transform,
                    "wrong output",
                )
                require(
                    [mode[k] for k in ("width", "height", "refresh")]
                    == [1080, 1920, args.hz * 1000],
                    "wrong mode",
                )
                require(
                    [view["rect"][k] for k in ("width", "height")] == [1920, 1080],
                    "wrong view size",
                )
                server_maps = proc(server, "maps").read_text()
                client_maps = proc(app, "maps").read_text()
                env = proc(app, "environ").read_bytes().split(b"\0")
                private = "/libexec/sway-rotation/libwlroots-0.20.so"
                require(
                    (private in server_maps) == (args.lab != "stock"),
                    "mismatched wlroots",
                )
                require(
                    "libwlroots" not in client_maps
                    and "steamclient.so" not in client_maps,
                    "leaked private library",
                )
                require(
                    not any(
                        item.startswith(
                            (b"DISPLAY=", b"WLR_", b"AURORA_SWAY_HANDSHAKE=")
                        )
                        for item in env
                    ),
                    "unexpected client environment",
                )
                require(
                    (
                        b"WLR_ODIN_SCANOUT_ROTATION=1"
                        in proc(server, "environ").read_bytes().split(b"\0")
                    )
                    == (args.lab == "enabled"),
                    "incorrect lab flag",
                )
                before = ticks(parent.pid)
                time.sleep(1.1)
                info.update(
                    mode=mode,
                    transform=transform,
                    shell=view["shell"],
                    app_id=view.get("app_id"),
                    fullscreen=True,
                    focused=True,
                    dmabuf=True,
                    private_wlroots=private in server_maps,
                    supervisor_idle_ticks=ticks(parent.pid) - before,
                )
                require(parent.poll() is None, "supervisor exited early")
                if args.game:
                    game_transition(args, info, sock, app, log)
                if args.stop == "supervisor":
                    parent.terminate()
                else:
                    # Only the verified, private namespace children are eligible.
                    expected = app if args.stop == "client" else server
                    children = (
                        proc(parent.pid, f"task/{parent.pid}/children")
                        .read_text()
                        .split()
                    )
                    require(str(expected) in children, "not our child")
                    os.kill(expected, 15)
                info["exit"] = parent.wait(8)
                require(
                    (info["exit"] == 0) == (args.stop == "supervisor"),
                    "incorrect exit status",
                )
                ok = True
                break
            else:
                info["early_exit"] = parent.poll()
                info["frames"] = probe["metrics"](trace(log))[
                    "full_size_frame_callbacks"
                ]
        except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
            info["failure"] = str(error)[:120]
        finally:
            if parent.poll() is None:
                parent.terminate()
                parent.wait(8)
            info["clean"] = not ({"sway", "aurora"} | prohibited).intersection(
                names().values()
            ) and not list(runtime.glob("aurora-sway-*"))
            if not ok:
                info["diagnostics"] = [
                    line[:200]
                    for line in trace(log).splitlines()
                    if line.startswith("aurora-sway:")
                    or "[ERROR]" in line
                    or "failed to" in line.lower()
                ][:6]
            print(json.dumps(info, sort_keys=True))
    return 0 if ok and info["clean"] else 1
