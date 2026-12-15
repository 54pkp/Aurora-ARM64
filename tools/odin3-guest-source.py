#!/usr/bin/env python3
"""Build both standalone MSVC guests from one reviewed local commit.

Requires trusted local Git, a real Cargo binary with sibling rustc, installed
MSVC targets/linker, and a dedicated offline Cargo home. Only build reviewed
code: Cargo can run build scripts. No downloads, host receipts or installation.
--test-pair requires a reviewed commit containing tools/odin3_guest_noipc.rs.
Use only on an isolated offline Windows builder. It runs five exact libtests
per target and loads each new standalone output in its own no-IPC process.
"""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import re
import runpy
import secrets
import stat
import struct
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
PAIR = runpy.run_path(str(HERE / "odin3-guest-pair.py"))
require = PAIR["require"]
plain = PAIR["client"]["plain"]
TARGETS = PAIR["TARGETS"]
CRATE = "crates/steamclient"
FEATURES = ["odin-standalone"]
PROBE = "tools/odin3_guest_noipc.rs"
# Cargo resolves the entire workspace and its three patches. Do not include
# packaged binaries, local configuration, other tools or ignored checkout files.
INPUTS = ("Cargo.toml", "Cargo.lock", "apps", "crates", "xtask",
          "vendor/eframe", "vendor/egui_glow", "vendor/epaint")


def materialize(revision, tree, run, *, test_pair=False):
    """Read exact tracked blobs, independent of HEAD, filters and dirty files."""
    require(re.fullmatch("[0-9a-f]{40}", revision), "invalid revision")
    require(run("git", ["cat-file", "-t", revision]) == b"commit\n", "not a commit")
    inputs = (*INPUTS, PROBE) if test_pair else INPUTS
    listing = run("git", ["ls-tree", "--full-tree", "-rlz", revision, "--", *inputs])
    require(listing.endswith(b"\0"), "incomplete tree")
    entries = {}
    total = 0
    for row in listing[:-1].split(b"\0"):
        meta, raw = row.split(b"\t", 1)
        mode, kind, oid, size = meta.split()
        require(mode in (b"100644", b"100755") and kind == b"blob"
                and re.fullmatch(b"[0-9a-f]{40}", oid) and size.isdigit(), "non-blob source")
        name = raw.decode("utf8")
        parts = name.split("/")
        require(any(name == p or name.startswith(p + "/") for p in inputs)
                and not any(not p or p.endswith((" ", ".")) or ":" in p or "\\" in p
                            or p.lower() in (".git", ".cargo") for p in parts)
                and not name.lower().endswith((".dll", ".exe", ".so")), "unexpected source path")
        path = tree.joinpath(*parts)
        total += int(size)
        require(total <= 128 * 1024**2 and path not in entries, "ambiguous or oversized tree")
        entries[path] = (oid, int(size))
    for name in ("Cargo.toml", "Cargo.lock", CRATE + "/Cargo.toml", CRATE + "/src/lib.rs"):
        require(tree / name in entries, "incomplete workspace")
    if test_pair:
        require(tree / PROBE in entries, "missing offline probe in reviewed revision")
    batch = b"".join(oid + b"\n" for oid, _ in entries.values())
    output = io.BytesIO(run("git", ["cat-file", "--batch"], batch))
    for path, (oid, size) in entries.items():
        header = output.readline()
        data = output.read(size)
        require(header == oid + b" blob " + str(size).encode() + b"\n" and len(data) == size
                and output.read(1) == b"\n"
                and hashlib.sha1(b"blob %d\0" % size + data).hexdigest().encode() == oid,
                "source object mismatch")
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("xb") as file:
            file.write(data)
    require(not output.read(1), "extra source objects")
    return entries


