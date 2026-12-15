#!/usr/bin/env python3
"""Virtual-only extension to odin3-wayland-matrix. Use verified test artifacts only."""

import argparse
import json
import os
import re
import runpy
import subprocess
import sys
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path


HERE = Path(__file__).resolve().parent
RUNTIME = Path("/tmp/run")
AURORA = "/app/Aurora-Linux-aarch64"
LIMIT = 2_000_000
BIN = {"cosmic": "cosmic-comp", "niri": "niri", "weston": "weston",
       "labwc": "labwc", "wayfire": "wayfire"}
FORBID = {"Xwayland", "xwayland-satell", "steam", "steamhost", "steamwebhelper",
          "aurora-pad", "gamescope", "plasmashell", "kwin_wayland"}


class Failure(Exception):
    """Only fixed error labels, never log lines or filesystem paths."""


def require(condition, code):
    if not condition:
        raise Failure(code)


def parse(argv):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("root", type=Path)
    parser.add_argument("name", choices=tuple(BIN))
    parser.add_argument("test", choices=("ui", "present", "nested"))
    parser.add_argument("--hz", type=int, choices=(60, 120), default=60)
    args = parser.parse_args(argv)
    if (args.name in ("niri", "cosmic")) != (args.test == "nested"):
        parser.error("niri and cosmic require the nested test with private Weston")
    if args.test != "present" and args.hz != 60:
        parser.error("only present supports 120 Hz")
    return args


def regular(path):
    return not path.is_symlink() and path.is_file() and path.resolve() == path


def command(args, tools, probe):
    root = args.root.resolve(strict=True)
    packages = root / "fedora/usr"
    require(packages.is_dir() and packages.resolve() == packages, "missing_fedora_usr")
    binaries = [BIN[args.name]]
    if args.test == "nested":
        binaries.append("weston")
    for binary in binaries:
        path = packages / "bin" / binary
        require(regular(path) and os.access(path, os.X_OK), "missing_staged_" + binary)
    bindings = [(HERE / "odin3-virtual-candidates.py", "/candidate.py"),
                (tools / "odin3-wayland-matrix.py", "/matrix.py"),
                (tools / "odin3-wayland-probe.py", "/probe.py")]
    bindings += [(HERE / name, "/" + name) for name in
                 ("virtual_analysis.py", "timing.py", "stages.py")]
    if args.test == "present":
        bindings.append((root / "odin3-present", "/app/odin3-present"))
    else:
        for name in ("launch-aurora", "aurora", "libexec/odin3-shell-graphics"):
            bindings.append((root / "Aurora-Linux-aarch64" / name, AURORA + "/" + name))
    require(all(regular(src) for src, _ in bindings), "missing_or_linked_file")

    cmd = probe["isolation"]()
    cmd += ["--ro-bind", str(packages), "/app/fedora/usr"]
    for src, dest in bindings:
        cmd += ["--ro-bind", str(src), dest]
    env = {
        "HOME": "/tmp/home", "USER": "probe", "LC_ALL": "C.UTF-8",
        "XDG_CONFIG_HOME": "/tmp/home/.config", "XDG_CONFIG_DIRS": "/tmp/empty",
        "XDG_RUNTIME_DIR": "/tmp/run", "XDG_SESSION_TYPE": "wayland",
        "AURORA_ISOLATED_PROBE": "1", "DISABLE_LSFG_SGSR": "1",
        "LP_NUM_THREADS": "2", "QT_QPA_PLATFORM": "wayland",
        "PATH": "/app/fedora/usr/bin:/usr/bin:/bin",
        "LD_LIBRARY_PATH": "/app/fedora/usr/lib64:/app/fedora/usr/lib64/weston",
        "VK_DRIVER_FILES": "/usr/share/vulkan/icd.d/freedreno_icd.aarch64.json",
    }
    for key, value in env.items():
        cmd += ["--setenv", key, value]
    init = """set -eu
umask 077
mkdir -p /tmp/run /tmp/home/.config /tmp/empty /tmp/work /var/tmp /var/lib/dbus
dbus-uuidgen --ensure=/etc/machine-id
echo "probe:x:$(id -u):$(id -g)::/tmp/home:/bin/sh" > /etc/passwd
echo "probe:x:$(id -g):" > /etc/group
cd /tmp/work
exec /usr/bin/dbus-run-session -- /usr/bin/python3 -I -B /candidate.py "$@"
"""
    return cmd + ["/bin/sh", "-c", init, "candidate", "/app", args.name,
                  args.test, "--hz", str(args.hz)]


