"""Protocol replays only. No processes, input, network, or real displays."""
import contextlib
from pathlib import Path, PurePosixPath
import runpy
import stat
from types import SimpleNamespace
import unittest
from unittest.mock import patch

F = runpy.run_path(str(Path(__file__).with_name("focus_fixture.py")))
Game, words, vector, string = (F[k] for k in ("Game", "words", "vector", "string"))


def packet(obj, op, data=b""):
    return words(obj, ((8 + len(data)) << 16) | op) + data


def configure(active, serial, *, full=True):
    flags = ([2] if full else []) + ([4] if active else [])
    return (packet(10, 0, words(0, 0, len(flags)*4, *flags)) +
            packet(9, 0, words(serial)))


class Replay:
    """Synthetic peer that checks ID allocation, version and request order."""
    def __init__(self, case="", chunk=65536):
        self.inbox = b""
        self.ack = []
        self.commands = []
        self.tail = b"old"
        self.chunk, self.case = chunk, case
        self.pending = None
        self.initial = True
        self.new = 2
        self.fds = 0
        self.shown = 0
        self.buffers = []
        self.mapped = False
        self.pongs = 0
        self.destroyed = []

    def alloc(self, n):
        assert n == self.new, "gapped object ID"
        self.new += 1

    def sendmsg(self, parts, ancillary):
        assert len(parts) == len(ancillary) == 1 and list(ancillary[0][2]) == [55]
        self.fds += 1
        self.sendall(parts[0])
        return len(parts[0])

    def sendall(self, buf):
        obj, header = vector(buf[:8])
        op, data = header & 0xffff, buf[8:]
        assert header >> 16 == len(buf)
        args = vector(data)
        if obj == 1 and op == 1:
            self.alloc(args[0])
            for i, name in enumerate([b"xdg_wm_base", b"wl_shm", b"unused", b"wp_presentation", b"wl_compositor"]):
                self.inbox += packet(2, 0, words(i+50) + string(name) + words(3))
        elif obj == 1 and op == 0:
            self.alloc(args[0])
            self.inbox += packet(args[0], 0, words(100)) + packet(1, 1, words(args[0]))
        elif obj == 2 and op == 0:
            self.alloc(args[-1])
            assert args[-2] == 1
            assert data[4:-8] == string(F["GLOBALS"][args[-1] - 4])
            if args[-1] == 5:
                self.inbox += packet(5, 0, words(1))
            if args[-1] == 7:
                self.inbox += packet(7, 0, words(1))
        elif (obj, op) in {(4, 0), (6, 2), (9, 1), (5, 0), (11, 0)}:
            self.alloc(args[0])
        elif obj == 10 and op == 11:
            assert args == (0,)
        elif obj == 8 and op == 6:
            if self.initial:
                self.initial = False
                self.inbox += configure(self.case == "preactive", 9, full=False)
            elif not self.mapped:
                assert not self.pending and self.buffers == [12]
                self.mapped = True
                self.inbox += configure(True, 10, full=self.case != "windowed")
            elif self.pending:
                self.shown += 1
                if self.case == "discarded":
                    self.inbox += packet(self.pending, 2)
                else:
                    stamp, ns = self.shown + 1, 1
                    if self.shown == 2:
                        if self.case == "repeated":
                            stamp = 2
                        elif self.case == "before_return":
                            stamp, ns = 2, 2  # increasing, but before the second commit
                        elif self.case == "future":
                            stamp = 4
                    self.inbox += packet(self.pending, 1, words(0, stamp, ns, 8333333, 0, 0, 1))
                self.pending = None
        elif obj == 7 and op == 1:
            assert args[0] == 8 and not self.pending
            self.pending = args[1]
            self.alloc(args[1])
        elif obj == 9 and op == 4:
            self.ack.append(args[0])
        elif obj == 6 and op == 3:
            self.pongs += 1
        elif obj == 8 and op in (1, 2):
            if op == 1:
                assert args == (12+len(self.buffers), 0, 0)
                self.buffers.append(args[0])
        elif obj == 11 and op == 1:
            pass
        else:
            assert op == 0 and not data
            self.destroyed.append(obj)

    def send(self, command):
        self.commands.append(command)
        closing = len(self.commands) == 2
        assert command == b"guide" and len(self.commands) <= 2
        self.inbox += packet(6, 0, words(5))
        active = closing if self.case != "never_deactivated" else True
        self.inbox += configure(active, 12 if closing else 11)
        if self.case == "interruption" and not closing:
            self.inbox += configure(True, 555) + configure(False, 556)
        if self.case != "stale":
            self.tail += b"closed" if closing else b"guide"
        return len(command)

    def recv(self, n):
        part, self.inbox = self.inbox[:self.chunk], self.inbox[self.chunk:]
        return part


