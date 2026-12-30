"""Replay exact Odin CI tests from one attested Cargo --no-run build.

Run from the control checkout with --root pointing to the *tested* checkout.
The trusted build step must capture Cargo's true exit status and argv, and
write <artifacts>.receipt.json immediately after that same build, not attest
an arbitrary old executable. Schema 1: head, target, profile (debug/release),
target_dir, cargo_exit, cargo_argv (starting with "test"), lock_sha256,
artifacts_sha256, executables (suite -> SHA-256), optional library_dirs.
All paths from the build are local, absolute and unredirected. This checks
binding/integrity, not authorship of a receipt supplied by an untrusted party.
"""
from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import asdict, dataclass
import hashlib
import importlib
import json
import os
from pathlib import Path
import platform
import re
import signal
import struct
import subprocess
import sys
import tempfile
import threading
import time


NATIVE = "aarch64-unknown-linux-gnu"
MSVC = "x86_64-pc-windows-msvc"
PACKAGES = {"aurora", "local", "net", "client", "depot", "steamclient",
            "store", "plugins", "video", "ui", "voice"}
ISOLATED_CHILD = "ipc::right_transport::tests::linux_native_right_isolated_guest"
HANG_TEST = ("bigpicture::steam_ui::controller::tests::"
             "ui_w06_paddle_card_and_gear_have_distinct_targets_without_fake_gyro")
SHA = re.compile(r"[0-9a-f]{40}")
DIGEST = re.compile(r"[0-9a-f]{64}")


class ReplayError(ValueError):
    """Evidence, discovery or result did not meet the replay contract."""


@dataclass(frozen=True)
class Suite:
    name: str
    folder: Path
    argv: tuple[str, ...]
    witness: tuple[int, int, int, int] | None = None


@dataclass(frozen=True)
class Build:
    suites: dict[str, Suite]
    library_dirs: tuple[Path, ...]


def unique_object(items):
    result = {}
    for key, value in items:
        if key in result:
            raise ReplayError(f"duplicate JSON key: {key}")
        result[key] = value
    return result


def digest(path):
    with path.open("rb") as stream:
        hasher = hashlib.sha256()
        while block := stream.read(1024 * 1024):
            hasher.update(block)
        return hasher.hexdigest()


def safe_path(value, *, directory=False):
    if not isinstance(value, (str, Path)):
        raise ReplayError("path must be a string")
    p = Path(value)
    if (not p.is_absolute() or p.resolve(strict=True) != p
            or (not p.is_dir() if directory else not p.is_file())):
        raise ReplayError(f"missing, redirected or invalid path: {p}")
    return p


def stamp(path):
    st = path.stat()
    return st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns


def git(root, *argv):
    result = subprocess.run(
        ["git", "--no-optional-locks", "-C", str(root), *argv],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        encoding="utf-8", errors="replace", timeout=30, check=False,
        env={k: v for k, v in os.environ.items() if not k.upper().startswith("GIT_")},
    )
    if result.returncode:
        raise ReplayError("Git could not verify the tested source checkout")
    return result.stdout.strip()


def validate_checkout(root, base, head):
    if not SHA.fullmatch(base) or not SHA.fullmatch(head):
        raise ReplayError("base/head must be full lower-case Git commit IDs")
    if (safe_path(git(root, "rev-parse", "--show-toplevel"), directory=True) != root
            or git(root, "rev-parse", "HEAD") != head
            or git(root, "rev-parse", "--verify", f"{base}^{{commit}}") != base
            or git(root, "status", "--porcelain=v1", "--untracked-files=normal")):
        raise ReplayError("tested checkout must be clean and exactly at --head")


def verify_host(target):
    machine = platform.machine().lower()
    if target == NATIVE and sys.platform.startswith("linux") and machine in {"aarch64", "arm64"}:
        return
    if target == MSVC and sys.platform == "win32" and machine in {"amd64", "x86_64"}:
        return
    raise ReplayError(f"cannot run {target} on {sys.platform}/{machine}")


