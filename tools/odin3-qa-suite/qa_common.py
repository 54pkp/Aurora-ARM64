"""Local-only output and JSON helpers. Never use a device/Steam directory as output."""
import errno
import json
import math
import stat
import struct
import time
import os
import re
import tempfile
from pathlib import Path


def qa_root():
    return Path.home() / "agy-qa-output"


def output_path(rel):
    rel = Path(rel)
    if rel.is_absolute() or not rel.parts or any(
        p in (".", "..") or not re.fullmatch(r"[a-zA-Z0-9][\w.-]{0,95}", p)
        for p in rel.parts
    ):
        raise ValueError("output must be a relative name below ~/agy-qa-output")
    root = qa_root()
    dest = root / rel
    # Reject links/junctions before creating anything, not after the write.
    if root.resolve() != root or dest.resolve() != dest:
        raise ValueError("linked output paths are not allowed")
    return dest


def save_json(rel, obj):
    path = output_path(rel)
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    fd, tmp = tempfile.mkstemp(prefix=".agy-", dir=path.parent)
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as f:
            json.dump(obj, f, ensure_ascii=False, sort_keys=True, indent=2)
            f.write("\n")
        os.replace(tmp, path)
    finally:
        if os.path.exists(tmp):
            os.unlink(tmp)
    return path


def read_json(path):
    with Path(path).open(encoding="utf-8") as f:
        return json.load(f)


def device_only():
    if os.name != "posix" or not Path("/proc/sys/kernel/random/boot_id").is_file():
        raise RuntimeError("live mode requires the owner's Odin/Linux user session")
    if os.geteuid() == 0:
        raise RuntimeError("run as the owner, never as root")

# The producer publishes one small JSON object by replacing the previous file.
_STATE_LIMIT = 8192


def _state_path(path):
    p = Path(path)
    roots = [Path(tempfile.gettempdir())] if os.name == "nt" else [Path("/tmp")]
    runtime = os.environ.get("XDG_RUNTIME_DIR")
    if runtime and Path(runtime).is_absolute() and Path(runtime).parent != Path(runtime):
        roots.append(Path(runtime))
    if (not p.is_absolute() or p.suffix != ".json" or ".." in p.parts or
            any(":" in part for part in p.parts[1:]) or
            not any(root in p.parents for root in roots)):
        raise ValueError("QA state must be an absolute .json below the runtime or temp directory")
    return p


def _state_bytes(path):
    p = _state_path(path)
    if os.name == "posix":
        # Pin each directory: lstat-then-open or resolve alone is not sufficient.
        from contextlib import ExitStack
        with ExitStack() as opened:
            flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
            parent = os.open(p.anchor, flags)
            opened.callback(os.close, parent)
            for part in p.parts[1:-1]:
                parent = os.open(part, flags, dir_fd=parent)
                opened.callback(os.close, parent)
            fd = os.open(p.name, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW, dir_fd=parent)
            with os.fdopen(fd, "rb") as src:
                info = os.fstat(src.fileno())
                if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or info.st_nlink != 1:
                    raise ValueError("QA state must be an owned regular file")
                return src.read(_STATE_LIMIT + 1)
    # Windows fixtures: refuse reparse points (including directory junctions).
    def check():
        for part in (p, *p.parents):
            info = part.lstat()
            if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400:
                raise ValueError("linked QA state paths are not allowed")
        info = p.stat()
        if not stat.S_ISREG(info.st_mode) or info.st_nlink > 1:
            raise ValueError("QA state must be a plain file")
        return info
    before = check()
    with p.open("rb") as src:
        if not os.path.samestat(before, os.fstat(src.fileno())):
            return b""
        data = src.read(_STATE_LIMIT + 1)
        if not os.path.samestat(before, check()):
            return b""
        return data


DECKY_MANAGEMENT_ROUTES = (
    "closed", "catalog_list", "plugin_detail", "zip_picker",
    "stage_verifying", "stage_review", "stage_applying",
    "action_review", "action_applying", "grants_list",
    "grants_review", "store_browser",
)
DECKY_STAGE_OPERATIONS = ("install", "upgrade", "rollback", "uninstall")
_SLUG_RE = re.compile(r"[a-z0-9_]{1,64}")


def _nonneg_int(value):
    return type(value) is int and 0 <= value < 2**31


def _safe_loader_version(value):
    if value is None:
        return True
    return (isinstance(value, str) and 0 < len(value) <= 64
            and "/" not in value and "\\" not in value and ".." not in value
            and not any(ord(c) < 0x20 or ord(c) == 0x7f for c in value))


