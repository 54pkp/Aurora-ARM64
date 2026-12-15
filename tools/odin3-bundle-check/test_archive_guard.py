"""Synthetic-only regression tests. No real package, display or deployed paths."""

import gzip
import hashlib
import io
import os
from pathlib import Path
import random
import stat
import sys
import tarfile
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
from archive_guard import ArchiveError, Limits, inspect_archive, open_local_file


def sha(data):
    return hashlib.sha256(data).hexdigest()


def entry(name, data=b"", *, kind=b"0", link="", mode=0o644, **fields):
    item = tarfile.TarInfo(name)
    item.type, item.mode, item.size, item.linkname = kind, mode, len(data), link
    for key, value in fields.items():
        setattr(item, key, value)
    return item, data


def folder(name):
    return entry(name, kind=b"5", mode=0o755)


def link(name, dest):
    return entry(name, kind=b"2", mode=0o755, link=dest)


def tar(*entries, fmt=tarfile.PAX_FORMAT):
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode="w|", format=fmt) as writer:
        for item, data in entries:
            writer.addfile(item, io.BytesIO(data))
    return out.getvalue()


def fix_header(raw, start, value, offset=0):
    block = bytearray(raw)
    block[offset + start:offset + start + len(value)] = value
    block[offset + 148:offset + 156] = b" " * 8
    checksum = sum(block[offset:offset + 512])
    block[offset + 148:offset + 156] = ("%06o" % checksum).encode("ascii") + b"\0 "
    return bytes(block)


class GuardTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.path = Path(temp.name) / "sample.tar.gz"
        self.raw = tar(folder("root"), entry("root/a", b"data"))

    def inspect(self, packed, **kwargs):
        self.path.write_bytes(packed)
        return inspect_archive(self.path, sha(packed), **kwargs)

    def reject(self, packed, code=None, **kwargs):
        with self.assertRaises(ArchiveError) as caught:
            self.inspect(packed, **kwargs)
        error = caught.exception
        self.assertRegex(error.code, r"^[a-z_]+$")
        self.assertEqual(str(error), error.code)
        if code:
            self.assertEqual(error.code, code)

    def reject_tar(self, raw, code=None, **kwargs):
        self.reject(gzip.compress(raw), code, **kwargs)

    def test_supported_headers_and_metadata(self):
        payload = bytes(range(256)) * 600
        for fmt in (tarfile.GNU_FORMAT, tarfile.USTAR_FORMAT, tarfile.PAX_FORMAT):
            with self.subTest(fmt=fmt):
                raw = tar(folder("root"), entry(
                    "root/app", payload, uid=501, gid=502, mtime=12345, mode=0o755,
                    uname="builder", gname="group",
                ), fmt=fmt)
                packed = gzip.compress(raw)
                result = self.inspect(packed)
                self.assertEqual(result.sha256, sha(packed))
                self.assertEqual(result.compressed_bytes, len(packed))
                self.assertEqual(result.expanded_bytes, len(raw))
                self.assertEqual(list(result.members), ["root", "root/app"])
                self.assertEqual(result.members["root"].kind, "dir")
                f = result.members["root/app"]
                self.assertEqual((f.uid, f.gid, f.mtime, f.mode), (501, 502, 12345, 0o755))
                self.assertEqual((f.uname, f.gname), ("builder", "group"))
                self.assertEqual((f.kind, f.size, f.head), ("file", len(payload), payload[:64]))
                self.assertEqual(f.sha256, sha(payload))
                self.assertEqual((f.linkname, f.target), ("", ""))

    def test_one_open_and_no_extraction(self):
        packed = gzip.compress(self.raw)
        self.path.write_bytes(packed)
        with patch("os.open", wraps=os.open) as opened:
            inspect_archive(self.path, sha(packed))
            self.assertEqual(opened.call_count, 1)
        self.assertEqual(list(self.path.parent.iterdir()), [self.path])

    def test_multiple_input_blocks_and_late_trailer(self):
        payload = random.Random(17).randbytes(3 * 65536 + 7)
        raw = tar(entry("large", payload), entry("last", b"final"))
        packed = gzip.compress(raw)
        self.assertGreater(len(packed), 3 * 65536)
        parsed = self.inspect(packed, limits=Limits(len(packed), len(raw), len(payload), 2))
        self.assertEqual(parsed.members["large"].sha256, sha(payload))
        self.assertEqual(parsed.members["last"].head, b"final")
        self.reject(packed[:-1], "gzip_truncated")
        self.reject(packed + b"\0", "gzip_trailing")

    def test_formal_style_pax_and_forward_link(self):
        root = "Aurora/webkit/usr/lib64"
        dest = "lib" + "x" * 105 + ".so.1"
        raw = tar(folder("Aurora"), folder("Aurora/webkit"), folder("Aurora/webkit/usr"),
                  folder(root), folder(root + "/子目录"),
                  link(root + "/子目录/lib.so", "../" + dest),
                  entry(root + "/" + dest, b"test"))
        result = self.inspect(gzip.compress(raw))
        item = result.members[root + "/子目录/lib.so"]
        self.assertEqual((item.kind, item.linkname, item.target),
                         ("symlink", "../" + dest, root + "/" + dest))
        self.assertEqual((item.head, item.sha256, item.size), (b"", "", 0))

    def test_ustar_prefix_and_out_of_order_directories(self):
        parent = "d" * 90
        path = parent + "/" + "x" * 50
        payload = tar(entry(path), folder(parent), fmt=tarfile.USTAR_FORMAT)
        parsed = self.inspect(gzip.compress(payload))
        self.assertEqual(parsed.members[path].sha256, sha(b""))

    def test_exact_limits_and_bounded_expansion(self):
        packed = gzip.compress(self.raw)
        exact = Limits(len(packed), len(self.raw), 4, 2)
        self.inspect(packed, limits=exact)
        for limits, code in (
            (Limits(max_compressed_bytes=len(packed) - 1), "compressed_limit"),
            (Limits(max_expanded_bytes=len(self.raw) - 1), "expanded_limit"),
            (Limits(max_file_bytes=3), "file_limit"),
            (Limits(max_members=1), "member_limit"),
            (Limits(max_members=True), "invalid_limit"),
            (Limits(max_compressed_bytes=0), "invalid_limit"),
        ):
            with self.subTest(limits=limits):
                self.reject(packed, code, limits=limits)
        large = tar(entry("data", b"A" * 2**20))
        self.reject_tar(large, "expanded_limit", limits=Limits(max_expanded_bytes=32768))

    def test_sha256_mismatch_and_encoding(self):
        packed = gzip.compress(self.raw)
        self.path.write_bytes(packed)
        for value in ("", sha(packed).upper(), "0" * 63, None, "0" * 64 + "\n"):
            with self.assertRaisesRegex(ArchiveError, "^digest_format$"):
                inspect_archive(self.path, value)
        with self.assertRaisesRegex(ArchiveError, "^digest_mismatch$"):
            inspect_archive(self.path, "0" * 64)

    def test_gzip_crc_size_truncation_and_trailing(self):
        packed = gzip.compress(self.raw)
        for end in (0, 1, 8, len(packed) // 2, len(packed) - 1):
            self.reject(packed[:end])
        for pos in (-8, -1):
            damaged = bytearray(packed)
            damaged[pos] ^= 1
            self.reject(damaged, "gzip_invalid")
        for suffix in (b"X", b"\0", gzip.compress(b""), packed):
            self.reject(packed + suffix, "gzip_trailing")

    def test_tar_end_and_padding(self):
        exact = self.raw[:5 * 512]
        self.inspect(gzip.compress(exact))
        for truncated in (b"", exact[:100], exact[:1025], exact[:-1], exact[:-512]):
            self.reject_tar(truncated)
        for suffix in (b"\0", bytes(512), self.raw, b"X" + bytes(511), bytes(10240)):
            self.reject_tar(exact + suffix)
        self.reject_tar(self.raw[:1028] + b"x" + self.raw[1029:], "tar_padding")
        self.reject_tar(tar(), "tar_end")

    def test_raw_header_rejections(self):
        self.reject_tar(b"X" + self.raw[1:], "tar_checksum")
        for start, data, code in (
            (0, b"dir\0x", "tar_field"), (0, b"\xff", "tar_encoding"),
            (100, b"0004755\0", "tar_mode"), (100, b"0001755\0", "tar_mode"),
            (108, b"123x5678", "tar_number"), (124, b"\x80", "tar_number"),
            (257, b"other", "tar_format"), (329, b"0000001\0", "tar_device"),
            (500, b"X", "tar_format"),
        ):
            with self.subTest(field=start):
                self.reject_tar(fix_header(self.raw, start, data), code)
        gnu = tar(entry("ok"), fmt=tarfile.GNU_FORMAT)
        self.reject_tar(fix_header(gnu, 345, b"X"), "tar_format")
        self.reject_tar(tar(entry("L" * 110), fmt=tarfile.GNU_FORMAT), "tar_type")

    def test_paths_and_conflicts(self):
        for name in ("/abs", "../escape", "a/../b", "a/./b", "a//b", "./file", "file/",
                     "bad\\name", "C:stream", "a:stream", "bad\nname", "NUL.txt", "com1",
                     "file.", " space", "space ", "ab\u200d", "a∕b", "Ａ", "~1", "x" * 256,
                     "/".join(["d"] * 33), "/".join(["a" * 220] * 5)):
            with self.subTest(path=name):
                self.reject_tar(tar(entry(name)))
        for items in (
            (entry("a"), entry("a")), (entry("a"), entry("A")),
            (folder("a"), entry("a")), (entry("missing/parent"),),
            (entry("a"), entry("a/b")), (entry("a/b"), entry("a")),
            (folder("r"), entry("r/b"), link("r/a", "b"), entry("r/a/sub")),
        ):
            with self.subTest(count=len(items)):
                self.reject_tar(tar(*items))

    def test_unsafe_links_and_special_types(self):
        for dest in ("", "/", "/root/a", "C:/a", "a\\b", "../root/a", "../other/a",
                     "./a", "b/../a", "a//b", "a/", ".", "..", "dir", "missing", "link"):
            with self.subTest(dest=dest):
                self.reject_tar(tar(folder("root"), entry("root/a"), folder("root/dir"),
                                    link("root/link", dest)))
        self.reject_tar(tar(folder("r"), entry("r/f"), link("r/a", "f"), link("r/b", "a")))
        self.reject_tar(tar(folder("r"), link("r/a", "b"), link("r/b", "a")))
        for flag in (b"1", b"3", b"4", b"6", b"7", b"S", b"g", b"K", b"L", b"V"):
            self.reject_tar(tar(entry("special", kind=flag)), "tar_type")
        self.reject_tar(tar(entry("regular", link="target")), "tar_link")
        self.reject_tar(tar(entry("dir", b"x", kind=b"5")), "tar_size")

    def test_pax_ambiguity_and_limits(self):
        for key, val in (("path", "../escape"), ("path", "safe"), ("size", "1"),
                         ("GNU.sparse.map", "0,1"), ("SCHILY.xattr.key", "value")):
            self.reject_tar(tar(entry("original", pax_headers={key: val})))
        self.reject_tar(tar(entry("x" * 4100)), "pax_header")
        raw = tar(entry("x" * 110))
        self.reject_tar(raw[:512] + b"000" + raw[515:], "pax_length")
        self.reject_tar(raw[:1024] + bytes(1024), "tar_end")
        self.reject_tar(raw[:1024] + raw, "pax_header")
        self.reject_tar(fix_header(raw, 0, b"z", 1024), "pax_alias")
        record = b"10 path=x\n" * 2
        duplicate = tar(entry("././@PaxHeader", record, kind=b"x", mode=0), entry("x"))
        self.reject_tar(duplicate, "pax_field")

    def test_local_path_screen_before_lookup(self):
        for raw in (r"\\host\share\file", r"\\?\C:\file", r"\\.\NUL", "C:relative",
                    "sidecar:stream", "CON.txt", "../path", "bad\0path", "data."):
            with self.subTest(raw=raw), patch("os.lstat", side_effect=AssertionError):
                with self.assertRaises(ArchiveError):
                    with open_local_file(raw, 8):
                        self.fail("unsafe file opened")

    def test_local_sidecar_and_mutation(self):
        self.path.write_bytes(b"abcd")
        with open_local_file(self.path, 4) as fp:
            self.assertFalse(fp.writable())
            self.assertEqual(fp.read(5), b"abcd")
        with self.assertRaisesRegex(ArchiveError, "compressed_limit"):
            with open_local_file(self.path, 3):
                self.fail("oversized file opened")
        with self.assertRaisesRegex(ArchiveError, "local_type"):
            with open_local_file(self.path.parent, 4):
                self.fail("directory opened")
        with self.assertRaisesRegex(ArchiveError, "local_changed"):
            with open_local_file(self.path, 8):
                self.path.write_bytes(b"updated")

    def test_ancestor_reparse_symlink_and_hardlink(self):
        self.path.write_bytes(b"data")
        real = os.lstat
        for node, overrides in (
            (self.path.parent, {"st_file_attributes": 0x400}),
            (self.path.parent, {"st_mode": stat.S_IFLNK}),
            (self.path, {"st_file_attributes": 0x400}),
            (self.path, {"st_mode": stat.S_IFLNK}),
            (self.path, {"st_nlink": 2}),
        ):
            def lookup(path):
                if path == node:
                    return SimpleNamespace(**dict({"st_mode": stat.S_IFREG}, **overrides))
                return real(path)

            with self.subTest(overrides=overrides), patch("os.lstat", side_effect=lookup):
                with self.assertRaisesRegex(ArchiveError, "^local_link$"):
                    with open_local_file(self.path, 8):
                        self.fail("redirected file opened")


if __name__ == "__main__":
    unittest.main()
