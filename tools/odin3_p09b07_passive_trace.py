#!/usr/bin/env python3
"""Check structural consistency of one native P09b.07 passive trace.

Accept an uncoloured native tracing log captured independently from one process.
Nothing in pasted log bytes proves origin, begin ownership, or cancellation.
Exit 0 means format/lifecycle consistency only; products always remain NO-GO.
"""
import argparse
import json
import re
import sys

MAX_TEXT = 1_048_576
CAP = 32
MAX_U64 = (1 << 64) - 1
TAG = re.compile(
    r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})"
    r"[ \t]+INFO[ \t]+aurora::qa::p09b07:[ \t]+"
)
RECORD = re.compile(
    r"passive_prompt view=([1-9][0-9]{0,19}) generation=([1-9][0-9]{0,19})"
    r" seq=([1-9][0-9]?)"
    r" phase=(?:\"([a-z_]+)\"|([a-z_]+)) reason=(?:\"([a-z_]+)\"|([a-z_]+))"
    r" total=(0|[1-9][0-9]?) five_field_shape=(0|[1-9][0-9]?)"
    r" during_rpc=(0|[1-9][0-9]?) capped=(true|false)"
    r" tail_known=(true|false) tail_unassigned=(0|[1-9][0-9]?)"
    r" gate_open=false ownership_proven=false"
)
END_REASONS = frozenset({
    "scope_end", "context_changed", "locked", "fence_closed",
    "session_lost", "observer_lost", "counter_fault",
})


def inspect_trace(log, view, generation):
    def result(finding, consistent=False, **fields):
        return {"finding": finding, "record_consistent": consistent,
                "source_verified": False, "ownership_proven": False,
                "product": "NO-GO", **fields}

    if not all(type(key) is int and 0 < key <= MAX_U64 for key in (view, generation)):
        return result("invalid-key")
    if type(log) is not str or len(log) > MAX_TEXT:
        return result("invalid-or-oversized-log")

    last = (0, 0, 0)
    seq = 0
    ended = False
    terminal = None
    for line in log.split("\n"):
        tag = TAG.match(line)
        if tag is None:
            continue
        match = RECORD.fullmatch(line[tag.end():].rstrip("\r"))
        if match is None:
            return result("malformed-native-record")
        v, g, n = map(int, match.group(1, 2, 3))
        if v > MAX_U64 or g > MAX_U64:
            return result("malformed-native-record")
        if v != view:
            continue
        phase = match.group(4) or match.group(5)
        reason = match.group(6) or match.group(7)
        counts = tuple(map(int, match.group(8, 9, 10)))
        total, shape, during = counts
        capped = match.group(11) == "true"
        known = match.group(12) == "true"
        tail = int(match.group(13))
        if g != generation or n != seq + 1 or ended:
            return result("mixed-generation-or-replayed-sequence")
        if total > CAP or shape > total or during > total or capped != (total == CAP):
            return result("counter-inconsistent")
        seq = n

        if phase == "armed":
            if seq != 1 or reason != "scope_start" or counts != (0, 0, 0) or not known or tail:
                return result("invalid-arm")
        elif phase == "prompt_discarded":
            if seq == 1 or reason != "sample" or not known or tail:
                return result("invalid-sample")
            delta = total - last[0]
            if delta <= 0 or not 0 <= shape-last[1] <= delta or not 0 <= during-last[2] <= delta:
                return result("counter-inconsistent")
        elif phase == "retired":
            if seq == 1 or reason not in END_REASONS or counts != last:
                return result("invalid-terminal")
            if (not known and tail) or (known and total + tail > CAP):
                return result("invalid-unassigned-tail")
            if reason in ("counter_fault", "observer_lost", "session_lost") and known:
                return result("invalid-failure-tail")
            ended = True
            terminal = {"end_reason": reason,
                        "tail_unassigned": tail if known else None,
                        "cap_reached": capped or (known and total + tail == CAP)}
        else:
            return result("unknown-phase")
        last = counts

    if not seq:
        return result("unobserved-not-absence")
    if not ended:
        return result("incomplete-trace-not-absence")
    # The sampled totals are not evidence of provenance; tail is never
    # attributed to a (possibly changed) view or used to infer no prompts.
    assert terminal is not None
    finding = "structure-consistent-shape-only" if last[0] else "zero-sampled-not-absence"
    return result(finding, True, view=view, generation=generation, sampled=last[0],
                  five_field_shape=last[1], during_rpc=last[2], **terminal)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--view", required=True, type=int)
    parser.add_argument("--generation", required=True, type=int)
    args = parser.parse_args()
    try:
        log = sys.stdin.read(MAX_TEXT + 1)
        report = inspect_trace(log, args.view, args.generation)
    except (ValueError, UnicodeError):
        print("invalid log; NO-GO", file=sys.stderr)
        return 2
    print(json.dumps(report, sort_keys=True))
    return 0 if report["record_consistent"] else 2


if __name__ == "__main__":
    raise SystemExit(main())
