# Optional AI packs (M4-04)

Peekaboo's core viewer is **fully offline**: no binary in `peekaboo-core`, `peekaboo-gui`
or `peekaboo-mcp` links `peekaboo-packs`, no HTTP/TLS crate is linked anywhere, and no
pack is downloaded, unpacked or started unless a caller explicitly asks for one. There
is no telemetry, no update check and no background daemon.

AI capabilities (OCR, upscaling/denoising, background removal — M4-01…M4-03) and optional
image codecs (HEIC / AVIF / JPEG XL / PSD-PSB composite — M3-07, FMT-05) are **opt-in sidecar processes** managed by
`crates/peekaboo-packs`. The local OCR packs are implemented in `packs/ocr/` (macOS)
and `packs/ocr-windows/` (Windows), the codec pack (M3-07) in `packs/codec/`;
upscaling/denoising and background removal remain future packs.

## Lifecycle

| State | Trigger | Behaviour |
| --- | --- | --- |
| Declared | `packs.json` present | Read-only; `peekaboo pack list` / `peekaboo pack status` parse the manifest and report `installed`, `available`, `quarantined` and `reason` with no network |
| Downloaded | `peekaboo pack install <NAME> --allow-writes` or `peekaboo pack run <NAME> --allow-download` | Fetches a single HTTPS payload, verifies SHA-256, installs `<root>/<name>/<version>/<binary>` with mode `0755`; payload is discarded on any failure |
| Installed locally | `peekaboo pack install <NAME> --allow-writes --from-local <PATH>` | For packs without a `url` (locally built binaries): verifies the source file against `sha256`, copies it into `<root>/<name>/<version>/<binary>` with mode `0755`; no network, source untouched |
| Running | `pack run` or a host calling `PackSupervisor::call` | Spawned on demand from the digest-verified executable; line-delimited JSON over stdin/stdout; reused while busy; one reply is awaited up to `timeout_secs` (default 30, max 300) |
| Idle exit | `idle_secs` (default 30, max 3600) without a request | In-process reaper kills the child and joins its reader thread; `Drop` of the supervisor kills all remaining children, so no sidecar outlives its host |
| Quarantined | 3 crashes within 5 minutes (spawn failure, non-zero exit, broken pipe, timeout or disconnect) | Refuses to launch until an explicit `peekaboo pack reset <NAME>`; `pack status` reports `quarantined: true` with a `reason`, the GUI disables OCR extraction and shows the same reason |
| Removed | `peekaboo pack remove <NAME> --allow-writes` | Deletes `<root>/<name>` |

Nothing runs at startup; on-disk digest verification happens before every launch. A digest
mismatch refuses to launch the pack with the structured CLI error `pack_digest_mismatch`
(never silently re-downloads or runs tampered bytes).

## Manifest

Default path: `PEEKABOO_PACKS_MANIFEST`, otherwise `<root>/packs.json`. An absent
manifest means zero declared packs.

```json
{
  "schema_version": 1,
  "packs": [
    {
      "name": "ocr",
      "version": "0.1.0",
      "url": "https://example.invalid/peekaboo-ocr-0.1.0",
      "sha256": "<64 lowercase hex characters>",
      "binary": "peekaboo-ocr",
      "platforms": ["macos", "windows"],
      "args": ["--line-json"],
      "idle_secs": 30,
      "timeout_secs": 120,
      "description": "Optional local OCR sidecar"
    }
  ]
}
```

Validation rules enforced by `peekaboo_packs::PackManifest`:

- `name`: `^[a-z0-9][a-z0-9-]{0,63}$`, no `--` or trailing `-`; `version`: 1–32 safe filename characters.
- `url`: optional; when present, HTTPS only, no whitespace/control characters, no userinfo
  (`@`) or `..`. Omit it for a local-only pack installed via `--from-local`.