def resolve_tools(here: Path) -> Path:
    """Locate the trusted pair together, before executing either script."""
    names = ("odin3-wayland-probe.py", "odin3-wayland-matrix.py")
    try:
        require(here.is_dir() and here.resolve() == here, "invalid_script_directory")
        for name in names:
            try:
                (here / name).lstat()
            except FileNotFoundError:
                continue
            # Never mix a partial or linked flat layout with the repository pair.
            tools = here
            break
        else:
            require(here.name == "odin3-virtual-candidates", "missing_matrix_tools")
            tools = here.parent
        require(all(regular(tools / name) for name in names), "invalid_matrix_tools")
        return tools
    except (OSError, RuntimeError) as exc:
        raise Failure("invalid_matrix_tools") from exc


def outer(args):
    tools = resolve_tools(HERE)
    probe = runpy.run_path(str(tools / "odin3-wayland-probe.py"))
    completed = subprocess.run(
        command(args, tools, probe), timeout=42, check=False, close_fds=True,
        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        env={"PATH": "/usr/bin:/bin", "LC_ALL": "C.UTF-8"},
    )
    require(completed.returncode in (0, 1, 2) and completed.stdout, "sandbox_failed")
    record = json.loads(completed.stdout)
    require(record.get("name") == args.name and record.get("scope") == "virtual"
            and record.get("test") == args.test, "unexpected_sandbox_output")
    print(json.dumps(record, ensure_ascii=False, separators=(",", ":")))
    return completed.returncode


def prepare(matrix, name, hz):
    # Reuse the released, plugin-free Wayfire configuration and Weston module map.
    if name == "labwc":
        _, env = matrix["prepare"]("cage", hz)  # same wlroots headless GLES2 setup
        config = Path("/tmp/home/.config/labwc")
        config.mkdir(mode=0o700)
        for item in ("autostart", "environment", "shutdown"):
            (config / item).write_text("")
        cmd = ["labwc", "-C", config.as_posix()]
    else:
        cmd, env = matrix["prepare"](name, hz)
    if name == "niri":
        Path("/tmp/empty.kdl").write_text("prefer-no-csd\n")
        cmd = ["niri", "-c", "/tmp/empty.kdl"]
    if name == "cosmic":
        env["COSMIC_BACKEND"] = "winit"
    cmd[0] = "/app/fedora/usr/bin/" + BIN[name]
    return cmd, env


def stats(pid):
    proc = Path("/proc", str(pid))
    try:
        ticks = (proc / "stat").read_text().rsplit(") ", 1)[1].split()
        cpu = (int(ticks[11]) + int(ticks[12])) / os.sysconf("SC_CLK_TCK")
    except (OSError, IndexError, ValueError):
        cpu = None
    try:
        rss = (proc / "smaps_rollup").read_text()
        pss = int(re.search(r"^Pss:\s+(\d+)", rss, re.M)[1])
    except (OSError, TypeError, ValueError):
        pss = None
    return cpu, pss


def tool(cmd, env):
    return subprocess.run(cmd, capture_output=True, text=True, errors="replace",
                          env=env, check=False, timeout=3)


def info(env):
    value = tool(["wayland-info"], env)
    require(value.returncode == 0, "wayland_info_failed")
    return value.stdout


