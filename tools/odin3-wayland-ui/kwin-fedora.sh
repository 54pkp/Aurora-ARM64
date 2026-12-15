#!/usr/bin/bash
# Image assembly only. QEMU will boot this filesystem without any host mounts.
set -euo pipefail
test "$(uname -m)" = aarch64
test -f /.dockerenv
test "$(rpm -E %fedora)" = 44
install_rpms() {
    dnf install -y --setopt=install_weak_deps=false --setopt=tsflags=nodocs \
        --setopt=max_parallel_downloads=10 --setopt=timeout=20 --setopt=retries=4 "$@"
}
install_rpms kernel-core cpio dbus-daemon dbus-tools kmod \
    findutils util-linux wayland-utils /usr/bin/kwin_wayland libxdo \
    mesa-dri-drivers mesa-libEGL mesa-libGL libglvnd-gles mesa-vulkan-drivers \
    libxkbcommon-x11 gtk3 python3 python3-pillow google-noto-sans-cjk-vf-fonts \
    libXi libXcursor libXrandr openssl-libs fontconfig qt6-qtwayland
for bin in python3 setpriv wayland-info dbus-run-session dbus-uuidgen \
        kwin_wayland modprobe fc-cache; do
    command -v "$bin"
done
rpm -qf /usr/bin/kwin_wayland
rpm -q kernel-core mesa-dri-drivers
# Fedora can put the system font caches in /usr instead of /var.
mkdir -p /var/cache/fontconfig
fc-cache -f
fc-match -f '%{family}' sans:lang=zh-cn | grep -qi 'CJK'
mkdir /vm
mapfile -t kernels < <(rpm -ql kernel-core | grep '/vmlinuz$')
test "${#kernels[@]}" -eq 1
cp "${kernels[0]}" /vm/kernel
kver="$(rpm -q --qf '%{VERSION}-%{RELEASE}.%{ARCH}' kernel-core)"
modules="/usr/lib/modules/$kver"
config="$modules/config"
grep '^CONFIG_UDMABUF=' "$config"
mkdir /vm/modules
if grep -qx 'CONFIG_UDMABUF=m' "$config"; then
    if ! find "$modules" -name 'udmabuf.ko*' | grep -q .; then
        install_rpms kernel-modules-core kernel-modules
    fi
    depmod "$kver"
    modprobe --set-version "$kver" --show-depends udmabuf > /vm/module-list
    while read -r action path rest; do
        if [[ "$action" == builtin ]]; then continue; fi
        test "$action" = insmod
        cp "$path" /vm/modules/
        echo "${path##*/}" >> /vm/modules/load
    done < /vm/module-list
    test -s /vm/modules/load
fi
cd /
# Include only the signed guest dependencies of udmabuf plus font caches.
{
    printf '%s\0' dev proc sys run var tmp home opt root
    find vm/modules var/cache/fontconfig bin lib lib64 sbin etc usr \
        \( -path usr/lib/modules -o -path usr/lib/firmware -o -path usr/lib/sysimage \
        -o -path etc/resolv.conf -o -path etc/hosts -o -path etc/hostname \
        -o -path etc/machine-id -o -path etc/shadow -o -path etc/gshadow \) -prune -o -print0
} | cpio --null --quiet -o -H newc > /vm/root.cpio
du -h /vm/kernel /vm/root.cpio
