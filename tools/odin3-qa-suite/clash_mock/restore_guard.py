"""Byte-exact opaque snapshot, backup, and restoration guard for Clash QA (Python 3.9+).

Treats target files strictly as opaque bytes: never parses, logs, or emits
real subscription URLs, credentials, or user filenames in public receipts.
"""
from dataclasses import dataclass
import hashlib
import os
from pathlib import Path
import shutil
import stat
import sys
import tempfile
from typing import Dict, Iterable, List, Mapping, Optional, Sequence, Tuple, Union

_SUITE_DIR = str(Path(__file__).resolve().parent.parent)
if _SUITE_DIR not in sys.path:
    sys.path.insert(0, _SUITE_DIR)
from safe_fs_guard import (
    SafetyViolationError,
    assert_safe_delete_path,
    is_forbidden_delete_path,
)

try:
    from .redaction import assert_redacted
except ImportError:
    from redaction import assert_redacted

GEO_RUNTIME_FILES: Tuple[str, ...] = (
    "GeoIP.metadb",
    "ASN.mmdb",
    "GeoIP.dat",
    "GeoSite.dat",
    "BundleMRS.7z",
    "geoip.dat",
    "geosite.dat",
    "country.mmdb",
)


class RestoreVerificationError(RuntimeError):
    """Raised when post-restore bytes do not match the pre-run baseline 100%."""


@dataclass(frozen=True)
class FileEntry:
    rel_posix: str
    path_sha256: str
    size: int
    content_sha256: str
    mode: int


@dataclass(frozen=True)
class TreeSnapshot:
    exists: bool
    is_dir: bool
    file_count: int
    total_bytes: int
    tree_sha256: str
    entries: Tuple[FileEntry, ...]
    empty_dirs: Tuple[str, ...]

    def to_public_receipt(self) -> Dict[str, object]:
        """Return an opaque receipt containing zero filenames or file contents."""
        receipt: Dict[str, object] = {
            "exists": self.exists,
            "is_dir": self.is_dir,
            "file_count": self.file_count,
            "total_bytes": self.total_bytes,
            "tree_sha256": self.tree_sha256,
            "entries_opaque": [
                {
                    "path_sha256": entry.path_sha256,
                    "size": entry.size,
                    "content_sha256": entry.content_sha256,
                }
                for entry in self.entries
            ],
        }
        assert_redacted(receipt, location="tree_snapshot_receipt")
        return receipt


def _is_link_or_reparse(path: Path) -> bool:
    try:
        info = path.lstat()
    except FileNotFoundError:
        return False
    if stat.S_ISLNK(info.st_mode):
        return True
    file_attrs = getattr(info, "st_file_attributes", 0)
    return bool(file_attrs & 0x400)


def _sha256_file(path: Path) -> Tuple[int, str]:
    hasher = hashlib.sha256()
    size = 0
    with path.open("rb") as handle:
        while True:
            chunk = handle.read(65536)
            if not chunk:
                break
            hasher.update(chunk)
            size += len(chunk)
    return size, hasher.hexdigest()


def _sha256_text(value: str) -> str:
    return hashlib.sha256(value.encode("utf-8")).hexdigest()


def _ensure_writable(path: Path) -> None:
    try:
        mode = path.lstat().st_mode
        if not stat.S_ISLNK(mode):
            os.chmod(path, mode | stat.S_IWUSR | stat.S_IRUSR)
    except OSError:
        pass


