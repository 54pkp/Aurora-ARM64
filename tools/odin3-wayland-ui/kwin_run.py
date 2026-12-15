#!/usr/bin/python3
"""Accept only the dedicated VM's ordered synthetic KWin observations."""
import json
from pathlib import Path
import runpy
import sys
import time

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
    "audit-incomplete audit-empty audit-hit audit-boundary audit-limit "
    "ime-budget options-no-link map-limit key-limit process-ended invalid-tcg clock-mismatch "
    "target-superseded step-log-limit move-cap move-idle no-target-ui no-unmap no-destroy no-presentation unconfirmed-order "
    "guest boundary kwin mode wayland ready privacy complete RuntimeError OSError ValueError "
    "TimeoutError CalledProcessError TimeoutExpired FileNotFoundError PermissionError "
    "no-device egl-init context swapchain no-match bind udmabuf unsupported library load "
    "compositing failed dbus missing aborted renderer wlroots permission timeout panic egl "
    "vulkan libraries socket config font protocol layer-problem invalid-ime missing-path"
).split())
# A progress marker identifies the wait that is about to start. It never
# replaces the route result, even if the outer VM timeout kills the job.
WAITS = {
    "quick": "guide system decky closed".split(),
    "menu": "guide home library system performance library closed".split(),
    "tabs": "guide home library home closed".split(),
    "pinyin": ["guide", "home", "library", *("ime-" + s for s in (
        "open word commit first next prev return choice erase edit short cancel phrase enter hide "
        "reopen switching english cyrillic chinese done"
    ).split()), "closed"],
    "languages": ["guide", "home", *("lang-" + s for s in (
        "fav hidden overlay open default en ja zh selected tw ko fr ru es de nl sp pl tr br it pt "
        "ar uk info saved selected ja en clear default open"
    ).split()), "home", "closed"],
    "focus": ("boundary globals initial premap mapped first active guide inactive closed "
              "returned stable retired privacy").split(),
}
ROUTES = set(WAITS)
EXPECTED = tuple(item for name, data in EXPECTED for item in [
    *(("waiting", {"stage": name + "/" + label}) for label in WAITS.get(name, ())),
    (name, data),
])


def failure_tags(value):
    stage = value.get("stage")
    parts = stage.split("/") if isinstance(stage, str) else []
    known = (len(parts) == 1 and stage in FAILURE_TAGS
             or len(parts) == 2 and parts[0] in ROUTES and parts[1] in WAITS[parts[0]])
    hints = value.get("hints")
    terms = [value.get("error"), *(hints if isinstance(hints, list) else [])]
    return [stage if known else "unknown"] + [s for s in terms if isinstance(s, str) and s in FAILURE_TAGS][:31]


def strict(actual, expected):
    return type(actual) is type(expected) and (actual.keys() == expected.keys()
        and all(strict(actual[k], expected[k]) for k in actual) if isinstance(actual, dict)
        else actual == expected)


def valid_waits(name, duration, waits):
    # Each sample and the route total independently truncate fractional ms.
    return (type(duration) is int and 0 <= duration <= 2**31 - 1
            and isinstance(waits, list) and len(waits) == len(WAITS[name])
            and all(type(ms) is int and ms >= 0 for ms in waits)
            and 0 <= duration - sum(waits) < len(waits))


def validate(result):
    if not isinstance(result, dict):
        return False
    durations = result.get("route_ms")
    if (not isinstance(durations, dict) or durations.keys() != ROUTES
            or not all(type(ms) is int and 0 <= ms <= 2**31 - 1 for ms in durations.values())):
        return False
    samples = result.get("step_wait_ms")
    if not isinstance(samples, dict) or samples.keys() != ROUTES - {"focus"}:
        return False
    if not all(valid_waits(k, durations[k], waits) for k, waits in samples.items()):
        return False
    focus = result.get("focus_wait_ms")
    # Boundary and teardown audit are markers, not fixture wait loops.
    if (not isinstance(focus, dict) or focus.keys() != set(WAITS["focus"][1:-1])
            or any(type(ms) is not int or ms < 0 for ms in focus.values())
            or sum(focus.values()) > durations["focus"]):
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
                stage="complete", steps=77, presented=72, released=5, privacy=privacy, tcg=timing,
                route_ms=durations, step_wait_ms=samples, focus_wait_ms=focus)))


def unique_fields(pairs):
    data = dict(pairs)
    if len(data) != len(pairs):
        raise ValueError("duplicate VM field")
    return data


