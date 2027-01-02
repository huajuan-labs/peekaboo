# ADR 0005 — Product positioning: an outstanding image viewer that is also a capable photo editor

- Date: 2027-01-01
- Status: proposed (product direction; implementation tracked in `UXH-*` and `POOL-*`)
- Related: [ADR 0004](0004-agent-image-editing-sidecars.md), [VIEWING.md](../VIEWING.md), [AGENT-NATIVE.md](../AGENT-NATIVE.md), [AGENT-EDIT.md](../AGENT-EDIT.md), [DESIGN-TOKENS.md](../DESIGN-TOKENS.md)

## Context

Peekaboo started as a tiny, fast, agent-native image viewer. Its viewing surface is already product-grade (`UX`/`BRW`/`VIEW`/`PRINT` are green), and 35 native menu items, an undo/redo edit stack, crop/mosaic/redact ops, and non-destructive export are implemented in `crates/peekaboo-app`.

The intended product is broader: **an exceptionally good viewer for humans that also works as a genuinely capable photo-editing tool**, while remaining usable by multimodal agents through the same underlying asset and operators. Earlier framing repeatedly treated consumer-editing features as out of scope because agents do not need them; that reasoning conflates an agent-side requirement with a human-side product decision. Human demand for templates, one-tap beautification, stickers, collages, and library organisation is real and is **not** excluded by this ADR.

The risk to manage is not feature scope but **main-line clarity**: if every capability is always visible on the default path, the viewer's zero-wait, unobstructed experience degrades.

## Decision

1. **One main line, two modes.** The default path is fast, quiet viewing (open, zoom, pan, compare, measure, inspect, right-click, clipboard). Editing is an explicit mode the user enters when they want to change pixels. The mode switch is visible and reversible; viewing never carries the cognitive or resource cost of editing.
2. **One non-destructive edit stack shared by humans and agents.** `EditOp` in `peekaboo-core` is the single source of truth for deterministic edits (currently `Crop`, `Adjust`, `Mosaic`, `Redact`, `Rotate`, `Flip`; extended with text/annotation and colour/filter ops). The GUI edit stack, CLI batch plans, and MCP tools compile to and from the same serialisable op list, so a human edit can be replayed by an agent and vice versa. Semantic AI ops live behind the existing sidecar pack boundary (ADR 0004), invoked from the same stack.
3. **Output is always a derived copy.** The source file's bytes and mtime are untouched; the editor writes a sibling/exported copy with atomic rename and preserves readable ICC/EXIF unless the user explicitly requests stripping. Undo/redo covers the entire stack.
4. **Both halves have measurable acceptance criteria.** Viewing is measured by first-pixel latency, task completion steps/time, and right-click reachability; editing by edit-stack replay fidelity, export parity, undo coverage, and zero source modification. Usability walkthroughs with real users and fixed task sets are part of the definition of done, not just unit tests and benchmarks.
5. **Feature scope is a product decision, not an architecture constraint.** Consumer features (templates, asset/sticker libraries, one-tap beauty, collages, favourites/ratings, file organisation, video) are maintained as a candidate capability pool (`POOL-*` in `dev-loop/backlog.toml`) and prioritised explicitly. Nothing in this ADR rules them out.

## Guardrails (existing repository contracts only)

These predate this ADR and are preserved because they are the project's stated product contract, not new scope exclusions:

- No telemetry, no background daemon, no automatic network requests (`INF-01`/`INF-02`); any network action is explicit and user-initiated (e.g. opt-in update check, explicitly enabled pack download).
- No silent overwrites; write side effects go through the journal / `--allow-writes` semantics.
- Memory, startup and GUI-binary ceilings stay enforced by `BENCHMARKS.md` and ADR 0003; a capability that cannot meet them is scoped as an opt-in pack rather than loaded into core.

## Consequences

- `UXH-05` is corrected to reflect what already exists (crop/mosaic/redact/export) and to focus on the missing interactive editing workbench and rotate/flip export ops.
- `UXH-08` … `UXH-11` register the highest-impact interaction gaps (right-click context menu, clipboard, shortcut discoverability, usability walkthrough and visual polish review). On 2027-01-02 the product owner directed that UXH-11 be completed by a reproducible offline harness over the fixed task set (`docs/ux/task-set.md`) instead of human sessions; no participant data is fabricated, and optional human testing is retained as `POOL-08`.
- `UXH-12` records the hard-rule 6 parity gap surfaced by that walkthrough (GUI-only printing).
- `POOL-01` … `POOL-08` hold consumer-grade candidate capabilities and optional human evaluation for explicit prioritisation rather than silent exclusion.
- ADR 0004 remains the authority for open-source AI sidecar selection and model-licence review.
