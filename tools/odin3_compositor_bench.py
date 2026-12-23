#!/usr/bin/env python3
"""Real-hardware compositor telemetry & A/B benchmark tool for AYN Odin 3.

Supports AYN Odin 3's 1080x1920 native portrait DSI panel rotated 270 degrees
to 1920x1080 landscape (60 / 120 Hz) across Sway Vulkan, KWin Wayland, and
Gamescope. Uses Python 3 stdlib only and operates strictly read-only.

Modes:
  --collect   Poll odin3-planes, qcom-battmgr uevent, thermal zones, and ps
              to produce a schema v1 JSON telemetry report.
  --compare   Compare two or more JSON reports side-by-side in Markdown and
              emit a data-driven verdict following the rubric:
              Functionality completeness > Frametime & latency > Lower power consumption.
"""

from __future__ import annotations

import argparse
import csv
import datetime as dt
import errno
import json
import math
import os
import re
import stat
import struct
import subprocess
import sys
import threading
import time
from bisect import bisect_left, bisect_right
from collections import Counter
from pathlib import Path
from typing import Any, Sequence

try:
    import fcntl
except ImportError:  # pragma: no cover - non-POSIX platforms (e.g. Windows)
    fcntl = None  # type: ignore[assignment]

SCHEMA_VERSION = 1

# AYN Odin 3 native portrait DSI panel rotated 270 deg to landscape.
DRM_MODE_ROTATE_0 = 1
DRM_MODE_ROTATE_270 = 8
LANDSCAPE_BUFFER = [1920, 1080]
PORTRAIT_PANEL = [1080, 1920]

# qcom-battmgr (qcom,sm8750-pmic-glink) bogus POWER_NOW guard thresholds.
IDLE_VI_THRESHOLD_W = 0.05
BOGUS_POWER_THRESHOLD_W = 20.0
BOGUS_POWER_RATIO = 4.0

# A/B comparison tie tolerances for rubric tier promotion.
FRAMETIME_DROP_TIE_PCT = 0.5
FRAMETIME_P99_TIE_MS = 1.0
POWER_TIE_W = 0.2

# Comparison needs at least one interval per percentile for P99, and collection
# durations may differ slightly because they are measured wall-clock times.
MIN_COMPARE_FRAME_INTERVALS = 100
COMPARE_DURATION_REL_TOL = 0.05

# "source" keeps the collection method; semantics describes what the samples measured.
_CSV_NS_SEMANTICS = {"vblank_ns": "vblank", "presented_ns": "present"}
_NATIVE_FRAME_SEMANTICS = {
    "drm_vblank_ioctl": "vblank",
    "sysfs_drm_vblank": "vblank",
    "planes_fb_changes": "fb_change",
}
_IMPORTED_FRAME_SOURCES = {"csv", "frametime_log"}
_CAPTURE_CLOCK = "CLOCK_MONOTONIC"
_MAX_CAPTURE_HEARTBEAT_NS = 1_000_000_000

# Linux DRM WAIT_VBLANK ioctl constants (<drm/drm.h>, <asm-generic/ioctl.h>).
DRM_IOCTL_BASE = ord("d")
DRM_VBLANK_RELATIVE = 0x1
DRM_VBLANK_HIGH_CRTC_SHIFT = 1
DRM_VBLANK_HIGH_CRTC_MASK = 0x0000003E
DRM_VBLANK_SECONDARY = 0x20000000
DRM_WAIT_VBLANK_STRUCT_FMT = "@IIll"
DRM_WAIT_VBLANK_STRUCT_SIZE = struct.calcsize(DRM_WAIT_VBLANK_STRUCT_FMT)
DRM_IOCTL_WAIT_VBLANK = (
    (3 << 30)
    | (DRM_WAIT_VBLANK_STRUCT_SIZE << 16)
    | (DRM_IOCTL_BASE << 8)
    | 0x3A
)
DEFAULT_DRI_DEVICES: tuple[str, ...] = ("/dev/dri/card0", "/dev/dri/card1")
DEFAULT_SYSFS_VBLANK_PATHS: tuple[str, ...] = (
    "/sys/kernel/debug/dri/0/vblank",
    "/sys/kernel/debug/dri/1/vblank",
    "/sys/class/drm/card0/device/drm_vblank",
    "/sys/class/drm/card1/device/drm_vblank",
)

COMPOSITOR_PROC_ALIASES: dict[str, tuple[str, ...]] = {
    "sway": ("sway", "sway-odin3", "aurora-sway"),
    "sway-vulkan": ("sway", "sway-odin3", "aurora-sway"),
    "sway_vulkan": ("sway", "sway-odin3", "aurora-sway"),
    "sway-gles2": ("sway", "sway-odin3", "aurora-sway"),
    "kwin": ("kwin_wayland", "kwin_wayland_wrapper"),
    "kwin_wayland": ("kwin_wayland", "kwin_wayland_wrapper"),
    "kwin-wayland": ("kwin_wayland", "kwin_wayland_wrapper"),
    "gamescope": ("gamescope", "gamescope-wl"),
}

EXCLUDED_THERMAL_TOKENS = (
    "battery",
    "bms",
    "pmic",
    "charger",
    "chg",
    "usb",
    "wifi",
    "wlan",
    "modem",
    "camera",
    "cam",
    "skin",
    "xo-therm",
    "xo_therm",
    "ddr",
    "npu",
    "nsp",
    "display",
    "panel",
    "nvme",
)


def _norm_dim_pair(value: Any) -> list[int] | None:
    """Normalize a 2-element dimension sequence into [int, int] or None."""
    if not isinstance(value, (list, tuple)) or len(value) != 2:
        return None
    w, h = value
    if isinstance(w, bool) or isinstance(h, bool):
        return None
    try:
        wi, hi = int(w), int(h)
    except (TypeError, ValueError):
        return None
    if wi <= 0 or hi <= 0:
        return None
    return [wi, hi]


def classify_plane_sample(sample: dict[str, Any]) -> str:
    """Classify a single odin3-planes DRM plane sample.

    Returns:
        - "hardware_direct_scanout": rotation_mask == 8, buffer == [1920, 1080],
          and destination == [1080, 1920] (MDP hardware-rotated direct scanout).
        - "gpu_rotated_composite": rotation_mask == 1 and buffer == [1080, 1920].
        - "other_scanout": any other valid plane sample.
    """
    if not isinstance(sample, dict):
        return "other_scanout"

    if sample.get("stable") is False:
        return "other_scanout"

    plane_type = sample.get("type")
    if plane_type is not None and str(plane_type).strip().lower() != "primary":
        return "other_scanout"

    if sample.get("crtc") == 0 or sample.get("fb") == 0:
        return "other_scanout"

    raw_rot = sample.get("rotation_mask")
    if isinstance(raw_rot, bool) or raw_rot is None:
        return "other_scanout"
    try:
        rotation_mask = int(raw_rot)
    except (TypeError, ValueError):
        return "other_scanout"

    buf = _norm_dim_pair(sample.get("buffer"))
    dest = _norm_dim_pair(sample.get("destination"))

    if (
        rotation_mask == DRM_MODE_ROTATE_270
        and buf == LANDSCAPE_BUFFER
        and dest == PORTRAIT_PANEL
    ):
        return "hardware_direct_scanout"

    if rotation_mask == DRM_MODE_ROTATE_0 and buf == PORTRAIT_PANEL:
        return "gpu_rotated_composite"

    return "other_scanout"


def parse_planes_output(raw: str) -> list[dict[str, Any]]:
    """Parse NDJSON or JSON-array stdout from odin3-planes."""
    text = raw.strip()
    if not text:
        return []
    if text.startswith("["):
        try:
            parsed = json.loads(text)
        except json.JSONDecodeError:
            return []
        if not isinstance(parsed, list):
            return []
        return [item for item in parsed if isinstance(item, dict)]

    records: list[dict[str, Any]] = []
    for line in text.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            item = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(item, dict):
            records.append(item)
    return records


def select_primary_panel_plane(
    records: Sequence[dict[str, Any]],
) -> tuple[dict[str, Any] | None, bool]:
    """Select the active primary plane for the internal panel CRTC.

    Returns (primary_plane_or_None, has_active_overlay_on_same_crtc).
    """
    active = [
        rec
        for rec in records
        if rec.get("crtc", 0) not in (0, None) and rec.get("fb", 0) not in (0, None)
    ]
    if not active:
        return None, False

    panel_crtcs = {rec["panel_crtc"] for rec in active if rec.get("panel_crtc")}
    if len(panel_crtcs) == 1:
        target_crtc = next(iter(panel_crtcs))
    else:
        target_crtc = active[0].get("crtc")

    primaries: list[dict[str, Any]] = []
    has_overlay = False
    for rec in active:
        if rec.get("crtc") != target_crtc:
            continue
        kind = str(rec.get("type", "")).strip().lower()
        if kind == "primary":
            primaries.append(rec)
        elif kind == "overlay":
            has_overlay = True

    if not primaries:
        return None, has_overlay
    return primaries[0], has_overlay


def _percentile(sorted_values: Sequence[float], pct: float) -> float:
    """Linear-interpolated percentile over a non-empty sorted sequence."""
    n = len(sorted_values)
    if n == 1:
        return float(sorted_values[0])
    rank = (pct / 100.0) * (n - 1)
    lo = math.floor(rank)
    hi = math.ceil(rank)
    if lo == hi:
        return float(sorted_values[lo])
    frac = rank - lo
    return float(sorted_values[lo] + (sorted_values[hi] - sorted_values[lo]) * frac)


