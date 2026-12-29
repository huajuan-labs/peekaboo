#!/usr/bin/env bash
# Installs the local AI retouch line-JSON adapter into the local pack store.
# No network access, no model download, no telemetry.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
VERSION="0.1.0"
PACKS_DIR="${PEEKABOO_PACKS_DIR:-$HOME/Library/Application Support/Peekaboo/packs}"
if [[ "$(uname -s)" != "Darwin" ]]; then
  PACKS_DIR="${PEEKABOO_PACKS_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/peekaboo/packs}"
fi
TARGET_DIR="$PACKS_DIR/retouch/$VERSION"
TARGET="$TARGET_DIR/peekaboo-retouch"

mkdir -p "$TARGET_DIR"
cp "$ROOT/packs/retouch/peekaboo-retouch.py" "$TARGET"
chmod +x "$TARGET"

MANIFEST="$PACKS_DIR/packs.json"
python3 - "$MANIFEST" <<'PY'
import json, pathlib, sys
path = pathlib.Path(sys.argv[1])
data = {"schema_version": 1, "packs": []}
if path.is_file():
    try:
        loaded = json.loads(path.read_text(encoding="utf-8"))
        if isinstance(loaded, dict) and isinstance(loaded.get("packs"), list):
            data = loaded
    except (OSError, ValueError):
        pass
entry = {
    "name": "retouch",
    "version": "0.1.0",
    "binary": "peekaboo-retouch",
    "description": "Local AI retouch line-JSON adapter (model supplied by user)",
    "platforms": ["macos", "linux"],
}
data["packs"] = [p for p in data["packs"] if not (isinstance(p, dict) and p.get("name") == "retouch")]
data["packs"].append(entry)
path.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
PY

echo "installed $TARGET"
echo "set PEEKABOO_RETOUCH_BACKEND to your local backend command (see docs/RETOUCH.md)"
