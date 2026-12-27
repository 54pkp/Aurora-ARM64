"""Static ARM64 package layout checks. No extraction or process execution."""

import re
import struct

CI = "Aurora-Linux-aarch64"
PRIVATE = "Aurora"
GUESTS = ("steamclient32.dll", "steamclient64.dll")
LINUX_GUESTS = {
    "libexec/steamclient/aarch64/steamclient.so": 183,
    "libexec/steamclient/x86_64/steamclient.so": 62,
}
# Canonical LF bytes from LICENSE and apps/desktop/src/bigpicture/pinyin/NOTICE.txt.
# Review changes alongside the source notices. These are not publisher signatures.
NOTICES = {
    "LICENSE": "32b43c0dfa92ce2764cef00e59f6d5abf7ea02ce26bad83190fedfe62c9a1db7",
    "PINYIN-NOTICE.txt": "349a6afa85a41453d5d45b0ce649afca68fc2ace58bd46d3ed05c2c6af559539",
}
# Optional for historical archives, but exact canonical LF bytes when present.
VOICE_NOTICE = "STEAMINRUST-VOICE-LICENSE.txt"
VOICE_NOTICE_SHA256 = "cc1f5ecab8a1cb95ffc8d6f39ee91505d5c68b7e6a6cd057bcb2d1ea30fbfc12"
# Reflect .github/workflows/linux-arm64.yml and tools/odin3-bundle.py.
BASE = {
    "aurora": "elf",
    "libexec/aurora-html-helper": "elf",
    "libexec/odin3-planes": "elf",
    "libaurora_htmlsurface.so": "so",
    "libVkLayer_aurora_overlay.so": "so",
    "aurora-html-helper": "shell",
    "launch-aurora": "shell",
    "start-aurora-wayland": "shell",
    "start-aurora-sway": "shell",
    "libexec/odin3-fex-wayland.json": "data",
    "libexec/odin3-shell-graphics": "data",
    "libexec/decky/start-host": "shell",
    "libexec/decky/bridge.py": "data",
    "libexec/decky/host.js": "data",
    "libexec/decky/NOTICE": "data",
    "icon.png": "data",
    "README.md": "data",
    "LICENSE": "data",
    "PINYIN-NOTICE.txt": "data",
}
SWAY = {
    "libexec/sway/sway": "elf",
    "libexec/sway/swaymsg": "elf",
    "libexec/sway/LICENSE": "data",
    "libexec/sway/build-info": "data",
}
LAB = {
    "libexec/sway-rotation/sway": "elf",
    "libexec/sway-rotation/swaymsg": "elf",
    "libexec/sway-rotation/libwlroots-0.20.so": "so",
    "libexec/sway-rotation/SWAY-LICENSE": "data",
    "libexec/sway-rotation/WLROOTS-LICENSE": "data",
}
LIB = "webkit/usr/lib64/"
PROCESSES = "webkit/usr/libexec/webkit2gtk-4.1/"
INJECT = LIB + "webkit2gtk-4.1/injected-bundle/"
# These optional Fedora files were checked against the pinned 950ada7 bundle.
# Do not extend this to arbitrary typelib files or Source.* licence paths.
WEBKIT_METADATA = {
    "webkit/usr/lib64/girepository-1.0/JavaScriptCore-4.1.typelib":
        "465714dbe5e8286d4ce61c2bbc384751eee5fbbeaef3a91e81e581c2eb7e7512",
    "webkit/usr/lib64/girepository-1.0/WebKit2-4.1.typelib":
        "6c23f29e6871796bfa9f20e3905ab1bf568e653dab8ea4262e531e33c5d9c855",
    "webkit/usr/lib64/girepository-1.0/WebKit2WebExtension-4.1.typelib":
        "a3d34271f001fc86385e675b4e35f0f5f3de0d4dead5bd72cc253f7676527eba",
    "webkit/usr/share/licenses/javascriptcoregtk4.1/Source.JavaScriptCore.COPYING.LIB":
        "5094ecb9c9dcd0eadc34f3c11511d9b5535063032bc150164ecd1a5d5a445547",
    "webkit/usr/share/licenses/webkit2gtk4.1/Source.ThirdParty.ANGLE.LICENSE":
        "bf4da21bd20bcfb5b60b7ecc67fa864a79be049e21d6178076887f178dd6c71a",
    "webkit/usr/share/licenses/webkit2gtk4.1/Source.ThirdParty.ANGLE.src.third_party.libXNVCtrl.LICENSE":
        "31346421254a3e6e12687cf17f19f6357ee73a617fa7b3d3ccefdcbabe49bdd3",
    "webkit/usr/share/licenses/webkit2gtk4.1/Source.WTF.icu.LICENSE":
        "de596f6e3482bab99d2425af16add38f959ebc17a5883c6302970355853b6539",
    "webkit/usr/share/licenses/webkit2gtk4.1/Source.WTF.wtf.dtoa.COPYING":
        "4af93c12062c58058378de2397dc1c92bbff9ddfb1d583a01c84127557ce97ca",
    "webkit/usr/share/licenses/webkit2gtk4.1/Source.WTF.wtf.dtoa.LICENSE":
        "4af93c12062c58058378de2397dc1c92bbff9ddfb1d583a01c84127557ce97ca",
    "webkit/usr/share/licenses/webkit2gtk4.1/Source.WebCore.LICENSE-APPLE":
        "0b5d3a7cc325942567373b0ecd757d07c132e0ebd7c97bfc63f7e1a76094edb4",
    "webkit/usr/share/licenses/webkit2gtk4.1/Source.WebCore.LICENSE-LGPL-2":
        "7555fa34bc131a75ca56d65c40cc1ea8f9515d23e353d4c15d58573a042f7805",
    "webkit/usr/share/licenses/webkit2gtk4.1/Source.WebCore.LICENSE-LGPL-2.1":
        "f2b3bd09663381deb99721109d22b47af1213bb43007a8b56a06c6375c8050ce",
    "webkit/usr/share/licenses/webkit2gtk4.1/Source.WebInspectorUI.UserInterface.External.CodeMirror.LICENSE":
        "168a4becc968f5001e2ee2e0291b6e4daabafc1894a11ade1e11d56e96096e07",
    "webkit/usr/share/licenses/webkit2gtk4.1/Source.WebInspectorUI.UserInterface.External.Esprima.LICENSE":
        "94bcb9959136723aa4fb36e1a6c4d5c662a2369978cfae344dabfb83ae619e79",
    "webkit/usr/share/licenses/webkit2gtk4.1/Source.WebInspectorUI.UserInterface.External.three.js.LICENSE":
        "551f06ddc3dc36b56610aa23db680826ba9d9a02e8f89f7bec05d7fa27401a2b",
}
WEB = {
    PROCESSES + "WebKitWebProcess": "elf",
    PROCESSES + "WebKitNetworkProcess": "elf",
    LIB + "libwebkit2gtk-4.1.so.0": "so",
    LIB + "libjavascriptcoregtk-4.1.so.0": "so",
}


