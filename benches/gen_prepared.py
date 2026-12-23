#!/usr/bin/env python3
"""Generate a deterministic prepared tile directory without any image decoder.

Produces `manifest.json`, `tile_{tx}_{ty}.rgba` raw RGBA tiles and a small
`overview.png` (pure Python stdlib), matching `peekaboo_core::PreparedImage::open`.
Used by the GUI benchmark on platforms where the spike binary is unavailable.

Usage:
    python3 benches/gen_prepared.py --width 8688 --height 5792 --out target/fixtures/prepared50mp
"""
import argparse
import json
import struct
import zlib
from pathlib import Path


def png_chunk(tag: bytes, payload: bytes) -> bytes:
    return (
        struct.pack(">I", len(payload))
        + tag
        + payload
        + struct.pack(">I", zlib.crc32(tag + payload) & 0xFFFFFFFF)
    )


def write_overview(path: Path, width: int, height: int) -> None:
    # Deterministic diagonal gradient, 4 bytes/pixel RGBA, filtered (None) per row.
    raw = bytearray()
    for y in range(height):
        raw.append(0)
        for x in range(width):
            raw.extend(((x * 7 + y * 3) & 0xFF, (y * 5 + x) & 0xFF, 120, 255))
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    path.write_bytes(
        b"\x89PNG\r\n\x1a\n"
        + png_chunk(b"IHDR", ihdr)
        + png_chunk(b"IDAT", zlib.compress(bytes(raw), 6))
        + png_chunk(b"IEND", b"")
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--width", type=int, default=8688)
    parser.add_argument("--height", type=int, default=5792)
    parser.add_argument("--tile-size", type=int, default=512)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()

    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    nx = (args.width + args.tile_size - 1) // args.tile_size
    ny = (args.height + args.tile_size - 1) // args.tile_size
    row_pattern = bytes(
        byte for x in range(args.tile_size) for byte in ((x * 3) & 0xFF, 80, 160, 255)
    )
    for ty in range(ny):
        h = min(args.tile_size, args.height - ty * args.tile_size)
        for tx in range(nx):
            w = min(args.tile_size, args.width - tx * args.tile_size)
            row = row_pattern[: w * 4]
            tile = row * h
            (out / f"tile_{tx}_{ty}.rgba").write_bytes(tile)

    overview_w = max(1, args.width // 8)
    overview_h = max(1, args.height // 8)
    write_overview(out / "overview.png", overview_w, overview_h)
    manifest = {
        "image_w": args.width,
        "image_h": args.height,
        "tile_size": args.tile_size,
        "overview_w": overview_w,
        "overview_h": overview_h,
        "overview_file": "overview.png",
        "source_file": "",
    }
    (out / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    print(f"prepared {args.width}x{args.height} ({nx}x{ny} tiles) in {out}")


if __name__ == "__main__":
    main()