def option(argv, name):
    values = []
    for i, arg in enumerate(argv):
        if arg == name:
            if i + 1 >= len(argv) or argv[i + 1].startswith("-"):
                raise ReplayError(f"missing value for {name}")
            values.append(argv[i + 1])
        elif arg.startswith(name + "="):
            values.append(arg[len(name) + 1:])
    return values


def build_options(receipt, target, suites):
    argv = receipt["cargo_argv"]
    if (not isinstance(argv, list) or not all(isinstance(x, str) for x in argv)
            or argv[:1] != ["test"] or "--" in argv
            or any(argv.count(flag) != 1 for flag in ("--no-run", "--locked"))
            or option(argv, "--message-format") != ["json-render-diagnostics"]
            or option(argv, "--target") != ([MSVC] if target == MSVC else [])
            or "--all-features" in argv or "--no-default-features" in argv):
        raise ReplayError("unexpected Cargo command, target, or test configuration")
    profiles = option(argv, "--profile")
    actual = "release" if "--release" in argv or profiles == ["release"] else "debug"
    if profiles not in ([], ["release"], ["dev"], ["test"]) or actual != receipt["profile"]:
        raise ReplayError("wrong Cargo profile")
    feature_values = option(argv, "--features") + [argv[i+1] for i, a in enumerate(argv[:-1]) if a == "-F"]
    features = {f for value in feature_values for f in re.split(r"[,\s]+", value)}
    if target == MSVC and "aurora" in suites and "client/windows-test-profile" not in features:
        raise ReplayError("Windows desktop must use client/windows-test-profile")


def package_dir(root, name):
    return root / ("apps/desktop" if name == "aurora" else "crates/" + name)


def validate_header(path, target):
    # The Cargo target directory does not itself attest machine architecture.
    with path.open("rb") as stream:
        prefix = stream.read(64)
        if target == NATIVE and len(prefix) >= 20:
            if (prefix[:7] == b"\x7fELF\x02\x01\x01"
                    and struct.unpack_from("<HH", prefix, 16) in {(2, 183), (3, 183)}):
                return
        if target == MSVC and len(prefix) == 64 and prefix[:2] == b"MZ":
            offset, = struct.unpack_from("<I", prefix, 60)
            if 64 <= offset <= 1024 * 1024:
                stream.seek(offset)
                pe = stream.read(26)
                if (pe[:6] == b"PE\x00\x00\x64\x86" and pe[24:26] == b"\x0b\x02"
                        and not (struct.unpack_from("<H", pe, 22)[0] & 0x2000)):
                    return
    raise ReplayError("artifact is not a native test executable for the requested target")


