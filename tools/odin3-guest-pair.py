#!/usr/bin/env python3
"""Read-only preflight of standalone Windows guest artifacts, before host admission.

An independently pinned source.json has schema aurora.steamclient.sources.v1
and a files object keyed by the two final DLL names. Each producer supplies
its own build_id (unique to a run AND attempt), revision, crate, target,
profile, features and sha256. Never infer these claims from the PE header.
Use an isolated staging directory with source.json, steamclient32.dll and
steamclient64.dll. The respective targets are i686-pc-windows-msvc and
x86_64-pc-windows-msvc, with crate crates/steamclient, profile release and
features ["odin-standalone"]. Supply the externally reviewed record digest,
never a digest discovered in the input. Only the explicit verification modes
admit additional files. No host action, installation or runtime acceptance.
"""
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import stat
import struct
import sys

# Import only our adjacent, reviewed packer policy, never from the input tree.
client = runpy.run_path(str(Path(__file__).with_name("odin3_client.py")))
require, sha = client["require"], client["sha"]
NAMES = client["NAMES"]
TARGETS = dict(zip(NAMES, ("i686-pc-windows-msvc", "x86_64-pc-windows-msvc")))
MAX_DLL = 128 * 1024 * 1024
# Entire bounded DOS/PE prefix, optional header and at most 96 section entries.
MAX_HEAD = 65536 + 65535 + 96 * 40


class Rejected(ValueError):
    """Only fixed local stage labels may reach the console."""


@contextmanager
def checking(stage):
    try:
        yield
    except (OSError, ValueError, RecursionError):
        raise Rejected(stage) from None


def build_record(source, revision):
    require(isinstance(revision, str) and re.fullmatch("[a-f0-9]{40}", revision),
            "expected a full source revision")
    require(type(source) is dict and source.keys() == {"schema", "files"}
            and source["schema"] == "aurora.steamclient.sources.v1"
            and type(source["files"]) is dict and source["files"].keys() == TARGETS.keys(),
            "expected two guest source records")
    files = {}
    builds = set()
    for name, target in TARGETS.items():
        row = source["files"][name]
        require(type(row) is dict and row.keys() == {
            "build_id", "revision", "crate", "profile", "features", "target", "sha256"
        }, "invalid guest source fields")
        require(isinstance(row["build_id"], str)
                and re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,95}", row["build_id"])
                and row["revision"] == revision and row["crate"] == "crates/steamclient"
                and row["target"] == target and row["profile"] == "release"
                and row["features"] == ["odin-standalone"], "unexpected guest build or target")
        builds.add(row["build_id"])
        files[name] = sha(row["sha256"])
    require(len(builds) == 1 and len(set(files.values())) == 2, "mixed builds or repeated guest")
    return dict(schema="aurora.steamclient.build.v1", crate="crates/steamclient",
                revision=revision, standalone=True, targets=TARGETS, files=files)


def validate_image(head, length, bits):
    client["validate"](head, bits)
    # A complete table in the prefix alone cannot rule out a truncated body.
    offset, = struct.unpack_from("<I", head, 60)
    count, optional = struct.unpack_from("<H12xH", head, offset + 6)
    table = offset + 24 + optional
    executable = False
    for pos in range(table, table + 40 * count, 40):
        size, start, flags = struct.unpack_from("<II12xI", head, pos + 16)
        if size:
            require(table + 40 * count <= start and start + size <= length, "invalid section extent")
            executable |= bool(flags & 0x20000000)
    require(executable, "no executable guest section")


def inventory(root, fd, wanted):
    # Recheck the complete set at the end. A producer can finish replacing
    # x86 while the verifier is still hashing x64 in the same staging folder.
    files = {}
    with os.scandir(root if fd is None else fd) as listing:
        for entry in listing:
            require(entry.name in wanted and entry.name not in files, "unexpected guest entry")
            attrs = client["plain"](root / entry.name)
            require(stat.S_ISREG(attrs.st_mode) and attrs.st_nlink == 1, "invalid or linked guest file")
            files[entry.name] = (attrs.st_dev, attrs.st_ino, attrs.st_size, attrs.st_mtime_ns, attrs.st_ctime_ns)
    require(files.keys() == wanted, "missing guest entry")
    return files


@contextmanager
def directory(path, wanted):
    root = Path(path)
    require(root.is_absolute() and ".." not in root.parts and not root.anchor.startswith(("//", "\\\\")),
            "expected an absolute local directory")
    if os.name == "nt":
        require(all(not part.endswith((" ", ".")) and ":" not in part for part in root.parts[1:]),
                "ambiguous local directory")
    # Do not resolve paths first. This would erase symlink/junction evidence.
    fd = None
    try:
        for parent in (*reversed(root.parents), root):
            meta = client["plain"](parent)
            require(stat.S_ISDIR(meta.st_mode), "linked or invalid guest directory")
            if os.name == "posix":
                previous = fd
                fd = os.open(parent.name if previous is not None else parent.anchor,
                             os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=previous)
                if previous is not None:
                    os.close(previous)
                require(os.path.samestat(meta, os.fstat(fd)), "guest directory changed")
        before = inventory(root, fd, wanted)
        yield root, fd
        require(os.path.samestat(meta, client["plain"](root))
                and before == inventory(root, fd, wanted), "guest directory changed")
    finally:
        if fd is not None:
            os.close(fd)


