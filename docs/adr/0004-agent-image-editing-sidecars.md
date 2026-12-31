# ADR 0004 — Agent image editing: deterministic core + open-source sidecar packs

- Date: 2027-01-01
- Status: proposed (architecture direction; implementation tracked in `AGENT-12` … `AGENT-21`)
- Related: [ADR 0001](0001-ui-stack-and-architecture.md), [ADR 0002](0002-gpu-compute-boundary.md), [ADR 0003](0003-gui-binary-size-budget.md), [AGENT-NATIVE.md](../AGENT-NATIVE.md), [PACKS.md](../PACKS.md), [AGENT-EDIT.md](../AGENT-EDIT.md), [RETOUCH.md](../RETOUCH.md), [UPSCALE.md](../UPSCALE.md), [BG-REMOVE.md](../BG-REMOVE.md), [AGENT-CAPABILITY-CHECKLIST.md](../AGENT-CAPABILITY-CHECKLIST.md)

## Context

A multimodal agent needs four stages to work with images: **perception → grounding → editing → verification**. Peekaboo already covers the programmatic side of perception and grounding (header-only `info`, `exif`, `histogram`, `pick_color`, `inspect`, `measure_*`, EXIF-normalised `region`, `schema_version: 1`), and has a safe write foundation (`--allow-writes`, typed batch plans, dry-run, journal/resume/receipts). The remaining gaps are visual image-content return (`AGENT-01`), scoped write permissions (`AGENT-03`), geometric/annotation operators (`AGENT-04`, `AGENT-05`), metadata stripping (`AGENT-07`), and semantic AI editing.

Human-facing suites such as 美图秀秀 demonstrate real demand for semantic editing (AI erase, outpainting, cutout, portrait retouch, super-resolution, filters, collages). Three ways to close that gap were evaluated:

1. **Depend on a cloud AI provider** (e.g. Meitu Imaging MCP Server / `meitu-cli` / Meitu AI Open Platform). It exposes the same models behind the consumer app, with a free trial of 1000 calls total at 1 QPS and paid tiers beyond it. Rejected as a *hard dependency*: all inference runs in the cloud (requires uploading user images and AK/SK credentials), conflicts with the no-network / no-telemetry product contract, and introduces per-call cost plus separate model-commercial-licence checks.
2. **Fork a full open-source editor** (GIMP GPL-2.0+, Krita GPL-3.0, InvokeAI Apache-2.0). Rejected: large GUI-coupled codebases and GPL-3.0 copyleft obligations would break `peekaboo-core`'s dependency rules (INF-01/02) and the measured binary-size ceilings (ADR 0003).
3. **Compose modular open-source components** under the existing sidecar pack architecture. Selected.

There is no single open-source equivalent of a consumer retouching suite, but each capability layer has a mature, mostly permissively licensed component:

