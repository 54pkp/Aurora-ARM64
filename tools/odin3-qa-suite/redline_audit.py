"""Capture and compare red-line evidence. No writes to Steam, NPU, journal or power settings."""
import argparse
import ctypes
import hashlib
import json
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
DPU = re.compile(r"\b(?:dpu[\w-]*|msm[_-]dpu[\w-]*|drm[\w-]*|dsi[\w-]*|panel[\w-]*)\b", re.I)
BAD = re.compile(r"\berror\b|\bfail(?:ed|ure)?\b|\b(?:under|over)run\b|tim(?:e[d -]?out|eout)|\bfault\b", re.I)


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
        if DPU.search(msg) and (int(item.get("PRIORITY", 6)) <= 3 or BAD.search(msg)):
            errors += 1
    if not n:
        raise ValueError("empty/unreadable current-boot kernel journal")
    return {"n": n, "errors": errors, "chain": h.hexdigest(), "prefix": prefix}


def vdfs(roots):
    hashes = {}
    root_ids = []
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
            h = hashlib.sha256()
            with f.open("rb") as stream:
                a = os.fstat(stream.fileno())
                if not stat.S_ISREG(a.st_mode):
                    raise ValueError("non-regular VDF")
                for block in iter(lambda: stream.read(262144), b""):
                    h.update(block)
                b = os.fstat(stream.fileno())
            def fingerprint(s):
                return s.st_dev, s.st_ino, s.st_size, s.st_mtime_ns, s.st_ctime_ns
            if fingerprint(a) != fingerprint(b) or fingerprint(b) != fingerprint(f.stat()):
                raise ValueError("VDF changed while hashing")
            label = f.name if root.is_file() else f.relative_to(root).as_posix()
            hashes[f"{i}:{label}"] = h.hexdigest()
    if not hashes:
        raise ValueError("no readable .vdf in declared scope")
    return {"scope": root_ids, "hashes": hashes}


def attempt(func, *args):
    try:
        return {"ok": True, "data": func(*args)}
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
        return {"ok": False, "reason": f"{type(exc).__name__}: {str(exc)[:240]}"}


def snapshot(roots, prior=None):
    pref = (prior or {}).get("kernel", {}).get("data", {}).get("n", 0)
    begin = time.monotonic()
    return {"version": 1, "boot": inhibit_guard.boot(), "begin": begin,
            "kernel": attempt(read_kernel, pref), "vdf": attempt(vdfs, roots),
            "guards": attempt(inhibit_guard.status), "end": time.monotonic()}


# Passive inotify. No NPU control file is opened, even for reading.
WRITES = 0x2 | 0x4 | 0x8 | 0x40 | 0x80 | 0x100 | 0x200
LOST = 0x400 | 0x800 | 0x2000 | 0x4000 | 0x8000
EVENT = struct.Struct("iIII")


def decode_events(data):
    count = 0
    lost = False
    pos = 0
    while pos < len(data):
        if len(data) - pos < EVENT.size:
            raise ValueError("incomplete inotify event")
        _, mask, _, size = EVENT.unpack_from(data, pos)
        pos += EVENT.size + size
        if pos > len(data):
            raise ValueError("incomplete inotify name")
        count += int(bool(mask & WRITES))
        lost |= bool(mask & LOST)
    return count, lost


def observe(seconds, ready_name=None):
    record = {"boot": inhibit_guard.boot(), "path": str(NPU), "complete": False, "events": 0}
    libc = ctypes.CDLL(None, use_errno=True)
    fd = libc.inotify_init1(os.O_NONBLOCK | os.O_CLOEXEC)
    if fd < 0:
        raise OSError(ctypes.get_errno(), "inotify unavailable")
    try:
        if NPU.resolve() != NPU:
            raise ValueError("linked NPU root is outside observer scope")
        if libc.inotify_add_watch(fd, os.fsencode(NPU), WRITES | 0x400 | 0x800 | 0x01000000) < 0:
            raise OSError(ctypes.get_errno(), "cannot watch NPU power directory")
        if any(p.is_dir() or p.is_symlink() for p in NPU.iterdir()):
            raise ValueError("nested or linked NPU controls: coverage incomplete")
        record["start"] = time.monotonic()
        if ready_name:
            save_json(ready_name, {"ready": True, "boot": record["boot"], "start": record["start"]})
        deadline = record["start"] + seconds
        lost = False
        while time.monotonic() < deadline:
            remain = max(0, deadline - time.monotonic())
            if not select.select([fd], [], [], remain)[0]:
                break
            n, gap = decode_events(os.read(fd, 65536))
            record["events"] += n
            lost |= gap
        record["end"] = time.monotonic()
        while select.select([fd], [], [], 0)[0]:
            n, gap = decode_events(os.read(fd, 65536))
            record["events"] += n
            lost |= gap
        record["complete"] = not lost
        return record
    finally:
        os.close(fd)


def compare(a, b, watch=None):
    rows = {}
    def add(name, status, detail):
        rows[name] = {"status": status, "detail": detail}
    same = bool(a.get("boot") and a["boot"] == b.get("boot") and a["end"] <= b["begin"])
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
        add("vdf", "FAIL" if changed else "PASS", f"SHA-256 起止比对：{len(left)} → {len(right)} 个文件，增删改 {changed}")
    else:
        add("vdf", "UNKNOWN", "VDF 范围、读权限、稳定性或启动信息不足")
    if watch and watch.get("boot") == a.get("boot") and watch.get("path") == str(NPU) and same:
        bracket = (watch.get("start", float("inf")) <= a["begin"] and watch.get("end", -1) >= b["end"])
        observed = watch.get("events", 0)
        if bracket and observed:
            add("npu", "FAIL", f"覆盖窗口观测到 {observed} 个文件系统变动事件（含元数据），不归因到具体进程")
        elif bracket and watch.get("complete"):
            add("npu", "PASS", "覆盖窗口未观察到写入事件；仅限目录及直接子项，不证明驱动/全系统从未写入")
        else:
            add("npu", "UNKNOWN", "观察器中断、窗口不足或证据缺失")
    else:
        add("npu", "UNKNOWN", "没有同启动的连续只读监视证据；单凭快照不能证明零写入")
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
    sp.add_argument("--out")
    a = p.parse_args()
    if a.action != "check":
        device_only()
    if a.action == "check":
        w = read_json(output_path(a.npu_report)).get("data") if a.npu_report else None
        report = compare(read_json(output_path(a.baseline)), read_json(output_path(a.end)), w)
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
    snap = snapshot(a.vdf_root, prior)
    save_json(a.out, snap)
    return 0 if all(snap[k]["ok"] for k in ("kernel", "vdf", "guards")) else 2


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (KeyError, OSError, RuntimeError, ValueError) as exc:
        print(str(exc), file=sys.stderr)
        sys.exit(2)