def cargo_artifacts(raw, root, target, target_dir, profile, expected):
    found = {}
    done = False
    out = target_dir / (MSVC if target == MSVC else "") / profile
    for line in raw.splitlines():
        if done:
            raise ReplayError("data after Cargo build-finished")
        msg = json.loads(line, object_pairs_hook=unique_object)
        reason = msg["reason"]
        if reason == "build-finished":
            if msg["success"] is not True:
                raise ReplayError("Cargo build failed")
            done = True
            continue
        if reason in ("compiler-message", "build-script-executed"):
            continue
        if reason != "compiler-artifact":
            raise ReplayError("unrecognized Cargo JSON message")
        if msg["profile"]["test"] is False:
            continue
        dest = msg["target"]
        name = dest["name"]
        if name not in PACKAGES or name in found:
            raise ReplayError("unexpected or duplicate test suite")
        folder = package_dir(root, name)
        binary = name == "aurora"
        kinds = dest["kind"]
        valid_kind = kinds == (["bin"] if binary else ["lib"])
        valid_kind |= name == "steamclient" and sorted(kinds) == ["cdylib", "rlib"]
        features = msg["features"]
        manifest = folder / "Cargo.toml"
        src = folder / ("src/main.rs" if binary else "src/lib.rs")
        if not (msg["profile"]["test"] is True and dest["test"] is True
                and valid_kind and safe_path(msg["manifest_path"]) == manifest
                and safe_path(dest["src_path"]) == src
                and msg["package_id"].startswith("path+" + folder.as_uri() + "#")
                and isinstance(features, list) and all(isinstance(f, str) for f in features)
                and "odin-standalone" not in features
                and ("desktop-chat-roster-test" not in features
                     or (name == "client" and profile == "debug"))):
            raise ReplayError(f"wrong manifest/source/package/features for {name}")
        exe = safe_path(msg["executable"])
        extension = r"\.exe" if target == MSVC else ""
        leaf = re.fullmatch(re.escape(name) + r"-([0-9a-f]{16})" + extension, exe.name)
        if (not leaf or exe.parent not in {out / "deps", out / "build" / name / leaf[1] / "out"}
                or not isinstance(msg["filenames"], list)
                or msg["executable"] not in msg["filenames"] or not os.access(exe, os.X_OK)):
            raise ReplayError(f"unexpected executable path for {name}")
        witness = stamp(exe)
        if name not in expected or digest(exe) != expected[name] or stamp(exe) != witness:
            raise ReplayError(f"executable witness mismatch for {name}")
        validate_header(exe, target)
        found[name] = Suite(name, folder, (str(exe),), witness)
    if not done or not found or found.keys() != expected.keys():
        raise ReplayError("missing build result, missing suite or unattested executable")
    return found


def read_build(root, head, artifacts, receipt_path, target):
    receipt = json.loads(safe_path(receipt_path).read_bytes(), object_pairs_hook=unique_object)
    profile = receipt["profile"]
    if (type(receipt["schema"]) is not int or receipt["schema"] != 1
            or receipt["head"] != head or receipt["target"] != target
            or type(receipt["cargo_exit"]) is not int or receipt["cargo_exit"] != 0
            or profile not in {"debug", "release"}):
        raise ReplayError("failed or wrong-source/target Cargo build receipt")
    expected = receipt["executables"]
    if (not isinstance(expected, dict) or not expected
            or not expected.keys() <= PACKAGES
            or any(not isinstance(x, str) or not DIGEST.fullmatch(x) for x in expected.values())):
        raise ReplayError("missing or invalid executable SHA-256 witnesses")
    build_options(receipt, target, expected)
    if digest(safe_path(root / "Cargo.lock")) != receipt["lock_sha256"]:
        raise ReplayError("tested dependency lock does not match the build")
    raw = safe_path(artifacts).read_bytes()
    if hashlib.sha256(raw).hexdigest() != receipt["artifacts_sha256"]:
        raise ReplayError("Cargo JSONL changed after the build")
    target_dir = safe_path(receipt["target_dir"], directory=True)
    suites = cargo_artifacts(raw, root, target, target_dir, profile, expected)
    extra = receipt.get("library_dirs", [])
    if not isinstance(extra, list):
        raise ReplayError("library_dirs must be a list of build runtime directories")
    output = target_dir / (MSVC if target == MSVC else "") / profile
    library_dirs = tuple(dict.fromkeys([output / "deps", output, *[
        safe_path(p, directory=True) for p in extra]]))
    return Build(suites, library_dirs)


@dataclass
class Result:
    group: str
    suite: str
    selected: int
    returncode: int | None
    seconds: float
    passed: int
    failed: int
    ignored: int
    not_run: int
    state: str
    stdout: str
    stderr: str
    issues: list[str]


