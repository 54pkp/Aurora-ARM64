"""Bounded, read-only checks for single-member gzip / POSIX or basic GNU tar.

No tar extraction, archive path lookup on disk, external tools or package policy.
Only the minimal local PAX extensions emitted for long / UTF-8 names are accepted.
"""

import hashlib
import os
import re
import stat
import unicodedata
import zlib
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path, PureWindowsPath
from typing import Dict


BLOCK = 512
CHUNK = 64 * 1024
ZERO = bytes(BLOCK)


class ArchiveError(ValueError):
    """A fixed code, without local filenames, archive paths or payload text."""

    def __init__(self, code):
        super().__init__(code)
        self.code = code


def _require(condition, code):
    if not condition:
        raise ArchiveError(code)


@dataclass(frozen=True)
class Limits:
    max_compressed_bytes: int = 512 * 2**20
    max_expanded_bytes: int = 2 * 2**30
    max_file_bytes: int = 512 * 2**20
    max_members: int = 16384


@dataclass(frozen=True)
class Member:
    name: str
    kind: str
    mode: int
    size: int
    linkname: str
    target: str
    sha256: str
    head: bytes
    uid: int
    gid: int
    mtime: int
    uname: str
    gname: str


@dataclass(frozen=True)
class Archive:
    sha256: str
    compressed_bytes: int
    expanded_bytes: int
    members: Dict[str, Member]


def _reserved(part):
    base = part.split(".", 1)[0].rstrip(" ").upper()
    return base in {"CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "CLOCK$"} or bool(
        re.fullmatch(r"(?:COM|LPT)[0-9¹²³]", base)
    )


def _local_path(path):
    raw = os.fspath(path)
    _require(isinstance(raw, str) and raw and "\0" not in raw, "local_path")
    win = PureWindowsPath(raw)
    # Reject UNC/device prefixes and alternate data streams before any filesystem call.
    _require(not raw.replace("\\", "/").startswith("//"), "local_path")
    if win.drive:
        _require(os.name == "nt" and re.fullmatch("[A-Za-z]:", win.drive)
                 and win.root, "local_path")
    elif os.name == "nt":
        _require(not win.root, "local_path")
    for part in win.parts[1 if win.anchor else 0:]:
        _require(":" not in part and part != ".." and not part.endswith((" ", "."))
                 and not _reserved(part), "local_path")
    file = Path(raw)
    _require(".." not in file.parts, "local_path")
    return file if file.is_absolute() else Path.cwd() / file


def _regular_file(file, maximum):
    # lstat each component in order: never intentionally follow a redirecting parent.
    for node in (*reversed(file.parents), file):
        meta = os.lstat(node)
        _require(not stat.S_ISLNK(meta.st_mode) and not (
            getattr(meta, "st_file_attributes", 0) & getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400)
        ), "local_link")
        if node != file:
            _require(stat.S_ISDIR(meta.st_mode), "local_path")
    _require(stat.S_ISREG(meta.st_mode), "local_type")
    _require(meta.st_nlink == 1, "local_link")
    _require(meta.st_size <= maximum, "compressed_limit")
    return meta


def _same_file(first, second):
    _require(os.path.samestat(first, second) and stat.S_ISREG(second.st_mode)
             and second.st_nlink == 1
             and first.st_size == second.st_size
             and first.st_mtime_ns == second.st_mtime_ns
             and first.st_ctime_ns == second.st_ctime_ns, "local_changed")


@contextmanager
def open_local_file(path, max_bytes):
    """Open one local regular file once. Callers should also bound each read."""
    _require(type(max_bytes) is int and max_bytes > 0, "invalid_limit")
    try:
        file = _local_path(path)
        first = _regular_file(file, max_bytes)
        flags = os.O_RDONLY | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0)
        fd = os.open(file, flags | getattr(os, "O_NONBLOCK", 0))
        try:
            stream = os.fdopen(fd, "rb")
        except BaseException:
            os.close(fd)
            raise
        with stream:
            _same_file(first, os.fstat(fd))
            yield stream
            _same_file(first, os.fstat(fd))
            _same_file(first, _regular_file(file, max_bytes))
    except (OSError, UnicodeError, OverflowError):
        raise ArchiveError("local_io") from None


