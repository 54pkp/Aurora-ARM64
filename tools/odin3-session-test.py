"""Exercise the actual Rust session supervisor in the Odin test namespace.

Run through odin3-wayland-matrix.py. No synthetic input, network or account.
The raw protocol trace never leaves the disposable private /tmp.
"""

import json
import os
import re
import socket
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


def idle_measure(args, info, app, server):
    if not args.idle:
        return
    require(
        0 < args.idle <= 300 and not (args.menu or args.game),
        "invalid stationarity window",
    )

    def read(pid):
        stat = {
            k: int(v.split()[0])
            for k, v in (
                line.split(":", 1)
                for line in proc(pid, "smaps_rollup").read_text().splitlines()
                if ":" in line
            )
            if k in ("Pss", "Rss", "Pss_Anon", "Anonymous", "SwapPss")
        }
        stat.update(
            ticks=ticks(pid),
            fds=len(list(proc(pid, "fd").iterdir())),
            threads=len(list(proc(pid, "task").iterdir())),
        )
        return stat

    # No input callbacks, menu open events, or redraw requests from this test.
    origin = time.monotonic()
    series = []
    for second in range(0, args.idle + 1, 5):
        if second:
            time.sleep(max(0, origin + second - time.monotonic()))
        series.append(
            {
                "s": round(time.monotonic() - origin, 3),
                "ui": read(app),
                "server": read(server),
            }
        )
    info.update(idle=series, tick_hz=os.sysconf("SC_CLK_TCK"))


def menu_cycle(args, info, log, app):
    require(Path("/tmp/run/aurora-menu-probe").is_socket(), "no private menu input")
    (display,) = [
        p
        for p in runtime.glob("aurora-odin-0" if args.name == "kwin" else "wayland-*")
        if p.is_socket()
    ]
    original = len(trace(log))
    info["stages"] = []
    info["ack_ms"] = []
    edges = []

    def get_probe():
        return trace(log)[original:]

    def screenshot(name):
        if args.screens:
            subprocess.run(
                ["/app/grim", "-o", "HEADLESS-1", f"/evidence/{name}.png"],
                env=dict(os.environ, WAYLAND_DISPLAY=display.name),
                check=True,
                timeout=2,
                capture_output=True,
            )

    def resources():
        return [
            len(list(proc(app, "fd").iterdir())),
            len(list(proc(app, "task").iterdir())),
        ]

    info["resources"] = [resources()]
    with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as test:
        test.connect(str(runtime / "aurora-menu-probe"))

        def press(key, label):
            prev = len(get_probe())
            started = time.monotonic()
            edges.append((label, time.monotonic_ns()))
            test.send(key.encode())
            while time.monotonic() - started < 1.65:
                if ("aurora-layer-probe: " + label + "\n") in get_probe()[prev:]:
                    info["stages"].append(label)
                    info["ack_ms"].append(round((time.monotonic() - started) * 1000, 1))
                    return
                time.sleep(0.008)
            raise RuntimeError("no layer transition to " + label)

        press("guide", "guide")
        time.sleep(0.38)
        screenshot("guide")
        press("quick", "system")
        time.sleep(0.38)
        screenshot("system")
        press("prev", "decky")
        time.sleep(0.4)
        screenshot("decky")
        press("quick", "closed")
        time.sleep(0.22)
        info["resources"].append(resources())
        press("quick", "system")
        time.sleep(0.34)
        press("next", "performance")
        time.sleep(0.34)
        screenshot("performance")
        press("back", "closed")
        time.sleep(0.24)
        info["resources"].append(resources())
    raw = get_probe()
    # Compare only CLOCK_MONOTONIC times in this namespace. A presentation
    # feedback for a non-empty menu is not a measurement of panel response.
    for stat, tag in [("client_ms", "ui"), ("present_ms", "present")]:
        found = [
            (name, int(ns))
            for name, ns in re.findall(rf"aurora-layer-{tag}: ([a-z]+) (\d+)", raw)
        ]
        times = []
        for i, (name, start) in enumerate(edges):
            end = edges[i + 1][1] if i + 1 < len(edges) else time.monotonic_ns()
            if name == "closed" and tag == "present":
                continue
            at = next(
                (ns for label, ns in found if name == label and start <= ns < end), None
            )
            times.append(round((at - start) / 1e6, 2) if at is not None else None)
        if found:
            info[stat] = times
    info["layers"] = [
        len(re.findall(r"zwlr_layer_shell_v1[#@]\d+\.get_layer_surface\(", raw)),
        len(re.findall(r"zwlr_layer_surface_v1[#@]\d+\.ack_configure\(", raw)),
        len(re.findall(r"zwlr_layer_surface_v1[#@]\d+\.destroy\(", raw)),
    ]
    require(
        info["layers"][0] == 2 and info["layers"][1] >= 2 and info["layers"][2] == 2,
        "layer lifecycle mismatch",
    )
    require(
        not any(
            "odin-layer" in x.read_text() for x in proc(app, "task").glob("*/comm")
        ),
        "layer thread leak",
    )


