"""Loopback-only (127.0.0.1) Clash subscription YAML + WebDAV server for real QAM UI QA.

Python 3.9+, standard library only.
- Serves deterministic, harmless synthetic Mihomo YAML subscriptions directly callable
  by real Decky Clash ARM64 (`download_sub` / `update_sub`) without Bearer auth.
- Serves RFC 4918 WebDAV (`OPTIONS`/`PROPFIND` 207/`PUT` 201|204/`GET`/`HEAD`/`DELETE`)
  with Basic Auth directly callable by real Decky Clash ARM64 (`webdav_backup.py`).
- Keeps uploaded backup zips in memory ONLY (never writes them to disk) and wipes
  buffers on reset/shutdown.
- Emits strictly redacted telemetry and audit records verified by `assert_redacted()`.
"""
import argparse
import base64
import binascii
from collections import deque
import hashlib
import hmac
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import io
import json
import re
import socket
from socketserver import TCPServer
import threading
from typing import Any, Deque, Dict, List, Optional, Tuple
from urllib.parse import unquote, urlsplit
from xml.sax.saxutils import escape as xml_escape
import zipfile

try:
    from .mock_clash import FAKE_TOKEN, HOST, MARKER
    from .redaction import (
        WEBDAV_FAKE_PASS,
        WEBDAV_FAKE_USER,
        assert_redacted,
        assert_synthetic_yaml_safe,
    )
except ImportError:
    from mock_clash import FAKE_TOKEN, HOST, MARKER
    from redaction import (
        WEBDAV_FAKE_PASS,
        WEBDAV_FAKE_USER,
        assert_redacted,
        assert_synthetic_yaml_safe,
    )

WEBDAV_COLLECTION = "/webdav/"
WEBDAV_DEFAULT_OBJECT = "/webdav/agy-test-backup.zip"
MAX_CONTROL_BODY = 4096
MAX_WEBDAV_BODY = 16 * 1024 * 1024  # 16 MiB bounded RAM cap
MAX_AUDIT_ENTRIES = 256
MAX_REGISTERED_SUBS = 32
MAX_STORED_WEBDAV_OBJECTS = 8

_SUB_SLUG_RE = re.compile(r"^agy-test-[a-z0-9-]{1,40}$")
_DAV_OBJECT_RE = re.compile(r"^agy-test-[a-z0-9._-]{1,64}\.zip$")

SUB_FAULTS = ("none", "http_500", "http_404", "invalid_yaml")
WEBDAV_GET_FAULTS = ("none", "http_404", "http_500", "not_zip", "traversal", "absolute", "backslash", "corrupt")
WEBDAV_PROPFIND_STATUSES = (207, 200, 401, 403, 404, 500)
WEBDAV_PUT_STATUSES = (201, 204, 200, 401, 403, 500, 507)

RESERVED_NEGATIVE_SUBS = {
    "agy-test-fail-500": "http_500",
    "agy-test-fail-404": "http_404",
    "agy-test-invalid-yaml": "invalid_yaml",
}

RESERVED_NEGATIVE_WEBDAV = {
    "agy-test-bad-not-zip.zip": "not_zip",
    "agy-test-bad-traversal.zip": "traversal",
    "agy-test-bad-absolute.zip": "absolute",
    "agy-test-bad-backslash.zip": "backslash",
    "agy-test-bad-corrupt.zip": "corrupt",
    "agy-test-missing.zip": "http_404",
}

INVALID_YAML_BYTES = (
    b":::agy-clash-mock-invalid-yaml:::\n"
    b"  - [unclosed_sequence\n"
    b"proxies: {broken: [1, 2}\n"
)


class RequestProblem(Exception):
    """Fixed synthetic HTTP error; never reflects untrusted input."""

    def __init__(self, status: int, message: str, *, extra_headers: Optional[Dict[str, str]] = None):
        super().__init__(status, message)
        self.status = status
        self.message = message
        self.extra_headers = extra_headers or {}


