"""True In-Game Textbox G11.01/.02 zero-false-positive probe fixture.

Pure Python 3.9+ standard library only (zero external pip deps, zero network,
zero subprocesses, zero Steam/VDF/device writes).

Background (C3-W91):
  Real-device testing showed that ``Stone Story RPG`` title screen has NO
  genuine in-game text input box. Manually summoning the OSK overlay (e.g.
  via Guide+X) and logging an overlay-side commit previously caused false
  positives on G11.01 / G11.02.

Zero-false-positive contract:
  1. Automatic textbox probe & classification separates genuine in-game
     textboxes (``naming_box``, ``chat_box``, ``save_slot_name``) from
     non-input screens (``title_screen``, ``static_splash``, ``menu_list``,
     ``cutscene``, ``empty_placeholder``, ``unknown``), with explicit
     ``Stone Story RPG`` title-screen false-positive defense.
  2. Strict dual-evidence assertion requires BOTH pixel/ROI visual evidence
     inside the game's textbox ROI (never overlapping the OSK overlay) AND
     structured runtime + game-side log/sink receipt evidence.
  3. Verifies BOTH English/ASCII AND Chinese/CJK text commit onto screen
     (catching pixel-unchanged fake logs, CJK mojibake/tofu/UTF-8 corruption,
     CJK character drops, stuck IME pre-edit, and reused EN/CJK frames).
  4. Verifies ``B`` button cancel preserves original non-empty pre-edit text
     verbatim in BOTH game-side readback AND textbox ROI pixels (catching
     unexpected wipe, partial mutation, or stale commit).
  5. Verifies game-side text reception (overlay/IME commit alone is
     insufficient and fails closed with ``overlay_only_commit_rejected`` +
     ``missing_game_side_receipt``).

Evidence provenance:
  - ``evidence_mode="sandbox_offline"`` always emits ``device_qa="not_run"``
    and never promotes real-device SSoT.
  - ``evidence_mode="real_ui_observed"`` audits captured Odin 3 evidence
    bundles fail-closed and emits ``device_qa="observed"``.
"""

from __future__ import annotations

import argparse
import base64
from collections import Counter
from dataclasses import dataclass
import hashlib
import json
from pathlib import Path
import re
import sys
from typing import Any, Dict, Iterable, List, Mapping, Optional, Sequence, Tuple, Union


SCHEMA_NAME = "agy.g11.ingame-textbox-probe.v1"
SCHEMA_VERSION = 1
SOURCE = "agy-test-g11-ingame-textbox-v1"
SUPPORTED_ROWS = ("G11.01", "G11.02")
EVIDENCE_MODES = frozenset(("sandbox_offline", "real_ui_observed"))

GENUINE_TEXTBOX_KINDS = frozenset(("naming_box", "chat_box", "save_slot_name"))
REJECTED_SCREEN_KINDS = frozenset((
    "title_screen",
    "static_splash",
    "empty_placeholder",
    "menu_list",
    "cutscene",
    "unknown",
))
ROW_ALLOWED_TEXTBOX_KINDS: Dict[str, frozenset] = {
    "G11.01": frozenset(("naming_box", "save_slot_name")),
    "G11.02": frozenset(("chat_box",)),
}

GAME_SINK_KINDS = frozenset((
    "steamworks_modal",
    "steamworks_floating",
    "wayland_text_input_v3",
    "x11_xim",
    "sdl_text_input",
    "game_native_buffer",
))
STEAMWORKS_SINK_KINDS = frozenset(("steamworks_modal", "steamworks_floating"))
NON_GAME_SINK_KINDS = frozenset((
    "",
    "none",
    "overlay_only",
    "osk_only",
    "ime_only",
    "manual_guide_x_only",
    "aurora_ui",
    "decky_store",
))

GAME_RECEIPT_SOURCES = frozenset((
    "steamworks_get_entered_text",
    "steamworks_callback",
    "game_buffer_readback",
    "game_chat_log",
    "game_save_slot_meta",
    "wayland_text_input_commit",
    "sdl_text_input_event",
    "game_runtime_log",
))
OVERLAY_ONLY_SOURCES = frozenset((
    "overlay",
    "osk",
    "ime",
    "ime_only",
    "virtual_keyboard",
    "aurora_osk",
    "uinput_injector",
))
OVERLAY_COMMIT_EVENT_TYPES = frozenset(("ime_commit", "osk_submit", "vkbd_commit"))
OVERLAY_CANCEL_EVENT_TYPES = frozenset(("osk_cancel", "text_input_cancelled", "ime_cancel"))
GAME_COMMIT_EVENT_TYPES = frozenset((
    "game_text_received",
    "game_text_readback",
    "steamworks_get_entered_text",
    "chat_message_enqueued",
    "save_slot_renamed",
))
GAME_CANCEL_READBACK_EVENT_TYPES = frozenset((
    "game_text_readback",
    "game_text_cancelled",
    "game_buffer_readback",
))
VALID_CANCEL_TRIGGERS = frozenset(("B", "Gamepad:Button:East", "KEY_B", "BTN_EAST"))

STONE_STORY_APP_ID = 603390
STONE_STORY_TITLE = "Stone Story RPG"

MIN_ROI_WIDTH = 32
MIN_ROI_HEIGHT = 12
MAX_OSK_OVERLAP_RATIO = 0.15
MIN_CHANGED_PIXELS = 12
MIN_CHANGED_RATIO = 0.003
MIN_MEAN_ABS_DIFF = 0.4
MIN_AFTER_INK_RATIO = 0.003
MAX_AFTER_INK_RATIO = 0.85
MAX_CANCEL_CHANGED_RATIO = 0.01
MAX_CANCEL_MEAN_DIFF = 1.5
MAX_RECEIPT_CORRELATION_MS = 5000
MAX_JSON_INPUT_BYTES = 16 * 1024 * 1024
MAX_FRAME_PIXELS = 3840 * 2160

_TITLE_SCREEN_RE = re.compile(
    r"(?:^|[_\-\s/])(title|title_screen|main_menu|press_any_key|press_start|start_screen)(?:$|[_\-\s/])",
    re.IGNORECASE,
)
_SPLASH_SCREEN_RE = re.compile(
    r"(?:^|[_\-\s/])(splash|static_splash|loading|intro|cutscene|logo|boot_screen)(?:$|[_\-\s/])",
    re.IGNORECASE,
)
_PLACEHOLDER_SCREEN_RE = re.compile(
    r"(?:^|[_\-\s/])(placeholder|empty_placeholder|dummy_box|static_label)(?:$|[_\-\s/])",
    re.IGNORECASE,
)
_SAVE_SLOT_RE = re.compile(r"(?:save[_\-\s]?slot|slot[_\-\s]?name|save[_\-\s]?rename)", re.IGNORECASE)
_CHAT_BOX_RE = re.compile(r"(?:chat|chatbox|chat_box|whisper|lobby_chat|message_input|console_input)", re.IGNORECASE)
_NAMING_BOX_RE = re.compile(r"(?:naming|name_box|character_name|hero_name|profile_name|rename|player_name)", re.IGNORECASE)
_CP1252_MOJIBAKE_LEAD_CHARS = frozenset("ÃÂäåæçèéêëìíîïðñòóôõö")
_CP1252_MOJIBAKE_TRAIL_CHARS = frozenset(
    "€‚ƒ„…†‡ˆ‰Š‹ŒŽ‘’“”•–—˜™š›œžŸ¡¢£¤¥¦§¨©ª«¬®¯°±²³´µ¶·¸¹º»¼½¾¿"
)
_KV_PAIR_RE = re.compile(r'([A-Za-z_][A-Za-z0-9_]*)=("([^"\\]*(?:\\.[^"\\]*)*)"|\S+)')


DIAGNOSTIC_DESCRIPTIONS: Dict[str, str] = {
    "no_ingame_textbox": "No genuine editable in-game textbox detected on the current screen.",
    "empty_placeholder_rejected": "Rejected empty, static, or uneditable placeholder box.",
    "non_input_screen_rejected": "Screen classified as a non-input screen (title/splash/menu/cutscene).",
    "stone_story_title_screen_false_positive_blocked": (
        "C3-W91 defense: Stone Story RPG title screen has no real in-game textbox."
    ),
    "not_game_owned_textbox": "Textbox/focus does not belong to the running game process.",
    "manual_osk_without_textbox_sink": "OSK was opened without any game-owned textbox request or input sink.",
    "row_textbox_kind_mismatch": "Detected textbox category does not match the target QA row (G11.01 vs G11.02).",
    "invalid_textbox_roi": "Textbox ROI is missing, out-of-bounds, or smaller than minimum bounds.",
    "roi_overlaps_osk_overlay": "Textbox ROI overlaps the OSK overlay and cannot serve as game-screen pixel evidence.",
    "textbox_not_focused_or_editable": "Textbox is not actively focused or editable.",
    "pixel_roi_unchanged": "Textbox ROI pixels did not change sufficiently after text commit.",
    "pixel_roi_blank_after_commit": "Textbox ROI interior shows no rendered glyph ink after commit.",
    "pixel_cjk_identical_to_en_frame": "Post-CJK ROI pixels are indistinguishable from post-EN ROI pixels.",
    "pixel_cancel_not_preserved": "Textbox ROI pixels after B-cancel diverged from pre-edit baseline.",
    "en_text_invalid_or_mismatch": "English/ASCII commit text is invalid or mismatched.",
    "cjk_text_missing_ideographs": "CJK commit sample or observed text lacks CJK ideographs.",
    "cjk_mojibake_detected": "CJK mojibake, replacement characters, or tofu substitution detected.",
    "cjk_characters_dropped": "One or more CJK ideographs were dropped during commit or game delivery.",
    "ime_preedit_stuck": "IME composition pre-edit remained uncommitted after submit.",
    "overlay_only_commit_rejected": "Overlay/IME commit alone is insufficient without game-side text reception.",
    "missing_overlay_commit_log": "Missing structured runtime/overlay commit log event.",
    "missing_game_side_receipt": "Missing genuine game-side input sink, buffer, or log receipt.",
    "receipt_process_mismatch": "Game-side receipt app_id or pid does not match the running game context.",
    "receipt_request_id_mismatch": "Steamworks request_id in receipt does not match active text request.",
    "receipt_timestamp_out_of_order": "Game-side receipt timestamp is before overlay commit or outside correlation window.",
    "game_received_text_mismatch": "Game-side received text does not match committed text verbatim.",
    "b_cancel_vacuous_edit": "B-cancel test requires non-empty original text and a distinct modified draft.",
    "b_cancel_wrong_trigger": "Cancel event was not triggered by the B button.",
    "b_cancel_osk_not_closed": "OSK did not close after pressing B.",
    "b_cancel_original_text_wiped": "Original pre-edit text was wiped/cleared on B-cancel.",
    "b_cancel_original_text_mutated": "Original pre-edit text was mutated or overwritten on B-cancel.",
    "b_cancel_stale_commit_detected": "B-cancel emitted a stale submit/commit event.",
    "b_cancel_missing_game_readback": "Missing game-side readback verifying original text preservation after B-cancel.",
    "missing_en_commit_evidence": "Missing mandatory English/ASCII commit evidence.",
    "missing_cjk_commit_evidence": "Missing mandatory Chinese/CJK commit evidence.",
    "missing_b_cancel_evidence": "Missing mandatory B-cancel preservation evidence.",
    "invalid_probe_payload": "Malformed probe input payload or unsupported evidence mode.",
}


class G11ProbeError(ValueError):
    """Raised when low-level frame/ROI/log inputs are structurally invalid."""


def _is_int(value: Any) -> bool:
    return type(value) is int


def _has_control_chars(text: str) -> bool:
    return any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in text)


