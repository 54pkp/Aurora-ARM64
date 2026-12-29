"""Capture and compare red-line evidence. No writes to Steam, NPU, journal or power settings."""
import argparse
from contextlib import contextmanager
import ctypes
import hashlib
import json
import math
import os
import re
import select
import stat
import struct
import subprocess
import sys
import time
from pathlib import Path

import inhibit_guard
from qa_common import device_only, output_path, read_json, save_json

NPU = Path("/run/vela-npu/power")
VERIFIED_NPU = {
    "vela": Path("/run/vela-npu/diag/power_mode"),
    "governor": Path("/run/odin3-npu-governor/config.bin"),
}
CFG_MAGIC = 0x4F4E5055
ROUNDTRIP_SCHEMA = "verified-endpoint-bytes-v1"
ODIN3_VDF_COUNT = 289
ODIN3_FULL_VDF_COUNT = 704
ANSI_ESCAPE = re.compile(
    r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)"
    r"|\x1b\[[0-?]*[ -/]*[@-~]"
    r"|\x1b[PX^_][^\x1b]*\x1b\\"
    r"|\x1b[ -/]+[0-~]"
    r"|\x1b[0-~]"
)
DPU = re.compile(r"\b(?:dpu[\w-]*|msm[_-]dpu[\w-]*|drm[\w-]*|dsi[\w-]*|panel[\w-]*)\b", re.I)
BAD = re.compile(r"\berrors?\b|\bfail(?:ed|ure)?\b|\b(?:under|over)run\b|tim(?:e[d -]?out|eout)|\bfault\b", re.I)
# Match complete driver signatures, including bare messages without a drm prefix.
HOT_SWITCH = re.compile(
    r"\b(?:lut load skipped|pipe lut load timed out|lut_skip|lut_timeout|wait for commit done returned -110)\b"
    r"|\benc35\b(?=.*\b(?:errors?|fault|failed|timeout|timed out|underrun)\b)"
    r"|(?:\b(?:errors?|fault|failed|timeout|timed out|underrun)\b).*\benc35\b", re.I)
BENIGN = re.compile(r"\b(?:0|no|zero)\s+(?:errors?|faults?|failures?|timeouts?)\b|\b(?:errors?|faults?|failures?|timeouts?)\s*[:=]\s*0\b", re.I)


def strip_ansi(text):
    return ANSI_ESCAPE.sub("", text)


def display_error(msg, priority):
    # Strip terminal ANSI escape codes first so colored logs cannot evade matching.
    plain = strip_ansi(msg)
    # Remove a benign counter, not the entire line: a real second clause still counts.
    clean = BENIGN.sub("", plain)
    return bool(HOT_SWITCH.search(clean) or
                (DPU.search(clean) and (BAD.search(clean) or (priority <= 3 and clean == plain))))


def read_kernel(prefix_len=0):
    p = subprocess.run(["journalctl", "-k", "-b", "-o", "json", "--no-pager"], capture_output=True, timeout=60,
                       env={**os.environ, "LC_ALL": "C"}, check=True)
    if p.stderr.strip():
        raise ValueError("kernel journal incomplete or emitted warnings")
    return parse_kernel(p.stdout.splitlines(), prefix_len)


def parse_kernel(lines, prefix_len=0):
    h = hashlib.sha256()
    prefix = None
    n = errors = 0
    for row in lines:
        if not row.strip():
            continue
        item = json.loads(row)
        cursor = item.get("__CURSOR")
        if not isinstance(cursor, str) or not cursor:
            raise ValueError("missing kernel cursor")
        msg = item.get("MESSAGE")
        if isinstance(msg, list):
            msg = bytes(msg).decode("utf-8", "replace")
        if not isinstance(msg, str):
            raise ValueError("unreadable kernel message")
        n += 1
        h.update(cursor.encode() + b"\x00")
        if n == prefix_len:
            prefix = h.hexdigest()
        if display_error(msg, int(item.get("PRIORITY", 6))):
            errors += 1
    if not n:
        raise ValueError("empty/unreadable current-boot kernel journal")
    return {"n": n, "errors": errors, "chain": h.hexdigest(), "prefix": prefix}


def _vdf_identity(info):
    return (_file_id(info), info.st_mode, info.st_nlink, info.st_size, info.st_mtime_ns)


def _windows_vdf_basic_info(fd):
    from ctypes import wintypes
    import msvcrt

    class FileBasicInfo(ctypes.Structure):
        _fields_ = [
            ("creation_time", ctypes.c_int64), ("last_access_time", ctypes.c_int64),
            ("last_write_time", ctypes.c_int64), ("change_time", ctypes.c_int64),
            ("attributes", wintypes.DWORD),
        ]

    query = ctypes.WinDLL("kernel32", use_last_error=True).GetFileInformationByHandleEx
    query.argtypes = (wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD)
    query.restype = wintypes.BOOL
    info = FileBasicInfo()
    file_basic_info = 0
    if not query(msvcrt.get_osfhandle(fd), file_basic_info, ctypes.byref(info), ctypes.sizeof(info)):
        raise ctypes.WinError(ctypes.get_last_error())

    def unix_ns(value):
        return (value - 116444736000000000) * 100  # Windows 100ns ticks since 1601.

    return (unix_ns(info.creation_time), unix_ns(info.last_write_time),
            unix_ns(info.change_time), info.attributes)


