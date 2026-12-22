"""Operator-owned Odin 3 tour. Default: offline plan, no commands or output files."""
import argparse
import json
import os
import subprocess
import sys
import time
from pathlib import Path

import inhibit_guard
import vision
from qa_common import (compress_png_to_jpeg, device_only, output_path, read_json,
                       read_qa_state, save_json, wait_for_qa_state)

SETTINGS = ("general", "system", "security", "internet", "notifications", "display", "power", "audio",
            "bluetooth", "controller", "keyboard", "customization", "accessibility", "downloads")
LIBRARY = ("great-on-deck", "all-games", "installed", "collections", "non-steam")
PROPERTIES = ("general", "compatibility", "updates", "betas", "controller")
QAM = ("notifications", "friends", "settings", "performance", "media", "help", "decky")
CAP = {"A": "South", "B": "East", "Up": "DPadUp", "Down": "DPadDown", "Right": "DPadRight",
       "Left": "DPadLeft", "RB": "RightBumper", "LB": "LeftBumper", "Guide": "Guide", "QAM": "QuickAccess"}
BUS = ["busctl", "--system", "call", "org.shadowblip.InputPlumber",
       "/org/shadowblip/InputPlumber/CompositeDevice0", "org.shadowblip.Input.CompositeDevice", "SendButtonChord"]
CONFIRM = {"focus.menu-settings", "focus.menu-library", "focus.menu-home", "focus.menu-power",
           "focus.fixture-card", "focus.detail-gear", "focus.gear-properties", "focus.qa-account"}


class Stop(RuntimeError):
    pass


def plan():
    steps = []
    def shot(label):
        steps.append(("capture", label))
    def press(area, key, dest):
        steps.append(("press", area, key, dest))
    def seek(area, target, keys, limit, optional=False):
        steps.append(("seek", area, target, keys, limit, optional))
    def choose(area, target, keys, limit, dest):
        seek(area, target, keys, limit)
        steps.append(("confirm", area, target, dest))
    def drawer(current):
        press(current, "Guide", "area.drawer")
    def home():
        choose("area.drawer", "focus.menu-home", ("Up", "Down"), 10, "home")
    steps.append(("startup",))
    shot("home")
    drawer("home")
    shot("area.drawer")
    choose("area.drawer", "focus.menu-settings", ("Down", "Up"), 10, "area.settings-rail")
    for slug in SETTINGS:
        name = "settings."+slug
        seek("area.settings-rail", name, ("Down", "Up"), 28)
        shot(name)
    drawer("area.settings-rail")
    choose("area.drawer", "focus.menu-library", ("Down", "Up"), 10, "area.library")
    for slug in LIBRARY:
        name = "library."+slug
        seek("area.library", name, ("RB",), 8, slug != "all-games")
        shot(name)
    seek("area.library", "library.all-games", ("RB",), 8)
    # Only navigate within the read-only grid/tab context. Never confirm Play.
    choose("library.all-games", "focus.fixture-card", ("Down", "Up"), 10, "game.detail")
    shot("game.detail")
    choose("game.detail", "focus.detail-gear", ("Right", "Left"), 8, "area.gear-menu")
    choose("area.gear-menu", "focus.gear-properties", ("Down", "Up"), 14, "area.property-rail")
    for slug in PROPERTIES:
        name = "properties."+slug
        seek("area.property-rail", name, ("RB",), 12)
        shot(name)
    # Close properties through the verified game detail, then return via drawer (no blind back loop).
    press("area.property-rail", "B", "game.detail")
    drawer("game.detail")
    home()
    press("home", "QAM", "area.qam")
    for slug in QAM:
        name = "qam."+slug
        seek("area.qam", name, ("RB",), 8, slug == "decky")
        shot(name)
    press("area.qam", "QAM", "home")
    drawer("home")
    choose("area.drawer", "focus.menu-power", ("Down", "Up"), 10, "power.modal")
    shot("power.modal")
    # Only B is allowed in this state; never confirm sleep, log out or shut down.
    press("power.modal", "B", ("home", "area.drawer"))
    return steps


