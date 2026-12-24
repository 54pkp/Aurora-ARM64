#!/usr/bin/env python3
"""Compare offline Odin 3 color and scanout evidence without opening a display."""

import argparse
import hashlib
import json
import math
import re
import runpy
import struct
import sys
from functools import lru_cache
from pathlib import Path

# These are CPU model outputs for one specific panel-native Gamma 2.2 profile.
# See docs/odin3-compositors.zh-CN.md, 100 nit reference white, 650 nit peak.
TABLES = {
    "165de87e0bfe806cd2ce57fd385245a9ac03c3f6bae380f0400d8fc8d3721b97": "neutral",
    "43cbac736fbf0758ce8a1c9692dc3ea9db4b7369e789ef2304ba728dd5981db1": "uniform",
}
PHASES = ["full", "menu", "resumed"]
GAME_PHASES = ("full", "resumed")
TEN_BIT = ("XR30", "AR30", "XB30", "AB30")
RGB_FORMATS = TEN_BIT + ("AR24", "XR24", "AB24", "XB24")
BT2020 = [708000, 292000, 170000, 797000, 131000, 46000, 312700, 329000]
# wp_color_manager_v1.transfer_function. These describe encoding only.
CURVES = {
    1: "bt1886", 2: "gamma22", 3: "gamma28", 4: "st240", 5: "ext-linear",
    6: "log-100", 7: "log-316", 8: "xvycc", 9: "srgb", 10: "ext-srgb",
    11: "pq", 12: "st428", 13: "hlg", 14: "compound-power-2-4",
}
MAX_SIZE = 256 * 1024
PRESENT_FLAGS = 0x02 | 0x04 | 0x08  # hw_clock | hw_completion | zero_copy


def require(ok):
    if not ok:
        raise ValueError("invalid or incomplete evidence")


def uint(n, minimum=0, limit=2**32):
    require(type(n) is int and minimum <= n < limit)
    return n


def array(x, size=None):
    require(isinstance(x, list) and (size is None or len(x) == size))
    return x


def unique_object(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs))
    return obj


def finite(s):
    n = float(s)
    require(math.isfinite(n))
    return n


def integer(s):
    # Bound conversion before int(), including on older Python releases.
    require(len(s) <= 20)
    return int(s)


def load(stream, limit=MAX_SIZE):
    raw = stream.read(limit + 1)
    require(len(raw) <= limit)
    data = json.loads(
        raw.decode("utf-8"), object_pairs_hook=unique_object,
        parse_constant=finite, parse_float=finite, parse_int=integer,
    )
    require(isinstance(data, (dict, list)))
    return data


def output_name(name, names):
    if name is None:
        return None
    require(isinstance(name, str) and 0 < len(name) <= 256 and name not in names)
    names.add(name)
    # Omit free-form output names. Preserve array order and connector names.
    if re.fullmatch(r"(?:DSI|eDP|DP|HDMI-A|HDMI-B|WL|HEADLESS)-[0-9]{1,4}", name):
        return name
    return None


def sway(data):
    """Whitelist GET_OUTPUTS fields. Older Sway may omit either HDR bit."""
    outputs, names = [], set()
    for row in array(data):
        name = output_name(row["name"], names)
        active = row.get("active")
        # Older Sway omits power. Explicit off/null cannot attest a live output.
        power = row.get("power", True)
        features = row.get("features")
        require(features is None or isinstance(features, dict))
        supported = features.get("hdr") if features is not None else None
        applied = row.get("hdr")
        for flag in (active, power, supported, applied):
            require(flag is None or type(flag) is bool)
        outputs.append({
            "name": name, "active": active,
            # A disconnected output can still carry its previous description.
            "features": {"hdr": supported}, "hdr": applied if active is True and power is True else None,
        })
    return outputs


