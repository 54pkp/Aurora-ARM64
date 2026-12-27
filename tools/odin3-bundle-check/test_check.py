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
from policy import CheckError, WEBKIT_METADATA, VOICE_NOTICE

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
                        ("PINYIN-NOTICE.txt", "apps/desktop/src/bigpicture/pinyin/NOTICE.txt"),
                        (VOICE_NOTICE, "crates/voice/LICENSE")):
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


GUESTS = ("steamclient32.dll", "steamclient64.dll")


def guest_header(bits, offset=128):
    # Only inert header fields and zeros. No executable sections or library code.
    machine, magic, size = (0x14c, 0x10b, 96) if bits == 32 else (0x8664, 0x20b, 112)
    header = bytearray(offset + 24 + size + 40)
    header[:2] = b"MZ"
    struct.pack_into("<I", header, 60, offset)
    struct.pack_into("<4sHH12xHHH", header, offset, b"PE\0\0", machine, 1, size, 0x2002, magic)
    return bytes(header)


def guests(private=True, lab=False):
    files = fixture(private, lab)
    for name, bits in zip(GUESTS, (32, 64)):
        files[name] = (0o644, guest_header(bits))
    return files


def pins(files):
    return tuple(hashlib.sha256(files[name][1]).hexdigest() for name in ("aurora", *GUESTS))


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

    def test_voice_notice_exact_for_ci_and_private_and_old_archives(self):
        original = (ROOT / "crates/voice/LICENSE").read_bytes().replace(b"\r\n", b"\n")
        for private in (False, True):
            data = fixture(private)
            digest = synthesize(self.dir, data, private=private)
            self.assertEqual(self.verify(sha256=digest)["checksum"], "sidecar+pin")
            del data[VOICE_NOTICE]
            synthesize(self.dir, data, private=private)
            self.assertFalse(self.verify()["executed"])
            for bad in ((0o755, original), (0o644, original[:-1] + b"x"),
                        (0o644, b""), (0o644, "LICENSE")):
                with self.subTest(private=private, mode=bad[0], kind=type(bad[1])):
                    data[VOICE_NOTICE] = bad
                    changed = synthesize(self.dir, data, private=private)
                    with self.assertRaises((CheckError, ArchiveError)):
                        self.verify(sha256=changed)
            del data[VOICE_NOTICE]
            data[VOICE_NOTICE + ".extra"] = (0o644, original)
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

    def test_private_guests_need_both_independent_pins_and_exact_payload(self):
        for lab in (False, True):
            data = guests(lab=lab)
            data[GUESTS[0]] = (0o644, guest_header(32, 65536 - 26))
            digest = synthesize(self.dir, data, private=True, extra_dirs={EMPTY_LIB: {}})
            expected = pins(data)
            with self.assertRaisesRegex(CheckError, "unexpected-component"):
                self.verify(sha256=digest)
            with self.assertRaisesRegex(CheckError, "guest-bundle-pin-required"):
                self.verify(guest_pins=expected)
            with self.assertRaisesRegex(CheckError, "pin-mismatch"):
                self.verify(sha256="0"*64, guest_pins=expected)
            result = self.verify(sha256=digest, guest_pins=expected)
            self.assertEqual(result["guest_pair"], "pinned-static-headers")
            self.assertEqual(result["primary_elf_headers"], 10 if lab else 7)
            self.assertEqual(result["provenance"], "unverified")
            self.assertEqual(result["runtime"], "unverified")
            self.assertFalse(result["executed"])
            with self.assertRaisesRegex(CheckError, "not-enough-space"):
                self.verify(sha256=digest, guest_pins=expected, available_bytes=0)

    def test_guest_prefix_retention_stays_bounded(self):
        data = guests()
        digest = synthesize(self.dir, data, private=True)
        paths = tuple("Aurora/" + name for name in GUESTS)
        basic = check.inspect_archive(self.tar, digest)
        more = check.inspect_archive(self.tar, digest, extended_headers=paths)
        for path, member in basic.members.items():
            self.assertLessEqual(len(member.head), 64)
            if path in paths:
                self.assertEqual(more.members[path].head, data[path.partition("/")[2]][1])
            else:
                self.assertEqual(more.members[path], member)
        with self.assertRaisesRegex(ArchiveError, "invalid_header_limit"):
            check.inspect_archive(self.tar, digest, extended_headers=(*paths, "Aurora/aurora"))
        with self.assertRaisesRegex(CheckError, "guest-bundle-pin-required"):
            check.layout(more, guest_pins=pins(data))

    def test_guest_names_and_profiles_do_not_expand_the_default_package(self):
        data = guests()
        expected = pins(data)
        digest = synthesize(self.dir, guests(private=False))
        with self.assertRaisesRegex(CheckError, "guest-private-only"):
            self.verify(sha256=digest, guest_pins=expected)
        with self.assertRaisesRegex(CheckError, "unexpected-component"):
            self.verify(sha256=digest)
        for omit in (GUESTS, (GUESTS[0],), (GUESTS[1],)):
            partial = {name: item for name, item in data.items() if name not in omit}
            digest = synthesize(self.dir, partial, private=True)
            with self.assertRaisesRegex(CheckError, "missing-component"):
                self.verify(sha256=digest, guest_pins=expected)
        for name in ("steamclient.dll", "other.DLL", "host.json", "libexec/sway/steamclient32.dll",
                     "webkit/usr/share/licenses/test/LICENSE.dll",
                     "webkit/usr/share/licenses/test.DLL/NOTICE"):
            for with_guests in (False, True):
                with self.subTest(name=name, pair=with_guests):
                    sample = guests() if with_guests else fixture(True)
                    sample[name] = (0o644, b"invalid")
                    digest = synthesize(self.dir, sample, private=True)
                    with self.assertRaisesRegex(CheckError, "unexpected-"):
                        self.verify(sha256=digest, guest_pins=expected if with_guests else None)

    def test_guest_digest_does_not_replace_bitness_or_regular_file_checks(self):
        for item in ((0o755, guest_header(32)), (0o644, "aurora"), (0o644, b"not a guest"),
                     (0o644, guest_header(32)[:-1]), (0o644, guest_header(32, 65536 - 25)),
                     (0o644, guest_header(64) + b"x")):
            original = guests()
            data = {**original, GUESTS[0]: item}
            digest = synthesize(self.dir, data, private=True)
            expected = pins(original if isinstance(item[1], str) else data)
            with self.subTest(mode=item[0], length=len(item[1])), self.assertRaises(CheckError):
                self.verify(sha256=digest, guest_pins=expected)
        data = guests()
        data[GUESTS[0]], data[GUESTS[1]] = data[GUESTS[1]], data[GUESTS[0]]
        digest = synthesize(self.dir, data, private=True)
        with self.assertRaisesRegex(CheckError, "guest-type-or-bitness"):
            self.verify(sha256=digest, guest_pins=pins(data))

    def test_guest_pin_order_content_cli_and_trial(self):
        data = guests()
        digest = synthesize(self.dir, data, private=True)
        exe, x86, x64 = expected = pins(data)
        receipt = hashlib.sha256(b"host.json").hexdigest()
        for invalid in ((), (exe, x86), (exe, x86, x86), (exe, x86.upper(), x64), (exe, None, x64)):
            with self.assertRaisesRegex(CheckError, "invalid-guest-pins"):
                self.verify(sha256=digest, guest_pins=invalid)
        for bad in ((receipt, x86, x64), (exe, receipt, x64), (exe, x86, receipt), (exe, x64, x86)):
            with self.assertRaisesRegex(CheckError, "guest-pin-mismatch"):
                self.verify(sha256=digest, guest_pins=bad)
        option = ["--guest-pins", *expected]
        args = ["--sandbox", str(self.dir), "--sha256", digest, *option]
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            self.assertEqual(check.main(args), 0)
        self.assertEqual(json.loads(output.getvalue())["guest_pair"], "pinned-static-headers")
        for value in (*expected, self.dir.name):
            self.assertNotIn(value, output.getvalue())
        for bad in (["--trial", str(self.dir), *option], args + option, args[:-1]):
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                check.main(bad)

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

    def test_allow_ci_guests_validates_standalone_ci_guest_pair_and_cli(self):
        data = guests(private=False)
        digest = synthesize(self.dir, data, private=False)
        # Default CI check still rejects top-level guest DLLs without --allow-ci-guests.
        with self.assertRaisesRegex(CheckError, "unexpected-component"):
            self.verify(sha256=digest)

        # With allow_ci_guests=True, valid 32-bit + 64-bit PE DLLs in a CI archive pass.
        result = self.verify(sha256=digest, allow_ci_guests=True)
        self.assertEqual(result["profile"], "github-linux-arm64")
        self.assertEqual(result["guest_pair"], "ci-standalone-static-headers")
        self.assertEqual(result["checksum"], "sidecar+pin")
        self.assertEqual(result["provenance"], "unverified")
        self.assertFalse(result["executed"])

        # CLI --allow-ci-guests works without --sha256 and redacts sandbox path.
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            rc = check.main(["--sandbox", str(self.dir), "--allow-ci-guests"])
        self.assertEqual(rc, 0)
        payload = json.loads(output.getvalue())
        self.assertTrue(payload["ok"])
        self.assertEqual(payload["profile"], "github-linux-arm64")
        self.assertEqual(payload["guest_pair"], "ci-standalone-static-headers")
        self.assertNotIn(self.dir.name, output.getvalue())

        # CI archive without guests still passes with allow_ci_guests=True and omits guest_pair.
        plain_digest = synthesize(self.dir, fixture(private=False), private=False)
        plain = self.verify(sha256=plain_digest, allow_ci_guests=True)
        self.assertEqual(plain["profile"], "github-linux-arm64")
        self.assertNotIn("guest_pair", plain)

    def test_allow_ci_guests_rejects_partial_invalid_private_and_conflicting_options(self):
        data = guests(private=False)
        # Missing either guest DLL fails with missing-component.
        for omit in (GUESTS[0], GUESTS[1]):
            partial = {k: v for k, v in data.items() if k != omit}
            synthesize(self.dir, partial, private=False)
            with self.subTest(omit=omit), self.assertRaisesRegex(CheckError, "missing-component"):
                self.verify(allow_ci_guests=True)

        # Swapped 32/64 bitness, executable mode, symlink, or truncated PE are rejected.
        swapped = {**data, GUESTS[0]: data[GUESTS[1]], GUESTS[1]: data[GUESTS[0]]}
        synthesize(self.dir, swapped, private=False)
        with self.assertRaisesRegex(CheckError, "guest-type-or-bitness"):
            self.verify(allow_ci_guests=True)

        for label, bad_item in (
            ("wrong-mode", (0o755, guest_header(32))),
            ("symlink", (0o644, "aurora")),
            ("truncated", (0o644, guest_header(32)[:-1])),
            ("not-pe", (0o644, b"not a guest")),
        ):
            synthesize(self.dir, {**data, GUESTS[0]: bad_item}, private=False)
            with self.subTest(case=label), self.assertRaises(CheckError):
                self.verify(allow_ci_guests=True)

        # Private Odin 3 archive with valid PE-validated CI guest DLLs IS accepted
        # via allow_ci_guests (matching standard odin3-bundle.py promotion), while
        # still rejecting partial pairs, swapped bitness, and conflicting options.
        priv_data = guests(private=True)
        priv_data[GUESTS[0]] = (0o644, guest_header(32, 65536 - 26))
        priv_digest = synthesize(self.dir, priv_data, private=True)
        priv_result = self.verify(sha256=priv_digest, allow_ci_guests=True)
        self.assertEqual(priv_result["profile"], "odin3-private")
        self.assertEqual(priv_result["guest_pair"], "ci-standalone-static-headers")
        self.assertFalse(priv_result["executed"])

        # Private archive with swapped 32/64 guest DLLs is still rejected under allow_ci_guests.
        priv_swapped = {**priv_data, GUESTS[0]: priv_data[GUESTS[1]], GUESTS[1]: priv_data[GUESTS[0]]}
        synthesize(self.dir, priv_swapped, private=True)
        with self.assertRaisesRegex(CheckError, "guest-type-or-bitness"):
            self.verify(allow_ci_guests=True)

        # Private archive with only one guest DLL is still rejected under allow_ci_guests.
        priv_partial = {k: v for k, v in priv_data.items() if k != GUESTS[1]}
        synthesize(self.dir, priv_partial, private=True)
        with self.assertRaisesRegex(CheckError, "missing-component"):
            self.verify(allow_ci_guests=True)

        # Restore valid private archive for conflicting-option tests below.
        priv_digest = synthesize(self.dir, priv_data, private=True)

        # Conflicting or non-bool API options fail explicitly.
        expected = pins(priv_data)
        with self.assertRaisesRegex(CheckError, "conflicting-guest-options"):
            self.verify(sha256=priv_digest, guest_pins=expected, allow_ci_guests=True)
        with self.assertRaisesRegex(CheckError, "invalid-guest-option"):
            self.verify(allow_ci_guests="yes")

        # CLI rejects combining --allow-ci-guests with --guest-pins or --trial.
        for bad_args in (
            ["--sandbox", str(self.dir), "--sha256", priv_digest, "--allow-ci-guests", "--guest-pins", *expected],
            ["--trial", str(self.dir), "--allow-ci-guests"],
        ):
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                check.main(bad_args)

    def test_linux_guest_steamclient_pair_admission_and_rejections(self):
        arm_path = "libexec/steamclient/aarch64/steamclient.so"
        x64_path = "libexec/steamclient/x86_64/steamclient.so"
        arm_elf = elf(machine=183, kind=3) + b"arm64-guest"
        x64_elf = elf(machine=62, kind=3) + b"x86_64-guest"

        # Valid paired admission in both CI and private archives (with and without Windows guests).
        for private in (False, True):
            with self.subTest(private=private):
                data = fixture(private=private)
                data[arm_path] = (0o755, arm_elf)
                data[x64_path] = (0o755, x64_elf)
                digest = synthesize(self.dir, data, private=private)
                result = self.verify(sha256=digest)
                self.assertEqual(result["linux_guest_pair"], "elf64-static-headers")
                self.assertEqual(result["primary_elf_headers"], 7 if private else 5)
                self.assertFalse(result["executed"])

                # Also works alongside CI Windows guest DLLs under --allow-ci-guests.
                both = guests(private=private)
                both[arm_path] = (0o644, arm_elf)
                both[x64_path] = (0o755, x64_elf)
                both_digest = synthesize(self.dir, both, private=private)
                both_res = self.verify(sha256=both_digest, allow_ci_guests=True)
                self.assertEqual(both_res["linux_guest_pair"], "elf64-static-headers")
                self.assertEqual(both_res["guest_pair"], "ci-standalone-static-headers")

        # Partial pair is rejected.
        for omit in (arm_path, x64_path):
            with self.subTest(omit=omit):
                data = fixture(private=False)
                data[arm_path] = (0o755, arm_elf)
                data[x64_path] = (0o755, x64_elf)
                del data[omit]
                synthesize(self.dir, data, private=False)
                with self.assertRaisesRegex(CheckError, "missing-component"):
                    self.verify()

        # Swapped architectures are rejected.
        swapped = fixture(private=False)
        swapped[arm_path] = (0o755, x64_elf)
        swapped[x64_path] = (0o755, arm_elf)
        synthesize(self.dir, swapped, private=False)
        with self.assertRaisesRegex(CheckError, "wrong-elf-target"):
            self.verify()

        # Non-ET_DYN, wrong mode, symlink, truncated ELF, host-matching digest, and top-level steamclient.so.
        for label, mutate, pattern in (
            ("non-et-dyn-arm", lambda d: d.__setitem__(arm_path, (0o755, elf(machine=183, kind=2) + b"x")), "wrong-elf-target"),
            ("non-et-dyn-x64", lambda d: d.__setitem__(x64_path, (0o755, elf(machine=62, kind=2) + b"x")), "wrong-elf-target"),
            ("wrong-mode", lambda d: d.__setitem__(arm_path, (0o700, arm_elf)), "wrong-mode"),
            ("symlink", lambda d: d.__setitem__(arm_path, (0o755, "../../../aurora")), "empty-or-wrong-type"),
            ("truncated", lambda d: d.__setitem__(x64_path, (0o755, elf(machine=62, kind=3)[:64])), "bad-elf-table"),
            ("matches-host", lambda d: d.__setitem__(arm_path, (0o755, d["aurora"][1])), "linux-guest-matches-host"),
            ("top-level-so", lambda d: d.__setitem__("steamclient.so", (0o755, arm_elf)), "unexpected-component"),
        ):
            with self.subTest(case=label):
                data = fixture(private=False)
                data[arm_path] = (0o755, arm_elf)
                data[x64_path] = (0o755, x64_elf)
                mutate(data)
                synthesize(self.dir, data, private=False)
                with self.assertRaisesRegex(CheckError, pattern):
                    self.verify()

        # Empty libexec/steamclient directories without the pair are rejected.
        synthesize(self.dir, fixture(private=False), private=False, extra_dirs={"libexec/steamclient": {}})
        with self.assertRaisesRegex(CheckError, "unexpected-directory"):
            self.verify()


if __name__ == "__main__":
    unittest.main()
