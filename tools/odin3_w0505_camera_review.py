#!/usr/bin/env python3
"""W05.05 offline physical-contact-to-panel-light annotation review.

Never controls a device or promotes a QA row. The original clip and the
operator's annotations still need independent human/provenance review.
"""
import argparse
from fractions import Fraction
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import sys

MAX_JSON = 256 * 1024
MAX_CLIP = 2 * 1024**3
SHA256 = re.compile(r"[0-9a-f]{64}")
REVISION = re.compile(r"[0-9a-f]{40}|[0-9a-f]{64}")


class Blocked(ValueError):
    """Stable diagnostic without echoing private filenames or input data."""


def need(ok, reason):
    if not ok:
        raise Blocked(reason)


def integer(value, low, high, reason):
    need(type(value) is int and low <= value <= high, reason)
    return value


def obj(value, fields, reason):
    need(type(value) is dict and set(value) == set(fields.split()), reason)
    return value


def digest(value, pattern=SHA256):
    need(type(value) is str and pattern.fullmatch(value), "invalid_digest")
    return value


def unique_pairs(pairs):
    result = {}
    for key, value in pairs:
        need(key not in result, "duplicate_json_key")
        result[key] = value
    return result


def reject_constant(_):
    raise Blocked("nonfinite_json")


def bounded_integer(token):
    need(len(token) <= 24, "json_integer_range")
    return int(token)


def parse(raw):
    need(type(raw) is bytes and len(raw) <= MAX_JSON, "packet_size")
    try:
        return json.loads(raw.decode("utf-8"), object_pairs_hook=unique_pairs,
                          parse_constant=reject_constant, parse_int=bounded_integer)
    except Blocked:
        raise
    except (ValueError, UnicodeError, RecursionError) as exc:
        raise Blocked("packet_invalid") from exc


def plan(raw):
    doc = obj(parse(raw), "schema feature trials timeout_ms build workload output "
              "resolution refresh_mhz direct_scanout frame_interpolation", "plan_fields")
    need(type(doc["schema"]) is int and doc["schema"] == 1 and doc["feature"] == "W05.05",
         "plan_schema")
    integer(doc["trials"], 20, 200, "plan_trials")
    integer(doc["timeout_ms"], 100, 5000, "plan_timeout")
    digest(doc["build"], REVISION)
    need(doc["workload"] in ("home_focus", "dedicated_input_fixture"), "workload")
    need(doc["output"] in ("internal_panel", "external_monitor"), "output")
    res = doc["resolution"]
    need(type(res) is list and len(res) == 2, "resolution")
    for dim in res:
        integer(dim, 1, 16384, "resolution")
    integer(doc["refresh_mhz"], 10000, 500000, "refresh")
    for field in ("direct_scanout", "frame_interpolation"):
        need(type(doc[field]) is bool, "display_path_unknown")
    return doc


def integrity(path, limit, extensions):
    """Read explicit local regular files only. Reject links and changing files."""
    path = Path(path).absolute()
    need(path.suffix.lower() in extensions, "file_type")
    for entry in (path, *path.parents):
        st = entry.lstat()
        need(not stat.S_ISLNK(st.st_mode) and
             not (getattr(st, "st_file_attributes", 0) & 0x400), "file_link")
    before = path.lstat()
    need(stat.S_ISREG(before.st_mode) and 0 < before.st_size <= limit, "file_size_or_type")

    def identity(s):
        return s.st_dev, s.st_ino, s.st_size, s.st_mtime_ns, s.st_ctime_ns

    sha, total, packet = hashlib.sha256(), 0, bytearray()
    with path.open("rb") as stream:
        need(identity(before) == identity(os.fstat(stream.fileno())), "file_changed")
        while True:
            chunk = stream.read(1024 * 1024)
            if not chunk:
                break
            total += len(chunk)
            need(total <= limit, "file_size_or_type")
            sha.update(chunk)
            if limit == MAX_JSON:
                packet.extend(chunk)
        need(identity(before) == identity(os.fstat(stream.fileno())), "file_changed")
    need(total == before.st_size and identity(before) == identity(path.lstat()), "file_changed")
    return bytes(packet), total, sha.hexdigest()


