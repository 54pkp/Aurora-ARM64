#!/usr/bin/env python3
"""Overlay diff for the Steam-mode 1:1 acceptance ledger.

Inputs are an **official screenshot** and a **real Odin 3 screenshot** of the
same interface at the same resolution (normally 1920x1080).  The tool:

* searches small integer translations of the Odin 3 image (``--max-shift``,
  default +/-8 px) to overlay it on the official screenshot;
* marks a pixel as different when its largest RGB channel difference is
  greater than ``--tolerance`` (default 16 of 255, i.e. 6.3% of full scale);
* reports ``diff% = different pixels / compared (overlapping) pixels * 100``;
* finds difference hotspots (``--block`` px blocks, default 8; a block is
  active when at least ``--hotspot-min-share`` of its pixels differ, default
  10%; 4-connected active blocks form a hotspot) and their pixel bounding
  boxes;
* writes a difference visualisation PNG (darkened official frame, differing
  pixels in red, primary hotspot box in yellow) and optionally a 50/50 blend
  PNG and a JSON report.

Acceptance rule (README "Steam official game-mode 1:1 acceptance"): an
interface passes when the official screenshot overlaid with the Odin 3 real
screenshot has a screen difference <= 1%.  This tool measures; Dot makes the
pass/fail ruling and records the diff% and the main difference areas.

Offset convention: ``offset = (dx, dy)`` is the integer shift applied to the
Odin 3 image (positive dx moves it right, positive dy moves it down) to align
it with the official screenshot.  The comparison is
``official[y, x]`` vs ``odin3[y - dy, x - dx]`` over the overlapping area.
The denominator is the number of overlapping pixels, so a non-zero offset
leaves the uncovered border band out of the comparison.

The tolerance is deliberately parameterised: 0 is an exact comparison, the
default 16 tolerates small codec/antialiasing/rounding noise, and larger
values are looser.  Dynamic content (clock, battery, friend counts, avatars,
rotating news) is NOT ignored automatically; it counts as difference and
should be named in the ledger notes (or avoided by comparing screenshots
taken in the same state).

Usage:
    python tools/odin3-1to1-overlay.py OFFICIAL.png ODIN3.png \\
        --out-diff diff.png [--out-blend blend.png] [--json-out result.json] \\
        [--tolerance 16] [--max-shift 8]
"""

from __future__ import annotations

import argparse
import json
import math
import sys
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw

DEFAULT_TOLERANCE = 16
DEFAULT_MAX_SHIFT = 8
DEFAULT_BLOCK = 8
DEFAULT_HOTSPOT_MIN_SHARE = 0.10
DEFAULT_TOP_N = 3
PASS_THRESHOLD_PERCENT = 1.0


def load_image(path):
    """Load an image as an H x W x 3 uint8 RGB array."""
    with Image.open(path) as image:
        rgb = image.convert("RGB")
        array = np.asarray(rgb, dtype=np.uint8).copy()
    if array.ndim != 3 or array.shape[2] != 3:
        raise ValueError(f"{path}: expected an RGB image, got shape {array.shape}")
    return array


def _overlap_slices(width, height, dx, dy):
    """Slices comparing official[y, x] with odin3[y - dy, x - dx]."""
    x0, x1 = max(0, dx), min(width, width + dx)
    y0, y1 = max(0, dy), min(height, height + dy)
    if x0 >= x1 or y0 >= y1:
        return None, None, 0
    official_slice = (slice(y0, y1), slice(x0, x1))
    odin_slice = (slice(y0 - dy, y1 - dy), slice(x0 - dx, x1 - dx))
    return official_slice, odin_slice, (x1 - x0) * (y1 - y0)


def diff_mask_at(official, odin3, tolerance=DEFAULT_TOLERANCE, dx=0, dy=0):
    """Return the full-frame boolean difference mask at one integer offset."""
    height, width = official.shape[:2]
    mask = np.zeros((height, width), dtype=bool)
    official_slice, odin_slice, compared = _overlap_slices(width, height, dx, dy)
    if compared == 0:
        return mask
    difference = np.abs(
        official[official_slice].astype(np.int16) - odin3[odin_slice].astype(np.int16)
    ).max(axis=2)
    mask[official_slice] = difference > tolerance
    return mask