def _is_cjk_char(ch: str) -> bool:
    cp = ord(ch)
    return (
        0x4E00 <= cp <= 0x9FFF
        or 0x3400 <= cp <= 0x4DBF
        or 0xF900 <= cp <= 0xFAFF
        or 0x20000 <= cp <= 0x2A6DF
    )


def contains_cjk(text: str) -> bool:
    return isinstance(text, str) and any(_is_cjk_char(ch) for ch in text)


def extract_cjk_chars(text: str) -> List[str]:
    if not isinstance(text, str):
        return []
    return [ch for ch in text if _is_cjk_char(ch)]


def _is_ascii_en_sample(text: str) -> bool:
    if not isinstance(text, str) or not text or _has_control_chars(text):
        return False
    if not all(0x20 <= ord(ch) <= 0x7E for ch in text):
        return False
    return any(ch.isalnum() for ch in text)


def _dedupe_codes(codes: Iterable[str]) -> Tuple[str, ...]:
    seen = set()
    ordered: List[str] = []
    for code in codes:
        if code and code not in seen:
            seen.add(code)
            ordered.append(code)
    return tuple(ordered)


@dataclass(frozen=True)
class RoiRect:
    """Pixel-space region of interest ``(x, y, width, height)``."""

    x: int
    y: int
    width: int
    height: int

    def as_tuple(self) -> Tuple[int, int, int, int]:
        return (self.x, self.y, self.width, self.height)

    def area(self) -> int:
        return max(0, self.width) * max(0, self.height)

    def is_valid_geometry(self) -> bool:
        return (
            _is_int(self.x)
            and _is_int(self.y)
            and _is_int(self.width)
            and _is_int(self.height)
            and self.x >= 0
            and self.y >= 0
            and self.width >= MIN_ROI_WIDTH
            and self.height >= MIN_ROI_HEIGHT
        )

    def is_within(self, frame_width: int, frame_height: int) -> bool:
        return (
            self.is_valid_geometry()
            and self.x + self.width <= frame_width
            and self.y + self.height <= frame_height
        )

    def intersection_area(self, other: "RoiRect") -> int:
        left = max(self.x, other.x)
        top = max(self.y, other.y)
        right = min(self.x + self.width, other.x + other.width)
        bottom = min(self.y + self.height, other.y + other.height)
        if right <= left or bottom <= top:
            return 0
        return (right - left) * (bottom - top)

    def overlap_ratio(self, other: "RoiRect") -> float:
        total = self.area()
        if total <= 0:
            return 0.0
        return self.intersection_area(other) / float(total)

    def to_dict(self) -> Dict[str, int]:
        return {"x": self.x, "y": self.y, "width": self.width, "height": self.height}

    @classmethod
    def from_obj(cls, obj: Any) -> "RoiRect":
        if isinstance(obj, cls):
            return obj
        if isinstance(obj, (list, tuple)) and len(obj) == 4:
            x, y, w, h = obj
        elif isinstance(obj, Mapping):
            x, y, w, h = obj.get("x"), obj.get("y"), obj.get("width"), obj.get("height")
        else:
            raise G11ProbeError("ROI must be RoiRect, 4-sequence, or mapping")
        if not all(_is_int(v) for v in (x, y, w, h)):
            raise G11ProbeError("ROI coordinates must be integers")
        return cls(x=x, y=y, width=w, height=h)


@dataclass(frozen=True)
class RgbFrame:
    """Raw 24-bit RGB pixel buffer (width * height * 3 bytes)."""

    width: int
    height: int
    rgb: bytes

    def __post_init__(self) -> None:
        if not (_is_int(self.width) and _is_int(self.height) and self.width > 0 and self.height > 0):
            raise G11ProbeError("frame dimensions must be positive integers")
        if self.width * self.height > MAX_FRAME_PIXELS:
            raise G11ProbeError("frame dimensions exceed maximum supported pixels")
        if not isinstance(self.rgb, bytes):
            raise G11ProbeError("frame rgb payload must be bytes")
        if len(self.rgb) != self.width * self.height * 3:
            raise G11ProbeError("frame rgb byte length does not match width * height * 3")

    def sha256(self) -> str:
        return hashlib.sha256(self.rgb).hexdigest()

    def crop(self, roi: RoiRect) -> "RgbFrame":
        if not roi.is_within(self.width, self.height):
            raise G11ProbeError("ROI is out of frame bounds")
        out = bytearray(roi.width * roi.height * 3)
        row_bytes = roi.width * 3
        stride = self.width * 3
        src = self.rgb
        for row in range(roi.height):
            src_start = (roi.y + row) * stride + roi.x * 3
            dst_start = row * row_bytes
            out[dst_start:dst_start + row_bytes] = src[src_start:src_start + row_bytes]
        return RgbFrame(width=roi.width, height=roi.height, rgb=bytes(out))

    def to_ppm(self) -> bytes:
        header = f"P6\n{self.width} {self.height}\n255\n".encode("ascii")
        return header + self.rgb

    def to_dict(self) -> Dict[str, Any]:
        return {
            "width": self.width,
            "height": self.height,
            "rgb_b64": base64.b64encode(self.rgb).decode("ascii"),
            "sha256": self.sha256(),
        }

    @classmethod
    def from_ppm(cls, blob: bytes) -> "RgbFrame":
        return parse_ppm_frame(blob)

    @classmethod
    def from_obj(cls, obj: Any) -> "RgbFrame":
        if isinstance(obj, cls):
            return obj
        if isinstance(obj, bytes):
            return parse_ppm_frame(obj)
        if not isinstance(obj, Mapping):
            raise G11ProbeError("frame must be RgbFrame, PPM bytes, or mapping")
        if "ppm_b64" in obj:
            raw_ppm = base64.b64decode(obj["ppm_b64"], validate=True)
            return parse_ppm_frame(raw_ppm)
        if "rgb_b64" in obj:
            w = obj.get("width")
            h = obj.get("height")
            raw_rgb = base64.b64decode(obj["rgb_b64"], validate=True)
            return cls(width=w, height=h, rgb=raw_rgb)
        raise G11ProbeError("frame mapping must include rgb_b64 or ppm_b64")


def parse_ppm_frame(blob: bytes) -> RgbFrame:
    """Parse a binary P6 PPM image buffer into an ``RgbFrame``."""
    if not isinstance(blob, (bytes, bytearray)):
        raise G11ProbeError("PPM buffer must be bytes")
    match = re.match(
        rb"P6(?:\s+|\s*#[^\r\n]*[\r\n])+(\d+)\s+(\d+)\s+255(?:\r\n|[ \t\r\n])",
        blob,
    )
    if not match:
        raise G11ProbeError("unsupported P6 PPM header")
    width, height = int(match.group(1)), int(match.group(2))
    pixels = bytes(blob[match.end():])
    return RgbFrame(width=width, height=height, rgb=pixels)


@dataclass(frozen=True)
class RoiVisualDiff:
    """Computed visual difference and interior glyph-ink metrics inside a textbox ROI."""

    changed_pixels: int
    total_pixels: int
    changed_pixel_ratio: float
    mean_abs_diff: float
    max_abs_diff: int
    before_interior_ink_ratio: float
    after_interior_ink_ratio: float
    after_interior_unique_colors: int
    before_roi_sha256: str
    after_roi_sha256: str

    def to_dict(self) -> Dict[str, Any]:
        return {
            "changed_pixels": self.changed_pixels,
            "total_pixels": self.total_pixels,
            "changed_pixel_ratio": round(self.changed_pixel_ratio, 6),
            "mean_abs_diff": round(self.mean_abs_diff, 4),
            "max_abs_diff": self.max_abs_diff,
            "before_interior_ink_ratio": round(self.before_interior_ink_ratio, 6),
            "after_interior_ink_ratio": round(self.after_interior_ink_ratio, 6),
            "after_interior_unique_colors": self.after_interior_unique_colors,
            "before_roi_sha256": self.before_roi_sha256,
            "after_roi_sha256": self.after_roi_sha256,
        }


