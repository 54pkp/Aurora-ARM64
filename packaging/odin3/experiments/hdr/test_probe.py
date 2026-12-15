#!/usr/bin/env python3
"""Run the built probe against a disposable, read-only subset of Wayland.

No display server, system socket, renderer, seat or device is needed. Only
client requests on the allow-list below are accepted. Run as an ordinary user.
"""

import argparse
import json
import os
import socket
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPORT = Path(__file__).resolve().parents[4] / "tools" / "odin3-hdr-report.py"
MANAGER = "wp_color_manager_v1"
OUTPUT = "wl_output"
SRGB = (640000, 330000, 300000, 600000, 150000, 60000, 312700, 329000)
BT2020 = (708000, 292000, 170000, 797000, 131000, 46000, 312700, 329000)


def check(condition, message):
    if not condition:
        raise AssertionError(message)


def pack(*args):
    data = bytearray()
    for value in args:
        if isinstance(value, str):
            string = value.encode("ascii") + b"\0"
            data += struct.pack("=I", len(string)) + string
            data += bytes(-len(string) % 4)
        else:
            data += struct.pack("=I", value)
    return bytes(data)


def event(obj, opcode, *args):
    body = pack(*args)
    return pack(obj, ((len(body) + 8) << 16) | opcode) + body


class Display:
    """One connection. Object IDs may be reused after wl_display.delete_id."""

    def __init__(self, case):
        self.case = case
        self.objects = {1: ("wl_display", 0)}
        self.globals = {11: (OUTPUT, 2 if case == "anonymous" else 4)}
        self.bound = 0
        if case != "absent":
            self.globals[12] = (MANAGER, 1 if case == "legacy" else 2)
        if case == "mixed":
            self.globals[13] = (OUTPUT, 4)
        self.sent_description = False

    def bind(self, body):
        name, size = struct.unpack_from("=II", body)
        interface, advertised = self.globals[name]
        version, obj = struct.unpack_from("=II", body, 8 + ((size + 3) & ~3))
        check(0 < version <= advertised and body == pack(name, interface, version, obj),
              "unexpected global bind")
        self.objects[obj] = (interface, name)
        if interface == OUTPUT:
            # wl_output.geometry, mode, name and done. Names are synthetic.
            events = event(obj, 0, 0, 0, 100, 100, 0, "fixture", "fixture", 0)
            events += event(obj, 1, 3, 1080, 1920, 120000)
            if version >= 4:
                events += event(obj, 4, "DSI-1" if name == 11 else "DP-1")
            if version >= 2:
                events += event(obj, 2)
            return events
        self.bound = version
        # Sway 1.12 / wlroots 0.20.2 announces PQ even on an SDR output.
        curves = [2, 11, 5, 1] + ([14] if version >= 2 else [])
        return (event(obj, 1, 1) + event(obj, 1, 5) + event(obj, 0, 0)
                + b"".join(event(obj, 2, tf) for tf in curves)
                + event(obj, 3, 1) + event(obj, 3, 6) + event(obj, 4))

    def request(self, obj, opcode, body):
        kind, name = self.objects[obj]
        if kind == "wl_display":
            new, = struct.unpack("=I", body)
            if opcode == 0:  # sync
                return event(new, 0, 1) + event(1, 1, new)
            if opcode == 1:  # get_registry
                self.registry = new
                self.objects[new] = ("wl_registry", 0)
                return b"".join(event(new, 0, n, *v) for n, v in self.globals.items())
        if kind == "wl_registry" and opcode == 0:
            return self.bind(body)
        if opcode == 0 and not body and kind in (OUTPUT, MANAGER, "cm_output", "image"):
            del self.objects[obj]
            return event(1, 1, obj)
        if kind == MANAGER and opcode == 1:  # get_output
            new, output = struct.unpack("=II", body)
            check(self.objects[output][0] == OUTPUT, "invalid wl_output")
            self.objects[new] = ("cm_output", self.objects[output][1])
            return b""
        if kind == "cm_output" and opcode == 1:  # get_image_description
            new, = struct.unpack("=I", body)
            self.objects[new] = ("image", name)
            self.sent_description = True
            if self.case == "failed":
                return event(new, 0, 0, "fixture-private-diagnostic")
            ready = event(new, 2, 1, name) if self.bound == 2 else event(new, 1, name)
            if self.case == "changed":
                ready += event(obj, 0)  # image_description_changed
            if self.case == "removed":
                ready += event(self.registry, 1, name)  # wl_registry.global_remove
            return ready
        if kind == "image" and opcode == 1:  # get_information
            new, = struct.unpack("=I", body)
            check(self.case != "failed", "get_information after failed")
            pq = name == 13
            xy = BT2020 if pq else SRGB
            lum = (50, 10000, 203) if pq else (2000, 80, 80)
            info = event(new, 3, 6 if pq else 1) + event(new, 2, *xy)
            info += event(new, 5, 11 if pq else 2) + event(new, 6, *lum)
            info += event(new, 7, *xy)
            if self.case != "incomplete":
                info += event(new, 8, *lum[:2])
            if self.case == "stall":
                return info  # No done. Probe must enforce its own deadline.
            return info + event(new, 0) + event(1, 1, new)
        raise AssertionError(f"unexpected request {kind}.{opcode}")

    def serve(self, connection):
        deadline = time.monotonic() + 8
        pending = b""
        for _ in range(128):
            connection.settimeout(max(0.01, deadline - time.monotonic()))
            chunk = connection.recv(4096)
            if not chunk:
                check(not pending, "client left a partial request")
                return
            pending += chunk
            while len(pending) >= 8:
                obj, word = struct.unpack_from("=II", pending)
                length = word >> 16
                check(8 <= length <= 4096 and length % 4 == 0, "bad request size")
                if len(pending) < length:
                    break
                reply = self.request(obj, word & 0xffff, pending[8:length])
                pending = pending[length:]
                if reply:
                    connection.sendall(reply)
        raise AssertionError("too many client messages")


