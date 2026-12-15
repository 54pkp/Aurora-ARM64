#!/usr/bin/python3
"""Check the real release window and its disposable game layer inside CI."""
import contextlib
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import socket
import stat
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
    known.update((b"ime-moving", b"ime-failed", b"lang-options", b"page"))
    return [label for label in re.findall(rb"^aurora-layer-probe: ([a-z-]+)\r?\n", read(log), re.M)
            if label in known]


# Drawing a page emits "probe" before it is submitted. Require the matching
# wp_presentation event, or the two worker teardown markers on close.
EVENT = re.compile(rb"^aurora-layer-(ui|present|release): ([a-z-]+) ([0-9]{1,20})\r?\n", re.M)


def confirmed(raw, label, since, *, until=None):
    # Read one byte past the shared step limit so a truncated prefix can
    # neither pass as complete nor spin until a misleading focus timeout.
    require(len(raw) <= 2**18, "step log limit")
    target = label.encode("ascii")
    expected = [(b"ui", target)]
    if target == b"closed":
        expected.extend([(b"release", b"unmap"), (b"release", b"destroy")])
    else:
        expected.append((b"present", target))
    at, index = since, 0
    for kind, stage, stamp in EVENT.findall(raw):
        when = int(stamp)
        if until is not None and when > until:
            raise RuntimeError("future menu evidence")
        if (when >= since and kind == b"ui" and stage == b"ime-failed"
                and target.startswith(b"ime-")):
            # Trial::before_frame has no further input budget.
            raise RuntimeError("IME input budget exhausted")
        if when < at:
            continue
        if kind == b"ui":
            # A new page supersedes the pending UI. A late presentation of
            # the previous page cannot complete this step.
            at, index = when, int(stage == target)
        elif 0 < index < len(expected) and (kind, stage) == expected[index]:
            at, index = when, index + 1
    # Read the whole snapshot. If focus already moved on after a valid
    # presentation, the next scripted action would target the wrong page.
    return index == len(expected)


def hint_labels(raw):
    raw = raw.lower()
    # No raw process, display or Wayland data in the build log.
    return [tag for tag, term in {
        "renderer": b"renderer", "wayland": b"wayland", "wlroots": b"wlroots",
        "permission": b"permission denied", "timeout": b"timed out", "panic": b"panicked at",
        "egl": b"egl", "vulkan": b"vulkan", "libraries": b"shared librar",
        "socket": b"socket", "config": b"error on line", "font": b"font",
        "protocol": b"protocol error", "layer-problem": b"aurora-layer:",
        "invalid-ime": b"ime-failed", "missing-path": b"no such file",
    }.items() if term in raw]


# The same synthetic markers as the scanout probe. Never report a marker,
# file name, path or snippet. Count a matching file or log only once.
SAMPLES = ("nihao", "youxiku", "你好游戏库", "你好实")
PATTERNS = {s.encode() for word in SAMPLES
            for s in (word, json.dumps(word, ensure_ascii=True)[1:-1])}
OVERLAP = max(map(len, PATTERNS)) - 1


def scan_private_stream(stream, counts):
    stream.seek(0)
    tail = b""
    found = False
    while block := stream.read(65536):
        counts["bytes"] += len(block)
        require(counts["bytes"] <= 512 * 1024**2, "privacy scan limit")
        data = tail + block.lower()
        found = found or any(marker in data for marker in PATTERNS)
        tail = data[-OVERLAP:]
    counts["matched_files"] += int(found)