- `sha256`: 64 hex characters; verified against the downloaded or local bytes before installation.
- `binary`: a single relative filename inside the installed pack directory, 1–128 ASCII letters,
  digits, `.`, `_` or `-`. Absolute paths, `/` or `\` separators, `:` drive prefixes, `..`
  traversal, a trailing `.` and non-native executable extensions are rejected: on macOS/Linux
  `.exe`, `.bat`, `.cmd`, `.ps1`, `.dll`, `.sh`, `.py`, `.js`, `.jar`, `.app` and similar script
  or foreign binaries are refused; on Windows the name must end with `.exe` and may not hide a
  script extension before it (e.g. `tool.sh.exe`). When omitted, it defaults to the pack name
  (`<name>.exe` on Windows).
- `platforms`: optional list of host tokens (`macos`, `windows`, `linux`); omitted or empty
  means every platform. Unknown tokens and duplicates are rejected. A pack that does not list
  the current host stays installed but reports `available: false` with a reason instead of
  being launched (`pack_unsupported`).
- `args`: at most 16 control-free strings.
- `idle_secs`: `1..=3600` (default 30); `timeout_secs`: `1..=300` (default 30). No duplicate names.
- **Model-weight governance (AGENT-12):** `semantic` (bool, default `false`) marks a semantic-AI pack. When `semantic: true`, all three fields `model_id` (upstream model/weight id, 1..=200 chars, control-free), `weight_license` (licence of the **weights**, which may differ from wrapper code) and `commercial_use` are **required** and enforced by `PackSpec::validate`. `commercial_use` must be one of `allowed`, `attribution-required`, `non-commercial-only`, `restricted` whenever present (on any pack). `pack list` and `pack status` include `model_id` / `weight_license` / `commercial_use` when declared.

Example semantic pack entry (`semantic: true`):

```json
{
  "name": "lama-erase",
  "version": "0.1.0",
  "sha256": "<64 lowercase hex characters>",
  "binary": "lama-erase",
  "semantic": true,
  "model_id": "Sanster/LaMa",
  "weight_license": "Apache-2.0",
  "commercial_use": "allowed",
  "description": "Local LaMa inpainting sidecar"
}
```

Weights under non-commercial licences (for example CC-BY-NC) must set `weight_license` to that licence and `commercial_use` to `"non-commercial-only"`; hosts and operators can then filter them out rather than relying on the repository's code licence.

Storage root: `PEEKABOO_PACKS_DIR`, otherwise macOS
`~/Library/Application Support/Peekaboo/packs`, Windows `%LOCALAPPDATA%\Peekaboo\packs`,
Linux `$XDG_DATA_HOME/peekaboo/packs` (or `~/.local/share/peekaboo/packs`).

## Capability status and crash quarantine (M4-06)

`peekaboo pack status [NAME] [--manifest PATH]` reports one entry per declared pack without
network access, downloads or process spawn:

```json
{
  "schema_version": 1,
  "root": "/Users/me/Library/Application Support/Peekaboo/packs",
  "manifest": "/Users/me/Library/Application Support/Peekaboo/packs/packs.json",
  "platform": "macos",
  "packs": [
    {
      "name": "ocr",
      "version": "0.1.0",
      "platform": "macos",
      "installed": true,
      "available": true,
      "quarantined": false,
      "path": "…/ocr/0.1.0/peekaboo-ocr",
      "sha256": "…",
      "idle_secs": 15,
      "timeout_secs": 120,
      "downloadable": false,
      "description": "Optional local OCR sidecar"
    }
  ]
}
```

`available` is true only when the binary is installed with a matching digest, the pack supports
the current host platform and it is not quarantined. `reason` is omitted when available and
otherwise explains why (`not installed`, unsupported platform, or the quarantine reason).
`peekaboo pack list` reports the same fields.

Crash-loop quarantine:

- A sidecar that fails **3 times within 5 minutes** (spawn failure, non-zero exit, broken pipe,
  timeout or protocol disconnect) is marked `quarantined: true`. `PackStore::resolve`,
  `PackSupervisor::call`, `peekaboo pack run` and the MCP/CLI/GUI OCR paths refuse to launch it
  until the operator runs `peekaboo pack reset <NAME>`.
- State lives in `<pack store root>/quarantine/<name>.json` (`schema_version: 1`, `name`,
  `crashes` Unix timestamps inside the window, `quarantined`, optional `reason`, `updated_secs`)
  and is written atomically. The CLI, `peekaboo-packs` and the GUI share the file directly; the
  MCP server mirrors the same format without linking the packs crate, so all surfaces agree on
  the state.
- `peekaboo pack reset <NAME>` deletes only that quarantine record (returns `reset: true/false`)
  and never touches installed pack files or the manifest.
- Quarantine failures use the structured CLI code `pack_quarantined`; a pinned digest mismatch
  uses `pack_digest_mismatch`; an unsupported platform uses `pack_unsupported`.
- **All semantic packs follow this rule (AGENT-12).** It applies not only to `ocr` (M4-06) and
  `PackStore::resolve`, but to every AI sidecar pack (`agent`, `retouch`, `upscale`, `bgremove`
  and future `semantic: true` packs). Quarantined semantic packs are omitted from MCP
  `tools/list` (`plan_edits` for `agent`, `retouch_image` for `retouch`, `upscale_image` for
  `upscale`, `remove_background` for `bgremove`, `ocr` for `ocr`) and refuse `tools/call` with
  `pack_quarantined`. Independent of quarantine, `tools/list` also omits write tools that the
  host's `--allow-writes` / `--allow-tool` permissions do not enable, and disabled tools refuse
  calls with `write_denied`.

## Local IOPaint / LaMa semantic pack (AGENT-14)

The `iopaint-lama` pack (`packs/iopaint/`) wraps open-source IOPaint with Local LaMa weights for `erase`, `inpaint` and `outpaint` on CPU, offline, behind the AGENT-12 envelope and the GUI retouch wire protocol. Its manifest entry declares `semantic: true`, `model_id: "lama"`, `weight_license: "Apache-2.0"`, `commercial_use: "allowed"`, an explicit local `sha256` (no `url`), `idle_secs: 30` and `timeout_secs: 180`. See [IOPAINT.md](IOPAINT.md) for installation, offline weight provisioning, contracts and quarantine behaviour.

## Local rembg / U²-Net semantic pack (AGENT-15)

The `bgremove` pack at version `0.2.0` from `packs/bgremove-rembg/` wraps rembg (MIT) with
U²-Net weights for CPU cutout (`transparent` / `white` / `black` / `#RRGGBB` backgrounds) on
every platform, giving Linux parity where no platform-native `bgremove` backend exists. It
installs into `<packs-root>/bgremove/0.2.0/peekaboo-bgremove` (newest version wins discovery,
so it also takes precedence over the native macOS/Windows `0.1.0` entries), writes a
`sha256`-pinned `packs.json` entry with `semantic: true`, `model_id: "u2net"`,
`weight_license: "Apache-2.0"`, `commercial_use: "allowed"`, `idle_secs: 30`,
`timeout_secs: 180`, and never downloads weights (only `u2net` / `u2netp` /
`u2net_human_seg` are accepted; `bria-rmbg` and cloud models are refused). Availability is
reported consistently: CLI `peekaboo pack status bgremove`, MCP `sidecar_status`, and the
GUI sidebar all resolve the same detection order (env → newest pack → `PATH`) and the same
quarantine file. See [REMBG.md](REMBG.md) for weight provisioning, contracts and errors.