@contextmanager
def _windows_vdf_path_fd(path):
    # Same attribute-only, non-following path witness as the portable QA stamp.
    # The content reader gets no extra permissions; this handle never reads data.
    from ctypes import wintypes
    import msvcrt

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    create = kernel.CreateFileW
    create.argtypes = (wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD,
                       wintypes.LPVOID, wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE)
    create.restype = wintypes.HANDLE
    close = kernel.CloseHandle
    close.argtypes = (wintypes.HANDLE,)
    close.restype = wintypes.BOOL
    file_read_attributes, share_read_write_delete, open_existing = 0x80, 0x7, 3
    open_reparse_point = 0x00200000
    handle = create(str(path), file_read_attributes, share_read_write_delete,
                    None, open_existing, open_reparse_point, None)
    if handle == ctypes.c_void_p(-1).value:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        fd = msvcrt.open_osfhandle(handle, os.O_RDONLY | os.O_BINARY)
    except BaseException:
        close(handle)
        raise
    try:
        yield fd
    finally:
        os.close(fd)  # CRT owns the handle after open_osfhandle succeeds.


def _check_windows_vdf_stat(info, identity, birth, change, attributes):
    if (_vdf_identity(info) != identity or not info.st_ino
            or getattr(info, "st_birthtime_ns", birth) != birth
            or info.st_ctime_ns not in (birth, change)
            or info.st_file_attributes != attributes or info.st_reparse_tag != 0
            or attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT):
        raise ValueError("VDF changed while checking Windows metadata")


def _vdf_fd_stamp(fd, info):
    if not stat.S_ISREG(info.st_mode):
        raise ValueError("non-regular VDF")
    identity = _vdf_identity(info)
    if os.name != "nt":
        return (identity, info.st_ctime_ns), info.st_ctime_ns
    birth, write, change, attributes = _windows_vdf_basic_info(fd)
    if info.st_mtime_ns != write:
        raise ValueError("VDF changed while checking Windows write time")
    _check_windows_vdf_stat(info, identity, birth, change, attributes)
    # Both native clocks are kept. CPython 3.9 reports creation time for fd
    # ctime; 3.12 can report ChangeTime for fd but creation time for paths.
    return (identity, birth, change, attributes), info.st_ctime_ns


def _vdf_path_stamp(path):
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode):
        raise ValueError("not a stable regular .vdf")
    identity = _vdf_identity(info)
    if os.name != "nt":
        return (identity, info.st_ctime_ns), info.st_ctime_ns
    with _windows_vdf_path_fd(path) as fd:
        canonical, _ = _vdf_fd_stamp(fd, os.fstat(fd))
    _check_windows_vdf_stat(info, *canonical)
    return canonical, info.st_ctime_ns


def vdfs(roots, exact_count=None):
    hashes = {}
    root_ids = []
    physical = set()
    def fail(e):
        raise e
    for i, source in enumerate(roots):
        root = Path(source).expanduser().absolute()
        if not root.exists() or root.is_symlink():
            raise ValueError("Steam VDF root missing/linked")
        root_ids.append(hashlib.sha256(os.fsencode(str(root))).hexdigest())
        if root.is_file():
            files = [root]
        else:
            files = []
            for folder, dirs, names in os.walk(root, onerror=fail, followlinks=False):
                # A linked directory is not part of the operator-selected physical tree.
                dirs[:] = sorted(d for d in dirs if not (Path(folder) / d).is_symlink())
                files.extend(Path(folder) / f for f in names if f.lower().endswith(".vdf"))
        for f in sorted(files):
            if f.suffix.lower() != ".vdf" or f.is_symlink() or not f.is_file():
                raise ValueError("not a stable regular .vdf")
            before_path = _vdf_path_stamp(f)
            h = hashlib.sha256()
            with f.open("rb") as stream:
                fd = stream.fileno()
                a = os.fstat(fd)
                before_handle = _vdf_fd_stamp(fd, a)
                if before_handle[0] != before_path[0]:
                    raise ValueError("VDF changed before hashing")
                for block in iter(lambda: stream.read(262144), b""):
                    h.update(block)
                after_handle = _vdf_fd_stamp(fd, os.fstat(fd))
            # Compare each raw ctime to its own source, not the other API;
            # the canonical evidence (including native ChangeTime) must agree.
            if before_handle != after_handle or before_path != _vdf_path_stamp(f):
                raise ValueError("VDF changed while hashing")
            ident = _file_id(a)
            if ident in physical:
                raise ValueError("overlapping/aliased VDF inventory")
            physical.add(ident)
            label = f.name if root.is_file() else f.relative_to(root).as_posix()
            hashes[f"{i}:{label}"] = h.hexdigest()
    if not hashes:
        raise ValueError("no readable .vdf in declared scope")
    if exact_count is not None and len(hashes) != exact_count:
        raise ValueError(f"VDF coverage: expected {exact_count} physical files, got {len(hashes)}")
    return {"scope": root_ids, "hashes": hashes}


def attempt(func, *args):
    try:
        return {"ok": True, "data": func(*args)}
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
        return {"ok": False, "reason": f"{type(exc).__name__}: {str(exc)[:240]}"}


# Settings reads these two alternative readouts. They are not a write ABI.
# Temperatures are telemetry: normal changes are not evidence of a setting change.
NPU_SETTINGS = ("preset", "profile")
NPU_READ_LIMIT = 256


