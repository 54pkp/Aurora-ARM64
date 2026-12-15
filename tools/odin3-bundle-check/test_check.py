"""Only bounded mock bytes, public licence text and private temporary paths."""

import ast
import contextlib
import hashlib
import io
import json
import struct
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import check
from archive_guard import ArchiveError
from policy import CheckError, WEBKIT_METADATA

ROOT = Path(__file__).resolve().parents[2]
CI = "Aurora-Linux-aarch64"
FILENAME = CI + ".tar.gz"
WEB = "webkit/usr/libexec/webkit2gtk-4.1/"
LIB = "webkit/usr/lib64/"
EMPTY_LIB = "webkit/usr/lib"


def elf(machine=183, kind=3):
    # Header + inert bytes in place of a program table. Never a runnable image.
    header = struct.pack("<16sHHIQQQIHHHHHH", b"\x7fELF\x02\x01\x01", kind, machine, 1,
                         0, 64, 0, 0, 64, 56, 1, 0, 0, 0)
    return header + bytes(56)


def fixture(private=False, lab=False):
    data = {}
    for name in ("aurora", "libexec/aurora-html-helper", "libexec/odin3-planes",
                 "libaurora_htmlsurface.so", "libVkLayer_aurora_overlay.so"):
        data[name] = (0o755, elf())
    for name in ("launch-aurora", "start-aurora-sway", "start-aurora-wayland",
                 "aurora-html-helper", "libexec/decky/start-host"):
        data[name] = (0o755, b"#!/bin/sh\n# inert fixture\n")
    for name in ("libexec/odin3-fex-wayland.json", "libexec/odin3-shell-graphics",
                 "libexec/decky/bridge.py", "libexec/decky/host.js", "README.md", "README.zh-CN.md"):
        data[name] = (0o644, b"fixture")
    data["icon.png"] = (0o644, b"\x89PNG\r\n\x1a\n")
    data["libexec/decky/NOTICE"] = (0o644, b"react fixture notice\n")
    for name, local in (("LICENSE", "LICENSE"),
                        ("PINYIN-NOTICE.txt", "apps/desktop/src/bigpicture/pinyin/NOTICE.txt")):
        data[name] = (0o644, (ROOT / local).read_bytes().replace(b"\r\n", b"\n"))
    if private:
        for name in ("sway", "swaymsg"):
            data["libexec/sway/" + name] = (0o755, elf())
        for name in ("LICENSE", "build-info"):
            data["libexec/sway/" + name] = (0o644, b"fixture")
        for name in ("WebKitNetworkProcess", "WebKitWebProcess"):
            data[WEB + name] = (0o755, elf())
        for name in ("libwebkit2gtk-4.1.so.0", "libjavascriptcoregtk-4.1.so.0"):
            data[LIB + name + ".1"] = (0o644, elf())
            data[LIB + name] = (0o755, name + ".1")
        data[LIB + "webkit2gtk-4.1/injected-bundle/libwebkit2gtkinjectedbundle.so"] = (
            0o755, elf())
    if lab:
        for name in ("sway", "swaymsg", "libwlroots-0.20.so"):
            data["libexec/sway-rotation/" + name] = (0o755, elf())
        for name in ("SWAY-LICENSE", "WLROOTS-LICENSE"):
            data["libexec/sway-rotation/" + name] = (0o644, b"fixture")
    return data


def synthesize(folder, data, *, private=False, root=None, filename=FILENAME, epoch=0,
               extra_dirs=None):
    root = root or ("Aurora" if private else CI)
    path = folder / filename
    fmt = tarfile.PAX_FORMAT if private else tarfile.GNU_FORMAT
    extra_dirs = extra_dirs or {}
    parents = {root} | {root + "/" + item for item in extra_dirs}
    for item in (*data, *extra_dirs):
        parts = item.split("/")
        for n in range(1, len(parts)):
            parents.add(root + "/" + "/".join(parts[:n]))
    with tarfile.open(path, "w:gz", format=fmt) as tar:
        for name in sorted(parents):
            m = tarfile.TarInfo(name)
            m.mode, m.type, m.mtime = 0o755, tarfile.DIRTYPE, epoch
            for key, value in extra_dirs.get(name.partition("/")[2], {}).items():
                setattr(m, key, value)
            tar.addfile(m)
        for name, (mode, content) in data.items():
            m = tarfile.TarInfo(root + "/" + name)
            m.mode = mode
            m.mtime = epoch
            if not private:
                m.uid = m.gid = 1001
                m.uname = m.gname = "runner"
            if isinstance(content, str):
                m.type = tarfile.SYMTYPE
                m.linkname = content
                tar.addfile(m)
            else:
                m.size = len(content)
                tar.addfile(m, io.BytesIO(content))
    digest = hashlib.sha256(path.read_bytes()).hexdigest()
    (folder / (filename + ".sha256")).write_bytes(f"{digest}  {filename}\n".encode("ascii"))
    return digest


