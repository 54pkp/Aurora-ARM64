"""Bounded, offline diagnostics for a single process and one capture window.

Only fixed keys and counts leave this module. Counts are matching lines, not
independent failures. A message may match several categories. Missing keys
mean no matching lines were observed, never that the operation succeeded.
"""

import io
import re
from collections import Counter


MAX_CHARS = 8 * 1024 * 1024
MAX_LINES = 100_000
MAX_LINE_CHARS = 64 * 1024
_ANSI = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]")
_EGL = re.compile(
    r"\bEGL_(BAD_(?:ACCESS|ALLOC|ATTRIBUTE|CONFIG|CONTEXT|CURRENT_SURFACE|"
    r"DISPLAY|MATCH|NATIVE_PIXMAP|NATIVE_WINDOW|PARAMETER|SURFACE)|"
    r"NOT_INITIALIZED|CONTEXT_LOST)\b",
    re.ASCII | re.IGNORECASE,
)


def _patterns(items):
    return tuple(
        (key, re.compile(pattern, re.IGNORECASE | re.ASCII))
        for key, pattern in items.items()
    )


_ERRORS = _patterns({
    "egl_bad_surface": r"\bBAD_SURFACE\b|\b(?:lib)?egl\w*\b.{0,64}\b(?:0x300d|BadSurface)\b",
    "egl_init": r"\begl_wayland_display\b|\beglInitialize\b.{0,48}\bfailed\b"
                r"|\bfailed to (?:initialize EGL|eglInitialize)\b",
    "egl_config": r"\begl_(?:config(?:_count|_format)?|choose_config|missing_rgba8888)\b",
    "egl_surface": r"\begl_(?:drawable|wrong_extent|context_or_window)\b"
                   r"|\b(?:eglCreateWindowSurface|eglMakeCurrent)\b.{0,48}\bfailed\b",
    "egl_swap": r"\begl_(?:swap|bootstrap)\b|\beglswapbuffers\w*\b.{0,48}\bfailed\b"
                r"|\bfailed to (?:swap buffers|eglSwapBuffers)\b",
    "gpu_fault": r"\b(?:VK_ERROR_DEVICE_LOST|GL_CONTEXT_LOST|GPU (?:hang|fault|reset))\b",
    "dmabuf_import": r"\bfailed to import\b.{0,64}\bdma[-_ ]?buf\b"
                     r"|\bdma[-_ ]?buf import failed\b",
    "drm_atomic": r"\batomic commit failed\b",
    "seat_open": r"\b(?:failed|unable) to open (?:a |the )?seat\b"
                 r"|\bno backend was able to open a seat\b",
    "device_open": r"\bfailed to open (?:a |the )?device\b",
    "permission_denied": r"\b(?:permission denied|operation not permitted|EACCES|EPERM)\b",
    "wayland_connect": r"\bwayland_connect\b|\b(?:failed|unable) to connect to "
                       r"(?:(?:a|the) )?(?:wayland|wl_display)\b",
    "wayland_protocol": r"\b(?:wayland protocol error|protocol error on (?:object|wayland)"
                        r"|wl_display[#@]\d+:\s*error)\b",
    "wayland_io": r"\bwayland_(?:flush|read|dispatch|registry)\b"
                  r"|\b(?:error communicating with wayland|wayland connection (?:lost|broke))\b",
    "connection_lost": r"\b(?:broken pipe|connection reset by peer|EPIPE|ECONNRESET)\b",
    "presentation_timeout": r"\b(?:feedback_timeout|watchdog_timeout|xdg_configure_timeout)\b",
    "no_presentations": r"\bno_presented_frames\b",
    "fatal": r"\b(?:panicked at|segmentation fault|SIGSEGV|SIGABRT)\b",
})
_SIGNALS = _patterns({
    "native_wayland": r"\bAurora: native Wayland viewport confirmed\b",
    "adreno": r"\badreno\b",
    "software_renderer": r"\b(?:llvmpipe|lavapipe|softpipe|swiftshader|swrast(?:_dri)?)\b",
    "winit": r"\bwinit\b",
    "egl_version": r"\bEGL version:\s*\d+\.\d+",
    "error_level": r"(?:^|\s|\[)(?:ERROR|FATAL)(?:\s|:|\]|$)",
    "warning_level": r"(?:^|\s|\[)(?:WARN|WARNING)(?:\s|:|\]|$)",
})

