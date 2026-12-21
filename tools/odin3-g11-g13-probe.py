#!/usr/bin/env python3
"""Run the *new* compiled probe against a private in-memory IPC host.

python3 -I -B tools/odin3-g11-g13-probe.py --probe /absolute/path/to/probe
This is a guest API/IPC callback test, not real keyboard placement, IME input,
Steam synchronization or handheld approval. It never starts the Aurora client.
"""
import argparse
import hmac
import json
import os
from pathlib import Path
import secrets
import socketserver
import subprocess
import sys
import tempfile
import threading
import time

TAG = "AURORA_G11_G13_NATIVE_ABI_V1"
SCHEMA = "aurora.g11-g13.isolated.v1"
ROWS = ("floating", "submit", "cancel", "stats", "leaderboard",
        "all", "drop", "consume", "exchange", "properties")
APP = 480
USER = 901
LIMIT = 16384


def need(test):
    if not test:
        raise ValueError("unexpected fixture input")


class Fixture:
    """Single synthetic identity. No upstream client, VDF or persistence."""
    def __init__(self, root, token):
        self.root = str(root)
        self.token = token
        self.ready = False
        self.pid = None
        self.events = []
        self.ids = set()
        self.floating = None
        self.score = None
        self.stock = 3
        self.seen = set()
        self.reject = False

    def hello(self):
        definitions = [{"id": 8, "name": "PROBE_SCORE", "kind": 1, "value": 0,
                        "default": 0, "min": None, "max": None, "increment_only": False}]
        ach = {"name": "PROBE_ACH", "block": 7, "bit": 0, "display_name": "probe",
               "description": "", "hidden": False, "icon": "", "icon_gray": "",
               "unlocked": False, "unlock_time": 0}
        return dict(t="Hello", app_id=APP, steam_id=USER, account="fixture",
                    persona_name="fixture", country="ZZ", ui_language="schinese",
                    game_language="schinese", level=0, owned=[APP], dlc=[], friends=[],
                    install_dir=self.root, steam_root=self.root, build_id=1, beta="",
                    stats={"crc": 17, "stats": definitions, "achievements": [ach]},
                    offline=True, overlay_enabled=False, big_picture=True, steam_deck=False)

    def answer(self, line):
        if line == ("%s %s\n" % (TAG, self.token)).encode():
            need(not self.ready)
            self.ready = True
            return ("isolated-v1 %s\n" % self.token).encode()
        # Typed JSON envelope matching steamclient::protocol; never forward.
        env = json.loads(line)
        need(self.ready and isinstance(env, dict)
             and isinstance(env.get("token"), str) and hmac.compare_digest(env["token"], self.token)
             and type(env.get("pid")) is int and env["pid"] > 0)
        if self.pid is None:
            self.pid = env["pid"]
        need(env["pid"] == self.pid)
        q = env["req"]
        t = q["t"]
        if t == "Hello":
            reply = self.hello()
        elif t == "Poll":
            events, self.events = self.events, []
            if not events:
                time.sleep(.005)
            reply = dict(t="Events", events=events)
        elif t == "TextInputOpen":
            ident = q["request_id"]
            need(type(ident) is int and ident > 0 and ident not in self.ids)
            self.ids.add(ident)
            if q["kind"] == "Floating":
                need(q["rect"] == [100, 200, 320, 48] and self.floating is None)
                self.floating = ident
            else:
                need(q["kind"] == "Modal" and q.get("rect") is None and q["char_max"] == 32
                     and q["existing_text"] == "keep-original" and q["description"] in
                     ("fixture-submit", "fixture-cancel"))
                submit = q["description"] == "fixture-submit"
                name = "submit" if submit else "cancel"
                need(name not in self.seen)
                self.seen.add(name)
                self.events.append(dict(e="GamepadTextInputDismissed", request_id=ident,
                                        app_id=APP, submitted=submit, text="拼音候选" if submit else "discard"))
            reply = dict(t="Ok")
        elif t == "TextInputDismiss":
            need(self.floating is not None and q["request_id"] == self.floating)
            self.floating = None
            self.seen.add("floating")
            reply = dict(t="Ok")
        elif t == "StoreStats":
            need(sorted(q["stats"]) == [[7, 1], [8, 19]] and q["crc"] == 17 and q["reset"] is False)
            self.seen.add("stats")
            # The exercised guest success callback requires synced=true. This
            # is ONLY a synthetic acknowledgement from our ephemeral host.
            reply = dict(t="Stored", eresult=1, crc=18, synced=True)
        elif t == "AchievementsUnlocked":
            need([x["title"] for x in q["unlocks"]] == ["probe"])
            reply = dict(t="Ok")
        elif t == "LbFind":
            need(q["name"] == "PROBE_LB" and q["create"] is False)
            self.seen.add("lb-find")
            reply = dict(t="LbFound", found=True, id=73, count=0, sort=2, display=1, name="PROBE_LB")
        elif t == "LbUpload":
            need("lb-find" in self.seen and q["lb"] == 73 and q["method"] == 2
                 and q["score"] == 37 and q["details"] == [11])
            self.score = q["score"], q["details"]
            reply = dict(t="LbUploaded", ok=True, changed=True, rank_new=1, rank_prev=0)
        elif t == "LbEntries":
            need(self.score and q["lb"] == 73 and q["request"] == 0 and q["start"] == q["end"] == 1 and q["users"] == [])
            self.seen.add("leaderboard")
            reply = dict(t="LbEntries", total=1, entries=[dict(steam_id=USER, rank=1, score=self.score[0],
                                                                details=self.score[1], ugc=0)])
        elif t == "ItemDefs":
            reply = dict(t="ItemDefs", defs=[])
        elif t == "Inventory":
            need(len(q) == 2)
            op, = set(q) - {"t"}
            value = q[op]
            props, item, definition = [], 7001, 12
            if op == "All":
                need(value is None)
                name, count = "all", self.stock
            elif op == "Drop":
                need(value == {"def": 12})
                self.stock += 1
                name, count = "drop", self.stock
            elif op == "Consume":
                need(value == {"item": 7001, "quantity": 1} and self.stock > 0)
                self.stock -= 1
                name, count = "consume", self.stock
            elif op == "Exchange":
                need(value == {"generate": 14, "destroy": [[7001, 1]]} and self.stock > 0)
                self.stock -= 1
                name, item, definition, count = "exchange", 7002, 14, 1
            else:
                need(op == "Modify" and value == [[7001, "probe", {"Str": "yes"}]])
                name, count, props = "properties", self.stock, [["probe", "yes"]]
            need(name not in self.seen)
            self.seen.add(name)
            reply = dict(t="Inventory", eresult=1, ticket=[],
                         items=[dict(id=item, **{"def": definition}, quantity=count, flags=0, props=props)])
        else:
            raise ValueError("not in isolated protocol")
        return json.dumps(reply, ensure_ascii=False, separators=(",", ":")).encode() + b"\n"