class _Stream:
    """Bound the decompressor itself, including tar headers, gaps and final padding."""

    def __init__(self, fp, limits):
        self.fp = fp
        self.limits = limits
        self.digest = hashlib.sha256()
        self.compressed = self.expanded = 0
        self.pending = bytearray()
        self.chunks = self._inflate()

    def _inflate(self):
        decoder = zlib.decompressobj(16 + zlib.MAX_WBITS)
        while True:
            block = self.fp.read(CHUNK)
            if not block:
                _require(decoder.eof, "gzip_truncated")
                return
            self.compressed += len(block)
            _require(self.compressed <= self.limits.max_compressed_bytes, "compressed_limit")
            _require(not decoder.eof, "gzip_trailing")
            self.digest.update(block)
            while block:
                left = self.limits.max_expanded_bytes - self.expanded
                try:
                    data = decoder.decompress(block, min(CHUNK, left + 1))
                except zlib.error:
                    raise ArchiveError("gzip_invalid") from None
                _require(not decoder.unused_data, "gzip_trailing")
                _require(len(data) <= left, "expanded_limit")
                self.expanded += len(data)
                block = decoder.unconsumed_tail
                if data:
                    yield data

    def take(self, length, *, allow_eof=False):
        while len(self.pending) < length:
            chunk = next(self.chunks, None)
            if chunk is None:
                if allow_eof and not self.pending:
                    return b""
                raise ArchiveError("tar_truncated")
            self.pending.extend(chunk)
        data = bytes(self.pending[:length])
        del self.pending[:length]
        return data

    def padding(self, size):
        _require(not any(self.take(-size % BLOCK)), "tar_padding")

    def finish(self):
        _require(self.take(BLOCK) == ZERO, "tar_end")
        # The packer pads the final 20-block record. Also accept an exact two-block end.
        count = 0
        while True:
            block = self.take(BLOCK, allow_eof=True)
            if not block:
                break
            count += 1
            _require(block == ZERO and count < 20, "tar_trailing")
        _require(not count or self.expanded % (20 * BLOCK) == 0, "tar_trailing")


def _text(field):
    value, _, padding = field.partition(b"\0")
    _require(not any(padding), "tar_field")
    try:
        decoded = value.decode("utf-8")
    except UnicodeError:
        raise ArchiveError("tar_encoding") from None
    _require(decoded.isprintable(), "tar_field")
    return decoded


def _octal(field):
    _require(re.fullmatch(rb" *[0-7]+[ \0]*", field), "tar_number")
    return int(field.rstrip(b" \0"), 8)


def _header(block):
    # CI uses GNU tar. Its extended area overlaps the POSIX pathname prefix.
    # Accept ordinary GNU entries only, never sparse metadata or long-name records.
    if block[257:265] == b"ustar  \0":
        _require(not any(block[345:]) and block[156:157] != b"x", "tar_format")
    else:
        _require(block[257:265] == b"ustar\x0000" and not any(block[500:]), "tar_format")
    checksum = sum(block[:148]) + 8 * 32 + sum(block[156:])
    _require(_octal(block[148:156]) == checksum, "tar_checksum")
    for field in (block[329:337], block[337:345]):
        _require(not any(field) or _octal(field) == 0, "tar_device")
    name, prefix = _text(block[:100]), _text(block[345:500])
    _require(name, "tar_path")
    mode = _octal(block[100:108])
    _require(mode <= 0o777, "tar_mode")
    return (
        prefix + "/" + name if prefix else name,
        block[156:157], _text(block[157:257]), _octal(block[124:136]), mode,
        _octal(block[108:116]), _octal(block[116:124]), _octal(block[136:148]),
        _text(block[265:297]), _text(block[297:329]),
    )


def _pax(data):
    result = {}
    while data:
        digits, sep, _ = data.partition(b" ")
        _require(sep and re.fullmatch(rb"[1-9][0-9]{0,3}", digits), "pax_length")
        size = int(digits)
        _require(len(digits) + 3 < size <= len(data) and data[size - 1] == 10, "pax_length")
        key, sep, value = data[len(digits) + 1:size - 1].partition(b"=")
        _require(sep and key in (b"path", b"linkpath") and key not in result
                 and value and b"\0" not in value, "pax_field")
        result[key] = _text(value)
        data = data[size:]
    return result


def _effective(raw, overrides, key):
    if key not in overrides:
        return raw
    value = overrides[key]
    # Python's PAX writer emits this exact fallback. Disallow hidden aliases.
    _require(value.encode("ascii", "replace")[:100] == raw.encode("utf8"), "pax_alias")
    return value