@contextmanager
def npu_dir(before_open=None, directory=None):
    """Pin every directory component; neither a symlink nor a rename redirects I/O."""
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW
    directory = NPU if directory is None else directory
    if not directory.is_absolute() or ".." in directory.parts:
        raise ValueError("invalid fixed NPU directory")
    fd = os.open(directory.anchor, flags)
    try:
        for part in directory.parts[1:]:
            if before_open is not None:
                before_open(fd, part)
            child = os.open(part, flags, dir_fd=fd)
            os.close(fd)
            fd = child
        yield fd
    finally:
        os.close(fd)


def _file_id(st):
    return (st.st_dev, st.st_ino)


def _stamp(st):
    return (_file_id(st), st.st_size, st.st_mtime_ns, st.st_ctime_ns)


def npu_snapshot():
    """Only inspect known config readouts; never expose raw values or open an unknown node."""
    with npu_dir() as root:
        directory = os.fstat(root)
        hashes = {}
        for name in NPU_SETTINGS:
            try:
                # O_PATH lets us inspect the actual entry before opening it for reading.
                entry = os.open(name, os.O_PATH | os.O_CLOEXEC | os.O_NOFOLLOW, dir_fd=root)
            except FileNotFoundError:
                continue
            try:
                before = os.fstat(entry)
                if (not stat.S_ISREG(before.st_mode) or before.st_nlink != 1
                        or before.st_dev != directory.st_dev or before.st_size > NPU_READ_LIMIT):
                    raise ValueError("not a bounded physical NPU setting")
                # Reopen the pinned inode, never an unchecked path. No blocking special-file open.
                with open(f"/proc/self/fd/{entry}", "rb", buffering=0) as stream:
                    current = os.fstat(stream.fileno())
                    if _stamp(current) != _stamp(before):
                        raise ValueError("NPU setting changed before reading")
                    data = stream.read(NPU_READ_LIMIT + 1)
                    if not data or len(data) > NPU_READ_LIMIT or len(data) != before.st_size:
                        raise ValueError("incomplete or oversize NPU setting")
                    if _stamp(os.fstat(stream.fileno())) != _stamp(before):
                        raise ValueError("NPU setting changed while reading")
                if _stamp(os.stat(name, dir_fd=root, follow_symlinks=False)) != _stamp(before):
                    raise ValueError("NPU setting replaced while reading")
                hashes[name] = hashlib.sha256(data).hexdigest()
            finally:
                os.close(entry)
        if not hashes:
            # A physically empty legacy directory is expected on current hardware. An
            # unknown populated layout still fails closed; its files are never opened.
            with os.scandir(root) as entries:
                if next(entries, None) is not None:
                    raise ValueError("no known NPU setting to compare")
        with npu_dir() as end:
            if _file_id(directory) != _file_id(os.fstat(end)) or _stamp(os.fstat(root)) != _stamp(directory):
                raise ValueError("NPU directory changed while reading")
    return {"root": list(_file_id(directory)), "hashes": hashes, "empty": not hashes}


def _endpoint_digest(kind, data):
    if kind == "governor":
        if len(data) != 128 or struct.unpack_from("<I", data)[0] != CFG_MAGIC:
            raise ValueError("governor config must be 128B with the little-endian UPNO magic")
    elif kind == "vela":
        token = data[:-1] if data.endswith(b"\n") else data
        if token not in (b"auto", b"eco", b"perf"):
            raise ValueError("unrecognized Vela readback")
    else:
        raise ValueError("unknown verified endpoint")
    return hashlib.sha256(data).hexdigest()


def _read_endpoint_digest(kind):
    """Read only a pinned bounded regular file; reject aliases, special nodes and races."""
    path = VERIFIED_NPU[kind]
    with npu_dir(directory=path.parent) as parent:
        parent_id = _file_id(os.fstat(parent))
        entry = os.open(path.name, os.O_PATH | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=parent)
        try:
            st = os.fstat(entry)
            if (not stat.S_ISREG(st.st_mode) or st.st_nlink != 1 or
                    not 0 < st.st_size <= 128 or st.st_dev != parent_id[0]):
                raise ValueError("not a bounded physical endpoint")
            # Trusted Linux procfd reopens this inode, not the configurable pathname.
            with open(f"/proc/self/fd/{entry}", "rb", buffering=0) as stream:
                if _stamp(os.fstat(stream.fileno())) != _stamp(st):
                    raise ValueError("endpoint changed before read")
                data = stream.read(129)
                if len(data) != st.st_size or _stamp(os.fstat(stream.fileno())) != _stamp(st):
                    raise ValueError("endpoint changed during read")
            with npu_dir(directory=path.parent) as current:
                if (parent_id != _file_id(os.fstat(current)) or
                        _stamp(os.stat(path.name, dir_fd=current, follow_symlinks=False)) != _stamp(st)):
                    raise ValueError("endpoint replaced during snapshot")
            return _endpoint_digest(kind, data)
        finally:
            os.close(entry)


def roundtrip_snapshot():
    # This endpoint pair is fixed, not populated from arguments, env, or a receipt.
    with npu_dir() as root:
        return {"schema": ROUNDTRIP_SCHEMA, "forbidden_root": list(_file_id(os.fstat(root))),
                "hashes": {key: _read_endpoint_digest(key) for key in VERIFIED_NPU}}


