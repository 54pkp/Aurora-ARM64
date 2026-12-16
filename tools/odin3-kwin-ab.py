#!/usr/bin/env python3
"""Offline KWin Game Mode config generator & Sway-vs-KWin direct-scanout A/B parity tool.

Matches the `odin3-scanout-ab-v1` schema implemented in `apps/desktop/src/odin_kwin.rs`
and consumes existing Sway panel summaries from `docs/odin3-internal-panel.json`.
Read-only / offline: never touches live KMS devices, Plasma configs, Steam, or network.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any

SCHEMA = "odin3-scanout-ab-v1"
PANEL_WIDTH = 1080
PANEL_HEIGHT = 1920


def build_dsi1_output_config(
    *,
    hz: int = 120,
    reverse: bool = False,
    virtual: bool = False,
    hdr: bool = False,
    vrr: bool = False,
    allow_tearing: bool = False,
    brightness: float | None = None,
) -> list[dict[str, Any]]:
    """Build KWin 6.8 `kwinoutputconfig.json` for Odin 3 DSI-1 (or Virtual-0)."""
    if hz not in (60, 120):
        raise ValueError(f"unsupported refresh rate: {hz}")
    if brightness is not None and not (0.0 < brightness <= 1.0):
        raise ValueError(f"invalid brightness: {brightness}")

    transform = "Rotated90" if reverse else "Rotated270"
    refresh_mhz = hz * 1000
    if virtual:
        mode: dict[str, Any] = {
            "basic": {
                "width": PANEL_WIDTH,
                "height": PANEL_HEIGHT,
                "refreshRate": refresh_mhz,
            },
            "flags": 10 if hz == 120 else 1,
        }
    else:
        mode = {
            "width": PANEL_WIDTH,
            "height": PANEL_HEIGHT,
            "refreshRate": refresh_mhz,
        }

    output: dict[str, Any] = {
        "connectorName": "Virtual-0" if virtual else "DSI-1",
        "autoRotation": "Never",
        "scale": 1.0,
        "transform": transform,
        "mode": mode,
        "vrrPolicy": "Automatic" if vrr else "Never",
        "highDynamicRange": hdr,
        "wideColorGamut": hdr,
        "allowTearing": allow_tearing,
    }
    if virtual and hz != 60:
        output["customModes"] = [mode]
    if brightness is not None:
        output["brightness"] = brightness

    layout = {
        "enabled": True,
        "outputIndex": 0,
        "position": {"x": 0, "y": 0},
        "priority": 0,
        "replicationSource": "",
    }
    return [
        {"name": "outputs", "data": [output]},
        {"name": "setups", "data": [{"lidClosed": False, "outputs": [layout]}]},
    ]


def normalize_sway_panel_run(run: dict[str, Any]) -> dict[str, Any]:
    """Convert one `docs/odin3-internal-panel.json` Sway run into `odin3-scanout-ab-v1`."""
    compositor = run.get("compositor")
    if compositor not in ("sway", "sway-vk", "kwin"):
        raise ValueError(f"unsupported compositor: {compositor!r}")
    if "phases" not in run or "totals" not in run:
        raise ValueError("incomplete run record (missing phases or totals)")

    full = run["phases"]["full"]
    verdict = full["verdict"]
    if verdict == "primary-consistent":
        scanout_state = "direct_scanout_active"
    elif verdict in ("no-zero-copy", "overlay-present", "blended"):
        scanout_state = "gpu_composited"
    elif verdict == "intermittent":
        scanout_state = "intermittent"
    else:
        scanout_state = "unconfirmed"

    totals = run["totals"]
    discarded = int(totals.get("discarded", 0))
    timed_out = int(totals.get("timed_out", 0))
    pss_list = [x for x in run.get("pss_kib", []) if isinstance(x, int)]
    interval = full["interval_ms"]

    return {
        "schema": SCHEMA,
        "compositor": compositor,
        "variant": run.get("variant", "stock"),
        "scope": "panel",
        "output": "DSI-1",
        "output_hz": int(run["output_hz"]),
        "pre_rotated": bool(run["pre_rotated"]),
        "scanout_state": scanout_state,
        "direct_scanout_active": scanout_state == "direct_scanout_active",
        "verdict": verdict,
        "frame_time_ms": {
            "p50_ms": interval[0],
            "p95_ms": interval[1],
            "p99_ms": interval[2],
            "max_ms": full.get("max_interval_ms"),
        },
        "frames": {
            "submitted": int(totals["submitted"]),
            "presented": int(totals["presented"]),
            "dropped": discarded + timed_out,
            "discarded": discarded,
            "timed_out": timed_out,
            "missed_slots": int(totals.get("missed_slots", 0)),
            "zero_copy": int(totals.get("zero_copy", 0)),
            "hardware": min(int(totals.get("hw_clock", 0)), int(totals.get("hw_completion", 0))),
            "vsync": int(totals.get("vsync", 0)),
            "long_intervals": sum(int(run["phases"][k].get("long", 0)) for k in ("full", "menu", "resumed")),
        },
        "metrics": {
            "power_watts": None,
            "cpu_one_core_pct": run.get("cpu_one_core_pct"),
            "gpu_busy_pct": None,
            "compositor_pss_kib": max(pss_list) if pss_list else None,
        },
        "display_flags": {
            "hdr_requested": False,
            "hdr_active": None,
            "hdr_metadata_property": None,
            "plane_color_pipeline": None,
            "vrr_requested": False,
            "vrr_active": None,
            "tearing_allowed": False,
        },
    }


def _diff(a: float | None, b: float | None) -> float | None:
    if a is None or b is None:
        return None
    return round(b - a, 3)


def compare_ab(sway: dict[str, Any], kwin: dict[str, Any]) -> dict[str, Any]:
    """Compare a normalized Sway baseline against a KWin `odin3-scanout-ab-v1` report."""
    comparable = (
        sway.get("schema") == SCHEMA
        and kwin.get("schema") == SCHEMA
        and sway.get("scope") == kwin.get("scope")
        and sway.get("output_hz") == kwin.get("output_hz")
        and sway.get("pre_rotated") == kwin.get("pre_rotated")
    )
    pair = (sway.get("scanout_state"), kwin.get("scanout_state"))
    parity_map = {
        ("direct_scanout_active", "direct_scanout_active"): "both_direct",
        ("direct_scanout_active", "gpu_composited"): "sway_only",
        ("gpu_composited", "direct_scanout_active"): "kwin_only",
        ("gpu_composited", "gpu_composited"): "neither_direct",
    }
    sf, kf = sway["frame_time_ms"], kwin["frame_time_ms"]
    sm, km = sway["metrics"], kwin["metrics"]
    return {
        "schema": SCHEMA,
        "comparable": comparable,
        "baseline_compositor": sway["compositor"],
        "candidate_compositor": kwin["compositor"],
        "output_hz": kwin["output_hz"],
        "scanout_parity": parity_map.get(pair, "unconfirmed"),
        "p50_delta_ms": _diff(sf.get("p50_ms"), kf.get("p50_ms")),
        "p95_delta_ms": _diff(sf.get("p95_ms"), kf.get("p95_ms")),
        "p99_delta_ms": _diff(sf.get("p99_ms"), kf.get("p99_ms")),
        "dropped_delta": int(kwin["frames"]["dropped"]) - int(sway["frames"]["dropped"]),
        "power_delta_watts": _diff(sm.get("power_watts"), km.get("power_watts")),
        "cpu_delta_pct": _diff(sm.get("cpu_one_core_pct"), km.get("cpu_one_core_pct")),
        "gpu_delta_pct": _diff(sm.get("gpu_busy_pct"), km.get("gpu_busy_pct")),
    }


def _self_test() -> None:
    cfg = build_dsi1_output_config(hz=120, hdr=True, vrr=False)
    out = cfg[0]["data"][0]
    assert out["connectorName"] == "DSI-1"
    assert out["transform"] == "Rotated270"
    assert out["mode"] == {"width": 1080, "height": 1920, "refreshRate": 120000}
    assert out["scale"] == 1.0

    sway_sample = {
        "compositor": "sway-vk",
        "variant": "on",
        "pre_rotated": False,
        "output_hz": 120,
        "totals": {
            "submitted": 600,
            "presented": 598,
            "discarded": 2,
            "timed_out": 0,
            "missed_slots": 0,
            "zero_copy": 362,
            "vsync": 598,
            "hw_clock": 598,
            "hw_completion": 598,
        },
        "phases": {
            "full": {"interval_ms": [8.322, 8.326, 8.327], "verdict": "primary-consistent", "long": 0},
            "menu": {"interval_ms": [8.322, 8.326, 8.328], "verdict": "no-zero-copy", "long": 0},
            "resumed": {"interval_ms": [8.322, 8.326, 8.327], "verdict": "primary-consistent", "long": 0},
        },
        "cpu_one_core_pct": 1.43,
        "pss_kib": [53700],
    }
    sway_norm = normalize_sway_panel_run(sway_sample)
    kwin_norm = dict(sway_norm, compositor="kwin", variant="stock")
    ab = compare_ab(sway_norm, kwin_norm)
    assert ab["comparable"] is True
    assert ab["scanout_parity"] == "both_direct"
    assert ab["p99_delta_ms"] == 0.0
    print(json.dumps({"self_test": "ok", "schema": SCHEMA}))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_cfg = sub.add_parser("output-config", help="Emit standalone KWin DSI-1 / Virtual-0 config JSON")
    p_cfg.add_argument("--hz", type=int, choices=(60, 120), default=120)
    p_cfg.add_argument("--reverse", action="store_true")
    p_cfg.add_argument("--virtual", action="store_true")
    p_cfg.add_argument("--hdr", action="store_true")
    p_cfg.add_argument("--vrr", action="store_true")
    p_cfg.add_argument("--allow-tearing", action="store_true")

    p_ab = sub.add_parser("compare", help="Compare Sway baseline JSON against KWin telemetry JSON")
    p_ab.add_argument("sway_json", type=Path)
    p_ab.add_argument("kwin_json", type=Path)
    p_ab.add_argument("--run-index", type=int, default=0, help="Run index if sway_json is a panel archive")

    sub.add_parser("self-test", help="Run built-in offline schema self-test")

    args = parser.parse_args(argv)
    if args.cmd == "self-test":
        _self_test()
        return 0
    if args.cmd == "output-config":
        doc = build_dsi1_output_config(
            hz=args.hz,
            reverse=args.reverse,
            virtual=args.virtual,
            hdr=args.hdr,
            vrr=args.vrr,
            allow_tearing=args.allow_tearing,
        )
        print(json.dumps(doc, indent=2))
        return 0

    sway_raw = json.loads(args.sway_json.read_text(encoding="utf-8"))
    if "runs" in sway_raw:
        sway_report = normalize_sway_panel_run(sway_raw["runs"][args.run_index])
    elif sway_raw.get("schema") == SCHEMA:
        sway_report = sway_raw
    else:
        sway_report = normalize_sway_panel_run(sway_raw)

    kwin_report = json.loads(args.kwin_json.read_text(encoding="utf-8"))
    print(json.dumps(compare_ab(sway_report, kwin_report), indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
