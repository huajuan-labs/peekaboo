# Contributing

Thanks for helping build Peekaboo (秒看) — the tiny, clean, agent-native image viewer.

## Hard rules

These are the rules that keep the product promise. The full list with context lives in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

1. **No full-image decode for display.** Use tiled or streaming decoding. (`thumb` decodes JPEG at a reduced IDCT scale; PNG remains a documented exception until scaled decoding lands.)
2. **Every large allocation goes through the quota manager.** Exceeding a cap triggers LRU eviction, never swapping.
3. **No runtime, no GC, no WebView, no JS engine, no bundled model weights in the core binary.**
4. **`core` must not depend on any UI, windowing or networking crate.**
5. **New dependencies must be justified** in the PR with their binary-size and memory impact. MIT or Apache-2.0 only.
6. **Any GUI capability must have a CLI/JSON equivalent.**
7. **AI features are opt-in sidecars**, never linked into the main binary.
8. **Agent-facing write operations are opt-in.** Default to read-only.
9. **Performance is part of every change.** A performance change adds a before → after row to the optimization log in [docs/BENCHMARKS.md](docs/BENCHMARKS.md); every version freezes `docs/benchmarks/vX.Y.Z.json` via `benches/baseline.py`, stays under the regression gates, and never lowers the stretch targets to match a measurement.

AI-generated code is welcome. Memory regressions are not — benchmarks will catch them.

## Workflow

Every requirement is tracked in [`dev-loop/backlog.toml`](dev-loop/backlog.toml); the protocol is in [`dev-loop/README.md`](dev-loop/README.md).

```bash
python3 dev-loop/dev_loop.py next
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
python3 dev-loop/dev_loop.py done <ID> --commit <sha> --note "..."
```

The cargo commands are exactly what CI runs on ubuntu, windows and macos. For branch/integration policy, local verification commands and the three-layer release automation, see [AGENTS.md](AGENTS.md).

## Licence and CLA (read before your first PR)

The Project is licensed under the **Apache License, Version 2.0** (see [LICENSE](LICENSE) and [NOTICE](NOTICE)). The `NOTICE` file records the copyright and states that the Apache licence does **not** grant trademark rights to the Peekaboo name or logo.

By submitting a Contribution (pull request, patch or included snippet), you agree that:

- you have the right to submit it under this licence (and have identified any third-party material with its source/licence terms); and
- your Contribution is covered by [`CLA.md`](CLA.md), including its explicit grant allowing the Maintainer to keep the Project open source under Apache-2.0 **and** to include your Contributions in future commercial or differently-licensed editions. You keep your copyright in your Contributions.

**Signing is one-time and needs no bot or GitHub Actions:** in your first PR, add your row to [`CLA-SIGNATURES.md`](CLA-SIGNATURES.md) in the format specified in [CLA.md §How to sign](CLA.md#how-to-sign). A plain commit `Signed-off-by:` line (DCO) is **not** a substitute for the CLA, because a DCO alone does not grant relicensing rights.

## Before opening a PR

- Open an issue first for anything larger than a bug fix, so we can agree on the approach.
- If you changed anything on a hot path, add a before → after row to the optimization log in [docs/BENCHMARKS.md](docs/BENCHMARKS.md) and keep it under the regression gates. Numbers in the docs must be reproducible.
- Before tagging a version, run `python3 benches/baseline.py --label vX.Y.Z --runs 5`, commit `docs/benchmarks/vX.Y.Z.json`, and add the version's baseline subsection.
- If you added a dependency, state its licence and its size/memory impact.
- If you touched the CLI or MCP surface, update [docs/CLI.md](docs/CLI.md) or [docs/AGENT-NATIVE.md](docs/AGENT-NATIVE.md).
- Add a line to [CHANGELOG.md](CHANGELOG.md) under `Unreleased`.
- README is maintained in two pure-language versions: `README.md` (English, primary) and `README.zh-CN.md` (Simplified Chinese mirror). When you change content in one, apply the corresponding change in the other in the same PR — do not mix languages inline. `python3 dev-loop/audit.py` checks cross-links, section count and documentation link targets.
- First-time contributors: include your `CLA-SIGNATURES.md` row in the PR (see [Licence and CLA](#licence-and-cla-read-before-your-first-pr)).

## Commit messages

Short, imperative, one line: `fix: use image 0.25 decoder API for header-only info`. Prefix with `feat:`, `fix:`, `docs:`, `perf:`, `chore:` or `ci:`.

## Development setup

See [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md).
