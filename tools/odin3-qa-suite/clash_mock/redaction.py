"""Strict redaction and leak-detection assertions for Clash loopback QA (Python 3.9+).

Never echoes matched secrets or external URLs in findings or exception messages.
"""
from dataclasses import dataclass
import base64
import hashlib
import json
import re
from typing import Any, Iterable, List, Optional, Sequence, Tuple
from urllib.parse import parse_qsl, urlsplit

try:
    from .mock_clash import FAKE_TOKEN, HOST
except ImportError:
    from mock_clash import FAKE_TOKEN, HOST

WEBDAV_FAKE_USER = "agy-test-webdav-user"
WEBDAV_FAKE_PASS = "agy-test-webdav-NOT-A-SECRET"
WEBDAV_FAKE_BASIC = base64.b64encode(
    f"{WEBDAV_FAKE_USER}:{WEBDAV_FAKE_PASS}".encode("utf-8")
).decode("ascii")

DEFAULT_FORBIDDEN_LITERALS: Tuple[str, ...] = (
    FAKE_TOKEN,
    WEBDAV_FAKE_USER,
    WEBDAV_FAKE_PASS,
    WEBDAV_FAKE_BASIC,
)

_URL_RE = re.compile(r"https?://[^\s\"'<>`\]\)]+", re.IGNORECASE)
_PROXY_URI_RE = re.compile(
    r"\b(?:vmess|vless|trojan|ss|ssr|hysteria|hysteria2|hy2|tuic|wireguard|wg|snell|anytls)://[^\s\"'<>`\]\)]+",
    re.IGNORECASE,
)
_USERINFO_URL_RE = re.compile(
    r"https?://[^/\s@\"'<>]+:[^/\s@\"'<>]*@[^\s\"'<>`\]\)]+",
    re.IGNORECASE,
)
_AUTH_HEADER_RE = re.compile(
    r"(?i)\bauthorization\s*[:=]\s*(?:bearer|basic)\s+[A-Za-z0-9._~+/=-]{4,}"
)
_STANDALONE_AUTH_RE = re.compile(
    r"(?i)\b(?:bearer\s+(?:[A-Za-z0-9._~+/=-]{8,})|basic\s+[A-Za-z0-9+/]{8,}={0,2})"
)
_SENSITIVE_QUERY_KEYS = frozenset({
    "token", "secret", "password", "passwd", "pwd", "key",
    "api_key", "apikey", "api-key", "access_token", "access-token",
    "auth", "auth_token", "uuid", "sub_token", "subscribe_token",
})
_SENSITIVE_QUERY_RE = re.compile(
    r"(?i)[?&](?:token|secret|password|passwd|pwd|key|api[_-]?key|access[_-]?token|auth(?:_?token)?|uuid|sub(?:scribe)?_?token)=([^&\s\"'<>`\]\)]+)"
)
_SENSITIVE_FIELD_NAMES = (
    "secret",
    "password",
    "webdav_password",
    "webdav_username",
    "private-key",
    "private_key",
    "pre-shared-key",
    "obfs-password",
    "access_token",
    "refresh_token",
    "api_key",
    "auth_token",
    "bearer_token",
)
_SENSITIVE_FIELD_GROUP = "|".join(re.escape(name) for name in _SENSITIVE_FIELD_NAMES)
_JSON_SECRET_FIELD_RE = re.compile(
    rf'(?i)"(?:{_SENSITIVE_FIELD_GROUP})"\s*:\s*"([^"]+)"'
)
_YAML_SECRET_FIELD_RE = re.compile(
    rf"(?im)^\s*(?:{_SENSITIVE_FIELD_GROUP})\s*:\s*([^\r\n#]+)"
)
_KV_SECRET_FIELD_RE = re.compile(
    rf"(?i)\b(?:{_SENSITIVE_FIELD_GROUP})\s*=\s*([^\s,&;\"'<>]+)"
)
_REDACTION_PLACEHOLDERS = frozenset({
    "<redacted>",
    "[redacted]",
    "***",
    "null",
    "none",
    "~",
    '""',
    "''",
})