def unchanged(tree, entries):
    # Reconcile the entire private workspace, including any newly generated
    # source or configuration. Cargo's build directory is a separate sibling.
    todo = [tree]
    seen = set()
    while todo:
        folder = todo.pop()
        require(stat.S_ISDIR(plain(folder).st_mode), "source directory changed")
        for path in folder.iterdir():
            meta = plain(path)
            if stat.S_ISDIR(meta.st_mode):
                todo.append(path)
                continue
            require(path in entries and stat.S_ISREG(meta.st_mode) and meta.st_nlink == 1,
                    "unexpected source file")
            oid, size = entries[path]
            require(meta.st_size == size and hashlib.sha1(b"blob %d\0" % size + path.read_bytes())
                    .hexdigest().encode() == oid, "modified source")
            seen.add(path)
    require(seen == entries.keys(), "missing source file")


def compile_pair(tree, target_dir, run, *, tests=False):
    """One paired Cargo invocation per mode in a private workspace."""
    if not tests:
        require(not os.path.lexists(target_dir), "existing Cargo outputs")
    expected = {target_dir / triple / "release/steamclient.dll": name
                for name, triple in TARGETS.items()}
    args = ["build", "--locked", "--offline", "--release", "--lib", "-p", "steamclient",
            "--no-default-features", "--features", FEATURES[0], "--message-format=json",
            "--manifest-path", str(tree / "Cargo.toml"), "--target-dir", str(target_dir)]
    if tests:
        args[:1] = ["test", "--no-run"]
    for triple in TARGETS.values():
        args.extend(("--target", triple))
    output = run("cargo", args)
    found = {}
    finished = False
    crate = tree / CRATE
    for line in output.splitlines():
        require(not finished, "data after Cargo completion")
        msg = json.loads(line, object_pairs_hook=PAIR["client"]["unique"])
        reason = msg["reason"]
        if reason == "build-finished":
            require(msg["success"] is True, "failed Cargo build")
            finished = True
            continue
        if reason in ("compiler-message", "build-script-executed"):
            continue
        require(reason == "compiler-artifact", "unknown Cargo message")
        target = msg["target"]
        dlls = [Path(x) for x in msg["filenames"] if x.lower().endswith(".dll")]
        if target["name"] != "steamclient":
            require(not tests or msg["profile"]["test"] is False, "unexpected test suite")
            require(not any(p in expected for p in dlls), "guest output claimed by another target")
            continue
        require(msg["package_id"].startswith("path+" + crate.as_uri() + "#")
                and Path(msg["manifest_path"]) == crate / "Cargo.toml"
                and Path(target["src_path"]) == crate / "src/lib.rs"
                and sorted(target["kind"]) == sorted(target["crate_types"]) == ["cdylib", "rlib"]
                and msg["features"] == FEATURES and msg["fresh"] is False
                and msg["profile"]["test"] is tests and msg["profile"]["opt_level"] == "3",
                "wrong Cargo unit")
        if tests:
            exe = Path(msg["executable"])
            require(target["test"] is True and not dlls and msg["executable"] in msg["filenames"]
                    and re.fullmatch(r"steamclient-[0-9a-f]{16}\.exe", exe.name), "unexpected test executable")
            matches = [n for n, t in TARGETS.items() if exe.parent == target_dir / t / "release/deps"]
            require(len(matches) == 1 and matches[0] not in found, "wrong or repeated test target")
            found[matches[0]] = exe
        else:
            require(msg["executable"] is None and len(dlls) == 1 and dlls[0] in expected
                    and expected[dlls[0]] not in found, "unexpected guest artifact")
            found[expected[dlls[0]]] = dlls[0]
    require(finished and found.keys() == TARGETS.keys(), "incomplete Cargo batch")
    return found


def local_dir(path):
    require(path.is_absolute() and ".." not in path.parts and not path.anchor.startswith(("//", "\\\\")),
            "absolute local directory required")
    if os.name == "nt":
        require(all(not part.endswith((" ", ".")) and ":" not in part for part in path.parts[1:]),
                "ambiguous local path")
    for parent in (*reversed(path.parents), path):
        require(stat.S_ISDIR(plain(parent).st_mode), "linked directory")


