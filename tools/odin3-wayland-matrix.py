#!/usr/bin/env python3
"""Repeat a single Odin 3 compositor test in a fresh private namespace.

Supply a directory containing only verified test artifacts. See the build and
layout instructions in docs/odin3-compositors.zh-CN.md. Never point it at an
installed application profile. The working sessions receive no KMS device.
"""

import argparse
import json
import os
import re
import runpy
import signal
import subprocess
import sys
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path


def outer(args):
    # Reuse the exact render-node-only sandbox of the functional check.
    tools = runpy.run_path(str(Path(__file__).with_name("odin3-wayland-probe.py")))
    root = args.root.resolve(strict=True)
    aurora = root / "Aurora-Linux-aarch64"
    cmd = tools["isolation"]()
    tools["bind_graphics"](cmd, aurora, "/app/Aurora-Linux-aarch64")
    for src, dest in [
        (aurora / name, "/app/Aurora-Linux-aarch64/" + name)
        for name in ("aurora", "launch-aurora")
    ] + [
        (Path(__file__).resolve(), "/matrix.py"),
        (Path(__file__).with_name("odin3-wayland-probe.py").resolve(), "/probe.py"),
    ]:
        if src.is_symlink() or not src.is_file():
            raise SystemExit("Missing regular file: " + src.name)
        cmd += ["--ro-bind", str(src), dest]
    if args.test == "session":
        if args.screens:
            grabber = root / "grim"
            if not grabber.is_file() or grabber.resolve() != grabber:
                raise SystemExit("A verified grim executable is required for --screens")
            scratch = tempfile.mkdtemp(prefix="menu-probe-", dir=root)
            print("Isolated demo evidence:", Path(scratch).name, flush=True)
            cmd += [
                "--ro-bind",
                str(grabber),
                "/app/grim",
                "--bind",
                scratch,
                "/evidence",
            ]
        launcher = (
            "start-aurora-wayland" if args.name == "kwin" else "start-aurora-sway"
        )
        extra = [
            (
                Path(__file__).with_name("odin3-session-test.py").resolve(),
                "/session.py",
            ),
            (aurora / launcher, "/app/Aurora-Linux-aarch64/" + launcher),
        ]
        if args.name.startswith("sway"):
            extra.append(
                (root / "Sway-Odin3-aarch64", "/app/Aurora-Linux-aarch64/libexec/sway")
            )
        if args.lab != "stock":
            extra.append(
                (
                    root / "Odin3-Sway-Rotation-Lab",
                    "/app/Aurora-Linux-aarch64/libexec/sway-rotation",
                )
            )
        for src, dest in extra:
            if src.is_symlink() or not src.exists() or src.resolve() != src:
                raise SystemExit("Invalid session test package")
            cmd += ["--ro-bind", str(src), dest]
    for name in [
        "odin3-present",
        "Sway-Odin3-aarch64",
        "fedora/usr",
        "Odin3-Sway-Rotation-Lab",
    ]:
        path = root / name
        if not path.exists():
            continue
        if path.resolve() != path or (
            not path.is_file() if name == "odin3-present" else not path.is_dir()
        ):
            raise SystemExit("Invalid package layout")
        cmd += ["--ro-bind", str(path), "/app/" + name]
    cmd += [
        "--setenv",
        "LD_LIBRARY_PATH",
        "/app/fedora/usr/lib64:/app/fedora/usr/lib64/weston",
        "--setenv",
        "VK_DRIVER_FILES",
        "/usr/share/vulkan/icd.d/freedreno_icd.aarch64.json",
    ]
    for key, value in {
        "HOME": "/tmp/home",
        "XDG_RUNTIME_DIR": "/tmp/run",
        "XDG_CONFIG_HOME": "/tmp/home/.config",
        "USER": "probe",
        "LC_ALL": "C.UTF-8",
        "PATH": "/app/fedora/usr/bin:/app/Sway-Odin3-aarch64:/usr/bin:/bin",
        "XDG_SESSION_TYPE": "wayland",
        "AURORA_ISOLATED_PROBE": "1",
        "KWIN_RENDER_NODES": "/dev/dri/renderD128",
        "LP_NUM_THREADS": "2",
        "QT_QPA_PLATFORM": "wayland",
        "DISABLE_LSFG_SGSR": "1",
    }.items():
        cmd += ["--setenv", key, value]
    pre = """set -eu
umask 077
mkdir -p /tmp/run /tmp/home/.config /tmp/work /var/tmp /var/lib/dbus
dbus-uuidgen --ensure=/etc/machine-id
echo "probe:x:$(id -u):$(id -g)::/tmp/home:/bin/sh" > /etc/passwd
echo "probe:x:$(id -g):" > /etc/group
cd /tmp/work
exec dbus-run-session -- /usr/bin/python3 /matrix.py "$@"
"""
    cmd += [
        "/bin/sh",
        "-c",
        pre,
        "matrix",
        "/app",
        args.name,
        args.test,
        "--hz",
        str(args.hz),
        "--lab",
        args.lab,
    ]
    if args.rotate:
        cmd += ["--rotate"]
    if args.pre_rotate:
        cmd += ["--pre-rotate"]
    if args.stop != "supervisor":
        cmd += ["--stop", args.stop]
    if args.game:
        cmd += ["--game"]
    if args.menu:
        cmd += ["--menu"]
    if args.screens:
        cmd += ["--screens"]
    if args.idle:
        cmd += ["--idle", str(args.idle)]
    return subprocess.run(cmd, timeout=32 + args.idle, check=False).returncode


