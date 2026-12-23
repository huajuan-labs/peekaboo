# Changelog

All notable changes are documented here. The format follows [Keep a Changelog](https://keepachangelog.com/). The project is pre-1.0, so anything may change.

## [Unreleased]

### Added

- Repository scaffold: README, MIT license, CI on ubuntu / windows / macos, issue templates.
- `peekaboo info` — header-only inspection with JSON output.
- `peekaboo thumb` — downscaled thumbnail (temporary full-decode implementation).
- `peekaboo budget` — memory policy as JSON.
- Architecture and UI stack decision: [ADR 0001](docs/adr/0001-ui-stack-and-architecture.md).
- Documentation set: CLI reference, development guide, benchmarks, agent-native contract, distribution plan, M0.5 spike plan, security policy.
- Design tokens for the CPUI shell ([docs/DESIGN-TOKENS.md](docs/DESIGN-TOKENS.md), `design/tokens.json`), extracted from the Ardot UI draft.
- Cargo workspace split into `peekaboo-core`, `peekaboo-cli`, `peekaboo-mcp` and `peekaboo-app`, keeping the `peekaboo` binary and JSON contract unchanged.
- Reproducible benchmark scripts (`benches/mem.ps1`, `benches/mem.sh`, `benches/gen_fixture.py`) and Windows CLI measurements.

### Fixed

- `info` now uses the `image` 0.25 decoder API (`into_decoder`), which fixes a build failure on `image` 0.25.10.
