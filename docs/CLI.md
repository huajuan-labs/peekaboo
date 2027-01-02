# CLI reference

`peekaboo` is the machine-readable interface. Every capability the GUI gains must appear here as JSON — see [AGENT-NATIVE.md](AGENT-NATIVE.md).

Status: M0/M1/M2/M3/M4. Nineteen subcommands exist today, all emitting JSON on stdout with a `schema_version` field.

## Conventions

- **stdout carries data only.** Every subcommand emits JSON by default; `--json` is accepted on any subcommand (before or after the name) and forces single-line compact JSON.
- **Every JSON object carries `schema_version` (currently `1`).** Field names are stable; changes are additive within a minor version. The shared header metadata object is [Image Info Schema v1](#image-info-schema-v1) (`peekaboo-image-info-v1`), defined once in `peekaboo-core::info_schema` and emitted identically by `peekaboo info`, MCP `image_info` and index L1 records; the GUI info sidebar renders the same object. Adding fields bumps the minor version (`1.1`, `1.2`, …); removing or renaming fields bumps the major version (`2.0`) and is listed in [CHANGELOG.md](../CHANGELOG.md).
- **Legacy `ImageInfo` objects** (flat `width`, `height`, `color_type`, `bytes`) remain in `compare`, `watch` and `prepare` payloads for compatibility; they are not part of Image Info Schema v1.
- **stderr carries diagnostics as structured error JSON.** On a runtime failure the process prints `{"schema_version":1,"error":{"code":"<code>","message":"<text>"}}` to stderr and exits with code 1; stdout stays empty. Argument-parse errors from clap exit 2 with plain text.
  - Error codes: `invalid_argument`, `write_denied`, `io_error`, `limit_error`, `unsupported_format`, `decode_error`, `unsupported_input`, `download_error`, `pack_not_found`, `pack_missing`, `pack_download_error`, `pack_quarantined`, `pack_digest_mismatch`, `pack_unsupported`, `pack_error`, `error` (fallback).
- **Scoped write permissions (AGENT-03).** Host-level `--scope <DIR>` (repeatable) restricts write targets (`--out`, `--to`) to canonicalised directories, refusing `..` traversal with structured `write_denied`. `peekaboo-mcp` additionally accepts `--allow-tool <NAME>` to enable specific write tools and filters `tools/list` to the effective permission set.
- **Explicit opt-in URL input (AGENT-02).** Host-level `--allow-download` enables fetching an `http(s)://` image URL into a bounded temporary file (default cap 64 MiB via `--max-download-bytes`, 10 s timeout) before any subcommand operates on it; the same flag exists on `peekaboo-mcp`. Without it, a URL argument fails with structured `unsupported_input` and makes no network call. `peekaboo-core` stays network-free; the usual host-download-then-local-path alternative needs no flag.
  - `unsupported_format` errors also carry `"format"` (e.g. `"HEIC"`).
- **No pixel data is decoded unless the command says so.** `info`, `list`, `budget` and `scan` at L0/L1 are header-only; `compare` and `pick-color` stream non-interlaced PNG and baseline JPEG bands through `RowStream` under `DecodeLimits` and `QuotaManager` `decode_buffers` reservations. `scan` decodes pixels only when its opt-in L2 layer is requested (JPEG scaled IDCT; PNG full decode is the one documented exception to hard rule 1).
- **Memory profile on pixel commands:** `compare`, `pick-color`, `histogram`, `thumb` and `batch` accept `--profile lean|default|roomy`, or `PEEKABOO_PROFILE` when the flag is omitted (`--profile` wins over the env var; default is `default`). An unknown name exits 1 with `invalid_argument` naming the offending value and source (`--profile` or `PEEKABOO_PROFILE`). Errors from profile-aware operations append `(profile '<name>')` to the message while keeping their normal machine code (`io_error`, `limit_error`, `decode_error`, or `error` for `pick-color` out-of-bounds); `batch --allow-writes` / `batch --apply` / `batch --resume` item error details and the summary error name the profile too.
- Exit codes: `0` success, `1` runtime error, `2` usage/argument error.

## Commands

### `peekaboo info <PATH> [--pretty]`

Reads only the image header (bounded by `L1_HEADER_BYTES`) and prints an [Image Info Schema v1](#image-info-schema-v1) JSON object. No pixel data is decoded.

```json
{
  "schema_version": 1,
  "path": "photo.jpg",
  "format": "Jpeg",
  "dimensions": {
    "raw": {"width": 4032, "height": 3024},
    "display": {"width": 3024, "height": 4032}
  },
  "orientation": 6,
  "color": {
    "space": null,
    "icc_present": null,
    "icc_name": null,
    "wide_gamut": null,
    "hdr": null,
    "transfer": null,
    "bits_per_channel": 8
  },
  "alpha": false,
  "frames": {"count": 1, "loop": null},
  "dpi": null,
  "exif": {"make": "Acme", "orientation": 6},
  "fingerprint": {"size": 2841932, "mtime_ns": 1760000000000000000}
}
```

`--pretty` pretty-prints the JSON.

### Image Info Schema v1

Defined once in `peekaboo-core::info_schema` (`IMAGE_INFO_SCHEMA_NAME = "peekaboo-image-info-v1"`, `IMAGE_INFO_SCHEMA_VERSION = 1`). CLI `peekaboo info`, MCP `image_info`, index L1 `info_v1` records and the GUI info sidebar all read this object, so they cannot drift on key names or values; `crates/peekaboo-cli/tests/info_schema_parity.rs` asserts byte-for-byte JSON equality across those surfaces for a fixture set (RGB PNG, RGBA PNG, oriented JPEG, plain JPEG and PNG with embedded Display P3 ICC).

| Field | Type | Meaning |
| --- | --- | --- |
| `schema_version` | number | schema major version (`1`) |
| `path` | string | path as given on the command line |
| `format` | string | `Png`, `Jpeg`, … as reported by the header decoder |
| `dimensions.raw` | object | `{width, height}` encoded in the file before EXIF orientation |
| `dimensions.display` | object | `{width, height}` after EXIF orientation (5–8 swap axes) |
| `orientation` | number \| null | raw EXIF Orientation tag (1–8), `null` when absent |
| `color` | object | `space`, `icc_present`, `icc_name`, `wide_gamut`, `hdr`, `transfer` parsed from the embedded ICC profile (PNG `iCCP` / JPEG `APP2`, header-only, ICC v2 `desc` and v4 `mluc`; `null` when untagged or absent) plus `bits_per_channel` derived from the header's colour type (M3-04) |
| `alpha` | boolean | whether the decoded colour type carries an alpha channel |
| `frames` | object | `{count, loop}`; `count` is `1` for still JPEG/PNG, `loop` is `null` for still images |
| `dpi` | object \| null | `{x, y}` from EXIF resolution tags when present, otherwise `null` |
| `exif` | object \| null | subset with `capture_time`, `make`, `model`, `orientation`; `null` when none are present (full EXIF is available via `peekaboo exif` / MCP `exif`) |
| `fingerprint` | object | `{size, mtime_ns}` file size and modification time in nanoseconds since the UNIX epoch |

**Versioning rule:** adding fields bumps the minor version (`1.1`, `1.2`, …); removing or renaming fields bumps the major version (`2.0`) and is recorded in [CHANGELOG.md](../CHANGELOG.md). Field names are stable within a major version. The `color` block is part of v1; its ICC/HDR fields are populated from the bounded header buffer and remain `null` when the property is absent.

Supported formats today: **PNG and JPEG** (Cargo features `png` and `jpeg`; default features are off). Other formats fail with `decode_error`; files recognised as an optional format family (HEIC, AVIF, JPEG XL, PSD/PSB, RAW) fail with `unsupported_format` (see [`peekaboo formats`](#peekaboo-formats---pretty)).

Optional codec host route (M3-05): before dispatching, the CLI checks whether an
image argument is an optional format family supported by a locally installed codec
backend. Discovery order is `PEEKABOO_CODEC_BIN`, an installed platform decoder
shim (`platform-codec`, macOS ImageIO / Windows WIC), the pure-Rust `codec` pack,
then `peekaboo-codec` on `PATH`; each candidate must answer a runtime `ping`
capability probe. Supported files are transcoded to a bounded temporary PNG proxy
(50 MP default `max_pixels`, 128 MiB output cap, 180 s timeout, deleted on exit),
and the original path, format label and header dimensions are restored in JSON
output. Pixel results therefore describe the bounded proxy rather than raw camera
pixels; the source file is never modified. A backend failure returns
`decode_error` naming the pack; a format with no supporting backend keeps the
plain `unsupported_format` error. No codec is linked into the binary and nothing
is downloaded. See [CODECS.md](CODECS.md).

### `peekaboo formats [--pretty]`

Reports the built-in and optional image format families with their decoder route and availability. No pixel data is decoded and no OS codec or pack is invoked; `available` reflects the local pack store as a runtime capability report (FMT-05): a family provided by an installed available pack reads `decoder: "pack"`, `available: true` with no hint, while without the pack it reads `decoder: "optional"`, `available: false` with an install hint.

```json
{
  "platform": "windows",
  "formats": [
    {"format": "JPEG", "extensions": ["jpg", "jpeg"], "decoder": "builtin", "available": true},
    {"format": "PNG", "extensions": ["png"], "decoder": "builtin", "available": true},
    {"format": "HEIC", "extensions": ["heic", "heif"], "decoder": "optional", "available": false, "hint": "HEIC/HEIF is not decoded by this build; …"}
  ],
  "schema_version": 1
}
```

| Field | Type | Meaning |
| --- | --- | --- |
| `platform` | string | `std::env::consts::OS` (`windows`, `macos`, `linux`) |
| `formats[].format` | string | family name: `JPEG`, `PNG`, `HEIC`, `AVIF`, `JPEG XL`, `PSD/PSB`, `RAW` |
| `formats[].extensions` | array | lowercase extensions without the dot |
| `formats[].decoder` | string | `builtin`, `optional` (OS codec or sidecar pack not installed), or `pack` (provided by an installed available pack) |
| `formats[].available` | bool | whether this build can decode the format right now (including installed packs) |
| `formats[].hint` | string | present only when unavailable: where a decoder can come from |

Files in an optional family are detected by magic bytes and fail with:

```json
{"schema_version":1,"error":{"code":"unsupported_format","message":"unsupported format HEIC: …","format":"HEIC"}}
```

See [CODECS.md](CODECS.md) for the byte signatures and the codec selection rationale.

### `peekaboo list <DIR> [--sort natural|name-bytes|mtime|captured|size|pixels] [--pretty]`

Enumerates a directory and prints header-only metadata for each readable image as a JSON array under `images`; unreadable entries are skipped. No pixel data is decoded. The default `natural` order uses the single deterministic `peekaboo-natural-v1` comparator shared by the thumbnail strip, layered scan and MCP `list_images` (BRW-03): numeric runs compare by value with leading zeros ignored and shorter-run tie-break (`img2` < `img02` < `img10`), ASCII letters compare case-insensitively with a code-point tie-break, the extension is compared last, and non-ASCII compares by code point with no locale/ICU dependence.

`--sort` also accepts `name-bytes` (raw path bytes), `mtime`, `captured` (EXIF `DateTimeOriginal` → `DateTimeDigitized` → `DateTime`; entries without EXIF fall back to mtime and the response marks `"sort_fallback": "mtime"`), `size` and `pixels` (width × height). Ties always break deterministically by `natural` order (or path bytes for `name-bytes`). An invalid `--sort` returns `invalid_argument`.

```json
{
  "images": [ { "path": "a.png", "format": "Png", "width": 4032, "height": 3024, "color_type": "Rgb8", "bytes": 2841932 } ],
  "sort": "natural",
  "order_id": "peekaboo-natural-v1",
  "schema_version": 1
}
```

### `peekaboo compare <A> <B> [--region X,Y,W,H] [--profile lean|default|roomy]`

Read-only comparison: header metadata differences plus a structural pixel diff (`PixelDiff`: `total_pixels`, `changed_pixels`, `changed_ratio`, `max_channel_delta`, `mean_abs_delta`, `changed_bbox`) when both images have the same dimensions. Pixel diffing streams both files band-by-band via `RowStream` (two band buffers in `decode_buffers`, never two full frames); interlaced PNG / progressive JPEG fall back to `decode_limited`. `changed_bbox` is the absolute source-pixel bounding box of all differing pixels (`{x, y, w, h}` after EXIF orientation normalisation), accumulated during the same streaming pass with no extra decode or full-frame allocation; it is `null` when the compared area is identical or the dimensions differ.

`--region X,Y,W,H` (integers in display-oriented source pixels after EXIF orientation normalisation, `w,h ≥ 1`) restricts the pixel diff to that rectangle: streaming skips rows outside the region, compares only the covering columns, and stops after the region's last row. The region is validated against both images; a non-positive or out-of-bounds region returns a structured `invalid_argument` error and is never clamped. With a region, `pixels.total_pixels` is the region area and `identical` means every pixel inside the region is equal. `region` in the result is the region actually used (the whole image when `--region` is omitted; `null` only when dimensions differ and no region was requested).

```json
{
  "a": { "...": "ImageInfo for A" },
  "b": { "...": "ImageInfo for B" },
  "region": { "x": 0, "y": 0, "w": 32, "h": 24 },
  "same_format": true,
  "same_dimensions": true,
  "same_color_type": true,
  "same_bytes": true,
  "metadata_equal": true,
  "pixels": { "total_pixels": 768, "changed_pixels": 0, "changed_ratio": 0.0, "max_channel_delta": 0, "mean_abs_delta": 0.0, "changed_bbox": null },
  "identical": true,
  "schema_version": 1
}
```

`pixels` is `null` when dimensions differ; `identical` is true only for equal dimensions and identical RGBA pixels in the compared region. `changed_bbox` is `null` when `identical` is true; otherwise it is the minimal `{x, y, w, h}` rectangle covering every differing pixel in display-oriented source coordinates (when `--region` is given, those coordinates are still absolute source pixels, not region-relative).

### `peekaboo pick-color <PATH> --at X,Y [--region X,Y,W,H] [--profile lean|default|roomy] [--color-space raw|srgb] [--rendering-intent relative-colorimetric|perceptual]`

Samples one pixel by streaming forward through `RowStream` up to the band containing row `y` and stopping immediately after that band (no full-frame allocation on non-interlaced PNG or baseline JPEG; bands before the target band are discarded). Out-of-bounds `X,Y` is checked against header dimensions before any band is decoded and returns machine code `error` naming the profile when selected via `--profile`. Interlaced PNG / progressive JPEG fall back to `decode_limited`. `--at` takes 0-based `X,Y` coordinates in display-oriented source pixels.

`--region X,Y,W,H` constrains the read to a source-pixel rectangle (`w,h ≥ 1` after EXIF orientation normalisation): `--at` remains in absolute display coordinates and must lie inside the region. A point outside the region, or a non-positive / out-of-bounds region, returns a structured `invalid_argument` error and is never clamped. The result reports the region actually used (`region`, the whole image when `--region` is omitted).

```json
{
  "x": 5,
  "y": 7,
  "region": { "x": 0, "y": 0, "w": 32, "h": 24 },
  "r": 10,
  "g": 20,
  "b": 30,
  "a": 255,
  "hex": "#0a141e",
  "color_space": "raw",
  "color_unmanaged": false,
  "rendering_intent": "relative-colorimetric",
  "schema_version": 1
}
```

`--color-space raw` (default) keeps the decoded values and numeric outputs unchanged; `srgb` normalises matrix + TRC ICC profiles (sRGB, Display P3, Adobe RGB at 8 and 16 bit) to sRGB before reporting `r`/`g`/`b`/`hex`, and sets `color_space` to `srgb`, `display-p3`, `adobe-rgb` or `rgb-icc`. Unsupported profiles (HDR/PQ/HLG, CMYK/grey, non-matrix TRC) return the raw values with `color_unmanaged: true` and `color_space: "unmanaged"` instead of wrong numbers. An unknown value returns `invalid_argument`.

`--rendering-intent relative-colorimetric|perceptual` (M3-11) selects the ICC rendering intent applied when `srgb` normalisation is active, and is reported in the result as `rendering_intent`. Relative colorimetric is the default and preserves the pre-M3-11 numbers byte for byte; perceptual applies the shared saturation-weighted soft gamut shoulder so clipped chromatic values roll off smoothly while neutral whites stay unchanged. An unknown intent returns `invalid_argument`.

### `peekaboo inspect <PATH> --at X,Y [--size N] [--channel rgb|r|g|b|a|luma] [--region X,Y,W,H] [--profile lean|default|roomy] [--pretty]`

Samples the source-pixel grid the GUI magnifier shows (`L`) around display-oriented source pixel `--at X,Y`, and reports the centre pixel plus the channel-isolated grid — the CLI/JSON equivalent of the GUI magnifier, pixel grid and channel view (`VIEW-02`).

- `--size N` — odd grid edge in source pixels, default `15`, range `1..=33` (an even value is rounded down to the nearest odd edge)
- `--channel` — `rgb` (default, unmodified), `r`, `g`, `b`, `a` (alpha), `luma` (Rec.601, same integer formula as `histogram`); aliases `red` / `green` / `blue` / `alpha` / `luminance` are accepted case-insensitively
- `--region X,Y,W,H` — constrains the sampled window to this source rectangle; `--at` must lie inside it. Out-of-image or out-of-region coordinates, an unknown channel and a size outside `1..=33` return a structured `invalid_argument` error and are never clamped
- The grid is centred on `--at` and clipped to the image / region bounds, so `grid` reports the window actually read; only the grid window is decoded through the bounded region reader (streaming bands for PNG / baseline JPEG), never a full frame. `pixel.rgba` / `pixel.hex` are the raw centre pixel; `pixel.isolated` and every entry of `pixels` (row-major, `grid.width * grid.height`) have the channel applied.

```json
{
  "path": "photo.png",
  "image": { "width": 8, "height": 8 },
  "at": { "x": 3, "y": 4 },
  "grid": { "x": 2, "y": 3, "width": 3, "height": 3 },
  "channel": "g",
  "pixel": {
    "x": 3,
    "y": 4,
    "rgba": [200, 100, 50, 255],
    "hex": "#c86432",
    "isolated": [100, 100, 100, 255]
  },
  "pixels": [[100, 100, 100, 255], "… 9 entries total"],
  "schema_version": 1
}
```

### `peekaboo thumb <PATH> [--size N] [--out PATH] [--region X,Y,W,H] [--profile lean|default|roomy] [--strip-metadata true|false] [--keep-icc] --allow-writes`

Writes a downscaled thumbnail (PNG by default, or PNG/JPEG from `--out`'s extension) and prints its path as JSON.

- `--size` — longest edge in pixels, default `128`
- `--out` — output path, default `<input stem>_thumb.png` next to the input
- `--region X,Y,W,H` — crop to this source-pixel rectangle (display-oriented, `w,h ≥ 1`) before scaling; target dimensions derive from the region. PNG and baseline JPEG stream bands and accumulate only covering rows/columns; other inputs crop after `decode_limited`. Non-positive or out-of-bounds regions return a structured `invalid_argument` error before anything is written.
- `--strip-metadata` — default `true`: drops EXIF (including GPS), XMP, IPTC and ICC metadata on re-encode. Pass `--strip-metadata false` to keep the source EXIF block (PNG eXIf / JPEG APP1); fails with a runtime error if the source has no EXIF block. Pixel values and dimensions are never altered by metadata handling.
- `--keep-icc` — explicitly preserves the source ICC colour profile (PNG iCCP / JPEG APP2); fails with a runtime error if the source has no ICC profile.
- `--allow-writes` — explicit opt-in required; without it `thumb` exits 1 with a `write_denied` structured error on stderr and writes nothing. The input file is never overwritten (including via `--out` or a symlink).

JPEG inputs are streamed through a 1 MiB window and decoded at a native reduced IDCT scale (1/2, 1/4 or 1/8) — the most reduced scale whose frame still covers `--size` — then downscaled, so a 50 MP JPEG is never decoded at full resolution and never loaded as one buffer (peak RSS 11.6 MB vs 168.5 MB for a full decode, see [BENCHMARKS.md](BENCHMARKS.md)). Non-interlaced PNG inputs stream through `RowStream` and downscale with a two-pass box filter whose f32 accumulators (`th*tw*4` sums plus one `tw*4` row) are reserved in `decode_buffers`, so 50 MP PNG thumbnails do not allocate a full RGBA frame either; Adam7 interlaced PNG falls back to `decode_limited`.

```json
{
  "path": "photo_thumb.png",
  "region": { "x": 0, "y": 0, "w": 64, "h": 48 },
  "schema_version": 1
}
```

`region` reports the region actually used (the whole image when `--region` is omitted).

### `peekaboo watch <DIR> [--interval MS] [--once] [--max-events N] [--timeout MS]`

Read-only foreground folder watcher for screenshot-to-agent pipelines. Polls `<DIR>` and emits a
newline-delimited JSON event per discovered image (header-only, no pixel decode), flushing stdout
after each event. No background threads, child processes or daemons: on SIGINT/SIGTERM or when
`--max-events` / `--timeout` is reached the process exits cleanly with code 0.

- On startup emits `{"event":"ready","dir":…,"existing":N,"schema_version":1}` with the current
  image count, then emits `image` events carrying typed metadata (AGENT-08):

  ```json
  {"event":"image","event_type":"created","event_id":"9f2c…-000001","timestamp":"2027-01-01T02:30:00.123Z","timestamp_ms":1798763400123,"image":{"path":"…","format":"png","width":16,"height":12,"color_type":"Rgb8","bytes":123},"schema_version":1}
  ```

- **Typed fields and backward compatibility.** `event_type` is `"created"`, `"modified"` or
  `"deleted"` (computed by diffing `(size, mtime_ns)` fingerprints against the previous snapshot).
  `event_id` is a stream-unique deterministic string `<fnv1a64(path) hex>-<sequence:06>`.
  `timestamp` is RFC 3339 UTC and `timestamp_ms` is Unix epoch milliseconds. `event` stays `"image"`,
  `image` stays the header-only `ImageInfo` object (last known header info for `deleted` events, no
  pixel decode), and `schema_version` stays `1`: existing consumers that match `event == "image"`
  and ignore extra fields are unaffected.
- **Polling cost.** Files whose `(size, mtime_ns)` fingerprint is unchanged are never reopened or
  re-inspected — only a directory-entry metadata stat is read. Files whose header is still being
  written are retried on the next tick rather than producing a false `deleted` event. The loop sleeps
  between ticks (never past the remaining `--timeout` budget) and runs in the foreground with no
  threads, daemons or child processes.
- `--interval MS` — poll interval, default `500` ms (minimum 10 ms).
- `--once` — skip the baseline, emit current images as `event_type: "created"` `image` events and exit.
- `--max-events N` — exit after emitting `N` `image` events of any `event_type`.
- `--timeout MS` — exit after `MS` milliseconds.

### `peekaboo scan <ROOT>... [--layers l0,l1,l2] [--include PATTERN]... [--exclude PATTERN]... [--no-default-excludes] [--no-recursive] [--threads N] [--queue-capacity N] [--thumb-workers N] [--thumb-size N] [--profile lean|default|roomy] [--pretty]`

Layered offline scan of user-named roots (VIEWING §9.1). Read-only and foreground only: at least one `ROOT` is required (there is no default root and no whole-disk scan), there is no filesystem watcher and no daemon. Layers:

| Layer | Reads | Produces |
| --- | --- | --- |
| **L0** | directory entries only — no file is opened | `path`, `size`, `mtime_ns` |
| **L1** | one bounded header buffer per file (at most 128 KiB; the same header-only reader as `core::inspect`, EXIF parsed from the buffer by `read_exif`'s parser, and the M3-06 magic sniffer) | `format`, display `width` / `height`, `color_type`, key EXIF (capture time, camera, orientation), optional-family flag — **no pixel data** |
| **L2** | thumbnails (`thumbnail_rgba`) on a bounded worker pool, each decode under `DecodeLimits::for_profile` and a `thumbnail_cache` quota reservation | thumbnail `width`, `height` and RGBA byte count; JPEG uses scaled IDCT, PNG full decode is the documented exception |

Default layers are `l0,l1`. `--layers` takes comma-separated `l0`, `l1`, `l2`; any layer can be re-run on its own (L1/L2 still use L0 discovery) and L2 does not wait for L1. The core API (`peekaboo_core::LayeredScan`) streams `ScanEvent`s over bounded `mpsc::sync_channel`s; `LayeredScan::resume(options, &previous_report)` skips header reads and thumbnail decodes whose `(path, size, mtime_ns)` fingerprint is unchanged (`force: true` redoes everything).

Traversal is parallel (`--threads`, default at most 4) with bounded queues (`--queue-capacity`, default 64). By default hidden names (leading `.`), system directories (`System Volume Information`, `lost+found`, `.Spotlight-V100`, …) and recycle-bin directories (`$RECYCLE.BIN`, `.Trash`, `#recycle`, …) are skipped; `--no-default-excludes` disables that. `--no-recursive` lists only direct children. Symlinks are never followed. Only supported image extensions are listed; other files are counted as `unsupported_extension` and never opened.

`--include` and `--exclude` are repeatable, case-insensitive `*` / `?` wildcards matched against the entry name and the root-relative `/`-separated path. Excluded directories are pruned; a non-empty include list keeps only matching files.

```json
{
  "roots": ["photos"],
  "entries": [
    {
      "path": "photos/a.png",
      "size": 1820,
      "mtime_ns": 1766592000000000000,
      "l1": {"format": "Png", "width": 64, "height": 48, "color_type": "Rgb8"},
      "l2": {"width": 16, "height": 12, "bytes": 768}
    },
    {
      "path": "photos/broken.png",
      "size": 12,
      "mtime_ns": 1766592000000000000,
      "l1": {"error": "The image format could not be determined"}
    }
  ],
  "stats": {
    "profile": "default",
    "layers": ["l0", "l1", "l2"],
    "files": 2,
    "bytes": 1832,
    "dirs": 1,
    "skipped": {
      "hidden": 1, "system_dir": 0, "recycle_dir": 0, "excluded": 0,
      "not_included": 0, "unsupported_extension": 1, "symlink": 0,
      "not_recursive": 0, "other": 0, "unreadable": 0, "invalid_name": 0
    },
    "resumed_l1": 0, "resumed_l2": 0, "l1_errors": 1, "l2_errors": 0,
    "elapsed_ms": {"l0": 1, "l1": 2, "l2": 5, "total": 5}
  },
  "schema_version": 1
}
```

- `entries` is sorted by path. `l1` is omitted when L1 was not run and `l2` when L2 was not run; L2 pixels are never serialized.
- A per-file header or thumbnail failure is recorded in `l1.error` / `l2.error` and counted in `l1_errors` / `l2_errors`; the scan continues. A corrupt image is still listed at L0.
- Optional-family files (HEIC, AVIF, JPEG XL, RAW) get `l1.format` naming the family and `"optional": true` with no dimensions; no OS codec or pack is invoked.
- `stats.elapsed_ms` is wall time in milliseconds from scan start until each layer finished (`0` for layers not requested).
- `--pretty` pretty-prints the JSON; `--json` (global flag) forces compact single-line JSON.
- Exit codes: `0` success; `1` runtime error — `invalid_argument` when no root is given, for an unknown `--layers` value, unknown profile, non-directory root or out-of-range `--thumb-size` / worker counts; `io_error` when a root cannot be read; `2` clap usage error.

### `peekaboo index refresh <ROOT>... [--index PATH] [--layers l0,l1] [--compact] [--pretty]` / `peekaboo index stats [--index PATH] [--pretty]`

Explicit foreground index maintenance (IDX-02, VIEWING §9.2). The index is a **rebuildable cache** in the platform cache directory (`<cache>/index.jsonl`, overridable with `--index` or `PEEKABOO_CACHE_DIR`); deleting it loses no user data and never modifies, moves or renames any user file. No watcher, no daemon, no network.

Storage is a single atomic JSONL snapshot: a header line (`schema_version: 2`, `format: "peekaboo-index-jsonl-v1"`, `roots`; v2 adds the optional `phash` field) followed by one JSON line per record (`path`, `size`, `mtime_ns`, optional `l1`, optional `phash`, `tombstone`). `serde_json` is already a core dependency, so this adds **zero crates** and keeps the GUI under its ≤ 4.0 MiB gate. `save` writes a sibling temp file and atomically renames it, so a partially written index is never read as valid; `open` validates the header and every line and returns structured `invalid_argument` on a truncated or corrupt file.

`refresh` hands live `(path, size, mtime_ns)` fingerprints to `LayeredScan::resume`, so unchanged files reuse their L1 result without being reopened. Changed files are re-read at L1; missing paths become tombstones (`tombstone: true`, `l1` cleared), and reappearing paths are revived. The named roots are authoritative on every refresh — pass all roots you want indexed. `--compact` drops tombstones before refreshing. Full-content hashes are never computed (the optional bounded perceptual hash comes from `peekaboo index hashes` below).

```json
{
  "index": "/Users/me/Library/Caches/Peekaboo/index.jsonl",
  "schema_version": 1,
  "live": 2,
  "tombstones": 1,
  "inserted": 0, "updated": 1, "unchanged": 1, "deleted": 1, "revived": 0,
  "bytes_written": 1842,
  "stats": {"profile": "default", "layers": ["l0", "l1"], "files": 2, "resumed_l1": 1, "elapsed_ms": {"l0": 1, "l1": 2, "l2": 0, "total": 2}}
}
```

`stats` reports `format`, `roots`, `live`, `tombstones` and on-disk `bytes` without modifying anything. Exit codes: `0` success; `1` runtime error (`invalid_argument` for a corrupt index or invalid options, `io_error` for an unreadable index path, or the underlying scan error code); `2` clap usage error.

### `peekaboo index hashes [ROOT]... [--index PATH] [--layers l0,l1] [--profile ...] [--compact] [--pretty]`

Fills in a bounded **perceptual hash** (AGENT-06) for every live index record that lacks one. The hash is a 64-bit difference hash (dHash) computed through the existing bounded thumbnail pipeline (decode limited by the active memory profile, a 9×8 downscale, EXIF orientation normalised once) and stored on the record as 16 lowercase hex characters. Hashes are computed one file at a time, so peak memory stays inside the profile budget and no full-resolution decode happens; unreadable files are skipped, not fatal. Unchanged `(path, size, mtime_ns)` fingerprints keep their stored hash across refreshes, so repeated runs only pay for new or changed files. Optional positional roots run an incremental `refresh` first so new files enter the index before hashing. Pure read over image files: only the rebuildable index file is written.

```json
{"index": "/Users/me/Library/Caches/Peekaboo/index.jsonl", "computed": 3, "hashed": 3, "live": 3, "refreshed": true, "bytes_written": 1850, "schema_version": 1}
```

The stored hashes power the read-only MCP tools `find_similar` and `find_duplicates` (see [AGENT-NATIVE.md](AGENT-NATIVE.md)). Exit codes: `0` success; `1` runtime error (`invalid_argument` for a corrupt index or invalid options); `2` clap usage error.

### `peekaboo index groups [--by directory|capture-date|format|resolution|camera|tags] [--index PATH] [--pretty]`

Groups live index records (IDX-04, VIEWING §9.4). The default axis is `directory`: the folder an image already lives in. The other axes are overlays that never move a file: `capture-date` (EXIF capture date `YYYY-MM-DD`, falling back to the UTC mtime date), `format`, `resolution` (`WxH`), `camera` (EXIF make/model) and `tags` (collection names containing the path; `untagged` for the rest). Records without a value land in the `unknown` group. Each group reports `key`, `count`, `bytes` and `overlays` (`capture_date_min` / `capture_date_max` plus `formats`, `resolutions`, `cameras` and `tags` histograms). `index` in the output is the index file used; an unknown axis returns structured `invalid_argument`. Pure read: no user file is modified, moved or renamed.

```json
{"index": "/Users/me/Library/Caches/Peekaboo/index.jsonl", "by": "directory", "total": 3, "total_bytes": 350,
 "groups": [{"key": "/Users/me/Photos/a", "count": 2, "bytes": 150,
             "overlays": {"capture_date_min": "2024-05-02", "capture_date_max": "2024-05-06",
                          "formats": {"Png": 2}, "resolutions": {"12x8": 2}, "cameras": {"Acme Cam1": 1, "unknown": 1}, "tags": {"fav": 1}}}],
 "schema_version": 1}
```

### `peekaboo index collections <list|show|create|add|remove|delete|export> ...`

Virtual collections stored in the index header (IDX-04). They reference live indexed paths and **never copy, move, rename or rewrite any user file**; only the rebuildable index file is written. Every command emits JSON with `schema_version: 1`; `--index PATH` overrides the index file.

| Command | Effect |
| --- | --- |
| `list` | `{index, collections: [{name, count, bytes, created_ns, updated_ns}]}` |
| `show <NAME>` | `{index, name, count, bytes, created_ns, updated_ns, paths: [...]}` (live members only) |
| `create <NAME> <PATH>...` | creates a collection from live indexed paths; `{index, action: "create", name, changed, count, created_ns, updated_ns}` |
| `add <NAME> <PATH>...` | adds live indexed paths (creates the collection when missing); `changed` is the number newly added |
| `remove <NAME> <PATH>...` | removes paths; an emptied collection stays until `delete`; `changed` is the number removed |
| `delete <NAME>` | deletes the collection; indexed records and user files are untouched |
| `export <NAME> --to DIR [--allow-writes\|--apply] [--force] [--profile ...]` | copies members through the batch write path (see below) |

Collection names are 1–64 characters with no control characters or surrounding whitespace; duplicate names and paths not in the live index return structured `invalid_argument`. `export` is **dry-run by default** (`"dry_run": true`, every item `"status": "planned"`), copies byte-identically only with `--allow-writes`/`--apply`, creates the destination folder on write (never on dry-run), refuses to overwrite existing files unless `--force` is given, and suffixes colliding file names from different folders deterministically (`a.png`, `a-2.png`, …). Exit code is `1` when any item errors.

```json
{"index": "/Users/me/Library/Caches/Peekaboo/index.jsonl", "collection": "fav", "to": "/Users/me/Export",
 "allow_writes": false, "force": false, "dry_run": true,
 "results": [{"op": "copy", "status": "planned", "detail": "/Users/me/Photos/a/x.png -> /Users/me/Export/x.png"}],
 "schema_version": 1}
```

### `peekaboo cache stats [--cache-dir PATH] [--pretty]` / `peekaboo cache purge --what index|thumbs|tiles|all [--cache-dir PATH] [--pretty]`

Reports and clears the three bounded caches (IDX-03, VIEWING §9.3). `--cache-dir` defaults to `PEEKABOO_CACHE_DIR` or the platform user cache directory; all output is JSON with `schema_version: 1`. Only cache data is deleted — no user image is ever read, modified, moved or renamed.

| Category | On disk | Default cap | Eviction |
| --- | --- | --- | --- |
| `index` | `index.jsonl` (+ temp files) | 64 MiB | compact / rebuild / purge |
| `thumbs` | `thumbs/*.jpg` (JPEG, never PNG) | 256 MiB | LRU |
| `tiles` | `<key>/` prepared tiles + `.codec/*` proxies | 512 MiB | 7-day TTL + LRU |

`stats` returns `cache_root`, `index`, `thumbs`, `tiles` (each `{bytes, entries, cap_bytes}`), `total_bytes` and `clear_tiles_on_exit`. `purge` returns `what`, `removed`, `freed_bytes`, `cache_root` and `after` (a `stats` object after the deletion). An invalid `--what` returns structured `invalid_argument`; `--what all` clears all three categories.

Caps and tile lifetime can be overridden without recompiling via `PEEKABOO_INDEX_CACHE_MIB`, `PEEKABOO_THUMBS_CACHE_MIB`, `PEEKABOO_TILES_CACHE_MIB`, `PEEKABOO_TILE_TTL_SECS` and `PEEKABOO_CLEAR_TILES_ON_EXIT`; invalid values fall back to the defaults.

### `peekaboo batch <PLAN.json> [--apply|--allow-writes] [--force] [--profile lean|default|roomy]` / `peekaboo batch --resume <JOURNAL>`

Runs a JSON-driven batch of image operations. **Dry-run by default**: every operation is validated
and reported (`"status": "planned"` or `"error"`) without touching the filesystem. Pass `--apply`
(alias `--allow-writes`) to execute the plan (`"status": "ok"` / `"skipped"` / `"error"`). Exit
code 1 if any operation reports an error, else 0. No background work; all writes go through
`peekaboo-core`.

**Preflight (M2-15).** Plan fields deserialise into typed `TypedOperation` variants before any
write; the write path never re-parses optional strings and uses no `unwrap()` / `unreachable!()`.
The entire plan is preflighted before the first write, including cross-op conflicts: two operations
writing the same destination, an output clobbering an earlier operation's input, or an unknown /
missing input. Sequential chaining (op A writes X, op B later reads X) is allowed. `convert` and
`resize` follow the same no-overwrite policy as `rename` — an existing destination is refused
unless `--force` is passed (`--force` never permits overwriting an input file or a cross-op
conflict).

**Staging, retry and journal (M2-16).** `convert`, `resize`, `copy` and `watermark` write to a hidden sibling staging
file named `.peekaboo-tmp-<uuid>.<original-extension>` in the destination directory, fsync it and
rename it into place; a failed write removes its staging file. Batch staging files are ignored by
`scan`, `index`, `list` and cache accounting. Replacing an existing destination is only allowed
with `--force` and retries transient sharing/access errors up to five attempts with exponential
backoff from 50 ms capped at 800 ms. At the start of a write run, staging files older than 10
minutes are swept only when an exclusive open succeeds, so a file another process is still
writing is never removed.

With `--apply` / `--allow-writes` the run writes a per-op journal `.peekaboo-batch-journal.json`
next to the plan before the first write and appends one entry per completed operation. When the
run finishes it writes `receipt.json` next to the journal with `schema_version: 1` and the
`done`, `skipped` and `failed` operation lists. The journal is removed once no operation failed;
otherwise it is kept so `peekaboo batch --resume <journal>` skips completed operations and
continues the rest (failed operations are retried). There is no automatic rollback.

On write runs, `--profile` / `PEEKABOO_PROFILE` selects the `DecodeLimits` and `QuotaManager` for
`convert`, `resize` and `watermark`, and any item error `detail` plus the stderr summary error
include `(profile '<name>')`.

Plan format — `{"operations": [...]}`, where each item is one of:

| `op` | Fields | Effect |
| --- | --- | --- |
| `convert` | `path`, `out` (`.png` / `.jpg`; must not exist unless `--force`), `strip_metadata` (default `true`; `false` keeps EXIF), `keep_icc` (default `false`) | convert via `core::convert_image_with_policy` (streams non-interlaced PNG / baseline JPEG; PNG output is encoded with `png::Encoder::stream_writer`, JPEG output encodes forward from a read-only mmap of a temp RGB spool that is unlinked on drop); metadata policy (AGENT-07): by default EXIF (incl. GPS)/XMP/IPTC/ICC are dropped; `keep_icc: true` re-embeds the source ICC profile (PNG iCCP / JPEG APP2), `strip_metadata: false` re-embeds EXIF (PNG eXIf / JPEG APP1), and a policy the source cannot satisfy fails loudly with no output file; pixel values/dimensions are never colour-converted; staging `.peekaboo-tmp-<uuid>.<ext>` + fsync + rename |
| `rename` | `from`, `to` (must not exist unless `--force`) | rename with the same replace-with-retry policy |
| `resize` | `path`, `out` (must not exist unless `--force`), `size` (longest edge), `strip_metadata` (default `true`), `keep_icc` (default `false`) | downscale via `core::write_thumbnail_with_meta` with the same metadata policy as `convert` (AGENT-07); staging `.peekaboo-tmp-<uuid>.<ext>` + fsync + rename |
| `copy` | `path`, `out` (must not exist unless `--force`) | byte-identical file copy (no decode/re-encode), used by `index collections export`; staging `.peekaboo-tmp-<uuid>.<ext>` + fsync + rename |
| `watermark` | `path`, `out` (`.png` / `.jpg`; must not exist unless `--force`), `watermark` object (below) | composites text or an overlay image onto a decoded copy via `decode_limited` under the selected profile; staging `.peekaboo-tmp-<uuid>.<ext>` + fsync + rename |
| `crop` (AGENT-04) | `path`, `out` (`.png` / `.jpg`; must not exist unless `--force`), `region` `"X,Y,W,H"` in display-oriented source pixels | crops the EXIF-normalised pixels (orientation applied once) via `decode_limited`; bounds are preflighted against the header display size and re-checked at execution; staging + fsync + rename |
| `rotate` (AGENT-04) | `path`, `out`, `degrees` (90, 180 or 270) | rotates the EXIF-normalised pixels (`imageops::rotate90/180/270`); staging + fsync + rename |
| `flip` (AGENT-04) | `path`, `out`, `flip` (`h`/`horizontal` or `v`/`vertical`) | mirrors the EXIF-normalised pixels on the requested axis; staging + fsync + rename |
| `annotate` (AGENT-05) | `path`, `out` (`.png` / `.jpg`), `annotate` object (`primitives`: 1-64 items) | draws `rect` (stroke or `fill`, `width` 1..=32, `color` `#RRGGBB`), `arrow` (shaft + barbs from `from` to `to`), `text` (ASCII 1-128 chars, bitmap font `width` scale 1..=16) and `mosaic` (`block` 2..=128) in display-oriented source pixels after EXIF orientation; every primitive's bounds are re-checked against the decoded dimensions; staging + fsync + rename |

**Watermark schema (M3-08).** `watermark` requires exactly one of `text` (printable ASCII, 1–128
characters, rendered with the built-in 5×7 bitmap font — lowercase is uppercased) or `image`
(path to a PNG/JPEG overlay, optionally scaled to `size` on its longest edge). Placement is either
`anchor` (default `bottom-right`) or an explicit top-left pixel `position: {"x": N, "y": N}` which
overrides `anchor`; `margin` defaults to `16` px. `opacity` is a number in `0.0..=1.0` (default
`0.6`); text also accepts `color` as `#RRGGBB` or `#RGB` (default `#FFFFFF`) and `scale` in
`1..=16` (default `2`). Invalid combinations (both `text` and `image`, neither, `scale` on an
image, `color` on an image, `size` on text, out-of-range opacity/anchor/colour, missing overlay,
unsupported output format, existing destination without `--force`) are reported as per-item
`"status": "error"` during dry-run and make the command exit 1 without writing any file.
Overlay pixels outside the image are clipped; JPEG output flattens alpha.

```json
{"operations": [
  {"op": "convert", "path": "a.png", "out": "a.jpg"},
  {"op": "resize", "path": "a.png", "out": "small.png", "size": 128},
  {"op": "watermark", "path": "a.png", "out": "marked.png",
   "watermark": {"text": "Peekaboo", "anchor": "bottom-right", "opacity": 0.75, "color": "#ffffff"}},
  {"op": "watermark", "path": "a.png", "out": "logo.png",
   "watermark": {"image": "logo.png", "position": {"x": 12, "y": 12}, "opacity": 0.9, "size": 64}}
]}
```

Result: `{"dry_run": true|false, "results": [{"op": ..., "status": "planned"|"ok"|"skipped"|"error", "detail": ...}], "schema_version": 1}`; journaled write runs also include `journal`, `receipt` and `resumed`.

### `peekaboo budget [--profile lean|default|roomy]`

Prints the memory policy as JSON. The caps are enforced by `peekaboo_core::QuotaManager` for tracked allocations: quota-aware constructors and streaming decode hold RAII reservations against their category cap and the profile total, and exceeding a cap triggers LRU eviction or refusal (never swapping). Neighbour prefetch (M1-34) spends only its separate `prefetch_bucket_mb` reservation (`lean` 4 / `default` 12 / `roomy` 24 MB), which never evicts the tracked categories and can be reclaimed in one step by the low-data preset. Profiles: `lean` 96 MB (default profile shown below: `default` 140 MB, `roomy` 256 MB). An unknown profile exits 1 with an `invalid_argument` structured error.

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
  "prefetch_bucket_mb": 12,
  "note": "Enforced by peekaboo_core::QuotaManager for tracked allocations via RAII reservations: quota-constructed Framebuffer (new_with_quota), StagingFrame (ui_shell category), TileCache::new_with_quota, ThumbnailCache::new_with_quota and streaming decode scratch for profile pixel commands. Reservations check category caps and the profile total; caches evict (LRU) or refuse with a profile-named QuotaError, never swapping. Neighbour prefetch (M1-34) spends only its separate prefetch_bucket_mb reservation and can be reclaimed in one step. Untracked legacy constructors remain bounded per allocation by DecodeLimits.",
  "schema_version": 1
}
```

### `peekaboo exif <PATH>`

Reads EXIF metadata from a JPEG's APP1 header without decoding any pixel data, using a bounded pure-stdlib TIFF/EXIF parser in `peekaboo-core::exif` (no new dependency; IFD0, ExifIFD and GPSIFD, capped at 256 KiB and 256 entries per directory). Result: `{"entries": [{"tag": 271, "name": "Make", "value": "…"}, …], "schema_version": 1}`, sorted by tag; `entries` is empty for non-JPEG files, JPEGs without EXIF, or malformed EXIF. Exposure time, aperture and focal length are formatted as `1/250 s`, `f/2.8`, `50 mm`. Exit codes: `0` success (including no EXIF), `1` `io_error` if the file cannot be read, `2` usage error.

### `peekaboo histogram <PATH> [--buckets N] [--stride N] [--region X,Y,W,H] [--profile lean|default|roomy] [--color-space raw|srgb] [--rendering-intent relative-colorimetric|perceptual]`

Computes a 256-bin RGB + luma histogram through `peekaboo-core::histogram`. Non-interlaced PNG and
baseline JPEG stream via `RowStream` bands accumulated by global row index, without a full frame;
interlaced PNG / progressive JPEG fall back to `decode_limited` + a one-tile `TileCache` (512×512
RGBA tile = 1 MiB). Header and decode honour `DecodeLimits`. `peak_bytes` reports the peak RGBA band
byte length on the streaming path or peak tile-cache bytes on the fallback path. Result:
`{"bins": 256, "region": {"x": 0, "y": 0, "w": 6400, "h": 4800}, "sampled_pixels": 30720000, "approximate": false, "red": [u64; 256], "green": [...], "blue": [...], "luma": [...], "peak_bytes": 3571200, "color_space": "raw", "color_unmanaged": false, "schema_version": 1}`. `approximate` is `false` for a full `stride = 1` census and `true` when `stride > 1`. `--color-space raw|srgb` has the same meaning as for `pick-color`: `srgb` normalises matrix + TRC ICC profiles before binning and reports the resulting `color_space` / `color_unmanaged`; unsupported profiles leave the raw bins unchanged and set `color_unmanaged: true`. `--rendering-intent relative-colorimetric|perceptual` picks the ICC rendering intent for that normalisation (default relative colorimetric; reported as `rendering_intent`), with the same soft gamut shoulder as `pick-color`.
- `--buckets N` (`1..=256`) sums the 256 bins into `N` equal-width buckets, conserving
  `sampled_pixels` in every channel; the response then carries `"bins": N`.
- `--stride N` (default `1`, minimum `1`) subsamples every `N`-th pixel per axis (stride `2` samples
  1/4 of the pixels); sampling is anchored to global image row/column indices so band boundaries
  never shift which pixels are sampled (inside a `--region` it is anchored to the region's top-left).
- `--region X,Y,W,H` restricts the histogram to a source-pixel rectangle (display-oriented after
  EXIF orientation normalisation, `w,h ≥ 1`): streaming skips rows before the region, stops after
  its last row, and accumulates only the region's columns; `sampled_pixels` counts region pixels.
  The result reports the region actually used (whole image when omitted). Non-positive or
  out-of-bounds regions return a structured `invalid_argument` error and are never clamped. The
  core tile path (`histogram_tiles_region` / `histogram_from_tiles_region`) maps only the covering
  tiles and stays inside the tile-cache quota; `read_region_tiles` reads a region's RGBA the same
  way, and `read_region_rgba` streams a raw file region within the profile.
Exit codes: `0` success, `1` `invalid_argument` for out-of-range options or `io_error` /
`limit_error` / `decode_error` for the input, `2` usage error.

### `peekaboo measure <ruler|palette|stats|diff>` (VIEW-06)

Measurement and sampling tools shared with `peekaboo-core::measure` and MCP (`measure_ruler`,
`measure_palette`, `measure_stats`, `measure_diff`). All coordinates are display-oriented source
pixels after EXIF orientation normalisation, validated against `inspect_limited` before decoding;
out-of-bounds or non-positive points/regions return `invalid_argument` and are never clamped.
Non-interlaced PNG and baseline JPEG stream in bounded `RowStream` bands; other formats fall back
to `decode_limited` under the selected `--profile` (`lean`, `default`, `roomy`).

| Subcommand | Result | Notes |
| --- | --- | --- |
| `measure ruler <PATH> --from X,Y --to X,Y [--profile …]` | `{"result": {"from","to","dx","dy","distance","angle_deg"}, "schema_version": 1}` | Euclidean pixel distance and angle from the positive x-axis in `(-180, 180]`, rounded to 3 decimals |
| `measure palette <PATH> [--region X,Y,W,H] [--top N] [--profile …] [--pretty]` | `{"result": {"region","total_pixels","bucket_bits":5,"top_n","colors":[{"r","g","b","a","hex","count","ratio"}],"peak_bytes"}, "schema_version": 1}` | Top-N colours (`1..=64`, default 8) from a fixed 32,768-bucket 5-bit/channel table reserved in `Category::Misc`; ties broken by hex |
| `measure stats <PATH> [--region X,Y,W,H] [--profile …] [--pretty]` | `{"result": {"region","total_pixels","luma_mean","luma_median","luma_min","luma_max","clipped_black_pixels","clipped_white_pixels","clipped_pixels","clipping_percent","peak_bytes"}, "schema_version": 1}` | BT.709 luma stats from a 256-bin histogram; clipping counts pixels with any RGB channel at 0 (black) or 255 (white), `clipped_pixels` is their union |
| `measure diff <A> <B> [--region X,Y,W,H] [--profile …] [--pretty]` | `{"highlight": {"region","total_pixels","changed_pixels","changed_ratio","max_channel_delta","mean_abs_delta","bounding_box","peak_bytes"}, "schema_version": 1}` | Read-only diff highlight report; requires identical dimensions; `bounding_box` is `null` when identical |

`measure diff` can also export a PNG highlight with
`--out PATH --allow-writes [--force]`, returning
`{"path","region","highlight","schema_version": 1}`. Changed pixels are drawn opaque red
(`#ff3030`), unchanged pixels dimmed to one quarter brightness. The write path uses the batch
staging file + fsync + rename, never opens either input for writing, refuses to use an input as
`--out`, and refuses to replace an existing `--out` unless `--force` is given. Without
`--allow-writes` it returns `write_denied`.

### `peekaboo pack <list|install|run|remove|status|reset>` (M4-04 / M4-06)

Opt-in lifecycle for optional AI sidecar packs; see [PACKS.md](PACKS.md). The core
viewer works fully offline with no packs installed, and no pack is downloaded or
started unless explicitly requested. The pack store is `PEEKABOO_PACKS_DIR` (or the
platform data dir) and the manifest is `PEEKABOO_PACKS_MANIFEST` (or `<root>/packs.json`).
A downloadable pack is an HTTPS single-file payload verified by SHA-256 before
installation and fetched only with explicit `--allow-download`; a locally built pack
may omit `url` and be installed with `--from-local PATH`. Bundled packs are local builds
with no `url`, so the core viewer works fully offline. Manifest `binary` values are
restricted to a single native executable filename inside the pack directory (no absolute
paths, separators, `..` traversal or script/foreign extensions), and optional `platforms`
entries gate the pack to `macos` / `windows` / `linux`.

| Subcommand | Result | Opt-in / errors |
| --- | --- | --- |
| `pack list [--manifest PATH]` | `{"root":…,"manifest":…,"packs":[{"name","version","platform","installed","available","quarantined","reason"?,"path","sha256","idle_secs","timeout_secs","downloadable","description"}],"schema_version":1}` | Read-only and offline; never creates the store or downloads |
| `pack status [NAME] [--manifest PATH]` | `{"root":…,"manifest":…,"platform":<host>,"packs":[<PackStatus>…],"schema_version":1}` | Read-only and offline; reports `available`, `version`, `platform`, `quarantined`, `reason` and (when the pack provides optional formats) `formats` such as `["HEIC","AVIF","JPEG XL","PSD/PSB"]` for `codec`; `pack_not_found` when `NAME` is undeclared |
| `pack install <NAME> [--manifest PATH] --allow-writes [--from-local PATH]` | `{"name","version","path","sha256","downloaded","schema_version":1}` (`source` when `--from-local`) | `write_denied` without `--allow-writes`; `pack_not_found` if undeclared; `pack_download_error` on fetch failure; `invalid_argument` for a bad local binary or digest mismatch |
| `pack run <NAME> --request <JSON> [--manifest PATH] [--allow-download]` | `{"pack","version","downloaded","response":<sidecar JSON>,"schema_version":1}` | `invalid_argument` if `--request` is not a JSON object; `pack_missing` if declared but absent; `pack_digest_mismatch` if installed bytes do not match the pinned SHA-256; `pack_unsupported` on an unsupported host platform; `pack_quarantined` while the crash-loop quarantine is active; `--allow-download` downloads on demand first; `pack_error` on sidecar/protocol failure |
| `pack remove <NAME> [--manifest PATH] --allow-writes` | `{"name","removed":bool,"schema_version":1}` | `write_denied` without `--allow-writes`; `invalid_argument` for a bad name |
| `pack reset <NAME> [--manifest PATH]` | `{"name","reset":bool,"schema_version":1}` | Clears only the crash history/quarantine record in `<root>/quarantine/<name>.json`; never touches installed files or the manifest; `invalid_argument` for a bad name |

A sidecar speaks one JSON object per line over stdin/stdout and is killed after
`idle_secs` (default 30) without requests. A single request waits up to
`timeout_secs` (default 30, max 300) for a reply. Three crashes within five minutes
quarantine the pack (spawn failure, non-zero exit, broken pipe, timeout or disconnect)
until `peekaboo pack reset <NAME>`; the GUI shows the same state and reason. The bundled macOS OCR pack
uses `timeout_secs: 120` because Vision's first language-model load can take
longer than 30 s; see [PACKS.md](PACKS.md) and `packs/ocr/build.sh`. The CLI is one-shot, so its sidecar exits
immediately after the response; long-lived hosts use `peekaboo_packs::PackSupervisor`
for reuse and idle reaping.

### `peekaboo ocr <PATH>` (M4-05)

Thin offline alias over an installed OCR sidecar: emits
`{"path":...,"result":<sidecar JSON>,"schema_version":1}`. Discovery checks
`PEEKABOO_OCR_BIN`, `PATH`, then the newest installed `ocr/<version>/peekaboo-ocr`
(`peekaboo-ocr.exe` on Windows) in the pack store. It never downloads a model,
spawns a daemon or writes to the image file. When no sidecar is installed it
returns a structured `pack_missing` error; a quarantined sidecar returns
`pack_quarantined` until `peekaboo pack reset ocr`; invalid sidecar output returns
`pack_error`. See [PACKS.md](PACKS.md) for per-platform OCR availability.

### `peekaboo plan <PATH> --instruction TEXT [--selection X,Y,W,H] [--timeout-ms N]` (AGENT-17)

Read-only edit-plan request to the local agent backend
([AGENT-EDIT.md](AGENT-EDIT.md) line-JSON protocol): emits the validated
`{"path":...,"instruction":...,"explanation":...,"ops":[...],"width":...,"height":...,"schema_version":1}`.
Every op is validated against the GUI parity limits (1–16 ops, bounded rects,
adjust −100..=100, mosaic block 2..=128, retouch prompt ≤ 200 chars) and the
core edit stack before it is returned; invalid plans return structured
`invalid_plan`. Discovery checks `PEEKABOO_AGENT_BIN`, `PATH`, then the newest
installed `agent/<version>/peekaboo-agent` pack; a quarantined pack returns
`pack_quarantined` until `peekaboo pack reset agent`.

### `peekaboo retouch <PATH> --mode erase|inpaint|text_edit --prompt TEXT [--rect X,Y,W,H] [--mask PATH] [--out PATH] --allow-writes [--timeout-ms N]` (AGENT-17)

[RETOUCH.md](RETOUCH.md) protocol (`PEEKABOO_RETOUCH_BIN` / the `retouch`
pack): writes a **new** PNG beside the source (default `<stem>-retouch.png`;
an existing `--out` is refused, the source is never modified) and emits
`{"output":...,"mode":...,"rect":...,"schema_version":1}`. Requires the
explicit `--allow-writes` opt-in and honours host-level `--scope`; quarantined
packs return `pack_quarantined` like `ocr`.

### `peekaboo upscale <PATH> --mode denoise|upscale|deblur [--scale N] [--out PATH] --allow-writes [--timeout-ms N]` (AGENT-17)

[UPSCALE.md](UPSCALE.md) protocol (`PEEKABOO_UPSCALE_BIN` / the `upscale`
pack): `scale` is 1..=4 for `upscale` and 1 otherwise. Writes a new PNG
(default `<stem>-denoise.png` / `-upscale.png` / `-deblur.png`) and emits
`{"output":...,"mode":...,"scale":...,"wall_ms"?,"gpu"?,"input_bytes"?,"output_bytes"?,"schema_version":1}`.

### `peekaboo bgremove <PATH> [--background transparent|white|black] [--out PATH] --allow-writes [--timeout-ms N]` (AGENT-17)

[BG-REMOVE.md](BG-REMOVE.md) protocol (`PEEKABOO_BGREMOVE_BIN` / the
`bgremove` pack): writes a new cutout PNG (default `<stem>-nobg.png`,
`-nobg-white.png`, `-nobg-black.png`) and emits the same metrics shape as
`upscale`. All four commands return structured `pack_missing` /
`pack_quarantined` / `pack_error` / `timeout` / `invalid_argument` /
`invalid_output` errors on failure.

### `peekaboo assoc <status|install|remove>` (ASSOC-01)

Inspect, preview and apply opt-in per-user file associations. Windows writes only `HKCU\Software\Classes\Peekaboo.Image` and `OpenWithProgids` values for formats this build can decode; it never writes a default handler and has no admin requirement. `status` is read-only; `install` and `remove` are dry-run previews unless `--allow-writes` is given (defaults can also be forced with `--dry-run`; combining the two flags is an `invalid_argument` error).

- Formats come from `format_capabilities()`: built-in JPEG/PNG are always eligible. Optional HEIC/AVIF/JPEG XL are associated only when the `codec` pack is installed and verified; RAW requires an installed `raw` pack. Uninstalled families are listed under `skipped` with a reason.
- The registered launch command is `"<path to peekaboo.exe>" view "%1"`, so a double-clicked image reaches the GUI shell with that file.
- `remove` deletes only the ProgID tree, our `OpenWithProgids` values, and parent keys that become empty; other viewers' values are preserved.
- On non-Windows platforms `status` reports `supported: false`; `install` and `remove` return `unsupported_platform`.

```json
{
  "platform": "windows",
  "supported": true,
  "prog_id": "Peekaboo.Image",
  "registered": true,
  "command": "\"C:\\Apps\\Peekaboo\\peekaboo.exe\" view \"%1\"",
  "expected_command": "\"C:\\Apps\\Peekaboo\\peekaboo.exe\" view \"%1\"",
  "launch_command_ok": true,
  "formats": [
    {"format": "JPEG", "extensions": [".jpg", ".jpeg"], "decoder": "builtin", "available": true, "associated": true},
    {"format": "HEIC", "extensions": [".heic", ".heif"], "decoder": "optional", "available": false, "pack": "codec", "associated": false, "reason": "codec pack 'codec' is not installed (6.08 MiB); install it with `bash packs/codec/build.sh` (explicit, no download)"}
  ],
  "associations": [{"extension": ".jpg", "registered": true}],
  "schema_version": 1
}
```

`install`/`remove` output adds `action`, `dry_run`, `applied`, `command`, `extensions`, `skipped` and a `changes` array of concrete `write` / `delete_value` / `delete_key` operations. `packaging/windows/associate.ps1` is a thin wrapper over `peekaboo assoc install|remove` (`-DryRun` previews). Tests can point at an isolated registry root with `PEEKABOO_ASSOC_REG_ROOT`; for example `HKCU\Software\PeekabooAssocTest`.

### `peekaboo prepare <PATH> [--cache-dir DIR] [--allow-writes] [--profile lean|default|roomy]`

Inspects any supported image through the viewer's ingest pipeline and reports its source fingerprint and cache key. Without `--allow-writes` it is a **read-only dry run** (`"prepared": false`): it reads the header, hashes the source and reports whether a cache entry already exists. With `--allow-writes` it streams the image into 512 px raw RGBA tiles + an overview PNG under the cache directory (default: `PEEKABOO_CACHE_DIR` or the user cache dir) and returns the prepared entry.

Result keys: `path`, `cache_root`, `cache_key`, `cached` (entry existed before this call), `prepared`, `tiles_dir`, `fingerprint` (`size`, `mtime_ns`, `content_hash`), `info`; with `--allow-writes` also `tile_size`, `tiles_x`, `tiles_y`, `overview_w`, `overview_h`. The source file is never modified.

### `peekaboo view <PATH> [--profile lean|default|roomy] [--control stdio] [--allow-ui-control] [--compare B] [--compare-mode split|side-by-side] [--split 0.0..1.0] [--diff] [--rendering-intent relative-colorimetric|perceptual]`

Launches `peekaboo-gui` with `<PATH>` (an image file or folder) and waits for it to exit — **foreground only, no daemon or background process**. `<PATH>` must exist; the GUI binary is looked up next to `peekaboo` (`peekaboo-gui`, or `peekaboo-gui.exe` on Windows), or at the path in `PEEKABOO_GUI` (useful for custom installs and tests). `--profile` and `--rendering-intent` (`relative-colorimetric` default, or `perceptual`) are validated by the CLI and forwarded to the GUI; the intent overrides the GUI preference for this session and is part of the derived display tile cache key (M3-11). The CLI captures the child's output so stdout stays JSON and stderr stays structured error JSON.

`--compare B` opens the GUI directly in A/B comparison mode against `<B>` (VIEW-03); `--compare-mode split|side-by-side` chooses the layout (default `split`), `--split 0.0..1.0` sets the initial divider fraction (default `0.5`, clamped to the range), and `--diff` enables the difference highlight and differing-pixel / bounding-box summary. An unknown mode or a non-finite / out-of-range `--split` returns a structured `invalid_argument` error before the GUI is spawned. These flags are forwarded to `peekaboo-gui` and behave identically to the `A` / `⇧D` / `⇧←` `⇧→` / `D` shortcuts.

With `--control stdio` the CLI instead **inherits the child's stdio handles** and waits: the GUI owns stdout while it runs, serving the human–agent co-viewing control channel (VIEW-05, documented in [AGENT-NATIVE.md](AGENT-NATIVE.md) and [VIEWING.md §4](VIEWING.md)). `--allow-ui-control` opts in to `set_view_state` / `set_selection` / `set_view_settings`; reads (`ping`, `get_view_state`, `get_view_settings`) are always free and no flag ever grants a file write. In this mode the CLI prints nothing of its own to stdout (the channel owns the stream) and reports a non-zero exit as structured error JSON on stderr.

Result: `{"gui": "<gui path>", "path": "<requested path>", "exit_code": 0, "schema_version": 1}`.

Exit codes: `0` the GUI exited cleanly; `1` runtime error — `io_error` if `<PATH>` or the GUI binary does not exist, `invalid_argument` for an unknown `--profile` or `--rendering-intent`, `error` if the GUI exited non-zero (its stderr text is included in the error message); `2` usage/argument error from clap. The GUI runs on macOS, Windows and Linux (X11/Wayland with Xvfb support, M1-17); on Linux the native trackpad pinch bridge is unavailable and zoom falls back to Ctrl+wheel.

### `peekaboo check-updates [--source PATH|URL]`

Explicit, user-initiated release status lookup (UXH-03): reads `packaging/releases.json` from the canonical raw GitHub URL, or from `--source` (a local JSON file or an https URL), compares the newest version key with this binary's version, and emits one JSON object. No timer, background process, telemetry or automatic network request is introduced — nothing leaves the machine unless this command (or the GUI's **Help → Check for Updates…**, `⌥⌘U`) is invoked. `--source` with a local path makes the check fully offline (useful for tests and mirrors).

Result keys: `schema_version`, `current_version`, `latest_version` (`null` when offline), `up_to_date` (`null` when offline), `status` (`up-to-date` | `update-available` | `offline`), `release_url`, `message`, `source`. A failed or unauthorised fetch degrades to `status: "offline"` with the structured reason in `message` and exits `0` — the viewer remains usable offline.

## Viewer shell (`peekaboo-gui`)

```text
peekaboo-gui [PATH] [--cache-dir DIR] [--folder DIR] [--no-cache] [--profile lean|default|roomy] [--rendering-intent relative-colorimetric|perceptual] [--compare B] [--compare-mode split|side-by-side] [--split 0.0..1.0] [--diff] [--bench-pan SECS] [--bench-zoom SECS] [--bench-out FILE] [--bench-bare-window]
```

- `PATH` is an optional image file or folder from the OS file association; a file opens its parent folder's thumbnail strip, selects that file and **opens it in the canvas** (no `--cache-dir` needed), a folder opens directly as the strip folder.
- **Opening images**: JPEG and PNG sources go through the ingest pipeline (`peekaboo-core::ingest`). The first frame is a reduced preview (≤ 1024 px longest edge, forced-overview render); 512 px raw RGBA tiles and an overview PNG are then streamed in bounded bands into a cache keyed by the source fingerprint (content hash + size + mtime + dimensions) and the canvas refines to full-resolution tiles when ready. Clicking a thumbnail or pressing `[` / `]` (PageUp/PageDown) loads the selected file asynchronously; a newer request discards stale in-flight results. EXIF and the histogram run off the critical path (the sidebar shows a "预览 · 正在准备高清瓦片…" badge until tiles are ready). Cache location: `PEEKABOO_CACHE_DIR` or the OS user cache directory (macOS `~/Library/Caches/Peekaboo`, Linux `$XDG_CACHE_HOME/peekaboo`, Windows `%LOCALAPPDATA%\Peekaboo\cache`), LRU-evicted at 1 GiB.
- `--no-cache` (or `PEEKABOO_NO_CACHE=1`) uses a temporary ingest cache for this session and removes it on exit; delete the cache directory to clear it.
- **EXIF**: for a prepared image whose manifest records `source_file`, the sidebar shows up to 12 EXIF entries read through `peekaboo_core::read_exif` (same metadata as `peekaboo exif`).
- **Histogram**: the sidebar shows four 32-bucket RGB/luma rows plus the sampled-pixel count and peak tile-cache residency. It is lazy and sampled (M1-21): nothing runs while the sidebar is hidden or in immersive mode; once the sidebar is visible and tiles are ready, the background executor runs `histogram_tiles_sampled` over at most 16 evenly spaced tiles at pixel stride 4 (≤ 262,144 pixels, `approximate: true`, shown as `抽样 N 像素`), releasing each mmap'd tile before reading the next within the profile's `tile_cache_mb` quota. The original image is never decoded for display and the first frame is not delayed. Exact full-image histograms remain available via CLI `peekaboo histogram` and MCP `histogram` (`stride = 1`, `approximate: false`).
- `--cache-dir DIR` opens a prepared tile directory (`manifest.json` + raw tiles + overview).
- `--folder DIR` lists the `.jpg` / `.jpeg` / `.png` images in `DIR` (sorted) in the thumbnail strip. Opening a prepared image whose manifest records `source_file` automatically shows that image's folder and selects it. Click a thumbnail or press `[` / `]` (PageUp/PageDown) to select; drag or arrow keys pan, and wheel / two-finger scroll follows the chosen scroll mode (智能: switches images, ⌘+scroll zooms; 缩放: always zooms; 切换: switches images, Ctrl+scroll zooms). On macOS a real two-finger pinch is captured natively via `NSEventTypeMagnify`; on Windows a Precision Touchpad pinch arrives as a Ctrl-modified `WM_MOUSEWHEEL` message that a window subclass intercepts (other messages are forwarded to GPUI unchanged). Both platforms feed one shared pinch queue and apply the same exponential, per-event-clamped zoom anchored at the pointer or canvas centre, independent of the scroll mode; Linux has no native gesture protocol in GPUI 0.2.2 and keeps Ctrl+wheel (or two-finger scroll in 缩放 mode). The zoom range defaults to 2%–800% and is configurable in the settings 交互 page (minimum 2/5/10/25%, maximum 400/800/1600/3200%, stored as `zoom_min_pct`/`zoom_max_pct` in `preferences.json`; values outside 1–100% / 100–6400% or with min ≥ max are ignored with a warning). The exponential keyboard/toolbar zoom step is configurable as `zoom_step_pct` (default 125 = 1.25×; presets 1.10/1.25/1.50/2.00×, valid 105–200). Wheel, pinch, `+` / `-` and double-click all stay anchored at the pointer (using the laid-out canvas origin), and double-click toggles fit ↔ 1:1 with whole-pixel snapping; `0` restores the viewport from before the last discrete zoom change. Every zoom path (wheel, pinch, +/−, 适应窗口, 1:1, double-click) is clamped to the configured range, and narrowing the range clamps the current zoom immediately. Crossing the overview zoom threshold keeps resident tiles (quota eviction still bounds memory), so zooming out to fit and back in reuses decoded tiles. See `docs/VIEWING.md` §9.9 for the full interaction map. The strip is virtualised and decodes only the visible window (plus two-item overscan) on a background executor.
- **Settings**: the titlebar 设置 button, the Peekaboo app menu (⌘,) or the `,` key opens a 760×520 settings dialog over the window (also `--settings` on launch). Six sections: 界面 (thumbnail strip on/off and dock edge 底部/左侧/右侧, info sidebar, immersive fullscreen), 交互 (wheel/two-finger scroll mode, zoom range and zoom step presets, gesture quick reference), 浏览 (scan scope and folder grouping), 最近打开 (recent list and clear), 文件关联 (设为默认查看器… hands off to the OS settings) and 关于 (version, preferences file path, 恢复默认设置). The 界面 colour card also offers the ICC rendering intent choice 相对色度（默认）/ 感知 (M3-11, persisted as `rendering_intent` and included in the derived display tile `pass_hash()`). Changes apply to the open window immediately and persist to `preferences.json` (UX-01); 恢复默认设置 clears the view fields (strip, sidebar, scroll mode, scan scope, grouping, window bounds) but keeps the recent list. The dialog is modal: Esc, the 关闭 button or a click on the backdrop closes it, arrows/Tab switch sections, and viewer shortcuts do not fire behind it.
- **Thumbnails** decode at 72 logical px (144 physical px on Retina) through `thumbnail_rgba` (scaled JPEG IDCT, full decode for PNG) and live in a byte-capped LRU of `thumbnail_cache_mb` (`lean` 8 / `default` 12 / `roomy` 24 MiB); GPU textures are dropped when cache entries are evicted. Corrupt or oversized files stay as placeholders and are not retried.
- `--profile NAME` picks the memory budget profile; its `tile_cache_mb` is the tile-cache quota: `lean` 32 MiB, `default` (default) 48 MiB, `roomy` 96 MiB. The same value is available to embedders as `PreparedImage::open(dir, quota_bytes)` / `StreamRenderer::new(grid, decoder, quota_bytes)`; the core fallback is `DEFAULT_CACHE_QUOTA_BYTES` (32 MiB).
- **Startup is lazy**: the first frame loads only the tiles visible at 1:1 (the loaded footprint), and the one-tile neighbour ring is prefetched from the first viewport change onward (the panning working set). `StreamRenderer::with_startup_prefetch(true)` restores eager ring prefetch for callers that want it.
- **Dirty-rect repaint and upload**: `PreparedImage::render_dirty` / `StreamRenderer::render_dirty` skip idle frames (no tile decode, no blit, no dirty rect) and repaint only the union of the old and new image rects on viewport changes; pending framebuffer damage is repaired locally. `peekaboo-gui` uploads only when a dirty rect exists and ignores commands that leave the viewport unchanged. `FrameCoalescer` coalesces rapid partial dirty frames to at most one render + upload per 33 ms (first frame and full repaints stay immediate; a timer guarantees the deferred flush), and `upload()` rebuilds the BGRA buffer from the previous `RenderImage` bytes, rewriting only dirty rows (no persistent `staging` buffer). Unrotated tile blits use precomputed source-column runs and `copy_within` for repeated source rows, and `render_dirty` skips the background clear when the image covers the dirty rect. GPUI 0.2.2 `RenderImage`s are immutable with no partial texture update, so a changed frame still allocates one buffer and swaps in a fresh GPU texture.
- **Pan / zoom benchmark**: `--bench-pan SECS` runs a synthetic 300 % pan sweep and `--bench-zoom SECS` runs a synthetic anchored, exponential zoom sweep (crossing the overview threshold) for `SECS` seconds in the live window, each printing a `peekaboo-bench-pan` / `peekaboo-bench-zoom` JSON line (frame / render / upload / interval p95, allocation and upload bytes per second, deferred frames), then quitting; `--bench-out FILE` also writes the JSON report to `FILE`. `python3 benches/frame.py --binary target/release/peekaboo-gui --mode pan|zoom --runs 3` wraps this with isolated `PEEKABOO_CONFIG_DIR`, repeated runs and `--no-coalesce` A/B comparison on macOS and Windows.
- **Startup order and startup timing (M1-23)**: the window is created first and shows a loading/welcome state before any prepared tile set, EXIF or histogram work starts; `--cache-dir` loads manifest/mmap and header info on `background_executor()` and then reads EXIF asynchronously (image files and histograms were already async/lazy). Once startup milestones complete (or after a 2.5 s fallback timeout), the GUI emits one `peekaboo-startup <json>` line on stderr with `window_created_ms`, `first_render_ms`, `first_pixel_ms` and `prepared_ready_ms` (all in ms since process start; `first_pixel_ms` is first decoded image-pixel upload when an initial image is requested, otherwise first render submission) plus `milestone_complete`. `python3 benches/startup.py --runs 5 --gate` runs an interleaved bare-window / idle / 50 MP benchmark on macOS and Windows and reports window-visible, first-pixel-visible and framework-baseline deltas. `--bench-bare-window` opens a bare empty GPUI window with no shell state to measure the same-build framework floor; `benches/gui.ps1 -BareWindow` is the Windows wrapper (also accepts `-CacheDir` and records `first_pixel_ms_median`).
- **Windows GUI subsystem**: release `peekaboo-gui.exe` uses `windows_subsystem = "windows"` so Explorer/association launches do not flash a console window; debug builds keep the console. `peekaboo view` still captures the GUI's stderr through pipes into its structured `error` JSON output.
- **A/B comparison (VIEW-03)**: `A` enters split-slider comparison with the next strip image as B (`⇧A` cycles B; `A` exits); `⇧D` switches between split slider and side-by-side, `⇧←` / `⇧→` nudge the divider by 5 % and dragging the divider sets it directly, `D` toggles the diff highlight. Zoom, pan and rotation stay synchronised across both panes (fit/clamp to pane A in side-by-side), so different-sized images line up consistently. B is rendered through its own tile cache into a canvas-sized framebuffer and composited into A's framebuffer in place over the dirty rect (no full-frame allocation); the diff highlight tints differing source pixels using the same streaming core comparison that backs `peekaboo compare` / MCP `compare_images`, and the on-canvas badge reports mode, split percentage, changed-pixel count and bounding box. `--compare B` / `--compare-mode` / `--split` / `--diff` launch straight into this state.
- **Co-viewing control channel (VIEW-05)**: `--control stdio` serves newline-delimited JSON requests on stdin/stdout while the window runs in the foreground — `ping`, `get_view_state`, `set_view_state`, `get_view_settings`, `set_view_settings`, `set_selection` (the three setters require `--allow-ui-control`; they only change display/view/selection state, never write the image file) and `shutdown`. `get_view_settings` / `set_view_settings` expose `rendering_intent`, `always_apply_color` and `hdr_tone_map`; a changed intent rebuilds the derived display colour pass and its `pass_hash()` cache key (M3-11). Every response is one JSON line flushed immediately; errors carry stable codes (`invalid_request`, `unknown_method`, `permission_denied`, `no_image_open`, `invalid_argument`). The object and protocol are specified in [VIEWING.md §4](VIEWING.md) and [AGENT-NATIVE.md](AGENT-NATIVE.md). No daemon, no network listener, no background process; one agent per window.

## Compatibility promises we intend to keep

- Field names are stable; changes are additive within a minor version.
- `schema_version` is present on every JSON object (CLI and MCP tool results) before 1.0.
- Commands are read-only by default; `thumb --allow-writes` never overwrites the input file, and pack downloads/mutations require `--allow-writes` / `--allow-download`. MCP write tools likewise require `--allow-writes`.
