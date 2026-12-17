"""Opt-in private bundle admission. No discovery, loading or extraction."""
import hashlib
import io
import json
import re
import stat
import struct
import tarfile
from pathlib import Path, PurePosixPath

NAMES = ("steamclient32.dll", "steamclient64.dll")
LINUX_GUESTS = {
    "libexec/steamclient/aarch64/steamclient.so": 183,
    "libexec/steamclient/x86_64/steamclient.so": 62,
}


def require(condition, code):
    if not condition:
        raise ValueError(code)


def unique(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), "duplicate evidence key")
    return obj


def sha(value):
    require(isinstance(value, str) and re.fullmatch("[0-9a-f]{64}", value), "invalid client digest")
    return value


def plain(path):
    attrs = path.lstat()
    require(not getattr(attrs, "st_file_attributes", 0) & 1024, "client reparse point")
    return attrs


def snapshot(path, expected, limit):
    meta = plain(path)
    require(stat.S_ISREG(meta.st_mode) and meta.st_nlink == 1 and 0 < meta.st_size <= limit,
            "invalid evidence file")
    with path.open("rb") as fp:
        data = fp.read(limit + 1)
    require(len(data) == meta.st_size and hashlib.sha256(data).hexdigest() == sha(expected),
            "client digest mismatch")
    return data


def validate(data, bits):
    require(data.startswith(b"MZ") and len(data) >= 64, "client DOS header")
    off = struct.unpack_from("<I", data, 60)[0]
    require(64 <= off <= min(len(data), 65536) - 26 and data[off:off+4] == b"PE\0\0",
            "client PE header")
    machine, count, size, flags, magic = struct.unpack_from("<HH12xHHH", data, off+4)
    wanted, kind, minimum = (0x14c, 0x10b, 96) if bits == 32 else (0x8664, 0x20b, 112)
    require(machine == wanted and magic == kind and flags & 0x2002 == 0x2002,
            "client type or bitness")
    require(1 <= count <= 96 and size >= minimum and off+24+size+40*count <= len(data),
            "client section table")


def validate_linux_elf(data, machine):
    require(machine in (62, 183), "client ELF machine")
    require(64 <= len(data) <= 128 * 1024 * 1024 and data[:7] == b"\x7fELF\x02\x01\x01",
            "client ELF header")
    kind, cpu, version = struct.unpack_from("<HHI", data, 16)
    require(kind == 3 and cpu == machine and version == 1, "client ELF type or arch")
    phoff = struct.unpack_from("<Q", data, 32)[0]
    ehsize, phentsize, phnum = struct.unpack_from("<HHH", data, 52)
    require(
        ehsize == 64
        and phentsize == 56
        and phoff >= ehsize
        and 0 < phnum < 65535
        and phoff + phentsize * phnum <= len(data),
        "client ELF program table",
    )


def host_inputs(env):
    require(env.get("GITHUB_EVENT_NAME") == "workflow_dispatch"
            and env.get("GITHUB_REF") == "refs/heads/codex/linux-arm64", "manual development build required")
    revision = env.get("GITHUB_SHA", "")
    require(re.fullmatch("[0-9a-f]{40}", revision), "invalid host revision")
    files = {name: sha(env.get(f"AURORA_ODIN_GUEST{bits}_SHA256"))
             for name, bits in zip(NAMES, (32, 64))}
    require(files[NAMES[0]] != files[NAMES[1]], "distinct guest pins required")
    return dict(schema="aurora.steamclient.host.v1", revision=revision,
                build_sha256=sha(env.get("CLIENT_BUILD")), files=files)


def write_host(env, root):
    # Run after the archive checks, in the very same step that invoked Cargo.
    def digest(path):
        h = hashlib.sha256()
        with path.open("rb") as fp:
            for chunk in iter(lambda: fp.read(1024 * 1024), b""):
                h.update(chunk)
        return h.hexdigest()
    record = host_inputs(env)
    record["host_sha256"] = digest(root/"Aurora-Linux-aarch64"/"aurora")
    record["aurora_sha256"] = digest(root/"Aurora-Linux-aarch64.tar.gz")
    with (root/"host.json").open("xb") as fp:
        fp.write((json.dumps(record, sort_keys=True, separators=(",", ":"))+"\n").encode("ascii"))


def admission(args, aurora_pin):
    root, proof_pin, accept_pin, host_pin = args
    root = Path(root)
    require(root.is_absolute() and ".." not in root.parts, "absolute evidence directory required")
    for directory in (*reversed(root.parents), root):
        require(stat.S_ISDIR(plain(directory).st_mode), "client directory")
    def record(name, pin, keys):
        obj = json.loads(snapshot(root/name, pin, 65536).decode("utf8"), object_pairs_hook=unique)
        require(type(obj) is dict and obj.keys() == set(keys.split()), "invalid client record")
        return obj
    build = record("build.json", proof_pin, "schema crate revision standalone targets files")
    accepted = record("acceptance.json", accept_pin, "schema build_sha256 host_sha256 files offline")
    require(build["schema"] == "aurora.steamclient.build.v1" and build["crate"] == "crates/steamclient"
            and build["standalone"] is True and isinstance(build["revision"], str)
            and re.fullmatch("[0-9a-f]{40}", build["revision"]), "client build proof")
    require(build["targets"] == {NAMES[0]: "i686-pc-windows-msvc", NAMES[1]: "x86_64-pc-windows-msvc"},
            "client targets must be i686-pc-windows-msvc and x86_64-pc-windows-msvc")
    files = build["files"]
    require(type(files) is dict and files.keys() == set(NAMES) and sha(files[NAMES[0]]) != sha(files[NAMES[1]]),
            "client pair required")
    require(accepted["schema"] == "aurora.steamclient.acceptance.v1"
            and accepted["build_sha256"] == proof_pin and accepted["files"] == files
            and accepted["offline"] == dict.fromkeys(NAMES, "passed"), "client acceptance")
    host = record("host.json", host_pin, "schema revision build_sha256 files host_sha256 aurora_sha256")
    require(host == dict(schema="aurora.steamclient.host.v1", revision=build["revision"],
                         build_sha256=proof_pin, files=files, host_sha256=sha(accepted["host_sha256"]),
                         aurora_sha256=sha(aurora_pin)), "host receipt mismatch")
    return root, files, host["host_sha256"]


def append_pair(out, recorded, evidence):
    root, files, _ = evidence
    for name, bits in zip(NAMES, (32, 64)):
        data = snapshot(root/name, files[name], 128*1024*1024)
        validate(data, bits)
        path = PurePosixPath("Aurora", name)
        require(path not in recorded, "duplicate client")
        info = tarfile.TarInfo(str(path))
        info.mode, info.size = 0o644, len(data)
        out.addfile(info, io.BytesIO(data))
        recorded[path] = info


def check_host(archive, expected):
    with tarfile.open(archive, "r|gz") as bundle:
        for member in bundle:
            if member.name == "Aurora/aurora" and member.isfile():
                stream = bundle.extractfile(member)
                digest = hashlib.sha256()
                for chunk in iter(lambda: stream.read(65536), b""):
                    digest.update(chunk)
                require(digest.hexdigest() == expected, "client host mismatch")
                return
    raise ValueError("missing client host")


if __name__ == "__main__":
    import os
    import sys
    if sys.argv[1:] == ["--check-pins"]:
        host_inputs(os.environ)
    elif sys.argv[1:] == ["--write-host"]:
        write_host(os.environ, Path.cwd())
    else:
        raise SystemExit("expected --check-pins or --write-host")
