#!/usr/bin/bash
# Only used in the disposable, pinned ARM64 Fedora container. No host mounts.
set -euo pipefail
test "$(uname -m)" = aarch64
test -f /run/.containerenv || test -f /.dockerenv
test "$(rpm -E %fedora)" = 44
dnf install -y --setopt=install_weak_deps=false --setopt=tsflags=nodocs \
    --setopt=max_parallel_downloads=10 --setopt=timeout=20 --setopt=retries=4 \
    kernel-core bubblewrap cpio dbus-daemon dbus-tools findutils gtk4 \
    google-noto-sans-cjk-vf-fonts python3-gobject-base util-linux \
    webkitgtk6.0 xdg-dbus-proxy
for binary in bwrap dbus-daemon dbus-run-session dbus-uuidgen gtk4-broadwayd \
    python3 setpriv xdg-dbus-proxy; do
    test -x "/usr/bin/$binary" || { echo "Missing Fedora runtime tool $binary"; exit 2; }
done
rpm -q kernel-core gtk4 webkitgtk6.0 bubblewrap python3-gobject-base
for ns in Gtk-4.0 WebKit-6.0 JavaScriptCore-6.0; do
    if test -r "/usr/lib64/girepository-1.0/$ns.typelib"; then
        echo "Available: $ns"
    else
        echo "Missing: $ns"
    fi
done
# Checking only gi.require_version misses dependencies of WebKit itself.
# Resolve missing type libraries from Fedora during image assembly, before
# booting the disconnected guest. Never consult the host's Python or profiles.
probe_gi() {
    setpriv --reuid 12121 --regid 12121 --clear-groups \
        env -i PATH=/usr/bin:/bin HOME=/tmp LANG=C GTK_A11Y=none \
        /usr/bin/python3 -I -B - <<'PY'
import gi
import re
import sys
try:
    gi.require_version("Gtk", "4.0")
    gi.require_version("WebKit", "6.0")
    from gi.repository import GLib, Gtk, WebKit
    assert Gtk.Window and WebKit.NetworkSession and WebKit.WebView
except (ImportError, ValueError) as exc:
    reason = str(exc)
    missing = re.search(r"typelib file for namespace [^\w]([A-Za-z][A-Za-z0-9_]{0,48})[^\w], "
                        r"version [^\w]([0-9]{1,2}[.][0-9]{1,2})[^\w] not found", reason, re.I)
    if missing:
        print(f"/usr/lib64/girepository-1.0/{missing[1]}-{missing[2]}.typelib")
    elif "cairo" in reason.lower():
        print("python3-gobject")
    else:
        print("Unresolved GI import:", type(exc).__name__,
              [s for s in ("library", "typelib", "not found", "symbol", "WebKit", "Gtk", "Soup",
                           "cairo", "Gst", "namespace", "version") if s in reason], file=sys.stderr)
        raise SystemExit(2)
PY
}
for attempt in 1 2 3 4 5; do
    dep="$(probe_gi)"
    if [[ -z "$dep" ]]; then break; fi
    [[ "$dep" =~ ^/usr/lib64/girepository-1\.0/[a-zA-Z][a-zA-Z0-9_]*-[0-9]+\.[0-9]+\.typelib$ ||
       "$dep" == python3-gobject ]]
    echo "Required GI dependency: $dep"
    dnf install -y --setopt=install_weak_deps=false --setopt=tsflags=nodocs "$dep"
    rpm -q --whatprovides "$dep"
done
if [[ -n "$dep" ]]; then
    dep="$(probe_gi)"
    test -z "$dep"
fi
echo 'GTK and WebKit imported together'
mkdir /vm
mapfile -t kernels < <(rpm -ql kernel-core | grep '/vmlinuz$')
test "${#kernels[@]}" -eq 1
cp "${kernels[0]}" /vm/kernel
cd /
# No container state, package cache, networking configuration or modules.
# All devices in the VM come from its own kernel. The payload is appended
# in a second newc archive by the unprivileged workflow.
{
    printf '%s\0' dev proc sys run var tmp home opt root
    find bin lib lib64 sbin etc usr \
        \( -path usr/lib/modules -o -path usr/lib/firmware -o -path usr/lib/sysimage \
        -o -path etc/resolv.conf -o -path etc/hosts -o -path etc/hostname \
        -o -path etc/machine-id -o -path etc/shadow -o -path etc/gshadow \) -prune -o -print0
} | cpio --null --quiet -o -H newc > /vm/root.cpio
du -h /vm/*
