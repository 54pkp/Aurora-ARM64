#!/usr/bin/env python3
"""Three-phase, opt-in Aurora presentation trial for Odin 3.

An isolated rehearsal uses no KMS, input, live home, network or real display.
A physical run needs an *already free* seat, a fresh disposable session bus,
and an explicit opt-in. Nothing here ends an existing session or installs a
compositor. Only the disposable compositor receives the physical seat.
"""

import argparse
import contextlib
import hashlib
import json
import math
import os
import re
import queue
import threading
import runpy
import signal
import socket
import stat
import struct
import subprocess
import sys
import tempfile
import time
from bisect import bisect_right
from collections import Counter
from pathlib import Path

SCRIPT = Path(__file__).resolve()
PACKAGE = Path("/app/Aurora")
RUNTIME = Path("/tmp/run")
PANEL = Path("/sys/class/drm/card1-DSI-1")
CONTROL = "aurora-menu-probe"
ZERO_COPY = 0x8  # wp_presentation_feedback.kind.zero_copy
PHASES = ("full", "menu", "resumed")


def require(test, message):
    if not test:
        raise RuntimeError(message)


def stop(child):
    if child.poll() is None:
        # Defer the trial alarm and cancellation until this child is reaped.
        blocked = {signal.SIGALRM, signal.SIGTERM, signal.SIGINT, signal.SIGHUP}
        previous = signal.pthread_sigmask(signal.SIG_BLOCK, blocked)
        try:
            child.terminate()
            try:
                child.wait(timeout=3)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait(timeout=2)
        finally:
            signal.pthread_sigmask(signal.SIG_SETMASK, previous)


@contextlib.contextmanager
def running(cmd, **kw):
    child = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, **kw)
    try:
        yield child
    finally:
        stop(child)


def percentiles(ns):
    # Nearest rank. Keep null for missing or unsupported clock comparisons.
    values = sorted(x for x in ns if x is not None)
    return [
        round(values[math.ceil(len(values) * q / 100) - 1] / 1e6, 3) if values else None
        for q in (50, 95, 99)
    ]


def zero_runs(rows, threshold, *, paced_hz=None):
    """Count consecutive *submissions*, including discards and timeouts.

    A long gap records a pacing issue separately. Never infer direct scanout
    just from two consecutive samples sharing the same presentation time.
    """
    streak = longest = 0
    first = start = previous = last_slot = None
    for r in rows:
        if r["state"] != "presented" or not r["flags"] & ZERO_COPY:
            streak = 0
            continue
        timestamp = r["present_ns"]
        if previous is not None and timestamp <= previous:
            streak = 0
        if paced_hz is not None:
            if streak and (r["slot"] != last_slot + 1
                           or (timestamp - previous) * paced_hz > 1_500_000_000):
                streak = 0
            last_slot = r["slot"]
        if not streak:
            start = timestamp
        previous = timestamp
        streak += 1
        longest = max(longest, streak)
        if streak >= threshold and first is None:
            first = start
    return longest, first


def spacing(commits, hz):
    """Attribute each long gap to the application and to post-submit delay.

    Timestamps are from the same monotonic clock. Keep raw ns arithmetic here
    so the wait change and the submission gap add back to the display gap.
    """

    def intervals(rows, key):
        return [b[key] - rows[i - 1][key] for i, b in enumerate(rows) if i]

    shown = [(i, c) for i, c in enumerate(commits) if c["state"] == "presented"]
    events = []
    for index, (j, b) in enumerate(shown[1:]):
        i, a = shown[index]
        gap = b["present_ns"] - a["present_ns"]
        if gap * hz <= 1_500_000_000:
            continue
        between = commits[i : j + 1]
        submits = intervals(between, "submit_ns")
        before = a["present_ns"] - a["submit_ns"]
        after = b["present_ns"] - b["submit_ns"]
        events.append(
            {
                "index": j,
                "omitted": j - i - 1,
                "display_ns": gap,
                "present_ns": b["present_ns"],
                "submit_ns": sum(submits),
                "slowest_submit_ns": max(submits),
                "wait_before_ns": before,
                "wait_after_ns": after,
                "change_ns": after - before,
            }
        )
    return {
        "submit_ms": percentiles(intervals(commits, "submit_ns")),
        "swap_ms": percentiles([r.get("swap_ns") for r in commits]),
        "long_submit": sum(
            1 for gap in intervals(commits, "submit_ns") if gap * hz > 1_500_000_000
        ),
        "long_events": events[:16],
        "long_truncated": len(events) > 16,
    }


def release_metrics(log, sent, observed):
    """Separate surface release from object teardown and test polling."""
    stages = re.findall(r"aurora-layer-release: (\w+) (\d+)", log)
    if not stages:  # Control or old client without the probe.
        return None
    ui = re.findall(r"aurora-layer-ui: closed (\d+)", log)
    require(
        len(ui) == 1 and [s for s, _ in stages] == ["unmap", "destroy"],
        "missing or duplicate release marker",
    )
    close = int(ui[0])
    unmap, destroy = (int(value) for _, value in stages)
    require(sent <= close <= unmap <= destroy <= observed, "inconsistent release order")
    return {
        "back_to_ui_ms": round((close - sent) / 1e6, 3),
        "back_to_unmap_flush_ms": round((unmap - sent) / 1e6, 3),
        "egl_and_destroy_ms": round((destroy - unmap) / 1e6, 3),
        "exit_and_poll_ms": round((observed - destroy) / 1e6, 3),
    }