class CheckError(ValueError):
    """Only fixed identifiers and non-sensitive numeric context reach stdout."""

    def __init__(self, code, **details):
        self.code = code
        self.details = details
        super().__init__(code)


def require(condition, code):
    if not condition:
        raise CheckError(code)


def check_elf(m, shared, machine=183):
    """Check a normal Linux ELF64 header, not loader or dependency health."""
    h = m.head
    require(len(h) >= 64 and h[:7] == b"\x7fELF\x02\x01\x01", "bad-elf")
    kind, cpu, version = struct.unpack_from("<HHI", h, 16)
    require(cpu == machine and version == 1 and kind in ((3,) if shared else (2, 3)),
            "wrong-elf-target")
    table = struct.unpack_from("<Q", h, 32)[0]
    size, stride, count = struct.unpack_from("<HHH", h, 52)
    require(size == 64 and stride == 56 and table >= size and 0 < count < 65535
            and table + stride * count <= m.size, "bad-elf-table")


def check_linux_guest(m, machine):
    """Check a Linux guest steamclient.so ELF64 ET_DYN header."""
    require(m.kind == "file" and 64 <= m.size <= 128 * 1024 * 1024, "empty-or-wrong-type")
    require(m.mode in (0o644, 0o755), "wrong-mode")
    check_elf(m, shared=True, machine=machine)


def check_regular(m, role):
    require(m.kind == "file" and m.size > 0, "empty-or-wrong-type")
    modes = {"data": (0o644,), "shell": (0o755,), "elf": (0o755,), "so": (0o644, 0o755)}
    require(m.mode in modes[role], "wrong-mode")
    if role in ("elf", "so"):
        check_elf(m, role == "so")
    elif role == "shell":
        require(m.head.startswith(b"#!/bin/sh\n"), "wrong-launcher")


