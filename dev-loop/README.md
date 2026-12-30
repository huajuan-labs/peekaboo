# Dev loop

The dev loop is how Peekaboo turns the roadmap into done work. It has two parts:

| File | Role |
| --- | --- |
| [`backlog.toml`](backlog.toml) | Every requirement with an id, milestone, priority, status, dependencies, acceptance criteria and verification commands. Machine-readable source of truth. |
| [`dev_loop.py`](dev_loop.py) | Standard-library CLI that validates the backlog, picks the next requirement, tracks status and runs verification commands. |
| [`audit.py`](audit.py) | Reproducible hard-rule audit: core has no UI/windowing/network deps (INF-01), direct deps are MIT / Apache-2.0 and no runtime/GC/WebView/JS/model weights in core (INF-02), backlog passes `lint` (INF-03). Runs in CI. |

`ROADMAP.md` stays the human summary; this directory is what the loop actually reads. If the two disagree, the backlog wins and the roadmap is the bug.

## One iteration

```bash
export DEV_LOOP_SESSION="mac-$$"             # 0. one id per agent session (or pass --session)
python3 dev-loop/dev_loop.py next            # 1. pick the next ready requirement
python3 dev-loop/dev_loop.py start <ID>      # 2. claim it (records session + claimed_at)
#                                          # 3. implement on a branch
python3 dev-loop/dev_loop.py verify <ID>     # 4. pre-check: run its verify commands (optional)
cargo fmt --all && cargo clippy --all-targets -- -D warnings && cargo test && cargo build --release
#                                          # 5. update docs/BENCHMARKS.md if a number changed
python3 dev-loop/dev_loop.py done <ID> --commit <sha> --note "what changed"
#                                          # 6. re-runs verify as the gate, records verified_at/head
git commit && git push                       # 7. commit backlog + code together
```

Rules that keep the loop honest:

1. **A requirement is done only when its `verify` commands pass** and its `acceptance` list is objectively true. `done` re-runs `verify` and refuses to mark the item done if anything fails; the only override is `--skip-verify --note "why"` (recorded, no `verified_*` fields written). "Looks fine" is not a status.
2. **Numbers go to `docs/BENCHMARKS.md` with platform, commit and command.** If a measurement contradicts a target, the target stays and the miss is reported (README status line), never silently adjusted.
3. **Dependencies are real.** `next` only offers requirements whose `depends_on` entries are all `done`; `start` / `done` refuse to skip them without `--force`, and a forced skip should be explained in `--note`.
4. **One requirement in progress at a time, and claims are exclusive.** `start` records the claiming session (`--session`, else `$DEV_LOOP_SESSION`, else `user@host`); another session cannot `start` or `done` it without `--force` (take over) or `--session <holder>`. `reopen` clears the claim and verification record.
5. **Backlog and code ship in the same commit**, so `git log` explains both.

## Commands

| Command | Purpose |
| --- | --- |
| `lint` | Validate `backlog.toml`: schema, unique ids, known enums, dependencies exist, no cycles, non-empty acceptance / verify. Runs in CI. |
| `status` | Per-milestone counts (done / in progress / open / blocked). `--json` for agents. |
| `list [--milestone M] [--area A] [--status open]` | Requirement list. `--json` for agents. |
| `show <ID>` | One requirement in full, including acceptance and verify commands. |
| `next [--milestone M] [--area A] [--json]` | Highest-priority ready requirement (P0 before P1 before P2, then milestone order, then id). |
| `start <ID> [--session S] [--force]` | Claim and mark in progress. Refuses if dependencies are unfinished or another session holds the claim (`--force` overrides both). |
| `verify <ID> [--dry-run] [--timeout N]` | Run the requirement's `verify` commands from the repository root, report pass / fail, record `verified_at` / `verified_head` on pass (cleared on fail). |
| `done <ID> [--commit SHA] [--note TEXT] [--session S]` | Gate: re-runs `verify` (refuses on failure), checks the claim, then marks done and records date, verified_at/head, commit and note. `--skip-verify --note "..."` overrides the verify gate explicitly. |
| `reopen <ID> [--note TEXT]` | Move back to open, clearing claim, verification record, done date and commit. |

Exit codes: `0` success, `1` failure (invalid backlog, failed verification, blocked transition), `2` usage error.

## Requirement fields

```toml
[[requirement]]
id = "M05B-01"                 # unique, [A-Z0-9]+-[0-9]+
title = "GPUI baseline on the Retina Mac: minimal window visible time and idle footprint"
milestone = "M0.5b"            # one of meta.milestones
area = "app"                   # core | cli | mcp | app | docs | infra | dist | bench
priority = "P0"                # P0 blocker, P1 important, P2 nice to have
status = "open"                # open | in_progress | done
depends_on = ["M05-04"]        # ids that must be done first
source = "docs/spikes/m0.5-report.md §M0.5b; ROADMAP.md §M0.5b"
acceptance = ["...", "..."]    # objectively checkable statements
verify = ["...", "..."]        # shell commands run from the repository root
# written by the CLI: session / claimed_at (start), verified_at / verified_head (verify or done),
# done_at / commit / notes (done) — do not edit by hand
```

Verification provenance: `lint` warns when a `done` requirement has no `verified_at` or no `commit`. Records that predate this gate are listed explicitly in `meta.legacy_verification`; remove an id from that list once its provenance is recorded.

Adding a requirement: append a `[[requirement]]` block, run `lint`, and reference it from `ROADMAP.md` if it belongs to a milestone. Never delete a requirement — close it as `done` or, if it is dropped, keep it with a `notes` line saying why.

## Where requirements come from

The backlog was seeded from every commitment in the repository:

- `ROADMAP.md` — M0 … M4 items, including the ones already finished (kept as `done` for traceability).
- `docs/adr/0001-ui-stack-and-architecture.md` — the M0.5 gate and its 2026-12-23 result.
- `docs/spikes/m0.5-report.md` — gate measurements, M0.5b GPUI spike, and the remaining follow-ups (real 50 MP JPEG, mmap tiles, dirty-rect, startup quota, asset cleanup).
- `docs/ARCHITECTURE.md`, `docs/CLI.md`, `docs/AGENT-NATIVE.md`, `docs/DISTRIBUTION.md`, `docs/BENCHMARKS.md`, `docs/DESIGN-TOKENS.md`, `SECURITY.md`, `CONTRIBUTING.md` — hard rules, planned commands, MCP tools, release artifacts, CI assertions, token gaps.

## Working across machines

The loop is plain files, so it works the same on macOS and Windows clones of the repository (`python3 dev-loop/dev_loop.py …` on macOS/Linux, `python dev-loop\dev_loop.py …` on Windows). Machine-specific toolchain notes stay in `docs/DEVELOPMENT.md`; personal machine paths and nicknames do not belong in tracked docs or the backlog.
