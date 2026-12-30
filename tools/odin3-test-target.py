"""Dispatch one libtest suite from a successful, locked native ARM64 batch."""
import json
import os
from pathlib import Path
import re
import sys

PACKAGES = {"local", "net", "client", "depot", "steamclient", "aurora", "store", "plugins", "video", "ui"}

ISOLATED_CHILD = "ipc::right_transport::tests::linux_native_right_isolated_guest"


def package_dir(root, name):
    return root / ("apps/desktop" if name == "aurora" else "crates/" + name)


def output_path(root, name, exe, profile="release"):
    # Cargo can use either the shared deps layout or a per-unit output directory.
    # Match the unit hash twice so a different unit's directory is not accepted.
    leaf = Path(exe)
    match = re.fullmatch(re.escape(name) + r"-([0-9a-f]{16})", leaf.name)
    if not match:
        return False
    if profile not in ("debug", "release"):
        return False
    base = root / "target" / profile
    return leaf.parent in {base / "deps", base / "build" / name / match[1] / "out"}


def artifacts(lines, root, profile="release"):
    found = {}
    done = False
    for raw in lines:
        if done:
            raise ValueError("output after build-finished")
        message = json.loads(raw)
        reason = message["reason"]
        if reason == "build-finished":
            if message["success"] is not True:
                raise ValueError("unsuccessful build")
            done = True
            continue
        if reason in ("compiler-message", "build-script-executed"):
            continue
        if reason != "compiler-artifact":
            raise ValueError("unknown Cargo message")
        if message["profile"]["test"] is False:
            continue
        target = message["target"]
        name = target["name"]
        if name not in PACKAGES or name in found or message["profile"]["test"] is not True:
            raise ValueError("unexpected or duplicate test target")
        folder = package_dir(root, name)
        binary = name == "aurora"
        kinds = target["kind"]
        valid_kind = kinds == (["bin"] if binary else ["lib"])
        if name == "steamclient":
            valid_kind |= sorted(kinds) == ["cdylib", "rlib"]
        exe = message["executable"]
        features = message["features"]
        if not (valid_kind and target["test"] is True
                and message["manifest_path"] == str(folder / "Cargo.toml")
                and target["src_path"] == str(folder / ("src/main.rs" if binary else "src/lib.rs"))
                and message["package_id"].startswith("path+" + folder.as_uri() + "#")
                and isinstance(features, list) and "odin-standalone" not in features
                # This fixture is a desktop dev-dependency, never a release
                # test artifact capability or another package's feature.
                and ("desktop-chat-roster-test" not in features
                     or (name == "client" and profile == "debug"))
                and isinstance(exe, str) and isinstance(message["filenames"], list) and exe in message["filenames"]
                and output_path(root, name, exe, profile)):
            raise ValueError("unrecognized unit-test artifact")
        found[name] = exe
    if not done or found.keys() != PACKAGES:
        raise ValueError("missing build result or suite")
    return found


def select(root, table, suite, args):
    name = "steamclient" if suite == "steamclient-default" else suite
    if name not in PACKAGES or suite == "steamclient":
        raise ValueError("unknown test suite")
    expected = ["-p", name, *(["--bin", "aurora"] if name == "aurora" else ["--lib"]), "--"]
    filters = args[len(expected):]
    if args[:len(expected)] != expected or not filters or any(not f or f.startswith("-") for f in filters):
        raise ValueError("unexpected target or filters")
    # Only the parent fixtures may spawn this private child via their own --exact.
    # Keep it out of top-level runs even if a future positive filter is broader.
    skips = []
    if name == "client":
        if ISOLATED_CHILD in filters:
            raise ValueError("isolated fixture must be launched by its parent")
        skips = ["--skip", ISOLATED_CHILD]
    return package_dir(root, name), [table[name], *filters, *skips, "--format", "pretty", "--color", "never", "--test-threads", "1"]


def main(manifest, suite, *args):
    root = Path.cwd()
    with open(manifest, "rb") as stream:
        table = artifacts(stream, root, os.environ.get("ODIN3_TEST_PROFILE", "release"))
    for path in table.values():
        exe = Path(path)
        if exe.resolve(strict=True) != exe or not exe.is_file() or not os.access(exe, os.X_OK):
            raise ValueError("missing, redirected or non-executable test target")
    folder, argv = select(root, table, suite, list(args))
    os.chdir(folder)
    os.environ["CARGO_MANIFEST_DIR"] = str(folder)
    os.environ["CARGO_MANIFEST_PATH"] = str(folder / "Cargo.toml")
    os.environ["CARGO_PKG_NAME"] = args[1]
    os.execv(argv[0], argv)


if __name__ == "__main__":
    try:
        main(*sys.argv[1:])
    except (KeyError, OSError, TypeError, ValueError, AttributeError):
        sys.exit("Invalid Cargo test batch or dispatch request")
