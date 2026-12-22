# Benchmarks

The measurement commands, the measured numbers and the targets live in [../docs/BENCHMARKS.md](../docs/BENCHMARKS.md).

This directory will hold the reproducible scripts once M0 lands them:

- `mem.sh` / `mem.ps1` — peak RSS or footprint for a given command and image
- `frame.rs` — frame-time instrumentation for the GUI (M1+)

Until then, measure with the platform commands documented in `docs/BENCHMARKS.md` and record the result there. Honest numbers beat marketing copy.
