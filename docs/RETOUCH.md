# Local AI retouch plugins (PLUG-03)

Peekaboo's AI retouch actions (object erase, region inpaint, text edit) run through
a **user-supplied local backend** over a line-JSON protocol. The viewer never
bundles model weights, never links `peekaboo-packs` (M4-04), and never opens a
network socket for retouching.

## Setup

1. Install the optional local adapter (no download, no model):

   ```bash
   bash packs/retouch/build.sh
   ```

2. Point it at a local backend executable that runs entirely on your machine
   (for example a LaMa / local diffusion / Ollama wrapper):

   ```bash
   export PEEKABOO_RETOUCH_BACKEND="/path/to/your-local-backend"
   ```

   Alternatively, set `PEEKABOO_RETOUCH_BIN` to any executable that speaks the
   line-JSON protocol directly, bypassing the adapter. The viewer also looks for
   the newest installed `retouch/<version>/peekaboo-retouch` in the local pack
   store, then `peekaboo-retouch` on `PATH`.

Without a configured backend, the `AI 修复` sidebar section shows a clear hint and
does not attempt any download or network fallback.

## Using the viewer

Open an image, optionally drag a selection on the canvas, then in the `AI 修复`
sidebar section:

- choose `消除` (`erase`), `修复` (`inpaint`) or `改字` (`text_edit`);
- click the prompt box and type a text instruction (`Enter` confirms, `Esc`
  leaves the box);
- click `AI 修复` to start, or `取消` to kill the backend process.

The selection is sent as `[x, y, w, h]` in source pixels (or omitted for the
whole image). Progress lines from the backend (`percent` and `stage`) update the
panel while it runs.

The result is written to a **new PNG beside the source** (`<stem>-retouch.png`,
`<stem>-retouch-2.png`, …) and is never allowed to overwrite an existing file.
Click `打开结果` to open that exported copy in the viewer. The original image,
the canvas and any uncommitted edits are left untouched. If the backend fails,
times out (180 s default) or is cancelled, any partial output is deleted.

## Line-JSON protocol

One request line (viewer → backend stdin):

```json
{"schema_version":1,"id":"retouch-1234-...","op":"retouch","mode":"erase",
 "image":"/abs/source.png","output":"/abs/source-retouch.png",
 "rect":[10,20,30,40],"mask":null,"prompt":"remove the object",
 "width":1000,"height":800}
```

Response lines (backend → viewer stdout, one JSON object per line):

```json
{"schema_version":1,"event":"progress","progress":30,"stage":"masking"}
{"schema_version":1,"event":"progress","progress":90,"stage":"fill"}
{"schema_version":1,"event":"result","output":"/abs/source-retouch.png"}
```

Failure (or a non-zero exit without a result):

```json
{"schema_version":1,"event":"error","error":"backend missing weights"}
```

The `result` path must equal the requested `output`. The viewer validates that
the file is a PNG under 64 MiB before accepting it. Malformed lines, unsupported
events, timeouts, crashes and missing backends produce structured errors naming
the `retouch` pack; repeated crashes quarantine the pack just like OCR
(`peekaboo pack reset retouch` clears quarantine).

## Verification

- `cargo test -p peekaboo-app --locked` covers serialisation, protocol parsing,
  request/output validation, backend discovery, streaming progress, error
  cleanup, timeout and cancellation.
- `python3 dev-loop/audit.py` confirms the viewer stays offline and free of
  model weights or network crates.
