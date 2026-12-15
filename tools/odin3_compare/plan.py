"""Offline Odin 3 panel trial design. No device actions or performance verdicts."""

import argparse
import json
import re
import sys
from collections import Counter
from itertools import product


# Only targets. Neither a renderer request nor a planned configuration proves support.
PILOT = ("kwin.stock", "sway-vk.on", "sway-vk.stock")
MAIN = ("kwin.stock", "sway-vk.stock", "sway-vk.on", "sway.stock", "sway.on")
PRIVATE = ("sway-vk.off", "sway-vk.on", "sway.off", "sway.on")
DIAGNOSTICS = ("rotation-control", "flip-trace")
CELLS = {
    f"{hz}-{orientation}-{format_name}-{effect}": (hz, orientation, format_name, effect)
    for hz, orientation, format_name, effect in product(
        (120, 60), ("landscape", "prerotated"), ("rgb10", "rgba8"), ("off", "on"))
}


def _orders(arms, stage, offset):
    """Williams rows balance positions and directed neighbours within rounds."""
    n = len(arms)
    if stage == "pilot":
        return [list(arms[i:] + arms[:i]) for i in range(n)]
    base = [0]
    for i in range(1, n):
        base.append((i + 1) // 2 if i % 2 else n - i // 2)
    rows = [[arms[(i + offset + shift) % n] for i in base]
            for shift in range(1 if stage == "screen" else n)]
    if stage == "screen" or n % 2:
        rows += [row[::-1] for row in rows]
    return rows


def _conditions(key):
    hz, orientation, format_name, effect = CELLS[key]
    rotated = orientation == "prerotated"
    ten = format_name == "rgb10"
    return dict(scope="panel", connector="DSI-1", mode=[1080, 1920], scale=1,
                logical_size=[1920, 1080], output_hz=hz, fps=hz, output_transform=3,
                wl_transform=3 if rotated else 0, buffer=[1080, 1920] if rotated else [1920, 1080],
                rgb_bits=[10 if ten else 8] * 3, alpha_bits=0 if ten else 8,
                enhancement=effect, workload="guide", instant=False, warmup=hz // 4,
                submitted=5 * hz, streak_frames=hz // 4, phases=["full", "menu", "resumed"])


def build_plan(*, stage="screen", cells=None, diagnostics=(), extras=(), budget=None):
    """Plan complete blocks. Budget counts candidate trials, including diagnostics."""
    if stage not in ("pilot", "screen", "repeat"):
        raise ValueError("unknown design")
    pilot = ["120-landscape-rgb10-off"]
    if cells is None:
        cells = pilot if stage == "pilot" else list(CELLS)
    if any(isinstance(items, str) for items in (cells, diagnostics, extras)):
        raise ValueError("pass collections of identifiers, not single strings")
    cells, diagnostics, extras = list(cells), list(diagnostics), list(extras)
    if not all(isinstance(item, str) for item in cells + diagnostics + extras):
        raise ValueError("expected string identifiers")
    if not cells or any(c not in CELLS for c in cells) or len(set(cells)) != len(cells):
        raise ValueError("invalid or duplicate condition")
    if any(d not in DIAGNOSTICS for d in diagnostics) or len(set(diagnostics)) != len(diagnostics):
        raise ValueError("invalid or duplicate diagnostic")
    if (len(extras) > 12 or len(set(extras)) != len(extras)
            or any(not re.fullmatch(r"[a-z][a-z0-9-]{0,31}", name)
                   or name + ".stock" in MAIN for name in extras)):
        raise ValueError("only distinct additional stock identifiers are allowed")

    if stage == "pilot" and (cells != pilot or diagnostics or extras):
        raise ValueError("the documented three-way pilot has fixed conditions and candidates")
    main = PILOT if stage == "pilot" else MAIN + tuple(name + ".stock" for name in extras)
    blocks = []
    slots = 0
    for role in ("main", *diagnostics):
        arms = main if role == "main" else PRIVATE
        for i, cell in enumerate(cells):
            rows = _orders(arms, stage, i)
            # The existing comparison key lacks enhancement and diagnostic purpose.
            blocks.append(dict(batch=f"{stage}.{role}.{cell}", cell=cell, role=role,
                               trace="on" if role == "flip-trace" else "off",
                               targets=_conditions(cell), rounds=rows))
            slots += len(rows) * len(arms)
    if budget is not None and (type(budget) is not int or budget < slots):
        raise ValueError(f"need {slots} trials; select fewer complete conditions")

    candidates = {}
    for arm in dict.fromkeys(main + (PRIVATE if diagnostics else ())):
        name, variant = arm.split(".")
        candidates[arm] = dict(compositor=name, variant=variant,
                               requested_renderer={"sway-vk": "vulkan", "sway": "gles2"}.get(name),
                               extension=name in extras)
    return dict(kind="panel-plan-v1", stage=stage, planned_trials=slots,
                balance={"screen": "mirrored-only", "pilot": "position-only",
                         "repeat": "position-and-neighbour"}[stage],
                between_rounds="recheck-baseline",
                candidates=candidates, blocks=blocks,
                match_within_block=["device", "os_build", "driver", "client_build", "probe_build",
                                    "scene", "sampling_method",
                                    "menu_edges", "enhancement_profile", "brightness",
                                    "power_profile", "battery_band", "thermal_band"],
                verify_per_trial=["panel_mode", "renderer", "compositor_build", "native_surface",
                                  "buffer_format", "effect_state", "stage_coverage", "trace_state"])


def validate_plan(document, **request):
    """Pin to an independent request, not the declared contents of the document."""
    expected = build_plan(**request)
    # JSON equality must distinguish true from 1 and false from 0.
    def canonical(value):
        return json.dumps(value, sort_keys=True, allow_nan=False)

    if canonical(document) != canonical(expected):
        raise ValueError("unexpected plan: check targets, membership, roles and order")
    # Check the generator's balance guarantees independently of its row construction.
    for block in document["blocks"]:
        rounds = block["rounds"]
        arms = set(rounds[0])
        if any(len(row) != len(arms) or set(row) != arms for row in rounds):
            raise ValueError("incomplete round")
        if document["stage"] == "screen":
            if rounds[0] != rounds[1][::-1]:
                raise ValueError("screen is not mirrored")
            continue
        if any(len(set(Counter(col).values())) != 1 or set(col) != arms for col in zip(*rounds)):
            raise ValueError("unbalanced positions")
        if document["stage"] == "repeat":
            pairs = Counter(pair for row in rounds for pair in zip(row, row[1:]))
            if len(pairs) != len(arms) * (len(arms) - 1) or len(set(pairs.values())) != 1:
                raise ValueError("unbalanced within-round neighbours")
    return {"valid_plan": True, "planned_trials": expected["planned_trials"]}


def _unique(pairs):
    fields = dict(pairs)
    if len(fields) != len(pairs):
        raise ValueError("duplicate JSON key")
    return fields


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stage", choices=("pilot", "screen", "repeat"), default="screen")
    parser.add_argument("--cell", action="append", choices=tuple(CELLS))
    parser.add_argument("--diagnostic", action="append", choices=DIAGNOSTICS, default=[])
    parser.add_argument("--extra", action="append", default=[])
    parser.add_argument("--budget", type=int, help="maximum number of planned trials")
    parser.add_argument("--check", action="store_true", help="check stdin against these same options")
    args = parser.parse_args()
    request = dict(stage=args.stage, cells=args.cell, diagnostics=args.diagnostic,
                   extras=args.extra, budget=args.budget)
    try:
        if args.check:
            result = validate_plan(json.load(sys.stdin, object_pairs_hook=_unique), **request)
        else:
            result = build_plan(**request)
    except (ValueError, RecursionError) as exc:
        parser.error(str(exc))
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
