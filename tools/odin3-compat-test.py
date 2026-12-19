#!/usr/bin/env python3
"""Exercise an original graphics sample on a render node in a private session.
No real game, account, inputs, writable host libraries, prefix, KMS or network.
"""

import argparse
import contextlib
import json
import os
import re
import runpy
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path

RUNTIME = Path("/tmp/run")
APP = Path("/app")
SWAY = APP / "sway"
BIN = APP / "samples"
TOOL = Path("/tmp/tool")


def require(v, why):
    if not v:
        raise RuntimeError(why)


def outer(args):
    ops = runpy.run_path(str(Path(__file__).with_name("odin3-wayland-probe.py")))
    root = args.root.resolve(strict=True)
    cmd = ops["isolation"]()
    # FEX on ARM64EC needs CPU capability and topology data even when the
    # application has no access to a seat or system bus.
    cpu = "/sys/devices/system/cpu"
    cmd += ["--ro-bind", cpu, cpu]
    exe = "odin3-sample" if args.runtime == "fex" else "odin3-sample.exe"
    files = [
        (root / exe, BIN / exe),
        (root / "Aurora/libexec/sway", SWAY),
        (Path(__file__).resolve(), APP / "run.py"),
    ]
    if args.focus_probe:
        for name in ("odin3-present", "odin3-focus-probe"):
            files.append((root / name, APP / name))
    if args.runtime != "fex":
        require(args.tool is not None, "pass an ARM64 Proton package")
        tool = args.tool.resolve(strict=True)
        require(
            (tool / "files/bin-arm64/wine").is_file() and (tool / "proton").is_file(),
            "invalid ARM64 tool",
        )
        # Expose only the tool, never its library root, game prefix or user configuration.
        files.append((tool, APP / "source"))
    for source, dest in files:
        require(source.resolve(strict=True) == source, "unexpected symlink")
        cmd += ["--ro-bind", str(source), str(dest)]
    env = {
        "HOME": "/tmp/home",
        "XDG_RUNTIME_DIR": str(RUNTIME),
        "XDG_CONFIG_HOME": "/tmp/home/.config",
        "USER": "probe",
        "LC_ALL": "C.UTF-8",
        "PATH": "/usr/bin:/bin",
        "XDG_SESSION_TYPE": "wayland",
        "AURORA_ISOLATED_PROBE": "1",
        "DISABLE_LSFG_SGSR": "1",
        "VK_DRIVER_FILES": "/usr/share/vulkan/icd.d/freedreno_icd.aarch64.json",
        "PYTHONDONTWRITEBYTECODE": "1",
        "QT_QPA_PLATFORM": "wayland",
    }
    for k, v in env.items():
        cmd += ["--setenv", k, v]
    bootstrap = """set -eu
umask 077
mkdir -p /tmp/run /tmp/home/.config /tmp/work /tmp/client /tmp/compatdata/900000001 /var/tmp /var/lib/dbus /tmp/.X11-unix
chmod 1777 /tmp/.X11-unix
dbus-uuidgen --ensure=/etc/machine-id
echo "probe:x:$(id -u):$(id -g)::/tmp/home:/bin/sh" > /etc/passwd
echo "probe:x:$(id -g):" > /etc/group
cd /tmp/work
exec dbus-run-session -- /usr/bin/python3 /app/run.py /app --inside "$@"
"""
    cmd += ["/bin/sh", "-c", bootstrap, "sandbox", args.runtime, args.display]
    if args.vulkan:
        cmd += ["--vulkan"]
    if args.debug:
        cmd += ["--debug"]
    if args.focus_probe:
        cmd += ["--focus-probe"]
        if args.no_correction:
            cmd += ["--no-correction"]
    elif args.focus_audit:
        cmd += ["--focus-audit"]
    if args.no_xalia:
        cmd += ["--no-xalia"]
    if args.coexist:
        cmd += ["--coexist"]
    if args.fex_override:
        cmd += ["--fex-override", args.fex_override]
    return subprocess.run(cmd, timeout=55, check=False).returncode