def _parts(path):
    _require(0 < len(path.encode("utf8")) <= 1024, "tar_path")
    parts = path.split("/")
    _require(len(parts) <= 32, "tar_path")
    for part in parts:
        _require(part and part not in (".", "..") and len(part.encode("utf8")) <= 255
                 and part == part.strip() and not part.endswith(".")
                 and not _reserved(part) and unicodedata.normalize("NFKC", part) == part
                 and all(c.isalnum() or c in " ._+-@,=()" for c in part), "tar_path")
    return parts


def _target(parts, link):
    _require(len(parts) > 1 and len(link.encode("utf8")) <= 1024
             and link.count("/") < 32, "tar_link")
    parent = parts[:-1]
    # Only a leading sequence of '..' is allowed. Never step above the package root
    # or collapse a potentially non-directory component such as 'other-link/..'.
    while link.startswith("../"):
        _require(len(parent) > 1, "tar_link")
        parent.pop()
        link = link[3:]
    return "/".join(parent + _parts(link))


def _file_data(stream, size, header_size):
    digest = hashlib.sha256()
    head = b""
    while size:
        data = stream.take(min(CHUNK, size))
        if not head:
            head = data[:header_size]
        digest.update(data)
        size -= len(data)
    return digest.hexdigest(), head


def _members(stream, extended_headers):
    records, folded = {}, set()
    overrides = {}
    while True:
        block = stream.take(BLOCK)
        if block == ZERO:
            _require(records and not overrides, "tar_end")
            stream.finish()
            break
        _require(len(records) < stream.limits.max_members, "member_limit")
        name, flag, link, size, mode, uid, gid, mtime, uname, gname = _header(block)
        if flag == b"x":
            _require(not overrides and name == "././@PaxHeader" and 0 < size <= 4096
                     and not any((link, mode, uid, gid, mtime, uname, gname)), "pax_header")
            overrides = _pax(stream.take(size))
            stream.padding(size)
            continue
        kind = {b"0": "file", b"\0": "file", b"5": "dir", b"2": "symlink"}.get(flag)
        _require(kind is not None, "tar_type")
        name = _effective(name, overrides, b"path")
        link = _effective(link, overrides, b"linkpath")
        overrides = {}
        if kind == "dir" and name.endswith("/"):
            name = name[:-1]
        parts = _parts(name)
        key = name.casefold()
        _require(key not in folded, "tar_duplicate")
        folded.add(key)
        _require(size <= stream.limits.max_file_bytes, "file_limit")
        _require(kind == "file" or size == 0, "tar_size")
        _require(bool(link) == (kind == "symlink"), "tar_link")
        target = _target(parts, link) if link else ""
        # Only the named files need more than the usual 64 bytes. No extra
        # decompression, extraction or second pass through the archive.
        prefix = CHUNK if name in extended_headers else 64
        digest, head = _file_data(stream, size, prefix) if kind == "file" else ("", b"")
        stream.padding(size)
        records[name] = Member(name, kind, mode, size, link, target, digest, head,
                               uid, gid, mtime, uname, gname)

    # Validate the complete namespace independent of header order.
    for name, item in records.items():
        parent = name.rpartition("/")[0]
        if parent:
            _require(parent in records and records[parent].kind == "dir", "tar_parent")
        if item.target:
            _require(item.target in records and records[item.target].kind == "file", "tar_target")
    return records


def inspect_archive(path, expected_sha256, *, limits=Limits(), extended_headers=()):
    _require(type(extended_headers) is tuple and len(extended_headers) <= 2 and
             all(type(n) is str and 0 < len(n) <= 1024 for n in extended_headers),
             "invalid_header_limit")
    """Validate one local tar.gz in a single pass. Return metadata only on full success."""
    _require(isinstance(expected_sha256, str)
             and re.fullmatch("[a-f0-9]{64}", expected_sha256), "digest_format")
    _require(isinstance(limits, Limits) and all(
        type(value) is int and value > 0 for value in vars(limits).values()
    ), "invalid_limit")
    with open_local_file(path, limits.max_compressed_bytes) as fp:
        stream = _Stream(fp, limits)
        members = _members(stream, extended_headers)
        digest = stream.digest.hexdigest()
        _require(digest == expected_sha256, "digest_mismatch")
        _require(stream.compressed == os.fstat(fp.fileno()).st_size, "local_changed")
    return Archive(digest, stream.compressed, stream.expanded, members)
