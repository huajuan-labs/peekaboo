---
name: peekaboo
description: Inspect, enumerate and downscale images cheaply through Peekaboo's JSON CLI or MCP stdio server, without pixel decoding unless asked. Use when an agent needs image dimensions, format, colour type, file size, a directory inventory, a thumbnail, or an opt-in format conversion/rename. Read-only by default; write operations require --allow-writes.
license: Apache-2.0
repository: https://github.com/huajuan-labs/peekaboo
---

# Peekaboo (秒看) — agent-native image interface

Peekaboo (秒看, v0.3.0, Apache-2.0) exposes the same capabilities through two machine-readable surfaces: a JSON CLI
(`peekaboo`) and an MCP stdio server (`peekaboo-mcp`). Both are thin adapters over
`peekaboo-core`: no network, no telemetry, no background daemon, no hidden pixel decode.

## When to use

- **Metadata only** — dimensions, format, colour type, file size: `peekaboo info` / MCP `image_info`.
  Header-only; safe on thousands of files, including 50 MP images. `peekaboo exif <PATH>` adds
  JPEG EXIF tags (camera, exposure, ISO, GPS) as JSON, also header-only.
- **Directory inventory** — `peekaboo list <DIR>` / MCP `list_images`, header-only metadata.
- **Compare / sample a pixel** — `peekaboo compare <A> <B>` and `peekaboo pick-color <PATH> --at X,Y`; add `--region X,Y,W,H` (or MCP `region: {"x","y","w","h"}`) on `compare`, `pick-color`, `histogram` and `thumb` to scope a read to a source-pixel ROI (display-oriented, `w,h ≥ 1`). Results report `region`; bad regions fail with `invalid_argument`.
  (or MCP `compare_images` / `pick_color`).
- **RGB / luma distribution** — `peekaboo histogram <PATH> [--buckets 32] [--stride N]` returns
  256-bin (or aggregated) channel counts computed through a one-tile bounded cache; use
  `--buckets` for compact JSON and `--stride` to subsample large images.
- **Watch a folder** — `peekaboo watch <DIR>` emits a `ready` event then one JSON `image` event per
  new file (header-only, foreground, no daemon); use `--max-events` / `--timeout` to bound it.
- **Batch edits** — `peekaboo batch <PLAN.json>` runs `convert` / `rename` / `resize`; dry-run by
  default (reports `planned`), executes only with `--allow-writes`.
- **See an image (MCP)** — MCP `view_image` returns a bounded base64 PNG image block (`content[1]`,
  `mimeType: "image/png"`) plus metadata JSON without writing to disk; `size` (default 512) is
  clamped to `--image-max-edge` and PNG bytes are capped by `--image-max-bytes` (structured
  `image_too_large` otherwise). Optional `region` scopes the ROI. Write tools (`thumbnail`,
  `convert`, `batch`) can append the same image block with `image_content: true` /
  `return_image: true` when `--allow-writes` is granted.
- **Thumbnail** — downscaled PNG; JPEG uses reduced-IDCT decoding: `peekaboo thumb --allow-writes`
  / MCP `thumbnail` with `--allow-writes`.
- **Budget** — enforced memory caps: `peekaboo budget [--profile lean|default|roomy]` / MCP `budget`.
- **Opt-in writes** — convert to PNG/JPEG or rename: MCP `convert` / `rename` with
  `--allow-writes`. Never call these unless the user or host explicitly authorised a write.
- **Optional AI packs (M4-04)** — `peekaboo pack list` / `peekaboo pack status` are offline and
  read-only; `install` requires `--allow-writes`, `run` requires an installed pack (or
  `--allow-download` for on-demand HTTPS download with SHA-256 verification). A sidecar that
  crashes three times in five minutes is quarantined (`pack_quarantined`, omitted from MCP
  `tools/list` for `ocr`) until `peekaboo pack reset <NAME>`. Never install or download a pack
  without explicit authorisation.

## Core rules (read these before calling anything)

1. **Read-only by default.** Every write operation requires an explicit `--allow-writes` opt-in.
   A denied write returns a structured error (`is_error: true` in MCP, `Error:` on stderr with
   exit code 1 in the CLI) — never a silent no-op.
2. **Never overwrite the input file.** `thumb`, `convert` and `rename` all refuse to clobber the
   source, even when the output path points at it directly or via a symlink.
3. **Local inputs by default.** Pass local paths; `peekaboo-core` never uses the network. If the host has an image URL, download it locally first and pass the path. A host that explicitly authorises URL fetching may pass `--allow-download` (`--max-download-bytes` bounds the temporary file); without it a URL fails with structured `unsupported_input` and no network call.
4. **No pixel decode unless asked.** `info` and `image_info` read headers only; `list_images`
   skips unreadable entries. Decoding honours `DecodeLimits` (max dimension 32,768 px, buffer cap
   from the memory profile), so crafted headers and decompression bombs fail cleanly.
