#!/usr/bin/env python3
"""Offline Odin 3 preflight. Never extracts, installs or runs the named tarball."""

import argparse
import json
import re
import shutil
import sys
from pathlib import Path

if __name__ == "__main__":
    sys.dont_write_bytecode = True
    # python3 -I intentionally omits the script directory. Only add our own.
    sys.path.insert(0, str(Path(__file__).resolve().parent))

from archive_guard import Archive, ArchiveError, inspect_archive, open_local_file
from policy import (
    CI, GUESTS, PRIVATE, CheckError, budget, check_guest, check_regular, layout, require
)

SCHEMA = "odin3-bundle-check-v1"


def verify(sandbox, filename, *, sha256=None, available_bytes=None, guest_pins=None,
           allow_ci_guests=False):
    """Check exactly two files in an explicitly designated offline workspace."""
    root = Path(sandbox)
    require(root.is_absolute() and ".." not in root.parts and
            re.fullmatch(r"odin3-bundle-check-[A-Za-z0-9-]{1,64}", root.name),
            "invalid-sandbox")
    require(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,184}\.tar\.gz", filename),
            "invalid-archive-name")
    require(sha256 is None or re.fullmatch(r"[0-9a-f]{64}", sha256),
            "invalid-sha256-pin")
    require(type(allow_ci_guests) is bool, "invalid-guest-option")
    require(not (allow_ci_guests and guest_pins is not None), "conflicting-guest-options")
    extended_headers = ()
    if guest_pins is not None:
        require(sha256 is not None, "guest-bundle-pin-required")
        require(type(guest_pins) in (tuple, list) and len(guest_pins) == 3
                and all(type(d) is str and re.fullmatch("[0-9a-f]{64}", d) for d in guest_pins)
                and len(set(guest_pins)) == 3, "invalid-guest-pins")
        guest_pins = tuple(guest_pins)
        extended_headers = tuple(PRIVATE + "/" + name for name in GUESTS)
    elif allow_ci_guests:
        extended_headers = tuple(CI + "/" + name for name in GUESTS)
    require(available_bytes is None or
            (type(available_bytes) is int and 0 <= available_bytes < 2**63),
            "invalid-space-limit")
    with open_local_file(root / (filename + ".sha256"), 512) as fp:
        sidecar = fp.read(513)
        # Both sha256sum and odin3-bundle.py produce a single GNU text line.
        require(re.fullmatch(rb"[0-9a-f]{64}  " + re.escape(filename.encode("ascii")) + rb"\n",
                             sidecar), "invalid-sidecar")
        expected = sidecar[:64].decode("ascii")
        require(sha256 is None or sha256 == expected, "pin-mismatch")
        archive = inspect_archive(root / filename, expected, extended_headers=extended_headers)
        layout_archive = archive
        ci_guest_pair = False
        if allow_ci_guests:
            guest_paths = tuple(CI + "/" + name for name in GUESTS)
            present = [path for path in guest_paths if path in archive.members]
            if present:
                require(len(present) == len(GUESTS), "missing-component")
                m32 = archive.members[guest_paths[0]]
                m64 = archive.members[guest_paths[1]]
                for member, bits in ((m32, 32), (m64, 64)):
                    check_regular(member, "data")
                    check_guest(member, bits)
                require(m32.sha256 != m64.sha256, "duplicate-guest-digest")
                aurora_member = archive.members.get(CI + "/aurora")
                if aurora_member is not None:
                    require(aurora_member.sha256 not in (m32.sha256, m64.sha256),
                            "guest-matches-host")
                stripped = {
                    name: member for name, member in archive.members.items()
                    if name not in guest_paths
                }
                layout_archive = Archive(
                    archive.sha256,
                    archive.compressed_bytes,
                    archive.expanded_bytes,
                    stripped,
                )
                ci_guest_pair = True
        profile = layout(layout_archive, guest_pins=guest_pins, archive_pin=sha256)
        if ci_guest_pair:
            profile["guest_pair"] = "ci-standalone-static-headers"
        # An optional cap can simulate less space, never manufacture extra room.
        free = shutil.disk_usage(root).free
        if available_bytes is not None:
            free = min(free, available_bytes)
        space = budget(archive, free)
    return {
        "scope": "read-only",
        "sha256": archive.sha256,
        "checksum": "sidecar+pin" if sha256 else "sidecar",
        "provenance": "unverified",
        "compressed_bytes": archive.compressed_bytes,
        "tar_bytes": archive.expanded_bytes,
        "entries": len(archive.members),
        "executed": False,
        **space, **profile,
    }


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    mode = p.add_mutually_exclusive_group(required=True)
    mode.add_argument("--sandbox", type=Path, metavar="ABS_DIR",
                      help="existing offline odin3-bundle-check-* directory (read only)")
    mode.add_argument("--trial", type=Path, metavar="ABS_NEW_DIR",
                      help="create odin3-bundle-trial-* using built-in synthetic data only")
    p.add_argument("--file", help="archive basename, default Aurora-Linux-aarch64.tar.gz")
    p.add_argument("--sha256", help="additional independent lowercase SHA-256 pin")
    p.add_argument("--guest-pins", nargs=3, action="append",
                   metavar=("AURORA_EXE_SHA256", "GUEST32_SHA256", "GUEST64_SHA256"),
                   help="private pair only, requires --sha256. First pin is Aurora/aurora, not host.json")
    p.add_argument("--allow-ci-guests", action="store_true",
                   help="allow verified top-level steamclient32.dll + steamclient64.dll pair in CI archive")
    p.add_argument("--available-bytes", type=int, help="cap the sandbox free-space estimate")
    args = p.parse_args(argv)
    if args.guest_pins is not None and len(args.guest_pins) != 1:
        p.error("pass --guest-pins only once")
    if args.allow_ci_guests and args.guest_pins is not None:
        p.error("--allow-ci-guests cannot be combined with --guest-pins")
    if args.trial and (
        any(x is not None for x in (args.file, args.sha256, args.available_bytes, args.guest_pins))
        or args.allow_ci_guests
    ):
        p.error("--trial takes no package or space options")
    result = {"schema": SCHEMA, "ok": False, "executed": False}
    try:
        if args.trial:
            from trial import run_trial
            data = run_trial(args.trial)
        else:
            data = verify(args.sandbox, args.file if args.file is not None else CI + ".tar.gz",
                          sha256=args.sha256, available_bytes=args.available_bytes,
                          guest_pins=args.guest_pins[0] if args.guest_pins else None,
                          allow_ci_guests=args.allow_ci_guests)
        result.update(data, ok=True)
    except CheckError as e:
        result.update(error=e.code, **e.details)
    except ArchiveError as e:
        result.update(error=e.code)
    except (ValueError, OSError, OverflowError):
        result.update(error="trial-unavailable" if args.trial else "local-input-unavailable")
    except KeyboardInterrupt:
        result.update(error="interrupted")
    if not result["ok"]:
        result.update(action="keep-previous")
        if args.trial:
            result.update(recovery="unverified")
    print(json.dumps(result, ensure_ascii=True, sort_keys=True))
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