@dataclass(frozen=True)
class LeakFinding:
    """Opaque leak finding; never stores or exposes raw sensitive text."""
    rule: str
    location: str
    sha256_prefix: str


class RedactionViolation(AssertionError):
    """Raised when sensitive URLs, credentials, or tokens appear in output."""

    def __init__(self, findings: Sequence[LeakFinding]):
        self.findings = tuple(findings)
        summary = ", ".join(
            f"{item.rule}@{item.location}[{item.sha256_prefix}]"
            for item in self.findings[:8]
        )
        extra = "" if len(self.findings) <= 8 else f" (+{len(self.findings) - 8} more)"
        super().__init__(
            f"Redaction check failed with {len(self.findings)} violation(s): {summary}{extra}"
        )


def _fp(raw: str) -> str:
    return hashlib.sha256(raw.encode("utf-8", errors="replace")).hexdigest()[:8]


def _is_placeholder(value: str) -> bool:
    stripped = value.strip().strip("\"'").strip()
    if not stripped:
        return True
    lower = stripped.lower()
    if lower in _REDACTION_PLACEHOLDERS:
        return True
    if lower.startswith("<redacted") and lower.endswith(">"):
        return True
    return False


def _url_is_allowed(raw_url: str, allowed_urls: Sequence[str]) -> bool:
    cleaned = raw_url.rstrip(".,;:")
    try:
        parsed = urlsplit(cleaned)
    except ValueError:
        return False
    if parsed.username is not None or parsed.password is not None:
        return False
    for key, val in parse_qsl(parsed.query, keep_blank_values=True):
        if key.lower() in _SENSITIVE_QUERY_KEYS and val and not _is_placeholder(val):
            return False
    if any(cleaned.startswith(prefix) for prefix in allowed_urls):
        return True
    hostname = (parsed.hostname or "").lower()
    if hostname == HOST:
        return True
    if hostname.endswith(".invalid"):
        return True
    return False


def scan_text_for_leaks(
    text: str,
    *,
    location: str = "text",
    extra_forbidden: Iterable[str] = (),
    allowed_urls: Sequence[str] = (),
) -> List[LeakFinding]:
    """Scan a string for real subscription URLs, credentials, or tokens."""
    findings: List[LeakFinding] = []
    seen = set()

    def record(rule: str, match_text: str, offset: int) -> None:
        key = (rule, offset, _fp(match_text))
        if key not in seen:
            seen.add(key)
            findings.append(LeakFinding(rule=rule, location=f"{location}:{offset}", sha256_prefix=key[2]))

    for match in _PROXY_URI_RE.finditer(text):
        record("proxy_uri", match.group(0), match.start())

    for match in _USERINFO_URL_RE.finditer(text):
        record("url_userinfo", match.group(0), match.start())

    for match in _URL_RE.finditer(text):
        raw_url = match.group(0)
        if not _url_is_allowed(raw_url, allowed_urls):
            record("external_url", raw_url, match.start())

    for match in _AUTH_HEADER_RE.finditer(text):
        record("auth_header", match.group(0), match.start())

    for match in _STANDALONE_AUTH_RE.finditer(text):
        record("auth_token", match.group(0), match.start())

    for match in _SENSITIVE_QUERY_RE.finditer(text):
        if not _is_placeholder(match.group(1)):
            record("sensitive_query", match.group(0), match.start())

    for pattern, rule in (
        (_JSON_SECRET_FIELD_RE, "json_secret_field"),
        (_YAML_SECRET_FIELD_RE, "yaml_secret_field"),
        (_KV_SECRET_FIELD_RE, "kv_secret_field"),
    ):
        for match in pattern.finditer(text):
            val = match.group(1)
            if not _is_placeholder(val):
                record(rule, match.group(0), match.start())

    forbidden = list(DEFAULT_FORBIDDEN_LITERALS) + [
        item for item in extra_forbidden if isinstance(item, str) and item
    ]
    for literal in forbidden:
        start = 0
        while True:
            idx = text.find(literal, start)
            if idx < 0:
                break
            record("forbidden_literal", literal, idx)
            start = idx + len(literal)

    return findings