runtime = Path("/tmp/run")
aurora = Path("/app/Aurora-Linux-aarch64")


def prepare(name, hz=60, rotate=False):
    env = dict(os.environ)
    env.update(
        WLR_XWAYLAND="/nonexistent", XDG_DATA_DIRS="/app/fedora/usr/share:/usr/share"
    )
    w, h = (1080, 1920) if rotate else (1920, 1080)
    if name.startswith(("sway", "cage", "wayfire")):
        env.update(
            WLR_BACKENDS="headless",
            WLR_RENDERER=("vulkan" if name.endswith("-vk") else "gles2"),
            WLR_HEADLESS_OUTPUTS="1",
            WLR_RENDER_DRM_DEVICE="/dev/dri/renderD128",
        )
    if name.startswith("sway"):
        Path("/tmp/sway.conf").write_text(
            f"xwayland disable\nswaybg_command -\ndefault_border none\noutput HEADLESS-1 mode {w}x{h}@{hz}Hz transform {'90' if rotate else 'normal'} scale 1\n"
        )
        cmd = ["sway", "-c", "/tmp/sway.conf"]
    elif name.startswith("cage"):
        cmd = [
            "cage",
            "--",
            "/bin/sh",
            "-c",
            "echo $$ >/tmp/cage-helper; exec /usr/bin/sleep 55",
        ]
    elif name.startswith("weston"):
        lib = Path("/app/fedora/usr/lib64")
        env["WESTON_MODULE_MAP"] = ";".join(
            p.name + "=" + str(p)
            for folder in ("libweston-15", "weston")
            for p in (lib / folder).glob("*.so")
        )
        cmd = [
            "weston",
            "--no-config",
            "--shell=kiosk-shell.so",
            "--backend=headless",
            "--renderer=" + ("vulkan" if name.endswith("-vk") else "gl"),
            "--fake-seat",
            "--socket=wayland-p",
            f"--width={w}",
            f"--height={h}",
            f"--refresh-rate={hz * 1000}",
        ]
        if rotate:
            # Weston takes protocol degrees, Sway takes clockwise degrees.
            cmd += ["--transform=rotate-90"]
    elif name == "kwin":
        probe["seed_virtual_kwin"](
            Path(env["XDG_CONFIG_HOME"]) / "kwinoutputconfig.json", hz, rotate
        )
        cmd = [
            "kwin_wayland",
            "--virtual",
            "--width",
            str(w),
            "--height",
            str(h),
            "--no-lockscreen",
            "--no-global-shortcuts",
            "--no-kactivities",
            "--socket",
            "wayland-p",
        ]
    elif name == "niri":
        cmd = ["niri", "-c", "/dev/null"]
    elif name == "cosmic":
        env.update(COSMIC_DISABLE_XWAYLAND="1")
        cmd = ["cosmic-comp"]
    elif name == "wayfire":
        env.update(
            WAYFIRE_PLUGIN_PATH="/app/fedora/usr/lib64/wayfire",
            WAYFIRE_PLUGIN_XML_PATH="/app/fedora/usr/share/wayfire/metadata",
        )
        Path("/tmp/wf.ini").write_text(
            f"[core]\nplugins =\nxwayland = false\n[output:HEADLESS-1]\nmode = {w}x{h}@{hz * 1000}\n"
        )
        cmd = [
            "wayfire",
            "-c",
            "/tmp/wf.ini",
            "-B",
            "/app/fedora/usr/lib64/wayfire/libdefault-config-backend.so",
        ]
    return cmd, env


