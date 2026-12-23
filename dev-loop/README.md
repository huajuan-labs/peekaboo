# Dev loop

The dev loop is how Peekaboo turns the roadmap into done work. It has two parts:

| File | Role |
| --- | --- |
| [`backlog.toml`](backlog.toml) | Every requirement with an id, milestone, priority, status, dependencies, acceptance criteria and verification commands. Machine-readable source of truth. |
| [`dev_loop.py`](dev_loop.py) | Standard-library CLI that validates the backlog, picks the next requirement, tracks status and runs verification commands. |

`ROADMAP.md` stays the human summary; this directory is what the loop actually reads. If the two disagree, the backlog wins and the roadmap is the bug.

## One iteration

```bash
python3 dev-loop/dev_loop.py next            # 1. pick the next ready requirement
python3 dev-loop/dev_loop.py start <ID>      # 2. claim it
#                                          # 3. implement on a branch
python3 dev-loop/dev_loop.py verify <ID>     # 4. run its verification commands
cargo fmt --all && cargo clippy --all-targets -- -D warnings && cargo test && cargo build --release
#                                          # 5. update docs/BENCHMARKS.md if a number changed
python3 dev-loop/dev_loop.py done <ID> --commit <sha> --note "what changed"
git commit && git push                       # 6. commit backlog + code together
```

Rules that keep the loop honest:

1. **A requirement is done only when its `verify` commands pass** and its `acceptance` list is objectively true. "Looks fine" is not a status.
2. **Numbers go to `docs/BENCHMARKS.md` with platform, commit and command.** If a measurement contradicts a target, the target stays and the miss is reported (README status line), never silently adjusted.
3. **Dependencies are real.** `next` only offers requirements whose `depends_on` entries are all `done`; `start` / `done` refuse to skip them without `--force`, and a forced skip should be explained in `--note`.
4. **One requirement in progress at a time.** `next` returns the in-progress item before anything else.
5. **Backlog and code ship in the same commit**, so `git log` explains both.

## Commands

| Command | Purpose |
| --- | --- |
| `lint` | Validate `backlog.toml`: schema, unique ids, known enums, dependencies exist, no cycles, non-empty acceptance / verify. Runs in CI. |
| `status` | Per-milestone counts (done / in progress / open / blocked). `--json` for agents. |
| `list [--milestone M] [--area A] [--status open]` | Requirement list. `--json` for agents. |
| `show <ID>` | One requirement in full, including acceptance and verify commands. |
| `next [--milestone M] [--area A] [--json]` | Highest-priority ready requirement (P0 before P1 before P2, then milestone order, then id). |
| `start <ID>` | Mark in progress. Refuses if dependencies are unfinished (`--force` overrides). |
| `verify <ID> [--dry-run]` | Run the requirement's `verify` commands from the repository root and report pass / fail. |
| `done <ID> [--commit SHA] [--note TEXT]` | Mark done and record the date, commit and note. |
| `reopen <ID>` | Move back to open. |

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
# done_at / commit / notes are written by `done`
```

Adding a requirement: append a `[[requirement]]` block, run `lint`, and reference it from `ROADMAP.md` if it belongs to a milestone. Never delete a requirement — close it as `done` or, if it is dropped, keep it with a `notes` line saying why.

## Where requirements come from

The backlog was seeded from every commitment in the repository:

- `ROADMAP.md` — M0 … M4 items, including the ones already finished (kept as `done` for traceability).
- `docs/adr/0001-ui-stack-and-architecture.md` — the M0.5 gate and its 2026-12-23 result.
- `docs/spikes/m0.5-report.md` — gate measurements, M0.5b GPUI spike, and the remaining follow-ups (real 50 MP JPEG, mmap tiles, dirty-rect, startup quota, asset cleanup).
- `docs/ARCHITECTURE.md`, `docs/CLI.md`, `docs/AGENT-NATIVE.md`, `docs/DISTRIBUTION.md`, `docs/BENCHMARKS.md`, `docs/DESIGN-TOKENS.md`, `SECURITY.md`, `CONTRIBUTING.md` — hard rules, planned commands, MCP tools, release artifacts, CI assertions, token gaps.

## Working across machines

The loop is plain files, so it works the same on the Mac (`/Users/wu/my_code/Peekaboo`) and on JPJ (`E:\my_code\Peekaboo`, `python dev-loop\dev_loop.py …`). Machine-specific toolchain notes stay in `docs/DEVELOPMENT.md` and the cross-machine notes in the project README; nothing machine-specific belongs in the backlog.