def views(tree):
    if tree.get("pid"):
        yield tree
    for k in ("nodes", "floating_nodes"):
        for v in tree.get(k, []):
            yield from views(v)


class FocusAudit:
    """Capture only anonymous facts about the disposable sample's views."""

    def __init__(self):
        self.windows = {}
        self.pids = {}
        self.changes = []

    @staticmethod
    def category(s):
        value = (s or "").lower()
        if value in {
            "conhost.exe",
            "wineconsole.exe",
            "consolewindowclass",
            "wineconsole",
            "explorer.exe",
            "odin3-sample",
            "odin3-sample.ex",
            "odin3-sample.exe",
            "wine",
            "wine64",
            "steam_proton",
        }:
            return value
        return "other" if value else ""

    def record(self, windows):
        if len(self.changes) >= 32 or len(windows) > 16:
            return
        current = []
        for v in windows:
            pid = v["pid"]
            props = v.get("window_properties") or {}
            try:
                comm = Path("/proc", str(int(pid)), "comm").read_text().strip()
            except (OSError, ValueError):
                comm = ""
            natural = v.get("geometry", {})
            rect = v.get("rect", {})
            kind = props.get("window_type")
            current.append(
                {
                    "n": self.windows.setdefault(v["id"], len(self.windows) + 1),
                    "p": self.pids.setdefault(pid, len(self.pids) + 1),
                    "process": self.category(comm),
                    "ids": [
                        self.category(s)
                        for s in (
                            v.get("app_id"),
                            props.get("class"),
                            props.get("instance"),
                        )
                    ],
                    "type": kind if kind in ("normal", "dialog", None) else "other",
                    "peer": bool(
                        props.get("transient_for") or props.get("window_role")
                    ),
                    "floating": v["type"] == "floating_con",
                    "natural": [natural.get("width"), natural.get("height")],
                    "size": [rect.get("width"), rect.get("height")],
                    "focused": v["focused"],
                    "fullscreen": bool(v["fullscreen_mode"]),
                    "visible": v.get("visible"),
                    "sample": (v.get("name") or "").startswith(
                        ("Odin D3D11", "Odin SDL", "d3d11 presented=")
                    ),
                }
            )
        if current and (not self.changes or current != self.changes[-1]):
            self.changes.append(current)


D3D_TITLE = re.compile(r"d3d11 presented=([0-9]+) feature=[0-9a-f]+ wayland=[01] x11=[01]")


def d3d_evidence(stdout, titles, post_exit_views):
    """Only report observations: missing guest stdout cannot locate a crash."""
    lines = set(stdout.splitlines())
    via_title_or_line = any(
        m and m[1] == "180" for m in (D3D_TITLE.fullmatch(v) for v in lines | titles)
    )
    return {
        "presented_180": "observed" if via_title_or_line or "odin-stage: presented-180" in lines else "unknown",
        "after_release": "observed" if "odin-stage: released" in lines else "unknown",
        "after_destroy_window": "observed" if "odin-stage: destroyed" in lines else "unknown",
        # Count only identified sample windows; Wine helpers and the focus
        # fixture are not evidence that the sample's own window lingered.
        "sample_windows_after_exit": None if post_exit_views is None else sum(
            v.get("name") == "Odin D3D11" or bool(D3D_TITLE.fullmatch(v.get("name") or ""))
            for v in post_exit_views
        ),
    }


