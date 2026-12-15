"""One private xdg-shell surface. No input devices, titles, IPC or external commands.

The fixture process owns one direct connection to the optional private Wayland
guest. Keep it separate from the launcher and all five normal menu journeys.
"""
import array
import os
from pathlib import Path
import re
import select
import socket
import stat
import struct
import time

RUN = Path("/tmp/run")
GUEST = Path("/opt/aurora/focus_fixture.py")
SWAY = Path("/ci/tools/odin3-wayland-ui/focus_fixture.py")
PORT = RUN / "aurora-menu-probe"
LAUNCH = Path("/app/Aurora-Linux-aarch64/launch-aurora")
# Bind version 1 only. The four globals are the entire protocol allowlist.
GLOBALS = (b"wl_compositor", b"wl_shm", b"xdg_wm_base", b"wp_presentation")
# Client object IDs are allocated consecutively on this fresh connection.
DISPLAY, REGISTRY, CATALOGUE = 1, 2, 3
COMP, SHM, BASE, PRESENT = 4, 5, 6, 7
SURFACE, SHELL, TOP, POOL = 8, 9, 10, 11
BUFFERS = (12, 13, 14)


def require(condition):
    if not condition:
        raise RuntimeError("focus observation failed")


def boundary(env, app, compositor, size):
    """Only the existing, signed-out virtual fixtures may invoke this test."""
    display = env.get("WAYLAND_DISPLAY", "")
    here = Path(__file__).resolve()
    require(os.getuid() == os.geteuid() == 12121 and os.uname().machine == "aarch64"
            and Path.cwd() == Path("/app") and env.get("HOME") == "/tmp/home"
            and env.get("XDG_RUNTIME_DIR") == str(RUN) and env.get("XDG_SESSION_TYPE") == "wayland"
            and env.get("AURORA_WAYLAND_SESSION") == "probe"
            and env.get("AURORA_MENU_PROBE") == env.get("AURORA_ISOLATED_PROBE") == "1"
            and not any(k in env or k in os.environ for k in
                        ("WAYLAND_DEBUG", "WAYLAND_SOCKET", "DISPLAY", "AURORA_ALLOW_PHYSICAL_PROBE"))
            and not any(Path(p).exists() for p in ("/dev/input", "/dev/dri", "/run/guest-dev/input",
                                                   "/run/dbus/system_bus_socket"))
            and {name for _, name in socket.if_nameindex()} == {"lo"}
            and app.poll() is None and compositor.poll() is None and app.args == [str(LAUNCH)])
    if here == GUEST:
        require(size == (1920, 1080) and display == "wayland-kwin-test"
                and env.get("AURORA_MENU_TCG") == "1"
                and Path("/dev/udmabuf").is_char_device()
                and "rdinit=/init" in Path("/proc/cmdline").read_text().split()
                and env.get("DBUS_SESSION_BUS_ADDRESS", "").startswith("unix:")
                and compositor.args == ["/usr/bin/kwin_wayland", "--virtual", "--width", "1080",
                                        "--height", "1920", "--no-lockscreen", "--no-global-shortcuts",
                                        "--no-kactivities", "--socket", display])
    else:
        require(here == SWAY and Path("/.dockerenv").is_file()
                and size in ((1280, 720), (1920, 1080)) and re.fullmatch(r"wayland-[0-9]+", display)
                and env.get("WLR_BACKENDS") == "headless" and env.get("WLR_RENDERER") == "pixman"
                and env.get("WLR_HEADLESS_OUTPUTS") == env.get("WLR_LIBINPUT_NO_DEVICES") == "1"
                and compositor.args == ["/usr/bin/sway", "-c", "/tmp/sway.conf"])
    rd = RUN.lstat()
    require(stat.S_ISDIR(rd.st_mode) and rd.st_uid == 12121 and rd.st_mode & 0o077 == 0)
    for path in (RUN / display, PORT):
        st = path.lstat()
        require(stat.S_ISSOCK(st.st_mode) and st.st_uid == 12121)
    args = Path(f"/proc/{app.pid}/cmdline").read_bytes().split(b"\0")
    require(all(a in args for a in (b"--demo", b"--no-local", b"--no-auto-login", b"--separate")))
    return str(RUN / display)


