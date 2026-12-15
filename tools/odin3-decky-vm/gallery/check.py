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
PIN = "d3d58b79b731f651d5c6ced4c33ceced2ef77663c6bdd4b78e91a7d61f570c69"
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


HANDOFF_PIN = "8208e3730b488f3b53919c8a331bc69dd5d83488c3722cc8614ab46c21ad4561"
HANDOFF_CLICKS = ((0, 0), (0, 1), (0, 1), (1, 1), (1, 1), (1, 1), (1, 2))


def handoff_boot():
    raw = helpers["regular"](HERE / "handoff.mjs", 32768).replace(b"\r\n", b"\n")
    need(helpers["digest"](raw) == HANDOFF_PIN, "handoff-revision")
    return {"action": "boot", "width": 590, "height": 700, "data": {
        "name": "Aurora Handoff", "version": "1", "language": "schinese", "accountScope": "sample-a",
        "apps": [], "messages": {}, "game": None, "visible": True, "readOnly": False,
        "source": raw.decode()}}


async def handoff(send, receive, reader, state):
    await send(handoff_boot())
    need(wire(await receive()) == wire(dict(type="mounted", routeCount=0, alwaysRender=False)), "mount")
    contact = {}

    def pointer(kind):
        return dict(action="pointer", data=dict(kind=kind, **contact))

    def key(value):
        return dict(action="key", data=value)

    def inspect(i):
        return dict(action="emit", data=dict(name="handoff", args=[i]))

    for i, clicks in enumerate(HANDOFF_CLICKS):
        state["step"] = i
        if i == 1:
            await send(pointer("down"), pointer("up"))
        elif i == 2:
            await send(dict(action="update", data=dict(language="spanish")))
        elif i == 3:
            await send(key("up"), key("accept"))
        elif i == 4:
            await send(pointer("down"), dict(action="visible", data=False), key("accept"), key("back"))
        elif i == 5:
            await send(dict(action="visible", data=True), pointer("up"))
        elif i == 6:
            await send(key("down"), key("accept"))
        await send(inspect(i))
        event = await receive()
        need(type(event) is dict, "early-exit")
        expected = dict(type="warning", code="handoff", index=i, ok=True, clicks=clicks)
        if i != 4:
            for k, limit in (("x", 590), ("y", 700), ("tx", 590), ("ty", 700)):
                n = event.get(k)
                need(type(n) is int and 0 <= n < limit, "geometry")
                expected[k] = n
            contact = dict(x=event["tx"], y=event["ty"])
        need(wire(event) == wire(expected), "handoff-state")
        if i != 4:
            need(await receive((event["x"], event["y"])) == "painted", "handoff-ring")

    # Wait for the page's terminal fault before asking GTK to stop. Commands
    # following dispose in the same write must not reach a retired instance.
    state["step"] = len(HANDOFF_CLICKS)
    await send(dict(action="update", data=dict(accountScope="sample-b")),
               key("accept"), pointer("down"), pointer("up"), inspect(7))
    need(await receive() == {"type": "error", "message": "Decky session changed"}, "handoff-identity")
    await send(dict(action="dispose"), inspect(8), key("accept"))
    need(wire(await receive()) == wire(dict(type="disposed", dismounted=True, revoked=None)), "handoff-cleanup")
    need(await reader.read(1) == b"", "handoff-late-output")


async def drive(reader, writer, state, *, check_handoff=False):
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

    if check_handoff:
        await handoff(send, receive, reader, state)
        return frames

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
    # A plain EOF on the 500ms deadline is not a teardown acknowledgement.
    need(wire(await receive()) == wire(dict(type="disposed", dismounted=True, revoked=None)), "cleanup")
    need(await receive() is None, "late-message")
    return frames


async def run(args, state):
    need(sys.platform == "linux" and platform.machine() in ("aarch64", "arm64")
         and os.getuid() == os.geteuid() != 0, "private-arm64-only")
    handoff_boot() if args.handoff else boot()
    launcher, sha = helpers["package"](args.host.absolute(), args.host_js_sha256)
    proc = await asyncio.create_subprocess_exec(
        str(launcher), cwd="/", env={"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8"},
        stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.DEVNULL, limit=4096)
    try:
        seconds = (90 if args.handoff else 132) if args.tcg else 35
        frames = await asyncio.wait_for(drive(proc.stdout, proc.stdin, state, check_handoff=args.handoff), seconds)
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
    steps = len(HANDOFF_CLICKS) if args.handoff else len(KEYS)
    return dict(ok=True, steps=steps, frames=frames, disposed=True, host_js_sha256=sha)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--host", type=Path, required=True)
    parser.add_argument("--host-js-sha256", required=True)
    parser.add_argument("--tcg", action="store_true")
    parser.add_argument("--handoff", action="store_true")
    state = {"step": -1}
    try:
        result = asyncio.run(run(parser.parse_args(), state))
    except Exception:
        print(json.dumps(dict(ok=False, step=state["step"])))
        sys.exit(1)
    print(json.dumps(result))
