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
