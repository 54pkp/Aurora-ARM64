#!/usr/bin/env python3
"""Stage two already authenticated, same-run ARM64 artifacts for the offline VM.

Local checksums detect corruption, not provenance. Only the workflow can enforce
the source run, commit, artifact identities and download digests before this step.
No archive member is executed or used to construct a destination path.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import tarfile
import zlib

REPO = Path(__file__).resolve().parents[2]
ROOT = "Aurora-Linux-aarch64"
BIN = "odin3-host-check"
HOST = "libexec/decky/"
REAL = HOST + "real/"
WRAPPER = HOST + "start-host"
MIB = 1024 * 1024
ASSETS = {"start-host": 0o755, "bridge.py": 0o644, "host.js": 0o644, "NOTICE": 0o644}
# check.py:stage emits USTAR files without any directory entries, in this order.
STAGE = {BIN: 0o755, WRAPPER: 0o755, **{REAL + k: v for k, v in ASSETS.items()}}
# Match linux-arm64.yml, including both generated guides. Never copy the application.
PRODUCT = {ROOT + suffix + "/": 0o755 for suffix in ("", "/libexec", "/libexec/decky")}
for mode, names in (
    (0o755, ("aurora", "aurora-html-helper", "launch-aurora", "start-aurora-wayland",
             "start-aurora-sway", "libexec/aurora-html-helper", "libexec/odin3-planes")),
    (0o644, ("LICENSE", "README.md", "README.zh-CN.md", "PINYIN-NOTICE.txt", "icon.png",
             "libexec/odin3-fex-wayland.json", "libexec/odin3-shell-graphics")),
    ((0o644, 0o755), ("libaurora_htmlsurface.so", "libVkLayer_aurora_overlay.so")),
):
    PRODUCT.update({ROOT + "/" + name: mode for name in names})
PREFIX = ROOT + "/" + HOST
PRODUCT.update({PREFIX + k: v for k, v in ASSETS.items()})
# A pre-voice historical artifact may omit this exact notice; never stage it.
VOICE_NOTICE = ROOT + "/STEAMINRUST-VOICE-LICENSE.txt"
VOICE_NOTICE_SIZE = 1224
VOICE_NOTICE_SHA256 = "cc1f5ecab8a1cb95ffc8d6f39ee91505d5c68b7e6a6cd057bcb2d1ea30fbfc12"


class Invalid(ValueError):
    """A fixed failure message safe to log on the runner."""


def need(ok, reason):
    if not ok:
        raise Invalid(reason)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def safe_parent(path):
    need(".." not in path.parts and path.name, "unsafe local path")
    for part in reversed(path.absolute().parents):
        meta = part.lstat()
        need(stat.S_ISDIR(meta.st_mode) and not getattr(meta, "st_file_attributes", 0) & 0x400,
             "linked or invalid parent")


def read_file(path, limit):
    safe_parent(path)
    info = path.lstat()
    need(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and 0 < info.st_size <= limit
         and not getattr(info, "st_file_attributes", 0) & 0x400, "invalid local file")
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_BINARY", 0)
    with os.fdopen(os.open(path, flags | getattr(os, "O_NONBLOCK", 0)), "rb") as stream:
        need(os.path.samestat(info, os.fstat(stream.fileno())), "file changed")
        data = stream.read(info.st_size + 1)
    need(len(data) == info.st_size, "file changed")
    return data


def inflate(data, maximum):
    """Bound each gzip read, including skipped product files, metadata and padding."""
    decoder = zlib.decompressobj(16 + zlib.MAX_WBITS)
    for offset in range(0, len(data), 65536):
        chunk = data[offset:offset + 65536]
        while chunk:
            buf = decoder.decompress(chunk, min(maximum + 1, 65536))
            maximum -= len(buf)
            need(maximum >= 0 and not decoder.unused_data, "oversize or trailing gzip")
            chunk = decoder.unconsumed_tail
            if buf:
                yield buf
    need(decoder.eof, "truncated gzip")


def collect(path, fixture):
    name = (BIN if fixture else ROOT) + ".tar.gz"
    need(path.name == name, "unexpected artifact name")
    sidecar = read_file(path.with_name(name + ".sha256"), 512)
    data = read_file(path, (160 if fixture else 512) * MIB)
    need(sidecar == (sha(data) + "  " + name + "\n").encode(), "bad sidecar")
    pending = bytearray()
    chunks = inflate(data, (160 if fixture else 1024) * MIB)

    def take(n):
        while len(pending) < n:
            chunk = next(chunks, None)
            need(chunk, "truncated tar")
            pending.extend(chunk)
        result = bytes(pending[:n])
        del pending[:n]
        return result

    remaining = {**STAGE, "SHA256SUMS": 0o644} if fixture else PRODUCT.copy()
    optional = {} if fixture else {VOICE_NOTICE: 0o644}
    files = {}
    while True:
        raw = take(512)
        if raw == bytes(512):
            need(not remaining and take(512) == bytes(512), "incomplete archive")
            # Only zero-fill to the end of the final 20-block tar record.
            for chunk in chunks:
                pending.extend(chunk)
                need(len(pending) < 10240, "trailing data")
            need(len(pending) < 10240 and len(pending) % 512 == 0 and not any(pending),
                 "unexpected tar tail")
            return files

        # Only the short names and ordinary headers emitted by GNU tar and
        # check.py. Reject PAX, GNU extensions, links and hidden pathname suffixes.
        need(raw[257:265] in (b"ustar  \0", b"ustar\x0000") and not any(raw[345:])
             and not any(raw[157:257]), "unsupported tar metadata")
        member = tarfile.TarInfo.frombuf(raw, "ascii", "strict")
        key = raw[:100].rstrip(b"\0").decode("ascii")
        mode = remaining.pop(key, None)
        if mode is None:
            mode = optional.pop(key, None)
        need(mode is not None and member.mode in (mode if isinstance(mode, tuple) else (mode,)),
             "unexpected or duplicate path or mode")
        if key.endswith("/"):
            need(raw[156:157] == b"5" and member.size == 0, "invalid directory")
            continue
        keep = fixture or key.startswith(PREFIX)
        limit = 512 * MIB
        if keep:
            limit = {BIN: 128 * MIB, "SHA256SUMS": 2048, "NOTICE": MIB,
                     "host.js": 8 * MIB}.get(key.rsplit("/", 1)[-1], 128 * 1024)
        need(raw[156:157] == b"0" and 0 < member.size <= limit, "invalid file")
        if not fixture and key == VOICE_NOTICE:
            need(member.size == VOICE_NOTICE_SIZE, "invalid voice notice size")
            need(sha(take(member.size)) == VOICE_NOTICE_SHA256, "voice notice checksum mismatch")
        elif keep:
            files[key] = take(member.size)
        else:
            for offset in range(0, member.size, 65536):
                take(min(65536, member.size - offset))
        need(not any(take(-member.size % 512)), "nonzero tar padding")


def prepare(aurora, fixture, out, repo=REPO):
    safe_parent(out)
    product = collect(aurora, False)
    stage = collect(fixture, True)
    sums = "".join(sha(stage[name]) + "  " + name + "\n" for name in STAGE)
    need(stage["SHA256SUMS"] == sums.encode(), "bad fixture manifest")
    for name in ASSETS:
        need(product[PREFIX + name] == stage[REAL + name], "different packaged assets")
    for name in ("start-host", "bridge.py"):
        source = repo / "packaging/odin3/decky" / name
        need(product[PREFIX + name] == read_file(source, 128 * 1024), "wrong checkout")
    need(stage[WRAPPER] == read_file(repo / "tools/odin3-decky-host-check/start-host", 128 * 1024),
         "wrong fixture launcher")
    launcher = product[PREFIX + "start-host"]
    need(all(flag in launcher for flag in (b"--unshare-all", b"--clearenv", b"--die-with-parent"))
         and b"\r" not in launcher + stage[WRAPPER], "bad launcher")
    js = product[PREFIX + "host.js"]
    need(b"AuroraDecky" in js and b"keyboard" in js, "missing frontend")
    exe = stage[BIN]
    need(exe[:6] == b"\x7fELF\x02\x01" and exe[18:20] == b"\xb7\0"
         and not any(marker in exe for marker in
                     (b"127.0.0.1:1337", b"/auth/token", b"ws://localhost:1337")),
         "unexpected host check executable")
    need(all(stage[k] in exe for k in STAGE if k not in (BIN, REAL + "NOTICE")),
         "fixture does not embed staged host")

    # The VM drops privileges after unpacking a root-owned cpio. Keep the outer
    # runner directory private, but ensure packaged/ and stage/ remain traversable.
    out.mkdir(mode=0o700)
    try:
        for folder, modes, files, prefix in (
            ("packaged/" + HOST, ASSETS, product, PREFIX),
            ("check/stage", {**STAGE, "SHA256SUMS": 0o644}, stage, ""),
        ):
            for key, mode in modes.items():
                target = out / folder / key
                target.parent.mkdir(parents=True, exist_ok=True)
                for parent in target.parents:
                    if parent == out:
                        break
                    parent.chmod(0o755)
                with target.open("xb") as stream:
                    stream.write(files[prefix + key])
                target.chmod(mode)
    except BaseException:
        shutil.rmtree(out)
        raise
    return sha(js)


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    for key in ("aurora", "fixture", "out"):
        parser.add_argument("--" + key, type=Path, required=True)
    args = parser.parse_args()
    try:
        digest = prepare(args.aurora, args.fixture, args.out)
    except Invalid as error:
        parser.exit(1, "Decky artifact check failed: " + str(error) + "\n")
    except (OSError, ValueError, tarfile.TarError, zlib.error, OverflowError):
        parser.exit(1, "Decky artifact preparation failed\n")
    print(json.dumps({"staged": True, "host_js_sha256": digest}))


if __name__ == "__main__":
    main()