# Treat a Wayland debug record as an event. Never classify its arguments
# (titles, input, registry strings, etc.) as log messages.
_PROTOCOL = re.compile(r"\b([a-z][a-z0-9_]*)[#@](\d+)\.([a-z_]+)\(", re.ASCII)
_EVENTS = {
    ("wl_surface", "frame"): "frame_request",
    ("wl_surface", "commit"): "surface_commit",
    ("wl_callback", "done"): "callback_done",
    ("xdg_toplevel", "set_fullscreen"): "fullscreen_request",
    ("wp_presentation_feedback", "presented"): "presentation",
    ("wp_presentation_feedback", "discarded"): "presentation_discarded",
    ("wl_keyboard", "enter"): "keyboard_enter",
    ("wl_keyboard", "leave"): "keyboard_leave",
}
_DMA = re.compile(r"new id wl_buffer[#@]\d+,\s*1920,\s*1080,")


def _event(match, line, errors, signals):
    obj, _, method = match.groups()
    if (obj, method) == ("wl_display", "error"):
        errors["wayland_protocol"] += 1
    elif (obj, method) == ("wl_surface", "attach"):
        if line.startswith("wl_buffer", match.end()):
            signals["buffer_attach"] += 1
    elif (obj, method) == ("zwp_linux_buffer_params_v1", "create_immed"):
        if _DMA.match(line, match.end()):
            signals["dmabuf_1080p_request"] += 1
    elif key := _EVENTS.get((obj, method)):
        signals[key] += 1


def dma_callbacks(trace):
    """Completed 1080p DMA-BUF commits on one still-mapped surface, not pixels."""
    buffers = set()
    pending, frames, mapped, waiting = {}, {}, {}, {}
    for line in trace.splitlines():
        # Only the first protocol method is an event. Titles may contain trace-like text.
        event = _PROTOCOL.search(line)
        if not event:
            continue
        obj, ident, method = event.groups()
        args = line[event.end():]
        if obj == "zwp_linux_buffer_params_v1" and method == "create_immed":
            if buf := re.match(r"new id wl_buffer[#@](\d+),\s*1920,\s*1080,", args):
                buffers.add(buf[1])
        elif obj == "wl_buffer" and method == "destroy":
            buffers.discard(ident)
        elif obj == "wl_surface":
            if method == "attach":
                buf = re.match(r"wl_buffer[#@](\d+),", args)
                pending[ident] = bool(buf and buf[1] in buffers)
            elif method == "frame":
                if cb := re.match(r"new id wl_callback[#@](\d+)", args):
                    frames[ident] = cb[1]
            elif method == "destroy":
                mapped.pop(ident, None)
                frames.pop(ident, None)
                pending.pop(ident, None)
            elif method == "commit":
                cb = frames.pop(ident, None)
                dma = pending.pop(ident, None)
                if dma is False:  # null or non-DMA attachment replaces the previous mapping
                    mapped.pop(ident, None)
                elif dma and cb:
                    # A late done on a destroyed mapping cannot increment a reused ID.
                    waiting[cb] = mapped.setdefault(ident, [0])
        elif obj == "wl_callback" and method == "done" and ident in waiting:
            counter = waiting.pop(ident)
            counter[0] += 1
    return max((counter[0] for counter in mapped.values()), default=0)


def summarize_stage(log: str) -> dict:
    """Summarize text already separated by process and phase by the caller."""
    if not isinstance(log, str):
        raise TypeError("expected decoded stage text")
    errors, signals = Counter(), Counter()
    truncated = len(log) > MAX_CHARS
    lines = legacy = 0
    for line in io.StringIO(log[:MAX_CHARS], newline=None):
        if lines == MAX_LINES:
            truncated = True
            break
        lines += 1
        # Retain the historical nested() substring count as a separate metric.
        legacy += line.count("BAD_SURFACE")
        if len(line) > MAX_LINE_CHARS:
            line = line[:MAX_LINE_CHARS]
            truncated = True
        if "\x1b" in line:
            line = _ANSI.sub("", line)
        match = _PROTOCOL.search(line)
        if match:
            _event(match, line, errors, signals)
            continue
        hits = {"egl_" + m[1].lower() for m in _EGL.finditer(line)}
        hits.update(key for key, pattern in _ERRORS if pattern.search(line))
        errors.update(hits)
        signals.update(key for key, pattern in _SIGNALS if pattern.search(line))
    return {
        "lines": lines,
        "errors": dict(sorted(errors.items())),
        "signals": dict(sorted(signals.items())),
        "legacy_bad_surface_hits": legacy,
        "truncated": truncated,
    }
