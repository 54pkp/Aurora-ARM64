#!/usr/bin/env python3
"""Build an independent, synthetic Decky host test. Never write a product artifact."""

import argparse
import gzip
import hashlib
import io
import json
import os
import platform
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
TARGET = "aarch64-unknown-linux-gnu"
BIN = "odin3-host-check"
FILES = ("start-host", "bridge.py", "host.js", "NOTICE")


class Prerequisite(Exception):
    pass


def need(ok, message):
    if not ok:
        raise Prerequisite(message)


def regular(path, limit=8 * 1024 * 1024):
    need(not path.is_symlink() and path.is_file(), "missing or unsafe fixture")
    size = path.stat().st_size
    need(0 < size <= limit, "empty or oversized fixture")
    with path.open("rb") as stream:
        data = stream.read(size + 1)
    need(len(data) == size, "fixture changed while reading")
    return data


def sha(data):
    return hashlib.sha256(data).hexdigest()


def workspace():
    repo = HERE.parent.parent
    need(
        (repo / "vendor/epaint/Cargo.toml").is_file()
        and (
            repo / "apps/desktop/src/bigpicture/quick_access/decky/renderer.rs"
        ).is_file(),
        "expected tools/odin3-decky-host-check in the Aurora workspace",
    )
    return repo


def frontend(repo, work):
    # Use the same build script as the release. Never overwrite dist/ or
    # trust its freshness based on timestamps. Only copy locked, local npm
    # dependencies. No package manager or installation scripts are invoked.
    source = repo / "packaging/odin3/decky"
    deps = source / "node_modules"
    need(shutil.which("node"), "Node is required to rebuild the page")
    need(
        deps.is_dir() and not deps.is_symlink(),
        "expected cached Decky npm dependencies",
    )
    for directory in (source, source / "ui", source / "services"):
        need(
            directory.is_dir() and not directory.is_symlink(),
            "invalid frontend directory",
        )
        for file in directory.iterdir():
            locale_data = file == source / "ui" / "translations.json"
            if locale_data or file.name in ("build.mjs", "package.json") or file.suffix in (
                ".js",
                ".jsx",
                ".css",
            ):
                dest = work / file.relative_to(source)
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_bytes(regular(file))

    lock = json.loads(regular(source / "package-lock.json"))["packages"]
    binaries = deps / "@esbuild"
    need(
        binaries.is_dir() and not binaries.is_symlink(),
        "missing platform esbuild package",
    )
    installed = [p for p in binaries.iterdir() if p.is_dir()]
    need(installed, "missing platform esbuild package")
    for package in [
        deps / n for n in ("esbuild", "react", "react-dom", "scheduler")
    ] + installed:
        need(
            package.is_dir() and not package.is_symlink(),
            "missing or linked npm package",
        )
        rel = package.relative_to(source)
        expected = lock.get(rel.as_posix(), {}).get("version")
        meta = json.loads(regular(package / "package.json"))
        need(
            expected and meta.get("version") == expected,
            "npm package differs from lock",
        )
        need(
            not any(f.is_symlink() for f in package.rglob("*")), "linked npm dependency"
        )
        shutil.copytree(package, work / rel)
    env = dict(os.environ, npm_config_offline="true")
    for key in ("NODE_OPTIONS", "NODE_PATH", "ESBUILD_BINARY_PATH"):
        env.pop(key, None)
    subprocess.run(
        ["node", "build.mjs"],
        cwd=work,
        env=env,
        timeout=45,
        stdin=subprocess.DEVNULL,
        stdout=sys.stderr,
        check=True,
    )
    return work / "dist"


