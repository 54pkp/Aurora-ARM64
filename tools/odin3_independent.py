"""Run one impacted Odin independent suite on a native CI runner.

Run from the control tree against a separately checked out source root. Keep the
source commits exact, and pre-populate locked Cargo dependencies in CI. Never
fetch, install, start device services, or treat a skipped suite as a pass.
"""
from __future__ import annotations

import argparse
import importlib
import json
import os
from pathlib import Path
import platform
import re
import signal
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass
from typing import Callable, Optional


SUITES = ("decky", "resume", "headless")
ARM_TARGET = "aarch64-unknown-linux-gnu"
WIN_TARGET = "x86_64-pc-windows-msvc"
DECKY = "tools/odin3-decky-host-check"
HEADLESS = "tools/steam-ui-headless"
RESUME = "tools/test_odin3_resume.py"
SHA = re.compile(r"[0-9a-fA-F]{40}\Z")
RUST_TEST = re.compile(
    r"^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;"
    r".*?finished in ([\d.]+)s\s*$",
    re.M,
)
CARGO_TIME = re.compile(r"^\s*Finished .*? in (?:(\d+)m\s+)?([\d.]+)s\s*$", re.M)
PYTHON_TEST = re.compile(r"^Ran (\d+) tests? in ([\d.]+)s\s*$", re.M)
RENDER = re.compile(r"^([a-z0-9-]+): 1920x1080 => .+$", re.M)
HEADLESS_SCALE_CASES = (
    "alternate_measured_dpr_keeps_css_layout_and_clip_transform_independent",
    "reference_canvas_matches_odin_css_extent_and_transforms_clip_once",
    "calibration_diagnostic_is_explicit_only_and_renders_read_only_rows",
)
MINIMUM_SCENES = {"home-chrome", "library-chrome", "detail-chrome", "settings-chrome"}
ENV_KEYS = {
    "PATH", "SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT", "HOME", "USERPROFILE",
    "HOMEDRIVE", "HOMEPATH", "APPDATA", "LOCALAPPDATA", "LANG", "LC_ALL", "CC",
    "CXX", "AR", "INCLUDE", "LIB", "LIBPATH", "VCTOOLSINSTALLDIR", "VSINSTALLDIR",
    "VCINSTALLDIR", "VISUALSTUDIOVERSION", "WINDOWSSDKDIR", "WINDOWSSDKVERSION",
    "CARGO_HOME", "RUSTUP_HOME", "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER",
}
GIT_OVERRIDES = (
    "GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_COMMON_DIR", "GIT_CONFIG_COUNT",
)


class Blocked(RuntimeError):
    """A missing precondition; no test result can be claimed."""


def validate_source(root: Path, base: str, head: str) -> Path:
    if not root.is_absolute() or not root.is_dir():
        raise Blocked("--root must be an existing absolute source checkout")
    if not SHA.fullmatch(base) or not SHA.fullmatch(head):
        raise Blocked("--base and --head must be full 40-digit commit SHAs")
    if any(key in os.environ for key in GIT_OVERRIDES):
        raise Blocked("remove inherited Git worktree/config overrides")
    root = root.resolve(strict=True)
    if root == Path(__file__).resolve().parent.parent:
        raise Blocked("control checkout cannot be used as the tested source root")

    def git(*args: str) -> str:
        result = subprocess.run(
            ["git", "--no-optional-locks", "-c", "core.fsmonitor=false",
             "-c", "core.untrackedCache=false", *args],
            cwd=root, stdin=subprocess.DEVNULL, capture_output=True,
            encoding="utf-8", errors="replace", timeout=45, check=False,
        )
        if result.returncode:
            raise Blocked(f"source Git verification failed: {args[0]}")
        return result.stdout.strip()

    if Path(git("rev-parse", "--show-toplevel")).resolve(strict=True) != root:
        raise Blocked("--root must be the source checkout top level")
    if git("rev-parse", "--verify", f"{base}^{{commit}}") != base.lower():
        raise Blocked("--base is not an exact commit in the source repository")
    if git("rev-parse", "--verify", "HEAD^{commit}") != head.lower():
        raise Blocked("source checkout HEAD does not match --head")
    if git("status", "--porcelain=v1", "--untracked-files=normal", "--ignore-submodules=none"):
        raise Blocked("source checkout is dirty; no Rust or render command started")
    return root


