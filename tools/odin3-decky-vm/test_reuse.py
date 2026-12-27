"""Synthetic, inert archives only. No cargo, npm, VM or external packages."""
import io
import os
from pathlib import Path
import runpy
import tarfile
import tempfile
import unittest

reuse = runpy.run_path(str(Path(__file__).with_name("reuse.py")))
prepare, sha = reuse["prepare"], reuse["sha"]
BIN, ROOT, PREFIX, REAL = (reuse[k] for k in ("BIN", "ROOT", "PREFIX", "REAL"))


def pack(path, entries, fixture):
    with tarfile.open(path, "w:gz", format=tarfile.USTAR_FORMAT if fixture else tarfile.GNU_FORMAT) as tar:
        for name, data, mode, kind in entries:
            item = tarfile.TarInfo(name)
            item.type, item.mode, item.size = kind, mode, len(data)
            if kind in (b"1", b"2"):
                item.linkname = "outside"
            tar.addfile(item, io.BytesIO(data))
    path.with_name(path.name + ".sha256").write_bytes((sha(path.read_bytes()) + "  " + path.name + "\n").encode())


class Reuse(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name)
        self.app = self.home / (ROOT + ".tar.gz")
        self.check = self.home / (BIN + ".tar.gz")
        self.out = self.home / "out"
        assets = {"start-host": b"--unshare-all --clearenv --die-with-parent", "bridge.py": b"bridge",
                  "host.js": b"AuroraDecky keyboard", "NOTICE": b"react notice"}
        wrapper = b"observer"
        for name, data in (("packaging/odin3/decky/start-host", assets["start-host"]),
                           ("packaging/odin3/decky/bridge.py", assets["bridge.py"]),
                           ("tools/odin3-decky-host-check/start-host", wrapper)):
            path = self.home / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
        self.product = []
        for key, mode in reuse["PRODUCT"].items():
            folder = key.endswith("/")
            data = assets[key[len(PREFIX):]] if not folder and key.startswith(PREFIX) else b"unused"
            self.product.append((key, b"" if folder else data, mode if isinstance(mode, int) else 0o755,
                                 b"5" if folder else b"0"))
        pack(self.app, self.product, False)
        self.files = {BIN: b"\x7fELF\x02\x01" + bytes(12) + b"\xb7\0" + wrapper + b"".join(assets.values()),
                      "libexec/decky/start-host": wrapper,
                      **{REAL + name: data for name, data in assets.items()}}
        self.fixture()

    def fixture(self, bad_manifest=False, extra=()):
        sums = b"wrong" if bad_manifest else "".join(
            sha(data) + "  " + key + "\n" for key, data in self.files.items()).encode()
        rows = [(key, data, reuse["STAGE"][key], b"0") for key, data in self.files.items()]
        pack(self.check, rows + [("SHA256SUMS", sums, 0o644, b"0"), *extra], True)

    def rejected(self):
        with self.assertRaises(ValueError):
            prepare(self.app, self.check, self.out, self.home)
        self.assertFalse(self.out.exists())

    def test_same_run_layout(self):
        digest = prepare(self.app, self.check, self.out, self.home)
        js = self.out / "packaged/libexec/decky/host.js"
        stage = self.out / "check/stage"
        self.assertEqual(sha(js.read_bytes()), digest)
        self.assertEqual((stage / (REAL + "host.js")).read_bytes(), js.read_bytes())
        self.assertEqual((stage / BIN).read_bytes(), self.files[BIN])
        self.assertEqual(len([f for f in self.out.rglob("*") if f.is_file()]), 11)
        if os.name == "posix":
            for file in (stage, js.parent, stage / BIN, stage / "libexec/decky/start-host"):
                self.assertEqual(file.stat().st_mode & 0o777, 0o755)
        with self.assertRaises(FileExistsError):
            prepare(self.app, self.check, self.out, self.home)

    def test_voice_notice_is_exact_optional_and_never_staged(self):
        key = reuse["VOICE_NOTICE"]
        original = (Path(__file__).resolve().parents[2] / "crates/voice/LICENSE").read_bytes().replace(b"\r\n", b"\n")
        collect = reuse["collect"]
        row = (key, original, 0o644, b"0")
        # Both old and new source artifacts have the same staged Decky bytes.
        old = collect(self.app, False)
        pack(self.app, self.product + [row], False)
        self.assertEqual(collect(self.app, False), old)
        for extra in (
            [(key, original, 0o755, b"0")],
            [(key, original[:-1] + b"x", 0o644, b"0")],
            [(key, b"", 0o644, b"0")],
            [(key, b"", 0o644, b"2")],
            [row, row],
            [(key + ".extra", original, 0o644, b"0")],
        ):
            pack(self.app, self.product + extra, False)
            self.rejected()

    def test_digests_and_cross_artifact_binding(self):
        for file in (self.app, self.check):
            side = file.with_name(file.name + ".sha256")
            line = side.read_bytes()
            side.write_bytes(b"0" * 64 + line[64:])
            self.rejected()
            side.write_bytes(line)
        self.fixture(bad_manifest=True)
        self.rejected()
        original = self.files[BIN]
        self.files[BIN] = original.replace(b"keyboard", b"mismatch")
        self.fixture()
        self.rejected()
        self.files[BIN] = original + b"new"
        self.files[REAL + "host.js"] += b"new"
        self.fixture()
        self.rejected()

    def test_paths_and_links(self):
        for path, kind in (("../outside", b"0"), ("/outside", b"0"), ("unknown", b"0"), (BIN, b"0")):
            with self.subTest(key=path):
                self.fixture(extra=[(path, b"x", 0o755, kind)])
                self.rejected()
        self.fixture()
        for kind in (b"1", b"2", b"6"):
            rows = [(name, b"", mode, kind) if name == PREFIX + "host.js" else (name, data, mode, flag)
                    for name, data, mode, flag in self.product]
            pack(self.app, rows, False)
            self.rejected()
        pack(self.app, self.product, False)
        side = self.app.with_name(self.app.name + ".sha256")
        os.link(side, self.home / "alias")
        self.rejected()


if __name__ == "__main__":
    unittest.main()