class Server(socketserver.TCPServer):
    def __init__(self, fixture):
        self.fixture = fixture
        super().__init__(("127.0.0.1", 0), Handler)


class Handler(socketserver.StreamRequestHandler):
    def handle(self):
        self.request.settimeout(1)
        try:
            line = self.rfile.readline(LIMIT + 1)
            need(0 < len(line) <= LIMIT and line.endswith(b"\n"))
            data = self.server.fixture.answer(line)
        except (ValueError, TypeError, KeyError, OSError, AttributeError, IndexError):
            self.server.fixture.reject = True
            data = b'{"t":"Err","message":"invalid fixture request"}\n'
        try:
            self.wfile.write(data)
        except OSError:
            pass


def sandbox(root, port, token):
    # No inherited IPC, Steam credentials, global config, profile or registry
    # selection is involved. Keep only OS loader settings which are necessary.
    env = {k: os.environ[k] for k in ("SystemRoot", "WINDIR") if k in os.environ}
    for var, leaf in {"HOME":"home","USERPROFILE":"home","XDG_CONFIG_HOME":"config",
                      "XDG_DATA_HOME":"data","XDG_CACHE_HOME":"cache","XDG_RUNTIME_DIR":"runtime",
                      "APPDATA":"config","LOCALAPPDATA":"data","TEMP":"tmp","TMP":"tmp","TMPDIR":"tmp"}.items():
        path = root / leaf
        path.mkdir(mode=0o700, exist_ok=True)
        env[var] = str(path)
    env.update(SteamAppId=str(APP), STEAMINRUST_IPC="tcp:127.0.0.1:%d|%s" % (port, token),
               STEAMINRUST_NO_INGAME_OVERLAY="1", STEAMINRUST_STEAM_INPUT="0")
    return env


