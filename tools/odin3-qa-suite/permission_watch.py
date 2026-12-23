"""Classify annotated QA observations offline; no device, image OCR, or policy I/O.

Input v1: "pages" maps the six PAGE_IDS to distinct "open"/"reopen"
windows. Each supplied window has an independently expected frame count and
ordered, inclusive 1-based [first, last, state] runs. "page"/"inline_notice"
mean the expected page was recognized, not just a hit-free legacy matcher.
"loading" is a known transition; "missing"/"unknown" never prove absence.
Optional gaps describe breaks that frame sequence numbers cannot show.
Only a witnessed gate permits an explicit first_open_gate reopen skip.
"""
import argparse
import json
from pathlib import Path

PAGE_IDS = (
    "Armada Control", "Armada Store", "LSFG-VK + SGSR",
    "Vela", "Odin3 NPU Power", "Wine Cellar",
)
GATES = ("legacy_confirm", "collection_access")
LOADED = ("page", "inline_notice")
STATES = GATES + LOADED + ("loading", "missing", "unknown")


def nonnegative_int(value):
    return type(value) is int and value >= 0


def classify_window(window):
    """Return verified findings and gaps for one uninterrupted page attempt."""
    counts = dict.fromkeys(STATES, 0)
    events = dict.fromkeys(GATES, 0)
    issues = []
    if not isinstance(window, dict):
        window = {}
    upper = window.get("expected_frames")
    valid_count = nonnegative_int(upper) and upper > 0
    if not valid_count:
        issues.append("missing_or_invalid_expected_frame_count")
    gaps = window.get("gaps", [])
    if not isinstance(gaps, list) or any(not isinstance(s, str) or not s for s in gaps):
        issues.append("invalid_gaps")
    elif gaps:
        issues.append("unobserved_interval")
    runs = window.get("segments")
    if not isinstance(runs, list):
        issues.append("missing_or_invalid_segments")
        runs = []
    next_frame, last_gate = 1, None
    for segment in runs:
        if not isinstance(segment, list) or len(segment) != 3:
            issues.append("invalid_segment")
            continue
        first, last, kind = segment
        if not (nonnegative_int(first) and nonnegative_int(last)
                and next_frame <= first <= last
                and (not valid_count or last <= upper)):
            issues.append("invalid_or_overlapping_frame_range")
            continue
        if first != next_frame:
            counts["missing"] += first - next_frame
        next_frame = last + 1
        if kind not in STATES:
            kind = "unknown"
        counts[kind] += last - first + 1
        if kind in GATES:
            if last_gate != kind:
                events[kind] += 1
            last_gate = kind
        elif kind not in ("missing", "unknown"):
            # A known different surface ends an episode. A gap alone does
            # not prove a second presentation (the total is a lower bound).
            last_gate = None
    if valid_count:
        counts["missing"] += upper - next_frame + 1
    if counts["missing"]:
        issues.append("missing_frames")
    if counts["unknown"]:
        issues.append("unrecognized_frame_state")
    loaded = any(counts[kind] for kind in LOADED)
    observed = sum(events.values())
    if not loaded and not observed:
        issues.append("expected_page_not_seen")
    status = "UNKNOWN" if issues else "GATE_OBSERVED" if observed else "LOADED_ZERO_GATE"
    return {
        "status": status,
        "loaded": loaded,
        "coverage_complete": not issues,
        "frame_counts": counts,
        "observed_gate_episodes": events,
        "reviewed_inline_notice": window.get("reviewed_inline_notice") is True,
        "issues": sorted(set(issues)),
        "gaps": gaps if isinstance(gaps, list) and all(isinstance(s, str) for s in gaps) else [],
    }


