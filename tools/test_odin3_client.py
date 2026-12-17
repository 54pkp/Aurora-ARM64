"""Exercise the real bundle entry using only inert synthetic headers."""
import contextlib
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import runpy
import struct
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("odin3_client", HERE/"odin3_client.py")
client = importlib.util.module_from_spec(spec)
spec.loader.exec_module(client)

def sha(data):
    return hashlib.sha256(data).hexdigest()

def header(bits):
    buf = bytearray(400)
    buf[:2] = b"MZ"
    struct.pack_into("<I", buf, 60, 64)
    struct.pack_into("<4sHH12xHHH", buf, 64, b"PE\0\0", 332 if bits == 32 else 34404,
                     1, 224 if bits == 32 else 240, 0x2002, 267 if bits == 32 else 523)
    return bytes(buf)


def elf_so(machine, kind=3, tag=b""):
    hdr = struct.pack(
        "<16sHHIQQQIHHHHHH",
        b"\x7fELF\x02\x01\x01",
        kind,
        machine,
        1,
        0,
        64,
        0,
        0,
        64,
        56,
        1,
        0,
        0,
        0,
    )
    return hdr + bytes(56) + tag

class Bundle(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.out = self.root/"bundle.tar.gz"
        self.inputs = []
        for bits, name in zip((32, 64), client.NAMES):
            (self.root/name).write_bytes(header(bits))
        self.build = dict(schema="aurora.steamclient.build.v1", crate="crates/steamclient",
                          revision="a"*40, standalone=True,
                          targets={"steamclient32.dll": "i686-pc-windows-msvc",
                                   "steamclient64.dll": "x86_64-pc-windows-msvc"})
        self.accept = dict(schema="aurora.steamclient.acceptance.v1", host_sha256=sha(b"host"),
                           offline=dict.fromkeys(client.NAMES, "passed"))
        self.component("aurora", "Aurora-Linux-aarch64",
                       "aurora launch-aurora aurora-html-helper libexec/ libexec/aurora-html-helper "
                       "start-aurora-sway start-aurora-wayland LICENSE PINYIN-NOTICE.txt libexec/decky/ "
                       "libexec/decky/start-host libexec/decky/bridge.py libexec/decky/host.js libexec/decky/NOTICE")
        self.component("sway", "Sway-Odin3-aarch64", "sway swaymsg LICENSE")
        self.component("webkit", "Aurora", "webkit/ webkit/usr/ webkit/usr/libexec/ "
                       "webkit/usr/libexec/webkit2gtk-4.1/ webkit/usr/libexec/webkit2gtk-4.1/WebKitWebProcess")

        self.records()

    def records(self):
        def write(name, obj):
            data = json.dumps(obj).encode()
            (self.root/name).write_bytes(data)
            return sha(data)
        self.build["files"] = {n:sha((self.root/n).read_bytes()) for n in client.NAMES}
        build = write("build.json", self.build)
        self.accept.update(build_sha256=build, files=self.build["files"])
        self.host = dict(schema="aurora.steamclient.host.v1", revision=self.build["revision"],
                         build_sha256=build, files=self.build["files"], host_sha256=sha(b"host"),
                         aurora_sha256=self.inputs[2])
        self.pins = [str(self.root), build, write("acceptance.json", self.accept),
                     write("host.json", self.host)]

    def component(self, key, prefix, members, extra_files=None):
        path = self.root/(key+".tgz")
        with tarfile.open(path, "w:gz") as out:
            for rel in [""]+members.split():
                item = tarfile.TarInfo(prefix+"/"+rel)
                item.mode = 0o644 if rel.endswith(("bridge.py","host.js","NOTICE")) else 0o755
                if not rel or rel.endswith("/"):
                    item.type = tarfile.DIRTYPE
                    out.addfile(item)
                else:
                    item.size = 4
                    out.addfile(item, io.BytesIO(b"host"))
            for rel, (mode, payload) in (extra_files or {}).items():
                item = tarfile.TarInfo(prefix+"/"+rel)
                item.mode = mode
                item.size = len(payload)
                out.addfile(item, io.BytesIO(payload))
        self.inputs.extend(["--"+key, str(path), sha(path.read_bytes())])

    def invoke(self, opt=True, extra_args=()):
        argv = [str(HERE/"odin3-bundle.py"), *self.inputs, *extra_args]
        if opt:
            argv += ["--client-evidence", *self.pins]
        with patch.object(sys, "argv", [*argv, str(self.out)]), contextlib.redirect_stdout(io.StringIO()):
            runpy.run_path(argv[0], run_name="__main__")
        self.assertEqual(sha(self.out.read_bytes()), (self.root/"bundle.tar.gz.sha256").read_text().split()[0])
        with tarfile.open(self.out) as tar:
            return {x.name:sha(tar.extractfile(x).read()) for x in tar if x.name.endswith(".dll")}

    def reject(self, error=ValueError):
        with self.assertRaises(error):
            self.invoke()
        self.assertFalse(self.out.exists() or (self.root/"bundle.tar.gz.sha256").exists())

    def test_opt_in(self):
        self.assertEqual(self.invoke(), {"Aurora/"+k:v for k,v in self.build["files"].items()})

    def test_disabled(self):
        self.assertEqual(self.invoke(False), {})

    def test_ci_guest_pair_admitted_by_default_and_opt_out(self):
        ci_guests = {
            "steamclient32.dll": (0o644, header(32) + b"ci32"),
            "steamclient64.dll": (0o644, header(64) + b"ci64"),
        }
        self.inputs = self.inputs[3:]
        self.component(
            "aurora", "Aurora-Linux-aarch64",
            "aurora launch-aurora aurora-html-helper libexec/ libexec/aurora-html-helper "
            "start-aurora-sway start-aurora-wayland LICENSE PINYIN-NOTICE.txt libexec/decky/ "
            "libexec/decky/start-host libexec/decky/bridge.py libexec/decky/host.js libexec/decky/NOTICE",
            extra_files=ci_guests,
        )
        # Standard Odin 3 bundle admits PE-validated CI guest DLLs without --client-evidence.
        admitted = self.invoke(False)
        self.assertEqual(
            admitted,
            {
                "Aurora/steamclient32.dll": sha(ci_guests["steamclient32.dll"][1]),
                "Aurora/steamclient64.dll": sha(ci_guests["steamclient64.dll"][1]),
            },
        )
        # Explicit --no-ci-guests opt-out strips CI guest DLLs cleanly.
        self.out.unlink()
        (self.root/"bundle.tar.gz.sha256").unlink()
        self.assertEqual(self.invoke(False, extra_args=("--no-ci-guests",)), {})
        # Explicit --client-evidence overrides CI guest DLLs without path conflict.
        self.out.unlink()
        (self.root/"bundle.tar.gz.sha256").unlink()
        self.inputs = self.inputs[-3:] + self.inputs[:-3]
        self.records()
        self.assertEqual(self.invoke(True), {"Aurora/"+k:v for k,v in self.build["files"].items()})
        # Combining --no-ci-guests with --client-evidence is rejected.
        self.out.unlink()
        (self.root/"bundle.tar.gz.sha256").unlink()
        with self.assertRaisesRegex(ValueError, "cannot combine --no-ci-guests"):
            self.invoke(True, extra_args=("--no-ci-guests",))

    def test_legacy_client_mix(self):
        self.inputs.append("--legacy-no-decky")
        with self.assertRaisesRegex(ValueError, "client requires a current bundle"):
            self.invoke()
        self.assertFalse(self.out.exists())

    def test_dll_in_base_component(self):
        for rel in ("webkit/LICENSE.dll", "webkit/other.DLl/NOTICE"):
            with self.subTest(path=rel):
                self.inputs = self.inputs[:6]
                self.component("webkit", "Aurora", "webkit/ " + rel)
                for opted_in in (False, True):
                    with self.assertRaisesRegex(ValueError, "unexpected client component"):
                        self.invoke(opted_in)
                    self.assertFalse(self.out.exists())

    def test_missing_records(self):
        for name in ("build.json", "acceptance.json", "host.json", *client.NAMES):
            (self.root/name).rename(self.root/"hidden")
            self.reject(FileNotFoundError)
            (self.root/"hidden").rename(self.root/name)

    def test_wrong_proof(self):
        for i in (1, 2, 3):
            self.pins[i] = "0"*64
            self.reject()
            self.records()
        self.build["standalone"] = False
        self.records()
        self.reject()

    def test_only_a_matching_msvc_pair_is_admitted(self):
        m32, m64 = "i686-pc-windows-msvc", "x86_64-pc-windows-msvc"
        g32, g64 = "i686-pc-windows-gnu", "x86_64-pc-windows-gnu"
        client.admission(self.pins, self.inputs[2])
        for x86, x64 in ((g32, g64), (g32, m64), (m32, g64), (m64, m32), (m32, m32), (m64, m64)):
            with self.subTest(x86=x86, x64=x64):
                self.build["targets"] = {"steamclient32.dll": x86, "steamclient64.dll": x64}
                self.records()  # Re-pin all three records so only the target pair differs.
                with self.assertRaisesRegex(ValueError, "client targets must be"):
                    client.admission(self.pins, self.inputs[2])

    def test_manual_receipt(self):
        env = dict(GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_REF="refs/heads/codex/linux-arm64",
                   GITHUB_SHA=self.build["revision"], CLIENT_BUILD=self.pins[1],
                   AURORA_ODIN_GUEST32_SHA256=self.build["files"][client.NAMES[0]],
                   AURORA_ODIN_GUEST64_SHA256=self.build["files"][client.NAMES[1]])
        dist = self.root/"dist"
        (dist/"Aurora-Linux-aarch64").mkdir(parents=True)
        (dist/"Aurora-Linux-aarch64"/"aurora").write_bytes(b"host")
        (dist/"Aurora-Linux-aarch64.tar.gz").write_bytes(Path(self.inputs[1]).read_bytes())
        client.write_host(env, dist)
        self.assertEqual(json.loads((dist/"host.json").read_bytes()), self.host)
        for key in env:
            with self.subTest(key=key), self.assertRaises(ValueError):
                client.host_inputs(dict(env, **{key: ""}))
        for other in (dict(GITHUB_EVENT_NAME="push"), dict(GITHUB_REF="refs/heads/main"),
                      dict(AURORA_ODIN_GUEST32_SHA256=env["AURORA_ODIN_GUEST64_SHA256"])):
            with self.assertRaises(ValueError):
                client.host_inputs(dict(env, **other))

    def test_other_host_build_is_not_the_same_release(self):
        for key, value in (("revision", "c"*40), ("files", dict.fromkeys(client.NAMES, "0"*64)),
                           ("host_sha256", "0"*64), ("aurora_sha256", "0"*64), ("build_sha256", "0"*64)):
            with self.subTest(key=key):
                data = json.dumps(dict(self.host, **{key:value})).encode()
                (self.root/"host.json").write_bytes(data)
                self.pins[3] = sha(data)
                self.reject()

    def test_failed_acceptance(self):
        self.accept["offline"][client.NAMES[0]] = "failed"
        self.records()
        self.reject()

    def test_mismatched_host_retry(self):
        self.accept["host_sha256"] = "0"*64
        self.records()
        self.reject()
        self.accept["host_sha256"] = sha(b"host")
        self.records()
        self.assertEqual(len(self.invoke()), 2)

    def test_malformed_even_if_pinned(self):
        f = self.root/client.NAMES[0]
        f.write_bytes(header(32)+b"x")
        self.reject()
        for index in (0, 64, 68, 87, 88):
            data = bytearray(header(32))
            data[index] ^= 0x20
            f.write_bytes(data)
            self.records()
            self.reject()
        f.write_bytes(header(64)+b"x")
        self.records()
        self.reject()

    def test_linux_guest_elf_validation_and_bundle_preservation(self):
        arm_so = elf_so(183, tag=b"arm")
        x64_so = elf_so(62, tag=b"x64")
        client.validate_linux_elf(arm_so, 183)
        client.validate_linux_elf(x64_so, 62)
        for bad, arch in (
            (arm_so, 62),
            (x64_so, 183),
            (elf_so(183, kind=2), 183),
            (arm_so[:64], 183),
            (b"not-an-elf" * 16, 62),
        ):
            with self.assertRaises(ValueError):
                client.validate_linux_elf(bad, arch)

        linux_guests = {
            "libexec/steamclient/aarch64/steamclient.so": (0o755, arm_so),
            "libexec/steamclient/x86_64/steamclient.so": (0o755, x64_so),
        }
        self.inputs = self.inputs[3:]
        self.component(
            "aurora",
            "Aurora-Linux-aarch64",
            "aurora launch-aurora aurora-html-helper libexec/ libexec/aurora-html-helper "
            "start-aurora-sway start-aurora-wayland LICENSE PINYIN-NOTICE.txt libexec/decky/ "
            "libexec/decky/start-host libexec/decky/bridge.py libexec/decky/host.js libexec/decky/NOTICE "
            "libexec/steamclient/ libexec/steamclient/aarch64/ libexec/steamclient/x86_64/",
            extra_files=linux_guests,
        )
        aurora_tgz = self.inputs[-2]
        # --check-aurora validates the Linux guest ELF64 pair cleanly.
        with patch.object(sys, "argv", [str(HERE / "odin3-bundle.py"), "--check-aurora", aurora_tgz]):
            runpy.run_path(str(HERE / "odin3-bundle.py"), run_name="__main__")

        # Bundling preserves both Linux guest .so files even under --no-ci-guests and --client-evidence.
        self.invoke(False, extra_args=("--no-ci-guests",))
        with tarfile.open(self.out) as tar:
            linux_members = {
                m.name: sha(tar.extractfile(m).read())
                for m in tar
                if m.name.endswith("steamclient.so")
            }
        self.assertEqual(
            linux_members,
            {
                "Aurora/libexec/steamclient/aarch64/steamclient.so": sha(arm_so),
                "Aurora/libexec/steamclient/x86_64/steamclient.so": sha(x64_so),
            },
        )
        self.out.unlink()
        (self.root / "bundle.tar.gz.sha256").unlink()
        self.inputs = self.inputs[-3:] + self.inputs[:-3]
        self.records()
        dlls = self.invoke(True)
        self.assertEqual(dlls, {"Aurora/" + k: v for k, v in self.build["files"].items()})
        with tarfile.open(self.out) as tar:
            names = {m.name for m in tar}
        self.assertIn("Aurora/libexec/steamclient/aarch64/steamclient.so", names)
        self.assertIn("Aurora/libexec/steamclient/x86_64/steamclient.so", names)

        # Top-level steamclient.so and swapped-arch Linux guest .so remain rejected.
        self.out.unlink()
        (self.root / "bundle.tar.gz.sha256").unlink()
        bad_swapped = {
            "libexec/steamclient/aarch64/steamclient.so": (0o755, x64_so),
            "libexec/steamclient/x86_64/steamclient.so": (0o755, arm_so),
        }
        self.inputs = self.inputs[3:]
        self.component(
            "aurora",
            "Aurora-Linux-aarch64",
            "aurora launch-aurora aurora-html-helper libexec/ libexec/aurora-html-helper "
            "start-aurora-sway start-aurora-wayland LICENSE PINYIN-NOTICE.txt libexec/decky/ "
            "libexec/decky/start-host libexec/decky/bridge.py libexec/decky/host.js libexec/decky/NOTICE "
            "libexec/steamclient/ libexec/steamclient/aarch64/ libexec/steamclient/x86_64/",
            extra_files=bad_swapped,
        )
        with self.assertRaisesRegex(ValueError, "invalid Linux guest ELF"):
            self.invoke(False)

if __name__ == "__main__":
    unittest.main()
