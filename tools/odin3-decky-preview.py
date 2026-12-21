#!/usr/bin/env python3
"""Run local, hash-pinned Decky ESM previews through the packaged isolated start-host.

Python 3.9+. No discovery, downloads, live RPC fallback or browser execution here.
Only --check is usable without a trusted Linux renderer. See odin3-decky-preview/.
"""

import argparse
import asyncio
import contextlib
import hashlib
import json
import os
from pathlib import Path, PureWindowsPath
import re
import signal
import stat
import struct
import sys
import tempfile
import time
import zlib

DATA = Path(__file__).absolute().with_suffix("")
COMMAND = 8 * 1024 * 1024
FRAME = 6 * 1024 * 1024
LINE = 192 * 1024
WIDTH, HEIGHT = 590, 694
METHOD = re.compile(r"[A-Za-z][A-Za-z0-9_]{0,95}")
KEYS = set("up down left right accept back a x y lb rb lt rt start select".split())
NPU = "Odin3 NPU Power"
CLASH = {"decky clash arm64", "decky clash", "decky-clash", "decky-clash-arm64"}
CLASH_READS = {"get_version", "get_config", "get_subscription_list", "get_dashboard_list",
               "get_ip", "check_update"}


def npu_panel(name):
    # Match the ASCII token/camel-case boundaries used by the native Decky grant gate.
    return bool(re.search(r"(?<![A-Za-z])[Nn][Pp][Uu]|[Nn][Pp][Uu](?![A-Za-z])|"
                          r"(?<=[a-z])N[Pp][Uu]|Npu|[Nn][Pp]u(?=[A-Z])", name))


def clash_panel(name):
    return name.strip().lower() in CLASH


STATE_READS = {"Vela": {"get_settings", "update_state", "npu_update_status", "check_npu_update", "game_state"},
               "LSFG-VK + SGSR": {"get_panel_state"}}


def resolution_value(value):
    if value is None or value in ("Native", "Default"):
        return True
    if not isinstance(value, str):
        return False
    match = re.fullmatch(r"([1-9][0-9]{0,4})x([1-9][0-9]{0,4})", value)
    return bool(match and all(int(part) <= 65535 for part in match.groups()))


def require(condition):
    if not condition:
        raise ValueError("invalid preview data")


def unique(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result)
        result[key] = value
    return result


def encode(value):
    # Keep JSON types distinct, including false vs 0. Reject NaN / Infinity.
    return json.dumps(value, sort_keys=True, ensure_ascii=False, allow_nan=False,
                      separators=(",", ":")).encode()


def decode(raw):
    value = json.loads(raw.decode("utf-8"), object_pairs_hook=unique)
    encode(value)
    return value


def local(path):
    # Do not resolve a symlink first and then attempt to check it.
    require(not str(path).startswith(("//", "\\\\")) and ".." not in path.parts)
    path = path.absolute()
    for part in (*reversed(path.parents), path):
        mode = part.lstat()
        require(not stat.S_ISLNK(mode.st_mode))
        if os.name == "nt":
            require(not (mode.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT))
    return path


def read(path, limit=COMMAND):
    path = local(path)
    require(path.is_file())
    with path.open("rb") as stream:
        raw = stream.read(limit + 1)
    require(0 < len(raw) <= limit)
    return raw


def action(step):
    if isinstance(step, str) and step in KEYS:
        return "key", step
    if isinstance(step, dict) and step.keys() == {"x", "y"}:
        require(all(type(v) is int for v in step.values()))
        require(0 <= step["x"] < WIDTH and 0 <= step["y"] < HEIGHT)
        return "pointer", dict(step, kind="click")
    if isinstance(step, list) and len(step) == 2 and step[0] == "visible" and type(step[1]) is bool:
        return "visible", step[1]
    raise ValueError("invalid step")


def entries(root, manifest):
    root = local(root)
    require(root.is_dir())
    items = decode(read(manifest, 256 * 1024))
    require(isinstance(items, list) and 0 < len(items) <= 64)
    for item in items:
        # Also accept the five-column inventory used by the offline probe.
        if isinstance(item, list) and len(item) == 5:
            directory, digest, name, version, _ = item
            require(isinstance(directory, str) and directory)
            item = dict(file=directory + "/dist/index.js", name=name, version=version, sha256=digest)
        require(isinstance(item, dict) and not item.keys() - {"file", "name", "version", "sha256", "steps"})
        name, version, file = item["name"], item["version"], item["file"]
        for label in (name, version):
            require(isinstance(label, str) and 0 < len(label) <= 128 and label.isprintable())
        require(name != "services" and isinstance(file, str) and file.endswith((".js", ".mjs")))
        require(not PureWindowsPath(file).anchor and "\\" not in file and ":" not in file)
        require(all(p not in ("", ".", "..") for p in file.split("/")))
        require(re.fullmatch("[a-fA-F0-9]{64}", item["sha256"]))
        steps = item.get("steps", [])
        require(isinstance(steps, list) and len(steps) <= 32)
        yield root / file, name, version, item["sha256"].lower(), [action(s) for s in steps]