| Layer | Open-source candidates | Licence | Role |
| --- | --- | --- | --- |
| L1 geometry / pixel | `image-rs`, `zune-*`, `libvips`, ImageMagick | MIT / LGPL-2.1 / ImageMagick Licence | crop, rotate, flip, resize, watermark, strip_metadata |
| L2 colour / filters | GEGL (LGPL), OpenCV (Apache-2.0) | LGPL / Apache-2.0 | curves, HSL, split toning, film filters |
| L3 composition / layout | Small in-core JSON op renderer + `cosmic-text` | MIT / Apache-2.0 | text, stickers, frames, collage templates |
| L4 semantic AI | [IOPaint](https://github.com/Sanster/IOPaint) (Apache-2.0), [rembg](https://github.com/danielgatis/rembg) (MIT), [Real-ESRGAN](https://github.com/xinntao/Real-ESRGAN) (BSD-3), [Step1X-Edit](https://github.com/stepfun-ai/Step1X-Edit) (Apache-2.0), GFPGAN / CodeFormer, ComfyUI (GPL-3.0) | mostly permissive | erase, inpaint, outpaint, cutout, upscale, face restore, instruction edit |

## Decision

1. **Deterministic editing stays in `peekaboo-core`.** L1 geometry (`crop`, `rotate`, `flip`, `resize`) and privacy/annotation ops (`strip_metadata`, `annotate`) are implemented as typed batch operations reusing the existing `region` semantics, preflight, atomic writes, journal and receipts. L2 colour grading may be added as bounded, parameterised pixel passes in core. L3 composition/layout is expressed as a small JSON op set rendered deterministically in core (or a dedicated non-GUI sidecar), not by embedding a full editor engine.
2. **Semantic AI editing is always an isolated sidecar pack**, never linked into `peekaboo-core`, `peekaboo-cli`, `peekaboo-mcp` or `peekaboo-app`. This extends the existing M4-01/M4-04/M4-06 pack lifecycle (explicit local install, optional `--allow-download`, SHA-256 verification, idle shutdown, crash-loop quarantine) to open-source model backends. `peekaboo-core` keeps zero network code and zero model weights (INF-01/02), and GUI binary-size ceilings (ADR 0003) are unaffected.
3. **A single sidecar contract governs all semantic ops, reusing the existing GUI pack protocols.** Peekaboo already ships four user-supplied local-backend line-JSON protocols in the GUI: [AGENT-EDIT.md](../AGENT-EDIT.md) (PLUG-04, natural-language instruction → validated `crop`/`adjust`/`mosaic`/`redact`/`retouch` plan), [RETOUCH.md](../RETOUCH.md) (PLUG-03, erase / inpaint / text_edit), [UPSCALE.md](../UPSCALE.md) (upscale / denoise / deblur), and [BG-REMOVE.md](../BG-REMOVE.md) (cutout). Rather than inventing a parallel contract, the MCP/CLI surface extends those existing protocols with a common envelope `{op, path, region|mask, params, profile}` → `{output_path, schema_version, diff_summary, confidence, timing_ms}` and exposes them through MCP tools (`AGENT-17`), restoring the GUI parity principle in AGENT-NATIVE.md §Principles 4. Packs never overwrite the input file; write side effects still go through `--allow-writes` and the batch journal. The host advertises pack capability through `formats` / new MCP pack tools (`AGENT-18`), and `tools/list` omits quarantined or uninstalled packs.
4. **Rollout order follows cost and capability, not feature parity.** First L1/L2 deterministic ops in core (`AGENT-04`, `AGENT-05`, `AGENT-07`, `AGENT-13`) and MCP exposure of the already-implemented GUI AI protocols (`AGENT-17`, `AGENT-18`); then CPU-viable open-source packs with small weights — IOPaint/LaMa (~200 MB) for erase/inpaint/outpaint and rembg/U2-Net (~176 MB) for cutout (`AGENT-14`, `AGENT-15`); then heavier GPU packs — Real-ESRGAN for super-resolution and Step1X-Edit for instruction-based editing (`AGENT-16`). ComfyUI, if used at all, is an optional external workflow engine invoked by a pack, never a required dependency.
5. **Model licences are audited per weight, not per repository.** An Apache-2.0 code licence does not grant commercial rights to bundled model weights. Every pack manifest records the model identifier, weight licence and permitted commercial use; uninstalled packs are never auto-fetched.

## Consequences

- Peekaboo does not become a consumer retouching suite; it becomes a **verifiable local visual I/O and deterministic editing kernel with pluggable semantic AI**. Agent hosts can combine it with any local model backend without changing the core contract.
- Local open-source AI is not free of cost: ~6 GB VRAM to start, 8 GB for SDXL, 12 GB comfortable; 40 GB+ of models and dependencies; environment and version drift. Those costs are confined to optional sidecars and are never charged to the core footprint or binary-size gates.
- Reproducibility improves over cloud APIs: model, sampler, seed and parameters can be pinned, so the same `region` + op JSON produces the same result — matching the project's verification-provenance discipline.
- Visual verification of results still requires `AGENT-01` (MCP image content return); without it an agent can only check semantic edits programmatically via `compare_images` / `measure_diff`, not by seeing the result.

## Revisit triggers

1. A deterministic L1/L2 operation is measured over its latency or memory budget on the reference machines and cannot be bounded in core.
2. A pack's model licence or redistribution terms change such that its default distribution is no longer permitted.
3. The project explicitly decides to offer a user-opted-in cloud backend; that backend must still be an isolated sidecar behind `--allow-download` / explicit credential configuration and must never become a hard dependency of core.