def compute_frametime_stats(timestamps_ns: Sequence[int], target_hz: float) -> dict[str, Any]:
    """Compute frametime percentiles and dropped-frame stats from nanosecond timestamps.

    Frame intervals are computed in milliseconds between strictly increasing
    timestamps. A frame interval is counted as dropped when it exceeds
    `1.5 * (1000.0 / target_hz)`.
    """
    intervals_ms: list[float] = []
    first_ns: int | None = None
    prev_ns: int | None = None
    for raw_ts in timestamps_ns:
        if isinstance(raw_ts, bool):
            continue
        try:
            ts = int(raw_ts)
        except (TypeError, ValueError):
            continue
        if prev_ns is None:
            first_ns = prev_ns = ts
            continue
        if ts > prev_ns:
            intervals_ms.append((ts - prev_ns) / 1_000_000.0)
            prev_ns = ts

    drop_threshold_ms = (
        1.5 * (1000.0 / float(target_hz))
        if target_hz and float(target_hz) > 0.0
        else float("inf")
    )

    count = len(intervals_ms)
    if count == 0:
        return {
            "count": 0,
            "span_s": 0.0,
            "p50_ms": None,
            "p95_ms": None,
            "p99_ms": None,
            "max_ms": None,
            "effective_fps": 0.0,
            "dropped_frames": 0,
            "drop_pct": 0.0,
            "dropped_frame_pct": 0.0,
        }

    assert first_ns is not None and prev_ns is not None
    ordered = sorted(intervals_ms)
    total_ms = sum(intervals_ms)
    dropped = sum(1 for dt_ms in intervals_ms if dt_ms > drop_threshold_ms)
    drop_pct = (dropped / count) * 100.0

    return {
        "count": count,
        "span_s": (prev_ns - first_ns) / 1_000_000_000,
        "p50_ms": _percentile(ordered, 50.0),
        "p95_ms": _percentile(ordered, 95.0),
        "p99_ms": _percentile(ordered, 99.0),
        "max_ms": float(ordered[-1]),
        "effective_fps": (1000.0 * count / total_ms) if total_ms > 0.0 else 0.0,
        "dropped_frames": dropped,
        "drop_pct": drop_pct,
        "dropped_frame_pct": drop_pct,
    }


def _parse_frametime_csv_sample(text: str) -> tuple[list[int], str | None]:
    """Parse CSV samples and the meaning of the column actually used."""
    stripped = text.strip()
    if not stripped:
        return [], None

    rows = list(csv.reader(stripped.splitlines()))
    if not rows:
        return [], None

    header = [col.strip().lower() for col in rows[0]]
    ns_col_names = ("t_ns", "timestamp_ns", "vblank_ns", "presented_ns", "ns")
    ms_col_names = ("frametime_ms", "frame_time_ms", "dt_ms", "frame_ms")

    ns_idx = next((i for i, c in enumerate(header) if c in ns_col_names), None)
    if ns_idx is not None:
        out: list[int] = []
        for row in rows[1:]:
            if ns_idx < len(row):
                value = row[ns_idx].strip()
                try:
                    out.append(int(value))
                except ValueError:
                    try:
                        out.append(int(float(value)))
                    except (ValueError, OverflowError):
                        continue
        return out, _CSV_NS_SEMANTICS.get(header[ns_idx])

    ms_idx = next((i for i, c in enumerate(header) if c in ms_col_names), None)
    if ms_idx is not None:
        out = [0]
        acc = 0
        for row in rows[1:]:
            if ms_idx < len(row):
                try:
                    dt_ms = float(row[ms_idx].strip())
                except ValueError:
                    continue
                if math.isfinite(dt_ms * 1_000_000.0) and dt_ms > 0:
                    acc += int(round(dt_ms * 1_000_000.0))
                    out.append(acc)
        return (out if len(out) > 1 else []), None

    # Fallback: headerless numeric first column assumed to be ns timestamps.
    out = []
    for row in rows:
        if not row:
            continue
        try:
            out.append(int(float(row[0].strip())))
        except (ValueError, OverflowError):
            continue
    return out, None


def _read_frametime_input(path: str | Path) -> str:
    p = Path(path)
    if not p.is_file():
        return ""
    try:
        return p.read_text(encoding="utf-8-sig", errors="replace")
    except OSError:
        return ""


def parse_frametime_csv(path: str | Path) -> list[int]:
    """Read nanosecond timestamps or integrated millisecond deltas from a CSV."""
    return _parse_frametime_csv_sample(_read_frametime_input(path))[0]


_RE_WP_PRESENTED = re.compile(
    r"wp_presentation_feedback@\d+\.presented\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)"
)
_RE_KV_PAIR = re.compile(r"\b([A-Za-z_][A-Za-z0-9_]*)\s*[=:]\s*([0-9]+(?:\.[0-9]+)?)")
_RE_SYSFS_VBLANK_SEQ = re.compile(
    r"(?:\bvblank(?:_count)?|\bseq(?:uence)?)\s*[=:]?\s*(\d+)", re.IGNORECASE
)


def _extract_ts_from_mapping(
    mapping: dict[str, Any], fallback_event: str | None = None,
) -> tuple[int | None, float | None, str | None]:
    """Extract a timestamp/delta and evidence for that exact sample."""
    event = mapping.get("event", fallback_event)
    event = event.strip().lower() if isinstance(event, str) else None
    if event == "discarded":
        return None, None, None
    event_semantics = {
        "present": "present", "presented": "present", "vblank": "vblank"
    }.get(event)

    if "tv_sec_hi" in mapping and "tv_sec_lo" in mapping and "tv_nsec" in mapping:
        try:
            sec = (int(mapping["tv_sec_hi"]) << 32) | int(mapping["tv_sec_lo"])
            nsec = int(mapping["tv_nsec"])
            return sec * 1_000_000_000 + nsec, None, event_semantics
        except (TypeError, ValueError, OverflowError):
            pass

    for sec_key in ("tv_sec", "sec"):
        if sec_key in mapping:
            if "tv_nsec" in mapping or "nsec" in mapping:
                nsec_key = "tv_nsec" if "tv_nsec" in mapping else "nsec"
                try:
                    return (
                        int(mapping[sec_key]) * 1_000_000_000 + int(mapping[nsec_key]),
                        None, event_semantics,
                    )
                except (TypeError, ValueError, OverflowError):
                    pass
            if "tv_usec" in mapping or "usec" in mapping:
                usec_key = "tv_usec" if "tv_usec" in mapping else "usec"
                try:
                    return (
                        int(mapping[sec_key]) * 1_000_000_000 + int(mapping[usec_key]) * 1_000,
                        None, event_semantics,
                    )
                except (TypeError, ValueError, OverflowError):
                    pass

    for ns_key in ("t_ns", "timestamp_ns", "vblank_ns", "presented_ns"):
        if ns_key in mapping:
            try:
                ts = int(float(mapping[ns_key]))
                column_semantics = _CSV_NS_SEMANTICS.get(ns_key)
                semantics = (
                    None if column_semantics and event_semantics and column_semantics != event_semantics
                    else column_semantics or event_semantics
                )
                return ts, None, semantics
            except (TypeError, ValueError, OverflowError):
                pass

    for ms_key in ("frametime_ms", "frame_time_ms", "dt_ms", "frame_ms"):
        if ms_key in mapping:
            try:
                dt_ms = float(mapping[ms_key])
                if math.isfinite(dt_ms * 1_000_000.0) and dt_ms > 0.0:
                    return None, dt_ms, event_semantics
            except (TypeError, ValueError, OverflowError):
                pass

    return None, None, None


def _parse_frametime_log_sample(text: str) -> tuple[list[int], str | None]:
    """Parse timestamps and the stream's meaning from wp_presentation or compositor logs.

    Supported formats:
      - WAYLAND_DEBUG=1 `wp_presentation_feedback@N.presented(tv_sec_hi, tv_sec_lo, tv_nsec, ...)`
      - JSON / NDJSON lines with `tv_sec`/`tv_nsec`, `tv_sec`/`tv_usec`, `t_ns`/`vblank_ns`,
        or `frametime_ms`/`dt_ms`
      - Key-value log lines (e.g. `presented tv_sec=12 tv_nsec=340000000`, `vblank_ns=...`,
        `frametime_ms=8.33`)
      - Fallback to CSV / headerless integer ns timestamps
    """
    abs_ts: list[int] = []
    rel_dt_ms: list[float] = []
    abs_semantics: set[str | None] = set()
    rel_semantics: set[str | None] = set()

    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line:
            continue

        # 1. WAYLAND_DEBUG wp_presentation_feedback.presented(...)
        m_wp = _RE_WP_PRESENTED.search(line)
        if m_wp:
            sec_hi = int(m_wp.group(1))
            sec_lo = int(m_wp.group(2))
            nsec = int(m_wp.group(3))
            abs_ts.append(((sec_hi << 32) | sec_lo) * 1_000_000_000 + nsec)
            abs_semantics.add("present")
            continue

        # 2. JSON / NDJSON line
        if line.startswith("{") and line.endswith("}"):
            try:
                obj = json.loads(line)
            except json.JSONDecodeError:
                obj = None
            if isinstance(obj, dict):
                ts_ns, dt_ms, semantics = _extract_ts_from_mapping(obj)
                if ts_ns is not None:
                    abs_ts.append(ts_ns)
                    abs_semantics.add(semantics)
                    continue
                if dt_ms is not None:
                    rel_dt_ms.append(dt_ms)
                    rel_semantics.add(semantics)
                    continue

        # 3. Key-value frame event line
        if "discarded" in line.lower() and "presented" not in line.lower():
            continue
        kv_pairs = _RE_KV_PAIR.findall(line)
        if kv_pairs:
            kv_map = {k.lower(): v for k, v in kv_pairs}
            event = re.match(r"^(?:\[[^\]]+\]\s*)?(presented|present|vblank)\b", line, re.I)
            ts_ns, dt_ms, semantics = _extract_ts_from_mapping(
                kv_map, event.group(1) if event else None
            )
            if ts_ns is not None:
                abs_ts.append(ts_ns)
                abs_semantics.add(semantics)
                continue
            if dt_ms is not None:
                rel_dt_ms.append(dt_ms)
                rel_semantics.add(semantics)
                continue

    if abs_ts:
        return abs_ts, abs_semantics.pop() if len(abs_semantics) == 1 else None

    if rel_dt_ms:
        out = [0]
        acc = 0
        for dt_ms in rel_dt_ms:
            acc += int(round(dt_ms * 1_000_000.0))
            out.append(acc)
        return out, rel_semantics.pop() if len(rel_semantics) == 1 else None

    return _parse_frametime_csv_sample(text)