def snapshot(folder, name, pin, limit):
    # Only fixed policy names reach this function. Never open a path from JSON.
    root, parent = folder
    attrs = client["plain"](root / name)
    require(stat.S_ISREG(attrs.st_mode) and attrs.st_nlink == 1 and 0 < attrs.st_size <= limit,
            "invalid or linked guest file")
    flags = (os.O_RDONLY | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0)
             | getattr(os, "O_NONBLOCK", 0))
    fd = os.open(name if parent is not None else root / name, flags, dir_fd=parent)
    digest = hashlib.sha256()
    head = bytearray()
    total = 0
    with os.fdopen(fd, "rb") as stream:
        require(os.path.samestat(attrs, os.fstat(fd)), "guest file changed")
        while block := stream.read(65536):
            total += len(block)
            require(total <= attrs.st_size, "guest file grew")
            digest.update(block)
            head.extend(block[:MAX_HEAD - len(head)])
    require(total == attrs.st_size, "guest file changed")
    require(digest.hexdigest() == sha(pin), "guest digest mismatch")
    return bytes(head), total


def canonical(record):
    return (json.dumps(record, sort_keys=True, separators=(",", ":")) + "\n").encode("ascii")


def verify(root, revision, source_pin, build_pin=None, receipt_pins=None):
    wanted = {"source.json", *NAMES}
    sha(source_pin)
    if build_pin is not None:
        sha(build_pin)
        wanted.add("build.json")
    if receipt_pins is not None:
        require(build_pin is not None and len(receipt_pins) == 3, "receipts require a pinned build")
        accept_pin, host_pin, archive_pin = map(sha, receipt_pins)
        wanted.update(("acceptance.json", "host.json"))

    def record(name, pin):
        raw, _ = snapshot(folder, name, pin, 65536)
        return json.loads(raw.decode("utf8"), object_pairs_hook=client["unique"])

    with directory(root, wanted) as folder:
        with checking("source.json digest or build provenance"):
            build = build_record(record("source.json", source_pin), revision)
        if build_pin is not None:
            with checking("build.json digest or contents"):
                stored = record("build.json", build_pin)
                require(stored == build and stored["standalone"] is True, "guest build record mismatch")
        if receipt_pins is not None:
            # Use the exact private packer checks but never call append_pair.
            # A receipt check does not test the actual host or the DLLs.
            with checking("host or offline acceptance receipts"):
                _, files, exe_pin = client["admission"]((folder[0], build_pin, accept_pin, host_pin), archive_pin)
                # odin3-bundle-check requires three distinct component pins.
                require(exe_pin not in files.values(), "repeated host and guest pin")
        for name, bits in zip(NAMES, (32, 64)):
            with checking(name + " file or SHA256"):
                head, length = snapshot(folder, name, build["files"][name], MAX_DLL)
            with checking(name + " PE architecture or sections"):
                validate_image(head, length, bits)
    return build


class Once(argparse.Action):
    def __call__(self, parser, namespace, values, option_string=None):
        if getattr(namespace, self.dest) is not None:
            parser.error(f"pass {option_string} only once")
        setattr(namespace, self.dest, values)


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--revision", required=True, action=Once, help="expected 40-character source commit")
    parser.add_argument("--source-sha256", required=True, action=Once,
                        help="externally reviewed source.json digest")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--build-sha256", action=Once,
                      help="also check an existing build.json against its exact digest")
    mode.add_argument("--emit-build", action="store_true",
                      help="emit only deterministic build.json bytes to stdout, outside the input tree")
    parser.add_argument("--receipt-pins", action=Once, nargs=3,
                        metavar=("ACCEPT_SHA256", "HOST_RECORD_SHA256", "ARCHIVE_SHA256"),
                        help="with --build-sha256, cross-check existing acceptance.json and host.json")
    args = parser.parse_args(argv)
    try:
        build = verify(args.directory, args.revision, args.source_sha256, args.build_sha256, args.receipt_pins)
    except Rejected as error:
        print("Guest pair rejected at", error, file=sys.stderr)
        return 1
    except (OSError, ValueError):
        print("Guest pair rejected at directory layout or digest arguments", file=sys.stderr)
        return 1
    raw = canonical(build)
    if args.emit_build:
        sys.stdout.buffer.write(raw)
    else:
        report = dict(guest_pair="pinned-static-headers", provenance="unverified", runtime="unverified",
                      revision=args.revision, files=build["files"], source_sha256=args.source_sha256,
                      build_sha256=args.build_sha256 or hashlib.sha256(raw).hexdigest(),
                      receipts="cross-checked" if args.receipt_pins else "not-checked",
                      build_record="checked" if args.build_sha256 else "derived")
        sys.stdout.buffer.write(canonical(report))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
