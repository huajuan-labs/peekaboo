#!/usr/bin/env bash
# Reproducible peak-RSS and wall-time benchmark on macOS or Linux (requires python3).
# Usage: benches/mem.sh [--runs N] [--out FILE] <binary> [args...]
set -euo pipefail

RUNS=7
OUT=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --runs) RUNS="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --) shift; break ;;
    *) break ;;
  esac
done
if [[ $# -lt 1 ]]; then
  echo "usage: benches/mem.sh [--runs N] [--out FILE] <binary> [args...]" >&2
  exit 2
fi

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

python3 - "$RUNS" "$OUT" "$REPO_ROOT" "$@" <<'PY'
import json, os, platform, subprocess, sys, time

runs = int(sys.argv[1])
out_path = sys.argv[2]
repo_root = sys.argv[3]
binary = os.path.abspath(sys.argv[4])
args = sys.argv[5:]
if runs < 1:
    sys.exit("runs must be >= 1")

try:
    commit = subprocess.check_output(
        ["git", "-C", repo_root, "rev-parse", "--short", "HEAD"], text=True
    ).strip()
except Exception:
    commit = "unknown"

system = platform.system()
time_bin = "/usr/bin/time"
if not os.path.exists(time_bin):
    sys.exit("/usr/bin/time not found")

results = []
for i in range(runs):
    t0 = time.perf_counter()
    if system == "Darwin":
        proc = subprocess.run(
            [time_bin, "-l", binary, *args], capture_output=True, text=True
        )
        rss_field = None
        for line in proc.stderr.splitlines():
            if "maximum resident set size" in line:
                rss_field = int(line.strip().split()[0])
                break
    else:
        # GNU time -v prints kbytes.
        proc = subprocess.run(
            [time_bin, "-v", binary, *args], capture_output=True, text=True
        )
        rss_field = None
        for line in proc.stderr.splitlines():
            if "Maximum resident set size (kbytes)" in line:
                rss_field = int(line.rsplit(":", 1)[1].strip()) * 1024
                break
    wall_ms = (time.perf_counter() - t0) * 1000.0
    if proc.returncode != 0 or rss_field is None:
        sys.exit(f"run {i+1} failed (rc={proc.returncode}): {proc.stderr}")
    results.append({
        "run": i + 1,
        "wall_ms": round(wall_ms, 3),
        "peak_rss_bytes": rss_field,
        "peak_rss_mb": round(rss_field / (1024 * 1024), 2),
    })

wall_vals = sorted(r["wall_ms"] for r in results)
rss_vals = sorted(r["peak_rss_bytes"] for r in results)
rss_mb_vals = sorted(r["peak_rss_mb"] for r in results)
mid = len(results) // 2
median = lambda vals: vals[mid] if len(vals) % 2 else round((vals[mid - 1] + vals[mid]) / 2, 3)
size = os.path.getsize(binary)
summary = {
    "date_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    "commit": commit,
    "platform": f"{system} {platform.release()} ({platform.machine()})",
    "cpu": platform.processor(),
    "binary": binary,
    "binary_bytes": size,
    "binary_kib": round(size / 1024, 1),
    "args": args,
    "runs_count": runs,
    "wall_ms_median": median(wall_vals),
    "wall_ms_min": wall_vals[0],
    "peak_rss_mb_min": rss_mb_vals[0],
    "peak_rss_mb_median": median(rss_mb_vals),
    "peak_rss_bytes_median": median(rss_vals),
    "runs": results,
}
text = json.dumps(summary, indent=2)
if out_path:
    os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
    with open(out_path, "w", encoding="utf-8") as fh:
        fh.write(text + "\n")
print(text)
PY
