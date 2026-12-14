#!/usr/bin/env python3
"""Assemble a private Odin 3 package from digest-checked ARM64 artifacts.

Never extract an archive on the build host. Take only the WebKit subtree
from a previous private bundle. Leave the operating system and all existing
installs alone. The rotation experiment is a separate opt-in component.
"""

import argparse
import copy
import gzip
import hashlib
import os
import posixpath
import re
import tarfile
import tempfile
from pathlib import Path, PurePosixPath


def digest(stream):
    sha = hashlib.sha256()
    for chunk in iter(lambda: stream.read(1024 * 1024), b""):
        sha.update(chunk)
    return sha.hexdigest()


def require(condition, detail):
    if not condition:
        raise ValueError(detail)


def component(arg):
    name, sha = arg
    require(re.fullmatch("[0-9a-f]{64}", sha), "expected lowercase SHA256")
    return Path(name), sha


def add(out, recorded, arg, prefix, dest, webkit=False):
    source, expected = component(arg)
    require(not source.is_symlink() and source.is_file(), "invalid component")
    with source.open("rb") as fp:
        require(digest(fp) == expected, f"checksum mismatch: {source.name}")
        fp.seek(0)
        with tarfile.open(fileobj=fp, mode="r|gz") as archive:
            for member in archive:
                p = PurePosixPath(member.name)
                require(
                    not p.is_absolute()
                    and ".." not in p.parts
                    and "\\" not in member.name,
                    "unsafe archive path",
                )
                require(p.parts and p.parts[0] == prefix, "unexpected archive prefix")
                rel = p.parts[1:]
                if webkit and rel[:1] != ("webkit",):
                    continue
                # RPM debug indices can point to unbundled developer tools
                # (MiniBrowser and jsc). Never copy the host debug index.
                if webkit and rel[:4] == ("webkit", "usr", "lib", ".build-id"):
                    continue
                new = PurePosixPath("Aurora", dest, *rel)
                require(
                    new not in recorded
                    and not any(
                        parent in recorded and not recorded[parent].isdir()
                        for parent in new.parents
                    ),
                    "duplicate or conflicting paths",
                )
                require(
                    new.name.lower()
                    not in {"steamhost", "steam", "steamclient.so", "steamwebhelper"},
                    "unexpected client component",
                )
                require(
                    member.isdir() or member.isfile() or (webkit and member.issym()),
                    "unexpected member type",
                )
                info = copy.copy(member)
                info.name = str(new)
                info.uid = info.gid = info.mtime = 0
                info.uname = info.gname = ""
                info.pax_headers = {}
                info.mode = 0o755 if member.isdir() or member.mode & 0o111 else 0o644
                if info.issym():
                    require(
                        not posixpath.isabs(info.linkname)
                        and "\\" not in info.linkname,
                        "unsafe WebKit link",
                    )
                    target = posixpath.normpath(
                        posixpath.join(str(new.parent), info.linkname)
                    )
                    require(target.startswith("Aurora/webkit/"), "escaping WebKit link")
                data = archive.extractfile(member) if member.isfile() else None
                out.addfile(info, data)
                recorded[new] = info


def build(args):
    outpath = args.output
    sums = outpath.with_name(outpath.name + ".sha256")
    require(not outpath.exists() and not sums.exists(), "output already exists")
    recorded = {}
    with tempfile.TemporaryDirectory(dir=outpath.parent) as stage:
        archive = Path(stage) / "bundle"
        with (
            archive.open("xb") as file,
            gzip.GzipFile(
                filename="", mode="wb", compresslevel=4, fileobj=file, mtime=0
            ) as gz,
            tarfile.open(fileobj=gz, mode="w|") as out,
        ):
            add(out, recorded, args.aurora, "Aurora-Linux-aarch64", "")
            add(out, recorded, args.sway, "Sway-Odin3-aarch64", "libexec/sway")
            if args.lab:
                add(
                    out,
                    recorded,
                    args.lab,
                    "Odin3-Sway-Rotation-Lab",
                    "libexec/sway-rotation",
                )
            add(out, recorded, args.webkit, "Aurora", "", True)
        for path, info in recorded.items():
            if info.issym():
                t = PurePosixPath(
                    posixpath.normpath(posixpath.join(str(path.parent), info.linkname))
                )
                require(
                    t in recorded and recorded[t].isfile(), "incomplete WebKit link"
                )
            require(
                all(
                    parent in recorded and recorded[parent].isdir()
                    for parent in path.parents
                    if parent.parts
                ),
                "missing parent directory",
            )
        needed = [
            "aurora",
            "launch-aurora",
            "aurora-html-helper",
            "libexec/aurora-html-helper",
            "start-aurora-sway",
            "start-aurora-wayland",
            "libexec/sway/sway",
            "libexec/sway/swaymsg",
            "webkit/usr/libexec/webkit2gtk-4.1/WebKitWebProcess",
        ]
        if args.lab:
            needed += [
                "libexec/sway-rotation/sway",
                "libexec/sway-rotation/libwlroots-0.20.so",
            ]
        for f in needed:
            m = recorded[PurePosixPath("Aurora", f)]
            require(
                m.isfile() and (m.mode & 0o100 or ".so" in f),
                f"missing executable: {f}",
            )
        for f in ["LICENSE", "PINYIN-NOTICE.txt", "libexec/sway/LICENSE"] + (
            [
                "libexec/sway-rotation/SWAY-LICENSE",
                "libexec/sway-rotation/WLROOTS-LICENSE",
            ]
            if args.lab
            else []
        ):
            require(recorded[PurePosixPath("Aurora", f)].isfile(), "missing notices")
        with archive.open("rb") as fp:
            sha = digest(fp)
        os.link(archive, outpath)
        with sums.open("x", encoding="utf8", newline="\n") as fp:
            fp.write(f"{sha}  {outpath.name}\n")
        print(sha, len(recorded), outpath.stat().st_size)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("aurora", "sway", "lab", "webkit"):
        parser.add_argument(
            "--" + key, nargs=2, metavar=("ARCHIVE", "SHA256"), required=key != "lab"
        )
    parser.add_argument("output", type=Path)
    build(parser.parse_args())