class Check(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.dir = Path(temp.name).absolute() / "odin3-bundle-check-smoke"
        self.dir.mkdir()
        self.tar = self.dir / FILENAME
        self.sidecar = self.dir / (FILENAME + ".sha256")

    def verify(self, **kw):
        return check.verify(self.dir, FILENAME, **kw)

    def test_base_allowlist_agrees_with_project_packer(self):
        # Read only the literal set. Never execute or import the build tool.
        src = (ROOT / "tools/odin3-bundle.py").read_text(encoding="utf8")
        allowed = next(ast.literal_eval(n.value) for n in ast.parse(src).body
                       if isinstance(n, ast.Assign) and isinstance(n.targets[0], ast.Name)
                       and n.targets[0].id == "AURORA_FILES")
        self.assertEqual({name for name in fixture() if not name.startswith("libexec/decky/")},
                         allowed)

    def test_github_gnu_tar_with_system_webkit_without_extraction(self):
        digest = synthesize(self.dir, fixture())
        before = {p.name: (p.read_bytes(), p.stat().st_mtime_ns) for p in self.dir.iterdir()}
        result = self.verify(sha256=digest)
        self.assertEqual(result["checksum"], "sidecar+pin")
        self.assertEqual(result["provenance"], "unverified")
        self.assertEqual(result["profile"], "github-linux-arm64")
        self.assertEqual(result["primary_elf_headers"], 5)
        self.assertEqual(result["web_runtime"], "external-4.1-or-4.0-required")
        self.assertFalse(result["executed"])
        self.assertEqual(before, {p.name: (p.read_bytes(), p.stat().st_mtime_ns)
                                  for p in self.dir.iterdir()})

    def test_optional_chinese_guide_is_an_exact_data_file(self):
        for private in (False, True):
            data = fixture(private)
            del data["README.zh-CN.md"]
            synthesize(self.dir, data, private=private)
            self.assertFalse(self.verify()["executed"])
            data["README.zh-CN.md"] = (0o644, "简体中文".encode("utf-8"))
            synthesize(self.dir, data, private=private)
            self.assertFalse(self.verify()["executed"])
            data["README.zh-CN.md"] = (0o755, b"wrong mode")
            synthesize(self.dir, data, private=private)
            with self.assertRaises(CheckError):
                self.verify()
            data["README.extra.md"] = (0o644, b"unrelated")
            del data["README.zh-CN.md"]
            synthesize(self.dir, data, private=private)
            with self.assertRaisesRegex(CheckError, "unexpected-component"):
                self.verify()

    def test_private_and_rotation_layout(self):
        for lab in (False, True):
            synthesize(self.dir, fixture(True, lab), private=True, filename="bundle.tar.gz")
            result = check.verify(self.dir, "bundle.tar.gz")
            self.assertEqual(result["primary_elf_headers"], 10 if lab else 7)
            self.assertEqual(result["rotation_lab"], lab)
            self.assertEqual(result["web_runtime"], "private-4.1-layout")

    def test_950ada7_private_empty_webkit_lib(self):
        # Omitting the .build-id subtree can leave its empty parent in the tar.
        for lab in (False, True):
            with self.subTest(lab=lab):
                data = fixture(True, lab)
                synthesize(self.dir, data, private=True)
                baseline = self.verify()
                synthesize(self.dir, data, private=True, extra_dirs={EMPTY_LIB: {}})
                result = self.verify()
                self.assertEqual(result["entries"], baseline["entries"] + 1)
                self.assertEqual(result["profile"], "odin3-private")
                self.assertEqual(result["web_runtime"], "private-4.1-layout")
                self.assertEqual(result["rotation_lab"], lab)
                self.assertFalse(result["executed"])

    def test_empty_directory_exception_is_private_and_exact(self):
        synthesize(self.dir, fixture(), extra_dirs={EMPTY_LIB: {}})
        with self.assertRaisesRegex(CheckError, "unexpected-directory"):
            self.verify()
        for extra in (
            ("webkit/usr/lib32",), ("webkit/usr/Lib",), ("webkit/usr/lib64/empty",),
            ("libexec/profile",), (EMPTY_LIB, "webkit/usr/lib32"),
            (EMPTY_LIB + "/empty",), (EMPTY_LIB + "/.build-id",),
        ):
            with self.subTest(extra=extra):
                synthesize(self.dir, fixture(True), private=True,
                           extra_dirs={path: {} for path in extra})
                with self.assertRaisesRegex(CheckError, "unexpected-directory"):
                    self.verify()

    def test_empty_webkit_lib_requires_canonical_mode_and_metadata(self):
        for key, value in (("mode", 0o700), ("mode", 0o775), ("mode", 0o644),
                           ("uid", 1), ("gid", 1), ("mtime", 1),
                           ("uname", "runner"), ("gname", "runner")):
            with self.subTest(field=key, value=value):
                synthesize(self.dir, fixture(True), private=True,
                           extra_dirs={EMPTY_LIB: {key: value}})
                error = "wrong-directory-mode" if key == "mode" else "private-metadata"
                with self.assertRaisesRegex(CheckError, error):
                    self.verify()

    def test_empty_webkit_lib_never_allows_files(self):
        for path in (EMPTY_LIB, EMPTY_LIB + "/libfixture.so"):
            with self.subTest(path=path):
                data = fixture(True)
                data[path] = (0o644, elf())
                synthesize(self.dir, data, private=True)
                with self.assertRaises(CheckError):
                    self.verify()

    def test_private_webkit_metadata_uses_reviewed_names_and_digests(self):
        self.assertEqual(len(WEBKIT_METADATA), 15)
        self.assertEqual(sum(k.endswith(".typelib") for k in WEBKIT_METADATA), 3)
        files = fixture(True, True)
        # Only substitute test digests in this process. Never use real package bytes.
        digests = {}
        for name, pin in WEBKIT_METADATA.items():
            self.assertRegex(pin, r"^[0-9a-f]{64}$")
            text = ("synthetic " + name).encode("ascii")
            files[name] = (0o644, text)
            digests[name] = hashlib.sha256(text).hexdigest()
        synthesize(self.dir, files, private=True, extra_dirs={EMPTY_LIB: {}})
        with self.assertRaisesRegex(CheckError, "webkit-metadata-mismatch"):
            self.verify()
        with patch.dict(WEBKIT_METADATA, digests):
            self.assertEqual(self.verify()["profile"], "odin3-private")
            for name in (LIB + "girepository-1.0/WebKit2-4.1.typelib",
                         "webkit/usr/share/licenses/webkit2gtk4.1/Source.WebCore.LICENSE-APPLE"):
                for bad, error in (((0o644, b"changed"), "webkit-metadata-mismatch"),
                                   ((0o755, files[name][1]), "wrong-mode")):
                    with self.subTest(name=name, error=error):
                        synthesize(self.dir, {**files, name: bad}, private=True)
                        with self.assertRaisesRegex(CheckError, error):
                            self.verify()

    def test_unknown_private_metadata_stays_rejected(self):
        for name in (LIB + "girepository-1.0/Extra-4.1.typelib",
                     "webkit/usr/share/licenses/webkit2gtk4.1/Source.Other.LICENSE",
                     "webkit/usr/share/licenses/other/Source.WebCore.LICENSE-APPLE"):
            with self.subTest(name=name):
                synthesize(self.dir, {**fixture(True), name: (0o644, b"fixture")}, private=True)
                with self.assertRaisesRegex(CheckError, "unexpected-webkit-file"):
                    self.verify()

    def test_wrong_package_root_or_private_metadata(self):
        synthesize(self.dir, fixture(), root="Sway-Odin3-aarch64")
        with self.assertRaisesRegex(CheckError, "unexpected-root"):
            self.verify()
        synthesize(self.dir, fixture(True), private=True, epoch=123)
        with self.assertRaisesRegex(CheckError, "private-metadata"):
            self.verify()

    def test_incomplete_private_runtime_and_notices(self):
        for path in (WEB + "WebKitWebProcess", WEB + "WebKitNetworkProcess",
                     LIB + "libwebkit2gtk-4.1.so.0", LIB + "libjavascriptcoregtk-4.1.so.0",
                     LIB + "webkit2gtk-4.1/injected-bundle/libwebkit2gtkinjectedbundle.so",
                     "libexec/sway-rotation/WLROOTS-LICENSE", "libexec/sway/LICENSE"):
            files = fixture(True, True)
            del files[path]
            synthesize(self.dir, files, private=True)
            with self.subTest(name=path), self.assertRaises(CheckError):
                self.verify()

    def test_disallow_unknown_and_private_data_names(self):
        for name in ("steamclient.so", "steamhost", "libexec/decky/profile.json",
                     "libexec/decky/plugins/extra.js", "libexec/sway/client.db",
                     "webkit/usr/lib64/account.json", "webkit/usr/lib/.build-id/a",
                     "webkit/usr/share/cookies.txt"):
            data = fixture(True)
            data[name] = (0o644, b"dummy")
            synthesize(self.dir, data, private=True)
            with self.subTest(name=name), self.assertRaises(CheckError):
                self.verify()

    def test_non_webkit_link_and_cross_boundary_link(self):
        for path, link in (("launch-aurora", "start-aurora-sway"),
                           (LIB + "libwebkit2gtk-4.1.so.0", "libjavascriptcoregtk-4.1.so.0.1"),
                           (LIB + "libwebkit2gtk-4.1.so.0", "../../../aurora")):
            data = fixture(True)
            data[path] = (0o755, link)
            synthesize(self.dir, data, private=True)
            with self.subTest(name=path), self.assertRaises(CheckError):
                self.verify()

    def test_wrong_elf_mode_notice_or_incomplete_decky(self):
        for name, item in (
            ("aurora", (0o755, elf(machine=62))), ("aurora", (0o755, elf()[:64])),
            ("libaurora_htmlsurface.so", (0o644, elf(kind=2))),
            ("launch-aurora", (0o644, b"#!/bin/sh\n")),
            ("aurora-html-helper", (0o755, b"not a launcher")),
            ("libexec/decky/bridge.py", (0o755, b"data")),
            ("libexec/decky/start-host", None), ("libexec/decky/NOTICE", (0o644, b"wrong")),
            ("libexec/decky/host.js", (0o644, b"")), ("icon.png", (0o644, b"x")),
            ("LICENSE", (0o644, b"wrong")), ("PINYIN-NOTICE.txt", (0o644, b"wrong")),
        ):
            files = fixture()
            if item:
                files[name] = item
            else:
                del files[name]
            synthesize(self.dir, files)
            with self.subTest(path=name), self.assertRaises(CheckError):
                self.verify()

    def test_disallow_invalid_sidecar(self):
        digest = synthesize(self.dir, fixture())
        original = self.sidecar.read_bytes()
        for value in (original[:-1], original + original, original.replace(b"  ", b" *"),
                      original.replace(FILENAME.encode(), b"other.tar.gz"),
                      original.replace(b"  ", b"  ../"), b"x" * 513,
                      original.replace(digest.encode(), digest.upper().encode())):
            self.sidecar.write_bytes(value)
            with self.assertRaises((CheckError, ArchiveError)):
                self.verify()
        self.sidecar.unlink()
        with self.assertRaises(ArchiveError):
            self.verify(sha256=digest)

    def test_digest_pin_and_corruption(self):
        digest = synthesize(self.dir, fixture())
        with self.assertRaisesRegex(CheckError, "pin-mismatch"):
            self.verify(sha256="1"*64)
        self.sidecar.write_bytes(self.sidecar.read_bytes().replace(digest.encode(), b"2"*64))
        with self.assertRaisesRegex(ArchiveError, "digest_mismatch"):
            self.verify()
        self.tar.write_bytes(self.tar.read_bytes()[:-1])
        with self.assertRaises(ArchiveError):
            self.verify()

    def test_space_estimate_and_no_old_version_credit(self):
        synthesize(self.dir, fixture())
        with patch("check.shutil.disk_usage") as usage:
            usage.return_value.free = 2**30
            required = self.verify()["estimated_extra_bytes"]
            self.assertGreater(required, 16 * 2**20)
            self.verify(available_bytes=required)
            with self.assertRaisesRegex(CheckError, "not-enough-space"):
                self.verify(available_bytes=required-1)
            usage.return_value.free = 0
            with self.assertRaisesRegex(CheckError, "not-enough-space"):
                self.verify(available_bytes=2**30)

    def test_refuse_paths_and_option_mixing(self):
        for name in ("../x.tar.gz", "x/other.tar.gz", r"x\bad.tar.gz", "x:y.tar.gz",
                     ".tar.gz", "x.zip", "-x.tar.gz"):
            with self.assertRaisesRegex(CheckError, "archive-name"):
                check.verify(self.dir, name)
        for root in (Path("odin3-bundle-check-demo"), self.dir.parent, self.dir/".."/self.dir.name):
            with self.assertRaisesRegex(CheckError, "sandbox"):
                check.verify(root, FILENAME)
        for args in ([], ["--trial", str(self.dir), "--file", FILENAME],
                     ["--trial", str(self.dir), "--sandbox", str(self.dir)]):
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                check.main(args)

    def test_cli_json_read_only_errors_are_redacted(self):
        synthesize(self.dir, fixture())
        for extra, expected in (([], 0), (["--available-bytes", "0"], 1)):
            output = io.StringIO()
            with contextlib.redirect_stdout(output):
                rc = check.main(["--sandbox", str(self.dir), *extra])
            self.assertEqual(rc, expected)
            result = json.loads(output.getvalue())
            self.assertEqual(result["ok"], rc == 0)
            self.assertNotIn(self.dir.name, output.getvalue())
            if rc:
                self.assertEqual(result["action"], "keep-previous")


if __name__ == "__main__":
    unittest.main()
