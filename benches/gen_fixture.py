#!/usr/bin/env python3
"""Generate a deterministic RGB PNG fixture using only the Python standard library.

Usage:
    python3 benches/gen_fixture.py --width 1024 --height 1024 --out target/fixtures/1024.png
    python3 benches/gen_fixture.py --width 12000 --height 9000 --out target/fixtures/12000x9000.png

Small images (up to 4 MP) use the per-pixel checker + gradient formula. Larger fixtures,
including the > 100 MP BENCH-05 fixture, stream rows through a deterministic tiled checker
+ gradient pattern so generation stays fast and bounded-memory. Fixtures above 100 MP must
be written inside the repository `target/` directory and are never committed.
"""
import argparse
import struct
import zlib
from pathlib import Path

FAST_PATH_PIXELS = 4_000_000
LARGE_FIXTURE_PIXELS = 100_000_000
TARGET_ROOT = (Path(__file__).resolve().parent.parent / "target").resolve()


def chunk(tag: bytes, data: bytes) -> bytes:
    return (
        struct.pack(">I", len(data))
        + tag
        + data
        + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
    )


def check_output_location(width: int, height: int, out: str) -> Path:
    resolved = Path(out).resolve()
    if width * height > LARGE_FIXTURE_PIXELS:
        try:
            resolved.relative_to(TARGET_ROOT)
        except ValueError as err:
            raise SystemExit(
                f"fixtures above 100 MP must be written under {TARGET_ROOT} "
                f"(never committed): {resolved}"
            ) from err
    resolved.parent.mkdir(parents=True, exist_ok=True)
    return resolved


def small_rows(width: int, height: int):
    """Per-pixel checker + gradient rows (original small-fixture formula)."""
    for y in range(height):
        row = bytearray()
        for x in range(width):
            # High-frequency checker + gradient so thumbnails and panning have real detail.
            checker = 255 if ((x // 16 + y // 16) % 2 == 0) else 32
            r = (x * 255 // max(1, width - 1)) ^ checker
            g = (y * 255 // max(1, height - 1)) ^ checker
            b = (x + y) * 255 // max(1, width + height - 2)
            row.extend((r & 255, g & 255, b & 255))
        yield bytes(row)


def tiled_rows(width: int, height: int):
    """Fast deterministic rows for very large fixtures: a 512 px checker + gradient tile
    repeated across the width, with a per-row colour rotation so rows are distinct while
    the PNG still compresses into a small file."""
    tile = 512
    base = bytearray()
    for x in range(tile):
        checker = 255 if ((x // 16) % 2 == 0) else 32
        r = ((x * 255 // (tile - 1)) ^ checker) & 255
        g = ((x * 127 // (tile - 1)) ^ checker) & 255
        b = (x * 255 // (tile - 1)) & 255
        base.extend((r, g, b))
    base_bytes = bytes(base)
    full_row = base_bytes * (width // tile) + base_bytes[: (width % tile) * 3]
    tables = [bytes((v + (k * 37)) & 255 for v in range(256)) for k in range(64)]
    for y in range(height):
        yield full_row.translate(tables[y & 63])


def make_png(width: int, height: int, out: str) -> Path:
    path = check_output_location(width, height, out)
    rows = (
        small_rows(width, height)
        if width * height <= FAST_PATH_PIXELS
        else tiled_rows(width, height)
    )
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    compressor = zlib.compressobj(level=6)
    with open(path, "wb") as fh:
        fh.write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr))
        buffer = bytearray()
        for row in rows:
            buffer += compressor.compress(b"\x00")
            buffer += compressor.compress(row)
            if len(buffer) >= 1024 * 1024:
                fh.write(chunk(b"IDAT", bytes(buffer)))
                buffer.clear()
        buffer += compressor.flush()
        if buffer:
            fh.write(chunk(b"IDAT", bytes(buffer)))
        fh.write(chunk(b"IEND", b""))
    return path


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--width", type=int, default=1024)
    parser.add_argument("--height", type=int, default=1024)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()
    if args.width < 1 or args.height < 1:
        parser.error("width and height must be positive")
    print(make_png(args.width, args.height, args.out))


if __name__ == "__main__":
    main()
