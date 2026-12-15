#!/usr/bin/env python3
"""Offline ARM64 launch preflight for one explicitly chosen game entry on Linux.

Use the game installation directory as --volume (absolute), with relative
--entry and optional --workdir as selected in the launch option. For Linux,
supply the binfmt_misc directory, one rule name and (unless pinned) the
registered absolute FEX executable. For Windows, supply the selected Proton
directory and, only when declared, its runtime directory and expected app ID.
No discovery, loading, launch, prefix creation or account access. Use trusted
local mounts. Exit 0 means static match only, 1 a current blocker for the
selected route, 2 incomplete or unsupported evidence. Never infers playability.
"""
import argparse
from contextlib import contextmanager
import json
import os
import re
import stat
import struct
import sys
from typing import NamedTuple


class Issue(Exception):
    def __init__(self, component, reason, state="incomplete"):
        self.component, self.reason, self.state = component, reason, state


def check(ok, component, reason, state="incomplete"):
    if not ok:
        raise Issue(component, reason, state)


def parts(path, absolute, role):
    check(path and path.startswith("/") == absolute and "\\" not in path
          and "\0" not in path and not path.startswith("//"), role, "unsafe-path")
    names = path.strip("/").split("/")
    check(len(names) <= 128 and all(p not in ("", ".", "..") for p in names),
          role, "unsafe-path")
    return names


class Sample(NamedTuple):
    data: bytes
    size: int
    denied: str = ""

    def executable(self, role):
        check(not self.denied, role, self.denied, "blocked")


@contextmanager
def directory_fd(root, subdirs, role):
    """No directory listing. Pin each parent instead of resolving and reopening."""
    base = parts(root, True, role)
    flags = os.O_PATH | os.O_DIRECTORY | os.O_NOFOLLOW
    directory = os.open("/", flags)
    try:
        device = None
        for i, name in enumerate(base + subdirs):
            try:
                child = os.open(name, flags, dir_fd=directory)
            except FileNotFoundError:
                if role == "game" and i < len(base):
                    raise Issue("volume", "missing")
                raise Issue(role, "parent-missing")
            os.close(directory)
            directory = child
            if i >= len(base) - 1:
                dev = os.fstat(directory).st_dev
                check(device is None or dev == device, role, "nested-mount")
                device = dev
        yield directory
    except FileNotFoundError:
        raise Issue(role, "changed")
    except PermissionError:
        raise Issue(role, "read-denied")
    except (OSError, NotImplementedError):
        raise Issue(role, "unreadable-or-linked")
    finally:
        os.close(directory)


def read(root, relative, role, limit, execute=False):
    tail = parts(relative, False, role)
    with directory_fd(root, tail[:-1], role) as directory:
        leaf = tail[-1]
        try:
            before = os.stat(leaf, dir_fd=directory, follow_symlinks=False)
        except FileNotFoundError:
            # Only an absent leaf permits the optional manifest fallback.
            raise Issue(role, "missing")
        check(stat.S_ISREG(before.st_mode) and before.st_nlink == 1
              and before.st_dev == os.fstat(directory).st_dev, role, "linked-or-special")
        fd = os.open(leaf, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_NOCTTY,
                     dir_fd=directory)
        try:
            meta = os.fstat(fd)
            check(os.path.samestat(before, meta) and before.st_ctime_ns == meta.st_ctime_ns
                  and meta.st_nlink == 1, role, "changed")
            data = bytearray()
            while len(data) < limit:
                block = os.read(fd, min(65536, limit - len(data)))
                if not block:
                    break
                data.extend(block)
            # binfmt_misc is a virtual filesystem with zero-size text entries.
            if role not in ("binfmt", "rule"):
                check(len(data) == min(meta.st_size, limit), role, "short-read")
            denied = ""
            if execute and (role != "game" or data.startswith(b"\x7fELF")):
                if not meta.st_mode & 0o111:
                    denied = "no-execute-bits"
                elif os.fstatvfs(fd).f_flag & os.ST_NOEXEC:
                    denied = "mount-noexec"
                elif not os.access(leaf, os.X_OK, dir_fd=directory, effective_ids=True, follow_symlinks=False):
                    denied = "execute-denied"
            after = os.fstat(fd)
            check(meta.st_size == after.st_size and meta.st_ctime_ns == after.st_ctime_ns
                  and os.path.samestat(after, os.stat(leaf, dir_fd=directory, follow_symlinks=False)),
                  role, "changed")
            return Sample(bytes(data), meta.st_size, denied)
        finally:
            os.close(fd)