def parse_frametime_log_text(text: str) -> list[int]:
    """Parse a wp_presentation / compositor frame-event log."""
    return _parse_frametime_log_sample(text)[0]


def parse_frametime_log(path: str | Path) -> list[int]:
    """Read and parse a wp_presentation / compositor frame-event log file (read-only)."""
    return parse_frametime_log_text(_read_frametime_input(path))


def drm_vblank_request_type(crtc_index: int = 0, *, relative: bool = True) -> int:
    """Encode drm_vblank_seq_type flags for DRM_IOCTL_WAIT_VBLANK."""
    req_type = DRM_VBLANK_RELATIVE if relative else 0
    if crtc_index == 1:
        req_type |= DRM_VBLANK_SECONDARY
    elif crtc_index > 1:
        req_type |= (crtc_index << DRM_VBLANK_HIGH_CRTC_SHIFT) & DRM_VBLANK_HIGH_CRTC_MASK
    return req_type


def pack_drm_vblank_request(
    crtc_index: int = 0,
    sequence: int = 1,
    *,
    relative: bool = True,
    fmt: str = DRM_WAIT_VBLANK_STRUCT_FMT,
) -> bytearray:
    """Pack a `union drm_wait_vblank` request buffer for ioctl()."""
    req_type = drm_vblank_request_type(crtc_index, relative=relative)
    buf = bytearray(struct.calcsize(fmt))
    struct.pack_into(fmt, buf, 0, req_type, int(sequence), 0, 0)
    return buf


def unpack_drm_vblank_reply(
    buf: bytes | bytearray,
    *,
    fmt: str = DRM_WAIT_VBLANK_STRUCT_FMT,
) -> dict[str, int]:
    """Unpack a `struct drm_wait_vblank_reply` buffer and compute timestamp_ns."""
    reply_type, sequence, tval_sec, tval_usec = struct.unpack_from(fmt, buf, 0)
    if tval_sec > 0 or tval_usec > 0:
        timestamp_ns = int(tval_sec) * 1_000_000_000 + int(tval_usec) * 1_000
    else:
        timestamp_ns = 0
    return {
        "type": int(reply_type),
        "sequence": int(sequence),
        "tval_sec": int(tval_sec),
        "tval_usec": int(tval_usec),
        "timestamp_ns": timestamp_ns,
    }


def parse_drm_vblank_sysfs_text(text: str) -> tuple[int | None, int | None]:
    """Parse (vblank_seq, timestamp_ns) from a sysfs/debugfs drm_vblank file."""
    stripped = text.strip()
    if not stripped:
        return None, None

    # Plain integer vblank counter (e.g. "12345")
    if stripped.isdigit():
        return int(stripped), None

    kv_pairs = _RE_KV_PAIR.findall(stripped)
    ts_ns: int | None = None
    if kv_pairs:
        kv_map = {k.lower(): v for k, v in kv_pairs}
        ts_ns, _, _ = _extract_ts_from_mapping(kv_map)

    seq: int | None = None
    m_seq = _RE_SYSFS_VBLANK_SEQ.search(stripped)
    if m_seq:
        try:
            seq = int(m_seq.group(1))
        except ValueError:
            seq = None

    return seq, ts_ns


class DrmVblankSampler:
    """Strictly read-only, stdlib-only DRM CRTC vblank sampler with sysfs fallback.

    Runs in a daemon background thread during `--collect` so vblank timestamps are
    captured at full panel refresh rate (60/120 Hz) without blocking the 100 ms
    telemetry polling loop. Degrades gracefully on non-Linux or when `/dev/dri`
    is inaccessible.
    """

    def __init__(
        self,
        duration_s: float,
        *,
        vblank_device: str | None = None,
        vblank_crtc: int | None = None,
        sysfs_poll_s: float = 0.004,
    ) -> None:
        self.duration_s = max(0.0, float(duration_s))
        self.vblank_device = vblank_device
        self.vblank_crtc = vblank_crtc
        self.sysfs_poll_s = max(0.001, float(sysfs_poll_s))

        self._timestamps_ns: list[int] = []
        self._lock = threading.Lock()
        self._stop_event = threading.Event()
        self._thread: threading.Thread | None = None
        self.source: str | None = None
        self.device: str | None = None
        self.crtc: int | None = None

    def start(self) -> None:
        if self.duration_s <= 0.0 and not self.vblank_device:
            return
        self._thread = threading.Thread(
            target=self._run,
            name="odin3-drm-vblank-sampler",
            daemon=True,
        )
        self._thread.start()

    def _record_ts(self, ts_ns: int) -> None:
        if ts_ns <= 0:
            return
        with self._lock:
            if not self._timestamps_ns or ts_ns > self._timestamps_ns[-1]:
                self._timestamps_ns.append(ts_ns)

    def _try_drm_ioctl(self, deadline: float) -> bool:
        if fcntl is None or not sys.platform.startswith("linux"):
            return False

        candidates = (self.vblank_device,) if self.vblank_device else DEFAULT_DRI_DEVICES
        crtc_candidates = (self.vblank_crtc,) if self.vblank_crtc is not None else (0, 1)
        open_flags = os.O_RDONLY | getattr(os, "O_CLOEXEC", 0)

        for dev_path in candidates:
            if not dev_path:
                continue
            try:
                st = os.stat(dev_path)
            except OSError:
                continue
            if not stat.S_ISCHR(st.st_mode):
                continue

            fd: int | None = None
            try:
                fd = os.open(dev_path, open_flags)
            except OSError:
                continue

            try:
                chosen_crtc: int | None = None
                for crtc_idx in crtc_candidates:
                    probe_buf = pack_drm_vblank_request(crtc_idx, sequence=0, relative=True)
                    try:
                        fcntl.ioctl(fd, DRM_IOCTL_WAIT_VBLANK, probe_buf, True)
                    except OSError:
                        continue
                    chosen_crtc = crtc_idx
                    reply = unpack_drm_vblank_reply(probe_buf)
                    ts_ns = reply["timestamp_ns"] or time.monotonic_ns()
                    self._record_ts(ts_ns)
                    break

                if chosen_crtc is None:
                    continue

                self.source = "drm_vblank_ioctl"
                self.device = dev_path
                self.crtc = chosen_crtc

                while not self._stop_event.is_set() and time.monotonic() < deadline:
                    wait_buf = pack_drm_vblank_request(chosen_crtc, sequence=1, relative=True)
                    try:
                        fcntl.ioctl(fd, DRM_IOCTL_WAIT_VBLANK, wait_buf, True)
                    except OSError as exc:
                        if exc.errno == errno.EINTR:
                            continue
                        break
                    reply = unpack_drm_vblank_reply(wait_buf)
                    ts_ns = reply["timestamp_ns"] or time.monotonic_ns()
                    self._record_ts(ts_ns)

                return True
            finally:
                if fd is not None:
                    try:
                        os.close(fd)
                    except OSError:
                        pass

        return False

    def _try_sysfs_vblank(self, deadline: float) -> bool:
        candidates = (self.vblank_device,) if self.vblank_device else DEFAULT_SYSFS_VBLANK_PATHS
        chosen_path: Path | None = None
        for raw_path in candidates:
            if not raw_path:
                continue
            p = Path(raw_path)
            try:
                if p.is_file():
                    p.read_text(encoding="utf-8", errors="replace")
                    chosen_path = p
                    break
            except OSError:
                continue

        if chosen_path is None:
            return False

        self.source = "sysfs_drm_vblank"
        self.device = str(chosen_path)
        last_seq: int | None = None

        while not self._stop_event.is_set():
            try:
                text = chosen_path.read_text(encoding="utf-8", errors="replace")
            except OSError:
                break
            seq, ts_ns = parse_drm_vblank_sysfs_text(text)
            if ts_ns is not None:
                self._record_ts(ts_ns)
                if seq is not None:
                    last_seq = seq
            elif seq is not None:
                if last_seq is None or seq > last_seq:
                    self._record_ts(time.monotonic_ns())
                    last_seq = seq

            now = time.monotonic()
            if now >= deadline:
                break
            sleep_for = min(self.sysfs_poll_s, deadline - now)
            if sleep_for > 0:
                self._stop_event.wait(sleep_for)

        return True

    def _run(self) -> None:
        deadline = time.monotonic() + self.duration_s
        try:
            if self._try_drm_ioctl(deadline):
                return
            self._try_sysfs_vblank(deadline)
        except Exception:
            # Never crash telemetry collection on vblank probing errors.
            return

    def stop_and_collect(self, join_timeout: float = 0.25) -> tuple[list[int], str | None, str | None]:
        self._stop_event.set()
        if self._thread is not None:
            self._thread.join(timeout=join_timeout)
        with self._lock:
            return list(self._timestamps_ns), self.source, self.device


