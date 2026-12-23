"""S4-3: exact, hash-pinned prebuilt ARM64 libtest fixtures in a fresh bwrap sandbox."""
import argparse
import contextlib
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import stat
import subprocess

BWRAP = "/usr/bin/bwrap"
LIMIT = 1024 * 1024 * 1024
TIMEOUT = 120
INFO_LIMIT = 4096
REQUIRED_NAMESPACES = ("mnt", "net", "pid")
TESTS = {
    "L08.11": [
        ("depot", "install::security_tests::resume_reuses_sha1_verified_chunks_from_existing_sirpart", False),
        ("depot", "install::security_tests::corrupt_resume_keeps_good_chunk_and_requires_replacement_without_a_server", False),
        ("client", "session::w44_held_entry_tests::late_same_job_is_spent_once_and_only_after_persist", False),
        ("client", "session::w44_held_entry_tests::replacement_job_other_account_and_old_generation_never_relabel", False),
        ("client", "session::w44_held_entry_tests::disk_ticket_is_snapshot_only_and_manual_offline_revokes_it", False),
    ],
    "L11.08": [
        ("client", "workshop::legacy_tests::s4_3_verified_legacy_update_preserves_old_item_and_private_siblings", False),
    ],
    "G01c.06": [
        ("client", "cloud::tests::s4_3_mock_cloud_list_failure_and_recovery_preserve_fixture_save", True),
    ],
}
SYSTEM_RUNTIME = ("/usr", "/bin", "/sbin", "/lib", "/lib64", "/lib32")


class Blocked(RuntimeError):
    pass


def require(ok, reason):
    if not ok:
        raise Blocked(reason)


def plan():
    return {
        "schema": "agy.s4-3.libtest.v1", "scope": "isolated_prebuilt_product_fixtures",
        "device_qa": "not_run", "fixture_status": "not_run",
        "rows": {row: {"product_status": "not_run",
                       "tests": [name for _, name, _ in tests]}
                 for row, tests in TESTS.items()},
    }


def command(package, test, ignored, fd, info_fd, system_runtime):
    require(any((package, test, ignored) in tests for tests in TESTS.values()), "unknown test")
    require(type(fd) is int and fd > 2 and type(info_fd) is int and info_fd > 2
            and fd != info_fd, "invalid file handle")
    require(set(system_runtime) <= set(SYSTEM_RUNTIME) and "/usr" in system_runtime,
            "unexpected system runtime")
    result = [BWRAP, "--unshare-all", "--unshare-net", "--unshare-pid", "--die-with-parent", "--new-session",
              "--cap-drop", "ALL", "--clearenv", "--info-fd", str(info_fd)]
    for path in system_runtime:
        result += ["--ro-bind", path, path]
    # No home, host /etc, target tree, SSH agent, device sockets or /run bind.
    # Namespace-private /proc and minimal /dev; only tmpfs is writable.
    result += ["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp",
               "--tmpfs", "/s4qa", "--dir", "/s4qa/home", "--dir", "/s4qa/config",
               "--dir", "/s4qa/data", "--dir", "/s4qa/cache", "--dir", "/run",
               "--dir", "/runner",
               # The FD-specific bwrap form avoids ordinary bind source realpath().
               "--ro-bind-fd", str(fd), "/runner/test",
               "--setenv", "HOME", "/s4qa/home",
               "--setenv", "XDG_CONFIG_HOME", "/s4qa/config",
               "--setenv", "XDG_DATA_HOME", "/s4qa/data",
               "--setenv", "XDG_CACHE_HOME", "/s4qa/cache",
               "--setenv", "TMPDIR", "/tmp",
               "--setenv", "AURORA_S4_QA_ISOLATED", "1",
               "--chdir", "/s4qa", "--",
               "/runner/test", "--exact", test, "--test-threads", "1",
               "--format", "pretty", "--color", "never"]
    if ignored:
        result.append("--ignored")
    return result


def exact_pass(data, test):
    # Zero selected tests, an ignored/missing test, extra tests, panic,
    # incomplete output, duplicate terminal markers all fail closed.
    if len(data) > 256 * 1024:
        return False
    lines = [line for line in data.decode("utf-8", "replace").splitlines() if line]
    if len(lines) != 3:
        return False
    return (lines[0] == "running 1 test" and lines[1] == f"test {test} ... ok"
            and bool(re.fullmatch(r"test result: ok\. 1 passed; 0 failed; 0 ignored; "
                                  r"0 measured; \d+ filtered out; finished in .+", lines[2])))


def unique_keys(items):
    record = {}
    for key, value in items:
        if key in record:
            raise ValueError("duplicate namespace receipt key")
        record[key] = value
    return record


def namespace_receipt(data, parent_ns):
    """Validate bwrap's own FD receipt, never libtest stdout or a child PID lookup."""
    require(0 < len(data) <= INFO_LIMIT, "missing or oversized bubblewrap namespace receipt")
    try:
        info = json.loads(data.decode("utf-8"), object_pairs_hook=unique_keys)
    except (ValueError, RecursionError):
        raise Blocked("invalid bubblewrap namespace receipt") from None
    require(isinstance(info, dict) and type(info.get("child-pid")) is int
            and info["child-pid"] > 0, "missing bubblewrap child identity")
    result = {}
    for name in REQUIRED_NAMESPACES:
        nsid = info.get(f"{name}-namespace")
        require(type(nsid) is int and 0 < nsid < 2**64 and nsid != parent_ns[name],
                f"missing or shared bubblewrap {name} namespace")
        result[name] = nsid
    return result


