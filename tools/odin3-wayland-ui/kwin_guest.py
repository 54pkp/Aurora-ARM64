#!/usr/bin/python3
"""Run the regular Wayland journeys on a private KWin virtual output in QEMU."""
import json
import os
import re
from pathlib import Path
import runpy
import socket
import subprocess
import tempfile
import time

ROOT = Path("/opt/aurora")
DISPLAY = "wayland-kwin-test"
SECOND = 1_000_000_000
STEP_SECONDS = 80
MOVE_SECONDS = 480
# Only the multi-frame controller paths in pinyin_probe::Trial. A button,
# another route or a repaint with no new presentation keeps the normal limit.
NAVIGATION = frozenset(("ime-word", "ime-first", "ime-choice", "ime-edit", "ime-phrase",
                        "ime-switching", "ime-english", "ime-cyrillic", "ime-chinese"))


def status(step, **values):
    payload = " " + json.dumps(values, separators=(",", ":")) if values else ""
    print("AURORA-VM " + step + payload, flush=True)


def check_boundary():
    return (os.getuid() == os.geteuid() == 12121 and os.uname().machine == "aarch64"
            and Path.cwd() == Path("/app") and os.getenv("HOME") == "/tmp/home"
            and Path("/dev/udmabuf").is_char_device()
            and not Path("/dev/dri").exists()
            and not Path("/dev/input").exists() and not Path("/run/guest-dev/input").exists()
            and not Path("/run/dbus/system_bus_socket").exists()
            and set(s for _, s in socket.if_nameindex()) == {"lo"}
            and "rdinit=/init" in Path("/proc/cmdline").read_text().split()
            and os.environ.get("DBUS_SESSION_BUS_ADDRESS", "").startswith("unix:"))


def step_evidence(events, raw, target, since, now, navigation):
    """Only an ordered, fresh ime-moving presentation can renew the idle window."""
    last = since
    moving = None
    wanted = target.encode("ascii")
    counts = dict(move_ui=0, move_present=0, target_ui=0, target_present=0, other_ui=0, step_unmap=0, step_destroy=0)
    for kind, label, stamp in events.findall(raw):
        at = int(stamp)
        if not since <= at <= now:
            continue
        if target == "lang-open" and label == b"lang-options" and kind in (b"ui", b"present"):
            # An optional intermediate stop, never a target or a timeout extension.
            key = "options_" + kind.decode("ascii")
            counts[key] = counts.get(key, 0) + 1
        if kind == b"ui":
            counts["superseded"] = int(counts["target_ui"] > 0 and label != wanted)
            if label == b"ime-moving":
                counts["move_ui"] += 1
                if counts["move_ui"] == 1 and not counts["target_ui"] and not counts["other_ui"]:
                    moving = at
            else:
                moving = None
                counts["target_ui" if label == wanted else "other_ui"] += 1
        elif kind == b"release" and label in (b"unmap", b"destroy"):
            counts["step_" + label.decode("ascii")] += 1
        elif kind == b"present":
            if label == wanted:
                counts["target_present"] += 1
            elif (navigation and label == b"ime-moving" and moving is not None
                  and moving <= at and last < at <= last + STEP_SECONDS * SECOND
                  and counts["move_present"] < 100):
                # The Rust trial can issue up to 100 real focus moves/presses.
                # A duplicate, stale or late event must not revive a timed-out step.
                last = at
                counts["move_present"] += 1
    cap = MOVE_SECONDS if navigation else STEP_SECONDS
    deadline = min(since + cap * SECOND, last + STEP_SECONDS * SECOND)
    counts.update(step_ms=(now-since)//1_000_000, quiet_ms=(now-last)//1_000_000,
                  limit_ms=(deadline-since)//1_000_000,
                  step_paint=raw.count(b"aurora-layer-step: paint\n"),
                  step_swap=raw.count(b"aurora-layer-step: swap\n"),
                  step_frame=raw.count(b"aurora-layer-step: frame_done\n"))
    return deadline, counts


def timeout_hint(target, counts):
    # Describe the missing evidence, not a presumed compositor failure.
    if not counts["target_ui"]:
        if counts.get("options_ui"):
            return "options-no-link"
        if counts["move_present"]:
            return "move-cap" if counts["step_ms"] >= MOVE_SECONDS * 1000 else "move-idle"
        return "no-target-ui"
    if counts.get("superseded"):
        return "target-superseded"
    if target == "closed":
        if not counts["step_unmap"]:
            return "no-unmap"
        if not counts["step_destroy"]:
            return "no-destroy"
    elif not counts["target_present"]:
        return "no-presentation"
    return "unconfirmed-order"


