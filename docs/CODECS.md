# Optional image codecs and format tiering policy (M3-05 / M3-06 / FMT-01)

Status: **M3-06 implemented** (magic-number sniffing, structured `unsupported_format`
error, `peekaboo formats` capability report, no new dependencies), **M3-07 implemented**
(the opt-in local codec pack in `packs/codec/`: HEIC/AVIF via `heifer`, JPEG XL via
`jxl-oxide`, line-JSON sidecar), **FMT-05 implemented** (cross-platform PSD/PSB merged-composite preview in `packs/codec`, bounded pure-Rust parser + CI fixtures), **FMT-06 implemented** (static SVG/SVGZ raster preview through `resvg`, shared GUI/CLI/MCP host route + CI fixtures), **M3-05 implemented** (opt-in offline platform decoder
shims in `packs/platform-codec/` for macOS ImageIO and Windows WIC, plus the
`peekaboo-codecs` host route used by CLI and MCP), **macOS GUI ImageIO route implemented**
(bounded proxy transcode in `peekaboo-app`, see below), and **FMT-01 policy recorded**
(three tiers, default-binary entry rule, measured size costs and the unsupported-format
answer below). RAW through the platform route is implemented where the OS declares a
RAW decoder; a Linux RAW sidecar evaluation remains open.

Peekaboo decodes **JPEG and PNG** with its built-in decoders (`image` features `jpeg`,
`png`; `zune-jpeg` for the reduced-IDCT thumbnail path). HEIC, AVIF, JPEG XL, PSD/PSB, SVG/SVGZ and camera
RAW are recognised by header bytes and reported as **optional** formats: they need an OS
codec or a sidecar pack, and never grow the default binary.

## Format tiering policy (FMT-01)

