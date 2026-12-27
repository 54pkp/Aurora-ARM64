#!/usr/bin/env python3
"""Assemble a private Odin 3 package from digest-checked ARM64 artifacts.

Never extract an archive on the build host. Take only the WebKit subtree
from a previous private bundle. Leave the operating system and all existing
installs alone. The rotation experiment is a separate opt-in component.
Only an explicit legacy rebuild may omit the application's entire Decky host.
"""

import argparse
import copy
import gzip
import hashlib
import io
import os
import posixpath
import re
import struct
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


AURORA = "Aurora-Linux-aarch64"
DECKY = "libexec/decky"
# Canonical LF bytes from crates/voice/LICENSE; older archives may omit it.
VOICE_NOTICE = "STEAMINRUST-VOICE-LICENSE.txt"
VOICE_NOTICE_SIZE = 1224
VOICE_NOTICE_SHA256 = "cc1f5ecab8a1cb95ffc8d6f39ee91505d5c68b7e6a6cd057bcb2d1ea30fbfc12"
DECKY_FILES = {
    f"{DECKY}/start-host": 0o755,
    f"{DECKY}/bridge.py": 0o644,
    f"{DECKY}/host.js": 0o644,
    f"{DECKY}/NOTICE": 0o644,
}
# Keep generated files, private plugin samples and profiles out of the
# application archive even if a future packaging step copies a whole folder.
AURORA_FILES = {
    "aurora",
    "aurora-html-helper",
    "libaurora_htmlsurface.so",
    "libVkLayer_aurora_overlay.so",
    "launch-aurora",
    "start-aurora-wayland",
    "start-aurora-sway",
    "icon.png",
    "LICENSE",
    "README.md",
    "README.zh-CN.md",
    "PINYIN-NOTICE.txt",
    "STEAMINRUST-VOICE-LICENSE.txt",
    "libexec/aurora-html-helper",
    "libexec/odin3-planes",
    "libexec/odin3-fex-wayland.json",
    "libexec/odin3-shell-graphics",
}
AURORA_GUEST_FILES = {
    "steamclient32.dll": 32,
    "steamclient64.dll": 64,
}
LINUX_GUEST_DIRS = (
    "libexec/steamclient",
    "libexec/steamclient/aarch64",
    "libexec/steamclient/x86_64",
)
AURORA_LINUX_GUEST_FILES = {
    "libexec/steamclient/aarch64/steamclient.so": 183,
    "libexec/steamclient/x86_64/steamclient.so": 62,
}


def validate_guest_elf(data, machine):
    """Static ELF64 ET_DYN header verification matching odin3_client.validate_linux_elf."""
    require(machine in (62, 183), "invalid Linux guest ELF arch")
    require(
        64 <= len(data) <= 128 * 1024 * 1024 and data[:7] == b"\x7fELF\x02\x01\x01",
        "invalid Linux guest ELF header",
    )
    kind, cpu, version = struct.unpack_from("<HHI", data, 16)
    require(kind == 3 and cpu == machine and version == 1, "invalid Linux guest ELF type or arch")
    phoff = struct.unpack_from("<Q", data, 32)[0]
    ehsize, phentsize, phnum = struct.unpack_from("<HHH", data, 52)
    require(
        ehsize == 64
        and phentsize == 56
        and phoff >= ehsize
        and 0 < phnum < 65535
        and phoff + phentsize * phnum <= len(data),
        "invalid Linux guest ELF program table",
    )


def validate_guest_pe(data, bits):
    """Static PE32/PE32+ DLL header verification matching odin3_client.validate."""
    require(
        64 <= len(data) <= 128 * 1024 * 1024 and data.startswith(b"MZ"),
        "invalid guest PE DOS header",
    )
    off, = struct.unpack_from("<I", data, 60)
    require(
        64 <= off <= min(len(data), 65536) - 26 and data[off:off + 4] == b"PE\0\0",
        "invalid guest PE header",
    )
    machine, count, size, flags, magic = struct.unpack_from("<HH12xHHH", data, off + 4)
    wanted, kind, minimum = (0x14c, 0x10b, 96) if bits == 32 else (0x8664, 0x20b, 112)
    require(
        machine == wanted and magic == kind and flags & 0x2002 == 0x2002,
        "invalid guest PE type or bitness",
    )
    require(
        1 <= count <= 96 and size >= minimum and off + 24 + size + 40 * count <= len(data),
        "invalid guest PE section table",
    )