def check_webkit(files, members):
    """Conservative private Fedora layout. Do not follow links on disk."""
    require(set(WEB) <= files.keys(), "webkit-incomplete")
    injected = False
    for path, m in files.items():
        if not path.startswith("webkit/"):
            continue
        # The general license pattern would otherwise admit e.g. LICENSE.dll.
        require(not any(part.casefold().endswith(".dll") for part in path.split("/"))
                and not path.rsplit("/", 1)[-1].casefold().startswith("libsteam"),
                "unexpected-webkit-file")
        if m.kind == "symlink":
            require(path.startswith(LIB) and m.mode in (0o644, 0o755) and
                    re.fullmatch(re.escape("Aurora/" + path) + r"(?:\.[0-9]+)+", m.target),
                    "webkit-link")
            m = members[m.target]  # guard already checks a direct file target
        if path.startswith(PROCESSES) and path[len(PROCESSES):] in (
            "WebKitWebProcess", "WebKitNetworkProcess", "WebKitGPUProcess"
        ):
            check_regular(m, "elf")
        elif path.startswith(LIB) and re.fullmatch(
            r"(?:webkit2gtk-4\.1/injected-bundle/)?lib[A-Za-z0-9.+_-]+\.so(?:\.[0-9]+)*",
            path[len(LIB):]
        ):
            check_regular(m, "so")
            injected |= path.startswith(INJECT)
        elif path in WEBKIT_METADATA:
            check_regular(m, "data")
            require(m.sha256 == WEBKIT_METADATA[path], "webkit-metadata-mismatch")
        elif re.fullmatch(
            r"webkit/usr/share/(?:licenses/[A-Za-z0-9.+_-]+/(?:LICENSE|COPYING|NOTICE)[A-Za-z0-9._-]*"
            r"|locale/[A-Za-z0-9_@.-]+/LC_MESSAGES/(?:WebKitGTK|webkit2gtk)[A-Za-z0-9.-]*\.mo)",
            path
        ):
            check_regular(m, "data")
        else:
            raise CheckError("unexpected-webkit-file")
    require(injected, "webkit-incomplete")


def check_guest(m, bits):
    """Match the packer's bounded static checks, never load the library."""
    head = m.head
    require(64 <= len(head) <= 65536 and m.size <= 128 * 1024 * 1024
            and head.startswith(b"MZ"), "guest-header")
    offset, = struct.unpack_from("<I", head, 60)
    require(64 <= offset <= len(head) - 26 and head[offset:offset+4] == b"PE\0\0",
            "guest-header")
    machine, count, size, flags, magic = struct.unpack_from("<HH12xHHH", head, offset + 4)
    cpu, kind, minimum = (0x14c, 0x10b, 96) if bits == 32 else (0x8664, 0x20b, 112)
    require((machine, magic) == (cpu, kind) and flags & 0x2002 == 0x2002,
            "guest-type-or-bitness")
    require(1 <= count <= 96 and size >= minimum and offset + 24 + size + 40 * count <= m.size,
            "guest-section-table")


