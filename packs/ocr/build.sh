#!/usr/bin/env bash
# Build and install the local, offline macOS Vision OCR sidecar as a Peekaboo pack.
#
# Usage (from the repository root):
#   bash packs/ocr/build.sh
#   PEEKABOO_PACKS_DIR=/tmp/packs PEEKABOO_BIN=./target/release/peekaboo bash packs/ocr/build.sh
#
# Requires macOS 13+ with Swift and the Vision framework. No model download,
# no network access and no third-party runtime: the sidecar is a standalone
# executable installed through the same SHA-256 verified path as remote packs.

set -euo pipefail

if [[ "$(uname -s)" != "Darwin" ]]; then
    echo "packs/ocr/build.sh: the Vision OCR sidecar requires macOS" >&2
    exit 1
fi
command -v swiftc >/dev/null || { echo "swiftc not found" >&2; exit 1; }
command -v python3 >/dev/null || { echo "python3 not found" >&2; exit 1; }

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BUILD_DIR="${PEEKABOO_OCR_BUILD_DIR:-$ROOT/target}"
BIN="${PEEKABOO_BIN:-$ROOT/target/release/peekaboo}"
VERSION="${PEEKABOO_OCR_VERSION:-0.1.0}"
PACKS_DIR="${PEEKABOO_PACKS_DIR:-$HOME/Library/Application Support/Peekaboo/packs}"
MANIFEST="${PEEKABOO_PACKS_MANIFEST:-$PACKS_DIR/packs.json}"

mkdir -p "$BUILD_DIR" "$PACKS_DIR"
BUILT="$BUILD_DIR/peekaboo-ocr"
swiftc -O -swift-version 5 "$ROOT/packs/ocr/peekaboo-ocr.swift" -o "$BUILT"

SHA="$(shasum -a 256 "$BUILT" | awk '{print $1}')"

# Merge the ocr entry into an existing manifest so other declared packs survive.
PEEKABOO_BUILT="$BUILT" \
PEEKABOO_SHA="$SHA" \
PEEKABOO_MANIFEST="$MANIFEST" \
PEEKABOO_VERSION="$VERSION" \
python3 - <<'PY'
import json, os
from pathlib import Path

manifest = Path(os.environ["PEEKABOO_MANIFEST"])
data = {"schema_version": 1, "packs": []}
if manifest.exists():
    data = json.loads(manifest.read_text())
    data.setdefault("schema_version", 1)
    data["packs"] = [p for p in data.get("packs", []) if p.get("name") != "ocr"]
data["packs"].append({
    "name": "ocr",
    "version": os.environ["PEEKABOO_VERSION"],
    "sha256": os.environ["PEEKABOO_SHA"],
    "binary": "peekaboo-ocr",
    "idle_secs": 15,
    "timeout_secs": 120,
    "description": "Local offline OCR sidecar backed by macOS Vision"
})
manifest.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n")
PY

if [[ ! -x "$BIN" ]]; then
    echo "peekaboo CLI not found at $BIN; run 'cargo build --release -p peekaboo-cli' or set PEEKABOO_BIN" >&2
    exit 1
fi

PEEKABOO_PACKS_DIR="$PACKS_DIR" \
PEEKABOO_PACKS_MANIFEST="$MANIFEST" \
"$BIN" pack install ocr --allow-writes --from-local "$BUILT"

INSTALLED="$PACKS_DIR/ocr/$VERSION/peekaboo-ocr"
echo "OCR pack ready: $INSTALLED"
echo "MCP: PEEKABOO_OCR_BIN=$INSTALLED"