def selected_suites(root: Path, base: str, head: str) -> list[str]:
    # This module is a sibling of the control script, not part of the tested
    # checkout. It may legitimately be absent from the source under test.
    try:
        impact = importlib.import_module("odin3_impact")
    except ImportError as exc:
        raise Blocked("missing control-tree odin3_impact.py") from exc
    if Path(impact.__file__).resolve().parent != Path(__file__).resolve().parent:
        raise Blocked("impact selector did not come from the control tree")
    selected = impact.independent(root, base, head)
    if (
        not isinstance(selected, list)
        or any(not isinstance(suite, str) or suite not in SUITES for suite in selected)
        or len(set(selected)) != len(selected)
    ):
        raise Blocked("invalid independent impact selection")
    return selected


def platform_matches(suite: str, system: str, machine: str) -> bool:
    if suite == "headless":
        return system == "Windows" and machine.lower() in {"amd64", "x86_64"}
    return system == "Linux" and machine.lower() in {"aarch64", "arm64"}


def fresh_logs(root: Path, suite: str, requested: Optional[Path]) -> Path:
    def outside(candidate: Path) -> None:
        if any(
            candidate == checkout or checkout in candidate.parents
            for checkout in (root, Path(__file__).resolve().parent.parent)
        ):
            raise Blocked("suite output must be outside source and control checkouts")

    if requested is None:
        parent = Path(os.environ.get("RUNNER_TEMP") or tempfile.gettempdir()).resolve(strict=True)
        outside(parent)
        return Path(tempfile.mkdtemp(prefix=f"odin3-{suite}-", dir=parent))
    if not requested.is_absolute():
        raise Blocked("--log-dir must be an absolute new directory")
    requested = requested.resolve()
    outside(requested)
    requested.mkdir()  # Refuse existing directories; never overwrite evidence.
    return requested


def child_environment(temp: Path) -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if k.upper() in ENV_KEYS}
    env.update(
        TMP=str(temp), TEMP=str(temp), TMPDIR=str(temp),
        CARGO_NET_OFFLINE="true", CARGO_BUILD_JOBS="1", CARGO_TERM_COLOR="never",
        CARGO_TERM_PROGRESS_WHEN="never",
        PYTHONIOENCODING="utf-8",
    )
    return env


def rust_results(log: str) -> list[tuple[int, int, int, float]]:
    return [(int(p), int(f), int(i), float(sec)) for p, f, i, sec in RUST_TEST.findall(log)]


def need_rust_cases(log: str, *names: str) -> dict:
    results = rust_results(log)
    if (
        not results or not sum(p for p, _, _, _ in results)
        or any(f for _, f, _, _ in results) or re.search(r"^test result: FAILED\.", log, re.M)
    ):
        raise Blocked("no successful nonempty Rust test result")
    for name in names:
        if re.search(r"^test (?:[\w:]+::)?" + re.escape(name) + r" \.\.\. ok\s*$", log, re.M) is None:
            raise Blocked(f"missing passed test witness: {name}")
    return {"rust_passed": sum(p for p, _, _, _ in results)}


def need_python_cases(log: str) -> dict:
    rows = PYTHON_TEST.findall(log)
    if not rows or int(rows[-1][0]) == 0 or re.search(r"^OK\s*$", log, re.M) is None:
        raise Blocked("no successful nonempty Python unittest result")
    return {"python_passed": int(rows[-1][0]), "python_reported_s": float(rows[-1][1])}


def decky_wire_receipt(log: str) -> dict:
    receipt = json.loads(log.strip().splitlines()[-1] if log.strip() else "null")
    expected = {"touch": "passed", "wire": "passed", "arm64": "not-built", "webkit": "not-run"}
    if not isinstance(receipt, dict) or any(receipt.get(k) != v for k, v in expected.items()):
        raise Blocked("missing actual Decky touch/wire receipt")
    return {**need_rust_cases(log), "touch": "passed", "wire": "passed", "webkit": "not-run"}


def resume_receipt(log: str) -> dict:
    return {
        **need_python_cases(log),
        **need_rust_cases(log, "dropped_bus_resyncs_and_owner_change_invalidates",
                          "setup_preserves_cycle_before_awake_snapshot"),
    }


