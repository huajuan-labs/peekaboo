# Contributing

Thanks for helping build Peekaboo (秒看) — the tiny, clean, agent-native image viewer.

## Hard rules

1. **No full-image decode for display.** Use tiled or streaming decoding.
2. **Every large allocation goes through the quota manager.** See `docs/ARCHITECTURE.md`.
3. **No runtime, no GC, no WebView, no bundled model weights in the core binary.**
4. **New dependencies must be justified** in the PR with binary-size and memory impact.
5. **Any GUI capability must have a CLI/JSON equivalent.**
6. **AI features are opt-in sidecars**, never linked into the main binary.
7. **Agent-facing write operations are opt-in.** Default to read-only.

AI-generated code is welcome. Memory regressions are not — benchmarks will catch them.

## Workflow

```bash
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

Open an issue before large changes so we can agree on the approach.
