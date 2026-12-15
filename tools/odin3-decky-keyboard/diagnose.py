#!/usr/bin/env python3
"""Report the first failing stage of an isolated, blank WebKitGTK view in CI.

Use exactly the package launcher and its private directories. This never opens
a Loader connection, reads plugin code, or prints a process's stderr.
"""
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile

STAGES = ("private", "nested", "gi-import", "gtk-version", "web-version", "gi", "gtk", "bus", "window", "session", "view",
          "present", "load", "finished", "closed")


def marker(name):
    print(name, flush=True)


def blank_view():
    if (os.environ.get("AURORA_DECKY_PRIVATE") != "1"
            or os.environ.get("HOME") != "/tmp/home"
            or os.environ.get("XDG_RUNTIME_DIR") != "/tmp/run"
            or os.environ.get("GDK_BACKEND") != "broadway" or os.geteuid() == 0):
        return 2
    simulated = sys.stdin.buffer.read(4) == b"tcg\n"
    marker("private")
    # WebKit launches subprocesses in a second namespace. Test the ability to
    # start one independently of Gtk. Never opt out of the WebKit sandbox.
    child = subprocess.run([
        "/usr/bin/bwrap", "--unshare-all", "--die-with-parent", "--new-session", "--clearenv",
        "--ro-bind", "/usr", "/usr", "--symlink", "usr/bin", "/bin",
        "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib64", "/lib64",
        "--ro-bind", "/etc", "/etc", "--proc", "/proc", "--dev", "/dev",
        "--tmpfs", "/tmp", "--chdir", "/tmp", "--", "/usr/bin/true",
    ], stdin=subprocess.DEVNULL, timeout=4, check=False)
    if child.returncode:
        return 3
    marker("nested")
    import gi
    marker("gi-import")
    gi.require_version("Gtk", "4.0")
    marker("gtk-version")
    gi.require_version("WebKit", "6.0")
    marker("web-version")
    from gi.repository import Gio, GLib, Gtk, WebKit
    marker("gi")
    Gtk.init()
    marker("gtk")
    bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    if not bus.get_unique_name():
        return 4
    marker("bus")
    window = Gtk.Window()
    marker("window")
    loop = GLib.MainLoop()
    session = WebKit.NetworkSession.new_ephemeral()
    marker("session")
    web = WebKit.WebView(network_session=session)
    marker("view")
    complete = False

    def changed(_view, event):
        nonlocal complete
        if event == WebKit.LoadEvent.FINISHED and not complete:
            complete = True
            marker("finished")
            loop.quit()

    def stop():
        loop.quit()
        return False

    window.set_default_size(480, 256)
    window.set_child(web)
    web.connect("load-changed", changed)
    window.present()
    marker("present")
    web.load_html("<!doctype html><title>Aurora</title><p>Ready</p>", "https://aurora.invalid/")
    marker("load")
    GLib.timeout_add_seconds(65 if simulated else 10, stop)
    if not complete:
        loop.run()
    window.destroy()
    if complete:
        marker("closed")
        return 0
    return 5


def result(status, output, errors, check):
    stages = []
    for line in output.splitlines():
        if len(stages) < len(STAGES) and line == STAGES[len(stages)].encode("ascii"):
            stages.append(STAGES[len(stages)])
    return {"test": "private-blank-view", "stages": stages, "code": status,
            "runtime_hints": check["diagnostic_tags"](errors[:32768]),
            "ok": status == 0 and tuple(stages) == STAGES}


def diagnose():
    check = runpy.run_path(str(Path(__file__).with_name("check.py")))
    if sys.argv[1:] == ["--self-test"]:
        good = b"\n".join(s.encode("ascii") for s in STAGES)
        assert result(0, good, b"", check)["ok"]
        assert not result(134, good, b"", check)["ok"]
        bad = result(0, b"private\nsecret\nclosed\n", b"bwrap: uid map secret", check)
        assert not bad["ok"] and bad["stages"] == ["private"] and "secret" not in json.dumps(bad)
        return 0
    simulated = sys.argv[2:] == ["--tcg"]
    if (sys.platform != "linux" or os.getuid() != os.geteuid() or os.getuid() == 0
            or len(sys.argv) != (3 if simulated else 2) or os.environ.get("GITHUB_ACTIONS") != "true"):
        return 2
    launcher, _ = check["package"](Path(sys.argv[1]).absolute(), None)
    with tempfile.TemporaryDirectory(prefix="blank-") as scratch:
        root = Path(scratch)
        shutil.copyfile(launcher, root / "start-host")
        (root / "start-host").chmod(0o700)
        shutil.copyfile(__file__, root / "bridge.py")
        (root / "host.js").write_bytes(b"")
        try:
            p = subprocess.run([str(root / "start-host")], cwd="/", capture_output=True,
                               input=b"tcg\n" if simulated else b"", timeout=155 if simulated else 22, check=False,
                               env={"LANG": "C.UTF-8", "PATH": "/usr/bin:/bin"})
            report = result(p.returncode, p.stdout, p.stderr, check)
        except subprocess.TimeoutExpired as exc:
            report = result("timeout", exc.output or b"", exc.stderr or b"", check)
    print(json.dumps(report, sort_keys=True))
    return 0 if report["ok"] else 1


if __name__ == "__main__":
    if __file__ == "/app/bridge.py":
        sys.exit(blank_view())
    sys.exit(diagnose())