def build_receipt(path: Path, log: str, *, windows: bool) -> dict:
    if path.is_symlink() or not path.is_file():
        raise Blocked("expected fresh native executable was not produced")
    size = path.stat().st_size
    with path.open("rb") as f:
        header = f.read(64)
        if windows:
            valid = len(header) == 64 and header[:2] == b"MZ"
            if valid:
                offset = int.from_bytes(header[60:64], "little")
                valid = 64 <= offset <= min(size - 6, 1 << 20)
                if valid:
                    f.seek(offset)
                    valid = f.read(6) == b"PE\0\0\x64\x86"
        else:
            valid = (len(header) == 64 and header[:6] == b"\x7fELF\x02\x01"
                     and int.from_bytes(header[18:20], "little") == 183)
    if not valid:
        raise Blocked("test executable format does not match the native target")
    return {"native_executable_bytes": size, "native_target": WIN_TARGET if windows else ARM_TARGET}


def need_png(path: Path) -> None:
    if path.is_symlink() or not path.is_file() or path.stat().st_size < 45:
        raise Blocked(f"missing nonempty PNG: {path.name}")
    with path.open("rb") as f:
        header = f.read(24)
        f.seek(-12, os.SEEK_END)
        end = f.read(12)
    if (
        header[:16] != b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"
        or int.from_bytes(header[16:20], "big") != 1920
        or int.from_bytes(header[20:24], "big") != 1080
        or end != b"\0\0\0\0IEND\xaeB\x60\x82"
    ):
        raise Blocked(f"invalid 1920x1080 PNG framing: {path.name}")


def render_receipt(directory: Path, log: str) -> dict:
    names = RENDER.findall(log)
    if not MINIMUM_SCENES <= set(names) or len(set(names)) != len(names):
        raise Blocked("empty, incomplete, or duplicated synthetic scene receipts")
    expected = {f"{name}.png" for name in names}
    if directory.is_symlink() or not directory.is_dir() or {p.name for p in directory.iterdir()} != expected:
        raise Blocked("render receipts do not match files in the fresh output directory")
    for name in sorted(expected):
        need_png(directory / name)
    return {"synthetic_scene_count": len(expected), "dimensions": [1920, 1080]}


def timeout_cleanup(proc: subprocess.Popen) -> str:
    """Stop only the process group owned by this invocation."""
    if os.name == "nt":
        if proc.poll() is not None:
            return "leader-exited-before-tree-stop"
        try:
            result = subprocess.run(
                ["taskkill", "/PID", str(proc.pid), "/T", "/F"],
                stdin=subprocess.DEVNULL, capture_output=True, timeout=10, check=False,
            )
            if result.returncode == 0:
                proc.wait(timeout=5)
                return "owned-tree-stopped"
        except (OSError, subprocess.TimeoutExpired):
            pass
        proc.kill()
        return "leader-stopped-tree-unverified"
    for sig in (signal.SIGTERM, signal.SIGKILL):
        try:
            os.killpg(proc.pid, sig)
        except ProcessLookupError:
            break
        if sig == signal.SIGTERM:
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                pass
    return "owned-group-stopped"


@dataclass(frozen=True)
class Step:
    name: str
    argv: list[str]
    timeout: int
    verify: Callable[[str], dict]
    needs: tuple[str, ...] = ()