def snapshot_target(target: Union[str, Path]) -> TreeSnapshot:
    """Compute an exact byte-level snapshot of a file or directory target."""
    root = Path(target)
    if _is_link_or_reparse(root):
        raise ValueError("refusing symlink or reparse target")
    if not root.exists():
        return TreeSnapshot(
            exists=False,
            is_dir=False,
            file_count=0,
            total_bytes=0,
            tree_sha256=hashlib.sha256(b"ABSENT").hexdigest(),
            entries=(),
            empty_dirs=(),
        )
    if root.is_file():
        info = root.lstat()
        size, digest = _sha256_file(root)
        path_hash = _sha256_text(".")
        entry = FileEntry(
            rel_posix=".",
            path_sha256=path_hash,
            size=size,
            content_sha256=digest,
            mode=stat.S_IMODE(info.st_mode),
        )
        tree_hash = hashlib.sha256(
            f"FILE:{path_hash}:{size}:{digest}\n".encode("ascii")
        ).hexdigest()
        return TreeSnapshot(
            exists=True,
            is_dir=False,
            file_count=1,
            total_bytes=size,
            tree_sha256=tree_hash,
            entries=(entry,),
            empty_dirs=(),
        )
    if not root.is_dir():
        raise ValueError("target must be a regular file or directory")

    entries: List[FileEntry] = []
    empty_dirs: List[str] = []
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        dirnames.sort()
        filenames.sort()
        cur = Path(dirpath)
        safe_dirs = []
        for dname in dirnames:
            dpath = cur / dname
            if _is_link_or_reparse(dpath):
                raise ValueError("refusing symlink directory inside target")
            safe_dirs.append(dname)
        dirnames[:] = safe_dirs

        if not dirnames and not filenames and cur != root:
            empty_dirs.append(cur.relative_to(root).as_posix())

        for fname in filenames:
            fpath = cur / fname
            if _is_link_or_reparse(fpath):
                raise ValueError("refusing symlink file inside target")
            info = fpath.lstat()
            if not stat.S_ISREG(info.st_mode):
                raise ValueError("refusing non-regular file inside target")
            rel = fpath.relative_to(root).as_posix()
            size, digest = _sha256_file(fpath)
            entries.append(
                FileEntry(
                    rel_posix=rel,
                    path_sha256=_sha256_text(rel),
                    size=size,
                    content_sha256=digest,
                    mode=stat.S_IMODE(info.st_mode),
                )
            )

    entries.sort(key=lambda item: item.rel_posix)
    empty_dirs.sort()
    hasher = hashlib.sha256()
    hasher.update(b"DIR\n")
    for entry in entries:
        hasher.update(
            f"F:{entry.path_sha256}:{entry.size}:{entry.content_sha256}\n".encode("ascii")
        )
    for rel_dir in empty_dirs:
        hasher.update(f"D:{_sha256_text(rel_dir)}\n".encode("ascii"))
    return TreeSnapshot(
        exists=True,
        is_dir=True,
        file_count=len(entries),
        total_bytes=sum(item.size for item in entries),
        tree_sha256=hasher.hexdigest(),
        entries=tuple(entries),
        empty_dirs=tuple(empty_dirs),
    )


def _copy_file_exclusive(src: Path, dst: Path) -> None:
    dst.parent.mkdir(parents=True, exist_ok=True)
    with src.open("rb") as reader, dst.open("xb") as writer:
        shutil.copyfileobj(reader, writer, length=65536)
    if os.name == "posix":
        os.chmod(dst, 0o600)


def _write_atomic(dst: Path, src: Path, mode: int) -> None:
    dst.parent.mkdir(parents=True, exist_ok=True)
    if _is_link_or_reparse(dst):
        dst.unlink()
    elif dst.exists():
        _ensure_writable(dst)
    fd, tmp_name = tempfile.mkstemp(prefix=".agy-restore-", dir=str(dst.parent))
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "wb") as writer, src.open("rb") as reader:
            shutil.copyfileobj(reader, writer, length=65536)
            writer.flush()
        if os.name == "posix":
            os.chmod(tmp_path, mode)
        os.replace(tmp_path, dst)
    except BaseException:
        try:
            tmp_path.unlink()
        except OSError:
            pass
        raise


def _remove_tree_safe(path: Path) -> None:
    """Delete a file, symlink, or directory tree strictly inside `/tmp` without following symlinks."""
    assert_safe_delete_path(path, is_dir=True, allow_host_tempdir=True)
    if _is_link_or_reparse(path):
        path.unlink()
        return
    if not path.exists():
        return
    if path.is_file():
        _ensure_writable(path)
        path.unlink()
        return
    for dirpath, dirnames, filenames in os.walk(path, topdown=False, followlinks=False):
        cur = Path(dirpath)
        for fname in filenames:
            child = cur / fname
            if _is_link_or_reparse(child):
                child.unlink()
            else:
                _ensure_writable(child)
                child.unlink()
        for dname in dirnames:
            child = cur / dname
            if _is_link_or_reparse(child):
                child.unlink()
            else:
                _ensure_writable(child)
                child.rmdir()
    _ensure_writable(path)
    path.rmdir()


