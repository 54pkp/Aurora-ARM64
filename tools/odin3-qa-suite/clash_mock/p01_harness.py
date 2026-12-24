"""Loopback acceptance harness & 10-item P01a.05/P01b contract helpers (Python 3.9+).

Supports live QAM Decky Clash ARM64 UI verification on Odin 3:
  P01a.05, P01b.01, P01b.02, P01b.03, P01b.04, P01b.05, P01b.06,
  P01b.07, P01b.09, P01b.10.
"""
import email.message
import io
import os
from pathlib import Path
import posixpath
import re
import shutil
import sys
import tempfile
import threading
from typing import Any, Dict, Iterable, List, Mapping, Optional, Sequence, Tuple, Union
from urllib.parse import urlparse
import zipfile

_SUITE_DIR = str(Path(__file__).resolve().parent.parent)
if _SUITE_DIR not in sys.path:
    sys.path.insert(0, _SUITE_DIR)
from safe_fs_guard import assert_safe_delete_path

try:
    from .live_server import LiveLoopbackServer, WEBDAV_COLLECTION, WEBDAV_DEFAULT_OBJECT
    from .mock_clash import FAKE_TOKEN, HOST
    from .redaction import (
        WEBDAV_FAKE_PASS,
        WEBDAV_FAKE_USER,
        assert_redacted,
        assert_synthetic_yaml_safe,
    )
    from .restore_guard import ByteExactRestoreGuard, GEO_RUNTIME_FILES
except ImportError:
    from live_server import LiveLoopbackServer, WEBDAV_COLLECTION, WEBDAV_DEFAULT_OBJECT
    from mock_clash import FAKE_TOKEN, HOST
    from redaction import (
        WEBDAV_FAKE_PASS,
        WEBDAV_FAKE_USER,
        assert_redacted,
        assert_synthetic_yaml_safe,
    )
    from restore_guard import ByteExactRestoreGuard, GEO_RUNTIME_FILES

P01_LIVE_ITEMS: Tuple[Dict[str, str], ...] = (
    {"id": "P01a.05", "name": "切换配置", "surface": "subscription_yaml+restore_guard"},
    {"id": "P01b.01", "name": "订阅导入", "surface": "subscription_yaml+redaction"},
    {"id": "P01b.02", "name": "编辑订阅", "surface": "subscription_yaml+redaction"},
    {"id": "P01b.03", "name": "复制订阅", "surface": "subscription_yaml+restore_guard"},
    {"id": "P01b.04", "name": "排序订阅", "surface": "subscription_yaml+restore_guard"},
    {"id": "P01b.05", "name": "更新订阅", "surface": "subscription_yaml_v2_and_fault+restore_guard"},
    {"id": "P01b.06", "name": "删除订阅", "surface": "subscription_yaml+restore_guard"},
    {"id": "P01b.07", "name": "地理数据更新", "surface": "geo_backup_verify_restore"},
    {"id": "P01b.09", "name": "WebDAV备份", "surface": "webdav_propfind_put+redaction"},
    {"id": "P01b.10", "name": "WebDAV恢复", "surface": "webdav_get_and_negative_zips+restore_guard"},
)

P01_LIVE_ITEM_IDS: Tuple[str, ...] = tuple(item["id"] for item in P01_LIVE_ITEMS)

_MIHOMO_SKIP_STEAM_RULES: Tuple[str, ...] = (
    "DOMAIN-SUFFIX,cm.steampowered.com,DIRECT",
    "DOMAIN-SUFFIX,steamserver.net,DIRECT",
)


def extract_content_disposition_filename(content_disposition: Optional[str], url: str) -> str:
    """Mirror Decky Clash subscription.py filename extraction from HTTP headers/URL."""
    filename: Optional[str] = None
    if content_disposition:
        msg = email.message.Message()
        msg.add_header("content-disposition", content_disposition)
        filename = msg.get_filename()
    if not filename:
        parts = urlparse(url).path.split("/")
        filename = parts[-1] if parts else ""
    if filename.lower().endswith(".yml"):
        filename = filename[:-4]
    elif filename.lower().endswith(".yaml"):
        filename = filename[:-5]
    return re.sub(r"[/]", "-", filename)


