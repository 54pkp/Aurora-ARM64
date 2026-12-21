"""Read-only, dependency-free P6 landmarks and faithful PNG encoding."""
import binascii
import io
import re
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
