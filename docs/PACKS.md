# Optional AI packs (M4-04)

Peekaboo's core viewer is **fully offline**: no binary in `peekaboo-core`, `peekaboo-gui`
or `peekaboo-mcp` links `peekaboo-packs`, no HTTP/TLS crate is linked anywhere, and no
pack is downloaded, unpacked or started unless a caller explicitly asks for one. There
is no telemetry, no update check and no background daemon.

AI capabilities (OCR, upscaling/denoising, background removal — M4-01…M4-03) are
**opt-in sidecar processes** managed by `crates/peekaboo-packs`.

## Lifecycle

| State | Trigger | Behaviour |
| --- | --- | --- |
| Declared | `packs.json` present | Read-only; `peekaboo pack list` parses the manifest and reports `installed: true/false` with no network |
| Downloaded | `peekaboo pack install <NAME> --allow-writes` or `peekaboo pack run <NAME> --allow-download` | Fetches a single HTTPS payload, verifies SHA-256, installs `<root>/<name>/<version>/<binary>` with mode `0755`; payload is discarded on any failure |
| Running | `pack run` or a host calling `PackSupervisor::call` | Spawned on demand from the digest-verified executable; line-delimited JSON over stdin/stdout; reused while busy |
| Idle exit | `idle_secs` (default 30, max 3600) without a request | In-process reaper kills the child and joins its reader thread; `Drop` of the supervisor kills all remaining children, so no sidecar outlives its host |
| Removed | `peekaboo pack remove <NAME> --allow-writes` | Deletes `<root>/<name>` |

Nothing runs at startup; on-disk digest verification happens before every launch.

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
      "args": ["--line-json"],
      "idle_secs": 30,
      "description": "Optional local OCR sidecar"
    }
  ]
}
```

Validation rules enforced by `peekaboo_packs::PackManifest`:

- `name`: `^[a-z0-9][a-z0-9-]{0,63}$`, no `--` or trailing `-`; `version`: 1–32 safe filename characters.
- `url`: HTTPS only, no whitespace/control characters, no userinfo (`@`) or `..`.
- `sha256`: 64 hex characters; verified against the downloaded bytes before installation.
- `binary`: simple relative filename (no path separators); `args`: at most 16 control-free strings.
- `idle_secs`: `1..=3600` (default 30). No duplicate names.

Storage root: `PEEKABOO_PACKS_DIR`, otherwise macOS
`~/Library/Application Support/Peekaboo/packs`, Windows `%LOCALAPPDATA%\Peekaboo\packs`,
Linux `$XDG_DATA_HOME/peekaboo/packs` (or `~/.local/share/peekaboo/packs`).

## Sidecar protocol

A sidecar reads one JSON object per line on stdin and writes one JSON object per line
on stdout (stderr is discarded). Requests time out after 30 s; invalid JSON or a
non-object reply fails the call with a structured error. The host is responsible for
idle shutdown and process cleanup — packs never daemonize themselves.

## Downloader

`HttpFetcher` shells out to `curl` with `--proto =https --proto-redir =https` (or
`curl.exe`, falling back to PowerShell `Invoke-WebRequest` on Windows). No TLS crate
is added to the workspace, keeping the core binary small and licence-clean. Downloads
are opt-in: `--allow-writes` on `install`, or `--allow-download` on `run`; hosts that
forbid downloads can pass `OfflineFetcher` instead.

## Verification

`python3 dev-loop/audit.py` asserts that `peekaboo-core`, `peekaboo-app` and
`peekaboo-mcp` never reach `peekaboo-packs`, that `peekaboo-packs` links no
runtime/GC/WebView/JS/model-weight crate, and that no Rust source contains telemetry
or update-check markers. `cargo test -p peekaboo-packs` runs a real child-process
lifecycle test covering on-demand download, digest check, request reuse, idle exit,
respawn and shutdown.