def wait_socket(proc, env):
    deadline = time.monotonic() + 4
    while proc.poll() is None and time.monotonic() < deadline:
        sockets = [s.name for s in RUNTIME.glob("wayland-*")
                   if s.name != env.get("WAYLAND_DISPLAY") and s.is_socket()]
        if sockets:
            require(len(sockets) == 1, "ambiguous_socket")
            client = dict(env, WAYLAND_DISPLAY=sockets[0])
            return client, info(client)
        time.sleep(0.04)
    raise Failure("server_not_ready")


def select_mode(env, cap, hz, result, analysis):
    result["initial"] = analysis.inspect_mode(cap)
    try:
        listing = tool(["wlr-randr", "--json"], env)
    except FileNotFoundError:
        result["randr"] = "unavailable"
        return cap
    if listing.returncode:
        result["randr"] = "unsupported"
        return cap
    outputs = json.loads(listing.stdout)
    require(len(outputs) == 1 and outputs[0]["name"] == "HEADLESS-1", "unexpected_wlr_output")
    configured = tool(["wlr-randr", "--output", "HEADLESS-1", "--custom-mode",
                       f"1920x1080@{hz}Hz"], env)
    result["randr"] = "applied" if not configured.returncode else "rejected"
    return info(env)


def prefix(file):
    return os.pread(file.fileno(), LIMIT, 0)


