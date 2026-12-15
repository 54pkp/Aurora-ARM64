#!/usr/bin/python3
"""Prepare a distro kernel for QEMU's native ARM64 Image boot protocol.

Only operate on the kernel from the RPM installation in fedora.sh. Keep
the original EFI application unchanged in the ephemeral workspace.
"""
import gzip
from pathlib import Path
import struct
import subprocess
import sys


def unpack(source):
    # See Linux drivers/firmware/efi/libstub/zboot-header.S and Makefile.zboot.
    if source[:8] != b"MZ\x00\x00zimg":
        return source
    offset, size = struct.unpack_from("<II", source, 8)
    if offset < 64 or not size or offset + size > len(source):
        raise ValueError("invalid Fedora zboot payload bounds")
    method = source[24:56].split(b"\0", 1)[0]
    payload = source[offset:offset+size]
    if method == b"gzip":
        return gzip.decompress(payload)
    if method == b"zstd":
        return subprocess.run(["/usr/bin/zstd", "-qdc"], check=True, input=payload,
                              stdout=subprocess.PIPE).stdout
    raise ValueError("unsupported Fedora zboot encoding")


def image(source):
    # Documentation/arch/arm64/booting.rst, little endian image header.
    if len(source) < 64:
        raise ValueError("short packaged kernel")
    data = unpack(source)
    if len(data) < 64 or data[56:60] != b"ARM\x64":
        raise ValueError("expected native ARM64 Image")
    return data


if __name__ == "__main__":
    root = Path(sys.argv[1])
    data = image((root / "kernel").read_bytes())
    with (root / "Image").open("xb") as out:
        out.write(data)
    print("ARM64 Image ready", len(data))
