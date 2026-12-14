#!/usr/bin/python3
"""Set up the primary Gamescope client on Odin 3. Never run from a game."""
import ctypes as c
import os, sys, signal, subprocess, select, time, shlex
from pathlib import Path

pid = int(sys.argv[1])
process = os.pidfd_open(pid)
target = Path(__file__).resolve().parents[1] / 'aurora'
check = '--check' in sys.argv[2:]
if not check and os.environ.get('AURORA_ODIN_SESSION') != '1':
    sys.exit(0)
display = os.environ.get('DISPLAY', ':0')


def prop(win, key):
    args = ['-id', str(win)] if win else ['-root']
    return subprocess.check_output(['xprop', '-display', display, *args, key],
                                   text=True,
                                   stderr=subprocess.DEVNULL).strip().partition(' = ')[2]


def find_main():
    X = c.CDLL("libX11.so.6")
    D, W, I, B = c.c_void_p, c.c_ulong, c.c_int, c.c_uint
    X.XOpenDisplay.argtypes = [c.c_char_p]
    X.XOpenDisplay.restype = D
    X.XDefaultRootWindow.argtypes = [D]
    X.XDefaultRootWindow.restype = W
    X.XQueryTree.argtypes = [D, W, c.POINTER(W), c.POINTER(W), c.POINTER(c.POINTER(W)), c.POINTER(B)]
    X.XFree.argtypes = [D]
    X.XCloseDisplay.argtypes = [D]
    d = X.XOpenDisplay(display.encode())
    if not d:
        return
    root = X.XDefaultRootWindow(d)
    try:
        for _ in range(100):
            if select.select([process], [], [], .12)[0]:
                return
            if Path('/proc', str(pid), 'exe').resolve() != target:
                continue
            rr, pp, cc, n = W(), W(), c.POINTER(W)(), B()
            if not X.XQueryTree(d, root, rr, pp, cc, n):
                continue
            children = cc[:n.value] if n.value else []
            if cc:
                X.XFree(cc)
            for win in children:
                try:
                    if prop(win, '_NET_WM_PID') == str(pid) and '"SteamInRust"' in prop(win, 'WM_CLASS'):
                        return win
                except subprocess.CalledProcessError:
                    pass
    finally:
        X.XCloseDisplay(d)


win = find_main()
if not win:
    sys.exit(1)
if check:
    print('Aurora main window', win, 'focused', prop(None, 'GAMESCOPE_FOCUSED_WINDOW') == str(win))
else:
    for name, value in [('STEAM_GAME', '769'), ('STEAM_BIGPICTURE', '1')]:
        subprocess.run(['xprop', '-display', display, '-id',
                        str(win), '-f', name, '32c', '-set', name, value],
                       check=True)
    time.sleep(1)
bus = 'org.shadowblip.InputPlumber'
root = '/org/shadowblip/InputPlumber/'
ctrl = root + 'CompositeDevice0'


def get(path, interface, prop):
    return shlex.split(
        subprocess.check_output(
            ['busctl', '--system', 'get-property', bus, path, 'org.shadowblip.Input.' + interface, prop],
            timeout=3,
            text=True))


def current():
    ids = get(ctrl, 'CompositeDevice', 'TargetDevices')[2:]
    return sorted(get(path, 'Target', 'DeviceType')[1] for path in ids)


def set_targets(targets):
    subprocess.run(['inputplumber', 'device', '0', 'targets', 'set'] + targets, check=True, timeout=5)


def terminate(*args):
    raise SystemExit


if get(ctrl, 'CompositeDevice', 'Name')[1] != 'AYN Odin 3':
    sys.exit(0)
original = ['deck-uhid', 'mouse', 'keyboard']
augmented = original + ['xb360']
if check:
    print('controller targets', current())
    sys.exit(0)


def has_gamepad():
    # Avoid adding a duplicate when the Deck target already works.
    for fd in Path('/proc', str(pid), 'fd').glob('*'):
        try:
            node = os.readlink(fd)
        except OSError:
            continue
        if node.startswith(('/dev/input/event', '/dev/hidraw')):
            return True
    return False


if has_gamepad():
    sys.exit(0)
if current() != sorted(original):
    sys.exit(0)
signal.signal(signal.SIGTERM, terminate)
signal.signal(signal.SIGINT, terminate)
try:
    if not select.select([process], [], [], 0)[0]:
        set_targets(augmented)
        time.sleep(1)
        print('active targets', current(), flush=True)
        select.select([process], [], [])
finally:
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    for _ in range(3):
        try:
            if current() == sorted(augmented):
                set_targets(original)
                print('restored', flush=True)
            break
        except Exception:
            time.sleep(.3)