def snapshot(roots, prior=None, strict_npu_readonly=False, allow_verified_npu_roundtrip=False,
             expected_vdf_count=None):
    pref = (prior or {}).get("kernel", {}).get("data", {}).get("n", 0)
    begin = time.monotonic()
    if strict_npu_readonly and allow_verified_npu_roundtrip:
        raise ValueError("incompatible NPU capture modes")
    vdf_target = ODIN3_VDF_COUNT if expected_vdf_count is None else expected_vdf_count
    if type(vdf_target) is not int or vdf_target <= 0:
        raise ValueError("expected_vdf_count must be a positive integer")
    return {"version": 2, "boot": inhibit_guard.boot(), "begin": begin,
            "npu_snapshot": None if strict_npu_readonly or allow_verified_npu_roundtrip else attempt(npu_snapshot),
            "roundtrip": attempt(roundtrip_snapshot) if allow_verified_npu_roundtrip else None,
            "kernel": attempt(read_kernel, pref), "vdf": attempt(vdfs, roots, vdf_target),
            "guards": attempt(inhibit_guard.status), "end": time.monotonic()}


# Passive inotify. No NPU control file is opened, even for reading.
WRITES = 0x2 | 0x4 | 0x8 | 0x40 | 0x80 | 0x100 | 0x200
LOST = 0x400 | 0x800 | 0x2000 | 0x4000 | 0x8000
EVENT = struct.Struct("iIII")


def decode_events(data, control_wd=None, ancestors=None):
    count = 0
    lost = False
    pos = 0
    parents = {} if ancestors is None else ancestors
    while pos < len(data):
        if len(data) - pos < EVENT.size:
            raise ValueError("incomplete inotify event")
        wd, mask, _, size = EVENT.unpack_from(data, pos)
        pos += EVENT.size
        if pos + size > len(data):
            raise ValueError("incomplete inotify name")
        name = data[pos:pos + size].split(bytes(1), 1)[0]
        pos += size
        lost |= bool(mask & LOST)
        if control_wd is None or wd == control_wd:
            count += int(bool(mask & WRITES))
        elif wd in parents:
            # A replacement (even rename-and-restore) of a component means the
            # watched inode might not have covered the configured path throughout.
            lost |= bool(mask & WRITES and (not name or name in parents[wd]))
        else:
            lost = True
    return count, lost


def observe(seconds, ready_name=None):
    record = {"boot": inhibit_guard.boot(), "path": str(NPU), "complete": False, "events": 0}
    libc = ctypes.CDLL(None, use_errno=True)
    fd = libc.inotify_init1(os.O_NONBLOCK | os.O_CLOEXEC)
    if fd < 0:
        raise OSError(ctypes.get_errno(), "inotify unavailable")
    try:
        parents = {}
        def watch_parent(dirfd, child):
            watch = libc.inotify_add_watch(fd, os.fsencode(f"/proc/self/fd/{dirfd}"),
                                           0x4 | 0x40 | 0x80 | 0x100 | 0x200 | 0x400 | 0x800 | 0x01000000)
            if watch < 0:
                raise OSError(ctypes.get_errno(), "cannot watch NPU directory ancestry")
            parents.setdefault(watch, set()).add(os.fsencode(child))

        with npu_dir(watch_parent) as root:
            ident = _file_id(os.fstat(root))
            # Add the watch to the pinned inode, including parents validated with O_NOFOLLOW.
            # An alias or replacement directory cannot take over this watch.
            control_wd = libc.inotify_add_watch(fd, os.fsencode(f"/proc/self/fd/{root}"),
                                                WRITES | 0x400 | 0x800 | 0x01000000)
            if control_wd < 0:
                raise OSError(ctypes.get_errno(), "cannot watch NPU power directory")
            if control_wd in parents:
                raise ValueError("aliased NPU directory/ancestor")
            with os.scandir(root) as entries:
                for i, entry in enumerate(entries):
                    if i >= 256 or not entry.is_file(follow_symlinks=False) or entry.stat(follow_symlinks=False).st_nlink != 1:
                        raise ValueError("uncovered NPU entry/alias or directory too large")
            record["root"] = list(ident)
        record["start"] = time.monotonic()
        if ready_name:
            save_json(ready_name, {"ready": True, "boot": record["boot"], "start": record["start"]})
        deadline = record["start"] + seconds
        lost = False
        while time.monotonic() < deadline:
            remain = max(0, deadline - time.monotonic())
            if not select.select([fd], [], [], remain)[0]:
                break
            n, gap = decode_events(os.read(fd, 65536), control_wd, parents)
            record["events"] += n
            lost |= gap
        record["end"] = time.monotonic()
        while select.select([fd], [], [], 0)[0]:
            n, gap = decode_events(os.read(fd, 65536), control_wd, parents)
            record["events"] += n
            lost |= gap
        with npu_dir() as end:
            if _file_id(os.fstat(end)) != ident:
                lost = True
        record["complete"] = not lost
        return record
    finally:
        os.close(fd)


def _setting_evidence(snap):
    capture = snap.get("npu_snapshot")
    if not isinstance(capture, dict) or capture.get("ok") is not True:
        return None
    evidence = capture.get("data")
    if not isinstance(evidence, dict):
        return None
    hashes = evidence.get("hashes")
    root = evidence.get("root")
    if (not isinstance(root, list) or len(root) != 2 or
            not all(type(v) is int and v >= 0 for v in root) or
            not isinstance(hashes, dict) or (not hashes and evidence.get("empty") is not True) or
            not hashes.keys() <= set(NPU_SETTINGS) or
            not all(isinstance(d, str) and re.fullmatch(r"[0-9a-f]{64}", d) for d in hashes.values())):
        return None
    return evidence