class Trial:
    def __init__(self, args, probe, matrix, analysis, files):
        self.args = args
        self.probe = probe
        self.matrix = matrix
        self.analysis = analysis
        self.files = files
        self.logs = {}
        self.ends = {}
        self.procs = {}
        self.blocked = set()
        self.started = time.monotonic()
        self.stage = "startup"
        self.out = dict(workload_completed=False, scope="virtual", physical=None, name=args.name, test=args.test,
                        requested_hz=args.hz, lab="stock", status="failed",
                        stages={}, exits={}, errors=[], boundaries_ms={})

    def spawn(self, label, cmd, env):
        log = self.files.enter_context(tempfile.TemporaryFile())
        self.logs[label] = log
        self.ends[label] = []
        proc = subprocess.Popen(cmd, env=env, stdout=log, stderr=subprocess.STDOUT)
        self.procs[label] = proc
        return proc

    def cut(self, label):
        self.out["boundaries_ms"][label] = round((time.monotonic() - self.started) * 1000, 2)
        for role, log in self.logs.items():
            if self.ends[role] and self.ends[role][-1][0] == role + "_stop":
                continue
            self.ends[role].append((label, os.fstat(log.fileno()).st_size))
        self.blocked.update(FORBID.intersection(self.probe["processes"]().values()))

    def server(self, name, role, parent=None):
        self.stage = role + "_startup"
        cmd, env = prepare(self.matrix, name, self.args.hz)
        if parent:
            env.update(WAYLAND_DISPLAY=parent["WAYLAND_DISPLAY"],
                       LANG="en_US.UTF-8", LC_ALL="en_US.UTF-8")
        server = self.spawn(role, cmd, env)
        client, cap = wait_socket(server, env)
        if name in ("wayfire", "labwc"):
            cap = select_mode(client, cap, self.args.hz, self.out, self.analysis)
        mode = self.analysis.inspect_mode(cap)
        self.out[role + "_mode"] = mode
        self.out[role + "_flags"] = "".join(self.matrix["flags"](cap))
        if not parent:
            require(self.analysis.matches(mode, self.args.hz), "active_mode_mismatch")
        self.cut(self.stage)
        return server, client

    def ui(self, server, env):
        self.stage = "ui_startup"
        env.update(AURORA_KWIN_SESSION="probe", WAYLAND_DEBUG="client")
        start = time.monotonic()
        app = self.spawn("aurora", [AURORA + "/launch-aurora"], env)
        while app.poll() is None and server.poll() is None and time.monotonic() - start < 5:
            time.sleep(0.02)
            trace = prefix(self.logs["aurora"]).decode(errors="replace")
            m = self.probe["metrics"](trace)
            if (m["native"] and m["full_size_dmabuf"] and m["full_size_frame_callbacks"] >= 2
                    and self.analysis.dma_callbacks(trace) >= 2):
                break
        else:
            raise Failure("full_size_callbacks_missing")
        self.out.update(ready_ui_ms=round((time.monotonic() - start) * 1000, 1),
                        native=m["native"], dma=m["full_size_dmabuf"],
                        startup_callbacks=m["full_size_frame_callbacks"])
        self.cut(self.stage)
        self.stage = "ui_steady"
        time.sleep(1.65 if self.args.test == "nested" else 0.65)
        self.cut(self.stage)
        trace = prefix(self.logs["aurora"]).decode(errors="replace")
        m = self.probe["metrics"](trace)
        self.out.update(full_size_callbacks=m["full_size_frame_callbacks"],
                        dma_callbacks=self.analysis.dma_callbacks(trace),
                        app_gpu=self.matrix["gpu"](app.pid), pss_kib=stats(server.pid)[1])
        require(app.poll() is None and self.out["app_gpu"], "app_exit_or_no_render_fd")
        require(self.out["dma_callbacks"] >= 2, "dma_surface_lost")

    def present(self, server, env):
        self.stage = "present"
        hz = self.args.hz
        time.sleep(0.45)
        start = time.monotonic()
        cpu, _ = stats(server.pid)
        raw = subprocess.run(["/app/odin3-present", str(hz), str(hz * 3), str(hz // 2)],
                             capture_output=True, env=env, timeout=20, check=False)
        elapsed = time.monotonic() - start
        cpu2, pss = stats(server.pid)
        self.out.update(elapsed=round(elapsed, 3), pss=pss,
                        cpu=None if elapsed <= 0 or None in (cpu, cpu2) or cpu2 < cpu
                        else round(100 * (cpu2 - cpu) / elapsed, 2))
        self.out["probe_log"] = self.analysis.summarize_stage(raw.stderr[:LIMIT].decode(errors="replace"))
        if len(raw.stderr) > LIMIT:
            self.out["probe_log"]["truncated"] = True
        if raw.returncode:
            reason = re.search(rb'"error":"([a-z0-9_]+)"', raw.stdout)
            if reason and reason[1] in {
                b"missing_wp_presentation", b"unsupported_clock", b"missing_xdg_shell_or_compositor",
                b"fullscreen_1920x1080_not_granted", b"fullscreen_or_size_changed",
                b"compositor_closed_window", b"feedback_timeout", b"no_presented_frames",
                b"xdg_configure_timeout", b"egl_missing_rgba8888", b"watchdog_timeout",
            }:
                self.out["probe_error"] = reason[1].decode("ascii")
            self.out["probe_failure"] = self.analysis.summarize_stage(
                raw.stdout[:LIMIT].decode(errors="replace"))
            raise Failure("probe_failed")
        self.out.update(self.analysis.present_summary(json.loads(raw.stdout), hz))
        self.cut(self.stage)
        self.stage = "post_check"
        mode = self.analysis.inspect_mode(info(env))
        self.out["final_mode"] = mode
        require(self.analysis.matches(mode, hz), "mode_changed")
        require(self.out["feedback_clock"] != "mismatch", "feedback_clock_mismatch")
        require(not self.out["nonpositive"], "invalid_presentation_clock")
        require(not self.out["negative_delay"], "invalid_presentation_delay")
        self.cut(self.stage)

    def measure(self):
        if self.args.test == "nested":
            host, outer = self.server("weston", "host")
            server, env = self.server(self.args.name, "inner", outer)
        else:
            server, env = self.server(self.args.name, "server")
        self.out.update(ready_ms=round((time.monotonic() - self.started) * 1000, 1),
                        flags=self.out.get("server_flags", self.out.get("inner_flags")))
        if self.args.test == "present":
            self.present(server, env)
        else:
            self.ui(server, env)
        self.out["gpu"] = self.matrix["gpu"](server.pid)
        if self.args.test == "nested":
            self.out["host_gpu"] = self.matrix["gpu"](host.pid)
            require(host.poll() is None and self.out["host_gpu"], "host_exit_or_no_render_fd")
        require(server.poll() is None and self.out["gpu"], "server_exit_or_no_render_fd")

    def finish(self):
        for role, proc in reversed(self.procs.items()):
            already_dead = proc.poll() is not None
            if not already_dead:
                proc.terminate()
                try:
                    proc.wait(2)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(1)
                    self.out["errors"].append(role + "_kill_required")
            if already_dead or proc.returncode not in (0, -15):
                self.out["errors"].append(role + "_unexpected_exit")
            self.out["exits"][role] = proc.returncode
            if role == "aurora":
                time.sleep(0.2)  # catch window destruction before stopping its compositor
            self.cut(role + "_stop")
        self.out.update(stopped=all(p.poll() is not None for p in self.procs.values()),
                        unexpected=sorted(self.blocked))
        if self.blocked:
            self.out["errors"].append("unexpected_process")
        for role, log in self.logs.items():
            size = os.fstat(log.fileno()).st_size
            self.out["stages"][role] = self.analysis.segment(
                prefix(log), self.ends[role], truncated=size > LIMIT)
        summaries = [s for phases in self.out["stages"].values() for s in phases.values()]
        if "probe_log" in self.out:
            summaries.append(self.out["probe_log"])
        if any(s["truncated"] for s in summaries):
            self.out["errors"].append("truncated_logs")
        if any(s["signals"].get("software_renderer") for s in summaries):
            self.out["errors"].append("software_renderer_seen")
        if self.out["errors"]:
            return 1
        if any(s["errors"] or s["signals"].get("error_level") for s in summaries):
            self.out["status"] = "review"
            return 2
        self.out["status"] = "ok"
        return 0

    def run(self):
        try:
            self.measure()
            self.out["workload_completed"] = True
        except (Failure, OSError, ValueError, KeyError, TypeError, subprocess.TimeoutExpired) as exc:
            self.out["errors"].append(str(exc) if isinstance(exc, Failure) else type(exc).__name__)
            self.out["failed_at"] = self.stage
            self.cut(self.stage + "_failure")
        finally:
            code = self.finish()
        if code and "ready_ui_ms" in self.out:
            self.out["diagnostic_ui_ms"] = self.out.pop("ready_ui_ms")
        print(json.dumps(self.out, separators=(",", ":")))
        return code


def inside(args):
    probe = runpy.run_path("/probe.py")
    probe["check_isolation"]()
    require(args.root == Path("/app") and os.getenv("XDG_RUNTIME_DIR") == "/tmp/run"
            and os.getenv("XDG_CONFIG_HOME") == "/tmp/home/.config"
            and sorted(p.name for p in Path("/dev/dri").iterdir()) == ["renderD128"]
            and not any(os.getenv(k) for k in ("WAYLAND_SOCKET", "AURORA_ALLOW_PHYSICAL_PROBE",
                                                "AURORA_PROBE_PRE_ROTATE", "AURORA_PROBE_HOLD"))
            and not list(RUNTIME.glob("wayland-*")), "invalid_virtual_environment")
    sys.path.insert(0, "/")  # -I skips both the script directory and all user site directories
    import virtual_analysis

    matrix = runpy.run_path("/matrix.py")
    with ExitStack() as files:
        return Trial(args, probe, matrix, virtual_analysis, files).run()


if __name__ == "__main__":
    options = parse(sys.argv[1:])
    try:
        sys.exit(inside(options) if Path(__file__) == Path("/candidate.py") else outer(options))
    except (Failure, OSError, ValueError, subprocess.TimeoutExpired) as exc:
        print(json.dumps(dict(scope="virtual", status="failed", name=options.name,
                              test=options.test, requested_hz=options.hz,
                              errors=[str(exc) if isinstance(exc, Failure) else type(exc).__name__])))
        sys.exit(1)