def labels(steps):
    must = {"home"}
    optional = {"startup.picker", "focus.qa-account"}
    for op, *args in steps:
        if op == "capture":
            must.add(args[0])
        elif op in ("seek", "confirm", "press"):
            must.add(args[0])
            if op == "seek":
                must.add(args[1])
                if args[-1]:
                    optional.add(args[1])
            else:
                d = args[-1]
                must.update(d if isinstance(d, tuple) else [d])
                if op == "confirm":
                    must.add(args[1])
    return sorted(must - optional), sorted(optional)


def batches(items, n):
    if not 1 <= n <= 100:
        raise ValueError("batch size must be 1..100")
    return [items[i:i+n] for i in range(0, len(items), n)]


def public_plan(steps, n):
    captures = [s[1] for s in steps if s[0] == "capture"]
    if len(set(captures)) != len(captures):
        raise ValueError("duplicate target")
    for op, *a in steps:
        if op == "press" and (a[1] not in CAP or a[1] == "A"):
            raise ValueError("unchecked button")
        if op == "confirm" and a[1] not in CONFIRM:
            raise ValueError("unapproved A target")
        if op == "seek" and any(k not in ("Down", "Up", "Left", "Right", "RB", "LB") for k in a[2]):
            raise ValueError("unapproved navigation")
    return {"mode": "dry-run", "device_io": False, "native_pixels": list(vision.NATIVE),
            "count": len(captures), "capture_batches": batches(captures, n),
            "landmarks": dict(zip(("required", "optional"), labels(steps))), "route": steps}


class Device:
    def __init__(self, settle, state_file=None):
        self.settle = settle
        self.state_file = state_file

    def frame(self):
        r = subprocess.run(["grim", "-t", "ppm", "-o", "DSI-1", "-"], capture_output=True, timeout=8, check=True)
        return vision.parse_ppm(r.stdout)

    def press(self, key, expected=()):
        if key not in CAP:
            raise Stop("not a listed gamepad button")
        before = vision.ui_location(read_qa_state(self.state_file)) if self.state_file else None
        subprocess.run(BUS + ["as", "1", "Gamepad:Button:"+CAP[key]], stdin=subprocess.DEVNULL,
                       stdout=subprocess.DEVNULL, timeout=5, check=True)
        if before is None:
            time.sleep(self.settle)
        else:
            # Only shorten the settle timer. The next step must still pass pixel
            # landmarks and confirmation must verify two distinct ROIs in one frame.
            wait_for_qa_state(self.state_file, lambda s: vision.transition_observed(before, s, expected),
                              timeout_s=self.settle, poll_s=0.01)