def roots(repo, args, rebuilt):
    source = repo / "packaging/odin3/decky"
    if args.host:
        host = args.host.absolute()
        need(
            host.is_dir() and not host.is_symlink(),
            "expected the packaged libexec/decky directory",
        )
        need(
            {f.name for f in host.iterdir()} == set(FILES),
            "unexpected production Decky file set",
        )
        files = {name: host / name for name in FILES}
    else:
        files = {
            n: (rebuilt if n in ("host.js", "NOTICE") else source) / n for n in FILES
        }
    payload = {name: regular(path) for name, path in files.items()}
    for name in ("start-host", "bridge.py"):
        need(
            payload[name] == regular(source / name),
            "renderer and checkout are from different revisions",
        )
    if args.host:
        for name in ("host.js", "NOTICE"):
            need(payload[name] == regular(rebuilt / name), "stale built frontend")
    need(
        all(
            f in payload["start-host"]
            for f in (b"--unshare-all", b"--clearenv", b"--die-with-parent")
        ),
        "unexpected isolation flags",
    )
    need(b"AuroraDecky" in payload["host.js"], "frontend missing")
    need(
        b"\r" not in payload["start-host"]
        and b"\r" not in regular(HERE / "start-host"),
        "both shell launchers require LF endings",
    )
    dest = args.out.absolute()
    need(not dest.exists() and not dest.is_symlink(), "select a fresh output directory")
    resolved = dest.resolve()
    protected = [repo / name for name in ("dist", "packaging", "apps", "tools")]
    if args.host:
        protected.append(args.host)
    for denied in protected:
        need(
            denied.resolve() != resolved and denied.resolve() not in resolved.parents,
            "output overlaps sources or shipped files",
        )
    return files, payload, dest


def verify_namespace(probe):
    """Diagnose only fixed markers. Never forward launcher stderr or host data."""
    markers = probe.stdout.splitlines()
    if probe.returncode == 0 and markers == [b"python", b"gi", b"gtk", b"webkit"]:
        return
    if markers == [b"python"]:
        reason = "missing Python GI inside the sandbox"
    elif markers == [b"python", b"gi"]:
        reason = "missing GTK4 introspection inside the sandbox"
    elif markers == [b"python", b"gi", b"gtk"]:
        reason = "missing WebKit 6.0 introspection or a required GTK dependency inside the sandbox"
    elif not markers:
        err = probe.stderr.lower()
        if b"namespace" in err:
            reason = "bubblewrap failed to create the private namespace"
        elif b"permission denied" in err or b"operation not permitted" in err:
            reason = "permission denied during private sandbox setup"
        elif b"execvp" in err or b"no such file or directory" in err:
            reason = "missing runtime file or interpreter during sandbox setup"
        else:
            reason = "sandbox could not start the isolated interpreter"
    else:
        reason = "unexpected sandbox preflight output"
    raise Prerequisite(reason)


def native_prerequisites():
    need(
        sys.platform == "linux"
        and platform.machine() in ("aarch64", "arm64")
        and os.geteuid() != 0,
        "native run needs an unprivileged ARM64 Linux user",
    )
    for tool in (
        "bwrap",
        "gtk4-broadwayd",
        "dbus-uuidgen",
        "dbus-run-session",
        "python3",
    ):
        need(shutil.which(tool, path="/usr/bin:/bin"), "missing " + tool)
    probe = subprocess.run(
        [
            "/usr/bin/bwrap",
            "--unshare-all",
            "--die-with-parent",
            "--new-session",
            "--clearenv",
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/bin",
            "/bin",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
            "--dir",
            "/tmp/home",
            "--dir",
            "/etc",
            "--ro-bind",
            "/etc/ld.so.cache",
            "/etc/ld.so.cache",
            "--setenv",
            "HOME",
            "/tmp/home",
            "--chdir",
            "/tmp",
            "--",
            "/usr/bin/python3",
            "-I",
            "-B",
            "-c",
            "print('python', flush=True); import gi; print('gi', flush=True); "
            "gi.require_version('Gtk','4.0'); print('gtk', flush=True); "
            "gi.require_version('WebKit','6.0'); from gi.repository import GLib, Gtk, WebKit; "
            "assert GLib.MainLoop and Gtk.Window and WebKit.NetworkSession and WebKit.WebView; "
            "print('webkit', flush=True)",
        ],
        env={"PATH": "/usr/bin:/bin"},
        capture_output=True,
        timeout=10,
        check=False,
    )
    verify_namespace(probe)


