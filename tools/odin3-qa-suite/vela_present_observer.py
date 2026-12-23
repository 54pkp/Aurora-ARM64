#!/usr/bin/env python3
"""Offline target-surface observation from a single Wayland client's wire log.

Compositor feedback proves presentation of a commit, not native/generated origin.
The caller must verify the capture's connection, process, output and provenance.
"""
import argparse
import hashlib
import json
import re
import sys

NS = 1_000_000_000
MAX_BYTES = 8 * 1024 * 1024
U32 = (1 << 32) - 1
HW_FLAGS = 2 | 4  # wp_presentation: HW_CLOCK | HW_COMPLETION
OBJECT = r"[@#](\d+)"
MESSAGE = re.compile(r"^\s*(?:\[\s*[\d.]+\]\s*)?(?:->\s*)?"
                     r"(\w+)" + OBJECT + r"\.(\w+)\((.*)\)\s*$")
HEADER = re.compile(r"^\s*(?:\[\s*[\d.]+\]\s*)?(?:->\s*)?"
                    r"(wl_compositor|wl_surface|wl_display|wl_output|wp_presentation(?:_feedback)?)"
                    r"[@#](\d{1,10})\.")
CREATE = re.compile(r"new id wl_surface" + OBJECT)
REQUEST = re.compile(r"wl_surface" + OBJECT + r"\s*,\s*new id wp_presentation_feedback" + OBJECT)
ATTACH = re.compile(r"wl_buffer" + OBJECT + r"\s*,\s*-?\d+\s*,\s*-?\d+")
SYNC = re.compile(r"wl_output" + OBJECT)
NUMBERS = re.compile(r"\d{1,10}(?:\s*,\s*\d{1,10}){6}")


class Blocked(ValueError):
    """A stable, safe diagnostic; do not echo arbitrary log contents."""


def need(condition, reason):
    if not condition:
        raise Blocked(reason)


def object_id(value):
    need(type(value) is int and 0 < value <= U32, "invalid_object_id")
    return value


