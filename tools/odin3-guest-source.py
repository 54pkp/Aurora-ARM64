#!/usr/bin/env python3
"""Build both standalone MSVC guests from one reviewed local commit.

Requires trusted local Git, a real Cargo binary with sibling rustc, installed
MSVC targets/linker, and a dedicated offline Cargo home. Only build reviewed
code: Cargo can run build scripts. No downloads, host receipts or installation.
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
# Cargo resolves the entire workspace and its three patches. Do not include
# packaged binaries, local configuration, other tools or ignored checkout files.
INPUTS = ("Cargo.toml", "Cargo.lock", "apps", "crates", "xtask",
          "vendor/eframe", "vendor/egui_glow", "vendor/epaint")


def materialize(revision, tree, run):
    """Read exact tracked blobs, independent of HEAD, filters and dirty files."""
    require(re.fullmatch("[0-9a-f]{40}", revision), "invalid revision")
    require(run("git", ["cat-file", "-t", revision]) == b"commit\n", "not a commit")
    listing = run("git", ["ls-tree", "-rlz", revision, "--", *INPUTS])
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
        require(any(name == p or name.startswith(p + "/") for p in INPUTS)
                and not any(not p or p.endswith((" ", ".")) or ":" in p or "\\" in p
                            or p.lower() in (".git", ".cargo") for p in parts)
                and not name.lower().endswith((".dll", ".exe", ".so")), "unexpected source path")
        path = tree.joinpath(*parts)
        total += int(size)
        require(total <= 128 * 1024**2 and path not in entries, "ambiguous or oversized tree")
        entries[path] = (oid, int(size))
    for name in ("Cargo.toml", "Cargo.lock", CRATE + "/Cargo.toml", CRATE + "/src/lib.rs"):
        require(tree / name in entries, "incomplete workspace")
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


def compile_pair(tree, target_dir, run):
    """One Cargo invocation, no reuse of target outputs or saved transcripts."""
    require(not os.path.lexists(target_dir), "existing Cargo outputs")
    expected = {target_dir / triple / "release/steamclient.dll": name
                for name, triple in TARGETS.items()}
    args = ["build", "--locked", "--offline", "--release", "--lib", "-p", "steamclient",
            "--no-default-features", "--features", FEATURES[0], "--message-format=json",
            "--manifest-path", str(tree / "Cargo.toml"), "--target-dir", str(target_dir)]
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
            require(not any(p in expected for p in dlls), "guest output claimed by another target")
            continue
        require(len(dlls) == 1 and dlls[0] in expected and expected[dlls[0]] not in found,
                "unexpected guest artifact")
        require(msg["package_id"].startswith("path+" + crate.as_uri() + "#")
                and Path(msg["manifest_path"]) == crate / "Cargo.toml"
                and Path(target["src_path"]) == crate / "src/lib.rs"
                and sorted(target["kind"]) == sorted(target["crate_types"]) == ["cdylib", "rlib"]
                and msg["features"] == FEATURES and msg["fresh"] is False
                and msg["profile"]["test"] is False and msg["profile"]["opt_level"] == "3"
                and msg["executable"] is None, "wrong Cargo unit")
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


def build(revision, out, run, mark=lambda _: None):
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
            entries = materialize(revision, tree, run)
            mark("locked offline Cargo build and target evidence")
            artifacts = compile_pair(tree, work / "build", run)
            mark("source integrity after build")
            unchanged(tree, entries)
            for bits, (name, target) in zip((32, 64), TARGETS.items()):
                mark(target + " image")
                digest = stage_dll(artifacts[name], staged / name, bits)
                files[name] = dict(build_id=batch_id, revision=revision, crate=CRATE, target=target,
                                   profile="release", features=FEATURES, sha256=digest)
        mark("pair preflight and publication")
        raw = PAIR["canonical"](dict(schema="aurora.steamclient.sources.v1", files=files))
        pin = hashlib.sha256(raw).hexdigest()
        with (staged / "source.json").open("xb") as stream:
            stream.write(raw)
        record = PAIR["verify"](staged, revision, pin)
        require(not os.path.lexists(out), "output appeared during build")
        staged.rename(out)
    return dict(revision=revision, build_id=batch_id, source_sha256=pin,
                build_sha256=hashlib.sha256(PAIR["canonical"](record)).hexdigest(),
                files=record["files"], runtime="unverified")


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
                              stderr=subprocess.DEVNULL, check=True).stdout
    return run


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    for key in ("git", "toolchain-bin", "cargo-home", "out"):
        parser.add_argument("--" + key, type=Path, action=PAIR["Once"], required=True,
                            help="absolute local path")
    parser.add_argument("--revision", action=PAIR["Once"], required=True, help="reviewed 40-digit commit")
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
        run = runner(args.git, args.toolchain_bin, args.cargo_home, os.environ)
        result = build(args.revision, args.out, run, mark)
    except (ValueError, TypeError, KeyError, OSError, AttributeError, RecursionError, subprocess.SubprocessError):
        print("Guest build failed at", stage, file=sys.stderr)
        return 1
    print(json.dumps(result, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