def scan_object_for_leaks(
    obj: Any,
    *,
    location: str = "root",
    extra_forbidden: Iterable[str] = (),
    allowed_urls: Sequence[str] = (),
) -> List[LeakFinding]:
    """Recursively inspect strings, bytes, dicts, and lists for leaks."""
    extra_tuple = tuple(extra_forbidden)
    findings: List[LeakFinding] = []
    if isinstance(obj, bytes):
        decoded = obj.decode("utf-8", errors="replace")
        findings.extend(
            scan_text_for_leaks(
                decoded, location=location, extra_forbidden=extra_tuple, allowed_urls=allowed_urls
            )
        )
        return findings
    if isinstance(obj, str):
        findings.extend(
            scan_text_for_leaks(
                obj, location=location, extra_forbidden=extra_tuple, allowed_urls=allowed_urls
            )
        )
        return findings
    if isinstance(obj, dict):
        for key, value in obj.items():
            key_str = str(key)
            child_loc = f"{location}.{key_str}"
            findings.extend(
                scan_text_for_leaks(
                    key_str, location=f"{child_loc}#key",
                    extra_forbidden=extra_tuple, allowed_urls=allowed_urls,
                )
            )
            if key_str.lower() in _SENSITIVE_FIELD_NAMES and isinstance(value, str):
                if not _is_placeholder(value):
                    findings.append(
                        LeakFinding(rule="dict_secret_field", location=child_loc, sha256_prefix=_fp(value))
                    )
            if key_str.lower() == "webdav_url" and isinstance(value, str) and value.strip():
                if not _is_placeholder(value) and not _url_is_allowed(value.strip(), allowed_urls):
                    findings.append(
                        LeakFinding(rule="external_webdav_url", location=child_loc, sha256_prefix=_fp(value))
                    )
            findings.extend(
                scan_object_for_leaks(
                    value, location=child_loc, extra_forbidden=extra_tuple, allowed_urls=allowed_urls
                )
            )
        # Also scan serialized JSON to catch split or structured patterns.
        try:
            serialized = json.dumps(obj, ensure_ascii=False, sort_keys=True)
        except (TypeError, ValueError):
            serialized = ""
        if serialized:
            for finding in scan_text_for_leaks(
                serialized, location=f"{location}#json",
                extra_forbidden=extra_tuple, allowed_urls=allowed_urls,
            ):
                if not any(
                    f.rule == finding.rule and f.sha256_prefix == finding.sha256_prefix
                    for f in findings
                ):
                    findings.append(finding)
        return findings
    if isinstance(obj, (list, tuple, set)):
        for index, item in enumerate(obj):
            findings.extend(
                scan_object_for_leaks(
                    item, location=f"{location}[{index}]",
                    extra_forbidden=extra_tuple, allowed_urls=allowed_urls,
                )
            )
        return findings
    return findings


def assert_redacted(
    payload: Any,
    *,
    location: str = "payload",
    extra_forbidden: Iterable[str] = (),
    allowed_urls: Sequence[str] = (),
) -> None:
    """Assert that payload contains zero real URLs, credentials, or tokens."""
    findings = scan_object_for_leaks(
        payload,
        location=location,
        extra_forbidden=extra_forbidden,
        allowed_urls=allowed_urls,
    )
    if findings:
        raise RedactionViolation(findings)


def redact_url(url: str) -> str:
    """Return loopback origin+path with no userinfo/query, or redact external URLs."""
    try:
        parsed = urlsplit(url.strip())
    except ValueError:
        return "<REDACTED:invalid-url>"
    if parsed.scheme.lower() not in ("http", "https"):
        return "<REDACTED:non-http-url>"
    if parsed.username is not None or parsed.password is not None:
        return "<REDACTED:url-userinfo>"
    hostname = (parsed.hostname or "").lower()
    if hostname != HOST:
        return "<REDACTED:external-url>"
    port_suffix = f":{parsed.port}" if parsed.port is not None else ""
    safe_path = parsed.path or "/"
    return f"{parsed.scheme.lower()}://{HOST}{port_suffix}{safe_path}"


