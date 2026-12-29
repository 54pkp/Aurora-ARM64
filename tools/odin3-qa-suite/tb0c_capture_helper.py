"""TB-0c capture & verification helper for Odin 3 1080p hardware reference screenshots.

Fixes the C5-W92 QAM edge-detection threshold bug (legacy 0.82 column ratio skipped
the 0.810 icon rail, jumping past the rail/content divider and misreporting panel
width as 566px instead of 660px or 420px instead of 492px), enforces mandatory
same-game VVVVVV (AppID 70300) and same-Tab `已安装` context validation before/during
capture, and provides structured capture + automated pixel/OCR/layout verification
for the 3 mandatory raw hardware reference screenshots:
  1. `qam-quick-settings.png`: 492px panel width, NO `hci0` Bluetooth adapter string,
     NO wattage telemetry readout, zero bottom-row clipping (luma >= 65).
  2. `qam-decky-root.png`: compact top bar + first-row plugin list + NO legacy blue hero card.
  3. `qam-decky-plugin.png`: compact back bar + NO white border/margins around 420px WebView.

Graceful degradation:
  - Uses Pillow (`PIL.Image`) when installed for fast PNG decoding and falls back
    seamlessly to a pure-stdlib PNG (RGB/RGBA, filters 0..4) decoder/encoder when
    Pillow is absent.
  - Uses `pytesseract` or system `tesseract` CLI for OCR when explicitly enabled and
    installed, degrading gracefully (never crashing) when OCR libraries are absent.
  - Zero SSH, zero shell execution, zero automatic input injection.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import struct
import subprocess
import sys
import zlib

SCHEMA_VERSION = 1
NATIVE_WIDTH = 1920
NATIVE_HEIGHT = 1080
NATIVE_DIMS = (NATIVE_WIDTH, NATIVE_HEIGHT)
MAX_JSON_BYTES = 256 * 1024
MAX_PNG_BYTES = 32 * 1024 * 1024
MAX_SUMMARY_LINES = 15

# Mandatory TB-0c context invariants (eliminates wrong-game & wrong-tab MAE drift).
EXPECTED_HOME_GAME_NAME = "VVVVVV"
EXPECTED_HOME_GAME_APPID = 70300
EXPECTED_LIBRARY_TAB = "已安装"

# QAM calibrated 1.42x geometry & C5-W92 fixed edge-detection thresholds.
LEGACY_BUGGY_PANEL_RATIO_THRESHOLD = 0.82
QAM_PANEL_BG_RGB = (14, 20, 27)             # #0E141B continuous QAM rail & body surface
QAM_RAIL_ACTIVE_FOCUSED_RGB = (39, 44, 50)  # #272C32 active rail tab (focused)
QAM_RAIL_ACTIVE_UNFOCUSED_RGB = (35, 38, 46)  # #23262E active rail tab (unfocused)
QAM_PANEL_COLOR_TOL = 10
QAM_SEARCH_X_MIN_FRAC = 0.55                # x=1056 at 1080p (catches wide bloat up to 864px)
QAM_SEARCH_X_MAX_FRAC = 0.88                # x=1689 at 1080p
QAM_PANEL_RATIO_THRESHOLD = 0.68            # fixed from 0.82 -> catches 0.810 icon rail accurately
QAM_RAIL_SURFACE_THRESHOLD = 0.78           # #0E141B + active rail highlight combined ratio
QAM_OUTSIDE_RATIO_MAX = 0.55                # exposed blurred left backdrop max panel-color ratio
QAM_EDGE_DIFF_THRESHOLD = 8.0               # C5-W92 horizontal RGB jump edge threshold (diff > 8)
QAM_TARGET_WIDTH_PX = 492
QAM_WIDTH_TOL_PX = 16
QAM_BLOAT_WIDTH_THRESHOLD_PX = 540
QAM_TARGET_RAIL_WIDTH_PX = 68
QAM_RAIL_WIDTH_MIN_PX = 52
QAM_RAIL_WIDTH_MAX_PX = 84
QAM_TARGET_WEBVIEW_WIDTH_PX = 420
QAM_WEBVIEW_WIDTH_MIN_PX = 404
QAM_WEBVIEW_WIDTH_MAX_PX = 440
BOTTOM_CLIP_Y0 = 994                        # catches both fade-clipped rows (y=994..999) and footer-edge clip
BOTTOM_CLIP_Y1 = 1021
BOTTOM_CLIP_LUMA_THRESHOLD = 65.0           # lowered from 120.0 per C5-W92 to catch gray clipped rows
BOTTOM_CLIP_MAX_PIXELS = 12
BLUR_MAX_GRADIENT = 0.55

MANDATORY_HARDWARE_SHOTS = (
    {
        "scene": "qam_quick_settings",
        "filename": "qam-quick-settings.png",
        "description": "QAM Quick Settings (492px width, no hci0 adapter string, no wattage telemetry)",
        "required_checks": (
            "width_near_492",
            "no_174_bloat",
            "rail_detected",
            "no_bottom_clip",
            "no_hci0_bluetooth",
            "no_wattage_telemetry",
        ),
    },
    {
        "scene": "qam_decky_root",
        "filename": "qam-decky-root.png",
        "description": "QAM Decky root (compact top bar, first-row plugin list, no legacy blue hero card)",
        "required_checks": (
            "width_near_492",
            "rail_detected",
            "compact_top_bar_ok",
            "first_row_plugin_list_ok",
            "no_legacy_blue_hero_card",
        ),
    },
    {
        "scene": "qam_decky_plugin",
        "filename": "qam-decky-plugin.png",
        "description": "QAM Decky plugin view (compact back bar, no white border/margins around 420px WebView)",
        "required_checks": (
            "width_near_492",
            "rail_detected",
            "webview_width_near_420",
            "compact_back_bar_ok",
            "no_webview_white_border_or_margins",
        ),
    },
)

ANSI_ESCAPE_RE = re.compile(
    r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)"
    r"|\x1b\[[0-?]*[ -/]*[@-~]"
    r"|\x1b[PX^_][^\x1b]*\x1b\\"
    r"|\x1b[ -/]+[0-~]"
    r"|\x1b[0-~]"
)
VVVVVV_NAME_RE = re.compile(r"^vvvvvv$", re.I)
INSTALLED_TAB_RE = re.compile(r"^已安装(?:\s*[\(（]?\d+[\)）]?)?$")
HCI0_ADAPTER_RE = re.compile(r"(?i)(?<![A-Za-z0-9_])hci\d+(?![A-Za-z0-9_])")
WATTAGE_TELEMETRY_RE = re.compile(
    r"(?<![A-Za-z0-9_.])\d+(?:\.\d+)?\s*(?:mW|W)(?![A-Za-z0-9_])"
    r"|(?<![0-9.])\d+(?:\.\d+)?\s*瓦"
    r"|\b\d+(?:\.\d+)?\s*watts?\b",
    re.IGNORECASE,
)
LEGACY_DECKY_HERO_TEXT_RE = re.compile(
    r"(?i)(?:只读\s*NPU|NPU\s*只读|read-?only\s+NPU\s+(?:status|card))"
)


class CaptureHelperError(ValueError):
    """Fail-closed validation or capture error with machine-readable code."""

    def __init__(self, code, *, details=None):
        super().__init__(code)
        self.code = code
        self.details = details


def strip_ansi(text):
    if not isinstance(text, str):
        raise CaptureHelperError("ansi.not_string")
    return ANSI_ESCAPE_RE.sub("", text)


def _sha256_file(path):
    p = Path(path)
    st = p.lstat()
    if stat.S_ISLNK(st.st_mode) or (getattr(st, "st_file_attributes", 0) & 0x400) or not stat.S_ISREG(st.st_mode):
        raise CaptureHelperError("file.not_regular", details={"path": str(p)})
    if not (0 < st.st_size <= MAX_PNG_BYTES):
        raise CaptureHelperError("file.size_out_of_bounds", details={"path": str(p), "size": st.st_size})
    h = hashlib.sha256()
    with p.open("rb") as f:
        while True:
            chunk = f.read(1024 * 1024)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


# ---------- PNG Decoding / Encoding (Pillow-accelerated + Pure-Stdlib Fallback) ----------

def _decode_png_rgb_stdlib(raw):
    if raw[:8] != b"\x89PNG\r\n\x1a\n":
        raise CaptureHelperError("png.invalid_signature")
    pos = 8
    w = h = bd = ct = interlace = 0
    idat = bytearray()
    raw_len = len(raw)
    while pos + 12 <= raw_len:
        ln = struct.unpack(">I", raw[pos : pos + 4])[0]
        ctype = raw[pos + 4 : pos + 8]
        data_end = pos + 8 + ln
        if data_end + 4 > raw_len:
            raise CaptureHelperError("png.truncated_chunk")
        cdata = raw[pos + 8 : data_end]
        pos = data_end + 4
        if ctype == b"IHDR":
            if len(cdata) != 13:
                raise CaptureHelperError("png.invalid_ihdr")
            w, h, bd, ct, _comp, _filt, interlace = struct.unpack(">IIBBBBB", cdata)
        elif ctype == b"IDAT":
            idat.extend(cdata)
        elif ctype == b"IEND":
            break
    if w <= 0 or h <= 0 or bd != 8 or ct not in (2, 6) or interlace != 0:
        raise CaptureHelperError(
            "png.unsupported_format",
            details={"width": w, "height": h, "bit_depth": bd, "color_type": ct, "interlace": interlace},
        )
    bpp = 3 if ct == 2 else 4
    stride = w * bpp
    try:
        buf = zlib.decompress(bytes(idat))
    except zlib.error as exc:
        raise CaptureHelperError("png.corrupt_idat") from exc
    if len(buf) < h * (stride + 1):
        raise CaptureHelperError("png.truncated_pixels")
    prev = bytearray(stride)
    out = bytearray(w * h * 3)
    idx = 0
    o = 0
    for _ in range(h):
        ftype = buf[idx]
        idx += 1
        cur = bytearray(buf[idx : idx + stride])
        idx += stride
        if ftype == 0:
            pass
        elif ftype == 1:
            for i in range(bpp, stride):
                cur[i] = (cur[i] + cur[i - bpp]) & 0xFF
        elif ftype == 2:
            for i in range(stride):
                cur[i] = (cur[i] + prev[i]) & 0xFF
        elif ftype == 3:
            for i in range(stride):
                a = cur[i - bpp] if i >= bpp else 0
                cur[i] = (cur[i] + ((a + prev[i]) >> 1)) & 0xFF
        elif ftype == 4:
            for i in range(stride):
                a = cur[i - bpp] if i >= bpp else 0
                b = prev[i]
                c = prev[i - bpp] if i >= bpp else 0
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                pr = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
                cur[i] = (cur[i] + pr) & 0xFF
        else:
            raise CaptureHelperError("png.unknown_filter", details={"filter": ftype})
        if bpp == 3:
            out[o : o + w * 3] = cur
            o += w * 3
        else:
            for col in range(w):
                off = col * 4
                out[o] = cur[off]
                out[o + 1] = cur[off + 1]
                out[o + 2] = cur[off + 2]
                o += 3
        prev = cur
    return w, h, out


def decode_png_rgb(path):
    """Decode an RGB PNG file via Pillow when available, else pure-stdlib fallback.

    Returns (width, height, rgb_bytearray, decoder_backend).
    """
    p = Path(path)
    st = p.lstat()
    if stat.S_ISLNK(st.st_mode) or (getattr(st, "st_file_attributes", 0) & 0x400) or not stat.S_ISREG(st.st_mode):
        raise CaptureHelperError("png.not_regular_file", details={"path": str(p)})
    if not (0 < st.st_size <= MAX_PNG_BYTES):
        raise CaptureHelperError("png.size_out_of_bounds", details={"path": str(p), "size": st.st_size})
    try:
        from PIL import Image  # type: ignore

        with Image.open(p) as im:
            rgb = im.convert("RGB")
            return rgb.size[0], rgb.size[1], bytearray(rgb.tobytes()), "pillow"
    except ImportError:
        pass
    except Exception:
        # Fall back to stdlib decoder if Pillow encounters an unexpected runtime error.
        pass
    raw = p.read_bytes()
    w, h, out = _decode_png_rgb_stdlib(raw)
    return w, h, out, "stdlib"


def encode_png_rgb(width, height, rgb):
    """Encode an 8-bit RGB buffer to PNG bytes using pure Python stdlib (no Pillow required)."""
    if width <= 0 or height <= 0 or len(rgb) != width * height * 3:
        raise CaptureHelperError("png.invalid_rgb_buffer")

    def chunk(ctype, payload):
        crc = zlib.crc32(ctype + payload) & 0xFFFFFFFF
        return struct.pack(">I", len(payload)) + ctype + payload + struct.pack(">I", crc)

    stride = width * 3
    raw_rows = bytearray((stride + 1) * height)
    dst = 0
    for y in range(height):
        raw_rows[dst] = 0
        raw_rows[dst + 1 : dst + 1 + stride] = rgb[y * stride : (y + 1) * stride]
        dst += stride + 1
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(bytes(raw_rows), 5))
        + chunk(b"IEND", b"")
    )


def detect_runtime_capabilities():
    """Probe optional image/OCR backends cleanly without raising on missing packages."""
    pillow_version = None
    try:
        import PIL  # type: ignore
        from PIL import Image as _Image  # noqa: F401  # type: ignore

        pillow_version = getattr(PIL, "__version__", "installed")
    except Exception:
        pillow_version = None

    pytesseract_ok = False
    try:
        import pytesseract as _pytesseract  # noqa: F401  # type: ignore

        pytesseract_ok = True
    except Exception:
        pytesseract_ok = False

    tesseract_bin = shutil.which("tesseract")
    ocr_backend = (
        "pytesseract"
        if (pytesseract_ok and pillow_version and tesseract_bin)
        else ("tesseract_cli" if tesseract_bin else "none")
    )
    return {
        "pillow_available": pillow_version is not None,
        "pillow_version": pillow_version,
        "png_decoder": "pillow" if pillow_version is not None else "stdlib",
        "pytesseract_available": pytesseract_ok,
        "tesseract_cli": tesseract_bin,
        "ocr_available": ocr_backend != "none",
        "ocr_backend": ocr_backend,
    }


def extract_ocr_text(image_path, *, crop_box=None, timeout=12):
    """Best-effort OCR extraction with graceful degradation when optional OCR libs are absent.

    Returns dict: {"available": bool, "backend": str, "text": str | None, "error": str | None}.
    """
    caps = detect_runtime_capabilities()
    if caps["ocr_backend"] == "pytesseract":
        try:
            from PIL import Image  # type: ignore
            import pytesseract  # type: ignore

            with Image.open(image_path) as im:
                target = im.crop(crop_box) if crop_box is not None else im
                text = pytesseract.image_to_string(target, timeout=timeout)
            return {"available": True, "backend": "pytesseract", "text": strip_ansi(text), "error": None}
        except Exception as exc:
            return {"available": False, "backend": "pytesseract", "text": None, "error": str(exc)}

    if caps["ocr_backend"] == "tesseract_cli" and caps["tesseract_cli"]:
        try:
            proc = subprocess.run(
                [caps["tesseract_cli"], str(image_path), "stdout", "--psm", "6"],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=timeout,
                shell=False,
                check=False,
            )
            if proc.returncode == 0:
                return {
                    "available": True,
                    "backend": "tesseract_cli",
                    "text": strip_ansi(proc.stdout),
                    "error": None,
                }
            return {
                "available": False,
                "backend": "tesseract_cli",
                "text": None,
                "error": f"tesseract_rc_{proc.returncode}",
            }
        except Exception as exc:
            return {"available": False, "backend": "tesseract_cli", "text": None, "error": str(exc)}

    return {"available": False, "backend": "none", "text": None, "error": None}


def _collect_verification_text(image_path, *, ocr_text=None, state_text=None, use_ocr=True, crop_box=None):
    parts = []
    sources = []
    ocr_info = {"available": False, "backend": "disabled", "text": None, "error": None}

    if state_text is not None:
        if not isinstance(state_text, str):
            raise CaptureHelperError("text.invalid_state_text")
        parts.append(strip_ansi(state_text))
        sources.append("state_text")

    if ocr_text is not None:
        if not isinstance(ocr_text, str):
            raise CaptureHelperError("text.invalid_ocr_text")
        parts.append(strip_ansi(ocr_text))
        sources.append("provided_ocr_text")
        ocr_info = {"available": True, "backend": "provided", "text": strip_ansi(ocr_text), "error": None}
    elif use_ocr:
        ocr_info = extract_ocr_text(image_path, crop_box=crop_box)
        if ocr_info["available"] and ocr_info["text"] is not None:
            parts.append(ocr_info["text"])
            sources.append(f"ocr:{ocr_info['backend']}")

    combined = "\n".join(parts) if parts else None
    return {
        "combined_text": combined,
        "text_verified": combined is not None,
        "sources": sources,
        "ocr_backend": ocr_info["backend"],
        "ocr_available": ocr_info["available"],
        "ocr_error": ocr_info["error"],
    }


# ---------- Pixel Primitives ----------

def _luma_at(rgb, w, x, y):
    off = (y * w + x) * 3
    return 0.299 * rgb[off] + 0.587 * rgb[off + 1] + 0.114 * rgb[off + 2]


def _rgb_match(r, g, b, ref, tol=QAM_PANEL_COLOR_TOL):
    return abs(r - ref[0]) <= tol and abs(g - ref[1]) <= tol and abs(b - ref[2]) <= tol


def _max_rgb_diff(rgb, w, x0, y0, x1, y1):
    o0 = (y0 * w + x0) * 3
    o1 = (y1 * w + x1) * 3
    dr = abs(rgb[o0] - rgb[o1])
    dg = abs(rgb[o0 + 1] - rgb[o1 + 1])
    db = abs(rgb[o0 + 2] - rgb[o1 + 2])
    return dr if (dr >= dg and dr >= db) else (dg if dg >= db else db)


def _is_white_border_pixel(r, g, b):
    mx = r if (r >= g and r >= b) else (g if g >= b else b)
    mn = r if (r <= g and r <= b) else (g if g <= b else b)
    return r >= 180 and g >= 180 and b >= 180 and (mx - mn) <= 35


def _is_legacy_blue_hero_pixel(r, g, b):
    return (b >= 70 and (b - r) >= 28 and (b - g) >= 8) or (b >= 135 and (b - r) >= 55)


def measure_roi_blur_gradient(w, h, rgb, roi_xyxy):
    x0 = max(1, int(roi_xyxy[0]))
    y0 = max(1, int(roi_xyxy[1]))
    x1 = min(w - 2, int(roi_xyxy[2]))
    y1 = min(h - 2, int(roi_xyxy[3]))
    if x1 <= x0 or y1 <= y0:
        return {"gx": 0.0, "gy": 0.0, "samples": 0}
    sx = 0.0
    sy = 0.0
    n = 0
    for y in range(y0, y1, 3):
        for x in range(x0, x1, 3):
            c = _luma_at(rgb, w, x, y)
            sx += abs(c - _luma_at(rgb, w, x + 1, y))
            sy += abs(c - _luma_at(rgb, w, x, y + 1))
            n += 1
    return {
        "gx": round(sx / max(1, n), 4),
        "gy": round(sy / max(1, n), 4),
        "samples": n,
    }


# ---------- C5-W92 Fixed QAM Edge & Icon-Rail Detector ----------

def detect_qam_panel_bounds(w, h, rgb):
    """Detect QAM outer left edge (including the 0.810 icon rail) and rail/content divider.

    Fixes C5-W92's threshold bug:
      - Old detector required pure `#0E141B (±10)` column ratio >= 0.82, which skipped
        the icon rail (~0.810 ratio due to active tab highlight + icons), colliding with
        the vertical rail/content divider and misreporting width as 566px (or 420px).
      - Fixed detector expands the search band (`0.55..0.88`), lowers the panel-bg ratio
        threshold to `0.68`, combines `#0E141B` + active rail tab highlight (`>= 0.78`),
        and verifies the outer boundary via horizontal RGB step (`diff > 8`) + outside
        backdrop contrast.
    """
    if (w, h) != NATIVE_DIMS:
        return {
            "ok": False,
            "reason": f"unexpected_dims_{w}x{h}",
            "panel_left_x": None,
            "panel_width_px": None,
            "divider_x": None,
            "rail_width_px": None,
            "content_width_px": None,
        }

    x_start = int(w * QAM_SEARCH_X_MIN_FRAC)
    x_end = int(w * QAM_SEARCH_X_MAX_FRAC)
    ys = list(range(int(h * 0.22), int(h * 0.80), 8))
    n_ys = max(1, len(ys))

    bg_ratio = {}
    surface_ratio = {}
    scan_lo = max(2, x_start - 8)
    scan_hi = min(w - 1, x_end + 36)

    for cx in range(scan_lo, scan_hi + 1):
        bg_hits = 0
        surf_hits = 0
        for y in ys:
            off = (y * w + cx) * 3
            r, g, b = rgb[off], rgb[off + 1], rgb[off + 2]
            if _rgb_match(r, g, b, QAM_PANEL_BG_RGB):
                bg_hits += 1
                surf_hits += 1
            elif (
                _rgb_match(r, g, b, QAM_RAIL_ACTIVE_FOCUSED_RGB)
                or _rgb_match(r, g, b, QAM_RAIL_ACTIVE_UNFOCUSED_RGB)
            ):
                surf_hits += 1
        bg_ratio[cx] = bg_hits / n_ys
        surface_ratio[cx] = surf_hits / n_ys

    def _median_col_edge_jump(cx):
        diffs = [_max_rgb_diff(rgb, w, cx - 1, y, cx, y) for y in ys]
        diffs.sort()
        return float(diffs[len(diffs) // 2])

    def _is_panel_col(cx):
        return (
            bg_ratio[cx] >= QAM_PANEL_RATIO_THRESHOLD
            or (bg_ratio[cx] >= 0.55 and surface_ratio[cx] >= QAM_RAIL_SURFACE_THRESHOLD)
        )

    panel_left = None
    edge_jump_at_left = 0.0
    for x in range(x_start, x_end + 1):
        if not _is_panel_col(x):
            continue
        # Confirm sustained panel/rail interior (not a stray 1px stroke in the blurred backdrop).
        if not (
            _is_panel_col(x + 4)
            and _is_panel_col(x + 8)
            and surface_ratio[x + 16] >= 0.70
        ):
            continue
        outside_differs = (
            bg_ratio[x - 2] < QAM_OUTSIDE_RATIO_MAX
            and surface_ratio[x - 2] < (QAM_OUTSIDE_RATIO_MAX + 0.10)
        )
        jump = _median_col_edge_jump(x)
        if outside_differs or jump > QAM_EDGE_DIFF_THRESHOLD:
            panel_left = x
            edge_jump_at_left = jump
            break

    panel_w = (w - panel_left) if panel_left is not None else None

    # Detect the 1px vertical rail/content divider inside [panel_left + 40 .. panel_left + 130].
    divider_x = None
    divider_support = 0.0
    if panel_left is not None:
        div_ys = list(range(int(h * 0.14), int(h * 0.88), 6))
        n_div_ys = max(1, len(div_ys))
        d_lo = panel_left + 40
        d_hi = min(w - 100, panel_left + 130)
        best_dx = None
        best_sup = 0.0
        for dx in range(d_lo, d_hi + 1):
            hits = 0
            bg_hits = 0
            for y in div_ys:
                off = (y * w + dx) * 3
                if _rgb_match(rgb[off], rgb[off + 1], rgb[off + 2], QAM_PANEL_BG_RGB):
                    bg_hits += 1
                dl = _max_rgb_diff(rgb, w, dx - 2, y, dx, y)
                dr = _max_rgb_diff(rgb, w, dx, y, dx + 2, y)
                da = _max_rgb_diff(rgb, w, dx - 2, y, dx + 2, y)
                if (dl > QAM_EDGE_DIFF_THRESHOLD and dr > QAM_EDGE_DIFF_THRESHOLD) or (
                    dl > QAM_EDGE_DIFF_THRESHOLD and da > QAM_EDGE_DIFF_THRESHOLD
                ):
                    hits += 1
            sup = hits / n_div_ys
            dx_bg = bg_hits / n_div_ys
            if sup >= 0.55 and dx_bg <= 0.45 and sup > best_sup:
                best_sup = sup
                best_dx = dx
        divider_x = best_dx
        divider_support = best_sup

    rail_w = (divider_x - panel_left) if (panel_left is not None and divider_x is not None) else None
    content_w = (w - divider_x) if divider_x is not None else None

    # Report the detected rail's panel_bg ratio to show whether legacy 0.82 would have skipped it.
    rail_bg_ratios = []
    if panel_left is not None:
        r_end = (divider_x - 2) if divider_x is not None else min(scan_hi, panel_left + 64)
        for rx in range(panel_left, max(panel_left + 1, min(r_end, scan_hi))):
            if rx in bg_ratio:
                rail_bg_ratios.append(bg_ratio[rx])
    rail_bg_ratio_min = round(min(rail_bg_ratios), 4) if rail_bg_ratios else None
    rail_bg_ratio_median = (
        round(sorted(rail_bg_ratios)[len(rail_bg_ratios) // 2], 4) if rail_bg_ratios else None
    )
    legacy_would_skip = bool(
        rail_bg_ratio_median is not None and rail_bg_ratio_median < LEGACY_BUGGY_PANEL_RATIO_THRESHOLD
    )

    return {
        "ok": panel_left is not None,
        "panel_left_x": panel_left,
        "panel_width_px": panel_w,
        "divider_x": divider_x,
        "divider_support": round(divider_support, 4),
        "rail_width_px": rail_w,
        "content_width_px": content_w,
        "edge_jump_at_left": round(edge_jump_at_left, 2),
        "rail_bg_ratio_min": rail_bg_ratio_min,
        "rail_bg_ratio_median": rail_bg_ratio_median,
        "legacy_082_would_have_skipped_rail": legacy_would_skip,
        "thresholds": {
            "search_x_band": [x_start, x_end],
            "panel_bg_ratio": QAM_PANEL_RATIO_THRESHOLD,
            "rail_surface_ratio": QAM_RAIL_SURFACE_THRESHOLD,
            "edge_diff": QAM_EDGE_DIFF_THRESHOLD,
        },
    }


# ---------- Mandatory TB-0c Context Gate (VVVVVV + 已安装) ----------

def _first_present(mapping, keys):
    if not isinstance(mapping, dict):
        return None
    for key in keys:
        if key in mapping and mapping[key] is not None:
            return mapping[key]
    return None


def _parse_optional_appid(value):
    if value is None:
        return None
    if type(value) is int:
        return value
    if isinstance(value, str):
        cleaned = strip_ansi(value).strip()
        if cleaned.isdigit():
            return int(cleaned)
    return -1


def validate_same_game_vvvvvv(context, *, require_appid=False):
    """Enforce mandatory same-game `VVVVVV` (AppID 70300) identity check (never pixel-only cyan)."""
    if not isinstance(context, dict):
        return {
            "ok": False,
            "expected_game": EXPECTED_HOME_GAME_NAME,
            "expected_appid": EXPECTED_HOME_GAME_APPID,
            "observed_game": None,
            "observed_appid": None,
            "errors": ["context.invalid_shape"],
        }

    home_sub = context.get("home_state") if isinstance(context.get("home_state"), dict) else {}
    raw_name = _first_present(context, ("home_game", "game_name", "focused_game"))
    if raw_name is None:
        raw_name = _first_present(home_sub, ("game_name", "focused_game", "focused_label", "title"))
    if raw_name is None and context.get("tab") == "Home":
        raw_name = context.get("focused_label")

    raw_appid = _first_present(context, ("home_appid", "game_appid", "app_id", "appid", "focused_appid"))
    if raw_appid is None:
        raw_appid = _first_present(home_sub, ("app_id", "appid", "focused_appid", "game_appid"))

    observed_name = strip_ansi(raw_name).strip() if isinstance(raw_name, str) else None
    if observed_name == "":
        observed_name = None
    observed_appid = _parse_optional_appid(raw_appid)

    errors = []
    if observed_name is None and observed_appid is None:
        errors.append("context.missing_game_identity")
    if observed_name is not None and VVVVVV_NAME_RE.fullmatch(observed_name) is None:
        errors.append("context.wrong_game_not_vvvvvv")
    if observed_appid is not None and observed_appid != EXPECTED_HOME_GAME_APPID:
        errors.append("context.wrong_appid_not_70300")
    if require_appid and observed_appid is None:
        errors.append("context.missing_vvvvvv_appid")

    return {
        "ok": not errors,
        "expected_game": EXPECTED_HOME_GAME_NAME,
        "expected_appid": EXPECTED_HOME_GAME_APPID,
        "observed_game": observed_name,
        "observed_appid": observed_appid,
        "errors": errors,
    }


def validate_same_library_tab_installed(context):
    """Enforce mandatory same-Tab `已安装` context check (rejects `所有游戏`, `All Games`, etc.)."""
    if not isinstance(context, dict):
        return {
            "ok": False,
            "expected_library_tab": EXPECTED_LIBRARY_TAB,
            "observed_library_tab": None,
            "errors": ["context.invalid_shape"],
        }

    lib_sub = context.get("library_state") if isinstance(context.get("library_state"), dict) else {}
    raw_tab = _first_present(
        context,
        ("library_tab", "library_subtab", "active_library_tab", "subtab", "tab_label"),
    )
    if raw_tab is None:
        raw_tab = _first_present(
            lib_sub,
            ("library_tab", "library_subtab", "subtab", "tab_label", "focused_label"),
        )
    if raw_tab is None and isinstance(context.get("tab"), str) and INSTALLED_TAB_RE.fullmatch(strip_ansi(context["tab"]).strip()):
        raw_tab = context["tab"]

    observed_tab = strip_ansi(raw_tab).strip() if isinstance(raw_tab, str) else None
    if observed_tab == "":
        observed_tab = None

    errors = []
    if observed_tab is None:
        errors.append("context.missing_library_tab")
    elif INSTALLED_TAB_RE.fullmatch(observed_tab) is None:
        errors.append("context.wrong_library_tab_not_installed")

    return {
        "ok": not errors,
        "expected_library_tab": EXPECTED_LIBRARY_TAB,
        "observed_library_tab": observed_tab,
        "errors": errors,
    }


def validate_tb0c_capture_context(context, *, require_appid=False):
    """Enforce BOTH mandatory TB-0c context checks: same-game `VVVVVV` AND same-Tab `已安装`."""
    game_res = validate_same_game_vvvvvv(context, require_appid=require_appid)
    tab_res = validate_same_library_tab_installed(context)
    errors = list(game_res["errors"]) + list(tab_res["errors"])
    ok = game_res["ok"] and tab_res["ok"]
    return {
        "ok": ok,
        "pass": ok,
        "same_game_vvvvvv": game_res,
        "same_tab_installed": tab_res,
        "errors": errors,
    }


# ---------- 3 Mandatory Hardware Reference Screenshot Verifiers ----------

def verify_qam_quick_settings(image_path, *, ocr_text=None, state_text=None, use_ocr=True, strict_ocr=False):
    """Verify `qam-quick-settings.png`: 492px panel width, NO `hci0` adapter string, NO wattage readout."""
    w, h, rgb, decoder = decode_png_rgb(image_path)
    if (w, h) != NATIVE_DIMS:
        return {
            "scene": "qam_quick_settings",
            "path": str(image_path),
            "ok": False,
            "pass": False,
            "decoder": decoder,
            "resolution": [w, h],
            "errors": [f"unexpected_dims_{w}x{h}"],
        }

    geom = detect_qam_panel_bounds(w, h, rgb)
    panel_left = geom["panel_left_x"]
    panel_w = geom["panel_width_px"]
    divider_x = geom["divider_x"]
    rail_w = geom["rail_width_px"]

    width_near_492 = bool(panel_w is not None and abs(panel_w - QAM_TARGET_WIDTH_PX) <= QAM_WIDTH_TOL_PX)
    no_174_bloat = bool(panel_w is not None and panel_w < QAM_BLOAT_WIDTH_THRESHOLD_PX)
    rail_detected = bool(
        divider_x is not None
        and rail_w is not None
        and QAM_RAIL_WIDTH_MIN_PX <= rail_w <= QAM_RAIL_WIDTH_MAX_PX
    )

    # Bottom-row clipping check above global footer (y=994..1021), lowered to luma >= 65 per C5-W92.
    bx0 = (divider_x + 12) if divider_x is not None else ((panel_left + 80) if panel_left is not None else 1500)
    bx1 = w - 24
    clipped_ink_px = 0
    for y in range(BOTTOM_CLIP_Y0, BOTTOM_CLIP_Y1):
        for x in range(max(0, bx0), min(w, bx1), 2):
            if _luma_at(rgb, w, x, y) >= BOTTOM_CLIP_LUMA_THRESHOLD:
                clipped_ink_px += 1
    no_bottom_clip = clipped_ink_px <= BOTTOM_CLIP_MAX_PIXELS

    # Left exposed backdrop Gaussian blur check.
    blur_x1 = min(1240, max(120, (panel_left - 40) if panel_left is not None else 1240))
    blur = measure_roi_blur_gradient(w, h, rgb, (0, 445, blur_x1, 835))
    blur_ok = blur["gx"] <= BLUR_MAX_GRADIENT and blur["gy"] <= BLUR_MAX_GRADIENT

    # Text / OCR verification for NO `hci0` Bluetooth adapter string and NO wattage telemetry readout.
    content_x0 = (divider_x + 1) if divider_x is not None else (w - 424)
    text_info = _collect_verification_text(
        image_path,
        ocr_text=ocr_text,
        state_text=state_text,
        use_ocr=use_ocr,
        crop_box=(content_x0, 56, w, 1024),
    )
    combined = text_info["combined_text"] or ""
    hci0_matches = HCI0_ADAPTER_RE.findall(combined)
    wattage_matches = WATTAGE_TELEMETRY_RE.findall(combined)
    no_hci0 = len(hci0_matches) == 0
    no_wattage = len(wattage_matches) == 0
    ocr_gate_ok = (not strict_ocr) or text_info["text_verified"]

    errors = []
    warnings = []
    if not width_near_492:
        errors.append(f"qam.width_not_492:{panel_w}")
    if not no_174_bloat:
        errors.append(f"qam.bloated_width:{panel_w}")
    if not rail_detected:
        errors.append(f"qam.rail_not_detected:{rail_w}")
    if not no_bottom_clip:
        errors.append(f"qam.bottom_row_clipped:{clipped_ink_px}px")
    if not blur_ok:
        errors.append(f"qam.backdrop_blur_sharp:gx={blur['gx']},gy={blur['gy']}")
    if not no_hci0:
        errors.append(f"qam.forbidden_hci0_bluetooth:{','.join(hci0_matches[:4])}")
    if not no_wattage:
        errors.append(f"qam.forbidden_wattage_telemetry:{','.join(wattage_matches[:4])}")
    if not text_info["text_verified"]:
        if strict_ocr:
            errors.append("qam.ocr_unavailable")
        else:
            warnings.append("ocr_unavailable_pixel_checks_only")

    passed = (
        width_near_492
        and no_174_bloat
        and rail_detected
        and no_bottom_clip
        and blur_ok
        and no_hci0
        and no_wattage
        and ocr_gate_ok
    )
    return {
        "scene": "qam_quick_settings",
        "path": str(image_path),
        "ok": True,
        "pass": passed,
        "decoder": decoder,
        "resolution": [w, h],
        "geometry": geom,
        "checks": {
            "width_near_492": width_near_492,
            "no_174_bloat": no_174_bloat,
            "rail_detected": rail_detected,
            "no_bottom_clip": no_bottom_clip,
            "blur_ok": blur_ok,
            "no_hci0_bluetooth": no_hci0,
            "no_wattage_telemetry": no_wattage,
            "ocr_gate_ok": ocr_gate_ok,
        },
        "bottom_clip_ink_px": clipped_ink_px,
        "left_backdrop_blur": blur,
        "text_audit": {
            "text_verified": text_info["text_verified"],
            "sources": text_info["sources"],
            "ocr_backend": text_info["ocr_backend"],
            "hci0_matches": hci0_matches,
            "wattage_matches": wattage_matches,
        },
        "warnings": warnings,
        "errors": errors,
    }


def verify_qam_decky_root(image_path, *, ocr_text=None, state_text=None, use_ocr=True, strict_ocr=False):
    """Verify `qam-decky-root.png`: compact top bar + first-row plugin list + NO legacy blue hero card."""
    w, h, rgb, decoder = decode_png_rgb(image_path)
    if (w, h) != NATIVE_DIMS:
        return {
            "scene": "qam_decky_root",
            "path": str(image_path),
            "ok": False,
            "pass": False,
            "decoder": decoder,
            "resolution": [w, h],
            "errors": [f"unexpected_dims_{w}x{h}"],
        }

    geom = detect_qam_panel_bounds(w, h, rgb)
    panel_w = geom["panel_width_px"]
    divider_x = geom["divider_x"]
    rail_w = geom["rail_width_px"]
    width_near_492 = bool(panel_w is not None and abs(panel_w - QAM_TARGET_WIDTH_PX) <= QAM_WIDTH_TOL_PX)
    rail_detected = bool(
        divider_x is not None
        and rail_w is not None
        and QAM_RAIL_WIDTH_MIN_PX <= rail_w <= QAM_RAIL_WIDTH_MAX_PX
    )

    content_x0 = (divider_x + 1) if divider_x is not None else (w - 424)
    cx0 = min(w - 16, content_x0 + 12)
    cx1 = w - 12
    span_x = max(1, cx1 - cx0)

    # 1. Detect legacy blue hero card in upper content pane (y=60..360).
    blue_px = 0
    total_hero_px = 0
    cur_blue_run = 0
    max_blue_run = 0
    for y in range(60, 360):
        row_blue = 0
        row_total = 0
        base = y * w * 3
        for x in range(cx0, cx1, 2):
            off = base + x * 3
            if _is_legacy_blue_hero_pixel(rgb[off], rgb[off + 1], rgb[off + 2]):
                row_blue += 1
            row_total += 1
        blue_px += row_blue
        total_hero_px += row_total
        if (row_blue / max(1, row_total)) >= 0.40:
            cur_blue_run += 1
            if cur_blue_run > max_blue_run:
                max_blue_run = cur_blue_run
        else:
            cur_blue_run = 0
    blue_area_ratio = blue_px / max(1, total_hero_px)

    text_info = _collect_verification_text(
        image_path,
        ocr_text=ocr_text,
        state_text=state_text,
        use_ocr=use_ocr,
        crop_box=(content_x0, 56, w, 420),
    )
    combined = text_info["combined_text"] or ""
    legacy_hero_text_matches = LEGACY_DECKY_HERO_TEXT_RE.findall(combined)
    no_legacy_blue_hero_card = (
        max_blue_run < 45
        and blue_area_ratio < 0.08
        and len(legacy_hero_text_matches) == 0
    )

    # 2. Compact top bar (y=58..136): visible title/action ink, compact height (<= 84px).
    top_bar_ink_px = 0
    top_bar_ink_ys = []
    for y in range(58, 138):
        row_hits = 0
        for x in range(cx0, cx1, 2):
            if _luma_at(rgb, w, x, y) >= 120.0:
                row_hits += 1
        if row_hits >= 3:
            top_bar_ink_ys.append(y)
        top_bar_ink_px += row_hits
    top_bar_span_px = (top_bar_ink_ys[-1] - top_bar_ink_ys[0] + 1) if top_bar_ink_ys else 0
    compact_top_bar_ok = bool(top_bar_ink_px >= 20 and 6 <= top_bar_span_px <= 76)

    # 3. First-row plugin list below compact top bar (starting within y=116..265).
    first_row_y0 = None
    first_row_y1 = None
    in_band = False
    band_start = None
    band_ink_px = 0
    for y in range(116, 360):
        base = y * w * 3
        surf_hits = 0
        bright_ink = 0
        dark_ink = 0
        blue_hits = 0
        sampled = 0
        for x in range(cx0, cx1, 2):
            off = base + x * 3
            r, g, b = rgb[off], rgb[off + 1], rgb[off + 2]
            sampled += 1
            if _is_legacy_blue_hero_pixel(r, g, b):
                blue_hits += 1
                continue
            lv = 0.299 * r + 0.587 * g + 0.114 * b
            if lv >= 120.0:
                bright_ink += 1
            elif lv <= 80.0:
                dark_ink += 1
            if not _rgb_match(r, g, b, QAM_PANEL_BG_RGB, tol=12):
                surf_hits += 1
        # Skip rows dominated by a legacy blue card.
        is_blue_row = (blue_hits / max(1, sampled)) >= 0.35
        surf_ratio = surf_hits / max(1, sampled)
        bright_ratio = bright_ink / max(1, sampled)
        # Either a neutral dark card surface (#23262E/#32373D) or bright focused row (#FFFFFF) or crisp list text.
        row_active = (not is_blue_row) and (surf_ratio >= 0.45 or bright_ink >= 6)
        row_ink = dark_ink if bright_ratio >= 0.50 else bright_ink
        if row_active:
            if not in_band:
                in_band = True
                band_start = y
                band_ink_px = row_ink
            else:
                band_ink_px += row_ink
        else:
            if in_band:
                band_h = y - band_start
                if 24 <= band_h <= 116 and band_ink_px >= 20:
                    first_row_y0 = band_start
                    first_row_y1 = y - 1
                    break
                in_band = False
                band_start = None
                band_ink_px = 0
    if first_row_y0 is None and in_band and band_start is not None:
        band_h = 360 - band_start
        if 24 <= band_h <= 116 and band_ink_px >= 20:
            first_row_y0 = band_start
            first_row_y1 = 359

    first_row_plugin_list_ok = bool(first_row_y0 is not None and first_row_y0 <= 265)
    ocr_gate_ok = (not strict_ocr) or text_info["text_verified"]

    errors = []
    warnings = []
    if not width_near_492:
        errors.append(f"decky_root.width_not_492:{panel_w}")
    if not rail_detected:
        errors.append(f"decky_root.rail_not_detected:{rail_w}")
    if not compact_top_bar_ok:
        errors.append(f"decky_root.compact_top_bar_missing:ink={top_bar_ink_px},span={top_bar_span_px}")
    if not first_row_plugin_list_ok:
        errors.append(f"decky_root.first_row_plugin_list_missing:y0={first_row_y0}")
    if not no_legacy_blue_hero_card:
        errors.append(
            f"decky_root.legacy_blue_hero_card_detected:rows={max_blue_run},ratio={round(blue_area_ratio, 4)}"
        )
    if not text_info["text_verified"]:
        if strict_ocr:
            errors.append("decky_root.ocr_unavailable")
        else:
            warnings.append("ocr_unavailable_pixel_checks_only")

    passed = (
        width_near_492
        and rail_detected
        and compact_top_bar_ok
        and first_row_plugin_list_ok
        and no_legacy_blue_hero_card
        and ocr_gate_ok
    )
    return {
        "scene": "qam_decky_root",
        "path": str(image_path),
        "ok": True,
        "pass": passed,
        "decoder": decoder,
        "resolution": [w, h],
        "geometry": geom,
        "checks": {
            "width_near_492": width_near_492,
            "rail_detected": rail_detected,
            "compact_top_bar_ok": compact_top_bar_ok,
            "first_row_plugin_list_ok": first_row_plugin_list_ok,
            "no_legacy_blue_hero_card": no_legacy_blue_hero_card,
            "ocr_gate_ok": ocr_gate_ok,
        },
        "top_bar": {"ink_px": top_bar_ink_px, "ink_span_px": top_bar_span_px},
        "first_plugin_row": {
            "found": first_row_y0 is not None,
            "y0": first_row_y0,
            "y1": first_row_y1,
            "height_px": (first_row_y1 - first_row_y0 + 1) if first_row_y0 is not None else None,
        },
        "legacy_blue_hero_card": {
            "area_ratio": round(blue_area_ratio, 4),
            "max_contiguous_blue_rows": max_blue_run,
            "text_matches": legacy_hero_text_matches,
        },
        "text_audit": {
            "text_verified": text_info["text_verified"],
            "sources": text_info["sources"],
            "ocr_backend": text_info["ocr_backend"],
        },
        "warnings": warnings,
        "errors": errors,
    }


def verify_qam_decky_plugin(image_path, *, ocr_text=None, state_text=None, use_ocr=True, strict_ocr=False):
    """Verify `qam-decky-plugin.png`: compact back bar + NO white border/margins around 420px WebView."""
    w, h, rgb, decoder = decode_png_rgb(image_path)
    if (w, h) != NATIVE_DIMS:
        return {
            "scene": "qam_decky_plugin",
            "path": str(image_path),
            "ok": False,
            "pass": False,
            "decoder": decoder,
            "resolution": [w, h],
            "errors": [f"unexpected_dims_{w}x{h}"],
        }

    geom = detect_qam_panel_bounds(w, h, rgb)
    panel_w = geom["panel_width_px"]
    divider_x = geom["divider_x"]
    rail_w = geom["rail_width_px"]
    width_near_492 = bool(panel_w is not None and abs(panel_w - QAM_TARGET_WIDTH_PX) <= QAM_WIDTH_TOL_PX)
    rail_detected = bool(
        divider_x is not None
        and rail_w is not None
        and QAM_RAIL_WIDTH_MIN_PX <= rail_w <= QAM_RAIL_WIDTH_MAX_PX
    )

    content_x0 = (divider_x + 1) if divider_x is not None else (w - 424)
    webview_width_px = w - content_x0
    webview_width_near_420 = bool(QAM_WEBVIEW_WIDTH_MIN_PX <= webview_width_px <= QAM_WEBVIEW_WIDTH_MAX_PX)

    # 1. Compact back bar (y=58..136) with back chevron/title ink on left half of the bar.
    left_bar_x0 = min(w - 12, content_x0 + 8)
    left_bar_x1 = min(w - 12, content_x0 + 190)
    back_bar_left_ink = 0
    back_bar_total_ink = 0
    back_bar_ys = []
    for y in range(58, 136):
        row_hits = 0
        for x in range(left_bar_x0, w - 12, 2):
            if _luma_at(rgb, w, x, y) >= 120.0:
                row_hits += 1
                if x < left_bar_x1:
                    back_bar_left_ink += 1
        if row_hits >= 2:
            back_bar_ys.append(y)
        back_bar_total_ink += row_hits
    back_bar_span = (back_bar_ys[-1] - back_bar_ys[0] + 1) if back_bar_ys else 0
    compact_back_bar_ok = bool(back_bar_left_ink >= 14 and back_bar_total_ink >= 20 and 6 <= back_bar_span <= 74)

    # 2. NO white border or white margins around the ~420px WebView (both flush and inset perimeter checks).
    wv_y0 = 136
    wv_y1 = 1022
    wv_ys = list(range(wv_y0, wv_y1, 2))
    n_wv_ys = max(1, len(wv_ys))

    def _white_col_ratio(cx):
        hits = 0
        for y in wv_ys:
            off = (y * w + cx) * 3
            if _is_white_border_pixel(rgb[off], rgb[off + 1], rgb[off + 2]):
                hits += 1
        return hits / n_wv_ys

    wv_xs = list(range(content_x0, w, 2))
    n_wv_xs = max(1, len(wv_xs))

    def _white_row_ratio(cy):
        hits = 0
        base = cy * w * 3
        for x in wv_xs:
            off = base + x * 3
            if _is_white_border_pixel(rgb[off], rgb[off + 1], rgb[off + 2]):
                hits += 1
        return hits / n_wv_xs

    # Left/right margin bands cover both flush (0..8px) and padded/inset (up to 48px) WebView borders/margins.
    left_strip_xs = range(max(0, content_x0 - 1), min(w, content_x0 + 49))
    right_strip_xs = range(max(0, w - 49), w)
    top_strip_ys = range(108, 156)
    bottom_strip_ys = range(1010, 1024)

    max_left_white = max((_white_col_ratio(x) for x in left_strip_xs), default=0.0)
    max_right_white = max((_white_col_ratio(x) for x in right_strip_xs), default=0.0)

    # Compute white row ratios across WebView height so we detect both perimeter margins AND inset 1-4px white box strokes
    # without falsely flagging a tall (~48px) centered focused white button inside the plugin UI.
    row_ratios = {y: _white_row_ratio(y) for y in range(108, 1024)}
    max_top_white = max((row_ratios[y] for y in top_strip_ys), default=0.0)
    max_bottom_white = max((row_ratios[y] for y in bottom_strip_ys), default=0.0)

    thin_h_border_ys = []
    for y in range(114, 1018):
        if row_ratios[y] >= 0.65 and row_ratios[y - 6] < 0.35 and row_ratios[y + 6] < 0.35:
            thin_h_border_ys.append(y)
    mid_y = (wv_y0 + wv_y1) // 2
    has_inset_top_stroke = any(y < mid_y for y in thin_h_border_ys)
    has_inset_bottom_stroke = any(y >= mid_y for y in thin_h_border_ys)

    has_white_left = max_left_white >= 0.35
    has_white_right = max_right_white >= 0.35
    has_white_top = max_top_white >= 0.65 or has_inset_top_stroke
    has_white_bottom = max_bottom_white >= 0.65 or has_inset_bottom_stroke
    no_white_border_or_margins = not (has_white_left or has_white_right or has_white_top or has_white_bottom)

    text_info = _collect_verification_text(
        image_path,
        ocr_text=ocr_text,
        state_text=state_text,
        use_ocr=use_ocr,
        crop_box=(content_x0, 56, w, 160),
    )
    ocr_gate_ok = (not strict_ocr) or text_info["text_verified"]

    errors = []
    warnings = []
    if not width_near_492:
        errors.append(f"decky_plugin.width_not_492:{panel_w}")
    if not rail_detected:
        errors.append(f"decky_plugin.rail_not_detected:{rail_w}")
    if not webview_width_near_420:
        errors.append(f"decky_plugin.webview_width_not_420:{webview_width_px}")
    if not compact_back_bar_ok:
        errors.append(
            f"decky_plugin.compact_back_bar_missing:left_ink={back_bar_left_ink},total_ink={back_bar_total_ink}"
        )
    if not no_white_border_or_margins:
        sides = [
            side
            for side, flag in (
                ("left", has_white_left),
                ("right", has_white_right),
                ("top", has_white_top),
                ("bottom", has_white_bottom),
            )
            if flag
        ]
        errors.append(f"decky_plugin.white_border_or_margin_detected:{','.join(sides)}")
    if not text_info["text_verified"]:
        if strict_ocr:
            errors.append("decky_plugin.ocr_unavailable")
        else:
            warnings.append("ocr_unavailable_pixel_checks_only")

    passed = (
        width_near_492
        and rail_detected
        and webview_width_near_420
        and compact_back_bar_ok
        and no_white_border_or_margins
        and ocr_gate_ok
    )
    return {
        "scene": "qam_decky_plugin",
        "path": str(image_path),
        "ok": True,
        "pass": passed,
        "decoder": decoder,
        "resolution": [w, h],
        "geometry": geom,
        "webview_width_px": webview_width_px,
        "checks": {
            "width_near_492": width_near_492,
            "rail_detected": rail_detected,
            "webview_width_near_420": webview_width_near_420,
            "compact_back_bar_ok": compact_back_bar_ok,
            "no_webview_white_border_or_margins": no_white_border_or_margins,
            "ocr_gate_ok": ocr_gate_ok,
        },
        "back_bar": {
            "left_ink_px": back_bar_left_ink,
            "total_ink_px": back_bar_total_ink,
            "ink_span_px": back_bar_span,
        },
        "webview_border_audit": {
            "max_left_white_ratio": round(max_left_white, 4),
            "max_right_white_ratio": round(max_right_white, 4),
            "max_top_white_ratio": round(max_top_white, 4),
            "max_bottom_white_ratio": round(max_bottom_white, 4),
            "has_white_left": has_white_left,
            "has_white_right": has_white_right,
            "has_white_top": has_white_top,
            "has_white_bottom": has_white_bottom,
        },
        "text_audit": {
            "text_verified": text_info["text_verified"],
            "sources": text_info["sources"],
            "ocr_backend": text_info["ocr_backend"],
        },
        "warnings": warnings,
        "errors": errors,
    }


_SCENE_VERIFIERS = {
    "qam_quick_settings": verify_qam_quick_settings,
    "qam_decky_root": verify_qam_decky_root,
    "qam_decky_plugin": verify_qam_decky_plugin,
}


# ---------- Structured Capture Session & Bundle Orchestrator ----------

def build_capture_plan():
    """Return data-only TB-0c capture & verification plan (zero device I/O)."""
    return {
        "schema": f"tb0c-capture-plan-v{SCHEMA_VERSION}",
        "device_io": False,
        "native_resolution": list(NATIVE_DIMS),
        "mandatory_context": {
            "home_game": EXPECTED_HOME_GAME_NAME,
            "home_appid": EXPECTED_HOME_GAME_APPID,
            "library_tab": EXPECTED_LIBRARY_TAB,
        },
        "qam_edge_detection": {
            "legacy_buggy_threshold": LEGACY_BUGGY_PANEL_RATIO_THRESHOLD,
            "fixed_panel_ratio_threshold": QAM_PANEL_RATIO_THRESHOLD,
            "fixed_rail_surface_threshold": QAM_RAIL_SURFACE_THRESHOLD,
            "fixed_edge_diff_threshold": QAM_EDGE_DIFF_THRESHOLD,
            "search_x_band": [int(NATIVE_WIDTH * QAM_SEARCH_X_MIN_FRAC), int(NATIVE_WIDTH * QAM_SEARCH_X_MAX_FRAC)],
            "bottom_clip_luma_threshold": BOTTOM_CLIP_LUMA_THRESHOLD,
        },
        "mandatory_screenshots": [dict(spec) for spec in MANDATORY_HARDWARE_SHOTS],
        "runtime_capabilities": detect_runtime_capabilities(),
    }


def _format_bundle_summary(report):
    lines = [
        strip_ansi(
            f"TB0C_MANDATORY_SHOTS={'PASS' if report['pass'] else 'FAIL'} "
            f"context={'PASS' if report['context']['pass'] else 'FAIL'} "
            f"shots={report['shots_passed']}/{len(MANDATORY_HARDWARE_SHOTS)}"
        )
    ]
    ctx = report["context"]
    lines.append(
        strip_ansi(
            f"- context: game={ctx['same_game_vvvvvv']['observed_game']} "
            f"(appid={ctx['same_game_vvvvvv']['observed_appid']}) "
            f"tab={ctx['same_tab_installed']['observed_library_tab']}"
        )
    )
    for spec in MANDATORY_HARDWARE_SHOTS:
        fname = spec["filename"]
        row = report["shots"].get(fname)
        if not row:
            lines.append(f"- {fname}: MISSING")
            continue
        status = "PASS" if row.get("pass") else "FAIL"
        err_str = ",".join(row.get("errors", [])) or "ok"
        lines.append(strip_ansi(f"- {fname}: {status} ({err_str})"))
    if len(lines) > MAX_SUMMARY_LINES:
        lines = lines[: MAX_SUMMARY_LINES - 1] + ["... (truncated)"]
    return lines


def verify_tb0c_hardware_bundle(
    shots_dir,
    context,
    *,
    ocr_texts=None,
    state_texts=None,
    use_ocr=True,
    strict_ocr=False,
    require_appid=False,
):
    """Validate mandatory TB-0c context (`VVVVVV` + `已安装`) and all 3 mandatory raw hardware PNGs."""
    base_dir = Path(shots_dir)
    ctx_report = validate_tb0c_capture_context(context, require_appid=require_appid)
    ocr_map = ocr_texts if isinstance(ocr_texts, dict) else {}
    state_map = state_texts if isinstance(state_texts, dict) else {}

    shots = {}
    errors = list(ctx_report["errors"])
    shots_passed = 0

    for spec in MANDATORY_HARDWARE_SHOTS:
        fname = spec["filename"]
        scene = spec["scene"]
        shot_path = base_dir / fname
        if not shot_path.exists():
            shots[fname] = {
                "scene": scene,
                "path": str(shot_path),
                "ok": False,
                "pass": False,
                "errors": [f"shot.missing:{fname}"],
            }
            errors.append(f"shot.missing:{fname}")
            continue
        try:
            sha = _sha256_file(shot_path)
            verifier = _SCENE_VERIFIERS[scene]
            res = verifier(
                shot_path,
                ocr_text=ocr_map.get(fname, ocr_map.get(scene)),
                state_text=state_map.get(fname, state_map.get(scene)),
                use_ocr=use_ocr,
                strict_ocr=strict_ocr,
            )
            res["sha256"] = sha
        except (CaptureHelperError, OSError) as exc:
            res = {
                "scene": scene,
                "path": str(shot_path),
                "ok": False,
                "pass": False,
                "errors": [str(exc)],
            }
        shots[fname] = res
        if res.get("pass"):
            shots_passed += 1
        else:
            errors.extend(res.get("errors", []))

    overall_pass = bool(ctx_report["pass"] and shots_passed == len(MANDATORY_HARDWARE_SHOTS))
    report = {
        "schema": f"tb0c-mandatory-shots-report-v{SCHEMA_VERSION}",
        "shots_dir": str(base_dir),
        "ok": True,
        "pass": overall_pass,
        "context": ctx_report,
        "shots_passed": shots_passed,
        "shots_total": len(MANDATORY_HARDWARE_SHOTS),
        "shots": shots,
        "runtime_capabilities": detect_runtime_capabilities(),
        "errors": errors,
    }
    report["summary_lines"] = _format_bundle_summary(report)
    return report


class TB0cCaptureSession:
    """Structured capture coordinator that enforces VVVVVV + 已安装 context BEFORE and DURING capture."""

    def __init__(
        self,
        output_dir,
        context_provider,
        capture_fn,
        *,
        require_appid=False,
        use_ocr=True,
        strict_ocr=False,
    ):
        self.output_dir = Path(output_dir)
        self.context_provider = context_provider
        self.capture_fn = capture_fn
        self.require_appid = require_appid
        self.use_ocr = use_ocr
        self.strict_ocr = strict_ocr

    def _read_context(self):
        return self.context_provider() if callable(self.context_provider) else self.context_provider

    def run(self, *, ocr_texts=None, state_texts=None, write_report=True):
        """Enforce context gate before capture, capture all 3 raw PNGs, verify context & pixels."""
        pre_ctx = self._read_context()
        pre_check = validate_tb0c_capture_context(pre_ctx, require_appid=self.require_appid)
        if not pre_check["pass"]:
            raise CaptureHelperError("context.pre_capture_failed", details=pre_check)

        self.output_dir.mkdir(parents=True, exist_ok=True)
        captured = []
        for spec in MANDATORY_HARDWARE_SHOTS:
            # Re-check context during capture so silent game/tab drift stops immediately!
            live_ctx = self._read_context()
            live_check = validate_tb0c_capture_context(live_ctx, require_appid=self.require_appid)
            if not live_check["pass"]:
                raise CaptureHelperError(
                    "context.mid_capture_drift",
                    details={"shot": spec["filename"], "context": live_check},
                )
            dest = self.output_dir / spec["filename"]
            self.capture_fn(spec["scene"], dest)
            if not dest.is_file():
                raise CaptureHelperError("capture.missing_output", details={"path": str(dest)})
            captured.append(spec["filename"])

        report = verify_tb0c_hardware_bundle(
            self.output_dir,
            self._read_context(),
            ocr_texts=ocr_texts,
            state_texts=state_texts,
            use_ocr=self.use_ocr,
            strict_ocr=self.strict_ocr,
            require_appid=self.require_appid,
        )
        report["captured"] = captured
        if write_report:
            report_path = self.output_dir / "tb0c-mandatory-shots-report.json"
            report_path.write_text(json.dumps(report, ensure_ascii=False, indent=2, sort_keys=True) + "\n", encoding="utf-8")
            report["report_path"] = str(report_path)
        return report


def _load_json_file(path):
    p = Path(path)
    st = p.lstat()
    if stat.S_ISLNK(st.st_mode) or (getattr(st, "st_file_attributes", 0) & 0x400) or not stat.S_ISREG(st.st_mode):
        raise CaptureHelperError("input.not_regular_file", details={"path": str(p)})
    if not (0 < st.st_size <= MAX_JSON_BYTES):
        raise CaptureHelperError("input.size_out_of_bounds", details={"path": str(p)})
    return json.loads(p.read_text(encoding="utf-8-sig"))


def main(argv=None):
    cli = argparse.ArgumentParser(description=__doc__)
    sub = cli.add_subparsers(dest="command", required=True)

    sub.add_parser("plan", help="print the structured TB-0c capture & verification plan JSON")

    cc = sub.add_parser("check-context", help="verify mandatory VVVVVV + 已安装 capture context")
    cc.add_argument("--context", default=None, help="JSON file with home_game/home_appid/library_tab")
    cc.add_argument("--game-name", default=None)
    cc.add_argument("--game-appid", type=int, default=None)
    cc.add_argument("--library-tab", default=None)
    cc.add_argument("--require-appid", action="store_true")

    for cmd_name, help_text in (
        ("verify-qam", "verify qam-quick-settings.png (492px, no hci0, no wattage)"),
        ("verify-decky-root", "verify qam-decky-root.png (compact top bar, plugin list, no blue hero)"),
        ("verify-decky-plugin", "verify qam-decky-plugin.png (compact back bar, no white WebView border)"),
    ):
        vp = sub.add_parser(cmd_name, help=help_text)
        vp.add_argument("image")
        vp.add_argument("--ocr-text", default=None)
        vp.add_argument("--state-json", default=None)
        vp.add_argument("--no-ocr", action="store_true")
        vp.add_argument("--strict-ocr", action="store_true")

    vb = sub.add_parser("verify-bundle", help="verify context + all 3 mandatory raw hardware PNGs")
    vb.add_argument("--shots-dir", required=True)
    vb.add_argument("--context", required=True, help="JSON file with VVVVVV + 已安装 context")
    vb.add_argument("--ocr-json", default=None, help="optional JSON mapping filename/scene -> OCR/UI text")
    vb.add_argument("--no-ocr", action="store_true")
    vb.add_argument("--strict-ocr", action="store_true")
    vb.add_argument("--require-appid", action="store_true")
    vb.add_argument("--json", action="store_true", dest="as_json")

    args = cli.parse_args(argv)
    try:
        if args.command == "plan":
            print(json.dumps(build_capture_plan(), ensure_ascii=False, indent=2, sort_keys=True))
            return 0

        if args.command == "check-context":
            ctx = _load_json_file(args.context) if args.context else {}
            if args.game_name is not None:
                ctx["home_game"] = args.game_name
            if args.game_appid is not None:
                ctx["home_appid"] = args.game_appid
            if args.library_tab is not None:
                ctx["library_tab"] = args.library_tab
            res = validate_tb0c_capture_context(ctx, require_appid=args.require_appid)
            print(json.dumps(res, ensure_ascii=False, indent=2, sort_keys=True))
            return 0 if res["pass"] else 2

        if args.command in ("verify-qam", "verify-decky-root", "verify-decky-plugin"):
            state_text = None
            if args.state_json:
                state_text = json.dumps(_load_json_file(args.state_json), ensure_ascii=False)
            fn = {
                "verify-qam": verify_qam_quick_settings,
                "verify-decky-root": verify_qam_decky_root,
                "verify-decky-plugin": verify_qam_decky_plugin,
            }[args.command]
            res = fn(
                args.image,
                ocr_text=args.ocr_text,
                state_text=state_text,
                use_ocr=not args.no_ocr,
                strict_ocr=args.strict_ocr,
            )
            print(json.dumps(res, ensure_ascii=False, indent=2, sort_keys=True))
            return 0 if res["pass"] else 2

        if args.command == "verify-bundle":
            ctx = _load_json_file(args.context)
            ocr_map = _load_json_file(args.ocr_json) if args.ocr_json else None
            rep = verify_tb0c_hardware_bundle(
                args.shots_dir,
                ctx,
                ocr_texts=ocr_map,
                use_ocr=not args.no_ocr,
                strict_ocr=args.strict_ocr,
                require_appid=args.require_appid,
            )
            if args.as_json:
                print(json.dumps(rep, ensure_ascii=False, indent=2, sort_keys=True))
            else:
                print("\n".join(rep["summary_lines"]))
            return 0 if rep["pass"] else 2

        raise CaptureHelperError("cli.unknown_command")
    except (CaptureHelperError, OSError, ValueError, TypeError) as exc:
        code = exc.code if isinstance(exc, CaptureHelperError) else type(exc).__name__
        print(f"BLOCKED: {code}")
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
