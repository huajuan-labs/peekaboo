# AGENTS.md

Operational rules for human and AI contributors to Peekaboo (秒看). Product hard rules and PR requirements live in [CONTRIBUTING.md](CONTRIBUTING.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md); this file covers how code reaches `main` and how builds/releases are produced.

## Product principles

- **Low footprint is an engineering constraint, not a capability ceiling.** Browsing, organisation, metadata and editing capabilities should still be delivered — implemented lazily, streamed, bounded and virtualised so they stay within the memory and startup gates. Never drop a user-facing capability solely to preserve a small binary or footprint; scope it in the backlog with a lightweight implementation instead.
- **One-click over per-setting tuning.** Prefer one-click workspace presets and good defaults over asking users to configure individual switches; switching layout must never lose the current image, selection, zoom or uncommitted edits.

## Branch and integration policy

- `main` is the single integration branch. Do not create a long-lived `release`, `build` or `develop` branch; automation layers replace branch layers.
- Feature work and parallel agent streams go through a branch + PR, merged only when CI is green. Small, isolated changes (docs, config, urgent hotfix) may push directly to `main` after running the local verification commands below.
- Keep `main` buildable and releasable. Do not merge changes that are known to fail CI unless explicitly asked to land a red baseline.
- Before pushing, check `git status` and sync with `origin/main`. On a non-fast-forward rejection, merge with `git merge --no-edit origin/main` and resolve conflicts; never rebase published commits or force-push. Stage only the files you changed — parallel agents may have uncommitted edits in the same worktree.
- Do not rewrite git author history or change maintainer attribution in `NOTICE` / package manifests.

## Worktree placement and naming

- All `git worktree` directories for parallel agents or feature branches **must live inside this repository** under `.worktrees/<name>` (e.g. `git worktree add -b wb/<id> .worktrees/<id>` from the repo root). Never use sibling paths outside the project such as `../Peekaboo-<id>`.
- `<name>` must be lowercase kebab-case ASCII (`[a-z0-9]+(-[a-z0-9]+)*`) and equal to the branch short name after `wb/`. Backlog work uses the lowercased requirement id (`M1-22` → branch `wb/m1-22`, directory `.worktrees/m1-22`); cross-cutting streams use a short topic slug (`wb/infra` → `.worktrees/infra`). One active worktree per requirement id; no uppercase, underscores, spaces, non-ASCII or generic names (`tmp`, `test`, `copy`), and never claim a requirement whose backlog status is `done`.
- `.worktrees/` is gitignored; clean up a worktree with `git worktree remove .worktrees/<name>` once its branch is merged or abandoned, and delete its merged/superseded `wb/*` branch. Keep only the files you changed staged when committing from the main worktree.

## Automation layers

See [docs/DISTRIBUTION.md](docs/DISTRIBUTION.md) for artifact details.

| Trigger | Workflow | Result |
| --- | --- | --- |
| PR / `main` push | `ci.yml`, `dev-loop.yml` | Format, audit, clippy `-D warnings`, tests, release build, CLI RSS ceilings; no uploaded packages; a newer push to the same ref cancels the superseded run (`concurrency`) |
| nightly `schedule` (03:00 UTC) / `workflow_dispatch` | `snapshot.yml` → `release.yml` (`publish: false`) | Three-platform snapshot artifacts (7-day retention); **no** GitHub Release |
| `v*` tag push | `release.yml` | Verifies tag base version == `Cargo.toml` version, builds all packages, publishes GitHub Release with `SHA256SUMS-*.txt`; tags containing `-` become `--prerelease` |
| `workflow_dispatch` | `ci.yml` / `snapshot.yml` / `release.yml` | Manual validation or 7-day artifacts only; never creates a Release |

- Snapshot builds are nightly and on demand, not on every push: packaging three platforms per commit wastes runner time (and leaves partial artifacts when a newer push cancels the run). Use `workflow_dispatch` when you need a fresh download before tagging; the real release path is a `v*` tag.

- `.github/workflows/release.yml` is reusable via `workflow_call`. Because its gated `publish` job declares `contents: write`, callers must grant `contents: write` too or GitHub rejects the run at startup (the job remains skipped on non-tag refs).
- `ci.yml` uses `fail-fast: false` so all three platforms report independently. A green macOS run does not prove Linux/Windows are clean: gate platform-specific `#[cfg(...)]` imports (for example `#[cfg(target_os = "macos")] use std::hash::{Hash, Hasher};`) so unused-import warnings do not fail clippy on other targets.
- Public tags and release assets are immutable once published; never delete or force-push them without explicit maintainer approval. The MIT-era `v0.1.0` tag/Release were retired before the repository went public under Apache-2.0.

## Local verification

Run before pushing or opening a PR:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo clippy --all-targets --target x86_64-unknown-linux-gnu -- -D warnings
cargo test --workspace --locked
python3 dev-loop/audit.py
python3 packaging/validate.py
python3 design/gen_theme.py --check
python3 benches/check_ceilings.py --self-test
```

On macOS, the `x86_64-unknown-linux-gnu` clippy invocation requires a Linux cross C toolchain (`x86_64-linux-gnu-gcc`) because gpui's Linux x11/wayland backend pulls in `ring`'s C/asm build script; alternatively run the Linux clippy/test/build natively in an Ubuntu container or let the Ubuntu CI job check it.

`dev-loop/audit.py` enforces section and link parity between `README.md` (English, primary) and `README.zh-CN.md` (Simplified Chinese mirror); update both in the same commit. `packaging/validate.py` checks the four package-manager manifests against `packaging/releases.json`.

## Releasing

1. Bump `Cargo.toml` version, update `CHANGELOG.md`, freeze benchmarks with `python3 benches/baseline.py --label vX.Y.Z --runs 5` and commit `docs/benchmarks/vX.Y.Z.json`.
2. Tag `vX.Y.Z-rc.1` first to validate real downloadable assets (automatically marked prerelease), then tag `vX.Y.Z` for the public release. The tag's base version must match `Cargo.toml`.
3. Regenerate `packaging/releases.json` and the Homebrew / Scoop / winget / AUR manifests from the published `SHA256SUMS-*.txt`; `python3 packaging/validate.py` must pass.
4. Refresh the status line and roadmap table in both READMEs.

Commit messages are short, imperative, one line with a `feat:` / `fix:` / `docs:` / `perf:` / `chore:` / `ci:` prefix (see [CONTRIBUTING.md](CONTRIBUTING.md#commit-messages)).
