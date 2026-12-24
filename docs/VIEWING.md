# Viewing excellence

> Status: **draft, 2026-12-24.** This document states what "being excellent at viewing images" means for Peekaboo, for both consumers of the same asset: a human at the window and an agent through JSON. It does not change any hard rule; it adds a spec, a parity matrix, a draft contract and six backlog requirements (`VIEW-01` … `VIEW-06` in [`dev-loop/backlog.toml`](../dev-loop/backlog.toml)).

中文摘要：Peekaboo 要把"看图"这件事做到极致——**看得快、看得清、看得准、看得全、看得省**。人和 AI 是同一份资产、同一套能力的两种消费者：GUI 有什么，CLI/MCP 就必须有等价的 JSON；人在图上框选、滚动的"视图状态"，agent 也能读写。专业能力渐进式披露，core 保持小、离线、无守护进程。

## 1. Why this document exists

The README already promises a tiny, fast, agent-native viewer. That promise says nothing about what *viewing* itself should feel like once the file is open. Today the shell can fit, zoom, rotate, show a thumbnail strip, EXIF rows and a histogram — and nothing else: no magnifier, no minimap, no channel view, no A/B comparison, no measurement, no colour management, no region-scoped reads for agents.

Meanwhile multimodal models can look at an image and describe it. That is a different job. A model sees a downsampled, probabilistic view of an image; Peekaboo can hand it — or a human — the exact pixels, exact coordinates, exact differences, at bounded memory and without leaving the machine. The stronger models get, the more valuable a deterministic, cheap, precise image I/O layer becomes. This document is about making that layer excellent rather than merely present.

## 2. The five dimensions

| Dimension | For a human (GUI) | For an agent (CLI / MCP) | Today | Main gaps |
| --- | --- | --- | --- | --- |
| **Fast** | window visible fast, first frame before metadata, directional prefetch, strip that scrolls without stalls | header-only triage (`info` ≈ 3 MB / 6 ms) before any pixel is decoded | partly: lazy first frame, dirty-rect repaint, virtualised strip | window-before-load (M1-23), background prefetch (M1-30) |
| **Clear** | true 1:1, magnifier with pixel grid, correct HiDPI mapping, ICC / HDR | ROI handed over at native resolution, no silent downscaling | no: PNG/JPEG only, no colour management | M3-04 (ICC/HDR), M3-05 (HEIC/AVIF/JXL/RAW), `VIEW-02` |
| **Exact** | colour picker, ruler, channel view, histogram, A/B and slider comparison | the same numbers as assertable JSON with `schema_version` | partly: `pick-color`, `histogram`, `compare`, `exif` exist on the CLI; GUI has histogram and EXIF rows only | `VIEW-02`, `VIEW-03`, `VIEW-06` |
| **Complete** | every common format, huge / panoramic / tall images, folder-level browsing | directory listing, region reads, batch operations | partly: folder strip exists; the GUI cannot open an arbitrary file yet | **M1-18 (P0)**, M3-05 |
| **Frugal** | hard memory quota, small binary, low CPU, no background process | fewer tokens (ROI / stride / size budgets), nothing leaves the machine | partly: quota profiles exist; agent pixel commands are not yet streaming | M1-19 (P0), M1-21, M1-22, M1-33 |

Two rules cut across all five:

- **Parity (hard rule 6).** Every capability the GUI gains must have a CLI/JSON equivalent. A viewing feature that only exists in the window is a bug in the contract.
- **Progressive disclosure.** The default window stays a clean viewer with a handful of controls. Professional tools (measurement, channels, ICC, batch, AI packs) are revealed on demand, never pushed in front of the first frame.

## 3. Capability matrix (2026-12-24)

| Capability | GUI | CLI | MCP |
| --- | --- | --- | --- |
| Header metadata | sidebar rows | `info`, `formats` | `image_info` |
| Folder listing | thumbnail strip | `list` | `list_images` |
| Open an arbitrary image file | **no** (prepared tiles only, `--cache-dir`) | `view` launches the GUI | — |
| Zoom / pan / rotate / fit / 1:1 | yes | — (view state, see §4) | — |
| EXIF | up to 12 rows | `exif` | not exposed (M2-14) |
| Histogram | sidebar, 4 × 32 buckets | `histogram` | not exposed (M2-14) |
| Pick a pixel | no | `pick-color --at X,Y` | `pick_color` |
| Compare two images | no | `compare` | `compare_images` |
| Region / ROI reads | no | no | no |
| OCR | no | `pack run ocr` | `ocr` (sidecar) |
| Batch convert / rename / resize | no | `batch` | opt-in `convert`, `rename` |
| Magnifier, pixel grid, minimap, channels | no | no | no |
| A/B or slider comparison | no | `compare` (numbers only) | `compare_images` (numbers only) |
| Ruler, palette, region statistics | no | no | no |
| Colour management (ICC / HDR) | no | no | no |

The single most important cell is the empty one: **"Open an arbitrary image file"**. Until M1-18 lands, everything below is design work waiting for a canvas that can show a real photo.

## 4. Human–agent co-viewing: a shared view-state contract (draft)

The most valuable idea in this document is not a feature, it is a shape: **the view state is one JSON object that both the human and the agent read and write.** "Zoom into that button" and "I scrolled there myself" become the same operation on the same data.

### 4.1 Draft object

