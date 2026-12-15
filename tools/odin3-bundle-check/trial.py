"""A03/A06 offline rehearsal. Only create known, non-executable fixtures.

run_trial accepts one new sandbox name. No archive, existing installation,
account, environment override or command is accepted. Keep the sandbox for
inspection. A fresh invocation must supply a different path.
"""

import errno
import gzip
import hashlib
import io
import tarfile
import ntpath
import os
import re
import secrets
import stat
from contextlib import ExitStack
from pathlib import Path, PureWindowsPath

from archive_guard import Limits, inspect_archive


def _require(condition, message):
    if not condition:
        raise ValueError(message)


def _sandbox_path(value):
    raw = os.fspath(value)
    _require(isinstance(raw, str) and "\x00" not in raw, "invalid sandbox path")
    _require(not raw.replace("\\", "/").startswith("//"), "network or device path")
    path = Path(raw)
    _require(path.is_absolute(), "sandbox must be absolute")
    if os.name == "nt":
        _require(re.fullmatch("[a-zA-Z]:", path.drive), "local drive required")
    else:
        _require(path.parts[1:2] not in (("dev",), ("proc",), ("sys",)),
                 "device or system path")
    for part in path.parts[1:]:
        reserved = (ntpath.isreserved(part) if hasattr(ntpath, "isreserved")
                    else PureWindowsPath(part).is_reserved())
        _require(
            not part.endswith((" ", "."))
            and not any(c in part for c in '\\:*?"<>|')
            and not reserved,
            "unsafe sandbox component",
        )
    _require(re.fullmatch("odin3-bundle-trial-[A-Za-z0-9-]+", path.name),
             "expected odin3-bundle-trial- followed by letters, digits or hyphens")
    return path


def _check_type(info, *, directory):
    reparse = getattr(info, "st_file_attributes", 0) & getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400)
    valid = stat.S_ISDIR(info.st_mode) if directory else (
        stat.S_ISREG(info.st_mode) and info.st_nlink == 1
    )
    _require(valid and not reparse, "unsafe sandbox entry")


class _Tree:
    """Pin POSIX directories without following links. Recheck identities on
    Windows where Python 3.9 has no dir_fd support. Use a private parent.
    """

    def __init__(self, stack, sandbox):
        self.stack = stack
        self.dirs = {}
        self.files = {}
        for parent in reversed(sandbox.parents):
            self._directory(parent, create=False)
        self._directory(sandbox, create=True)
        self.root = self.mkdir(sandbox / ("run-" + secrets.token_hex(8)))

    def _at(self, path):
        if path.parent == path:
            return path, None
        parent = path.parent
        descriptor = self.dirs[parent][1]
        if descriptor is not None:
            return path.name, descriptor
        for folder in (*reversed(parent.parents), parent):
            info = folder.lstat()
            _check_type(info, directory=True)
            _require(os.path.samestat(self.dirs[folder][0], info), "directory changed")
        return path, None

    def _directory(self, path, *, create):
        name, parent = self._at(path)
        if create:
            os.mkdir(name, mode=0o700, dir_fd=parent)
        info = os.lstat(name, dir_fd=parent)
        _check_type(info, directory=True)
        fd = None
        if os.name == "posix":
            flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
            fd = os.open(name, flags, dir_fd=parent)
            self.stack.callback(os.close, fd)
            _require(os.path.samestat(info, os.fstat(fd)), "directory changed")
            if create:
                _require(not info.st_mode & 0o077, "sandbox is not private")
        self.dirs[path] = (info, fd)

    def mkdir(self, path):
        self._directory(path, create=True)
        return path

    def write(self, path, data):
        name, parent = self._at(path)
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_BINARY", 0)
        fd = os.open(name, flags, 0o600, dir_fd=parent)
        with os.fdopen(fd, "wb") as dst:
            _require(dst.write(data) == len(data), "short fixture write")
            dst.flush()
            os.fsync(fd)
            self.files[path] = os.fstat(fd)

    def _known_file(self, path):
        name, parent = self._at(path)
        info = os.lstat(name, dir_fd=parent)
        _check_type(info, directory=False)
        _require(os.path.samestat(info, self.files[path]), "fixture changed")
        return name, parent

    def read(self, path):
        name, parent = self._known_file(path)
        flags = os.O_RDONLY | getattr(os, "O_BINARY", 0)
        if os.name == "posix":
            flags |= os.O_NOFOLLOW | os.O_NONBLOCK
        fd = os.open(name, flags, dir_fd=parent)
        with os.fdopen(fd, "rb") as src:
            info = os.fstat(fd)
            _check_type(info, directory=False)
            _require(os.path.samestat(info, self.files[path]), "fixture changed")
            return src.read(256)

    def replace_marker(self, pending, marker):
        _require(pending.parent == marker.parent == self.root, "unsafe marker path")
        src, src_fd = self._known_file(pending)
        dst, dst_fd = self._known_file(marker)
        os.replace(src, dst, src_dir_fd=src_fd, dst_dir_fd=dst_fd)
        self.files[marker] = self.files.pop(pending)
        if dst_fd is not None:
            os.fsync(dst_fd)


