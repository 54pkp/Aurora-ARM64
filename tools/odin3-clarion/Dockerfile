# syntax=docker/dockerfile:1
FROM registry.fedoraproject.org/fedora@sha256:348d4f7da78e2e32ab65e74de059745e9ddbaf853ee557bf47dd4c4d5f9f9fdb AS dependencies
RUN test "$(uname -m)" = aarch64 && test "$(rpm -E %fedora)" = 44 && \
    dnf install -y --setopt=install_weak_deps=false --setopt=tsflags=nodocs \
      --setopt=max_parallel_downloads=10 --setopt=retries=4 --setopt=timeout=25 \
      rust cargo gcc gcc-c++ clang clang-devel lld binutils git-core pkgconf-pkg-config \
      make tar gzip patch wayland-devel libxkbcommon-devel libinput-devel libseat-devel \
      systemd-devel mesa-libgbm-devel mesa-libEGL-devel libglvnd-devel dbus-devel \
      pipewire-devel cairo-gobject-devel pango-devel libdisplay-info-devel \
      mesa-dri-drivers mesa-vulkan-drivers libglvnd-gles vulkan-loader \
      python3 python3-pillow dbus-daemon dbus-tools wayland-utils sway \
      google-noto-sans-cjk-vf-fonts fontconfig libxdo libxkbcommon-x11 \
      libXi libXcursor libXrandr gtk3 openssl-libs shadow-utils && \
    dnf clean all && fc-cache -f && rustc -V && cargo -V
# Run a private copy with no file capabilities or special mode bits. The
# outer pixman display needs no scheduling, display or input privileges.
RUN rpm -q --filecaps sway && install -m 0755 -D /usr/bin/sway /ci/sway && \
    python3 -I -B -c 'import os; from pathlib import Path; assert "security.capability" not in os.listxattr("/ci/sway"); assert Path("/ci/sway").read_bytes() == Path("/usr/bin/sway").read_bytes()'
RUN groupadd -g 12121 fixture && useradd -u 12121 -g 12121 -d /work -M -s /bin/false fixture \
    && mkdir /work /evidence && chown 12121:12121 /work /evidence
USER 12121:12121
ENV HOME=/work CARGO_HOME=/work/cargo CARGO_NET_RETRY=5 CARGO_HTTP_TIMEOUT=90
WORKDIR /work/source
COPY --chown=12121:12121 ./source.tar.gz /work/source.tar.gz
RUN cd /work && mkdir unpacked && tar xzf source.tar.gz --strip-components=1 -C unpacked && \
    cd unpacked && cargo fetch --locked --target aarch64-unknown-linux-gnu

# No network while executing build scripts, third-party binaries or tests.
FROM dependencies AS build
WORKDIR /work/unpacked
ENV CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=3 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
ARG PANEL_LAB=false
COPY ./abi.patch ./winit-beta3.patch ./panel-orientation.patch ./panel-edges.patch ./scanout-audit.patch ./present-audit.patch /ci/
RUN --network=none patch --batch --fuzz=0 -p1 < /ci/abi.patch && \
    patch --batch --fuzz=0 -p1 < /ci/winit-beta3.patch
RUN --network=none set -eu; case "$PANEL_LAB" in \
    true) for name in panel-orientation panel-edges scanout-audit present-audit; do \
      patch --batch --fuzz=0 -p1 < "/ci/$name.patch"; \
    done ;; \
    false) : ;; *) exit 1 ;; esac
# The lab binary and the filtered Rust tests must exercise the same feature.
# Runtime diagnostics remain opt-in. Winit has no physical KMS flip evidence.
RUN --network=none set -eu; if [ "$PANEL_LAB" = true ]; then \
      cargo build --frozen -p clarion --bin clarion --features odin-present-audit; \
    else \
      cargo build --frozen -p clarion --bin clarion; \
    fi; \
    readelf -h target/debug/clarion | grep -E 'Machine: +AArch64$' && \
    sha256sum target/debug/clarion
RUN --network=none cargo test --frozen -p clarion-core -p clarion-timing --lib --no-fail-fast

RUN --network=none set -eu; if [ "$PANEL_LAB" = true ]; then \
      cargo test --frozen -p clarion --lib --features odin-present-audit -- --exact \
        utils::tests::panel_relative_transform_round_trips_effective_orientation \
        utils::tests::panel_relative_transform_preserves_landscape_on_quarter_turned_panel \
        input::odin_panel_edge_tests::rotated_panel_corners_stay_in_the_mapped_output \
        input::odin_panel_edge_tests::interior_and_offscreen_coordinates_are_not_clamped \
        > /work/panel-tests 2>&1 || { tail -150 /work/panel-tests; exit 1; }; \
      tail -15 /work/panel-tests; \
      grep -F 'test result: ok. 4 passed; 0 failed; 0 ignored;' /work/panel-tests; \
      cargo test --frozen -p clarion --lib --features odin-present-audit -- --exact \
        backend::tty::odin_present::tests::clock_and_generation_are_mandatory \
        backend::tty::odin_present::tests::rejects_duplicates_and_reordering_but_allows_drm_wrap \
        backend::tty::odin_present::tests::geometry_is_not_a_buffer_owner \
        > /work/present-tests 2>&1 || { tail -150 /work/present-tests; exit 1; }; \
      tail -15 /work/present-tests; \
      grep -F 'test result: ok. 3 passed; 0 failed; 0 ignored;' /work/present-tests; \
    fi

FROM dependencies AS test
COPY --from=build /work/unpacked/target/debug/clarion /app/clarion
COPY ./fixture.kdl /ci/fixture.kdl
WORKDIR /app
RUN --network=none /app/clarion --version && /app/clarion validate -c /ci/fixture.kdl
COPY ./Aurora-Linux-aarch64 /app/Aurora-Linux-aarch64
COPY ./check.py ./fixture.py ./test_fixture.py /ci/
ENV HOME=/tmp/home