def _parse_int(raw: str | None) -> int | None:
    if raw is None:
        return None
    try:
        return int(raw.strip())
    except ValueError:
        return None


def parse_battery_uevent(text: str) -> dict[str, Any]:
    """Parse Linux power_supply uevent text with Odin 3 qcom-battmgr power guard.

    Qualcomm `qcom,sm8750-pmic-glink` frequently reports bogus
    `POWER_SUPPLY_POWER_NOW=65470375..72433729` (~65-72 W) even when
    `STATUS=Full` and `CURRENT_NOW=-610` uA (`V*I` ~ 0.0027 W).

    Guard rules:
      - Always compute `vi_w = abs(voltage_uv) * abs(current_ua) / 1e12`.
      - If `vi_w < 0.05` (idle/Full trickle) and `power_w > 20.0`:
        report `power_w = None` and `idle_full = True`.
      - If `vi_w >= 0.05` and `power_w > 20.0` and `power_w > vi_w * 4`:
        fall back to `power_w = vi_w`.
    """
    fields: dict[str, str] = {}
    for line in text.splitlines():
        line = line.strip()
        if not line or "=" not in line:
            continue
        key, val = line.split("=", 1)
        key = key.strip()
        if key.startswith("POWER_SUPPLY_"):
            key = key[len("POWER_SUPPLY_") :]
        fields[key] = val.strip()

    capacity = _parse_int(fields.get("CAPACITY"))
    if capacity is not None and not (0 <= capacity <= 100):
        capacity = None

    status = fields.get("STATUS") or None
    temp_tenths = _parse_int(fields.get("TEMP"))
    temp_c = (
        temp_tenths / 10.0
        if temp_tenths is not None and -600 <= temp_tenths <= 1500
        else None
    )

    voltage_uv = _parse_int(fields.get("VOLTAGE_NOW"))
    current_ua = _parse_int(fields.get("CURRENT_NOW"))
    power_uw = _parse_int(fields.get("POWER_NOW"))

    vi_w: float | None = None
    if voltage_uv is not None and current_ua is not None:
        vi_w = abs(voltage_uv) * abs(current_ua) / 1e12

    raw_power_w: float | None = None
    if power_uw is not None:
        raw_power_w = abs(power_uw) / 1e6

    is_full_status = status is not None and status.lower() == "full"
    idle_full = False
    bogus_power_filtered = False
    power_w: float | None = None
    power_source = "unavailable"

    if raw_power_w is not None and raw_power_w > 0.0:
        if vi_w is not None and vi_w < IDLE_VI_THRESHOLD_W and raw_power_w > BOGUS_POWER_THRESHOLD_W:
            power_w = None
            idle_full = True
            bogus_power_filtered = True
            power_source = "filtered_bogus_idle"
        elif (
            vi_w is not None
            and vi_w >= IDLE_VI_THRESHOLD_W
            and raw_power_w > BOGUS_POWER_THRESHOLD_W
            and raw_power_w > vi_w * BOGUS_POWER_RATIO
        ):
            power_w = vi_w
            bogus_power_filtered = True
            power_source = "vi_fallback"
        elif vi_w is None and is_full_status and raw_power_w > BOGUS_POWER_THRESHOLD_W:
            power_w = None
            idle_full = True
            bogus_power_filtered = True
            power_source = "filtered_bogus_idle"
        else:
            power_w = raw_power_w
            power_source = "power_now"
    elif vi_w is not None:
        if vi_w < IDLE_VI_THRESHOLD_W and is_full_status:
            power_w = None
            idle_full = True
            power_source = "idle_full"
        else:
            power_w = vi_w
            idle_full = vi_w < IDLE_VI_THRESHOLD_W
            power_source = "vi_computed"
    elif is_full_status:
        idle_full = True

    return {
        "capacity_pct": capacity,
        "status": status,
        "temp_c": temp_c,
        "voltage_uv": voltage_uv,
        "current_ua": current_ua,
        "power_uw": power_uw,
        "raw_power_w": raw_power_w,
        "vi_w": vi_w,
        "power_w": power_w,
        "idle_full": idle_full,
        "bogus_power_filtered": bogus_power_filtered,
        "power_source": power_source,
    }


def classify_thermal_zone(zone_type: str) -> str | None:
    """Classify a Linux thermal_zone type into 'cpu', 'gpu', or None."""
    low = zone_type.strip().lower()
    if not low:
        return None
    if any(tok in low for tok in EXCLUDED_THERMAL_TOKENS):
        return None
    if (
        low.startswith("gpuss")
        or "gpu" in low
        or "adreno" in low
        or "kgsl" in low
    ):
        return "gpu"
    if (
        low.startswith("cpuss")
        or low.startswith("cpu")
        or low.startswith("cluster")
        or "big-core" in low
        or "prime-core" in low
        or "soc-thermal" in low
        or "soc_thermal" in low
        or "ap-thermal" in low
    ):
        return "cpu"
    return None


def read_thermal_snapshot(thermal_root: str | Path = "/sys/class/thermal") -> dict[str, float | None]:
    """Read current CPU and GPU hotspot temperatures in degrees Celsius (read-only)."""
    root = Path(thermal_root)
    if not root.is_dir():
        return {"cpu_c": None, "gpu_c": None}

    cpu_max: float | None = None
    gpu_max: float | None = None
    try:
        entries = sorted(root.iterdir(), key=lambda p: p.name)
    except OSError:
        return {"cpu_c": None, "gpu_c": None}

    for zone in entries:
        if not zone.name.startswith("thermal_zone"):
            continue
        try:
            ztype = (zone / "type").read_text(encoding="utf-8", errors="replace").strip()
            raw_temp = (zone / "temp").read_text(encoding="utf-8", errors="replace").strip()
        except OSError:
            continue
        domain = classify_thermal_zone(ztype)
        if domain is None:
            continue
        mc = _parse_int(raw_temp)
        if mc is None or not (1_000 <= mc <= 150_000):
            continue
        temp_c = mc / 1000.0
        if domain == "cpu":
            cpu_max = temp_c if cpu_max is None else max(cpu_max, temp_c)
        elif domain == "gpu":
            gpu_max = temp_c if gpu_max is None else max(gpu_max, temp_c)

    return {"cpu_c": cpu_max, "gpu_c": gpu_max}


def parse_ps_output(
    ps_stdout: str,
    target_names: Sequence[str],
) -> dict[str, float] | None:
    """Aggregate CPU% and RSS MB from `ps -eo comm=,pcpu=,rss=` for matching processes."""
    wanted = {name.strip().lower() for name in target_names if name.strip()}
    if not wanted:
        return None

    total_cpu = 0.0
    total_rss_kb = 0.0
    matched = 0
    for line in ps_stdout.splitlines():
        parts = line.strip().split()
        if len(parts) < 3:
            continue
        comm = parts[0].strip().lower()
        # Match exact comm or truncated Linux 15-char comm prefix.
        if comm in wanted or any(comm == w[:15] or w in comm for w in wanted):
            try:
                cpu = float(parts[1])
                rss_kb = float(parts[2])
            except ValueError:
                continue
            total_cpu += cpu
            total_rss_kb += rss_kb
            matched += 1

    if matched == 0:
        return None
    return {
        "cpu_pct": total_cpu,
        "rss_mb": total_rss_kb / 1024.0,
        "procs": float(matched),
    }


def _compositor_process_names(compositor: str) -> tuple[str, ...]:
    key = compositor.strip().lower()
    if key in COMPOSITOR_PROC_ALIASES:
        return COMPOSITOR_PROC_ALIASES[key]
    for alias_key, procs in COMPOSITOR_PROC_ALIASES.items():
        if alias_key in key:
            return procs
    return (key,) if key else ()