class _Injected(Exception):
    """Only expected model failures are caught by the rehearsal."""


class _Trial:
    # Mimic the private bundle layout using inert bytes, never real binaries.
    CONTENTS = ("aurora.fixture", "libexec/aurora-html-helper.fixture")
    PROFILE = {"account.fixture": b"synthetic-id\n", "settings.fixture": b"zh-CN\n"}
    MARKERS = {"old": b"old\n", "new": b"new\n"}

    def __init__(self, tree):
        self.tree = tree
        self.root = tree.root
        self.history = []
        self.held = False
        self.profile = tree.mkdir(self.root / "profile")
        for name, data in self.PROFILE.items():
            tree.write(self.profile / name, data)
        self._stage("old")
        for marker in ("current", "confirmed"):
            tree.write(self.root / marker, self.MARKERS["old"])

    def _payload(self, version, component):
        return f"fixture {version} {component}\n".encode("ascii")

    def _fixture_archive(self, version):
        """Unpack only internally generated short text into memory.

        No user path or package enters this routine. The same bounded parser
        scans every header and byte. Never pass archive paths to file APIs.
        """
        buf = io.BytesIO()
        with tarfile.open(mode="w", fileobj=buf, format=tarfile.USTAR_FORMAT) as out:
            for name in ("Aurora", "Aurora/libexec"):
                entry = tarfile.TarInfo(name)
                entry.type, entry.mode = tarfile.DIRTYPE, 0o700
                out.addfile(entry)
            for name in self.CONTENTS:
                data = self._payload(version, name)
                entry = tarfile.TarInfo("Aurora/" + name)
                entry.size, entry.mode = len(data), 0o600
                out.addfile(entry, io.BytesIO(data))
        raw = gzip.compress(buf.getvalue(), mtime=0)
        path = self.root / (version + ".tar.gz")
        self.tree.write(path, raw)
        archive = inspect_archive(path, hashlib.sha256(raw).hexdigest(),
                                  limits=Limits(4096, 16384, 64, 4))
        _require(len(archive.members) == 4, "unexpected fixture layout")
        result = {}
        for component in self.CONTENTS:
            m = archive.members["Aurora/" + component]
            # head contains the complete short text, never a prefix to execute.
            _require(m.kind == "file" and m.size == len(m.head) and
                     m.head == self._payload(version, component), "bad synthetic member")
            result[component] = m.head
        return result

    def _stage(self, version, *, failure=None):
        payloads = self._fixture_archive(version)
        bundle = self.tree.mkdir(self.tree.mkdir(self.root / version) / "Aurora")
        self.tree.mkdir(bundle / "libexec")
        for component in self.CONTENTS:
            data = payloads[component]
            if failure == "no-space":
                self.tree.write(bundle / component, data[:4])
                raise _Injected(errno.ENOSPC)
            if failure == "corrupt":
                data = b"damaged fixture\n"
            self.tree.write(bundle / component, data)

    def _ready(self, version):
        bundle = self.root / version / "Aurora"
        return all(
            self.tree.read(bundle / item) == self._payload(version, item)
            for item in self.CONTENTS
        )

    def _marker(self, name):
        raw = self.tree.read(self.root / name)
        for version, expected in self.MARKERS.items():
            if raw == expected:
                return version
        raise ValueError("unknown trial marker")

    def _publish(self, name, version, *, interrupt=False):
        _require(self._ready(version), "candidate fixture unavailable")
        pending = self.root / (name + ".pending-" + secrets.token_hex(8))
        self.tree.write(pending, self.MARKERS[version])
        if interrupt:
            raise _Injected("before-replace")
        self.tree.replace_marker(pending, self.root / name)
        _require(self._marker(name) == version, "marker replacement failed")

    def _session(self, *, crash=False, web=True):
        """Pure state transitions. Never acquire a device or start a process."""
        _require(not self.held and self._ready(self._marker("current")),
                 "session fixture unavailable")
        self.held = True
        try:
            if crash:
                raise _Injected("startup-failed")
            return "ready" if web else "local-library"
        finally:
            self.held = False

    def _recover(self, *, unavailable=False):
        confirmed = self._marker("confirmed")
        if self._marker("current") != confirmed:
            self._publish("current", confirmed)
        if unavailable:
            return "desktop"
        _require(self._session() == "ready", "recovery failed")
        return confirmed

    def _record(self, case, result, active="old"):
        if case == "old-unavailable":
            _require(active == "desktop", "missing desktop fallback")
        elif case in ("retry", "web-unavailable"):
            _require(active == "new", "trial update not active")
        else:
            _require(active == "old", "missing old-version fallback")
        expected = "old" if active == "desktop" else active
        _require(self._marker("current") == self._marker("confirmed") == expected,
                 "unexpected version after transition")
        _require(self._ready("old") and self._ready(expected), "old fixture changed")
        for name, data in self.PROFILE.items():
            _require(self.tree.read(self.profile / name) == data, "profile fixture changed")
        _require(not self.held, "simulated resource leak")
        self.history.append({"case": case, "active": active, "result": result})

    def run(self):
        try:
            return self._scenarios()
        except (OSError, ValueError, KeyboardInterrupt):
            # Real I/O failure or cancellation during the rehearsal. Keep the
            # confirmed marker authoritative even if best-effort repair fails.
            try:
                confirmed = self._marker("confirmed")
                if self._marker("current") != confirmed:
                    self._publish("current", confirmed)
            except (OSError, ValueError):
                pass
            raise

    def _scenarios(self):
        self._record("baseline", self._session())
        try:
            self._stage("partial", failure="no-space")
        except _Injected as error:
            _require(error.args == (errno.ENOSPC,), "unexpected staging failure")
            self._record("no-space", "partial-ignored", self._recover())
        else:
            raise ValueError("missing staging failure")

        self._stage("damaged", failure="corrupt")
        _require(not self._ready("damaged"), "invalid candidate accepted")
        self._record("corrupt", "rejected", self._recover())
        self._stage("new")
        try:
            self._publish("current", "new", interrupt=True)
        except _Injected as error:
            _require(error.args == ("before-replace",), "unexpected interruption")
            self._record("interrupted-before", "pending-ignored", self._recover())
        else:
            raise ValueError("missing interruption")

        # Lose all transient intent after publishing but before confirmation.
        # Recovery consults the persisted pair, never a pending filename.
        self._publish("current", "new")
        self._record("interrupted-after", "restored", self._recover())
        for unavailable in (False, True):
            self._publish("current", "new")
            try:
                self._session(crash=True)
            except _Injected as error:
                _require(error.args == ("startup-failed",), "unexpected session failure")
                active = self._recover(unavailable=unavailable)
                if unavailable:
                    self._record("old-unavailable", "desktop-fallback", active)
                else:
                    self._record("abnormal-exit", "restored", active)
            else:
                raise ValueError("missing session failure")

        self._publish("current", "new")
        _require(self._session() == "ready", "retry failed")
        self._publish("confirmed", "new")
        self._record("retry", "confirmed", "new")
        result = self._session(web=False)
        _require(result == "local-library", "web fallback unavailable")
        self._record("web-unavailable", result, "new")
        self._publish("current", "old")
        _require(self._session() == "ready", "rollback failed")
        self._publish("confirmed", "old")
        self._record("explicit-rollback", "confirmed")
        return {
            "scope": "synthetic",
            "scenarios": self.history,
            "old_preserved": True,
            "account_preserved": True,
            "settings_preserved": True,
            "resources_released": not self.held,
            "rollback": self._marker("current"),
            "executed": False,
        }


def run_trial(sandbox):
    """Run all synthetic transitions inside one explicitly named new directory."""
    try:
        path = _sandbox_path(sandbox)
        with ExitStack() as stack:
            return _Trial(_Tree(stack, path)).run()
    except FileExistsError:
        raise ValueError("sandbox or fixture already exists") from None
    except (OSError, TypeError, OverflowError):
        raise ValueError("sandbox operation failed") from None
