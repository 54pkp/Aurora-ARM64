#!/usr/bin/python3
"""Boot an offline ARM64 test image. Accept only ordered, complete results."""
import json
import os
from pathlib import Path
import re
import runpy
import subprocess
import sys

STEPS = ("init", "package", "start-blank", "blank", "start-keyboard",
         "keyboard", "start-gallery", "gallery", "start-loader", "loader",
         "start-handoff", "handoff", "complete")
PREFIX = b"AURORA-VM "


loader_wire = runpy.run_path(str(Path(__file__).with_name("guest.py")))["loader_wire"]


class Results:
    def __init__(self, expected):
        self.digest = expected
        self.index = 0
        self.success = True

    def accept(self, raw):
        if not raw.startswith(PREFIX):
            return
        if len(raw) > 2048 or self.index >= len(STEPS):
            raise ValueError("unexpected serial response")
        step, _, payload = raw[len(PREFIX):].strip().partition(b" ")
        name = STEPS[self.index]
        if step != name.encode("ascii"):
            raise ValueError("unexpected VM stage after " + str(self.index))
        if name in ("package", "blank", "keyboard", "gallery", "loader", "handoff"):
            data = json.loads(payload)
            if type(data) is not dict:
                raise ValueError("unexpected VM response")
            if name == "loader":
                data = loader_wire(data)
            ok = data.get("ok") is True
            if name == "package":
                ok &= data.get("digest") == self.digest
            if name in ("gallery", "handoff"):
                steps, minimum = (14, 14) if name == "gallery" else (7, 6)
                ok &= (set(data) == {"ok", "steps", "frames", "disposed", "host_js_sha256"}
                       and data["disposed"] is True and data["host_js_sha256"] == self.digest
                       and type(data["steps"]) is int and data["steps"] == steps
                       and type(data["frames"]) is int and minimum <= data["frames"] <= 160)
            if name == "loader":
                ok &= data.get("cases") == 5
            if name == "keyboard":
                ok &= (data.get("commands") == 43 and data.get("messages") == 31
                       and data.get("protected_requests") == 0 and data.get("protected_fields") == 13)
            self.success &= ok
            print(name, json.dumps(data, ensure_ascii=True, sort_keys=True), flush=True)
        elif payload:
            raise ValueError("unexpected VM data")
        else:
            print(name, flush=True)
        self.index += 1

    def finished(self):
        return self.index == len(STEPS)


def verify(root):
    digest = (root / "payload/opt/aurora/digest").read_text().strip()
    if not re.fullmatch("[0-9a-f]{64}", digest):
        raise ValueError("missing package digest")
    return boot(root, Results(digest))


def boot(root, results):
    if os.geteuid() == 0 or os.uname().machine != "aarch64":
        raise ValueError("requires an unprivileged ARM64 worker")
    kvm = os.access("/dev/kvm", os.R_OK | os.W_OK)
    print("ARM64 guest acceleration", "KVM" if kvm else "TCG", flush=True)
    cmd = ["/usr/bin/qemu-system-aarch64", "-nodefaults", "-no-user-config", "-no-reboot",
           "-machine", "virt,gic-version=3", "-accel", "kvm" if kvm else "tcg,thread=multi,tb-size=256",
           "-cpu", "host" if kvm else "cortex-a72", "-smp", "3", "-m", "5120",
           "-nic", "none", "-display", "none", "-monitor", "none", "-serial", "stdio",
           "-kernel", "Image", "-initrd", "root.cpio",
           "-append", "console=ttyAMA0 rdinit=/init panic=1 quiet"]
    with subprocess.Popen(cmd, cwd=root, env={"PATH": "/usr/bin:/bin", "LANG": "C"},
                          stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT) as proc:
        try:
            while chunk := proc.stdout.readline(4096):
                if not chunk.startswith(PREFIX):
                    for phrase in (b"Kernel panic", b"Failed to execute /init", b"Initramfs unpacking failed",
                                   b"unable to load kernel", b"could not load kernel", b"out of memory",
                                   b"not enough space", b"invalid magic", b"No working init found"):
                        if phrase.lower() in chunk.lower():
                            raise ValueError("guest error: " + phrase.decode())
                    continue
                results.accept(chunk)
                if results.finished():
                    return 0 if results.success else 1
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(6)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
    raise ValueError("guest exited before stage " + str(results.index + 1))


if __name__ == "__main__":
    try:
        sys.exit(verify(Path(sys.argv[1])))
    except (OSError, ValueError, IndexError) as error:
        print("VM did not complete", str(error)[:100])
        sys.exit(1)
