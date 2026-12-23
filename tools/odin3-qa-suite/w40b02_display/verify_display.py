"""W40B-02: verify DISPLAY for one separately authorized QA child on Linux."""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path, PurePosixPath
import re
import socket
import stat
import struct
import sys
from typing import NamedTuple


class Blocked(Exception):
    """An unproved or changed precondition. Messages contain no raw proc data."""


class Process(NamedTuple):
    uid: int
    parent: int
    start: int
    executable: str


KEYS = (b"XDG_RUNTIME_DIR", b"SWAYSOCK", b"WAYLAND_DISPLAY", b"DISPLAY")
SESSION = tuple(key.decode("ascii") for key in KEYS[:3])
DISPLAY = re.compile(r":(0|[1-9][0-9]{0,4})")
WAYLAND = re.compile(r"wayland-[0-9]+")
LIMIT = 1024 * 1024


def selected_env(raw):
    """Never return the rest of /proc/PID/environ, including XAUTHORITY."""
    if len(raw) > LIMIT:
        raise Blocked("selected process environment is too large")
    output = {}
    for entry in raw.split(b"\0"):
        key, sep, value = entry.partition(b"=")
        if sep and key in KEYS:
            name = key.decode("ascii")
            if name in output:
                raise Blocked("duplicate display-context key")
            try:
                output[name] = value.decode("utf-8")
            except UnicodeError:
                raise Blocked("non-UTF-8 display context") from None
    return output


def session_paths(env):
    vals = tuple(env.get(k, "") for k in SESSION)
    if not all(vals) or any(not v.isprintable() for v in vals):
        raise Blocked("QA MainPID lacks a complete display context")
    root, ipc = map(PurePosixPath, vals[:2])
    if not root.is_absolute() or root == PurePosixPath("/") or not ipc.is_absolute():
        raise Blocked("display paths must be absolute and scoped to a private runtime directory")
    if ipc.parent != root or not re.fullmatch(r"sway-ipc[.0-9-]*\.sock", ipc.name):
        raise Blocked("Sway IPC must be directly inside the same runtime directory")
    if not WAYLAND.fullmatch(vals[2]):
        raise Blocked("unsupported Wayland socket name")
    return root, ipc, root / vals[2]


def x11_name(value):
    match = DISPLAY.fullmatch(value or "")
    if not match:
        raise Blocked("no verified plain local DISPLAY; do not guess or use a forwarded display")
    return "/tmp/.X11-unix/X" + match[1]


def listeners(raw, path):
    """Return one pathname listener and (if present) the exact abstract listener."""
    wanted = {path: [], "@" + path: []}
    for line in raw.splitlines()[1:]:
        fields = line.split(maxsplit=7)
        if len(fields) != 8 or fields[7] not in wanted:
            continue
        flags, kind, state, inode = fields[3:7]
        if kind == "0001" and state == "01" and int(flags, 16) & 0x10000:
            wanted[fields[7]].append(int(inode))
    plain, abstract = wanted[path], wanted["@" + path]
    if len(plain) != 1 or len(abstract) > 1:
        raise Blocked("missing or ambiguous local X11 socket listener")
    return set(plain + abstract)


class Linux:
    def __init__(self):
        if sys.platform != "linux" or not hasattr(socket, "SO_PEERCRED"):
            raise Blocked("live verification requires Linux SO_PEERCRED and /proc")
        self.uid = os.geteuid()
        if self.uid == 0:
            raise Blocked("run as the unprivileged QA session user, not root")

    @staticmethod
    def path(pid, name):
        return Path("/proc") / str(pid) / name

    def process(self, pid):
        base = self.path(pid, "")
        if base.stat().st_uid != self.uid:
            raise Blocked("a selected process is not owned by the QA session user")
        for namespace in ("mnt", "net", "pid"):
            if os.readlink(base / "ns" / namespace) != os.readlink(f"/proc/self/ns/{namespace}"):
                raise Blocked("selected process is in a different namespace")
        tail = (base / "stat").read_text(encoding="utf-8", errors="replace").rsplit(")", 1)[1].split()
        exe = os.readlink(base / "exe")
        return Process(self.uid, int(tail[1]), int(tail[19]), exe)

    def env(self, pid):
        with self.path(pid, "environ").open("rb") as stream:
            return selected_env(stream.read(LIMIT + 1))

    def filesystem(self, root, ipc, wayland, x11):
        def token(path, predicate, owner=None):
            path = Path(path)
            if not path.is_absolute() or path.resolve(strict=True) != path:
                raise Blocked("a socket or runtime path is not canonical")
            info = path.lstat()
            if not predicate(info.st_mode) or (owner is not None and info.st_uid != owner):
                raise Blocked("unexpected socket or directory type/owner")
            return info.st_dev, info.st_ino, info.st_mode, info.st_uid
        private = token(root, stat.S_ISDIR, self.uid)
        if private[2] & 0o077:
            raise Blocked("runtime directory is not private")
        xdir = token(Path(x11).parent, stat.S_ISDIR, 0)
        if xdir[2] & 0o022 and not xdir[2] & stat.S_ISVTX:
            raise Blocked("unsafe X11 socket directory permissions")
        return (private, token(ipc, stat.S_ISSOCK, self.uid), token(wayland, stat.S_ISSOCK, self.uid),
                xdir, token(Path(x11), stat.S_ISSOCK, self.uid))

    @staticmethod
    def peer(path):
        # No IPC command or Wayland request is sent. Never connect to X11:
        # probing an X11 listener could start lazy Xwayland.
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as conn:
            conn.settimeout(0.5)
            conn.connect(str(path))
            size = struct.calcsize("3i")
            pid, uid, _ = struct.unpack("3i", conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, size))
            return pid, uid

    def socket_inodes(self, pid):
        result = set()
        for entry in self.path(pid, "fd").iterdir():
            try:
                fd = os.readlink(entry)
            except FileNotFoundError:
                continue  # unrelated FD closed during enumeration
            match = re.fullmatch(r"socket:\[([0-9]+)\]", fd)
            if match:
                result.add(int(match[1]))
        return result

    def x11_listeners(self, x11):
        return listeners(Path("/proc/self/net/unix").read_text(encoding="utf-8", errors="replace"), x11)


