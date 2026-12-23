# Distribution

Status: `v0.1.0` is the first tagged release (2026-12-23). Release artifacts are built by CI (`.github/workflows/release.yml`) on `v*` tags and `workflow_dispatch`; nothing is packaged by hand.

## Artifacts

| Platform | Artifact | Notes |
| --- | --- | --- |
| macOS | `Peekaboo-macos-universal.zip` (`Peekaboo.app`) | universal arm64 + x86_64; ad-hoc signed; contains `peekaboo-gui` (bundle executable), `peekaboo`, `peekaboo-mcp`; notarization optional |
| Windows | `Peekaboo-windows-x86_64.zip` | contains `peekaboo.exe`, `peekaboo-mcp.exe`, `peekaboo-gui.exe` (stub on non-macOS); unsigned at first, SmartScreen will warn |
| Linux | `Peekaboo-linux-x86_64.tar.gz` and `Peekaboo-linux-x86_64.AppImage` | built in a Debian 10 (glibc 2.28) container; CI verifies the highest `GLIBC_*` symbol version is ≤ 2.28; AppImage bundles `AppRun`, `.desktop` and icon |

Each artifact upload includes a `SHA256SUMS-<platform>.txt` file.

## CI packaging

`.github/workflows/release.yml` has three jobs:

- **macos** (`macos-14`): builds the workspace for `aarch64-apple-darwin` and `x86_64-apple-darwin`, `lipo`s `peekaboo`, `peekaboo-mcp` and `peekaboo-gui` into `Peekaboo.app/Contents/MacOS`, generates `Peekaboo.icns` from `packaging/linux/peekaboo.png`, fills `__VERSION__` in `packaging/macos/Info.plist` from `Cargo.toml`, ad-hoc signs (`codesign --force --deep --sign -`), verifies the signature and zips with `ditto`.
- **linux** (`ubuntu-22.04` runner, `debian:10` container): installs the toolchain from the Debian archive, builds `--workspace`, fails if any binary needs a `GLIBC_*` symbol newer than 2.28, packages the `.tar.gz` and builds the AppImage with `appimagetool` (extracted, no FUSE needed) using `packaging/linux/{AppRun,peekaboo.desktop,peekaboo.png}`.
- **windows** (`windows-latest`): builds `--workspace` and packages `peekaboo.exe` / `peekaboo-mcp.exe` / `peekaboo-gui.exe` into a `.zip`.

All three upload their artifacts with `actions/upload-artifact@v4`. On `v*` tags a fourth `publish` job downloads all artifacts and creates the GitHub Release with `gh release create`, attaching the three archives and their `SHA256SUMS-*.txt` files. On `workflow_dispatch` runs the artifacts are only on the workflow run page.

## Signing and notarization (optional, later)

- **macOS.** Apple Developer Program ($99/year) → Developer ID signing → `notarytool` submission → stapled ticket. Without it, users open the app once via right-click → Open.
- **Windows.** A code signing certificate removes the SmartScreen prompt. Without it, users click "More info → Run anyway".
- **Decision.** Ship unsigned or ad-hoc signed first. Revisit when non-technical users are the audience.

## Package managers

Manifests for the tagged `v0.1.0` release live in `packaging/`; each one installs the CI-built release artifact and verifies its SHA-256 (mirrored in `packaging/releases.json`):

| Manager | Manifest | Installs | Checksum enforcement |
| --- | --- | --- | --- |
| Homebrew cask | `packaging/homebrew/Casks/peekaboo.rb` | `Peekaboo-macos-universal.zip` (`Peekaboo.app` + `peekaboo` / `peekaboo-mcp` binaries) | cask `sha256` |
| Scoop | `packaging/scoop/peekaboo.json` | `Peekaboo-windows-x86_64.zip` (64-bit, shims all three exes) | manifest `hash` |
| winget | `packaging/winget/manifests/w/wuding129/Peekaboo/0.1.0/*.yaml` | `Peekaboo-windows-x86_64.zip` as portable nested installers | `InstallerSha256` |
| AUR | `packaging/aur/PKGBUILD` (`peekaboo-bin`) | `Peekaboo-linux-x86_64.tar.gz` | `sha256sums` |

`python3 packaging/validate.py` (run in CI) checks every manifest's version, artifact name, URL and SHA-256 against `packaging/releases.json`, which mirrors the published `SHA256SUMS-*.txt` files. Updating a release means updating `releases.json` and the four manifests together.

Submission status: manifests are maintained in-repo and validated in CI; upstream channel submission (winget-pkgs, Scoop bucket, homebrew-cask, AUR) is deferred until after 1.0. When submitting later, note that the tokens `peekaboo` (cask) and `peekaboo-bin` (AUR) may need renaming if already taken upstream.

## Release checklist

1. Bump the version in `Cargo.toml`; update `CHANGELOG.md`.
2. Run `cargo fmt --all`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `cargo build --release`.
3. Record benchmark numbers in [BENCHMARKS.md](BENCHMARKS.md).
4. Tag `vX.Y.Z`; `.github/workflows/release.yml` builds the three artifacts (with `SHA256SUMS-*.txt`); attach them to the release.
5. Update the status line and roadmap table in `README.md`.

## Pre-1.0 policy

Anything may change before 1.0. Releases are tagged, but the compatibility promises in [CLI.md](CLI.md) and [AGENT-NATIVE.md](AGENT-NATIVE.md) only bind from 1.0 onwards.