def load_data(directory):
    fixtures, arguments, context = [
        decode(read(directory / (key + ".json"), 2 * 1024 * 1024))
        for key in ("fixtures", "arguments", "context")
    ]
    require(isinstance(context, dict) and not context.keys() - {"language", "game", "settings", "readOnly"})
    require(isinstance(context.get("language"), str) and type(context.get("readOnly")) is bool)
    require(isinstance(context.get("settings", {}), dict))
    game = context.get("game")
    appid = None
    if game is not None:
        require(isinstance(game, dict) and not game.keys() - {"appid", "display_name", "app_type", "installed"})
        appid = game["appid"]
        require(type(appid) is int and 0 < appid <= 0xffffffff)
        require(isinstance(game.get("display_name"), str))
    require(isinstance(fixtures, dict) and isinstance(arguments, dict) and fixtures.keys() == arguments.keys())
    allowed = {}
    for name, table in fixtures.items():
        require(isinstance(table, dict) and isinstance(arguments[name], dict))
        require(table.keys() == arguments[name].keys())
        if npu_panel(name):
            require(table.keys() <= {"get_npu_status"})
        if clash_panel(name):
            require(table.keys() <= CLASH_READS)
        if name in STATE_READS:
            require(table.keys() <= STATE_READS[name])
        if name == "services":
            require(table.keys() <= {"get_resolution", "get_app_details", "get_compat_tools"})
            if "get_app_details" in table:
                row = table["get_app_details"]
                require(isinstance(row, dict) and type(row.get("appid")) is int and row["appid"] == appid)
                require(isinstance(row.get("launch_options"), str) and isinstance(row.get("compat_tool"), str))
        for method, result in table.items():
            variants = arguments[name][method]
            require(METHOD.fullmatch(method) and isinstance(variants, list) and variants)
            if npu_panel(name) or (clash_panel(name) and method == "get_subscription_list"):
                require(variants == [[]])
            if name == "services" and method == "get_resolution":
                require(resolution_value(result))
            if clash_panel(name) and method == "get_subscription_list":
                subscription_archive(result)  # validate, never export the fixture archive
            for args in variants:
                scoped = result
                if name == "services":
                    require(isinstance(args, dict))
                    require((method == "get_compat_tools" and not args)
                            or (appid is not None and encode(args) == encode({"appid": appid})))
                else:
                    require(isinstance(args, list))
                    if name == "Vela" and method == "game_state":
                        require(appid is not None and len(args) == 3 and args[0] == str(appid))
                        require(resolution_value(args[1]) and args[2] in ("", None))
                    if name == "LSFG-VK + SGSR" and method == "get_panel_state":
                        require(len(args) == 1 and type(args[0]) is int and args[0] in (0, appid))
                        # A global panel response cannot certify a per-game model or override.
                        # New fixtures may supply separate snapshots; old fixtures stay readable.
                        if isinstance(result, dict) and set(result) == {"by_app"}:
                            scopes = result["by_app"]
                            require(isinstance(scopes, dict) and set(scopes) <= {"0", str(appid)})
                            scoped = scopes.get(str(args[0]))
                        require(scoped is None or isinstance(scoped, dict))
                        if scoped is None or type(scoped.get("app_id")) is not int or scoped["app_id"] != args[0]:
                            continue
                key = name, method, encode(args)
                require(key not in allowed)
                allowed[key] = scoped
    return fixtures.keys(), allowed, context


def boot(entry, context):
    path, name, version, digest, _ = entry
    raw = read(path)
    require(hashlib.sha256(raw).hexdigest() == digest)
    game = context.get("game")
    return dict(context, apps=[game] if game else [], visible=True, name=name, version=version,
                source=raw.decode("utf-8"), readOnly=context["readOnly"] or npu_panel(name) or clash_panel(name))