class Tour:
    def __init__(self, dev, profile, opts):
        self.dev = dev
        self.p = profile["landmarks"]
        self.opts = opts
        self.items = []
        self.unavailable = {}
        self.trace = []

    def is_label(self, frame, name):
        variants = self.p.get(name, {})
        if not variants:
            return False
        for entries in variants.values():
            if name in CONFIRM and len({tuple(e["box"]) for e in entries}) < 2:
                raise Stop(f"{name}: confirmation requires two distinct owner-calibrated ROIs")
            if vision.matches(frame, entries):
                return True
        return False

    def expect(self, names, frame=None, wait=3):
        names = (names,) if isinstance(names, str) else tuple(names)
        end = time.monotonic()+wait
        while True:
            img = self.dev.frame() if frame is None else frame
            if any(self.is_label(img, n) for n in names):
                return img
            if frame is not None or time.monotonic() >= end:
                raise Stop("unrecognized state; expected "+"/".join(names))
            time.sleep(0.2)

    def send(self, key, origin, expected=()):
        if origin == "power.modal" and key != "B":
            raise Stop("power modal permits B only")
        if key == "A" and origin not in CONFIRM:
            raise Stop("unapproved confirm")
        self.trace.append({"from": origin, "button": key})
        if isinstance(self.dev, Device) and self.dev.state_file:
            self.dev.press(key, (expected,) if isinstance(expected, str) else expected)
        else:
            self.dev.press(key)

    def confirm(self, area, target, dest):
        if target not in CONFIRM:
            raise Stop("not a confirm target")
        f = self.dev.frame()
        self.expect(area, f)
        self.expect(target, f)
        conflicts = [n for n in CONFIRM - {target} if self.is_label(f, n)]
        if conflicts:
            raise Stop("ambiguous focused target")
        self.send("A", target, dest)
        self.expect(dest)

    def startup(self):
        f = self.dev.frame()
        if self.is_label(f, "home"):
            # If profiles overlap, do not operate on an ambiguous boot screen.
            if self.is_label(f, "startup.picker"):
                raise Stop("ambiguous home/account picker profile")
            return
        if not self.is_label(f, "startup.picker"):
            raise Stop("unrecognized startup page; no input sent")
        if self.opts.allow_qa_account and self.is_label(f, "focus.qa-account"):
            # No account list scan. Only a separately verified *already focused* QA tile.
            self.confirm("startup.picker", "focus.qa-account", "home")
        elif self.opts.picker_wait:
            self.expect("home", wait=self.opts.picker_wait)  # observation only
        else:
            raise Stop("picker detected; operator must sign in or authorize the preselected dedicated QA fixture")

    def seek(self, area, target, keys, bound, optional):
        if target not in self.p and optional:
            self.unavailable[target] = "no owner landmark; not verified"
            return
        for key in keys:
            for count in range(bound+1):
                f = self.dev.frame()
                self.expect(area, f)  # never move on an unrecognized screen
                if self.is_label(f, target):
                    return
                if count < bound:
                    self.send(key, area)
        if optional:
            self.unavailable[target] = "not observed within bounded gamepad traversal"
        else:
            raise Stop("target not verified: "+target)

    def capture(self, name):
        if name in self.unavailable:
            self.items.append({"page": name, "status": "not_verified", "reason": self.unavailable[name]})
            return
        f = self.expect(name)
        folder = output_path(self.opts.out)
        stem = f"{len(self.items)+1:02d}-{name}"
        raw = vision.png(f)
        original = stem+".png"
        (folder/original).write_bytes(raw)
        item = {"page": name, "status": "captured", "original": original, "delivery": original,
                "native": list(f[:2]), "png_bytes": len(raw)}
        if len(raw) > self.opts.jpeg_over_kb*1000:
            delivery = compress_png_to_jpeg(folder/original, self.opts.jpeg_over_kb*1000)
            if delivery != folder/original:
                item.update(delivery=delivery.name, jpeg_quality=90, jpeg_bytes=delivery.stat().st_size)
            else:
                item["note"] = "JPEG unavailable; native PNG retained (threshold is a trigger, not a size guarantee)"
        self.items.append(item)

    def persist(self, state, reason=None):
        grouped = batches(self.items, self.opts.batch_size)
        for i, group in enumerate(grouped, 1):
            save_json(f"{self.opts.out}/batch-{i:02d}.json", group)
        save_json(f"{self.opts.out}/manifest.json", {"state": state, "reason": reason, "pages": self.items,
                  "batch_files": [f"batch-{i:02d}.json" for i in range(1, len(grouped)+1)],
                  "input": "synthetic InputPlumber gamepad, NOT physical Source-to-Profile proof",
                  "trace": self.trace})

    def run(self, steps):
        try:
            self.persist("running")
            for op, *args in steps:
                if op == "startup":
                    self.startup()
                elif op == "capture":
                    self.capture(*args)
                    self.persist("running")
                elif op == "seek":
                    self.seek(*args)
                elif op == "confirm":
                    self.confirm(*args)
                elif op == "press":
                    area, key, dest = args
                    self.expect(area)
                    self.send(key, area, dest)
                    self.expect(dest)
            self.persist("partial" if self.unavailable else "complete")
            return 2 if self.unavailable else 0
        except (Stop, ValueError, KeyError, OSError, subprocess.SubprocessError, KeyboardInterrupt) as exc:
            self.persist("stopped", str(exc)[:300] or "operator interrupted")
            raise


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__)
    mode = p.add_mutually_exclusive_group()
    mode.add_argument("--dry-run", action="store_true")
    mode.add_argument("--live", action="store_true")
    mode.add_argument("--learn", metavar="LANDMARK", help="sample only; sends no gamepad input")
    p.add_argument("--profile", default="panel-profile.json", help="file relative to ~/agy-qa-output")
    p.add_argument("--variant", default="main")
    p.add_argument("--roi", action="append", default=[], metavar="X,Y,W,H")
    p.add_argument("--tol", type=int, default=6)
    p.add_argument("--out", default="tour")
    p.add_argument("--batch-size", type=int, default=6)
    p.add_argument("--jpeg-over-kb", type=int, default=400)
    p.add_argument("--picker-wait", type=int, default=0)
    p.add_argument("--allow-qa-account", action="store_true",
                   help="only the explicitly authorized, already focused, previously saved dedicated QA fixture")
    p.add_argument("--qa-state-file", metavar="PATH",
                   help="optional read-only AURORA_QA_STATE_FILE snapshot; visual guards still required")
    p.add_argument("--settle", type=float, default=0.35)
    a = p.parse_args(argv)
    if not 0 <= a.picker_wait <= 120 or not 0.1 <= a.settle <= 3 or not 1 <= a.jpeg_over_kb <= 100000:
        p.error("invalid wait, settle or threshold")
    steps = plan()
    desc = public_plan(steps, a.batch_size)
    if not (a.live or a.learn):
        print(json.dumps(desc, ensure_ascii=False, indent=2))
        return 0
    device_only()
    if not os.environ.get("WAYLAND_DISPLAY") or not os.environ.get("XDG_RUNTIME_DIR"):
        raise Stop("use the owner's active physical Wayland session")
    dest = output_path(a.profile)
    profile = read_json(dest) if dest.exists() else {"version": 1, "landmarks": {}}
    if profile.get("version") != 1 or not isinstance(profile.get("landmarks"), dict):
        raise Stop("invalid landmark profile")
    state_file = a.qa_state_file or os.environ.get("AURORA_QA_STATE_FILE")
    if state_file:
        read_qa_state(state_file)  # reject unsafe paths before any live input
    dev = Device(a.settle, state_file)
    if a.learn:
        allowed = set().union(*labels(steps))
        if a.learn not in allowed or not a.roi or not 1 <= len(a.variant) <= 40:
            raise Stop("unknown landmark, missing ROI or bad variant")
        frame = dev.frame()
        boxes = [tuple(int(x) for x in roi.split(",")) for roi in a.roi]
        if a.learn in CONFIRM and len(set(boxes)) < 2:
            raise Stop("confirm landmarks need two distinct ROIs (focused tile and identity/action)")
        values = [vision.learn(frame, b, a.tol) for b in boxes]
        profile["landmarks"].setdefault(a.learn, {})[a.variant] = values
        save_json(a.profile, profile)
        return 0
    missing = sorted(set(desc["landmarks"]["required"]) - set(profile["landmarks"]))
    if missing:
        raise Stop("missing landmark calibration: "+", ".join(missing))
    if not inhibit_guard.status()["held"]:
        raise Stop("both inhibitors must be observed; run inhibit_guard.py acquire")
    folder = output_path(a.out)
    folder.mkdir(mode=0o700, parents=True, exist_ok=False)
    return Tour(dev, profile, a).run(steps)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (KeyboardInterrupt, OSError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
        print(str(exc) or "operator interrupted", file=sys.stderr)
        sys.exit(2)