def launch(name, log, hz=60, rotate=False):
    cmd, env = prepare(name, hz, rotate)
    server_env = env.copy()
    lab = "/app/Odin3-Sway-Rotation-Lab"
    if args.lab != "stock":
        cmd[0] = lab + "/sway"
        server_env["LD_LIBRARY_PATH"] = lab
        if args.lab == "enabled":
            server_env["WLR_ODIN_SCANOUT_ROTATION"] = "1"
    proc = subprocess.Popen(cmd, env=server_env, stdout=log, stderr=subprocess.STDOUT)
    for _ in range(70):
        if proc.poll() is not None:
            break
        sock = next((p for p in runtime.glob("wayland-*") if p.is_socket()), None)
        if not sock:
            time.sleep(0.04)
            continue
        env["WAYLAND_DISPLAY"] = sock.name
        if args.lab != "stock":
            maps = Path("/proc", str(proc.pid), "maps").read_text()
            if lab + "/libwlroots-0.20.so" not in maps:
                raise SystemExit("The private wlroots library is not mapped")
        check = subprocess.run(
            ["wayland-info"],
            env=env,
            text=True,
            capture_output=True,
            timeout=4,
            check=False,
        )
        if check.returncode == 0:
            if name.startswith("cage") or name == "wayfire":
                get = subprocess.run(
                    ["wlr-randr", "--json"],
                    capture_output=True,
                    text=True,
                    env=env,
                    check=False,
                )
                if get.returncode == 0:
                    output = json.loads(get.stdout)[0]["name"]
                    run = subprocess.run(
                        [
                            "wlr-randr",
                            "--output",
                            output,
                            "--custom-mode",
                            "1920x1080@" + str(hz) + "Hz",
                        ],
                        env=env,
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    if run.returncode != 0:
                        print("set-mode", run.stderr[-120:])
                    check = subprocess.run(
                        ["wayland-info"],
                        env=env,
                        capture_output=True,
                        text=True,
                        timeout=4,
                        check=False,
                    )
            return proc, env, check.stdout
        time.sleep(0.04)
    return proc, env, ""


def stop(proc):
    helper = Path("/tmp/cage-helper")
    if helper.exists():
        pid = int(helper.read_text())
        if Path("/proc", str(pid), "exe").resolve() == Path("/usr/bin/sleep"):
            os.kill(pid, signal.SIGTERM)
        proc.wait(3)
    elif proc.poll() is None:
        proc.terminate()
        proc.wait(3)


def stats(pid):
    p = Path("/proc", str(pid))
    t = (p / "stat").read_text().split(") ", 1)[1].split()
    text = (p / "smaps_rollup").read_text()
    return (float(t[11]) + float(t[12])) / os.sysconf("SC_CLK_TCK"), int(
        re.search(r"Pss:\s+(\d+)", text)[1]
    )


def gpu(pid):
    return any(
        f.resolve() == Path("/dev/dri/renderD128")
        for f in Path("/proc", str(pid), "fd").glob("*")
    )


def childlist():
    return [
        x.read_text().strip() for x in Path("/proc").glob("[0-9]*/comm") if x.exists()
    ]


def flags(cap):
    return [
        f
        for f, key in zip(
            "plachsdtifgvx",
            [
                "wp_presentation",
                "zwlr_layer_shell_v1",
                "xdg_activation_v1",
                "wp_color_manager_v1",
                "wp_fifo_manager_v1",
                "wp_linux_drm_syncobj_manager_v1",
                "zwp_linux_dmabuf_v1",
                "wp_tearing_control_manager_v1",
                "zwp_text_input_manager_v3",
                "wp_fractional_scale_manager_v1",
                "ext_foreign_toplevel_list_v1",
                "wp_viewporter",
                "xdg_wm_base",
            ],
        )
        if key in cap
    ]


def show(name):
    start = time.monotonic()
    log = files.enter_context(tempfile.TemporaryFile())  # noqa: SIM115 - managed by ExitStack
    proc, env, cap = launch(name, log)
    result = {
        "name": name,
        "lab": args.lab,
        "ready_ms": round((time.monotonic() - start) * 1e3, 1),
    }
    if not re.search(r"width: 1920 px, height: 1080 px, refresh: 60[.]000 Hz", cap):
        raise SystemExit("Expected one 1080p60 output")
    result.update(flags="".join(flags(cap)), gpu=gpu(proc.pid))
    env.update(AURORA_KWIN_SESSION="probe", WAYLAND_DEBUG="client")
    track = files.enter_context(tempfile.TemporaryFile())  # noqa: SIM115 - managed by ExitStack
    start = time.monotonic()
    app = subprocess.Popen(
        [str(aurora / "launch-aurora")], env=env, stdout=track, stderr=subprocess.STDOUT
    )
    deadline = start + 5
    while app.poll() is None and time.monotonic() < deadline:
        time.sleep(0.02)
        trace = os.pread(track.fileno(), 750000, 0).decode(errors="replace")
        if "1920, 1080," not in trace:
            continue
        m = metrics(trace)
        if m["full_size_frame_callbacks"] >= 2:
            result.update(
                ready_ui_ms=round((time.monotonic() - start) * 1e3, 1),
                dma=m["full_size_dmabuf"],
                native=m["native"],
            )
            break
    if proc.poll() is None and app.poll() is None:
        time.sleep(0.65)
        _cpu, pss = stats(proc.pid)
        result.update(pss_kib=pss, app_gpu=gpu(app.pid))
    if "ready_ui_ms" not in result:
        print(
            "unconfirmed",
            app.poll(),
            metrics(trace) if "trace" in locals() else "no trace",
        )
    if app.poll() is None:
        app.terminate()
        app.wait(3)
    result.update(
        unexpected=sorted(
            set(childlist()).intersection(
                {
                    "steam",
                    "steamwebhelper",
                    "steamhost",
                    "aurora-pad",
                    "Xwayland",
                    "gamescope",
                }
            )
        )
    )
    stop(proc)
    result.update(stopped=proc.poll() is not None)
    print(json.dumps(result))
    if (
        not all(result.get(k) for k in ("native", "dma", "app_gpu", "gpu", "stopped"))
        or result["unexpected"]
    ):
        raise SystemExit(1)


def run_micro(name, hz, n, warm, rotate=False):
    import math

    log = files.enter_context(tempfile.TemporaryFile())  # noqa: SIM115 - managed by ExitStack
    proc, env, cap = launch(name, log, hz, rotate)
    if not cap:
        raise SystemExit("No isolated Wayland output: " + name)
    if name == "kwin":
        probe["check_virtual_mode"](cap, hz, rotate)
    mode = [s.strip() for s in cap.splitlines() if "width:" in s and "refresh:" in s]
    if not any(
        "width: " + ("1080" if rotate else "1920") + " px" in line
        and "height: " + ("1920" if rotate else "1080") + " px" in line
        and f"{hz}.000 Hz" in line
        for line in mode
    ):
        raise SystemExit("Virtual mode mismatch: " + str(mode))
    time.sleep(0.45)
    start = time.monotonic()
    cpu, _mem = stats(proc.pid)
    app = subprocess.Popen(
        ["/app/odin3-present", str(hz), str(n), str(warm)],
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    raw, _err = app.communicate(timeout=17)
    elapsed = time.monotonic() - start
    cpu2, mem2 = stats(proc.pid)
    result = {
        "name": name,
        "hz": hz,
        "lab": args.lab,
        "rot": rotate,
        "gpu": gpu(proc.pid),
        "elapsed": round(elapsed, 3),
        "cpu": round((cpu2 - cpu) * 100 / elapsed, 2),
        "pss": mem2,
    }
    result.update(
        unexpected=sorted(
            set(childlist()).intersection(
                {
                    "steam",
                    "steamwebhelper",
                    "steamhost",
                    "aurora-pad",
                    "Xwayland",
                    "gamescope",
                }
            )
        )
    )
    stop(proc)
    try:
        data = json.loads(raw)
    except json.JSONDecodeError as error:
        raise SystemExit(
            f"Missing JSON from test process, status {app.returncode}"
        ) from error
    result["status"] = data.get("error", "ok")
    if args.pre_rotate and (
        data.get("buffer") != [1080, 1920]
        or data.get("wl_transform")
        != (3 if name == "kwin" or name.startswith("sway") else 1)
    ):
        raise SystemExit("Missing matched portrait buffer transform")
    if "measured" in data:
        result.update(data["measured"])
        result["buffer"] = data.get("buffer")
        result["wl_transform"] = data.get("wl_transform")
        rows = [dict(zip(data["columns"], r)) for r in data["frames"]]
        for key in [
            "interval_ns",
            "submit_to_present_ns",
            "late_ns",
            "swap_ns",
            "feedback_delay_ns",
        ]:
            numbers = sorted(f[key] for f in rows if f[key] is not None)
            if not numbers:
                continue
            result[key[:-3]] = [
                round(numbers[math.ceil(p * len(numbers)) - 1] / 1e6, 3)
                for p in [0.5, 0.95, 0.99]
            ]
            if key == "interval_ns":
                result["long"] = sum(t > 1.5e9 / hz for t in numbers)
                result["nonpositive"] = sum(t <= 0 for t in numbers)
        result["reported_ns"] = sorted(
            {f["refresh_ns"] for f in rows if f["refresh_ns"] is not None}
        )[:4]
        if name == "kwin":
            probe["check_virtual_feedback"](result["reported_ns"], hz)
    print(json.dumps(result, separators=(",", ":")))
    if result["status"] != "ok" or result["unexpected"] or not result["gpu"]:
        raise SystemExit(1)


def nested(name):
    log = files.enter_context(tempfile.TemporaryFile())  # noqa: SIM115 - managed by ExitStack
    outer, env, cap = launch("weston", log)
    if not cap:
        raise SystemExit("Missing outer display")
    child, nenv = prepare(name)
    nenv.update(
        WAYLAND_DISPLAY=env["WAYLAND_DISPLAY"], LANG="en_US.UTF-8", LC_ALL="en_US.UTF-8"
    )
    innerlog = files.enter_context(tempfile.TemporaryFile())  # noqa: SIM115 - managed by ExitStack
    if name == "niri":
        Path("/tmp/empty.kdl").write_text("prefer-no-csd\n")
        child = ["niri", "-c", "/tmp/empty.kdl"]
    if name == "cosmic":
        nenv["COSMIC_BACKEND"] = "winit"
    p = subprocess.Popen(child, env=nenv, stdout=innerlog, stderr=subprocess.STDOUT)
    ok = False
    for _ in range(45):
        if p.poll() is not None:
            break
        time.sleep(0.075)
        sock = next(
            (
                x
                for x in runtime.glob("wayland-*")
                if x.is_socket() and x.name != env["WAYLAND_DISPLAY"]
            ),
            None,
        )
        if not sock:
            continue
        appenv = dict(
            nenv,
            WAYLAND_DISPLAY=sock.name,
            AURORA_KWIN_SESSION="probe",
            WAYLAND_DEBUG="client",
        )
        result = subprocess.run(
            ["wayland-info"],
            env=appenv,
            capture_output=True,
            text=True,
            timeout=4,
            check=False,
        )
        print(
            name,
            "nested",
            result.returncode,
            [s.strip()[:115] for s in result.stdout.splitlines() if "width:" in s][:3],
            "".join(flags(result.stdout)),
        )
        if not result.returncode:
            track = files.enter_context(tempfile.TemporaryFile())  # noqa: SIM115 - managed by ExitStack
            app = subprocess.Popen(
                [str(aurora / "launch-aurora")],
                env=appenv,
                stdout=track,
                stderr=subprocess.STDOUT,
            )
            time.sleep(1.65)
            raw = os.pread(track.fileno(), 1000000, 0).decode(errors="replace")
            summary = metrics(raw)
            print("ui", app.poll(), summary)
            ok = (
                app.poll() is None
                and summary["native"]
                and summary["full_size_dmabuf"]
                and summary["full_size_frame_callbacks"] >= 2
            )
            if app.poll() is None:
                app.terminate()
                app.wait(3)
        break
    else:
        print("timeout")
    status = os.pread(innerlog.fileno(), 2000000, 0)
    print("EGL_BAD_SURFACE", status.count(b"BAD_SURFACE"))
    if p.poll() is None:
        p.terminate()
    outer.terminate()
    if not ok:
        raise SystemExit(1)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument(
        "name",
        choices=[
            "kwin",
            "sway",
            "sway-vk",
            "cage",
            "cage-vk",
            "weston",
            "weston-vk",
            "wayfire",
            "niri",
            "cosmic",
        ],
    )
    parser.add_argument("test", choices=["ui", "present", "nested", "session"])
    parser.add_argument(
        "--stop", choices=["supervisor", "client", "compositor"], default="supervisor"
    )
    parser.add_argument("--hz", type=int, choices=[60, 120], default=60)
    parser.add_argument("--rotate", action="store_true")
    parser.add_argument("--pre-rotate", action="store_true")
    parser.add_argument("--idle", type=int, choices=[0, 30, 60, 120, 300], default=0)
    parser.add_argument("--game", action="store_true")
    parser.add_argument("--menu", action="store_true")
    parser.add_argument("--screens", action="store_true")
    parser.add_argument(
        "--lab", choices=["stock", "enabled", "disabled"], default="stock"
    )
    args = parser.parse_args()
    if args.idle and (args.test != "session" or args.game or args.menu or args.screens):
        parser.error("Select an idle session without interaction")
    if args.lab != "stock" and not args.name.startswith("sway"):
        parser.error("Private rotation builds apply to Sway only")
    if args.test == "session" and args.name not in ("kwin", "sway", "sway-vk"):
        parser.error("Session test requires Sway or KWin")
    if args.name == "kwin" and (args.stop != "supervisor" or args.screens):
        parser.error("KWin tests use client termination and do not use grim")
    if args.screens and not args.menu:
        parser.error("Screens are only captured from an isolated menu test")
    if args.test != "session" and (args.stop != "supervisor" or args.game or args.menu):
        parser.error("Stop and game overrides apply to session tests only")
    if args.test != "present" and (
        args.test != "session" and (args.hz != 60 or args.rotate) or args.pre_rotate
    ):
        parser.error("Invalid display overrides for this test")
    if args.pre_rotate and not args.rotate:
        parser.error("Pre-rotation requires --rotate")
    if (args.test == "nested") != (args.name in ("niri", "cosmic")):
        parser.error("Use nested with niri or cosmic only")
    if args.rotate and not args.name.startswith(("sway", "weston", "kwin")):
        parser.error("Virtual rotation requires Sway, Weston or KWin")
    if Path(__file__) != Path("/matrix.py"):
        sys.exit(outer(args))
    probe = runpy.run_path("/probe.py")
    probe["check_isolation"]()
    metrics = probe["metrics"]
    with ExitStack() as files:
        if args.test == "session":
            sys.exit(runpy.run_path("/session.py")["run"](args, probe))
        if args.pre_rotate:
            os.environ["AURORA_PROBE_PRE_ROTATE"] = "1"
        if args.test == "ui":
            show(args.name)
        elif args.test == "nested":
            nested(args.name)
        else:
            run_micro(args.name, args.hz, args.hz * 3, args.hz // 2, args.rotate)
