# Local AI retouch adapter

This pack contains **no model weights** and performs **no network access**. It is a
line-JSON adapter that forwards one retouch request to a local backend you supply
through `PEEKABOO_RETOUCH_BACKEND`.

Install into the local pack store:

```bash
bash packs/retouch/build.sh
```

Then point the adapter at a local executable (for example a LaMa / diffusion /
Ollama wrapper that runs entirely on your machine):

```bash
export PEEKABOO_RETOUCH_BACKEND="/path/to/my-local-backend"
```

The backend receives:

```text
<backend> <image> <output> <mode> <prompt> <rect-json>
```

and must write a PNG to `<output>` without modifying `<image>`. `mode` is one of
`erase`, `inpaint`, `text_edit`; `rect-json` is `[x, y, w, h]` or an empty string.
The adapter also sets `PEEKABOO_RETOUCH_IMAGE`, `PEEKABOO_RETOUCH_OUTPUT`,
`PEEKABOO_RETOUCH_MODE`, `PEEKABOO_RETOUCH_PROMPT` and `PEEKABOO_RETOUCH_RECT`.

Alternatively set `PEEKABOO_RETOUCH_BIN` directly to any executable that speaks
the viewer's line-JSON protocol (see `docs/RETOUCH.md`), bypassing this adapter.
