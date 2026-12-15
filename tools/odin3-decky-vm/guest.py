#!/usr/bin/python3
"""Run only packaged, synthetic tests. Never relay raw application output."""
import hashlib
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys

ROOT = Path("/opt/aurora")
HOST = ROOT / "packaged/libexec/decky"
ENV = {"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8", "HOME": "/home/test"}


def emit(name, data):
    print("AURORA-VM", name, json.dumps(data, separators=(",", ":"), sort_keys=True), flush=True)


def run(name, command, *, seconds, env=ENV, cwd=ROOT):
    print("AURORA-VM start-" + name, flush=True)
    try:
        return subprocess.run(command, env=env, cwd=cwd, stdin=subprocess.DEVNULL,
                              capture_output=True, check=False, timeout=seconds)
    except subprocess.TimeoutExpired:
        emit(name, {"ok": False, "failure": "timeout"})
    except OSError:
        emit(name, {"ok": False, "failure": "process-start"})


def report(name, proc, check):
    if proc is None:
        return None
    try:
        data = json.loads(proc.stdout)
        if type(data) is dict:
            return data
    except (ValueError, UnicodeError):
        pass
    emit(name, {"ok": False, "code": proc.returncode,
                "runtime_hints": check["diagnostic_tags"](proc.stderr[:32768])})
    return None


def main():
    if os.getuid() != 12121 or os.geteuid() != 12121 or Path.cwd() != ROOT:
        return 2
    keyboard = runpy.run_path("keyboard/check.py")
    host = runpy.run_path("host/check.py")
    digest = hashlib.sha256((HOST / "host.js").read_bytes()).hexdigest()
    binary = ROOT / "stage/odin3-host-check"
    if digest != (ROOT / "digest").read_text().strip():
        return 2
    keyboard["package"](HOST, digest)
    if any((ROOT / "stage/libexec/decky/real" / p.name).read_bytes() != p.read_bytes()
           for p in HOST.iterdir()):
        return 2
    emit("package", {"ok": True, "digest": digest})
    py = ["/usr/bin/python3", "-I", "-B"]
    basic = run("blank", [*py, "keyboard/diagnose.py", str(HOST), "--tcg"],
                seconds=200, env=dict(ENV, GITHUB_ACTIONS="true"))
    data = report("blank", basic, keyboard)
    if data is not None:
        emit("blank", {"ok": basic.returncode == 0 and data.get("ok") is True,
                       "code": data.get("code"), "stages": data.get("stages"),
                       "hints": data.get("runtime_hints")})
    keys = run("keyboard", [*py, "keyboard/check.py", "--host", str(HOST),
                            "--host-js-sha256", digest, "--tcg"], seconds=125)
    data = report("keyboard", keys, keyboard)
    if data is not None:
        result = {k: data[k] for k in ("commands", "messages", "frames", "error", "stage",
                  "runtime_hints", "renderer_status", "message_hint", "tcg", "protected_fields", "protected_requests") if k in data}
        result["ok"] = (keys.returncode == 0 and data.get("ok") is True
                        and data.get("webkit") == "passed" and data.get("host_js_sha256") == digest
                        and data.get("protected_fields") == 13 and data.get("protected_requests") == 0)
        emit("keyboard", result)
    gallery = run("gallery", [*py, "gallery/check.py", "--host", str(HOST),
                              "--host-js-sha256", digest, "--tcg"], seconds=145)
    data = report("gallery", gallery, keyboard)
    if data is not None:
        if (gallery.returncode == 0 and set(data) == {"ok", "steps", "frames", "disposed", "host_js_sha256"}
                and data["ok"] is True and data["disposed"] is True and data["host_js_sha256"] == digest
                and type(data["steps"]) is int and data["steps"] == 14
                and type(data["frames"]) is int and 14 <= data["frames"] <= 160):
            emit("gallery", data)
        else:
            step = data.get("step")
            emit("gallery", {"ok": False, "code": gallery.returncode,
                             "step": step if type(step) is int and 0 <= step <= 14 else -1})
    proc = run("loader", [str(binary), "--tcg"], seconds=515, cwd=binary.parent)
    if proc is not None:
        try:
            if proc.returncode:
                raise ValueError("test failed")
            cases = host["verify_result"](json.loads(proc.stdout))
            reviews = [int(n) for line in proc.stderr.splitlines() if line.startswith(b"first-review-ms=")
                       for n in [line[16:]] if 1 <= len(n) <= 7 and n.isdigit()]
            if len(reviews) != 5 or any(c["tcg"]["native_mount_budget_s"] != 12
                                        or c["tcg"]["mount_budget_s"] != 48 for c in cases):
                raise ValueError("missing emulation timing")
        except (ValueError, TypeError, KeyError, IndexError, AttributeError):
            emit("loader", {"ok": False, **host["failed_case"](proc)})
        else:
            emit("loader", {"ok": True, "cases": len(cases),
                            "first_review_ms": reviews, "mount_budget_s": 48, "native_mount_budget_s": 12,
                            "durations_ms": [c["elapsed_ms"] for c in cases],
                            "over_native": [c["tcg"]["over_native"] for c in cases],
                            "frame_over_native": cases[1]["frame"]["tcg"]["over_native"]})
    handoff = run("handoff", [*py, "gallery/check.py", "--host", str(HOST),
                             "--host-js-sha256", digest, "--handoff", "--tcg"], seconds=100)
    data = report("handoff", handoff, keyboard)
    if data is not None:
        if (handoff.returncode == 0 and set(data) == {"ok", "steps", "frames", "disposed", "host_js_sha256"}
                and data["ok"] is True and data["disposed"] is True and data["host_js_sha256"] == digest
                and type(data["steps"]) is int and data["steps"] == 7
                and type(data["frames"]) is int and 6 <= data["frames"] <= 160):
            emit("handoff", data)
        else:
            step = data.get("step")
            emit("handoff", {"ok": False, "code": handoff.returncode,
                             "step": step if type(step) is int and 0 <= step <= 7 else -1})
    return 0


if __name__ == "__main__":
    sys.exit(main())