def words(*nums):
    return struct.pack(f"={len(nums)}I", *nums)


def vector(data):
    require(len(data) % 4 == 0)
    return struct.unpack(f"={len(data)//4}I", data)


def string(data):
    return words(len(data) + 1) + data + bytes(4 - len(data) % 4)


class Game:
    """Bounded Wayland v1 wire format, dedicated to this memory-only surface."""
    def __init__(self, stream, size):
        self.socket = stream
        self.size = size
        self.input = bytearray()
        self.globals = {}
        self.sync = CATALOGUE
        self.next_id = BUFFERS[-1] + 1
        self.feedback = None
        self.submitted_ns = None
        self.clock = self.xrgb = False
        self.pending = None
        self.states = []
        self.timestamps = []
        self.limit = 1
        self.done = False
        self.count = 0

    def send(self, obj, opcode, payload=b"", fd=None):
        packet = words(obj, (8 + len(payload)) << 16 | opcode) + payload
        if fd is not None:
            # The wl_shm.create_pool descriptor is ancillary, not a uint in the body.
            n = self.socket.sendmsg([packet], [(socket.SOL_SOCKET, socket.SCM_RIGHTS,
                                               array.array("i", [fd]))])
            require(n > 0)
            packet = packet[n:]
        if packet:
            self.socket.sendall(packet)

    def allocate(self):
        self.next_id += 1
        return self.next_id - 1

    def registry(self, opcode, data):
        if opcode == 1:
            require(len(data) == 4 and vector(data)[0] not in self.globals.values())
            return
        require(opcode == 0 and len(data) >= 16)
        number, length = vector(data[:8])
        require(number and 1 < length <= 256 and len(data) == 12 + (length + 3)//4*4
                and data[7 + length] == 0 and vector(data[-4:])[0] > 0)
        name = data[8:7 + length]
        if name in GLOBALS:
            require(name not in self.globals and number not in self.globals.values())
            self.globals[name] = number

    def event(self, obj, op, data):
        self.count += 1
        require(self.count <= 4096)
        if obj == DISPLAY:
            require(op == 1 and len(data) == 4)  # delete_id; never expose display.error text
        elif obj == REGISTRY:
            self.registry(op, data)
        elif obj == self.sync:
            require(op == 0 and len(data) == 4)
            self.sync = None
        elif obj == SHM:
            require(op == 0 and len(data) == 4)
            self.xrgb |= vector(data)[0] == 1
        elif obj == PRESENT:
            require(op == 0 and not self.clock and data == words(time.CLOCK_MONOTONIC))
            self.clock = True
        elif obj == BASE:
            require(op == 0 and len(data) == 4)
            self.send(BASE, 3, data)  # xdg_wm_base.pong
        elif obj == TOP:
            require(op == 0 and len(data) >= 12 and self.pending is None)
            w, h, n, *flags = vector(data)
            require(w in (0, self.size[0]) and h in (0, self.size[1]) and n == len(data)-12
                    and n <= 128 and len(set(flags)) == len(flags))
            self.pending = (4 in flags, 2 in flags)  # activated, fullscreen
        elif obj == SHELL:
            require(op == 0 and len(data) == 4)
            if self.pending is None:
                require(self.states)
            else:
                active, full = self.pending
                self.pending = None
                # Some compositors grant fullscreen only once the buffer maps.
                require(full or not active and len(self.states) <= 1)
                if not self.states or self.states[-1] != active:
                    require(len(self.states) < self.limit and active == (len(self.states) % 2 == 1))
                    self.states.append(active)
            self.send(SHELL, 4, data)  # xdg_surface.ack_configure
        elif obj == self.feedback:
            if op == 0:  # optional sync_output
                require(len(data) == 4)
                return
            require(op == 1 and len(data) == 28 and self.clock)  # reject discarded
            hi, lo, ns, *_ = vector(data)
            stamp = ((hi << 32) | lo)*1_000_000_000 + ns
            require(ns < 1_000_000_000 and stamp > (self.timestamps[-1] if self.timestamps else 0))
            # Both clocks are CLOCK_MONOTONIC. A newer serial or timestamp
            # alone does not prove this frame followed the return to the game.
            require(self.submitted_ns is not None and self.submitted_ns <= stamp <= time.monotonic_ns())
            self.timestamps.append(stamp)
            self.feedback = self.submitted_ns = None
        elif obj in BUFFERS:
            require(op == 0 and not data)
        else:
            # wl_surface.enter/leave cannot occur without binding wl_output.
            require(obj == SURFACE and op in (0, 1) and len(data) == 4)

    def feed(self, chunk):
        require(chunk and len(self.input) + len(chunk) <= 131072)
        self.input.extend(chunk)
        while len(self.input) >= 8:
            obj, header = struct.unpack_from("=II", self.input)
            length = header >> 16
            require(obj and 8 <= length <= 65532 and length % 4 == 0)
            if len(self.input) < length:
                return
            data = bytes(self.input[8:length])
            del self.input[:length]
            self.event(obj, header & 0xffff, data)

    def catalogue(self):
        self.send(DISPLAY, 1, words(REGISTRY))
        self.send(DISPLAY, 0, words(CATALOGUE))

    def prepare(self):
        require(self.sync is None and set(self.globals) == set(GLOBALS))
        for obj, name in enumerate(GLOBALS, COMP):
            self.send(REGISTRY, 0, words(self.globals[name]) + string(name) + words(1, obj))
        self.send(COMP, 0, words(SURFACE))
        self.send(BASE, 2, words(SHELL, SURFACE))
        self.send(SHELL, 1, words(TOP))
        self.send(TOP, 11, words(0))  # request fullscreen for our own surface
        self.send(SURFACE, 6)  # bufferless commit before the initial configure

    def allocate_buffers(self):
        require(self.states == [False] and self.clock and self.xrgb)
        w, h = self.size
        length = w*h*4
        fd = os.memfd_create("xdg-fixture", os.MFD_CLOEXEC | os.MFD_ALLOW_SEALING)
        try:
            import fcntl
            os.ftruncate(fd, length * len(BUFFERS))  # opaque black XRGB8888
            fcntl.fcntl(fd, fcntl.F_ADD_SEALS, fcntl.F_SEAL_SHRINK | fcntl.F_SEAL_GROW)
            self.send(SHM, 0, words(POOL, length * len(BUFFERS)), fd)
        finally:
            os.close(fd)
        for i, buffer in enumerate(BUFFERS):
            self.send(POOL, 0, words(buffer, i * length, w, h, w*4, 1))
        self.send(POOL, 1)

    def show(self):
        require(self.states == [False] and self.limit == 1)
        self.limit = 2
        self.send(SURFACE, 1, words(BUFFERS[0], 0, 0))
        self.send(SURFACE, 2, words(0, 0, *self.size))
        self.send(SURFACE, 6)

    def present(self):
        require(self.feedback is None and len(self.timestamps) < 2)
        self.feedback = self.allocate()
        self.send(SURFACE, 1, words(BUFFERS[1 + len(self.timestamps)], 0, 0))
        self.send(PRESENT, 1, words(SURFACE, self.feedback))
        self.send(SURFACE, 2, words(0, 0, *self.size))
        self.submitted_ns = time.monotonic_ns()
        self.send(SURFACE, 6)

    def barrier(self):
        require(self.sync is None and self.feedback is None)
        self.sync = self.allocate()
        self.send(DISPLAY, 0, words(self.sync))

    def destroy(self):
        require(self.pending is None and self.states == [False, True, False, True]
                and len(self.timestamps) == 2 and self.feedback is None and not self.done)
        for obj in (TOP, SHELL, SURFACE, *BUFFERS, BASE, PRESENT):
            self.send(obj, 0)
        self.done = True
        self.barrier()

    def result(self):
        require(self.done and self.sync is None and self.pending is None and not self.input)
        pre, mapped, menu, returned = self.states
        return dict(initial=pre, mapped=mapped, menu=menu, returned=returned,
                    presented=len(self.timestamps))


