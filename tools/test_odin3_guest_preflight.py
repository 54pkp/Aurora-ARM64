"""Synthetic local trees only. Never inspect a game, host tool or user profile."""
from contextlib import redirect_stderr, redirect_stdout
import io
import json
from pathlib import Path
import runpy
import stat
import struct
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

probe = runpy.run_path(str(Path(__file__).with_name("odin3-guest-preflight.py")))
GAME = "/private/游戏/Hidden Name"
ARGS = ["--volume", "/private", "--entry", "游戏/Hidden Name"]
FEX = ["--binfmt", "/rules", "--rule", "guest", "--fex", "/private/FEXInterpreter"]
RULE = b"enabled\ninterpreter /private/FEXInterpreter\nflags: OC\noffset 16\nmagic 02003e00\nmask feffffff\n"
PROTON = ["--proton", "/tool"]
RUNTIME = ["--runtime", "/steamrt", "--runtime-id", "4185400"]
VDF = b'"manifest" { "require_tool_appid" "4185400" }'
SCRIPT = b"#!/fake/interpreter\nprivate never-executed\n"


def elf(cpu=62):
    blob = bytearray(512)
    blob[:7] = b"\x7fELF\x02\x01\x01"
    struct.pack_into("<HHIQQ", blob, 16, 3, cpu, 1, 320, 64)
    struct.pack_into("<HHH", blob, 52, 64, 56, 2)
    struct.pack_into("<IIQQQQQ", blob, 64, 1, 5, 0, 0, 0, 512, 512)
    loader = b"/private/never-read\0"
    struct.pack_into("<IIQQQQQ", blob, 120, 3, 0, 240, 0, 0, len(loader), len(loader))
    blob[240:240+len(loader)] = loader
    return bytes(blob)


def pe():
    blob = bytearray(1024)
    blob[:2] = b"MZ"
    struct.pack_into("<I", blob, 60, 64)
    struct.pack_into("<4sHH12xHHH", blob, 64, b"PE\0\0", 0x8664, 1, 240, 2, 0x20b)
    struct.pack_into("<I", blob, 104, 4096)
    struct.pack_into("<H", blob, 156, 2)
    struct.pack_into("<III12xI", blob, 340, 4096, 512, 512, 0x60000020)
    return bytes(blob)


class Tree:
    """In-memory directory descriptors. No fallback to the filesystem."""
    O_PATH, O_DIRECTORY, O_NOFOLLOW, O_RDONLY, O_NONBLOCK, O_NOCTTY = 1, 2, 4, 0, 8, 16
    X_OK = ST_NOEXEC = 1
    path = SimpleNamespace(samestat=lambda a, b: (a.st_dev, a.st_ino) == (b.st_dev, b.st_ino))

    def __init__(self):
        self.files = {GAME: elf(), "/private/FEXInterpreter": elf(183),
                      "/rules/status": b"enabled\n", "/rules/guest": RULE,
                      "/tool/proton": SCRIPT, "/tool/files/bin-arm64/wine": elf(183),
                      "/steamrt/_v2-entry-point": SCRIPT}
        self.fds, self.meta, self.opened = {}, {}, []
        self.noexec, self.denied = set(), set()

    def stat(self, name, *, dir_fd, follow_symlinks):
        assert not follow_symlinks
        return self.info(self.fds[dir_fd][0] + "/" + name)

    def info(self, name):
        if name not in self.files and not any(k.startswith(name + "/") for k in self.files):
            raise FileNotFoundError(name)
        mode = stat.S_IFREG if name in self.files else stat.S_IFDIR
        attrs = dict(st_dev=1, st_ino=name, st_size=len(self.files.get(name, b"")),
                     st_ctime_ns=0, st_nlink=1, st_mode=mode | 0o755)
        attrs.update(self.meta.get(name, {}))
        return SimpleNamespace(**attrs)

    def open(self, name, flags, *, dir_fd=None):
        assert flags & self.O_NOFOLLOW
        if dir_fd is None:
            assert name == "/"
            path = ""
        else:
            assert "/" not in name and name not in (".", "..", "")
            path = self.fds[dir_fd][0] + "/" + name
        mode = self.info(path).st_mode
        if flags & self.O_DIRECTORY:
            if not stat.S_ISDIR(mode):
                raise NotADirectoryError(path)
        else:
            assert stat.S_ISREG(mode) and flags & self.O_NONBLOCK
            self.opened.append(path)
        fd = max(self.fds, default=0) + 1
        self.fds[fd] = [path, 0]
        return fd

    def fstat(self, fd):
        return self.info(self.fds[fd][0])

    def fstatvfs(self, fd):
        return SimpleNamespace(f_flag=int(self.fds[fd][0] in self.noexec))

    def access(self, name, mode, *, dir_fd, follow_symlinks, effective_ids):
        assert effective_ids and not follow_symlinks and mode == self.X_OK
        return self.fds[dir_fd][0] + "/" + name not in self.denied

    def read(self, fd, count):
        name, offset = self.fds[fd]
        block = self.files[name][offset:offset+min(count, 79)]
        self.fds[fd][1] += len(block)
        return block

    def close(self, fd):
        del self.fds[fd]


