# Agent-native contract

Peekaboo is built so that an AI agent can do everything a human can, without screen scraping or simulated input: a JSON CLI and an MCP stdio server over the same core.

## Principles

1. **Machine-readable first.** Data goes to stdout as JSON; diagnostics go to stderr.
2. **Read-only by default.** Any write operation requires an explicit opt-in (`--allow-writes` on the CLI and MCP server), never overwrites the input file, and a denied write returns a structured error rather than a silent no-op.
3. **No pixel decode unless asked.** Metadata commands read headers only, so an agent can inspect thousands of files cheaply.
4. **GUI parity.** Every capability added to the GUI must have a CLI/JSON equivalent.
5. **No network in the core.** No telemetry, no update checks, no background service. `peekaboo-core` stays network-free; a host may explicitly opt in to URL input with `--allow-download` on the CLI or MCP server (bounded temporary download, AGENT-02), or download first and pass a local path.
6. **AI features are sidecars.** OCR, upscaling and similar packs are separate processes, never linked into the core binary; bundled packs are installed explicitly from local builds with no automatic download or update check, and a manifest `url` pack is fetched only with explicit `--allow-download`. Sidecars are killed after idle. See [PACKS.md](PACKS.md) for the M4-04 lifecycle (SHA-256 verification, `--allow-writes` / `--allow-download`, no telemetry or update checks).

## Surfaces

| Surface | Status |
| --- | --- |
| CLI (`peekaboo`) | M0/M1/M2/M3/M4 — `info`, `formats`, `list`, `compare`, `pick-color`, `inspect`, `exif`, `histogram`, `scan`, `watch`, `batch`, `thumb`, `budget`, `pack`, `ocr`, `assoc`, `prepare`, `view`, `index` (refresh / stats / hashes / groups / collections), `cache`, `measure`; see [CLI.md](CLI.md) |
| MCP server (`peekaboo-mcp`, stdio) | M2/M3 — 24 read-only + 12 opt-in write tools; see below |
| GUI (`peekaboo-gui`) | M1/M3 — macOS, Windows and Linux (x11/wayland, M1-17) GPUI shells with shortcuts, gestures, thumbnail strip, EXIF rows, tile-based histogram sidebar, inspection toolkit (VIEW-02), measurement tools (VIEW-06) and A/B split/side-by-side comparison (VIEW-03; `peekaboo view --compare`) |

## MCP tools (M2)

`peekaboo-mcp` speaks newline-delimited JSON-RPC 2.0 over stdio (`initialize` → `tools/list` →
`tools/call`, protocol version `2024-11-05`), no threads, no network, no background processes.
Every tool result carries JSON text in `content[0].text` with `is_error` for failures; tools that
return visual image content append an MCP `image` block (`type: "image"`, `mimeType: "image/png"`,
base64 `data`) in `content[1]`, bounded by `--image-max-edge` (default 512 px) and
`--image-max-bytes` (default 1 MiB) on the server command line. Implemented:

| Tool | Read-only | Notes |
| --- | --- | --- |
| `view_image` | yes | AGENT-01: read-only visual perception via the bounded thumbnail pipeline (`core::thumbnail_rgba_region`); `path`, `size` (default 512, clamped to `--image-max-edge`), optional `region` and `profile`; returns metadata JSON plus a base64 PNG image block without writing to disk; exceeding `--image-max-bytes` returns structured `image_too_large` |
| `image_info` | yes | header only, [Image Info Schema v1](#image-info-schema-v1) (`core::image_info_v1`) |
| `list_images` | yes | directory enumeration with header metadata, unreadable entries skipped |
| `formats` | yes | built-in and optional format capability report for the host platform (`core::format_capabilities`) |
| `budget` | yes | enforced memory caps for `lean` / `default` / `roomy` |
| `compare_images` | yes | metadata differences + pixel diff (`changed_bbox` in `pixels` gives the absolute source-pixel bounding box of differing pixels, `null` when identical or dimensions differ) when dimensions match; optional `region` (`{x,y,w,h}`) scopes the diff and `profile` picks limits (`core::compare_images_region_with_profile`) |
| `pick_color` | yes | one pixel as RGBA + `#rrggbb` through the tile cache; optional `region` must contain the point, `profile`, `color_space` (`raw` default / `srgb`) and `rendering_intent` (`relative-colorimetric` default / `perceptual`) optional (`core::pick_color_region_with_color_space_and_intent`) |
| `inspect` | yes | magnifier / pixel-grid / channel-view equivalent (VIEW-02): samples the grid around `x`,`y` (`size` 1..=33, default 15) with optional `channel` (`rgb` / `r` / `g` / `b` / `a` / `luma`), `region` and `profile`; returns the centre pixel RGBA + `#rrggbb` + isolated value and row-major isolated `pixels` (`core::inspect_grid_from_file`) |
| `exif` | yes | EXIF entries from JPEG APP1 header without pixel decode; empty `entries` when absent/non-JPEG (`core::read_exif`) |
| `histogram` | yes | 256-bin RGB + luma histogram; exact census by default (`stride: 1`, `approximate: false`), optional `region`/`buckets`/`stride`/`profile`/`color_space`/`rendering_intent` (`core::histogram_file_region_with_color_space_and_intent`) |
| `ocr` | yes | optional `peekaboo-ocr` sidecar (macOS Vision / Windows.Media.Ocr pack); fails clearly when it is not installed, and is omitted from `tools/list` and refused with `pack_quarantined` while crash-loop quarantine is active |
| `thumbnail` | **no** | scaled JPEG decode; optional `region` crops the source ROI, `profile` optional; metadata policy (AGENT-07): `strip_metadata` (default `true` drops EXIF/GPS/XMP/IPTC) and `keep_icc` (default `false` re-embeds source ICC profile, failing loudly if absent); `image_content: true` appends a bounded base64 PNG block of the written thumbnail for visual verification; disabled unless the host passes `--allow-writes` |
| `convert` | **no** | convert to png/jpeg; `strip_metadata` (default `true`, `false` keeps EXIF) and `keep_icc` (default `false`, preserves ICC colour profile) per AGENT-07; response reports `metadata_stripped` and `metadata`; `return_image: true` appends a bounded base64 PNG block of the result for visual verification; disabled unless the host passes `--allow-writes` |
| `rename` | **no** | rename without clobbering; disabled unless the host passes `--allow-writes` |
| `batch` | **no** | runs a `convert`/`rename`/`resize`/`copy`/`watermark`/`crop`/`rotate`/`flip`/`annotate` plan (`plan` is a plan JSON file path or an inline `{operations: [...]}` object; `profile` optional; `crop` takes a `region` `"X,Y,W,H"` after EXIF orientation, `rotate` 90/180/270 degrees, `flip` `h`/`v`, `annotate` draws rect/arrow/text/mosaic primitives in display-oriented source pixels); `return_image: true` appends a bounded base64 PNG block of the first successful output; shares validation/execution with CLI `batch` via `core::batch`; disabled unless `--allow-writes` |
| `browse_groups` | yes | group live index records (IDX-04) by `directory` (default) or `capture-date` / `format` / `resolution` / `camera` / `tags`, with per-group counts, bytes and overlay facets; `index` optional |
| `collections` | yes | list virtual collections stored in the index, or show one collection's member paths (`name` optional); collections reference indexed paths only and never copy, move or rename files |
| `find_similar` | yes | rank indexed images by perceptual-hash (dHash) distance from a reference image, closest first (`path` required, `limit` 1..=100 default 20, `index` optional); uses hashes already stored in the index — run CLI `peekaboo index hashes` first; empty results with a hint when hashes are missing |
| `find_duplicates` | yes | group indexed images whose stored dHashes are within a Hamming distance into duplicate clusters, largest first (`max_distance` 0..=32 default 4, `index` optional); same prerequisite as `find_similar` |
| `sidecar_status` | yes | AGENT-15: report local availability, quarantine state, install hints and docs pointer for the optional sidecar backends `agent`, `retouch`, `upscale`, `bgremove` (same detection order as CLI `pack status` and the GUI: env → newest pack → `PATH`); read-only, never downloads or spawns |
| `collection_edit` | **no** | `action` = `create` / `add` / `remove` / `delete` on a virtual collection in the index (`name`, `paths` for create/add/remove, `index` optional); edits only the rebuildable index file, never user images; disabled unless `--allow-writes` |
| `measure_ruler` | yes | VIEW-06: Euclidean pixel distance and angle between `from`/`to` `{x,y}` points on one image (`core::measure_ruler_with_profile`) |
| `measure_palette` | yes | VIEW-06: top-N quantised colours with counts for an optional `region` (`top` 1..=64, default 8), bounded 5-bit/channel bucket table (`core::palette_region_with_profile`) |
| `measure_stats` | yes | VIEW-06: mean/median luma, min/max luma and clipping percentage for an optional `region` (`core::region_stats_with_profile`) |
| `measure_diff` | yes | VIEW-06: differing-pixel count, bounding box and channel deltas for two same-size images without a full-frame allocation (`core::diff_highlight_with_profile`); PNG export is CLI-only with `--allow-writes` |
| `collection_export` | **no** | copy every member of a collection into `to` through the batch write path (`copy` ops, byte-identical, colliding names suffixed `-2`, `-3`, destination folder created on write, existing files refused unless `force: true`); disabled unless `--allow-writes` |
| `plan_edits` | yes | AGENT-17: run the optional local agent edit-plan backend ([AGENT-EDIT.md](AGENT-EDIT.md) line-JSON protocol); `path` + `instruction` (≤ 500 chars) + optional `selection` returns a validated `explanation` + `ops` plan (crop/adjust/mosaic/redact/rotate/flip/retouch, 1–16 ops, bounded rects, adjust −100..=100, mosaic block 2..=128, rotate 90/180/270, flip h/v, 120 s timeout) under `schema_version: 1`; nothing is ever written |
| `retouch_image` | **no** | AGENT-17: run the optional local AI retouch backend ([RETOUCH.md](RETOUCH.md) line-JSON protocol) for `mode` = `erase` / `inpaint` / `text_edit` with `prompt` (≤ 200 chars), optional `rect` and `mask`; writes a **new** PNG only (default `<stem>-retouch.png`, existing files refused, the source is never overwritten), gated by `--allow-writes`, quarantined and omitted from `tools/list` like `ocr`; `return_image: true` appends a bounded base64 PNG block for visual verification |
| `upscale_image` | **no** | AGENT-17: run the optional local enhance backend ([UPSCALE.md](UPSCALE.md) line-JSON protocol) for `mode` = `denoise` / `upscale` (1..=4x) / `deblur`; writes a **new** PNG only, gated by `--allow-writes`, quarantined like `ocr`, `return_image` supported |
| `remove_background` | **no** | AGENT-17: run the optional local background-removal backend ([BG-REMOVE.md](BG-REMOVE.md) line-JSON protocol) with `background` = `transparent` (default) / `white` / `black`; writes a **new** PNG only, gated by `--allow-writes`, quarantined like `ocr`, `return_image` supported |
| `pack_list` | yes | AGENT-18: list declared packs with installed / available / quarantined state, SHA-256 manifest pins and weight governance (`model_id`, `weight_license`, `commercial_use`); same store as `peekaboo pack list` |
| `pack_status` | yes | AGENT-18: inspect one pack (or all), including `quarantine_reason`, install and digest state — the read-only query an agent uses after receiving `pack_quarantined` |
| `pack_install` | **no** | AGENT-18: install a manifest-declared pack from an explicit local executable (`from_local`) or via `allow_download: true` (also requires host `--allow-download`); verifies SHA-256 before installing; requires `--allow-writes` |
| `pack_run` | **no** | AGENT-18: run one manifest-declared pack one-shot with a JSON `request` object, enforcing SHA-256, `timeout_secs`, process-group cleanup and M4-06 crash quarantine; requires `--allow-writes` |
| `pack_reset` | **no** | AGENT-18: clear the M4-06 crash-quarantine record for `name`, immediately reflected in `tools/list`, so an agent can self-heal and retry without CLI access; requires `--allow-writes` |
| `watch_events` | yes | AGENT-19: non-streaming bounded folder watch (same header-only typed `created`/`modified`/`deleted` events as `peekaboo watch`, `event_id`, `timestamp`, `timestamp_ms`, `schema_version: 1`); `dir` required, `interval_ms` 10..=60000 (default 200), `max_events` 1..=1000 (default 20), `timeout_ms` 1..=600000 (default 5000), `once` optional; no daemon or listener |

The four AGENT-17 AI edit tools share one sidecar contract: discovery is purely local
(`PEEKABOO_AGENT_BIN` / `PEEKABOO_RETOUCH_BIN` / `PEEKABOO_UPSCALE_BIN` / `PEEKABOO_BGREMOVE_BIN`,
then the newest installed pack, then `PATH`; never a download), every request line carries
`schema_version: 1`, backend failures / timeouts return structured `pack_missing`,
`pack_quarantined`, `pack_error`, `timeout`, `invalid_plan` or `invalid_output` errors, and
repeated crashes quarantine the pack exactly like OCR (`peekaboo pack reset <pack>`).
The CLI exposes the same protocols as `peekaboo plan` / `retouch` / `upscale` / `bgremove`.
Per [ADR 0004](adr/0004-agent-image-editing-sidecars.md)'s normative envelope (AGENT-12), the three image-producing tools (`retouch_image`,
`upscale_image`, `remove_background` and their CLI equivalents) additionally return
`output_path`, `schema_version`, `diff_summary`, `confidence` (`null` unless the backend reports
one) and `timing_ms`, alongside the legacy `output` / `wall_ms` keys.

