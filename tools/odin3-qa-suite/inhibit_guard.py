"""Two independent, bounded, owner-operated inhibitor wrappers. Linux live only."""
import argparse
import contextlib
import json
import os
import signal
import stat
import subprocess
import sys
import time
from pathlib import Path

from qa_common import device_only

STATE = Path("/tmp/agy-qa-inhibit.pids")
SCRIPT = str(Path(__file__).resolve())
BOOT = Path("/proc/sys/kernel/random/boot_id")


def boot():
    return BOOT.read_text().strip()


def identity(pid):
    """Linux process start ticks, not a recycling-prone numeric PID."""
    try:
        proc = Path("/proc") / str(int(pid))
        if proc.stat().st_uid != os.getuid():
            return None
        fields = (proc / "stat").read_text().rsplit(")", 1)[1].split()
        return None if fields[0] == "Z" else (int(pid), int(fields[19]))
    except (OSError, ValueError, IndexError):
        return None


def same(ident):
    return bool(ident and len(ident) == 2 and tuple(ident) == identity(ident[0]))


@contextlib.contextmanager
def record(create=False):
    flags = os.O_NOFOLLOW | os.O_CLOEXEC | (os.O_RDWR | os.O_CREAT if create else os.O_RDONLY)
    fd = os.open(STATE, flags, 0o600)
    with os.fdopen(fd, "r+" if create else "r", encoding="ascii") as f:
        s = os.fstat(fd)
        if not stat.S_ISREG(s.st_mode) or s.st_uid != os.getuid() or s.st_nlink != 1 or s.st_mode & 0o077:
            raise RuntimeError("unsafe PID file; refusing to use it")
        yield f


def read_state():
    try:
        with record() as f:
            return json.load(f)
    except (FileNotFoundError, ValueError):
        return {}


def owner_supervisor(s):
    ident = s.get("supervisor")
    if s.get("boot") != boot() or not same(ident):
        return False
    try:
        argv = Path(f"/proc/{ident[0]}/cmdline").read_bytes().split(b"\x00")
        return os.fsencode(SCRIPT) in argv and b"hold" in argv
    except OSError:
        return False


def has_sleep(ident):
    if not same(ident):
        return False
    # Both wrappers launch sleep only after applying for their inhibitors.
    parent = ident[0]
    try:
        ids = Path(f"/proc/{parent}/task/{parent}/children").read_text().split()
        return any(Path(f"/proc/{int(i)}/comm").read_text().strip() == "sleep" for i in ids)
    except (OSError, ValueError):
        return False


def status():
    s = read_state()
    own = owner_supervisor(s)
    obs = {k: bool(own and has_sleep(s.get(k))) for k in ("systemd", "kde")}
    return {"held": all(obs.values()), "wrappers_with_sleep": obs,
            "supervisor_owned": own, "boot": s.get("boot"),
            "evidence": "owner pid/start-ticks + live wrapper and sleep child (not a KDE D-Bus registry audit)"}


def commands(ttl):
    return [
        ("systemd", ["systemd-inhibit", "--what=idle:sleep", "--mode=block", "--who=AGY-Odin-QA",
                     "--why=bounded operator QA", "sleep", str(ttl)]),
        ("kde", ["kde-inhibit", "--power", "--screenSaver", "sleep", str(ttl)]),
    ]


def hold(ttl):
    import fcntl
    stop = []
    for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(sig, lambda *_: stop.append(True))
    procs = {}
    with record(True) as f:
        try:
            fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return 0 if status()["held"] else 2
        try:
            for label, cmd in commands(ttl):
                procs[label] = subprocess.Popen(cmd, start_new_session=True, stdin=subprocess.DEVNULL,
                                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            s = {"boot": boot(), "supervisor": identity(os.getpid()),
                 **{k: identity(p.pid) for k, p in procs.items()}}
            f.seek(0)
            f.truncate()
            json.dump(s, f)
            f.flush()
            os.fsync(f.fileno())
            deadline = time.monotonic() + ttl
            while not stop and time.monotonic() < deadline:
                if any(p.poll() is not None for p in procs.values()):
                    return 2
                time.sleep(0.2)
            return 0
        finally:
            # Only our own new-session process groups, never a stale PID in a text file.
            for p in procs.values():
                if p.poll() is None:
                    with contextlib.suppress(ProcessLookupError):
                        os.killpg(p.pid, signal.SIGTERM)
            for p in procs.values():
                try:
                    p.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    with contextlib.suppress(ProcessLookupError):
                        os.killpg(p.pid, signal.SIGKILL)
                    p.wait()
            f.seek(0)
            f.truncate()
            f.flush()


def release():
    s = read_state()
    if not owner_supervisor(s):
        return not status()["supervisor_owned"]
    if not hasattr(os, "pidfd_open") or not hasattr(signal, "pidfd_send_signal"):
        raise RuntimeError("safe PID signalling unavailable; wait for TTL or stop foreground hold")
    ident = s["supervisor"]
    try:
        fd = os.pidfd_open(ident[0])
    except ProcessLookupError:
        return True
    try:
        if owner_supervisor(s):
            signal.pidfd_send_signal(fd, signal.SIGTERM)
    finally:
        os.close(fd)
    for _ in range(50):
        if not owner_supervisor(s):
            return True
        time.sleep(0.1)
    return False


def acquire(ttl):
    if status()["held"]:
        return True
    p = subprocess.Popen([sys.executable, "-B", SCRIPT, "hold", "--ttl", str(ttl)], start_new_session=True,
                         stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for _ in range(50):
        if status()["held"]:
            return True
        if p.poll() is not None:
            return status()["held"]
        time.sleep(0.1)
    # Only this invocation's supervisor; its finally releases both wrappers.
    p.terminate()
    p.wait(timeout=7)
    return False


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("action", choices=("acquire", "reacquire", "status", "release", "hold"))
    p.add_argument("--ttl", type=int, default=1800)
    a = p.parse_args()
    if not 10 <= a.ttl <= 7200:
        p.error("TTL must be 10..7200 seconds")
    device_only()
    if a.action == "hold":
        return hold(a.ttl)
    ok = (release() if a.action == "release" else
          acquire(a.ttl) if a.action in ("acquire", "reacquire") else True)
    state = status()
    print(json.dumps(state, sort_keys=True))
    return 0 if ok and (a.action != "status" or state["held"]) else 2


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, RuntimeError, subprocess.SubprocessError) as exc:
        print(str(exc), file=sys.stderr)
        sys.exit(2)