def reply(msg, name, allowed):
    ident, method = msg["id"], msg["method"]
    require(type(ident) is int and 0 < ident < 2**53 and isinstance(method, str))
    require(msg["type"] in ("call", "service"))
    table = "services" if msg["type"] == "service" else name
    key = table, method, encode(msg.get("args"))
    boundary = ((not npu_panel(name) or (msg["type"] == "call" and method == "get_npu_status"
                                         and msg.get("args") == []))
                and (not clash_panel(name) or (msg["type"] == "call" and method in CLASH_READS))
                and (name not in STATE_READS or msg["type"] == "service" or method in STATE_READS[name]))
    if not boundary or key not in allowed or msg.keys() != {"type", "method", "args", "id"}:
        return {"id": ident, "error": "Unavailable in isolated preview"}
    return {"id": ident, "result": allowed[key]}


def subscription_archive(items):
    # In-memory format exercised on explicitly supplied preview fixtures, not a plugin backup.
    require(isinstance(items, (dict, list)) and len(items) <= 2048)
    data = encode({"format": 1, "subscriptions": items})
    require(len(data) <= 256 * 1024)
    return data


def compare_subscription_archive(raw, current):
    # Verify an isolated restoration without assigning to current, contacting Clash or writing a file.
    require(isinstance(raw, bytes) and len(raw) <= 256 * 1024)
    stored = decode(raw)
    require(isinstance(stored, dict) and set(stored) == {"format", "subscriptions"})
    require(type(stored["format"]) is int and stored["format"] == 1)
    return subscription_archive(stored["subscriptions"]) == subscription_archive(current)


def observe(name, msg, value, seen):
    # Last successful synthetic reply per scope. Publish only fixed labels, never fixture values.
    typ, method, args = msg["type"], msg["method"], msg["args"]
    if typ == "service" and method == "get_resolution":
        seen["app_resolution"] = ("no_override" if value is None else "default" if value == "Default"
                                  else "native" if value == "Native" else "dimensions")
    elif typ == "call" and clash_panel(name) and method == "get_subscription_list":
        if compare_subscription_archive(subscription_archive(value), value):
            seen["clash_archive"] = "nonempty_fixture_roundtrip" if value else "empty_fixture_roundtrip"
    elif typ == "call" and npu_panel(name) and method == "get_npu_status":
        seen["npu"] = "status_only"
    elif typ == "call" and name == "LSFG-VK + SGSR" and method == "get_panel_state":
        key = "lsfg_global" if args[0] == 0 else "lsfg_app"
        profile = value.get("profile")
        if isinstance(profile, dict) and isinstance(profile.get("odin_model"), str) and profile["odin_model"]:
            seen[key + "_model"] = "off" if profile["odin_model"] == "off" else "reported"
        if args[0] != 0 and type(value.get("has_app_override")) is bool:
            seen["lsfg_app_override"] = "set" if value["has_app_override"] else "not_set"
    elif typ == "call" and name == "Vela" and method in ("game_state", "get_settings"):
        if not isinstance(value, dict) or value.get("ok") is not True or not isinstance(value.get("data"), dict):
            return
        data = value["data"]
        if type(data.get("paused_all")) is bool:
            seen["vela_global_pause"] = "paused" if data["paused_all"] else "not_paused"
        if method == "game_state" and isinstance(data.get("model"), str) and data["model"]:
            seen["vela_app_model"] = "off" if data["model"] == "off" else "reported"


def command(action, data):
    payload = encode(dict(action=action, data=data, width=WIDTH, height=HEIGHT)) + b"\n"
    require(len(payload) <= COMMAND)
    return payload


def validate_png(raw):
    require(raw.startswith(b"\x89PNG\r\n\x1a\n"))
    offset, image = 8, False
    while offset + 12 <= len(raw):
        size, kind = struct.unpack_from(">I4s", raw, offset)
        end = offset + 8 + size
        require(end + 4 <= len(raw))
        require(zlib.crc32(raw[offset + 4 : end]) == struct.unpack_from(">I", raw, end)[0])
        if offset == 8:
            require(kind == b"IHDR" and size == 13)
            require(struct.unpack_from(">II", raw, 16) == (WIDTH, HEIGHT))
        if kind == b"IDAT" and size:
            image = True
        offset = end + 4
        if kind == b"IEND":
            require(image and size == 0 and offset == len(raw))
            return
    raise ValueError("incomplete frame")