def scan_private_tree(root, counts, depth=0):
    require(depth <= 32, "privacy scan limit")
    with os.scandir(root) as entries:
        for item in entries:
            counts["entries"] += 1
            require(counts["entries"] <= 16384, "privacy scan limit")
            before = item.stat(follow_symlinks=False)
            folder = stat.S_ISDIR(before.st_mode)
            if not folder and not stat.S_ISREG(before.st_mode):
                counts["skipped"] += 1
                continue
            require(before.st_dev == os.fstat(root).st_dev and (folder or before.st_nlink == 1),
                    "privacy boundary")
            flags = os.O_RDONLY | os.O_NOFOLLOW | (os.O_DIRECTORY if folder else os.O_NONBLOCK)
            child = os.open(item.name, flags, dir_fd=root)
            try:
                require(os.path.samestat(before, os.fstat(child)), "privacy boundary")
                if folder:
                    scan_private_tree(child, counts, depth + 1)
                else:
                    with os.fdopen(child, "rb", closefd=False) as stream:
                        scan_private_stream(stream, counts)
                    counts["profile_files"] += 1
            finally:
                os.close(child)


@contextlib.contextmanager
def audit_private_home(info, *logs):
    # Called after the disposable guest or Docker boundary check. Refuse a pre-existing HOME.
    # Retain its descriptor until both child processes have stopped.
    home = Path("/tmp/home")
    home.mkdir(mode=0o700)
    root = os.open(home, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        yield
    finally:
        try:
            counts = info["privacy"] = dict(entries=0, profile_files=0, log_files=0,
                                             bytes=0, matched_files=0, skipped=0)
            for stream in logs:
                scan_private_stream(stream, counts)
                counts["log_files"] += 1
            require(os.path.samestat(home.lstat(), os.fstat(root)), "privacy boundary")
            scan_private_tree(root, counts)
            require(counts["matched_files"] == 0, "keyboard privacy")
        finally:
            os.close(root)


def step_time(info, route, since):
    # Preserve ordinal position: lang-selected, lang-ja and lang-en occur
    # both before and after Back. A dict keyed by label would lose samples.
    elapsed = time.monotonic_ns() - since
    samples = info.setdefault("step_wait_ms", {}).setdefault(route, [])
    require(elapsed >= 0 and len(samples) < len(ROUTES[route]), "invalid step timing")
    samples.append(elapsed // 1_000_000)
    return elapsed


def route_time(info, route, elapsed_ns):
    # Sum input-to-confirmation waits, excluding screenshots and pacing.
    # Focus measures its entire independent fixture. Neither is input latency.
    require(route in ROUTES or route == "focus", "unknown route")
    times = info.setdefault("route_ms", {})
    require(route not in times and elapsed_ns >= 0, "invalid route timing")
    times[route] = elapsed_ns // 1_000_000


def exercise(info, log, app, compositor, capture, *, timeout=18, progress=None):
    """Replay identical synthetic input, require presentation or complete layer teardown."""
    with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as pad:
        pad.settimeout(3)
        pad.connect(str(PORT))
        for route, steps in ROUTES.items():
            elapsed = 0
            for key, target in steps:
                info["stage"] = route + "/" + target
                cursor = os.fstat(log.fileno()).st_size
                since = time.monotonic_ns()
                pad.send(key.encode("ascii"))
                wait(lambda: confirmed(os.pread(log.fileno(), 2**18 + 1, cursor), target, since,
                                       until=time.monotonic_ns()),
                     timeout, app, compositor)
                elapsed += step_time(info, route, since)
                info["steps"] += 1
                info["released" if target == "closed" else "presented"] += 1
                capture(target)
                time.sleep(0.36 if target == "closed" else 0.12)
            route_time(info, route, elapsed)
            if progress:
                progress(route, len(steps))
    require(app.poll() is None and compositor.poll() is None, "ended before completion")


def require_audit(info, *, require_profile=False):
    # Validate only after the child processes have stopped. Do not follow
    # skipped links or report names in order to explain incomplete scans.
    privacy = info.get("privacy", {})
    require(privacy.get("log_files") == 2 and privacy.get("bytes", 0) > 0
            and privacy.get("matched_files") == privacy.get("skipped") == 0,
            "privacy audit incomplete")
    if require_profile:
        require(0 < privacy.get("profile_files", 0) <= privacy.get("entries", 0), "profile audit empty")


def finish_sway(info):
    require_audit(info)
    require((info["steps"], info["presented"], info["released"]) == (77, 72, 5)
            and set(info["screens"]) == SHOTS and len(info["screens"]) == 11
            and info.get("native_wayland") is True, "incomplete replay")
    require(info.get("focus") == dict(initial=False, mapped=True, menu=False,
                                      returned=True, presented=2), "incomplete focus")
    info.update(stage="complete", ok=True)


def trial(size, info, server_log, log):
    require(os.geteuid() == os.getuid() == 12121 and os.uname().machine == "aarch64"
            and Path("/.dockerenv").is_file() and Path.cwd() == Path("/app")
            and not Path("/dev/input").exists() and not Path("/dev/dri").exists()
            and not Path("/run/dbus/system_bus_socket").exists()
            and {p.name for p in Path("/sys/class/net").iterdir()} == {"lo"}, "fixture boundary")
    RUN.mkdir(mode=0o700)
    SERVER.write_text("xwayland disable\nswaybg_command -\ndefault_border none\n"
                      f"output HEADLESS-1 mode {size[0]}x{size[1]}@60Hz scale 1\n")
    env = dict(PATH="/usr/bin:/bin", HOME="/tmp/home", XDG_RUNTIME_DIR=str(RUN),
               LANG="C.UTF-8", XDG_SESSION_TYPE="wayland", LIBGL_ALWAYS_SOFTWARE="1",
               WLR_BACKENDS="headless", WLR_HEADLESS_OUTPUTS="1", WLR_RENDERER="pixman",
               WLR_LIBINPUT_NO_DEVICES="1", XKB_DEFAULT_LAYOUT="us")
    info["stage"] = "sway"
    with audit_private_home(info, server_log, log), start(
            ["/usr/bin/sway", "-c", str(SERVER)], env, server_log) as compositor:
        def displays():
            return [p.name for p in RUN.glob("wayland-*") if p.is_socket()]
        wait(lambda: len(displays()) == 1, 15, compositor)
        env.update(WAYLAND_DISPLAY=displays()[0], AURORA_WAYLAND_SESSION="probe",
                   AURORA_ISOLATED_PROBE="1", AURORA_MENU_PROBE="1",
                   AURORA_PINYIN_FIXTURE="1", AURORA_LANGUAGE_FIXTURE="1")
        info["stage"] = "wayland"
        with start([str(APP / "launch-aurora")], dict(env, TMPDIR=env["HOME"]), log) as app:
            wait(lambda: b"Aurora: native Wayland viewport confirmed" in read(log), 25, app, compositor)
            info["native_wayland"] = True
            info["stage"] = "ready"
            wait(PORT.is_socket, 10, app, compositor)
            time.sleep(1.5)
            record("launcher", env, info["screens"], size)
            exercise(info, log, app, compositor,
                     lambda label: record(label, env, info["screens"], size),
                     progress=lambda route, n: print("Completed", route, n, flush=True))
            require(set(info["screens"]) == SHOTS, "incomplete screens")
            # A distinct synthetic game owns its own xdg-shell evidence.
            focus = runpy.run_path(str(Path(__file__).with_name("focus_fixture.py")))
            started = time.monotonic_ns()
            info["focus"] = focus["exercise"](env, app, compositor, info, log, size, confirmed)
            route_time(info, "focus", time.monotonic_ns() - started)
            info["stage"] = "privacy"
    finish_sway(info)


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
            info["app_hints"], info["compositor_hints"] = hint_labels(read(app)), hint_labels(read(server))
            info["labels"] = [v.decode("ascii") for v in stages(app)[-5:]]
    print(json.dumps(info, sort_keys=True))
    (OUT / "result.json").write_text(json.dumps(info, indent=2, sort_keys=True))
    return 0 if info["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