def has_marker(exe):
    # Older probes fall through to real steam_api on unknown arguments.
    # Never execute one to discover its flags. This is a version guard for
    # an explicitly selected, trusted local binary, not a signature check.
    tag = TAG.encode()
    with exe.open("rb") as f:
        tail = b""
        for block in iter(lambda: f.read(65536), b""):
            if tag in tail + block:
                return True
            tail = block[-len(tag):]
    return False


def report(status, reason, rows=None):
    return dict(schema=SCHEMA, scope="isolated-native-loopback", status=status,
                reason=reason, device_acceptance=False, live_steam_acceptance=False,
                physical_ime_verified=False, rows=rows or {})


def combine(raw, code, fixture):
    pref = TAG.encode() + b" "
    lines = [x[len(pref):] for x in raw.splitlines() if x.startswith(pref)]
    try:
        need(len(lines) == 1)
        guest = json.loads(lines[0])
        need(type(guest) is dict and set(guest) == set(ROWS)
             and all(type(v) is bool for v in guest.values()))
    except (ValueError, TypeError):
        return report("failed", "missing_or_invalid_abi_report")
    result = {k: {"guest": guest[k], "host": k in fixture.seen} for k in ROWS}
    ok = code == 0 and fixture.ready and not fixture.reject and all(all(r.values()) for r in result.values())
    return report("passed" if ok else "failed", "verified_fixture" if ok else "incomplete_evidence", result)


def run(exe):
    try:
        exe = Path(exe).resolve(strict=True)
        if not exe.is_file() or not has_marker(exe):
            return report("not_run", "missing_or_legacy_native_probe")
        with tempfile.TemporaryDirectory(prefix="aurora-g11-g13-") as name:
            root = Path(name)
            token = secrets.token_hex(16)
            fixture = Fixture(root, token)
            with Server(fixture) as server:
                env = sandbox(root, server.server_address[1], token)
                thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": .02}, daemon=True)
                thread.start()
                try:
                    with (root / "native.out").open("w+b") as out:
                        proc = subprocess.run([str(exe), "--g11-g13-isolated"], shell=False, cwd=root, env=env,
                            stdin=subprocess.DEVNULL, stdout=out, stderr=subprocess.DEVNULL, timeout=45, check=False)
                        out.seek(0)
                        data = out.read(LIMIT + 1)
                finally:
                    server.shutdown()
                    thread.join()
                if len(data) > LIMIT:
                    return report("failed", "oversized_report")
                return combine(data, proc.returncode, fixture)
    except FileNotFoundError:
        return report("not_run", "missing_native_probe")
    except subprocess.TimeoutExpired:
        return report("failed", "timeout")
    except OSError:
        return report("not_run", "unavailable_native_runtime")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--probe", type=Path, default=Path(__file__).with_name(
        "odin3-g11-g13-native.exe" if os.name == "nt" else "odin3-g11-g13-native"),
        help="trusted locally built 64-bit probe, not steam_api or an old executable")
    result = run(parser.parse_args().probe)
    print(json.dumps(result, separators=(",", ":"), sort_keys=True))
    return 0 if result["status"] == "passed" else 1


if __name__ == "__main__":
    sys.exit(main())
