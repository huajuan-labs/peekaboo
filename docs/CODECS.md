# Optional image codecs (M3-05 / M3-06)

Status: **M3-06 implemented** (magic-number sniffing, structured `unsupported_format`
error, `peekaboo formats` capability report, no new dependencies), **M3-07 implemented**
(the opt-in local codec pack in `packs/codec/`: HEIC/AVIF via `heifer`, JPEG XL via
`jxl-oxide`, line-JSON sidecar), and **macOS GUI ImageIO route implemented** (bounded
proxy transcode in `peekaboo-app`, see below). The Windows WIC shim and CLI/MCP host route
remain open in **M3-05**.

Peekaboo decodes **JPEG and PNG** with its built-in decoders (`image` features `jpeg`,
`png`; `zune-jpeg` for the reduced-IDCT thumbnail path). HEIC, AVIF, JPEG XL and camera
RAW are recognised by header bytes and reported as **optional** formats: they need an OS
codec or a sidecar pack, and never grow the default binary.

## What ships today (M3-06)

`peekaboo info` (and every other decode entry point) sniffs the first 64 bytes:

| Format | Magic bytes | Classified as |
| --- | --- | --- |
| HEIC / HEIF | ISO-BMFF `ftyp` with `heic`/`heix`/`hevc`/`hevx`/`heim`/`heis`/`hevm`/`hevs`/`mif1`/`msf1` and no `avif`-brand | `HEIC` |
| AVIF | ISO-BMFF `ftyp` with an `avif`/`avis` brand | `AVIF` |
| JPEG XL | container signature `\0\0\0\x0cJXL \r\n\x87\n` or naked codestream `FF 0A` | `JPEG XL` |
| RAW | Canon CR3 (`ftyp` brand `crx `), Fujifilm RAF (`FUJIFILMCCD-RAW `), Sigma X3F (`FOVb`), Minolta MRW (`\0MRM`), or a TIFF-based container (`II*\0` / `MM\0*`) with a RAW extension (`.cr2`, `.nef`, `.arw`, `.dng`, `.rw2`, `.orf`, `.pef`, `.srw`, ...) | `RAW` |

Files in those families fail cleanly with a structured error instead of a generic
`decode_error`; the format name is stable for agents to branch on:

```json
{"schema_version":1,"error":{"code":"unsupported_format","message":"unsupported format HEIC: HEIC/HEIF is not decoded by this build; install the optional codec pack or use an OS codec (macOS ImageIO; Windows HEIF Image Extension + HEVC Video Extensions)","format":"HEIC"}}
```

`peekaboo formats [--pretty]` reports every family with its decoder route and whether
this build can decode it right now:

```json
{
  "platform": "windows",
  "formats": [
    {"format": "JPEG", "extensions": ["jpg", "jpeg"], "decoder": "builtin", "available": true},
    {"format": "PNG", "extensions": ["png"], "decoder": "builtin", "available": true},
    {"format": "HEIC", "extensions": ["heic", "heif"], "decoder": "optional", "available": false, "hint": "HEIC/HEIF is not decoded by this build; …"},
    {"format": "AVIF", "extensions": ["avif"], "decoder": "optional", "available": false, "hint": "AVIF is not decoded by this build; …"},
    {"format": "JPEG XL", "extensions": ["jxl"], "decoder": "optional", "available": false, "hint": "…"},
    {"format": "RAW", "extensions": ["3fr", "arw", "cr2", "cr3", "dng", "nef", "raf", …], "decoder": "optional", "available": false, "hint": "…"},
    …
  ]
}
```

`available` is a build-time fact, not a runtime probe: no OS codec and no sidecar pack is
invoked by `peekaboo formats`.

Implementation: `peekaboo-core::formats` (`OptionalFormat`, `sniff_format`, `sniff_path`,
`FormatCapability`, `format_capabilities`), `DecodeError::UnsupportedFormat` in
`peekaboo-core::decode`, CLI code `unsupported_format` in `peekaboo-cli`.

## Hard constraints (from `dev-loop/audit.py`)

- Direct dependencies must be **MIT or Apache-2.0** (`ALLOWED_LICENSES`).
- `peekaboo-core` must not gain UI, windowing, networking, WebView, JS or model-weight
  crates, and must not link `peekaboo-packs`.
- Optional capabilities are sidecar packs (`crates/peekaboo-packs`, see [PACKS.md](PACKS.md)):
  line-JSON over stdin/stdout, SHA-256 verified, never downloaded or started by default.

## Candidate libraries and licences (checked 2026-12-24)