def build_directory(repo):
    # Never borrow an enclosing product build's target dir, even when the
    # caller has exported it globally. Keep test caches outside dist/ too.
    root = (repo / "target").resolve()
    path = Path(
        os.environ.get("ODIN3_DECKY_CHECK_TARGET_DIR", root / "odin-decky-check-build")
    ).resolve()
    need(root in path.parents, "use a private test cache below target/")
    need(
        path.relative_to(root).parts[0].lower() not in ("debug", "release", TARGET),
        "test cache overlaps a product build",
    )
    return path


def verify_wire_receipts(raw):
    """Require the denied and one-shot confirmed cases, with exact peer accounting."""
    if len(raw) > 8192:
        raise ValueError("oversize portable wire receipt")
    rows = [json.loads(line) for line in raw.splitlines() if line.strip()]
    if len(rows) != 2:
        raise ValueError("missing or duplicate portable wire receipt")
    for calls, case in enumerate(("wire_only_rejected", "wire_only_approved")):
        expected = {"connections": 1, "inventories": 1 + calls, "disabled_checks": 1 + calls,
                    "calls": calls, "acknowledgements": 2 + 3 * calls, "emitted": 2 * calls, "closed": True}
        row = rows[calls]
        if not isinstance(row, dict) or set(row) != {"case", "wire"} or row["case"] != case:
            raise ValueError("unexpected portable wire case")
        wire = row["wire"]
        if (not isinstance(wire, dict) or wire != expected or
                any(type(wire[key]) is not type(value) for key, value in expected.items())):
            raise ValueError("unexpected portable wire accounting")


def build(repo, files=None):
    env = dict(os.environ)
    target = build_directory(repo)
    env.update(
        CARGO_PROFILE_DEV_DEBUG="0",
        CARGO_TARGET_DIR=str(target),
        HOST_CHECK_ROOT=str(repo),
        CARGO_NET_OFFLINE="true",
    )
    if files is not None:
        env.update(
            HOST_CHECK_LAUNCHER=str(files["start-host"]),
            HOST_CHECK_BRIDGE=str(files["bridge.py"]),
            HOST_CHECK_JS=str(files["host.js"]),
        )
    command = [
        "cargo",
        "--config",
        "patch.crates-io.epaint.path="
        + json.dumps((repo / "vendor/epaint").as_posix()),
    ]
    common = ["--manifest-path", str(HERE / "Cargo.toml"), "--locked", "--offline"]

    def cargo(*opts, receipt=False):
        return subprocess.run(
            [*command, *opts, *common], env=env, cwd=repo,
            stdout=subprocess.PIPE if receipt else sys.stderr, check=True,
        )

    cargo("test", "--lib")
    verify_wire_receipts(cargo("run", "--bin", "wire-only", receipt=True).stdout)
    if files is None:
        return None
    cargo("build", "--bin", BIN, "--target", TARGET)
    exe = regular(target / TARGET / "debug" / BIN, limit=128 * 1024 * 1024)
    verify_elf(exe)
    return exe


def verify_elf(exe):
    need(
        exe[:6] == b"\x7fELF\x02\x01" and int.from_bytes(exe[18:20], "little") == 183,
        "expected little-endian AArch64 ELF",
    )
    need(
        not any(
            marker in exe
            for marker in (b"127.0.0.1:1337", b"/auth/token", b"ws://localhost:1337")
        ),
        "unexpected live Loader endpoint",
    )


