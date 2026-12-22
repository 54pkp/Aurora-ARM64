"""Read-only, dependency-free P6 landmarks and faithful PNG encoding."""
import binascii
import io
import re
import shutil
import subprocess
import struct
import zlib

NATIVE = (1920, 1080)
GRID = 8


def parse_ppm(blob):
    header = re.match(rb"P6(?:\s+|\s*#[^\r\n]*[\r\n])+(\d+)\s+(\d+)\s+255(?:\r\n|[ \t\r\n])", blob)
    if not header:
        raise ValueError("unsupported grim P6 PPM header")
    w, h = (int(x) for x in header.groups())
    pixels = blob[header.end():]
    if (w, h) != NATIVE or len(pixels) != 3*w*h:
        raise ValueError("expected native 1920x1080 RGB; refusing resized/nested capture")
    return w, h, pixels


def sample(frame, box):
    w, h, pix = frame
    if len(box) != 4 or any(type(x) is not int for x in box):
        raise ValueError("ROI must contain four integers")
    x, y, bw, bh = box
    if x < 0 or y < 0 or bw < GRID or bh < GRID or x+bw > w or y+bh > h:
        raise ValueError("invalid/too-small ROI")
    out = bytearray()
    for j in range(GRID):
        for i in range(GRID):
            ix, iy = x + (2*i+1)*bw//(2*GRID), y + (2*j+1)*bh//(2*GRID)
            n = 3*(w*iy+ix)
            out.extend(pix[n:n+3])
    return bytes(out)


def learn(frame, box, tol):
    sig = sample(frame, box)
    if not 0 <= tol <= 15 or len({sig[n:n+3] for n in range(0, len(sig), 3)}) < 4:
        raise ValueError("use a distinct header/icon/selected focus marker, tolerance 0..15")
    return {"box": list(box), "sig": sig.hex(), "tol": tol}


def matches(frame, entries):
    if not entries:
        return False
    for m in entries:
        a, b = sample(frame, m["box"]), bytes.fromhex(m["sig"])
        t = m["tol"]
        if len(a) != len(b) or type(t) is not int or not 0 <= t <= 15:
            raise ValueError("invalid landmark signature")
        # Check both average and outliers, not a single matching background pixel.
        diffs = [abs(x-y) for x, y in zip(a, b)]
        if sum(diffs) > t*len(diffs) or sum(d > max(16, 3*t) for d in diffs) > len(diffs)//12:
            return False
    return True


def png(frame):
    w, h, rgb = frame
    def chunk(k, data):
        return struct.pack(">I", len(data)) + k + data + struct.pack(">I", binascii.crc32(k+data) & 0xffffffff)
    raw = b"".join(b"\x00"+rgb[row*w*3:(row+1)*w*3] for row in range(h))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">2I5B", w, h, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw, 5)) + chunk(b"IEND", b""))


def jpeg90(frame):
    # Re-encode the SAME observed pixels; never recapture or scale for delivery.
    try:
        from PIL import Image
    except ImportError:
        return None
    w, h, pixels = frame
    out = io.BytesIO()
    Image.frombytes("RGB", (w, h), pixels).save(out, "JPEG", quality=90, subsampling=0)
    return out.getvalue()

def encode_delivery_jpeg(png_bytes, quality=90):
    """Encode a native, in-memory QA PNG. Never recapture, resize or read a URL."""
    try:
        from PIL import Image
        with Image.open(io.BytesIO(png_bytes), formats=("PNG",)) as image:
            if image.size != NATIVE:
                return None
            out = io.BytesIO()
            image.convert("RGB").save(out, "JPEG", quality=quality, subsampling=0)
            return out.getvalue()
    except (ImportError, OSError, ValueError):
        pass
    executable = shutil.which("ffmpeg")
    if executable:
        try:
            result = subprocess.run(
                [executable, "-nostdin", "-hide_banner", "-loglevel", "error",
                 "-protocol_whitelist", "pipe", "-f", "image2pipe", "-c:v", "png", "-i", "pipe:0",
                 "-frames:v", "1", "-c:v", "mjpeg", "-q:v", str(2 + (100-quality)*29//99),
                 "-f", "image2pipe", "pipe:1"], input=png_bytes, capture_output=True, timeout=8)
            if result.returncode == 0 and result.stdout.startswith(b"\xff\xd8") and result.stdout.endswith(b"\xff\xd9"):
                return result.stdout
        except (OSError, subprocess.SubprocessError):
            pass
    return None


def ui_location(state):
    # Do not echo or store snapshot contents in QA logs or manifest output.
    if not state:
        return None
    return tuple(state.get(k) for k in ("screen", "tab", "modal", "focused_id", "focused_label"))


def transition_observed(before, state, expected=()):
    """Use exact producer tags where available. State is never input authorization."""
    if ui_location(state) in (None, before):
        return False
    known = {
        "home": ("Tab", "Home", None), "area.library": ("Tab", "Library", None),
        "game.detail": ("Game", None, None), "area.property-rail": ("GameManage", None, None),
        "area.settings-rail": ("Settings", None, None),
        "area.drawer": (None, None, "left_menu"), "area.qam": (None, None, "quick_access"),
        "area.gear-menu": (None, None, "game_gear_menu"),
    }
    rules = [known[label] for label in expected if label in known]
    if not rules:
        return True  # ROI must still verify the specific UI target.
    return any((screen is None or state.get("screen") == screen)
               and (tab is None or state.get("tab") == tab)
               and state.get("modal") == modal for screen, tab, modal in rules)