```json
{
  "schema_version": 1,
  "path": "E:/photos/DSC_0001.jpg",
  "image": { "width": 8640, "height": 5760, "orientation": 1 },
  "viewport": { "center_x": 4320.0, "center_y": 2880.0, "scale": 2.0, "rotation_deg": 0 },
  "selection": { "x": 4120, "y": 2790, "w": 800, "h": 600 },
  "display": { "canvas_px": [1512, 982], "device_pixel_ratio": 2.0 }
}
```

### 4.2 Rules

- **Coordinates are source-image pixels after EXIF orientation normalisation** (M1-20), origin top-left, x to the right, y down. No screen or window coordinates ever appear in this object.
- `selection` is `x, y, w, h` with integers and `w, h ≥ 1`; `null` when nothing is selected. An out-of-bounds selection is a structured `invalid_argument` error, never a silent clamp.
- `viewport.center_x / center_y` are floats clamped to the image bounds. `scale` is **device pixels per source pixel**, so 1:1 on a 2× display is `2.0`; `fit` is not a magic scale but the absence of a custom one (`"fit": true` may be added as an additive field).
- `rotation_deg` is restricted to `0 | 90 | 180 | 270`.
- Every object carries `schema_version`; field names are stable and changes are additive within a minor version, like the rest of the JSON contract.
- **Reading is free; changing the view is opt-in.** `get_view_state` is read-only. `set_view_state` / `set_selection` change UI state only — they never write to the image file — but they still require an explicit flag (working name `--allow-ui-control`), in the same spirit as `--allow-writes`.
- **Determinism.** The same state object must produce the same rendered frame, so a view state can be used as a test fixture and as a regression anchor.

### 4.3 Transport (decision required in `VIEW-05`)

An agent needs a channel to a *running* window. Candidates:

| Option | Pros | Cons |
| --- | --- | --- |
| **A. stdio control channel** on `peekaboo view --control stdio` (newline-delimited JSON in/out while the GUI runs in the foreground) | matches the existing CLI/MCP patterns, no listener, no daemon, easy to test headlessly | one agent per window |
| B. File-based channel (GUI writes `view-state.json`, polls a command inbox) | trivial for scripts and editors | polling, stale state, cache-dir hygiene |
| C. MCP tool that attaches to a running GUI | nicest for agents | needs discovery of the session; risks growing a background service |

Recommendation: **A**, with B as a later convenience. It keeps "no daemon, no network, no background process" intact.

### 4.4 What this buys

- The human drags a selection; the agent reads exact source-pixel coordinates instead of guessing from a screenshot.
- The agent says "look here"; the window actually scrolls there and highlights it.
- The same `pick-color`, `histogram`, `compare` and ROI reads work on the selection, whether a person or an agent made it.
- Screenshot-driven test pipelines (for example mobile UI automation) can assert on pixels and coordinates instead of asking a model to eyeball a full-screen capture.

## 5. Requirements registered from this document

| ID | Title | Area | Priority | Depends on |
| --- | --- | --- | --- | --- |
| `VIEW-01` | Viewing excellence spec: dimensions, parity matrix, view-state contract draft | docs | P1 | — |
| `VIEW-02` | Inspection toolkit: magnifier with pixel grid, minimap, channel view | app | P1 | M1-18 |
| `VIEW-03` | A/B comparison: side-by-side and split slider | app | P1 | M1-18 |
| `VIEW-04` | Region (ROI) parameter across read commands and MCP tools | cli | P1 | M1-19 |
| `VIEW-05` | Shared view state between human and agent (transport decision + get/set) | mcp | P1 | M1-18, VIEW-01 |
| `VIEW-06` | Measurement and sampling: ruler, palette, region statistics, diff export | core | P2 | M1-19 |

Deliberately **not** registered here, to avoid duplicating existing work: the image-to-tile ingest pipeline (M1-18), streaming agent reads (M1-19), EXIF orientation (M1-20), lazy histogram (M1-21), GPU upload churn (M1-22), window-before-load (M1-23), MCP parity for existing commands (M2-14), ICC/HDR (M3-04), extra codecs (M3-05), AI packs (M4-02 / M4-03).

## 6. Guardrails

Excellence is not feature count. Every requirement above must stay inside the existing hard rules and gates:

- **Hard rules** from [ARCHITECTURE.md](ARCHITECTURE.md): never decode a whole image for display; scope and drop buffers through the quota manager; no runtime / GC / WebView / JS / model weights in the core; `core` depends on no UI or windowing crate; new dependencies are justified with binary-size and memory impact; GUI capabilities get a CLI/JSON equivalent; AI stays an opt-in sidecar; agent writes stay opt-in.
- **Gates** from [BENCHMARKS.md](BENCHMARKS.md): `peekaboo-gui` ≤ 4.0 MiB, window-visible and footprint ceilings, pan p95 ≤ 16 ms. A viewing feature that breaks a gate is not done; record the miss, do not move the gate.
- **Progressive disclosure** (§2): professional tools are opt-in surfaces, not default chrome.
- **No network, no telemetry, no daemon** — including for the co-viewing channel (§4.3).

## 7. Non-goals

- Not a photo editor: no destructive retouching, no layer model, no catalogue database that owns the user's files.
- Not a semantic describer: describing, captioning or chatting about an image belongs to models, which call Peekaboo for exact pixels and coordinates.
- Not a background service, a cloud product or a plugin marketplace.

## 8. Deferred ideas (not committed)

Terminal viewing (Sixel / Kitty / iTerm / block-character previews for SSH and container sessions), similarity clustering and duplicate detection, EXIF timeline and location browsing, annotation and redaction export, OCR as a selectable text layer. Each is a good idea that belongs in a later spec; none is registered as a requirement yet.
