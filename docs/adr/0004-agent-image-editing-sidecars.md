# ADR 0004 — Agent image editing: deterministic core + open-source sidecar packs

- Date: 2027-01-01
- Status: accepted (ADR-0004 baseline + AGENT-04/06/07/17 landed; pack governance fields landed in AGENT-12; model weight packs tracked in `AGENT-14` … `AGENT-21`)
- Related: [ADR 0001](0001-ui-stack-and-architecture.md), [ADR 0002](0002-gpu-compute-boundary.md), [ADR 0003](0003-gui-binary-size-budget.md), [AGENT-NATIVE.md](../AGENT-NATIVE.md), [PACKS.md](../PACKS.md), [AGENT-EDIT.md](../AGENT-EDIT.md), [RETOUCH.md](../RETOUCH.md), [UPSCALE.md](../UPSCALE.md), [BG-REMOVE.md](../BG-REMOVE.md), [AGENT-CAPABILITY-CHECKLIST.md](../AGENT-CAPABILITY-CHECKLIST.md)

## Context

A multimodal agent needs four stages to work with images: **perception → grounding → editing → verification**. Peekaboo already covers the programmatic side of perception and grounding (header-only `info`, `exif`, `histogram`, `pick_color`, `inspect`, `measure_*`, EXIF-normalised `region`, `schema_version: 1`), and has a safe write foundation (`--allow-writes`, typed batch plans, dry-run, journal/resume/receipts). Since this ADR's initial drafting, MCP image-content return (`AGENT-01`), scoped write permissions (`AGENT-03`), `crop`/`rotate`/`flip` (`AGENT-04`), `annotate` (`AGENT-05`), perceptual-hash dedup (`AGENT-06`), `strip_metadata` (`AGENT-07`), typed `watch` events (`AGENT-08`) and MCP/CLI exposure of the four GUI AI line-JSON protocols (`AGENT-17`) have all landed. What remains open is packaging and governing concrete open-source model weight backends (`AGENT-14` … `AGENT-16`) and extending MCP pack-lifecycle tooling (`AGENT-18`).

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
5. **Model licences are audited per weight, not per repository.** An Apache-2.0 code licence does not grant commercial rights to bundled model weights. Every semantic pack manifest sets `semantic: true` and records `model_id` (upstream model/weight identifier), `weight_license` (SPDX or licence identifier of the weights, which may differ from wrapper code, e.g. CC-BY-NC-4.0) and `commercial_use` (one of `allowed`, `attribution-required`, `non-commercial-only`, `restricted`); `PackSpec::validate` rejects any semantic pack missing these fields and rejects unknown `commercial_use` values. `pack list` / `pack status` surface them on `PackStatus`. Uninstalled packs are never auto-fetched.
6. **Crash quarantine and `tools/list` omission apply to every semantic pack.** All semantic packs — OCR (`ocr`), planner (`agent`), retouch (`retouch`), upscale (`upscale`) and background removal (`bgremove`), as well as future semantic weight packs — share the M4-06 crash-loop policy (3 crashes within 5 minutes → quarantined in `<packs-root>/quarantine/<pack>.json`, cleared only by explicit `peekaboo pack reset <pack>`). While quarantined (or uninstalled, via `pack_missing` at call time), a semantic pack cannot be spawned and its MCP tools are omitted from `tools/list`. In addition, write tools are omitted from `tools/list` whenever the host's effective `--allow-writes` / `--allow-tool` permissions do not enable them (`tools_list_for_permissions`).


### Normative sidecar JSON contract (AGENT-12)

The **host-facing** contract for semantic image operations is one envelope; it does **not** replace the four wire line-JSON protocols on stdio, which `peekaboo-sidecar` translates to and from (ADR 0004 Decision 3):

**Request envelope** (what the MCP tool / CLI call accepts):

| Field | Type | Required | Semantics |
| --- | --- | --- | --- |
| `op` | string | yes | Operation name, mapped to the target protocol: `retouch` → `erase` \| `inpaint` \| `text_edit` (wire `op: "retouch"`); `plan` / `plan_edits` → natural-language planning (wire `op: "plan"`); `upscale` / `denoise` / `deblur` (wire `op: "enhance"`); `bgremove` cutout (wire `op: "remove_bg"`). |
| `path` | string (path) | yes | Existing source image. Canonicalised before spawn; checked against `--scope` write targets where applicable. Header/dimension probe uses bounded `image_info_v1` (EXIF display dimensions), never a full pixel decode in the host. |
| `region` **or** `mask` | object (`{x, y, w, h}`) or string path | one of them for region ops | Mutually exclusive target specification. `region` uses display-normalised source pixels (`x, y >= 0`, `w, h >= 1`, strictly inside image bounds; wire field `[x, y, w, h]`). `mask` is a path to a mask image file for backends that accept masks; passing raw mask pixel buffers in the JSON line is forbidden. |
| `params` | object | yes (may be `{}`) | Bounded op-specific parameters: retouch `mode` + `prompt` (1..=200 chars) or `text`; upscale `scale` (2 or 4) / `mode`; bgremove `background` (`transparent` / `white` / `black`); planner `instruction` (≤ 500 chars). Validated before spawn with the exact GUI parity limits. |
| `profile` | string (`lean` \| `default` \| `roomy`) | optional (`default`) | Host memory profile governing pre/post validation and bounded image inspection. Does not raise sidecar wall-clock timeout; `--timeout-ms` bounds wall time (default 180 s side ops, 120 s planner). |

