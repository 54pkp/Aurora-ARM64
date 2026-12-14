#!/usr/bin/env python3
"""Cross-check the offline ARM64 color table stream, without display devices."""

import argparse
import hashlib
import json
import math
import os
import struct
import subprocess
import tempfile
from pathlib import Path


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def inspect(body, neutral):
    require(len(body) == 16 * (257 + 17**3), "invalid payload size")
    entries = list(struct.iter_unpack("<4I", body))
    shaper, cube = entries[:257], entries[257:]
    require(all(p[3] == 0 for p in entries), "reserved word must be zero")
    require(all(r == g == b for r, g, b, _ in shaper), "shaper tint")
    require(
        all(shaper[i - 1][0] < shaper[i][0] for i in range(1, len(shaper))),
        "shaper order",
    )
    require(shaper[0][0] == 0 and shaper[-1][0] == 0xFFFFFFFF, "shaper endpoints")
    require(cube[0] == (0, 0, 0, 0), "lifted black")
    require(cube[-1] == (0xFFFFFFFF,) * 3 + (0,), "peak mismatch")
    for i in range(3):
        v = [0] * 4
        v[i] = 0xFFFFFFFF
        require(cube[16 * 17**i] == tuple(v), "unexpected channel order")
    for i, (r, g, b, reserved) in enumerate(cube):
        # An uncolored axis must stay at zero. With a matched shaper
        # the largest channel is the encoded LUT coordinate.
        pos = [i // (17**n) % 17 for n in range(3)]
        for coord, value in zip(pos, (r, g, b)):
            if coord == 0:
                require(not value, "unexpected cross-channel leak")
        if neutral:
            require(
                abs(max(r, g, b) / 0xFFFFFFFF - max(pos) / 16) < 1 / 65535,
                "neutral knot mismatch",
            )
    return hashlib.sha256(body).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "aurora", type=Path, help="the ARM64 executable, not a launcher"
    )
    args = parser.parse_args()
    binary = args.aurora.resolve(strict=True)
    require(binary.name == "aurora" and binary.is_file(), "invalid executable")
    with tempfile.TemporaryDirectory() as tmp:

        def run(*args, valid=True):
            p = subprocess.run(
                [binary, *args],
                check=False,
                cwd=tmp,
                input=b"",
                capture_output=True,
                env={"PATH": "/usr/bin:/bin", "HOME": tmp, "LC_ALL": "C.UTF-8"},
                timeout=5,
            )
            require(
                (p.returncode == 0) == valid and (valid or not p.stdout),
                "command status",
            )
            return p.stdout

        info = json.loads(run("--odin-color-model"))
        require(info["scope"] == "model" and info["physical"] is None, "scope")
        require(
            info["entries"] == [257, 4913] and info["precision_assumption"] == [12, 10],
            "dimensions",
        )
        for name, ceiling in (("uniform", 0.0052), ("neutral", 0.0017)):
            row = info["methods"][name]
            require(
                row["gray_levels"] == 4097
                and row["colors"] == 39304
                and row["reversals"] == 0,
                "coverage",
            )
            require(
                row["gray_tint"] == 0
                and math.isfinite(row["gray_error"])
                and row["gray_error"] < ceiling,
                "gray axis",
            )
            require(
                0 <= row["p99_rgb_error"] <= row["max_rgb_error"] < ceiling, "RGB error"
            )
            body = run("--odin-color-tables", name)
            require(
                len(body) == row["bytes"] and body == run("--odin-color-tables", name),
                "unstable stream",
            )
            row["sha256"] = inspect(body, name == "neutral")
        run("--odin-color-tables", "off", valid=False)
        run("--odin-color-model", "unknown", valid=False)
        run("--odin-color-tables", valid=False)
        require(not os.listdir(tmp), "unexpected files written in temporary HOME")
        print(json.dumps(info, sort_keys=True))


if __name__ == "__main__":
    main()
