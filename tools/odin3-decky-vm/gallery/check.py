#!/usr/bin/env python3
"""Only the pinned API2 panel and the packaged, isolated ARM64 renderer."""
import argparse
import asyncio
import json
import os
from pathlib import Path
import platform
import runpy
import sys

HERE = Path(__file__).resolve().parent
# The VM stages the checked keyboard utility next to this directory.
shared = HERE.parent / "keyboard/check.py"
if not shared.exists():
    shared = HERE.parents[1] / "odin3-decky-keyboard/check.py"
helpers = runpy.run_path(str(shared))
wire, packet, need = (helpers[key] for key in ("wire", "packet", "need"))
sample = runpy.run_path(str(HERE / "pixels.py"))["sample"]
PIN = "3ce6e667d216cbe08511067707259fc11128b7a32c54afc962f37d92bb341f08"
KEYS = [[], ["accept"], ["down"], ["right"], ["right"], ["down"], ["accept"],
        ["down"] * 21, ["up"] * 15, ["accept"], ["back"], ["back"], ["up"], ["back"]]
TARGETS = ("toggle", "toggle", "slider", "slider", "slider", "open", "row1",
           "row22", "row7", "choice", "row7", "open", "slider", "slider")


def boot():
    raw = helpers["regular"](HERE / "panel.mjs", 32768).replace(b"\r\n", b"\n")
    need(helpers["digest"](raw) == PIN, "fixture-revision")
    return {"action": "boot", "width": 590, "height": 700, "data": {
        "name": "Aurora Gallery", "version": "1", "language": "schinese",
        "apps": [], "messages": {}, "game": None, "visible": True, "readOnly": False,
        "source": raw.decode()}}


def verify(i, event, positions):
    x, y, scroll = (event.get(k) for k in ("x", "y", "scroll"))
    need(all(type(n) is int for n in (x, y, scroll)) and 0 <= x < 590 and 0 <= y < 700
         and 0 <= scroll <= 8192, "geometry")
    if i == 7:
        need(scroll > 0, "no-scroll")
    if i == 8:
        need(0 < scroll < positions[7], "no-return")
    if i == 10:
        need(scroll == positions[8], "lost-offset")
    if i not in (7, 8, 10):
        need(scroll == 0, "unexpected-scroll")
    changes = min(2, max(0, i - 2))
    previous = positions[-1] if positions else 0
    expected = dict(type="warning", code="gallery", index=i, ok=True, target=TARGETS[i],
                    x=x, y=y, depth=2 if i == 9 else int(6 <= i <= 10),
                    scroll=scroll, direction=(scroll > previous) - (scroll < previous),
                    enabled="true" if i else "false", value=20+5*changes, slider=changes,
                    toggle=int(i >= 1), modal=int(i >= 6), menu=int(i >= 9), unexpected=0)
    need(wire(event) == wire(expected), "wrong-state")
    positions.append(scroll)
    return x, y


async def drive(reader, writer, state):
    frames = 0
    positions = []

    async def send(*commands):
        writer.write(b"".join(map(wire, commands)))
        await writer.drain()

    async def receive(pixel=None):
        nonlocal frames
        while True:
            line = await reader.readline()
            if not line:
                return None
            need(line.endswith(b"\n") and len(line) <= 4096, "bad-line")
            item = packet(line)
            if item.get("type") != "frame":
                return item
            size = item.get("bytes")
            frames += 1
            need(len(item) == 2 and type(size) is int and 0 < size <= helpers["MAX_PNG"]
                 and frames <= 160, "bad-frame")
            rgb = sample(await reader.readexactly(size), *(pixel or (0, 0)), opaque=True)
            if pixel and rgb and all(abs(a-b) <= 3 for a, b in zip(rgb, (20+15*state["step"], 205, 127))):
                return "painted"

    await send(boot())
    need(wire(await receive()) == wire(dict(type="mounted", routeCount=0, alwaysRender=False)), "mount")
    for i, keys in enumerate(KEYS):
        state["step"] = i
        await send(*(dict(action="key", data=k) for k in keys),
                   dict(action="emit", data=dict(name="gallery", args=[i])))
        if i == 13:
            need(await receive() == {"type": "back"}, "root-back")
        event = await receive()
        need(isinstance(event, dict), "early-exit")
        pixel = verify(i, event, positions)
        need(await receive(pixel) == "painted", "missing-paint")
    state["step"] = len(KEYS)
    await send({"action": "dispose"})
    # bridge.py consumes disposed and can also exit on its 500ms deadline.
    # Require onDismount's explicit React cleanup evidence before clean EOF.
    need(wire(await receive()) == wire(dict(type="warning", code="gallery_end", ok=True)), "cleanup")
    need(await receive() is None, "late-message")
    return frames


async def run(args, state):
    need(sys.platform == "linux" and platform.machine() in ("aarch64", "arm64")
         and os.getuid() == os.geteuid() != 0, "private-arm64-only")
    boot()
    launcher, sha = helpers["package"](args.host.absolute(), args.host_js_sha256)
    proc = await asyncio.create_subprocess_exec(
        str(launcher), cwd="/", env={"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8"},
        stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.DEVNULL, limit=4096)
    try:
        frames = await asyncio.wait_for(drive(proc.stdout, proc.stdin, state), 132 if args.tcg else 35)
        need(await asyncio.wait_for(proc.wait(), 3) == 0, "renderer-exit")
    finally:
        proc.stdin.close()
        if proc.returncode is None:
            try:
                proc.kill()
            except ProcessLookupError:
                pass
            while await asyncio.wait_for(proc.stdout.read(65536), 3):
                pass
            await asyncio.wait_for(proc.wait(), 3)
    return dict(ok=True, steps=len(KEYS), frames=frames, disposed=True, host_js_sha256=sha)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--host", type=Path, required=True)
    parser.add_argument("--host-js-sha256", required=True)
    parser.add_argument("--tcg", action="store_true")
    state = {"step": -1}
    try:
        result = asyncio.run(run(parser.parse_args(), state))
    except Exception:
        print(json.dumps(dict(ok=False, step=state["step"])))
        sys.exit(1)
    print(json.dumps(result))
