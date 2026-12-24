"""Synthetic QA workspace, with no caller-provided filesystem paths."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import sys
import tempfile

_SUITE_DIR = str(Path(__file__).resolve().parent.parent)
if _SUITE_DIR not in sys.path:
    sys.path.insert(0, _SUITE_DIR)
from safe_fs_guard import SafetyViolationError, is_forbidden_delete_path

HERE = Path(__file__).absolute().parent
PRODUCTS = ("emulation", "store", "wine")
FILES = ("catalog.json", "state.json", "shortcuts.json")
MANIFEST = "manifest.json"
SOURCE = "agy-test-synthetic"
LIMIT = 64 * 1024
ID = re.compile(r"agy-test-[a-z0-9-]+\Z")


class GateError(RuntimeError):
    """The workspace or operation is outside the synthetic fixture contract."""


def encode(value):
    return (json.dumps(value, sort_keys=True, indent=2, ensure_ascii=True) + "\n").encode("ascii")


def digest(data):
    return {"bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}


def _safe_stat(info, predicate):
    return predicate(info.st_mode) and not (
        getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
    )


def _identity(info):
    return info.st_dev, info.st_ino


def _plain_file(path):
    info = path.lstat()
    if not _safe_stat(info, stat.S_ISREG) or info.st_nlink != 1:
        raise GateError("non-regular, linked or reparse fixture entry")
    return info


def _read(path):
    before = _plain_file(path)
    if before.st_size > LIMIT:
        raise GateError("fixture entry exceeds size limit")
    fd = os.open(path, os.O_RDONLY | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0))
    with os.fdopen(fd, "rb") as stream:
        opened = os.fstat(stream.fileno())
        if not _safe_stat(opened, stat.S_ISREG) or opened.st_nlink != 1 or _identity(opened) != _identity(before):
            raise GateError("fixture entry changed during open")
        data = stream.read(LIMIT + 1)
    after = _plain_file(path)
    if len(data) != before.st_size or len(data) > LIMIT or (
        _identity(after), after.st_mtime_ns, after.st_size
    ) != (_identity(before), before.st_mtime_ns, before.st_size):
        raise GateError("fixture entry changed during read")
    return data


def _directory(path):
    for component in (*reversed(path.parents), path):
        if not _safe_stat(component.lstat(), stat.S_ISDIR):
            raise GateError("linked, redirected or non-directory fixture path")
    return path.lstat()


def sample():
    _directory(HERE)
    data = json.loads(_read(HERE / "sample.json"))
    if data["schema"] != 1 or data["source"] != SOURCE:
        raise GateError("invalid synthetic sample identity")
    if set(data["catalog"]) != set(PRODUCTS) or set(data["state"]) != set(PRODUCTS):
        raise GateError("unexpected product in sample")
    for product in PRODUCTS:
        entries = data["catalog"][product]
        by_id = {row["id"]: row["versions"] for row in entries}
        if len(entries) != len(by_id) or any(not ID.fullmatch(key) for key in by_id):
            raise GateError("unexpected sample identifier")
        if any(version not in by_id.get(key, ()) for key, version in data["state"][product]["installed"].items()):
            raise GateError("installed sample not in catalog")
    for row in data["shortcuts"]:
        if (
            row["launchable"] is not False
            or not ID.fullmatch(row["id"])
            or not ID.fullmatch(row["app"])
            or row["product"] not in ("store", "emulation")
            or row["origin"] not in ("plugin", "user-fixture")
            or row["argv"] not in ([], [row["app"], "--fixture-only"])
            or row["app"] not in data["state"][row["product"]]["installed"]
        ):
            raise GateError("unexpected or executable shortcut sample")
    return data


class FixtureGate:
    """Owns a fresh child beside these sources; never read an existing data root."""

    def __init__(self):
        data = sample()
        self._baseline = {name: encode(data[name[:-5]]) for name in FILES}
        self._manifest = encode({
            "source": SOURCE, "schema": 1,
            "files": {name: digest(content) for name, content in self._baseline.items()},
        })
        self._root = Path(tempfile.mkdtemp(prefix="agy-test-run-", dir=HERE))
        self._root_id = _identity(_directory(self._root))
        for name, content in {**self._baseline, MANIFEST: self._manifest}.items():
            self._assert_root()
            with (self.root / name).open("xb") as stream:
                stream.write(content)
        self.verify()

    @property
    def root(self):
        return self._root

    def _assert_root(self):
        if self.root.parent != HERE or not self.root.name.startswith("agy-test-run-"):
            raise GateError("fixture workspace outside its designated parent")
        if _identity(_directory(self.root)) != self._root_id:
            raise GateError("fixture workspace identity changed")

    def _inspect(self):
        self._assert_root()
        names = {entry.name for entry in self.root.iterdir()}
        if MANIFEST not in names or names - {MANIFEST, *FILES}:
            raise GateError("missing marker or unexpected file; no restore or cleanup")
        if _read(self.root / MANIFEST) != self._manifest:
            raise GateError("fixture manifest changed; no restore or cleanup")
        return {name: _read(self.root / name) for name in FILES if name in names}

    def _replace(self, name, content):
        self._assert_root()
        if name not in FILES or len(content) > LIMIT:
            raise GateError("invalid fixture write")
        fd, created = tempfile.mkstemp(prefix="agy-test-write-", dir=self.root)
        staging = Path(created)
        try:
            with os.fdopen(fd, "wb") as stream:
                stream.write(content)
            self._assert_root()
            _plain_file(staging)
            os.replace(staging, self.root / name)
        finally:
            self._assert_root()
            staging.unlink(missing_ok=True)

    def read_json(self, name):
        if name not in FILES:
            raise GateError("unknown fixture asset")
        return json.loads(self._inspect()[name])

    def write_json(self, name, value):
        self._inspect()
        if name not in ("state.json", "shortcuts.json"):
            raise GateError("fixture update limited to synthetic state and shortcut records")
        self._replace(name, encode(value))

    def verify(self):
        observed = self._inspect()
        if observed != self._baseline:
            raise GateError("fixture bytes differ from snapshot")
        return {name: digest(data) for name, data in observed.items()}

    def restore(self):
        observed = self._inspect()  # Check all entries before changing any of them.
        for name, original in self._baseline.items():
            if observed.get(name) != original:
                self._replace(name, original)
        return self.verify()

    def close(self):
        self.verify()
        for name in (*FILES, MANIFEST):
            self._assert_root()
            target = self.root / name
            if is_forbidden_delete_path(target):
                raise SafetyViolationError(f"FORBIDDEN_DELETE_PREFIX: refusing fixture close unlink on '{target}'")
            _plain_file(target)
            target.unlink()
        self._assert_root()
        self.root.rmdir()  # Refuse a nonempty directory; never recurse.

    def __enter__(self):
        return self

    def __exit__(self, exc_type, exc_value, traceback):
        self.restore()
        self.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("validate-sample", "rehearse-restore"))
    action = parser.parse_args().action
    if action == "validate-sample":
        sample()
        result = {"fixture_sample_valid": True}
    else:
        with FixtureGate() as run:
            before = run.verify()
            state = run.read_json("state.json")
            state["store"]["installed"].clear()
            run.write_json("state.json", state)
            after = run.restore()
            result = {"fixture_restore_verified": before == after, "files": after}
    print(json.dumps({"source": SOURCE, "device_qa": "not_run", **result}, sort_keys=True))


if __name__ == "__main__":
    main()
