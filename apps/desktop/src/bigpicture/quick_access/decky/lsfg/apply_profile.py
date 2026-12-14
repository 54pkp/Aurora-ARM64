"""One confirmed LSFG/SGSR edit using the installed plugin's profile model.

Invoked as an unprivileged, isolated Python child. No Decky lifecycle,
networking, display, thermal action, DLL scan, Vela maintenance or daemon.
The installed profile module is byte-verified before loading. Its only
inputs are snapshots. All persistence goes through the transaction below.
"""

import contextlib
import hashlib
import json
import math
import os
import stat
import sys
from pathlib import Path

MODULE = "9f23b988e552b02a7985b1e2799083dbd6b96d1b0c2b52bc18c95f77eaf0ec91"
MAIN = "a946c305c8dbe3fe11d69911e068218c6229b07683806c2a2907aacb2f40d345"
PACKAGE = "345f9f64ab4e637db28760f7bbe1cbb195808a9f81842e9f0ae374c7b9e02c38"
MAX_BYTES = 128 * 1024
MAX_GAMES = 512
NAMES = ("lsfg", "sgsr", "opt")
EDITABLE = {
    "lsfg": {
        "fg_enabled",
        "fg_backend",
        "odin_model",
        "multiplier",
        "performance_mode",
        "fp16_enabled",
        "passthrough_only",
        "flow_scale",
        "uncapped_present",
        "smooth_divisor_pacing",
        "low_latency_pacing",
        "phase_fifo_pacing",
    },
    "sgsr": {
        "sgsr_enabled",
        "sgsr_sharpness",
        "sgsr_edge_dir",
        "scale_mode",
        "pipeline_order",
    },
}


class Rejected(Exception):
    pass


def require(ok, code="invalid"):
    if not ok:
        raise Rejected(code)


def valid_id(value):
    return type(value) is int and 0 <= value <= 0xFFFFFFFF


def valid_field(key, value):
    options = {
        "fg_backend": ("lsfg", "odin"),
        "odin_model": [
            "r38_h1",
            "motion_contour",
            "r22_hinge",
            "r20_narrow",
            "phase_line_balanced",
            "phase_line_quality",
            "phase_line_fast",
            "thin_center",
            "thin_visibility",
            "aperture",
            "joint",
            "subpixel",
            "visibility",
            "pyramid",
            "r1",
        ],
        "scale_mode": ("auto", "540p", "720p", "810p", "900p", "off"),
        "pipeline_order": ("pre_fg", "post_fg"),
    }
    if key in options:
        return value in options[key]
    if key == "multiplier":
        return type(value) is int and 2 <= value <= 4
    if key in ("flow_scale", "sgsr_sharpness"):
        lo, hi = (0.25, 1.0) if key == "flow_scale" else (0.0, 2.0)
        return (
            type(value) in (float, int)
            and lo <= value <= hi
            and math.isfinite(value)
            and value == round(value, 2)
        )
    return type(value) is bool


def validate(request):
    require(
        type(request) is dict
        and set(request) == {"id", "section", "inherit", "patch", "base", "game"}
    )
    aid, section, inherit, patch = (
        request[k] for k in ("id", "section", "inherit", "patch")
    )
    require(
        valid_id(aid)
        and isinstance(section, str)
        and section in EDITABLE
        and type(inherit) is bool
    )
    require(type(patch) is dict and set(patch) <= EDITABLE[section])
    require((aid > 0 and not patch) if inherit else bool(patch))
    require(all(valid_field(k, v) for k, v in patch.items()))
    require(isinstance(request["base"], str) and len(request["base"]) == 64)
    require(
        request["game"] is None
        or (aid and isinstance(request["game"], str) and len(request["game"]) == 64)
    )


def load_model(source):
    require(hashlib.sha256(source).hexdigest() == MODULE, "version")
    # The reviewed module uses the standard library only. No imports from
    # a writable plugin directory, no pyc files, no executing main.py.
    namespace = {"__name__": "aurora_lsfg_model"}
    exec(compile(source, "live_settings.py", "exec"), namespace)  # noqa: S102 - only the exact SHA-256 checked bytes above
    require(namespace["SCHEMA_VERSION"] == 3, "version")
    return namespace