def run_step(step: Step, root: Path, logs: Path, env: dict[str, str]) -> dict:
    log = logs / (step.name + ".log")
    row = {"name": step.name, "status": "failed", "log": str(log),
           "argv": step.argv, "timeout_s": step.timeout}
    opened = False
    start = time.monotonic()
    options = ({"creationflags": subprocess.CREATE_NEW_PROCESS_GROUP}
               if os.name == "nt" else {"start_new_session": True})
    try:
        with log.open("xb") as output:
            opened = True
            proc = subprocess.Popen(
                step.argv, cwd=root, env=env, stdin=subprocess.DEVNULL, stdout=output,
                stderr=subprocess.STDOUT, **options,
            )
            try:
                row["exit_code"] = proc.wait(timeout=step.timeout)
            except subprocess.TimeoutExpired:
                row["status"] = "timed_out"
                try:
                    row["cleanup"] = timeout_cleanup(proc)
                    row["exit_code"] = proc.wait(timeout=10)
                except (OSError, subprocess.TimeoutExpired) as exc:
                    row["cleanup"] = f"unverified: {type(exc).__name__}"
    except OSError as exc:
        row["detail"] = f"{step.argv[0]} launch/evidence error: {exc}"
    row["elapsed_s"] = round(time.monotonic() - start, 3)
    if opened:
        try:
            raw = log.read_text(encoding="utf-8", errors="replace")
        except OSError as exc:
            row["detail"] = f"cannot read new evidence log: {exc}"
            return row
        timings = [int(m or 0) * 60 + float(s) for m, s in CARGO_TIME.findall(raw)]
        if timings:
            row["cargo_reported_build_s"] = timings
        result = rust_results(raw)
        if result:
            row["libtest_reported_run_s"] = [r[3] for r in result]
            row["libtest_passed_failed_ignored"] = [[r[0], r[1], r[2]] for r in result]
        if row["status"] != "timed_out" and row.get("exit_code") == 0:
            try:
                row["evidence"] = step.verify(raw)
                row["status"] = "passed"
            except (Blocked, OSError, ValueError) as exc:
                row["detail"] = str(exc)
    if row["status"] == "failed" and "detail" not in row:
        row["detail"] = f"native step exited {row.get('exit_code')}"
    return row


def require_files(root: Path, *names: str) -> None:
    for name in names:
        path = root / name
        if path.is_symlink() or not path.is_file() or path.resolve() != path:
            raise Blocked(f"missing or redirected source entry: {name}")


def plan(suite: str, root: Path, logs: Path, python: str) -> tuple[list[Step], dict[str, str]]:
    scratch = logs / "scratch"
    scratch.mkdir()
    env = child_environment(scratch)
    if suite == "resume":
        require_files(root, RESUME, "Cargo.lock")
        return [Step("private-dbus", [python, "-B", RESUME], 360, resume_receipt)], env

    if suite == "decky":
        manifest = DECKY + "/Cargo.toml"
        require_files(root, manifest, DECKY + "/Cargo.lock", DECKY + "/test_check.py",
                      DECKY + "/check.py", "vendor/epaint/Cargo.toml")
        target_root = root / "target"
        if target_root.resolve() != target_root:
            raise Blocked("Decky driver's required source target directory is redirected")
        target_root.mkdir(exist_ok=True)
        target = Path(tempfile.mkdtemp(prefix="odin-decky-independent-", dir=target_root))
        env.update(ODIN3_DECKY_CHECK_TARGET_DIR=str(target), CARGO_TARGET_DIR=str(target),
                   HOST_CHECK_ROOT=str(root), CARGO_PROFILE_DEV_DEBUG="0")
        cargo = ["cargo", "--config", "patch.crates-io.epaint.path="
                 + json.dumps((root / "vendor/epaint").as_posix())]
        binary = target / ARM_TARGET / "debug" / "odin3-host-check"
        # --local-only runs real isolated touch/wire. The extra ARM host build
        # covers the separately compiled fixture that produced E0433 on M28LC.
        return [
            Step("python-contract", [python, "-I", "-B", DECKY + "/test_check.py"],
                 90, need_python_cases),
            Step("touch-wire", [python, "-I", "-B", DECKY + "/check.py", "--local-only"],
                 600, decky_wire_receipt),
            Step("arm-host-build", [*cargo, "build", "--offline", "--locked",
                 "--manifest-path", manifest, "--target", ARM_TARGET, "--bin", "odin3-host-check"],
                 600, lambda raw: build_receipt(binary, raw, windows=False)),
        ], env

    manifest = HEADLESS + "/Cargo.toml"
    require_files(root, manifest, HEADLESS + "/Cargo.lock")
    target = scratch / "headless-target"
    env["AURORA_HEADLESS_RENDER_ONLY"] = "1"
    common = ["--offline", "--locked", "--target", WIN_TARGET,
              "--manifest-path", manifest, "--target-dir", str(target)]
    binary = target / WIN_TARGET / "debug" / "aurora-steam-ui-headless.exe"
    batch = logs / "synthetic-scenes"
    diagnostic = logs / "controller-calibration-diagnostic.png"

    def calibration(log: str) -> dict:
        if RENDER.findall(log) != ["controller-calibration-diagnostic"]:
            raise Blocked("missing synthetic controller calibration render receipt")
        need_png(diagnostic)
        return {"synthetic_scene_count": 1, "diagnostic_scale": 1.5, "dimensions": [1920, 1080]}

    return [
        Step("headless-tests", ["cargo", "test", *common, "--", "--test-threads=1"], 600,
             lambda raw: need_rust_cases(raw, *HEADLESS_SCALE_CASES)),
        Step("headless-build", ["cargo", "build", *common, "--bin", "aurora-steam-ui-headless"],
             480, lambda raw: build_receipt(binary, raw, windows=True)),
        Step("headless-synthetic", [str(binary), "--all", str(batch)], 240,
             lambda raw: render_receipt(batch, raw), ("headless-build",)),
        Step("headless-calibration", [str(binary), "controller-calibration-diagnostic",
                                      str(diagnostic)], 90, calibration, ("headless-build",)),
    ], env


