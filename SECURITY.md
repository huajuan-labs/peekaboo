# Security Policy

## Reporting a vulnerability

Please report privately: open a GitHub security advisory on this repository, or contact the maintainer directly. Do not open a public issue for an unfixed vulnerability.

## Threat model

Peekaboo parses untrusted image files, so decoder bugs are the main risk: malformed headers, crafted dimensions, decompression bombs.

Mitigations we commit to:

- The core binary makes no network connections and collects no telemetry.
- Decoders honour explicit allocation limits (`peekaboo_core::DecodeLimits`, derived from the active memory profile's `decode_buffers_mb`): declared dimensions and pixel buffers are checked before allocation, so crafted headers and decompression bombs fail with a clear `DecodeError`.
- AI features are opt-in sidecar processes, downloaded on demand, never linked into the core binary.
- Agent-facing write operations are read-only by default: `peekaboo thumb` requires `--allow-writes`, MCP write tools require `--allow-writes`, and no write operation ever overwrites the input file.

## Supported versions

Pre-1.0: only the latest commit on `main` is supported.