def parse_decky_management_telemetry(obj):
    """Validate and project read-only Decky management & Loader health telemetry."""
    if not isinstance(obj, dict):
        return None
    if type(obj.get("open")) is not bool:
        return None
    route = obj.get("route")
    if not isinstance(route, str) or route not in DECKY_MANAGEMENT_ROUTES:
        return None
    notice = obj.get("notice")
    if not isinstance(notice, str) or not _SLUG_RE.fullmatch(notice):
        return None
    stage_op = obj.get("stage_operation")
    if stage_op is not None and (not isinstance(stage_op, str) or stage_op not in DECKY_STAGE_OPERATIONS):
        return None
    if (type(obj.get("stage_synced")) is not bool
            or type(obj.get("pending_upgrade_reconcile")) is not bool):
        return None
    refresh_error = obj.get("refresh_error")
    if refresh_error is not None and (not isinstance(refresh_error, str) or not _SLUG_RE.fullmatch(refresh_error)):
        return None
    health = obj.get("loader_health")
    if not isinstance(health, dict):
        return None
    count_keys = (
        "total_plugins", "enabled_plugins", "disabled_plugins",
        "hidden_plugins", "inconsistent_count", "quarantined_count",
    )
    if (type(health.get("connected")) is not bool
            or not _safe_loader_version(health.get("loader_version"))
            or type(health.get("version_supported")) is not bool
            or type(health.get("backend_health_verified")) is not bool
            or any(not _nonneg_int(health.get(k)) for k in count_keys)):
        return None
    return {
        "open": obj["open"],
        "route": route,
        "notice": notice,
        "stage_operation": stage_op,
        "stage_synced": obj["stage_synced"],
        "pending_upgrade_reconcile": obj["pending_upgrade_reconcile"],
        "refresh_error": refresh_error,
        "loader_health": {
            "connected": health["connected"],
            "loader_version": health.get("loader_version"),
            "version_supported": health["version_supported"],
            "backend_health_verified": health["backend_health_verified"],
            **{k: health[k] for k in count_keys},
        },
    }


def read_decky_management_telemetry(path):
    """Return validated read-only Decky management/Loader health telemetry, or None."""
    try:
        raw = _state_bytes(path)
    except OSError as exc:
        if exc.errno in (errno.ELOOP, errno.ENOTDIR):
            raise ValueError("linked or invalid QA state path") from exc
        return None
    if len(raw) > _STATE_LIMIT or len(raw.splitlines()) > 10:
        return None
    try:
        obj = json.loads(raw.decode("utf-8"))
    except (ValueError, RecursionError):
        return None
    if not isinstance(obj, dict):
        return None
    return parse_decky_management_telemetry(obj.get("decky_management"))


def read_qa_state(path):
    """Return only public UI location fields, or None while the file is incomplete."""
    try:
        raw = _state_bytes(path)
    except OSError as exc:
        if exc.errno in (errno.ELOOP, errno.ENOTDIR):
            raise ValueError("linked or invalid QA state path") from exc
        return None
    if len(raw) > _STATE_LIMIT or len(raw.splitlines()) > 10:
        return None
    try:
        obj = json.loads(raw.decode("utf-8"))
    except (ValueError, RecursionError):
        return None
    if not isinstance(obj, dict) or not isinstance(obj.get("screen"), str) or not obj["screen"]:
        return None
    keys = ("screen", "tab", "focused_id", "focused_label", "modal")
    if any(obj.get(k) is not None and (not isinstance(obj[k], str) or len(obj[k]) > 256) for k in keys):
        return None
    return {k: obj.get(k) for k in keys}


def wait_for_qa_state(path, predicate, timeout_s=2.0, poll_s=0.02):
    """Return the first matching stable object, or None at the monotonic deadline."""
    if not (math.isfinite(timeout_s) and 0 <= timeout_s <= 120 and
            math.isfinite(poll_s) and 0 < poll_s <= 2):
        raise ValueError("invalid polling interval")
    end = time.monotonic() + timeout_s
    while True:
        state = read_qa_state(path)
        if state is not None and predicate(state):
            return state
        remaining = end - time.monotonic()
        if remaining <= 0:
            return None
        time.sleep(min(poll_s, remaining))


def compress_png_to_jpeg(src, max_bytes=400_000, quality=90):
    """Return a native-resolution delivery copy (or the untouched original)."""
    src = Path(src)
    if src.suffix.lower() != ".png" or max_bytes < 0 or not 1 <= quality <= 100:
        raise ValueError("expected PNG, nonnegative threshold and JPEG quality 1..100")
    if src.resolve() != src.absolute():
        raise ValueError("linked PNG path")
    if not max_bytes < src.stat().st_size <= 16_000_000:
        return src
    data = src.read_bytes()
    if (len(data) < 33 or data[:16] != b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR" or
            struct.unpack(">II", data[16:24]) != (1920, 1080)):
        return src
    from vision import encode_delivery_jpeg
    jpeg = encode_delivery_jpeg(data, quality)
    if not jpeg:
        return src
    dst = src.with_suffix(".jpg")
    if dst.resolve() != dst.absolute():
        raise ValueError("linked JPEG destination")
    fd, tmp = tempfile.mkstemp(prefix=".qa-jpeg-", dir=dst.parent)
    try:
        with os.fdopen(fd, "wb") as out:
            out.write(jpeg)
        os.replace(tmp, dst)
    finally:
        if os.path.exists(tmp):
            os.unlink(tmp)
    return dst