def execute_plan(steps: list[Step], root: Path, logs: Path, env: dict[str, str]) -> list[dict]:
    if not steps:
        raise Blocked("selected suite has no execution steps")
    results, by_name = [], {}
    for step in steps:
        failed = [name for name in step.needs if by_name.get(name) != "passed"]
        if failed:
            row = {"name": step.name, "status": "not_run", "blocked_by": failed}
        else:
            row = run_step(step, root, logs, env)
        by_name[step.name] = row["status"]
        results.append(row)
    return results


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--root", required=True, type=Path, help="absolute source checkout")
    parser.add_argument("--base", required=True, help="exact source comparison base")
    parser.add_argument("--head", required=True, help="exact checked-out source commit")
    parser.add_argument("--suite", required=True, choices=SUITES)
    parser.add_argument("--log-dir", type=Path, help="new absolute output directory (default: runner temp)")
    args = parser.parse_args(argv)
    system, machine = platform.system(), platform.machine()
    start = time.monotonic()
    report = {
        "schema": 1, "suite": args.suite, "base": args.base.lower(), "head": args.head.lower(),
        "platform": system, "machine": machine, "status": "blocked", "stages": [],
    }
    logs = None
    try:
        root = validate_source(args.root, args.base, args.head)
        logs = fresh_logs(root, args.suite, args.log_dir)
        report.update(root=str(root), log_dir=str(logs))
        selected = selected_suites(root, report["base"], report["head"])
        report["impacted_suites"] = selected
        if args.suite not in selected:
            report.update(status="unaffected", detail="not selected by the source diff")
        elif not platform_matches(args.suite, system, machine):
            report.update(status="not_applicable", detail="suite belongs to another native OS/arch")
        elif os.environ.get("CI") != "true" or os.environ.get("GITHUB_ACTIONS") != "true":
            raise Blocked("native Rust suite is GitHub CI only; no commands started")
        else:
            steps, env = plan(args.suite, root, logs, sys.executable)
            report["stages"] = execute_plan(steps, root, logs, env)
            report["status"] = (
                "passed" if all(step["status"] == "passed" for step in report["stages"]) else "failed"
            )
            if args.suite == "decky":
                report["scope"] = "synthetic touch/wire plus native full-host build; WebKit/device not run"
            if args.suite == "headless":
                report["scope"] = "synthetic rendering and scale regressions; no pixel parity claim"
    except (Blocked, OSError, ValueError, subprocess.SubprocessError) as exc:
        report.update(status="blocked", detail=str(exc))
    report["elapsed_s"] = round(time.monotonic() - start, 3)
    if logs is not None:
        try:
            with (logs / "result.json").open("x", encoding="utf-8") as f:
                json.dump(report, f, ensure_ascii=True, indent=2)
                f.write("\n")
        except OSError as exc:
            report.update(status="blocked", detail=f"cannot write suite result: {exc}")
    print(json.dumps(report, ensure_ascii=True))
    return {"passed": 0, "unaffected": 0, "not_applicable": 0, "failed": 1, "blocked": 2}[report["status"]]


if __name__ == "__main__":
    raise SystemExit(main())