def summarize(data, edges, *, collect_keys=False, control=False):
    require(
        data.get("ok") is True and data["fullscreen"] is True and data["size"] == [1920, 1080],
        "not native fullscreen",
    )
    require(
        type(data["clock_id"]) is int and data["clock_id"] == time.CLOCK_MONOTONIC,
        "need monotonic presentation timestamps",
    )
    cols = data["columns"]
    require(
        len(cols) == len(set(cols))
        and all(len(r) == len(cols) for r in data["frames"]),
        "invalid frame schema",
    )
    rows = [{k: r[i] for i, k in enumerate(cols)} for r in data["frames"]]
    require(
        type(data["measured"]["submitted"]) is int
        and len(rows) == data["measured"]["submitted"] and rows, "incomplete measurements"
    )
    require(data["hz"] in (60, 120), "unsupported submission rate")
    require(all(type(r["submit_ns"]) is int and r["submit_ns"] >= 0 for r in rows), "invalid submission time")
    require(all(a["submit_ns"] < b["submit_ns"] for a, b in zip(rows, rows[1:])),
            "nonmonotonic submission clock")
    require(all(r["state"] in ("presented", "discarded", "timeout") for r in rows),
            "invalid feedback state")
    displayed = [r for r in rows if r["state"] == "presented"]
    require(all(type(r["present_ns"]) is int and type(r["submit_to_present_ns"]) is int
                and r["present_ns"] >= r["submit_ns"]
                and r["submit_to_present_ns"] == r["present_ns"] - r["submit_ns"]
                for r in displayed), "invalid presentation delay")
    require(all(a["present_ns"] < b["present_ns"] for a, b in zip(displayed, displayed[1:])),
            "nonmonotonic display clock")
    # Cross-check the probe's measured counters and interval chain. The first
    # measured presentation has no predecessor; discards do not reset it.
    require(all(type(r.get("flags")) is int and 0 <= r["flags"] < 2**32
                for r in displayed), "invalid presentation flags")
    counts = {
        "presented": len(displayed),
        "discarded": sum(r["state"] == "discarded" for r in rows),
        "timed_out": sum(r["state"] == "timeout" for r in rows),
    }
    for key, bit in (("vsync", 1), ("hw_clock", 2), ("hw_completion", 4), ("zero_copy", ZERO_COPY)):
        counts[key] = sum(bool(r["flags"] & bit) for r in displayed)
    require(all(type(data["measured"].get(k, n)) is int and data["measured"].get(k, n) == n
                for k, n in counts.items()),
            "inconsistent measured feedback")
    if "interval_ns" in cols:
        previous = None
        for row in displayed:
            expected = None if previous is None else row["present_ns"] - previous
            require(type(row["interval_ns"]) is type(expected) and row["interval_ns"] == expected,
                    "broken presentation interval chain")
            previous = row["present_ns"]
    slots = "slot" in cols
    if slots:
        require(all(type(r["slot"]) is int and r["slot"] >= 0 for r in rows)
                and all(a["slot"] < b["slot"] for a, b in zip(rows, rows[1:])),
                "invalid submission slots")
    label, opened, close_sent, closed = edges
    require(label <= opened < close_sent <= closed, "inconsistent transition order")
    # Leave margin around animation and destruction. Group by commit so that
    # discarded buffers, which have no presentation timestamp, stay countable.
    bounds = [
        (0, label - 100_000_000),
        (opened + 350_000_000, close_sent - 100_000_000),
        (closed + 250_000_000, 2**63),
    ]
    result = {
        k: data[k]
        for k in (
            "size",
            "hz",
            "buffer",
            "wl_transform",
            "measured",
            "swap_interval_min",
            "rgb_bits",
        )
    }
    result["alpha_bits"] = data.get("alpha_bits")
    result["egl_visual"] = data.get("egl_visual")
    result["opening_ms"] = round((opened - label) / 1e6, 3)
    result["teardown_ms"] = round((closed - close_sent) / 1e6, 3)
    result["phases"] = {}
    result["streak_frames"] = max(2, data["hz"] // 4)
    for idx, (start, end) in enumerate(bounds):
        name = PHASES[idx]
        commits = [r for r in rows if start <= r["submit_ns"] < end]
        shown = [r for r in commits if r["state"] == "presented"]
        require(len(shown) >= data["hz"] // 4, "insufficient feedback in " + name)
        intervals = [
            r["present_ns"] - shown[i - 1]["present_ns"]
            for i, r in enumerate(shown)
            if i
        ]
        result["phases"][name] = {
            "submitted": len(commits),
            "window_ns": [shown[0]["present_ns"], shown[-1]["present_ns"]],
            "longest_zero": zero_runs(commits, result["streak_frames"])[0],
            "timed_out": sum(r["state"] == "timeout" for r in commits),
            "presented": len(shown),
            "discarded": sum(r["state"] == "discarded" for r in commits),
            "zero": sum(bool(r["flags"] & ZERO_COPY) for r in shown),
            "hardware": sum((r["flags"] & 6) == 6 for r in shown),
            "long": sum(t * data["hz"] > 1_500_000_000 for t in intervals),
            "interval_ms": percentiles(intervals),
            "max_interval_ms": round(max(intervals) / 1e6, 3),
            "spacing": spacing(commits, data["hz"]),
            "latency_ms": percentiles([r["submit_to_present_ns"] for r in shown]),
            "refresh_ns": sorted({r["refresh_ns"] for r in shown}),
        }
        if collect_keys:
            result["phases"][name]["_feedback"] = [
                [r["sequence"], r["present_ns"]] for r in shown
            ]
    # Include transitions and gaps crossing stable-window boundaries exactly once.
    hz = data["hz"]
    gaps = [b["present_ns"] - a["present_ns"] for a, b in zip(displayed, displayed[1:])]
    long = [gap for gap in gaps if gap * hz > 1_500_000_000]
    result["pacing"] = {
        "intervals": len(gaps),
        "interval_ms": percentiles(gaps),
        "max_interval_ms": round(max(gaps) / 1e6, 3),
        "discarded_outside_stable": counts["discarded"]
        - sum(p["discarded"] for p in result["phases"].values()),
        "timed_out_outside_stable": counts["timed_out"]
        - sum(p["timed_out"] for p in result["phases"].values()),
        "long": len(long),
        "long_outside_stable": len(long) - sum(p["long"] for p in result["phases"].values()),
        "long_duration_ns": sum(long),
        "long_excess_ms": round((sum(long) * hz - len(long) * 1_000_000_000) / hz / 1e6, 3),
        "missed_slots_between": rows[-1]["slot"] - rows[0]["slot"] + 1 - len(rows)
        if slots else None,
    }
    result["first_zero_by_present_after_close_ms"] = None
    result["first_inflight_zero_after_close_ms"] = None
    result["paced_zero_after_close_ms"] = None
    result["zero_copy_interruption"] = None
    if control:
        result.update(control_no_menu=True, opening_ms=None, teardown_ms=None,
                      first_zero_after_close_ms=None, sustained_zero_after_close_ms=None)
        return result
    full, menu = (result["phases"][key] for key in ("full", "menu"))
    # A post-close zero-copy timestamp alone does not demonstrate an interruption.
    if (full["zero"] == full["submitted"] and menu["presented"] == menu["submitted"]
            and menu["zero"] in (0, menu["presented"])):
        result["zero_copy_interruption"] = menu["zero"] == 0
    # This anchor uses presentation time. An earlier pre-swap timestamp
    # does not imply the compositor had already accepted the buffer.
    first = next((r for r in displayed
                  if r["present_ns"] >= closed and r["flags"] & ZERO_COPY), None)
    if first is not None:
        delay = round((first["present_ns"] - closed) / 1e6, 3)
        result["first_zero_by_present_after_close_ms"] = delay
        # Both timestamp series increase, so any such sample comes first.
        if first["submit_ns"] < closed:
            result["first_inflight_zero_after_close_ms"] = delay
    # The original recovery metrics still require a post-observation submit.
    post = [r for r in rows if r["submit_ns"] >= closed]
    if slots:
        _, paced = zero_runs(post, result["streak_frames"], paced_hz=hz)
        if paced is not None:
            result["paced_zero_after_close_ms"] = round((paced - closed) / 1e6, 3)
    eligible = [r for r in post if r["state"] == "presented"]
    restored = next((r["present_ns"] for r in eligible if r["flags"] & ZERO_COPY), None)
    result["first_zero_after_close_ms"] = (
        None if restored is None else round((restored - closed) / 1e6, 3)
    )
    _, steady = zero_runs(post, result["streak_frames"])
    result["sustained_zero_after_close_ms"] = (
        None if steady is None else round((steady - closed) / 1e6, 3)
    )
    return result


MENU_LOG_LIMIT = 512 * 1024
GUIDE_PRESENT = re.compile(r"^aurora-layer-present: guide ([0-9]{1,20})\n", re.M)


def menu_text(log, cursor):
    # Stderr also contains launcher/driver diagnostics before Guide. Use only
    # this timed window. Never silently truncate a missing presentation.
    raw = os.pread(log.fileno(), MENU_LOG_LIMIT + 1, cursor)
    require(len(raw) <= MENU_LOG_LIMIT, "timed menu log exceeded budget")
    return raw.decode("utf8", "replace")


def first_guide(trace, start, now):
    match = GUIDE_PRESENT.search(trace)
    if not match:
        return None
    at = int(match[1])
    require(start <= at <= now, "invalid Guide presentation clock")
    return at


def menu_progress(trace, skipped, detailed):
    # These are diagnostics, not alternate success conditions. Never return
    # arbitrary labels, error text, filenames, addresses or input.
    return {
        "detailed": detailed,
        "startup_over_budget": skipped >= MENU_LOG_LIMIT,
        "would_truncate": skipped + len(trace.encode("utf8")) > MENU_LOG_LIMIT,
        "ui": len(re.findall(r"^aurora-layer-ui: guide [0-9]{1,20}\n", trace, re.M)),
        "present": len(GUIDE_PRESENT.findall(trace)),
        "layer_error": trace.count("aurora-layer: "),
        "closed": trace.count("aurora-layer-probe: closed\n"),
        "steps": {
            name: trace.count("aurora-layer-step: " + name + "\n")
            for name in (
                "ack", "configure", "ready", "renderer", "sent_frame",
                "skip", "paint", "swap", "frame_done", "close", "key_limit", "map_limit",
            )
        },
    }


def ready(check, seconds=3):
    until = time.monotonic() + seconds
    while time.monotonic() < until:
        value = check()
        if value:
            return value
        time.sleep(0.012)
    raise RuntimeError("timed out waiting for " + check.__name__)


def sandbox_check():
    require(
        os.environ.get("XDG_RUNTIME_DIR") == str(RUNTIME)
        and Path.home() == Path("/tmp/home")
        and not Path("/run/dbus/system_bus_socket").exists()
        and not Path("/dev/input").exists()
        and not list(Path("/dev/dri").glob("card*"))
        and os.environ.get("AURORA_ISOLATED_PROBE") == "1",
        "disposable client environment required",
    )


def inspect_process(pid):
    """Inspect only children of this isolated trial, never the active session."""
    root = Path("/proc", str(pid))
    stats = resources(pid)
    stats["fd"] = len(list((root / "fd").iterdir()))
    tids = {}
    for entry in (root / "task").iterdir():
        with contextlib.suppress(FileNotFoundError, ProcessLookupError):
            fields = dict(
                line.split(":", 1)
                for line in (entry / "status").read_text().splitlines()
                if ":" in line
            )
            ns = int((entry / "schedstat").read_text().split()[0])
            tids[entry.name] = (
                fields["Name"].strip(),
                ns,
                int(fields["voluntary_ctxt_switches"]),
                int(fields["nonvoluntary_ctxt_switches"]),
            )
    stats["threads"] = len(tids)
    return stats, tids


def utilization(before, after):
    start, old = before
    end, new = after
    elapsed = end["time_ns"] - start["time_ns"]
    ticks = end["ticks"] - start["ticks"]
    require(elapsed > 0 and ticks >= 0, "invalid counters")
    common = old.keys() & new.keys()
    rows = []
    for tid in common:
        name, ns, voluntary, involuntary = new[tid]
        if name != old[tid][0] or ns < old[tid][1]:
            continue
        rows.append(
            [name, ns - old[tid][1], voluntary - old[tid][2], involuntary - old[tid][3]]
        )
    groups = {}
    for name, ns, vol, forced in rows:
        sums = groups.setdefault(name, [0, 0, 0])
        sums[0] += ns
        sums[1] += vol
        sums[2] += forced
    return {
        "elapsed_ms": round(elapsed / 1e6, 2),
        "one_core_pct": round(ticks * 1e11 / (elapsed * os.sysconf("SC_CLK_TCK")), 3),
        "sampled_ns": sum(row[1] for row in rows),
        "voluntary": sum(row[2] for row in rows),
        "involuntary": sum(row[3] for row in rows),
        "churn": [len(old) - len(rows), len(new) - len(rows)],
        "top": sorted(groups.items(), key=lambda pair: pair[1], reverse=True)[:6],
        "start": start,
        "end": end,
    }


DECKY_ROUTE = (
    ("quick", "system"),
    ("prev", "decky"),
    ("plugin", "plugin"),
    ("activate", "plugin-changed"),
    ("back", "decky"),
    ("back", "closed"),
)

# Self-contained ES module. Only the plugin's first button changes this view.
# No backend, configuration profile or fabricated frame statistics are needed.
DECKY_MODULE = b"""const React = window.SP_REACT;
const {ButtonItem, PanelSection} = window.DFL;
const h = React.createElement;

function Probe() {
    const [changed, setChanged] = React.useState(false);
    return h(PanelSection, {title: "Aurora Probe"},
        h(ButtonItem, {onClick: () => setChanged(true)},
            changed ? "Plugin changed" : "Activate probe"));
}

export default function () {
    return {title: "Aurora Probe", content: h(Probe), icon: h("span", null, "A")};
}
"""


def decky_runtime():
    # Both outer sandboxes bind the Aurora package and use isolation()'s
    # read-only /usr and /etc mounts. Fail closed if nested bwrap cannot use them.
    require(os.environ.get("HOME") == "/tmp/home", "private Decky HOME required")
    host = PACKAGE / "libexec/decky"
    for path in (Path("/usr"), Path("/etc/fonts"), host):
        require(
            path.is_dir() and os.access(path, os.R_OK | os.X_OK),
            "missing private Decky directory: " + str(path),
        )
    for path in (
        Path("/etc/ld.so.cache"),
        Path("/usr/bin/bwrap"),
        host / "start-host",
        host / "host.js",
        host / "bridge.py",
    ):
        mode = os.R_OK | (os.X_OK if path.name in ("start-host", "bwrap") else 0)
        require(
            path.is_file() and os.access(path, mode),
            "missing private Decky dependency: " + str(path),
        )


def decky_fixture():
    """Prepare only a synthetic plugin in the empty, isolated virtual HOME."""
    sandbox_check()
    decky_runtime()
    homebrew = Path.home() / "homebrew"
    plugin = homebrew / "plugins/aurora-probe"
    for folder in (homebrew, plugin.parent, plugin, plugin / "dist"):
        folder.mkdir(mode=0o700)
    files = {
        plugin / "plugin.json": json.dumps(
            {"name": "Aurora Probe", "api_version": 1, "flags": []}
        ).encode(),
        plugin / "package.json": json.dumps(
            {"version": "1.0.0", "type": "module"}
        ).encode(),
        plugin / "dist/index.js": DECKY_MODULE,
    }
    for path, blob in files.items():
        with path.open("xb") as f:
            f.write(blob)

    def state():
        paths = list(homebrew.rglob("*"))
        require(
            set(paths) == {plugin.parent, plugin, plugin / "dist", *files}
            and not any(path.is_symlink() for path in paths),
            "unexpected change to private plugin tree",
        )
        return {path: (path.stat().st_mtime_ns, path.read_bytes()) for path in files}

    before = state()

    def check():
        require(state() == before, "synthetic Decky plugin changed")

    return check


def decky_usage(pid):
    """Count launcher resources without recording identifiers or paths."""
    proc = Path("/proc", str(pid))
    children = set()
    for task in (proc / "task").iterdir():
        try:
            children.update((task / "children").read_text().split())
        except (FileNotFoundError, ProcessLookupError):
            if task.name == str(pid):
                # Some kernels omit per-task children. Retain the FD check
                # and never report an unreadable child count as zero.
                return {"fd": len(list((proc / "fd").iterdir())), "children": None}
    return {"fd": len(list((proc / "fd").iterdir())), "children": len(children)}


def decky_released(pid, before):
    after = decky_usage(pid)
    if before["children"] is not None and (
        after["children"] is None or after["children"] > before["children"]
    ):
        return None
    return after if after["fd"] <= before["fd"] else None


def check_keyboard_privacy(home, log):
    # Only the private fixture home and stderr, never the user's real profile
    # or screenshot artifacts. Match plain and JSON-escaped sample data.
    markers = ("nihao", "youxiku", "你好游戏库", "你好实")
    patterns = [
        v.encode()
        for word in markers
        for v in (word, json.dumps(word, ensure_ascii=True)[1:-1])
    ]

    def check(raw):
        require(
            not any(s in raw.lower() for s in patterns),
            "keyboard sample in log or profile",
        )

    check(log)
    files = 0
    for path in home.rglob("*"):
        if path.is_symlink() or not path.is_file():
            continue
        with path.open("rb") as f:
            tail = b""
            while block := f.read(65536):
                check(tail + block)
                tail = block[-64:]
        files += 1
    return files


def native_focus(tree, pid):
    """Measure the fullscreen game window independently of text-input leave."""

    def views(node):
        if node.get("pid") == pid:
            yield node
        for child in node.get("nodes", []) + node.get("floating_nodes", []):
            yield from views(child)

    matches = list(views(tree))
    if len(matches) != 1:
        return False
    v = matches[0]
    return (
        v.get("focused") is True
        and v.get("fullscreen_mode") in (1, 2)
        and v.get("visible") is True
        and v.get("shell") == "xdg_shell"
        and v.get("app_id") == "org.aurora.Odin3Present"
    )


def check_focus(pid):
    (ipc,) = RUNTIME.glob("sway-ipc.*.sock")
    require(ipc.is_socket() and not ipc.is_symlink(), "invalid private Sway socket")
    tree = json.loads(
        subprocess.check_output(
            [PACKAGE / "libexec/sway/swaymsg", "-s", str(ipc), "-r", "-t", "get_tree"],
            stderr=subprocess.DEVNULL,
            timeout=1,
        )
    )
    require(native_focus(tree, pid), "focused native fullscreen game required")
    return True


def before_menu_snapshot():
    (ipc,) = RUNTIME.glob("sway-ipc.*.sock")
    require(ipc.is_socket() and not ipc.is_symlink(), "invalid private socket")
    outputs = json.loads(
        subprocess.check_output(
            [PACKAGE / "libexec/sway/swaymsg", "-s", str(ipc), "-rt", "get_outputs"],
            stderr=subprocess.DEVNULL,
            timeout=1,
        )
    )
    (screen,) = [
        s for s in outputs if s.get("active") and s.get("name") == "HEADLESS-1"
    ]
    return screen.get("aurora_before_menu")


def stress_trial(args, app, pad, log, out, game_log, env, check=None):
    """Hold one real opaque EGL surface over the demo, with no render loop."""
    server = int(os.environ["AURORA_STRESS_COMPOSITOR"])
    result = {"intervals": {}, "cycles": []}
    game = None
    alternate = None

    def live():
        require(app.poll() is None, "demo exited early")
        if game is not None:
            require(game.poll() is None, "static surface exited early")
        if alternate is not None:
            require(alternate.poll() is None, "second text target exited")
        require(os.fstat(log.fileno()).st_size < 2**22, "oversized trace")

    def sample(phase):
        live()
        targets = {"demo": app.pid, "server": server}
        if game is not None:
            targets["surface"] = game.pid
        a = {k: inspect_process(v) for k, v in targets.items()}
        time.sleep(3)
        live()
        result["intervals"][phase] = {
            k: utilization(a[k], inspect_process(v)) for k, v in targets.items()
        }

    def send(key, label):
        nonlocal alternate
        live()
        cursor = os.fstat(log.fileno()).st_size
        start = time.monotonic_ns()
        if key == b"focus-away":
            require(
                args.text == "change" and alternate is None, "unexpected second window"
            )
            alternate = targets.enter_context(
                running(
                    ["/app/odin3-present", str(args.hz), "10", "4"],
                    env=dict(env, AURORA_PROBE_HOLD="1", AURORA_PROBE_TEXT="1"),
                    stdout=other,
                    stderr=game_log,
                )
            )
        elif key:
            pad.send(key)
        prefix = "ui" if label == "closed" else "present"
        pattern = re.compile(rf"aurora-layer-{prefix}: {label} (\d+)\n".encode("ascii"))

        def matched():
            live()
            raw = os.pread(log.fileno(), 2**18, cursor)
            at = pattern.search(raw)
            if at and int(at[1]) >= start:
                return int(at[1])

        try:
            timeout = 6.5 if not key or key in (b"ime", b"compose", b"focus-away") else 1.5
            at = ready(matched, 9 if label == "plugin" else timeout)
            if label == "plugin":
                result["warming"] = b"aurora-layer-ui: plugin-pending " in os.pread(
                    log.fileno(), 2**18, cursor
                )
        except RuntimeError as error:
            trace = os.pread(log.fileno(), 2**18, cursor)
            labels = re.findall(rb"aurora-layer-probe: ([a-z-]+)", trace)
            raise RuntimeError(
                f"no {label} after {key!r}, observed {labels[-5:]}"
            ) from error
        return at - start

    def released():
        live()
        for path in Path("/proc", str(app.pid), "task").glob("*/comm"):
            with contextlib.suppress(ProcessLookupError, FileNotFoundError):
                if path.read_text().strip() == "odin-layer":
                    return False
        return True

    time.sleep(0.8)
    if not args.pages:
        sample("launcher")
    with (
        contextlib.ExitStack() as targets,
        tempfile.TemporaryFile() as other,
        running(
            ["/app/odin3-present", str(args.hz), "10", "4"],
            env=dict(
                env,
                AURORA_PROBE_HOLD="1",
                AURORA_PROBE_TEXT=str(int(bool(args.text) and args.text != "absent")),
                AURORA_PROBE_PROTECTED=str(int(args.text == "protected")),
                AURORA_PROBE_TEXT_LATE=str(int(args.late_field)),
            ),
            stdout=out,
            stderr=game_log,
        ) as surface,
    ):
        game = surface

        def stationary():
            live()
            return b'{"stationary":true,"fullscreen":true}\n' in os.pread(
                out.fileno(), 1024, 0
            )

        ready(stationary, 3)
        time.sleep(0.5)
        if args.pages:
            # "activate" is confined to the isolated synthetic Decky route.
            # "home" only selects the focused Home entry on the demo drawer.
            result["navigation"] = []
            routes = [
                [
                    (b"guide", "guide"),
                    (b"home", "home"),
                    (b"next", "library"),
                    (b"quick", "system"),
                    (b"next", "performance"),
                    (b"back", "library"),
                    (b"guide", "closed"),
                ],
                [
                    (b"guide", "guide"),
                    (b"home", "home"),
                    (b"next", "library"),
                    (b"prev", "home"),
                    (b"back", "closed"),
                ],
            ]
            if args.before_menu:
                require(
                    before_menu_snapshot() is None, "idle sample must not be published"
                )
                routes = [
                    [
                        (b"quick", "system"),
                        (b"next", "before-menu"),
                        (b"back", "closed"),
                    ]
                ]
            if args.text:
                check_focus(game.pid)
                # The only game and replacement are fixed, disposable sinks.
                # The socket carries stage names, never button IDs or text.
                if args.text in ("absent", "protected"):
                    notice = (
                        "text-waiting" if args.text == "absent" else "text-protected"
                    )
                    routes = [[(b"text", notice), (None, "closed")]]
                else:
                    final = {
                        "submit": b"insert",
                        "cancel": b"back",
                        "change": b"focus-away",
                    }[args.text]
                    routes = [
                        [
                            (b"text", "text-ready"),
                            (b"compose", "text-composed"),
                            (final, "closed"),
                        ]
                    ]
            if args.pinyin:
                routes = [
                    [
                        (b"guide", "guide"),
                        (b"home", "home"),
                        (b"next", "library"),
                        *(
                            (b"ime", "ime-" + stage)
                            for stage in (
                                "open",
                                "word",
                                "commit",
                                "first",
                                "next",
                                "prev",
                                "return",
                                "choice",
                                "erase",
                                "edit",
                                "short",
                                "cancel",
                                "phrase",
                                "enter",
                                "hide",
                                "reopen",
                                "switching",
                                "english",
                                "cyrillic",
                                "chinese",
                                "done",
                            )
                        ),
                        (b"guide", "closed"),
                    ]
                ]
            if args.language:
                # Only the demo title is reachable. The Rust side checks
                # both current page and focused ID before each activation.
                routes = [
                    [
                        (b"guide", "guide"),
                        (b"home", "home"),
                        *(
                            (b"lang", "lang-" + stage)
                            for stage in (
                                "fav",
                                "hidden",
                                "overlay",
                                "open",
                                "default",
                                "en",
                                "ja",
                                "zh",
                                "selected",
                                "tw",
                                "ko",
                                "fr",
                                "ru",
                                "es",
                                "de",
                                "nl",
                                "sp",
                                "pl",
                                "tr",
                                "br",
                                "it",
                                "pt",
                                "ar",
                                "uk",
                                "info",
                            )
                        ),
                        (b"back", "lang-saved"),
                        (b"lang", "lang-selected"),
                        (b"lang-up", "lang-ja"),
                        (b"lang-up", "lang-en"),
                        (b"lang-up", "lang-clear"),
                        (b"lang", "lang-default"),
                        (b"back", "lang-open"),
                        (b"back", "home"),
                        (b"back", "closed"),
                    ]
                ]
            if args.color:
                routes = [
                    [
                        (b"quick", "system"),
                        (b"next", "performance"),
                        (b"panel", "capabilities"),
                        (b"back", "closed"),
                    ]
                ]
            if args.decky:
                require(check is not None, "missing private Decky fixture")
                before = decky_usage(app.pid)
                routes = [[(key.encode("ascii"), label) for key, label in DECKY_ROUTE]]
            for index, route in enumerate(routes):
                for step, (key, label) in enumerate(route):
                    delta = send(key, label)
                    if args.before_menu and label != "closed":
                        observed = before_menu_snapshot()
                        require(
                            observed
                            and observed.get("version") == 1
                            and 1 <= observed["frames"] <= 120
                            and observed["hardware"] == observed["zero_copy"] == 0,
                            "expected an unconfirmed virtual sample",
                        )
                        require(
                            result.setdefault("before_menu", observed) == observed,
                            "sample changed behind menu",
                        )
                    if args.text and label != "closed":
                        check_focus(game.pid)
                    result["navigation"].append([label, round(delta / 1e6, 3)])
                    time.sleep(0.34)
                    if (
                        args.screens
                        and index == 0
                        and (
                            not args.language
                            or label
                            in (
                                "lang-open",
                                "lang-selected",
                                "lang-info",
                                "lang-default",
                                "lang-uk",
                            )
                        )
                        and (
                            not args.pinyin
                            or step in (4, 7, 10, 14, 15, 18, 20, 21, 22)
                        )
                        and (not args.text or label != "closed")
                    ):
                        subprocess.run(
                            [
                                "/app/grim",
                                "-o",
                                "HEADLESS-1",
                                f"/evidence/{label}{step}.png",
                            ],
                            check=True,
                            timeout=2,
                            capture_output=True,
                        )
                ready(released, 1)
                if args.before_menu:
                    require(
                        before_menu_snapshot() is None, "sample retained after closing"
                    )
                result["cycles"].append(inspect_process(app.pid)[0])
            if args.text:

                def events(f):
                    return re.findall(
                        rb'\{"input":"([a-z]+)"\}', os.pread(f.fileno(), 4096, 0)
                    )

                def complete():
                    live()
                    return (args.text != "submit" or b"accepted" in events(out)) and (
                        args.text != "change"
                        or b'"stationary":true' in os.pread(other.fileno(), 4096, 0)
                    )

                ready(complete, 2)
                primary = events(out)
                secondary = events(other)
                require(
                    primary.count(b"accepted") == int(args.text == "submit"),
                    "unexpected insert count",
                )
                require(
                    primary.count(b"entered") >= int(args.text != "absent"),
                    "input did not focus",
                )
                # Sway sends text-input-v3.leave when the input method goes
                # away even if keyboard focus never changed. Assert the tree.
                final = alternate if args.text == "change" else game
                check_focus(final.pid)
                require(
                    args.text != "change" or b"left" in primary,
                    "original field still enabled",
                )
                require(
                    b"accepted" not in secondary, "draft reached replacement window"
                )
                result["text"] = {
                    "case": args.text,
                    "late": args.late_field,
                    "accepted": primary.count(b"accepted"),
                    "field_left": b"left" in primary,
                    "second_entered": b"entered" in secondary,
                    "second_focused": final is alternate,
                    "focus_verified": True,
                }
            if args.pinyin or args.text:
                require(
                    os.environ.get("HOME") == "/tmp/home", "private keyboard test only"
                )
                result["profile_files_checked"] = check_keyboard_privacy(
                    Path("/tmp/home"),
                    os.pread(log.fileno(), os.fstat(log.fileno()).st_size, 0),
                )
            if args.decky:
                after = ready(lambda: decky_released(app.pid, before), 4)
                result["drawer_resources"] = [before, after]
                check()
                result["fixtures_unchanged"] = True
            live()
            print(json.dumps({"result": result}), flush=True)
            return
        sample("covered")
        for i in range(12):
            key, label = (b"quick", "system") if i % 2 else (b"guide", "guide")
            opening = send(key, label)
            if i < 2:
                time.sleep(0.75)
                sample(label)
            else:
                time.sleep(0.22)
            closing = time.monotonic_ns()
            response = send(b"back", "closed")
            ready(released, 1)
            release = time.monotonic_ns() - closing
            time.sleep(0.11)
            result["cycles"].append(
                {
                    "menu": label,
                    "first_present_ns": opening,
                    "close_ack_ns": response,
                    "release_ns": release,
                    "demo": inspect_process(app.pid)[0],
                    "server": inspect_process(server)[0],
                }
            )
        time.sleep(0.5)
        sample("released")
    game = None
    time.sleep(0.7)
    sample("returned")
    result["opening_ms"] = percentiles(
        [row["first_present_ns"] for row in result["cycles"]]
    )
    result["release_ms"] = percentiles([row["release_ns"] for row in result["cycles"]])
    print(json.dumps({"result": result}), flush=True)


def explain_timing(probe, result, args):
    path = SCRIPT.with_name("odin3_compare") / "virtual_timing.py"
    diagnose = runpy.run_path(str(path))["diagnose"]
    return diagnose(probe, dict(
        scope="virtual", report=result, pre_rotate=args.pre_rotate, control_no_menu=args.control
    ))


def client(args):
    sandbox_check()
    display = os.environ["WAYLAND_DISPLAY"]
    require(
        Path(display).name == display and (RUNTIME / display).is_socket(),
        "private display required",
    )
    if args.decky:
        require("AURORA_STRESS_COMPOSITOR" in os.environ, "virtual Decky trial required")
        check = decky_fixture()
    else:
        check = None
    ctrl = RUNTIME / CONTROL
    require(not ctrl.exists(), "stale test socket")
    if args.instant:
        # Confirm that eframe actually loads the preference from a fresh
        # isolated HOME. Do not override application logic via a test flag.
        prefs = Path("/tmp/home/.local/share/steaminrust/app.ron")
        prefs.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        with prefs.open("x") as f:
            f.write('{"prefs":"(bigpicture_instant_menus:true)"}')
    with contextlib.ExitStack() as stack:
        log = stack.enter_context(tempfile.TemporaryFile())
        game_log = stack.enter_context(tempfile.TemporaryFile())
        out = stack.enter_context(tempfile.TemporaryFile())
        scope = {"AURORA_DECKY_FIXTURE": "1"} if args.decky else {}
        if args.menu_trace:
            scope["AURORA_LAYER_TRACE"] = "1"
        if args.text or args.before_menu:
            sockets = [p for p in RUNTIME.glob("sway-ipc.*.sock") if p.is_socket()]
            require(len(sockets) == 1, "private Sway IPC required")
            scope.update(
                AURORA_TEXT_FIXTURE=str(int(bool(args.text))),
                AURORA_BEFORE_MENU_FIXTURE=str(int(args.before_menu)),
                SWAYSOCK=str(sockets[0]),
                AURORA_SWAY_PID=os.environ["AURORA_STRESS_COMPOSITOR"],
            )
        app = stack.enter_context(
            running(
                [PACKAGE / "launch-aurora"],
                env=dict(
                    os.environ,
                    AURORA_MENU_PROBE="1",
                    AURORA_WAYLAND_SESSION="probe",
                    AURORA_COLOR_FIXTURE=str(int(args.color)),
                    AURORA_LANGUAGE_FIXTURE=str(int(args.language)),
                    AURORA_PINYIN_FIXTURE=str(int(args.pinyin)),
                    **scope,
                ),
                stdout=subprocess.DEVNULL,
                stderr=log,
            )
        )

        def menu_ready():
            require(app.poll() is None, "demo exited")
            return ctrl.is_socket()

        ready(menu_ready, 6)
        time.sleep(0.55)
        pad = stack.enter_context(socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM))
        pad.settimeout(1)
        pad.connect(str(ctrl))
        env = dict(
            os.environ,
            AURORA_PROBE_PRE_ROTATE=str(int(args.pre_rotate)),
            AURORA_PROBE_RGBA8=str(int(args.rgba8)),
        )
        if args.stress:
            return stress_trial(args, app, pad, log, out, game_log, env, check)
        game = stack.enter_context(
            running(
                [
                    "/app/odin3-present",
                    str(args.hz),
                    str(5 * args.hz),
                    str(args.hz // 4),
                ],
                env=env,
                stdout=out,
                stderr=game_log,
            )
        )

        def healthy():
            if game.poll() is not None:
                message = os.pread(out.fileno(), 200, 0).decode("ascii", "replace")
                match = re.search(r'"error":"([a-z0-9_]+)"', message)
                raise RuntimeError(
                    "test surface exited: "
                    + (match[1] if match else str(game.returncode))
                )
            require(app.poll() is None, "demo ended during measurement")

        def phase(name):
            healthy()
            print(json.dumps({"phase": name}), flush=True)

        time.sleep(0.96)
        phase("full")
        time.sleep(0.66)
        # A control still checks the complete log for unexpected layers.
        cursor = 0 if args.control else os.fstat(log.fileno()).st_size

        def text():
            return menu_text(log, cursor)

        start = time.monotonic_ns()
        if not args.control:
            pad.send(b"guide")

        def first_menu():
            healthy()
            return first_guide(text(), start, time.monotonic_ns())

        try:
            opened = ready(first_menu, 1) if not args.control else start
        except RuntimeError:
            with contextlib.suppress(RuntimeError, OSError):
                failure = menu_progress(text(), cursor, args.menu_trace)
                print(json.dumps({"guide_wait_failed": failure}), file=sys.stderr, flush=True)
            raise
        time.sleep(0.58)
        phase("menu")
        time.sleep(0.74)
        close_sent = time.monotonic_ns()
        if not args.control:
            pad.send(b"back")

        def layer_gone():
            healthy()
            if "aurora-layer-probe: closed\n" not in text():
                return False
            for p in Path("/proc", str(app.pid), "task").glob("*/comm"):
                with contextlib.suppress(FileNotFoundError, ProcessLookupError):
                    if p.read_text().strip() == "odin-layer":
                        return False
            return True

        if args.control:
            time.sleep(0.30)
        else:
            ready(layer_gone, 1)
        closed = time.monotonic_ns()
        time.sleep(0.52)
        phase("resumed")
        require(game.wait(timeout=5) == 0, "test surface failed")
        out.seek(0)
        probe = json.load(out)
        result = summarize(
            probe, [start, opened, close_sent, closed],
            collect_keys=args.flips, control=args.control,
        )
        if args.explain_timing:
            # Replay only after the measured client has exited. The raw rows
            # stay in this private process and never leave its namespace.
            result["virtual_timing"] = explain_timing(probe, result, args)
        if args.rgba8:
            require(
                result["rgb_bits"] == [8, 8, 8] and result["alpha_bits"] == 8,
                "missing exact RGBA8888 probe",
            )
        # The probe already asks wp_presentation for feedback on the layer.
        # Keep timestamps only, never introduce extra wakeups or scene damage.
        stamps = [
            int(t) for t in GUIDE_PRESENT.findall(text())
        ]
        require(
            (not stamps) if args.control else stamps and stamps[0] == opened,
            "unexpected Guide presentation",
        )
        result["guide_present_ns"] = stamps
        if args.menu_trace:
            # Keep this diagnostic run separate from uninstrumented timings.
            result["guide_trace"] = menu_progress(text(), cursor, True)
        result["release"] = release_metrics(text(), close_sent, closed)
        if args.control:
            require(result["release"] is None, "unexpected control layer release")
        result["idle_repaints"] = {
            "submitted": text().count("aurora-layer-idle: submit "),
            "unchanged": text().count("aurora-layer-idle: unchanged "),
            "sources": sorted(
                set(
                    re.findall(
                        r'aurora-layer-idle: \w+ Some\(\("([a-zA-Z0-9_]+\.rs)", (\d+)\)\)',
                        text(),
                    )
                )
            ),
        }
        print(json.dumps({"result": result}), flush=True)


def bind_jay(cmd, root, digest):
    """Expose card identity to Jay's enumeration, never the primary device."""
    binary = root / "jay-virtual"
    require(
        binary.resolve(strict=True) == binary
        and binary.is_file()
        and binary.stat().st_size <= 96 * 1024**2
        and hashlib.sha256(binary.read_bytes()).hexdigest() == digest,
        "unexpected Jay lab artifact",
    )
    card = Path("/sys/class/drm/card1")
    render = Path("/sys/class/drm/renderD128")
    node = card.resolve(strict=True)
    require(
        node.name == "card1"
        and node.parent == render.resolve(strict=True).parent
        and (node / "dev").read_text().strip() == "226:1",
        "unexpected virtual device metadata",
    )
    cmd.extend(
        [
            "--ro-bind",
            str(binary),
            "/app/jay-virtual",
            "--symlink",
            str(node),
            str(card),
            "--symlink",
            str(node),
            "/sys/dev/char/226:1",
            "--dir",
            "/sys/bus/drm/devices",
        ]
    )


def start_jay(config, env):
    sandbox_check()
    require(
        list(Path("/dev/dri").iterdir()) == [Path("/dev/dri/renderD128")],
        "lab needs only a render node",
    )
    dest = config / "jay"
    dest.mkdir()
    with (dest / "config.toml").open("x") as file:
        # Jay allows one fullscreen window per workspace. Keep the
        # disposable launcher available on its own workspace so the
        # subsequent test client can acquire true fullscreen.
        file.write(
            "[xwayland]\nenabled=false\n\n[[windows]]\n"
            'match.app-id = "SteamInRust"\nmatch.fullscreen = true\n'
            'action = {type = "move-to-workspace", name = "home"}\n'
        )
    env["JAY_ODIN_VIRTUAL_GBM"] = "1"
    return ["/app/jay-virtual", "run", "--backends", "headless"]


def configure_jay(display, hz):
    env = dict(os.environ, WAYLAND_DISPLAY=display)
    binary = "/app/jay-virtual"
    output = ["output", "VO-odin"]
    for flags in (
        ["virtual-output", "create", "odin"],
        [*output, "enable"],
        [*output, "mode", "1080", "1920", str(hz)],
        [*output, "transform", "rotate-270"],
    ):
        done = subprocess.run(
            [binary, "randr", *flags],
            check=False,
            env=env,
            capture_output=True,
            text=True,
            timeout=3,
        )
        require(
            not done.returncode and not done.stderr.strip(),
            "Jay virtual output: " + done.stderr[-256:],
        )
    files = list((Path.home() / ".local/share/jay/logs/jay").glob("jay-*.txt"))
    require(
        len(files) == 1
        and "Odin virtual GBM enabled on renderD128"
        in files[0].read_text(errors="replace"),
        "no render-only adapter",
    )


def sandbox(root, args, display=None):
    # In a rehearsal, both sides live in this namespace. On a panel run only
    # bind the private compositor socket. No login profiles, other display
    # sockets, gamepads, KMS, system D-Bus or network reach the test client.
    tools = runpy.run_path(str(SCRIPT.with_name("odin3-wayland-probe.py")))
    cmd = tools["isolation"]()
    if args.compositor == "jay-virtual":
        require(not display and args.rehearse, "Jay only supports a private rehearsal")
        bind_jay(cmd, root, args.jay_sha256)
    for f, dest in [
        (SCRIPT, "/app/test.py"),
        (SCRIPT.with_name("odin3-wayland-probe.py"), "/app/odin3-wayland-probe.py"),
        (root / "Aurora", "/app/Aurora"),
        (root / "odin3-present", "/app/odin3-present"),
    ]:
        require(f.resolve(strict=True) == f, "invalid test artifact")
        cmd += ["--ro-bind", str(f), dest]
    if args.explain_timing:
        timing = SCRIPT.with_name("odin3_compare") / "virtual_timing.py"
        require(not display and args.rehearse and timing.is_file() and not timing.is_symlink(),
                "virtual timing needs its offline analyzer")
        cmd += ["--ro-bind", str(timing), "/app/odin3_compare/virtual_timing.py"]
    if args.color:
        fixture = root / "color.json"
        require(
            fixture.is_file()
            and not fixture.is_symlink()
            and fixture.stat().st_size <= 256 * 1024,
            "expected recorded color inventory",
        )
        cmd += ["--ro-bind", str(fixture), "/app/color.json"]
    env = {
        "HOME": "/tmp/home",
        "XDG_RUNTIME_DIR": str(RUNTIME),
        "XDG_CONFIG_HOME": "/tmp/home/.config",
        "USER": "probe",
        "LC_ALL": "C.UTF-8",
        "PATH": "/usr/bin:/bin",
        "XDG_SESSION_TYPE": "wayland",
        "AURORA_ISOLATED_PROBE": "1",
        "KWIN_RENDER_NODES": "/dev/dri/renderD128",
        "QT_QPA_PLATFORM": "wayland",
        "DISABLE_LSFG_SGSR": "1",
        "VK_DRIVER_FILES": "/usr/share/vulkan/icd.d/freedreno_icd.aarch64.json",
    }
    if args.screens:
        require(
            not display and args.rehearse and args.pages,
            "screens require a private virtual rehearsal",
        )
        grim = root / "grim"
        require(grim.is_file() and not grim.is_symlink(), "missing test capture tool")
        evidence = tempfile.mkdtemp(prefix="menu-probe-", dir=root)
        print(Path(evidence).name, file=sys.stderr, flush=True)
        cmd += ["--ro-bind", str(grim), "/app/grim", "--bind", evidence, "/evidence"]
    if display:
        cmd += [
            "--dir",
            str(RUNTIME),
            "--ro-bind",
            str(display),
            str(RUNTIME / "wayland-0"),
        ]
        env["WAYLAND_DISPLAY"] = "wayland-0"
    for k, v in env.items():
        cmd += ["--setenv", k, v]
    boot = """set -eu
umask 077
mkdir -p /tmp/run /tmp/home/.config /tmp/work /var/tmp /var/lib/dbus
dbus-uuidgen --ensure=/etc/machine-id
echo "probe:x:$(id -u):$(id -g)::/tmp/home:/bin/sh" > /etc/passwd
echo "probe:x:$(id -g):" > /etc/group
cd /tmp/work
exec dbus-run-session -- /usr/bin/python3 /app/test.py "$@"
"""
    return cmd + [
        "/bin/sh",
        "-c",
        boot,
        "probe",
        "/app",
        "--client" if display else "--headless",
        *switches(args),
    ]


def switches(args):
    return (
        [args.compositor, "--hz", str(args.hz)]
        + (["--pre-rotate"] if args.pre_rotate else [])
        + (["--rgba8"] if args.rgba8 else [])
        + (["--menu-trace"] if args.menu_trace else [])
        + (["--jay-sha256", args.jay_sha256] if args.jay_sha256 else [])
        + ["--lab", args.lab]
        + (["--stress"] if args.stress else [])
        + (["--instant"] if args.instant else [])
        + (["--pages"] if args.pages else [])
        + (["--screens"] if args.screens else [])
        + (["--decky"] if args.decky else [])
        + (["--color"] if args.color else [])
        + (["--language"] if args.language else [])
        + (["--pinyin"] if args.pinyin else [])
        + (["--text", args.text] if args.text else [])
        + (["--late-field"] if args.late_field else [])
        + (["--before-menu"] if args.before_menu else [])
        + (["--flips"] if args.flips else [])
        + (["--virtual-hz", str(args.virtual_hz)] if args.virtual_hz else [])
        + (["--control"] if args.control else [])
        + (["--explain-timing"] if args.explain_timing else [])
    )


def panel_brightness():
    (path,) = Path("/sys/class/backlight").glob("*/brightness")
    raw = int(path.read_text())
    maximum = int((path.parent / "max_brightness").read_text())
    require(0 < raw <= maximum, "expected a lit panel")
    return raw / maximum


def mode_rate(mode):
    """Keep only native progressive DSI timings from odin3-planes."""
    require(isinstance(mode, dict) and mode.keys() == {
        "width", "height", "refresh_mhz", "clock_khz", "htotal", "vtotal"
    } and all(type(v) is int and 0 < v < 2**32 for v in mode.values()),
            "invalid panel timing")
    h, v = mode["htotal"], mode["vtotal"]
    require(mode["width"] == 1080 and mode["height"] == 1920
            and 1080 <= h <= 65535 and 1920 <= v <= 65535
            and mode["refresh_mhz"] == (mode["clock_khz"] * 1_000_000 // h + v // 2) // v,
            "inconsistent panel timing")
    return mode["refresh_mhz"]


def observed_mode(snapshot):
    modes = snapshot["advertised"]
    require(isinstance(modes, list) and 1 <= len(modes) <= 128, "no native panel modes")
    for mode in modes:
        mode_rate(mode)
    active = snapshot["active"]
    mode_rate(active)
    require(active in modes, "current mode is not advertised")
    return active


def panel_rate(root, hz):
    # A disconnected preflight may have saved the actual native millihertz.
    # Never synthesize a custom timing. Without a snapshot, keep the legacy
    # nominal request and still verify the active CRTC during the trial.
    path = root / "panel-modes.json"
    if not path.exists():
        return None
    require(path.is_file() and not path.is_symlink() and path.stat().st_size <= 65536,
            "invalid panel mode snapshot")
    data = json.loads(path.read_bytes())
    observed_mode(data)
    rates = {m["refresh_mhz"] for m in data["advertised"] if abs(m["refresh_mhz"] - hz * 1000) < 500}
    require(len(rates) == 1, "no unique advertised panel rate")
    return rates.pop()


class PanelNotReady(RuntimeError):
    """A missing live read may be transient only before the timed trial."""


def active_panel_mode(root, timeout=2):
    result = subprocess.run([root / "odin3-planes", "--panel-modes"],
                            capture_output=True, timeout=timeout, check=False)
    # Never relay the helper's raw stderr. An existing binary reports no
    # details for missing plane resources or a disconnected/invalid CRTC.
    if result.returncode == 1:
        if result.stderr.startswith(b"open DRM:"):
            raise RuntimeError("panel DRM open failed")
        if result.stderr.startswith(b"Requires a running DRM session and atomic properties."):
            raise PanelNotReady("panel DRM master or atomic properties unavailable")
        if not result.stderr:
            raise PanelNotReady("panel resources or active timing unavailable")
    require(result.returncode == 0, "panel timing helper rejected probe")
    require(0 < len(result.stdout) <= 65536, "panel timing unavailable")
    return observed_mode(json.loads(result.stdout))


def initial_panel_mode(root, hz, server):
    # A successful Wayland round trip does not guarantee that the first
    # atomic commit has completed. Require two matching live readings.
    end = time.monotonic() + 2
    previous = None
    reason = "panel timing not stable"
    for attempt in range(16):
        if attempt:
            if end - time.monotonic() <= 0.075:
                break
            time.sleep(0.075)
        require(server.poll() is None, "compositor exited before panel measurement")
        left = end - time.monotonic()
        if left <= 0:
            break
        try:
            current = active_panel_mode(root, timeout=left)
        except PanelNotReady as error:
            previous, reason = None, str(error)
            continue
        if abs(current["refresh_mhz"] - hz * 1000) >= 500:
            previous, reason = None, "panel did not select the requested refresh rate"
            continue
        if current == previous:
            return verify_panel_mode(previous, current, hz)
        previous, reason = current, "panel timing not stable"
    raise RuntimeError(reason)


def verify_panel_mode(before, after, hz):
    require(mode_rate(before) == mode_rate(after) and before == after,
            "panel mode changed during trial")
    require(type(hz) is int and hz in (60, 120)
            and abs(before["refresh_mhz"] - hz * 1000) < 500,
            "panel did not select the requested refresh rate")
    return before


def seed_kwin(original, target, hz, brightness, native_mhz=None):
    require(
        original.is_file()
        and not original.is_symlink()
        and original.stat().st_size < 256 * 1024,
        "missing trusted KWin output snapshot",
    )
    data = json.loads(original.read_bytes())
    (outputs,) = [group["data"] for group in data if group["name"] == "outputs"]
    (selected,) = [x for x in outputs if x.get("connectorName") == "DSI-1"]
    require(hz in (60, 120), "unsupported panel mode")
    saved = selected["mode"]
    if "cvt" in saved:
        # KWin 6.8 also serializes native DRM timings as cvt. Request an
        # advertised mode via readLegacyMode, never retime the saved clock.
        timing = saved["cvt"]
        require(
            isinstance(timing, dict)
            and set(saved) <= {"cvt", "flags"}
            and type(saved.get("flags")) is int
            and saved["flags"] in (0, 1)  # native or Preferred
            and type(timing.get("clock")) is int
            and timing["clock"] > 0
            and (timing.get("hdisplay"), timing.get("vdisplay")) == (1080, 1920),
            "unsupported KWin DRM timing",
        )
        selected["mode"] = mode = {"width": 1080, "height": 1920}
    else:
        mode = saved.get("basic", saved)
    require(
        [mode["width"], mode["height"]] == [1080, 1920]
        and selected["transform"] in ("Rotated270", "Rotated90"),
        "unexpected panel output",
    )
    selected["scale"] = 1.0
    selected["autoRotation"] = "Never"
    if native_mhz is not None:
        require(type(native_mhz) is int and abs(native_mhz - hz * 1000) < 500,
                "mismatched native rate")
        # Match an advertised mode by size/rate even if the saved selection
        # used a different Preferred flag or a detailed timing block.
        selected["mode"] = {"width": 1080, "height": 1920, "refreshRate": native_mhz}
    else:
        mode["refreshRate"] = hz * 1000
    # Do not apply a stale desktop brightness when starting a temporary session.
    require(0 < brightness <= 1, "invalid panel brightness")
    selected["brightness"] = brightness
    with target.open("x", encoding="utf8") as f:
        json.dump(data, f)


def virtual_tools():
    return runpy.run_path(str(SCRIPT.with_name("odin3-wayland-probe.py")))


def compositor(args, root, env):
    physical = args.panel
    config = Path(env["XDG_CONFIG_HOME"])
    if args.compositor == "jay-virtual":
        require(not physical, "Jay experiment is virtual only")
        return start_jay(config, env)
    if args.compositor == "kwin":
        if physical:
            seed_kwin(
                root / "kwin-panel.json",
                config / "kwinoutputconfig.json",
                args.hz,
                panel_brightness(),
                native_mhz=panel_rate(root, args.hz),
            )
        else:
            virtual_tools()["seed_virtual_kwin"](
                config / "kwinoutputconfig.json", args.hz
            )
        return [
            "/usr/bin/kwin_wayland",
            *(
                ["--drm"]
                if physical
                else ["--virtual", "--width", "1080", "--height", "1920"]
            ),
            "--no-lockscreen",
            "--no-global-shortcuts",
            "--no-kactivities",
            "--socket",
            "wayland-kwin-test",
        ]
    lib = root / "Aurora/libexec" / ("sway" if args.lab == "stock" else "sway-rotation")
    env["WLR_RENDERER"] = "vulkan" if args.compositor == "sway-vk" else "gles2"
    env["WLR_XWAYLAND"] = "/nonexistent"
    if args.lab != "stock":
        require((lib / "libwlroots-0.20.so").is_file(), "missing lab library")
        env["LD_LIBRARY_PATH"] = str(lib)
        if args.lab == "on":
            env["WLR_ODIN_SCANOUT_ROTATION"] = "1"
    if physical:
        if args.flips:
            env["WLR_ODIN_TRACE_FLIPS"] = "1"
        env.update(
            WLR_BACKENDS="drm,libinput",
            WLR_LIBINPUT_NO_DEVICES="1",
            WLR_DRM_DEVICES="/dev/dri/card1",
            LIBSEAT_BACKEND="seatd",
        )
    else:
        env.update(
            WLR_BACKENDS="headless",
            WLR_RENDER_DRM_DEVICE="/dev/dri/renderD128",
            WLR_HEADLESS_OUTPUTS="1",
        )
    p = config / "sway-test.conf"
    conn = "DSI-1" if physical else "HEADLESS-1"
    with p.open("x", encoding="utf8") as f:
        f.write(
            "xwayland disable\nswaybg_command -\ndefault_border none\ndefault_floating_border none\nfocus_follows_mouse no\n"
        )
        f.write(
            "for_window [tiling] fullscreen enable\nseat * hide_cursor 10\ninput * events disabled\n"
        )
        refresh = getattr(args, "virtual_hz", None) or args.hz
        f.write(f"output {conn} mode 1080x1920@{refresh}Hz transform 90 scale 1\n")
    return [lib / "sway", "-d", "-c", p]


def jay_child(parent, pid, proc_root=Path("/proc")):
    """Jay forks its Wayland server. Verify the direct parent and both images."""
    server = proc_root / str(pid)
    owner = proc_root / str(parent)
    expected = b"/app/jay-virtual\0run\0--backends\0headless\0"
    return f"PPid:\t{parent}" in (server / "status").read_text().splitlines() and all(
        Path(os.readlink(p / "exe")) == Path("/app/jay-virtual")
        and (p / "cmdline").read_bytes() == expected
        for p in (owner, server)
    )


def sync_display(peer, deadline):
    # wl_display.sync(new_id=2) and wl_callback.done, before binding any
    # globals. A listening socket alone does not imply a running event loop.
    def limit():
        remaining = deadline - time.monotonic()
        require(remaining > 0, "display startup deadline reached")
        peer.settimeout(remaining)

    limit()
    peer.sendall(struct.pack("=III", 1, 12 << 16, 2))
    reply = bytearray()
    while len(reply) < 12:
        limit()
        data = peer.recv(12 - len(reply))
        require(data, "display closed during startup sync")
        reply.extend(data)
    require(struct.unpack_from("=II", reply) == (2, 12 << 16),
            "unexpected display startup acknowledgement")


def verified_socket(runtime, proc, *, jay=False, sync_deadline=None):
    require(proc.poll() is None, "compositor exited")
    for p in runtime.glob("wayland-*"):
        # Jay also creates a private .jay control socket.
        if p.name.endswith(".jay"):
            continue
        try:
            if p.is_symlink() or not p.is_socket() or p.stat().st_uid != os.geteuid():
                continue
        except FileNotFoundError:
            continue
        with socket.socket(socket.AF_UNIX) as peer:
            peer.settimeout(0.6)
            try:
                peer.connect(str(p))
            except (FileNotFoundError, ConnectionRefusedError):
                continue
            pid, uid, _ = struct.unpack(
                "3i", peer.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12)
            )
            require(
                uid == os.geteuid()
                and (jay_child(proc.pid, pid) if jay else pid == proc.pid),
                "unexpected compositor owner",
            )
            if sync_deadline is not None:
                sync_display(peer, sync_deadline)
            return (p, pid) if jay else p
    return None


def planes(root):
    for _ in range(3):
        p = subprocess.run(
            [root / "odin3-planes"], timeout=1, check=False, capture_output=True
        )
        if p.returncode == 0:
            rows = [json.loads(r) for r in p.stdout.splitlines()]
            if rows and all(r["stable"] for r in rows):
                return rows
        time.sleep(0.025)
    return []


def trace_summary(log):
    # wlroots 0.20.2 emits only a transition, not one message per frame.
    # Unknown is distinct from disabled. Do not carry evidence across a gap.
    if os.fstat(log.fileno()).st_size > 8 * 1024 * 1024:
        return None
    data = os.pread(log.fileno(), 8 * 1024 * 1024, 0)
    decisions = re.findall(
        rb"wlr_scene\.c:\d+[^\n]{0,24}Direct scan-out (enabled|disabled)\b", data
    )
    masks = re.findall(
        rb"Odin primary (\d+) committed rotation mask (0x[0-9a-f]+)", data
    )
    return {
        "direct": decisions[-1] == b"enabled" if decisions else None,
        "transitions": len(decisions),
        "rotation": [int(masks[-1][0]), int(masks[-1][1], 16)] if masks else None,
        "failed": data.count(b"Disabling Odin rotation after failed commit"),
    }


def panel_sample(rows, buffer, transform, window):
    """Classify one KMS observation, without attributing an FB to a process."""
    # A DRM plane cannot be attached to two outputs in one snapshot.
    if (type(transform) is not int
            or any(type(p.get(k)) is not int or not 0 < p[k] < 2**32
                   for p in rows for k in ("panel_crtc", "crtc", "plane"))
            or len({p["plane"] for p in rows}) != len(rows)):
        return "unknown", None
    controllers = {p.get("panel_crtc") for p in rows}
    if len(controllers) != 1 or not all(controllers):
        return "unknown", None
    attached = [p for p in rows if p.get("crtc") in controllers]
    if not attached or not all(
        r.get("stable") is True and type(r.get("t_ns")) is int
        and window[0] <= r["t_ns"] <= window[1] and "type" in r for r in attached
    ):
        return "unknown", None
    if any(p["type"] == "overlay" for p in attached):
        return "overlay", None
    primary = [p for p in attached if p["type"] != "cursor"]
    # Some Qualcomm sessions expose several planes of type PRIMARY on
    # the same CRTC. Never pick the first or assume a fixed id is the game.
    if sum(p["type"] == "primary" for p in primary) > 1:
        return "multiple-primaries", None
    if len(primary) != 1 or primary[0]["type"] != "primary":
        return "unknown", None
    p = primary[0]
    if p.get("alpha") not in (None, 65535):
        return "blended", None
    if (not p.get("buffer") or not p.get("fourcc")
            or type(p.get("fb")) is not int or not 0 < p["fb"] < 2**32
            or type(p.get("rotation_mask")) is not int
            or any(not isinstance(p.get(k), list) or any(type(v) not in (int, float) for v in p[k])
                   for k in ("source_xywh", "origin", "destination"))):
        return "unknown", None
    if (
        p["buffer"] != buffer
        or p["source_xywh"] != [0, 0, *buffer]
        or p.get("origin") != [0, 0]
        or p["destination"] != [1080, 1920]
    ):
        return "different", None
    # A quarter-turn swaps the native landscape dimensions. Pre-rotated
    # buffers already match the panel and need the identity KMS transform.
    if buffer == [1920, 1080] and transform == 0 and p["rotation_mask"] in (2, 8):
        kind = "rotated-primary"
    elif buffer == [1080, 1920] and transform in (1, 3) and p["rotation_mask"] == 1:
        kind = "pre-rotated-primary"
    else:
        return "different", None
    return kind, (
        p["crtc"],
        p["plane"],
        p["rotation_mask"],
        p["fourcc"],
        p.get("modifier"),
        p["fb"],
    )


def parse_flips(raw):
    """Index the lab's page-flip completions, never a submitted TEST_ONLY."""
    flips = {}
    # Key by both fields carried by wp_presentation; sequence wraps and
    # different CRTCs can have identical counters. Refuse duplicate records.
    for line in raw.splitlines():
        match = re.search(
            r"\bOdin flip (\d{1,10}) (\d{1,20}) (\d{1,10}) (\d{1,10}) (\d{1,10}) (\d{1,10})\s*$",
            line,
        )
        if not match:
            continue
        seq, at, crtc, plane, fb, request = map(int, match.groups())
        if not (
            0 < seq < 2**32
            and 0 < at < 2**63
            and at % 1000 == 0
            and all(0 < n < 2**32 for n in (crtc, plane, fb))
            and request in (0, 2, 8)
        ):
            continue
        key = (crtc, seq, at)
        flips[key] = None if key in flips else (plane, fb, request)
    return flips


def join_flips(records, feedback, flips, hz):
    """Corroborate kernel completion metadata without claiming ownership.

    DRM plane attributes can reflect the next queued frame. Consider the nearest
    flip on either side within one and a half periods, but require a single
    plausible completion and exact client feedback (sequence, timestamp).
    Older summaries cannot establish that uniqueness without replaying raw data.
    """
    controllers = {p.get("panel_crtc") for rec in records for p in rec["planes"]}
    if (len(controllers) != 1 or not all(controllers) or not feedback
            or type(hz) is not int or hz <= 0):
        return {"state": "incomplete"}
    (crtc,) = controllers
    # Snapshot neighbours must come from the entire panel timeline. A flip
    # without client feedback still separates two client presentations.
    timeline = sorted((at, seq) for controller, seq, at in flips if controller == crtc)
    times = [at for at, _ in timeline]
    by_time = Counter(times)
    by_seq = Counter(seq for _, seq in timeline)
    frames = []
    duplicate = 0
    seen_seq = set()
    seen_time = set()
    for seq, at in feedback:
        if type(seq) is not int or type(at) is not int:
            return {"state": "incomplete"}
        key = (crtc, seq, at)
        if (seq in seen_seq or at in seen_time or by_seq[seq] > 1 or by_time[at] > 1
                or (key in flips and flips[key] is None)):
            duplicate += 1
        elif key in flips:
            frames.append((at, *flips[key]))
        seen_seq.add(seq)
        seen_time.add(at)
    ids = {p for _, p, _, _ in frames}
    buffers = {fb for _, _, fb, _ in frames}
    rotations = {req for *_, req in frames}
    snapshots = 0
    last_stamp = 0
    if len(ids) == 1:
        (plane,) = ids
        matched = {f[0] for f in frames}
        first_at, last_at = frames[0][0], frames[-1][0]
        for rec in records:
            selected = [
                p
                for p in rec["planes"]
                if p.get("crtc") == crtc
                and p.get("plane") == plane
                and p.get("type") == "primary"
            ]
            if (len(selected) != 1 or selected[0].get("stable") is not True
                    or type(selected[0].get("t_ns")) is not int):
                continue
            p = selected[0]
            stamp = p["t_ns"]
            if stamp <= last_stamp:
                continue
            last_stamp = stamp
            if not first_at <= stamp <= last_at:
                continue
            pos = bisect_right(times, stamp)
            candidates = []
            for i in (pos - 1, pos):
                if not 0 <= i < len(timeline):
                    continue
                at, seq = timeline[i]
                if abs(stamp - at) * hz > 1_500_000_000:
                    continue
                flip = flips[(crtc, seq, at)]
                # Ambiguous metadata and matching non-client flips might also
                # explain the sample. Only a uniquely matched client flip counts.
                if flip is None or by_time[at] != 1:
                    candidates.append(False)
                    continue
                flip_plane, fb, request = flip
                if (flip_plane == plane and fb == p.get("fb")
                        and (request or 1) == p.get("rotation_mask")):
                    candidates.append(at in matched)
            if candidates == [True]:
                snapshots += 1
    # DRM vblank counters may skip or wrap, but cannot run backwards.
    backwards = any(not 0 < ((b[0] - a[0]) & 0xffffffff) < 2**31
                    for a, b in zip(feedback, feedback[1:]))
    if (duplicate or backwards or len(ids) > 1 or len(rotations) > 1
            or any(b[0] <= a[0] for a, b in zip(frames, frames[1:]))):
        state = "conflicting"
    elif len(frames) != len(feedback) or len(records) < 3 or len(buffers) < 2:
        state = "incomplete"
    elif snapshots != len(records):
        state = "unconfirmed"
    else:
        state = "aligned"
    return {
        "state": state,
        "matched": len(frames),
        "expected": len(feedback),
        "duplicate": duplicate,
        "snapshots": snapshots,
        "planes": sorted(ids),
        "framebuffers": len(buffers),
        "requested_rotation": sorted(rotations),
    }


def evidence(result, flips=None):
    """Report agreement among independent indicators, never a guessed pass.

    Without a flip trace, primary-consistent only describes sampled plane
    corroboration; it is not a verified per-frame direct-scanout verdict.
    """
    if result["scope"] != "panel":
        return {"scope": "virtual", "physical": None}
    report = result["report"]
    stages = {}
    for stage in PHASES:
        phase = report["phases"][stage]
        records = result["observations"][stage]
        samples = [
            panel_sample(
                x["planes"],
                report["buffer"],
                report["wl_transform"],
                phase["window_ns"],
            )
            for x in records
        ]
        types = [kind for kind, _ in samples]
        signatures = [tag[:-1] for _, tag in samples if tag is not None]
        fbs = {tag[-1] for _, tag in samples if tag is not None}
        stamps = [p["t_ns"] for rec in records for p in rec["planes"]
                  if p.get("type") == "primary" and p.get("crtc") == p.get("panel_crtc")
                  and "t_ns" in p]
        consistent = (
            len(samples) >= 3
            and len(signatures) == len(samples)
            and len(set(signatures)) == 1
            and len(fbs) >= 2
            and len(stamps) == len(samples)
            and all(a < b for a, b in zip(stamps, stamps[1:]))
            and ("pre_rotate" not in result
                 or result["pre_rotate"] is (types[0] == "pre-rotated-primary"))
        )
        decisions = [x["scene"]["direct"] for x in records if x["scene"] is not None]
        if not phase["zero"]:
            verdict = "no-zero-copy"
        elif phase["zero"] != phase["presented"]:
            verdict = "intermittent"
        elif "overlay" in types:
            verdict = "overlay-present"
        elif "multiple-primaries" in types:
            verdict = "ambiguous-primary"
        elif "blended" in types:
            verdict = "blended"
        elif False in decisions or any(
            x["scene"] and x["scene"].get("failed", 0) for x in records
        ):
            verdict = "conflicting"
        elif (
            consistent
            and phase["longest_zero"] >= report["streak_frames"]
            and phase["hardware"] == phase["presented"]
            and not phase["timed_out"]
            and not phase.get("discarded", 0)
            and phase.get("submitted", phase["presented"]) == phase["presented"]
        ):
            verdict = "primary-consistent"
        else:
            verdict = "insufficient"
        trace = None
        if flips is not None:
            keys = phase.get("_feedback", [])
            trace = join_flips(records, keys, flips, report["hz"])
            if trace["state"] == "aligned" and (
                trace["expected"] != phase["presented"]
                or [keys[0][1], keys[-1][1]] != phase["window_ns"]
            ):
                trace["state"] = "incomplete"
            if verdict == "primary-consistent" and trace["state"] != "aligned":
                verdict = "trace-" + trace["state"]
        stages[stage] = {
            **({"flip_trace": trace} if trace is not None else {}),
            "verdict": verdict,
            "samples": types,
            "framebuffers": len(fbs),
            "scene_direct": decisions
            if any(d is not None for d in decisions)
            else None,
        }
    return {"scope": "panel", "physical": stages}


def resources(pid, proc=Path("/proc")):
    base = proc / str(pid)
    fields = (base / "stat").read_text().rsplit(")", 1)[1].split()
    # KWin may hold DRM scheduling capabilities and deny even its parent's
    # smaps_rollup read. This optional metric must not abort KMS sampling.
    try:
        smaps = (base / "smaps_rollup").read_text()
    except PermissionError:
        smaps = ""
    pss = next(
        (int(l.split()[1]) for l in smaps.splitlines() if l.startswith("Pss:")), None
    )
    return {
        "time_ns": time.monotonic_ns(),
        "ticks": int(fields[11]) + int(fields[12]),
        "pss_kb": pss,
    }


BATTERY_STATUSES = frozenset(
    {"Discharging", "Charging", "Full", "Not charging", "Unknown"}
)


def _read_int(path):
    try:
        return int(path.read_text(encoding="ascii", errors="ignore").strip())
    except (OSError, ValueError):
        return None


def _median_valid(values, digits=3):
    clean = sorted(
        v for v in values if type(v) in (int, float) and math.isfinite(v)
    )
    if not clean:
        return None
    mid = len(clean) // 2
    val = clean[mid] if len(clean) % 2 else (clean[mid - 1] + clean[mid]) / 2.0
    return round(val, digits)


def read_system_cpu_ticks(proc_stat=Path("/proc/stat")):
    try:
        first = proc_stat.read_text(encoding="ascii", errors="ignore").splitlines()[0]
    except (OSError, IndexError):
        return None
    parts = first.split()
    if len(parts) < 5 or parts[0] != "cpu":
        return None
    try:
        nums = [int(x) for x in parts[1:]]
    except ValueError:
        return None
    idle = nums[3] + (nums[4] if len(nums) > 4 else 0)
    return sum(nums), idle


def read_ram_telemetry(pid=None, proc=Path("/proc")):
    total_kb = avail_kb = rss_kb = None
    with contextlib.suppress(OSError):
        for line in (proc / "meminfo").read_text(encoding="ascii", errors="ignore").splitlines():
            if line.startswith("MemTotal:"):
                parts = line.split()
                if len(parts) >= 2 and parts[1].isdigit():
                    total_kb = int(parts[1])
            elif line.startswith("MemAvailable:"):
                parts = line.split()
                if len(parts) >= 2 and parts[1].isdigit():
                    avail_kb = int(parts[1])
    if pid is not None:
        with contextlib.suppress(OSError):
            for line in (proc / str(pid) / "status").read_text(
                encoding="ascii", errors="ignore"
            ).splitlines():
                if line.startswith("VmRSS:"):
                    parts = line.split()
                    if len(parts) >= 2 and parts[1].isdigit():
                        rss_kb = int(parts[1])
                    break
    used_mib = (
        round((total_kb - avail_kb) / 1024.0, 1)
        if total_kb is not None and avail_kb is not None and total_kb >= avail_kb
        else None
    )
    return {
        "system_total_mib": round(total_kb / 1024.0, 1) if total_kb is not None else None,
        "system_used_mib": used_mib,
        "compositor_rss_mib": round(rss_kb / 1024.0, 2) if rss_kb is not None else None,
    }


def read_gpu_telemetry(sys_class=Path("/sys/class")):
    busy_pct = None
    freq_mhz = None
    source = None
    # 1. Standard DRM GPU busy percent (Freedreno/MSM and upstream DRM drivers).
    with contextlib.suppress(OSError):
        for card in sorted((sys_class / "drm").glob("card[0-9]*/device/gpu_busy_percent")):
            val = _read_int(card)
            if val is not None and 0 <= val <= 100:
                busy_pct = float(val)
                source = "drm"
                break
    # 2. Qualcomm KGSL sysfs (Adreno downstream/hybrid kernels).
    kgsl = sys_class / "kgsl/kgsl-3d0"
    if kgsl.is_dir():
        if busy_pct is None:
            with contextlib.suppress(OSError, ValueError):
                parts = (kgsl / "gpubusy").read_text(encoding="ascii", errors="ignore").split()
                if len(parts) >= 2:
                    busy, total = int(parts[0]), int(parts[1])
                    if total > 0 and 0 <= busy <= total:
                        busy_pct = round(100.0 * busy / total, 2)
                        source = "kgsl"
        if busy_pct is None:
            val = _read_int(kgsl / "gpu_busy_percentage")
            if val is not None and 0 <= val <= 100:
                busy_pct = float(val)
                source = "kgsl"
        clk = _read_int(kgsl / "gpuclk")
        if clk is not None and clk > 0:
            freq_mhz = round(clk / 1e6, 1)
            source = source or "kgsl"
    # 3. Devfreq GPU node (mainline Adreno/MSM freedreno).
    devfreq = sys_class / "devfreq"
    if devfreq.is_dir():
        with contextlib.suppress(OSError):
            for entry in sorted(devfreq.iterdir()):
                name = entry.name.lower()
                if "gpu" not in name and "kgsl" not in name and "3d0" not in name:
                    continue
                if freq_mhz is None:
                    cur = _read_int(entry / "cur_freq")
                    if cur is not None and cur > 0:
                        freq_mhz = round(cur / 1e6, 1)
                        source = source or "devfreq"
                if busy_pct is None:
                    with contextlib.suppress(OSError, ValueError):
                        raw_load = (entry / "load").read_text(
                            encoding="ascii", errors="ignore"
                        ).strip()
                        token = raw_load.split("@", 1)[0].strip()
                        if token.isdigit():
                            val = int(token)
                            if 0 <= val <= 100:
                                busy_pct = float(val)
                                source = source or "devfreq"
                if freq_mhz is not None and busy_pct is not None:
                    break
    return {
        "busy_pct": busy_pct,
        "freq_mhz": freq_mhz,
        "source": source,
    }


def read_power_telemetry(power_root=Path("/sys/class/power_supply")):
    """Read-only battery telemetry from /sys/class/power_supply/* without PII/serials."""
    empty = {
        "status": None,
        "capacity_pct": None,
        "power_w": None,
        "voltage_v": None,
        "current_ma": None,
    }
    if not power_root.is_dir():
        return empty
    entries = []
    with contextlib.suppress(OSError):
        entries = sorted(power_root.iterdir())
    for entry in entries:
        try:
            kind = (entry / "type").read_text(encoding="ascii", errors="ignore").strip()
        except OSError:
            continue
        if kind.lower() != "battery":
            continue
        raw_status = None
        with contextlib.suppress(OSError):
            raw_status = (entry / "status").read_text(
                encoding="ascii", errors="ignore"
            ).strip()
        status = raw_status if raw_status in BATTERY_STATUSES else (
            "Unknown" if raw_status else None
        )
        capacity = _read_int(entry / "capacity")
        if capacity is not None and not (0 <= capacity <= 100):
            capacity = None
        voltage_uv = _read_int(entry / "voltage_now")
        current_ua = _read_int(entry / "current_now")
        power_uw = _read_int(entry / "power_now")
        voltage_v = (
            round(voltage_uv / 1e6, 3)
            if voltage_uv is not None and voltage_uv > 0
            else None
        )
        current_ma = (
            round(current_ua / 1e3, 2) if current_ua is not None else None
        )
        power_w = None
        if power_uw is not None:
            power_w = round(abs(power_uw) / 1e6, 3)
        elif voltage_uv is not None and voltage_uv > 0 and current_ua is not None:
            power_w = round(abs(current_ua) * voltage_uv / 1e12, 3)
        return {
            "status": status,
            "capacity_pct": capacity,
            "power_w": power_w,
            "voltage_v": voltage_v,
            "current_ma": current_ma,
        }
    return empty


def parse_edid_hdr_capability(edid_bytes):
    """Parse CTA-861 HDR Static Metadata Data Block (extended tag 0x06) if present."""
    if not edid_bytes or len(edid_bytes) < 256 or len(edid_bytes) % 128 != 0:
        return None
    saw_cta = False
    eotfs = set()
    for offset in range(128, len(edid_bytes), 128):
        block = edid_bytes[offset : offset + 128]
        if block[0] != 0x02:
            continue
        saw_cta = True
        dtd_start = block[2]
        if dtd_start < 4 or dtd_start > 127:
            continue
        pos = 4
        while pos < dtd_start:
            header = block[pos]
            tag = (header >> 5) & 0x7
            length = header & 0x1F
            if pos + 1 + length > dtd_start:
                break
            if tag == 7 and length >= 2 and block[pos + 1] == 0x06:
                mask = block[pos + 2]
                if mask & 0x01:
                    eotfs.add("sdr")
                if mask & 0x04:
                    eotfs.add("pq_hdr10")
                if mask & 0x08:
                    eotfs.add("hlg")
            pos += 1 + length
    if not saw_cta:
        return None
    return sorted(eotfs)


def parse_modetest_hdr(text, connector="DSI-1"):
    """Extract sanitized HDR/Colorspace/max-bpc state for one connector from modetest -c."""
    result = {
        "hdr_metadata_supported": None,
        "hdr_active": None,
        "eotf": "unknown",
        "colorspace": None,
        "max_bpc": None,
    }
    in_connector = False
    in_hdr_prop = False
    current_prop = None
    conn_re = re.compile(r"^\d+\s+\d+\s+(?:connected|disconnected|unknown)\s+(\S+)\s+")
    prop_re = re.compile(r"^\s+\d+\s+([^:]+):\s*$")
    for line in text.splitlines():
        m = conn_re.match(line)
        if m:
            if in_connector:
                break
            in_connector = m.group(1) == connector
            in_hdr_prop = False
            current_prop = None
            continue
        if not in_connector:
            continue
        pm = prop_re.match(line)
        if pm:
            prop_name = pm.group(1).strip()
            in_hdr_prop = prop_name == "HDR_OUTPUT_METADATA"
            if in_hdr_prop:
                result["hdr_metadata_supported"] = True
            current_prop = prop_name
            continue
        stripped = line.strip()
        if in_hdr_prop:
            vm = re.match(r"^value:\s*(\d+)", stripped)
            if vm:
                blob_id = int(vm.group(1))
                if blob_id == 0:
                    result["hdr_active"] = False
                    result["eotf"] = "sdr"
                else:
                    result["hdr_active"] = True
            em = re.search(r"\beotf\s*[:=]\s*([^\s,]+)", stripped, re.I)
            if em:
                raw_eotf = em.group(1).lower()
                if raw_eotf in ("0", "sdr", "traditional_gamma_sdr"):
                    result["eotf"] = "sdr"
                    result["hdr_active"] = False
                elif raw_eotf in ("2", "pq", "smpte_st2084", "hdr10"):
                    result["eotf"] = "pq_hdr10"
                    result["hdr_active"] = True
                elif raw_eotf in ("3", "hlg", "bt2100_hlg"):
                    result["eotf"] = "hlg"
                    result["hdr_active"] = True
        elif stripped.startswith("value:"):
            val = stripped.split(":", 1)[1].strip()
            if current_prop == "max bpc" and val.isdigit():
                bpc = int(val)
                if 6 <= bpc <= 16:
                    result["max_bpc"] = bpc
            elif current_prop == "Colorspace":
                if re.fullmatch(r"[A-Za-z0-9_ .-]{1,40}", val):
                    result["colorspace"] = val
    return result


def read_drm_hdr_state(connector_dir=PANEL, modetest_bin="modetest"):
    """Strictly read-only DRM HDR metadata & connector capability inspection."""
    connector = connector_dir.name.split("-", 1)[-1] if "-" in connector_dir.name else connector_dir.name
    state = {
        "connector": connector,
        "hdr_metadata_supported": None,
        "hdr_active": None,
        "eotf": "unknown",
        "colorspace": None,
        "max_bpc": None,
        "edid_hdr_eotfs": None,
    }
    with contextlib.suppress(OSError):
        edid_path = connector_dir / "edid"
        if edid_path.is_file():
            eotfs = parse_edid_hdr_capability(edid_path.read_bytes())
            if eotfs is not None:
                state["edid_hdr_eotfs"] = eotfs
                if any(e in ("pq_hdr10", "hlg") for e in eotfs):
                    state["hdr_metadata_supported"] = True
    # Optional read-only modetest connector query (never sets modes or acquires DRM master).
    with contextlib.suppress(OSError, subprocess.SubprocessError):
        proc = subprocess.run(
            [modetest_bin, "-c"],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=1.0,
            check=False,
        )
        if proc.returncode == 0 and proc.stdout:
            parsed = parse_modetest_hdr(proc.stdout, connector=connector)
            for key, value in parsed.items():
                if value is not None and (key != "eotf" or value != "unknown"):
                    state[key] = value
    return state


def summarize_telemetry(phase_samples, cpu_start, cpu_end, drm_hdr):
    system_cpu_pct = None
    if cpu_start and cpu_end:
        total_d = cpu_end[0] - cpu_start[0]
        idle_d = cpu_end[1] - cpu_start[1]
        if total_d > 0 and 0 <= idle_d <= total_d:
            system_cpu_pct = round(100.0 * (total_d - idle_d) / total_d, 2)
    samples = list(phase_samples.values())
    statuses = [
        s["power"]["status"]
        for s in samples
        if s.get("power") and s["power"].get("status")
    ]
    return {
        "system_cpu_pct": system_cpu_pct,
        "gpu_busy_pct": _median_valid(
            [s["gpu"]["busy_pct"] for s in samples if s.get("gpu")], 2
        ),
        "gpu_freq_mhz": _median_valid(
            [s["gpu"]["freq_mhz"] for s in samples if s.get("gpu")], 1
        ),
        "gpu_source": next(
            (s["gpu"]["source"] for s in samples if s.get("gpu") and s["gpu"].get("source")),
            None,
        ),
        "compositor_rss_mib": _median_valid(
            [s["ram"]["compositor_rss_mib"] for s in samples if s.get("ram")], 2
        ),
        "system_ram_used_mib": _median_valid(
            [s["ram"]["system_used_mib"] for s in samples if s.get("ram")], 1
        ),
        "system_ram_total_mib": _median_valid(
            [s["ram"]["system_total_mib"] for s in samples if s.get("ram")], 1
        ),
        "battery_power_w": _median_valid(
            [s["power"]["power_w"] for s in samples if s.get("power")], 3
        ),
        "battery_voltage_v": _median_valid(
            [s["power"]["voltage_v"] for s in samples if s.get("power")], 3
        ),
        "battery_current_ma": _median_valid(
            [s["power"]["current_ma"] for s in samples if s.get("power")], 2
        ),
        "battery_capacity_pct": (
            int(round(cap))
            if (
                cap := _median_valid(
                    [s["power"]["capacity_pct"] for s in samples if s.get("power")], 0
                )
            )
            is not None
            else None
        ),
        "battery_status": statuses[-1] if statuses else None,
        "drm_hdr": drm_hdr,
        "phases": phase_samples,
    }


def execute(args):
    if not args.panel:
        sandbox_check()
    root = args.root.resolve(strict=True)
    env = os.environ.copy()
    runtime = Path(env["XDG_RUNTIME_DIR"])
    require(not list(runtime.glob("wayland-*")), "display socket already present")
    server_env = env.copy()
    if args.panel:
        # Default to paths relative to the disposable HOME.
        for key in ("XDG_CACHE_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"):
            server_env.pop(key, None)
    launch = compositor(args, root, server_env)
    result = {
        "scope": "panel" if args.panel else "virtual",
        "name": args.compositor,
        "lab": args.lab,
        "pre_rotate": args.pre_rotate,
        "output_hz": args.virtual_hz or args.hz,
        "control_no_menu": args.control,
        "planes": {},
        "observations": {},
        "resources": {},
        "tick_hz": os.sysconf("SC_CLK_TCK"),
    }
    with tempfile.TemporaryFile() as log:
        completed = False
        try:
            with running(launch, env=server_env, stderr=log, stdout=log) as server:
                jay = args.compositor == "jay-virtual"

                kwin_panel = args.panel and args.compositor == "kwin"
                # The round trip shares the original socket readiness budget.
                display_budget = 7
                sync_deadline = time.monotonic() + display_budget if kwin_panel else None

                def display_ready():
                    return verified_socket(runtime, server, jay=jay, sync_deadline=sync_deadline)

                connection = ready(display_ready, display_budget)
                display, render_pid = connection if jay else (connection, server.pid)
                time.sleep(0.4)
                if args.panel:
                    before_mode = initial_panel_mode(root, args.hz, server) if kwin_panel else active_panel_mode(root)
                    verify_panel_mode(before_mode, before_mode, args.hz)
                    cmd = sandbox(root, args, display)
                else:
                    cmd = [
                        "/usr/bin/python3",
                        SCRIPT,
                        "/app",
                        "--client",
                        *switches(args),
                    ]
                    env["WAYLAND_DISPLAY"] = display.name
                    if args.compositor == "jay-virtual":
                        configure_jay(display.name, args.hz)
                        result["jay_sha256"] = args.jay_sha256
                    if args.compositor in ("kwin", "jay-virtual"):
                        result["output"] = virtual_tools()["read_virtual_mode"](
                            display.name, args.hz
                        )
                    if args.stress:
                        env["AURORA_STRESS_COMPOSITOR"] = str(render_pid)
                phase_telemetry = {}
                cpu_start = None
                cpu_end = None
                with running(cmd, env=env, stdout=subprocess.PIPE, text=True) as guest:
                    for line in guest.stdout:
                        message = json.loads(line)
                        if "phase" in message:
                            stage = message["phase"]
                            require(
                                stage in PHASES and stage not in result["resources"],
                                "unexpected phase",
                            )
                            result["resources"][stage] = resources(render_pid)
                            if args.panel:
                                if stage == PHASES[0]:
                                    cpu_start = read_system_cpu_ticks()
                                initial = time.monotonic()
                                records = result["observations"][stage] = []
                                for frames in (0.0, 1.3, 3.8, 7.2):
                                    # Avoid repeatedly sampling the same slot of a double/triple-buffered game.
                                    delay = (
                                        initial + frames / args.hz - time.monotonic()
                                    )
                                    if delay > 0:
                                        time.sleep(delay)
                                    if time.monotonic() - initial > 0.35:
                                        break
                                    records.append(
                                        {
                                            "planes": planes(root),
                                            "scene": trace_summary(log),
                                        }
                                    )
                                result["planes"][stage] = (
                                    records[0]["planes"] if records else []
                                )
                                phase_telemetry[stage] = {
                                    "gpu": read_gpu_telemetry(),
                                    "ram": read_ram_telemetry(render_pid),
                                    "power": read_power_telemetry(),
                                }
                                if stage == PHASES[-1]:
                                    cpu_end = read_system_cpu_ticks()
                        else:
                            result["report"] = message["result"]
                    require(
                        guest.wait(timeout=2) == 0
                        and "report" in result
                        and tuple(result["resources"])
                        == (() if args.stress else PHASES),
                        "client trial failed",
                    )
                require(server.poll() is None, "compositor exited during trial")
                if args.panel:
                    result["panel_timing"] = verify_panel_mode(
                        before_mode, active_panel_mode(root), args.hz
                    )
                    result["telemetry"] = summarize_telemetry(
                        phase_telemetry, cpu_start, cpu_end, read_drm_hdr_state()
                    )
            completed = True
        finally:
            raw = os.pread(log.fileno(), 8 * 1024 * 1024, 0).decode(errors="replace")
            result["log_counts"] = {
                term: raw.lower().count(term)
                for term in (
                    "direct scan-out",
                    "direct scanout",
                    "scanning out",
                    "atomic commit failed",
                    "test-only",
                    "llvmpipe",
                    "failed to open seat",
                    "permission denied",
                    "failed to open device",
                )
            }
            if not completed:
                print(json.dumps({"failed": result["log_counts"]}), file=sys.stderr)
    if not args.stress:
        result["scanout"] = evidence(result, parse_flips(raw) if args.flips else None)
        for p in result["report"]["phases"].values():
            if not args.panel and args.compositor in ("kwin", "jay-virtual"):
                virtual_tools()["check_virtual_feedback"](p["refresh_ns"], args.hz)
            p.pop("_feedback", None)
    print(json.dumps(result), flush=True)


def check_panel(args):
    require(
        os.environ.get("AURORA_ALLOW_PHYSICAL_PROBE") == "1"
        and not os.environ.get("AURORA_ISOLATED_PROBE"),
        "panel opt-in required",
    )
    require(
        os.environ.get("XDG_SEAT") == "seat0"
        and os.environ.get("XDG_SESSION_ID")
        and os.environ.get("XDG_SESSION_TYPE") == "wayland",
        "dedicated login required",
    )
    require(
        not any(
            os.environ.get(x)
            for x in (
                "WAYLAND_DISPLAY",
                "DISPLAY",
                "SWAYSOCK",
                "WAYLAND_SOCKET",
                "GAMESCOPE_WAYLAND_DISPLAY",
                "LD_PRELOAD",
                "LD_LIBRARY_PATH",
                "WLR_ODIN_SCANOUT_ROTATION",
                "WLR_ODIN_TRACE_FLIPS",
            )
        ),
        "not a free, clean session",
    )
    root = args.root.resolve(strict=True)
    home = Path.home()
    require(
        root.is_dir()
        and root.stat().st_uid == os.getuid()
        and not root.stat().st_mode & 0o077,
        "private staging directory required",
    )
    require(
        home.resolve(strict=True).parent == root
        and home.name.startswith("panel-")
        and Path(os.environ["XDG_RUNTIME_DIR"]) == home / "run"
        and Path(os.environ["XDG_CONFIG_HOME"]) == home / "config"
        and os.environ.get("DBUS_SESSION_BUS_ADDRESS", "").startswith("unix:")
        and not Path("/run/user", str(os.getuid()), "bus").as_posix()
        in os.environ["DBUS_SESSION_BUS_ADDRESS"],
        "temporary home and private bus required",
    )
    for directory in (home, home / "run", home / "config"):
        forbidden = 0o077 if directory == home / "run" else 0o022
        require(
            directory.is_dir()
            and directory.resolve(strict=True) == directory
            and directory.stat().st_uid == os.getuid()
            and not directory.stat().st_mode & forbidden,
            "private panel directories required",
        )
    if args.compositor == "kwin":
        require(
            not any(
                key in os.environ
                for key in (
                    "KWIN_DRM_DEVICES",
                    "KWIN_RENDER_NODES",
                    "KWIN_DRM_NO_DIRECT_SCANOUT",
                )
            ),
            "unexpected KWin device or scanout override",
        )
        require(
            len(os.fsencode(home / "run/wayland-kwin-test")) < 108,
            "KWin socket path too long",
        )
    require(
        [
            p.parent.name
            for p in Path("/sys/class/drm").glob("card*-*/status")
            if p.read_text().strip() == "connected"
        ]
        == [PANEL.name],
        "requires only the known internal panel",
    )
    for proc in Path("/proc").glob("[0-9]*/comm"):
        try:
            # Linux comm can end in a partial UTF-8 sequence.
            name = proc.read_text(encoding="utf-8", errors="replace").strip()
        except (FileNotFoundError, PermissionError, ProcessLookupError):
            continue
        require(
            name
            not in {
                "gamescope",
                "gamescope-wl",
                "kwin_wayland",
                "sway",
                "aurora",
                "steam",
                "steamwebhelper",
                "steamhost",
            },
            "existing display or client active",
        )


# A separate, read-only validation lane. The old trial can start a compositor;
# this mode must never call those paths or open the primary DRM device node.
XWL_STATE = Path("/sys/kernel/debug/dri/1/state")
XWL_CONNECTOR = "DSI-1"
XWL_POLL_NS = 4_000_000
XWL_GAP_NS = 8_000_000
XWL_LIMIT = 1024 * 1024
XWL_ODIN_FLIP = re.compile(
    rb"\bOdin flip (\d{1,10}) (\d{1,19}) (\d{1,10}) (\d{1,10}) (\d{1,10}) (\d{1,10})\s*$"
)


def xwl_uint(value, bits=32, *, zero=False):
    return type(value) is int and (0 if zero else 1) <= value < (1 << bits)


def xwl_window(xid, hz):
    def query(kind):
        data = subprocess.run(
            ["swaymsg", "-r", "-t", kind], stdin=subprocess.DEVNULL,
            capture_output=True, timeout=2, check=True,
        ).stdout
        require(len(data) <= 4 * XWL_LIMIT, "oversized Sway IPC reply")
        return json.loads(data)

    tree = query("get_tree")
    outputs = [o for o in query("get_outputs") if o.get("name") == XWL_CONNECTOR]
    require(len(outputs) == 1 and outputs[0].get("active") is True
            and outputs[0].get("power") is True, "DSI-1 is not uniquely active")
    refresh = (outputs[0].get("current_mode") or {}).get("refresh")
    require(xwl_uint(refresh) and abs(refresh - hz * 1000) <= 500,
            "DSI-1 refresh does not match --hz")
    matches = []
    stack = [(tree, None)]
    while stack:
        node, on_output = stack.pop()
        if node.get("type") == "output":
            on_output = node.get("name")
        if node.get("window") == xid:
            matches.append((node, on_output))
        for group in ("nodes", "floating_nodes"):
            stack.extend((child, on_output) for child in node.get(group, ()))
    require(len(matches) == 1, "XID is not unique in the Sway tree")
    node, output = matches[0]
    require(output == XWL_CONNECTOR and node.get("shell") == "xwayland"
            and node.get("visible") is True and node.get("focused") is True
            and type(node.get("fullscreen_mode")) is int and node["fullscreen_mode"] == 1
            and xwl_uint(node.get("id"), 63) and xwl_uint(node.get("pid")),
            "XID is not the focused fullscreen Xwayland window on DSI-1")
    return {"xid": xid, "container": node["id"], "pid": node["pid"],
            "output": output, "refresh_mhz": refresh}


def xwl_plane_state(data):
    """Read the atomic DRM debugfs state without acquiring a DRM client FD."""
    blocks = []
    current = None
    for line in data.splitlines():
        m = re.fullmatch(r"([a-z_]+)\[(\d{1,10})\]: (.+)", line)
        if m:
            kind, number, name = m.groups()
            current = {}
            blocks.append((kind, int(number), name, current))
        elif current is not None and line.startswith(("\t", " ")):
            key, sep, val = line.strip().partition("=")
            if sep and key in ("crtc", "fb", "active", "enable"):
                require(key not in current, "ambiguous atomic DRM state")
                current[key] = val
        elif line and not line[0].isspace():
            # Driver-private sections need not use the core object format.
            current = None
    connectors = [p for kind, _, name, p in blocks
                  if kind == "connector" and name == XWL_CONNECTOR]
    require(len(connectors) == 1, "DSI-1 connector absent from atomic DRM state")
    crtcs = [(i, p) for kind, i, name, p in blocks
             if kind == "crtc" and name == connectors[0].get("crtc")]
    require(len(crtcs) == 1 and xwl_uint(crtcs[0][0])
            and crtcs[0][1].get("active") == "1" and crtcs[0][1].get("enable") == "1",
            "DSI-1 CRTC is not active in atomic DRM state")
    plane_ids = set()
    active = []
    for kind, ident, _, p in blocks:
        if kind != "plane":
            continue
        fb_id = p.get("fb", "")
        require(xwl_uint(ident) and ident not in plane_ids and "crtc" in p
                and re.fullmatch(r"\d{1,10}", fb_id), "incomplete or duplicate KMS plane")
        plane_ids.add(ident)
        fb_id = int(fb_id)
        if p["crtc"] == connectors[0]["crtc"]:
            require(xwl_uint(fb_id), "plane attached without a valid framebuffer")
            active.append((ident, fb_id))
    # Debugfs has no portable plane-type field; the independent CRTC primary
    # completion trace must identify this same sole plane before it is verified.
    plane, fb = active[0] if len(active) == 1 else (None, None)
    return {"crtc": crtcs[0][0], "plane_count": len(active),
            "primary_plane_id": plane, "primary_fb_id": fb}


def xwl_open_readonly(path):
    fd = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
    try:
        require(stat.S_ISREG(os.fstat(fd).st_mode), "capture input is not a regular file")
        return os.fdopen(fd, "rb", buffering=0)
    except BaseException:
        os.close(fd)
        raise


def xwl_read(stream, limit):
    chunks = []
    while limit:
        data = stream.read(limit)
        if not data:
            break
        chunks.append(data)
        limit -= len(data)
    return b"".join(chunks)


def xwl_appended(stream, start):
    end = os.fstat(stream.fileno()).st_size
    require(start <= end <= start + XWL_LIMIT, "trace truncated or too large")
    stream.seek(max(0, start - 1))
    data = xwl_read(stream, end - max(0, start - 1))
    require(len(data) == end - max(0, start - 1), "trace changed while reading")
    if start:
        if data[:1] != b"\n":
            data = data.partition(b"\n")[2]
        else:
            data = data[1:]
    # Only complete emitted records count. Losing a required edge record
    # leaves the join unconfirmed; never interpret a partial line as a frame.
    return data.split(b"\n")[:-1]


def xwl_capture(args, evidence):
    evidence["target_before"] = xwl_window(args.xwayland_xid, args.hz)
    with xwl_open_readonly(args.xwayland_feedback) as client, \
            xwl_open_readonly(args.xwayland_flip_log) as kms, \
            xwl_open_readonly(XWL_STATE) as state:
        offsets = [os.fstat(s.fileno()).st_size for s in (client, kms)]
        deadline = time.monotonic_ns()
        for _ in range(args.xwayland_samples):
            left = deadline - time.monotonic_ns()
            if left > 0:
                time.sleep(left / 1_000_000_000)
            before = time.monotonic_ns()
            state.seek(0)
            raw = xwl_read(state, XWL_LIMIT + 1)
            after = time.monotonic_ns()
            require(len(raw) <= XWL_LIMIT, "oversized atomic DRM snapshot")
            evidence["snapshots"].append({
                "begin_ns": before, "end_ns": after, **xwl_plane_state(raw.decode()),
            })
            deadline += XWL_POLL_NS

        # Receive buffered completions without adding them to the measured window.
        time.sleep(2 / args.hz)
        low = evidence["snapshots"][0]["end_ns"]
        high = evidence["snapshots"][-1]["begin_ns"]
        panel_crtc = evidence["snapshots"][0]["crtc"]
        for line in xwl_appended(client, offsets[0]):
            if not line.strip():
                continue
            row = json.loads(line)
            require(isinstance(row, dict) and xwl_uint(row.get("xid"))
                    and row["xid"] == args.xwayland_xid
                    and row.get("output") == XWL_CONNECTOR
                    and row.get("clock") == "CLOCK_MONOTONIC",
                    "feedback source is not the specified XID / DSI-1 / CLOCK_MONOTONIC")
            if row.get("state") == "discarded":
                evidence["discarded"] += 1
                continue
            require(row.get("state") == "presented"
                    and xwl_uint(row.get("seq"), 63, zero=True)
                    and xwl_uint(row.get("present_ns"), 63)
                    and xwl_uint(row.get("flags"), zero=True), "invalid wp_presentation row")
            stamp = row["present_ns"]
            if low < stamp < high:
                evidence["feedback"].append({
                    k: row[k] for k in ("xid", "output", "clock", "seq", "present_ns", "flags")
                })
        for line in xwl_appended(kms, offsets[1]):
            match = XWL_ODIN_FLIP.search(line)
            if match:
                seq, stamp, crtc, plane, fb, _ = map(int, match.groups())
                if crtc == panel_crtc and low < stamp < high:
                    evidence["vblanks"].append({
                        "seq": seq, "vblank_ns": stamp, "crtc": crtc,
                        "plane_id": plane, "fb_id": fb,
                    })
    evidence["target_after"] = xwl_window(args.xwayland_xid, args.hz)


def xwl_alignment(e):
    def verdict(state, expected=0, matched=0):
        return {"state": state, "matched": matched, "expected": expected,
                "alignment_rate": matched / expected if expected else None}

    a, b = e["target_before"], e["target_after"]
    if e["capture_error"] is not None:
        return verdict("unavailable")
    if not a or a != b:
        return verdict("window-changed")
    rows, frames, flips = e["snapshots"], e["feedback"], e["vblanks"]
    if (not 3 <= len(rows) <= 120
            or any(s["end_ns"] < s["begin_ns"] or s["end_ns"] - s["begin_ns"] >= XWL_GAP_NS
                   for s in rows)
            or any(not prev["end_ns"] < cur["begin_ns"]
                   or cur["end_ns"] - prev["begin_ns"] >= XWL_GAP_NS
                   for prev, cur in zip(rows, rows[1:]))):
        return verdict("undersampled")
    if (any(s["plane_count"] != 1 or not xwl_uint(s["primary_plane_id"])
            or not xwl_uint(s["primary_fb_id"]) for s in rows)
            or len({(s["crtc"], s["primary_plane_id"]) for s in rows}) != 1):
        return verdict("not-single-primary-plane")
    changes = [(prev, cur) for prev, cur in zip(rows, rows[1:])
               if prev["primary_fb_id"] != cur["primary_fb_id"]]
    expected = max(len(frames), len(flips), len(changes))
    if not changes:
        return verdict("no-fb-flips", expected)
    if len(frames) < 3 or len(flips) < 3:
        return verdict("missing-timed-feedback-or-vblank", expected)
    xcb = e.get("schema") == 2
    if xcb:
        try:
            if e.get("target_kind") not in ("existing", "probe") or e.get("feedback_source") != "xcb_present" or e.get("kms_source") != "odin3-planes" or (
                    xwl_auto_kms(rows, a) != flips or e["discarded"] != 0
                    or any(f.get("source") != "xcb_present" or f.get("kind") != "pixmap"
                           or f.get("mode") != "flip" or f.get("xid") != a["xid"]
                           or f.get("clock") != "X11_UST" or f.get("output") != a["output"]
                           or not xwl_uint(f.get("serial"), zero=True)
                           or not xwl_uint(f.get("msc"), 63, zero=True) or f["msc"] != f["seq"]
                           or not xwl_uint(f.get("ust"), 53) or f["ust"] * 1000 != f["present_ns"]
                           or not xwl_uint(f.get("received_ns"), 63)
                           or not f["present_ns"] <= f["received_ns"] <= f["present_ns"] + 250_000_000
                           for f in frames)):
                return verdict("xcb-kms-provenance-or-copy", expected)
        except (TypeError, ValueError, RuntimeError, KeyError):
            return verdict("xcb-kms-invalid", expected)
    elif e.get("feedback_source") == "xcb_present" or e.get("kms_source") == "odin3-planes":
        return verdict("mixed-provenance", expected)
    elif e["discarded"] or any(f.get("source") == "xcb_present" or not xwl_uint(f.get("flags"), zero=True)
                               or f["flags"] & 15 != 15 for f in frames):
        return verdict("feedback-not-hardware-zero-copy", expected)
    mhz = a["refresh_mhz"]
    # DRM microsecond timestamps are authoritative only when the feedback and
    # the actual monotonic snapshot window also agree. No clock-offset fitting.
    if any(not xwl_uint(f["seq"], zero=True) or f["vblank_ns"] % 1000 != 0
           or f["crtc"] != rows[0]["crtc"] or f["plane_id"] != rows[0]["primary_plane_id"]
           or not xwl_uint(f["fb_id"]) for f in flips) or any(
               (cur["seq"] - prev["seq"]) & 0xffffffff != 1
               or not 800_000_000_000 <= (cur["vblank_ns"] - prev["vblank_ns"]) * mhz
               <= 1_200_000_000_000 for prev, cur in zip(flips, flips[1:])):
        return verdict("vblank-timebase-or-cadence", expected)
    if any(cur["present_ns"] <= prev["present_ns"] or cur["seq"] != prev["seq"] + 1
           for prev, cur in zip(frames, frames[1:])):
        return verdict("feedback-timebase-or-sequence", expected)
    client = {(f["seq"] & 0xffffffff, f["present_ns"]) for f in frames}
    counts = Counter()
    for prev, cur in changes:
        if xcb and prev["seq"] == cur["seq"]:
            # A late read can complete the current vblank, or show the next
            # fb in the front porch. Only consider a completion owning that fb.
            next_seq = (cur["seq"] + 1) & 0xffffffff
            candidates = [
                v for v in flips if v["fb_id"] == cur["primary_fb_id"]
                and ((v["seq"] == cur["seq"] and v["vblank_ns"] == cur["vblank_ns"]
                      and v["vblank_ns"] <= prev["begin_ns"] <= cur["end_ns"])
                     or (v["seq"] == next_seq
                         and 0 < (v["vblank_ns"] - cur["begin_ns"]) * mhz <= 150_000_000_000))
            ]
        else:
            candidates = [v for v in flips if prev["begin_ns"] <= v["vblank_ns"] <= cur["end_ns"]]
        if len(candidates) == 1:
            v = candidates[0]
            key = (v["seq"], v["vblank_ns"])
            if v["fb_id"] == cur["primary_fb_id"] and key in client:
                counts[key] += 1
    matched = sum(count == 1 for count in counts.values())
    verified = matched == len(changes) == len(frames) == len(flips) and matched >= 3
    success = "xcb-kms-timing-aligned" if xcb else "aligned"
    return verdict(success if verified else "unconfirmed", expected, matched)


def xwl_auto_kms(rows, target):
    """Retain the raw KMS observations. A vblank query is not a page-flip event."""
    require(3 <= len(rows) <= 120, "invalid KMS sample count")
    lo, hi = rows[0]["end_ns"], rows[-1]["begin_ns"]
    completions = []
    last = None
    previous_seq_fb = None
    changed_in_seq = False
    stable_count = 0
    front_porch_fb = None  # provisional until the very next sequence confirms it
    conflict = "same vblank has conflicting KMS states"
    for r in rows:
        require(r.get("source") == "odin3-planes" and r.get("vblank_source") == "drm_wait_vblank"
                and r.get("clock") == "CLOCK_MONOTONIC" and r.get("output") == target["output"]
                and all(xwl_uint(r.get(k), 63) for k in ("vblank_ns", "begin_ns", "end_ns"))
                and xwl_uint(r.get("seq"), zero=True) and xwl_uint(r.get("crtc"))
                and all(xwl_uint(r.get(k), zero=True)
                        for k in ("plane_count", "primary_plane_id", "primary_fb_id")),
                "invalid DRM raw record")
        at = r["vblank_ns"]
        require(at % 1000 == 0 and at <= r["begin_ns"] <= r["end_ns"]
                and (r["begin_ns"] - at) * target["refresh_mhz"] < 1_200_000_000_000,
                "stale or mismatched DRM clock")
        row = {"seq": r["seq"], "vblank_ns": at, "crtc": r["crtc"],
               "plane_id": r["primary_plane_id"], "fb_id": r["primary_fb_id"],
               "source": "drm_wait_vblank"}
        if last is not None and row["seq"] == last["seq"]:
            require(front_porch_fb is None
                    and all(row[k] == last[k] for k in ("vblank_ns", "crtc", "plane_id")), conflict)
            if row["fb_id"] == last["fb_id"]:
                stable_count += 1
            else:
                require(not changed_in_seq and previous_seq_fb is not None, conflict)
                if last["fb_id"] == previous_seq_fb:
                    # The first poll still showed the old fb. This sequence
                    # owns the new fb, including in its aliased completion.
                    last["fb_id"] = row["fb_id"]
                else:
                    # This sequence already owns a distinct fb. A change in its
                    # final 15% (front porch) may belong to the *next* vblank:
                    # under 120 Hz / 4 ms polling a sequence can have 1 or 2
                    # leading samples before the front porch. Do not rewrite
                    # this completion or accept another same-seq row.
                    require(stable_count >= 1 and (r["begin_ns"] - at) * target["refresh_mhz"]
                            >= 850_000_000_000, conflict)
                    front_porch_fb = row["fb_id"]
                changed_in_seq = True
            continue
        if last is not None:
            require((row["seq"] - last["seq"]) & 0xffffffff == 1
                    and row["vblank_ns"] > last["vblank_ns"], "gap in DRM vblank sampling")
            if front_porch_fb is not None:
                require(row["fb_id"] == front_porch_fb
                        and all(row[k] == last[k] for k in ("crtc", "plane_id")), conflict)
                front_porch_fb = None
            previous_seq_fb = last["fb_id"]
        stable_count = 1
        changed_in_seq = False
        if lo < at < hi:
            completions.append(row)
        last = row
    require(front_porch_fb is None, conflict)
    return completions


def xwl_auto_window(xid, hz):
    target = xwl_window(xid, hz)
    require(os.stat(Path("/proc") / str(target["pid"])).st_uid == os.getuid(),
            "target must belong to the same user")
    return target


def xwl_focused_id():
    """No recapture or restart: choose a current focused fullscreen X11 client or our own fixture."""
    raw = subprocess.run(["swaymsg", "-r", "-t", "get_tree"], stdin=subprocess.DEVNULL,
                         capture_output=True, timeout=2, check=True).stdout
    require(len(raw) <= 4 * XWL_LIMIT, "oversized Sway tree")
    stack = [(json.loads(raw), None)]
    matches = []
    while stack:
        node, output = stack.pop()
        if node.get("type") == "output":
            output = node.get("name")
        if output == XWL_CONNECTOR and node.get("shell") == "xwayland" and node.get("focused") is True \
                and node.get("visible") is True and node.get("fullscreen_mode") == 1:
            require(xwl_uint(node.get("window")), "invalid focused XID")
            matches.append(node["window"])
        for key in ("nodes", "floating_nodes"):
            stack.extend((n, output) for n in node.get(key, []))
    require(len(matches) <= 1, "ambiguous focused Xwayland client")
    return matches[0] if matches else None


def xwl_auto_capture(args, ev):
    xid = None if args.xwayland_own else (
        args.xwayland_xid if args.xwayland_xid is not None else xwl_focused_id())
    owned = xid is None
    root = args.root.resolve(strict=True)
    if not owned:
        ev["target_before"] = xwl_auto_window(xid, args.hz)
    ev["target_kind"] = "probe" if owned else "existing"
    ready = queue.Queue(maxsize=1)
    frames, errors = [], []
    proc = subprocess.Popen([str(root / "odin3-xwayland-present")] +
                            (["--own"] if owned else ["--observe", str(xid)]),
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    def drain():
        try:
            with proc.stdout as stream:
                line = stream.readline(1025)
                require(0 < len(line) <= 1024, "XCB ready record unavailable")
                ready.put_nowait(json.loads(line))
                total = 0
                while True:
                    line = stream.readline(1025)
                    if not line:
                        break
                    total += len(line)
                    require(len(line) <= 1024 and total <= XWL_LIMIT, "oversized XCB event stream")
                    frames.append(json.loads(line))
        except (OSError, ValueError, RuntimeError) as err:
            errors.append(str(err))
            if not frames:
                try:
                    ready.put_nowait(None)
                except queue.Full:
                    pass
    reader = threading.Thread(target=drain, daemon=True)
    reader.start()
    try:
        try:
            header = ready.get(timeout=4)
        except queue.Empty as err:
            raise RuntimeError("XCB helper did not become ready") from err
        require(isinstance(header, dict) and header.get("state") == "ready"
                and header.get("owned") is owned and xwl_uint(header.get("xid"))
                and (owned or header["xid"] == xid), "invalid XCB readiness or XID")
        xid = header["xid"]
        if owned:
            until = time.monotonic() + 2
            while True:
                try:
                    ev["target_before"] = xwl_auto_window(xid, args.hz)
                    require(ev["target_before"]["pid"] == proc.pid, "generated XID has wrong PID")
                    break
                except RuntimeError:
                    if time.monotonic() >= until:
                        raise
                    time.sleep(0.05)
        cmd = [str(root / "odin3-planes"), "--flip-trace", "--samples", str(args.xwayland_samples),
               "--interval-ms", "4"]
        fds = () if args.xwayland_drm_fd is None else (args.xwayland_drm_fd,)
        if fds:
            cmd.extend(("--drm-fd", str(fds[0])))
        drm = subprocess.run(cmd, stdin=subprocess.DEVNULL, capture_output=True, pass_fds=fds, timeout=3)
        require(drm.returncode == 0, "read-only KMS capture unavailable: " +
                drm.stderr[:256].decode("utf-8", errors="replace").strip())
        require(len(drm.stdout) <= XWL_LIMIT, "oversized KMS stream")
        ev["snapshots"] = [json.loads(line) for line in drm.stdout.splitlines()]
        require(len(ev["snapshots"]) == args.xwayland_samples, "incomplete KMS samples")
        ev["vblanks"] = xwl_auto_kms(ev["snapshots"], ev["target_before"])
        # Leave time for event delivery, not part of the measured interval.
        time.sleep(2 / args.hz)
        ev["target_after"] = xwl_auto_window(xid, args.hz)
        require(proc.poll() is None, "XCB producer exited during capture")
    finally:
        try:
            stop(proc)
        finally:
            reader.join(1)
    require(not reader.is_alive() and not errors, "incomplete XCB event stream")
    low, high = ev["snapshots"][0]["end_ns"], ev["snapshots"][-1]["begin_ns"]
    for f in frames:
        require(isinstance(f, dict) and f.get("source") == "xcb_present" and f.get("kind") == "pixmap"
                and f.get("xid") == xid and f.get("mode") in ("flip", "copy", "other")
                and xwl_uint(f.get("msc"), 63, zero=True) and xwl_uint(f.get("ust"), 53)
                and xwl_uint(f.get("serial"), zero=True) and xwl_uint(f.get("received_ns"), 63),
                "invalid XCB pixmap completion")
        stamp = f["ust"] * 1000
        # UST epoch is implementation-defined; never fit an offset. The actual
        # timestamp must match both receive-clock bounds and an independent KMS timestamp.
        require(stamp <= f["received_ns"] <= stamp + 250_000_000, "X11 UST is not in the monotonic domain")
        if low < stamp < high:
            ev["feedback"].append(dict(f, seq=f["msc"], present_ns=stamp, clock="X11_UST",
                                       output=ev["target_before"]["output"]))


def xwayland_auto(args):
    ev = {"schema": 2, "feedback_source": "xcb_present", "kms_source": "odin3-planes",
          "target_before": None, "target_after": None, "capture_error": None,
          "discarded": 0, "snapshots": [], "feedback": [], "vblanks": []}
    try:
        require(sys.platform.startswith("linux") and os.geteuid() != 0, "requires non-root Linux")
        xwl_auto_capture(args, ev)
    except (OSError, RuntimeError, subprocess.SubprocessError, ValueError, TypeError, KeyError) as err:
        ev["capture_error"] = str(err)
    ev["alignment"] = xwl_alignment(ev)
    # X11 FLIP is not Wayland ZERO_COPY. Keep inferred times and provenance in
    # the dedicated evidence object; don't add a fabricated zero_copy count.
    n = len(ev["feedback"])
    print(json.dumps({"name": args.compositor, "lab": args.lab, "scope": "panel",
                      "report": {"hz": args.hz, "measured": {"submitted": n, "presented": n,
                                 "zero_copy": 0, "discarded": ev["discarded"]}},
                      "scanout": {"scope": "panel", "physical": {}}, "xwayland_per_frame": ev}))
    return 0 if ev["alignment"]["state"] == "xcb-kms-timing-aligned" else 1


def xwayland_per_frame(args):
    evidence = {"schema": 1, "target_before": None, "target_after": None,
                "capture_error": None, "discarded": 0, "snapshots": [], "feedback": [], "vblanks": []}
    try:
        require(sys.platform.startswith("linux") and os.geteuid() != 0,
                "read-only Xwayland capture requires a non-root Linux Sway session")
        xwl_capture(args, evidence)
    except (OSError, RuntimeError, subprocess.SubprocessError, ValueError, AttributeError, TypeError) as err:
        evidence["capture_error"] = str(err)
    evidence["alignment"] = xwl_alignment(evidence)
    frames = evidence["feedback"]
    hz = args.hz if evidence["target_before"] else None
    print(json.dumps({
        "name": args.compositor, "lab": args.lab, "scope": "panel",
        "report": {"hz": hz, "measured": {
            "submitted": len(frames) + evidence["discarded"], "presented": len(frames),
            "zero_copy": sum(bool(f["flags"] & ZERO_COPY) for f in frames),
            "discarded": evidence["discarded"],
        }},
        "scanout": {"scope": "panel", "physical": {}}, "xwayland_per_frame": evidence,
    }))
    return 0



def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("root", type=Path)
    p.add_argument("compositor", choices=["kwin", "sway", "sway-vk", "jay-virtual"])
    p.add_argument(
        "--jay-sha256", help="expected jay-virtual digest, for isolated Jay only"
    )
    p.add_argument("--lab", choices=("stock", "on", "off"), default="stock")
    p.add_argument("--hz", type=int, choices=[60, 120], default=120)
    p.add_argument("--pre-rotate", action="store_true")
    p.add_argument(
        "--menu-trace", action="store_true",
        help="trace the timed synthetic Guide layer, for diagnostics only",
    )
    p.add_argument(
        "--rgba8",
        action="store_true",
        help="require RGBA8888 rather than the first EGL config",
    )
    p.add_argument(
        "--virtual-hz",
        type=int,
        choices=[50, 58, 60, 63, 90, 100, 120],
        help="vary Sway headless refresh independently from the app clock",
    )
    p.add_argument(
        "--explain-timing",
        action="store_true",
        help="include same-pair interval diagnostics after a virtual timed trial",
    )
    p.add_argument(
        "--control",
        action="store_true",
        help="virtual no-menu control with matching phase windows",
    )
    p.add_argument(
        "--instant",
        action="store_true",
        help="seed instant menu preference in isolated test data",
    )
    p.add_argument(
        "--stress",
        action="store_true",
        help="virtual stationary fullscreen and 12 menu cycles",
    )
    p.add_argument(
        "--pages",
        action="store_true",
        help="exercise in-game pages on a stationary virtual surface",
    )
    p.add_argument(
        "--screens",
        action="store_true",
        help="record isolated demo page images in a fresh test directory",
    )
    p.add_argument(
        "--decky",
        "--lsfg",
        action="store_true",
        help="exercise an isolated synthetic Decky frontend on a virtual output",
    )
    p.add_argument(
        "--late-field",
        action="store_true",
        help="register the first text input after game focus",
    )
    p.add_argument(
        "--before-menu",
        action="store_true",
        help="verify private pre-menu counts on an isolated virtual screen",
    )
    p.add_argument(
        "--text",
        choices=("submit", "cancel", "change", "protected", "absent"),
        help="private Sway text-input-v3 window, no keystrokes or clipboard",
    )
    p.add_argument(
        "--pinyin",
        action="store_true",
        help="type through the controller keyboard in offline demo library search",
    )
    p.add_argument(
        "--language",
        action="store_true",
        help="test title language with a virtual, disposable demo library",
    )
    p.add_argument(
        "--color",
        action="store_true",
        help="replay a recorded panel report in virtual Performance",
    )
    p.add_argument(
        "--flips",
        action="store_true",
        help="match DRM completions, only for the private Sway panel lab",
    )
    p.add_argument("--xwayland-xid", type=lambda value: int(value, 0),
                   help="target fullscreen Xwayland XID (decimal or 0x...)")
    p.add_argument("--xwayland-feedback", type=Path,
                   help="already-running, per-XID wp_presentation NDJSON producer log")
    p.add_argument("--xwayland-flip-log", type=Path,
                   help="already-running Sway DRM Odin flip trace, read only")
    p.add_argument("--xwayland-samples", type=int,
                   help="number of 4 ms read-only atomic-state samples (3..120, default 120)")
    group = p.add_mutually_exclusive_group(required=True)
    for name in ("rehearse", "panel", "client", "headless"):
        group.add_argument("--" + name, action="store_true")
    group.add_argument("--xwayland-per-frame", action="store_true",
                       help="observe the existing Sway/DSI-1 session; never start a trial")
    group.add_argument("--xwayland-auto", action="store_true",
                       help="one-command non-root local XCB/KMS timing capture; defaults to focused XID or own probe")
    p.add_argument("--xwayland-own", action="store_true", help="measure only a newly created private X11 probe window")
    p.add_argument("--xwayland-drm-fd", type=int,
                   help="optional inherited dedicated non-master KMS FD; default negotiates DRI3 on local DISPLAY")
    args = p.parse_args()
    if args.xwayland_auto:
        keep = {"root", "compositor", "lab", "hz", "xwayland_auto", "xwayland_xid",
                "xwayland_samples", "xwayland_drm_fd", "xwayland_own"}
        if (args.compositor not in ("sway", "sway-vk")
                or args.xwayland_xid is not None and not xwl_uint(args.xwayland_xid)
                or args.xwayland_own and args.xwayland_xid is not None
                or args.xwayland_drm_fd is not None and not 3 <= args.xwayland_drm_fd <= 0x7fffffff
                or args.xwayland_samples is not None and not 3 <= args.xwayland_samples <= 120
                or any(v for k, v in vars(args).items() if k not in keep)):
            p.error("--xwayland-auto needs Sway, optional XID, optional non-master FD and 3..120 samples")
        args.xwayland_samples = 120 if args.xwayland_samples is None else args.xwayland_samples
        return xwayland_auto(args)
    if args.xwayland_drm_fd is not None or args.xwayland_own:
        p.error("--xwayland-drm-fd/--xwayland-own require --xwayland-auto")
    xwl_inputs = (args.xwayland_xid, args.xwayland_feedback,
                  args.xwayland_flip_log, args.xwayland_samples)
    if args.xwayland_per_frame:
        if (args.compositor not in ("sway", "sway-vk")
                or not xwl_uint(args.xwayland_xid)
                or args.xwayland_feedback is None or args.xwayland_flip_log is None
                or args.xwayland_samples is not None and not 3 <= args.xwayland_samples <= 120):
            p.error("Xwayland capture needs Sway, XID, both live trace files and 3..120 samples")
        keep = {"root", "compositor", "lab", "hz", "xwayland_per_frame", "xwayland_xid",
                "xwayland_feedback", "xwayland_flip_log", "xwayland_samples"}
        if any(v for k, v in vars(args).items() if k not in keep):
            p.error("--xwayland-per-frame is incompatible with legacy trial options")
        args.xwayland_samples = 120 if args.xwayland_samples is None else args.xwayland_samples
        return xwayland_per_frame(args)
    if any(v is not None for v in xwl_inputs):
        p.error("Xwayland capture arguments require --xwayland-per-frame")
    require(os.geteuid() != 0, "run unprivileged")
    require(
        not args.flips
        or (
            (args.panel or args.client)
            and args.lab != "stock"
            and args.compositor.startswith("sway")
            and not args.stress
            and not args.pages
            and not args.decky
        ),
        "flip correlation needs an isolated Sway panel lab",
    )
    require(
        not args.late_field or (args.text and args.text != "absent" and not args.panel),
        "late field registration needs a virtual text exercise",
    )
    if args.before_menu:
        require(
            args.compositor in ("sway", "sway-vk")
            and args.lab != "stock"
            and not (
                args.panel
                or args.language
                or args.decky
                or args.color
                or args.flips
                or args.pinyin
                or args.text
            ),
            "pre-menu snapshot is virtual private Sway only",
        )
        args.pages = True
    if args.text:
        require(
            args.compositor in ("sway", "sway-vk")
            and not (
                args.panel
                or args.language
                or args.decky
                or args.color
                or args.flips
                or args.pinyin
            ),
            "text input is virtual Sway only",
        )
        args.pages = True
    if args.pinyin:
        require(
            not (args.panel or args.language or args.decky or args.color or args.flips),
            "pinyin exercise is virtual only",
        )
        args.pages = True
    if args.language:
        require(
            not (args.panel or args.decky or args.color or args.flips),
            "language fixture is virtual only",
        )
        args.pages = True
    if args.color:
        require(
            not (args.panel or args.decky or args.flips), "color replay is virtual only"
        )
        args.pages = True
    if args.control or args.virtual_hz or args.explain_timing:
        require(
            not (args.panel or args.stress or args.decky or args.pages or args.flips)
            and (not args.virtual_hz or args.compositor.startswith("sway")),
            "pacing controls are virtual only",
        )
    args.pages |= args.decky
    require(
        not args.screens
        or (args.pages and not args.panel and args.compositor != "kwin"),
        "page captures require virtual Sway",
    )
    args.stress |= args.pages
    require(not (args.menu_trace and (args.stress or args.control)), "menu trace requires a timed Guide")
    require(not (args.rgba8 and args.stress), "RGBA trials require timed presentation")
    require(not (args.panel and args.stress), "stress trials must be virtual")
    if args.compositor == "jay-virtual":
        require(
            not args.panel
            and args.lab == "stock"
            and not args.screens
            and re.fullmatch("[0-9a-f]{64}", args.jay_sha256 or ""),
            "Jay requires isolated virtual trials and a trusted digest",
        )
    else:
        require(args.jay_sha256 is None, "unexpected Jay digest")
    if args.compositor == "kwin":
        require(
            args.lab == "stock",
            "KWin has no wlroots rotation lab",
        )
    if args.rehearse:
        return subprocess.run(
            sandbox(args.root.resolve(strict=True), args),
            check=False,
            timeout=60 if args.stress else 30,
        ).returncode

    def interrupt(signum, frame):
        raise RuntimeError("trial was interrupted")

    for sig in (signal.SIGALRM, signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(sig, interrupt)
    signal.alarm(50 if args.stress else 22)
    if args.client:
        client(args)
    else:
        if args.panel:
            check_panel(args)
        execute(args)
    return 0


if __name__ == "__main__":
    sys.exit(main())