def align(official, odin3, tolerance=DEFAULT_TOLERANCE, max_shift=DEFAULT_MAX_SHIFT):
    """Find the integer shift (dx, dy) of odin3 that minimises the diff ratio.

    Ties prefer the smallest |dx| + |dy| (so an already aligned pair keeps
    offset (0, 0)).  The search covers dx, dy in [-max_shift, max_shift].
    """
    height, width = official.shape[:2]
    a = official.astype(np.int16)
    b = odin3.astype(np.int16)
    best = None
    for dy in range(-max_shift, max_shift + 1):
        for dx in range(-max_shift, max_shift + 1):
            official_slice, odin_slice, compared = _overlap_slices(width, height, dx, dy)
            if compared == 0:
                continue
            count = int(
                (np.abs(a[official_slice] - b[odin_slice]).max(axis=2) > tolerance).sum()
            )
            ratio = count / compared
            key = (ratio, abs(dx) + abs(dy), abs(dx), abs(dy), dx, dy)
            if best is None or key < best[0]:
                best = (key, dx, dy, count, compared)
            if count == 0 and dx == 0 and dy == 0:
                # Cannot be beaten: zero diff with the smallest possible shift.
                return {
                    "offset": [0, 0],
                    "diff_pixels": 0,
                    "compared_pixels": compared,
                    "diff_percent": 0.0,
                }
    if best is None:
        raise ValueError("no overlapping area for the given shift range")
    _, dx, dy, count, compared = best
    return {
        "offset": [dx, dy],
        "diff_pixels": count,
        "compared_pixels": compared,
        "diff_percent": count / compared * 100.0,
    }


def mask_bbox(mask):
    """Pixel bounding box [x0, y0, x1, y1) of a boolean mask, or None."""
    rows, columns = np.nonzero(mask)
    if rows.size == 0:
        return None
    return [int(columns.min()), int(rows.min()), int(columns.max()) + 1, int(rows.max()) + 1]


def hotspots(mask, block=DEFAULT_BLOCK, min_share=DEFAULT_HOTSPOT_MIN_SHARE, top_n=DEFAULT_TOP_N):
    """Find the main difference clusters.

    The mask is split into ``block`` x ``block`` cells; a cell is active when
    at least ``min_share`` of its pixels differ.  4-connected active cells
    form a cluster.  Clusters are ranked by differing pixel count; each gets
    the tight pixel bbox of its differing pixels.  If differing pixels exist
    but no cell reaches the threshold, one hotspot equal to the overall diff
    bbox is returned so a non-zero diff always reports a hotspot.
    """
    height, width = mask.shape
    block = max(1, int(block))
    total = int(mask.sum())
    if total == 0:
        return []
    block_rows = (height + block - 1) // block
    block_columns = (width + block - 1) // block
    padded = np.zeros((block_rows * block, block_columns * block), dtype=bool)
    padded[:height, :width] = mask
    counts = padded.reshape(block_rows, block, block_columns, block).sum(axis=(1, 3))
    threshold = max(1, int(math.ceil(block * block * min_share)))
    active = counts >= threshold
    seen = np.zeros_like(active, dtype=bool)
    clusters = []
    for by in range(block_rows):
        for bx in range(block_columns):
            if not active[by, bx] or seen[by, bx]:
                continue
            stack = [(by, bx)]
            seen[by, bx] = True
            cells = []
            while stack:
                cy, cx = stack.pop()
                cells.append((cy, cx))
                for ny, nx in ((cy - 1, cx), (cy + 1, cx), (cy, cx - 1), (cy, cx + 1)):
                    if 0 <= ny < block_rows and 0 <= nx < block_columns and active[ny, nx] and not seen[ny, nx]:
                        seen[ny, nx] = True
                        stack.append((ny, nx))
            cell_rows = [cell[0] for cell in cells]
            cell_columns = [cell[1] for cell in cells]
            y0 = min(cell_rows) * block
            y1 = min(height, (max(cell_rows) + 1) * block)
            x0 = min(cell_columns) * block
            x1 = min(width, (max(cell_columns) + 1) * block)
            sub = mask[y0:y1, x0:x1]
            rows, columns = np.nonzero(sub)
            if rows.size == 0:
                continue
            bbox = [
                x0 + int(columns.min()),
                y0 + int(rows.min()),
                x0 + int(columns.max()) + 1,
                y0 + int(rows.max()) + 1,
            ]
            pixels = int(counts[cell_rows, cell_columns].sum())
            clusters.append({"bbox": bbox, "pixels": pixels})
    if not clusters:
        return [{"bbox": mask_bbox(mask), "pixels": total, "share": 1.0}]
    clusters.sort(key=lambda item: (-item["pixels"], item["bbox"][1], item["bbox"][0]))
    result = []
    for item in clusters[: max(1, int(top_n))]:
        item = dict(item)
        item["share"] = round(item["pixels"] / total, 4) if total else 0.0
        result.append(item)
    return result