def parse_minimal_mihomo_yaml_contract(yaml_text: str) -> Dict[str, Any]:
    """Validate synthetic YAML structure compatible with mihomo -t and config.py."""
    assert_synthetic_yaml_safe(yaml_text)
    mode_match = re.search(r"(?m)^mode:\s*(\S+)\s*$", yaml_text)
    if not mode_match or mode_match.group(1) not in ("rule", "global", "direct"):
        raise ValueError("missing valid mihomo mode")

    groups: List[str] = []
    rules: List[str] = []
    section: Optional[str] = None
    for raw_line in yaml_text.splitlines():
        stripped = raw_line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        if not raw_line.startswith(" ") and stripped.endswith(":"):
            section = stripped[:-1]
            continue
        if section == "proxy-groups":
            m = re.match(r"^\s*-\s*name:\s*(\S+)\s*$", raw_line)
            if m:
                groups.append(m.group(1))
        elif section == "rules":
            m = re.match(r"^\s*-\s*(.+?)\s*$", raw_line)
            if m:
                rules.append(m.group(1))

    if not groups:
        raise ValueError("synthetic YAML must declare at least one proxy-group")
    if not rules or rules[-1] != "MATCH,DIRECT":
        raise ValueError("synthetic YAML rules must end with MATCH,DIRECT")

    # Verify Decky Clash config.py:42 `skip-steam-rules + config['rules']` succeeds cleanly.
    merged_rules = list(_MIHOMO_SKIP_STEAM_RULES) + list(rules)
    return {
        "mode": mode_match.group(1),
        "proxy_groups": groups,
        "rules": rules,
        "merged_rules_count": len(merged_rules),
    }


def validate_webdav_zip_member(name: str) -> None:
    """Mirror Decky Clash webdav_backup.py:_validate_zip_member strictly."""
    normalized = posixpath.normpath(name.replace("\\", "/"))
    if normalized in ("", "."):
        raise ValueError("Invalid empty path in backup")
    if normalized.startswith("../") or normalized == "..":
        raise ValueError(f"Unsafe path in backup: {name}")
    if normalized.startswith("/") or os.path.isabs(name):
        raise ValueError(f"Absolute path in backup: {name}")


def validate_webdav_zip_bytes(raw_bytes: bytes) -> List[str]:
    """Mirror Decky Clash webdav_backup.py:_validate_archive + CRC verification."""
    if not zipfile.is_zipfile(io.BytesIO(raw_bytes)):
        raise ValueError("Downloaded file is not a zip archive")
    with zipfile.ZipFile(io.BytesIO(raw_bytes), "r") as archive:
        if archive.testzip() is not None:
            raise ValueError("Corrupt zip archive CRC")
        members: List[str] = []
        for info in archive.infolist():
            validate_webdav_zip_member(info.filename)
            members.append(info.filename)
    return members


def create_settings_zip_bytes(settings_dir: Union[str, Path]) -> bytes:
    """Mirror Decky Clash webdav_backup.py:_create_archive in memory."""
    root = Path(settings_dir)
    if not root.exists():
        raise FileNotFoundError(f"Settings directory not found: {settings_dir}")
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as archive:
        for path in sorted(root.rglob("*")):
            if path.is_file() and not path.is_symlink():
                archive.write(path, path.relative_to(root).as_posix())
    return buf.getvalue()


def replace_settings_from_zip_bytes(settings_dir: Union[str, Path], raw_bytes: bytes) -> List[str]:
    """Mirror Decky Clash webdav_backup.py:_replace_settings_from_archive safely (strictly `/tmp` only)."""
    assert_safe_delete_path(settings_dir, is_dir=True, allow_host_tempdir=True)
    members = validate_webdav_zip_bytes(raw_bytes)
    dest = Path(settings_dir)
    with tempfile.TemporaryDirectory(prefix="agy-webdav-extract-") as extract_dir:
        with zipfile.ZipFile(io.BytesIO(raw_bytes), "r") as archive:
            archive.extractall(extract_dir)
        dest.mkdir(parents=True, exist_ok=True)
        for name in os.listdir(dest):
            child = dest / name
            assert_safe_delete_path(child, is_dir=child.is_dir(), allow_host_tempdir=True)
            if child.is_dir() and not child.is_symlink():
                shutil.rmtree(child)
            else:
                child.unlink()
        shutil.copytree(extract_dir, dest, dirs_exist_ok=True)
    return members


