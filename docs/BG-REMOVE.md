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

On any platform, set `PEEKABOO_BGREMOVE_BIN` to a local executable that speaks
the line-JSON protocol below. The viewer also looks for the newest installed
`bgremove/<version>/peekaboo-bgremove` in the local pack store, then
`peekaboo-bgremove` on `PATH`. Without a backend the sidebar shows a clear hint
and never downloads anything.

The bundled sidecar uses Apple Vision `VNGeneratePersonSegmentationRequest`
with `usesCPUOnly = true` on system-provided segmentation, so it works offline
with no shipped weights. It segments people, not arbitrary objects; a custom
local backend can replace it for general matting.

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
- `python3 dev-loop/audit.py` confirms the viewer stays offline and GPU-free.