def resolve(model, documents, request):
    """Compute effective values using the plugin's own merge rules in memory."""

    class Memory(model["LiveSettingsStore"]):
        def _read_json(self, path):
            return documents.get(path.name)

        def migrate(self):
            raise Rejected("version")

    store = Memory(config_dir=Path("/profiles-in-memory"))
    aid = request["id"]
    section = request["section"]
    patch = request["patch"]
    original = documents["global.json"]
    require(original.get("schema_version") == 3, "version")
    filename = f"{aid}.json" if aid else "global.json"
    saved = documents.get(filename, {})
    if aid and filename in documents:
        require(saved.get("schema_version") == 3, "version")
    affected = (
        [aid]
        if aid
        else [0] + [int(name[:-5]) for name in documents if name != "global.json"]
    )
    previous = {n: store.get_for_app(n) for n in affected}
    updated = dict(saved)
    if aid:
        overrides = store.get_section_overrides(aid)
        if request["inherit"]:
            require(overrides[section], "stale")
        elif not overrides[section]:
            # Pin the *current* inherited values, never revive an old
            # disabled section when one of its fields is changed.
            for key in model["SECTION_KEYS"][section]:
                updated[key] = previous[aid][key]
        overrides[section] = not request["inherit"]
        # A final disabled section is kept as an explicit false instead of
        # deleting a file which can contain other metadata.
        updated.update({"override_" + s: overrides[s] for s in NAMES})
        updated["schema_version"] = 3
    updated.update(patch)
    documents[filename] = updated
    effective = {n: store.get_for_app(n) for n in affected}
    require(all(effective[aid][k] == v for k, v in patch.items()))
    if aid and request["inherit"]:
        require(not store.get_section_overrides(aid)[section])
    allowed = set(model["SECTION_KEYS"][section]) if request["inherit"] else set(patch)
    mirrors = {}
    for n in affected:
        before, after = previous[n], effective[n]
        changed = {k for k, v in after.items() if v != before.get(k)}
        # An implicit legacy override may change meaning after a global
        # edit. Reject if it would affect fields outside this edit.
        require(changed <= allowed, "legacy")
        if changed or n == aid:
            mirrors[f"{n}.json" if n else "global.json"] = (
                after,
                allowed if n == aid else changed,
            )
    return filename, updated, mirrors


def directory(stack, root, *parts, owned=True):
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC
    fd = os.open(root, flags)
    stack.callback(os.close, fd)
    for part in parts:
        fd = os.open(part, flags, dir_fd=fd)
        stack.callback(os.close, fd)
    info = os.fstat(fd)
    if owned:
        require(info.st_uid == os.geteuid() and not info.st_mode & 0o022, "owner")
    return fd


def read(fd, name, owned=True):
    try:
        file = os.open(
            name,
            os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC | os.O_NOCTTY,
            dir_fd=fd,
        )
    except FileNotFoundError:
        return None
    with os.fdopen(file, "rb") as stream:
        meta = os.fstat(file)
        require(
            stat.S_ISREG(meta.st_mode)
            and meta.st_size <= MAX_BYTES
            and meta.st_nlink == 1,
            "file",
        )
        if owned:
            require(meta.st_uid == os.geteuid(), "owner")
        data = stream.read(MAX_BYTES + 1)
        require(len(data) <= MAX_BYTES, "file")
        return data, stat.S_IMODE(meta.st_mode) & 0o666


def digest(raw):
    return hashlib.sha256(raw[0]).hexdigest() if raw else None


def decode(raw):
    def unique(pairs):
        require(len({k for k, _ in pairs}) == len(pairs))
        return dict(pairs)

    require(raw is not None, "missing")
    value = json.loads(raw[0], object_pairs_hook=unique)
    require(type(value) is dict)
    return value


def stage(fd, entry):
    name = ".aurora-" + os.urandom(16).hex() + ".tmp"
    temp = os.open(
        name,
        os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC,
        0o600,
        dir_fd=fd,
    )
    try:
        with os.fdopen(temp, "wb") as f:
            f.write(entry[0])
            f.flush()
            os.fchmod(temp, entry[1])
            os.fsync(temp)
    except BaseException:
        os.unlink(name, dir_fd=fd)
        raise
    return name


def publish(fd, temp, name, previous):
    if previous is None:
        # link never overwrites a racing first write.
        os.link(temp, name, src_dir_fd=fd, dst_dir_fd=fd, follow_symlinks=False)
        os.unlink(temp, dir_fd=fd)
    else:
        os.replace(temp, name, src_dir_fd=fd, dst_dir_fd=fd)


def commit(observed, changes):
    """Stage all files first. Never roll back over a concurrent edit."""
    pending = {}
    applied = []
    try:
        for key, entry in changes.items():
            pending[key] = stage(key[0], entry)
        for (fd, name), before in observed.items():
            require(read(fd, name) == before, "stale")
        for (fd, name), temp in pending.items():
            key = (fd, name)
            require(read(fd, name) == observed[key], "stale")
            publish(fd, temp, name, observed[key])
            applied.append(key)
            os.fsync(fd)
        for key, value in changes.items():
            require(read(*key) == value, "verify")
    except BaseException:
        rollback_ok = True
        for key in reversed(applied):
            fd, name = key
            try:
                if read(fd, name) != changes[key]:
                    rollback_ok = False
                    continue
                before = observed[key]
                if before is None:
                    os.unlink(name, dir_fd=fd)
                else:
                    previous = stage(fd, before)
                    try:
                        os.replace(previous, name, src_dir_fd=fd, dst_dir_fd=fd)
                    finally:
                        with contextlib.suppress(FileNotFoundError):
                            os.unlink(previous, dir_fd=fd)
                os.fsync(fd)
                rollback_ok &= read(fd, name) == before
            except (OSError, Rejected):
                rollback_ok = False
        require(rollback_ok, "partial")
        raise
    finally:
        for (fd, _), tmp in pending.items():
            with contextlib.suppress(FileNotFoundError):
                os.unlink(tmp, dir_fd=fd)