class LiveLoopbackSession:
    """Manage a live-UI loopback server + optional byte-exact restore guard together."""

    def __init__(
        self,
        *,
        port: int = 0,
        restore_targets: Optional[Mapping[str, Union[str, Path]]] = None,
        backup_parent: Optional[Union[str, Path]] = None,
        webdav_user: str = WEBDAV_FAKE_USER,
        webdav_pass: str = WEBDAV_FAKE_PASS,
        control_token: str = FAKE_TOKEN,
    ):
        self._port_req = port
        self._webdav_user = webdav_user
        self._webdav_pass = webdav_pass
        self._control_token = control_token
        self.guard: Optional[ByteExactRestoreGuard] = (
            ByteExactRestoreGuard(restore_targets, backup_parent=backup_parent)
            if restore_targets
            else None
        )
        self.server: Optional[LiveLoopbackServer] = None
        self._thread: Optional[threading.Thread] = None

    @property
    def port(self) -> int:
        if self.server is None:
            raise RuntimeError("session not started")
        return self.server.server_port

    def sub_url(self, slug: str, *, prefixed: bool = False) -> str:
        path = f"/sub/{slug}.yaml" if prefixed else f"/{slug}.yaml"
        return f"http://{HOST}:{self.port}{path}"

    def webdav_url(self, filename: str = "agy-test-backup.zip") -> str:
        return f"http://{HOST}:{self.port}{WEBDAV_COLLECTION}{filename}"

    def __enter__(self) -> "LiveLoopbackSession":
        if self.guard is not None:
            self.guard.capture_baseline()
        try:
            self.server = LiveLoopbackServer(
                self._port_req,
                webdav_user=self._webdav_user,
                webdav_pass=self._webdav_pass,
                control_token=self._control_token,
            )
            self._thread = threading.Thread(
                target=self.server.serve_forever,
                kwargs={"poll_interval": 0.01},
                daemon=True,
            )
            self._thread.start()
        except BaseException:
            self.close()
            raise
        return self

    def __exit__(self, exc_type, exc_val, exc_tb) -> bool:
        self.close()
        return False

    def close(self) -> None:
        first_error: Optional[BaseException] = None
        if self.server is not None:
            try:
                self.server.shutdown()
            except BaseException as err:
                first_error = first_error or err
            if self._thread is not None and self._thread.is_alive():
                self._thread.join(3)
            try:
                self.server.server_close()
            except BaseException as err:
                first_error = first_error or err
            self.server = None
            self._thread = None
        if self.guard is not None and self.guard._backup_root is not None:
            try:
                self.guard.restore_all()
            except BaseException as err:
                first_error = first_error or err
            finally:
                if self.guard._restored and self.guard.auto_cleanup_backup:
                    self.guard.cleanup_backup()
        if first_error is not None:
            raise first_error

    def verify_redacted_receipt(
        self,
        *,
        extra_logs: Sequence[str] = (),
        extra_forbidden: Iterable[str] = (),
        allowed_urls: Sequence[str] = (),
    ) -> Dict[str, Any]:
        """Collect server status, audit log, and restore receipt; assert 0 leaks."""
        if self.server is None:
            raise RuntimeError("session not active")
        with self.server.state.lock:
            status = self.server.state.status_snapshot(self.port)
            audit = self.server.state.audit_snapshot()
        receipt: Dict[str, Any] = {
            "items_supported": list(P01_LIVE_ITEM_IDS),
            "server_status": status,
            "audit": audit,
            "restore": self.guard.public_receipt() if self.guard is not None else None,
            "geo_files_known": list(GEO_RUNTIME_FILES),
            "product_status": "NOT_TESTED",
        }
        assert_redacted(
            receipt,
            location="session_receipt",
            extra_forbidden=extra_forbidden,
            allowed_urls=allowed_urls,
        )
        for idx, log_text in enumerate(extra_logs):
            assert_redacted(
                log_text,
                location=f"extra_log[{idx}]",
                extra_forbidden=extra_forbidden,
                allowed_urls=allowed_urls,
            )
        return receipt