class Preflight(unittest.TestCase):
    def setUp(self):
        self.tree = Tree()
        self.files = self.tree.files
        ctx = patch.dict(probe["inspect"].__globals__, os=self.tree, sys=SimpleNamespace(platform="linux"))
        ctx.start()
        self.addCleanup(ctx.stop)

    def result(self, options=(), code=0, reason=None, base=ARGS):
        with redirect_stdout(io.StringIO()) as out, redirect_stderr(io.StringIO()) as err:
            rc = probe["main"](base + list(options))
        self.assertFalse(self.tree.fds)
        self.assertFalse(err.getvalue())
        self.assertNotRegex(out.getvalue(), r"private|Hidden|never|4185400|/|游戏")
        report = json.loads(out.getvalue())
        self.assertEqual(rc, code, report)
        self.assertEqual(report["state"], ["static-match", "blocked", "incomplete"][code])
        self.assertEqual(report["execution"], "not-tested")
        self.assertEqual(report.get("reason"), reason)
        return report

    def test_sd_linux_exact_rule_and_guest_interpreter_is_not_a_host_path(self):
        report = self.result(FEX)
        self.assertEqual((report["format"], report["route"]), ("linux-x86_64", "binfmt-fex"))
        self.assertEqual(self.tree.opened, [GAME, "/rules/status", "/rules/guest", "/private/FEXInterpreter"])

    def test_explicit_rule_disabled_missed_or_unreadable(self):
        self.result([], 2, "need-status-and-rule")
        self.files["/rules/status"] = b"disabled\n"
        self.result(FEX, 1, "disabled")
        self.files["/rules/status"] = b"enabled"
        for row, code, reason in [
            (RULE.replace(b"enabled", b"disabled"), 1, "disabled"),
            (RULE.replace(b"3e00", b"0300"), 1, "image-mismatch"),
            (RULE.replace(b"feffffff", b"ff"), 2, "invalid-magic"),
            (RULE + b"offset 2", 2, "unsupported-registration"),
            (RULE.replace(b"/private", b"/unknown"), 2, "registration-mismatch"),
        ]:
            with self.subTest(reason=reason):
                self.files["/rules/guest"] = row
                self.result(FEX, code, reason)
        self.assertNotIn("/unknown/FEXInterpreter", self.tree.opened)

    def test_pinned_handler_does_not_need_an_on_disk_file(self):
        del self.files["/private/FEXInterpreter"]
        self.result(FEX, 2, "missing")
        self.files["/rules/guest"] = RULE.replace(b"OC", b"OCF")
        self.assertEqual(self.result(FEX[:-2])["handler"], "kernel-pinned")

    def test_linux_noexec_bits_and_effective_access(self):
        self.tree.noexec.add(GAME)
        self.assertEqual(self.result(FEX, 1, "mount-noexec")["format"], "linux-x86_64")
        self.tree.noexec.clear()
        self.tree.denied.add(GAME)
        self.result(FEX, 1, "execute-denied")
        self.tree.meta[GAME] = dict(st_mode=stat.S_IFREG | 0o644)
        self.result(FEX, 1, "no-execute-bits")

    def test_no_exec_bit_on_pe_is_not_a_linux_failure(self):
        self.files[GAME] = pe()
        self.tree.noexec.add(GAME)
        self.tree.meta[GAME] = dict(st_mode=stat.S_IFREG | 0o644)
        self.result([], 2, "need-selected-tool")
        report = self.result(PROTON, base=["--volume", "/private", "--entry", ".\\游戏\\Hidden Name"])
        self.assertEqual((report["format"], report["route"], report["runtime"]),
                         ("windows-x64", "proton-arm64", "direct"))
        self.assertNotIn("/rules/status", self.tree.opened)
        self.tree.denied.add("/tool/proton")
        self.assertEqual(self.result(PROTON, 1, "execute-denied")["component"], "proton")

    def test_only_declared_runtime_controls_entry(self):
        self.files[GAME] = pe()
        manifest = "/tool/toolmanifest.vdf"
        self.files[manifest] = VDF
        self.result(PROTON, 2, "need-declared-runtime")
        self.result(PROTON + RUNTIME[:-1] + ["42"], 1, "id-mismatch")
        self.tree.noexec.add("/tool/proton")
        self.assertEqual(self.result(PROTON + RUNTIME)["runtime"], "declared")
        self.tree.noexec.add("/steamrt/_v2-entry-point")
        self.assertEqual(self.result(PROTON + RUNTIME, 1, "mount-noexec")["component"], "runtime")
        del self.files["/steamrt/_v2-entry-point"]
        self.result(PROTON + RUNTIME, 2, "parent-missing")
        self.tree.noexec.clear()
        self.files[manifest] = b'// require_tool_appid\nmanifest { "nested" { "k" "v" } require_tool_appid 0 }'
        self.result(PROTON + RUNTIME, 2, "declaration-missing")
        self.assertEqual(self.result(PROTON)["runtime"], "direct")

    def test_expected_runtime_cannot_be_lost_before_the_manifest_is_opened(self):
        self.files[GAME] = pe()
        self.result(PROTON + RUNTIME, 2, "declaration-missing")
        self.assertNotIn("/steamrt/_v2-entry-point", self.tree.opened)
        self.assertNotIn("/tool/files/bin-arm64/wine", self.tree.opened)
        self.result(FEX + PROTON, 2, "mixed-routes")

    def test_armada_entry_names_and_pinned_rule_are_usable_without_execution(self):
        self.files["/private/VVVVVV"] = elf()
        self.files["/rules/FEX-x86_64"] = RULE.replace(b"OC", b"POCF").replace(
            b"/private/FEXInterpreter", b"/usr/bin/FEX")
        args = ["--volume", "/private", "--entry", "VVVVVV"]
        found = self.result(["--binfmt", "/rules", "--rule", "FEX-x86_64", "--fex", "/usr/bin/FEX"], base=args)
        self.assertEqual(found["handler"], "kernel-pinned")
        self.assertNotIn("/usr/bin/FEX", self.tree.opened)
        self.files["/private/Tunic.exe"] = pe()
        self.files["/tool/toolmanifest.vdf"] = VDF
        args = ["--volume", "/private", "--entry", "Tunic.exe"]
        self.assertEqual(self.result(PROTON + RUNTIME, base=args)["runtime"], "declared")

    def test_broken_manifest_does_not_silently_fall_back(self):
        self.files[GAME] = pe()
        for data in (VDF[:-1], VDF + VDF, VDF.replace(b"4185400", b"abc"),
                     b'manifest { require_tool_appid 0 REQUIRE_TOOL_APPID 42 }',
                     b'\xff', VDF + b"\0", b" " * 65537):
            self.files["/tool/toolmanifest.vdf"] = data
            with self.subTest(size=len(data)):
                report = probe["inspect"](ARGS + PROTON)
                self.assertEqual(report["state"], "incomplete")
                self.assertEqual(report["component"], "manifest")
                self.assertNotIn("runtime", report)
                self.assertFalse(self.tree.fds)

    def test_wrong_or_missing_arm64_wine(self):
        self.files[GAME] = pe()
        wine = "/tool/files/bin-arm64/wine"
        self.files[wine] = elf(62)
        self.assertEqual(self.result(PROTON, 2, "wrong-machine")["component"], "wine")
        del self.files[wine]
        self.assertEqual(self.result(PROTON, 2, "parent-missing")["component"], "wine")

    def test_dll_pe32_shared_object_and_truncation_are_not_game_entries(self):
        for original, offset, replacement, reason in [
            (pe(), 86, b"\x02\x20", "expected-pe32plus-executable"),
            (pe(), 68, b"\x4c\x01", "expected-amd64"),
            (pe(), 88, b"\x0b\x01", "expected-pe32plus-executable"),
            (pe(), 104, b"\x00"*4, "no-executable-entry"),
            (elf(), 24, b"\x00"*8, "no-executable-entry"),
            (elf(), 240, b"?", "invalid-elf-interpreter"),
            (elf(), 18, b"\xb7\x00", "wrong-machine"),
        ]:
            self.files[GAME] = original[:offset] + replacement + original[offset+len(replacement):]
            with self.subTest(reason=reason):
                self.result([], 2, reason)
        self.files[GAME] = pe()[:-1]
        self.result([], 2, "invalid-pe-section")
        self.files[GAME] = elf()[:-1]
        self.result([], 2, "invalid-elf-load")
        self.assertEqual(set(self.tree.opened), {GAME})

    def test_unsafe_arguments_and_cli_errors_never_echo_input(self):
        for value in ("/private/secret", "../private", "x/../private", r"..\private",
                      r"C:\private", "//private", "././", "x//private", "x\0private"):
            self.result([], 2, "unsafe-path", base=["--volume", "/private", "--entry", value])
        self.result([], 2, "unsafe-path", base=["--volume", "/private/..", "--entry", "private"])
        self.result(["--volume", "/private"], 2, "duplicate-option")
        self.result(["--private", "never echo"], 2, "invalid-options")
        self.assertFalse(self.tree.opened)

    def test_reject_special_links_and_mount_escape_before_read(self):
        for name, attrs, reason in [
            (GAME, dict(st_nlink=2), "linked-or-special"),
            (GAME, dict(st_mode=stat.S_IFLNK), "linked-or-special"),
            (GAME, dict(st_mode=stat.S_IFIFO), "linked-or-special"),
            (GAME, dict(st_mode=stat.S_IFCHR), "linked-or-special"),
            (GAME, dict(st_dev=2), "linked-or-special"),
            ("/private", dict(st_mode=stat.S_IFLNK), "unreadable-or-linked"),
            ("/private/游戏", dict(st_mode=stat.S_IFLNK), "unreadable-or-linked"),
            ("/private/游戏", dict(st_dev=2), "nested-mount"),
        ]:
            with self.subTest(attrs=attrs):
                self.tree.meta = {name: attrs}
                self.result(FEX, 2, reason)
                self.assertFalse(self.tree.opened)

    def test_no_runtime_lookup_from_external_strings(self):
        self.files["/rules/guest"] = RULE.replace(b"/private", b"/private/..")
        self.result(FEX, 2, "unsafe-path")
        self.result(["--binfmt", "/rules", "--rule", "../private"], 2, "invalid-rule-name")
        self.files[GAME] = pe()
        self.files["/tool/toolmanifest.vdf"] = VDF.replace(b"4185400", b"../private")
        self.result(PROTON, 2, "invalid-runtime")
        self.assertEqual(set(self.tree.opened), {GAME, "/rules/status", "/rules/guest",
                                                 "/tool/proton", "/tool/toolmanifest.vdf"})

    def test_replacement_during_read_is_not_a_static_match(self):
        real_read = self.tree.read

        def change(fd, limit):
            block = real_read(fd, limit)
            self.tree.meta[GAME] = {"st_ctime_ns": 2}
            return block
        self.tree.read = change
        self.result(FEX, 2, "changed")
        self.assertEqual(self.tree.opened, [GAME])

    def test_missing_volume_or_entry_are_distinct(self):
        self.assertEqual(self.result([], 2, "missing", ["--volume", "/gone", "--entry", "x"])["component"],
                         "volume")
        self.assertEqual(self.result([], 2, "missing", ["--volume", "/private", "--entry", "x"])["component"],
                         "game")

    def test_disappearing_manifest_is_not_a_custom_direct_tool(self):
        self.files[GAME] = pe()
        self.files["/tool/toolmanifest.vdf"] = VDF
        old_open = self.tree.open

        def disappear(name, flags, *, dir_fd=None):
            if name == "toolmanifest.vdf":
                raise FileNotFoundError("private")
            return old_open(name, flags, dir_fd=dir_fd)

        self.tree.open = disappear
        report = self.result(PROTON, 2, "changed")
        self.assertEqual(report["component"], "manifest")
        self.assertNotIn("runtime", report)

    def test_explicit_working_directory_stays_in_the_installation(self):
        self.files["/private/assets/data"] = b"never read"
        self.result(FEX + ["--workdir", ".\\assets\\"])
        self.result(FEX + ["--workdir", "."])
        self.result(FEX + ["--workdir", "../assets"], 2, "unsafe-path")
        self.result(FEX + ["--workdir", "/private"], 2, "unsafe-path")
        self.result(FEX + ["--workdir", "gone"], 2, "parent-missing")
        self.files[GAME] = pe()
        self.tree.denied.add("/private/assets/.")
        self.assertEqual(self.result(PROTON + ["--workdir", "assets"], 1, "search-denied")["route"],
                         "proton-arm64")
        self.tree.meta["/private/assets"] = dict(st_mode=stat.S_IFLNK)
        self.result(PROTON + ["--workdir", "assets"], 2, "unreadable-or-linked")
        self.assertNotIn("/private/assets/data", self.tree.opened)

    def test_truncated_manifest_is_incomplete_even_if_prefix_parses(self):
        self.files[GAME] = pe()
        name = "/tool/toolmanifest.vdf"
        self.files[name] = b"manifest {}"
        self.tree.meta[name] = {"st_size": 120}
        self.assertEqual(self.result(PROTON, 2, "short-read")["component"], "manifest")

    def test_binfmt_virtual_status_and_rule_can_report_zero_bytes(self):
        self.tree.meta.update({path: {"st_size": 0} for path in ("/rules/status", "/rules/guest")})
        self.assertEqual(self.result(FEX)["handler"], "path")

    def test_bad_launcher_never_invokes_shebang_or_reports_its_text(self):
        self.files[GAME] = pe()
        for script in (b"#!/private\r\nx", b"#!/\nx", b"private", b"#!private\nx"):
            self.files["/tool/proton"] = script
            self.result(PROTON, 2, "unknown-launcher")
        self.files["/tool/proton"] = SCRIPT
        self.files["/tool/toolmanifest.vdf"] = VDF
        self.files["/steamrt/_v2-entry-point"] = b"#!/private\n"
        self.assertEqual(self.result(PROTON + RUNTIME, 2, "empty-launcher")["component"], "runtime")


@unittest.skipUnless(sys.platform == "linux", "Linux dir_fd semantics")
class LinuxDescriptors(unittest.TestCase):
    def test_synthetic_local_volume(self):
        # Exercise the actual descriptor APIs with temporary data only.
        with tempfile.TemporaryDirectory() as name:
            root = Path(name)
            game = root / "game"
            game.write_bytes(elf())
            game.chmod(0o600)
            args = ["--volume", str(root), "--entry", "game"]
            self.assertEqual(probe["inspect"](args)["reason"], "no-execute-bits")
            (root / "alias").symlink_to("game")
            self.assertEqual(probe["inspect"](args[:-1] + ["alias"])["reason"], "linked-or-special")
            game.write_bytes(pe())
            self.assertEqual(probe["inspect"](args)["reason"], "need-selected-tool")
            (root / "proton").write_bytes(SCRIPT)
            (root / "proton").chmod(0o600)
            self.assertEqual(probe["inspect"](args + ["--proton", str(root)])["reason"], "no-execute-bits")


if __name__ == "__main__":
    unittest.main()