4. **stdout is JSON, stderr is structured error JSON.** On failure stdout stays empty and stderr
   is `{"schema_version":1,"error":{"code":…,"message":…}}` with exit code 1 (codes:
   `invalid_argument`, `write_denied`, `io_error`, `limit_error`, `decode_error`, `pack_not_found`,
   `pack_missing`, `pack_download_error`, `pack_quarantined`, `pack_digest_mismatch`,
   `pack_unsupported`, `pack_error`, `error`). Every
   subcommand accepts `--json` (before or after the name) for compact output.
5. **Stable field names + `schema_version: 1`.** Every JSON object carries `schema_version`; changes
   are additive within a minor version.

## CLI quick reference

```bash
peekaboo info photo.jpg --pretty          # header-only JSON
peekaboo list photos/                     # {"images": [ImageInfo, ...]}
peekaboo compare a.jpg b.jpg              # metadata + PixelDiff
peekaboo pick-color a.jpg --at 5,7        # RGBA + #rrggbb
peekaboo histogram a.jpg --buckets 32     # 32-bucket RGB + luma counts
peekaboo budget --profile lean            # enforced caps: lean 96 / default 140 / roomy 256 MB
peekaboo thumb photo.jpg --size 128 --allow-writes   # -> {"path": "photo_thumb.png"}
peekaboo pack list                                   # offline, read-only
peekaboo pack status                                 # available / platform / quarantined / reason
peekaboo ocr photo.jpg                               # installed OCR sidecar alias
peekaboo pack run ocr --request '{"op":"ocr","path":"photo.jpg"}'  # installed pack only
```

On macOS, build the offline Vision OCR pack with `bash packs/ocr/build.sh`; on Windows,
build the offline `Windows.Media.Ocr` pack with `powershell -File packs\ocr-windows\build.ps1`.
The MCP `ocr` tool and `peekaboo ocr` alias then auto-discover it from the pack store
(or via `PEEKABOO_OCR_BIN`). See `docs/PACKS.md`.

- `thumb` options: `--size N` (longest edge, default 128), `--out PATH` (default
  `<stem>_thumb.png`), `--region X,Y,W,H` (crop before scaling), `--allow-writes` (required).
- `--region` on `compare`/`pick-color`/`histogram`/`thumb` takes `X,Y,W,H` integers in
  display-oriented source pixels; MCP tools take `region` as `{"x","y","w","h"}` (string form
  also accepted). Out-of-bounds or non-positive regions return `invalid_argument`.
- Exit codes: `0` success, `1` error.

## MCP stdio server

Any MCP-capable agent host can register `peekaboo-mcp` as a stdio server. The process speaks
newline-delimited JSON-RPC 2.0 (MCP `2024-11-05`), one request per line, one response per line:

```json
{"mcpServers": {"peekaboo": {"command": "peekaboo-mcp", "args": []}}}
```

Add `"--allow-writes"` to `args` only when the host/user has granted write permission. The
binary path must be absolute (or on `PATH`) in the host's MCP config; the host's own "trust /
enable" step activates the connector.

Handshake: `initialize` → `tools/list` → `tools/call`. Notifications (`notifications/initialized`)
carry no `id` and get no response. Tool results are JSON text in `content[0].text` with an
`is_error` flag; protocol errors use standard JSON-RPC codes.

| Tool | Read-only | Arguments | Result |
| --- | --- | --- | --- |
| `image_info` | yes | `path` | `ImageInfo` JSON |
| `list_images` | yes | `dir` | `{"images": [ImageInfo, …]}` |
| `budget` | yes | `profile?` (`lean`, `default`, `roomy`) | `Budget` JSON |
| `thumbnail` | no | `path`, `size?`, `out?`, `region?`, `profile?` | `{"path": "<out>", "region": {...}, "schema_version": 1}` |
| `convert` | no | `path`, `out` (`.png` / `.jpg`) | `{"path": out, "format": "Png" \| "Jpeg"}` |
| `rename` | no | `from`, `to` (must not exist) | `{"from": from, "to": to}` |

`compare_images`, `pick_color`, `inspect`, `exif`, `histogram` (exact by default), `formats`,
`ocr`, `browse_groups`, `collections`, `measure_ruler`, `measure_palette`, `measure_stats` and
`measure_diff` are also available as read-only tools; `batch` (opt-in write with `--allow-writes`, same plan format
as CLI `batch` but executes immediately without dry-run) joins `thumbnail`/`convert`/`rename`.
Check `tools/list` at runtime for the current set and `annotations` (`readOnlyHint`/`destructiveHint`).

## Choosing between CLI and MCP

- **One-off shell or script use**: CLI (`peekaboo …`); every answer is compact JSON.
- **Agent session with an MCP host**: register `peekaboo-mcp` once, use `tools/list` to discover
  the current tool set, prefer read-only tools, and pass `--allow-writes` only on explicit
  authorisation.

## References

- `docs/CLI.md` — command contract, JSON schemas, exit codes.
- `docs/AGENT-NATIVE.md` — principles, tool list, protocol rules.
- `docs/ARCHITECTURE.md` — memory budget and component caps.
- `docs/PACKS.md` — opt-in sidecar pack lifecycle, manifest schema and offline guarantees.
- `SECURITY.md` — threat model and opt-in write policy.