def workdir(root, relative):
    # Empty means the already opened executable parent. A supplied cwd is
    # relative to the selected installation root, not to the executable.
    if not relative:
        return
    path = relative.replace("\\", "/")
    check(not path.startswith("/") and ":" not in path, "workdir", "unsafe-path")
    path = "/".join(p for p in path.rstrip("/").split("/") if p != ".")
    with directory_fd(root, parts(path, False, "workdir") if path else [], "workdir") as fd:
        check(os.access(".", os.X_OK, dir_fd=fd, effective_ids=True, follow_symlinks=False),
              "workdir", "search-denied", "blocked")


def text_file(root, name, role, limit=4096):
    data = read(root, name, role, limit + 1).data
    check(len(data) <= limit and b"\0" not in data, role, "invalid-text")
    try:
        return data.decode("utf-8-sig")
    except UnicodeError:
        raise Issue(role, "invalid-text")


# Bound the prefix used for header, program/section table and PT_INTERP checks.
HEADER = 131072


def elf(data, size, machine, role):
    check(len(data) >= 64 and data[:7] == b"\x7fELF\x02\x01\x01" and data[7] in (0, 3),
          role, "expected-linux-elf64")
    kind, cpu, version, entry, table = struct.unpack_from("<HHIQQ", data, 16)
    check(cpu == machine, role, "wrong-machine")
    hsize, stride, count = struct.unpack_from("<HHH", data, 52)
    check(kind in (2, 3) and version == 1 and hsize == 64 and stride == 56
          and 1 <= count <= 128 and 64 <= table and table + count * stride <= len(data),
          role, "invalid-elf-table")
    found = interp = False
    for i in range(count):
        typ, flags, offset, address, _, length, memory = struct.unpack_from("<IIQQQQQ", data, table + i * stride)
        if typ == 1:
            check(length <= memory and offset + length <= size, role, "invalid-elf-load")
            found |= bool(flags & 1 and entry and address <= entry < address + length)
        if typ == 3:
            check(not interp and 2 <= length <= 4096 and offset + length <= len(data),
                  role, "unverified-elf-interpreter")
            path = data[offset:offset+length]
            check(path.startswith(b"/") and path.endswith(b"\0") and b"\0" not in path[:-1],
                  role, "invalid-elf-interpreter")
            interp = True
    check(found, role, "no-executable-entry")


def pe(data, size):
    check(len(data) >= 64 and data[:2] == b"MZ", "game", "unsupported-format")
    start, = struct.unpack_from("<I", data, 60)
    check(64 <= start and start + 24 <= len(data) and data[start:start+4] == b"PE\0\0",
          "game", "invalid-pe-header")
    cpu, count, opt, flags = struct.unpack_from("<HH12xHH", data, start + 4)
    table = start + 24 + opt
    check(cpu == 0x8664, "game", "expected-amd64")
    check(1 <= count <= 96 and opt >= 112 and table + count * 40 <= len(data)
          and data[start+24:start+26] == b"\x0b\x02" and flags & 2 and not flags & 0x2000,
          "game", "expected-pe32plus-executable")
    entry, = struct.unpack_from("<I", data, start + 40)
    subsystem, = struct.unpack_from("<H", data, start + 92)
    check(subsystem in (2, 3), "game", "unsupported-pe-subsystem")
    found = False
    for i in range(count):
        address, length, offset, attrs = struct.unpack_from("<III12xI", data, table + i * 40 + 12)
        if length:
            check(table + count * 40 <= offset and offset + length <= size, "game", "invalid-pe-section")
            found |= bool(attrs & 0x20000000 and entry and address <= entry < address + length)
    check(found, "game", "no-executable-entry")