def stage(exe, payload, dest):
    need(set(payload) == set(FILES), "unexpected staging file set")
    folder = dest / "stage"
    assets = {BIN: exe, "libexec/decky/start-host": regular(HERE / "start-host")}
    assets.update({"libexec/decky/real/" + key: payload[key] for key in FILES})
    for name, data in assets.items():
        if name not in (BIN, "libexec/decky/real/NOTICE"):
            need(data in exe, "compiled host differs from staged host")
    assets["SHA256SUMS"] = "".join(
        sha(data) + "  " + name + "\n" for name, data in assets.items()
    ).encode()
    dest.mkdir(mode=0o700, parents=True, exist_ok=False)
    archive = dest / (BIN + ".tar.gz")
    with (
        archive.open("xb") as file,
        gzip.GzipFile(
            filename="", mode="wb", fileobj=file, mtime=0, compresslevel=6
        ) as gz,
        tarfile.open(mode="w", fileobj=gz, format=tarfile.USTAR_FORMAT) as out,
    ):
        for name, data in assets.items():
            item = tarfile.TarInfo(name)
            item.size = len(data)
            item.mode = (
                0o755 if (name == BIN or name.endswith("/start-host")) else 0o644
            )
            out.addfile(item, io.BytesIO(data))
            entry = folder / name
            entry.parent.mkdir(parents=True, exist_ok=True)
            with entry.open("xb") as stream:
                stream.write(data)
            entry.chmod(item.mode)
    with tarfile.open(archive, "r:gz") as check:
        need(check.getnames() == list(assets), "archive path mismatch")
        for item in check:
            need(
                item.isfile() and check.extractfile(item).read() == assets[item.name],
                "archive bytes differ",
            )
    digest = sha(archive.read_bytes())
    (dest / (archive.name + ".sha256")).write_bytes(
        (digest + "  " + archive.name + "\n").encode()
    )
    return folder, digest


def failed_case(result):
    """Only expose known test fixture stages, never raw stdout, stderr or packets."""
    names = ("pending_shutdown", "deny_then_allow", "replayed_call", "replayed_service", "watchdog_cancel", "input_reload")
    stages = {b"running-case=" + name.encode(): name for name in names}
    stage, tail = "before-controller", []
    for line in result.stderr.splitlines():
        if line.startswith(b"running-case="):
            stage, tail = stages.get(line, "before-controller"), []
        elif stage != "before-controller":
            tail.append(line)
    message = "test-process-exit"
    try:
        data = json.loads(result.stdout)
    except (ValueError, UnicodeError):
        data = None
    if isinstance(data, dict) and data.get("failure") in (
        "controller watchdog", "controller channel", "expected trusted review", "trusted review mismatch",
        "missing stale sender", "JS cancellation not seen by controller", "back not delivered",
        "cannot go back after timeout", "duplicate request reached native UI",
        "renderer or disposal", "duplicate service reached native handler", "runtime lifecycle",
        "frame dimensions", "synthetic rejection or event mismatch", "synthetic glyph geometry",
        "native frame wait", "replay review expired", "stale authorization still reachable",
        "replay closed before frame", "unexpected notice before replay",
        "failed wire accounting", "missing mock connection", "mock stopped",
        "directory mismatch", "fixture bytes mismatch", "wire length", "missing exact ACK",
        "input fixture not mounted", "input request missing", "unexpected input id",
        "missing retired input", "retired input still reachable", "input fixture did not finish",
    ):
        message = data["failure"]
    report = {"status": "failed", "stage": stage, "failure": message, "code": result.returncode}
    if stage == "input_reload":
        for line in tail:
            if line in (b"input-load=retired", b"input-load=reopened"):
                report["input_load"] = line.partition(b"=")[2].decode()
    replay = stage in ("replayed_call", "replayed_service")
    if replay:
        for key, allowed in (
            ("replay-runtime", ("ok", "renderer", "loader", "source")),
            ("replay-control", ("ok", "controller channel", "expected trusted review", "trusted review mismatch",
                                "replay review expired", "native frame wait", "frame dimensions",
                                "replay closed before frame", "unexpected notice before replay",
                                "synthetic rejection or event mismatch", "duplicate request reached native UI",
                                "stale authorization still reachable")),
        ):
            values = [value for value in allowed if (key + "=" + value).encode() in tail]
            if len(values) == 1:
                report[key] = values[0]
    if message == "renderer or disposal":
        states = ("None", "Some(Err(Unavailable))", "Some(Err(Command))", "Some(Err(Protocol))",
                  "Some(Err(Frame))", "Some(Err(Timeout))", "Some(Err(Exited))", "Some(Err(Cancelled))")
        if any(f"renderer status: Some(Err(Bridge({code})))".encode() in tail for code in range(72, 76)):
            states += tuple(f"Some(Err(Bridge({code})))" for code in range(72, 76))
        report["renderer"] = next((s for s in states if b"renderer status: " + s.encode() in tail), "other")
    # A simultaneous Loader failure may have suppressed the renderer status.
    reasons = {72: "bridge-no-receipt", 73: "bridge-invalid-receipt",
               74: "bridge-webkit-terminated", 75: "bridge-dispose-failed"}
    exits = [code for code in reasons if f"bridge-exit={code}".encode() in tail]
    if len(exits) == 1:
        report["bridge"] = reasons[exits[0]]
    if message == "renderer or disposal" or replay or stage == "watchdog_cancel":
        tokens = [b"controller-ms", b"first-review-ms"]
        if replay:
            tokens.extend((b"replay-queued-ms", b"replay-services", b"replay-acks", b"replay-calls"))
        if stage == "watchdog_cancel":
            tokens.extend((b"cancel-ms", b"cancel-frame-ms", b"cancel-back-ms"))
        for token in tokens:
            for raw in tail:
                name, _, val = raw.partition(b"=")
                if name == token and val.isdigit() and 1 <= len(val) <= 7:
                    report[name.decode()] = int(val)
    return report