def layout(archive, *, guest_pins=None, archive_pin=None, allow_ci_guests=False):
    members = archive.members
    roots = {name.partition("/")[0] for name in members}
    require(roots in ({CI}, {PRIVATE}), "unexpected-root")
    root = next(iter(roots))
    private = root == PRIVATE
    files, directories = {}, set()
    for name, m in members.items():
        path = name.partition("/")[2]
        if private:
            require((m.uid, m.gid, m.mtime, m.uname, m.gname) == (0, 0, 0, "", ""),
                    "noncanonical-private-metadata")
        if m.kind == "dir":
            require(m.mode == 0o755, "wrong-directory-mode")
            directories.add(path)
        else:
            files[path] = m

    expected = BASE.copy()
    ci_guest_pair = False
    if guest_pins is not None:
        require(not allow_ci_guests, "conflicting-guest-options")
        require(private, "guest-private-only")
        require(archive_pin is not None and archive_pin == archive.sha256, "guest-bundle-pin-required")
        expected.update(dict.fromkeys(GUESTS, "data"))
    elif allow_ci_guests and any(name in files for name in GUESTS):
        require(all(name in files for name in GUESTS), "missing-component")
        expected.update(dict.fromkeys(GUESTS, "data"))
        ci_guest_pair = True
    linux_guest_pair = False
    if any(name in files for name in LINUX_GUESTS):
        require(all(name in files for name in LINUX_GUESTS), "missing-component")
        linux_guest_pair = True
    # Older verified archives only shipped the English README.
    if "README.zh-CN.md" in files:
        expected["README.zh-CN.md"] = "data"
    if VOICE_NOTICE in files:
        expected[VOICE_NOTICE] = "data"
    lab = private and "libexec/sway-rotation" in directories
    if private:
        expected.update(SWAY)
        if lab:
            expected.update(LAB)
    require(set(expected) <= files.keys(), "missing-component")
    require(all(path in expected or (linux_guest_pair and path in LINUX_GUESTS)
                or (private and path.startswith("webkit/"))
                for path in files), "unexpected-component")
    # The scanner verifies all explicit parents. Reject extra empty profile dirs too.
    parents = {""}
    for path in files:
        while "/" in path:
            path = path.rsplit("/", 1)[0]
            parents.add(path)
    # odin3-bundle.py skips RPM .build-id entries, leaving just their
    # normalized empty parent on 950ada7. Never allow files under it.
    rpm_parent = "webkit/usr/lib"
    if private and rpm_parent in directories:
        require(rpm_parent not in parents, "unexpected-directory")
        parents.add(rpm_parent)
    require(parents == directories, "unexpected-directory")
    for path, role in expected.items():
        check_regular(files[path], role)
    if guest_pins is not None:
        # The host pin is for Aurora/aurora itself. No JSON file, library
        # or other data from the package can supply its own expected pins.
        require(tuple(files[n].sha256 for n in ("aurora", *GUESTS)) == guest_pins,
                "guest-pin-mismatch")
        for name, bits in zip(GUESTS, (32, 64)):
            check_guest(files[name], bits)
    elif ci_guest_pair:
        for name, bits in zip(GUESTS, (32, 64)):
            check_guest(files[name], bits)
        m32, m64 = files[GUESTS[0]], files[GUESTS[1]]
        require(m32.sha256 != m64.sha256, "duplicate-guest-digest")
        require(files["aurora"].sha256 not in (m32.sha256, m64.sha256),
                "guest-matches-host")
    if linux_guest_pair:
        for path, machine in LINUX_GUESTS.items():
            check_linux_guest(files[path], machine)
        arm_so, x64_so = (files[p] for p in LINUX_GUESTS)
        require(arm_so.sha256 != x64_so.sha256, "duplicate-linux-guest-digest")
        require(files["aurora"].sha256 not in (arm_so.sha256, x64_so.sha256),
                "linux-guest-matches-host")
    for path, digest in NOTICES.items():
        require(files[path].sha256 == digest, "notice-mismatch")
    if VOICE_NOTICE in files:
        require(files[VOICE_NOTICE].sha256 == VOICE_NOTICE_SHA256, "voice-notice-mismatch")
    require(files["libexec/decky/NOTICE"].head.startswith(b"react "), "decky-notice")
    require(files["icon.png"].head.startswith(b"\x89PNG\r\n\x1a\n"), "bad-icon")
    if private:
        check_webkit(files, members)

    guest_status = (
        {"guest_pair": "pinned-static-headers"} if guest_pins is not None
        else {"guest_pair": "ci-standalone-static-headers"} if ci_guest_pair
        else {}
    )
    linux_guest_status = (
        {"linux_guest_pair": "elf64-static-headers"} if linux_guest_pair else {}
    )
    return {
        "profile": "odin3-private" if private else "github-linux-arm64",
        "primary_elf_headers": sum(role in ("elf", "so") for role in expected.values()),
        "rotation_lab": lab,
        "web_runtime": "private-4.1-layout" if private else "external-4.1-or-4.0-required",
        "decky_webkit6": "external-unverified",
        "runtime": "unverified",
        **guest_status,
        **linux_guest_status,
    }


def budget(archive, free):
    """Estimate a second copy on the sandbox volume without crediting removal."""
    block = 4096
    allocated = sum((m.size + block - 1) // block * block
                    for m in archive.members.values() if m.kind == "file")
    overhead = block * len(archive.members) + 16 * 1024 * 1024
    details = {"estimated_extra_bytes": allocated + overhead, "available_bytes": free}
    if free < allocated + overhead:
        raise CheckError("not-enough-space", **details)
    return details