class Results:
    def __init__(self):
        self.summary = {"host_checkpoint_ms": {}}
        self.checkpoints = {}
        self.started = time.monotonic_ns()
        self.index = 0
        self.success = False
        self.ordinal = 0

    def accept(self, raw):
        if (len(raw) > 2048 or self.finished() or not raw.startswith(b"AURORA-VM ")
                or not raw.endswith(b"\n") or b"\n" in raw[:-1]):
            raise ValueError("unexpected VM data")
        step, sep, payload = raw.removeprefix(b"AURORA-VM ").rstrip(b"\r\n").partition(b" ")
        name, expected = EXPECTED[self.index]
        value = json.loads(payload, object_pairs_hook=unique_fields) if payload else None
        if sep and value is None:
            raise ValueError("unexpected VM payload")
        if step == b"failed" and isinstance(value, dict):
            seen = value.get("diagnostics", {})
            print("Guest counters", {k: seen[k] for k in (
                "mapped", "layer", "configured", "commits", "feedback", "sent", "discarded",
                "client_prefix_only", "server_prefix_only",
                "callback", "ui", "present", "probe", "idle", "bytes",
                "destroyed", "closed", "attached", "detached", "frames", "syncs", "missed",
                "configure", "ready", "close", "map_limit", "key_limit", "sent_frame",
                "skip", "renderer", "paint", "swap", "ack", "frame_done", "mapped_ms", "key_ms",
                "step_ms", "quiet_ms", "limit_ms", "move_ui", "move_present", "target_ui",
                "target_present", "options_ui", "options_present", "other_ui", "step_paint", "step_swap", "step_frame",
                "step_unmap", "step_destroy", "focus_ms", "focus_states", "focus_frames",
                "focus_partial", "focus_config", "focus_feedback"
            ) if isinstance(seen, dict) and type(seen.get(k)) is int and 0 <= seen[k] <= 2**31 - 1})
            print("Guest failure", failure_tags(value))
        if step != name.encode("ascii"):
            raise ValueError(f"VM did not confirm {name}")
        if name in ROUTES and name != "focus":
            if (not isinstance(value, dict) or value.keys() != {"steps", "route_ms", "step_wait_ms"}
                    or not strict(value["steps"], expected["steps"])
                    or not valid_waits(name, value["route_ms"], value["step_wait_ms"])):
                raise ValueError(f"invalid timing for {name}")
            self.checkpoints[name] = (value["route_ms"], value["step_wait_ms"])
        elif name == "result":
            if not validate(value) or self.checkpoints != {
                k: (value["route_ms"][k], waits) for k, waits in value["step_wait_ms"].items()
            }:
                raise ValueError("inconsistent VM result")
        elif not strict(value, expected):
            raise ValueError(f"VM did not confirm {name}")
        self.index += 1
        self.success = self.finished()
        elapsed_ms = (time.monotonic_ns() - self.started) // 1_000_000
        if name != "waiting":
            self.summary["host_checkpoint_ms"][name] = elapsed_ms
        if name in ("mode", "focus"):
            self.summary[name] = value
        elif name == "result":
            # Do not publish a complete-looking report if the serial stream
            # ends before PID 1 confirms dbus-run-session returned success.
            self.summary.update(value)
            return
        elif name == "complete":
            self.summary["host_elapsed_ms"] = elapsed_ms
            print("result", json.dumps(self.summary, sort_keys=True, separators=(",", ":")), flush=True)
        # Host elapsed time survives a killed guest. Do not compare it to
        # the guest clock or treat the interval as presentation latency.
        if name == "waiting":
            # A label can repeat during rollback. Count accepted markers, not
            # guest-supplied counters, so the last wait is identifiable on kill.
            self.ordinal += 1
            route = expected["stage"].split("/")[0]
            print("waiting", expected["stage"], "host_elapsed_ms", elapsed_ms,
                  "step", self.ordinal, "of", len(WAITS[route]), flush=True)
        elif name in self.checkpoints:
            self.ordinal = 0
            # Preserve a machine-readable prefix on outer timeout. Only
            # validated timings are included, with no final success flag.
            checkpoint = dict(route=name, host_elapsed_ms=elapsed_ms, **value)
            print("checkpoint", json.dumps(checkpoint, separators=(",", ":")), flush=True)
        else:
            self.ordinal = 0
            print(name, value if value else "", "host_elapsed_ms", elapsed_ms, flush=True)

    def finished(self):
        return self.index == len(EXPECTED)


if __name__ == "__main__":
    boot = runpy.run_path(str(Path(__file__).resolve().parents[1] / "odin3-decky-vm/run.py"))["boot"]
    try:
        sys.exit(boot(Path(sys.argv[1]), Results()))
    except (OSError, ValueError, TypeError, IndexError) as e:
        print("KWin VM not verified", str(e)[:100])
        sys.exit(1)
