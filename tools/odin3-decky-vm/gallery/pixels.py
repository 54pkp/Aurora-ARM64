"""Sample the packaged GTK renderer's 590 × 700 RGB(A) PNGs, with bounded inflation."""
import struct
import zlib


def sample(png, x, y, *, opaque=False):
    if type(x) is not int or type(y) is not int or not (0 <= x < 590 and 0 <= y < 700):
        raise ValueError("pixel outside frame")
    if not isinstance(png, (bytes, bytearray)) or len(png) > 6 * 1024 * 1024 or png[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError("invalid frame")
    data = memoryview(png)
    pos, bpp, ended = 8, 0, False
    compressed = bytearray()
    while True:
        if pos + 12 > len(data):
            raise ValueError("truncated chunk")
        size, tag = struct.unpack_from(">I4s", data, pos)
        end = pos + 8 + size
        if end + 4 > len(data) or zlib.crc32(data[pos + 4:end]) != struct.unpack_from(">I", data, end)[0]:
            raise ValueError("invalid chunk length or CRC")
        payload = data[pos + 8:end]
        if not bpp:
            if tag != b"IHDR" or size != 13:
                raise ValueError("missing frame header")
            w, h, depth, mode, method, filt, interlace = struct.unpack(">IIBBBBB", payload)
            if (w, h, depth, method, filt, interlace) != (590, 700, 8, 0, 0, 0) or mode not in (2, 6):
                raise ValueError("unsupported frame format")
            bpp = 3 if mode == 2 else 4
        elif tag == b"IDAT" and not ended:
            compressed.extend(payload)
        elif tag == b"IEND":
            if size or end + 4 != len(data) or not compressed:
                raise ValueError("invalid frame end")
            break
        elif tag == b"PLTE" and not compressed and 0 < size <= 768 and size % 3 == 0:
            pass
        elif tag.isalpha() and tag[0] & 32:
            ended |= bool(compressed)
        else:
            raise ValueError("unexpected chunk")
        pos = end + 4

    stride = 590 * bpp + 1
    limit = 700 * stride
    decoder = zlib.decompressobj()
    try:
        raw = decoder.decompress(compressed, limit + 1)
    except zlib.error as exc:
        raise ValueError("corrupt frame") from exc
    if len(raw) != limit or not decoder.eof or decoder.unused_data or max(raw[::stride]) > 4:
        raise ValueError("invalid scanlines")

    # Decode only the prefix needed for this pixel. None and Sub reset row dependencies.
    start = y
    while start and raw[start * stride] >= 2:
        start -= 1
    width = (x + 1) * bpp
    prev = bytes(width)
    for row in range(start, y + 1):
        pos = row * stride
        kind = raw[pos]
        cur = bytearray(raw[pos + 1:pos + 1 + width])
        if kind:
            for i in range(width):
                a = cur[i - bpp] if i >= bpp else 0
                b = prev[i]
                if kind == 4:
                    c = prev[i - bpp] if i >= bpp else 0
                    pa, pb, pc = abs(b - c), abs(a - c), abs(a + b - 2 * c)
                    pred = a if pa <= pb and pa <= pc else b if pb <= pc else c
                else:
                    pred = a if kind == 1 else b if kind == 2 else (a + b) // 2
                cur[i] = (cur[i] + pred) & 255
        prev = cur
    if opaque and bpp == 4 and prev[-1] != 255:
        return None
    return tuple(prev[-bpp:][:3])