def check_runtime(stack, home):
    # The layer is never opened for execution. Validate the two registration
    # records and the versioned library independently of Loader's UI status.
    data = directory(stack, home, ".local", "share", "lsfg-vk-sgsr")
    active = decode(read(data, "active.json"))
    version = active.get("active_version")
    require(
        isinstance(version, str)
        and len(version) == 12
        and all(c in "0123456789abcdef" for c in version),
        "runtime",
    )
    relative = (".local", "share", "lsfg-vk-sgsr", "versions", version, "lib")
    name = "libVkLayer_LSFG_SGSR.so"
    path = str(home.joinpath(*relative, name))
    manifest = directory(stack, home, ".local", "share", "vulkan", "implicit_layer.d")
    layer = decode(read(manifest, "VkLayer_LSFG_SGSR.json")).get("layer")
    require(
        isinstance(layer, dict)
        and active.get("layer_so") == path
        and layer.get("library_path") == path,
        "runtime",
    )
    lib = directory(stack, home, *relative)
    info = os.stat(name, dir_fd=lib, follow_symlinks=False)
    require(stat.S_ISREG(info.st_mode) and info.st_size > 0, "runtime")


def apply(home, tmp, request):
    import fcntl

    validate(request)
    aid = request["id"]
    with contextlib.ExitStack() as stack:
        plugin = directory(
            stack, home, "homebrew", "plugins", "lsfg-vk-sgsr", owned=False
        )
        require(
            digest(read(plugin, "main.py", False)) == MAIN
            and digest(read(plugin, "package.json", False)) == PACKAGE,
            "version",
        )
        module = directory(
            stack,
            home,
            "homebrew",
            "plugins",
            "lsfg-vk-sgsr",
            "py_modules",
            owned=False,
        )
        source = read(module, "live_settings.py", False)
        require(source is not None, "version")
        model = load_model(source[0])
        check_runtime(stack, home)
        root = directory(stack, home, ".config", "lsfg-vk-sgsr")
        fcntl.flock(root, fcntl.LOCK_EX | fcntl.LOCK_NB)
        games = directory(stack, home, ".config", "lsfg-vk-sgsr", "profiles")
        cache = directory(stack, home, ".cache", "lsfg-vk-sgsr", "live")
        shared = directory(stack, tmp, "lsfg-sgsr-live")
        observed = {}

        def observe(fd, name):
            if (fd, name) not in observed:
                observed[(fd, name)] = read(fd, name)
            return observed[(fd, name)]

        original = observe(root, "global.json")
        require(digest(original) == request["base"], "stale")
        docs = {"global.json": decode(original)}
        if aid:
            name = f"{aid}.json"
            saved = observe(games, name)
            require(digest(saved) == request["game"], "stale")
            if saved is not None:
                docs[name] = decode(saved)
        else:
            with os.scandir(games) as entries:
                for entry in entries:
                    name = entry.name
                    if not name.endswith(".json"):
                        continue
                    digits = name[:-5]
                    require(
                        digits.isascii()
                        and digits.isdecimal()
                        and len(digits) <= 10
                        and 0 < int(digits) <= 0xFFFFFFFF
                        and str(int(digits)) == digits,
                        "legacy",
                    )
                    require(len(docs) <= MAX_GAMES)
                    docs[name] = decode(observe(games, name))
        filename, new, mirrors = resolve(model, docs, request)
        changes = {}

        def queue(fd, name, value):
            before = observe(fd, name)
            if before is None or decode(before) != value:
                data = (
                    json.dumps(value, sort_keys=True, indent=2, allow_nan=False) + "\n"
                ).encode()
                require(len(data) <= MAX_BYTES)
                changes[(fd, name)] = (data, before[1] if before else 0o600)

        for name, (profile, keys) in mirrors.items():
            for directory_fd in (cache, shared):
                existing = observe(directory_fd, name)
                if existing is None:
                    updated = dict(profile)
                else:
                    updated = decode(existing)
                    # Preserve unrelated live fields, including paths and
                    # metadata owned by Vela and the running plugin.
                    for key in keys:
                        updated[key] = profile[key]
                queue(directory_fd, name, updated)
        # The persistent profile is published last.
        queue(games if aid else root, filename, new)
        commit(observed, changes)
        return len(changes)


def main():
    try:
        require(
            os.geteuid() != 0
            and sys.flags.isolated
            and sys.flags.no_site
            and sys.dont_write_bytecode,
            "environment",
        )
        raw = sys.stdin.buffer.read(4097)
        require(len(raw) <= 4096)
        count = apply(Path.home(), Path("/tmp"), json.loads(raw))
        result = {"status": "saved", "count": count}
    except Rejected as error:
        result = {"status": str(error)}
    except (ValueError, TypeError, OverflowError, KeyError, RecursionError):
        result = {"status": "invalid"}
    except BlockingIOError:
        result = {"status": "busy"}
    except OSError:
        result = {"status": "io"}
    print(json.dumps(result), flush=True)
    return 0 if result["status"] == "saved" else 1


if __name__ == "__main__":
    sys.exit(main())
