#!/bin/sh
# Fedora: gcc pkgconf-pkg-config wayland-devel wayland-protocols-devel
# Usage: sh tools/build-odin3-hdr-probe.sh [output-binary]
set -eu
if [ "$#" -gt 1 ]; then
    echo "usage: $0 [output-binary]" >&2
    exit 2
fi
src=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
out=${1:-./odin3-hdr-probe}
pkg-config --print-errors --exists 'wayland-client >= 1.20' wayland-protocols
protocols=$(pkg-config --variable=pkgdatadir wayland-protocols)
xml="$protocols/staging/color-management/color-management-v1.xml"
if [ ! -r "$xml" ]; then
    echo "Missing color management protocol: $xml" >&2
    exit 1
fi
tmp=$(mktemp -d)
trap 'rm -f -- "$tmp/color-management-client.h" "$tmp/color-management-protocol.c"; rmdir -- "$tmp"' EXIT
trap 'exit 1' HUP INT TERM
scanner=${WAYLAND_SCANNER:-wayland-scanner}
"$scanner" client-header "$xml" "$tmp/color-management-client.h"
"$scanner" private-code "$xml" "$tmp/color-management-protocol.c"
# pkg-config emits separate compiler and linker arguments.
# shellcheck disable=SC2046
"${CC:-cc}" -std=c11 -O2 -Wall -Wextra -Werror -I"$tmp" \
    $(pkg-config --cflags wayland-client) "$src/odin3-hdr-probe.c" \
    "$tmp/color-management-protocol.c" -o "$out" $(pkg-config --libs wayland-client)