## MCP pack lifecycle tools (AGENT-18)

Agents can self-service the entire pack lifecycle without CLI access: `pack_list` /
`pack_status` (read-only, including `quarantine_reason`), `pack_install` (`from_local` or
explicit `allow_download: true` **plus** host `--allow-download`), `pack_run` and `pack_reset`.
All three write tools are omitted from `tools/list` and refused with `write_denied` unless the
host enables `--allow-writes` / `--allow-tool`; `--scope` constrains pack store roots, local
install sources and declared output paths. The implementation lives in `peekaboo-sidecar::packstore`
because `peekaboo-mcp` cannot depend on `peekaboo-packs` (M4-04): it reads the same
`packs.json` schema, verifies the same SHA-256 pins, enforces `timeout_secs` with process-group
cleanup, and writes/reads the same `<packs-root>/quarantine/<pack>.json` records as M4-06. When a
pack is quarantined, `pack_run` returns `pack_quarantined`, its MCP tools disappear from
`tools/list`, `pack_status` exposes the exact reason, and `pack_reset` clears the record so
`tools/list` and subsequent calls recover immediately. See
`crates/peekaboo-mcp/tests/pack_lifecycle.rs` for a real stdio end-to-end test.

## Sidecar protocol

A sidecar reads one JSON object per line on stdin and writes one JSON object per line
on stdout (stderr is discarded). Requests time out after `timeout_secs` (30 s by
default); invalid JSON or a non-object reply fails the call with a structured error.
The host is responsible for idle shutdown and process cleanup — packs never
daemonize themselves.

