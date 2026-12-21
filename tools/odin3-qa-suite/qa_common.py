"""Local-only output and JSON helpers. Never use a device/Steam directory as output."""
import json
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
