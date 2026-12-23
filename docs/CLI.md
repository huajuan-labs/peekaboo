# CLI reference

`peekaboo` is the machine-readable interface. Every capability the GUI gains must appear here as JSON — see [AGENT-NATIVE.md](AGENT-NATIVE.md).

Status: M0/M2 scaffold. Three subcommands exist today, all emitting JSON on stdout; the rest of this page states the contract they already follow and the commands planned for M1–M2.

## Conventions

- **stdout carries data only.** Every subcommand emits JSON by default; `--json` is accepted on any subcommand (before or after the name) and forces single-line compact JSON.
- **stderr carries diagnostics.** On failure the process prints `Error: <message>` to stderr and exits with code 1; stdout stays empty. Structured error JSON is planned (M2).
- **No pixel data is decoded unless the command says so.**
- Exit codes: `0` success, `1` error (missing file, unsupported format, I/O failure).

## Commands

### `peekaboo info <PATH> [--pretty]`

Reads only the image header — width, height, colour type, format, file size — and prints JSON. No pixel data is decoded.

```json
{
  "path": "photo.jpg",
  "format": "Jpeg",
  "width": 4032,
  "height": 3024,
  "color_type": "Rgb8",
  "bytes": 2841932
}
```

| Field | Type | Meaning |
| --- | --- | --- |
| `path` | string | path as given on the command line |
| `format` | string | `Png`, `Jpeg`, … as reported by the decoder |
| `width`, `height` | number | pixels |
| `color_type` | string | `L8`, `La8`, `Rgb8`, `Rgba8`, `L16`, `La16`, `Rgb16`, `Rgba16`, `Rgb32F`, `Rgba32F` |
| `bytes` | number | file size on disk |

`--pretty` pretty-prints the JSON.

Supported formats today: **PNG and JPEG** (Cargo features `png` and `jpeg`; default features are off). Any other format fails with an unsupported-format error until codecs land in M3.

### `peekaboo thumb <PATH> [--size N] [--out PATH] --allow-writes`

Writes a downscaled PNG thumbnail and prints its path as JSON.

- `--size` — longest edge in pixels, default `128`
- `--out` — output path, default `<input stem>_thumb.png` next to the input
- `--allow-writes` — explicit opt-in required; without it `thumb` exits 1 with `Error: write operations require --allow-writes` on stderr and writes nothing. The input file is never overwritten (including via `--out` or a symlink).

JPEG inputs are streamed through a 1 MiB window and decoded at a native reduced IDCT scale (1/2, 1/4 or 1/8) — the most reduced scale whose frame still covers `--size` — then downscaled, so a 50 MP JPEG is never decoded at full resolution and never loaded as one buffer (peak RSS 11.6 MB vs 168.5 MB for a full decode, see [BENCHMARKS.md](BENCHMARKS.md)). PNG still decodes at full size and then downscales; it remains the documented exception to hard rule 1 in [ARCHITECTURE.md](ARCHITECTURE.md) until its codec exposes scaled decoding.

```json
{
  "path": "photo_thumb.png"
}
```

### `peekaboo budget [--profile lean|default|roomy]`

Prints the memory policy as JSON. The caps are enforced by `peekaboo_core::QuotaManager`: every large allocation is reserved against its category cap and the profile total, and exceeding a cap triggers LRU eviction (never swapping). Profiles: `lean` 96 MB (default profile shown below: `default` 140 MB, `roomy` 256 MB). An unknown profile exits 1 with `Error:` on stderr.

```json
{
  "profile": "default",
  "ui_shell_mb": 32,
  "framebuffer_mb": 12,
  "tile_cache_mb": 48,
  "decode_buffers_mb": 24,
  "thumbnail_cache_mb": 12,
  "misc_mb": 12,
  "total_mb": 140,
  "note": "Enforced by peekaboo_core::QuotaManager: every large allocation is reserved against its category cap and the profile total; exceeding a cap triggers LRU eviction, never swapping."
}
```

## Planned commands (M1–M2)

| Command | Purpose |
| --- | --- |
| `peekaboo view <PATH>` | open the GUI |
| `peekaboo list <DIR>` | enumerate images with header-only metadata |
| `peekaboo compare <A> <B>` | metadata and structural diff of two images |
| `peekaboo pick-color <PATH> --at X,Y` | sample a pixel |
| `peekaboo watch <DIR>` | watch-folder pipeline for screenshot-to-agent workflows |

## Compatibility promises we intend to keep

- Field names are stable; changes are additive within a minor version.
- A `schema` version field will be added before 1.0 (not present yet).
- Commands are read-only by default; the only write command is `thumb --allow-writes`, which never overwrites the input file. MCP write tools likewise require `--allow-writes`.