All write tools are off by default; a denied write returns a structured `is_error: true` tool
result with `write_denied`, never a silent no-op. Hosts can narrow write access further
(AGENT-03): `--allow-tool <NAME>` (repeatable) restricts which write tools are enabled, and
`--scope <DIR>` (repeatable) restricts write target paths to canonicalised directories with
`..` traversal refused. `tools/list` omits write tools that are not enabled by the effective
permission set, so agents never see disabled write capabilities. The CLI accepts the same
host-level `--scope <DIR>` for `--out` / `--to` targets.

### Image Info Schema v1

`peekaboo info`, MCP `image_info`, index L1 `info_v1` records and the GUI info sidebar all use
one canonical header-only object defined in `peekaboo-core::info_schema`
(`peekaboo-image-info-v1`, version `1`): `schema_version`, `path`, `format`,
`dimensions {raw, display}`, `orientation`, `color {space, icc_present, icc_name, wide_gamut,
hdr, transfer, bits_per_channel}`, `alpha`, `frames {count, loop}`, `dpi`, `exif` subset and
`fingerprint {size, mtime_ns}`. The `color` block is populated from header-only ICC metadata
(PNG `iCCP` / JPEG `APP2`, ICC v2 `desc` and v4 `mluc`), with `null` fields when untagged or
absent (M3-04). `pick_color` and `histogram` accept `color_space: "raw" | "srgb"` and `rendering_intent:
"relative-colorimetric" | "perceptual"` (default relative colorimetric, reported as
`rendering_intent` in the result); `srgb`
normalises matrix + TRC profiles (sRGB, Display P3, Adobe RGB) and sets `color_unmanaged: true`
on unsupported profiles instead of returning wrong numbers. Perceptual intent applies the
shared saturation-weighted soft gamut shoulder (M3-11); relative colorimetric preserves
the previous numeric output byte for byte. The full field table and JSON
example are in [CLI.md](CLI.md#image-info-schema-v1);
`crates/peekaboo-cli/tests/info_schema_parity.rs` fails on any key or value drift between CLI,
MCP and index L1.

**Versioning rule:** adding fields bumps the minor version (`1.1`, `1.2`, …); removing or
renaming fields bumps the major version (`2.0`) and is listed in [CHANGELOG.md](../CHANGELOG.md).
Field names are stable within a major version. Legacy flat `ImageInfo` payloads in `compare`,
`watch` and `prepare` are unchanged.

**Region (ROI) parameter (VIEW-04).** `compare_images`, `pick_color`, `histogram` and `thumbnail`
accept the same optional `region` argument: an object `{"x": int, "y": int, "w": int, "h": int}`
in display-oriented source pixels after EXIF orientation normalisation (`w,h ≥ 1`; the CLI
spelling `"X,Y,W,H"` is also accepted). Omitting it uses the whole image. A non-positive,
malformed or out-of-bounds region returns `is_error: true` with structured JSON
`{"error":{"code":"invalid_argument","message":"…"},"schema_version":1}` and is never silently
clamped. Every result reports the `region` actually used and carries `schema_version: 1`
(including `compare_images`, `pick_color` and `thumbnail`, which previously omitted it).

Every `tools/list` entry carries MCP `annotations` (`readOnlyHint` = true for read-only tools,
false for write tools; `destructiveHint` = true for write tools that can overwrite or move
files, false otherwise). Every MCP tool result returns JSON with `schema_version: 1`
(`batch` failures return `is_error: true` with a JSON body carrying `error` and per-item
`results`; region validation failures return `is_error: true` with `error.code =
"invalid_argument"`). Unlike CLI `batch`, MCP `batch` has no dry-run mode without
`--allow-writes`: permission comes from the host, never from tool arguments.

Optional codec host route (M3-05): when a tool argument names an optional format
(`HEIC`, `AVIF`, `JPEG XL`, `RAW`) and a local codec backend answers the runtime
capability probe (`PEEKABOO_CODEC_BIN`, an installed `platform-codec` shim, the
`codec` pack, or `peekaboo-codec` on `PATH`), the server transcodes a bounded
temporary PNG proxy via `peekaboo-codecs` and restores the original path, format
label and header dimensions in the tool result. No codec is linked into the
server, no download occurs, and formats with no supporting backend keep their
structured `unsupported_format` error. See [CODECS.md](CODECS.md).

`ocr` is the only tool dedicated to spawning a sidecar: it runs the optional `peekaboo-ocr` sidecar
(`PEEKABOO_OCR_BIN`, `PATH`, or an already-installed pack in `PEEKABOO_PACKS_DIR`) as
`peekaboo-ocr <PATH>` (`peekaboo-ocr.exe` on Windows), expects a JSON object on stdout,
and returns `{"path": "...", "result": <sidecar object>}`. Discovery is offline and never
downloads anything. The macOS OCR pack (`bash packs/ocr/build.sh`, backed by Apple Vision,
M4-01) and Windows OCR pack (`powershell -File packs\ocr-windows\build.ps1`, backed by
`Windows.Media.Ocr`, M4-05) need no model download; the CLI alias `peekaboo ocr <PATH>`
uses the same discovery. When no sidecar is installed the call returns a structured
`is_error` naming the sidecar and `PEEKABOO_OCR_BIN`. The pack lifecycle
(`peekaboo pack`, explicit local `--from-local` install or `--allow-download` for `url`
packs, SHA-256 verification, idle shutdown) is implemented in M4-04 — [PACKS.md](PACKS.md).

**Crash-loop quarantine (M4-06).** The MCP server mirrors the shared quarantine record
`<pack store root>/quarantine/ocr.json` written by `peekaboo-packs` and the CLI/GUI. Three
OCR sidecar crashes (spawn failure or non-zero exit) within five minutes quarantine `ocr`:
`tools/list` omits the `ocr` tool so agents cannot call into the crash loop, and a direct
`ocr` call returns `is_error: true` with structured JSON `{"error":{"code":"pack_quarantined",
"message":…},"schema_version":1}` naming `peekaboo pack reset ocr`. The state persists until
that explicit reset. Manifest executable path validation and platform gating are enforced by
`peekaboo-packs` and mirrored by the GUI pack list (`available` / `quarantined` / `reason`);
the MCP server never links `peekaboo-packs`.

## Agent skill

[`skills/peekaboo/SKILL.md`](../skills/peekaboo/SKILL.md) is a host-neutral Agent Skill (standard `SKILL.md` frontmatter, no vendor-specific config) that teaches any skill-capable agent when to use the CLI/MCP tools, the read-only default and `--allow-writes`, and how to register `peekaboo-mcp` as a stdio server.

## Co-viewing control channel (VIEW-05)

To share the *view* with a human, run the viewer with the stdio control channel — `peekaboo view <PATH> --control stdio [--allow-ui-control]` or `peekaboo-gui <PATH> --control stdio` — and speak newline-delimited JSON on stdin/stdout while the window stays in the foreground. There is no daemon, no network listener and no background process; one agent per window.

- `{"id":1,"method":"ping"}` → `{"id":1,"result":{"pong":true}}`
- `{"id":2,"method":"get_view_state"}` → the shared view-state object (`schema_version`, `path`, `image {width,height,orientation}`, `viewport {center_x,center_y,scale,rotation_deg,fit}`, `selection {x,y,w,h}|null`, `display {canvas_px,device_pixel_ratio}`), all in source-image pixels after EXIF orientation normalisation (see [VIEWING.md §4](VIEWING.md)). `scale` is device pixels per source pixel (1:1 on a 2× display is `2.0`); `fit: true` marks the fit-to-window zoom.
- `{"id":3,"method":"set_view_state","params":{…ViewState…}}` moves the window (zoom, centre, rotation, optional selection). Requires `--allow-ui-control`; it never writes to the image file. Errors use stable codes: `permission_denied`, `no_image_open`, `invalid_argument`, `invalid_request`, `unknown_method`. A request whose `scale` falls outside the configured zoom range is rejected, never silently rescaled, so get → set → get round-trips are stable.
- `{"id":4,"method":"set_selection","params":{"x":..,"y":..,"w":..,"h":..}}` sets the shared selection (`null` clears it); out-of-bounds rects are structured `invalid_argument` errors, never clamped. A selection drawn by the human (crop drag) is readable by the agent and vice versa.
- `{"id":5,"method":"get_view_settings"}` → `{"display_profile": "srgb"|"display-p3"|"adobe-rgb", "always_apply_color": bool, "hdr_tone_map": bool, "rendering_intent": "relative-colorimetric"|"perceptual"}` (M3-11); read-only.
- `{"id":6,"method":"set_view_settings","params":{"rendering_intent": "perceptual"}}` changes display colour view settings (`rendering_intent`, `always_apply_color`, `hdr_tone_map`); requires `--allow-ui-control`, never writes the image file, and invalidates only derived display tiles via `pass_hash()`.
- `{"id":7,"method":"shutdown"}` → reply then the app quits cleanly.

Because image/EXIF/histogram work starts asynchronously after the window exists (M1-23), poll `get_view_state` until `image` is non-null before `set_*` calls; until then they fail with `no_image_open`. Errors arrive as `{"id":…,"error":{"code":…,"message":…},"is_error":true}`.

## Protocol rules

- MCP is a thin adapter over `core`. Protocol code must not leak into `core`.
- Write tools stay disabled unless the host explicitly grants them.
- Every tool returns JSON with stable field names; changes are additive within a minor version, and removals or renames bump the major version with a [CHANGELOG.md](../CHANGELOG.md) entry.
- Long operations either report progress or fail fast. No hidden background processes.

## Contract guarantees

- All CLI subcommands emit JSON on stdout; diagnostics stay on stderr.
- Failures emit structured error JSON on stderr (`{"schema_version":1,"error":{"code":…,"message":…}}`), stdout stays empty, exit code 1.
- Every JSON object carries `schema_version: 1` (CLI outputs and MCP tool results).
- Known gaps are listed in [README.md](../README.md#known-limitations) and tracked in [ROADMAP.md](../ROADMAP.md).

## Why this matters for the product

The same contract keeps the viewer honest for humans: if an agent can do it through JSON, a script can too, and nothing depends on a UI automation stack. It also keeps the core small — protocol and AI code live outside the binary that opens your images.

### Streaming folder watch over MCP (AGENT-19)

MCP hosts that support subscriptions can stream the same header-only typed events as
`peekaboo watch` over the existing stdio connection — no daemon, network listener or child
process. Start `peekaboo-mcp --allow-watch-stream` (streaming is off by default):

1. `resources/list` advertises the `peekaboo://watch?dir={dir}&interval_ms=…&max_events=…&timeout_ms=…` resource template.
2. `resources/subscribe` with that URI returns an acknowledgement (`existing` baseline count) and registers a bounded subscription (`interval_ms` 10..=60000, `max_events` 1..=1000, `timeout_ms` 1..=600000).
3. The server pushes `notifications/resources/updated` (no `id`) with `params.event` carrying the exact `peekaboo watch` event payload, followed by a `done: true` notification with `reason: "max_events"` or `"timeout"` when the subscription ends. `resources/unsubscribe` cancels early.

Standard request/response clients are unaffected: `resources/subscribe` without
`--allow-watch-stream` returns a structured JSON-RPC error `-32000 streaming_disabled`
pointing at the read-only `watch_events` tool, which returns the same bounded events as a
JSON array in one response.