def analyze_arrays(
    official,
    odin3,
    tolerance=DEFAULT_TOLERANCE,
    max_shift=DEFAULT_MAX_SHIFT,
    block=DEFAULT_BLOCK,
    hotspot_min_share=DEFAULT_HOTSPOT_MIN_SHARE,
    top_n=DEFAULT_TOP_N,
):
    """Measure one official/Odin 3 image pair (arrays); see module docstring."""
    if official.shape != odin3.shape:
        raise ValueError(
            "image sizes differ: official {}x{}, odin3 {}x{}; both must be the same "
            "resolution (normally 1920x1080)".format(
                official.shape[1], official.shape[0], odin3.shape[1], odin3.shape[0]
            )
        )
    if not 0 <= tolerance <= 255:
        raise ValueError("tolerance must be within 0..255")
    if max_shift < 0:
        raise ValueError("max-shift must be >= 0")
    if block < 1:
        raise ValueError("block must be >= 1")
    if not 0.0 <= hotspot_min_share <= 1.0:
        raise ValueError("hotspot-min-share must be within 0..1")
    height, width = official.shape[:2]
    aligned = align(official, odin3, tolerance=tolerance, max_shift=max_shift)
    dx, dy = aligned["offset"]
    mask = diff_mask_at(official, odin3, tolerance=tolerance, dx=dx, dy=dy)
    diff_pixels = int(mask.sum())
    compared = int(aligned["compared_pixels"])
    raw_percent = diff_pixels / compared * 100.0 if compared else 0.0
    found = hotspots(mask, block=block, min_share=hotspot_min_share, top_n=top_n)
    return {
        "width": int(width),
        "height": int(height),
        "tolerance": int(tolerance),
        "max_shift": int(max_shift),
        "offset": [int(dx), int(dy)],
        "compared_pixels": compared,
        "diff_pixels": diff_pixels,
        "diff_percent": round(raw_percent, 4),
        "pass_threshold_percent": PASS_THRESHOLD_PERCENT,
        "within_threshold": bool(compared > 0 and raw_percent <= PASS_THRESHOLD_PERCENT),
        "diff_bbox": mask_bbox(mask),
        "hotspot_bbox": found[0]["bbox"] if found else None,
        "hotspots": found,
        "block": int(block),
        "hotspot_min_share": float(hotspot_min_share),
    }


def analyze(official_path, odin3_path, **kwargs):
    """Measure one official/Odin 3 image pair from paths."""
    official = load_image(official_path)
    odin3 = load_image(odin3_path)
    result = analyze_arrays(official, odin3, **kwargs)
    result = {"official": str(official_path), "odin3": str(odin3_path), **result}
    return result


def write_diff_png(official, odin3, mask, out_path, hotspots_found=None):
    """Write the difference visualisation: dark official frame + red diff pixels."""
    base = official.astype(np.float32).mean(axis=2, keepdims=True)
    canvas = np.clip(base * 0.32 + 22.0, 0, 255).astype(np.uint8)
    canvas = np.repeat(canvas, 3, axis=2)
    canvas[mask] = (255, 64, 64)
    image = Image.fromarray(canvas, "RGB")
    if hotspots_found:
        draw = ImageDraw.Draw(image)
        height, width = mask.shape
        for index, item in enumerate(hotspots_found):
            x0, y0, x1, y1 = item["bbox"]
            colour = (255, 220, 0) if index == 0 else (0, 220, 255)
            draw.rectangle(
                [max(0, x0 - 1), max(0, y0 - 1), min(width - 1, x1), min(height - 1, y1)],
                outline=colour,
                width=2 if index == 0 else 1,
            )
    out_path = Path(out_path)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    image.save(out_path, "PNG")


def write_blend_png(official, odin3, dx, dy, out_path):
    """Write a 50/50 overlay of the aligned Odin 3 image on the official frame."""
    height, width = official.shape[:2]
    canvas = official.astype(np.float32).copy()
    official_slice, odin_slice, compared = _overlap_slices(width, height, dx, dy)
    if compared:
        canvas[official_slice] = (
            official[official_slice].astype(np.float32) + odin3[odin_slice].astype(np.float32)
        ) / 2.0
    image = Image.fromarray(np.clip(canvas + 0.5, 0, 255).astype(np.uint8), "RGB")
    out_path = Path(out_path)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    image.save(out_path, "PNG")