def replay(case="", chunk=65536, size=(1920, 1080), info=None, progress=None):
    peer = Replay(case, chunk)
    now = iter(range(50000))
    fake_fd = SimpleNamespace(fileno=lambda: 5)
    fake_os = SimpleNamespace(
        memfd_create=lambda *a: 55, MFD_CLOEXEC=1, MFD_ALLOW_SEALING=2, ftruncate=lambda *a: None,
        fstat=lambda _: SimpleNamespace(st_size=len(peer.tail)), close=lambda _: None,
        pread=lambda fd, n, start: peer.tail[start:start+n])
    fake_fcntl = SimpleNamespace(fcntl=lambda *a: None, F_ADD_SEALS=1, F_SEAL_SHRINK=2, F_SEAL_GROW=4)
    fake_time = SimpleNamespace(CLOCK_MONOTONIC=1, monotonic_ns=lambda: (peer.shown + 1)*10**9 + 123,
                                monotonic=lambda: next(now)/1000)
    fake_select = SimpleNamespace(select=lambda *a: ([peer] if peer.inbox else [], [], []))
    fake_socket = SimpleNamespace(SOL_SOCKET=1, SCM_RIGHTS=1)
    state = Game(peer, size)
    with contextlib.ExitStack() as stack:
        stack.enter_context(patch.dict("sys.modules", {"fcntl": fake_fcntl}))
        stack.enter_context(patch.dict(Game.send.__globals__, os=fake_os, time=fake_time,
                                      select=fake_select, socket=fake_socket))
        answer = F["journey"](state, peer, {} if info is None else info, fake_fd,
            lambda raw, label, since, *, until: since == until == 2_000_000_123 and raw == label.encode(),
            lambda: case != "exited", 2, progress)
    return peer, answer


class Test(unittest.TestCase):
    def test_both_outputs_and_fragmented_packets(self):
        for size in [(1280, 720), (1920, 1080)]:
            for split in (1, 7, 13, 65536):
                peer, answer = replay(chunk=split, size=size)
                self.assertEqual(answer, dict(initial=False, mapped=True, menu=False, returned=True, presented=2))
                self.assertEqual(peer.ack, [9, 10, 11, 12])
                self.assertEqual(peer.commands, [b"guide", b"guide"])
                self.assertEqual((peer.fds, peer.shown, peer.pongs), (1, 2, 2))
                self.assertEqual(peer.buffers, [12, 13, 14])
                self.assertEqual(peer.destroyed, [10, 9, 8, 12, 13, 14, 6, 7])

    def test_no_inferred_activation_or_missing_presentation(self):
        for case in ("preactive", "windowed", "discarded", "repeated", "never_deactivated",
                     "interruption", "stale", "exited"):
            with self.subTest(case=case), self.assertRaises(RuntimeError):
                replay(case)

    def test_return_requires_a_fresh_presentation(self):
        self.assertTrue(replay()[1]["returned"])
        for case in ("before_return", "future"):
            with self.subTest(case=case), self.assertRaises(RuntimeError):
                replay(case)

    def test_timeout_distinguishes_lost_focus_from_missing_menu_proof(self):
        for case, expected in (("never_deactivated", 2), ("stale", 3)):
            info = {}
            with self.assertRaisesRegex(RuntimeError, "focus transition timed out"):
                replay(case, info=info)
            self.assertEqual(info["stage"], "focus/guide")
            self.assertEqual(info["focus_wait"]["focus_states"], expected)
            self.assertEqual(info["focus_wait"]["focus_frames"], 1)
            self.assertGreaterEqual(info["focus_wait"]["focus_ms"], 2000)

    def test_malformed_or_unrelated_events(self):
        for raw in (b"", words(9, 0), words(1, 9 << 16), packet(10, 1),
                    packet(10, 0, words(1920, 1080, 4)), packet(9, 0, words(41)),
                    packet(10, 0, words(0, 0, 8, 2, 2)), packet(9, 0, b""),
                    packet(21, 1, words(0, 1, 1, 8, 1, 1, 1)),
                    packet(1, 0, b"opaque error"), packet(2, 0, words(1, 1, 1, 1))):
            with self.subTest(length=len(raw)), self.assertRaises(RuntimeError):
                Game(Replay(), (1920, 1080)).feed(raw)

    def test_incomplete_batch_earns_no_observation(self):
        g = Game(Replay(), (1920,1080))
        g.feed(configure(False, 9)[:-1])
        self.assertEqual(g.states, [])
        with self.assertRaises(RuntimeError):
            g.result()

    def test_no_credential_or_activation_interfaces(self):
        self.assertEqual(F["GLOBALS"], (b"wl_compositor", b"wl_shm", b"xdg_wm_base", b"wp_presentation"))
        with self.assertRaises(RuntimeError):
            Game(Replay(), (1920,1080)).result()


