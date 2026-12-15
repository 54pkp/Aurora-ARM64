#!/usr/bin/env python3
"""Query the color protocol on a new, private virtual output only."""

import argparse
import json
import os
import runpy
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from types import SimpleNamespace


def sample(name, mode, rate):
    tools = runpy.run_path("/app/test.py")
    tools["sandbox_check"]()
    if (
        os.environ.get("WAYLAND_DISPLAY")
        or os.environ.get("DISPLAY")
        or list(Path("/tmp/run").glob("wayland-*"))
    ):
        raise ValueError("expected an empty virtual session")
    args = SimpleNamespace(panel=False, compositor=name, hz=rate, lab=mode)
    env = dict(os.environ)
    launch = tools["compositor"](args, Path("/app"), env)
    jay = name == "jay-virtual"
    with (
        tempfile.TemporaryFile() as log,
        tools["running"](launch, env=env, stderr=log, stdout=log) as server,
    ):
        client = tools["ready"](
            lambda: tools["verified_socket"](Path("/tmp/run"), server, jay=jay), 7
        )
        display = client[0] if jay else client
        time.sleep(0.4)
        if jay:
            tools["configure_jay"](display.name, rate)
        if name in ("kwin", "jay-virtual"):
            tools["virtual_tools"]()["read_virtual_mode"](display.name, rate)
        data = subprocess.check_output(
            ["/app/odin3-hdr-probe"],
            env=dict(os.environ, WAYLAND_DISPLAY=display.name),
            timeout=9,
        )
        report = json.loads(data)
        if report.get("schema") != "odin3-hdr-probe-v1" or not report.get("complete"):
            raise ValueError("incomplete protocol snapshot")
        print(json.dumps(report, ensure_ascii=True))


def run(args):
    root = args.directory.resolve(strict=True)
    probe = root / "odin3-hdr-probe"
    if os.geteuid() == 0 or not probe.is_file() or probe.resolve(strict=True) != probe:
        raise ValueError("expected a regular probe and unprivileged user")
    tools = runpy.run_path(str(root / "odin3-scanout-test.py"))
    fields = dict.fromkeys(
        ["screens", "pages", "color", "pre_rotate", "rgba8", "stress", "instant", "decky", "language", "pinyin", "text", "late_field", "before_menu", "flips", "virtual_hz", "control"],
        False,
    )
    # Keep exactly the same read-only bindings and compositor settings as
    # the virtual scanout test. Never ask for a physical display or seat.
    options = SimpleNamespace(
        **fields,
        panel=False,
        rehearse=True,
        compositor=args.name,
        lab=args.lab,
        hz=args.hz,
        jay_sha256=args.jay_sha256,
    )
    cmd = tools["sandbox"](root, options)
    shell = cmd.index("/bin/sh")
    boot = cmd[shell + 2]
    if not boot.endswith(
        'exec dbus-run-session -- /usr/bin/python3 /app/test.py "$@"\n'
    ):
        raise ValueError("unknown sandbox entry point")
    boot = boot.replace("/app/test.py", "/app/virtual.py")
    return subprocess.run(
        cmd[:shell]
        + [
            "--ro-bind",
            str(probe),
            "/app/odin3-hdr-probe",
            "--ro-bind",
            str(Path(__file__).resolve()),
            "/app/virtual.py",
            "/bin/sh",
            "-c",
            boot,
            "probe",
            "/app",
            args.name,
            "--inside",
            "--hz",
            str(args.hz),
            "--lab",
            args.lab,
        ],
        timeout=23,
        check=False,
    ).returncode


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    parser.add_argument("name", choices=["sway", "sway-vk", "kwin", "jay-virtual"])
    parser.add_argument("--lab", choices=["stock", "on", "off"], default="stock")
    parser.add_argument("--hz", type=int, choices=[60, 120], default=120)
    parser.add_argument("--jay-sha256")
    parser.add_argument("--inside", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.lab != "stock" and args.name != "sway-vk":
        parser.error("a private build is only selected for sway-vk")
    if args.inside:
        if Path(__file__) != Path("/app/virtual.py") or args.directory != Path("/app"):
            parser.error("missing private environment")
        sample(args.name, args.lab, args.hz)
        return 0
    return run(args)


if __name__ == "__main__":
    sys.exit(main())
