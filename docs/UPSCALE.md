# On-demand upscale / denoise / deblur (M4-02)

Peekaboo offers **batch / on-demand only** enhancement. It never promises live
per-frame upscaling: a run starts only after an explicit user click, runs in a
separate local process with progress and cancel, and writes a new PNG beside the
source (`<stem>-denoise.png`, `<stem>-upscale.png`, `<stem>-deblur.png`, or `-2`
suffixes) without ever modifying the source or overwriting an existing file.
The viewer stays GPU-free and unaware of whether the backend uses CPU or GPU.

## Setup

On macOS, build the bundled CPU Core Image sidecar (no download, no model):

```bash
bash packs/upscale/build.sh
```

On Windows 10/11, build the bundled offline GDI+ sidecar (no download, no model):

```powershell
powershell -File packs\upscale-windows\build.ps1
```

On any platform, set `PEEKABOO_UPSCALE_BIN` to a local executable that speaks
the line-JSON protocol below. The viewer also looks for the newest installed
`upscale/<version>/peekaboo-upscale` (`.exe` on Windows) in the local pack
store, then `peekaboo-upscale` (`.exe` on Windows) on `PATH`. Without a backend
the sidebar shows a clear hint and never downloads anything.

### Platform parity (M4-07)

| Platform | Engine | Offline guarantee | Limits |
| --- | --- | --- | --- |
| macOS | CPU Core Image (`CILanczosScaleTransform`, `CINoiseReduction`, `CISharpenLuminance`) | OS framework, no shipped model | `denoise` is a noise-reduction filter; `deblur` is a sharpening approximation |
| Windows 10/11 | .NET Framework GDI+ (`System.Drawing`): `HighQualityBicubic` resample, separable 3×3 Gaussian, unsharp mask | `csc.exe` + OS GDI+, no model weights, no network | Algorithmic enhancement, not ML super-resolution; output capped at 200 MP / 128 MiB |
| Linux | none bundled | — | Fails with `pack_missing` and a clear hint until a local backend is supplied via `PEEKABOO_UPSCALE_BIN` |

## Using the viewer

In the `放大 / 降噪` sidebar section choose `降噪`, `放大 2×` or `去模糊`, then
click `开始处理` (or `取消` to kill the child process; default timeout 180 s).
Progress lines update the panel. On success click `打开结果` to open the new PNG
in the viewer. Errors, timeouts and cancellation delete any partial output and
leave the canvas and source untouched; repeated crashes quarantine the pack
(`peekaboo pack reset upscale`).

## Line-JSON protocol

One request line (viewer → backend stdin):

```json
{"schema_version":1,"id":"upscale-...","op":"enhance","mode":"upscale",
 "scale":2,"image":"/abs/source.png","output":"/abs/source-upscale.png",
 "width":1000,"height":800}
```

`mode` is `denoise`, `upscale` or `deblur`; `scale` is `1..=4` for `upscale` and
`1` otherwise. Response lines (backend → viewer stdout):

```json
{"schema_version":1,"event":"progress","progress":60,"stage":"lanczos"}
{"schema_version":1,"event":"result","output":"/abs/source-upscale.png",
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
  the `upscale` pack through `peekaboo pack install`, asserts `pack status`
  reports it available, then drives `denoise`, `upscale 2×` and `deblur` on a
  deterministic 16×12 PNG fixture and checks the error contract.
- `python3 dev-loop/audit.py` confirms the viewer stays offline and GPU-free.