**Response envelope** (returned by MCP `retouch_image` / `upscale_image` / `remove_background` and the corresponding CLI commands):

| Field | Type | Semantics |
| --- | --- | --- |
| `output_path` | string (path) | Newly created PNG output path (the legacy `output` key is emitted alongside it for AGENT-17 compatibility). Always distinct from `path` — **inputs are never overwritten** (`same_file` and explicit-`--out` collision checks, plus `unique_output` suffixing `-2`, `-3` when `out` is omitted). |
| `schema_version` | integer `1` | Envelope schema version. Breaking field changes bump this to `2` (legacy fields may be retained at `1` until consumers migrate). |
| `diff_summary` | string | Concise operational summary of what the edit produced (operation/mode, target scale/background and that a new PNG was written with the input left untouched). Pixel-level visual verification is performed separately via `compare_images` / `measure_*` or the `return_image` base64 PNG block (`image_content` / `return_image: true`), never inferred blindly. |
| `confidence` | float `0.0..=1.0` **or** `null` | Model-reported confidence when a backend explicitly supplies one; otherwise `null`. Peekaboo never fabricates a confidence score for backends that do not return one. |
| `timing_ms` | integer **or** `null` | Wall-clock milliseconds measured by the host (`wall_ms` is also emitted when measured; `null` when a backend completes without timing instrumentation). |

The read-only planner (`plan` CLI / `plan_edits` MCP) writes **no** file and therefore returns `{path, instruction, explanation, ops, width, height, schema_version: 1}` instead of `output_path` / `diff_summary` — it is a plan producer, not an image writer. Every returned `ops` array passes full GUI parity validation (1–16 ops, bounded rects, `adjust` in −100..=100, mosaic block 2..=128, `redact` black/white, `EditStack` validation) before reaching the agent.

**Write safety and permissions (enforced in code, not convention):**

- CLI `retouch` / `upscale` / `bgremove` refuse to run without `--allow-writes` (`write_denied` structured error); `--out` is never an existing file unless the caller explicitly overrides via a fresh unique name (`unique_output` is default, existing explicit `--out` refused). Host `--scope` restricts `--out` destinations.
- MCP `retouch_image` / `upscale_image` / `remove_background` are declared `writes: true, destructive: false`, omitted from `tools/list` without `--allow-writes` or `--allow-tool`, and checked against `--scope` (`check_write_scope`). They never modify an input image.
- Planner (`plan` / `plan_edits`) is `writes: false` (read-only) and needs no write grant.

**Error mapping:** sidecar failures use stable codes: `pack_missing` (no binary found locally), `pack_quarantined` (quarantine file active — tool omitted from `tools/list`), `pack_error` (backend emitted an `error` event or exited non-zero without a result), `timeout` (deadline exceeded; child killed and reaped, crash recorded), `invalid_plan` (planner output failed GUI parity validation), `invalid_output` (missing/oversized/non-PNG output, >64 MiB retouch / >128 MiB side protocols), `invalid_argument` (host-side parameter validation failed before spawn). All crash-class failures feed the shared M4-06 quarantine counters.

## Consequences

- Peekaboo does not become a consumer retouching suite; it becomes a **verifiable local visual I/O and deterministic editing kernel with pluggable semantic AI**. Agent hosts can combine it with any local model backend without changing the core contract.
- Local open-source AI is not free of cost: ~6 GB VRAM to start, 8 GB for SDXL, 12 GB comfortable; 40 GB+ of models and dependencies; environment and version drift. Those costs are confined to optional sidecars and are never charged to the core footprint or binary-size gates.
- Reproducibility improves over cloud APIs: model, sampler, seed and parameters can be pinned, so the same `region` + op JSON produces the same result — matching the project's verification-provenance discipline.
- Visual verification of results still requires `AGENT-01` (MCP image content return); without it an agent can only check semantic edits programmatically via `compare_images` / `measure_diff`, not by seeing the result.

## Revisit triggers

1. A deterministic L1/L2 operation is measured over its latency or memory budget on the reference machines and cannot be bounded in core.
2. A pack's model licence or redistribution terms change such that its default distribution is no longer permitted.
3. The project explicitly decides to offer a user-opted-in cloud backend; that backend must still be an isolated sidecar behind `--allow-download` / explicit credential configuration and must never become a user-visible default or a hard dependency of core.
4. Consumers need cross-vendor semantic fields that the current envelope cannot express (e.g. multi-layer PSD/tiff outputs or calibrated confidence from models), requiring an envelope `schema_version: 2` migration with a documented compatibility window.
5. Crash-loop quarantine proves insufficient to contain a class of backend failures (e.g. GPU driver hangs surviving process kill, or weight-file corruption loops); quarantine scope and timeouts must then be revisited before adding heavier packs (`AGENT-16`).