def run(binary, case):
    display = Display(case)
    with tempfile.TemporaryDirectory(prefix="hdr-") as runtime, \
            socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
        listener.bind(str(Path(runtime) / "wayland-test"))
        listener.listen(1)
        listener.settimeout(3)
        env = {"XDG_RUNTIME_DIR": runtime, "WAYLAND_DISPLAY": "wayland-test"}
        with subprocess.Popen([binary], env=env, stdin=subprocess.DEVNULL,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
            try:
                connection, _ = listener.accept()
                with connection:
                    try:
                        display.serve(connection)
                    except (BrokenPipeError, ConnectionResetError):
                        # Client may disconnect before the final delete_id.
                        pass
                out, err = child.communicate(timeout=2)
            finally:
                if child.poll() is None:
                    child.kill()
    check(case == "absent" or display.sent_description, "output was never queried")
    if case in ("changed", "removed", "incomplete", "stall"):
        expected = 124 if case == "stall" else 1
        check(child.returncode == expected and not out, "unexpected exit or partial snapshot")
        return
    check(child.returncode == 0, f"probe failed: {err!r}")
    check(b"fixture-private-diagnostic" not in out + err, "diagnostic was copied")
    raw = json.loads(out)
    check(raw["bound_version"] == display.bound, "wrong bound version")
    if case == "failed":
        check(raw["outputs"][0]["failure_cause"] == 0, "failed cause missing")
    report = subprocess.run([sys.executable, "-B", REPORT, "--probe", "-"], input=out,
                            stdout=subprocess.PIPE, check=True, timeout=5)
    result = json.loads(report.stdout)
    section = result["probe"]
    check(section["pq"] == (case != "absent"), "wrong input capabilities")
    expected = {"DSI-1": ("ready", "gamma22")}
    if case == "anonymous":
        expected = {None: ("ready", "gamma22")}
    if case == "absent":
        expected = {"DSI-1": ("unavailable", "unknown")}
    if case == "mixed":
        expected["DP-1"] = ("ready", "pq-bt2020")
    if case == "failed":
        expected = {"DSI-1": ("failed", "unknown")}
    got = {o["name"]: (o["status"], o["encoding"]) for o in section["outputs"]}
    check(got == expected, f"wrong per-output results: {got!r}")
    check("observations" not in result, "protocol input inferred physical evidence")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("probe", type=Path)
    args = parser.parse_args()
    if not sys.platform.startswith("linux") or os.geteuid() == 0:
        parser.error("run as a non-root Linux user")
    binary = args.probe.resolve(strict=True)
    for case in ("absent", "legacy", "anonymous", "mixed", "failed", "changed",
                 "removed", "incomplete", "stall"):
        run(binary, case)
        print("ok", case)


if __name__ == "__main__":
    main()
