# Build and install the optional codec sidecar as a local Peekaboo pack.
#
# HEIC / AVIF decoding comes from heifer, JPEG XL from jxl-oxide, and PSD/PSB merged-composite
# preview from a pure-Rust parser, and static SVG/SVGZ from resvg; all are MIT/Apache-2.0.
# The sidecar is a separate process,
# never linked into the core viewer.
# Works on macOS and Linux; Windows uses packs/codec/build.ps1.
#
# Usage (from the repository root):
#   bash packs/codec/build.sh
#   PEEKABOO_PACKS_DIR=/tmp/packs PEEKABOO_BIN=./target/release/peekaboo bash packs/codec/build.sh

set -euo pipefail

command -v cargo >/dev/null || { echo "packs/codec/build.sh: cargo not found" >&2; exit 1; }
command -v python3 >/dev/null || { echo "packs/codec/build.sh: python3 not found" >&2; exit 1; }

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BUILD_DIR="${PEEKABOO_CODEC_BUILD_DIR:-$ROOT/target}"
TARGET_DIR="$BUILD_DIR/codec-pack"
BIN="${PEEKABOO_BIN:-$ROOT/target/release/peekaboo}"
VERSION="${PEEKABOO_CODEC_VERSION:-0.1.0}"
if [[ "$(uname -s)" == "Darwin" ]]; then
    DEFAULT_PACKS_DIR="$HOME/Library/Application Support/Peekaboo/packs"
else
    DEFAULT_PACKS_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/peekaboo/packs"
fi
PACKS_DIR="${PEEKABOO_PACKS_DIR:-$DEFAULT_PACKS_DIR}"
MANIFEST="${PEEKABOO_PACKS_MANIFEST:-$PACKS_DIR/packs.json}"

mkdir -p "$BUILD_DIR" "$PACKS_DIR"
cargo build --release --manifest-path "$ROOT/packs/codec/Cargo.toml" --target-dir "$TARGET_DIR"

BUILT="$TARGET_DIR/release/peekaboo-codec"
if command -v sha256sum >/dev/null; then
    SHA="$(sha256sum "$BUILT" | awk '{print $1}')"
else
    SHA="$(shasum -a 256 "$BUILT" | awk '{print $1}')"
fi

# Merge the codec entry into an existing manifest so other declared packs survive.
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
    data["packs"] = [p for p in data.get("packs", []) if p.get("name") != "codec"]
data["packs"].append({
    "name": "codec",
    "version": os.environ["PEEKABOO_VERSION"],
    "sha256": os.environ["PEEKABOO_SHA"],
    "binary": "peekaboo-codec",
    "idle_secs": 15,
    "timeout_secs": 120,
    "description": "Optional HEIC/AVIF/JPEG XL/PSD-PSB/SVG codec sidecar (heifer + jxl-oxide + pure-Rust PSD + resvg)",
})
manifest.parent.mkdir(parents=True, exist_ok=True)
manifest.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n")
PY

if [[ ! -x "$BIN" ]]; then
    echo "peekaboo CLI not found at $BIN; run 'cargo build --release -p peekaboo-cli' or set PEEKABOO_BIN" >&2
    exit 1
fi

PEEKABOO_PACKS_DIR="$PACKS_DIR" \
PEEKABOO_PACKS_MANIFEST="$MANIFEST" \
"$BIN" pack install codec --allow-writes --from-local "$BUILT"

echo "Codec pack ready: $PACKS_DIR/codec/$VERSION/peekaboo-codec"
echo "Try: peekaboo pack run codec --request '{\"op\":\"ping\"}'"