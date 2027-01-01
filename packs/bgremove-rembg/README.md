# Offline rembg / U²-Net background-removal pack

Local, CPU-only, offline `bgremove` backend for Peekaboo (AGENT-15). Wraps
[rembg](https://github.com/danielgatis/rembg) (MIT) with U²-Net weights behind the
AGENT-12 sidecar envelope and the M4-03 `remove_bg` GUI wire protocol.

## Install (explicit, no download)

```bash
bash packs/bgremove-rembg/build.sh
# -> <packs-root>/bgremove/0.2.0/peekaboo-bgremove + packs.json entry (sha256 pinned)
```

## Provision the weights once (online, by you)

```bash
mkdir -p "$HOME/.u2net"
curl -L -o "$HOME/.u2net/u2net.onnx" \
  https://github.com/danielgatis/rembg/releases/download/v0.0.0/u2net.onnx
```

Also needed at runtime: the `rembg` Python package (`pip install "rembg[cpu]"`) or a local
`rembg` CLI on `PATH`. Set `PEEKABOO_BGREMOVE_MODEL_DIR` to use another weights directory.
For a custom local backend (no weights required), set `PEEKABOO_BGREMOVE_BACKEND` or pass
`--backend <cmd>` through `PackSpec.args`.

## Model governance

Only `u2net` (default), `u2netp` and `u2net_human_seg` are accepted (`Apache-2.0` weights).
`bria-rmbg` (newer rembg default, paid commercial agreement) and the cloud models
`withoutbg` / `atlascloud` are refused with `invalid_argument`.

## Run

```bash
peekaboo bgremove /abs/in.png --out /abs/new.png --allow-writes
# or via the pack supervisor:
peekaboo pack run bgremove --request '{"op":"cutout","path":"/abs/in.png","params":{"background":"white"}}'
# status (same state reported to MCP `sidecar_status` and the GUI sidebar):
peekaboo pack status bgremove
```

See [docs/REMBG.md](../../docs/REMBG.md) for the full contract, error codes and quarantine
behaviour.