def observe(raw, *, surface, presentation, output):
    """Count proven callbacks for one surface, not displays or other clients."""
    for ident in (surface, presentation, output):
        object_id(ident)
    need(len({surface, presentation, output}) == 3, "object_ids_not_distinct")
    need(len(raw) <= MAX_BYTES, "trace_size")
    need(not raw or raw.endswith(b"\n"), "trace_line_truncated")
    seen_surface = clock = started = attached = False
    armed = None
    active = {}
    retired = set()
    times = []
    previous_sequence = None
    commits = dropped = 0
    for line in raw.decode("utf-8", "replace").splitlines():
        match = MESSAGE.fullmatch(line)
        if not match:
            header = HEADER.match(line)
            if header:
                iface, number = header.groups()
                ident = int(number)
                need(not (iface in ("wl_compositor", "wl_display")
                          or iface == "wl_surface" and ident == surface
                          or iface == "wl_output" and ident == output
                          or iface == "wp_presentation" and ident == presentation
                          or iface == "wp_presentation_feedback"
                          and (ident == armed or ident in active or ident in retired)),
                     "malformed_target_event")
            continue
        iface, number, event, args = match.groups()
        if len(number) > 10:
            continue
        ident = int(number)
        if iface == "wl_compositor" and event == "create_surface":
            created = CREATE.fullmatch(args)
            if created and created[1] == str(surface):
                need(not seen_surface, "surface_epoch_changed")
                seen_surface = True
        elif iface == "wl_display" and event == "delete_id":
            if args == str(surface) or args == str(output) or args == str(presentation):
                need(not started, "object_epoch_changed")
            if re.fullmatch(r"\d{1,10}", args):
                removed = int(args)
                need(removed != armed and removed not in active, "feedback_deleted_before_resolution")
                retired.discard(removed)
        elif iface == "wl_output" and ident == output and event == "release":
            need(not started, "output_epoch_changed")
        elif iface == "wp_presentation":
            if ident == presentation and event == "clock_id":
                need(not clock and args == "1", "not_single_linux_monotonic_clock")
                clock = True
            if ident == presentation and event == "destroy":
                raise Blocked("presentation_epoch_changed")
            if event == "feedback":
                request = REQUEST.fullmatch(args)
                if request is None:
                    need(not started or ident != presentation, "malformed_feedback_request")
                    continue
                owner, fid = request.groups()
                need(len(fid) <= 10, "invalid_object_id")
                fid = object_id(int(fid))
                need(fid != armed and fid not in active and fid not in retired, "feedback_id_live")
                if owner == str(surface):
                    need(ident == presentation and clock and seen_surface, "unbound_feedback_request")
                    need(armed is None, "multiple_feedback_for_commit")
                    started = True
                    armed = fid
        elif iface == "wl_surface" and ident == surface:
            if event == "destroy":
                raise Blocked("surface_epoch_changed")
            if event == "attach":
                attached = ATTACH.fullmatch(args) is not None
                need(attached or not started, "unmapped_or_unproven_buffer")
            if event == "commit":
                if started:
                    need(seen_surface and attached and armed is not None, "unobserved_target_commit")
                    commits += 1
                    active[armed] = (commits, False)
                    armed = None
                attached = False
        elif iface == "wp_presentation_feedback":
            need(ident != armed and ident not in retired, "feedback_outside_commit")
            if ident not in active:
                continue
            commit, seen_output = active[ident]
            if event == "sync_output":
                sync = SYNC.fullmatch(args)
                need(not seen_output and sync is not None and sync[1] == str(output),
                     "output_not_unambiguous")
                active[ident] = (commit, True)
                continue
            need(event in ("presented", "discarded"), "unknown_feedback_event")
            del active[ident]
            retired.add(ident)
            if event == "discarded":
                need(not args, "malformed_discard")
                dropped += 1
                continue
            need(seen_output and NUMBERS.fullmatch(args), "unbound_or_malformed_presented")
            sh, sl, nano, _refresh, qh, ql, flags = map(int, args.split(","))
            need(max(sh, sl, nano, _refresh, qh, ql, flags) <= U32 and nano < NS
                 and flags & HW_FLAGS == HW_FLAGS, "not_hardware_feedback")
            stamp = ((sh << 32) | sl) * NS + nano
            sequence = (qh << 32) | ql
            need(not times or (commit > times[-1][0] and stamp > times[-1][1]
                               and sequence > previous_sequence), "duplicate_or_reordered_present")
            times.append((commit, stamp))
            previous_sequence = sequence

    need(seen_surface and clock and started, "target_feedback_not_observed")
    need(armed is None and not active and not attached, "trace_not_drained")
    need(commits == dropped + len(times) and len(times) >= 3, "insufficient_target_feedback")
    duration_ns = times[-1][1] - times[0][1]
    need(2 * NS <= duration_ns <= 30 * NS, "present_window_duration")
    need(all(b[1] - a[1] <= NS for a, b in zip(times, times[1:])), "present_window_gap")
    return dict(status="TIMING_ONLY", p09a09="BLOCKED", reason="frame_origin_unobserved",
                trace_sha256=hashlib.sha256(raw).hexdigest(), target_surface_commits=commits,
                target_hardware_presentations=len(times), target_discarded=dropped,
                window_ns=duration_ns, target_generated_frames_presented=None)


def id_arg(value):
    if not re.fullmatch(r"[1-9]\d{0,9}", value) or int(value) > U32:
        raise argparse.ArgumentTypeError("expected a positive uint32 Wayland object ID")
    return int(value)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--surface", type=id_arg, required=True, help="target wl_surface object ID")
    parser.add_argument("--presentation", type=id_arg, required=True, help="wp_presentation object ID")
    parser.add_argument("--output", type=id_arg, required=True, help="same client wl_output object ID")
    args = parser.parse_args()
    try:
        if sys.stdin.isatty():
            raise Blocked("expected_trace_on_stdin")
        result = observe(sys.stdin.buffer.read(MAX_BYTES + 1), **vars(args))
    except (Blocked, OSError) as exc:
        reason = str(exc) if isinstance(exc, Blocked) else "trace_read_error"
        result = dict(status="BLOCKED", p09a09="BLOCKED", reason=reason,
                      target_generated_frames_presented=None)
        print(json.dumps(result, sort_keys=True))
        return 2
    print(json.dumps(result, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