def aurora_payload(archive, legacy_no_decky=False):
    """Check the CI component before normalizing its modes or merging it."""
    seen = set()
    for member in archive:
        parts = PurePosixPath(member.name).parts
        require(parts and parts[0] == AURORA, "unexpected Aurora prefix")
        rel = "/".join(parts[1:])
        require(rel not in seen, "duplicate Aurora member")
        seen.add(rel)
        if rel in ("", "libexec", DECKY, *LINUX_GUEST_DIRS):
            require(member.isdir(), "expected Aurora directory")
        elif rel in DECKY_FILES:
            require(
                member.isfile() and member.size > 0 and member.mode == DECKY_FILES[rel],
                f"invalid Decky file or mode: {rel}",
            )
        elif rel == VOICE_NOTICE:
            require(member.isfile() and member.mode == 0o644
                    and member.size == VOICE_NOTICE_SIZE, "invalid voice notice or mode")
        elif rel in AURORA_GUEST_FILES:
            require(
                member.isfile()
                and 64 <= member.size <= 128 * 1024 * 1024
                and member.mode == 0o644,
                f"invalid Aurora guest DLL or mode: {rel}",
            )
        elif rel in AURORA_LINUX_GUEST_FILES:
            require(
                member.isfile()
                and 64 <= member.size <= 128 * 1024 * 1024
                and member.mode in (0o644, 0o755),
                f"invalid Aurora Linux guest SO or mode: {rel}",
            )
        else:
            require(rel in AURORA_FILES and member.isfile(), "unexpected Aurora file")
        yield member

    require({"", "libexec", "aurora"} <= seen, "incomplete Aurora component")
    expected = {DECKY, *DECKY_FILES}
    present = seen & expected
    require(
        present == expected or (legacy_no_decky and not present),
        "incomplete Decky host in Aurora component",
    )
    guests_present = seen & set(AURORA_GUEST_FILES)
    require(
        not guests_present or guests_present == set(AURORA_GUEST_FILES),
        "incomplete guest DLL pair in Aurora component",
    )
    linux_dirs_present = seen & set(LINUX_GUEST_DIRS)
    linux_guests_present = seen & set(AURORA_LINUX_GUEST_FILES)
    require(
        (not linux_guests_present and not linux_dirs_present)
        or (
            linux_guests_present == set(AURORA_LINUX_GUEST_FILES)
            and linux_dirs_present == set(LINUX_GUEST_DIRS)
        ),
        "incomplete Linux guest steamclient pair in Aurora component",
    )


def read_voice_notice(archive, member):
    raw = archive.extractfile(member).read()
    require(len(raw) == VOICE_NOTICE_SIZE and hashlib.sha256(raw).hexdigest() == VOICE_NOTICE_SHA256,
            "voice notice checksum mismatch")
    return raw


def check_aurora(path):
    guest_digests = {}
    linux_guest_digests = {}
    with tarfile.open(path, mode="r|gz") as archive:
        for member in aurora_payload(archive):
            parts = PurePosixPath(member.name).parts
            rel = "/".join(parts[1:])
            if rel == VOICE_NOTICE:
                read_voice_notice(archive, member)
            elif rel in AURORA_GUEST_FILES:
                raw = archive.extractfile(member).read()
                validate_guest_pe(raw, AURORA_GUEST_FILES[rel])
                guest_digests[rel] = hashlib.sha256(raw).hexdigest()
            elif rel in AURORA_LINUX_GUEST_FILES:
                raw = archive.extractfile(member).read()
                validate_guest_elf(raw, AURORA_LINUX_GUEST_FILES[rel])
                linux_guest_digests[rel] = hashlib.sha256(raw).hexdigest()
    if guest_digests:
        require(
            set(guest_digests) == set(AURORA_GUEST_FILES)
            and guest_digests["steamclient32.dll"] != guest_digests["steamclient64.dll"],
            "invalid guest DLL pair in Aurora component",
        )
    if linux_guest_digests:
        require(
            set(linux_guest_digests) == set(AURORA_LINUX_GUEST_FILES)
            and len(set(linux_guest_digests.values())) == len(AURORA_LINUX_GUEST_FILES),
            "invalid Linux guest steamclient pair in Aurora component",
        )