def verify_web_wire(wire, calls):
    # These are real per-session receipts from loader::finish(), not the
    # combined count from both loads. bool is not an acceptable integer.
    expected = {
        "connections": 1,
        "inventories": 1 + calls,
        "disabled_checks": 1 + calls,
        "calls": calls,
        "acknowledgements": 2 + 3 * calls,
        "emitted": 2 * calls,
        "closed": True,
    }
    if wire != expected or any(type(wire[k]) is not type(v) for k, v in expected.items()):
        raise ValueError("unexpected Loader activity")


def verify_input_reload(item):
    loads = item.get("loads")
    if not isinstance(loads, list) or len(loads) != 2:
        raise ValueError("missing input reload generation")
    retired, reopened = loads
    for load, phase, revoked, writes in (
        (retired, "retired", 1, 0), (reopened, "reopened", None, 1)
    ):
        if (not isinstance(load, dict) or load.get("phase") != phase
                or load.get("dismounted") is not True
                or type(load.get("id")) is not int or load["id"] != 1
                or "revoked" not in load or type(load["revoked"]) is not type(revoked)
                or load["revoked"] != revoked
                or type(load.get("writes")) is not int or load["writes"] != writes):
            raise ValueError("unexpected input reload lifecycle")
        verify_web_wire(load.get("wire"), 0)
    if reopened.get("stale_rejected") is not True or reopened.get("replay_ignored") is not True:
        raise ValueError("input ownership or replay not verified")


