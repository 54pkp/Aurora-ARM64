"""Offline evidence review. A conditional result applies to one physical block only."""

from collections import Counter
from math import isfinite

from .inputs import NAMES, STAGES, require
from .summary import compare

FEATURES = ("full_suite", "hdr", "controller", "menu", "plugins", "effects", "fallback")
DIRECT = ("native_wayland", "buffer_owner", "presentation", "compositor", "primary", "restored")


def _positive(value):
    return type(value) in (int, float) and isfinite(value) and value > 0


def _arm(row):
    name = row.get("compositor")
    variant = {"enabled": "on", "disabled": "off"}.get(row.get("variant"), row.get("variant"))
    require(name in NAMES and variant in ("stock", "on", "off"), "候选标识无效")
    return f"{name}.{variant}"


def _dominant(data):
    """Every matched observation must be no worse, with a strict gain per rival."""
    flat = {k: tuple(x for row in rows for x in row) for k, rows in data.items()}
    if len(flat) < 2 or len(set(map(len, flat.values()))) != 1:
        return None
    for key, a in flat.items():
        if all(a != b and all(x <= y for x, y in zip(a, b))
               for k, b in flat.items() if k != key):
            return key
    return None


def _balanced(sequence, arms):
    n = len(arms)
    if n < 2 or len(sequence) % n or len(sequence) // n < 3:
        return False
    rows = [sequence[i:i+n] for i in range(0, len(sequence), n)]
    return (all(set(row) == arms for row in rows)
            and all(set(col) == arms and len(set(Counter(col).values())) == 1
                    for col in zip(*rows)))


def _game_ok(game):
    return (isinstance(game, dict) and game.get("scope") == "panel"
            and type(game.get("wl_transform")) is int and game["wl_transform"] == 0
            and all(game.get(k) is True for k in DIRECT))


def _energy(record):
    e = record.get("energy")
    # This must be a separate long steady-state window, never the short menu probe.
    if (not isinstance(e, dict) or e.get("scope") != "whole_system"
            or e.get("window") != "independent_steady"
            or e.get("matched_window") is not True or e.get("controls_verified") is not True
            or not all(_positive(e.get(k)) for k in ("joules", "seconds", "presented"))
            or type(e["presented"]) is not int):
        return None
    return [e["joules"] / e["seconds"], e["joules"] / e["presented"]]


def _timing(r, evidence):
    pace = r.get("pacing", {})
    gaps = [pace.get("long"), r["totals"]["discarded"], r["totals"]["missed_slots"]]
    times = [r.get("opening_ms"), r.get("teardown_ms"),
             pace.get("max_interval_ms"), evidence.get("input_to_photon_ms")]
    if not r["phases"]["menu"]["zero"]:
        times.extend([r.get("sustained_zero_after_close_ms"), r.get("paced_zero_after_close_ms")])
    if not pace.get("interval_ms"):
        return None
    times.extend(pace["interval_ms"][1:])
    for stage in STAGES:
        p = r["phases"][stage]
        if not p.get("interval_ms") or not p.get("latency_ms") or None in p["latency_ms"]:
            return None
        times.extend([*p["interval_ms"][1:], p.get("max_interval_ms")])
        gaps.append(p["long"])
    if (not _positive(evidence.get("input_to_photon_ms")) or evidence.get("physical_input_measurement") is not True
            or any(not p.get("refresh_ns") or 0 in p["refresh_ns"] for p in r["phases"].values())
            or any(x is None for x in times + gaps)):
        return None
    return gaps, times