def _sha256_hex(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _encode_json(obj: Any, *, sort_keys: bool = False) -> bytes:
    return json.dumps(obj, ensure_ascii=True, separators=(",", ":"), sort_keys=sort_keys).encode("ascii")


def render_synthetic_yaml(slug: str, profile: str = "alpha", revision: int = 1) -> str:
    """Render a deterministic, harmless, mihomo-compatible YAML subscription."""
    if not _SUB_SLUG_RE.fullmatch(slug):
        raise ValueError("subscription slug must match ^agy-test-[a-z0-9-]{1,40}$")
    if profile not in ("alpha", "beta"):
        raise ValueError("profile must be 'alpha' or 'beta'")
    if type(revision) is not int or not 1 <= revision <= 9999:
        raise ValueError("revision must be an integer in 1..9999")
    group_name = slug.upper()
    marker_domain = f"{slug}-{profile}-v{revision}.invalid"
    text = (
        f"# agy-clash-mock synthetic harmless fixture: slug={slug} profile={profile} rev={revision}\n"
        "mixed-port: 0\n"
        "allow-lan: false\n"
        "mode: rule\n"
        "log-level: info\n"
        "ipv6: false\n"
        "proxies: []\n"
        "proxy-groups:\n"
        f"  - name: {group_name}\n"
        "    type: select\n"
        "    proxies:\n"
        "      - DIRECT\n"
        "      - REJECT\n"
        "rules:\n"
        f"  - DOMAIN,{marker_domain},{group_name}\n"
        "  - MATCH,DIRECT\n"
    )
    assert_synthetic_yaml_safe(text)
    return text


def build_zip_bytes(members: Dict[str, bytes]) -> bytes:
    """Build deterministic in-memory ZIP archive bytes."""
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as archive:
        for name, data in members.items():
            info = zipfile.ZipInfo(name, date_time=(2026, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            archive.writestr(info, data)
    return buf.getvalue()


def build_negative_webdav_payload(kind: str) -> Tuple[int, bytes, str]:
    """Generate deterministic negative restore fixtures for P01b.10."""
    synthetic_cfg = json.dumps(
        {"current": "agy-test-sub-1", "subscriptions": {"agy-test-sub-1": "local://agy-test-sub-1"}},
        sort_keys=True,
    ).encode("ascii")
    if kind == "http_404":
        return 404, b"agy-clash-mock backup not found", "text/plain; charset=utf-8"
    if kind == "http_500":
        return 500, b"agy-clash-mock synthetic webdav error", "text/plain; charset=utf-8"
    if kind == "not_zip":
        return 200, b"AGY-CLASH-MOCK-NOT-A-ZIP\n", "application/octet-stream"
    if kind == "traversal":
        return (
            200,
            build_zip_bytes({
                "config.json": synthetic_cfg,
                "../agy-test-escape.txt": b"AGY-CLASH-MOCK-MUST-NOT-EXTRACT\n",
            }),
            "application/zip",
        )
    if kind == "absolute":
        return (
            200,
            build_zip_bytes({
                "config.json": synthetic_cfg,
                "/agy-test-abs.txt": b"AGY-CLASH-MOCK-MUST-NOT-EXTRACT\n",
            }),
            "application/zip",
        )
    if kind == "backslash":
        return (
            200,
            build_zip_bytes({
                "config.json": synthetic_cfg,
                "..\\agy-test-backslash.txt": b"AGY-CLASH-MOCK-MUST-NOT-EXTRACT\n",
            }),
            "application/zip",
        )
    if kind == "corrupt":
        valid = build_zip_bytes({"config.json": synthetic_cfg})
        # Truncate in the middle of the central directory so zipfile rejects it.
        return 200, valid[: max(12, len(valid) // 2)], "application/zip"
    raise ValueError(f"unknown negative webdav payload kind: {kind}")


def inspect_zip_opaque(raw: bytes) -> Dict[str, Any]:
    """Inspect uploaded bytes in RAM ONLY; return strictly opaque zip stats."""
    meta: Dict[str, Any] = {
        "size": len(raw),
        "sha256": _sha256_hex(raw),
        "zip_valid": False,
        "zip_crc_ok": False,
        "zip_member_count": 0,
    }
    try:
        if zipfile.is_zipfile(io.BytesIO(raw)):
            with zipfile.ZipFile(io.BytesIO(raw), "r") as archive:
                names = archive.namelist()
                bad_member = archive.testzip()
                meta["zip_valid"] = True
                meta["zip_crc_ok"] = bad_member is None
                meta["zip_member_count"] = len(names)
    except (zipfile.BadZipFile, OSError, ValueError):
        meta["zip_valid"] = False
        meta["zip_crc_ok"] = False
        meta["zip_member_count"] = 0
    return meta


def render_propfind_xml(collection_href: str, child_entries: List[Tuple[str, int]]) -> bytes:
    """Render RFC 4918 DAV: multistatus XML for PROPFIND Depth 0 or 1."""
    parts = [
        '<?xml version="1.0" encoding="utf-8"?>',
        '<D:multistatus xmlns:D="DAV:">',
        "<D:response>",
        f"<D:href>{xml_escape(collection_href)}</D:href>",
        "<D:propstat><D:prop>",
        "<D:resourcetype><D:collection/></D:resourcetype>",
        "</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>",
        "</D:response>",
    ]
    for href, content_len in child_entries:
        parts.extend([
            "<D:response>",
            f"<D:href>{xml_escape(href)}</D:href>",
            "<D:propstat><D:prop>",
            "<D:resourcetype/>",
            f"<D:getcontentlength>{int(content_len)}</D:getcontentlength>",
            "<D:getcontenttype>application/zip</D:getcontenttype>",
            "</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>",
            "</D:response>",
        ])
    parts.append("</D:multistatus>")
    return "".join(parts).encode("utf-8")


class LiveLoopbackState:
    """Thread-safe in-memory state for loopback subscription + WebDAV services."""

    def __init__(
        self,
        *,
        webdav_user: str = WEBDAV_FAKE_USER,
        webdav_pass: str = WEBDAV_FAKE_PASS,
        control_token: str = FAKE_TOKEN,
    ):
        if not webdav_user.startswith("agy-test-") or not webdav_pass.startswith("agy-test-"):
            raise ValueError("WebDAV mock credentials must be synthetic 'agy-test-*' literals")
        if not control_token.startswith("agy-"):
            raise ValueError("control token must be a synthetic 'agy-*' literal")
        self.lock = threading.Lock()
        self.webdav_user = webdav_user
        self.webdav_pass = webdav_pass
        self.control_token = control_token
        self.subs: Dict[str, Dict[str, Any]] = {}
        self.webdav_objects: Dict[str, bytes] = {}
        self.webdav_meta: Dict[str, Dict[str, Any]] = {}
        self.propfind_status: int = 207
        self.put_status: int = 201
        self.get_fault: str = "none"
        self.audit: Deque[Dict[str, Any]] = deque(maxlen=MAX_AUDIT_ENTRIES)
        self.seq: int = 0
        self.reset()

    def reset(self) -> None:
        self.wipe_sensitive_buffers()
        self.subs = {
            "agy-test-sub-1": {"profile": "alpha", "revision": 1, "fault": "none"},
            "agy-test-sub-2": {"profile": "beta", "revision": 1, "fault": "none"},
            "agy-test-sub-edited": {"profile": "alpha", "revision": 1, "fault": "none"},
        }
        self.propfind_status = 207
        self.put_status = 201
        self.get_fault = "none"
        self.audit.clear()
        self.seq = 0

    def wipe_sensitive_buffers(self) -> None:
        """Drop all in-memory WebDAV zip bytes and metadata immediately."""
        self.webdav_objects.clear()
        self.webdav_meta.clear()

    def record_audit(
        self,
        *,
        surface: str,
        method: str,
        safe_path: str,
        status: int,
        auth_ok: Optional[bool],
        body_len: int = 0,
        body_sha256: Optional[str] = None,
        response_len: int = 0,
        response_sha256: Optional[str] = None,
        detail: str = "",
    ) -> None:
        self.seq += 1
        entry = {
            "seq": self.seq,
            "surface": surface,
            "method": method,
            "path": safe_path,
            "status": status,
            "auth_ok": auth_ok,
            "body_len": body_len,
            "body_sha256": body_sha256,
            "response_len": response_len,
            "response_sha256": response_sha256,
            "detail": detail,
        }
        self.audit.append(entry)

    def register_sub(self, slug: str, *, profile: str = "alpha", revision: int = 1) -> Dict[str, Any]:
        if not _SUB_SLUG_RE.fullmatch(slug) or slug in RESERVED_NEGATIVE_SUBS:
            raise RequestProblem(400, "invalid synthetic subscription slug")
        if profile not in ("alpha", "beta"):
            raise RequestProblem(400, "profile must be alpha or beta")
        if type(revision) is not int or not 1 <= revision <= 9999:
            raise RequestProblem(400, "revision out of range")
        if slug not in self.subs and len(self.subs) >= MAX_REGISTERED_SUBS:
            raise RequestProblem(400, "subscription fixture limit reached")
        entry = {"profile": profile, "revision": revision, "fault": "none"}
        self.subs[slug] = entry
        return {"slug": slug, **entry}

    def set_sub_revision(self, slug: str, revision: int) -> Dict[str, Any]:
        if slug not in self.subs:
            raise RequestProblem(404, "unknown synthetic subscription")
        if type(revision) is not int or not 1 <= revision <= 9999:
            raise RequestProblem(400, "revision out of range")
        self.subs[slug]["revision"] = revision
        return {"slug": slug, **self.subs[slug]}

    def set_sub_fault(self, slug: str, fault: str) -> Dict[str, Any]:
        if slug not in self.subs:
            raise RequestProblem(404, "unknown synthetic subscription")
        if fault not in SUB_FAULTS:
            raise RequestProblem(400, "unsupported subscription fault mode")
        self.subs[slug]["fault"] = fault
        return {"slug": slug, **self.subs[slug]}

    def set_webdav_fault(
        self,
        *,
        propfind_status: Optional[int] = None,
        put_status: Optional[int] = None,
        get_fault: Optional[str] = None,
    ) -> Dict[str, Any]:
        if propfind_status is not None:
            if type(propfind_status) is not int or propfind_status not in WEBDAV_PROPFIND_STATUSES:
                raise RequestProblem(400, "unsupported propfind status")
            self.propfind_status = propfind_status
        if put_status is not None:
            if type(put_status) is not int or put_status not in WEBDAV_PUT_STATUSES:
                raise RequestProblem(400, "unsupported put status")
            self.put_status = put_status
        if get_fault is not None:
            if get_fault not in WEBDAV_GET_FAULTS:
                raise RequestProblem(400, "unsupported get fault")
            self.get_fault = get_fault
        return {
            "propfind_status": self.propfind_status,
            "put_status": self.put_status,
            "get_fault": self.get_fault,
        }

    def status_snapshot(self, port: int) -> Dict[str, Any]:
        subs_view = {
            slug: {
                "profile": meta["profile"],
                "revision": meta["revision"],
                "fault": meta["fault"],
                "url": f"http://{HOST}:{port}/{slug}.yaml",
                "sub_url": f"http://{HOST}:{port}/sub/{slug}.yaml",
            }
            for slug, meta in sorted(self.subs.items())
        }
        snapshot: Dict[str, Any] = {
            "mock": MARKER,
            "mode": "live-loopback",
            "host": HOST,
            "port": port,
            "product_status": "NOT_TESTED",
            "subscriptions": subs_view,
            "negative_subscription_urls": {
                slug: f"http://{HOST}:{port}/sub/{slug}.yaml"
                for slug in sorted(RESERVED_NEGATIVE_SUBS)
            },
            "webdav": {
                "collection_url": f"http://{HOST}:{port}{WEBDAV_COLLECTION}",
                "default_object_url": f"http://{HOST}:{port}{WEBDAV_DEFAULT_OBJECT}",
                "propfind_status": self.propfind_status,
                "put_status": self.put_status,
                "get_fault": self.get_fault,
                "stored_objects": {
                    name: dict(meta) for name, meta in sorted(self.webdav_meta.items())
                },
                "negative_object_urls": {
                    name: f"http://{HOST}:{port}{WEBDAV_COLLECTION}{name}"
                    for name in sorted(RESERVED_NEGATIVE_WEBDAV)
                },
            },
            "audit_count": len(self.audit),
            "auth_scheme": {
                "subscriptions": "none-loopback-only",
                "webdav": "basic-synthetic-fixture",
                "control": "bearer-synthetic-fixture",
            },
        }
        assert_redacted(snapshot, location="live_server_status")
        return snapshot

    def audit_snapshot(self) -> List[Dict[str, Any]]:
        rows = [dict(row) for row in self.audit]
        assert_redacted(rows, location="live_server_audit")
        return rows


def _extract_sub_slug(path: str) -> Optional[str]:
    """Parse /<slug>.yaml, /<slug>.yml, /sub/<slug>.yaml, or /sub/<slug>.yml."""
    if path.startswith("/sub/"):
        leaf = path[len("/sub/"):]
    elif path.startswith("/"):
        leaf = path[1:]
    else:
        return None
    if "/" in leaf or "\\" in leaf or not leaf:
        return None
    lower = leaf.lower()
    if lower.endswith(".yaml"):
        slug = leaf[:-5]
    elif lower.endswith(".yml"):
        slug = leaf[:-4]
    else:
        return None
    if not _SUB_SLUG_RE.fullmatch(slug):
        return None
    return slug


def _extract_webdav_object(path: str) -> Optional[str]:
    """Parse /webdav/<agy-test-*.zip> strictly without traversal."""
    if not path.startswith(WEBDAV_COLLECTION):
        return None
    leaf = path[len(WEBDAV_COLLECTION):]
    if not leaf or "/" in leaf or "\\" in leaf or ".." in leaf:
        return None
    if not _DAV_OBJECT_RE.fullmatch(leaf):
        return None
    return leaf


class LiveLoopbackHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    timeout = 5

    def log_message(self, _format: str, *args: Any) -> None:
        # Never emit request paths, headers, or peer details.
        pass

    def _reply(
        self,
        status: int,
        data: bytes = b"",
        content_type: str = "application/json",
        *,
        extra_headers: Optional[Dict[str, str]] = None,
        head_only: bool = False,
    ) -> None:
        self.close_connection = True
        self.send_response(status)
        self.send_header("X-Agy-Fixture", MARKER)
        self.send_header("Cache-Control", "no-store")
        self.send_header("Connection", "close")
        if extra_headers:
            for key, value in extra_headers.items():
                self.send_header(key, value)
        self.send_header("Content-Length", str(len(data)))
        if data or head_only:
            self.send_header("Content-Type", content_type)
        self.end_headers()
        if data and not head_only:
            self.wfile.write(data)

    def _validate_origin(self) -> Tuple[str, str]:
        port = self.server.server_address[1]
        target = urlsplit(self.path)
        allowed_hosts = {f"{HOST}:{port}", HOST} if port == 80 else {f"{HOST}:{port}"}
        hosts = self.headers.get_all("Host", [])
        if (
            target.scheme
            or target.netloc
            or target.fragment
            or not target.path.startswith("/")
            or len(hosts) != 1
            or hosts[0] not in allowed_hosts
        ):
            raise RequestProblem(400, "literal loopback origin required")
        auth_headers = self.headers.get_all("Authorization", [])
        if len(auth_headers) > 1:
            raise RequestProblem(400, "ambiguous authorization header")
        path = unquote(target.path, errors="strict")
        if "\\" in path or "/../" in path or path.endswith("/..") or "\x00" in path:
            raise RequestProblem(400, "unsafe request path")
        return path, target.query

    def _read_bounded_body(self, max_bytes: int, *, allow_chunked: bool = False) -> bytes:
        te_headers = self.headers.get_all("Transfer-Encoding", [])
        cl_headers = self.headers.get_all("Content-Length", [])
        if te_headers and cl_headers:
            raise RequestProblem(400, "ambiguous request framing")
        if len(cl_headers) > 1 or len(te_headers) > 1:
            raise RequestProblem(400, "duplicate framing header")

        if te_headers:
            if not allow_chunked or te_headers[0].strip().lower() != "chunked":
                raise RequestProblem(400, "unsupported transfer encoding")
            return self._read_chunked_body(max_bytes)

        size_str = cl_headers[0].strip() if cl_headers else "0"
        if not re.fullmatch(r"[0-9]{1,9}", size_str):
            raise RequestProblem(400, "invalid content length")
        size = int(size_str)
        if size > max_bytes:
            raise RequestProblem(413, "fixture payload too large")
        if size == 0:
            return b""
        data = self.rfile.read(size)
        if len(data) != size:
            raise RequestProblem(400, "truncated request body")
        return data

    def _read_chunked_body(self, max_bytes: int) -> bytes:
        chunks = bytearray()
        while True:
            line = self.rfile.readline(64)
            if not line or not line.endswith(b"\n"):
                raise RequestProblem(400, "malformed chunk header")
            size_token = line.split(b";", 1)[0].strip()
            if not re.fullmatch(rb"[0-9a-fA-F]{1,8}", size_token):
                raise RequestProblem(400, "invalid chunk size")
            chunk_size = int(size_token, 16)
            if chunk_size == 0:
                # Consume trailing headers until CRLF.
                for _ in range(32):
                    trailer = self.rfile.readline(256)
                    if trailer in (b"\r\n", b"\n", b""):
                        break
                break
            if len(chunks) + chunk_size > max_bytes:
                raise RequestProblem(413, "fixture payload too large")
            chunk = self.rfile.read(chunk_size)
            if len(chunk) != chunk_size:
                raise RequestProblem(400, "truncated chunk body")
            crlf = self.rfile.read(2)
            if crlf != b"\r\n":
                raise RequestProblem(400, "missing chunk terminator")
            chunks.extend(chunk)
        return bytes(chunks)

    def _read_json_object(self) -> Dict[str, Any]:
        raw = self._read_bounded_body(MAX_CONTROL_BODY, allow_chunked=False)
        if not raw:
            return {}
        try:
            parsed = json.loads(raw)
        except (ValueError, RecursionError):
            raise RequestProblem(400, "expected a JSON object")
        if not isinstance(parsed, dict):
            raise RequestProblem(400, "expected a JSON object")
        return parsed

    def _check_basic_auth(self, state: LiveLoopbackState) -> bool:
        auth = self.headers.get("Authorization", "")
        parts = auth.split(" ", 1)
        if len(parts) != 2 or parts[0].lower() != "basic":
            return False
        try:
            decoded = base64.b64decode(parts[1].strip(), validate=True).decode("utf-8")
        except (ValueError, binascii.Error, UnicodeDecodeError):
            return False
        if ":" not in decoded:
            return False
        user, passwd = decoded.split(":", 1)
        return hmac.compare_digest(user, state.webdav_user) and hmac.compare_digest(
            passwd, state.webdav_pass
        )

    def _check_bearer_auth(self, state: LiveLoopbackState) -> bool:
        auth = self.headers.get("Authorization", "")
        expected = f"Bearer {state.control_token}"
        return hmac.compare_digest(auth, expected)

    def _handle_subscription(self, path: str, query: str, state: LiveLoopbackState) -> None:
        if query:
            raise RequestProblem(400, "query parameters not allowed on synthetic subscription")
        if self.command not in ("GET", "HEAD"):
            raise RequestProblem(405, "subscription endpoint supports GET/HEAD only",
                                 extra_headers={"Allow": "GET, HEAD"})
        slug = _extract_sub_slug(path)
        if slug is None:
            raise RequestProblem(404, "unknown synthetic subscription path")
        head_only = self.command == "HEAD"

        with state.lock:
            if slug in RESERVED_NEGATIVE_SUBS:
                fault = RESERVED_NEGATIVE_SUBS[slug]
                profile, revision = "alpha", 1
            elif slug in state.subs:
                entry = state.subs[slug]
                fault = entry["fault"]
                profile = entry["profile"]
                revision = entry["revision"]
            else:
                state.record_audit(
                    surface="subscription",
                    method=self.command,
                    safe_path=f"/sub/{slug}.yaml",
                    status=404,
                    auth_ok=None,
                    detail="unregistered",
                )
                raise RequestProblem(404, "unregistered synthetic subscription")

            if fault == "http_500":
                body = b"agy-clash-mock synthetic subscription error\n"
                state.record_audit(
                    surface="subscription",
                    method=self.command,
                    safe_path=f"/sub/{slug}.yaml",
                    status=500,
                    auth_ok=None,
                    response_len=len(body),
                    response_sha256=_sha256_hex(body),
                    detail="fault=http_500",
                )
                self._reply(500, body, "text/plain; charset=utf-8", head_only=head_only)
                return
            if fault == "http_404":
                body = b"agy-clash-mock synthetic subscription not found\n"
                state.record_audit(
                    surface="subscription",
                    method=self.command,
                    safe_path=f"/sub/{slug}.yaml",
                    status=404,
                    auth_ok=None,
                    response_len=len(body),
                    response_sha256=_sha256_hex(body),
                    detail="fault=http_404",
                )
                self._reply(404, body, "text/plain; charset=utf-8", head_only=head_only)
                return
            if fault == "invalid_yaml":
                body = INVALID_YAML_BYTES
                state.record_audit(
                    surface="subscription",
                    method=self.command,
                    safe_path=f"/sub/{slug}.yaml",
                    status=200,
                    auth_ok=None,
                    response_len=len(body),
                    response_sha256=_sha256_hex(body),
                    detail="fault=invalid_yaml",
                )
                self._reply(
                    200,
                    body,
                    "text/yaml; charset=utf-8",
                    extra_headers={"Content-Disposition": f'attachment; filename="{slug}.yaml"'},
                    head_only=head_only,
                )
                return

            yaml_bytes = render_synthetic_yaml(slug, profile=profile, revision=revision).encode("utf-8")
            digest = _sha256_hex(yaml_bytes)
            state.record_audit(
                surface="subscription",
                method=self.command,
                safe_path=f"/sub/{slug}.yaml",
                status=200,
                auth_ok=None,
                response_len=len(yaml_bytes),
                response_sha256=digest,
                detail=f"profile={profile},rev={revision}",
            )
            self._reply(
                200,
                yaml_bytes,
                "text/yaml; charset=utf-8",
                extra_headers={
                    "Content-Disposition": f'attachment; filename="{slug}.yaml"',
                    "X-Agy-Sub-Revision": str(revision),
                    "ETag": f'"{digest[:16]}"',
                },
                head_only=head_only,
            )

    def _handle_webdav(self, path: str, query: str, state: LiveLoopbackState) -> None:
        if query:
            raise RequestProblem(400, "query parameters not allowed on synthetic webdav")

        auth_ok = self._check_basic_auth(state)
        if not auth_ok:
            safe_audit_path = WEBDAV_COLLECTION if path in ("/webdav", WEBDAV_COLLECTION) else "/webdav/<rejected>"
            with state.lock:
                state.record_audit(
                    surface="webdav",
                    method=self.command,
                    safe_path=safe_audit_path,
                    status=401,
                    auth_ok=False,
                    detail="basic_auth_required",
                )
            raise RequestProblem(
                401,
                "synthetic webdav basic auth required",
                extra_headers={"WWW-Authenticate": 'Basic realm="agy-clash-mock"'},
            )

        # Collection operations on /webdav or /webdav/
        if path in ("/webdav", WEBDAV_COLLECTION):
            if self.command == "OPTIONS":
                with state.lock:
                    state.record_audit(
                        surface="webdav",
                        method="OPTIONS",
                        safe_path=WEBDAV_COLLECTION,
                        status=200,
                        auth_ok=True,
                    )
                self._reply(
                    200,
                    b"",
                    extra_headers={
                        "DAV": "1",
                        "Allow": "OPTIONS, PROPFIND, GET, HEAD, PUT, DELETE",
                    },
                )
                return
            if self.command == "MKCOL":
                with state.lock:
                    state.record_audit(
                        surface="webdav",
                        method="MKCOL",
                        safe_path=WEBDAV_COLLECTION,
                        status=405,
                        auth_ok=True,
                        detail="already_exists",
                    )
                raise RequestProblem(405, "collection already exists")
            if self.command == "PROPFIND":
                depth = self.headers.get("Depth")
                if depth is not None and depth.strip() not in ("0", "1"):
                    raise RequestProblem(400, "unsupported webdav depth")
                req_body = self._read_bounded_body(MAX_CONTROL_BODY, allow_chunked=False)
                with state.lock:
                    status = state.propfind_status
                    if status not in (200, 207):
                        err_body = f"agy-clash-mock propfind fault {status}".encode("ascii")
                        state.record_audit(
                            surface="webdav",
                            method="PROPFIND",
                            safe_path=WEBDAV_COLLECTION,
                            status=status,
                            auth_ok=True,
                            body_len=len(req_body),
                            response_len=len(err_body),
                            detail=f"fault_status={status}",
                        )
                        extra = {"WWW-Authenticate": 'Basic realm="agy-clash-mock"'} if status == 401 else None
                        self._reply(status, err_body, "text/plain; charset=utf-8", extra_headers=extra)
                        return
                    children: List[Tuple[str, int]] = []
                    if depth is not None and depth.strip() == "1":
                        for name, data in sorted(state.webdav_objects.items()):
                            children.append((f"{WEBDAV_COLLECTION}{name}", len(data)))
                    xml_bytes = render_propfind_xml(WEBDAV_COLLECTION, children)
                    state.record_audit(
                        surface="webdav",
                        method="PROPFIND",
                        safe_path=WEBDAV_COLLECTION,
                        status=status,
                        auth_ok=True,
                        body_len=len(req_body),
                        response_len=len(xml_bytes),
                        response_sha256=_sha256_hex(xml_bytes),
                        detail=f"depth={depth.strip() if depth is not None else '0'}",
                    )
                self._reply(status, xml_bytes, "application/xml; charset=utf-8", extra_headers={"DAV": "1"})
                return
            raise RequestProblem(405, "unsupported method on webdav collection",
                                 extra_headers={"Allow": "OPTIONS, PROPFIND"})

        obj_name = _extract_webdav_object(path)
        if obj_name is None:
            with state.lock:
                state.record_audit(
                    surface="webdav",
                    method=self.command,
                    safe_path="/webdav/<invalid>",
                    status=404,
                    auth_ok=True,
                    detail="disallowed_object_name",
                )
            raise RequestProblem(404, "disallowed webdav object path")

        safe_path = f"{WEBDAV_COLLECTION}{obj_name}"

        if self.command == "PUT":
            if obj_name in RESERVED_NEGATIVE_WEBDAV:
                raise RequestProblem(403, "cannot overwrite reserved negative webdav fixture")
            raw_body = self._read_bounded_body(MAX_WEBDAV_BODY, allow_chunked=True)
            body_sha = _sha256_hex(raw_body)
            with state.lock:
                if state.put_status not in (200, 201, 204):
                    status = state.put_status
                    err_body = f"agy-clash-mock webdav put fault {status}".encode("ascii")
                    state.record_audit(
                        surface="webdav",
                        method="PUT",
                        safe_path=safe_path,
                        status=status,
                        auth_ok=True,
                        body_len=len(raw_body),
                        body_sha256=body_sha,
                        response_len=len(err_body),
                        detail=f"fault_status={status}",
                    )
                    self._reply(status, err_body, "text/plain; charset=utf-8")
                    return
                if obj_name not in state.webdav_objects and len(state.webdav_objects) >= MAX_STORED_WEBDAV_OBJECTS:
                    raise RequestProblem(507, "synthetic webdav storage limit reached")
                existed = obj_name in state.webdav_objects
                state.webdav_objects[obj_name] = raw_body
                meta = inspect_zip_opaque(raw_body)
                state.webdav_meta[obj_name] = meta
                status = 204 if (existed and state.put_status == 201) else state.put_status
                state.record_audit(
                    surface="webdav",
                    method="PUT",
                    safe_path=safe_path,
                    status=status,
                    auth_ok=True,
                    body_len=len(raw_body),
                    body_sha256=body_sha,
                    detail=f"zip_valid={meta['zip_valid']},members={meta['zip_member_count']},crc_ok={meta['zip_crc_ok']}",
                )
            self._reply(status, b"", extra_headers={"ETag": f'"{body_sha[:16]}"'})
            return

        if self.command in ("GET", "HEAD"):
            head_only = self.command == "HEAD"
            with state.lock:
                if obj_name in RESERVED_NEGATIVE_WEBDAV:
                    neg_kind = RESERVED_NEGATIVE_WEBDAV[obj_name]
                    status, payload, content_type = build_negative_webdav_payload(neg_kind)
                    state.record_audit(
                        surface="webdav",
                        method=self.command,
                        safe_path=safe_path,
                        status=status,
                        auth_ok=True,
                        response_len=len(payload),
                        response_sha256=_sha256_hex(payload),
                        detail=f"reserved_negative={neg_kind}",
                    )
                    self._reply(status, payload, content_type, head_only=head_only)
                    return

                if state.get_fault != "none":
                    status, payload, content_type = build_negative_webdav_payload(state.get_fault)
                    state.record_audit(
                        surface="webdav",
                        method=self.command,
                        safe_path=safe_path,
                        status=status,
                        auth_ok=True,
                        response_len=len(payload),
                        response_sha256=_sha256_hex(payload),
                        detail=f"get_fault={state.get_fault}",
                    )
                    self._reply(status, payload, content_type, head_only=head_only)
                    return

                stored = state.webdav_objects.get(obj_name)
                if stored is None:
                    err_body = b"agy-clash-mock backup object not found"
                    state.record_audit(
                        surface="webdav",
                        method=self.command,
                        safe_path=safe_path,
                        status=404,
                        auth_ok=True,
                        response_len=len(err_body),
                        detail="not_found",
                    )
                    self._reply(404, err_body, "text/plain; charset=utf-8", head_only=head_only)
                    return

                digest = _sha256_hex(stored)
                state.record_audit(
                    surface="webdav",
                    method=self.command,
                    safe_path=safe_path,
                    status=200,
                    auth_ok=True,
                    response_len=len(stored),
                    response_sha256=digest,
                    detail="exact_stored_bytes",
                )
            self._reply(
                200,
                stored,
                "application/zip",
                extra_headers={"ETag": f'"{digest[:16]}"'},
                head_only=head_only,
            )
            return

        if self.command == "DELETE":
            if obj_name in RESERVED_NEGATIVE_WEBDAV:
                raise RequestProblem(403, "cannot delete reserved negative webdav fixture")
            with state.lock:
                existed = obj_name in state.webdav_objects
                state.webdav_objects.pop(obj_name, None)
                state.webdav_meta.pop(obj_name, None)
                status = 204 if existed else 404
                state.record_audit(
                    surface="webdav",
                    method="DELETE",
                    safe_path=safe_path,
                    status=status,
                    auth_ok=True,
                )
            if status == 404:
                raise RequestProblem(404, "webdav object not found")
            self._reply(204, b"")
            return

        raise RequestProblem(405, "unsupported method on webdav object",
                             extra_headers={"Allow": "GET, HEAD, PUT, DELETE"})

    def _handle_control(self, subpath: str, state: LiveLoopbackState) -> None:
        if not self._check_bearer_auth(state):
            raise RequestProblem(401, "fixture bearer token required")
        body = self._read_json_object() if self.command in ("POST", "PUT", "PATCH") else {}
        port = self.server.server_address[1]
        with state.lock:
            if subpath == "/status" and self.command == "GET":
                self._reply(200, _encode_json(state.status_snapshot(port)))
                return
            if subpath == "/audit" and self.command == "GET":
                self._reply(200, _encode_json({"audit": state.audit_snapshot()}))
                return
            if subpath == "/reset" and self.command == "POST" and not body:
                state.reset()
                self._reply(204, b"")
                return
            if subpath == "/subs/register" and self.command == "POST":
                if not set(body) <= {"slug", "profile", "revision"} or "slug" not in body:
                    raise RequestProblem(400, "invalid register payload")
                res = state.register_sub(
                    body["slug"],
                    profile=body.get("profile", "alpha"),
                    revision=body.get("revision", 1),
                )
                self._reply(201, _encode_json(res))
                return
            if subpath == "/subs/revision" and self.command == "POST":
                if set(body) != {"slug", "revision"}:
                    raise RequestProblem(400, "invalid revision payload")
                res = state.set_sub_revision(body["slug"], body["revision"])
                self._reply(200, _encode_json(res))
                return
            if subpath == "/subs/fault" and self.command == "POST":
                if set(body) != {"slug", "fault"}:
                    raise RequestProblem(400, "invalid fault payload")
                res = state.set_sub_fault(body["slug"], body["fault"])
                self._reply(200, _encode_json(res))
                return
            if subpath == "/webdav/fault" and self.command == "POST":
                if not body or set(body) - {"propfind_status", "put_status", "get_fault"}:
                    raise RequestProblem(400, "invalid webdav fault payload")
                res = state.set_webdav_fault(
                    propfind_status=body.get("propfind_status"),
                    put_status=body.get("put_status"),
                    get_fault=body.get("get_fault"),
                )
                self._reply(200, _encode_json(res))
                return
        raise RequestProblem(404, "unsupported live control route")

    def dispatch(self) -> None:
        self.close_connection = True
        try:
            path, query = self._validate_origin()
            state: LiveLoopbackState = self.server.state  # type: ignore[attr-defined]
            if path.startswith("/__qa__/live/"):
                self._handle_control(path[len("/__qa__/live"):], state)
                return
            if path == "/webdav" or path.startswith(WEBDAV_COLLECTION):
                self._handle_webdav(path, query, state)
                return
            if path.startswith("/sub/") or _extract_sub_slug(path) is not None:
                self._handle_subscription(path, query, state)
                return
            raise RequestProblem(404, "unsupported loopback route")
        except RequestProblem as error:
            self._reply(
                error.status,
                _encode_json({"error": error.message}),
                extra_headers=error.extra_headers,
            )
        except (ValueError, UnicodeError):
            self._reply(400, _encode_json({"error": "invalid loopback request"}))

    do_GET = do_HEAD = do_POST = do_PUT = do_PATCH = do_DELETE = do_PROPFIND = do_OPTIONS = do_MKCOL = dispatch


class LiveLoopbackServer(ThreadingHTTPServer):
    """Literal IPv4 127.0.0.1 loopback server for real Decky Clash ARM64 UI QA."""

    allow_reuse_address = False

    def __init__(
        self,
        port: int = 0,
        *,
        webdav_user: str = WEBDAV_FAKE_USER,
        webdav_pass: str = WEBDAV_FAKE_PASS,
        control_token: str = FAKE_TOKEN,
    ):
        self.state = LiveLoopbackState(
            webdav_user=webdav_user,
            webdav_pass=webdav_pass,
            control_token=control_token,
        )
        super().__init__((HOST, port), LiveLoopbackHandler)

    def server_bind(self) -> None:
        if hasattr(socket, "SO_EXCLUSIVEADDRUSE"):
            self.socket.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
        # Never reverse-resolve 127.0.0.1 via DNS/getfqdn.
        TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address

    def handle_error(self, _request: Any, _address: Any) -> None:
        # Never print request/peer details or exception tracebacks.
        pass

    def server_close(self) -> None:
        try:
            with self.state.lock:
                self.state.wipe_sensitive_buffers()
        finally:
            super().server_close()

    def manifest(self) -> Dict[str, Any]:
        """Return a strictly redacted manifest (no tokens/passwords)."""
        with self.state.lock:
            return self.state.status_snapshot(self.server_port)


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--port",
        type=int,
        default=0,
        help="local 127.0.0.1 port; 0 selects an ephemeral free port",
    )
    args = parser.parse_args(argv)
    if not 0 <= args.port <= 65535:
        parser.error("port out of range")
    with LiveLoopbackServer(args.port) as server:
        manifest = server.manifest()
        assert_redacted(manifest, location="cli_manifest")
        print(json.dumps(manifest, ensure_ascii=True, sort_keys=True), flush=True)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