def save(directory, index, step, png):
    if directory and png:
        # New private output directory, one exclusive file per settled step.
        target = directory / f"{index:02d}-{step:02d}.png"
        fd = os.open(target, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        with os.fdopen(fd, "wb") as stream:
            stream.write(png)


async def post(proc, payload):
    proc.stdin.write(payload)
    await proc.stdin.drain()


async def interact(proc, payload, name, steps, allowed, result, start, directory, settle, keyboard):
    await post(proc, payload)
    due, last, step = None, None, 0
    pending = asyncio.create_task(proc.stdout.readline())
    try:
        for _ in range(4096):
            if due is not None:
                remaining = due - time.monotonic()
                if remaining <= 0 or not (await asyncio.wait({pending}, timeout=remaining))[0]:
                    save(directory, result["id"], step, last)
                    if step == len(steps):
                        return
                    await post(proc, command(*steps[step]))
                    step += 1
                    result["steps"] = step
                    last = None
                    due = time.monotonic() + settle
                    continue
            line = await pending
            require(line.endswith(b"\n") and len(line) <= LINE)
            msg = decode(line)
            kind = msg["type"]
            if kind == "frame":
                size = msg["bytes"]
                require(type(size) is int and 0 < size <= FRAME)
                last = await proc.stdout.readexactly(size)
                validate_png(last)
                if not result["frames"]:
                    result["first_frame_ms"] = elapsed(start)
                result["frames"] += 1
            elif kind == "mounted":
                require(not result["registered"])
                result["registered"] = True
                result["mount_ms"] = elapsed(start)
            elif kind in ("call", "service"):
                answer = reply(msg, name, allowed)
                result[kind] += 1
                if "error" in answer:
                    result["rejected"] += 1
                else:
                    observe(name, msg, answer["result"], result["fixture_state"])
                await post(proc, command("reply", answer))
            elif kind == "keyboard":
                ident = msg["id"]
                require(type(ident) is int and 0 < ident < 2**53)
                if not msg.get("cancel"):
                    if (keyboard and not (npu_panel(name) or clash_panel(name)) and msg.get("secret") is False
                            and msg.get("value") == "" and msg.get("inputType") in ("search", "text")):
                        data = dict(id=ident, value="奥罗拉", caret=3)
                        result["edits"] += 1
                    else:
                        data = dict(id=ident, cancel=True)
                    await post(proc, command("input", data))
            elif kind == "warning":
                result["warnings"] += 1
            elif kind == "error":
                result["errors"] += 1
                return
            elif kind in ("back", "close"):
                result["navigation"] += 1
            else:
                raise ValueError("unexpected renderer message")
            if due is None and result["registered"] and result["frames"]:
                due = time.monotonic() + settle
            pending = asyncio.create_task(proc.stdout.readline())
        raise ValueError("too many renderer messages")
    finally:
        pending.cancel()
        await asyncio.gather(pending, return_exceptions=True)


def elapsed(start):
    return round((time.monotonic() - start) * 1000, 2)


async def shutdown(proc, grace=2.0):
    # A renderer can still be blocked writing a PNG when we request disposal.
    # Keep consuming stdout concurrently with flushing stdin AND waiting for exit.
    async def drain():
        while await proc.stdout.read(65536):
            pass

    async def finish():
        await post(proc, command("dispose", None))
        proc.stdin.close()
        await proc.stdin.wait_closed()
        await proc.wait()

    reader = asyncio.create_task(drain())
    normal = False
    try:
        await asyncio.wait_for(finish(), grace)
        await asyncio.wait_for(asyncio.shield(reader), grace)
        normal = True
    except (OSError, asyncio.TimeoutError, RuntimeError):
        pass
    finally:
        if not normal:
            # If finish() got as far as close(), the POSIX transport may
            # already have released its event loop. Only abort an open pipe
            # whose write or drain could still be stalled.
            if not proc.stdin.is_closing():
                proc.stdin.transport.abort()
            for hard in (False, True):
                # The drain task may not yet have run when a peer closes
                # immediately. An exited peer at EOF needs no signal.
                if proc.returncode is not None and (reader.done() or proc.stdout.at_eof()):
                    break
                with contextlib.suppress(ProcessLookupError):
                    if os.name == "posix":
                        os.killpg(proc.pid, signal.SIGKILL if hard else signal.SIGTERM)
                    elif proc.returncode is None:
                        proc.kill()
                try:
                    await asyncio.wait_for(proc.wait(), 1)
                    await asyncio.wait_for(asyncio.shield(reader), 1)
                    break
                except (OSError, asyncio.TimeoutError):
                    continue
        reader.cancel()
        await asyncio.gather(reader, return_exceptions=True)
    return normal and proc.returncode == 0


async def render(index, argv, payload, name, steps, allowed, directory=None, timeout=8,
                 settle=0.45, keyboard=False):
    result = dict(id=index, registered=False, frames=0, steps=0, call=0, service=0,
                  warnings=0, errors=0, rejected=0, edits=0, navigation=0, status="failed", fixture_state={})
    with tempfile.TemporaryDirectory() as scratch:
        env = {"PATH": "/usr/bin", "LANG": "C.UTF-8", "HOME": scratch}
        if os.name == "nt":  # synthetic pipe tests
            env["SystemRoot"] = os.environ["SystemRoot"]
        start = time.monotonic()
        proc = await asyncio.create_subprocess_exec(
            *argv, cwd=scratch, env=env, start_new_session=os.name == "posix",
            stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.DEVNULL, limit=LINE,
        )
        try:
            await asyncio.wait_for(interact(proc, payload, name, steps, allowed, result,
                                            start, directory, settle, keyboard), timeout)
            if not result["errors"] and not result["rejected"] and result["registered"] and result["frames"]:
                result["status"] = "ok"
        except asyncio.TimeoutError:
            result["status"] = "timeout"
        except (OSError, ValueError, KeyError, TypeError, EOFError, RecursionError):
            result["status"] = "protocol_error"
        finally:
            end = time.monotonic()
            result["clean_exit"] = await shutdown(proc)
            result["exit_ms"] = elapsed(end)
            result["total_ms"] = elapsed(start)
            if not result["clean_exit"] and result["status"] == "ok":
                result["status"] = "exit_failed"
    return result


class Parser(argparse.ArgumentParser):
    def error(self, message):
        # argparse normally echoes untrusted paths and argument values.
        raise ValueError("invalid command")


async def run(args):
    names, allowed, context = load_data(args.data)
    items = list(entries(args.root, args.manifest))
    require(0.05 <= args.settle <= 5 and 0.2 <= args.timeout <= 120)
    # Validate the entire batch before launching, then hash the exact bytes
    # passed to each host again so a subsequent file replacement fails closed.
    for item in items:
        require(item[1] in names)
        command("boot", boot(item, context))
    if args.check:
        return {"status": "checked", "count": len(items)}
    require(sys.platform == "linux" and os.geteuid() != 0 and args.host is not None)
    host = local(args.host)
    require(host.name == "start-host" and host.is_file() and os.access(host, os.X_OK))
    for sidecar in ("host.js", "bridge.py"):
        require(local(host.with_name(sidecar)).is_file())
    output = args.screenshots
    if output:
        local(output.parent)
        output.mkdir(mode=0o700)
        require(stat.S_IMODE(output.stat().st_mode) == 0o700)
    rows = []
    for index, item in enumerate(items):
        config = boot(item, context)
        row = await render(index, [str(host)], command("boot", config), item[1], item[4],
                           allowed, output, args.timeout, args.settle,
                           args.keyboard and not config["readOnly"])
        rows.append(row)
    return {"status": "ok" if all(row["status"] == "ok" for row in rows) else "failed",
            "results": rows}


def main(argv=None):
    parser = Parser(prog="odin3-decky-preview", description=__doc__, allow_abbrev=False)
    parser.add_argument("--root", required=True, type=Path, help="explicit local ESM root")
    parser.add_argument("--manifest", required=True, type=Path, help="local JSON inventory")
    parser.add_argument("--data", type=Path, default=DATA, help="synthetic JSON directory")
    parser.add_argument("--host", type=Path, help="trusted packaged start-host executable")
    parser.add_argument("--check", action="store_true", help="verify inputs only, never launch")
    parser.add_argument("--screenshots", type=Path, help="new private directory (off by default)")
    parser.add_argument("--timeout", type=float, default=8, help="seconds per preview")
    parser.add_argument("--settle", type=float, default=0.45, help="seconds after first frame or input")
    parser.add_argument("--keyboard", action="store_true", help="test empty non-secret text fields")
    try:
        summary = asyncio.run(run(parser.parse_args(argv)))
    except (Exception, KeyboardInterrupt):
        print('{"status":"invalid_or_unavailable"}')
        return 2
    print(json.dumps(summary, allow_nan=False, sort_keys=True))
    return 0 if summary["status"] in ("checked", "ok") else 1


if __name__ == "__main__":
    sys.exit(main())