def verify_result(web):
    names = (
        "pending_shutdown",
        "deny_then_allow",
        "replayed_call",
        "replayed_service",
        "watchdog_cancel",
        "input_reload",
    )
    if not isinstance(web, dict) or web.get("passed") is not True:
        raise ValueError("WebKit failure")
    cases = web.get("cases")
    if not isinstance(cases, list) or len(cases) != len(names):
        raise ValueError("missing case")
    for item, name in zip(cases, names):
        if (
            not isinstance(item, dict)
            or item.get("case") != name
            or item.get("dismounted") is not True
        ):
            raise ValueError("wrong case or dismount")
        if name == "input_reload":
            verify_input_reload(item)
            continue
        calls = int(name == "deny_then_allow")
        verify_web_wire(item.get("wire"), calls)
        if not calls and item.get("pending_revoked") is not True:
            raise ValueError("authorization remained active")
    pending = cases[3].get("pending_frame")
    if ("pending_frame" in cases[2] or not isinstance(pending, dict)
            or pending.get("pending") is not True or pending.get("size") != [480, 256]
            or any(type(v) is not int for v in pending["size"])):
        raise ValueError("missing service replay frame")
    good = cases[1]
    frame = good.get("frame")
    cancel_frame = cases[4].get("cancel_frame")
    if not (
        good.get("back") is True
        and good.get("reopened_id_isolated") is True
        and good.get("rejected") == 1
        and good.get("approved") == 1
        and good.get("replays_ignored") == 2
        and isinstance(frame, dict)
        and frame.get("size") == [480, 256]
        and frame.get("label") == "确认回执事件"
        and cases[2].get("rejected_duplicate") == "call"
        and cases[3].get("rejected_duplicate") == "service"
        and cases[4].get("watchdog") is True
        and isinstance(cancel_frame, dict)
        and cancel_frame.get("size") == [480, 256]
        and cancel_frame.get("cancelled") is True
        and cases[4].get("back") is True
    ):
        raise ValueError("missing user interaction or duplicate rejection")
    return cases


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument(
        "--host", type=Path, help="trusted matching package libexec/decky directory"
    )
    parser.add_argument(
        "--local-only",
        action="store_true",
        help="only run native Rust touch and in-memory WebSocket tests, without ARM64 or WebKit",
    )
    parser.add_argument(
        "--out",
        type=Path,
        help="new private directory outside product output",
    )
    parser.add_argument(
        "--run",
        action="store_true",
        help="also require all six isolated WebKit cases on this machine",
    )
    args = parser.parse_args()
    if args.local_only and (args.out or args.host or args.run):
        parser.error("--local-only cannot package or run WebKit")
    if not args.local_only and args.out is None:
        parser.error("select --local-only or supply --out")
    try:
        repo = workspace()
        info = {"touch": "passed", "wire": "passed", "webkit": "not-run"}
        if args.local_only:
            build(repo)
            print(json.dumps(dict(info, arm64="not-built"), separators=(",", ":")))
            return 0
        if args.run:
            native_prerequisites()
        cache = build_directory(repo)
        cache.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="frontend-", dir=cache) as temp:
            rebuilt = frontend(repo, Path(temp))
            files, payload, dest = roots(repo, args, rebuilt)
            exe = build(repo, files)
        folder, digest = stage(exe, payload, dest)
        info.update(
            arm64="built",
            sha256=digest,
            binary_sha256=sha(exe),
            host_js_sha256=sha(payload["host.js"]),
        )
        if args.run:
            result = subprocess.run(
                [str(folder / BIN)],
                cwd=folder,
                env={"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8"},
                stdin=subprocess.DEVNULL,
                capture_output=True,
                timeout=158,  # two extra isolated loads, same per-load allowance
                check=False,
            )
            if result.returncode != 0:
                print(json.dumps(failed_case(result), separators=(",", ":")))
                return 1
            cases = verify_result(json.loads(result.stdout))
            info.update(webkit="passed", cases=cases)
        print(json.dumps(info, separators=(",", ":")))
        return 0
    except Prerequisite as error:
        print(json.dumps({"status": "unavailable", "reason": str(error)}))
        return 2
    except (OSError, subprocess.SubprocessError, ValueError, tarfile.TarError):
        print(json.dumps({"status": "failed"}))
        return 1


if __name__ == "__main__":
    sys.exit(main())
