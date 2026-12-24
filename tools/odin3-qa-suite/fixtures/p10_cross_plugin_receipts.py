"""P10 offline witnessed-combination gate, not a plugin/launcher or device QA.

Only hand-authored synthetic trace records; no process, environment, profile,
network, or file access. Expectations are independently chosen by the test, not
derived from the observed child. A passing gate never updates product status.
"""
from dataclasses import dataclass
from typing import Optional, Tuple

SOURCE = "agy-test-p10-v1"
CAPTURE_PREFIX = "agy-test-p10-"
DEFAULT_CAPTURE = CAPTURE_PREFIX + "single"
Binding = Tuple[int, str, str]
Pair = Tuple[str, str]
Pairs = Tuple[Pair, ...]
Words = Tuple[str, ...]
BASELINE = (("DXVK_HDR", "0"), ("KEEP", "original"))
KNOWN = (
    "/usr/bin/armada-run", "/usr/bin/odin3-npu-run",
    "/usr/bin/lsfg-vk", "/usr/bin/vela", "/usr/bin/mangohud",
)


@dataclass(frozen=True)
class Child:
    epoch: int
    route: str
    game: str
    wrappers: Words
    args: Words
    env: Pairs


@dataclass(frozen=True)
class Witness:
    source: str
    seq: int
    kind: str
    child: Child = None
    restored: Pairs = ()
    denial: str = ""
    capture: str = DEFAULT_CAPTURE
    restored_for: Optional[Binding] = None


def _pairs(rows):
    if type(rows) is not tuple or any(
        type(pair) is not tuple or len(pair) != 2
        or any(type(value) is not str for value in pair) for pair in rows
    ):
        raise ValueError("invalid environment evidence")
    if len({key for key, _ in rows}) != len(rows):
        raise ValueError("duplicate environment evidence")
    return dict(rows)


def _child_valid(child):
    if type(child) is not Child or type(child.epoch) is not int or child.epoch <= 0:
        raise ValueError("invalid child identity")
    if child.route not in ("steam", "shortcut") or child.game not in ("agy-test-a", "agy-test-b"):
        raise ValueError("not a synthetic game/route")
    if type(child.wrappers) is not tuple or any(w not in KNOWN for w in child.wrappers):
        raise ValueError("unexpected wrapper")
    if len(set(child.wrappers)) != len(child.wrappers):
        raise ValueError("duplicate wrapper")
    if "/usr/bin/lsfg-vk" in child.wrappers and "/usr/bin/vela" in child.wrappers:
        raise ValueError("framegen conflict")
    if type(child.args) is not tuple or any(type(a) is not str for a in child.args):
        raise ValueError("invalid argument boundaries")
    return _pairs(child.env)


def _match(actual, expected):
    actual_env = _child_valid(actual)
    expected_env = _child_valid(expected)
    if (actual.epoch, actual.route, actual.game, actual.wrappers, actual.args, actual_env) != (
        expected.epoch, expected.route, expected.game, expected.wrappers, expected.args, expected_env
    ):
        raise ValueError("child witness mismatch")


def verify(expected, trace, *, conflict=False, capture=DEFAULT_CAPTURE):
    """Verify witnessed child, retirement, and baseline restore (or denial only).

    expected and trace are immutable synthetic tuples. Neither a composition
    plan nor static LaunchOptions alone supplies a child witness. Events from a
    previous game, overlapping children, missing retirement/restore, or a
    contradictory wrapper selection fail closed.
    """
    if (type(expected) is not tuple or type(trace) is not tuple or type(conflict) is not bool
            or type(capture) is not str or not capture.startswith(CAPTURE_PREFIX)):
        raise ValueError("invalid fixture types")
    for seq, event in enumerate(trace, 1):
        if (type(event) is not Witness or event.source != SOURCE
                or event.capture != capture or type(event.seq) is not int or event.seq != seq):
            raise ValueError("unbound synthetic sequence")
    if conflict:
        if expected or len(trace) != 1:
            raise ValueError("conflict must produce no child")
        event = trace[0]
        if (event.kind != "denied" or event.denial != "framegen-conflict"
                or event.child is not None or event.restored or event.restored_for is not None):
            raise ValueError("conflict not independently witnessed")
    else:
        if not expected or len(expected) > 2 or len(trace) != 3 * len(expected):
            raise ValueError("incomplete launch/exit evidence")
        previous_epoch = 0
        for idx, plan in enumerate(expected):
            _child_valid(plan)
            if plan.epoch <= previous_epoch:
                raise ValueError("stale fixture epoch")
            previous_epoch = plan.epoch
            opened, retired, restored = trace[3 * idx:3 * idx + 3]
            if (opened.kind, retired.kind, restored.kind) != ("child", "retired", "restored"):
                raise ValueError("unexpected lifecycle")
            if any(e.denial for e in (opened, retired, restored)):
                raise ValueError("mixed denial and child evidence")
            if (opened.restored or retired.restored or restored.child is not None
                    or opened.restored_for is not None or retired.restored_for is not None):
                raise ValueError("unexpected witness payload")
            _match(opened.child, plan)
            _match(retired.child, plan)
            binding = restored.restored_for
            if (type(binding) is not tuple or len(binding) != 3
                    or type(binding[0]) is not int or any(type(x) is not str for x in binding[1:])
                    or binding != (plan.epoch, plan.route, plan.game)):
                raise ValueError("restore witness identity mismatch")
            if _pairs(restored.restored) != dict(BASELINE):
                raise ValueError("baseline restoration mismatch")
    return {"source": SOURCE, "synthetic_gate": "pass", "device_qa": "not_run"}


def verify_matrix(expected, *, steam, shortcut, switch, reapplied_steam, reapplied_shortcut, denied):
    """Check all four S2-6 rows in one in-memory run; never assemble or start a command.

    The captured replay commands must come from separate *synthetic* capture
    sets for each route. Distinct fixture labels catch accidental reuse, not
    prove provenance on a real device. Reapplication is verified at the
    observation boundary (same exact argv/environment, one of each wrapper).
    """
    if type(expected) is not tuple or len(expected) != 2:
        raise ValueError("matrix needs one Steam and one shortcut expectation")
    a, b = expected
    _child_valid(a)
    _child_valid(b)
    both = ("/usr/bin/armada-run", "/usr/bin/odin3-npu-run")
    if (a.route != "steam" or b.route != "shortcut" or a.game == b.game or a.epoch >= b.epoch
            or a.wrappers != both + ("/usr/bin/lsfg-vk",)
            or b.wrappers != both + ("/usr/bin/vela",)):
        raise ValueError("matrix requires distinct Steam/LSFG and shortcut/Vela profiles")

    for label, plans, observations in (
        ("steam", (a,), steam),
        ("shortcut", (b,), shortcut),
        ("switch", (a, b), switch),
        ("reapplied-steam", (a,), reapplied_steam),
        ("reapplied-shortcut", (b,), reapplied_shortcut),
    ):
        verify(plans, observations, capture=CAPTURE_PREFIX + label)
    verify((), denied, conflict=True, capture=CAPTURE_PREFIX + "denied")
    return {
        "source": SOURCE,
        "rows": ("P10.01", "P10.02", "P10.03", "P10.04"),
        "synthetic_gate": "pass",
        "device_qa": "not_run",
    }
