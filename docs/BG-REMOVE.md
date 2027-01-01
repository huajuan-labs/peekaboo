# On-demand background removal (M4-03)

Peekaboo offers **batch / on-demand only** background removal. It never promises
live per-frame cutouts: a run starts only after an explicit user click, runs in a
separate local process with progress and cancel, and writes a new PNG beside the
source (`<stem>-nobg.png`, `<stem>-nobg-white.png` or `<stem>-nobg-black.png`,
with `-2`, `-3`, … suffixes if those names exist) without ever modifying the
source or overwriting an existing file. The viewer stays GPU-free and unaware of
whether the backend uses CPU or GPU.

## Setup

On macOS 11+, build the bundled CPU Vision sidecar (no download, no model):

```bash
bash packs/bgremove/build.sh
```

On Windows 10/11, build the bundled offline GDI+ sidecar (no download, no model):

```powershell
powershell -File packs\bgremove-windows\build.ps1
```

On any platform (including Linux, where no platform-native backend exists), install the
bundled offline **rembg / U²-Net** sidecar pack (`AGENT-15`, MIT wrapper + Apache-2.0 U²-Net
weights, CPU-only, weights provisioned explicitly by the operator — see [REMBG.md](REMBG.md)):

```bash
bash packs/bgremove-rembg/build.sh
```

It installs the adapter as the newest `bgremove` version
(`bgremove/0.2.0/peekaboo-bgremove`) and records `semantic: true`, `model_id: "u2net"`,
`weight_license: "Apache-2.0"`, `commercial_use: "allowed"` in `packs.json`; because it has a
higher version than the native `0.1.0` entry, discovery picks it on every platform (remove
`bgremove/0.2.0` or set `PEEKABOO_BGREMOVE_BIN` to prefer the native backend). It cuts out
arbitrary foreground objects, not just people, accepts `u2net` / `u2netp` /
`u2net_human_seg`, and refuses `bria-rmbg` (paid commercial weights) and cloud models.

On any platform, set `PEEKABOO_BGREMOVE_BIN` to a local executable that speaks
the line-JSON protocol below. The viewer also looks for the newest installed
`bgremove/<version>/peekaboo-bgremove` (`.exe` on Windows) in the local pack
store, then `peekaboo-bgremove` (`.exe` on Windows) on `PATH`. Without a backend
the sidebar shows a clear hint and never downloads anything.

The macOS sidecar uses Apple Vision `VNGeneratePersonSegmentationRequest`
with `usesCPUOnly = true` on system-provided segmentation, so it works offline
with no shipped weights. It segments people, not arbitrary objects.

### Platform parity (M4-07)

| Platform | Engine | Offline guarantee | Scope |
| --- | --- | --- | --- |
| macOS 11+ | CPU Apple Vision person segmentation (`VNGeneratePersonSegmentationRequest`) | OS framework, no shipped weights | People only, not arbitrary objects |
| Windows 10/11 | .NET Framework GDI+ (`System.Drawing`): border-connected colour flood-fill from the four corner patches with a 2 px feather and configurable `tolerance` (8..128, default 32) | `csc.exe` + OS GDI+, no model weights, no network | Uniform / studio-like backdrops only; **not** ML person segmentation. Supply a local backend via `PEEKABOO_BGREMOVE_BIN` for general matting |
| All platforms (incl. Linux) | `packs/bgremove-rembg` — rembg (MIT) + U²-Net ONNX weights (Apache-2.0), `CPUExecutionProvider` | Weights provisioned once by the operator; `U2NET_HOME` points at local weights, `HF_HUB_OFFLINE=1` and `TRANSFORMERS_OFFLINE=1` at runtime; never downloads | General foreground objects (U²-Net saliency), transparent / white / black / `#RRGGBB` background |
| Linux | none bundled | — | Fails with `pack_missing` and a clear hint until a local backend is supplied via `PEEKABOO_BGREMOVE_BIN` |

## Using the viewer

In the `去除背景` sidebar section choose `透明`, `白底` or `黑底`, then click
`去除背景` (or `取消` to kill the child process; default timeout 180 s).
Progress lines update the panel. On success click `打开结果` to open the new PNG
in the viewer. Errors, timeouts and cancellation delete any partial output and
leave the canvas and source untouched; repeated crashes quarantine the pack
(`peekaboo pack reset bgremove`).

## Line-JSON protocol

One request line (viewer → backend stdin):

```json
{"schema_version":1,"id":"bgremove-...","op":"remove_bg",
 "image":"/abs/source.png","output":"/abs/source-nobg.png",
 "background":"transparent","width":1000,"height":800}
```

`background` is `transparent`, `white` or `black`. Response lines
(backend → viewer stdout):

```json
{"schema_version":1,"event":"progress","progress":70,"stage":"composite"}
{"schema_version":1,"event":"result","output":"/abs/source-nobg.png",
 "wall_ms":1234,"gpu":false,"input_bytes":100000,"output_bytes":240000}
```

Failure: `{"schema_version":1,"event":"error","error":"..."}` or a non-zero
exit without a result. The `result` path must equal the requested `output`, and
the file must be a PNG under 128 MiB. `wall_ms`, `gpu`, `input_bytes` and
`output_bytes` are surfaced in the sidebar and recorded for the first successful
run in `docs/BENCHMARKS.md`.

## Verification

- `cargo test -p peekaboo-app --locked` covers protocol parsing, validation,
  backend discovery, progress/metrics, error cleanup, timeout and cancellation.
- `powershell -File packs\windows-ai-smoke.ps1` (Windows CI) builds and installs
  the `bgremove` pack through `peekaboo pack install`, asserts `pack status`
  reports it available, then drives `transparent`, `white` and `black` fills on
  a deterministic 16×12 PNG fixture (blue border, red centre) and verifies the
  cutout alpha and preserved foreground pixels.
- `python3 dev-loop/audit.py` confirms the viewer stays offline and GPU-free.
