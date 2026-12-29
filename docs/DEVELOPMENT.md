# Development

## Toolchain

- Rust stable, edition 2024. Developed against 1.94.1.
- The UI shell is **GPUI** (confirmed after the CPUI M0.5 gate failed on macOS Retina and the M0.5b GPUI spike completed; see [ADR 0001](adr/0001-ui-stack-and-architecture.md)).
- The CLI needs no system dependencies today. The GUI shell adds platform prerequisites: Xcode on macOS, MinGW-w64 + Windows SDK `fxc.exe` on Windows, and on Linux a C/C++ toolchain (`gcc`/`g++`, because `freetype-sys` builds its bundled FreeType with a C++ compiler) plus the X11/Wayland + Vulkan + fontconfig libraries (`pkg-config libx11-dev libxcb1-dev libx11-xcb-dev libxkbcommon-dev libxkbcommon-x11-dev libfontconfig1-dev libvulkan-dev libwayland-dev`, plus `libvulkan1 mesa-vulkan-drivers xvfb xauth` for Xvfb smoke runs; see `.github/workflows/ci.yml` and the Debian 10 release container in `.github/workflows/release.yml`). GPUI 0.2.2 on Linux uses explicit `x11` and `wayland` features with `runtime_shaders` (blade/Vulkan), never the headless fallback; `xattr 0.2.3` is vendored under `packaging/patches/xattr` to map `ENOATTR` to `ENODATA` on Linux for `libc >= 0.2.190` (M1-17).
- GPUI spike (`spikes/m05b-gpui`): pins `gpui = "=0.2.2"` (0.3.0 needs nightly) with the `runtime_shaders` feature, so shaders compile through the Metal API at startup and Xcode's `metal` CLI / Metal Toolchain component is not required — stable Rust plus macOS is enough. First launch after a build is slower (shader compilation).
- Windows GUI build (`peekaboo-app`): needs a MinGW-w64 `gcc` on PATH (`gpui` → `ring` compiles C/asm) and, for `--release`, an `fxc.exe` from the Windows SDK on PATH or via `GPUI_FXC_PATH` (gpui compiles HLSL shaders at build time). Debug builds skip the release shader step. On `windows-gnu` GNU ld prints `.rsrc merge failure: multiple non-default manifests` when gpui's manifest (comctl32 v6) and the compiler's default manifest meet; the gpui manifest wins and the binary runs. Linux builds the real GPUI shell with x11/wayland (M1-17) and opens a visible window under Xvfb; native trackpad pinch is unavailable (Ctrl+wheel zoom).

When measuring or diagnosing performance, use the per-platform CPU/frame recipes in [PROFILING.md](PROFILING.md) (Instruments, samply, WPS/ETW, PIX/RenderDoc, perf) and the compute boundary in [ADR 0002](adr/0002-gpu-compute-boundary.md); measured numbers live in [BENCHMARKS.md](BENCHMARKS.md).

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

Today the project is a Cargo workspace (see [ARCHITECTURE.md](ARCHITECTURE.md)):

```
crates/peekaboo-core   lib          viewport/render/cache, ingest pipeline, thumbnails, quota policy (UI-free)
crates/peekaboo-cli    bin peekaboo info, thumb, view, batch, exif, formats, pack, budget, ... (docs/CLI.md)
crates/peekaboo-mcp    bin peekaboo-mcp  MCP stdio JSON-RPC 2.0 adapter over core (M2)
crates/peekaboo-app    bin peekaboo-gui  GPUI shell (macOS + Windows; window, toolbar, info sidebar, shortcuts)
crates/peekaboo-packs  lib          sidecar pack protocol and lifecycle (opt-in; never linked into the viewer)
packs/                 standalone sidecar sources (codec in Rust, ocr in Swift), built offline
packaging/             platform manifests (Homebrew, Scoop, winget, AUR, AppImage) and validate.py
design/                design tokens (tokens.json -> gen_theme.py) and logo sources
design-exports/        exported design mockups (PNG)
skills/peekaboo/       host-neutral agent skill (SKILL.md)
dev-loop/              requirement backlog (backlog.toml), dev_loop.py, audit.py and iteration protocol
docs/                  architecture, ADRs (adr/), references, benchmarks (benchmarks/), spike reports (spikes/)
benches/               mem.ps1 / mem.sh peak-RSS scripts, fixture generators and ceilings
spikes/                throwaway UI stack spikes, excluded from the main workspace
.github/               CI workflows and issue templates
```

Useful targeting commands:

```bash
cargo run --bin peekaboo -- info photo.jpg --pretty
cargo test -p peekaboo-core
cargo clippy --workspace --all-targets -- -D warnings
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

`.github/workflows/ci.yml` runs format check, packaging manifest validation, the hard-rule audit (`python3 dev-loop/audit.py` — core dependency rules, licence audit, backlog lint), clippy with `-D warnings`, tests and a release build on the three desktop platforms, for pushes to `main` and for pull requests (`fail-fast: false` so every platform reports; a newer push to the same ref cancels the superseded run). `.github/workflows/dev-loop.yml` validates the requirement backlog. Builds are layered: `.github/workflows/snapshot.yml` (reusable `release.yml` with `publish: false`) runs nightly and on demand — not on every push — to upload 7-day three-platform artifacts with no GitHub Release; `v*` tags run `.github/workflows/release.yml` to verify the tag version against `Cargo.toml` and publish the GitHub Release (tags containing `-` are marked prerelease). See [DISTRIBUTION.md](DISTRIBUTION.md) and [AGENTS.md](../AGENTS.md) for the full branch, verification and release rules.

## Dev loop

Work is tracked in [`dev-loop/backlog.toml`](../dev-loop/backlog.toml):

```bash
export DEV_LOOP_SESSION="mac-$$"            # per-session id, or pass --session
python3 dev-loop/dev_loop.py next
python3 dev-loop/dev_loop.py start <ID>     # claims the item for this session
# ... implement ...
python3 dev-loop/dev_loop.py verify <ID>    # pre-check (records verified_at/head on pass)
python3 dev-loop/dev_loop.py done <ID> --commit <sha> --note "..."
```

`done` re-runs `verify` and refuses to close an item whose checks fail; another session's claim blocks `start`/`done` unless `--force` is passed. `--skip-verify --note "..."` is the explicit override (recorded without `verified_*` fields).

The protocol and field reference are in [`dev-loop/README.md`](../dev-loop/README.md). Python 3.11+ only (standard library `tomllib`).

## Conventions

- Comments explain why, not what.
- A number may appear in the docs only if it was measured with the commands in [BENCHMARKS.md](BENCHMARKS.md); otherwise it is labelled a target.
- Keep protocol and UI code out of `core`.