def outward(value, upper):
    # Keep endpoints outward-rounded to microseconds, even with fractional FPS.
    us = value * 1000
    n = -(-us.numerator // us.denominator) if upper else us.numerator // us.denominator
    return n / 1000


def rank(values, percent):
    return sorted(values)[(len(values) * percent + 99) // 100 - 1]


def review(plan_raw, observation_raw, *, clip_bytes, clip_sha256):
    p = plan(plan_raw)
    o = obj(parse(observation_raw), "schema provenance plan_sha256 clip_bytes clip_sha256 "
            "camera conditions attempts", "observation_fields")
    need(type(o["schema"]) is int and o["schema"] == 1, "observation_schema")
    need(o["provenance"] in ("physical_camera", "synthetic"), "physical_camera_required")
    need(digest(o["plan_sha256"]) == hashlib.sha256(plan_raw).hexdigest(), "plan_mismatch")
    need(integer(o["clip_bytes"], 1, MAX_CLIP, "clip_size") == clip_bytes and
         digest(o["clip_sha256"]) == digest(clip_sha256), "clip_mismatch")
    c = obj(o["camera"], "fps_milli timebase_ppm alignment_uncertainty_us calibration_sha256 "
            "frame_count constant_rate_no_drops single_continuous original_not_interpolated "
            "physical_contact_marker same_frame_panel_light", "camera_fields")
    fps = integer(c["fps_milli"], 240000, 5000000, "camera_fps")
    ppm = integer(c["timebase_ppm"], 1, 10000, "clock_calibration")
    uncertainty = integer(c["alignment_uncertainty_us"], 1, 5000, "alignment_uncertainty")
    digest(c["calibration_sha256"])
    frames = integer(c["frame_count"], 1, 100000000, "frame_count")
    for k in ("constant_rate_no_drops", "single_continuous", "original_not_interpolated",
              "physical_contact_marker", "same_frame_panel_light"):
        need(c[k] is True, "camera_evidence_missing")
    q = obj(o["conditions"], "build workload output resolution refresh_mhz direct_scanout "
            "frame_interpolation unchanged_setup all_attempts_annotated", "condition_fields")
    for k in ("build", "workload", "output", "resolution", "refresh_mhz",
              "direct_scanout", "frame_interpolation"):
        need(type(q[k]) is type(p[k]) and q[k] == p[k], "condition_mismatch")
    need(all(type(x) is int for x in q["resolution"]), "condition_mismatch")
    need(q["unchanged_setup"] is True and q["all_attempts_annotated"] is True, "setup_or_trials")
    need(type(o["attempts"]) is list and len(o["attempts"]) == p["trials"], "attempt_count")

    # A conservative interval, not an exact timestamp: each onset is bracketed
    # by two consecutive camera frames. Calibration covers clock and relative
    # contact marker/exposure/readout uncertainty; no compositor proxy accepted.
    period = Fraction(1000000, fps)
    shortest = period * Fraction(1000000 - ppm, 1000000)
    longest = period * Fraction(1000000 + ppm, 1000000)
    err = Fraction(uncertainty, 1000)
    lower, upper = [], []
    previous_last, misses = -1, 0
    for expected, a in enumerate(o["attempts"], 1):
        a = obj(a, "id window_first window_last contact_before contact_first "
                "display_before display_first", "attempt_fields")
        need(type(a["id"]) is int and a["id"] == expected, "attempt_order")
        start = integer(a["window_first"], 0, frames - 1, "trial_window")
        end = integer(a["window_last"], start, frames - 1, "trial_window")
        before = integer(a["contact_before"], start, end, "contact_bracket")
        pressed = integer(a["contact_first"], start, end, "contact_bracket")
        need(start > previous_last and pressed == before + 1, "trial_overlap_or_contact_gap")
        previous_last = end
        if a["display_first"] is None:
            need(a["display_before"] is None, "display_bracket")
            # Even with clock/alignment uncertainty, a miss must be observed
            # throughout the predeclared response window.
            need((end - pressed - 1) * shortest - err >= p["timeout_ms"], "miss_window_short")
            misses += 1
            continue
        old = integer(a["display_before"], start, end, "display_bracket")
        changed = integer(a["display_first"], start, end, "display_bracket")
        need(changed == old + 1 and changed >= pressed, "display_gap_or_precontact")
        delta = changed - pressed
        lo = max(Fraction(0), (delta - 1) * shortest - err)
        hi = (delta + 1) * longest + err
        if hi > p["timeout_ms"]:
            # An interval straddling the cutoff is not a successful trial.
            misses += 1
        else:
            lower.append(lo)
            upper.append(hi)

    result = dict(feature="W05.05", acceptance="BLOCKED", status="ANNOTATION_REVIEW",
                  provenance=o["provenance"], plan_sha256=o["plan_sha256"],
                  clip_sha256=clip_sha256, calibration_sha256=c["calibration_sha256"],
                  build=p["build"], workload=p["workload"], output=p["output"],
                  resolution=p["resolution"], refresh_mhz=p["refresh_mhz"],
                  direct_scanout=p["direct_scanout"], frame_interpolation=p["frame_interpolation"],
                  planned_trials=p["trials"], bounded_trials=len(lower), missed_or_uncertain=misses,
                  interval_ms=None,
                  manual_review=["pre_registration_and_all_attempts", "original_camera_and_frame_annotations",
                                 "contact_marker_calibration_and_panel_identity", "matched_conditions"])
    if misses:
        result["status"] = "INCOMPLETE_TRIALS"
    else:
        result["interval_ms"] = {
            "p%d" % percent: [outward(rank(lower, percent), False),
                              outward(rank(upper, percent), True)]
            for percent in (50, 95, 99, 100)
        }
        if o["provenance"] == "synthetic":
            result["status"] = "SYNTHETIC_ONLY"
    return result


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--plan", required=True, help="pre-registered JSON plan")
    parser.add_argument("--observations", required=True, help="clip annotation JSON")
    parser.add_argument("--clip", required=True, help="explicit local original MP4 or MOV")
    args = parser.parse_args(argv)
    try:
        plan_raw, _, _ = integrity(args.plan, MAX_JSON, {".json"})
        observation_raw, _, _ = integrity(args.observations, MAX_JSON, {".json"})
        # Reject malformed plans and observations before hashing a large clip.
        plan(plan_raw)
        parse(observation_raw)
        _, size, sha = integrity(args.clip, MAX_CLIP, {".mp4", ".mov"})
        result = review(plan_raw, observation_raw, clip_bytes=size, clip_sha256=sha)
        rc = 2 if result["missed_or_uncertain"] else 0
    except (Blocked, OSError) as exc:
        result = dict(feature="W05.05", acceptance="BLOCKED", status="UNUSABLE_EVIDENCE",
                      reason=str(exc) if isinstance(exc, Blocked) else "file_unavailable")
        rc = 2
    print(json.dumps(result, ensure_ascii=True, allow_nan=False, sort_keys=True))
    return rc


if __name__ == "__main__":
    sys.exit(main())