def _review(group, doc, games, margin_ms):
    c, rows = group["conditions"], group["rows"]
    arms = {_arm(r) for r in rows}
    result = dict(candidates=sorted(arms), paired_rounds=None, gaps=[], choice=None,
                  features_verified=None, games_verified=None, timing_close=None)
    if c["scope"] != "panel":
        return dict(result, status="virtual_only")
    if c["wl_transform"] != 0 or c.get("trace") != "off" or any(a.endswith(".off") for a in arms):
        return dict(result, status="diagnostic_only")
    if doc is None:
        return dict(result, status="order_unknown")

    runs = doc["runs"]
    order = [_arm(r) for r in runs]
    if (len(rows) != len(arms) or "kwin.stock" not in arms or not _balanced(order, arms)
            or any(r["runs"] != len(runs) // len(arms) for r in rows)):
        return dict(result, status="unpaired")
    result["paired_rounds"] = len(runs) // len(arms)
    gaps = result["gaps"]
    records = [r.get("selection", {}) for r in runs]
    require(all(isinstance(e, dict) and isinstance(e.get("features", {}), dict)
                and isinstance(e.get("games", {}), dict) for e in records), "补充证据格式无效")
    for feature in FEATURES:
        if not all(e.get("features", {}).get(feature) is True for e in records):
            gaps.append(feature)
    result["features_verified"] = not gaps
    verified = [all(_game_ok(e.get("games", {}).get(g)) for e in records) for g in games]
    result["games_verified"] = sum(verified)
    if not games or not all(verified):
        gaps.append("per_game_scanout")
        result["missing_game_numbers"] = [i for i, ok in enumerate(verified, 1) if not ok]
    # Match the collector's interruption test, including legacy rows without
    # the flag. A continuous path and a recovered path have different anchors.
    menu_paths = {bool(r["phases"]["menu"]["zero"]) for r in runs}
    if (len(menu_paths) != 1
            or any(p["submitted"] != p["presented"] or p.get("hardware") != p["presented"]
                   for r in runs for p in (r["phases"][s] for s in STAGES))
            or not c.get("panel_timing") or group["unknown"] or not c.get("versions")
            or not c.get("warmup") or c["fps"] != c["output_hz"]
            or not all(c["versions"].get(k) for k in ("client_version", "probe_version"))
            or group.get("kwin_timing_runs") != result["paired_rounds"]
            or any(not r.get("compositor_version") or r["renderer"] in (None, "software")
                   or r["landscape_consistent_runs"] != r["runs"] for r in rows)):
        gaps.append("physical_path")
    # Never infer the execution order, build, or treatment from successful counts.
    ids = [e.get("trial") for e in records]
    if (not all(type(v) is int for v in ids) or ids != list(range(1, len(runs) + 1))
            or not all(e.get("role") == "main" and e.get("controls_verified") is True
                       and e.get("trace") is False for e in records)
            or not all(isinstance(records[0].get(k), str) and records[0][k].strip()
                       and all(e.get(k) == records[0][k] for e in records)
                       for k in ("block", "effect_profile"))):
        gaps.append("matched_setup")
    if gaps:
        return dict(result, status="evidence_missing")

    vectors = {arm: [] for arm in arms}
    for arm, run, e in zip(order, runs, records):
        metrics = _timing(run, e)
        if metrics is None:
            return dict(result, status="timing_missing", gaps=["frame_or_physical_latency"])
        counts, times = metrics
        vectors[arm].append(counts + times)
    # Equality of loss counts is mandatory. A caller must predeclare the time margin.
    if margin_ms is None:
        return dict(result, status="margin_unknown", observed_leader=_dominant(vectors))
    close = all(
        max(col) - min(col) <= (0 if index < len(counts) else margin_ms)
        for paired in zip(*vectors.values()) for index, col in enumerate(zip(*paired)))
    result["timing_close"] = close
    if not close:
        return dict(result, status="timing", choice=_dominant(vectors))
    energy = {arm: [] for arm in arms}
    duration = None
    for arm, e in zip(order, records):
        pair = _energy(e)
        if pair is None or (duration is not None and duration != e["energy"]["seconds"]):
            return dict(result, status="energy_missing", gaps=["matched_system_energy"])
        duration = e["energy"]["seconds"]
        energy[arm].append(pair)
    return dict(result, status="energy", choice=_dominant(energy))


def assess(data, *, games=(), margin_ms=None):
    """Accept compare() output, one archive or a list of documents in trial order."""
    require(margin_ms is None or (type(margin_ms) in (int, float) and isfinite(margin_ms)
                                  and margin_ms >= 0), "接近范围须为非负有限毫秒数")
    require(isinstance(games, (list, tuple)) and all(isinstance(g, str) and g.strip() for g in games)
            and len(set(games)) == len(games), "游戏代号无效或重复")
    docs = data if isinstance(data, list) else [data]
    reduced = len(docs) == 1 and isinstance(docs[0], dict) and "groups" in docs[0]
    report = docs[0] if reduced else compare(docs)
    groups = report["groups"]
    require(isinstance(groups, list) and (groups or report["failures"])
            and all(type(g["source"]) is int
            and g["source"] > 0 and g["conditions"]["scope"] in ("panel", "virtual")
            and g["rows"] for g in groups), "报告分组无效")
    sources = Counter(g["source"] for g in groups)
    failed = {f["source"] for f in report["failures"]}
    cases = []
    for i, group in enumerate(groups, 1):
        source = group["source"]
        doc = None if reduced else docs[source-1]
        if (source in failed or sources[source] != 1 or not isinstance(doc, dict)
                or "runs" not in doc or doc.get("brightness_restored") is not True):
            doc = None
        case = _review(group, doc, games, margin_ms)
        c = group["conditions"]
        # Only fixed, typed display conditions leave the input boundary.
        bits = c.get("rgb_bits")
        require(bits is None or (type(bits) is list and len(bits) == 3
                                 and all(type(b) is int for b in bits)), "位深无效")
        fields = {k: c.get(k) for k in ("output_hz", "wl_transform", "alpha_bits")}
        require(all(v is None or type(v) is int for v in fields.values()), "显示参数无效")
        cases.append(dict(group=i, source=source, scope=c["scope"], rgb_bits=bits, **fields, **case))
    return dict(winner=None, failed_runs=len(report["failures"]), required_games=len(games),
                margin_ms=margin_ms, cases=cases)