def encoding(row):
    """wp_image_description_info_v1.done requires a complete parametric record."""
    state, icc = row["status"], row["icc"]
    require(type(icc) is bool)
    if state == "failed":
        uint(row["failure_cause"])
    else:
        require(row.get("failure_cause") is None)
    fields = (
        "tf_named", "tf_power_x10000", "primaries_named", "primaries_xy",
        "min_lum_x10000", "max_lum", "reference_lum", "target_primaries_xy",
        "target_min_lum_x10000", "target_max_lum", "target_max_cll", "target_max_fall",
    )
    if state != "ready":
        require(not icc and all(row.get(key) is None for key in fields))
        return "unknown"
    if icc and all(row.get(key) is None for key in fields):
        return "icc"
    tf, power, prim = (row.get(k) for k in fields[:3])
    if power is not None:
        uint(power, 1)
    require(tf or power)
    if tf and power:
        require({2: 22000, 3: 28000}.get(tf) == power)
    for key in ("primaries_xy", "target_primaries_xy"):
        for n in array(row[key], 8):
            require(type(n) is int and -(2**31) <= n < 2**31)
    # wlroots 0.20.2 render/color.c, encoded in millionths of CIE 1931 xy.
    if prim == 6:
        require(row["primaries_xy"] == BT2020)
    white = uint(row["reference_lum"], 1)
    require(uint(row["min_lum_x10000"]) < white * 10000 and white <= uint(row["max_lum"]))
    require(uint(row["target_min_lum_x10000"]) < uint(row["target_max_lum"]) * 10000)
    for key in ("target_max_cll", "target_max_fall"):
        if row.get(key) is not None:
            uint(row[key])
    if tf == 11 and prim == 6:
        return "pq-bt2020"
    if tf is None:
        return {22000: "gamma22", 28000: "gamma28"}.get(power, "power")
    return CURVES.get(tf, "unknown")


def probe(data):
    """Advertised input features and current output descriptions are separate."""
    require(data["schema"] == "odin3-hdr-probe-v1" and data["complete"] is True)
    manager = uint(data["manager_version"])
    bound = uint(data["bound_version"])
    require(bool(bound) == bool(manager) and bound <= min(2, manager))
    ranges = {
        "features": (0, 9), "intents": (0, 6 if bound == 2 else 5),
        "transfer_functions": (1, 15 if bound == 2 else 14), "primaries": (1, 11),
    }
    for key, bounds in ranges.items():
        values = [uint(v, *bounds) for v in array(data[key])]
        require(len(set(values)) == len(values) <= 64 and (manager or not values))
    require(not manager or 0 in data["intents"])  # mandatory perceptual intent
    require(6 not in data["features"] or 5 in data["features"])
    names = set()
    outputs = []
    require(len(array(data["outputs"])) <= 32)
    for row in data["outputs"]:
        name, state = output_name(row["name"], names), row["status"]
        require(state in ("ready", "failed", "unavailable"))
        require(bool(manager) == (state != "unavailable"))
        for field, key in (
            ("tf_named", "transfer_functions"), ("primaries_named", "primaries")
        ):
            if row.get(field) is not None:
                uint(row[field], *ranges[key])
        output = {"name": name, "status": state, "encoding": encoding(row)}
        if state == "failed":
            output["failure_cause"] = row["failure_cause"]
        outputs.append(output)
    return {
        "manager_version": manager,
        "bound_version": bound,
        "parametric": 1 in data["features"],
        "pq": 11 in data["transfer_functions"],
        "bt2020": 6 in data["primaries"],
        "outputs": outputs,
    }


def blob_property(props, name):
    by_name = {}
    for prop in array(props):
        key = prop["name"]
        require(isinstance(key, str) and key not in by_name)
        by_name[key] = uint(prop["flags"])
    # Inventory only. IMMUTABLE and ATOMIC qualify the BLOB type, but
    # another type bit must not make an invalid attribute look like HDR.
    return by_name.get(name, 0) & ~(4 | (1 << 31)) == 16  # DRM_MODE_PROP_BLOB


def caps(data):
    """Read only inventory. Leave LUT path matching to --odin-color-check."""
    require(data["complete"] is True and type(data["plane_color_api"]) is bool)
    uint(data["connector"], 1)
    uint(data["panel_crtc"], 1)
    ids = [uint(p["id"], 1) for p in array(data["planes"])]
    require(ids and len(set(ids)) == len(ids))
    return {
        "hdr_metadata_property": blob_property(
            data["connector_props"], "HDR_OUTPUT_METADATA"
        ),
        "plane_color_api": data["plane_color_api"],
        "crtc_lut": blob_property(data["crtc_props"], "DPU_3D_LUT"),
    }


