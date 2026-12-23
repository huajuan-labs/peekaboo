#!/usr/bin/env python3
"""Generate a deterministic RGB PNG fixture using only the Python standard library.

Usage: python3 benches/gen_fixture.py --width 1024 --height 1024 --out target/fixtures/1024.png
"""
import argparse
import os
import struct
import zlib


def chunk(tag: bytes, data: bytes) -> bytes:
    return (
        struct.pack(">I", len(data))
        + tag
        + data
        + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
    )


def make_png(width: int, height: int, out: str) -> None:
    raw = bytearray()
    for y in range(height):
        raw.append(0)  # filter type 0
        for x in range(width):
            # High-frequency checker + gradient so thumbnails and panning have real detail.
            checker = 255 if ((x // 16 + y // 16) % 2 == 0) else 32
            r = (x * 255 // max(1, width - 1)) ^ checker
            g = (y * 255 // max(1, height - 1)) ^ checker
            b = ((x + y) * 255 // max(1, width + height - 2))
            raw.extend((r & 255, g & 255, b & 255))

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr)
    # Compress in bounded chunks instead of duplicating a second giant buffer.
    compressor = zlib.compressobj(level=6)
    compressed = bytearray()
    step = 1024 * 1024
    for i in range(0, len(raw), step):
        compressed.extend(compressor.compress(bytes(raw[i : i + step])))
    compressed.extend(compressor.flush())
    png += chunk(b"IDAT", bytes(compressed)) + chunk(b"IEND", b"")

    parent = os.path.dirname(os.path.abspath(out))
    os.makedirs(parent, exist_ok=True)
    with open(out, "wb") as fh:
        fh.write(png)
    print(out)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--width", type=int, default=1024)
    parser.add_argument("--height", type=int, default=1024)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()
    if args.width < 1 or args.height < 1:
        parser.error("width and height must be positive")
    make_png(args.width, args.height, args.out)


if __name__ == "__main__":
    main()