def stage_dll(src, dest, bits):
    local_dir(src.parent)
    with os.scandir(src.parent) as listing:
        require([p.name for p in listing if p.name.lower().endswith(".dll")] == ["steamclient.dll"],
                "unexpected release DLL")
    attrs = plain(src)
    require(stat.S_ISREG(attrs.st_mode) and 0 < attrs.st_size <= PAIR["MAX_DLL"], "invalid Cargo output")
    # Cargo can hardlink a final cdylib to its own deps output. Accept only
    # that private alias. The staged copy always has its own inode.
    if attrs.st_nlink != 1:
        deps = src.parent / "deps"
        require(attrs.st_nlink == 2 and stat.S_ISDIR(plain(deps).st_mode)
                and any(re.fullmatch(r"steamclient(-[0-9a-f]+)?\.dll", item.name)
                        and os.path.samestat(attrs, plain(item)) for item in deps.iterdir()),
                "unrelated DLL link")
    digest = hashlib.sha256()
    head = bytearray()
    with src.open("rb") as stream, dest.open("xb") as out:
        require(os.path.samestat(attrs, os.fstat(stream.fileno())), "guest replaced")
        while block := stream.read(65536):
            require(out.tell() + len(block) <= attrs.st_size, "guest grew")
            head.extend(block[:PAIR["MAX_HEAD"] - len(head)])
            digest.update(block)
            out.write(block)
        require(out.tell() == attrs.st_size, "short DLL")
    PAIR["validate_image"](head, attrs.st_size, bits)
    return digest.hexdigest()


# Exact, reviewed in-memory tests. Do not dispatch arbitrary crate tests (some
# open sockets or use files). A libtest result is not a test of a loaded DLL.
CASES = (
    "ipc::odin_guest_accepts_only_the_host_loopback_format",
    "state::tests::api_call_result_signature_and_callback_message_layout",
    "state::tests::api_call_completion_keeps_high_bits_and_completion_order",
    "ifaces::html_tests::html_payload_native_layout_across_guest_widths",
    "ifaces::tests::callback_layouts",
)


def check_tests(output):
    rows = [line for line in output.splitlines() if line]
    count = str(len(CASES)).encode()
    require(len(rows) == len(CASES) + 2 and rows[0] == b"running " + count + b" tests"
            and set(rows[1:-1]) == {b"test " + case.encode() + b" ... ok" for case in CASES}
            and re.fullmatch(rb"test result: ok\. " + count + rb" passed; 0 failed; 0 ignored; "
                             rb"0 measured; \d+ filtered out; finished in [0-9.]+s", rows[-1]),
            "incomplete guest tests")


def exe_digest(path, bits):
    local_dir(path.parent)
    meta = plain(path)
    require(stat.S_ISREG(meta.st_mode) and meta.st_nlink == 1
            and 0 < meta.st_size <= PAIR["MAX_DLL"], "invalid test file")
    with path.open("rb") as stream:
        require(os.path.samestat(meta, os.fstat(stream.fileno())), "test replaced")
        head = stream.read(65536)
        digest = hashlib.sha256(head)
        while chunk := stream.read(65536):
            require(stream.tell() <= meta.st_size, "test grew")
            digest.update(chunk)
        require(stream.tell() == meta.st_size, "short test")
    require(len(head) >= 64 and head.startswith(b"MZ"), "invalid test header")
    offset, = struct.unpack_from("<I", head, 60)
    require(64 <= offset <= len(head) - 26 and head[offset:offset+4] == b"PE\0\0", "invalid test PE")
    machine, flags, magic = struct.unpack_from("<H16xHH", head, offset + 4)
    expected = (0x14c, 0x10b) if bits == 32 else (0x8664, 0x20b)
    require((machine, magic) == expected and flags & 0x2002 == 2, "wrong test image")
    return digest.hexdigest()


