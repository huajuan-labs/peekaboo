# Distribution

Status: pre-1.0, no public tag yet. The early `v0.1.0` tag and GitHub Release (2026-12-23, built under MIT before public release) were retired on 2026-12-24 before making the repository public; the next tag will be the first public Apache-2.0 release. Release artifacts are built by `.github/workflows/release.yml` on `v*` tags and `workflow_dispatch`; nothing is packaged by hand.

## Artifacts

| Platform | Artifact | Notes |
| --- | --- | --- |
| macOS | `Peekaboo-macos-universal.zip` and `Peekaboo-macos-universal.dmg` (both contain `Peekaboo.app`) | universal arm64 + x86_64; ad-hoc signed; app bundle contains `peekaboo-gui` (bundle executable), `peekaboo`, `peekaboo-mcp`; the `.dmg` is a drag-to-Applications disk image; notarization optional |
| Windows | `Peekaboo-windows-x86_64.zip` | contains `peekaboo.exe`, `peekaboo-mcp.exe`, `peekaboo-gui.exe` (stub on non-macOS) and `associate.ps1`; unsigned at first, SmartScreen will warn |
| Linux | `Peekaboo-linux-x86_64.tar.gz` and `Peekaboo-linux-x86_64.AppImage` | built in a Debian 10 (glibc 2.28) container; CI verifies the highest `GLIBC_*` symbol version is ≤ 2.28; AppImage bundles `AppRun`, `.desktop` and icon |

Each artifact upload includes a `SHA256SUMS-<platform>.txt` file.

## CI packaging

`.github/workflows/release.yml` has three jobs:

- **macos** (`macos-latest`): builds the workspace for `aarch64-apple-darwin` and `x86_64-apple-darwin`, `lipo`s `peekaboo`, `peekaboo-mcp` and `peekaboo-gui` into `Peekaboo.app/Contents/MacOS`, copies `packaging/macos/Peekaboo.icns` into `Resources`, fills `__VERSION__` in `packaging/macos/Info.plist` from `Cargo.toml`, ad-hoc signs (`codesign --force --deep --sign -`), verifies the signature, then packages both a `.zip` with `ditto` and a `.dmg` with `hdiutil` (`UDZO`).
- **linux** (`ubuntu-22.04` runner, `debian:10` container): installs the toolchain from the Debian archive, builds `--workspace`, fails if any binary needs a `GLIBC_*` symbol newer than 2.28, packages the `.tar.gz` and builds the AppImage with `appimagetool` (extracted, no FUSE needed) using `packaging/linux/{AppRun,peekaboo.desktop,peekaboo.png}`.
- **windows** (`windows-latest`): builds `--workspace` and packages `peekaboo.exe` / `peekaboo-mcp.exe` / `peekaboo-gui.exe` into a `.zip`.

All three upload their artifacts with `actions/upload-artifact@v4`. On `v*` tags a fourth `publish` job downloads all artifacts and creates the GitHub Release with `gh release create`, attaching the three archives and their `SHA256SUMS-*.txt` files. On `workflow_dispatch` runs the artifacts are only on the workflow run page.

## Signing and notarization (optional, later)

### Current default: ad-hoc / unsigned first

`v0.1.0` ships ad-hoc signed on macOS (`codesign --force --deep --sign -` plus `codesign --verify --deep --strict` in `.github/workflows/release.yml`) and unsigned on Windows. This is intentional: no Apple Developer Program membership or code signing certificate is required to build a release. macOS users open the app once via right-click → Open; Windows users see a SmartScreen warning (see below).

### macOS: Developer ID + notarization (DIST-03)

Once an Apple Developer Program membership ($99/year) and a **Developer ID Application** certificate exist, notarization removes the Gatekeeper warning. The full, repeatable path is scripted in `packaging/macos/notarize.sh` and runs on the CI-built `dist/Peekaboo.app`:

1. Import the Developer ID Application certificate into the macOS keychain, then store notary credentials once:
   ```bash
   xcrun notarytool store-credentials "PEEKABOO_NOTARY" \
     --apple-id "$APPLE_ID" --team-id "$APPLE_TEAM_ID" --password "$APPLE_APP_PASSWORD"
   ```
   (`$APPLE_APP_PASSWORD` is an app-specific password, not the account password.)
2. Sign with the hardened runtime and a secure timestamp:
   ```bash
   codesign --force --deep --options runtime --timestamp \
     --sign "Developer ID Application: Your Name (TEAMID)" dist/Peekaboo.app
   codesign --verify --deep --strict --verbose=2 dist/Peekaboo.app
   ```
