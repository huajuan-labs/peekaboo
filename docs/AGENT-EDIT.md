# Local AI chat-edit agent (PLUG-04)

Peekaboo's `AI 对话改图` sidebar turns a natural-language instruction into a
**structured edit plan**, validated against the real `peekaboo_core` edit stack
before preview or application. The default viewer links no HTTP crate, bundles no
model weights and opens no network connection.

## Setup

1. Install the optional local adapter (no download, no model):

   ```bash
   bash packs/agent/build.sh
   ```

2. Point it at a local LLM backend executable that runs entirely on your machine:

   ```bash
   export PEEKABOO_AGENT_BACKEND="/path/to/your-local-llm-wrapper"
   ```

   Alternatively set `PEEKABOO_AGENT_BIN` to any executable that speaks the
   line-JSON protocol directly, bypassing the adapter. The viewer also looks for
   the newest installed `agent/<version>/peekaboo-agent` in the local pack store,
   then `peekaboo-agent` on `PATH`.

Without a configured backend the sidebar shows a clear hint and makes no network
fallback.

## Using the viewer

Open an image, optionally drag a selection, then in `AI 对话改图`:

- click the instruction box and type a natural-language instruction (`Enter`
  confirms, `Esc` leaves the box);
- click `生成方案` (or `取消` to kill the local process; default timeout 120 s);
- review the explanation and the numbered operation list, then click `应用方案`.

Core edit ops (crop / adjust / mosaic / redact / rotate / flip) are applied as
**one undoable step**: one `撤销` restores the pre-plan canvas. `retouch` actions are staged into
the `AI 修复` panel (mode + prompt) for an explicit second user action. Export
continues to write a new file only (`<stem>-edited.png`); the source is never
modified.

## Line-JSON protocol

One request line (viewer → backend stdin):

```json
{"schema_version":1,"id":"agent-...","op":"plan","instruction":"blur the corner",
 "image":"/abs/source.png","width":1000,"height":800,
 "selection":[10,20,30,40],"current_ops":[]}
```

One plan line (backend → viewer stdout):

```json
{"schema_version":1,"event":"plan","explanation":"pixelate the selected corner",
 "ops":[
   {"kind":"crop","x":0,"y":0,"width":500,"height":400},
   {"kind":"adjust","brightness":10,"contrast":-5,"grayscale":false},
   {"kind":"mosaic","x":10,"y":20,"width":30,"height":40,"block":8},
   {"kind":"redact","x":10,"y":20,"width":30,"height":40,"color":"black"},
   {"kind":"rotate","degrees":90},
   {"kind":"flip","axis":"h"},
   {"kind":"retouch","mode":"erase","prompt":"remove the person"}
 ]}
```

Failure:

```json
{"schema_version":1,"event":"error","error":"local model not configured"}
```

### Validation before preview

Every op is checked against the source dimensions and the `peekaboo_core` edit
stack: `crop`/`mosaic`/`redact` rects must be positive and in bounds; `adjust`
brightness/contrast must be integers in `-100..=100`; `mosaic.block` must be
`2..=128`; `redact.color` must be `black` or `white`; `rotate.degrees` must be
`90`, `180` or `270`; `flip.axis` must be `h`/`horizontal` or `v`/`vertical`;
`retouch.mode` must be
`erase`, `inpaint` or `text_edit` with a prompt ≤ 200 chars; a plan has 1–16 ops
and an explanation ≤ 300 chars. Unknown kinds, out-of-range values and invalid
stacks are rejected with a readable message, leaving the canvas untouched.
Repeated crashes quarantine the pack like OCR (`peekaboo pack reset agent`).

## Verification

- `cargo test -p peekaboo-app --locked` covers request serialisation, plan
  validation, backend discovery, success/error paths, timeout and cancel.
- `python3 dev-loop/audit.py` confirms the viewer stays offline and free of
  model weights or network crates.