def offline_pair(tree, entries, staged, files, run, mark):
    work = tree.parent
    mark("paired offline test targets")
    units = compile_pair(tree, work / "build", run, tests=True)
    unchanged(tree, entries)
    # Compile the probe from the same reviewed commit, not the checkout.
    probe = (tree / PROBE).read_bytes()
    results = {}
    for bits, (name, target) in zip((32, 64), TARGETS.items()):
        mark(target + " offline unit tests")
        unit = units[name]
        unit_pin = exe_digest(unit, bits)
        check_tests(run("unit", [str(unit), "--exact", *CASES, "--format", "pretty",
                                 "--color", "never", "--test-threads=1"]))
        require(exe_digest(unit, bits) == unit_pin, "unit changed")
        mark(target + " standalone DLL smoke")
        exe = work / f"probe{bits}.exe"
        require(not os.path.lexists(exe), "existing probe")
        run("rustc", ["--edition=2024", "--crate-name", "odin_guest_noipc", "--target", target,
                      "-o", str(exe), "-"], probe)
        probe_pin = exe_digest(exe, bits)
        # Check the exact publication candidate before and after the process.
        # The probe derives its fixed sibling path, never from an input path.
        with PAIR["directory"](staged, set(TARGETS)) as folder:
            PAIR["snapshot"](folder, name, files[name]["sha256"], PAIR["MAX_DLL"])
            output = run("smoke", [str(exe)])
            require(output.splitlines() == [f"aurora-no-ipc-v1 {bits}".encode()], "missing smoke marker")
            PAIR["snapshot"](folder, name, files[name]["sha256"], PAIR["MAX_DLL"])
        require(exe_digest(exe, bits) == probe_pin, "probe changed")
        results[name] = dict(target=target, dll_sha256=files[name]["sha256"],
                             unit_sha256=unit_pin, probe_sha256=probe_pin, no_ipc="passed")
    unchanged(tree, entries)
    return dict(schema="aurora.steamclient.local-tests.v1", cases=CASES,
                probe_source_sha256=hashlib.sha256(probe).hexdigest(), results=results)


def build(revision, out, run, mark=lambda _: None, *, test_pair=False):
    local_dir(out.parent)
    require(not os.path.lexists(out), "output exists")
    batch_id = secrets.token_hex(16)
    with tempfile.TemporaryDirectory(prefix="guest-", dir=out.parent) as temp:
        staged = Path(temp) / "pair"
        staged.mkdir()
        files = {}
        # Retire the entire compiler workspace before writing a manifest.
        with tempfile.TemporaryDirectory(dir=temp) as scratch:
            work = Path(scratch)
            tree = work / "source"
            mark("local commit and source snapshot")
            entries = materialize(revision, tree, run, test_pair=test_pair)
            mark("locked offline Cargo build and target evidence")
            artifacts = compile_pair(tree, work / "build", run)
            mark("source integrity after build")
            unchanged(tree, entries)
            for bits, (name, target) in zip((32, 64), TARGETS.items()):
                mark(target + " image")
                digest = stage_dll(artifacts[name], staged / name, bits)
                files[name] = dict(build_id=batch_id, revision=revision, crate=CRATE, target=target,
                                   profile="release", features=FEATURES, sha256=digest)
            if test_pair:
                local = offline_pair(tree, entries, staged, files, run, mark)
        mark("pair preflight and publication")
        raw = PAIR["canonical"](dict(schema="aurora.steamclient.sources.v1", files=files))
        pin = hashlib.sha256(raw).hexdigest()
        with (staged / "source.json").open("xb") as stream:
            stream.write(raw)
        record = PAIR["verify"](staged, revision, pin)
        require(not os.path.lexists(out), "output appeared during build")
        staged.rename(out)
    result = dict(revision=revision, build_id=batch_id, source_sha256=pin,
                  build_sha256=hashlib.sha256(PAIR["canonical"](record)).hexdigest(),
                  files=record["files"], runtime="unverified")
    if test_pair:
        # source.json commits to the unique attempt as well as both DLLs.
        # Keep the evidence outside the bundle and host admission schemas.
        local.update(source_sha256=pin, build_sha256=result["build_sha256"])
        result["local_tests"] = local
        result["local_tests_sha256"] = hashlib.sha256(PAIR["canonical"](local)).hexdigest()
    return result