| Format | Candidate | Language | Licence | Allowed as a direct dependency? | Notes |
| --- | --- | --- | --- | --- | --- |
| JPEG XL | `jxl-oxide` | pure Rust, decoder | MIT OR Apache-2.0 | yes | spec-conforming reference-grade Rust decoder |
| JPEG XL | `libjxl` | C++ | BSD-3-Clause | no | would fail the licence audit |
| HEIC | `heifer` (`heifer_hevc_dec`) | pure Rust, `#![forbid(unsafe_code)]` | MIT OR Apache-2.0 | yes | also decodes AVIF; young crate (0.10–0.13 in late 2026), fuzzed |
| HEIC | `zune-heic` | pure Rust, own HEVC decoder | MIT OR Apache-2.0 OR Zlib | yes | crate itself warns HEVC is patent-encumbered |
| HEIC | `libheif` / `libheif-rs` | C/C++, wrapper | LGPL-3.0 (wrapper MIT) | no (underlying LGPL) | 89 security advisories fixed in 2026 |
| HEIC | `heic` crate | — | AGPL-3.0 | no | — |
| AVIF | `heifer` (`heifer_av1_dec`) | pure Rust | MIT OR Apache-2.0 | yes | same crate as HEIC, `default-features = false` for decode only |
| AVIF | `zenavif`, `avif-decode`, `libavif` | Rust (rav1d) / C | includes BSD-2 / BSD-3 | no | `rav1d` itself is BSD-2-Clause |
| RAW | `rawloader`, `rawler` | pure Rust | LGPL-2.1 | no | ~200–300 camera models |
| RAW | `rawspeed` (darktable) | C++ | LGPL-2.1 | no | |
| RAW | `LibRaw` | C/C++ | LGPL-2.1 or CDDL-1.0 | no | de-facto standard |
| RAW | `dcraw` | C | author notice / GPL-family | no | |

Findings:

- HEIC, AVIF and JPEG XL have **licence-clean pure-Rust routes** (`heifer` + `jxl-oxide`).
- There is **no licence-clean Rust RAW decoder**; RAW can only come from a platform codec
  or an external sidecar (LibRaw / darktable-cli), isolated as a separate process.

## Platform decoders (the "platform decoders are preferred" rule)

| Platform | HEIC | AVIF | JPEG XL | RAW |
| --- | --- | --- | --- | --- |
| macOS (ImageIO) | native | native since macOS 13 | depends on OS version, verify on the target machine | native for many camera RAW formats |
| Windows (WIC) | HEIF Image Extension + HEVC Video Extensions (paid in the Store) | HEIF Image Extension + AV1 Video Extension | JPEG XL Image Extension (Store) | Raw Image Extension (Store) |
| Linux | no single system decoder; libheif / gdk-pixbuf loader | same | same | LibRaw / darktable |

Windows depends on Store extensions that offline or managed machines often lack, so a
platform probe must run first (`MFTEnumEx` for the HEVC/AV1 MFT, or try
`CreateDecoderFromFilename`); a missing extension must degrade to the same
`unsupported_format` error, never a crash or a generic decode error.

## macOS ImageIO route in the viewer (implemented)

The macOS GUI (`peekaboo-app`) decodes HEIC/HEIF, AVIF, WebP, JPEG XL, camera RAW,
and (since FMT-03) GIF, TIFF, BMP, ICO, PSD and SVG through the system **ImageIO**
framework (`crates/peekaboo-app/src/macos_imageio.rs`, linked with
`#[link(name = "ImageIO", kind = "framework")]`; no new crate dependency,
no network, core stays framework-free per INF-01):

- **Bounded proxy, never a full-frame allocation.** ImageIO returns an EXIF-oriented
  thumbnail whose longest edge is chosen so the RGBA frame fits the profile's
  `DecodeLimits::max_alloc_bytes` (24 MB at `default` → a 12 MP HEIC is shown as a
  ~2896×2172 proxy; `roomy` keeps more pixels). The proxy is encoded as a fast RGBA PNG
  into `<cache>/.codec/<fingerprint>.png` and then runs through the normal
  `ingest_first_frame` / `IngestCache::prepare` tile pipeline, so streaming tiles, the
  histogram and quota accounting work unchanged. `.codec` is a hidden directory, so
  `IngestCache::evict` skips it and `IngestCache::clear` removes it with the cache.
- **Original identity preserved.** The title, sidebar, EXIF lookup and strip selection
  keep the user's original path and format label (`HEIC`, `AVIF`, `WebP`, `JPEG XL`,
  `RAW`, `GIF`, `TIFF`, `BMP`, `ICO`, `PSD`, `SVG`); only the decoded pixel source is the proxy.
- **Animated sources.** `CGImageSourceGetCount` reports the frame count in the canvas
  overlay and sidebar (`· N 帧（首帧）` / `动画: N 帧（显示首帧）`). Animated GIF (and
  other multi-frame containers) currently show the **first frame**; frame playback is
  deferred and tracked separately.
- **Thumbnail strip.** `peekaboo-core::strip` now lists these extensions, and the shell
  decodes their strip thumbnails through ImageIO's downscaling thumbnail API
  (`codec_bridge::thumbnail_rgba`); JPEG/PNG still use the core decoders.
- **Fallback.** On non-macOS targets `codec_bridge` passes the path straight through and
  core reports its structured `unsupported_format` error, unchanged.