def add(
    out,
    recorded,
    arg,
    prefix,
    dest,
    webkit=False,
    legacy_no_decky=False,
    omit_ci_guests=False,
):
    source, expected = component(arg)
    require(not source.is_symlink() and source.is_file(), "invalid component")
    with source.open("rb") as fp:
        require(digest(fp) == expected, f"checksum mismatch: {source.name}")
        fp.seek(0)
        with tarfile.open(fileobj=fp, mode="r|gz") as archive:
            members = (
                aurora_payload(archive, legacy_no_decky) if prefix == AURORA else archive
            )
            guest_digests = {}
            linux_guest_digests = {}
            for member in members:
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
                is_aurora_guest = (
                    prefix == AURORA
                    and dest == ""
                    and not webkit
                    and len(new.parts) == 2
                    and new.parts[0] == "Aurora"
                    and new.parts[1] in AURORA_GUEST_FILES
                )
                rel_path = "/".join(rel)
                is_aurora_linux_guest = (
                    prefix == AURORA
                    and dest == ""
                    and not webkit
                    and rel_path in AURORA_LINUX_GUEST_FILES
                    and new == PurePosixPath("Aurora", rel_path)
                )
                require(
                    new.name.lower()
                    not in {"steamhost", "steam", "steamwebhelper", "steamclient.dll"}
                    and (is_aurora_linux_guest or new.name.lower() != "steamclient.so")
                    and (
                        is_aurora_guest
                        or (
                            new.name.lower() not in {"steamclient32.dll", "steamclient64.dll"}
                            and not any(part.casefold().endswith(".dll") for part in new.parts)
                        )
                    ),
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
                if is_aurora_guest:
                    # Validate CI guest DLLs in the input Aurora archive and admit them
                    # into standard Odin 3 bundles unless explicitly opted out or
                    # overridden by --client-evidence.
                    raw = archive.extractfile(member).read()
                    validate_guest_pe(raw, AURORA_GUEST_FILES[new.parts[1]])
                    guest_digests[new.parts[1]] = hashlib.sha256(raw).hexdigest()
                    if omit_ci_guests:
                        continue
                    info.size = len(raw)
                    out.addfile(info, io.BytesIO(raw))
                    recorded[new] = info
                    continue
                if is_aurora_linux_guest:
                    # Validate Linux ELF64 guest steamclient.so pair in the Aurora
                    # component and always preserve both in the assembled bundle
                    # (never stripped by --client-evidence or --no-ci-guests).
                    raw = archive.extractfile(member).read()
                    validate_guest_elf(raw, AURORA_LINUX_GUEST_FILES[rel_path])
                    linux_guest_digests[rel_path] = hashlib.sha256(raw).hexdigest()
                    info.size = len(raw)
                    out.addfile(info, io.BytesIO(raw))
                    recorded[new] = info
                    continue
                if prefix == AURORA and rel_path == VOICE_NOTICE:
                    data = io.BytesIO(read_voice_notice(archive, member))
                else:
                    data = archive.extractfile(member) if member.isfile() else None
                out.addfile(info, data)
                recorded[new] = info
            if guest_digests:
                require(
                    set(guest_digests) == set(AURORA_GUEST_FILES)
                    and guest_digests["steamclient32.dll"] != guest_digests["steamclient64.dll"],
                    "invalid guest DLL pair in Aurora component",
                )
            if linux_guest_digests:
                require(
                    set(linux_guest_digests) == set(AURORA_LINUX_GUEST_FILES)
                    and len(set(linux_guest_digests.values())) == len(AURORA_LINUX_GUEST_FILES),
                    "invalid Linux guest steamclient pair in Aurora component",
                )


def publish(archive, outpath, sums, sha):
    # Finish both writes before exposing either name. Links never overwrite.
    checksum = archive.with_name("checksum")
    line = f"{sha}  {outpath.name}\n".encode("utf8")
    with checksum.open("xb") as fp:
        require(fp.write(line) == len(line), "short checksum write")
    os.link(archive, outpath)
    os.link(checksum, sums)


def build(args):
    outpath = args.output
    sums = outpath.with_name(outpath.name + ".sha256")
    for path in (outpath, sums):
        require(not path.exists() and not path.is_symlink(), "output already exists")
    evidence = None
    no_ci_guests = getattr(args, "no_ci_guests", False)
    if getattr(args, "client_evidence", None):
        require(not getattr(args, "legacy_no_decky", False), "client requires a current bundle")
        require(not no_ci_guests, "cannot combine --no-ci-guests with --client-evidence")
        # -I deliberately omits the script directory from sys.path.
        import importlib.util
        spec = importlib.util.spec_from_file_location(
            "odin3_client", Path(__file__).resolve().with_name("odin3_client.py")
        )
        client = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(client)
        evidence = client.admission(args.client_evidence, component(args.aurora)[1])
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
            add(
                out, recorded, args.aurora, AURORA, "",
                legacy_no_decky=getattr(args, "legacy_no_decky", False),
                omit_ci_guests=bool(evidence) or no_ci_guests,
            )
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
            if evidence:
                client.append_pair(out, recorded, evidence)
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
        if evidence:
            client.check_host(archive, evidence[2])
        publish(archive, outpath, sums, sha)
        print(sha, len(recorded), outpath.stat().st_size)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--check-aurora", type=Path, metavar="ARCHIVE",
        help="validate a production Aurora component without extracting it",
    )
    parser.add_argument(
        "--legacy-no-decky", action="store_true",
        help="allow an older Aurora component with no Decky host at all",
    )
    for key in ("aurora", "sway", "lab", "webkit"):
        parser.add_argument("--" + key, nargs=2, metavar=("ARCHIVE", "SHA256"))
    parser.add_argument(
        "--no-ci-guests", action="store_true",
        help="omit PE-validated CI steamclient32.dll/steamclient64.dll from the assembled bundle",
    )
    parser.add_argument("--client-evidence", nargs=4, metavar=("DIR", "BUILD_SHA256", "ACCEPT_SHA256", "HOST_RECORD_SHA256"),
                        help="add both accepted Aurora Proton libraries from an explicit evidence directory")
    parser.add_argument("output", type=Path, nargs="?")
    args = parser.parse_args()
    if args.check_aurora:
        components = (args.aurora, args.sway, args.lab, args.webkit)
        if args.output or args.client_evidence or args.legacy_no_decky or args.no_ci_guests or any(components):
            parser.error("--check-aurora takes a single production component")
        check_aurora(args.check_aurora)
    else:
        if not all((args.aurora, args.sway, args.webkit, args.output)):
            parser.error("bundling requires --aurora, --sway, --webkit and output")
        build(args)