def _interior_ink_metrics(roi_frame: RgbFrame, channel_threshold: int) -> Tuple[float, int]:
    """Measure foreground ink ratio and distinct quantized colors inside the ROI interior.

    Insets by a small border margin so a static decorative border around an
    empty placeholder box does not masquerade as rendered text ink.
    """
    w, h, data = roi_frame.width, roi_frame.height, roi_frame.rgb
    inset_x = min(3, max(1, w // 24)) if w >= 8 else 0
    inset_y = min(3, max(1, h // 8)) if h >= 8 else 0
    x0, x1 = inset_x, w - inset_x
    y0, y1 = inset_y, h - inset_y
    if x1 <= x0 or y1 <= y0:
        x0, x1, y0, y1 = 0, w, 0, h

    bucket_counts: Counter = Counter()
    exact_colors = set()
    pixels: List[Tuple[int, int, int]] = []
    stride = w * 3
    for y in range(y0, y1):
        row_base = y * stride
        for x in range(x0, x1):
            idx = row_base + x * 3
            r, g, b = data[idx], data[idx + 1], data[idx + 2]
            pixels.append((r, g, b))
            bucket_counts[(r >> 4, g >> 4, b >> 4)] += 1
            if len(exact_colors) < 64:
                exact_colors.add((r, g, b))

    if not pixels:
        return 0.0, 0
    dom_bucket = bucket_counts.most_common(1)[0][0]
    bg_r = (dom_bucket[0] << 4) + 8
    bg_g = (dom_bucket[1] << 4) + 8
    bg_b = (dom_bucket[2] << 4) + 8

    ink_threshold = max(channel_threshold, 20)
    ink_count = 0
    for r, g, b in pixels:
        if max(abs(r - bg_r), abs(g - bg_g), abs(b - bg_b)) >= ink_threshold:
            ink_count += 1
    return ink_count / float(len(pixels)), len(exact_colors)


def compute_roi_diff(
    before: RgbFrame,
    after: RgbFrame,
    roi: RoiRect,
    *,
    channel_threshold: int = 12,
) -> RoiVisualDiff:
    """Compute exact pixel differences and interior ink metrics inside ``roi``."""
    if before.width != after.width or before.height != after.height:
        raise G11ProbeError("before and after frames must share identical dimensions")
    if not roi.is_within(before.width, before.height):
        raise G11ProbeError("textbox ROI exceeds frame bounds")
    crop_a = before.crop(roi)
    crop_b = after.crop(roi)
    a = crop_a.rgb
    b = crop_b.rgb
    total_pixels = roi.width * roi.height
    changed_pixels = 0
    abs_sum = 0
    max_diff = 0
    for idx in range(0, len(a), 3):
        dr = abs(a[idx] - b[idx])
        dg = abs(a[idx + 1] - b[idx + 1])
        db = abs(a[idx + 2] - b[idx + 2])
        abs_sum += dr + dg + db
        px_max = dr if dr >= dg and dr >= db else (dg if dg >= db else db)
        if px_max > max_diff:
            max_diff = px_max
        if px_max >= channel_threshold:
            changed_pixels += 1

    before_ink, _ = _interior_ink_metrics(crop_a, channel_threshold)
    after_ink, after_unique = _interior_ink_metrics(crop_b, channel_threshold)
    return RoiVisualDiff(
        changed_pixels=changed_pixels,
        total_pixels=total_pixels,
        changed_pixel_ratio=changed_pixels / float(total_pixels),
        mean_abs_diff=abs_sum / float(total_pixels * 3),
        max_abs_diff=max_diff,
        before_interior_ink_ratio=before_ink,
        after_interior_ink_ratio=after_ink,
        after_interior_unique_colors=after_unique,
        before_roi_sha256=crop_a.sha256(),
        after_roi_sha256=crop_b.sha256(),
    )


@dataclass(frozen=True)
class LogEvent:
    """Structured runtime/overlay or game-side text input log event."""

    ts_ms: int
    channel: str
    source: str
    event_type: str
    app_id: int
    pid: int
    text: Optional[str] = None
    preedit: str = ""
    submitted: Optional[bool] = None
    request_id: Optional[int] = None
    sink_kind: str = ""
    trigger: str = ""

    def to_dict(self) -> Dict[str, Any]:
        return {
            "ts_ms": self.ts_ms,
            "channel": self.channel,
            "source": self.source,
            "event_type": self.event_type,
            "app_id": self.app_id,
            "pid": self.pid,
            "text": self.text,
            "preedit": self.preedit,
            "submitted": self.submitted,
            "request_id": self.request_id,
            "sink_kind": self.sink_kind,
            "trigger": self.trigger,
        }

    @classmethod
    def from_obj(cls, obj: Any) -> "LogEvent":
        if isinstance(obj, cls):
            return obj
        if isinstance(obj, str):
            return parse_log_line(obj)
        if not isinstance(obj, Mapping):
            raise G11ProbeError("log event must be LogEvent, mapping, or structured line")
        ts_ms = obj.get("ts_ms")
        app_id = obj.get("app_id")
        pid = obj.get("pid")
        if not (_is_int(ts_ms) and ts_ms >= 0 and _is_int(app_id) and app_id >= 0 and _is_int(pid) and pid >= 0):
            raise G11ProbeError("log event ts_ms/app_id/pid must be non-negative integers")
        channel = obj.get("channel")
        source = obj.get("source")
        event_type = obj.get("event_type")
        if not (isinstance(channel, str) and isinstance(source, str) and isinstance(event_type, str)):
            raise G11ProbeError("log event channel/source/event_type must be strings")
        text = obj.get("text")
        if text is not None and not isinstance(text, str):
            raise G11ProbeError("log event text must be string or None")
        preedit = obj.get("preedit", "")
        if preedit is None:
            preedit = ""
        if not isinstance(preedit, str):
            raise G11ProbeError("log event preedit must be string")
        submitted = obj.get("submitted")
        if submitted is not None and type(submitted) is not bool:
            raise G11ProbeError("log event submitted must be bool or None")
        request_id = obj.get("request_id")
        if request_id is not None and not (_is_int(request_id) and request_id >= 0):
            raise G11ProbeError("log event request_id must be non-negative int or None")
        sink_kind = obj.get("sink_kind", "") or ""
        trigger = obj.get("trigger", "") or ""
        if not (isinstance(sink_kind, str) and isinstance(trigger, str)):
            raise G11ProbeError("log event sink_kind/trigger must be strings")
        return cls(
            ts_ms=ts_ms,
            channel=channel,
            source=source,
            event_type=event_type,
            app_id=app_id,
            pid=pid,
            text=text,
            preedit=preedit,
            submitted=submitted,
            request_id=request_id,
            sink_kind=sink_kind,
            trigger=trigger,
        )


def parse_log_line(line: str) -> LogEvent:
    """Parse a JSONL or ``key=value`` structured log line into a ``LogEvent``."""
    if not isinstance(line, str) or not line.strip():
        raise G11ProbeError("log line must be a non-empty string")
    stripped = line.strip()
    if stripped.startswith("{"):
        try:
            payload = json.loads(stripped)
        except ValueError as exc:
            raise G11ProbeError("invalid JSON log line") from exc
        return LogEvent.from_obj(payload)

    parsed: Dict[str, Any] = {}
    for match in _KV_PAIR_RE.finditer(stripped):
        key = match.group(1)
        raw_val = match.group(2)
        if raw_val.startswith('"') and raw_val.endswith('"'):
            try:
                val: Any = json.loads(raw_val)
            except ValueError:
                val = raw_val[1:-1]
        elif raw_val == "true":
            val = True
        elif raw_val == "false":
            val = False
        elif raw_val == "null":
            val = None
        elif re.fullmatch(r"\d+", raw_val):
            val = int(raw_val)
        else:
            val = raw_val
        parsed[key] = val
    if not parsed:
        raise G11ProbeError("unparseable structured log line")
    return LogEvent.from_obj(parsed)


def parse_structured_log_lines(lines: Sequence[str]) -> Tuple[LogEvent, ...]:
    """Parse a sequence of JSONL or ``key=value`` log lines."""
    if not isinstance(lines, (list, tuple)):
        raise G11ProbeError("lines must be a sequence of strings")
    return tuple(parse_log_line(line) for line in lines if isinstance(line, str) and line.strip())


@dataclass(frozen=True)
class ProbeContext:
    """Metadata and probe-time structural signals for the target in-game screen."""

    row: str
    app_id: int
    game_title: str
    pid: int
    session_id: str
    screen_name: str
    declared_kind: str = "unknown"
    textbox_roi: Optional[RoiRect] = None
    osk_overlay_roi: Optional[RoiRect] = None
    sink_kind: str = "none"
    owner_process: str = "game"
    editable: bool = False
    focus_active: bool = False
    caret_visible: bool = False
    is_placeholder_only: bool = False
    placeholder_text: str = ""
    request_id: Optional[int] = None
    evidence_mode: str = "sandbox_offline"

    def to_dict(self) -> Dict[str, Any]:
        return {
            "row": self.row,
            "app_id": self.app_id,
            "game_title": self.game_title,
            "pid": self.pid,
            "session_id": self.session_id,
            "screen_name": self.screen_name,
            "declared_kind": self.declared_kind,
            "textbox_roi": self.textbox_roi.to_dict() if self.textbox_roi is not None else None,
            "osk_overlay_roi": self.osk_overlay_roi.to_dict() if self.osk_overlay_roi is not None else None,
            "sink_kind": self.sink_kind,
            "owner_process": self.owner_process,
            "editable": self.editable,
            "focus_active": self.focus_active,
            "caret_visible": self.caret_visible,
            "is_placeholder_only": self.is_placeholder_only,
            "placeholder_text": self.placeholder_text,
            "request_id": self.request_id,
            "evidence_mode": self.evidence_mode,
        }

    @classmethod
    def from_obj(cls, obj: Any) -> "ProbeContext":
        if isinstance(obj, cls):
            return obj
        if not isinstance(obj, Mapping):
            raise G11ProbeError("context must be ProbeContext or mapping")
        tb_roi = RoiRect.from_obj(obj["textbox_roi"]) if obj.get("textbox_roi") is not None else None
        osk_roi = RoiRect.from_obj(obj["osk_overlay_roi"]) if obj.get("osk_overlay_roi") is not None else None
        req_id = obj.get("request_id")
        if req_id is not None and not (_is_int(req_id) and req_id > 0):
            raise G11ProbeError("request_id must be positive int or None")
        app_id = obj.get("app_id")
        pid = obj.get("pid")
        if not (_is_int(app_id) and app_id > 0 and _is_int(pid) and pid > 0):
            raise G11ProbeError("app_id and pid must be positive integers")
        for flag_name in ("editable", "focus_active", "caret_visible", "is_placeholder_only"):
            if flag_name in obj and type(obj[flag_name]) is not bool:
                raise G11ProbeError(f"{flag_name} must be bool")
        return cls(
            row=str(obj.get("row", "")),
            app_id=app_id,
            game_title=str(obj.get("game_title", "")),
            pid=pid,
            session_id=str(obj.get("session_id", "")),
            screen_name=str(obj.get("screen_name", "")),
            declared_kind=str(obj.get("declared_kind", "unknown")),
            textbox_roi=tb_roi,
            osk_overlay_roi=osk_roi,
            sink_kind=str(obj.get("sink_kind", "none")),
            owner_process=str(obj.get("owner_process", "game")),
            editable=bool(obj.get("editable", False)),
            focus_active=bool(obj.get("focus_active", False)),
            caret_visible=bool(obj.get("caret_visible", False)),
            is_placeholder_only=bool(obj.get("is_placeholder_only", False)),
            placeholder_text=str(obj.get("placeholder_text", "")),
            request_id=req_id,
            evidence_mode=str(obj.get("evidence_mode", "sandbox_offline")),
        )


@dataclass(frozen=True)
class CommitEvidence:
    """Dual visual + log evidence for a single text commit phase (EN or CJK)."""

    expected_text: str
    before_frame: RgbFrame
    after_frame: RgbFrame
    overlay_events: Tuple[LogEvent, ...]
    game_events: Tuple[LogEvent, ...]
    osk_opened: bool = True
    osk_closed_after_commit: bool = True
    observed_screen_text: Optional[str] = None

    def to_dict(self) -> Dict[str, Any]:
        return {
            "expected_text": self.expected_text,
            "before_frame": self.before_frame.to_dict(),
            "after_frame": self.after_frame.to_dict(),
            "overlay_events": [ev.to_dict() for ev in self.overlay_events],
            "game_events": [ev.to_dict() for ev in self.game_events],
            "osk_opened": self.osk_opened,
            "osk_closed_after_commit": self.osk_closed_after_commit,
            "observed_screen_text": self.observed_screen_text,
        }

    @classmethod
    def from_obj(cls, obj: Any) -> "CommitEvidence":
        if isinstance(obj, cls):
            return obj
        if not isinstance(obj, Mapping):
            raise G11ProbeError("commit evidence must be CommitEvidence or mapping")
        ov = obj.get("overlay_events", ())
        gm = obj.get("game_events", ())
        if not isinstance(ov, (list, tuple)) or not isinstance(gm, (list, tuple)):
            raise G11ProbeError("overlay_events and game_events must be sequences")
        osk_opened = obj.get("osk_opened", True)
        osk_closed = obj.get("osk_closed_after_commit", True)
        if type(osk_opened) is not bool or type(osk_closed) is not bool:
            raise G11ProbeError("osk_opened and osk_closed_after_commit must be bool")
        obs_text = obj.get("observed_screen_text")
        if obs_text is not None and not isinstance(obs_text, str):
            raise G11ProbeError("observed_screen_text must be str or None")
        return cls(
            expected_text=str(obj.get("expected_text", "")),
            before_frame=RgbFrame.from_obj(obj["before_frame"]),
            after_frame=RgbFrame.from_obj(obj["after_frame"]),
            overlay_events=tuple(LogEvent.from_obj(e) for e in ov),
            game_events=tuple(LogEvent.from_obj(e) for e in gm),
            osk_opened=osk_opened,
            osk_closed_after_commit=osk_closed,
            observed_screen_text=obs_text,
        )


@dataclass(frozen=True)
class CancelEvidence:
    """Dual visual + log evidence for ``B`` button cancel preserving original text."""

    original_text: str
    draft_text: str
    cancel_trigger: str
    before_frame: RgbFrame
    after_frame: RgbFrame
    overlay_events: Tuple[LogEvent, ...]
    game_events: Tuple[LogEvent, ...]
    osk_opened: bool = True
    osk_closed_after_cancel: bool = True
    during_edit_frame: Optional[RgbFrame] = None

    def to_dict(self) -> Dict[str, Any]:
        return {
            "original_text": self.original_text,
            "draft_text": self.draft_text,
            "cancel_trigger": self.cancel_trigger,
            "before_frame": self.before_frame.to_dict(),
            "after_frame": self.after_frame.to_dict(),
            "overlay_events": [ev.to_dict() for ev in self.overlay_events],
            "game_events": [ev.to_dict() for ev in self.game_events],
            "osk_opened": self.osk_opened,
            "osk_closed_after_cancel": self.osk_closed_after_cancel,
            "during_edit_frame": self.during_edit_frame.to_dict() if self.during_edit_frame is not None else None,
        }

    @classmethod
    def from_obj(cls, obj: Any) -> "CancelEvidence":
        if isinstance(obj, cls):
            return obj
        if not isinstance(obj, Mapping):
            raise G11ProbeError("cancel evidence must be CancelEvidence or mapping")
        ov = obj.get("overlay_events", ())
        gm = obj.get("game_events", ())
        if not isinstance(ov, (list, tuple)) or not isinstance(gm, (list, tuple)):
            raise G11ProbeError("cancel overlay_events and game_events must be sequences")
        osk_opened = obj.get("osk_opened", True)
        osk_closed = obj.get("osk_closed_after_cancel", True)
        if type(osk_opened) is not bool or type(osk_closed) is not bool:
            raise G11ProbeError("osk_opened and osk_closed_after_cancel must be bool")
        during = RgbFrame.from_obj(obj["during_edit_frame"]) if obj.get("during_edit_frame") is not None else None
        return cls(
            original_text=str(obj.get("original_text", "")),
            draft_text=str(obj.get("draft_text", "")),
            cancel_trigger=str(obj.get("cancel_trigger", "")),
            before_frame=RgbFrame.from_obj(obj["before_frame"]),
            after_frame=RgbFrame.from_obj(obj["after_frame"]),
            overlay_events=tuple(LogEvent.from_obj(e) for e in ov),
            game_events=tuple(LogEvent.from_obj(e) for e in gm),
            osk_opened=osk_opened,
            osk_closed_after_cancel=osk_closed,
            during_edit_frame=during,
        )


@dataclass(frozen=True)
class TextboxProbeBundle:
    """Complete G11.01 / G11.02 probe bundle combining classification, EN+CJK commit, and B-cancel."""

    context: ProbeContext
    en_commit: Optional[CommitEvidence] = None
    cjk_commit: Optional[CommitEvidence] = None
    b_cancel: Optional[CancelEvidence] = None
    probe_before_frame: Optional[RgbFrame] = None
    probe_after_focus_frame: Optional[RgbFrame] = None

    def to_dict(self) -> Dict[str, Any]:
        return {
            "context": self.context.to_dict(),
            "en_commit": self.en_commit.to_dict() if self.en_commit is not None else None,
            "cjk_commit": self.cjk_commit.to_dict() if self.cjk_commit is not None else None,
            "b_cancel": self.b_cancel.to_dict() if self.b_cancel is not None else None,
            "probe_before_frame": self.probe_before_frame.to_dict() if self.probe_before_frame is not None else None,
            "probe_after_focus_frame": (
                self.probe_after_focus_frame.to_dict() if self.probe_after_focus_frame is not None else None
            ),
        }

    @classmethod
    def from_obj(cls, obj: Any) -> "TextboxProbeBundle":
        if isinstance(obj, cls):
            return obj
        if not isinstance(obj, Mapping):
            raise G11ProbeError("probe bundle must be TextboxProbeBundle or mapping")
        if "context" not in obj:
            raise G11ProbeError("probe bundle missing context")
        return cls(
            context=ProbeContext.from_obj(obj["context"]),
            en_commit=CommitEvidence.from_obj(obj["en_commit"]) if obj.get("en_commit") is not None else None,
            cjk_commit=CommitEvidence.from_obj(obj["cjk_commit"]) if obj.get("cjk_commit") is not None else None,
            b_cancel=CancelEvidence.from_obj(obj["b_cancel"]) if obj.get("b_cancel") is not None else None,
            probe_before_frame=(
                RgbFrame.from_obj(obj["probe_before_frame"]) if obj.get("probe_before_frame") is not None else None
            ),
            probe_after_focus_frame=(
                RgbFrame.from_obj(obj["probe_after_focus_frame"])
                if obj.get("probe_after_focus_frame") is not None
                else None
            ),
        )


@dataclass(frozen=True)
class ClassificationResult:
    """Automatic classification verdict distinguishing genuine textboxes from non-input screens."""

    classification: str
    is_genuine_textbox: bool
    row_compatible: bool
    diagnostic_codes: Tuple[str, ...]
    details: Dict[str, Any]

    def to_dict(self) -> Dict[str, Any]:
        return {
            "classification": self.classification,
            "is_genuine_textbox": self.is_genuine_textbox,
            "row_compatible": self.row_compatible,
            "diagnostic_codes": list(self.diagnostic_codes),
            "details": self.details,
        }


@dataclass(frozen=True)
class ProbeVerdict:
    """Final fail-closed JSON-serializable verdict for G11.01 / G11.02."""

    row: str
    evidence_mode: str
    device_qa: str
    passed: bool
    verdict: str
    classification: str
    is_genuine_textbox: bool
    diagnostic_codes: Tuple[str, ...]
    diagnostic_messages: Tuple[str, ...]
    checks: Dict[str, Any]
    game: Dict[str, Any]
    schema: str = SCHEMA_NAME
    schema_version: int = SCHEMA_VERSION
    source: str = SOURCE

    def to_dict(self) -> Dict[str, Any]:
        return {
            "schema": self.schema,
            "schema_version": self.schema_version,
            "source": self.source,
            "row": self.row,
            "evidence_mode": self.evidence_mode,
            "device_qa": self.device_qa,
            "passed": self.passed,
            "verdict": self.verdict,
            "classification": self.classification,
            "is_genuine_textbox": self.is_genuine_textbox,
            "diagnostic_codes": list(self.diagnostic_codes),
            "diagnostic_messages": list(self.diagnostic_messages),
            "checks": self.checks,
            "game": self.game,
        }


# ---------------------------------------------------------------------------
# CJK & Mojibake integrity detector
# ---------------------------------------------------------------------------


def _redecode_signatures(text: str) -> Tuple[str, ...]:
    """Produce known mojibake renderings when UTF-8 bytes are decoded under wrong codepages."""
    raw = text.encode("utf-8")
    sigs: List[str] = []
    for enc in ("latin-1", "cp1252", "gbk", "gb18030"):
        try:
            corrupted = raw.decode(enc, errors="replace")
        except LookupError:
            continue
        if corrupted != text:
            sigs.append(corrupted)
    return tuple(sigs)


def detect_cjk_integrity(expected: str, observed: Optional[str]) -> Tuple[str, ...]:
    """Detect CJK mojibake, tofu/replacement chars, and dropped CJK ideographs."""
    codes: List[str] = []
    if not contains_cjk(expected):
        codes.append("cjk_text_missing_ideographs")
        return _dedupe_codes(codes)
    if observed is None:
        codes.append("cjk_characters_dropped")
        return _dedupe_codes(codes)
    if observed == expected:
        return ()

    has_mojibake = False
    if "\ufffd" in observed:
        has_mojibake = True
    if any(0x80 <= ord(ch) <= 0x9F for ch in observed):
        has_mojibake = True
    for tofu in ("?", "\u25a1", "\u25af", "\uff1f"):
        if tofu in observed and tofu not in expected:
            has_mojibake = True
    if observed in _redecode_signatures(expected):
        has_mojibake = True
    else:
        for sig in _redecode_signatures(expected):
            if len(sig) >= 3 and sig in observed:
                has_mojibake = True
                break
    # Catch Latin-1/CP1252 multi-byte mojibake patterns even when partially truncated.
    if not has_mojibake and any(ch in _CP1252_MOJIBAKE_LEAD_CHARS for ch in observed):
        if any(ch in _CP1252_MOJIBAKE_TRAIL_CHARS for ch in observed):
            has_mojibake = True

    if has_mojibake:
        codes.append("cjk_mojibake_detected")

    exp_cjk = extract_cjk_chars(expected)
    obs_cjk = extract_cjk_chars(observed)
    if len(obs_cjk) < len(exp_cjk) and not has_mojibake:
        codes.append("cjk_characters_dropped")
    elif not has_mojibake and observed != expected:
        codes.append("game_received_text_mismatch")

    return _dedupe_codes(codes)


# ---------------------------------------------------------------------------
# Automatic textbox probe & classification
# ---------------------------------------------------------------------------


def _is_stone_story_game(context: ProbeContext) -> bool:
    return context.app_id == STONE_STORY_APP_ID or "stone story" in context.game_title.casefold()


def _infer_non_input_kind(context: ProbeContext) -> Optional[str]:
    declared = context.declared_kind.strip().lower()
    screen = context.screen_name.strip()
    if context.is_placeholder_only or declared == "empty_placeholder" or _PLACEHOLDER_SCREEN_RE.search(screen):
        return "empty_placeholder"
    if declared in ("title_screen", "menu_list") or _TITLE_SCREEN_RE.search(screen):
        return "title_screen"
    if declared in ("static_splash", "cutscene") or _SPLASH_SCREEN_RE.search(screen):
        return "static_splash"
    return None


def _infer_genuine_kind(context: ProbeContext) -> str:
    declared = context.declared_kind.strip().lower()
    if declared in GENUINE_TEXTBOX_KINDS:
        return declared
    screen = context.screen_name.strip()
    if _SAVE_SLOT_RE.search(screen):
        return "save_slot_name"
    if _CHAT_BOX_RE.search(screen):
        return "chat_box"
    if _NAMING_BOX_RE.search(screen):
        return "naming_box"
    return "unknown"


def classify_ingame_textbox(
    context: ProbeContext,
    *,
    probe_before_frame: Optional[RgbFrame] = None,
    probe_after_focus_frame: Optional[RgbFrame] = None,
) -> ClassificationResult:
    """Automatically classify whether the probed screen has a genuine in-game textbox.

    Explicitly rejects title screens (including ``Stone Story RPG``), static
    splashes, empty/uneditable placeholder boxes, non-game UI owners, manual
    OSK summons lacking a game textbox sink, and OSK-overlapping ROIs.
    """
    codes: List[str] = []
    details: Dict[str, Any] = {
        "row": context.row,
        "screen_name": context.screen_name,
        "declared_kind": context.declared_kind,
        "sink_kind": context.sink_kind,
        "owner_process": context.owner_process,
        "editable": context.editable,
        "focus_active": context.focus_active,
        "caret_visible": context.caret_visible,
        "is_placeholder_only": context.is_placeholder_only,
    }

    if context.row not in SUPPORTED_ROWS:
        codes.append("invalid_probe_payload")

    if context.owner_process.strip().lower() != "game":
        codes.append("not_game_owned_textbox")
        codes.append("no_ingame_textbox")

    non_input_kind = _infer_non_input_kind(context)
    if non_input_kind == "empty_placeholder":
        codes.append("empty_placeholder_rejected")
        codes.append("no_ingame_textbox")
    elif non_input_kind in ("title_screen", "static_splash"):
        codes.append("non_input_screen_rejected")
        codes.append("no_ingame_textbox")

    sink_norm = context.sink_kind.strip().lower()
    has_game_sink = sink_norm in GAME_SINK_KINDS
    details["has_game_sink"] = has_game_sink
    if not has_game_sink:
        if sink_norm in ("manual_guide_x_only", "overlay_only", "osk_only", "ime_only"):
            codes.append("manual_osk_without_textbox_sink")
        codes.append("no_ingame_textbox")

    if not (context.editable and context.focus_active):
        if context.placeholder_text and not context.editable:
            codes.append("empty_placeholder_rejected")
        codes.append("textbox_not_focused_or_editable")
        codes.append("no_ingame_textbox")

    # Explicit C3-W91 regression defense for Stone Story RPG title screen / non-textbox states.
    if _is_stone_story_game(context) and (
        non_input_kind is not None or not has_game_sink or not context.editable
    ):
        codes.append("stone_story_title_screen_false_positive_blocked")
        codes.append("no_ingame_textbox")
        details["stone_story_false_positive_guard_triggered"] = True

    if context.textbox_roi is None or not context.textbox_roi.is_valid_geometry():
        codes.append("invalid_textbox_roi")
    else:
        details["textbox_roi"] = context.textbox_roi.to_dict()
        if context.osk_overlay_roi is not None:
            overlap = context.textbox_roi.overlap_ratio(context.osk_overlay_roi)
            details["osk_overlap_ratio"] = round(overlap, 4)
            if overlap > MAX_OSK_OVERLAP_RATIO:
                codes.append("roi_overlaps_osk_overlay")

    if (
        probe_before_frame is not None
        and probe_after_focus_frame is not None
        and context.textbox_roi is not None
        and context.textbox_roi.is_within(probe_before_frame.width, probe_before_frame.height)
        and context.textbox_roi.is_within(probe_after_focus_frame.width, probe_after_focus_frame.height)
    ):
        focus_diff = compute_roi_diff(probe_before_frame, probe_after_focus_frame, context.textbox_roi)
        details["focus_probe_diff"] = focus_diff.to_dict()

    if non_input_kind is not None:
        classification = non_input_kind
    elif not has_game_sink or not (context.editable and context.focus_active):
        classification = "empty_placeholder" if context.placeholder_text else "unknown"
    else:
        classification = _infer_genuine_kind(context)
        if classification not in GENUINE_TEXTBOX_KINDS:
            codes.append("no_ingame_textbox")

    allowed = ROW_ALLOWED_TEXTBOX_KINDS.get(context.row, frozenset())
    row_compatible = classification in allowed
    if classification in GENUINE_TEXTBOX_KINDS and not row_compatible:
        codes.append("row_textbox_kind_mismatch")

    deduped = _dedupe_codes(codes)
    is_genuine = classification in GENUINE_TEXTBOX_KINDS and len(deduped) == 0
    return ClassificationResult(
        classification=classification,
        is_genuine_textbox=is_genuine,
        row_compatible=row_compatible,
        diagnostic_codes=deduped,
        details=details,
    )


# ---------------------------------------------------------------------------
# Dual-evidence commit verifier (EN + CJK)
# ---------------------------------------------------------------------------


def evaluate_commit_phase(
    phase_name: str,
    commit: CommitEvidence,
    context: ProbeContext,
    *,
    require_cjk: bool,
) -> Dict[str, Any]:
    """Verify a single text commit phase (EN or CJK) with strict dual evidence."""
    codes: List[str] = []
    expected = commit.expected_text

    # 1. Expected text sample validation.
    if require_cjk:
        if not contains_cjk(expected) or _has_control_chars(expected):
            codes.append("cjk_text_missing_ideographs")
    else:
        if not _is_ascii_en_sample(expected):
            codes.append("en_text_invalid_or_mismatch")

    # 2. Pixel / ROI visual evidence.
    visual_ok = False
    visual_diff_dict: Optional[Dict[str, Any]] = None
    if context.textbox_roi is None or not context.textbox_roi.is_within(
        commit.before_frame.width, commit.before_frame.height
    ) or not context.textbox_roi.is_within(
        commit.after_frame.width, commit.after_frame.height
    ):
        codes.append("invalid_textbox_roi")
    else:
        diff = compute_roi_diff(commit.before_frame, commit.after_frame, context.textbox_roi)
        visual_diff_dict = diff.to_dict()
        pixel_changed_ok = (
            diff.changed_pixels >= MIN_CHANGED_PIXELS
            and diff.changed_pixel_ratio >= MIN_CHANGED_RATIO
            and diff.mean_abs_diff >= MIN_MEAN_ABS_DIFF
        )
        if not pixel_changed_ok:
            codes.append("pixel_roi_unchanged")
        ink_ok = (
            diff.after_interior_ink_ratio >= MIN_AFTER_INK_RATIO
            and diff.after_interior_ink_ratio <= MAX_AFTER_INK_RATIO
            and diff.after_interior_unique_colors >= 2
        )
        if not ink_ok:
            codes.append("pixel_roi_blank_after_commit")
        visual_ok = pixel_changed_ok and ink_ok

    if commit.observed_screen_text is not None:
        if require_cjk:
            codes.extend(detect_cjk_integrity(expected, commit.observed_screen_text))
        elif commit.observed_screen_text != expected:
            codes.append("en_text_invalid_or_mismatch")

    # 3. Runtime / overlay / IME commit log evidence.
    overlay_ok = False
    if not (commit.osk_opened and commit.osk_closed_after_commit):
        codes.append("missing_overlay_commit_log")

    overlay_commits = [
        ev for ev in commit.overlay_events
        if ev.channel == "overlay" and ev.event_type in OVERLAY_COMMIT_EVENT_TYPES
    ]
    matched_overlay: Optional[LogEvent] = None
    if not overlay_commits:
        codes.append("missing_overlay_commit_log")
    else:
        matched_overlay = overlay_commits[-1]
        if any(ev.preedit for ev in overlay_commits) or (
            commit.overlay_events and commit.overlay_events[-1].preedit
        ):
            codes.append("ime_preedit_stuck")
        if matched_overlay.app_id != context.app_id or matched_overlay.pid != context.pid:
            codes.append("receipt_process_mismatch")
        if (
            context.sink_kind in STEAMWORKS_SINK_KINDS
            and context.request_id is not None
            and matched_overlay.request_id not in (None, context.request_id)
        ):
            codes.append("receipt_request_id_mismatch")
        if require_cjk:
            ov_cjk_codes = detect_cjk_integrity(expected, matched_overlay.text)
            codes.extend(ov_cjk_codes)
            overlay_text_ok = not ov_cjk_codes and matched_overlay.text == expected
        else:
            overlay_text_ok = matched_overlay.text == expected
            if not overlay_text_ok:
                codes.append("en_text_invalid_or_mismatch")
        overlay_ok = (
            commit.osk_opened
            and commit.osk_closed_after_commit
            and overlay_text_ok
            and not any(c in codes for c in ("ime_preedit_stuck", "receipt_process_mismatch", "receipt_request_id_mismatch"))
        )

    # 4. Game-side input sink / buffer / log receipt evidence (anti-overlay-only).
    game_receipt_ok = False
    genuine_game_receipts = [
        ev for ev in commit.game_events
        if (
            ev.channel == "game"
            and ev.source in GAME_RECEIPT_SOURCES
            and ev.source not in OVERLAY_ONLY_SOURCES
            and ev.event_type in GAME_COMMIT_EVENT_TYPES
        )
    ]
    matched_game: Optional[LogEvent] = None
    if not genuine_game_receipts:
        codes.append("missing_game_side_receipt")
        codes.append("overlay_only_commit_rejected")
    else:
        matched_game = genuine_game_receipts[-1]
        proc_ok = matched_game.app_id == context.app_id and matched_game.pid == context.pid
        if not proc_ok:
            codes.append("receipt_process_mismatch")

        req_ok = True
        if context.sink_kind in STEAMWORKS_SINK_KINDS and context.request_id is not None:
            req_ok = matched_game.request_id == context.request_id
            if not req_ok:
                codes.append("receipt_request_id_mismatch")

        ts_ok = True
        if matched_overlay is not None:
            delta_ms = matched_game.ts_ms - matched_overlay.ts_ms
            if delta_ms < 0 or delta_ms > MAX_RECEIPT_CORRELATION_MS:
                ts_ok = False
                codes.append("receipt_timestamp_out_of_order")

        if require_cjk:
            gm_cjk_codes = detect_cjk_integrity(expected, matched_game.text)
            codes.extend(gm_cjk_codes)
            text_ok = not gm_cjk_codes and matched_game.text == expected
            if not text_ok and not gm_cjk_codes:
                codes.append("game_received_text_mismatch")
        else:
            text_ok = matched_game.text == expected
            if not text_ok:
                codes.append("game_received_text_mismatch")
                codes.append("en_text_invalid_or_mismatch")

        game_receipt_ok = proc_ok and req_ok and ts_ok and text_ok

    deduped = _dedupe_codes(codes)
    passed = visual_ok and overlay_ok and game_receipt_ok and len(deduped) == 0
    return {
        "phase": phase_name,
        "passed": passed,
        "require_cjk": require_cjk,
        "expected_text": expected,
        "visual_ok": visual_ok,
        "overlay_log_ok": overlay_ok,
        "game_receipt_ok": game_receipt_ok,
        "visual_diff": visual_diff_dict,
        "overlay_committed_text": matched_overlay.text if matched_overlay is not None else None,
        "game_received_text": matched_game.text if matched_game is not None else None,
        "game_receipt_source": matched_game.source if matched_game is not None else None,
        "diagnostic_codes": list(deduped),
    }


# ---------------------------------------------------------------------------
# B-button cancel preservation verifier
# ---------------------------------------------------------------------------


def evaluate_b_cancel(cancel: CancelEvidence, context: ProbeContext) -> Dict[str, Any]:
    """Verify ``B`` button cancel closes OSK and preserves original text verbatim."""
    codes: List[str] = []

    if not cancel.original_text or cancel.draft_text == cancel.original_text:
        codes.append("b_cancel_vacuous_edit")
    if cancel.cancel_trigger not in VALID_CANCEL_TRIGGERS:
        codes.append("b_cancel_wrong_trigger")
    if not (cancel.osk_opened and cancel.osk_closed_after_cancel):
        codes.append("b_cancel_osk_not_closed")

    # 1. Visual ROI preservation check.
    visual_ok = False
    visual_diff_dict: Optional[Dict[str, Any]] = None
    during_diff_dict: Optional[Dict[str, Any]] = None
    if context.textbox_roi is None or not context.textbox_roi.is_within(
        cancel.before_frame.width, cancel.before_frame.height
    ) or not context.textbox_roi.is_within(
        cancel.after_frame.width, cancel.after_frame.height
    ):
        codes.append("invalid_textbox_roi")
    else:
        diff = compute_roi_diff(cancel.before_frame, cancel.after_frame, context.textbox_roi)
        visual_diff_dict = diff.to_dict()
        preserved_pixels = (
            diff.changed_pixel_ratio <= MAX_CANCEL_CHANGED_RATIO
            and diff.mean_abs_diff <= MAX_CANCEL_MEAN_DIFF
            and diff.before_interior_ink_ratio >= MIN_AFTER_INK_RATIO
            and diff.after_interior_ink_ratio >= MIN_AFTER_INK_RATIO
        )
        if not preserved_pixels:
            codes.append("pixel_cancel_not_preserved")
        visual_ok = preserved_pixels
        if cancel.during_edit_frame is not None and context.textbox_roi.is_within(
            cancel.during_edit_frame.width, cancel.during_edit_frame.height
        ):
            during_diff_dict = compute_roi_diff(
                cancel.during_edit_frame, cancel.after_frame, context.textbox_roi
            ).to_dict()

    # 2. Overlay cancel log check (must not emit stale submit).
    stale_overlay = any(
        ev.channel == "overlay" and (ev.submitted is True or ev.event_type in OVERLAY_COMMIT_EVENT_TYPES)
        for ev in cancel.overlay_events
    )
    if stale_overlay:
        codes.append("b_cancel_stale_commit_detected")

    overlay_cancels = [
        ev for ev in cancel.overlay_events
        if ev.channel == "overlay"
        and ev.event_type in OVERLAY_CANCEL_EVENT_TYPES
        and ev.submitted is False
    ]
    matched_cancel = overlay_cancels[-1] if overlay_cancels else None
    if matched_cancel is None:
        codes.append("missing_overlay_commit_log")
    elif matched_cancel.app_id != context.app_id or matched_cancel.pid != context.pid:
        codes.append("receipt_process_mismatch")

    # 3. Game-side readback check (verbatim original text, zero stale commit).
    stale_game = any(
        ev.channel == "game" and ev.submitted is True
        for ev in cancel.game_events
    )
    if stale_game:
        codes.append("b_cancel_stale_commit_detected")

    game_readbacks = [
        ev for ev in cancel.game_events
        if (
            ev.channel == "game"
            and ev.source in GAME_RECEIPT_SOURCES
            and ev.source not in OVERLAY_ONLY_SOURCES
            and ev.event_type in GAME_CANCEL_READBACK_EVENT_TYPES
        )
    ]
    matched_readback = game_readbacks[-1] if game_readbacks else None
    readback_ok = False
    if matched_readback is None:
        codes.append("b_cancel_missing_game_readback")
    else:
        proc_ok = matched_readback.app_id == context.app_id and matched_readback.pid == context.pid
        if not proc_ok:
            codes.append("receipt_process_mismatch")
        ts_ok = True
        if matched_cancel is not None:
            delta_ms = matched_readback.ts_ms - matched_cancel.ts_ms
            if delta_ms < 0 or delta_ms > MAX_RECEIPT_CORRELATION_MS:
                ts_ok = False
                codes.append("receipt_timestamp_out_of_order")
        observed_after = matched_readback.text
        if observed_after == "" and cancel.original_text != "":
            codes.append("b_cancel_original_text_wiped")
            text_ok = False
        elif observed_after != cancel.original_text:
            codes.append("b_cancel_original_text_mutated")
            text_ok = False
        else:
            text_ok = True
        readback_ok = proc_ok and ts_ok and text_ok

    deduped = _dedupe_codes(codes)
    passed = visual_ok and readback_ok and matched_cancel is not None and not stale_overlay and not stale_game and len(deduped) == 0
    return {
        "phase": "b_cancel",
        "passed": passed,
        "original_text": cancel.original_text,
        "draft_text": cancel.draft_text,
        "cancel_trigger": cancel.cancel_trigger,
        "visual_ok": visual_ok,
        "game_readback_ok": readback_ok,
        "observed_text_after_cancel": matched_readback.text if matched_readback is not None else None,
        "visual_diff": visual_diff_dict,
        "during_vs_after_diff": during_diff_dict,
        "diagnostic_codes": list(deduped),
    }


# ---------------------------------------------------------------------------
# Full G11.01/.02 dual-evidence probe evaluator
# ---------------------------------------------------------------------------


def evaluate_probe(
    bundle: Union[TextboxProbeBundle, Mapping[str, Any]],
    *,
    evidence_mode: Optional[str] = None,
) -> ProbeVerdict:
    """Evaluate a complete G11.01/.02 textbox probe bundle fail-closed."""
    try:
        parsed = TextboxProbeBundle.from_obj(bundle)
    except (G11ProbeError, KeyError, TypeError, ValueError) as exc:
        mode = evidence_mode if evidence_mode in EVIDENCE_MODES else "sandbox_offline"
        return ProbeVerdict(
            row="unknown",
            evidence_mode=mode,
            device_qa="observed" if mode == "real_ui_observed" else "not_run",
            passed=False,
            verdict="fail",
            classification="unknown",
            is_genuine_textbox=False,
            diagnostic_codes=("invalid_probe_payload",),
            diagnostic_messages=(f"{DIAGNOSTIC_DESCRIPTIONS['invalid_probe_payload']} ({exc})",),
            checks={"parse_error": str(exc)},
            game={},
        )

    ctx = parsed.context
    mode = evidence_mode if evidence_mode is not None else ctx.evidence_mode
    codes: List[str] = []
    if mode not in EVIDENCE_MODES:
        codes.append("invalid_probe_payload")
        mode = "sandbox_offline"
    device_qa = "observed" if mode == "real_ui_observed" else "not_run"

    # Gate 1: Automatic textbox probe & classification.
    cls_result = classify_ingame_textbox(
        ctx,
        probe_before_frame=parsed.probe_before_frame,
        probe_after_focus_frame=parsed.probe_after_focus_frame,
    )
    codes.extend(cls_result.diagnostic_codes)

    # Gate 2: English/ASCII dual-evidence commit.
    if parsed.en_commit is None:
        en_report: Dict[str, Any] = {
            "phase": "en_commit",
            "passed": False,
            "visual_ok": False,
            "overlay_log_ok": False,
            "game_receipt_ok": False,
            "diagnostic_codes": ["missing_en_commit_evidence"],
        }
        codes.append("missing_en_commit_evidence")
    else:
        en_report = evaluate_commit_phase("en_commit", parsed.en_commit, ctx, require_cjk=False)
        codes.extend(en_report["diagnostic_codes"])

    # Gate 3: Chinese/CJK dual-evidence commit.
    if parsed.cjk_commit is None:
        cjk_report: Dict[str, Any] = {
            "phase": "cjk_commit",
            "passed": False,
            "visual_ok": False,
            "overlay_log_ok": False,
            "game_receipt_ok": False,
            "diagnostic_codes": ["missing_cjk_commit_evidence"],
        }
        codes.append("missing_cjk_commit_evidence")
    else:
        cjk_report = evaluate_commit_phase("cjk_commit", parsed.cjk_commit, ctx, require_cjk=True)
        codes.extend(cjk_report["diagnostic_codes"])

    # Cross-phase anti-reuse check: EN post-commit ROI and CJK post-commit ROI must differ.
    en_vs_cjk_distinct = False
    if (
        parsed.en_commit is not None
        and parsed.cjk_commit is not None
        and ctx.textbox_roi is not None
        and parsed.en_commit.after_frame.width == parsed.cjk_commit.after_frame.width
        and parsed.en_commit.after_frame.height == parsed.cjk_commit.after_frame.height
        and ctx.textbox_roi.is_within(parsed.en_commit.after_frame.width, parsed.en_commit.after_frame.height)
    ):
        cross_diff = compute_roi_diff(
            parsed.en_commit.after_frame,
            parsed.cjk_commit.after_frame,
            ctx.textbox_roi,
        )
        en_vs_cjk_distinct = (
            cross_diff.changed_pixels >= MIN_CHANGED_PIXELS
            and cross_diff.changed_pixel_ratio >= MIN_CHANGED_RATIO
        )
        if not en_vs_cjk_distinct:
            codes.append("pixel_cjk_identical_to_en_frame")

    # Gate 4: B-button cancel original-text preservation.
    if parsed.b_cancel is None:
        cancel_report: Dict[str, Any] = {
            "phase": "b_cancel",
            "passed": False,
            "visual_ok": False,
            "game_readback_ok": False,
            "diagnostic_codes": ["missing_b_cancel_evidence"],
        }
        codes.append("missing_b_cancel_evidence")
    else:
        cancel_report = evaluate_b_cancel(parsed.b_cancel, ctx)
        codes.extend(cancel_report["diagnostic_codes"])

    deduped = _dedupe_codes(codes)
    messages = tuple(DIAGNOSTIC_DESCRIPTIONS.get(c, c) for c in deduped)
    passed = (
        cls_result.is_genuine_textbox
        and bool(en_report["passed"])
        and bool(cjk_report["passed"])
        and en_vs_cjk_distinct
        and bool(cancel_report["passed"])
        and len(deduped) == 0
    )

    return ProbeVerdict(
        row=ctx.row,
        evidence_mode=mode,
        device_qa=device_qa,
        passed=passed,
        verdict="pass" if passed else "fail",
        classification=cls_result.classification,
        is_genuine_textbox=cls_result.is_genuine_textbox,
        diagnostic_codes=deduped,
        diagnostic_messages=messages,
        checks={
            "textbox_classification": cls_result.to_dict(),
            "en_commit": en_report,
            "cjk_commit": cjk_report,
            "b_cancel": cancel_report,
            "dual_evidence_summary": {
                "classification_passed": cls_result.is_genuine_textbox,
                "en_visual_passed": bool(en_report.get("visual_ok")),
                "en_game_receipt_passed": bool(en_report.get("game_receipt_ok")),
                "cjk_visual_passed": bool(cjk_report.get("visual_ok")),
                "cjk_game_receipt_passed": bool(cjk_report.get("game_receipt_ok")),
                "en_vs_cjk_visual_distinct": en_vs_cjk_distinct,
                "b_cancel_visual_passed": bool(cancel_report.get("visual_ok")),
                "b_cancel_game_readback_passed": bool(cancel_report.get("game_readback_ok")),
            },
        },
        game={
            "app_id": ctx.app_id,
            "game_title": ctx.game_title,
            "pid": ctx.pid,
            "screen_name": ctx.screen_name,
            "session_id": ctx.session_id,
        },
    )


# ---------------------------------------------------------------------------
# Pure-stdlib deterministic pixel canvas renderer (for offline fixtures/tests)
# ---------------------------------------------------------------------------


_ASCII_5X7: Dict[str, Tuple[int, ...]] = {
    " ": (0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00),
    "0": (0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E),
    "1": (0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E),
    "2": (0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F),
    "3": (0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E),
    "4": (0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02),
    "5": (0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E),
    "6": (0x0E, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x0E),
    "7": (0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08),
    "8": (0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E),
    "9": (0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C),
    "A": (0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11),
    "B": (0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E),
    "C": (0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E),
    "D": (0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C),
    "E": (0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F),
    "F": (0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10),
    "G": (0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F),
    "H": (0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11),
    "I": (0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E),
    "J": (0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C),
    "K": (0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11),
    "L": (0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F),
    "M": (0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11),
    "N": (0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11),
    "O": (0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E),
    "P": (0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10),
    "Q": (0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D),
    "R": (0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11),
    "S": (0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E),
    "T": (0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04),
    "U": (0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E),
    "V": (0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04),
    "W": (0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11),
    "X": (0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11),
    "Y": (0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04),
    "Z": (0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F),
    "_": (0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F),
    "-": (0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00),
    "!": (0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04),
    "?": (0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04),
    ":": (0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00),
    ".": (0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x04),
}


def _glyph_rows(ch: str) -> Tuple[int, Tuple[int, ...]]:
    """Return ``(bit_width, rows)`` bitmap for ASCII or deterministic Unicode/CJK glyph."""
    upper = ch.upper()
    if upper in _ASCII_5X7:
        return 5, _ASCII_5X7[upper]
    digest = hashlib.sha256(f"glyph:{ord(ch):x}".encode("ascii")).digest()
    # 7x7 dense stroke pattern for CJK/Unicode ideographs so every distinct character
    # produces a unique, deterministic rendered pixel signature inside the ROI.
    rows: List[int] = []
    for row_idx in range(7):
        bits = (digest[row_idx] & 0x7F) | (0x41 if row_idx in (0, 3, 6) else 0x08)
        rows.append(bits)
    return 7, tuple(rows)


def _fill_rect(
    buf: bytearray,
    frame_w: int,
    frame_h: int,
    x: int,
    y: int,
    w: int,
    h: int,
    rgb: Tuple[int, int, int],
) -> None:
    x0 = max(0, x)
    y0 = max(0, y)
    x1 = min(frame_w, x + w)
    y1 = min(frame_h, y + h)
    span = x1 - x0
    if span <= 0 or y1 <= y0:
        return
    row_fill = bytes(rgb) * span
    row_bytes = span * 3
    stride = frame_w * 3
    x_offset = x0 * 3
    for py in range(y0, y1):
        start = py * stride + x_offset
        buf[start:start + row_bytes] = row_fill


def _draw_text(
    buf: bytearray,
    frame_w: int,
    frame_h: int,
    x: int,
    y: int,
    max_x: int,
    text: str,
    rgb: Tuple[int, int, int],
    scale: int = 2,
) -> int:
    cursor_x = x
    for ch in text:
        bit_w, rows = _glyph_rows(ch)
        adv = (bit_w + 1) * scale
        if cursor_x + bit_w * scale > max_x:
            break
        for r_idx, row_bits in enumerate(rows):
            for c_idx in range(bit_w):
                if row_bits & (1 << (bit_w - 1 - c_idx)):
                    _fill_rect(
                        buf,
                        frame_w,
                        frame_h,
                        cursor_x + c_idx * scale,
                        y + r_idx * scale,
                        scale,
                        scale,
                        rgb,
                    )
        cursor_x += adv
    return cursor_x


def render_textbox_frame(
    width: int = 320,
    height: int = 180,
    *,
    roi: RoiRect = RoiRect(40, 56, 240, 36),
    text: str = "",
    placeholder_text: str = "",
    caret: bool = False,
    bg_rgb: Tuple[int, int, int] = (18, 22, 30),
    box_bg_rgb: Tuple[int, int, int] = (32, 38, 52),
    border_rgb: Tuple[int, int, int] = (92, 148, 224),
    text_rgb: Tuple[int, int, int] = (242, 246, 250),
    placeholder_rgb: Tuple[int, int, int] = (108, 116, 130),
    osk_roi: Optional[RoiRect] = None,
) -> RgbFrame:
    """Render a deterministic synthetic RGB frame containing a game textbox ROI."""
    buf = bytearray(width * height * 3)
    _fill_rect(buf, width, height, 0, 0, width, height, bg_rgb)

    # Box border + interior fill.
    _fill_rect(buf, width, height, roi.x, roi.y, roi.width, roi.height, border_rgb)
    _fill_rect(buf, width, height, roi.x + 2, roi.y + 2, roi.width - 4, roi.height - 4, box_bg_rgb)

    display_text = text if text else placeholder_text
    display_rgb = text_rgb if text else placeholder_rgb
    scale = 2 if roi.height >= 24 else 1
    text_y = roi.y + max(4, (roi.height - 7 * scale) // 2)
    end_x = _draw_text(
        buf,
        width,
        height,
        roi.x + 8,
        text_y,
        roi.x + roi.width - 10,
        display_text,
        display_rgb,
        scale=scale,
    )
    if caret and end_x + 3 < roi.x + roi.width - 4:
        _fill_rect(buf, width, height, end_x + 2, text_y, 2, 7 * scale, (110, 210, 255))

    if osk_roi is not None:
        _fill_rect(buf, width, height, osk_roi.x, osk_roi.y, osk_roi.width, osk_roi.height, (26, 30, 38))
        _fill_rect(buf, width, height, osk_roi.x, osk_roi.y, osk_roi.width, 2, (74, 120, 190))

    return RgbFrame(width=width, height=height, rgb=bytes(buf))


def render_title_screen_frame(
    width: int = 320,
    height: int = 180,
    *,
    title: str = STONE_STORY_TITLE,
    frame_tick: int = 0,
    bg_rgb: Tuple[int, int, int] = (10, 10, 14),
    banner_rgb: Tuple[int, int, int] = (210, 214, 220),
    osk_roi: Optional[RoiRect] = None,
) -> RgbFrame:
    """Render a deterministic non-input game title screen (e.g. Stone Story RPG)."""
    buf = bytearray(width * height * 3)
    _fill_rect(buf, width, height, 0, 0, width, height, bg_rgb)
    _draw_text(buf, width, height, 24, 24, width - 24, title, banner_rgb, scale=2)
    if frame_tick % 2 == 0:
        _draw_text(buf, width, height, 68, 76, width - 24, "PRESS ANY KEY", (160, 166, 178), scale=1)
    if osk_roi is not None:
        _fill_rect(buf, width, height, osk_roi.x, osk_roi.y, osk_roi.width, osk_roi.height, (26, 30, 38))
    return RgbFrame(width=width, height=height, rgb=bytes(buf))


# ---------------------------------------------------------------------------
# Built-in reference scenarios (positive & anti-false-positive negative)
# ---------------------------------------------------------------------------


def _build_positive_bundle(
    *,
    row: str,
    declared_kind: str,
    screen_name: str,
    app_id: int,
    game_title: str,
    pid: int,
    sink_kind: str,
    receipt_source: str,
    en_text: str,
    cjk_text: str,
    original_text: str,
    draft_text: str,
    request_id: Optional[int] = None,
) -> TextboxProbeBundle:
    roi = RoiRect(40, 44, 240, 36)
    osk_roi = RoiRect(20, 100, 280, 72)

    empty_frame = render_textbox_frame(roi=roi, text="", caret=True)
    en_frame = render_textbox_frame(roi=roi, text=en_text, caret=True)
    cjk_frame = render_textbox_frame(roi=roi, text=cjk_text, caret=True)
    orig_frame = render_textbox_frame(roi=roi, text=original_text, caret=True)
    during_cancel_frame = render_textbox_frame(roi=roi, text=draft_text, caret=True, osk_roi=osk_roi)

    ctx = ProbeContext(
        row=row,
        app_id=app_id,
        game_title=game_title,
        pid=pid,
        session_id=f"agy-g11-{declared_kind}-01",
        screen_name=screen_name,
        declared_kind=declared_kind,
        textbox_roi=roi,
        osk_overlay_roi=osk_roi,
        sink_kind=sink_kind,
        owner_process="game",
        editable=True,
        focus_active=True,
        caret_visible=True,
        is_placeholder_only=False,
        request_id=request_id,
        evidence_mode="sandbox_offline",
    )

    en_commit = CommitEvidence(
        expected_text=en_text,
        before_frame=empty_frame,
        after_frame=en_frame,
        overlay_events=(
            LogEvent(
                ts_ms=1000,
                channel="overlay",
                source="aurora_osk",
                event_type="osk_open",
                app_id=app_id,
                pid=pid,
                request_id=request_id,
                sink_kind=sink_kind,
            ),
            LogEvent(
                ts_ms=1320,
                channel="overlay",
                source="aurora_osk",
                event_type="ime_commit",
                app_id=app_id,
                pid=pid,
                text=en_text,
                preedit="",
                submitted=True,
                request_id=request_id,
                sink_kind=sink_kind,
                trigger="Enter",
            ),
        ),
        game_events=(
            LogEvent(
                ts_ms=1355,
                channel="game",
                source=receipt_source,
                event_type="game_text_received",
                app_id=app_id,
                pid=pid,
                text=en_text,
                submitted=True,
                request_id=request_id,
                sink_kind=sink_kind,
            ),
        ),
        osk_opened=True,
        osk_closed_after_commit=True,
        observed_screen_text=en_text,
    )

    cjk_commit = CommitEvidence(
        expected_text=cjk_text,
        before_frame=en_frame,
        after_frame=cjk_frame,
        overlay_events=(
            LogEvent(
                ts_ms=2000,
                channel="overlay",
                source="aurora_osk",
                event_type="osk_open",
                app_id=app_id,
                pid=pid,
                request_id=request_id,
                sink_kind=sink_kind,
            ),
            LogEvent(
                ts_ms=2410,
                channel="overlay",
                source="aurora_osk",
                event_type="ime_commit",
                app_id=app_id,
                pid=pid,
                text=cjk_text,
                preedit="",
                submitted=True,
                request_id=request_id,
                sink_kind=sink_kind,
                trigger="Enter",
            ),
        ),
        game_events=(
            LogEvent(
                ts_ms=2455,
                channel="game",
                source=receipt_source,
                event_type="game_text_received",
                app_id=app_id,
                pid=pid,
                text=cjk_text,
                submitted=True,
                request_id=request_id,
                sink_kind=sink_kind,
            ),
        ),
        osk_opened=True,
        osk_closed_after_commit=True,
        observed_screen_text=cjk_text,
    )

    b_cancel = CancelEvidence(
        original_text=original_text,
        draft_text=draft_text,
        cancel_trigger="B",
        before_frame=orig_frame,
        after_frame=orig_frame,
        during_edit_frame=during_cancel_frame,
        overlay_events=(
            LogEvent(
                ts_ms=3000,
                channel="overlay",
                source="aurora_osk",
                event_type="osk_open",
                app_id=app_id,
                pid=pid,
                request_id=request_id,
                sink_kind=sink_kind,
            ),
            LogEvent(
                ts_ms=3240,
                channel="overlay",
                source="aurora_osk",
                event_type="osk_cancel",
                app_id=app_id,
                pid=pid,
                text="",
                submitted=False,
                request_id=request_id,
                sink_kind=sink_kind,
                trigger="B",
            ),
        ),
        game_events=(
            LogEvent(
                ts_ms=3280,
                channel="game",
                source=receipt_source,
                event_type="game_text_readback",
                app_id=app_id,
                pid=pid,
                text=original_text,
                submitted=False,
                request_id=request_id,
                sink_kind=sink_kind,
            ),
        ),
        osk_opened=True,
        osk_closed_after_cancel=True,
    )

    return TextboxProbeBundle(
        context=ctx,
        en_commit=en_commit,
        cjk_commit=cjk_commit,
        b_cancel=b_cancel,
        probe_before_frame=render_textbox_frame(roi=roi, text="", caret=False),
        probe_after_focus_frame=empty_frame,
    )


def build_synthetic_naming_box_bundle() -> TextboxProbeBundle:
    """Positive G11.01 fixture: character naming box via Steamworks modal IPC."""
    return _build_positive_bundle(
        row="G11.01",
        declared_kind="naming_box",
        screen_name="character_creation_naming",
        app_id=990101,
        game_title="AGY Synthetic RPG",
        pid=41001,
        sink_kind="steamworks_modal",
        receipt_source="steamworks_get_entered_text",
        en_text="Hero01",
        cjk_text="勇者测试",
        original_text="勇者Hero01",
        draft_text="MutatedDraft99",
        request_id=7,
    )


def build_synthetic_chat_box_bundle() -> TextboxProbeBundle:
    """Positive G11.02 fixture: in-game chat box via Wayland text-input v3."""
    return _build_positive_bundle(
        row="G11.02",
        declared_kind="chat_box",
        screen_name="in_game_chat_panel",
        app_id=990102,
        game_title="AGY Synthetic Co-Op",
        pid=41002,
        sink_kind="wayland_text_input_v3",
        receipt_source="game_chat_log",
        en_text="GG team!",
        cjk_text="集合推进",
        original_text="队伍准备",
        draft_text="cancelled_msg",
        request_id=None,
    )


def build_synthetic_save_slot_bundle() -> TextboxProbeBundle:
    """Positive G11.01 fixture: save-slot name input box via game-native buffer."""
    return _build_positive_bundle(
        row="G11.01",
        declared_kind="save_slot_name",
        screen_name="save_slot_rename_dialog",
        app_id=990103,
        game_title="AGY Synthetic Tactics",
        pid=41003,
        sink_kind="game_native_buffer",
        receipt_source="game_save_slot_meta",
        en_text="SlotA-01",
        cjk_text="第一章存档",
        original_text="SlotA-01",
        draft_text="OverwriteAttempt",
        request_id=None,
    )


def build_stone_story_title_screen_bundle() -> TextboxProbeBundle:
    """Negative C3-W91 sentinel: Stone Story RPG title screen has NO real textbox."""
    roi = RoiRect(40, 56, 240, 36)
    osk_roi = RoiRect(20, 100, 280, 72)
    title_frame = render_title_screen_frame(title=STONE_STORY_TITLE, frame_tick=0)

    ctx = ProbeContext(
        row="G11.01",
        app_id=STONE_STORY_APP_ID,
        game_title=STONE_STORY_TITLE,
        pid=51200,
        session_id="c3-w91-stone-story-title",
        screen_name="title_screen",
        declared_kind="title_screen",
        textbox_roi=roi,
        osk_overlay_roi=osk_roi,
        sink_kind="manual_guide_x_only",
        owner_process="game",
        editable=False,
        focus_active=False,
        caret_visible=False,
        is_placeholder_only=False,
        evidence_mode="sandbox_offline",
    )
    en_commit = CommitEvidence(
        expected_text="Hero01",
        before_frame=title_frame,
        after_frame=title_frame,
        overlay_events=(
            LogEvent(
                ts_ms=1000,
                channel="overlay",
                source="aurora_osk",
                event_type="ime_commit",
                app_id=STONE_STORY_APP_ID,
                pid=51200,
                text="Hero01",
                submitted=True,
                trigger="Guide+X",
            ),
        ),
        game_events=(),
    )
    cjk_commit = CommitEvidence(
        expected_text="勇者测试",
        before_frame=title_frame,
        after_frame=title_frame,
        overlay_events=(
            LogEvent(
                ts_ms=2000,
                channel="overlay",
                source="aurora_osk",
                event_type="ime_commit",
                app_id=STONE_STORY_APP_ID,
                pid=51200,
                text="勇者测试",
                submitted=True,
                trigger="Guide+X",
            ),
        ),
        game_events=(),
    )
    b_cancel = CancelEvidence(
        original_text="Original",
        draft_text="Draft",
        cancel_trigger="B",
        before_frame=title_frame,
        after_frame=title_frame,
        overlay_events=(
            LogEvent(
                ts_ms=3000,
                channel="overlay",
                source="aurora_osk",
                event_type="osk_cancel",
                app_id=STONE_STORY_APP_ID,
                pid=51200,
                text="",
                submitted=False,
                trigger="B",
            ),
        ),
        game_events=(),
    )
    return TextboxProbeBundle(
        context=ctx,
        en_commit=en_commit,
        cjk_commit=cjk_commit,
        b_cancel=b_cancel,
    )


def build_empty_placeholder_bundle() -> TextboxProbeBundle:
    """Negative fixture: decorative empty placeholder box that never accepts edits."""
    roi = RoiRect(40, 44, 240, 36)
    osk_roi = RoiRect(20, 100, 280, 72)
    blank_box = render_textbox_frame(roi=roi, text="", placeholder_text="", caret=False)
    tinted_blank_box = render_textbox_frame(
        roi=roi, text="", placeholder_text="", caret=False, box_bg_rgb=(46, 54, 72)
    )
    ctx = ProbeContext(
        row="G11.01",
        app_id=990201,
        game_title="AGY Synthetic Placeholder",
        pid=51201,
        session_id="agy-g11-empty-placeholder",
        screen_name="empty_placeholder",
        declared_kind="empty_placeholder",
        textbox_roi=roi,
        osk_overlay_roi=osk_roi,
        sink_kind="none",
        owner_process="game",
        editable=False,
        focus_active=False,
        caret_visible=False,
        is_placeholder_only=True,
        placeholder_text="Enter name...",
        evidence_mode="sandbox_offline",
    )
    return TextboxProbeBundle(
        context=ctx,
        en_commit=CommitEvidence(
            expected_text="Hero01",
            before_frame=blank_box,
            after_frame=tinted_blank_box,
            overlay_events=(
                LogEvent(
                    ts_ms=1100,
                    channel="overlay",
                    source="aurora_osk",
                    event_type="ime_commit",
                    app_id=990201,
                    pid=51201,
                    text="Hero01",
                    submitted=True,
                ),
            ),
            game_events=(),
        ),
        cjk_commit=CommitEvidence(
            expected_text="勇者测试",
            before_frame=tinted_blank_box,
            after_frame=tinted_blank_box,
            overlay_events=(
                LogEvent(
                    ts_ms=2100,
                    channel="overlay",
                    source="aurora_osk",
                    event_type="ime_commit",
                    app_id=990201,
                    pid=51201,
                    text="勇者测试",
                    submitted=True,
                ),
            ),
            game_events=(),
        ),
        b_cancel=CancelEvidence(
            original_text="Original",
            draft_text="Edited",
            cancel_trigger="B",
            before_frame=blank_box,
            after_frame=blank_box,
            overlay_events=(
                LogEvent(
                    ts_ms=3100,
                    channel="overlay",
                    source="aurora_osk",
                    event_type="osk_cancel",
                    app_id=990201,
                    pid=51201,
                    text="",
                    submitted=False,
                    trigger="B",
                ),
            ),
            game_events=(),
        ),
    )


def build_overlay_only_commit_bundle() -> TextboxProbeBundle:
    """Negative fixture: visual + overlay commit present, but NO game-side receipt."""
    pos = build_synthetic_naming_box_bundle()
    assert pos.en_commit is not None and pos.cjk_commit is not None and pos.b_cancel is not None
    return TextboxProbeBundle(
        context=pos.context,
        en_commit=CommitEvidence(
            expected_text=pos.en_commit.expected_text,
            before_frame=pos.en_commit.before_frame,
            after_frame=pos.en_commit.after_frame,
            overlay_events=pos.en_commit.overlay_events,
            game_events=(),
            osk_opened=True,
            osk_closed_after_commit=True,
        ),
        cjk_commit=CommitEvidence(
            expected_text=pos.cjk_commit.expected_text,
            before_frame=pos.cjk_commit.before_frame,
            after_frame=pos.cjk_commit.after_frame,
            overlay_events=pos.cjk_commit.overlay_events,
            game_events=(),
            osk_opened=True,
            osk_closed_after_commit=True,
        ),
        b_cancel=pos.b_cancel,
    )


# ---------------------------------------------------------------------------
# Self-check & CLI entrypoint
# ---------------------------------------------------------------------------


def plan() -> Dict[str, Any]:
    return {
        "schema": SCHEMA_NAME,
        "schema_version": SCHEMA_VERSION,
        "source": SOURCE,
        "synthetic_only": True,
        "device_qa": "not_run",
        "product_status": "not_run",
        "rows": {row: {"fixture_result": "not_run", "product_status": "not_run"} for row in SUPPORTED_ROWS},
    }


def run_self_check() -> Dict[str, Any]:
    """Run deterministic positive and anti-false-positive self-check matrix."""
    positive_cases = (
        ("naming_box_g1101", build_synthetic_naming_box_bundle()),
        ("chat_box_g1102", build_synthetic_chat_box_bundle()),
        ("save_slot_g1101", build_synthetic_save_slot_bundle()),
    )
    negative_cases = (
        (
            "stone_story_title_screen",
            build_stone_story_title_screen_bundle(),
            ("stone_story_title_screen_false_positive_blocked", "no_ingame_textbox"),
        ),
        (
            "empty_placeholder_box",
            build_empty_placeholder_bundle(),
            ("empty_placeholder_rejected", "no_ingame_textbox"),
        ),
        (
            "overlay_only_no_game_receipt",
            build_overlay_only_commit_bundle(),
            ("overlay_only_commit_rejected", "missing_game_side_receipt"),
        ),
    )

    results: Dict[str, Any] = {}
    all_ok = True

    for name, bundle in positive_cases:
        verdict = evaluate_probe(bundle)
        expected_ok = verdict.passed is True
        if not expected_ok:
            all_ok = False
        results[name] = {
            "expected": "pass",
            "actual": verdict.verdict,
            "ok": expected_ok,
            "row": verdict.row,
            "classification": verdict.classification,
            "diagnostic_codes": list(verdict.diagnostic_codes),
        }

    for name, bundle, required_codes in negative_cases:
        verdict = evaluate_probe(bundle)
        has_required = all(code in verdict.diagnostic_codes for code in required_codes)
        expected_ok = verdict.passed is False and has_required
        if not expected_ok:
            all_ok = False
        results[name] = {
            "expected": "fail",
            "actual": verdict.verdict,
            "ok": expected_ok,
            "row": verdict.row,
            "classification": verdict.classification,
            "required_diagnostic_codes": list(required_codes),
            "diagnostic_codes": list(verdict.diagnostic_codes),
        }

    return {
        "schema": SCHEMA_NAME,
        "schema_version": SCHEMA_VERSION,
        "source": SOURCE,
        "mode": "self-check",
        "evidence_mode": "sandbox_offline",
        "device_qa": "not_run",
        "product_status": "not_run",
        "passed": all_ok,
        "verdict": "pass" if all_ok else "fail",
        "cases": results,
    }


def _load_json_bundle(path_str: str) -> Dict[str, Any]:
    path = Path(path_str)
    if not path.is_file():
        raise G11ProbeError(f"bundle file not found: {path_str}")
    size = path.stat().st_size
    if size <= 0 or size > MAX_JSON_INPUT_BYTES:
        raise G11ProbeError("bundle JSON size out of bounds")
    data = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(data, dict):
        raise G11ProbeError("bundle JSON root must be an object")
    return data


def _format_human_summary(payload: Mapping[str, Any]) -> str:
    mode = payload.get("mode")
    if mode == "self-check":
        lines = [
            f"G11 In-Game Textbox Self-Check: {str(payload.get('verdict', 'fail')).upper()} "
            f"(device_qa={payload.get('device_qa')})"
        ]
        for name, item in sorted(payload.get("cases", {}).items()):
            lines.append(
                f"  - {name}: ok={item['ok']} expected={item['expected']} actual={item['actual']} "
                f"class={item['classification']} codes={item['diagnostic_codes']}"
            )
        return "\n".join(lines)
    if "checks" in payload:
        return (
            f"G11 Probe Verdict [{payload.get('row')}]: {str(payload.get('verdict', 'fail')).upper()} "
            f"class={payload.get('classification')} device_qa={payload.get('device_qa')} "
            f"codes={payload.get('diagnostic_codes')}"
        )
    return json.dumps(payload, sort_keys=True, indent=2, ensure_ascii=True)


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "action",
        nargs="?",
        choices=("self-check", "evaluate", "plan"),
        default=None,
        help="Action to execute (default: self-check when --self-check/--json set, else self-check).",
    )
    parser.add_argument("--self-check", action="store_true", help="Run built-in positive/negative self-check matrix.")
    parser.add_argument(
        "--evaluate",
        "--file",
        dest="evaluate",
        metavar="FILE",
        help="Evaluate a JSON probe bundle file fail-closed.",
    )
    parser.add_argument("--plan", action="store_true", help="Emit fixture plan metadata without executing checks.")
    parser.add_argument(
        "--evidence-mode",
        choices=sorted(EVIDENCE_MODES),
        default=None,
        help="Override evidence_mode when evaluating a JSON bundle.",
    )
    parser.add_argument("--json", action="store_true", dest="as_json", help="Emit machine-readable JSON output.")
    parser.add_argument("--pretty", action="store_true", help="Pretty-print JSON output.")

    args = parser.parse_args(argv)
    action = args.action
    if args.evaluate is not None:
        action = "evaluate"
    elif args.self_check:
        action = "self-check"
    elif args.plan:
        action = "plan"
    elif action is None:
        action = "self-check"

    exit_code = 0
    if action == "plan":
        payload: Dict[str, Any] = plan()
    elif action == "self-check":
        payload = run_self_check()
        exit_code = 0 if payload["passed"] else 2
    elif action == "evaluate":
        if not args.evaluate:
            payload = {
                "schema": SCHEMA_NAME,
                "schema_version": SCHEMA_VERSION,
                "source": SOURCE,
                "passed": False,
                "verdict": "fail",
                "diagnostic_codes": ["invalid_probe_payload"],
                "error": "--evaluate requires a JSON bundle file path",
            }
            exit_code = 2
        else:
            try:
                raw_bundle = _load_json_bundle(args.evaluate)
            except (G11ProbeError, OSError, ValueError) as exc:
                payload = {
                    "schema": SCHEMA_NAME,
                    "schema_version": SCHEMA_VERSION,
                    "source": SOURCE,
                    "passed": False,
                    "verdict": "fail",
                    "diagnostic_codes": ["invalid_probe_payload"],
                    "error": str(exc),
                }
                exit_code = 2
            else:
                verdict = evaluate_probe(raw_bundle, evidence_mode=args.evidence_mode)
                payload = verdict.to_dict()
                exit_code = 0 if verdict.passed else 2
    else:
        payload = {"passed": False, "verdict": "fail", "diagnostic_codes": ["invalid_probe_payload"]}
        exit_code = 2

    if args.as_json or args.pretty or action == "plan":
        indent = 2 if args.pretty else None
        print(json.dumps(payload, sort_keys=True, indent=indent, ensure_ascii=True))
    else:
        print(_format_human_summary(payload))
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
