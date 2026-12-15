#!/usr/bin/python3
"""Accept only the dedicated VM's ordered synthetic KWin observations."""
import json
from pathlib import Path
import runpy
import sys

EXPECTED = (
    ("init", None), ("udmabuf", None), ("start-kwin", None),
    ("mode", dict(width=1080, height=1920, rotation=270, hz=120)), ("native", None),
    ("quick", dict(steps=4)), ("menu", dict(steps=7)), ("tabs", dict(steps=5)),
    ("pinyin", dict(steps=25)), ("languages", dict(steps=36)),
    ("focus", dict(initial=False, mapped=True, menu=False, returned=True, presented=2)),
    ("result", None), ("complete", None),
)

# Never echo arbitrary guest strings, even if they look like a short word.
FAILURE_TAGS = frozenset((
    "guest boundary kwin mode wayland ready privacy complete RuntimeError OSError ValueError "
    "TimeoutError CalledProcessError TimeoutExpired FileNotFoundError PermissionError "
    "no-device egl-init context swapchain no-match bind udmabuf unsupported library load "
    "compositing failed dbus missing aborted renderer wlroots permission timeout panic egl "
    "vulkan libraries socket config font protocol layer-problem invalid-ime missing-path"
).split())
ROUTES = {"quick", "menu", "tabs", "pinyin", "languages", "focus"}
LABELS = frozenset((
    "guide system decky closed home library performance boundary globals initial premap mapped "
    "first active inactive returned stable retired"
).split()) | {"ime-" + s for s in (
    "open word commit first next prev return choice erase edit short cancel phrase enter hide "
    "reopen switching english cyrillic chinese done"
).split()} | {"lang-" + s for s in (
    "fav hidden overlay open default en ja zh selected tw ko fr ru es de nl sp pl tr br it pt "
    "ar uk info saved clear"
).split()}


def failure_tags(value):
    stage = value.get("stage")
    parts = stage.split("/") if isinstance(stage, str) else []
    known = (len(parts) == 1 and stage in FAILURE_TAGS
             or len(parts) == 2 and parts[0] in ROUTES and parts[1] in LABELS)
    hints = value.get("hints")
    terms = [value.get("error"), *(hints if isinstance(hints, list) else [])]
    return [stage if known else "unknown"] + [s for s in terms if isinstance(s, str) and s in FAILURE_TAGS][:31]


def strict(actual, expected):
    return type(actual) is type(expected) and (actual.keys() == expected.keys()
        and all(strict(actual[k], expected[k]) for k in actual) if isinstance(actual, dict)
        else actual == expected)


def validate(result):
    if not isinstance(result, dict):
        return False
    privacy = result.get("privacy")
    if not isinstance(privacy, dict) or privacy.keys() != {
        "bytes", "entries", "profile_files", "log_files", "matched_files", "skipped"
    } or not all(type(n) is int and n >= 0 for n in privacy.values()):
        return False
    # A functional pass is not evidence of meeting the native 4 s/1 s
    # first-map and input limits. Carry overruns into the output explicitly.
    timing = result.get("tcg")
    if not isinstance(timing, dict) or timing.keys() != {
        "map_ms", "key_count", "over_map", "over_key", "peak_key_ms"
    }:
        return False
    maps = timing["map_ms"]
    if (not isinstance(maps, list) or len(maps) != 5
            or not all(type(n) is int and 0 <= n < 60000 for n in maps)
            or not all(type(n) is int and 0 <= n <= 60000 for k, n in timing.items() if k != "map_ms")
            or timing["over_map"] != sum(n >= 4000 for n in maps)
            or not 1 <= timing["key_count"] <= 77
            or timing["over_key"] > timing["key_count"]
            or (timing["peak_key_ms"] >= 1000) != (timing["over_key"] > 0)):
        return False
    return (privacy["bytes"] > 0 and 0 < privacy["profile_files"] <= privacy["entries"]
            and privacy["log_files"] == 2 and privacy["matched_files"] == 0
            and privacy["skipped"] == 0 and strict(result, dict(
                stage="complete", steps=77, presented=72, released=5, privacy=privacy, tcg=timing)))


class Results:
    def __init__(self):
        self.index = 0
        self.success = False

    def accept(self, raw):
        if len(raw) > 2048 or self.finished():
            raise ValueError("unexpected VM data")
        step, _, payload = raw.removeprefix(b"AURORA-VM ").strip().partition(b" ")
        name, expected = EXPECTED[self.index]
        value = json.loads(payload) if payload else None
        if step == b"failed" and isinstance(value, dict):
            seen = value.get("diagnostics", {})
            print("Guest counters", {k: seen[k] for k in (
                "mapped", "layer", "configured", "commits", "feedback", "sent", "discarded",
                "callback", "ui", "present", "probe", "idle", "bytes",
                "destroyed", "closed", "attached", "detached", "frames", "syncs", "missed",
                "configure", "ready", "close", "map_limit", "key_limit", "sent_frame",
                "skip", "renderer", "paint", "swap", "ack", "frame_done", "mapped_ms", "key_ms",
                "step_ms", "quiet_ms", "limit_ms", "move_ui", "move_present", "target_ui",
                "target_present", "other_ui", "step_paint", "step_swap", "step_frame"
            ) if isinstance(seen, dict) and type(seen.get(k)) is int and 0 <= seen[k] <= 2**31 - 1})
            print("Guest failure", failure_tags(value))
        if step != name.encode("ascii") or not (validate(value) if name == "result"
                                                 else strict(value, expected)):
            raise ValueError(f"VM did not confirm {name}")
        self.index += 1
        self.success = self.finished()
        print(name, value if value else "", flush=True)

    def finished(self):
        return self.index == len(EXPECTED)


if __name__ == "__main__":
    boot = runpy.run_path(str(Path(__file__).resolve().parents[1] / "odin3-decky-vm/run.py"))["boot"]
    try:
        sys.exit(boot(Path(sys.argv[1]), Results()))
    except (OSError, ValueError, TypeError, IndexError) as e:
        print("KWin VM not verified", str(e)[:100])
        sys.exit(1)