def format_summary(result):
    """Short human-readable summary printed by the CLI."""
    lines = [
        "official={official}".format(**result),
        "odin3={odin3}".format(**result),
        "size={width}x{height} tolerance={tolerance} max_shift={max_shift}".format(**result),
        "offset={offset} compared_pixels={compared_pixels} diff_pixels={diff_pixels}".format(**result),
        "diff_percent={diff_percent}% within_threshold={within_threshold}".format(**result),
        "diff_bbox={diff_bbox} hotspot_bbox={hotspot_bbox}".format(**result),
    ]
    for index, item in enumerate(result.get("hotspots") or []):
        lines.append(
            "hotspot[{0}] bbox={1} pixels={2} share={3}".format(
                index, item["bbox"], item["pixels"], item.get("share")
            )
        )
    return "\n".join(lines)


def build_parser():
    parser = argparse.ArgumentParser(
        description=(
            "Overlay an official Steam-mode screenshot with a real Odin 3 screenshot "
            "and report diff% (different pixels / compared pixels)."
        ),
        epilog=(
            "Metric: a pixel differs when max(|dR|, |dG|, |dB|) > --tolerance "
            "(default 16 of 255; 0 = exact). diff% = diff_pixels / compared_pixels * 100; "
            "pass criterion is diff% <= 1.0. Offset = shift applied to the Odin 3 image "
            "(positive right/down) to overlay the official image. Dynamic content "
            "(clock, battery, friend counts, avatars, news) counts as difference."
        ),
    )
    parser.add_argument("official", help="official screenshot (PNG/JPG)")
    parser.add_argument("odin3", help="real Odin 3 screenshot of the same interface, same size")
    parser.add_argument("--tolerance", type=int, default=DEFAULT_TOLERANCE,
                        help="per-channel max abs difference counted as different (0..255; default %(default)s)")
    parser.add_argument("--max-shift", type=int, default=DEFAULT_MAX_SHIFT,
                        help="search integer shifts in [-N, N] px (default %(default)s; 0 = no search)")
    parser.add_argument("--block", type=int, default=DEFAULT_BLOCK,
                        help="hotspot grid cell size in px (default %(default)s)")
    parser.add_argument("--hotspot-min-share", type=float, default=DEFAULT_HOTSPOT_MIN_SHARE,
                        help="fraction of differing pixels for a grid cell to be active (default %(default)s)")
    parser.add_argument("--top-n", type=int, default=DEFAULT_TOP_N,
                        help="number of hotspots to report (default %(default)s)")
    parser.add_argument("--out-diff", default=None,
                        help="difference PNG path (default: <odin3 stem>.overlay-diff.png next to the Odin 3 image)")
    parser.add_argument("--out-blend", default=None,
                        help="optional 50/50 aligned blend PNG path")
    parser.add_argument("--json-out", default=None,
                        help="optional JSON result path")
    return parser


def main(argv=None):
    args = build_parser().parse_args(argv)
    try:
        official = load_image(args.official)
        odin3 = load_image(args.odin3)
        result = analyze_arrays(
            official,
            odin3,
            tolerance=args.tolerance,
            max_shift=args.max_shift,
            block=args.block,
            hotspot_min_share=args.hotspot_min_share,
            top_n=args.top_n,
        )
    except (OSError, ValueError) as error:
        print(f"odin3-1to1-overlay: {error}", file=sys.stderr)
        return 2
    result = {"official": str(args.official), "odin3": str(args.odin3), **result}
    out_diff = Path(args.out_diff) if args.out_diff else Path(args.odin3).with_name(
        Path(args.odin3).stem + ".overlay-diff.png"
    )
    dx, dy = result["offset"]
    mask = diff_mask_at(official, odin3, tolerance=args.tolerance, dx=dx, dy=dy)
    try:
        write_diff_png(official, odin3, mask, out_diff, result["hotspots"])
        if args.out_blend:
            write_blend_png(official, odin3, dx, dy, args.out_blend)
        result["out_diff"] = str(out_diff)
        if args.out_blend:
            result["out_blend"] = str(args.out_blend)
        if args.json_out:
            json_path = Path(args.json_out)
            json_path.parent.mkdir(parents=True, exist_ok=True)
            json_path.write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf8")
            result["json_out"] = str(json_path)
    except OSError as error:
        print(f"odin3-1to1-overlay: cannot write output: {error}", file=sys.stderr)
        return 2
    print(format_summary(result))
    return 0


if __name__ == "__main__":
    sys.exit(main())