def inspect(sway, completed=None, extra=None, audit=None):
    require(sway.poll() is None, "compositor exited")
    p = subprocess.run(
        [SWAY / "swaymsg", "-r", "-t", "get_tree"],
        timeout=2,
        capture_output=True,
        check=True,
    )
    windows = list(views(json.loads(p.stdout)))
    if audit is not None:
        audit.record(windows)
    if completed is None:
        return windows
    for v in windows:
        title = v.get("name") or ""
        if extra is not None and not title.startswith(
            ("Odin D3D11", "Odin SDL", "d3d11 presented=")
        ):
            extra.add(
                (
                    title[:54],
                    (v.get("window_properties") or {}).get("class") or "",
                    v["shell"],
                    v["rect"]["width"],
                    v["rect"]["height"],
                    v["focused"],
                )
            )
        if D3D_TITLE.fullmatch(title):
            completed.add(title)
    return [
        (
            v["shell"],
            v["rect"]["width"],
            v["rect"]["height"],
            bool(v["fullscreen_mode"]),
            v["focused"],
        )
        for v in windows
        if (v.get("name") or "").startswith(
            ("Odin D3D11", "Odin SDL", "d3d11 presented=")
        )
    ]


def environment(args):
    env = os.environ.copy()
    wayland = args.display == "wayland"
    if args.runtime == "fex":
        if args.fex_override:
            override = {k: 0 for k in args.fex_override.split(",")}
            profile = Path("/tmp/fex-wayland.json")
            env["FEX_APP_CONFIG"] = str(profile)
            profile.write_text(json.dumps({"ThunksDB": override}))
        # Exercise the kernel's regular ELF route. No implicit x86 runtime
        # wrapper, no Steam or game-specific library files in the namespace.
        env.update(
            SDL_VIDEODRIVER=args.display,
            SDL_VIDEO_DRIVER=args.display,
            SDL_AUDIODRIVER="dummy",
        )
        return [BIN / "odin3-sample"], env
    env.update(
        STEAM_COMPAT_CLIENT_INSTALL_PATH="/tmp/client",
        STEAM_COMPAT_INSTALL_PATH=str(BIN),
        STEAM_COMPAT_DATA_PATH="/tmp/compatdata/900000001",
        STEAM_COMPAT_LIBRARY_PATHS="/tmp",
        PROTON_USE_ARM64="1",
        DISABLE_WINE_WAYLAND_STEAM_OVERLAY_LAYER="1",
        PROTON_DISABLE_NVAPI="1",
        PROTON_ENABLE_WAYLAND="1" if wayland else "0",
        WINEDLLOVERRIDES="winemenubuilder.exe=d",
        DXVK_LOG_LEVEL="info",
        DXVK_LOG_PATH="none",
        WINEDEBUG="-all,err+all,+loaddll,+seh" if args.debug else "-all,err+all",
    )
    # The distribution lock needs to be writable. Use our own tmpfs
    # directory, with read-only links for all heavy runtime components.
    TOOL.mkdir(mode=0o700)
    for component in (APP / "source").iterdir():
        if component.name == "dist.lock":
            continue
        if component.name == "proton":
            shutil.copy2(component, TOOL / "proton")
        else:
            (TOOL / component.name).symlink_to(component)
    if not args.coexist:
        env["PROTON_NO_STEAMINPUT"] = "1"
    if args.no_xalia:
        env["PROTON_USE_XALIA"] = "0"
    if args.runtime == "proton":
        return [TOOL / "proton", "waitforexitandrun", BIN / "odin3-sample.exe"], env
    env.update(
        WINEPREFIX="/tmp/compatdata/900000001",
        WINE_GRAPHICS_DRIVER=args.display,
        WINESERVER=str(TOOL / "files/bin-arm64/wineserver"),
        FEX_APP_CONFIG_LOCATION=str(TOOL / "files/share/fex-emu") + "/",
    )
    return [TOOL / "files/bin-arm64/wine", BIN / "odin3-sample.exe"], env


def stop(child):
    if child.poll() is None:
        child.terminate()
        try:
            child.wait(timeout=1.5)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait(timeout=2)


def inventory():
    items = set()
    for path in Path("/proc").glob("[0-9]*/comm"):
        try:
            name = path.read_text().strip()
            items.add(name)
        except OSError:
            pass
    require(
        not items.intersection(
            {"steam", "steamwebhelper", "steamhost", "gamescope", "gamescope-wl"}
        ),
        "unexpected host process",
    )
    return items