3. Zip the app and submit it to the notary service, waiting for the result:
   ```bash
   ditto -c -k --keepParent dist/Peekaboo.app dist/Peekaboo-macos-universal.zip
   xcrun notarytool submit dist/Peekaboo-macos-universal.zip \
     --keychain-profile "PEEKABOO_NOTARY" --wait
   ```
   On rejection, inspect the log with `xcrun notarytool log <submission-id> --keychain-profile "PEEKABOO_NOTARY"`.
4. Staple the ticket to the `.app`, repackage the zip (zips themselves cannot be stapled), and validate:
   ```bash
   xcrun stapler staple dist/Peekaboo.app
   ditto -c -k --keepParent dist/Peekaboo.app dist/Peekaboo-macos-universal.zip
   xcrun stapler validate dist/Peekaboo.app
   spctl -a -vvv -t install dist/Peekaboo.app
   ```
5. Refresh `dist/SHA256SUMS-macos-universal.txt` and `packaging/releases.json` / the Homebrew cask checksum before publishing, since the notarized zip has a new SHA-256.

Or run all of steps 2–5 in one shot:
```bash
DEVELOPER_ID="Developer ID Application: Your Name (TEAMID)" \
  bash packaging/macos/notarize.sh
```
The `.github/workflows/release.yml` ad-hoc path stays the default; notarization is a manual/opt-in step and no signing secrets are required to cut a release.

### Windows: unsigned first and SmartScreen workaround (DIST-04)

**Decision.** `v0.1.0` and the pre-1.0 releases ship unsigned from CI. The current audience is developers and technical users who can verify a SHA-256 and dismiss a SmartScreen warning; buying a code signing certificate is deferred until non-technical users become the audience. At that point an **EV** certificate is preferred because it establishes SmartScreen reputation immediately, whereas an OV certificate must accumulate downloads before the warning clears. No certificate or signing secret is required to build a release.

**User workaround (documented and accepted for now).** After downloading `Peekaboo-windows-x86_64.zip` from the GitHub Release:

1. Verify the archive against `SHA256SUMS-windows-x86_64.txt`:
   ```powershell
   Get-FileHash .\Peekaboo-windows-x86_64.zip -Algorithm SHA256
   ```
2. Extract the zip and run `peekaboo.exe`. When Windows Defender SmartScreen shows *"Windows protected your PC"*, click **More info → Run anyway**.
3. If a download left a Mark-of-the-Web zone identifier and the warning repeats, remove it from the verified files only:
   ```powershell
   Unblock-File -Path .\Peekaboo\peekaboo.exe
   ```
4. In managed environments, IT can allowlist the verified binaries via AppLocker / Defender Application Control instead of purchasing a certificate.

**Optional future signing path.** Once a `.pfx` certificate is available, sign all three executables before zipping:
```powershell
signtool sign /f cert.pfx /p "$env:CERT_PASSWORD" `
  /tr http://timestamp.digicert.com /td sha256 /fd sha256 `
  dist/Peekaboo/peekaboo.exe dist/Peekaboo/peekaboo-mcp.exe dist/Peekaboo/peekaboo-gui.exe