def runner(git, toolchain, cache, environ):
    """No shell, hooks from the environment, wrappers or rustup dispatch."""
    for folder in (git.parent, toolchain, cache):
        local_dir(folder)
    suffix = ".exe" if os.name == "nt" else ""
    cargo = toolchain / ("cargo" + suffix)
    rustc = toolchain / ("rustc" + suffix)
    require(all(stat.S_ISREG(plain(p).st_mode) for p in (cargo, rustc, git)), "missing local tools")
    base = {k: environ[k] for k in ("PATH", "SYSTEMROOT", "WINDIR", "INCLUDE", "LIB", "LIBPATH")
            if k in environ}

    def run(program, args, data=b""):
        if program == "git":
            exe = git
            cwd = HERE.parent
            env = dict(base, GIT_NO_LAZY_FETCH="1", GIT_NO_REPLACE_OBJECTS="1",
                       GIT_ALLOW_PROTOCOL="", GIT_TERMINAL_PROMPT="0", GIT_OPTIONAL_LOCKS="0")
        elif program == "rustc":
            exe = rustc
            cwd = Path(args[args.index("-o") + 1]).parent
            env = dict(base, TMP=str(cwd), TEMP=str(cwd))
        elif program in ("unit", "smoke"):
            require(os.name == "nt", "native Windows required")
            exe, *args = args
            cwd = Path(exe).parent
            # No inherited PATH, Steam environment, IPC endpoint or log sink.
            env = {k: base[k] for k in ("SYSTEMROOT", "WINDIR") if k in base}
        else:
            require(program == "cargo", "unknown build command")
            exe = cargo
            cwd = Path(args[args.index("--manifest-path") + 1]).parent
            # Cargo searches ancestors as well as CARGO_HOME. An implicit
            # config could redirect the linker, compiler or source registry.
            for config in [cache, *(p / ".cargo" for p in (cwd, *cwd.parents))]:
                require(not any(os.path.lexists(config / name) for name in ("config", "config.toml")),
                        "implicit Cargo configuration")
            temp = str(cwd.parent)
            env = dict(base, CARGO_HOME=str(cache), CARGO_NET_OFFLINE="true",
                       RUSTC=str(rustc), TMP=temp, TEMP=temp, TMPDIR=temp)
        return subprocess.run([str(exe), *args], cwd=cwd, env=env, input=data, stdout=subprocess.PIPE,
                              stderr=subprocess.DEVNULL, check=True,
                              timeout=60 if program in ("unit", "smoke") else None).stdout
    return run


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    for key in ("git", "toolchain-bin", "cargo-home", "out"):
        parser.add_argument("--" + key, type=Path, action=PAIR["Once"], required=True,
                            help="absolute local path")
    parser.add_argument("--revision", action=PAIR["Once"], required=True, help="reviewed 40-digit commit")
    parser.add_argument("--test-pair", action="store_true",
                        help="on Windows run only fresh local unit tests and both no-IPC DLL probes "
                             "before publication; does not grant host acceptance")
    args = parser.parse_args(argv)
    stage = "local tools and output paths"

    def mark(label):
        nonlocal stage
        stage = label

    try:
        require(args.out.name and args.out.name not in (".", "..")
                and ":" not in args.out.name and not args.out.name.endswith((" ", "."))
                and HERE.parent not in args.out.parents
                and args.cargo_home not in args.out.parents
                and args.toolchain_bin not in args.out.parents, "use a new private output outside the repo")
        require(not args.test_pair or os.name == "nt", "native Windows required")
        run = runner(args.git, args.toolchain_bin, args.cargo_home, os.environ)
        result = build(args.revision, args.out, run, mark, test_pair=args.test_pair)
    except (ValueError, TypeError, KeyError, OSError, AttributeError, RecursionError, subprocess.SubprocessError):
        print("Guest build failed at", stage, file=sys.stderr)
        return 1
    print(json.dumps(result, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