def fex(args, image, report):
    # Only consult the named rule. Never open a path learned from that rule.
    check(args.binfmt and args.rule, "binfmt", "need-status-and-rule")
    check("/" not in args.rule and args.rule not in ("status", "register"),
          "binfmt", "invalid-rule-name")
    status = text_file(args.binfmt, "status", "binfmt").strip()
    check(status != "disabled", "binfmt", "disabled", "blocked")
    check(status == "enabled", "binfmt", "unknown-status")
    lines = text_file(args.binfmt, args.rule, "rule").splitlines()
    check(lines[:1] != ["disabled"], "rule", "disabled", "blocked")
    check(lines[:1] == ["enabled"], "rule", "unknown-status")
    fields = {}
    for line in lines[1:]:
        key, _, value = line.partition(" ")
        check(key in ("flags:", "interpreter", "offset", "magic", "mask")
              and key not in fields, "rule", "unsupported-registration")
        fields[key] = value
    flags = fields.get("flags:")
    offset = fields.get("offset", "")
    check(flags is not None and re.fullmatch("[POCF]*", flags)
          and re.fullmatch("[0-9]{1,3}", offset), "rule", "invalid-fields")
    magic = fields.get("magic", "")
    mask = fields.get("mask", "ff" * (len(magic) // 2))
    check(len(magic) == len(mask) and re.fullmatch("([0-9a-fA-F]{2}){1,256}", magic)
          and re.fullmatch("[0-9a-fA-F]+", mask) and any(bytes.fromhex(mask)), "rule", "invalid-magic")
    magic, mask = bytes.fromhex(magic), bytes.fromhex(mask)
    start = int(offset)
    match = image[:256][start:start+len(magic)]
    check(len(match) == len(magic) and all(not ((a ^ b) & m) for a, b, m in zip(match, magic, mask)),
          "rule", "image-mismatch", "blocked")
    path = fields.get("interpreter", "")
    name = parts(path, True, "interpreter")[-1]
    check(name in ("FEX", "FEXInterpreter", "FEXLoader"), "interpreter", "unrecognized-translator")
    check(not args.fex or path == args.fex, "interpreter", "registration-mismatch")
    if "F" in flags:
        report["handler"] = "kernel-pinned"
        return
    report["handler"] = "path"
    check(args.fex, "interpreter", "need-explicit-fex")
    tool = read(args.fex.rsplit("/", 1)[0], name, "interpreter", HEADER, True)
    elf(tool.data, tool.size, 183, "interpreter")
    tool.executable("interpreter")


def runtime_id(text):
    """Strict text KeyValues subset. Do not infer direct mode from malformed input."""
    token = re.compile(r'\s+|//[^\n]*|[{}]|"((?:[^"\\]|\\.)*)"|[A-Za-z0-9_.-]+')
    stack = [{}]
    key = None
    pos = 0
    while pos < len(text):
        m = token.match(text, pos)
        check(m, "manifest", "invalid-vdf")
        pos = m.end()
        value = m[0]
        if value.isspace() or value.startswith("//"):
            continue
        if value == "}":
            check(key is None and len(stack) > 1, "manifest", "invalid-vdf")
            stack.pop()
        elif value == "{":
            check(key is not None and len(stack) < 12, "manifest", "invalid-vdf")
            stack[-1][key] = {}
            stack.append(stack[-1][key])
            key = None
        elif key is None:
            key = (m[1] if m[1] is not None else value).lower()
            check(key and "\\" not in key and key not in stack[-1], "manifest", "ambiguous-key")
        else:
            stack[-1][key] = m[1] if m[1] is not None else value
            key = None
    check(len(stack) == 1 and key is None and set(stack[0]) == {"manifest"}
          and isinstance(stack[0]["manifest"], dict), "manifest", "invalid-vdf")
    value = stack[0]["manifest"].get("require_tool_appid", "0")
    check(isinstance(value, str) and re.fullmatch("[0-9]{1,10}", value)
          and int(value) < 2**32, "manifest", "invalid-runtime")
    return int(value)


def launcher(sample, role):
    if sample.data.startswith(b"\x7fELF"):
        elf(sample.data, sample.size, 183, role)
    else:
        line, newline, _ = sample.data[:256].partition(b"\n")
        check(newline and re.match(rb"^#![ \t]*/[^ \t/]", line)
              and b"\r" not in line and b"\0" not in line, role, "unknown-launcher")
        # No interpreter lookup. Reject a truncated shebang-only script.
        check(sample.data[len(line)+1:].strip(), role, "empty-launcher")


def proton(args, report):
    check(args.proton, "proton", "need-selected-tool")
    script = read(args.proton, "proton", "proton", HEADER, True)
    launcher(script, "proton")
    try:
        manifest = text_file(args.proton, "toolmanifest.vdf", "manifest", 65536)
    except Issue as issue:
        if issue.reason != "missing":
            raise
        runtime = 0  # Custom tool with no declared runtime.
    else:
        runtime = runtime_id(manifest)
    report["runtime"] = "declared" if runtime else "direct"
    if runtime:
        check(args.runtime and args.runtime_id, "runtime", "need-declared-runtime")
        check(args.runtime_id == str(runtime), "runtime", "id-mismatch", "blocked")
        report["runtime_binding"] = "caller-supplied"
        entry = read(args.runtime, "_v2-entry-point", "runtime", HEADER, True)
        launcher(entry, "runtime")
        entry.executable("runtime")
    else:
        # The caller may already know the selected tool requires a container.
        # Losing the manifest must not silently turn that route into a direct one.
        check(args.runtime is None and args.runtime_id is None, "runtime", "declaration-missing")
        script.executable("proton")
    wine = read(args.proton, "files/bin-arm64/wine", "wine", HEADER, True)
    elf(wine.data, wine.size, 183, "wine")
    wine.executable("wine")


class Arguments(argparse.ArgumentParser):
    def error(self, message):
        raise Issue("arguments", "invalid-options")


class Once(argparse.Action):
    def __call__(self, parser, namespace, values, option_string=None):
        check(getattr(namespace, self.dest) is None, "arguments", "duplicate-option")
        setattr(namespace, self.dest, values)


def inspect(argv):
    parser = Arguments(prog="odin3-guest-preflight", description=__doc__, allow_abbrev=False)
    for name in ("volume", "entry", "workdir", "binfmt", "rule", "fex", "proton", "runtime", "runtime-id"):
        parser.add_argument("--" + name, required=name in ("volume", "entry"), action=Once)
    report = {"format": "unknown", "route": "unknown", "execution": "not-tested"}
    try:
        args = parser.parse_args(argv)
        check(sys.platform == "linux" and hasattr(os, "O_PATH"), "platform", "requires-linux")
        linux = any(arg is not None for arg in (args.binfmt, args.rule, args.fex))
        windows = any(arg is not None for arg in (args.proton, args.runtime, args.runtime_id))
        check(not (linux and windows), "arguments", "mixed-routes")
        entry = args.entry.replace("\\", "/")
        entry = re.sub(r"^(?:\./)+", "", entry)
        check(not entry.endswith("/") and ":" not in entry, "game", "unsafe-path")
        game = read(args.volume, entry, "game", HEADER, True)
        if game.data.startswith(b"\x7fELF"):
            elf(game.data, game.size, 62, "game")
            report.update(format="linux-x86_64", route="binfmt-fex")
            workdir(args.volume, args.workdir)
            game.executable("game")
            fex(args, game.data, report)
        else:
            pe(game.data, game.size)
            report.update(format="windows-x64", route="proton-arm64")
            workdir(args.volume, args.workdir)
            proton(args, report)
        report.update(state="static-match")
    except Issue as issue:
        report.update(state=issue.state, component=issue.component, reason=issue.reason)
    except (OSError, ValueError, OverflowError, NotImplementedError):
        report.update(state="incomplete", component="inspection", reason="unavailable")
    return report


def main(argv):
    result = inspect(argv)
    print(json.dumps(result, sort_keys=True))
    return {"static-match": 0, "blocked": 1, "incomplete": 2}[result["state"]]


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