```
Signing changes the archive bytes — regenerate `dist/SHA256SUMS-windows-x86_64.txt` and update `packaging/releases.json`, the Scoop manifest `hash` and the winget `InstallerSha256` together (validated by `python3 packaging/validate.py`). `.github/workflows/release.yml` stays unsigned by default; signing is a manual/opt-in step.

## File associations (M1-12)

`peekaboo-gui [PATH]` accepts one positional image file or folder from the OS: a file opens its parent folder's thumbnail strip, selects that file **and opens it in the canvas** through the ingest pipeline; a folder opens directly as the strip folder. `--cache-dir` remains the explicit path for a prepared tile directory.

| Platform | Declaration | How it reaches `peekaboo-gui` |
| --- | --- | --- |
| macOS | `packaging/macos/Info.plist` `CFBundleDocumentTypes` (`Viewer`, `public.image` + jpeg/png/tiff/gif/webp/heic/raw UTIs) | Launch Services opens `Peekaboo.app` and passes the file path to `CFBundleExecutable` (`peekaboo-gui`) |
| Linux | `packaging/linux/peekaboo.desktop` `Exec=peekaboo-gui %f` + `MimeType=image/*` | Bundled in the AppImage; the desktop environment uses `%f` after the user sets Peekaboo as the default image viewer |
| Windows | `packaging/windows/associate.ps1`, shipped in the zip | Opt-in per-user registration (`powershell -ExecutionPolicy Bypass -File .\Peekaboo\associate.ps1`) creates `Peekaboo.Image` for jpg/jpeg/png/gif/bmp/webp/tiff with `"%1"` passed to `peekaboo.exe` |

`python3 packaging/validate.py` (run in CI) checks that all three declarations still pass the opened path to `peekaboo-gui` / `peekaboo.exe` and cover `public.image`, `image/jpeg` / `image/png` and the Windows image extensions.

**Opening arbitrary images (M1-18):** JPEG and PNG files open directly without `--cache-dir`. The first frame is a reduced preview (≤ 1024 px longest edge); tiles (512 px raw RGBA) and the overview PNG are then streamed in bounded bands into a cache keyed by the source fingerprint (content hash + size + mtime + dimensions). EXIF and the histogram run off the critical path, previous/next (or clicking a thumbnail) loads the selected file asynchronously and discards stale in-flight results, and the source file is never modified. See [ARCHITECTURE.md](ARCHITECTURE.md#ingest-pipeline).

**Ingest cache:** macOS `~/Library/Caches/Peekaboo`, Linux `$XDG_CACHE_HOME/peekaboo` (fallback `~/.cache/peekaboo`), Windows `%LOCALAPPDATA%\Peekaboo\cache`. Set `PEEKABOO_CACHE_DIR` to move it; entries are evicted least-recently-used at 1 GiB. Disable persistence for one session with `peekaboo-gui --no-cache` (or `PEEKABOO_NO_CACHE=1`), which uses a temporary directory removed on exit; clear the cache by deleting that directory (or via `IngestCache::clear`).

## Package managers

Manifests staged in `packaging/` still follow the retired `v0.1.0` version/asset layout until the first public release is cut: each installs the release artifact named there and verifies its SHA-256 (mirrored in `packaging/releases.json`). These links and hashes **must be regenerated** from the real first-release artifacts before any upstream submission:

| Manager | Manifest | Installs | Checksum enforcement |
| --- | --- | --- | --- |
| Homebrew cask | `packaging/homebrew/Casks/peekaboo.rb` | `Peekaboo-macos-universal.zip` (`Peekaboo.app` + `peekaboo` / `peekaboo-mcp` binaries) | cask `sha256` |
| Scoop | `packaging/scoop/peekaboo.json` | `Peekaboo-windows-x86_64.zip` (64-bit, shims all three exes) | manifest `hash` |
| winget | `packaging/winget/manifests/h/HuajuanLabs/Peekaboo/0.1.0/*.yaml` | `Peekaboo-windows-x86_64.zip` as portable nested installers | `InstallerSha256` |
| AUR | `packaging/aur/PKGBUILD` (`peekaboo-bin`) | `Peekaboo-linux-x86_64.tar.gz` | `sha256sums` |

`python3 packaging/validate.py` (run in CI) checks every manifest's version, artifact name, URL and SHA-256 against `packaging/releases.json`, which mirrors the published `SHA256SUMS-*.txt` files. Updating a release means updating `releases.json` and the four manifests together.

Submission status: manifests are maintained in-repo and validated in CI; upstream channel submission (winget-pkgs, Scoop bucket, homebrew-cask, AUR) is deferred until after 1.0. The MIT-era `v0.1.0` tag and Release were deleted on 2026-12-24, so their download URLs are intentionally not live right now. The manifests declare the project's `Apache-2.0` licence and pass offline consistency checks against `packaging/releases.json`, but `version`/`sha256` and `releases.json` must be refreshed from the built assets of the first public Apache-2.0 tag before any upstream submission. When submitting later, note that the tokens `peekaboo` (cask) and `peekaboo-bin` (AUR) may need renaming if already taken upstream.

## Release checklist

1. Bump the version in `Cargo.toml`; update `CHANGELOG.md`.
2. Run `cargo fmt --all`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `cargo build --release`.
3. Record benchmark numbers in [BENCHMARKS.md](BENCHMARKS.md).
4. Tag `vX.Y.Z`; `.github/workflows/release.yml` builds the three artifacts (with `SHA256SUMS-*.txt`); attach them to the release.
5. Update the status line and roadmap table in `README.md`.

## Pre-1.0 policy

Anything may change before 1.0. Releases are tagged, but the compatibility promises in [CLI.md](CLI.md) and [AGENT-NATIVE.md](AGENT-NATIVE.md) only bind from 1.0 onwards.
