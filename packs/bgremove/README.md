# Local background removal sidecar

A standalone local executable for Peekaboo's on-demand `去除背景` panel (M4-03).
It performs **no network access**, ships **no model weights**, and writes a new
PNG only after an explicit user click.

Install on macOS 11+:

```bash
bash packs/bgremove/build.sh
```

Or point `PEEKABOO_BGREMOVE_BIN` at any local executable that speaks the
line-JSON protocol (see `docs/BG-REMOVE.md`) on macOS, Windows or Linux.

The bundled sidecar uses Apple Vision `VNGeneratePersonSegmentationRequest`
(`usesCPUOnly = true`, `"gpu": false`) and supports `transparent`, `white` and
`black` backgrounds. It is person segmentation from the system framework, not a
general-purpose learned object matting model; other backends can implement
stronger segmentation while the viewer stays GPU-free and unaware.
