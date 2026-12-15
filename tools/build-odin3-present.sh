#!/bin/sh
# Fedora: gcc pkgconf-pkg-config wayland-devel wayland-protocols-devel
#         libglvnd-devel (or providers of pkgconfig(egl) and pkgconfig(glesv2)).
# Usage: sh tools/build-odin3-present.sh [output-binary]
set -eu
if [ "$#" -gt 1 ]; then
    echo "usage: $0 [output-binary]" >&2
    exit 2
fi
src=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
out=${1:-./odin3-present}
protocols=$(pkg-config --variable=pkgdatadir wayland-protocols)
modules="wayland-client wayland-egl egl glesv2"
pkg-config --print-errors --exists $modules
tmp=$(mktemp -d)
trap 'rm -f -- "$tmp"/xdg-shell-* "$tmp"/presentation-time-* "$tmp"/text-input-*; rmdir -- "$tmp"' EXIT
trap 'exit 1' HUP INT TERM
for name in xdg-shell presentation-time; do
    xml="$protocols/stable/$name/$name.xml"
    wayland-scanner client-header "$xml" "$tmp/$name-client.h"
    wayland-scanner private-code "$xml" "$tmp/$name-protocol.c"
done
xml="$protocols/unstable/text-input/text-input-unstable-v3.xml"
wayland-scanner client-header "$xml" "$tmp/text-input-client.h"
wayland-scanner private-code "$xml" "$tmp/text-input-protocol.c"
# pkg-config emits compiler and linker arguments, not a single pathname.
# shellcheck disable=SC2046
"${CC:-cc}" -std=c11 -O2 -Wall -Wextra -Werror -I"$tmp" \
    $(pkg-config --cflags $modules) "$src/odin3-present.c" \
    "$tmp/xdg-shell-protocol.c" "$tmp/presentation-time-protocol.c" "$tmp/text-input-protocol.c" \
    -o "$out" $(pkg-config --libs $modules)
