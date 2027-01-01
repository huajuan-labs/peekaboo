# IOPaint / LaMa semantic sidecar pack (`iopaint-lama`)

Local, offline-capable sidecar pack wrapping [IOPaint](https://github.com/Sanster/IOPaint)
(Apache-2.0 code) with **LaMa** weights for **erase**, **inpaint** and **outpaint** (AGENT-14).
No cloud APIs, no runtime model downloads, and it never overwrites an input image.

- Model identifier: `lama` (LaMa ~200 MB weights).
- Weight licence: `Apache-2.0`; commercial use scope: `allowed` (see `manifest` governance fields below).
- Protocols: AGENT-12 canonical envelope (single JSON object per request, `PackSupervisor` / `peekaboo pack run` compatible) and the GUI/`peekaboo-sidecar` `op: "retouch"` wire protocol (`erase` / `inpaint`).

## Install (explicit, local)

```bash
bash packs/iopaint/build.sh
```

This installs `<packs-root>/iopaint-lama/0.1.0/peekaboo-iopaint` and records it in `packs.json` with its SHA-256 digest and weight-governance fields (`semantic`, `model_id`, `weight_license`, `commercial_use`). You can also install through the CLI using `--from-local` and a manifest file:

```bash
peekaboo pack install iopaint-lama --manifest /path/to/packs.json --from-local packs/iopaint/peekaboo-iopaint.py --allow-writes
```

`peekaboo pack run iopaint-lama --allow-download` never fetches an undeclared URL: this manifest entry omits `url`, so installation is strictly local.

## Provision LaMa weights once (offline afterwards)

IOPaint's `iopaint run` command auto-downloads a model when its local scan finds nothing. Our pack **refuses to launch `iopaint run` unless weights already exist locally** in the model directory (`PEEKABOO_IOPAINT_MODEL_DIR` override, else `~/.cache/iopaint/models`) and sets `HF_HUB_OFFLINE=1` and `TRANSFORMERS_OFFLINE=1` for the child process.

One-time online provisioning of the ~200 MB LaMa weights (into a chosen model dir). IOPaint's `start` command downloads the model into `--model-dir` on startup; start it once while online, wait for the server banner, then stop it (Ctrl-C):

```bash
export PEEKABOO_IOPAINT_MODEL_DIR="$HOME/.cache/iopaint/models"
iopaint start --model=lama --device=cpu --model-dir="$PEEKABOO_IOPAINT_MODEL_DIR"
```

After that one-time step, every pack invocation runs offline on CPU.

Inference itself runs on **CPU** (`--device=cpu`) and stays offline.

## Two ways to run inference locally

1. **Built-in offline IOPaint CLI path** (`iopaint` on `PATH`, or `PEEKABOO_IOPAINT_CLI=/path/to/iopaint`): the pack prepares a mask PNG (or outpaint canvas + border mask in pure stdlib Python) and invokes `iopaint run --model=lama --device=cpu --image=... --mask=... --output=... --model-dir=...`.
2. **Custom local backend command** via `PEEKABOO_IOPAINT_BACKEND` (an executable command, no shell; also how tests and ONNX/llama.cpp/torch custom runtimes plug in without `iopaint` installed):
   ```text
   <backend> <erase|inpaint|outpaint> <prepared-image> <mask-png> <output-png> <params-json>
   ```
   The backend must write a PNG to `<output-png>` and must never modify `<prepared-image>`.

## Use

Via the pack supervisor (`PackSupervisor`, auto idle-shutdown after `idle_secs` = 30 s, M4-06 crash quarantine):

```bash
peekaboo pack run iopaint-lama --request '{"op":"erase","path":"/abs/a.png","region":{"x":10,"y":20,"w":80,"h":60}}'
peekaboo pack run iopaint-lama --request '{"op":"outpaint","path":"/abs/a.png","params":{"expand":{"left":64,"top":64,"right":64,"bottom":64}}}'
```

Via MCP / CLI retouch surface (point `PEEKABOO_RETOUCH_BIN` at the installed script — `peekaboo-sidecar` binary discovery checks `PEEKABOO_RETOUCH_BIN` first):

```bash
export PEEKABOO_RETOUCH_BIN="$(pwd)/packs/iopaint/peekaboo-iopaint.py"   # or installed store path
peekaboo retouch /abs/a.png --mode erase --rect 10,20,80,60 --allow-writes
```

Only `erase` and `inpaint` are exposed on the `retouch` wire protocol (`text_edit` needs a text model, not LaMa); `outpaint` is exposed on the canonical pack envelope.

See [docs/IOPAINT.md](../../docs/IOPAINT.md) for the full contract, error codes and quarantine lifecycle.
