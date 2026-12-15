import runpy
import struct
import unittest
import zlib
from pathlib import Path

sample = runpy.run_path(str(Path(__file__).with_name("pixels.py")))["sample"]
SIG = b"\x89PNG\r\n\x1a\n"
RGB = struct.pack(">IIBBBBB", 590, 700, 8, 2, 0, 0, 0)
SIZE = 700 * (590 * 3 + 1)


def chunk(tag, data=b""):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))


def image(stream, header=RGB):
    return (SIG + chunk(b"IHDR", header) + chunk(b"sRGB", b"\0")
            + chunk(b"IDAT", stream[:5]) + chunk(b"IDAT", stream[5:]) + chunk(b"IEND"))


class Pixels(unittest.TestCase):
    def test_all_filters_rgb_and_rgba(self):
        # Independent encoded bytes exercise wrapping, floor division and all Paeth choices.
        rows = [
            ((10, 30, 50), (21, 44, 88), (21, 44, 88)),
            ((250, 120, 80), (11, 35, 140), (5, 155, 220)),
            ((6, 31, 44), (31, 150, 42), (36, 49, 6)),
            ((11, 26, 138), (9, 19, 13), (32, 94, 116)),
            ((29, 1, 50), (5, 46, 88), (45, 140, 32)),
        ]
        for bpp, mode in ((3, 2), (4, 6)):
            stride = 590 * bpp + 1
            raw = bytearray(700 * stride)
            for y, (left, right, _) in enumerate(rows):
                p = y * stride
                raw[p] = y
                raw[p+1:p+4] = bytes(left)
                raw[p+1+bpp:p+4+bpp] = bytes(right)
                if bpp == 4:
                    raw[p+4] = 187
            raw[-bpp:] = bytes([1, 2, 3, 255][:bpp])
            png = image(zlib.compress(raw), RGB[:9] + bytes([mode]) + RGB[10:])
            for y, (_, _, expected) in enumerate(rows):
                self.assertEqual(sample(png, 1, y), expected)
            self.assertEqual(sample(png, 0, 4), (40, 102, 250))
            self.assertEqual(sample(png, 589, 699), (1, 2, 3))

    def test_transparent_ring_is_not_painted(self):
        raw = bytes(700 * (590 * 4 + 1))
        png = image(zlib.compress(raw), RGB[:9] + bytes([6]) + RGB[10:])
        self.assertIsNone(sample(png, 0, 0, opaque=True))

    def test_reject_bad_frames(self):
        stream = zlib.compress(bytes(SIZE))
        png = image(stream)
        corrupt = bytearray(png)
        corrupt[30] ^= 1
        bad = [b"", png[:-1], png + b"x", corrupt, png[:8] + b"\xff"*4 + png[12:],
               image(stream, RGB[:-1] + b"\1"), image(stream, bytes(13)),
               image(stream[:-1]), image(stream + stream), image(b"bad zlib"),
               image(zlib.compress(bytes(SIZE - 1))), image(zlib.compress(bytes(SIZE * 4))),
               image(zlib.compress(bytes(SIZE - 1771) + b"\5" + bytes(1770)))]
        for i, frame in enumerate(bad):
            with self.subTest(i=i), self.assertRaises(ValueError):
                sample(frame, 0, 0)

    def test_coordinates(self):
        png = image(zlib.compress(bytes(SIZE)))
        for xy in [(-1, 0), (590, 0), (0, 700), (0, -1), (True, 1), (1, 2.5)]:
            with self.assertRaises(ValueError):
                sample(png, *xy)


if __name__ == "__main__":
    unittest.main()