Recorded 2026-12-25 for [`docs/VIEWING.md` §9.7](VIEWING.md#97-formats-on-demand-core-feature-or-pack).
Three tiers decide where a format lives; the choice is a written rule, not a case-by-case
argument. This policy is consistent with the M3-05 selection draft below (platform decoder
first, pure-Rust sidecar second, RAW OS/external only) and with the M4-04 pack lifecycle in
[PACKS.md](PACKS.md) (explicit opt-in, HTTPS + SHA-256 or local `--from-local`, idle reaping,
no telemetry).

### The three tiers

| Tier | Formats | How it ships | Decoder |
| --- | --- | --- | --- |
| **in-core** | JPEG (`.jpg`, `.jpeg`), PNG (`.png`) | always compiled into every binary (`peekaboo`, `peekaboo-mcp`, `peekaboo-gui`); no cargo feature, no pack, no runtime dependency | `peekaboo-core` built-ins: `image` 0.25 with only `png` + `jpeg` features, plus direct streaming `zune-jpeg` for full JPEG; `peekaboo formats` reports `decoder: "builtin"`, `available: true` |
| **cargo feature** | none today (reserved tier; §9.7 named WebP, GIF and a cheap pure-Rust AVIF as examples) | non-default compile-time opt-in (`--features`); never part of the default artefacts; size cost stated in the PR and measured like the table below | feature-gated decoder in `peekaboo-core`; still bound by the licence and patent parts of the entry rule |
| **runtime pack** | HEIC/HEIF, AVIF, JPEG XL, PSD/PSB merged composite, SVG/SVGZ static raster (`codec` pack); RAW (`raw` pack, planned); anything platform-bound | separate process on the M4-04 lifecycle ([PACKS.md](PACKS.md)); never linked into `peekaboo-core`, `peekaboo-gui` or `peekaboo-mcp`, never installed or started automatically | `packs/codec` sidecar (`heifer` 1.9 for HEIC/AVIF, `jxl-oxide` 0.12 for JPEG XL, pure-Rust PSD/PSB composite parser, `resvg` 0.45 for static SVG/SVGZ); RAW through an OS codec or an external sidecar; on the macOS GUI the platform ImageIO route also decodes HEIC/HEIF, AVIF, WebP, JPEG XL, RAW, GIF, TIFF, BMP, ICO, PSD and SVG with no bundled codec |

No workspace crate currently declares an optional format feature, so the cargo-feature tier is
empty: the only formats linked into the binaries are JPEG and PNG. A format that is not in-core
is never pulled into the default binary by enabling a pack; the `codec` and `ocr` packs are
separate processes in the local pack store.

**Measured exception (M1-33):** `gpui 0.2.2` depends on `image 0.25` with default features, so
cargo feature unification still links `image`'s **AVIF encoder** (`ravif` → `rav1e` /
`avif-serialize`) into `peekaboo-gui` even though `peekaboo-core` only requests `png` + `jpeg`.
This is an unused transitive encoder, not an AVIF decoder, and it adds **782,032 B (0.75 MiB,
−13.5 % if removed)** to the macOS release GUI binary (5.53 → 4.79 MiB) and 30 transitive crates.
Keeping upstream `gpui` unpatched is a documented trade-off, with the resulting GUI size gated in
CI; see [BENCHMARKS.md](BENCHMARKS.md#m1-33-gui-dependency-bloat-and-binary-size-gate-2026-12-28-macos-2701-apple-m4)
and [`benchmarks/m1-33-binary-sizes.json`](benchmarks/m1-33-binary-sizes.json).

### Entry rule for the default binary

A codec joins the default binary only if **all four** of these hold:

1. **Size budget:** it adds at most **256 KiB** (262,144 bytes) to `peekaboo-gui`, measured in a
   release build on a stated platform and commit with the exact command (rules in
   [BENCHMARKS.md](BENCHMARKS.md)).
2. **Binary gate:** the binary stays within its gate in [BENCHMARKS.md](BENCHMARKS.md) —
   `peekaboo` ≤ 3.2 MiB, `peekaboo-mcp` ≤ 3.2 MiB, `peekaboo-gui` ≤ 4.0 MiB. The gate is not
   moved for a codec. (The recorded macOS 5.17 MiB at `8af8aec` and Windows 4.58 MiB at
   `67b6946` are open misses in BENCHMARKS, tracked by M1-33; until they are fixed this
   condition alone blocks additions.)
3. **Licence:** the codec and its direct dependencies are **MIT or Apache-2.0**
   (`ALLOWED_LICENSES` in `dev-loop/audit.py`). LGPL/AGPL/GPL-family codecs (LibRaw, LibRaw
   wrappers, `rawloader`, `rawspeed`, `libheif` with its LGPL core) are not admitted even when a
   wrapper crate is permissive.
4. **No patent encumbrance.**

Otherwise the codec goes to a cargo feature or, more usually, a runtime pack. Applying the rule
to the candidates:

- **HEIC and AVIF** fail condition 4: HEVC and AV1 are patent-encumbered and `heifer`/`zune-heic`
  grant no patent rights (see [Risks](#risks-and-open-questions)); they also fail condition 1
  with the measurements below. They stay in the `codec` pack / OS codec route.
- **JPEG XL** (`jxl-oxide`, MIT OR Apache-2.0, no known patent pool) fails condition 1: it adds
  1,653.5 KiB when measured alone, over six times the 256 KiB budget. It stays in the `codec`
  pack.
- **RAW** fails condition 3: there is no licence-clean Rust RAW decoder; only an OS codec
  (macOS ImageIO, Windows Raw Image Extension) or an external sidecar (LibRaw /
  `darktable-cli`) is allowed, and no RAW code is linked into any Peekaboo binary.

### Measured size cost of non-core codecs

All rows are **measured, not estimated**. Platform: macOS 27.0.1 (26A434), Apple M4 (arm64),
`cargo`/`rustc` 1.94.1, release build. Commit: `a96e9fe` — `packs/codec/` is a standalone
crate unchanged since `68865b2`, so concurrent root-workspace edits do not affect these
numbers. Release profile comes from `packs/codec/Cargo.toml`: `lto = "thin"`,
`codegen-units = 1`, `strip = true`.

Full shipped pack (from the repository root):

```bash
cargo build --release --offline --manifest-path packs/codec/Cargo.toml --target-dir target/codec-pack
stat -f %z target/codec-pack/release/peekaboo-codec
# 6371872  (6.08 MiB); sha256 ea6e32053d3723bb7c9e693bdd40e0b3020481d774838c0321612e3e353fd77e
```

Per-codec attribution: the same source was built from scratch copies under `/tmp` with only
`Cargo.toml` changed (`heifer` removed, `jxl-oxide` removed, or `heifer` features narrowed to
`["heic"]` / `["avif"]`; disabled decode arms return a structured error). Same release profile
and the same target directory; one command per variant:

```bash
cargo build --release --offline --manifest-path <variant>/Cargo.toml --target-dir target/codec-pack
stat -f %z target/codec-pack/release/peekaboo-codec
```

| Variant (codecs in binary) | Release binary | Added over the no-codec base | Decision under the entry rule |
| --- | --- | --- | --- |
| `codec` full pack: HEIC + AVIF + JPEG XL | 4,568,320 B (4.36 MiB) | +4,132,064 B (+4,035.2 KiB) | runtime pack `codec` (measured at `a96e9fe`, before FMT-05) |
| `codec` full pack + PSD/PSB composite (FMT-05) | 4,634,848 B (4.42 MiB) | +66,528 B (+65.0 KiB) over the `a96e9fe` pack | runtime pack `codec` (measured 2026-12-30, macOS 27.0.0 arm64, rustc 1.94.1) |
| `codec` full pack + PSD/PSB + SVG/SVGZ (FMT-06) | **6,371,872 B (6.08 MiB)** | +1,737,024 B (+1,696.5 KiB) over the FMT-05 pack (`resvg` + `usvg` + `fontdb`) | runtime pack `codec` (measured 2026-12-30, macOS 27.0.0 arm64, rustc 1.94.1) |
| `heifer` both features: HEIC + AVIF | 2,943,568 B (2.81 MiB) | +2,507,312 B (+2,448.5 KiB) | fails rule 1 and 4 |
| `heifer` `heic` only: HEIC | 1,457,136 B (1.39 MiB) | +1,020,880 B (+997.0 KiB) | fails rule 1 and 4 |
| `heifer` `avif` only: AVIF | 2,526,576 B (2.41 MiB) | +2,090,320 B (+2,041.3 KiB) | fails rule 1 and 4 |
| `jxl-oxide` only: JPEG XL | 2,129,488 B (2.03 MiB) | +1,693,232 B (+1,653.5 KiB) | fails rule 1 |
| no-codec base (protocol + `png` + `serde_json`, decoders disabled) | 436,256 B (426.0 KiB) | — | floor of the sidecar design |

Cross-checks on the same binaries: adding JPEG XL to the HEIC+AVIF pack adds **1,624,752 B
(1,586.7 KiB)**; adding `heifer` (HEIC+AVIF) to the JPEG XL pack adds **2,438,832 B
(2,381.7 KiB)**. Every single codec is over the 256 KiB budget (the smallest, HEIC-only, is
997.0 KiB, 3.9× the budget), so no non-core codec enters the default binary under the rule. The
full pack reproduces byte-for-byte (same size and SHA-256 on rebuild) and decoded the 16×12
HEIC/AVIF/JPEG XL fixtures in `packs/codec/testdata/` to 92/92/96-byte PNGs on this host.

RAW and platform codecs:

| Route | Measured cost | Command (macOS 27.0.1 arm64, commit `a96e9fe`) | Conclusion |
| --- | --- | --- | --- |
| RAW pack | no pack exists (`packs/` has only `codec` and `ocr`), so no pack size to report; `grep -ciE 'rawloader\|rawler\|libraw\|rawspeed' Cargo.lock packs/codec/Cargo.lock` prints `0` and `0` | `ls packs; grep -ciE 'rawloader\|rawler\|libraw\|rawspeed' Cargo.lock packs/codec/Cargo.lock` | planned `raw` pack (ASSOC-01 already reserves the name); must publish its own measured size before it is offered or associated |
| RAW and other OS formats (macOS GUI) | **0 bytes** of statically linked codec library; macOS `ImageIO` is a dynamically linked system framework, reached through the existing shim whose own object code is part of the recorded `peekaboo-gui` baseline | `otool -L target/release/peekaboo-gui \| grep -i imageio` → `/System/Library/Frameworks/ImageIO.framework/Versions/A/ImageIO` | platform route only; no Rust crate, no bundled codec, no licence/patent code in the binary; no marginal binary delta was isolated for the shim itself |
| OS extensions beyond `peekaboo formats` (WebP, GIF, TIFF, BMP, ICO, PSD, SVG) | same 0-byte static codec cost | same `otool -L` command | macOS GUI only through ImageIO; not in the `format_capabilities()` table and not available on other targets yet |

### Unsupported format: name the pack, its size and one install command

When a format is recognised but no decoder is available, the answer must name the required
pack, give that pack's measured size, and print **one** install command — whether the answer is
the CLI's `unsupported_format` JSON, the GUI error guidance, or a future pack-aware surface.
The message prints only the single command for the host platform (not a menu). It must never
download, spawn, install or write anything on its own.

| Format | Required pack | Pack size (measured, macOS arm64) | One install command |
| --- | --- | --- | --- |
| HEIC/HEIF, AVIF, JPEG XL, PSD/PSB (merged composite), SVG/SVGZ (static raster) | `codec` | **6.08 MiB** (6,371,872 B, release sidecar above; a published platform build records its own measured size) | `bash packs/codec/build.sh` (macOS/Linux) or `powershell -File packs\codec\build.ps1` (Windows); both run the M4-04 local install `peekaboo pack install codec --allow-writes --from-local <built>`. Once a manifest carries an HTTPS `url`, the single command is `peekaboo pack install codec --allow-writes` |
| RAW | `raw` (planned, not published) | no published pack, so no size exists yet | none exists yet — use an OS codec (macOS ImageIO; Windows Raw Image Extension) or an external sidecar (`darktable-cli` / LibRaw). Do not print a fake install command |

Example of the message shape for HEIC (the core `OptionalFormat::hint`, emitted by CLI and MCP
`unsupported_format` errors, carries exactly this information):

```json
{"schema_version":1,"error":{"code":"unsupported_format","message":"unsupported format HEIC: install the optional 'codec' pack (6.08 MiB) with `bash packs/codec/build.sh`, or use an OS codec (macOS ImageIO; Windows HEIF Image Extension + HEVC Video Extensions)","format":"HEIC"}}
```

Why nothing is installed silently: `peekaboo-core` does not link `peekaboo-packs` or any
HTTP/TLS crate; `format_capabilities()` is a build-time fact and probes neither OS codecs nor
packs; `peekaboo pack install` rejects the call with `write_denied` unless `--allow-writes` is
passed; `pack run` downloads only on an explicit `--allow-download` or a host
`PackSupervisor::call`; error paths only format text. Installing a pack is a deliberate user
action through the M4-04 lifecycle, and the GUI keeps showing its structured error guidance
rather than a black canvas or an unsolicited installer.

### Current implementation status and remaining gaps (FMT-01)

`crates/peekaboo-core/src/formats.rs` (`OptionalFormat::hint`) now names the required `codec`
pack, its measured 6.08 MiB size and exactly one install command for the host platform
(`bash packs/codec/build.sh` on Unix, `powershell -File packs\codec\build.ps1` on Windows), and
the same text feeds `DecodeError::UnsupportedFormat`, the `formats` capability report and the
CLI/MCP `unsupported_format` errors; `optional_hints_name_the_pack_size_and_one_install_command`
guards it. RAW names the planned `raw` pack and deliberately prints no install command because
no such pack exists yet.

The other pack-aware surfaces share these facts through
`peekaboo_core::formats::{CODEC_PACK_SIZE, CODEC_PACK_INSTALL, pack_for_format, pack_unavailable_reason}`:

- `crates/peekaboo-cli/src/assoc.rs` (`assoc status` / `install` / `remove`) maps formats with
  `pack_for_format` and renders skipped rows with `pack_unavailable_reason`, so HEIC/AVIF/JPEG XL/PSD/PSB/SVG
  now read: codec pack 'codec' is not installed (6.08 MiB); install it with
  `bash packs/codec/build.sh` (explicit, no download) — the PowerShell command on Windows.
  RAW reads: codec pack 'raw' is not installed (planned; no published build or size yet).
- The macOS GUI guidance (`crates/peekaboo-app/src/welcome.rs`) names the `codec` pack, its
  6.08 MiB size and the single host install command for unsupported formats, and gives RAW an
  honest conversion route without a size or command. Neither surface auto-downloads or installs.

Remaining gap:

- The `raw` pack is planned only: `packs/` contains `codec` and `ocr`, and no RAW decoder is in
  `Cargo.lock`, so RAW cannot give a working install command or size yet; association must stay
  skipped until a `raw` pack is installed (M3-05d / FMT-02), at which point this table and the
  RAW hint must be amended with its measured size and command.

## What ships today (M3-06)

`peekaboo info` (and every other decode entry point) sniffs the first 64 bytes:

| Format | Magic bytes | Classified as |
| --- | --- | --- |
| HEIC / HEIF | ISO-BMFF `ftyp` with `heic`/`heix`/`hevc`/`hevx`/`heim`/`heis`/`hevm`/`hevs`/`mif1`/`msf1` and no `avif`-brand | `HEIC` |
| AVIF | ISO-BMFF `ftyp` with an `avif`/`avis` brand | `AVIF` |
| JPEG XL | container signature `\0\0\0\x0cJXL \r\n\x87\n` or naked codestream `FF 0A` | `JPEG XL` |
| PSD / PSB | `8BPS` signature (version 1 = PSD, 2 = PSB) | `PSD/PSB` |
| SVG / SVGZ | `<svg` root element (case-insensitive), or gzip magic `1F 8B` with `.svgz` extension | `SVG` |
| RAW | Canon CR3 (`ftyp` brand `crx `), Fujifilm RAF (`FUJIFILMCCD-RAW `), Sigma X3F (`FOVb`), Minolta MRW (`\0MRM`), or a TIFF-based container (`II*\0` / `MM\0*`) with a RAW extension (`.cr2`, `.nef`, `.arw`, `.dng`, `.rw2`, `.orf`, `.pef`, `.srw`, ...) | `RAW` |

Files in those families fail cleanly with a structured error instead of a generic
`decode_error`; the format name is stable for agents to branch on:

```json
{"schema_version":1,"error":{"code":"unsupported_format","message":"unsupported format HEIC: HEIC/HEIF is not decoded by this build; install the optional 'codec' pack (6.08 MiB) with `bash packs/codec/build.sh`, or use an OS codec (macOS ImageIO; Windows HEIF Image Extension + HEVC Video Extensions)","format":"HEIC"}}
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
    {"format": "PSD/PSB", "extensions": ["psd", "psb"], "decoder": "optional", "available": false, "hint": "…"},
    {"format": "SVG", "extensions": ["svg", "svgz"], "decoder": "optional", "available": false, "hint": "…"},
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

PSD/PSB merged-composite preview is **cross-platform** through the `codec` pack (FMT-05): 8/16-bit RGB and grayscale, raw/RLE/ZIP/ZIP+prediction, bounded by `max_pixels` and `max_alloc_bytes`; no layer, mask, adjustment, text or full PSD editing is claimed. A missing or unsupported composite returns a structured error.

Static SVG/SVGZ raster preview (FMT-06) is **cross-platform** through the same `codec` pack using `resvg` 0.45, independent of macOS ImageIO / Windows WIC. `<script>` elements are rejected, `resources_dir` is `None` and both `image_href` resolvers return `None` (no external file or network fetch). Raw SVG is capped at 2 MiB, SVGZ at 512 KiB compressed / 8 MiB decompressed, and raster pixels are bounded by `max_pixels` / `max_alloc_bytes`. Fonts are loaded from the local system font database only (`fontdb::load_system_fonts`); a missing family falls back to the system serif/default font and missing glyphs are omitted — no font is downloaded or embedded. GUI ingest and thumbnails, CLI `thumb`, and MCP `thumbnail` all use the shared `peekaboo-codecs` host route, which prefers the `codec` pack over OS-only shims for SVG.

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
- **Animated sources (FMT-04).** `CGImageSourceGetCount` reports the frame count in the
  titlebar subtitle and sidebar. Animated GIF/WebP/APNG default to the **first frame,
  paused** (no autoplay surprises). `⌥空格` toggles play/pause (100 ms interval, 10 fps),
  `⌥←` / `⌥→` step frames with wrap-around, and the bottom-right canvas bar shows
  `▶ / ⏸`, step buttons and `当前 / 总帧数`; the same actions live in the 图像 menu.
  `macos_imageio::decode_proxy_png_at` decodes one frame at a time under the same
  `DecodeLimits` budget into `<cache>/.codec/<fingerprint + frame>.png`; `FrameCache`
  keeps at most 8 frame proxies and removes evicted files. Switching frames preserves the
  current viewport and never writes to the source file.
- **Thumbnail strip.** `peekaboo-core::strip` now lists these extensions, and the shell
  decodes their strip thumbnails through ImageIO's downscaling thumbnail API
  (`codec_bridge::thumbnail_rgba`); JPEG/PNG still use the core decoders.
- **Fallback.** On non-macOS targets `codec_bridge` passes the path straight through and
  core reports its structured `unsupported_format` error, unchanged.
- **Tests.** `macos_imageio` round-trips a `sips`-encoded HEIC (proxy + thumbnail) and
  checks the proxy budget, decodes GIF / TIFF / BMP proxies and verifies the frame count
  and per-frame proxy decode of a minimal multi-frame GIF; `codec_bridge` verifies the
  `.codec` proxy cache, distinct frame proxies and that core ingests the proxy end to end;
  `animation` unit-tests playback bounds, frame stepping and bounded LRU eviction; `strip`
  checks the extended extension list.

CLI/MCP host route (M3-05): `peekaboo-codecs` is a small workspace crate used by the
CLI and MCP server (never by `peekaboo-core`). It discovers an opt-in local backend
in order — `PEEKABOO_CODEC_BIN`, the installed `platform-codec` shim, the pure-Rust
`codec` pack, then `peekaboo-codec` on `PATH` — and probes each with a `ping`
line-JSON request before use. On a supported format, the CLI rewrites image arguments
to a bounded temporary PNG proxy (`max_pixels` 50 MP, 128 MiB output cap, 180 s
timeout, deleted on exit) and restores the original path, format label and header
dimensions in JSON output; MCP applies the same rewrite to `tools/call` arguments
and results. Pixel results describe the proxy, not raw camera pixels, and the source
is never modified. A failed backend produces `decode_error` naming the pack; a format
with no backend still produces the structured `unsupported_format` error. No codec is
linked into any Peekaboo binary and no download or auto-install occurs.

Platform decoder shims (`packs/platform-codec/`, M3-05): the macOS ImageIO shim
(`peekaboo-platform-codec.swift`, `bash packs/platform-codec/build.sh`) probes
`CGImageSourceCopyTypeIdentifiers()` on `ping`; the Windows WIC shim
(`peekaboo-wic.cs`, `powershell -File packs\platform-codec\build.ps1`) probes installed
WIC decoders via the registry. Both speak the same `ping` / `info` / `decode` protocol
as `packs/codec`, so the platform decoder is preferred when its OS codec exists and
degrades cleanly to `unsupported_format` (or to the pure-Rust `codec` pack) when a
Store extension is missing.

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
- Protocol: `ping` / `capabilities` (FMT-02 handshake: formats, `region_decode`,
  `scaled_decode`, `tile_stream`, version, `DecodeLimits` ceilings, licence and patent note),
  `info` (header-only width/height), `decode` (`path` → `out` PNG, plus optional `max_pixels`,
  default 50 MP, hard cap 200 MP) and `decode_region` (region + target size + `DecodeLimits`
  → bounded base64 RGBA8 `tile` lines followed by `done`). Errors are structured replies and
  never crash the sidecar; a decode above the pixel budget fails before anything is written.
  `peekaboo-codecs::region` validates each tile (bounds, channels, base64, tile edge and
  output bytes) and kills the child on timeout, crash or malformed output, so the viewer never
  shows a black canvas. Contract tests in `crates/peekaboo-codecs/tests/contract.rs` cover the
  handshake, a region stream, an unsupported format, a crashed pack and a missing pack;
  per-pack licence and patent isolation is documented in [PACKS.md](PACKS.md#licence-and-patent-isolation-per-pack-fmt-02).
- Build/install: `bash packs/codec/build.sh` (macOS/Linux) or `powershell -File
  packs\codec\build.ps1` (Windows) → `cargo build --release` → merge manifest → `peekaboo
  pack install codec --allow-writes --from-local`. Details and the verified transcript are
  in [PACKS.md](PACKS.md#local-codec-pack-m3-07).
- The CLI/MCP do **not** invoke the pack automatically yet: `peekaboo info` still reports
  `unsupported_format` for HEIC/AVIF/JPEG XL/PSD/PSB/SVG until a host-side route lands (candidate:
  `peekaboo decode`-style hand-off or CLI fallback when the pack is installed).

## Next steps (M3-05)

- `M3-05a` → **done as M3-06** (sniffing, `unsupported_format`, `peekaboo formats`).
- `M3-05b` → **done as M3-07** (`packs/codec` sidecar: `heifer` + `jxl-oxide` to PNG).
- `M3-05c` → **done as M3-05**: macOS ImageIO / Windows WIC platform shims with a
  runtime probe (`packs/platform-codec/`), plus the `peekaboo-codecs` host route so
  CLI `peekaboo info` / pixel commands and MCP tools can use the installed platform
  shim or `codec` pack. The macOS GUI ImageIO route remains the direct GUI path.
- `M3-05d`: RAW through the platform route and a Linux sidecar evaluation. RAW now
  works through the platform shim wherever the OS declares a RAW decoder (macOS
  ImageIO reports `RAW` on this machine); a Linux RAW sidecar has not been evaluated.

## References

- crates.io: `jxl-oxide`, `heifer`, `zune-heic`, `rawloader`, `libheif-rs`, `avif-decode`, `zenavif`
- libraw.org licence terms (LGPL-2.1 / CDDL-1.0 dual licence)
- Microsoft Learn: "HEIF extension codec" (WIC; HEVC/AV1 extensions installed from the Store)
- Apple ImageIO format support depends on the OS version — verify on the target machine