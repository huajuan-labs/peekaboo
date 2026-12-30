#!/usr/bin/env python3
"""Generate deterministic static SVG/SVGZ composite fixtures for FMT-06 tests."""

from __future__ import annotations

import gzip
from pathlib import Path

OUT = Path(__file__).resolve().parent

SHAPES = (
    '<svg xmlns="http://www.w3.org/2000/svg" width="8" height="6" viewBox="0 0 8 6">'
    '<rect x="0" y="0" width="4" height="6" fill="#ff0000"/>'
    '<circle cx="6" cy="3" r="2" fill="#0000ff"/>'
    "</svg>\n"
).encode("utf-8")

TEXT = (
    '<svg xmlns="http://www.w3.org/2000/svg" width="24" height="12" viewBox="0 0 24 12">'
    '<rect width="24" height="12" fill="#ffffff"/>'
    '<text x="2" y="9" font-size="8" font-family="sans-serif" fill="#000000">Hi</text>'
    "</svg>\n"
).encode("utf-8")

EXTERNAL = (
    '<svg xmlns="http://www.w3.org/2000/svg" width="6" height="4" viewBox="0 0 6 4">'
    '<rect width="3" height="4" fill="#00ff00"/>'
    '<image href="https://example.invalid/remote.png" x="3" y="0" width="3" height="4"/>'
    "</svg>\n"
).encode("utf-8")

SCRIPT = (
    '<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4">'
    '<script>alert("x")</script><rect width="4" height="4" fill="red"/>'
    "</svg>\n"
).encode("utf-8")

MALFORMED = b'<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><rect'
OVERSIZED = (
    '<svg xmlns="http://www.w3.org/2000/svg" width="100000" height="100000">'
    '<rect width="100000" height="100000" fill="red"/></svg>\n'
).encode("utf-8")


def main() -> None:
    (OUT / "shapes.svg").write_bytes(SHAPES)
    (OUT / "shapes.svgz").write_bytes(gzip.compress(SHAPES, mtime=0))
    (OUT / "text.svg").write_bytes(TEXT)
    (OUT / "external.svg").write_bytes(EXTERNAL)
    (OUT / "script.svg").write_bytes(SCRIPT)
    (OUT / "malformed.svg").write_bytes(MALFORMED)
    (OUT / "oversized.svg").write_bytes(OVERSIZED)
    print("generated SVG/SVGZ fixtures in", OUT)


if __name__ == "__main__":
    main()