def known_modifier(value):
    return (
        isinstance(value, str)
        and bool(re.fullmatch("0x[0-9a-f]{16}", value))
        and value not in ("0x00ffffffffffffff", "0xffffffffffffffff")
    )


def primary_phase(run, phase):
    """Recheck the anonymous odin3-panel-report summary. It has no color state."""
    shown = uint(phase["presented"], 1)
    zero = uint(phase["zero"])
    require(uint(phase["submitted"]) >= shown >= zero >= uint(phase["longest_zero"]))
    require(uint(phase["hardware"]) <= shown)
    if phase["verdict"] != "primary-consistent":
        return None
    require(shown == zero == phase["hardware"] and uint(phase["observations"]) >= 3)
    require(phase["longest_zero"] >= uint(run["streak_frames"], 2) >= run["output_hz"] // 4)
    (plane,) = array(phase["planes"], 1)
    ident, fourcc, rotation, modifier, width, height, dw, dh = array(plane, 8)
    uint(ident, 1)
    require([width, height] == run["buffer"] and [dw, dh] == [1080, 1920])
    require(fourcc in RGB_FORMATS and known_modifier(modifier))
    transform = uint(run["wl_transform"])
    if run["pre_rotated"] is True:
        require([width, height] == [1080, 1920] and transform in (1, 3))
        require(uint(rotation) == 1)
    else:
        require([width, height] == [1920, 1080] and transform == 0)
        require(uint(rotation) in (2, 8))
    if "flips" in phase:
        f = phase["flips"]
        require(f["state"] == "aligned")
        require(uint(f["matched"]) == uint(f["expected"]) == shown)
        require(uint(f["duplicate"]) == 0 and uint(f["framebuffers"]) >= 2)
        require(uint(f["snapshots"]) == phase["observations"])
        require(f["requested_rotation"] == [0 if rotation == 1 else rotation])
    return fourcc


def panel(data):
    require(data["phase_order"] == PHASES and data.get("scope", "panel") == "panel")
    require(data["planes_columns"] == [
        "id", "format", "kms_rotation", "modifier",
        "width", "height", "dst_width", "dst_height",
    ])
    require(array(data["runs"]) and re.fullmatch("[0-9a-f]{64}", data["input_sha256"]))
    counts = {"completed_runs": 0, "failed_runs": 0, "primary_runs": 0, "flip_aligned_runs": 0,
                  "ten_bit_client_runs": 0, "ten_bit_primary_runs": 0, "menu_zero": 0}
    for run in data["runs"]:
        require(run["compositor"] in ("sway", "sway-vk", "kwin"))
        if "exit_code" in run:
            require("phases" not in run and type(run["exit_code"]) is int)
            counts["failed_runs"] += 1
            continue
        require(uint(run["output_hz"]) in (60, 120) and type(run["pre_rotated"]) is bool)
        require(run.get("scope", "panel") == "panel")
        failures = uint(run["atomic_failures"])
        for bits in array(run["rgb_bits"], 3):
            uint(bits, 1, 33)
        phases = run["phases"]
        formats = {key: primary_phase(run, phases[key]) for key in PHASES}
        totals = run["totals"]
        require(sum(phases[k]["presented"] for k in PHASES) <= uint(totals["presented"]))
        zero = sum(phases[k]["zero"] for k in PHASES)
        require(zero <= uint(totals["zero_copy"]) <= totals["presented"])
        require(uint(totals["submitted"]) == totals["presented"]
                + uint(totals["discarded"]) + uint(totals["timed_out"]))
        counts["completed_runs"] += 1
        counts["ten_bit_client_runs"] += run["rgb_bits"] == [10, 10, 10]
        counts["menu_zero"] += phases["menu"]["zero"]
        if formats["full"] and formats["resumed"] and not failures:
            counts["primary_runs"] += 1
            counts["flip_aligned_runs"] += all("flips" in phases[k] for k in GAME_PHASES)
            counts["ten_bit_primary_runs"] += all(formats[k] in TEN_BIT for k in GAME_PHASES)
    return counts


def flip_key(value):
    seq, at, crtc, plane, fb, rotation = array(value, 6)
    for n in (seq, crtc, plane, fb):
        uint(n, 1)
    require(uint(at, 1, 2**63) % 1000 == 0 and uint(rotation) in (0, 2, 8))
    return tuple(value)


# Linux uapi/drm/drm_mode.h, little-endian ARM64. The last two bytes
# are C structure padding, not an extra CTA field or an HDMI checksum.
HDR_BLOB = struct.Struct("<IBB12H2x")
SIGNAL_FIELDS = ("type", "eotf", "descriptor")


def decode_blob(raw):
    require(len(raw) == HDR_BLOB.size)
    kind, eotf, descriptor, *values = HDR_BLOB.unpack(raw)
    result = {"type": kind, "eotf": eotf, "descriptor": descriptor}
    if kind == descriptor == 0:
        # Keep encoded units and explicit zero values. They do not measure
        # the display or establish that it is currently using this blob.
        result.update(
            primaries_xy_x50000=values[:6], white_xy_x50000=values[6:8],
            mastering_max=values[8], mastering_min_x10000=values[9],
            max_cll=values[10], max_fall=values[11],
        )
    return result


def signal_kind(fields):
    return "pq-static" if fields == (0, 2, 0) else "other"


def standalone_blob(raw):
    result = decode_blob(raw)
    result["signal"] = signal_kind(tuple(result[k] for k in SIGNAL_FIELDS))
    result["binding"] = "unknown"
    return result


def metadata(blob):
    """Classify only the standard connector signal, independently of source."""
    if blob is None:
        return "unknown"
    if not uint(blob["blob_id"]):
        require(all(blob.get(k) is None for k in (*SIGNAL_FIELDS, "raw_hex")))
        return "unset"
    if "raw_hex" in blob:
        text = blob["raw_hex"]
        require(isinstance(text, str) and re.fullmatch(r"[a-fA-F0-9]{64}", text))
        decoded = decode_blob(bytes.fromhex(text))
        for key in SIGNAL_FIELDS:
            if key in blob:
                require(uint(blob[key]) == decoded[key])
        return signal_kind(tuple(decoded[k] for k in SIGNAL_FIELDS))
    return signal_kind((uint(blob["type"]), uint(blob["eotf"], 0, 256),
                        uint(blob["descriptor"], 0, 256)))


def active_table(color):
    pipeline = uint(color.get("pipeline", 0))
    model = TABLES.get(color.get("lut_sha256"))
    bypass = array(color.get("bypass", []))
    if pipeline and model and len(bypass) == 2 and all(b is False for b in bypass):
        return pipeline, model
    return None


@lru_cache(maxsize=1)
def plane_checker():
    # Reuse the existing offline snapshot checks. The scanout test's main is
    # never invoked and the module path is independent of input data.
    path = Path(__file__).resolve().with_name("odin3-scanout-test.py")
    return runpy.run_path(str(path))["panel_sample"]


def snapshot(rows, data, flip):
    _, at, crtc, plane, fb, rotation = flip
    ids = set()
    for row in rows:
        for key in ("crtc", "panel_crtc", "plane", "fb"):
            uint(row[key], 1)
        require(row["plane"] not in ids)
        ids.add(row["plane"])
        uint(row["rotation_mask"])
        uint(row["t_ns"], 1, 2**63)
        require(type(row["stable"]) is bool)
        if row["type"] == "primary" and row["crtc"] == crtc:
            for key in ("origin", "destination"):
                require(all(type(n) is int for n in array(row[key], 2)))
            for n in array(row["source_xywh"], 4):
                require(type(n) in (int, float))
    # The snapshot must be from the same refresh period. Do not use a
    # neighboring flip when correlating an individual color binding.
    _, tag = plane_checker()(
        rows, data["buffer"], data["wl_transform"],
        (at, at + (10**9 - 1) // data["hz"]),
    )
    if tag and tag[:3] == (crtc, plane, rotation or 1) and tag[-1] == fb:
        return tag
    return None


def observations(data):
    """One output, one interval. No joins to the separate inventory or history."""
    require(data["schema"] == "odin3-hdr-observations-v1")
    require(data["scope"] in ("fixture", "panel") and data["output"] == "DSI-1")
    require(data["source"] in ("sdr-gamma22-native", "hdr10", "unknown"))
    require(data["path"] in ("plane", "compositor", "off", "unknown"))
    hz = uint(data["hz"])
    require(hz in (60, 120) and array(data["frames"]))
    uint(data["wl_transform"])
    for n in array(data["buffer"], 2):
        uint(n, 1)
    signatures, buffers, tables, signals = set(), set(), set(), set()
    issues = set()
    last_seq = last_at = last_snapshot = 0
    if data["path"] == "compositor":
        issues.add("composited")
    direct = data["path"] != "compositor"
    linked = True
    for frame in data["frames"]:
        seq, at, flags = array(frame["feedback"], 3)
        uint(seq, 1)
        uint(at, 1, 2**63)
        uint(flags, 0, 16)
        flip = flip_key(frame["flip"])
        if (seq, at) != flip[:2] or seq <= last_seq or at <= last_snapshot:
            issues.add("feedback-mismatch")
            linked = False
        if last_at:
            # This fixture format covers fixed 60/120 Hz only. Reject deltas
            # that round to a different number of refresh cycles.
            delta = (at - last_at) * hz - (seq - last_seq) * 10**9
            if abs(delta) >= 500_000_000:
                issues.add("refresh-mismatch")
                linked = False
        last_seq, last_at = seq, at
        require(frame["direct"] is None or type(frame["direct"]) is bool)
        if frame["direct"] is not True:
            issues.add("no-direct-decision")
            direct = False
        if flags & PRESENT_FLAGS != PRESENT_FLAGS:
            issues.add("missing-presentation-flags")
            direct = False
        rows = array(frame["planes"])
        tag = snapshot(rows, data, flip)
        last_snapshot = max((p["t_ns"] for p in rows if p["crtc"] == flip[2]), default=at)
        if tag is None:
            issues.add("plane-mismatch")
            linked = False
        else:
            signatures.add(tag[:-1])
            buffers.add(tag[-1])
            if tag[3] not in RGB_FORMATS or not known_modifier(tag[4]):
                issues.add("unknown-format-or-modifier")
                direct = False
        color = frame.get("color")
        if color is None or flip_key(color["flip"]) != flip:
            issues.add("missing-color" if color is None else "color-flip-mismatch")
            tables.add(None)
            signals.add("unknown")
            continue
        signals.add(metadata(color.get("metadata")))
        tables.add(active_table(color))

    count = len(data["frames"])
    if len(signatures) > 1:
        issues.add("plane-changed")
        linked = False
    if count < 3 or len(buffers) < 2:
        issues.add("insufficient-samples")
        direct = False
    direct &= linked
    signal = "unknown"
    if linked:
        signal = next(iter(signals)) if len(signals) == 1 else "mixed"
    model = None
    if linked and len(tables) == 1 and None not in tables:
        _, model = next(iter(tables))
    auto = "unverified"
    if model and data["source"] == "hdr10":
        auto = "possible-double-mapping"
    elif (model and data["source"] == "sdr-gamma22-native" and data["path"] == "plane"
          and signals <= {"unknown", "unset"}):
        auto = "plane-lut-consistent"
    if data["path"] == "plane" and data["source"] == "sdr-gamma22-native":
        if linked and not model:
            issues.add("unconfirmed-lut")
        if not signals <= {"unknown", "unset"}:
            issues.add("conflicting-signal")
    aligned = direct and auto == "plane-lut-consistent"
    result = {
        "scope": data["scope"], "frames": count,
        "scanout": "primary-aligned" if direct else "unverified",
        "table": model, "auto_hdr": auto, "hdr10_metadata": signal,
        "coexistence": "indicators-aligned" if aligned else "unverified",
    }
    if issues:
        result["issues"] = sorted(issues)
    return result


# This is a separate, explicitly opted-in lab contract. Do not use its
# classification as the legacy native-gamma Lab verdict.
DSI650_SCHEMA = "odin3-hdr-dsi650-pq-observations-v1"
LUT32 = struct.Struct("<4I")
DSI650_COUNTS = (257, 17**3)
DSI650_SIZES = tuple(n * LUT32.size for n in DSI650_COUNTS)


def dsi650_reference(raw, pin):
    require(re.fullmatch(r"[0-9a-f]{64}", pin) and len(raw) == sum(DSI650_SIZES))
    require(hashlib.sha256(raw).hexdigest() == pin)
    split = DSI650_SIZES[0]
    # Mirror shape, gray order and exact endpoint of the candidate C guard.
    peak = 46200 * 65537
    for i, (r, g, b, pad) in enumerate(LUT32.iter_unpack(raw[:split])):
        v = ((i * 65535 + 128) // 256) * 65537
        require((r, g, b, pad) == (v, v, v, 0))
    cube = tuple(LUT32.iter_unpack(raw[split:]))
    require(all(pad == 0 and all(ch <= peak and ch % 65537 == 0 for ch in (r, g, b))
                for r, g, b, pad in cube))
    gray = cube[::1 + 17 + 17**2]
    require(gray[0] == (0, 0, 0, 0) and gray[-1] == (peak, peak, peak, 0))
    require(all(r == g == b for r, g, b, _ in gray)
            and all(a[0] < b[0] for a, b in zip(gray, gray[1:])))
    return tuple(hashlib.sha256(blob).hexdigest() for blob in (raw[:split], raw[split:]))


def dsi650_binding(frame, stop, expected):
    color = frame.get("color")
    if not isinstance(color, dict):
        return None
    flip = flip_key(frame["flip"])
    _, at, crtc, _, _, _ = flip
    sample = uint(color["t_ns"], 1, 2**63)
    selected = [p["t_ns"] for p in frame["planes"] if
                (p["crtc"], p["plane"], p["fb"]) == flip[2:5]]
    if flip_key(color["flip"]) != flip or not at <= sample < stop or selected != [sample]:
        return None
    signal = color["signal"]
    conn = uint(signal["connector"], 1)
    if not (uint(signal["crtc"], 1) == crtc and signal["colorspace"] == "BT2020_RGB"
            and signal["source_explicit"] is True
            and tuple(uint(signal[key]) for key in ("source_tf", "source_primaries",
                                                   "output_tf", "output_primaries")) == (2, 1, 11, 6)):
        return None
    # A name/summary alone, or metadata fetched from a different frame, is
    # not a bound connector property. Require the nonzero ID and raw bytes.
    blob = color.get("metadata")
    if not isinstance(blob, dict) or "raw_hex" not in blob or metadata(blob) != "pq-static":
        return None
    pipeline = uint(color["pipeline"], 1)
    first, last = array(color["ops"], 2)
    ids = [uint(op["id"], 1) for op in (first, last)]
    blobs = [uint(op["data_blob_id"], 1) for op in (first, last)]
    if pipeline != ids[0] or ids[0] == ids[1] or blobs[0] == blobs[1]:
        return None
    for i, op in enumerate((first, last)):
        if not (uint(op["type"]) == (1, 4)[i] and uint(op["size"]) == (257, 17)[i]
                and uint(op["next"]) == (ids[1], 0)[i] and uint(op["interp"]) == 0
                and op["bypass"] is False and uint(op["data_bytes"]) == DSI650_SIZES[i]
                and op["data_sha256"] == expected[i]):
            return None
    return (conn, pipeline, *ids, *blobs, blob["blob_id"], blob["raw_hex"].lower())


def dsi650_pq(data, expected, pin):
    """Cross-check saved state, never collect it or authorize a lab."""
    require(data["schema"] == DSI650_SCHEMA)
    frames = array(data["frames"])
    # Reuse strict direct/feedback/geometry/identity checks, but not the
    # old native-gamma table classifier. Unknown source cannot inherit it.
    evidence = dict(data, schema="odin3-hdr-observations-v1", source="unknown",
                    frames=[{k: f[k] for k in ("feedback", "flip", "direct", "planes")}
                            for f in frames])
    scanout = observations(evidence)["scanout"]
    issues = set()
    if (data["hz"] != 120 or data["source"] != "sdr-gamma22-bt709"
            or data["path"] != "plane"):
        issues.add("wrong-dsi650-stage")
    if scanout != "primary-aligned":
        issues.add("no-primary-scanout")
    bindings = set()
    for i, frame in enumerate(frames):
        _, at, crtc, plane, fb, _ = flip_key(frame["flip"])
        stop = at + (10**9 - 1) // 120
        if i + 1 < len(frames):
            stop = min(stop, flip_key(frames[i + 1]["flip"])[1])
        formats = [p.get("fourcc") for p in frame["planes"] if
                   (p["crtc"], p["plane"], p["fb"]) == (crtc, plane, fb)]
        if formats not in (["AR24"], ["XR24"]):
            issues.add("source-framebuffer-not-reviewed")
        try:
            bindings.add(dsi650_binding(frame, stop, expected))
        except (ValueError, TypeError, LookupError, AttributeError):
            bindings.add(None)
    if len(bindings) != 1 or None in bindings:
        issues.add("same-flip-pq-state-unconfirmed")
    return {
        "scope": data["scope"], "frames": len(frames), "scanout": scanout,
        "pq_binding": "unverified" if issues else "same-flip-indicators-aligned",
        "candidate_lut_sha256": pin, "device_acceptance": "not_verified",
        "issues": sorted(issues),
    }


def dsi650_saved(path):
    # The reference is a saved build artifact, never a DRM/sysfs/live input.
    require(path != "-" and not path.startswith(("//", "\\\\")))
    p = Path(path).resolve(strict=True)
    require(not str(p).startswith("\\\\") and p.is_file()
            and not (p.anchor == "/" and p.parts[1] in {"dev", "proc", "sys"}))
    return p


def read_input(stream, key, handlers):
    if key == "hdr_blob":
        return standalone_blob(stream.read(HDR_BLOB.size + 1))
    limit = 8 * MAX_SIZE if key in ("observations", "dsi650_pq") else MAX_SIZE
    return handlers[key](load(stream, limit))


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    handlers = {
        "probe": probe, "sway": sway, "caps": caps, "panel": panel,
        "observations": observations,
    }
    for key, description in (
        ("probe", "odin3-hdr-probe output"),
        ("sway", "Sway GET_OUTPUTS array"),
        ("caps", "odin3-planes --color-caps output"),
        ("panel", "odin3-panel-report history"),
        ("observations", "same-flip color and plane records"),
    ):
        parser.add_argument("--" + key, metavar="JSON", action="append",
                            help=description + " (file or - for stdin)")
    parser.add_argument("--hdr-blob", action="append", metavar="BINARY",
                        help="unbound DRM hdr_output_metadata (ARM64 LE file or -)")
    parser.add_argument("--dsi650-pq", action="append", metavar="JSON",
                        help="saved experimental same-flip PQ observations")
    parser.add_argument("--candidate-lut", metavar="FILE",
                        help="reviewed candidate LUT export (not observation input)")
    parser.add_argument("--candidate-lut-sha256", metavar="SHA256",
                        help="digest from independently reviewed build provenance")
    options = vars(parser.parse_args())
    reference, pin = options.pop("candidate_lut"), options.pop("candidate_lut_sha256")
    paths = {}
    for key, values in options.items():
        if values:
            if len(values) != 1:
                parser.error(f"expected one --{key.replace('_', '-')} input")
            paths[key] = values[0]
    if not any(paths.values()) or list(paths.values()).count("-") > 1:
        parser.error("specify at least one file, with at most one stdin")
    if "dsi650_pq" in paths or reference is not None or pin is not None:
        if "dsi650_pq" not in paths or not reference or not pin:
            parser.error("DSI650 PQ requires observations, reviewed LUT and SHA-256 pin")
        try:
            with dsi650_saved(reference).open("rb") as source:
                expected = dsi650_reference(source.read(sum(DSI650_SIZES) + 1), pin)
        except (OSError, ValueError, RuntimeError):
            parser.error("invalid candidate LUT reference or SHA-256 pin")
        handlers["dsi650_pq"] = lambda data: dsi650_pq(data, expected, pin)
    result = {"schema": "odin3-hdr-report-v1", "visual_effect": "unverified",
              "frame_generation": "unverified"}
    for key, path in paths.items():
        try:
            if path == "-":
                result[key] = read_input(sys.stdin.buffer, key, handlers)
            else:
                path = dsi650_saved(path) if key == "dsi650_pq" else Path(path)
                require(path.is_file())
                with path.open("rb") as stream:
                    result[key] = read_input(stream, key, handlers)
        except (OSError, ValueError, TypeError, LookupError, AttributeError,
                RuntimeError, OverflowError):
            parser.error(f"invalid or incomplete --{key.replace('_', '-')} input")
    print(json.dumps(result, indent=2, allow_nan=False))


if __name__ == "__main__":
    main()
