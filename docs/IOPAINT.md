# IOPaint / LaMa open-source sidecar pack (`AGENT-14`)

`iopaint-lama` is Peekaboo's first concrete open-source **semantic weight pack** (ADR 0004 Decision 4). It wraps [IOPaint](https://github.com/Sanster/IOPaint) with **LaMa** (`~200 MB` weights) for local `erase`, `inpaint` and `outpaint` operations, while keeping model weights and Python inference entirely outside `peekaboo-core`, `peekaboo-cli` and `peekaboo-mcp`.

## Boundary and governance

- **Explicit local installation.** Nothing auto-installs or auto-downloads the pack or its weights. Install either with `bash packs/iopaint/build.sh` (installs into `<packs-root>/iopaint-lama/0.1.0/peekaboo-iopaint` and writes a `sha256`-pinned manifest entry) or `peekaboo pack install iopaint-lama --from-local ... --allow-writes` against a `PackManifest`. `url` is omitted in the local entry, so `--allow-download` has no undeclared remote artifact to fetch.
- **Manifest weight governance (`AGENT-12`).** The `iopaint-lama` manifest entry sets `semantic: true`, `model_id: "lama"`, `weight_license: "Apache-2.0"`, `commercial_use: "allowed"`. `PackSpec::validate` rejects a semantic pack that omits any of these fields or uses an unknown `commercial_use` value; `peekaboo pack list` / `peekaboo pack status` report them on `PackStatus`. Note that IOPaint wrapper code and LaMa weights are recorded separately from any downstream model a user swaps in.
- **Offline by construction.** At runtime the wrapper sets `HF_HUB_OFFLINE=1` and `TRANSFORMERS_OFFLINE=1`. Before invoking `iopaint run`, it checks that local LaMa weights already exist under the model directory (default `~/.cache/iopaint/models`, override with `PEEKABOO_IOPAINT_MODEL_DIR`); IOPaint's `run` command attempts a model download when `scan_models()` finds nothing, so skipping that precheck would violate offline guarantees. Missing weights return `model_missing` with provisioning instructions and never spawn `iopaint`. One-time online weight provisioning by the operator (`iopaint start --model=lama --device=cpu --model-dir=...`, then stop the server) is explicit and separate from pack execution.
- **CPU fallback.** The IOPaint CLI backend always passes `--device=cpu`. Custom local backends supplied through `PEEKABOO_IOPAINT_BACKEND` can target CPU (for example LaMa ONNX on CPU) or local accelerators explicitly.

## Canonical AGENT-12 envelope (via `peekaboo pack run` / `PackSupervisor`)

Request (one JSON object per line):

| Field | Rule |
| --- | --- |
| `op` | `"erase"`, `"inpaint"` or `"outpaint"` |
| `path` | Existing source image path (PNG decoded internally for canvas/mask prep; never overwritten) |
| `region` | Optional `{x,y,w,h}` or `[x,y,w,h]` in source pixels (`x,y >= 0`, `w,h >= 1`, inside bounds). Mutually exclusive with `mask`. |
| `mask` | Optional path to an 8-bit mask PNG matching source width/height. Mutually exclusive with `region`. |
| `params` | Object; for `outpaint` accepts `expand: {left,top,right,bottom}` non-negative margins (default 64 px on every side). Mutually exclusive with `region`. |
| `profile` | `"lean"` \| `"default"` (default) \| `"roomy"` |
| `out` | Optional new output path; defaults to `<stem>-erase.png` / `<stem>-inpaint.png` / `<stem>-outpaint.png` with `-2`, `-3` suffixes avoiding collisions. Refuses any path that equals the source or already exists. |

Response (exactly one JSON object line per request, process stays alive for subsequent requests so `PackSupervisor` idle reaping works):

```json
{
  "schema_version": 1,
  "op": "erase",
  "profile": "default",
  "output_path": "/abs/a-erase.png",
  "diff_summary": "erase produced 640x480 PNG from a.png via iopaint-cli-cpu:...; input untouched",
  "confidence": null,
  "timing_ms": 842,
  "model_id": "lama",
  "weight_license": "Apache-2.0",
  "commercial_use": "allowed",
  "meta": { "source_width": 640, "source_height": 480 }
}
```

Domain errors return `{"schema_version":1,"error":{"code":"...","message":"..."}}` and keep the process alive (they are caller errors, not crashes): `invalid_argument` (bad region/mode/params, out-of-bounds region, or output equals/exists an existing file), `model_missing` (no local CLI/backend or no local weights), `timeout` (backend exceeded timeout), `pack_error` (backend non-zero exit or launch failure), `invalid_output` (backend wrote no valid PNG), `unsupported_input` (unsupported PNG encoding for internal canvas/mask prep).

All three operations reduce to **masked inpainting on `(prepared-image, mask.png)`**: `erase`/`inpaint` pass the source image and mask; `outpaint` extends the image onto an enlarged canvas (edge-extended pixels) and marks the new border pixels with value `255` in the mask. Pure-stdlib PNG encoding/unfiltering handles mask and canvas generation without requiring Pillow.

## GUI / MCP retouch protocol compatibility

When invoked as a `peekaboo-sidecar` retouch backend (set `PEEKABOO_RETOUCH_BIN` to the installed script), a request `{"schema_version":1,"op":"retouch","mode":"erase"|"inpaint","image":...,"output":...,"rect":[x,y,w,h]|null,"mask":...|null,"prompt":...}` returns `{"schema_version":1,"event":"result","output":...,"diff_summary":...,"confidence":null,"timing_ms":...}` or `{"schema_version":1,"event":"error","error":"..."}`. `text_edit` is rejected because LaMa has no text-prompt synthesis capability. Input overwrite and existing-output overwrites are refused.

## Idle shutdown, crash quarantine and `tools/list` (`M4-04` / `M4-06`)

- `PackSupervisor` keeps at most one `iopaint-lama` child per host process, reuses it across `peekaboo pack run` / supervisor calls and kills it once idle for `idle_secs` (default `30` s in the manifest entry). Closing stdin ends the loop cleanly (`exit 0`); the pack spawns no background daemon itself.
- **Crash quarantine:** process crashes (spawn failure, non-zero exit, timeout, early EOF before a JSON reply) are recorded by `PackSupervisor` / `PackStore` under `<packs-root>/quarantine/iopaint-lama.json` using the shared M4-06 format. Three crashes within five minutes mark the pack quarantined: `store.resolve` and `PackSupervisor::call` refuse to launch it until the operator runs `peekaboo pack reset iopaint-lama` (see below). Domain errors returned as JSON lines do not count as process crashes.
- When used behind the `retouch` sidecar surface (`PEEKABOO_RETOUCH_BIN`), MCP `tools/list` and `retouch_image` also apply the existing `retouch` pack quarantine omission and `pack_quarantined` structured error path (see [PACKS.md](PACKS.md) and [RETOUCH.md](RETOUCH.md)).