def evaluate(evidence):
    """Evaluate the six-page evidence scope, not product or device acceptance."""
    if not isinstance(evidence, dict):
        evidence = {}
    manifest_issues = []
    if type(evidence.get("schema")) is not int or evidence["schema"] != 1:
        manifest_issues.append("unsupported_schema")
    source = evidence.get("source")
    if not isinstance(source, str) or not source.strip():
        manifest_issues.append("missing_source")
        source = None
    basis = evidence.get("evidence_basis")
    if basis not in ("annotated_frames", "historical_summary_and_records"):
        manifest_issues.append("unrecognized_evidence_basis")
    raw_pages = evidence.get("pages")
    if not isinstance(raw_pages, dict):
        raw_pages = {}
    if set(raw_pages) != set(PAGE_IDS):
        manifest_issues.append("page_set_mismatch")
    legacy = evidence.get("legacy_template")
    if legacy is not None and not (
        isinstance(legacy, dict) and nonnegative_int(legacy.get("frames"))
        and nonnegative_int(legacy.get("suspect_frames"))
        and legacy["suspect_frames"] <= legacy["frames"]
    ):
        manifest_issues.append("invalid_legacy_template_stats")
        legacy = None

    pages, observed, passed = {}, dict.fromkeys(GATES, 0), 0
    complete = not manifest_issues
    for name in PAGE_IDS:
        attempts = raw_pages.get(name)
        if not isinstance(attempts, dict):
            attempts = {}
        opened = classify_window(attempts.get("open"))
        if (attempts.get("reopen") == {"not_attempted": "first_open_gate"}
                and any(opened["observed_gate_episodes"].values())):
            reopened = {"status": "SKIPPED_AFTER_GATE", "coverage_complete": False,
                        "observed_gate_episodes": dict.fromkeys(GATES, 0)}
        else:
            reopened = classify_window(attempts.get("reopen"))
        for result in (opened, reopened):
            for kind, count in result["observed_gate_episodes"].items():
                observed[kind] += count
            complete = complete and result["coverage_complete"]
        if all(r["status"] == "LOADED_ZERO_GATE" for r in (opened, reopened)):
            status = "LOADED_AND_REOPENED_ZERO_GATE"
            passed += 1
        elif any(any(r["observed_gate_episodes"].values()) for r in (opened, reopened)):
            status = "GATE_OBSERVED"
        else:
            status = "UNKNOWN"
        pages[name] = {"status": status, "open": opened, "reopen": reopened}

    total = sum(observed.values())
    full = complete and passed == len(PAGE_IDS) and total == 0
    return {
        "schema": 1,
        "source": source,
        "evidence_basis": basis if isinstance(basis, str) else None,
        "scope": "offline_evidence_replay_only",
        "status": "FAIL" if total else "PASS" if full else "UNKNOWN",
        "pages_loaded_reopened_zero_gate": passed,
        "pages_expected": len(PAGE_IDS),
        "coverage_complete": complete,
        "six_of_six_zero_gate": full,
        "observed_gates": total,
        "observed_gate_episodes_by_type": observed,
        "observed_gate_count_is_lower_bound": not complete,
        "legacy_template": (
            {"frames": legacy["frames"], "suspect_frames": legacy["suspect_frames"]}
            if legacy is not None else None
        ),
        "manifest_issues": manifest_issues,
        "pages": pages,
    }


def unique_keys(pairs):
    out = {}
    for key, value in pairs:
        if key in out:
            raise ValueError("duplicate JSON key: " + key)
        out[key] = value
    return out


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("evidence", type=Path, help="normalized JSON observation manifest")
    parser.add_argument("--out", type=Path, help="new output file; defaults to stdout")
    args = parser.parse_args(argv)
    try:
        evidence = json.loads(args.evidence.read_text(encoding="utf-8-sig"),
                              object_pairs_hook=unique_keys)
        result = evaluate(evidence)
    except (OSError, ValueError) as exc:
        result = evaluate(None)
        result["error"] = "Unavailable or invalid evidence: " + str(exc)
    payload = json.dumps(result, ensure_ascii=False, indent=2) + "\n"
    if args.out is None:
        print(payload, end="")
    else:
        try:
            # Never overwrite an earlier result or any source evidence.
            with args.out.open("x", encoding="utf-8", newline="\n") as output:
                output.write(payload)
        except OSError as exc:
            parser.exit(2, "Cannot create replay output: " + str(exc) + "\n")
    return {"PASS": 0, "FAIL": 1, "UNKNOWN": 2}[result["status"]]


if __name__ == "__main__":
    raise SystemExit(main())