def redact_text(text: str, *, extra_forbidden: Iterable[str] = ()) -> str:
    """Replace any sensitive URLs, credentials, tokens, or secrets with placeholders."""
    redacted = _PROXY_URI_RE.sub("<REDACTED:proxy-uri>", text)
    redacted = _USERINFO_URL_RE.sub("<REDACTED:url-userinfo>", redacted)
    redacted = _AUTH_HEADER_RE.sub("Authorization: <REDACTED:auth>", redacted)
    redacted = _STANDALONE_AUTH_RE.sub("<REDACTED:auth-token>", redacted)
    redacted = _SENSITIVE_QUERY_RE.sub(
        lambda m: m.group(0).split("=", 1)[0] + "=<REDACTED:query>",
        redacted,
    )
    redacted = _URL_RE.sub(
        lambda m: m.group(0) if _url_is_allowed(m.group(0), ()) else "<REDACTED:external-url>",
        redacted,
    )
    redacted = _JSON_SECRET_FIELD_RE.sub(
        lambda m: m.group(0).split(":", 1)[0] + ': "<REDACTED:secret>"',
        redacted,
    )
    redacted = _YAML_SECRET_FIELD_RE.sub(
        lambda m: m.group(0).split(":", 1)[0] + ": <REDACTED:secret>",
        redacted,
    )
    redacted = _KV_SECRET_FIELD_RE.sub(
        lambda m: m.group(0).split("=", 1)[0] + "=<REDACTED:secret>",
        redacted,
    )
    for literal in list(DEFAULT_FORBIDDEN_LITERALS) + [
        item for item in extra_forbidden if isinstance(item, str) and item
    ]:
        redacted = redacted.replace(literal, "<REDACTED:literal>")
    return redacted


_YAML_FORBIDDEN_KEYS_RE = re.compile(
    r"(?im)^\s*(?:-\s*)?(?:server|uuid|password|cipher|private-key|pre-shared-key|obfs-password|auth-str|sni)\s*:"
)
_YAML_NONZERO_PORT_RE = re.compile(
    r"(?im)^\s*(?:port|socks-port|mixed-port|redir-port|tproxy-port)\s*:\s*([0-9]+)\s*$"
)
_YAML_ALLOW_LAN_TRUE_RE = re.compile(r"(?im)^\s*allow-lan\s*:\s*true\b")
_YAML_WILDCARD_BIND_RE = re.compile(r"(?im)^\s*(?:external-controller|bind-address)\s*:\s*[\"']?(?:0\.0\.0\.0|\[::\]|\*)")


def assert_synthetic_yaml_safe(yaml_text: str) -> None:
    """Verify a synthetic Clash/Mihomo YAML subscription is strictly harmless."""
    if not isinstance(yaml_text, str) or not yaml_text.strip():
        raise AssertionError("synthetic YAML must be a non-empty string")
    assert_redacted(yaml_text, location="synthetic_yaml")
    if _YAML_ALLOW_LAN_TRUE_RE.search(yaml_text):
        raise AssertionError("synthetic YAML must never enable allow-lan")
    if _YAML_WILDCARD_BIND_RE.search(yaml_text):
        raise AssertionError("synthetic YAML must never bind non-loopback addresses")
    if _YAML_FORBIDDEN_KEYS_RE.search(yaml_text):
        raise AssertionError("synthetic YAML must not define real proxy servers or credentials")
    for match in _YAML_NONZERO_PORT_RE.finditer(yaml_text):
        if int(match.group(1)) != 0:
            raise AssertionError("synthetic YAML traffic ports must be 0")
    for required in ("mode:", "proxies: []", "proxy-groups:", "rules:", "MATCH,DIRECT"):
        if required not in yaml_text:
            raise AssertionError(f"synthetic YAML missing required harmless marker: {required}")
