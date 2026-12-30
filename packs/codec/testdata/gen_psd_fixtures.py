#!/usr/bin/env python3
"""Generate deterministic small PSD/PSB composite fixtures for FMT-05 tests.

Run from the repository root:
    python3 packs/codec/testdata/gen_psd_fixtures.py

The fixtures are deliberately tiny and self-contained so CI can exercise every supported
PSD/PSB composite path (raw, RLE, ZIP, ZIP+prediction, 8/16-bit, RGB/grayscale, PSD/PSB)
plus unsupported-header and oversized-dimension cases without external test assets.
"""

from __future__ import annotations

import struct
import zlib
from pathlib import Path

OUT = Path(__file__).resolve().parent


def packbits(row: bytes) -> bytes:
    """Encode a small row with literal runs only (valid PackBits)."""
    out = bytearray()
    for i in range(0, len(row), 128):
        chunk = row[i : i + 128]
        out.append(len(chunk) - 1)
        out.extend(chunk)
    return bytes(out)


def zip_prediction_encode(data: bytes) -> bytes:
    """Byte-wise delta encoding that pairs with undo_prediction in psd.rs."""
    out = bytearray()
    prev = 0
    for byte in data:
        out.append((byte - prev) & 0xFF)
        prev = byte
    return bytes(out)


def build_psd(
    *,
    version: int,
    width: int,
    height: int,
    channels: int,
    depth: int,
    color_mode: int,
    compression: int,
    planes: list[bytes],
    color_mode_data: bytes = b"",
    image_resources: bytes = b"",
    layer_mask: bytes = b"",
) -> bytes:
    assert len(planes) == channels
    row_bytes = width * (depth // 8)
    assert all(len(p) == row_bytes * height for p in planes)
    is_psb = version == 2
    len_fmt = ">Q" if is_psb else ">I"
    row_len_fmt = ">I" if is_psb else ">H"

    header = struct.pack(
        ">4sH6sHIIHH",
        b"8BPS",
        version,
        b"\0" * 6,
        channels,
        height,
        width,
        depth,
        color_mode,
    )
    out = bytearray(header)
    for section in (color_mode_data, image_resources, layer_mask):
        out += struct.pack(len_fmt, len(section))
        out += section
    out += struct.pack(">H", compression)
    for plane in planes:
        if compression == 0:
            out += plane
        elif compression == 1:
            for row in range(height):
                rle = packbits(plane[row * row_bytes : (row + 1) * row_bytes])
                out += struct.pack(row_len_fmt, len(rle))
                out += rle
        elif compression in (2, 3):
            payload = zip_prediction_encode(plane) if compression == 3 else plane
            for _ in range(height):
                out += struct.pack(row_len_fmt, row_bytes)
            out += zlib.compress(payload)
        else:
            raise ValueError(f"unsupported compression {compression}")
    return bytes(out)


W, H = 4, 3


def rgb_planes(depth: int = 8) -> list[bytes]:
    r, g, b = bytearray(), bytearray(), bytearray()
    for y in range(H):
        for x in range(W):
            if depth == 8:
                r.append(20 + x * 40)
                g.append(30 + y * 60)
                b.append(200 - x * 10)
            else:
                r += struct.pack(">H", (20 + x * 40) << 8 | 0x12)
                g += struct.pack(">H", (30 + y * 60) << 8 | 0x34)
                b += struct.pack(">H", (200 - x * 10) << 8 | 0x56)
    return [bytes(r), bytes(g), bytes(b)]


def main() -> None:
    # 8-bit RGB, RLE, PSD v1, with non-empty color-mode / resource / layer sections to
    # exercise section skipping.
    (OUT / "tiny.psd").write_bytes(
        build_psd(
            version=1,
            width=W,
            height=H,
            channels=3,
            depth=8,
            color_mode=3,
            compression=1,
            planes=rgb_planes(),
            color_mode_data=b"\x00" * 12,
            image_resources=b"\x00" * 8,
            layer_mask=b"\x00" * 16,
        )
    )

    # 16-bit grayscale, raw, PSB v2 (u64 section lengths).
    gray16 = b"".join(
        struct.pack(">H", (0x1000 + y * 0x2000 + x * 0x0300) & 0xFFFF)
        for y in range(H)
        for x in range(W)
    )
    (OUT / "tiny.psb").write_bytes(
        build_psd(
            version=2,
            width=W,
            height=H,
            channels=1,
            depth=16,
            color_mode=1,
            compression=0,
            planes=[gray16],
        )
    )

    # 8-bit RGB, ZIP (compression 2), PSD v1.
    (OUT / "tiny-zip.psd").write_bytes(
        build_psd(
            version=1,
            width=W,
            height=H,
            channels=3,
            depth=8,
            color_mode=3,
            compression=2,
            planes=rgb_planes(),
        )
    )

    # 8-bit RGB, ZIP with prediction (compression 3), PSD v1.
    (OUT / "tiny-pred.psd").write_bytes(
        build_psd(
            version=1,
            width=W,
            height=H,
            channels=3,
            depth=8,
            color_mode=3,
            compression=3,
            planes=rgb_planes(),
        )
    )

    # 8-bit RGBA, RLE with u32 row counts, PSB v2.
    alpha = bytes([255, 128, 64, 32] * H)
    (OUT / "tiny-rgba.psb").write_bytes(
        build_psd(
            version=2,
            width=W,
            height=H,
            channels=4,
            depth=8,
            color_mode=3,
            compression=1,
            planes=rgb_planes() + [alpha],
        )
    )

    # Unsupported colour mode (CMYK) — must produce a structured unsupported error.
    header = struct.pack(
        ">4sH6sHIIHH", b"8BPS", 1, b"\0" * 6, 4, H, W, 8, 4
    )
    (OUT / "unsupported-mode.psd").write_bytes(header + b"\0" * 12)

    # Crafted oversized dimensions — must be rejected before any plane allocation.
    header = struct.pack(
        ">4sH6sHIIHH", b"8BPS", 1, b"\0" * 6, 3, 100_000, 100_000, 8, 3
    )
    (OUT / "oversized.psd").write_bytes(header + b"\0" * 12)

    print("generated PSD/PSB fixtures in", OUT)


if __name__ == "__main__":
    main()