def parent_namespaces():
    result = {name: os.stat(f"/proc/self/ns/{name}").st_ino for name in REQUIRED_NAMESPACES}
    require(all(value > 0 for value in result.values()), "caller namespace identity unavailable")
    return result


def run_isolated(package, name, ignored, fd, runtime, parent_ns):
    # Trusted bwrap writes one short JSON record and closes its info FD before
    # exec. The test process never gets that FD; its stdout is checked separately.
    reader, writer = os.pipe()
    try:
        try:
            result = subprocess.run(command(package, name, ignored, fd, writer, runtime),
                                    stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                    stderr=subprocess.PIPE, pass_fds=(fd, writer), timeout=TIMEOUT,
                                    env={"PATH": "/usr/bin:/bin", "LANG": "C"}, check=False)
        finally:
            os.close(writer)
        require(result.returncode == 0 and exact_pass(result.stdout, name),
                "isolated fixture test failed, absent or unavailable")
        os.set_blocking(reader, False)
        try:
            data = os.read(reader, INFO_LIMIT + 1)
            require(os.read(reader, 1) == b"", "oversized bubblewrap namespace receipt")
        except BlockingIOError:
            raise Blocked("bubblewrap namespace receipt did not close") from None
        return {"test": name, "fixture_status": "passed", "exit": result.returncode,
                "namespace_ids": namespace_receipt(data, parent_ns)}
    finally:
        os.close(reader)


def identity(info):
    return (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns, info.st_mode, info.st_nlink)


def verify_fd(fd, digest):
    before = os.fstat(fd)
    require(stat.S_ISREG(before.st_mode) and before.st_nlink == 1
            and 64 <= before.st_size <= LIMIT, "invalid artifact file")
    require(before.st_mode & 0o222 == 0 and before.st_mode & 0o111 != 0,
            "stage a read-only executable artifact first")
    os.lseek(fd, 0, os.SEEK_SET)
    header = os.read(fd, 64)
    require(header[:6] == b"\x7fELF\x02\x01" and
            int.from_bytes(header[18:20], "little") == 183, "not little-endian ARM64 ELF")
    hasher = hashlib.sha256(header)
    size = len(header)
    while True:
        data = os.read(fd, 1024 * 1024)
        if not data:
            break
        size += len(data)
        require(size <= LIMIT, "artifact grew")
        hasher.update(data)
    require(size == before.st_size and identity(os.fstat(fd)) == identity(before)
            and hasher.hexdigest() == digest, "artifact hash/identity mismatch")
    os.lseek(fd, 0, os.SEEK_SET)
    return identity(before)


@contextlib.contextmanager
def pinned_artifact(path, digest):
    require(re.fullmatch(r"[0-9a-f]{64}", digest or "") is not None, "artifact SHA-256 required")
    source = Path(path)
    require(source.is_absolute() and source.resolve(strict=True) == source
            and "target" not in source.parts, "provide canonical prebuilt staged file, not target/")
    fd = os.open(source, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC)
    try:
        before = verify_fd(fd, digest)
        yield fd
        require(verify_fd(fd, digest) == before, "artifact changed during fixture run")
    finally:
        os.close(fd)


def run(client, client_sha, depot, depot_sha):
    require(platform.system() == "Linux" and platform.machine().lower() in ("aarch64", "arm64"),
            "requires Linux ARM64 QA runtime")
    require(Path(BWRAP).is_file() and os.access(BWRAP, os.X_OK), "bubblewrap unavailable; no fallback")
    report = plan()
    parent_ns = parent_namespaces()
    runtime = [path for path in SYSTEM_RUNTIME if Path(path).is_dir()]
    # Read/hash exact approved artifacts only. FD binds pin the opened inode
    # instead of reopening a potentially replaced caller path.
    with pinned_artifact(client, client_sha) as c, pinned_artifact(depot, depot_sha) as d:
        for row, cases in TESTS.items():
            results = []
            for package, name, ignored in cases:
                fd = c if package == "client" else d
                results.append(run_isolated(package, name, ignored, fd, runtime, parent_ns))
            report["rows"][row]["fixture_results"] = results
    report["fixture_status"] = "passed"
    report["artifacts"] = {"client_sha256": client_sha, "depot_sha256": depot_sha}
    return report


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", nargs="?", choices=("plan", "run"), default="plan")
    for arg in ("client", "client-sha256", "depot", "depot-sha256"):
        parser.add_argument("--" + arg)
    args = parser.parse_args(argv)
    try:
        if args.action == "run":
            require(all((args.client, args.client_sha256, args.depot, args.depot_sha256)),
                    "both staged artifacts and SHA-256 pins required")
            result = run(args.client, args.client_sha256, args.depot, args.depot_sha256)
        else:
            require(not any((args.client, args.client_sha256, args.depot, args.depot_sha256)),
                    "plan does not accept artifact paths")
            result = plan()
        code = 0
    except (Blocked, OSError, subprocess.SubprocessError, ValueError) as error:
        result = plan()
        result["fixture_status"] = "blocked"
        result["reason"] = str(error) if isinstance(error, Blocked) else type(error).__name__
        code = 2
    print(json.dumps(result, indent=2, sort_keys=True))
    return code


if __name__ == "__main__":
    raise SystemExit(main())