def ready(sway, args):
    until = time.monotonic() + 6
    while time.monotonic() < until:
        require(sway.poll() is None, "no isolated Sway")
        if (RUNTIME / "ready").exists():
            break
        time.sleep(0.03)
    way, x, ipc = (RUNTIME / "ready").read_text().splitlines()
    require(
        re.fullmatch(r"wayland-\d+", way) and Path(ipc).parent == RUNTIME,
        "bad display address",
    )
    for sock in (RUNTIME / way, Path(ipc)):
        with socket.socket(socket.AF_UNIX) as s:
            s.settimeout(0.6)
            s.connect(str(sock))
            pid, uid, _ = struct.unpack(
                "3i", s.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12)
            )
            require(pid == sway.pid and uid == os.getuid(), "wrong display owner")
    os.environ.update(WAYLAND_DISPLAY=way, SWAYSOCK=ipc)
    if args.display == "x11" or args.coexist:
        require(re.fullmatch(r":\d+", x), "missing private Xwayland")
        os.environ["DISPLAY"] = x
        subprocess.run(
            ["/usr/bin/xdpyinfo", "-display", x],
            timeout=4,
            capture_output=True,
            check=True,
        )
    else:
        require(not x and "DISPLAY" not in os.environ, "unexpected X socket")


def read(log):
    return os.pread(log.fileno(), 1024 * 1024, 0).decode("utf8", "replace")


def start_policy(resources, sway, log, args):
    """Use one real game-sized Wayland launcher surface in both test arms."""

    def spawn(command, **env):
        child = subprocess.Popen(
            command,
            env=dict(os.environ, **env),
            stdin=subprocess.DEVNULL,
            stdout=log,
            stderr=log,
        )
        resources.callback(stop, child)
        return child

    def wait(child, ready):
        until = time.monotonic() + 4
        while child.poll() is None and time.monotonic() < until:
            if ready():
                return
            time.sleep(0.04)
        raise RuntimeError("private focus fixture did not start: " + read(log)[-440:])

    launcher = spawn([APP / "odin3-present", "120", "8", "4"], AURORA_PROBE_HOLD="1")
    wait(launcher, lambda: '"stationary":true' in read(log))
    monitor = spawn(
        [
            APP / "odin3-focus-probe",
            "--ignored",
            "--exact",
            "private_focus",
            "--nocapture",
        ],
        TEST_SWAY_PID=str(sway.pid),
        TEST_LAUNCHER_PID=str(launcher.pid),
        TEST_CONTROL=str(int(args.no_correction)),
    )
    wait(monitor, lambda: (RUNTIME / "focus-listening").is_file())
    return launcher, monitor


def returned(windows, launcher):
    return (
        len(windows) == 1
        and windows[0].get("pid") == launcher.pid
        and windows[0].get("app_id") == "org.aurora.Odin3Present"
        and windows[0].get("shell") == "xdg_shell"
        and windows[0].get("focused")
        and windows[0].get("fullscreen_mode") == 1
    )