def settle_seconds(target, elapsed_ns):
    # A confirmed presentation already consumed time since the key.
    # Preserve the minimum input spacing and the full teardown grace.
    return 0.36 if target == "closed" else max(0, 120_000_000 - elapsed_ns) / SECOND


def check_worker(raw):
    # odin.rs closes the drawer immediately on either limit. The launcher
    # itself remains alive, so polling its exit cannot detect this case.
    for marker in (b"map_limit", b"key_limit"):
        if b"aurora-layer-step: " + marker + b"\n" in raw:
            raise RuntimeError(marker.decode("ascii"))


def wait_step(ui, fd, cursor, since, target, navigation, info, app, compositor):
    # The private log only grows. During long TCG frames, avoid rereading
    # and rescanning every earlier presentation on each process-liveness poll.
    size = -1
    deadline = since + STEP_SECONDS * SECOND
    require = ui["require"]

    def ready():
        nonlocal size, deadline
        available = os.fstat(fd).st_size - cursor
        if available < size or not 0 <= available <= 2**18:
            info["_timeout"] = "step-log-limit"
            raise RuntimeError("incomplete step log")
        if available == size:
            require(time.monotonic_ns() < deadline, "guest transition timed out")
            return False
        raw = os.pread(fd, available, cursor)
        size = len(raw)
        check_worker(raw)
        now = time.monotonic_ns()
        deadline, info["_step"] = step_evidence(ui["EVENT"], raw, target, since, now, navigation)
        require(now < deadline, "guest transition timed out")
        return ui["confirmed"](raw, target, since, until=now)

    try:
        ui["wait"](ready, MOVE_SECONDS if navigation else STEP_SECONDS, app, compositor)
    except RuntimeError as exc:
        if str(exc) in ("guest transition timed out", "transition did not arrive") and "_step" in info:
            counts = info["_step"]
            elapsed = (time.monotonic_ns() - since) // 1_000_000
            counts["quiet_ms"] += elapsed - counts["step_ms"]
            counts["step_ms"] = elapsed
            info["_timeout"] = timeout_hint(target, counts)
        raise


def collect_tcg(raw, maps, keys):
    # A duplicate map in one route cannot stand in for a missing map in
    # another. Each slice stops before the next Guide command.
    check_worker(raw)
    rows = re.findall(rb"^aurora-layer-tcg: (mapped|key) ([0-9]{1,5})$", raw, re.M)
    if (not rows or rows[0][0] != b"mapped" or any(k != b"key" for k, _ in rows[1:])
            or raw.count(b"aurora-layer-tcg:") != len(rows)):
        raise RuntimeError("invalid TCG route markers")
    maps.append(int(rows[0][1]))
    keys.extend(int(t) for _, t in rows[1:])


def exercise_tcg(ui, env, info, log, app, compositor):
    """Replay the exact shared demo. Slow CPU emulation may span many frames per command."""
    require = ui["require"]
    require(check_boundary() and env.get("WAYLAND_DISPLAY") == DISPLAY
            and env.get("AURORA_WAYLAND_SESSION") == "probe"
            and env.get("AURORA_MENU_TCG") == env.get("AURORA_ISOLATED_PROBE") == "1",
            "missing private guest")
    with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as pad:
        pad.settimeout(3)
        pad.connect(str(ui["PORT"]))
        maps, keys = [], []
        offset = 0
        for route, steps in ui["ROUTES"].items():
            elapsed = 0
            for key, target in steps:
                info["stage"] = route + "/" + target
                status("waiting", stage=info["stage"])
                navigation = route == "pinyin" and key == "ime" and target in NAVIGATION
                cursor = os.fstat(log.fileno()).st_size
                since = time.monotonic_ns()
                pad.send(key.encode("ascii"))

                wait_step(ui, log.fileno(), cursor, since, target, navigation, info, app, compositor)
                info.pop("_step")
                elapsed += ui["step_time"](info, route, since)
                info["steps"] += 1
                info["released" if target == "closed" else "presented"] += 1
                delay = settle_seconds(target, time.monotonic_ns() - since)
                if delay > 0:
                    time.sleep(delay)
            end = os.fstat(log.fileno()).st_size
            require(0 <= end - offset <= 8 * 1024 * 1024, "TCG route log limit")
            raw = os.pread(log.fileno(), end - offset, offset)
            require(len(raw) == end - offset, "short TCG route log")
            collect_tcg(raw, maps, keys)
            offset = end
            ui["route_time"](info, route, elapsed)
            # A later hard timeout must not erase earlier measured waits.
            status(route, steps=len(steps), route_ms=info["route_ms"][route],
                   step_wait_ms=info["step_wait_ms"][route])
    require(app.poll() is None and compositor.poll() is None, "ended before completion")
    info["tcg"] = dict(map_ms=maps, key_count=len(keys), over_map=sum(ms >= 4000 for ms in maps),
                       over_key=sum(ms >= 1000 for ms in keys), peak_key_ms=max(keys, default=0))