def verify(reader, sway_pid, qa_pid, source_pid=None, xwayland_pid=None):
    """Return a verified DISPLAY and a deliberately small evidence record."""
    source_pid = sway_pid if source_pid is None else source_pid
    ids = [sway_pid, qa_pid]
    if source_pid != sway_pid:
        ids.append(source_pid)
    if xwayland_pid is not None:
        ids.append(xwayland_pid)
    if any(type(pid) is not int or pid <= 1 for pid in ids) or len(set(ids)) != len(ids):
        raise Blocked("expected distinct selected PIDs greater than 1")

    before = {pid: reader.process(pid) for pid in ids}
    if PurePosixPath(before[sway_pid].executable).name != "sway":
        raise Blocked("selected Sway PID does not identify the compositor executable")
    if xwayland_pid is not None:
        xway = before[xwayland_pid]
        if PurePosixPath(xway.executable).name != "Xwayland" or xway.parent != sway_pid:
            raise Blocked("selected Xwayland PID is not a direct child of the verified Sway")
    qa = reader.env(qa_pid)
    sway = reader.env(sway_pid)
    source = sway if source_pid == sway_pid else reader.env(source_pid)
    if source_pid != sway_pid and any(source.get(k) != qa.get(k) for k in SESSION):
        raise Blocked("DISPLAY source and QA MainPID are not in the same display context")
    if any(k in sway and sway[k] != qa.get(k) for k in SESSION):
        raise Blocked("selected Sway reports a conflicting display context")
    display = source.get("DISPLAY", "")
    x11 = x11_name(display)
    if sway.get("DISPLAY") not in (None, display) or qa.get("DISPLAY") not in (None, display):
        raise Blocked("existing DISPLAY conflicts; never override it")
    root, ipc, wayland = session_paths(qa)
    fingerprints = reader.filesystem(root, ipc, wayland, x11)
    for addr in (ipc, wayland):
        if reader.peer(addr) != (sway_pid, reader.uid):
            raise Blocked("verified Sway does not own both QA display peers")

    def check_x11():
        expected = reader.x11_listeners(x11)
        owned = reader.socket_inodes(sway_pid)
        if xwayland_pid is not None:
            owned |= reader.socket_inodes(xwayland_pid)
        if not expected or not expected <= owned:
            raise Blocked("local X11 listener ownership does not match the verified Sway")
        return expected

    bound = check_x11()
    if (reader.filesystem(root, ipc, wayland, x11) != fingerprints
            or check_x11() != bound
            or any(reader.process(pid) != before[pid] for pid in ids)
            or reader.env(qa_pid) != qa
            or reader.env(sway_pid) != sway
            or (source_pid != sway_pid and reader.env(source_pid) != source)):
        raise Blocked("process, display context, or socket changed during verification")

    return display, {
        "status": "DISPLAY_VERIFIED_ONLY",
        "w40b02_disposition": "FAIL",
        "sway_pid": sway_pid, "sway_start_ticks": before[sway_pid].start,
        "qa_pid": qa_pid, "qa_start_ticks": before[qa_pid].start,
        "source_pid": source_pid, "xwayland_pid": xwayland_pid,
        "qa_display_already_matches": qa.get("DISPLAY") == display,
        "ipc_and_wayland_peers_match": True, "x11_listener_owners_match": True,
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sway-pid", type=int, required=True)
    parser.add_argument("--qa-pid", type=int, required=True, help="operator-verified QA service MainPID")
    parser.add_argument("--source-pid", type=int, help="optional same-session DISPLAY donor if Sway's initial env omits it")
    parser.add_argument("--xwayland-pid", type=int, help="optional verified Sway direct child holding listener FDs")
    parser.add_argument("--emit-display", action="store_true", help="stdout is only the verified local display value")
    args = parser.parse_args(argv)
    try:
        display, evidence = verify(Linux(), args.sway_pid, args.qa_pid, args.source_pid, args.xwayland_pid)
    except Blocked as exc:
        print(f"BLOCKED: {exc}", file=sys.stderr)
        return 2
    except (OSError, UnicodeError, ValueError, IndexError, struct.error):
        print("BLOCKED: required process/socket evidence is unavailable or changed", file=sys.stderr)
        return 2
    print(display if args.emit_display else json.dumps(evidence, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