def npu_verdict(a, b, watch, same, strict=False):
    """Inotify is not an authorization journal. Restoration alone never greenlights writes."""
    versions = (a.get("version", 1), b.get("version", 1))
    legacy = versions == (1, 1)
    if not same:
        return "UNKNOWN", "NPU captures do not bracket the same boot"
    if not legacy and versions != (2, 2):
        return "UNKNOWN", "mixed/unsupported NPU evidence versions"
    before, after = _setting_evidence(a), _setting_evidence(b)
    if not legacy and before and after:
        if before["root"] != after["root"]:
            return "FAIL", "NPU control directory replaced between snapshots"
        if before["hashes"] != after["hashes"]:
            return "FAIL", "NPU settings differ from the baseline (not restored)"
    if not (isinstance(watch, dict) and watch.get("boot") == a.get("boot")
            and watch.get("path") == str(NPU)
            and all(type(watch.get(k)) in (int, float) and math.isfinite(watch[k]) for k in ("start", "end"))
            and watch["start"] <= a["begin"] and watch["end"] >= b["end"]):
        return "UNKNOWN", "missing full-window NPU observation"
    count = watch.get("events")
    if type(count) is not int or count < 0:
        return "UNKNOWN", "invalid NPU event count"
    if count:
        # No production writer/approval journal is enabled. A matching hash is not proof of consent.
        return "FAIL", f"{count} NPU mutation events; no verified per-operation authorization"
    if watch.get("complete") is not True:
        return "UNKNOWN", "incomplete NPU observation"
    if before and watch.get("root") != before["root"]:
        return "UNKNOWN", "observer/snapshot identity mismatch"
    if strict or legacy:
        return "PASS", "strict observation: zero mutation events in the covered directory/window"
    if not before or not after:
        return "UNKNOWN", "missing setting hashes or observer/snapshot identity mismatch"
    return "PASS", "unchanged setting hashes and zero observed mutation events"


def _roundtrip_evidence(snap):
    receipt = snap.get("roundtrip")
    data = receipt.get("data") if isinstance(receipt, dict) and receipt.get("ok") is True else None
    if not isinstance(data, dict) or data.get("schema") != ROUNDTRIP_SCHEMA:
        return None
    ident, hashes = data.get("forbidden_root"), data.get("hashes")
    if (not isinstance(ident, list) or len(ident) != 2 or
            not all(type(n) is int and n >= 0 for n in ident) or
            not isinstance(hashes, dict) or set(hashes) != set(VERIFIED_NPU) or
            not all(isinstance(h, str) and re.fullmatch(r"[0-9a-f]{64}", h) for h in hashes.values())):
        return None
    return data


def roundtrip_verdict(a, b, watch, same):
    # A complete observation of the *forbidden* subtree is independent of the endpoint hashes.
    state, reason = npu_verdict(a, b, watch, same, strict=True)
    if state == "FAIL":
        return state, reason
    if not same or (a.get("version"), b.get("version")) != (2, 2):
        return "UNKNOWN", "unsupported or unpaired endpoint captures"
    lhs, rhs = _roundtrip_evidence(a), _roundtrip_evidence(b)
    if not lhs or not rhs:
        return "UNKNOWN", "both valid fixed endpoint captures are required"
    if lhs["forbidden_root"] != rhs["forbidden_root"]:
        return "FAIL", "forbidden directory was replaced"
    changed = [key for key in VERIFIED_NPU if lhs["hashes"][key] != rhs["hashes"][key]]
    if changed:
        return "FAIL", "endpoint bytes not restored: " + ", ".join(changed)
    if state != "PASS":
        return state, reason
    if watch.get("root") != lhs["forbidden_root"]:
        return "UNKNOWN", "observer did not cover the captured forbidden directory"
    return ("PASS", "both endpoint SHA-256 values restored; zero forbidden-path mutation events. "
            "Not proof of intermediate operations or user authorization.")