def test(ui, probe, info, server, client):
    run, app = ui["RUN"], ui["APP"]
    start, wait, require = ui["start"], ui["wait"], ui["require"]
    run.mkdir(mode=0o700)
    cfg = Path("/tmp/home/.config")
    cfg.mkdir(mode=0o700)
    hz = 120
    probe["seed_virtual_kwin"](cfg / "kwinoutputconfig.json", hz)
    env = dict(os.environ, XDG_RUNTIME_DIR=str(run), XDG_CONFIG_HOME=str(cfg),
               XDG_SESSION_TYPE="wayland", QT_QPA_PLATFORM="wayland", LIBGL_ALWAYS_SOFTWARE="1",
               KWIN_RENDER_NODES="", LP_NUM_THREADS="2",
               XKB_DEFAULT_LAYOUT="us", DISABLE_LSFG_SGSR="1")
    command = ["/usr/bin/kwin_wayland", "--virtual", "--width", "1080", "--height", "1920",
               "--no-lockscreen", "--no-global-shortcuts", "--no-kactivities", "--socket", DISPLAY]
    info["stage"] = "kwin"
    status("start-kwin")
    with start(command, env, server) as compositor:
        wait((run / DISPLAY).is_socket, 90, compositor)
        env.update(WAYLAND_DISPLAY=DISPLAY)
        info["stage"] = "mode"
        output = subprocess.run(["/usr/bin/wayland-info"], env=env, capture_output=True,
                                text=True, timeout=60, check=True).stdout
        mode = probe["check_virtual_mode"](output, hz)
        require(all(name in output for name in ("wp_presentation", "zwlr_layer_shell_v1", "xdg_wm_base")),
                "missing protocol")
        status("mode", **mode)
        env.update(AURORA_WAYLAND_SESSION="probe", AURORA_ISOLATED_PROBE="1", AURORA_MENU_PROBE="1",
                   AURORA_PINYIN_FIXTURE="1", AURORA_LANGUAGE_FIXTURE="1", AURORA_LAYER_TRACE="1", AURORA_MENU_TCG="1")
        info["stage"] = "wayland"
        with start([str(app / "launch-aurora")], dict(env, TMPDIR=env["HOME"]), client) as aurora:
            wait(lambda: b"Aurora: native Wayland viewport confirmed" in ui["read"](client),
                 180, aurora, compositor)
            info["stage"] = "ready"
            wait(ui["PORT"].is_socket, 60, aurora, compositor)
            status("native")
            # Give the cold CPU-emulated main window time to finish its first paint.
            time.sleep(12)
            # No wlroots screencopy on KWin. Verify each actual presentation,
            # without treating the virtual display as a hardware timing sample.
            exercise_tcg(ui, env, info, client, aurora, compositor)
            # Keep all five route counters and their TCG thresholds intact.
            # The separate foreground game has a fresh activation lifecycle.
            require(check_boundary(), "guest boundary changed")
            focus = runpy.run_path(str(ROOT / "focus_fixture.py"))
            started = time.monotonic_ns()
            observation = focus["exercise"](env, aurora, compositor, info, client, (1920, 1080),
                                              ui["confirmed"], timeout=80,
                                              progress=lambda stage: status("waiting", stage=stage))
            ui["route_time"](info, "focus", time.monotonic_ns() - started)
            info["stage"] = "privacy"
            status("waiting", stage="focus/privacy")
            return observation


def failure_reason(info, exc):
    # Errors from the shared wait loop during startup have no step counters.
    # Only return fixed categories; exception messages may contain paths.
    # The final privacy scan can raise while a timed-out step unwinds.
    # Keep both findings instead of masking an audit failure.
    tags = [info["_timeout"]] if "_timeout" in info else []
    if type(exc) is not RuntimeError:
        return tags
    reason = {
        "transition did not arrive": "timeout",
        "focus transition timed out": "timeout",
        "application stopped": "process-ended",
        "ended before completion": "process-ended",
        "IME input budget exhausted": "ime-budget",
        "map_limit": "map-limit",
        "key_limit": "key-limit",
        "invalid TCG route markers": "invalid-tcg",
        "step log limit": "step-log-limit",
        "TCG route log limit": "step-log-limit",
        "short TCG route log": "step-log-limit",
        "future menu evidence": "clock-mismatch",
        "privacy audit incomplete": "audit-incomplete",
        "profile audit empty": "audit-empty",
        "keyboard privacy": "audit-hit",
        "privacy boundary": "audit-boundary",
        "privacy scan limit": "audit-limit",
    }.get(str(exc))
    return tags + ([reason] if reason else [])