## Downloader

`HttpFetcher` shells out to `curl` with `--proto =https --proto-redir =https` (or
`curl.exe`, falling back to PowerShell `Invoke-WebRequest` on Windows). No TLS crate
is added to the workspace, keeping the core binary small and licence-clean. Downloads
are opt-in: `--allow-writes` on `install`, or `--allow-download` on `run`; hosts that
forbid downloads can pass `OfflineFetcher` instead.

## Local OCR pack (M4-01)

`packs/ocr/` contains a standalone Swift sidecar (`peekaboo-ocr.swift`) backed by
Apple's **Vision** framework on macOS 13+. It is a separate process, never linked
into `peekaboo-core`, `peekaboo-gui` or `peekaboo-mcp`, requires no ONNX weights or
model download, and works fully offline once built. It recognises Simplified Chinese
and English by default (override with `PEEKABOO_OCR_LANGUAGES`); results include
`text`, per-line `blocks` (`text`, `confidence`, `bbox` in source pixels with a
top-left origin), `languages` and `schema_version: 1`.

Build and install it as a local pack (no `url` in the manifest, so no network path
is involved):

```bash
cargo build --release -p peekaboo-cli
bash packs/ocr/build.sh
```

`build.sh` compiles the sidecar with `swiftc`, computes its SHA-256, merges the
`ocr` entry into `<packs>/packs.json` (`idle_secs: 15`, `timeout_secs: 120` for
Vision's first language-model load) and installs it through
`peekaboo pack install ocr --allow-writes --from-local <built>`. Override
`PEEKABOO_PACKS_DIR`, `PEEKABOO_PACKS_MANIFEST`, `PEEKABOO_BIN` or
`PEEKABOO_OCR_BUILD_DIR` as needed.

The same binary speaks both protocols:

| Caller | Invocation | Request / response |
| --- | --- | --- |
| `peekaboo pack run ocr` | line-JSON on stdin/stdout | `{"op":"ocr","path":"..."}` or `{"op":"ping"}` → one JSON object per line; errors are returned as `{"schema_version":1,"error":"..."}` so the supervisor keeps the process alive |
| MCP `ocr` tool | `peekaboo-ocr <PATH>` | one JSON object on stdout, wrapped as `{"path":…,"result":…}`; discovery checks `PEEKABOO_OCR_BIN`, `PATH`, then the newest installed `ocr/<version>/peekaboo-ocr` in the pack store (offline, no manifest lookup, no download) |

Verified on macOS 27 with a 1200×400 PNG containing English and Simplified Chinese:
both `peekaboo pack run ocr` and the MCP `ocr` tool return
`"Hello Peekaboo\n你好 世界 2026"` with two blocks; subsequent calls take ~80 ms.

## Local codec pack (M3-07)

`packs/codec/` is a standalone Rust sidecar (`peekaboo-codec`, its own `[workspace]`, never
a member of the root workspace) that decodes the optional format families recognised by
[`peekaboo formats`](CLI.md#peekaboo-formats---pretty) into 8-bit PNG:

| Format | Decoder | Crate / licence |
| --- | --- | --- |
| HEIC / HEIF, AVIF | `heifer` 1.9 (`heic` + `avif` features, decode only, `#![forbid(unsafe_code)]`) | MIT OR Apache-2.0 |
| JPEG XL (container or naked codestream) | `jxl-oxide` 0.12 | MIT OR Apache-2.0 |
| PSD/PSB merged composite (8/16-bit RGB and grayscale, raw/RLE/ZIP/ZIP+prediction) | pure-Rust parser `packs/codec/src/psd.rs`, bounded by `max_pixels` / `max_alloc_bytes`; no layer, text or full PSD editing | Apache-2.0 |
| SVG/SVGZ static raster | `resvg` 0.45 (`text`, `system-fonts`), `<script>` rejected, `resources_dir: None` and external href resolvers return `None`, bounded by `max_pixels` / `max_alloc_bytes`; no external or network fetch | MIT OR Apache-2.0 |

It speaks the line-JSON protocol on stdin/stdout:

| Request | Reply |
| --- | --- |
| `{"op":"capabilities"}` (FMT-02 handshake) | `{"schema_version":1,"op":"capabilities","pong":true,"pack":"codec","version":"0.1.0","formats":["HEIC","AVIF","JPEG XL","PSD","PSB","SVG"],"region_decode":true,"scaled_decode":true,"tile_stream":true,"max_pixels":50000000,"licence":"Apache-2.0",…}` |
| `{"op":"ping"}` | `{"schema_version":1,"pong":true,"pack":"codec","version":"0.1.0","decoders":["HEIC","AVIF","JPEG XL","PSD","PSB","SVG"]}` |
| `{"op":"info","path":"photo.heic"}` | `{"schema_version":1,"op":"info","format":"HEIC","width":4032,"height":3024}` (header only) |
| `{"op":"decode","path":"photo.heic","out":"photo.png"}` | `{"schema_version":1,"op":"decode","format":"HEIC","width":4032,"height":3024,"color_type":"rgb","out":"photo.png","png_bytes":…}` |
| `{"op":"decode",…,"max_pixels":N}` | optional pixel budget; default 50 000 000, hard cap 200 000 000 |

### FMT-02 capability handshake and bounded region/tile stream

`ping` now returns the full capability handshake, and `{"op":"capabilities"}` returns the
same object (FMT-02): formats, `region_decode`, `scaled_decode`, `tile_stream`, `version`,
`max_pixels`, `max_alloc_bytes`, `max_output_bytes`, `max_tile_edge`, `licence` and
`patent_note`. The host validates the handshake before sending region work; older shims
that only answer `ping` degrade to a handshake with region/scaled/tile streaming disabled.

| Request | Reply |
| --- | --- |
| `{"op":"decode_region","path":"/abs/photo.heic","region":{"x":0,"y":0,"w":64,"h":48},"target":{"width":32,"height":24},"limits":{"max_alloc_bytes":…,"max_pixels":…,"max_output_bytes":…},"tile_size":256,"format":"rgba8"}` | one `{"schema_version":1,"event":"tile","pack":"codec","x":…,"y":…,"width":…,"height":…,"channels":4,"encoding":"base64","data":"…"}` line per bounded tile, then `{"schema_version":1,"event":"done","width":…,"height":…,"tiles":N,"wall_ms":…}` |

Every tile is at most `tile_size` (default 256, hard cap 1024) on a side and validated by
`peekaboo-codecs::region::decode_region_stream` before reaching the viewer (RGBA8 length,
base64, bounds, `DecodeLimits`, total output bytes). The pack decodes the source internally
within the pixel budget, but the viewer never allocates a full frame. Timeouts, crashes and
malformed lines produce `{"schema_version":1,"event":"error","pack":"codec","error":"…"}`
or a structured `decode_error` naming the pack; the viewer keeps its current frame instead
of drawing a black canvas. Contract tests in `crates/peekaboo-codecs/tests/contract.rs` cover
the handshake, a region stream, an unsupported format, a crashed pack and a missing pack.

Failures (invalid JSON, unknown op, missing file, unsupported bytes, pixel budget exceeded,
malformed image) reply `{"schema_version":1,"error":"…"}` and keep the process alive for the
supervisor to reuse. `out` must differ from `path` and is only written after the decode
succeeded. Opaque HEIC/AVIF photos are written as RGB PNG; with alpha as RGBA; JPEG XL keeps
its channel layout (`gray`, `gray_alpha`, `rgb`, `rgba`). HEVC/AV1 are patent-encumbered;
this pack is for internal/opt-in use (see [CODECS.md](CODECS.md#risks-and-open-questions)).

Build and install it as a local pack (no `url` in the manifest, no network involved):

```bash
cargo build --release -p peekaboo-cli
bash packs/codec/build.sh          # macOS / Linux
powershell -File packs\codec\build.ps1   # Windows
```

The build script compiles the sidecar with `cargo build --release`, computes its SHA-256,
merges the `codec` entry into `<packs>/packs.json` (`idle_secs: 15`, `timeout_secs: 120`)
and installs it through `peekaboo pack install codec --allow-writes --from-local <built>`.
Override `PEEKABOO_PACKS_DIR`, `PEEKABOO_PACKS_MANIFEST`, `PEEKABOO_BIN` or
`PEEKABOO_CODEC_BUILD_DIR` as needed. On Windows the manifest is written as UTF-8 without
a BOM (the manifest parser rejects a leading BOM).

The release sidecar measures **6.08 MiB** (6,371,872 bytes) on macOS 27.0.0 arm64 with FMT-06
(previously 4,634,848 bytes at FMT-05 and 4,568,320 bytes at commit `a96e9fe`, rustc 1.94.1); the measurement commands and per-codec costs are recorded under
[CODECS.md › Measured size cost of non-core codecs](CODECS.md#measured-size-cost-of-non-core-codecs),
and other platforms record their own measured size. Installing the pack is always this explicit
opt-in step: nothing downloads or installs it automatically.

Verified on Windows 11 (Windows reference machine, 2026-12-24) with the `packs/codec/testdata/` fixtures (a 16×12
solid-colour HEIC, AVIF and lossless JPEG XL, generated with `heifer`'s and `jxl-encoder`'s
encoders): `peekaboo pack run codec` answered `ping`, decoded all three files to PNG
(92/92/96 bytes) and `peekaboo info` read the PNGs back as `Png 16×12 Rgb8`.
`cargo test --manifest-path packs/codec/Cargo.toml` (also run on every platform in `.github/workflows/ci.yml`) covers the PSD/PSB composite fixtures generated by `packs/codec/testdata/gen_psd_fixtures.py` (RLE/ZIP/ZIP+prediction, 8/16-bit RGB/grayscale, unsupported mode and oversized headers) and the SVG/SVGZ fixtures generated by `packs/codec/testdata/gen_svg_fixtures.py` (basic shapes, gzip SVGZ, text with system-font fallback, external href ignored, `<script>` rejected, malformed XML and oversized raster), header detection, the protocol
errors, the pixel budget and all fixture decodes.

## OCR availability by platform (M4-01 / M4-05)

| Platform | Engine | Local build / install | Offline guarantee |
| --- | --- | --- | --- |
| macOS 13+ | Apple Vision (`VNRecognizeTextRequest`, zh-Hans + en-US by default) | `cargo build --release -p peekaboo-cli && bash packs/ocr/build.sh` | No ONNX weights or model download |
| Windows 10/11 | `Windows.Media.Ocr` (`OcrEngine`, installed Windows OCR language packs) | `cargo build --release -p peekaboo-cli && powershell -File packs\ocr-windows\build.ps1` | No model download; uses system language packs |
| Linux | none | — | Fails clearly with `pack_missing` until a local sidecar is provided via `PEEKABOO_OCR_BIN` |

Both sidecars emit the same JSON contract (`schema_version`, `text`, `blocks` with
`text` / `confidence` / `bbox` in source pixels, `languages`) and both speak the
line-JSON pack protocol as well as `<sidecar> <PATH>`. Windows sets `confidence: 1.0`
because `Windows.Media.Ocr` does not expose per-line confidence. `PEEKABOO_OCR_LANGUAGES`
overrides language selection on macOS; on Windows it selects among installed OCR
language packs and fails clearly if a requested pack is absent.

`packs/ocr-windows/build.ps1` compiles `peekaboo-ocr.cs` with the Windows-bundled
.NET Framework `csc.exe` (C# 5 compatible), WinRT metadata (`Windows.winmd`) and
`System.Runtime.WindowsRuntime.dll`, computes SHA-256, merges the `ocr` entry into
`<packs>/packs.json` (`binary: "peekaboo-ocr.exe"`, `idle_secs: 15`, `timeout_secs: 120`)
and installs it through `peekaboo pack install ocr --allow-writes --from-local <built>`.
No network access, no third-party runtime and no daemon. Override `PEEKABOO_PACKS_DIR`,
`PEEKABOO_PACKS_MANIFEST`, `PEEKABOO_BIN`, `PEEKABOO_OCR_VERSION` or
`PEEKABOO_OCR_BUILD_DIR` as needed.

Once installed, all three entry points work offline:

```bash
peekaboo ocr photo.jpg                                     # thin CLI alias
peekaboo pack run ocr --request '{"op":"ocr","path":"photo.jpg"}'
# MCP tool `ocr` (auto-discovers the installed pack or PEEKABOO_OCR_BIN)
```

## Windows local AI parity (M4-07)

| Capability | macOS | Windows 10/11 | Linux |
| --- | --- | --- | --- |
| Upscale / denoise / deblur | `packs/upscale/build.sh` — CPU Core Image | `packs/upscale-windows/build.ps1` — offline GDI+ (`System.Drawing`) | none bundled; `PEEKABOO_UPSCALE_BIN` |
| Background removal | `packs/bgremove/build.sh` — CPU Vision person segmentation; `packs/bgremove-rembg/build.sh` — rembg / U²-Net cutout | `packs/bgremove-windows/build.ps1` — offline GDI+ border-connected colour segmentation for uniform backdrops; `packs/bgremove-rembg/build.sh` — rembg / U²-Net cutout | `packs/bgremove-rembg/build.sh` — offline rembg / U²-Net CPU cutout (AGENT-15); `PEEKABOO_BGREMOVE_BIN` for any other local backend |

Both Windows sources are C# 5 compatible and compiled offline with the
Windows-bundled .NET Framework `csc.exe` (`System.Drawing.dll` and
`System.Web.Extensions.dll`). Each `build.ps1` computes SHA-256, merges its
entry into `<packs>/packs.json` (`binary: "peekaboo-upscale.exe"` /
`"peekaboo-bgremove.exe"`, `platforms: ["windows"]`, `idle_secs: 15`,
`timeout_secs: 180`, UTF-8 without BOM) and installs it through
`peekaboo pack install <name> --allow-writes --from-local <built>`. The GUI
discovers the installed `.exe` from the pack store (or from `PATH`) and the
`pack status` capability report shows `available: true` for both packs.
Missing framework or sidecar fails with the structured `pack_missing` error and
a hint naming `PEEKABOO_UPSCALE_BIN` / `PEEKABOO_BGREMOVE_BIN`; there is no
silent fallback to a network service.

`powershell -File packs\windows-ai-smoke.ps1` (also run on `windows-latest` in
`.github/workflows/ci.yml`) builds and installs both packs, asserts `pack status`,
and drives every enhancement mode and background fill on a deterministic 16×12
PNG fixture plus the existing-output error contract. Scope limits (algorithmic
enhancement rather than ML super-resolution; uniform backdrops rather than
general person matting) are documented in [UPSCALE.md](UPSCALE.md) and
[BG-REMOVE.md](BG-REMOVE.md).

## User-supplied local sidecar overrides (M4-08)

Hosts without a packaged sidecar (for example Linux) can point Peekaboo at a local executable through environment variables. Discovery is purely local: the env override first, then the newest pack in the pack store, then `PATH`. No model weights are bundled, downloaded or fetched over the network, and a sidecar that is not configured fails with `pack_missing` (CLI) or an actionable local-backend hint (GUI) that names the variable to set.

| Capability | Environment variable | Contract |
| --- | --- | --- |
| OCR | `PEEKABOO_OCR_BIN` | line-JSON pack protocol or `<sidecar> <PATH>` JSON result; `pack_missing` when absent |
| Upscale / denoise / deblur | `PEEKABOO_UPSCALE_BIN` | line-JSON `enhance` request/events (`docs/UPSCALE.md`) |
| Background removal | `PEEKABOO_BGREMOVE_BIN` | line-JSON request/events (`docs/BG-REMOVE.md`) |
| Local retouch (inpaint / erase / text) | `PEEKABOO_RETOUCH_BIN` | line-JSON retouch protocol (`docs/RETOUCH.md`) |
| Chat-edit agent | `PEEKABOO_AGENT_BIN` | line-JSON plan protocol (`docs/AGENT-EDIT.md`) |

The fake-sidecar tests in `peekaboo-app` exercise the OCR, upscale, background-removal, retouch and agent bridges; they run on Linux CI with `#!/bin/sh` stand-ins and prove the resolution precedence and the line-JSON round-trip without any model or network access.

## Licence and patent isolation per pack (FMT-02)

No optional codec or AI dependency is linked into `peekaboo-core`, `peekaboo-gui` or
`peekaboo-mcp`; every pack is a separate local process on the M4-04 lifecycle (explicit
install with SHA-256 verification or `--allow-download` opt-in, idle reaping, no telemetry).
`dev-loop/audit.py` enforces these boundaries on every run.

| Pack | Implementation / licence | Patent and distribution note |
| --- | --- | --- |
| `codec` | standalone `packs/codec` crate: `heifer` 1.9 + `jxl-oxide` 0.12 + `resvg` 0.45 (MIT OR Apache-2.0) + pure-Rust PSD/PSB composite parser, sidecar Apache-2.0 | **HEIC (HEVC) and AVIF (AV1) are patent-encumbered** and `heifer` grants no patent rights; opt-in/internal distribution only. JPEG XL has no known patent pool. |
| `platform-codec` | system ImageIO (macOS) / Windows WIC + Store extensions, local shims Apache-2.0 | Uses the OS/Store codec licence already accepted by the user; Peekaboo ships no decoder and grants no patent rights. Store extensions are optional and probed at runtime. |
| `ocr` | Apple Vision (`packs/ocr`) / `Windows.Media.Ocr` (`packs/ocr-windows`), local shims Apache-2.0 | OS framework only, no downloaded model weights, no third-party codec. |
| `upscale` | macOS CPU Core Image (`packs/upscale`) and Windows GDI+ (`packs/upscale-windows`), Apache-2.0 | System frameworks, no shipped model; algorithmic enhancement, `deblur` is a sharpening approximation. |
| `bgremove` | macOS CPU Vision person segmentation (`packs/bgremove`) and Windows GDI+ colour segmentation (`packs/bgremove-windows`), Apache-2.0 | System frameworks, no shipped model; macOS person segmentation only, Windows uniform backdrops only. |
| `bgremove` (rembg variant) | `packs/bgremove-rembg` — rembg (MIT) wrapper + U²-Net ONNX weights (Apache-2.0), operator-provisioned | No bundled weights; local CPU inference with `HF_HUB_OFFLINE=1`; `bria-rmbg` (paid commercial weights) and `withoutbg`/`atlascloud` cloud models refused. |
| `print` | Windows `System.Drawing.Printing.PrintDialog` (`packs/print-windows`), Apache-2.0 | OS print framework, no third-party print stack; Linux uses `lp` / a locally generated PDF instead. |
| `retouch` / `agent` | offline line-JSON adapters (`packs/retouch`, `packs/agent`), Apache-2.0 | No model weights, no network client; any local LLM/backend is supplied and licensed by the user. |

## Verification

`python3 dev-loop/audit.py` asserts that `peekaboo-core`, `peekaboo-app` and
`peekaboo-mcp` never reach `peekaboo-packs`, that `peekaboo-packs` links no
runtime/GC/WebView/JS/model-weight crate, and that no Rust source contains telemetry
or update-check markers. `cargo test -p peekaboo-packs` runs a real child-process
lifecycle test covering on-demand download, digest check, request reuse, idle exit,
respawn and shutdown, plus crash-loop quarantine until reset; `peekaboo-packs` unit tests
cover executable path traversal and non-native extension rejection, and the CLI tests cover
`pack status`, `pack reset` and a digest mismatch refusal.