def game_transition(args, info, sock, app, log):
    (display,) = [
        p
        for p in runtime.glob("aurora-odin-0" if args.name == "kwin" else "wayland-*")
        if p.is_socket()
    ]
    offset = len(trace(log))
    with tempfile.TemporaryFile() as output, tempfile.TemporaryFile() as debug:
        game = subprocess.Popen(
            [
                "/app/odin3-present",
                str(args.hz),
                str(args.hz * (7 if args.menu else 2)),
                "15",
            ],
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
            if args.menu:
                menu_cycle(args, info, log, app)
                require(game.poll() is None, "game exited while menu open")
                require(
                    any(
                        v["pid"] == game.pid and v["focused"] and v["fullscreen_mode"]
                        for v in windows(ipc(sock, "get_tree"))
                    ),
                    "game did not regain focus",
                )
            rc = game.wait(8)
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


def shell_environment(args):
    # The matrix runs in a private namespace with a synthetic HOME. Exercise
    # unset, disabled and explicitly empty login values without touching games.
    env = dict(
        os.environ, WAYLAND_DEBUG="client", AURORA_MENU_PROBE="1" if args.menu else "0"
    )
    env.pop("AURORA_ODIN_GAME_LSFG", None)
    # Model the inherited Armada login without changing the system session.
    env["ENABLE_GAMESCOPE_WSI"] = "1"
    env.pop("DISABLE_GAMESCOPE_WSI", None)
    if args.name == "kwin" or args.hz == 120:
        env.pop("DISABLE_LSFG_SGSR", None)
    else:
        env["DISABLE_LSFG_SGSR"] = "" if args.name.endswith("-vk") else "1"
    return env


def verify_shell_graphics(pid, env):
    items = proc(pid, "environ").read_bytes().split(b"\0")
    saved = "set:" + env["DISABLE_LSFG_SGSR"] if "DISABLE_LSFG_SGSR" in env else "unset"
    require(
        b"DISABLE_GAMESCOPE_WSI=1" in items
        and not any(item.startswith(b"ENABLE_GAMESCOPE_WSI=") for item in items)
        and b"DISABLE_LSFG_SGSR=1" in items
        and ("AURORA_ODIN_GAME_LSFG=" + saved).encode() in items
        and "libVkLayer_LSFG_SGSR.so" not in proc(pid, "maps").read_text(),
        "session effects isolation failed",
    )


def finish_kwin(game, server, names, blocked, info):
    errors = []
    try:
        if game and game.poll() is None:
            game.terminate()
            game.wait(2)
    except (OSError, subprocess.TimeoutExpired):
        errors.append("game_stop")

    try:
        for pid, name in names().items():
            try:
                if name == "aurora" and proc(pid, "exe").resolve() == root / "aurora":
                    os.kill(pid, 15)
            except ProcessLookupError:
                continue
            except OSError:
                errors.append("client_stop")
    except OSError:
        errors.append("client_stop")

    try:
        try:
            info["exit"] = server.wait(4)
        except subprocess.TimeoutExpired:
            errors.append("server_timeout")
            server.terminate()
            info["exit"] = server.wait(2)
    except (OSError, subprocess.TimeoutExpired):
        errors.append("server_stop")

    try:
        remaining = ({"aurora", "kwin_wayland"} | blocked).intersection(names().values())
        info["clean"] = not remaining and "game_stop" not in errors and "exit" in info
    except OSError:
        errors.append("process_check")
        info["clean"] = False
    if errors:
        info["cleanup_errors"] = errors
    return info["clean"] and not errors and info.get("exit") == 0


def kwin_session(args, probe):
    names = probe["processes"]
    blocked = prohibited - {"kwin_wayland"} | {"sway"}
    info = {"name": "kwin", "game": args.game, "menu": args.menu}
    probe["seed_launcher"](args.hz, args.rotate)
    ok = False
    with tempfile.TemporaryFile() as log, tempfile.TemporaryFile() as output:
        server = subprocess.Popen(
            [str(root / "start-aurora-wayland"), "--virtual"],
            env=dict(
                shell_environment(args), AURORA_PROBE_PORTRAIT=str(int(args.rotate))
            ),
            stdout=log,
            stderr=subprocess.STDOUT,
        )
        game = None
        try:
            deadline = time.monotonic() + 12
            while time.monotonic() < deadline and server.poll() is None:
                running = names()
                require(
                    not blocked.intersection(running.values()), "unexpected service"
                )
                apps = [
                    p
                    for p, n in running.items()
                    if n == "aurora" and proc(p, "exe").resolve() == root / "aurora"
                ]
                m = probe["metrics"](trace(log))
                if (
                    len(apps) == 1
                    and m["native"]
                    and m["full_size_dmabuf"]
                    and m["full_size_frame_callbacks"] >= 2
                ):
                    break
                time.sleep(0.1)
            else:
                raise RuntimeError("KWin virtual output did not map")
            (app,) = apps
            verify_shell_graphics(server.pid, shell_environment(args))
            verify_shell_graphics(app, shell_environment(args))
            info["output"] = probe["read_virtual_mode"](
                "aurora-odin-0", args.hz, args.rotate
            )
            info.update(native=True, dmabuf=True, shell_graphics_isolated=True)
            idle_measure(args, info, app, server.pid)
            if args.game:
                game = subprocess.Popen(
                    [
                        "/app/odin3-present",
                        str(args.hz),
                        str(args.hz * (7 if args.menu else 2)),
                        str(args.hz // 4),
                    ],
                    env=dict(os.environ, WAYLAND_DISPLAY="aurora-odin-0"),
                    stdout=output,
                    stderr=subprocess.DEVNULL,
                )
                time.sleep(0.65)
                require(game.poll() is None, "early game exit")
            if args.menu:
                menu_cycle(args, info, log, app)
            if game:
                rc = game.wait(8)
                data = json.loads(trace(output) or "{}")
                info["game_presented"] = data.get("measured", {}).get("presented", 0)
                info["game_status"] = data.get("error", rc)
                require(rc == 0 and info["game_presented"], "KWin presentation failed")
                idx = data["columns"].index("refresh_ns")
                info["refresh_ns"] = sorted(
                    {row[idx] for row in data["frames"] if row[idx] is not None}
                )
                probe["check_virtual_feedback"](info["refresh_ns"], args.hz)
            require(
                server.poll() is None and names().get(app) == "aurora",
                "launcher missing",
            )
            ok = True
        except (RuntimeError, ValueError, OSError, subprocess.SubprocessError) as e:
            info["failure"] = str(e)[:100]
            info["details"] = [
                s[:130]
                for s in trace(log).splitlines()
                if s.startswith(("aurora-layer", "thread "))
            ][-6:]
            info["result"] = trace(output)[:100]
        finally:
            ok = finish_kwin(game, server, names, blocked, info) and ok
            print(json.dumps(info, sort_keys=True))
    return 0 if ok and info["clean"] else 1


def run(args, probe):
    if Path(__file__) != Path("/session.py"):
        raise SystemExit("Run via the private compositor matrix")
    probe["check_isolation"]()
    if args.name == "kwin":
        return kwin_session(args, probe)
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
            env=shell_environment(args),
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
                verify_shell_graphics(server, shell_environment(args))
                verify_shell_graphics(app, shell_environment(args))
                info["shell_graphics_isolated"] = True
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
                idle_measure(args, info, app, server)
                if args.game:
                    game_transition(args, info, sock, app, log)
                elif args.menu:
                    menu_cycle(args, info, log, app)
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
                    if line.startswith(
                        (
                            "aurora-sway:",
                            "aurora-layer:",
                            "aurora-layer-probe:",
                            "thread ",
                        )
                    )
                    or "[ERROR]" in line
                    or "failed to" in line.lower()
                ][:6]
            print(json.dumps(info, sort_keys=True))
    return 0 if ok and info["clean"] else 1
