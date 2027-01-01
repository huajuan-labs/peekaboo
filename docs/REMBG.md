# rembg / U2-Net open-source background-removal sidecar pack (`AGENT-15`)

`bgremove` (installed at version `0.2.0` from `packs/bgremove-rembg/`) is Peekaboo's
open-source, CPU-viable cutout pack (ADR 0004 Decision 4). It wraps
[rembg](https://github.com/danielgatis/rembg) (MIT) with **U²-Net** weights for local
background removal behind the AGENT-12 sidecar contract, and gives Linux parity where no
platform-native `bgremove` backend exists.

## Boundary and governance

- **Explicit local installation.** Nothing auto-installs or auto-downloads the pack or its
  weights. Install with `bash packs/bgremove-rembg/build.sh` — it installs the adapter as
  `<packs-root>/bgremove/0.2.0/peekaboo-bgremove` and writes a `sha256`-pinned manifest entry
  with `name: "bgremove"`, `version: "0.2.0"`. Because discovery (`CLI`, `MCP`, `GUI`) picks
  the newest installed `bgremove/<version>/peekaboo-bgremove`, this pack takes precedence over
  the older native `0.1.0` entry on macOS; remove the `0.2.0` directory (or set
  `PEEKABOO_BGREMOVE_BIN` explicitly) to fall back to the native backend.
- **Manifest weight governance (`AGENT-12`).** The manifest entry sets `semantic: true`,
  `model_id: "u2net"`, `weight_license: "Apache-2.0"`, `commercial_use: "allowed"`.
  `PackSpec::validate` enforces those three fields for semantic packs; `peekaboo pack list` /
  `peekaboo pack status` report them on `PackStatus`.
- **Allowed models only.** Only the local U²-Net family is accepted: `u2net` (default),
  `u2netp`, `u2net_human_seg`. Newer rembg releases default to `bria-rmbg`, whose weights
  require a **paid** commercial agreement, and `withoutbg` / `atlascloud` are cloud APIs that
  upload user images — all are refused with `invalid_argument` before any inference runs.
- **Offline by construction.** Weights must already exist on disk before inference is spawned:
  the pack checks `<model-dir>/<model>.onnx` (default `~/.u2net`, override with
  `PEEKABOO_BGREMOVE_MODEL_DIR` or `--model-dir`) and returns `model_missing` with the exact
  `curl` provisioning command when absent; rembg is never allowed to auto-download. Inference
  runs with `U2NET_HOME=<model-dir>`, `HF_HUB_OFFLINE=1` and `TRANSFORMERS_OFFLINE=1`, and the
  Python rembg session is created with `providers=["CPUExecutionProvider"]` (CPU only).

## One-time weight provisioning (explicit, by the operator)

```bash
mkdir -p "$HOME/.u2net"
curl -L -o "$HOME/.u2net/u2net.onnx" \
  https://github.com/danielgatis/rembg/releases/download/v0.0.0/u2net.onnx
```

Provision `u2netp.onnx` / `u2net_human_seg.onnx` the same way if you select those models.
The runtime also needs the Python package (`pip install "rembg[cpu]"`, MIT) or a local
`rembg` CLI on `PATH`; a custom local backend can be supplied through
`PEEKABOO_BGREMOVE_BACKEND` (or `--backend` in `PackSpec.args`), which is also how the
integration tests run without any weights.

## Consistency across CLI, MCP and GUI

All three surfaces resolve the same binary and the same quarantine file:

| Surface | Discovery / status |
| --- | --- |
| CLI | `peekaboo bgremove <PATH> --out <OUT> --allow-writes` uses `PEEKABOO_BGREMOVE_BIN` → newest `bgremove/<version>/peekaboo-bgremove` → `PATH`; `peekaboo pack status bgremove` reports version, availability, quarantine and weight governance; `peekaboo pack list` lists every installed pack. |
| MCP | `remove_background` uses the same discovery (tool omitted while quarantined, `pack_missing` when absent); `sidecar_status` reports `installed` / `binary_path` / `quarantined` / hints for `agent`, `retouch`, `upscale`, `bgremove`. |
| GUI | macOS sidebar uses `find_bgremove_binary()` (same env → newest pack directory → `PATH` order) and `bgremove_quarantine_reason()`; the not-ready hint points at both `packs/bgremove-rembg/build.sh` and `PEEKABOO_BGREMOVE_BIN`. |

Linux parity: the adapter is pure Python 3 (standard library only for PNG decode/encode and
cutout compositing) and works anywhere the weights and a backend exist, so `peekaboo bgremove`
and MCP `remove_background` provide the same capability on Linux as the native macOS/Windows
backends do on those platforms.

## Canonical AGENT-12 envelope (via `peekaboo pack run` / `PackSupervisor`)

Request (one JSON object per line):

| Field | Rule |
| --- | --- |
| `op` | `"cutout"` or `"remove_bg"` (alias `"bgremove"`); also accepts the wire op |
| `path` | Existing source image path (never overwritten) |
| `params` | Object: `background` (`transparent` default, `white`, `black`, or `#RRGGBB`), `model` (`u2net` default, `u2netp`, `u2net_human_seg`) |
| `profile` | `"lean"` \| `"default"` \| `"roomy"` (accepted; the pack has its own wall-clock budget) |
| `out` | Optional new output PNG path; defaults to `<stem>-cutout.png` with `-2`, `-3` suffixes when taken. Refuses any path that equals the source or already exists. |

Response (exactly one JSON object line per request; process stays alive for reuse):

```json
{
  "schema_version": 1,
  "output_path": "/abs/a-cutout.png",
  "diff_summary": "background transparent cutout (u2net) produced a new PNG; input untouched",
  "confidence": null,
  "timing_ms": 412,
  "width": 640,
  "height": 480,
  "background": "transparent",
  "model": "u2net",
  "model_id": "u2net",
  "weight_license": "Apache-2.0",
  "commercial_use": "allowed",
  "backend": "rembg-cpu:/home/me/.u2net"
}
```

`background` set to `white` / `black` / `#RRGGBB` composites the cutout onto an opaque solid
background; `transparent` keeps the alpha channel. `confidence` is always `null` (U²-Net does
not report calibrated confidence; Peekaboo never fabricates one).

Domain errors return `{"schema_version":1,"error":{"code":"...","message":"..."}}` and keep
the process alive: `invalid_argument` (bad op/params, forbidden or unknown model, bad
background, overwrite/existing output, missing source), `model_missing` (no local backend or
weights missing), `timeout` (backend exceeded `PEEKABOO_BGREMOVE_TIMEOUT_S`, default 160 s),
`pack_error` (backend non-zero exit / launch failure / inference error), `invalid_output`
(backend wrote no valid PNG), `unsupported_input` (non-8-bit/interlaced/non-PNG output).

## GUI / `peekaboo-sidecar` wire protocol compatibility

Also answers the M4-03 `remove_bg` request shape:

```json
{"schema_version":1,"op":"remove_bg","image":"/abs/a.png","output":"/abs/a-nobg.png","background":"transparent"}
```

→ `{"schema_version":1,"event":"result","output":"/abs/a-nobg.png","width":640,"height":480,...}`
(with `model_id` / `weight_license` / `commercial_use`), or
`{"schema_version":1,"event":"error","error":"<code>: <message>"}`. The output must be a new
PNG; inputs are never modified.

## Idle shutdown, crash quarantine and tests (`M4-04` / `M4-06`)

- `idle_secs: 30`, `timeout_secs: 180` in the installed manifest entry; `PackSupervisor`
  reaps the warm process after idleness.
- Three crashes within 5 minutes quarantine the `bgremove` pack (`<packs-root>/quarantine/bgremove.json`);
  while quarantined, MCP `remove_background` is omitted from `tools/list` and calls fail with
  `pack_quarantined`; `peekaboo pack reset bgremove` clears it.
- `crates/peekaboo-packs/tests/rembg_pack.rs` covers local install + sha256 + governance
  fields, cutout/background compositing with a stand-in backend (no weights needed), the
  forbidden-model and overwrite refusals, idle shutdown, and M4-06 quarantine + reset.