def _poll_ps() -> str:
    try:
        proc = subprocess.run(
            ["ps", "-eo", "comm=,pcpu=,rss="],
            capture_output=True,
            text=True,
            timeout=1.0,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return ""
    return proc.stdout if proc.returncode == 0 else ""


def _poll_planes_bin(planes_bin: str) -> list[dict[str, Any]]:
    try:
        proc = subprocess.run(
            [planes_bin],
            capture_output=True,
            text=True,
            timeout=0.75,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return []
    if proc.returncode != 0:
        return []
    return parse_planes_output(proc.stdout)


def _mean(values: Sequence[float]) -> float | None:
    return (sum(values) / len(values)) if values else None


def _summarize_proc_samples(
    name: str,
    samples: Sequence[dict[str, float]],
) -> dict[str, Any]:
    cpus = [s["cpu_pct"] for s in samples]
    rss = [s["rss_mb"] for s in samples]
    return {
        "name": name,
        "samples": len(samples),
        "avg_cpu_pct": _mean(cpus),
        "max_cpu_pct": max(cpus) if cpus else None,
        "avg_rss_mb": _mean(rss),
        "max_rss_mb": max(rss) if rss else None,
    }


def _running_boot_id() -> str:
    return _read_frametime_input("/proc/sys/kernel/random/boot_id").strip()


def _covered_import_timestamps(
    evidence: Any, window: Any, source: str, semantics: str | None,
) -> list[int] | None:
    """Check independently captured heartbeat counts against the actual frame stream.

    The capture sidecar has clock, boot_id, source, semantics and heartbeats.
    Heartbeats are [monotonic_ns, cumulative_source_events, cumulative_lost_events]
    recorded independently of frame arrival, at most one second apart. The first
    heartbeat precedes the first frame and starts at zero; the last follows the
    telemetry window. Count source events up through the heartbeat's time, not
    merely rows written. A live heartbeat can have zero new frames. Do not
    generate this evidence from exported CSV/log rows or from their span.
    This checks consistency of evidence from a trusted capture process; it is
    not authentication of arbitrary user-supplied reports.
    """
    if not isinstance(evidence, dict) or not isinstance(window, dict):
        return None
    capture = evidence.get("capture")
    samples = evidence.get("timestamps_ns")
    if not isinstance(capture, dict) or not isinstance(samples, list) or len(samples) < 2:
        return None
    boot_id = window.get("boot_id")
    if not (
        isinstance(boot_id, str) and boot_id.strip()
        and capture.get("boot_id") == boot_id
        and capture.get("clock") == window.get("clock") == _CAPTURE_CLOCK
        and capture.get("source") == source
        and capture.get("semantics") == semantics
        and semantics in {"present", "vblank"}
    ):
        return None
    start, end = window.get("start_ns"), window.get("end_ns")
    if type(start) is not int or type(end) is not int or not 0 < start < end:
        return None
    if any(type(ts) is not int or ts <= 0 for ts in samples) or any(
        a >= b for a, b in zip(samples, samples[1:])
    ):
        return None

    heartbeats = capture.get("heartbeats")
    if not isinstance(heartbeats, list) or len(heartbeats) < 2:
        return None
    prev_ns = None
    for beat in heartbeats:
        if not isinstance(beat, list) or len(beat) != 3 or any(type(x) is not int for x in beat):
            return None
        beat_ns, observed, lost = beat
        if lost != 0 or observed != bisect_right(samples, beat_ns):
            return None
        if prev_ns is None:
            if not 0 < beat_ns <= start or observed != 0:
                return None
        elif not 0 < beat_ns - prev_ns <= _MAX_CAPTURE_HEARTBEAT_NS:
            return None
        prev_ns = beat_ns
    if beat_ns < end or observed != len(samples):
        return None

    # Keep real stalls, even very long ones. Trim only frames outside this
    # benchmark's actual observation window, after validating the whole capture.
    in_window = samples[bisect_left(samples, start):bisect_right(samples, end)]
    return in_window if len(in_window) >= 2 else None


def collect_live_report(
    *,
    compositor: str,
    scenario: str,
    seconds: float,
    hz: float,
    planes_bin: str,
    game_proc: str | None = None,
    interval_ms: int = 100,
    frametime_csv: str | None = None,
    frametime_log: str | None = None,
    frametime_coverage: str | None = None,
    vblank_device: str | None = None,
    vblank_crtc: int | None = None,
    battery_uevent_path: str | Path = "/sys/class/power_supply/battery/uevent",
    thermal_root: str | Path = "/sys/class/thermal",
) -> dict[str, Any]:
    """Run live read-only telemetry collection and return a schema v1 report dict."""
    interval_s = max(0.01, interval_ms / 1000.0)
    duration_s = max(0.0, float(seconds))
    start_mono_ns = time.monotonic_ns()
    start_mono = start_mono_ns / 1_000_000_000
    deadline = start_mono + duration_s

    vblank_sampler: DrmVblankSampler | None = None
    if not frametime_log and not frametime_csv:
        vblank_sampler = DrmVblankSampler(
            duration_s,
            vblank_device=vblank_device,
            vblank_crtc=vblank_crtc,
        )
        vblank_sampler.start()

    scanout_counts: Counter[str] = Counter()
    fourcc_counts: Counter[str] = Counter()
    modifier_counts: Counter[str] = Counter()
    qcom_compressed_counts: Counter[bool] = Counter()
    rotation_counts: Counter[int] = Counter()
    buffer_counts: Counter[str] = Counter()
    overlay_samples = 0

    fb_timestamps_ns: list[int] = []
    last_fb: Any = None

    battery_samples: list[dict[str, Any]] = []
    thermal_samples: list[dict[str, float | None]] = []
    comp_proc_samples: list[dict[str, float]] = []
    game_proc_samples: list[dict[str, float]] = []

    comp_names = _compositor_process_names(compositor)
    uevent_file = Path(battery_uevent_path)

    # Collect at least one sample even if seconds == 0.
    while True:
        loop_start = time.monotonic()

        # 1. odin3-planes poll
        records = _poll_planes_bin(planes_bin)
        primary, has_overlay = select_primary_panel_plane(records)
        if primary is not None:
            cls = classify_plane_sample(primary)
            if has_overlay and cls == "hardware_direct_scanout":
                # An active overlay on the same CRTC breaks single-plane direct scanout.
                overlay_samples += 1
                cls = "other_scanout"
            scanout_counts[cls] += 1

            fourcc = primary.get("fourcc")
            if isinstance(fourcc, str) and fourcc.strip():
                fourcc_counts[fourcc.strip()] += 1
            modifier = primary.get("modifier")
            if modifier is not None and str(modifier).strip():
                modifier_counts[str(modifier).strip()] += 1
            qcomp = primary.get("qcom_compressed")
            if isinstance(qcomp, bool):
                qcom_compressed_counts[qcomp] += 1
            rot = primary.get("rotation_mask")
            if isinstance(rot, int) and not isinstance(rot, bool):
                rotation_counts[rot] += 1
            buf = _norm_dim_pair(primary.get("buffer"))
            if buf is not None:
                buffer_counts[f"{buf[0]}x{buf[1]}"] += 1

            fb = primary.get("fb")
            if fb is not None and fb != last_fb:
                raw_tns = primary.get("t_ns")
                ts_ns = (
                    int(raw_tns)
                    if isinstance(raw_tns, int) and not isinstance(raw_tns, bool) and raw_tns > 0
                    else time.monotonic_ns()
                )
                fb_timestamps_ns.append(ts_ns)
                last_fb = fb

        # 2. Battery uevent
        try:
            uevent_text = uevent_file.read_text(encoding="utf-8", errors="replace")
            battery_samples.append(parse_battery_uevent(uevent_text))
        except OSError:
            pass

        # 3. Thermals
        thermal_samples.append(read_thermal_snapshot(thermal_root))

        # 4. Process CPU/RSS
        ps_out = _poll_ps()
        if ps_out:
            comp_stat = parse_ps_output(ps_out, comp_names)
            if comp_stat is not None:
                comp_proc_samples.append(comp_stat)
            if game_proc:
                game_stat = parse_ps_output(ps_out, (game_proc,))
                if game_stat is not None:
                    game_proc_samples.append(game_stat)

        now = time.monotonic()
        if now >= deadline:
            break
        sleep_for = min(interval_s - (now - loop_start), deadline - now)
        if sleep_for > 0:
            time.sleep(sleep_for)

    end_mono_ns = time.monotonic_ns()
    elapsed_s = max(0.0, (end_mono_ns - start_mono_ns) / 1_000_000_000)

    vblank_timestamps: list[int] = []
    vblank_source: str | None = None
    vblank_dev_used: str | None = None
    if vblank_sampler is not None:
        vblank_timestamps, vblank_source, vblank_dev_used = vblank_sampler.stop_and_collect()

    # Frametime source priority:
    #   1. Explicit wp_presentation / compositor frame-event log (--frametime-log)
    #   2. Explicit frametime/vblank CSV (--frametime-csv)
    #   3. Live DRM vblank ioctl or sysfs/drm_vblank sampler
    #   4. Fallback to odin3-planes framebuffer change timestamps
    import_path = frametime_log or frametime_csv
    if import_path:
        frametime_source = "frametime_log" if frametime_log else "csv"
        parse_import = _parse_frametime_log_sample if frametime_log else _parse_frametime_csv_sample
        timestamps, semantics = parse_import(_read_frametime_input(import_path))
    elif len(vblank_timestamps) >= 2 and vblank_source:
        timestamps = vblank_timestamps
        frametime_source = vblank_source
        semantics = _NATIVE_FRAME_SEMANTICS.get(frametime_source)
    else:
        timestamps = fb_timestamps_ns
        frametime_source = "planes_fb_changes"
        semantics = _NATIVE_FRAME_SEMANTICS[frametime_source]
    window = None
    coverage = None
    if import_path and frametime_coverage:
        window = {
            "clock": _CAPTURE_CLOCK,
            "boot_id": _running_boot_id(),
            "start_ns": start_mono_ns,
            "end_ns": end_mono_ns,
        }
        for attempt in range(2):
            if attempt:
                # Give a concurrently running observer one heartbeat to flush
                # post-window evidence. This never extends the measured window.
                time.sleep(_MAX_CAPTURE_HEARTBEAT_NS / 1_000_000_000 + 0.05)
                timestamps, semantics = parse_import(_read_frametime_input(import_path))
            try:
                capture = json.loads(_read_frametime_input(frametime_coverage))
            except ValueError:
                capture = None
            candidate = {"capture": capture, "timestamps_ns": timestamps}
            covered = _covered_import_timestamps(candidate, window, frametime_source, semantics)
            if covered is not None:
                coverage = candidate
                timestamps = covered
                break
    frametime_stats = compute_frametime_stats(timestamps, hz)
    if coverage is not None:
        frametime_stats["coverage"] = coverage
    frametime_stats["source"] = frametime_source
    frametime_stats["semantics"] = semantics
    if vblank_dev_used and frametime_source == vblank_source:
        frametime_stats["device"] = vblank_dev_used

    total_plane_samples = sum(scanout_counts.values())
    direct_count = scanout_counts.get("hardware_direct_scanout", 0)
    direct_pct = (
        (direct_count / total_plane_samples) * 100.0 if total_plane_samples > 0 else 0.0
    )

    valid_powers = [s["power_w"] for s in battery_samples if s.get("power_w") is not None]
    bogus_filtered = sum(1 for s in battery_samples if s.get("bogus_power_filtered"))
    idle_full_count = sum(1 for s in battery_samples if s.get("idle_full"))
    caps = [s["capacity_pct"] for s in battery_samples if s.get("capacity_pct") is not None]
    batt_temps = [s["temp_c"] for s in battery_samples if s.get("temp_c") is not None]
    status_counts = Counter(
        s["status"] for s in battery_samples if s.get("status") is not None
    )

    cpu_temps = [t["cpu_c"] for t in thermal_samples if t.get("cpu_c") is not None]
    gpu_temps = [t["gpu_c"] for t in thermal_samples if t.get("gpu_c") is not None]
    all_soc_temps = cpu_temps + gpu_temps

    report: dict[str, Any] = {
        "schema_version": SCHEMA_VERSION,
        "collected_at_utc": dt.datetime.now(dt.timezone.utc).isoformat(),
        "compositor": compositor,
        "scenario": scenario,
        "target_hz": float(hz),
        "duration_s": round(elapsed_s, 3),
        **({"collection_window": window} if coverage is not None else {}),
        "scanout": {
            "total_samples": total_plane_samples,
            "hardware_direct_scanout": direct_count,
            "gpu_rotated_composite": scanout_counts.get("gpu_rotated_composite", 0),
            "other_scanout": scanout_counts.get("other_scanout", 0),
            "overlay_samples": overlay_samples,
            "direct_scanout_pct": round(direct_pct, 2),
            "fourcc": fourcc_counts.most_common(1)[0][0] if fourcc_counts else None,
            "modifier": modifier_counts.most_common(1)[0][0] if modifier_counts else None,
            "qcom_compressed": (
                qcom_compressed_counts.most_common(1)[0][0]
                if qcom_compressed_counts
                else None
            ),
            "rotation_masks": dict(rotation_counts),
            "buffers": dict(buffer_counts),
        },
        "frametime": frametime_stats,
        "process": {
            "compositor": _summarize_proc_samples(compositor, comp_proc_samples),
            "game": (
                _summarize_proc_samples(game_proc, game_proc_samples)
                if game_proc
                else None
            ),
        },
        "power": {
            "samples": len(battery_samples),
            "valid_power_samples": len(valid_powers),
            "bogus_filtered_samples": bogus_filtered,
            "idle_full_samples": idle_full_count,
            "avg_power_w": _mean(valid_powers),
            "min_power_w": min(valid_powers) if valid_powers else None,
            "max_power_w": max(valid_powers) if valid_powers else None,
            "start_capacity_pct": caps[0] if caps else None,
            "end_capacity_pct": caps[-1] if caps else None,
            "avg_battery_temp_c": _mean(batt_temps),
            "status_counts": dict(status_counts),
        },
        "thermals": {
            "samples": len(thermal_samples),
            "avg_cpu_c": _mean(cpu_temps),
            "max_cpu_c": max(cpu_temps) if cpu_temps else None,
            "avg_gpu_c": _mean(gpu_temps),
            "max_gpu_c": max(gpu_temps) if gpu_temps else None,
            "max_soc_c": max(all_soc_temps) if all_soc_temps else None,
        },
    }
    return report


def _functional_completeness(report: dict[str, Any]) -> tuple[bool, float, int, int]:
    """Extract (all_passed, ratio, passed_count, total_count) from a report.

    Supports explicit `functional_checks: dict[str, bool]` or `functional_complete: bool`.
    When neither field is present, assumes functional completeness (1.0) so
    Tier 2 (Frametime & latency) and Tier 3 (Power) adjudicate the run.
    """
    checks = report.get("functional_checks")
    if isinstance(checks, dict) and checks:
        total = len(checks)
        passed = sum(1 for v in checks.values() if bool(v))
        return (passed == total, passed / total, passed, total)

    explicit = report.get("functional_complete")
    if isinstance(explicit, bool):
        return (explicit, 1.0 if explicit else 0.0, 1 if explicit else 0, 1)

    return (True, 1.0, 0, 0)


def _metric_float(d: dict[str, Any], *keys: str) -> float | None:
    cur: Any = d
    for k in keys:
        if not isinstance(cur, dict):
            return None
        cur = cur.get(k)
    if cur is None or isinstance(cur, bool):
        return None
    try:
        value = float(cur)
    except (TypeError, ValueError, OverflowError):
        return None
    return value if math.isfinite(value) else None


def _frametime_metric(report: dict[str, Any], *keys: str) -> float | None:
    """Read a frametime metric when valid samples exist, supporting alias keys."""
    ft = report.get("frametime")
    if not isinstance(ft, dict):
        return None
    cnt = ft.get("count")
    if isinstance(cnt, (int, float)) and not isinstance(cnt, bool) and cnt <= 0:
        return None
    for key in keys:
        val = _metric_float(ft, key)
        if val is not None:
            return val
    return None


def _compare_pair_by_rubric(a: dict[str, Any], b: dict[str, Any]) -> tuple[int, str]:
    """Compare two reports strictly by Aurora's rubric.

    Rubric order:
      1. Functionality completeness (higher pass ratio / all-pass wins)
      2. Frametime & latency (lower drop_pct, then lower P99/P95/P50 ms,
         lower maximum interval, then higher direct scanout % as latency proxy)
      3. Lower power consumption (lower real battery avg_power_w, then lower
         compositor CPU%)

    Returns:
        (-1 if `a` beats `b`, +1 if `b` beats `a`, 0 if tied, tier_reason_str)
    """
    # Tier 1: Functionality completeness
    a_all, a_ratio, _, _ = _functional_completeness(a)
    b_all, b_ratio, _, _ = _functional_completeness(b)
    if abs(a_ratio - b_ratio) > 1e-9 or a_all != b_all:
        if (a_ratio, a_all) > (b_ratio, b_all):
            return -1, "Functionality completeness"
        return 1, "Functionality completeness"

    # Tier 2: Frametime & latency
    a_drop = _frametime_metric(a, "drop_pct", "dropped_frame_pct")
    b_drop = _frametime_metric(b, "drop_pct", "dropped_frame_pct")
    if a_drop is not None and b_drop is not None and abs(a_drop - b_drop) > FRAMETIME_DROP_TIE_PCT:
        return (-1 if a_drop < b_drop else 1), "Frametime & latency (dropped frames)"

    a_p99 = _frametime_metric(a, "p99_ms")
    b_p99 = _frametime_metric(b, "p99_ms")
    if a_p99 is not None and b_p99 is not None and abs(a_p99 - b_p99) > FRAMETIME_P99_TIE_MS:
        return (-1 if a_p99 < b_p99 else 1), "Frametime & latency (P99 frametime)"

    a_p95 = _frametime_metric(a, "p95_ms")
    b_p95 = _frametime_metric(b, "p95_ms")
    if a_p95 is not None and b_p95 is not None and abs(a_p95 - b_p95) > FRAMETIME_P99_TIE_MS:
        return (-1 if a_p95 < b_p95 else 1), "Frametime & latency (P95 frametime)"

    a_p50 = _frametime_metric(a, "p50_ms")
    b_p50 = _frametime_metric(b, "p50_ms")
    if a_p50 is not None and b_p50 is not None and abs(a_p50 - b_p50) > FRAMETIME_P99_TIE_MS:
        return (-1 if a_p50 < b_p50 else 1), "Frametime & latency (P50 frametime)"

    # A single long, observed gap can be below both the percentile cutoff
    # and the dropped-interval tolerance. Do not let power hide that gap.
    a_max = _frametime_metric(a, "max_ms")
    b_max = _frametime_metric(b, "max_ms")
    if a_max is not None and b_max is not None and abs(a_max - b_max) > FRAMETIME_P99_TIE_MS:
        return (-1 if a_max < b_max else 1), "Frametime & latency (maximum frame interval)"

    a_ds = _metric_float(a, "scanout", "direct_scanout_pct")
    b_ds = _metric_float(b, "scanout", "direct_scanout_pct")
    if a_ds is not None and b_ds is not None and abs(a_ds - b_ds) >= 10.0:
        return (-1 if a_ds > b_ds else 1), "Frametime & latency (direct scanout bypass)"

    # Tier 3: Lower power consumption
    a_pwr = _metric_float(a, "power", "avg_power_w")
    b_pwr = _metric_float(b, "power", "avg_power_w")
    if a_pwr is not None and b_pwr is not None and abs(a_pwr - b_pwr) > POWER_TIE_W:
        return (-1 if a_pwr < b_pwr else 1), "Lower power consumption"

    a_cpu = _metric_float(a, "process", "compositor", "avg_cpu_pct")
    b_cpu = _metric_float(b, "process", "compositor", "avg_cpu_pct")
    if a_cpu is not None and b_cpu is not None and abs(a_cpu - b_cpu) > 1.0:
        return (-1 if a_cpu < b_cpu else 1), "Lower power consumption (compositor CPU)"

    # Fine-grained tie-breaker if still equal within tolerances.
    if a_drop is not None and b_drop is not None and a_drop != b_drop:
        return (-1 if a_drop < b_drop else 1), "Frametime & latency (dropped frames tie-break)"
    if a_p99 is not None and b_p99 is not None and a_p99 != b_p99:
        return (-1 if a_p99 < b_p99 else 1), "Frametime & latency (P99 tie-break)"
    if a_p95 is not None and b_p95 is not None and a_p95 != b_p95:
        return (-1 if a_p95 < b_p95 else 1), "Frametime & latency (P95 tie-break)"
    if a_p50 is not None and b_p50 is not None and a_p50 != b_p50:
        return (-1 if a_p50 < b_p50 else 1), "Frametime & latency (P50 tie-break)"
    if a_pwr is not None and b_pwr is not None and a_pwr != b_pwr:
        return (-1 if a_pwr < b_pwr else 1), "Lower power consumption (power tie-break)"

    return 0, "Tie"


def _comparison_label(value: Any) -> str | None:
    if not isinstance(value, str):
        return None
    label = value.strip()
    return label if label and label.casefold() not in {"default", "unknown", "n/a"} else None


def _comparison_issues(reports: Sequence[dict[str, Any]]) -> list[str]:
    """Validate the full A/B set before applying the rubric.

    Imported traces additionally need checked, independent evidence of loss-free
    capture for the same observation window. No offline report proves physical-screen A/B.
    """
    issues: list[str] = []
    scenarios: set[str] = set()
    games: set[str | None] = set()
    rates: set[float] = set()
    sources: set[str] = set()
    semantics_set: set[str] = set()
    durations: list[float] = []
    spans: list[float] = []
    for index, report in enumerate(reports, 1):
        missing: list[str] = []
        scenario = _comparison_label(report.get("scenario"))
        if scenario is None:
            missing.append("explicit scenario")
        else:
            scenarios.add(scenario)

        # A free-form scenario label is not evidence the named game ran.
        # Only the explicit idle scenario can omit game telemetry.
        process = report.get("process")
        game = process.get("game") if isinstance(process, dict) else None
        if scenario is not None and scenario.casefold() == "idle" and game is None:
            games.add(None)
        else:
            game_name = _comparison_label(game.get("name")) if isinstance(game, dict) else None
            if game_name is None:
                missing.append("process.game.name (or explicit idle scenario)")
            else:
                games.add(game_name)
            samples = game.get("samples") if isinstance(game, dict) else None
            if type(samples) is not int or samples <= 0:
                missing.append("positive process.game.samples")

        hz = _metric_float(report, "target_hz")
        if hz is None or hz <= 0:
            missing.append("positive target_hz")
        else:
            rates.add(hz)
        duration = _metric_float(report, "duration_s")
        if duration is None or duration <= 0:
            missing.append("positive duration_s")
        else:
            durations.append(duration)

        frametime = report.get("frametime")
        if not isinstance(frametime, dict):
            frametime = {}
        source = _comparison_label(frametime.get("source"))
        if source not in _NATIVE_FRAME_SEMANTICS and source not in _IMPORTED_FRAME_SOURCES:
            missing.append("recognized frametime.source")
        else:
            sources.add(source)
        semantics = _comparison_label(frametime.get("semantics"))
        if source in _NATIVE_FRAME_SEMANTICS:
            recognized = semantics == _NATIVE_FRAME_SEMANTICS[source]
        else:
            recognized = semantics in {"vblank", "present"}
        if not recognized:
            missing.append("unambiguous frametime.semantics")
        else:
            semantics_set.add(semantics)
        if source in _IMPORTED_FRAME_SOURCES:
            window = report.get("collection_window")
            covered = _covered_import_timestamps(
                frametime.get("coverage"), window, source, semantics,
            )
            coverage_matches = False
            if covered is not None and hz is not None and hz > 0 and duration is not None:
                window_s = (window["end_ns"] - window["start_ns"]) / 1_000_000_000
                actual = compute_frametime_stats(covered, hz)
                coverage_matches = (
                    duration == round(window_s, 3)
                    and all(
                        _metric_float(frametime, key) == actual[key]
                        for key in ("count", "span_s", "p50_ms", "p95_ms", "p99_ms", "max_ms")
                    )
                    and _frametime_metric(report, "drop_pct", "dropped_frame_pct") == actual["drop_pct"]
                )
            if not coverage_matches:
                missing.append("verified continuous same-window frametime coverage")
        span = _metric_float(frametime, "span_s")
        if span is None or span <= 0:
            missing.append("positive frametime.span_s")
        else:
            spans.append(span)
            # Collection duration alone says nothing about an imported clip.
            if duration is not None and duration > 0 and not math.isclose(
                span, duration, rel_tol=COMPARE_DURATION_REL_TOL
            ):
                issues.append(f"Report {index} has frametime.span_s {span:g} s outside "
                              f"duration_s {duration:g} s tolerance")
        count = frametime.get("count")
        if type(count) is not int or count < MIN_COMPARE_FRAME_INTERVALS:
            missing.append(f"at least {MIN_COMPARE_FRAME_INTERVALS} valid frame intervals")
        p50 = _frametime_metric(report, "p50_ms")
        p95 = _frametime_metric(report, "p95_ms")
        p99 = _frametime_metric(report, "p99_ms")
        if p50 is None or p95 is None or p99 is None or not 0 < p50 <= p95 <= p99:
            missing.append("valid frametime percentiles")
        max_ms = _frametime_metric(report, "max_ms")
        if max_ms is None or max_ms <= 0 or (p99 is not None and max_ms < p99) or (
            span is not None and max_ms / 1000.0 > span
            and not math.isclose(max_ms / 1000.0, span, rel_tol=1e-12)
        ):
            missing.append("valid frametime.max_ms")
        drop_pct = _frametime_metric(report, "drop_pct", "dropped_frame_pct")
        if drop_pct is None or not 0 <= drop_pct <= 100:
            missing.append("valid dropped-frame percentage")
        if missing:
            issues.append(f"Report {index} lacks " + ", ".join(missing))

    for name, values in (
        ("scenario", scenarios),
        ("game workload", games),
        ("target_hz", rates),
        ("frametime.source", sources),
        ("frametime.semantics", semantics_set),
    ):
        if len(values) > 1:
            issues.append(f"Reports have different {name} values")
    for name, values in (("duration_s", durations), ("frametime.span_s", spans)):
        if values:
            shortest, longest = min(values), max(values)
            if not math.isclose(shortest, longest, rel_tol=COMPARE_DURATION_REL_TOL):
                issues.append(f"Reports have different {name} values ({shortest:g} vs {longest:g} s)")
    return issues


def rank_reports(reports: Sequence[dict[str, Any]]) -> dict[str, Any]:
    """Rank reports by the rubric only when the whole comparison set is eligible."""
    if not reports:
        return {"ordered": [], "winner": None, "deciding_tier": "No reports"}
    if len(reports) == 1:
        return {"ordered": list(reports), "winner": None, "deciding_tier": "Single report"}

    issues = _comparison_issues(reports)
    if issues:
        return {
            "ordered": list(reports),
            "winner": None,
            "deciding_tier": "Incomparable",
            "comparisons": [],
            "incomparable_reasons": issues,
        }

    # Insertion sort using strict pairwise rubric comparison to keep tie tolerances exact.
    ordered = list(reports)
    for i in range(1, len(ordered)):
        j = i
        while j > 0:
            cmp_res, _ = _compare_pair_by_rubric(ordered[j], ordered[j - 1])
            if cmp_res < 0:
                ordered[j - 1], ordered[j] = ordered[j], ordered[j - 1]
                j -= 1
            else:
                break

    winner = ordered[0]
    _, deciding_tier = _compare_pair_by_rubric(ordered[0], ordered[1])
    comparisons: list[dict[str, str]] = []
    for runner_up in ordered[1:]:
        cmp_res, reason = _compare_pair_by_rubric(winner, runner_up)
        comparisons.append(
            {
                "winner": str(winner.get("compositor", "unknown")),
                "runner_up": str(runner_up.get("compositor", "unknown")),
                "outcome": "beats" if cmp_res < 0 else "ties",
                "reason": reason,
            }
        )

    return {
        "ordered": ordered,
        "winner": winner,
        "deciding_tier": deciding_tier,
        "comparisons": comparisons,
    }


def _fmt_opt(val: float | None, fmt: str, fallback: str = "N/A") -> str:
    return fmt.format(val) if val is not None else fallback


def _format_fourcc_modifier(scanout: dict[str, Any]) -> str:
    fourcc = scanout.get("fourcc") or "N/A"
    modifier = scanout.get("modifier")
    qcomp = scanout.get("qcom_compressed")
    parts = [str(fourcc)]
    if modifier:
        parts.append(str(modifier))
    if qcomp is True:
        parts.append("UBWC")
    return " / ".join(parts)


def _format_frametime_triple(ft: dict[str, Any]) -> str:
    p50 = _metric_float(ft, "p50_ms")
    p95 = _metric_float(ft, "p95_ms")
    p99 = _metric_float(ft, "p99_ms")
    if p50 is None and p95 is None and p99 is None:
        return "N/A"
    return f"{_fmt_opt(p50, '{:.2f}')} / {_fmt_opt(p95, '{:.2f}')} / {_fmt_opt(p99, '{:.2f}')}"


def _format_proc_cell(report: dict[str, Any]) -> str:
    cpu = _metric_float(report, "process", "compositor", "avg_cpu_pct")
    rss = _metric_float(report, "process", "compositor", "avg_rss_mb")
    if cpu is None and rss is None:
        return "N/A"
    return f"{_fmt_opt(cpu, '{:.1f}%')} / {_fmt_opt(rss, '{:.1f} MB')}"


def _format_power_cell(report: dict[str, Any]) -> str:
    power = report.get("power") or {}
    avg_w = _metric_float(report, "power", "avg_power_w")
    if avg_w is not None:
        filtered = int(power.get("bogus_filtered_samples") or 0)
        suffix = " (V*I guarded)" if filtered > 0 else ""
        return f"{avg_w:.2f} W{suffix}"
    if int(power.get("idle_full_samples") or 0) > 0:
        return "Idle/Full (filtered)"
    return "N/A"


def _format_thermal_cell(report: dict[str, Any]) -> str:
    cpu = _metric_float(report, "thermals", "avg_cpu_c")
    gpu = _metric_float(report, "thermals", "avg_gpu_c")
    soc_max = _metric_float(report, "thermals", "max_soc_c")
    if cpu is not None and gpu is not None:
        return f"CPU {cpu:.1f} / GPU {gpu:.1f}"
    if cpu is not None:
        return f"CPU {cpu:.1f}"
    if gpu is not None:
        return f"GPU {gpu:.1f}"
    if soc_max is not None:
        return f"Max {soc_max:.1f}"
    return "N/A"


def compare_reports_markdown(reports: Sequence[dict[str, Any]]) -> str:
    """Render a side-by-side Markdown comparison table and rubric verdict."""
    ranking = rank_reports(reports)
    lines: list[str] = [
        "# AYN Odin 3 Compositor A/B Benchmark Comparison",
        "",
        "| Compositor | Scenario | Refresh Hz | Direct Scanout % | FourCC / Modifier | Frametime P50 / P95 / P99 (ms) | Dropped Frames % | Compositor CPU / RSS | Real Battery Power (W) | Thermal (C) |",
        "| --- | --- | ---: | ---: | --- | --- | ---: | --- | --- | --- |",
    ]

    for rep in reports:
        scanout = rep.get("scanout") or {}
        ft = rep.get("frametime") or {}
        hz = _metric_float(rep, "target_hz")
        ds_pct = _metric_float(rep, "scanout", "direct_scanout_pct")
        drop_pct = _frametime_metric(rep, "drop_pct", "dropped_frame_pct")

        row = [
            str(rep.get("compositor", "unknown")),
            str(rep.get("scenario", "unknown")),
            _fmt_opt(hz, "{:.0f}"),
            _fmt_opt(ds_pct, "{:.1f}%"),
            _format_fourcc_modifier(scanout),
            _format_frametime_triple(ft),
            _fmt_opt(drop_pct, "{:.2f}%"),
            _format_proc_cell(rep),
            _format_power_cell(rep),
            _format_thermal_cell(rep),
        ]
        lines.append("| " + " | ".join(row) + " |")

    lines.append("")
    lines.append("## Verdict")
    lines.append("")
    lines.append(
        "**Rubric:** Functionality completeness > Frametime & latency > Lower power consumption"
    )

    winner = ranking["winner"]
    if winner is None:
        lines.append("")
        if not reports:
            lines.append("No benchmark reports provided.")
        elif len(reports) == 1:
            lines.append("At least two benchmark reports are needed for a verdict.")
        else:
            lines.append("- **Result:** Incomparable (no winner).")
            lines.extend(f"  - {reason}." for reason in ranking["incomparable_reasons"])
        return "\n".join(lines) + "\n"

    win_name = str(winner.get("compositor", "unknown"))
    deciding = str(ranking["deciding_tier"])
    lines.append("")
    if deciding == "Tie":
        lines.append(f"- **Result:** Tie led by **{win_name}** (within tie tolerances across all tiers).")
    else:
        lines.append(f"- **Winner:** **{win_name}** (decided by **{deciding}**).")

    for comp in ranking.get("comparisons", []):
        lines.append(
            f"- **{comp['winner']}** {comp['outcome']} **{comp['runner_up']}** on {comp['reason']}."
        )

    ordered_names = [str(r.get("compositor", "unknown")) for r in ranking["ordered"]]
    lines.append(f"- **Ranking:** {' > '.join(ordered_names)}")
    return "\n".join(lines) + "\n"


def _load_report(path: str | Path) -> dict[str, Any]:
    with Path(path).open("r", encoding="utf-8") as fh:
        data = json.load(fh)
    if not isinstance(data, dict):
        raise ValueError(f"Expected JSON object in {path}")
    return data


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="AYN Odin 3 real-hardware compositor telemetry & A/B benchmark tool."
    )
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument(
        "--collect",
        action="store_true",
        help="Collect live read-only telemetry into a JSON report.",
    )
    mode.add_argument(
        "--compare",
        nargs="+",
        metavar="JSON",
        help="Compare two or more collector JSON reports side-by-side.",
    )

    # Collector flags
    parser.add_argument("--compositor", default="unknown", help="Compositor name (e.g. sway-vulkan, kwin_wayland, gamescope).")
    parser.add_argument("--scenario", default="default", help="Benchmark scenario label (use 'idle' for no game).")
    parser.add_argument("--seconds", type=float, default=30.0, help="Collection duration in seconds.")
    parser.add_argument("--hz", type=float, default=120.0, help="Target display refresh rate (60 or 120).")
    parser.add_argument("--planes-bin", default="libexec/odin3-planes", help="Path to read-only odin3-planes helper binary.")
    parser.add_argument("--game-proc", default=None, help="Game process name to track CPU% and RSS MB; required for game ranking.")
    parser.add_argument("--interval-ms", type=int, default=100, help="Polling interval in milliseconds.")
    parser.add_argument(
        "--frametime-csv", default=None,
        help="Optional frametime CSV. Ranking requires absolute vblank_ns/presented_ns and coverage.",
    )
    parser.add_argument(
        "--frametime-log",
        default=None,
        help="Optional wp_presentation / compositor frame-event log input.",
    )
    parser.add_argument(
        "--frametime-coverage",
        default=None,
        help=("Independent capture JSON (CLOCK_MONOTONIC, boot_id, source, semantics, heartbeats); "
              "required for imported frametime ranking. See _covered_import_timestamps."),
    )
    parser.add_argument(
        "--vblank-device",
        default=None,
        help="Optional DRM device (/dev/dri/card0, card1) or sysfs drm_vblank file for live vblank sampling.",
    )
    parser.add_argument(
        "--vblank-crtc",
        type=int,
        default=None,
        help="Optional DRM CRTC pipe index (0, 1, ...) for DRM_IOCTL_WAIT_VBLANK.",
    )
    parser.add_argument("--battery-uevent", default="/sys/class/power_supply/battery/uevent", help="Battery uevent path.")
    parser.add_argument("--thermal-root", default="/sys/class/thermal", help="Thermal zones root directory.")
    parser.add_argument("--out", default=None, help="Output JSON report path for --collect.")

    # Compare flags
    parser.add_argument("--markdown", default=None, help="Optional Markdown output file path for --compare.")
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)

    if args.collect:
        if not args.out:
            parser.error("--collect requires --out <json>")
        report = collect_live_report(
            compositor=args.compositor,
            scenario=args.scenario,
            seconds=args.seconds,
            hz=args.hz,
            planes_bin=args.planes_bin,
            game_proc=args.game_proc,
            interval_ms=args.interval_ms,
            frametime_csv=args.frametime_csv,
            frametime_log=args.frametime_log,
            frametime_coverage=args.frametime_coverage,
            vblank_device=args.vblank_device,
            vblank_crtc=args.vblank_crtc,
            battery_uevent_path=args.battery_uevent,
            thermal_root=args.thermal_root,
        )
        out_path = Path(args.out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        return 0

    # --compare mode
    if len(args.compare) < 2:
        parser.error("--compare requires at least two JSON report paths")
    reports = [_load_report(p) for p in args.compare]
    md = compare_reports_markdown(reports)
    if args.markdown:
        md_path = Path(args.markdown)
        md_path.parent.mkdir(parents=True, exist_ok=True)
        md_path.write_text(md, encoding="utf-8")
    sys.stdout.write(md)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
