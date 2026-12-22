# Development

## Toolchain

- Rust stable, edition 2024. Developed against 1.94.1.
- CPUI (the planned UI shell) states Rust 1.89+ as its minimum.
- The CLI needs no system dependencies today. The GUI shell will add platform prerequisites; they are recorded in [SPIKE-M0.5.md](SPIKE-M0.5.md) when the spike runs.

## Everyday commands

```bash
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test
cargo build
cargo build --release
```

All five are what CI runs, on `ubuntu-latest`, `windows-latest` and `macos-latest`.

## Layout

Today the project is a single crate:

```
src/main.rs        CLI: info, thumb, budget
docs/              architecture, ADRs, references
benches/           benchmark notes
.github/           CI and issue templates
```

The planned layout is a Cargo workspace — see [ARCHITECTURE.md](ARCHITECTURE.md):

```
crates/peekaboo-core   lib   decoding, tile cache, quota manager, viewport math, framebuffer
crates/peekaboo-cli    bin   peekaboo
crates/peekaboo-mcp    bin   peekaboo-mcp
crates/peekaboo-app    bin   peekaboo-gui (CPUI shell)
crates/peekaboo-ai-*   bin   optional sidecars
```

## Dependencies

Current: `clap`, `serde`, `serde_json`, `image` (PNG + JPEG only, default features off).

Rules for adding one:

- Justify it in the PR with its binary-size and memory impact.
- MIT or Apache-2.0 only.
- No runtime, no GC, no WebView, no JS engine, no bundled model weights in the core binary.
- `core` must not depend on a UI, windowing or networking crate.

## Test fixtures

No fixtures are committed. Generate one locally; `target/` is gitignored.

```bash
mkdir -p target/fixtures
sips -s format png \
  /System/Library/CoreServices/CoreTypes.bundle/Contents/Resources/GenericApplicationIcon.icns \
  --out target/fixtures/icon.png   # macOS
```

On Linux or Windows, convert any local image to PNG with your tool of choice.

## CI

`.github/workflows/ci.yml` runs format check, clippy with `-D warnings`, tests and a release build on the three desktop platforms, for pushes to `main` and for pull requests.

## Conventions

- Comments explain why, not what.
- A number may appear in the docs only if it was measured with the commands in [BENCHMARKS.md](BENCHMARKS.md); otherwise it is labelled a target.
- Keep protocol and UI code out of `core`.
