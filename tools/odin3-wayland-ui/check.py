#!/usr/bin/python3
"""Check the real release window and its disposable game layer inside CI."""
import contextlib
import hashlib
import json
import os
from pathlib import Path
import re
import socket
import io
import subprocess
import sys
import tempfile
import time

from PIL import Image

RUN = Path("/tmp/run")
OUT = Path("/evidence")
APP = Path("/app/Aurora-Linux-aarch64")
PORT = RUN / "aurora-menu-probe"
SERVER = Path("/tmp/sway.conf")
IME = ("open word commit first next prev return choice erase edit short cancel phrase "
       "enter hide reopen switching english cyrillic chinese done").split()
LANGUAGES = ("fav hidden overlay open default en ja zh selected tw ko fr ru es de nl sp "
             "pl tr br it pt ar uk info").split()
SHOTS = {"launcher", "guide", "system", "decky", "performance", "library",
         "ime-word", "ime-next", "ime-phrase", "lang-selected", "lang-info"}
ROUTES = {
    "quick": [("guide", "guide"), ("quick", "system"), ("prev", "decky"), ("quick", "closed")],
    "menu": [("guide", "guide"), ("home", "home"), ("next", "library"),
             ("quick", "system"), ("next", "performance"), ("back", "library"), ("guide", "closed")],
    "tabs": [("guide", "guide"), ("home", "home"), ("next", "library"),
             ("prev", "home"), ("back", "closed")],
    "pinyin": [("guide", "guide"), ("home", "home"), ("next", "library"),
               *(("ime", "ime-" + label) for label in IME), ("guide", "closed")],
    "languages": [("guide", "guide"), ("home", "home"),
                  *(("lang", "lang-" + label) for label in LANGUAGES),
                  ("back", "lang-saved"), ("lang", "lang-selected"), ("lang-up", "lang-ja"),
                  ("lang-up", "lang-en"), ("lang-up", "lang-clear"), ("lang", "lang-default"),
                  ("back", "lang-open"), ("back", "home"), ("back", "closed")],
}


def require(value, message):
    if not value:
        raise RuntimeError(message)


def png(image):
    require(1024 < len(image) <= 16 * 1024 * 1024, "invalid screenshot length")
    try:
        with Image.open(io.BytesIO(image), formats=["PNG"]) as picture:
            require(picture.size in {(1280, 720), (1920, 1080)}, "invalid screen size")
            picture.verify()
        with Image.open(io.BytesIO(image), formats=["PNG"]) as picture:
            # A valid header or different timestamps on an empty surface
            # cannot demonstrate that the compositor showed any UI.
            picture.load()
            gray = picture.convert("L")
            dark, light = gray.getextrema()
            require(light - dark >= 32 and sum(n > 0 for n in gray.histogram()) >= 12,
                    "blank screenshot")
            return picture.size
    except (OSError, SyntaxError, ValueError, Image.DecompressionBombError):
        raise RuntimeError("broken PNG") from None


def record(label, env, output, size):
    if label not in SHOTS or label in output:
        return
    time.sleep(0.65)
    frame = subprocess.run(["grim", "-o", "HEADLESS-1", "-"], timeout=12,
                           env=env, capture_output=True, check=True).stdout
    require(png(frame) == size, "invalid screenshot resolution")
    checksum = hashlib.sha256(frame).hexdigest()
    require(checksum not in output.values(), "identical screens")
    with (OUT / (label + ".png")).open("xb") as f:
        f.write(frame)
    output[label] = checksum


def wait(condition, timeout, *processes):
    until = time.monotonic() + timeout
    while time.monotonic() < until:
        require(all(p.poll() is None for p in processes), "application stopped")
        if condition():
            return
        time.sleep(0.03)
    raise RuntimeError("transition did not arrive")


@contextlib.contextmanager
def start(command, env, log):
    with subprocess.Popen(command, env=env, stdin=subprocess.DEVNULL,
                          stdout=log, stderr=subprocess.STDOUT) as proc:
        try:
            yield proc
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(4)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()


def read(log):
    return os.pread(log.fileno(), 8 * 1024 * 1024, 0)


def stages(log):
    known = {label.encode("ascii") for steps in ROUTES.values() for _, label in steps}
    known.update((b"ime-moving", b"page"))
    return [label for label in re.findall(rb"^aurora-layer-probe: ([a-z-]+)\r?\n", read(log), re.M)
            if label in known]


# Drawing a page emits "probe" before it is submitted. Require the matching
# wp_presentation event, or the two worker teardown markers on close.
EVENT = re.compile(rb"^aurora-layer-(ui|present|release): ([a-z-]+) ([0-9]{1,20})\r?\n", re.M)


def confirmed(raw, label, since):
    target = label.encode("ascii")
    expected = [(b"ui", target)]
    if target == b"closed":
        expected.extend([(b"release", b"unmap"), (b"release", b"destroy")])
    else:
        expected.append((b"present", target))
    for kind, stage, stamp in EVENT.findall(raw):
        when = int(stamp)
        if when >= since and (kind, stage) == expected[0]:
            since = when
            expected.pop(0)
            if not expected:
                return True
    return False