def inside(args):
    require(
        os.geteuid() != 0
        and Path.home() == Path("/tmp/home")
        and os.environ.get("AURORA_ISOLATED_PROBE") == "1"
        and os.environ.get("XDG_RUNTIME_DIR") == str(RUNTIME)
        and not Path("/dev/input").exists()
        and not Path("/run/dbus/system_bus_socket").exists()
        and not list(Path("/dev/dri").glob("card*"))
        and not list(Path("/tmp/compatdata/900000001").iterdir())
        and not list(Path("/tmp/client").iterdir()),
        "requires clean sandbox",
    )
    config = RUNTIME / "sway.conf"
    config.write_text(
        "xwayland "
        + ("disable" if args.display == "wayland" and not args.coexist else "enable")
        + "\nswaybg_command -\ndefault_border none\nfor_window [tiling] fullscreen enable\noutput HEADLESS-1 mode 1080x1920@120Hz transform 90 scale 1\n"
        + r"""exec /bin/sh /tmp/run/announce
"""
    )
    (
        RUNTIME / "announce"
    ).write_text("""printf '%s\\n' "$WAYLAND_DISPLAY" "$DISPLAY" "$SWAYSOCK" > /tmp/run/ready.tmp
mv /tmp/run/ready.tmp /tmp/run/ready
""")
    env = dict(
        os.environ,
        WLR_BACKENDS="headless",
        WLR_HEADLESS_OUTPUTS="1",
        WLR_RENDER_DRM_DEVICE="/dev/dri/renderD128",
        WLR_RENDERER="vulkan" if args.vulkan else "gles2",
    )
    info = {
        "runtime": args.runtime,
        "display": args.display,
        "coexist": args.coexist,
        "renderer": env["WLR_RENDERER"],
    }
    with (
        tempfile.TemporaryFile() as compositor,
        tempfile.TemporaryFile() as out,
        tempfile.TemporaryFile() as err,
        tempfile.TemporaryFile() as policy_log,
        contextlib.ExitStack() as resources,
    ):
        sway = subprocess.Popen(
            [SWAY / "sway", "-c", config], stdout=compositor, stderr=compositor, env=env
        )
        try:
            ready(sway, args)
            if args.focus_probe:
                launcher, monitor = start_policy(resources, sway, policy_log, args)
                require(
                    returned(inspect(sway), launcher), "no foreground fixture launcher"
                )
            cmd, guest = environment(args)
            t0 = time.monotonic()
            child = subprocess.Popen(
                cmd, env=guest, stdin=subprocess.DEVNULL, stdout=out, stderr=err
            )
            seen = set()
            completed = set()
            audit = FocusAudit() if args.focus_audit else None
            extra = set()
            procs = set()
            count = 0
            streak = 0
            losses = 0
            expected = "xdg_shell" if args.display == "wayland" else "xwayland"
            try:
                while child.poll() is None and time.monotonic() - t0 < 32:
                    names = inventory()
                    procs.update(names)
                    current = inspect(sway, completed, None if audit else extra, audit)
                    if current:
                        info.setdefault(
                            "first_window_s", round(time.monotonic() - t0, 3)
                        )
                        seen.update(current)
                        if current == [(expected, 1920, 1080, True, True)]:
                            streak += 1
                        else:
                            if streak >= 3:
                                losses += 1
                            streak = 0
                        count += 1
                    time.sleep(0.12)
                info.update(
                    code=child.poll(),
                    run_s=round(time.monotonic() - t0, 3),
                    windows=sorted(seen),
                    samples=count,
                    focus_streak=streak,
                    focus_losses=losses,
                )
            finally:
                stop(child)
            time.sleep(0.26)
            if args.runtime != "fex":
                # The finally block may have killed a timed-out child. Its
                # cleanup cannot serve as evidence of a natural guest exit.
                post_exit_views = inspect(sway) if info["code"] is not None else None
                # Older wrappers relay the old completion line to stderr.
                # Accept only its fixed grammar there, not arbitrary stage text.
                legacy = {line for line in read(err).splitlines() if D3D_TITLE.fullmatch(line)}
                info["d3d_teardown"] = d3d_evidence(read(out), completed | legacy, post_exit_views)
            if args.focus_probe:
                require(monitor.poll() is None, "focus observer ended early")
                info["returned"] = returned(inspect(sway), launcher)
                info["corrections"] = read(policy_log).count("focus probe correction")
                info["policy"] = "control" if args.no_correction else "test"
                stop(monitor)
                stop(launcher)
                time.sleep(0.14)
            info["remaining"] = len(inspect(sway))
            if audit:
                info["focus_changes"] = audit.changes
            else:
                info["other_views"] = sorted(extra)[:10]
            info["subprocesses"] = sorted(
                procs.intersection(
                    {
                        "Xwayland",
                        "FEXServer",
                        "FEX",
                        "wineserver",
                        "wineboot.exe",
                        "wineserver64",
                        "wine",
                        "odin3-sample",
                        "odin3-sample.ex",
                        "explorer.exe",
                    }
                )
            )
            info["sample"] = [
                line[:155]
                for line in sorted(
                    set(read(out).splitlines() + read(err).splitlines()) | completed
                )
                if line.startswith(("sdl ", "d3d11 ", "error ", "missing "))
            ]
            info["ok"] = bool(
                info["code"] == 0
                and info["remaining"] == 0
                and streak >= 3
                and losses == 0
                and (
                    not args.focus_probe
                    or (info["returned"] and info["corrections"] <= 1)
                )
                and (
                    "sdl submitted=180" in info["sample"] if args.runtime == "fex"
                    else (
                        info["d3d_teardown"]["presented_180"] == "observed"
                        and info["d3d_teardown"]["sample_windows_after_exit"] == 0
                    )
                )
                and (args.display == "x11" or args.coexist or "Xwayland" not in procs)
                and (
                    any("Adreno" in x for x in info["sample"])
                    or "turnip" in read(err).lower()
                )
                and "llvmpipe" not in read(err).lower()
            )
            raw = read(err)
            info["signals"] = {
                k: raw.lower().count(k)
                for k in ("dxvk", "turnip", "llvmpipe", "adreno", "failed", "error")
                if k in raw.lower()
            }
            info["graphics_warnings"] = {
                term: raw.lower().count(term)
                for term in (
                    "windows_bt2100",
                    "windows_scrgb",
                    "text_input_manager",
                    "icon_manager",
                    "device lost",
                    "failed to present",
                    "failed to create a swapchain",
                )
                if term in raw.lower()
            }
            if args.debug:
                info["runtime_trace"] = [
                    s[:158]
                    for s in raw.splitlines()
                    if "0024:" in s
                    and any(
                        k in s
                        for k in (
                            "loaddll",
                            "c000001d",
                            "Unhandled",
                            "file not found",
                            "starting",
                            "exception code",
                        )
                    )
                ][-11:]
            if not info["ok"] and not audit:
                info["diagnostic"] = [
                    s[:160] for s in (read(out) + "\n" + raw).splitlines() if s
                ][-10:]
        finally:
            resources.close()
            stop(sway)
            if "ok" not in info:
                print(read(compositor)[-500:], file=sys.stderr)
    print(json.dumps(info), flush=True)
    return 0 if info["ok"] else 1


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("root", type=Path)
    p.add_argument("runtime", choices=("fex", "proton", "wine"))
    p.add_argument("display", choices=("x11", "wayland"))
    p.add_argument("--tool", type=Path)
    p.add_argument("--vulkan", action="store_true")
    p.add_argument("--fex-override", choices=("drm", "drm,GL", "drm,GL,Vulkan"))
    p.add_argument("--inside", action="store_true")
    logging = p.add_mutually_exclusive_group()
    logging.add_argument("--debug", action="store_true")
    logging.add_argument(
        "--focus-audit",
        action="store_true",
        help="summarize private sample views without recording titles, paths or IDs",
    )
    logging.add_argument(
        "--focus-probe",
        action="store_true",
        help="check the test-only Rust focus observer and a synthetic fullscreen launcher",
    )
    p.add_argument(
        "--no-correction",
        action="store_true",
        help="same launch and observer with automatic game correction disabled",
    )
    p.add_argument("--no-xalia", action="store_true")
    p.add_argument(
        "--coexist",
        action="store_true",
        help="expose private X11 and Wayland sockets together, with the runtime input defaults",
    )
    args = p.parse_args()
    if args.no_correction and not args.focus_probe:
        p.error("--no-correction requires --focus-probe")
    args.focus_audit |= args.focus_probe
    return inside(args) if args.inside else outer(args)


if __name__ == "__main__":
    sys.exit(main())