def main():
    info = dict(stage="guest", steps=0, presented=0, released=0)
    if not check_boundary():
        status("failed", stage="boundary")
        return 1
    ui = runpy.run_path(str(ROOT / "check.py"))
    probe = runpy.run_path(str(ROOT / "odin3-wayland-probe.py"))
    with tempfile.TemporaryFile() as server, tempfile.TemporaryFile() as client:
        try:
            with ui["audit_private_home"](info, server, client):
                observation = test(ui, probe, info, server, client)
            ui["require_audit"](info, require_profile=True)
            info.update(stage="complete")
            status("focus", **observation)
            status("result", **info)
            return 0
        except (RuntimeError, OSError, ValueError, subprocess.SubprocessError) as exc:
            categories = {b"found no render device": "no-device", b"initialize egl": "egl-init",
                          b"egl_context": "context", b"swapchain": "swapchain",
                          b"no suitable": "no-match", b"binding": "bind",
                          b"udmabuf": "udmabuf", b"not supported": "unsupported",
                          b"cannot open shared": "library", b"could not load": "load",
                          b"compositing": "compositing", b"failed to": "failed",
                          b"dbus": "dbus", b"not found": "missing", b"aborted": "aborted"}
            raw, server_raw = ui["read"](client), ui["read"](server)
            hints = set()
            for sample in (raw, server_raw):
                hints.update(ui["hint_labels"](sample))
                lower = sample.lower()
                hints.update(label for text, label in categories.items() if text in lower)
            patterns = {
                "mapped": rb"xdg_surface[@#].*?ack_configure",
                "layer": rb"zwlr_layer_shell_v1[@#].*?get_layer_surface",
                "configured": rb"zwlr_layer_surface_v1[@#].*?ack_configure",
                "destroyed": rb"zwlr_layer_surface_v1[@#].*?destroy\(",
                "closed": rb"zwlr_layer_surface_v1[@#].*?closed\(",
                "attached": rb"wl_surface[@#].*?attach\(wl_buffer",
                "detached": rb"wl_surface[@#].*?attach\((?:null|nil|\(nil\))",
                "frames": rb"wl_surface[@#].*?frame\(",
                "syncs": rb"wl_display[@#].*?sync\(",
                "missed": rb"aurora-layer: ",
                "commits": rb"wl_surface[@#].*?commit\(",
                "feedback": rb"wp_presentation[@#].*?feedback\(",
                "sent": rb"wp_presentation_feedback[@#].*?presented\(",
                "discarded": rb"wp_presentation_feedback[@#].*?discarded\(",
                "callback": rb"wl_callback[@#].*?done\(",
                "ui": b"aurora-layer-ui:", "present": b"aurora-layer-present:",
                "probe": b"aurora-layer-probe:", "idle": b"aurora-layer-idle:",
            }
            counts = {k: sum(1 for _ in re.finditer(rx, raw)) for k, rx in patterns.items()}
            # Bounded startup logs can miss later phases. Keep per-step
            # counts separate and explicitly flag incomplete totals.
            counts["client_prefix_only"] = int(os.fstat(client.fileno()).st_size > len(raw))
            counts["server_prefix_only"] = int(os.fstat(server.fileno()).st_size > len(server_raw))
            counts.update(info.get("_step", {}))
            counts.update(info.get("focus_wait", {}))
            for marker in ("configure", "ready", "close", "map_limit", "key_limit", "sent_frame",
                           "skip", "renderer", "paint", "swap", "ack", "frame_done"):
                counts[marker] = raw.count(b"aurora-layer-step: " + marker.encode("ascii") + b"\n")
            for field in ("mapped", "key"):
                ages = re.findall(rb"^aurora-layer-tcg: " + field.encode("ascii") + rb" ([0-9]{1,5})$", raw, re.M)
                counts[field + "_ms"] = max((int(n) for n in ages), default=0)
            counts["bytes"] = len(raw)
            status("failed", stage=info["stage"], error=type(exc).__name__, steps=info["steps"],
                   diagnostics=counts,
                   hints=failure_reason(info, exc) + sorted(hints))
            return 1


if __name__ == "__main__":
    raise SystemExit(main())