def child_env(suite, home, temp, libraries):
    # Keep SDK/system executable lookup, not arbitrary account/credential or
    # desktop session variables. Runtime library paths come from this build.
    keep = ("PATH", "SYSTEMROOT", "WINDIR", "SYSTEMDRIVE", "COMSPEC", "PATHEXT", "LANG", "LC_ALL")
    env = {k: os.environ[k] for k in keep if k in os.environ}
    parent_path = env.get("PATH", "")
    if os.name == "nt":
        env["PATH"] = os.pathsep.join([*map(str, libraries), parent_path]).rstrip(os.pathsep)
    else:
        env["LD_LIBRARY_PATH"] = os.pathsep.join(map(str, libraries))
    env.update(
        HOME=str(home), USERPROFILE=str(home), APPDATA=str(home),
        LOCALAPPDATA=str(home), XDG_CONFIG_HOME=str(home),
        XDG_CACHE_HOME=str(home), XDG_DATA_HOME=str(home),
        XDG_STATE_HOME=str(home), XDG_RUNTIME_DIR=str(temp),
        TEMP=str(temp), TMP=str(temp), TMPDIR=str(temp),
        CARGO_MANIFEST_DIR=str(suite.folder),
        CARGO_MANIFEST_PATH=str(suite.folder / "Cargo.toml"),
        CARGO_PKG_NAME=suite.name,
        RUST_BACKTRACE="1",
    )
    return env


class Job:
    """Windows process containment: never sweep by process name or foreign PID."""

    def __enter__(self):
        self.handle = None
        if os.name == "nt":
            import ctypes
            from ctypes import wintypes
            self.kernel = ctypes.WinDLL("kernel32", use_last_error=True)
            self.kernel.CreateJobObjectW.argtypes = [wintypes.LPVOID, wintypes.LPCWSTR]
            self.kernel.CreateJobObjectW.restype = wintypes.HANDLE
            self.kernel.AssignProcessToJobObject.argtypes = [wintypes.HANDLE, wintypes.HANDLE]
            self.kernel.AssignProcessToJobObject.restype = wintypes.BOOL
            self.kernel.TerminateJobObject.argtypes = [wintypes.HANDLE, wintypes.UINT]
            self.kernel.TerminateJobObject.restype = wintypes.BOOL
            self.kernel.CloseHandle.argtypes = [wintypes.HANDLE]
            self.kernel.CloseHandle.restype = wintypes.BOOL
            self.handle = self.kernel.CreateJobObjectW(None, None)
            if not self.handle:
                raise ctypes.WinError(ctypes.get_last_error())
        return self

    def bind(self, proc):
        if self.handle and not self.kernel.AssignProcessToJobObject(self.handle, int(proc._handle)):
            import ctypes
            error = ctypes.get_last_error()
            # Fast, already-exited subprocesses have no running parent to bind.
            # For a live process, never proceed outside our job.
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=5)
                raise ctypes.WinError(error)

    def kill(self, proc):
        if self.handle:
            if not self.kernel.TerminateJobObject(self.handle, 124) and proc.poll() is None:
                proc.kill()
        else:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass

    def __exit__(self, *_):
        if self.handle:
            # Reap only any remnants of this own job, including after normal exit.
            self.kernel.TerminateJobObject(self.handle, 124)
            self.kernel.CloseHandle(self.handle)


def invoke(suite, args, run_dir, label, timeout, libraries):
    folder = run_dir / label
    folder.mkdir()
    out, err = folder / "stdout.log", folder / "stderr.log"
    home, temp = folder / "home", folder / "tmp"
    home.mkdir(mode=0o700)
    temp.mkdir(mode=0o700)
    start = time.monotonic()
    rc, state, problem = None, "exited", None
    launch = ({"creationflags": subprocess.CREATE_NO_WINDOW} if os.name == "nt"
              else {"start_new_session": True})
    with out.open("xb") as stdout, err.open("xb") as stderr:
        try:
            if suite.witness is not None:
                binary = safe_path(suite.argv[0])
                if stamp(binary) != suite.witness:
                    raise ReplayError("validated executable changed before reuse")
            with Job() as job:
                proc = subprocess.Popen(
                    [*suite.argv, *args], cwd=suite.folder, shell=False,
                    stdin=subprocess.DEVNULL, stdout=stdout, stderr=stderr,
                    env=child_env(suite, home, temp, libraries), **launch,
                )
                job.bind(proc)
                try:
                    rc = proc.wait(timeout=timeout)
                except subprocess.TimeoutExpired:
                    state, problem = "timeout", f"owned process exceeded {timeout:g}s"
                    job.kill(proc)
                    try:
                        rc = proc.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        problem += "; owned process exit not confirmed"
        except (OSError, ValueError, subprocess.SubprocessError) as exc:
            state, problem = "error", str(exc)
    return rc, state, problem, time.monotonic() - start, out, err