def hints(log):
    raw = read(log).lower()
    # No raw process, display or Wayland data in the build log.
    return [tag for tag, term in {
        "renderer": b"renderer", "wayland": b"wayland", "wlroots": b"wlroots",
        "permission": b"permission denied", "timeout": b"timed out", "panic": b"panicked at",
        "egl": b"egl", "vulkan": b"vulkan", "libraries": b"shared librar",
        "socket": b"socket", "config": b"error on line", "font": b"font",
        "protocol": b"protocol error", "layer-problem": b"aurora-layer:",
        "invalid-ime": b"ime-failed", "missing-path": b"no such file",
    }.items() if term in raw]


def trial(size, info, server_log, log):
    require(os.geteuid() == os.getuid() == 12121 and os.uname().machine == "aarch64"
            and Path("/.dockerenv").is_file() and Path.cwd() == Path("/app")
            and not Path("/dev/input").exists() and not Path("/dev/dri").exists()
            and not Path("/run/dbus/system_bus_socket").exists()
            and {p.name for p in Path("/sys/class/net").iterdir()} == {"lo"}, "fixture boundary")
    RUN.mkdir(mode=0o700)
    Path("/tmp/home").mkdir(mode=0o700)
    SERVER.write_text("xwayland disable\nswaybg_command -\ndefault_border none\n"
                      f"output HEADLESS-1 mode {size[0]}x{size[1]}@60Hz scale 1\n")
    env = dict(PATH="/usr/bin:/bin", HOME="/tmp/home", XDG_RUNTIME_DIR=str(RUN),
               LANG="C.UTF-8", XDG_SESSION_TYPE="wayland", LIBGL_ALWAYS_SOFTWARE="1",
               WLR_BACKENDS="headless", WLR_HEADLESS_OUTPUTS="1", WLR_RENDERER="pixman",
               WLR_LIBINPUT_NO_DEVICES="1", XKB_DEFAULT_LAYOUT="us")
    info["stage"] = "sway"
    with start(["/usr/bin/sway", "-c", str(SERVER)], env, server_log) as compositor:
        def displays():
            return [p.name for p in RUN.glob("wayland-*") if p.is_socket()]
        wait(lambda: len(displays()) == 1, 15, compositor)
        env.update(WAYLAND_DISPLAY=displays()[0], AURORA_WAYLAND_SESSION="probe",
                   AURORA_ISOLATED_PROBE="1", AURORA_MENU_PROBE="1",
                   AURORA_PINYIN_FIXTURE="1", AURORA_LANGUAGE_FIXTURE="1")
        info["stage"] = "wayland"
        with start([str(APP / "launch-aurora")], env, log) as app:
            wait(lambda: b"Aurora: native Wayland viewport confirmed" in read(log), 25, app, compositor)
            info["native_wayland"] = True
            info["stage"] = "ready"
            wait(PORT.is_socket, 10, app, compositor)
            time.sleep(1.5)
            record("launcher", env, info["screens"], size)
            with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as pad:
                pad.settimeout(3)
                pad.connect(str(PORT))
                for route, steps in ROUTES.items():
                    for key, target in steps:
                        info["stage"] = route + "/" + target
                        cursor = os.fstat(log.fileno()).st_size
                        since = time.monotonic_ns()
                        pad.send(key.encode("ascii"))
                        wait(lambda: confirmed(os.pread(log.fileno(), 2**18, cursor), target, since),
                             18, app, compositor)
                        info["steps"] += 1
                        info["released" if target == "closed" else "presented"] += 1
                        record(target, env, info["screens"], size)
                        time.sleep(0.36 if target == "closed" else 0.12)
                    print("Completed", route, len(steps), flush=True)
            require(app.poll() is None and compositor.poll() is None, "ended before completion")
            require(set(info["screens"]) == SHOTS, "incomplete screens")
            info.update(stage="complete", ok=True)


def main():
    size = {"1080": (1920,1080), "720": (1280,720)}.get(sys.argv[1] if len(sys.argv) == 2 else "")
    if not size:
        return 2
    info = dict(mode="headless-sway", size=list(size), ok=False, screens={}, steps=0,
                presented=0, released=0, stage="boundary")
    with tempfile.TemporaryFile() as server, tempfile.TemporaryFile() as app:
        try:
            trial(size, info, server, app)
        except (OSError, RuntimeError, subprocess.SubprocessError) as e:
            info["error"] = str(e) if type(e) is RuntimeError else type(e).__name__
            info["events"] = {kind: len(re.findall(rb"^aurora-layer-" + kind.encode("ascii")
                                                  + rb": [a-z-]+ [0-9]+\r?\n", read(app), re.M))
                              for kind in ("ui", "present", "release")}
            info["app_hints"], info["compositor_hints"] = hints(app), hints(server)
            info["labels"] = [v.decode("ascii") for v in stages(app)[-5:]]
    print(json.dumps(info, sort_keys=True))
    (OUT / "result.json").write_text(json.dumps(info, indent=2, sort_keys=True))
    return 0 if info["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