def journey(game, pad, info, log, confirmed, live, timeout, progress=None):
    """Bound each stage independently. Service WM pings even while Aurora paints."""
    def wait(stage, condition):
        info["stage"] = "focus/" + stage
        if progress:
            progress(info["stage"])
        start = time.monotonic()
        while True:
            require(live())
            elapsed = time.monotonic() - start
            remaining = timeout - elapsed
            if remaining <= 0:
                # Only fixed aggregate counts. A menu confirmation can be
                # absent even when the independent xdg activation changed.
                info["focus_wait"] = dict(focus_ms=int(elapsed * 1000), focus_states=len(game.states),
                                          focus_frames=len(game.timestamps), focus_partial=int(bool(game.input)),
                                          focus_config=int(game.pending is not None),
                                          focus_feedback=int(game.feedback is not None))
                raise RuntimeError("focus transition timed out")
            if not game.input and game.pending is None and condition():
                # Record only completed waits. Setup, sends and privacy
                # scanning are not presentation or activation latencies.
                info.setdefault("focus_wait_ms", {})[stage] = int((time.monotonic() - start) * 1000)
                return
            if select.select([game.socket], [], [], min(remaining, 0.04))[0]:
                game.feed(game.socket.recv(65536))

    def checkpoint(stage):
        game.barrier()
        wait(stage, lambda: game.sync is None)

    def guide(target, expected):
        # Only the two existing synthetic Guide commands. Confirm a new
        # presentation or both release markers from this command's log tail.
        info["stage"] = "focus/" + target
        cursor = os.fstat(log.fileno()).st_size
        since = time.monotonic_ns()
        require(pad.send(b"guide") == 5)
        game.limit = expected
        wait(target, lambda: len(game.states) == expected and
             confirmed(os.pread(log.fileno(), 2**18 + 1, cursor), target, since, until=time.monotonic_ns()))

    game.catalogue()
    wait("globals", lambda: game.sync is None)
    game.prepare()
    wait("initial", lambda: game.states == [False] and game.clock and game.xrgb)
    game.allocate_buffers()
    checkpoint("premap")
    game.show()
    wait("mapped", lambda: len(game.states) == 2)
    # The compositor may defer display until the client acknowledges the
    # mapped size. Present a distinct buffer with that acknowledgement.
    game.present()
    wait("first", lambda: len(game.timestamps) == 1)
    checkpoint("active")
    guide("guide", 3)
    game.send(SURFACE, 6)
    checkpoint("inactive")
    guide("closed", 4)
    # Prove a new presentation on this same full-screen surface after close.
    game.present()
    wait("returned", lambda: len(game.timestamps) == 2)
    checkpoint("stable")
    game.destroy()
    wait("retired", lambda: game.sync is None)
    return game.result()


def exercise(env, app, compositor, info, log, size, confirmed, *, timeout=18, progress=None):
    """Run after all normal routes and their timing observations are complete."""
    info["stage"] = "focus/boundary"
    if progress:
        progress(info["stage"])
    address = boundary(env, app, compositor, size)
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream, \
            socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as pad:
        stream.settimeout(3)
        pad.settimeout(3)
        stream.connect(address)
        pid, uid, _ = struct.unpack("=iII", stream.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
        require(pid == compositor.pid and uid == 12121)
        pad.connect(str(PORT))
        return journey(Game(stream, size), pad, info, log, confirmed,
                       lambda: app.poll() is None and compositor.poll() is None, timeout, progress)
