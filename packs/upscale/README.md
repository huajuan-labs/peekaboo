# Local upscale / denoise / deblur sidecar

A standalone local Core Image executable for Peekaboo's on-demand `放大 / 降噪`
panel (M4-02). It performs **no network access**, ships **no model weights**, and
writes a new PNG only after an explicit user click.

Install on macOS:

```bash
bash packs/upscale/build.sh
```

Or point `PEEKABOO_UPSCALE_BIN` at any local executable that speaks the
line-JSON protocol (see `docs/UPSCALE.md`) on macOS, Windows or Linux.

The bundled sidecar uses CPU Core Image filters (`CINoiseReduction`,
`CILanczosScaleTransform`, `CISharpenLuminance`) and reports `"gpu": false`.
`deblur` is a sharpening / unsharp-mask approximation, not a learned AI
deblurring model; user-supplied backends can implement stronger models while the
viewer stays GPU-free and unaware.
