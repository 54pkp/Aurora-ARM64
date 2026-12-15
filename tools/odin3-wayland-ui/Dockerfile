FROM ubuntu:24.04
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    sway grim fonts-noto-cjk fontconfig python3 dbus-daemon dbus-bin \
    libgl1-mesa-dri libegl1 libgl1 libgles2 libxkbcommon0 libwayland-client0 libssl3t64 \
    mesa-vulkan-drivers libxdo3 libxkbcommon-x11-0 libxrandr2 libxi6 libxcursor1 \
    libgtk-3-0t64 libayatana-appindicator3-1 \
    && fc-match -f '%{family}' sans:lang=zh-cn | grep -q 'CJK'
RUN groupadd -g 12121 fixture && useradd -u 12121 -g 12121 -d /tmp/home -s /bin/false fixture \
    && mkdir /evidence && chown fixture:fixture /evidence
COPY ./Aurora-Linux-aarch64 /app/Aurora-Linux-aarch64
COPY ./check.py /app/check.py
WORKDIR /app
USER 12121:12121
ENTRYPOINT ["/usr/bin/python3","-I","-B","check.py"]