def compare(a, b, watch=None, strict_npu_readonly=False, allow_verified_npu_roundtrip=False,
            require_full_vdf=False, expected_vdf_count=None):
    rows = {}
    def add(name, status, detail):
        rows[name] = {"status": status, "detail": detail}
    vdf_target = ODIN3_VDF_COUNT if expected_vdf_count is None else expected_vdf_count
    if type(vdf_target) is not int or vdf_target <= 0:
        raise ValueError("expected_vdf_count must be a positive integer")
    times = (a.get("begin"), a.get("end"), b.get("begin"), b.get("end"))
    same = bool(a.get("boot") and a["boot"] == b.get("boot")
                and all(type(v) in (int, float) and math.isfinite(v) for v in times)
                and times[0] <= times[1] <= times[2] <= times[3])
    add("boot", "PASS" if same else "UNKNOWN", "同一启动、采样顺序正确" if same else "重启、倒序或缺少基线")
    old = a.get("kernel", {}).get("data")
    new = b.get("kernel", {}).get("data")
    if same and old and new and new["prefix"] == old["chain"] and new["errors"] >= old["errors"]:
        delta = new["errors"] - old["errors"]
        add("dpu", "FAIL" if delta else "PASS", f"本启动 DPU/显示相关错误：{old['errors']} → {new['errors']}，新增 {delta}")
    else:
        add("dpu", "UNKNOWN", "内核日志、基线前缀或同启动证据不完整")
    v1 = a.get("vdf", {}).get("data")
    v2 = b.get("vdf", {}).get("data")
    if v1 and v2 and v1["scope"] == v2["scope"] and same:
        left, right = v1["hashes"], v2["hashes"]
        changed = sum(left.get(k) != right.get(k) for k in left.keys() | right.keys())
        expected = require_full_vdf or (a.get("version"), b.get("version")) == (2, 2)
        coverage = (not expected or (len(left) == vdf_target and len(right) == vdf_target
                    and all(isinstance(d, str) and re.fullmatch(r"[0-9a-f]{64}", d)
                            for hashes in (left, right) for d in hashes.values())))
        add("vdf", "FAIL" if changed else "PASS" if coverage else "UNKNOWN", f"SHA-256 起止比对：{len(left)} → {len(right)} 个文件，增删改 {changed}")
    else:
        add("vdf", "UNKNOWN", "VDF 范围、读权限、稳定性或启动信息不足")
    if allow_verified_npu_roundtrip and not strict_npu_readonly:
        add("npu", *roundtrip_verdict(a, b, watch, same))
    elif allow_verified_npu_roundtrip or any(s.get("roundtrip") is not None for s in (a, b)):
        add("npu", "UNKNOWN", "NPU capture/check modes differ; no fallback to a weaker verdict")
    else:
        add("npu", *npu_verdict(a, b, watch, same, strict_npu_readonly))
    for guard in ("systemd", "kde"):
        vals = [s.get("guards", {}).get("data", {}).get("wrappers_with_sleep", {}).get(guard) for s in (a, b)]
        state = "FAIL" if False in vals else "PASS" if same and all(v is True for v in vals) else "UNKNOWN"
        add(guard, state, f"双端采样（运行中的持锁包装器及其 sleep 子进程）：{vals}")
    statuses = {r["status"] for r in rows.values()}
    return {"overall": "FAIL" if "FAIL" in statuses else "UNKNOWN" if "UNKNOWN" in statuses else "PASS", "checks": rows}


def print_report(r):
    print(json.dumps(r, ensure_ascii=False, indent=2))
    print("红线项目 | 状态 | 证据", file=sys.stderr)
    for name, row in r.get("checks", {}).items():
        print(f"{name} | {row['status']} | {row['detail']}", file=sys.stderr)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    sub = p.add_subparsers(dest="action", required=True)
    for name in ("baseline", "end"):
        sp = sub.add_parser(name)
        sp.add_argument("--vdf-root", action="append", required=True)
        sp.add_argument("--out", required=True)
        sp.add_argument("--expected-vdf-count", type=int, default=None)
        mode = sp.add_mutually_exclusive_group()
        mode.add_argument("--allow-verified-npu-roundtrip", action="store_true",
                          help="read only the two fixed verified endpoints and later require exact byte restoration")
        mode.add_argument("--strict-npu-readonly", action="store_true",
                        help="strict observer-only capture; do not open any NPU control file")
        if name == "end":
            sp.add_argument("--baseline", required=True)
    sp = sub.add_parser("watch")
    sp.add_argument("--seconds", type=int, required=True)
    sp.add_argument("--ready-out", help="new readiness file under the QA output root")
    sp.add_argument("--out", required=True)
    sp = sub.add_parser("check")
    sp.add_argument("--baseline", required=True)
    sp.add_argument("--end", required=True)
    sp.add_argument("--npu-report")
    sp.add_argument("--expected-vdf-count", type=int, default=None)
    mode = sp.add_mutually_exclusive_group()
    mode.add_argument("--allow-verified-npu-roundtrip", action="store_true",
                      help="check exact endpoint restoration and a separate full-window zero-event forbidden watch")
    mode.add_argument("--strict-npu-readonly", action="store_true",
                    help="require complete zero-write observation; no restoration credit")
    sp.add_argument("--out")
    a = p.parse_args()
    if a.action != "check":
        device_only()
    if a.action == "check":
        w = read_json(output_path(a.npu_report)).get("data") if a.npu_report else None
        report = compare(read_json(output_path(a.baseline)), read_json(output_path(a.end)), w,
                         a.strict_npu_readonly, a.allow_verified_npu_roundtrip, require_full_vdf=True,
                         expected_vdf_count=a.expected_vdf_count)
        print_report(report)
        if a.out:
            save_json(a.out, report)
        return {"PASS": 0, "FAIL": 1, "UNKNOWN": 2}[report["overall"]]
    if a.action == "watch":
        if not 1 <= a.seconds <= 7200:
            p.error("seconds must be 1..7200")
        if a.ready_out and (a.ready_out == a.out or output_path(a.ready_out).exists()):
            p.error("use a new, distinct --ready-out path for each observation")
        data = attempt(observe, a.seconds, a.ready_out)
        save_json(a.out, data)
        print(json.dumps(data, ensure_ascii=False))
        return 0 if data["ok"] and data["data"]["complete"] else 2
    prior = read_json(output_path(a.baseline)) if a.action == "end" else None
    if prior is not None and (prior.get("roundtrip") is not None) != a.allow_verified_npu_roundtrip:
        p.error("end capture mode must match the baseline")
    snap = snapshot(a.vdf_root, prior, a.strict_npu_readonly, a.allow_verified_npu_roundtrip,
                    expected_vdf_count=a.expected_vdf_count)
    save_json(a.out, snap)
    required = ("kernel", "vdf", "guards")
    if a.allow_verified_npu_roundtrip:
        required += ("roundtrip",)
    elif not a.strict_npu_readonly:
        required += ("npu_snapshot",)
    return 0 if all(snap[k]["ok"] for k in required) else 2


