# Distribution

Status: nothing is packaged yet. This page records the plan so that the first release is reproducible.

## Artifacts

| Platform | Artifact | Notes |
| --- | --- | --- |
| macOS | `Peekaboo.app` inside a `.zip` (`.dmg` later) | ad-hoc signed at first; notarization optional |
| Windows | `.zip` containing `peekaboo.exe` | unsigned at first; SmartScreen will warn |
| Linux | `.tar.gz` and AppImage | glibc 2.28+; GTK 4.14+ if the shell requires it |

## Signing and notarization (optional, later)

- **macOS.** Apple Developer Program ($99/year) → Developer ID signing → `notarytool` submission → stapled ticket. Without it, users open the app once via right-click → Open.
- **Windows.** A code signing certificate removes the SmartScreen prompt. Without it, users click "More info → Run anyway".
- **Decision.** Ship unsigned or ad-hoc signed first. Revisit when non-technical users are the audience.

## Package managers (after the first release)

Homebrew cask, winget, Scoop, AUR.

## Release checklist

1. Bump the version in `Cargo.toml`; update `CHANGELOG.md`.
2. Run `cargo fmt --all`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `cargo build --release`.
3. Record benchmark numbers in [BENCHMARKS.md](BENCHMARKS.md).
4. Tag `vX.Y.Z`; CI builds the three artifacts; publish checksums.
5. Update the status line and roadmap table in `README.md`.

## Pre-1.0 policy

Anything may change before 1.0. Releases are tagged, but the compatibility promises in [CLI.md](CLI.md) and [AGENT-NATIVE.md](AGENT-NATIVE.md) only bind from 1.0 onwards.