class ByteExactRestoreGuard:
    """Snapshot, back up privately, and restore targets 100% byte-for-byte."""

    def __init__(
        self,
        targets: Mapping[str, Union[str, Path]],
        *,
        backup_parent: Optional[Union[str, Path]] = None,
        auto_cleanup_backup: bool = True,
    ):
        if not targets:
            raise ValueError("at least one target must be registered")
        self.targets: Dict[str, Path] = {}
        for label, raw_path in targets.items():
            if not isinstance(label, str) or not label.strip():
                raise ValueError("target label must be a non-empty string")
            target_path = Path(raw_path)
            if is_forbidden_delete_path(raw_path):
                raise SafetyViolationError(
                    f"FORBIDDEN_DELETE_PREFIX: refusing restore_guard target '{raw_path}' for {label}"
                )
            if _is_link_or_reparse(target_path):
                raise ValueError(f"refusing symlink target for {label}")
            self.targets[label] = target_path
        self.backup_parent = Path(backup_parent) if backup_parent is not None else None
        if self.backup_parent is not None and _is_link_or_reparse(self.backup_parent):
            raise ValueError("refusing symlink backup_parent")
        self.auto_cleanup_backup = auto_cleanup_backup
        self._backup_root: Optional[Path] = None
        self._before: Dict[str, TreeSnapshot] = {}
        self._after: Dict[str, TreeSnapshot] = {}
        self._restored = False

    def __enter__(self) -> "ByteExactRestoreGuard":
        self.capture_baseline()
        return self

    def __exit__(self, exc_type, exc_val, exc_tb) -> bool:
        try:
            self.restore_all()
        finally:
            if self._restored and self.auto_cleanup_backup:
                self.cleanup_backup()
        return False

    def capture_baseline(self) -> Dict[str, TreeSnapshot]:
        if self._backup_root is not None:
            raise RuntimeError("baseline already captured")
        if self.backup_parent is not None:
            self.backup_parent.mkdir(parents=True, exist_ok=True)
            backup_dir = Path(
                tempfile.mkdtemp(prefix="agy-clash-restore-", dir=str(self.backup_parent))
            )
        else:
            backup_dir = Path(tempfile.mkdtemp(prefix="agy-clash-restore-"))
        if os.name == "posix":
            os.chmod(backup_dir, 0o700)
        self._backup_root = backup_dir

        try:
            for index, (label, path) in enumerate(sorted(self.targets.items())):
                snap = snapshot_target(path)
                self._before[label] = snap
                slot_dir = backup_dir / f"target-{index}"
                slot_dir.mkdir(parents=True, exist_ok=False)
                if os.name == "posix":
                    os.chmod(slot_dir, 0o700)
                if not snap.exists:
                    continue
                if not snap.is_dir:
                    _copy_file_exclusive(path, slot_dir / "file.bin")
                else:
                    for file_idx, entry in enumerate(snap.entries):
                        src = path / Path(*entry.rel_posix.split("/"))
                        _copy_file_exclusive(src, slot_dir / f"blob-{file_idx}.bin")
        except BaseException:
            self.cleanup_backup()
            raise
        return dict(self._before)

    def before_snapshot(self, label: str) -> TreeSnapshot:
        return self._before[label]

    def current_snapshot(self, label: str) -> TreeSnapshot:
        return snapshot_target(self.targets[label])

    def verify_unchanged(self, label: str) -> bool:
        return self.current_snapshot(label).tree_sha256 == self._before[label].tree_sha256

    def verify_geo_files_updated(
        self,
        label: str,
        *,
        expected_filenames: Sequence[str] = GEO_RUNTIME_FILES,
    ) -> Dict[str, object]:
        """Check P01b.07 geo files exist, are non-empty, and report opaque diff."""
        before = self._before[label]
        current = self.current_snapshot(label)
        allowed_hashes = {_sha256_text(name) for name in expected_filenames}
        before_by_hash = {
            entry.path_sha256: entry
            for entry in before.entries
            if entry.path_sha256 in allowed_hashes
        }
        current_by_hash = {
            entry.path_sha256: entry
            for entry in current.entries
            if entry.path_sha256 in allowed_hashes
        }
        non_empty = [
            entry for entry in current_by_hash.values() if entry.size > 0
        ]
        changed_count = 0
        for path_hash, entry in current_by_hash.items():
            prev = before_by_hash.get(path_hash)
            if prev is None or prev.content_sha256 != entry.content_sha256:
                changed_count += 1
        receipt: Dict[str, object] = {
            "geo_files_present": len(current_by_hash),
            "geo_files_non_empty": len(non_empty),
            "all_present_non_empty": len(current_by_hash) > 0 and len(non_empty) == len(current_by_hash),
            "changed_or_added_count": changed_count,
            "before_tree_sha256": before.tree_sha256,
            "current_tree_sha256": current.tree_sha256,
        }
        assert_redacted(receipt, location="geo_update_receipt")
        return receipt

    def restore_all(self) -> Dict[str, bool]:
        if self._backup_root is None:
            raise RuntimeError("baseline not captured")
        mismatches: List[str] = []
        results: Dict[str, bool] = {}

        for index, (label, target) in enumerate(sorted(self.targets.items())):
            baseline = self._before[label]
            slot_dir = self._backup_root / f"target-{index}"
            self._restore_single(target, baseline, slot_dir)
            after = snapshot_target(target)
            self._after[label] = after
            ok = (
                after.exists == baseline.exists
                and after.is_dir == baseline.is_dir
                and after.file_count == baseline.file_count
                and after.total_bytes == baseline.total_bytes
                and after.tree_sha256 == baseline.tree_sha256
            )
            results[label] = ok
            if not ok:
                mismatches.append(label)

        if mismatches:
            self._restored = False
            raise RestoreVerificationError(
                f"byte-exact restoration mismatch for target(s): {', '.join(mismatches)}"
            )
        self._restored = True
        return results

    def _restore_single(self, target: Path, baseline: TreeSnapshot, slot_dir: Path) -> None:
        if not baseline.exists:
            _remove_tree_safe(target)
            return

        if not baseline.is_dir:
            if _is_link_or_reparse(target) or (target.exists() and target.is_dir()):
                _remove_tree_safe(target)
            entry = baseline.entries[0]
            _write_atomic(target, slot_dir / "file.bin", entry.mode)
            return

        # Directory target: remove if replaced by a file/symlink.
        if _is_link_or_reparse(target) or (target.exists() and not target.is_dir()):
            _remove_tree_safe(target)
        target.mkdir(parents=True, exist_ok=True)

        expected_files = {entry.rel_posix for entry in baseline.entries}
        expected_dirs = set(baseline.empty_dirs)
        for rel in expected_files:
            parts = rel.split("/")[:-1]
            for depth in range(1, len(parts) + 1):
                expected_dirs.add("/".join(parts[:depth]))

        # Step 1: Directory-level unknown/extra-file removal is ONLY allowed inside `/tmp` sandboxes;
        # NEVER delete unknown/extra files outside `/tmp` (Charter §10 Rule 11).
        for dirpath, dirnames, filenames in os.walk(target, topdown=False, followlinks=False):
            cur = Path(dirpath)
            for fname in filenames:
                child = cur / fname
                rel = child.relative_to(target).as_posix()
                if _is_link_or_reparse(child):
                    assert_safe_delete_path(target, is_dir=True, allow_host_tempdir=True)
                    child.unlink()
                elif rel not in expected_files:
                    assert_safe_delete_path(target, is_dir=True, allow_host_tempdir=True)
                    _ensure_writable(child)
                    child.unlink()
            for dname in dirnames:
                child = cur / dname
                rel = child.relative_to(target).as_posix()
                if _is_link_or_reparse(child):
                    assert_safe_delete_path(target, is_dir=True, allow_host_tempdir=True)
                    child.unlink()
                elif rel not in expected_dirs:
                    assert_safe_delete_path(target, is_dir=True, allow_host_tempdir=True)
                    _remove_tree_safe(child)

        # Step 2: Recreate any missing expected empty directories.
        for rel_dir in baseline.empty_dirs:
            (target / Path(*rel_dir.split("/"))).mkdir(parents=True, exist_ok=True)

        # Step 3: Restore every baseline file atomically if missing or changed.
        for file_idx, entry in enumerate(baseline.entries):
            dst = target / Path(*entry.rel_posix.split("/"))
            blob = slot_dir / f"blob-{file_idx}.bin"
            needs_write = True
            if dst.exists() and not _is_link_or_reparse(dst) and dst.is_file():
                cur_size, cur_digest = _sha256_file(dst)
                if cur_size == entry.size and cur_digest == entry.content_sha256:
                    needs_write = False
            if needs_write:
                _write_atomic(dst, blob, entry.mode)
            elif os.name == "posix":
                os.chmod(dst, entry.mode)

    def cleanup_backup(self) -> None:
        if self._backup_root is not None and self._backup_root.exists():
            _remove_tree_safe(self._backup_root)
        self._backup_root = None

    def public_receipt(self) -> Dict[str, object]:
        """Emit a strictly redacted restoration verification receipt."""
        per_target: Dict[str, object] = {}
        for label in sorted(self.targets):
            before = self._before.get(label)
            after = self._after.get(label)
            per_target[label] = {
                "before": before.to_public_receipt() if before is not None else None,
                "after": after.to_public_receipt() if after is not None else None,
                "byte_exact_match": (
                    before is not None
                    and after is not None
                    and before.tree_sha256 == after.tree_sha256
                    and before.file_count == after.file_count
                    and before.total_bytes == after.total_bytes
                    and before.exists == after.exists
                ),
            }
        receipt: Dict[str, object] = {
            "restored": self._restored,
            "all_byte_exact": bool(per_target) and all(
                item["byte_exact_match"] for item in per_target.values()
            ),
            "targets": per_target,
        }
        assert_redacted(receipt, location="restore_guard_receipt")
        return receipt