# Kept next to the verdict because shipped static tests also exercise the v1 input format.
def load_tests(loader, tests, pattern):
    import tempfile
    import unittest
    from unittest.mock import patch

    class NpuEvidenceTests(unittest.TestCase):
        def setUp(self):
            def sample(begin, end):
                return {"version": 2, "boot": "qa", "begin": begin, "end": end,
                        "npu_snapshot": {"ok": True, "data": {"root": [4, 9], "hashes": {"preset": "a"*64}}}}
            self.before, self.after = sample(2, 3), sample(4, 5)
            self.watch = {"boot": "qa", "path": str(NPU), "root": [4, 9], "start": 1, "end": 6,
                          "complete": True, "events": 0}

        def status(self, strict=False):
            return compare(self.before, self.after, self.watch, strict)["checks"]["npu"]["status"]

        def roundtrip(self):
            for snap in (self.before, self.after):
                snap.update(npu_snapshot=None, roundtrip={"ok": True, "data": {
                    "schema": ROUNDTRIP_SCHEMA, "forbidden_root": [4, 9],
                    "hashes": {"vela": "a" * 64, "governor": "b" * 64}}})
            return lambda: compare(self.before, self.after, self.watch,
                                   allow_verified_npu_roundtrip=True)["checks"]["npu"]["status"]

        def test_roundtrip_requires_restore_and_zero_forbidden_events(self):
            status = self.roundtrip()
            self.assertEqual(status(), "PASS")
            self.watch["events"] = 1
            self.assertEqual(status(), "FAIL")
            self.watch["events"] = 0
            self.after["roundtrip"]["data"]["hashes"]["governor"] = "1" * 64
            self.assertEqual(status(), "FAIL")

        def test_no_credit_for_partial_or_downgraded_evidence(self):
            status = self.roundtrip()
            self.assertEqual(self.status(strict=True), "UNKNOWN")
            self.watch["complete"] = False
            self.assertEqual(status(), "UNKNOWN")
            self.watch.update(complete=True, root=[4, 10])
            self.assertEqual(status(), "UNKNOWN")
            self.after["roundtrip"]["data"]["hashes"].pop("vela")
            self.assertEqual(status(), "UNKNOWN")

        def test_device_vdf_evidence_requires_the_full_289_files(self):
            hashes = {str(i): "a" * 64 for i in range(ODIN3_VDF_COUNT)}
            for snap in (self.before, self.after):
                snap["vdf"] = {"data": {"scope": ["fixture"], "hashes": hashes.copy()}}
            status = lambda: compare(self.before, self.after, self.watch)["checks"]["vdf"]["status"]
            self.assertEqual(status(), "PASS")
            for snap in (self.before, self.after):
                snap["vdf"]["data"]["hashes"].pop("1")
            self.assertEqual(status(), "UNKNOWN")

        def test_static_gate_rejects_bare_path_writes_and_missing_fresh_approval(self):
            # Reuse only the gate's pure rule definitions; never execute its
            # Git/build plan, even in this offline test.
            import ast
            gate = (Path(__file__).resolve().parents[1] / "odin3-prepush-check.ps1").read_text(encoding="utf-8-sig")
            payload = gate.split("$staticCheck = @'\n", 1)[1].split("\n'@", 1)[0]
            keep = {"pathpat", "sink", "power_ref", "verified_ref", "forbidden", "balanced",
                    "function", "reserved_body", "dispatch_gates", "owned_fd_gate"}
            tree = ast.parse(payload)
            tree.body = [node for node in tree.body
                         if (isinstance(node, ast.FunctionDef) and node.name in keep)
                         or (isinstance(node, ast.Assign) and len(node.targets) == 1
                             and getattr(node.targets[0], "id", None) in keep)]
            rules = {"re": re}
            exec(compile(tree, "<prepush-npu-rules>", "exec"), rules)
            fd = rules["owned_fd_gate"]
            good = "libc::openat(dirfd, name.as_ptr(), libc::O_RDWR | libc::O_NOFOLLOW);"
            self.assertFalse(list(fd(good)))
            for unsafe in (good.replace(" | libc::O_NOFOLLOW", ""), good.replace("dirfd", "AT_FDCWD"),
                           good.replace("O_RDWR", "O_TRUNC"), "std::fs::write(path, data);",
                           "fn prior(){ let flags = O_NOFOLLOW; } fn next(flags: i32) { openat(fd, n, flags); }"):
                with self.subTest(unsafe=unsafe):
                    self.assertTrue(list(fd(unsafe)))
            legacy = f'const P: &str = "{NPU.as_posix()}/preset";\nfs::write(P, data);'
            self.assertTrue(list(rules["forbidden"](legacy)))
            target = 'fs::write("' + VERIFIED_NPU["vela"].as_posix() + '", data);'
            self.assertTrue(list(rules["forbidden"](target, rules["verified_ref"])))
            own_source = Path(__file__).read_text(encoding="utf-8")
            for ref in (rules["power_ref"], rules["verified_ref"]):
                self.assertEqual([m.group() for m in rules["forbidden"](own_source, ref)], [])
            branch = "if Self::reserved_npu_method(method) { return if ok { Access::Confirm } else { Access::Denied }; }"
            call = ("fn base_access(){ " + branch + " } fn access_with_writer() { " + branch +
                    " } fn call_with_timeout(){ if HostSafetyPolicy::reserved_npu_method(method) { "
                    "return self.call_npu(method); } } fn call_npu() { "
                    "let Approval::ExplicitConfirm(seq) = approval else { return Err(x) }; "
                    "let change = NpuChange::parse(id, method, args)?; "
                    "if self.last_confirmation.fetch_max(seq, Ordering::Relaxed) >= seq { return Err(x); } "
                    "self.dispatch(id, req) }")
            self.assertFalse(list(rules["dispatch_gates"](call)))
            for bad in (call.replace("ExplicitConfirm", "Confirmed"), call.replace("Access::Confirm", "Access::ReadOnly"),
                        call.replace("fetch_max", "store"), call.replace("return self.call_npu", "return self.dispatch")):
                self.assertTrue(list(rules["dispatch_gates"](bad)))

        def test_exact_format_and_all_raw_bytes_hashed(self):
            cfg = struct.pack("<32I", CFG_MAGIC, *([0] * 31))
            self.assertEqual(_endpoint_digest("governor", cfg), hashlib.sha256(cfg).hexdigest())
            for invalid in (cfg[:-1], cfg + b"x", b"ONPU" + cfg[4:], b"\0" * 128):
                with self.assertRaises(ValueError):
                    _endpoint_digest("governor", invalid)
            self.assertNotEqual(_endpoint_digest("vela", b"auto"), _endpoint_digest("vela", b"auto\n"))
            with self.assertRaises(ValueError):
                _endpoint_digest("vela", b"../../perf")

        @unittest.skipUnless(sys.platform.startswith("linux"), "Linux descriptor and procfd semantics")
        def test_roundtrip_reader_pins_physical_nodes(self):
            with tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp).resolve()
                forbidden = root / "power"
                forbidden.mkdir()
                paths = {"vela": root / "power_mode", "governor": root / "config.bin"}
                paths["vela"].write_bytes(b"eco\n")
                paths["governor"].write_bytes(struct.pack("<32I", CFG_MAGIC, *([0] * 31)))
                with patch.dict(globals(), {"NPU": forbidden, "VERIFIED_NPU": paths}):
                    self.assertEqual(roundtrip_snapshot()["hashes"]["vela"], hashlib.sha256(b"eco\n").hexdigest())
                    paths["vela"].rename(root / "real")
                    paths["vela"].symlink_to(root / "real")
                    with self.assertRaises(ValueError):
                        roundtrip_snapshot()

        def test_unchanged_needs_complete_matching_observation(self):
            self.assertEqual(self.status(), "PASS")
            self.watch["complete"] = False
            self.assertEqual(self.status(), "UNKNOWN")
            self.watch.update(complete=True, root=[4, 10])
            self.assertEqual(self.status(), "UNKNOWN")
            self.assertEqual(self.status(strict=True), "UNKNOWN")

        def test_restored_value_does_not_excuse_a_write(self):
            self.watch["events"] = 2
            self.assertEqual(self.status(), "FAIL")
            self.assertEqual(self.status(strict=True), "FAIL")

        def test_changed_setting_fails_even_without_events(self):
            self.after["npu_snapshot"]["data"]["hashes"]["preset"] = "b"*64
            self.assertEqual(self.status(), "FAIL")
            self.assertEqual(self.status(strict=True), "FAIL")

        def test_rename_and_restore_in_ancestry_never_earns_zero_change(self):
            def event(wd, name, mask):
                return EVENT.pack(wd, mask, 0, len(name)+1) + name + bytes(1)
            stream = event(7, b"other", 0x40) + event(8, b"preset", 0x8)
            self.assertEqual(decode_events(stream, 8, {7: {b"power"}}), (1, False))
            stream += event(7, b"power", 0x40) + event(7, b"power", 0x80)
            self.assertEqual(decode_events(stream, 8, {7: {b"power"}}), (1, True))

        def test_snapshot_required_unless_check_is_strict(self):
            self.after["npu_snapshot"] = {"ok": False, "reason": "unavailable"}
            self.assertEqual(self.status(), "UNKNOWN")
            self.assertEqual(self.status(strict=True), "PASS")
            self.watch.pop("events")
            self.assertEqual(self.status(strict=True), "UNKNOWN")

        def test_probe_error_or_forged_receipt_is_not_a_snapshot(self):
            self.before["npu_snapshot"]["data"]["hashes"] = {"other": "a"*64}
            self.assertEqual(self.status(), "UNKNOWN")
            self.after["begin"] = float("nan")
            self.assertEqual(self.status(strict=True), "UNKNOWN")

        @unittest.skipUnless(sys.platform.startswith("linux"), "Linux directory descriptor semantics")
        def test_read_only_synthetic_nodes_and_links(self):
            with tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp).resolve() / "power"
                root.mkdir()
                preset = root / "preset"
                preset.write_bytes(b"fixture")
                (root / "unrelated").write_bytes(b"unread")
                with patch.dict(globals(), {"NPU": root}):
                    self.assertEqual(npu_snapshot()["hashes"], {"preset": hashlib.sha256(b"fixture").hexdigest()})
                    (root / "profile").symlink_to(preset)
                    with self.assertRaises(ValueError):
                        npu_snapshot()
                alias = root.parent / "alias"
                alias.symlink_to(root, target_is_directory=True)
                with patch.dict(globals(), {"NPU": alias}), self.assertRaises(OSError):
                    npu_snapshot()

    tests.addTests(loader.loadTestsFromTestCase(NpuEvidenceTests))
    return tests


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (KeyError, OSError, RuntimeError, ValueError) as exc:
        print(str(exc), file=sys.stderr)
        sys.exit(2)