- **Tests.** `macos_imageio` round-trips a `sips`-encoded HEIC (proxy + thumbnail) and
  checks the proxy budget, decodes GIF / TIFF / BMP proxies and verifies the frame count
  of a minimal 2-frame GIF; `codec_bridge` verifies the `.codec` proxy cache and that core
  ingests the proxy end to end; `strip` checks the extended extension list.

Not yet covered: CLI/MCP commands (`peekaboo info`, `compare`, `convert`, …) still report
`unsupported_format` for these families; only the GUI has the ImageIO route.

## Proposed architecture (for M3-05)

1. **Platform decoder layer (preferred).** A small crate outside `peekaboo-core` (e.g.
   `peekaboo-codecs`, called by the CLI/GUI) that decodes through ImageIO on macOS and WIC
   on Windows into RGBA frames handed to the existing `DecodeLimits` + tiling pipeline.
   Enabled only when the runtime probe succeeds.
2. **Pure-Rust sidecar fallback.** A `codec` pack built on `peekaboo-packs`' line-JSON
   protocol (`heifer` decode-only + `jxl-oxide`), e.g.
   `{"op":"decode","path":"…","max_edge":…}` → temporary PNG or raw RGBA. Installed on
   demand, SHA-256 verified, never bundled with the default binary.
3. **RAW: platform or external sidecar only** — ImageIO, the Windows Raw Image Extension,
   or `darktable-cli` / LibRaw in a separate process. LGPL code is never linked into
   Peekaboo binaries and no demosaic is re-implemented.

`peekaboo-core` keeps doing only what M3-06 added: sniffing bytes, naming the format and
reporting the capability.

## Risks and open questions

- **Patents.** HEIC (HEVC) and AVIF (AV1) touch patent pools; both `heifer` and
  `zune-heic` state that their source licence grants no patent rights. Needs a product
  decision before any distribution beyond internal use.
- **Maturity.** `heifer` and `zune-heic` are young; before adoption, run malformed and
  fuzzed samples through them and keep every decode under `DecodeLimits` (check container
  dimensions before allocating, to stop decompression bombs).
- **Binary size.** A linked HEIC/AVIF decoder grows the binary noticeably; keep it behind
  a feature or in a sidecar so default artefacts do not change.
- **Windows Store extensions** are a hard dependency for the platform route; the sidecar
  fallback covers machines without them.
- **Thumbnail strip.** `peekaboo-core::strip` now lists the optional families too; the
  macOS shell decodes their thumbnails via ImageIO, other targets fail them gracefully.
  When a cross-platform decoder lands, the strip should switch to sniffing instead of the
  extension list.

### Codec pack sidecar (M3-07 → the M3-05b step above)

`packs/codec/` is the pure-Rust sidecar from step 2, built as a local pack:

- Standalone crate (`peekaboo-codec`, empty `[workspace]`, excluded from the root workspace,
  never linked into `peekaboo-core` / `peekaboo-gui` / `peekaboo-mcp`; `dev-loop/audit.py`
  enforces this as check M3-07).
- Dependencies: `heifer` 1.9 (`default-features = false`, features `heic`, `avif`),
  `jxl-oxide` 0.12, `png` 0.18, `serde`/`serde_json` — all MIT/Apache-2.0.
- Protocol: `ping`, `info` (header-only width/height) and `decode` (`path` → `out` PNG, plus
  optional `max_pixels`, default 50 MP, hard cap 200 MP). Errors are structured replies and
  never crash the sidecar; a decode above the pixel budget fails before anything is written.
- Build/install: `bash packs/codec/build.sh` (macOS/Linux) or `powershell -File
  packs\codec\build.ps1` (Windows) → `cargo build --release` → merge manifest → `peekaboo
  pack install codec --allow-writes --from-local`. Details and the verified transcript are
  in [PACKS.md](PACKS.md#local-codec-pack-m3-07).
- The CLI/MCP do **not** invoke the pack automatically yet: `peekaboo info` still reports
  `unsupported_format` for HEIC/AVIF/JPEG XL until a host-side route lands (candidate:
  `peekaboo decode`-style hand-off or CLI fallback when the pack is installed).

## Next steps (M3-05)

- `M3-05a` → **done as M3-06** (sniffing, `unsupported_format`, `peekaboo formats`).
- `M3-05b` → **done as M3-07** (`packs/codec` sidecar: `heifer` + `jxl-oxide` to PNG).
- `M3-05c`: macOS ImageIO / Windows WIC platform shim with a runtime probe, plus wiring a
  host-side route so `peekaboo info`/decode can use the installed codec pack. (macOS GUI
  ImageIO shim is done; Windows WIC and the CLI/MCP host route are still open.)
- `M3-05d`: RAW through the platform route and a Linux sidecar evaluation.

## References

- crates.io: `jxl-oxide`, `heifer`, `zune-heic`, `rawloader`, `libheif-rs`, `avif-decode`, `zenavif`
- libraw.org licence terms (LGPL-2.1 / CDDL-1.0 dual licence)
- Microsoft Learn: "HEIF extension codec" (WIC; HEVC/AV1 extensions installed from the Store)
- Apple ImageIO format support depends on the OS version — verify on the target machine