def text_log(path):
    return path.read_text(encoding="utf-8", errors="replace").splitlines()


def valid_name(name):
    return (isinstance(name, str) and bool(name) and name == name.strip()
            and not name.startswith("-") and all(c.isprintable() for c in name))


def parse_list(lines):
    tests, benches = [], []
    footer = None
    for line in lines:
        if not line.strip():
            continue
        count = re.fullmatch(r"(\d+) tests?, (\d+) benchmarks?", line)
        if count and footer is None:
            footer = tuple(map(int, count.groups()))
            continue
        name, sep, kind = line.rpartition(": ")
        if footer is not None or not sep or kind not in {"test", "benchmark"} or not valid_name(name):
            raise ReplayError("unrecognized --list output")
        (tests if kind == "test" else benches).append(name)
    if (footer != (len(tests), len(benches)) or len(set(tests + benches)) != len(tests) + len(benches)
            or not tests):
        raise ReplayError("duplicate, empty, or inconsistent --list evidence")
    return tests


RUNNING = re.compile(r"running (\d+) tests?")
OUTCOME = re.compile(r"test (.+) \.\.\. (ok|FAILED|ignored(?:, .*)?)")
SUMMARY = re.compile(
    r"test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored; "
    r"(\d+) measured; (\d+) filtered out; finished in [0-9.]+s"
)


def audit(lines, names, rc, state):
    """Keep partial outcomes on crashes/timeouts, never turn them into green."""

    expected = set(names)
    statuses, issues = {}, []
    count, summary, terminal = None, None, False
    for line in lines:
        m = RUNNING.fullmatch(line)
        if m and not terminal:
            if count is not None:
                issues.append("duplicate running header")
            count = int(m[1])
            continue
        if count is None:
            continue
        m = SUMMARY.fullmatch(line)
        if m:
            if summary is not None:
                issues.append("duplicate libtest summary")
            summary, terminal = m, True
            continue
        if line.startswith(("failures:", "successes:", "---- ")):
            terminal = True
        m = OUTCOME.fullmatch(line)
        if m and not terminal:
            name, result = m.groups()
            if name not in expected or name in statuses:
                issues.append(f"unexpected/duplicate outcome: {name}")
            else:
                statuses[name] = result.split(",", 1)[0]
    passed = sum(x == "ok" for x in statuses.values())
    failed = sum(x == "FAILED" for x in statuses.values())
    ignored = sum(x == "ignored" for x in statuses.values())
    lost = sorted(expected.difference(statuses))
    if count != len(names):
        issues.append(f"reported test count {count}, expected {len(names)}")
    if lost:
        issues.append("no outcome: " + ", ".join(lost))
    if ignored:
        issues.append("ignored: " + ", ".join(sorted(n for n, s in statuses.items() if s == "ignored")))
    if summary is None:
        issues.append("missing libtest summary")
    else:
        status = summary[1]
        totals = tuple(int(summary[i]) for i in range(2, 6))
        if totals != (passed, failed, ignored, 0) or status != ("FAILED" if failed else "ok"):
            issues.append("libtest summary does not reconcile")
    if rc != 0:
        issues.append(f"process return code {rc}")
    if failed:
        issues.append("failed: " + ", ".join(sorted(n for n, s in statuses.items() if s == "FAILED")))
    outcome = state if state != "exited" else ("failed" if issues else "passed")
    return outcome, passed, failed, ignored, len(lost), issues