class SandboxPath(PurePosixPath):
    """Never consult the host file system or process table in these checks."""
    @classmethod
    def cwd(cls):
        return cls("/app")

    def resolve(self):
        return self

    def exists(self):
        return False

    def lstat(self):
        return SimpleNamespace(st_uid=12121, st_mode=(stat.S_IFDIR|0o700 if self.name == "run" else stat.S_IFSOCK))

    def is_file(self):
        return str(self) == "/.dockerenv"

    def is_char_device(self):
        return str(self) == "/dev/udmabuf"

    def read_bytes(self):
        assert str(self) == "/proc/42/cmdline"
        return b"/app/aurora\0--demo\0--no-local\0--no-auto-login\0--separate\0"

    def read_text(self):
        assert str(self) == "/proc/cmdline"
        return "rdinit=/init"


class Boundary(unittest.TestCase):
    def sandbox(self, kind):
        self.server = SimpleNamespace(pid=43, poll=lambda: None)
        launch = SandboxPath("/app/Aurora-Linux-aarch64/launch-aurora")
        self.app = SimpleNamespace(pid=42, args=[str(launch)], poll=lambda: None)
        self.env = dict(XDG_RUNTIME_DIR="/tmp/run", HOME="/tmp/home", XDG_SESSION_TYPE="wayland",
                        AURORA_WAYLAND_SESSION="probe", AURORA_ISOLATED_PROBE="1", AURORA_MENU_PROBE="1")
        guest = SandboxPath("/opt/aurora/focus_fixture.py")
        sway = SandboxPath("/ci/tools/odin3-wayland-ui/focus_fixture.py")
        if kind == "kwin":
            self.env.update(AURORA_MENU_TCG="1", WAYLAND_DISPLAY="wayland-kwin-test",
                            DBUS_SESSION_BUS_ADDRESS="unix:private")
            self.server.args = ["/usr/bin/kwin_wayland", "--virtual", "--width", "1080",
                                "--height", "1920", "--no-lockscreen", "--no-global-shortcuts",
                                "--no-kactivities", "--socket", "wayland-kwin-test"]
        else:
            self.env.update(WAYLAND_DISPLAY="wayland-0", WLR_BACKENDS="headless",
                            WLR_RENDERER="pixman", WLR_HEADLESS_OUTPUTS="1", WLR_LIBINPUT_NO_DEVICES="1")
            self.server.args = ["/usr/bin/sway", "-c", "/tmp/sway.conf"]
        run = SandboxPath("/tmp/run")
        self.sock = SimpleNamespace(if_nameindex=lambda: [(1, "lo")])
        self.system = SimpleNamespace(getuid=lambda: 12121, geteuid=lambda: 12121, environ={},
                                      uname=lambda: SimpleNamespace(machine="aarch64"))
        return patch.dict(Game.send.__globals__, os=self.system, socket=self.sock, Path=SandboxPath,
                          LAUNCH=launch, RUN=run, PORT=run/"aurora-menu-probe", GUEST=guest,
                          SWAY=sway, __file__=str(guest if kind == "kwin" else sway))

    def test_only_private_signed_out_modes(self):
        for kind in ("kwin", "sway"):
            with self.sandbox(kind):
                validate = lambda env: F["boundary"](env, self.app, self.server, (1920, 1080))
                self.assertEqual(validate(self.env), "/tmp/run/" + self.env["WAYLAND_DISPLAY"])
                for key in ("AURORA_ISOLATED_PROBE", "AURORA_MENU_PROBE", "AURORA_WAYLAND_SESSION",
                            "HOME", "XDG_RUNTIME_DIR", "WAYLAND_SOCKET", "WAYLAND_DEBUG", "DISPLAY",
                            "WAYLAND_DISPLAY", "AURORA_ALLOW_PHYSICAL_PROBE"):
                    with self.subTest(kind=kind, key=key), self.assertRaises(RuntimeError):
                        validate(dict(self.env, **{key: "invalid"}))
                self.server.args.append("--drm")
                with self.assertRaises(RuntimeError):
                    validate(self.env)

    def test_socket_peer_must_match_the_supervised_server_before_any_menu_access(self):
        for pid, uid in ((44,12121), (43,0)):
            with self.sandbox("kwin"):
                peer = SimpleNamespace(settimeout=lambda _: None, connect=lambda _: None,
                                       getsockopt=lambda *_: words(pid,uid,12121))
                self.sock.AF_UNIX, self.sock.SOCK_STREAM, self.sock.SOCK_DGRAM = 1, 2, 3
                self.sock.SO_PEERCRED = self.sock.SOL_SOCKET = 0
                self.sock.socket = lambda *_: contextlib.nullcontext(peer)
                with self.assertRaises(RuntimeError):
                    F["exercise"](self.env, self.app, self.server, {}, None, (1920,1080), None)


if __name__ == "__main__":
    unittest.main()