def run_group(suite, names, run_dir, label, timeout, libraries):
    args = [*names, "--exact", "--format", "pretty", "--color", "never", "--test-threads", "1"]
    rc, state, problem, seconds, out, err = invoke(suite, args, run_dir, label, timeout, libraries)
    outcome, passed, failed, ignored, lost, issues = audit(text_log(out), names, rc, state)
    if problem:
        issues.insert(0, problem)
    return Result(label, suite.name, len(names), rc, round(seconds, 3), passed, failed,
                  ignored, lost, outcome, str(out), str(err), issues)


OUTPUT_LOCK = threading.Lock()


def emit(event, **fields):
    with OUTPUT_LOCK:
        print(json.dumps({"event": event, **fields}, ensure_ascii=True, sort_keys=True), flush=True)


def load_selector():
    # Python -I removes the script folder; add *only* this control folder,
    # never --root or cwd where the code under test lives.
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    try:
        return importlib.import_module("odin3_impact").select
    finally:
        sys.path.pop(0)


def replay(root, base, head, build, run_dir, selector,
           *, jobs=2, list_timeout=30, isolate_timeout=75, group_timeout=600):
    begin = time.monotonic()
    results = []
    problems = []
    available = {}

    def save(result):
        results.append(result)
        emit("group_result", **asdict(result))

    for name, suite in sorted(build.suites.items()):
        rc, status, problem, seconds, out, err = invoke(
            suite, ["--list", "--format", "pretty", "--color", "never"],
            run_dir, f"list-{name}", list_timeout, build.library_dirs,
        )
        try:
            if status != "exited" or rc != 0:
                raise ReplayError(f"--list {status}, rc={rc}: {problem or 'see logs'}")
            available[name] = [n for n in parse_list(text_log(out)) if n != ISOLATED_CHILD]
            if not available[name]:
                raise ReplayError("only the parent-owned helper was listed")
            emit("discovered", suite=name, found=len(available[name]), seconds=round(seconds, 3),
                 stdout=str(out), stderr=str(err))
        except ReplayError as exc:
            available.pop(name, None)
            problems.append(f"{name}: {exc}")
            emit("discovery_failed", suite=name, reason=str(exc), rc=rc,
                 seconds=round(seconds, 3), stdout=str(out), stderr=str(err))

    # The first execution is always the historical desktop sentinel if this
    # build includes desktop. It is never silently excluded or rerun in a batch.
    if "aurora" in build.suites:
        if HANG_TEST in available.get("aurora", []):
            emit("group_started", group="isolated-aurora", suite="aurora", selected=1)
            save(run_group(build.suites["aurora"], [HANG_TEST], run_dir, "isolated-aurora",
                           isolate_timeout, build.library_dirs))
        else:
            problems.append("historical isolated desktop case missing from actual --list")
            emit("isolation_missing", suite="aurora", name=HANG_TEST)

    selected = {}
    if available:
        try:
            selected = selector(root, base, head, available)
        except (OSError, ValueError, subprocess.SubprocessError) as exc:
            problems.append(f"impact selection failed: {exc}")
            emit("selection_failed", reason=str(exc))
            selected = getattr(exc, "selected", {})
    if not isinstance(selected, dict):
        problems.append("selector did not return a suite-to-cases map")
        selected = {}

    groups = {}
    total_selected = 0
    omitted = 0
    if not selected:
        problems.append("impact selection is empty; not a green replay")
    for suite_name, names in selected.items():
        if (not isinstance(suite_name, str) or not isinstance(names, list)
                or not names or not all(valid_name(n) for n in names)):
            problems.append("selector produced an invalid or empty case group")
            continue
        seen, group = set(), []
        listed = set(available.get(suite_name, []))
        for name in names:
            if name in seen:
                problems.append(f"{suite_name}: duplicate selected case {name}")
                continue
            seen.add(name)
            total_selected += 1
            if name not in listed:
                omitted += 1
                problems.append(f"{suite_name}: selected case absent from actual --list: {name}")
            elif name != HANG_TEST or suite_name != "aurora":
                group.append(name)
        if group:
            groups[suite_name] = group
    if not total_selected and selected:
        problems.append("selector contained no usable case identifiers")

    with ThreadPoolExecutor(max_workers=jobs) as executor:
        tasks = {}
        def execute(name, names):
            emit("group_started", group=f"tests-{name}", suite=name, selected=len(names))
            return run_group(build.suites[name], names, run_dir, f"tests-{name}",
                             group_timeout, build.library_dirs)
        for name, names in groups.items():
            tasks[executor.submit(execute, name, names)] = (name, len(names))
        for future in as_completed(tasks):
            name, count = tasks[future]
            try:
                save(future.result())
            except (OSError, ValueError, subprocess.SubprocessError) as exc:
                omitted += count
                problems.append(f"{name}: runner error: {exc}")
                emit("group_error", suite=name, reason=str(exc))

    summary = dict(passed=sum(r.passed for r in results), failed=sum(r.failed for r in results),
                   ignored=sum(r.ignored for r in results),
                   not_run=omitted + sum(r.not_run for r in results),
                   timeouts=sum(r.state == "timeout" for r in results),
                   failed_groups=sum(r.state != "passed" for r in results),
                   groups=len(results), elapsed_seconds=round(time.monotonic() - begin, 3),
                   group_seconds_sum=round(sum(r.seconds for r in results), 3),
                   problems=problems, run_dir=str(run_dir))
    summary["success"] = not problems and bool(results) and all(r.state == "passed" for r in results)
    emit("summary", **summary)
    return summary


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True, help="absolute tested source directory")
    parser.add_argument("--base", required=True)
    parser.add_argument("--head", required=True)
    parser.add_argument("--artifacts", type=Path, required=True)
    parser.add_argument("--target", choices=[NATIVE, MSVC], required=True)
    parser.add_argument("--receipt", type=Path, help="default: <artifacts>.receipt.json")
    parser.add_argument("--log-root", type=Path, help="existing directory; defaults to JSONL parent")
    parser.add_argument("--jobs", type=int, choices=range(1, 5), default=2)
    parser.add_argument("--list-timeout", type=float, default=30)
    parser.add_argument("--isolate-timeout", type=float, default=75)
    parser.add_argument("--group-timeout", type=float, default=600)
    args = parser.parse_args(argv)
    try:
        if not all(0 < t <= 3600 for t in (args.list_timeout, args.isolate_timeout, args.group_timeout)):
            raise ReplayError("timeouts must be finite and in (0,3600] seconds")
        verify_host(args.target)
        root = safe_path(args.root, directory=True)
        validate_checkout(root, args.base, args.head)
        artifacts = safe_path(args.artifacts.absolute())
        receipt = args.receipt.absolute() if args.receipt else Path(str(artifacts) + ".receipt.json")
        build = read_build(root, args.head, artifacts, receipt, args.target)
        log_root = safe_path(args.log_root.absolute() if args.log_root else artifacts.parent,
                             directory=True)
        selector = load_selector()
        run_dir = Path(tempfile.mkdtemp(prefix="odin3-replay-", dir=log_root))
        emit("build_validated", target=args.target, git_head=args.head,
             suites=sorted(build.suites), run_dir=str(run_dir))
        summary = replay(root, args.base, args.head, build, run_dir, selector, jobs=args.jobs,
                         list_timeout=args.list_timeout, isolate_timeout=args.isolate_timeout,
                         group_timeout=args.group_timeout)
        return 0 if summary["success"] else 1
    except (AttributeError, ImportError, KeyError, OSError, TypeError, ValueError,
            subprocess.SubprocessError) as exc:
        emit("invalid_replay", reason=str(exc))
        return 2


if __name__ == "__main__":
    sys.exit(main())
