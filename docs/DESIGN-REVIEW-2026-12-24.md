# Design review — 2026-12-24

Review of architecture, performance, feature and product design at `main` (`09dfe6e`, after
`M3-06` landed as `5922758`; Windows baseline published the same day). `M3-06` (`formats` and
magic-number sniffing) was read for context but its implementation was not reviewed for
sign-off.

**Verdict:** the renderer, CLI contract and quota *policy* are solid, but the product is not yet a
working image viewer. The missing piece is ingest: there is no production path from an arbitrary
image file to tiles, so the GUI cannot display a normal photo. Several other gaps (EXIF
orientation, memory-cap enforcement, histogram policy, MCP/CLI parity) are concrete, verifiable
and cheap to fix relative to their user impact.

Findings are ordered by user impact. Each has the evidence in the tree, the consequence, and a
recommended change with a backlog id. The entries (`M1-18` … `M1-23`, `M2-14`, `M4-05`,
`INF-06`) are now recorded in `dev-loop/backlog.toml` (lint passes with 86 requirements); the
proposed blocks are kept at the end of this document for reference.

---

## P0 — correctness and core value

### 1. The GUI cannot open arbitrary images (no image → tile pipeline)

**Evidence**

- `crates/peekaboo-app/src/shell.rs:43-45`: the positional `PATH` only calls
  `state.set_selected_path(path)`; nothing decodes it.
- `crates/peekaboo-app/src/state.rs:187-231`: only `open_prepared(dir)` populates `info`,
  `viewport` and `image` (reads `manifest.json` + raw tiles + overview).
- `crates/peekaboo-app/src/state.rs:333-338` and `416-420`: previous/next thumbnail only moves the
  strip selection; it never opens the selected file in the canvas.
- `docs/DISTRIBUTION.md:107` states the limitation honestly: the canvas stays empty unless
  `--cache-dir` supplies a prepared tile directory.
- `docs/ARCHITECTURE.md:3`: "A decoder pipeline that turns arbitrary image files into tiles is not
  implemented yet."
- No Rust code writes a prepared tile directory; the only producers are test/bench scripts
  (`benches/gen_prepared.py`, spike `prep.rs`).
- Yet `ROADMAP.md:41,45` marks the viewer core and file association done, and Windows/macOS
  `associate.ps1`/Info.plist register the app as an opener.

**Consequence**

Double-clicking a photo or running `peekaboo view photo.jpg` opens a window with the sibling
thumbnails and an empty canvas. Switching images with `[` / `]` changes the highlighted
thumbnail but not the picture. This breaks the product's primary promise and hard rule 6
(GUI capability must have a CLI/JSON equivalent — here the CLI/GUI *view* capability exists in
name only).

**Recommendation**

Add a first-class ingest stage in `core` with two layers:

1. **Fast first frame.** Read the header (already available), decode a reduced-scale preview
   (reuse the JPEG reduced-IDCT path from `thumb`, add PNG/scaled equivalent), show it fitted
   immediately, then refine.
2. **Tile source on demand.** Decode the source in bounded row/MCU strips into a disk-backed
   prepared cache (raw tiles mmap'd read-only, manifest with source path + size + mtime + content
   hash, LRU eviction under the OS user cache dir, never touching the source). Small images may
   prepare in memory when they fit the decode budget; large images must stream. Cache must be
   invalidated when the source fingerprint changes.
3. **Async switching.** Selecting a thumbnail loads the new image through the same ingest path;
   stale work is cancelled by epoch (the pattern already used for histogram/strip). EXIF and
   histogram stay off the first-frame critical path.
4. **Surface.** `peekaboo-gui <file>` and OS file association work; add a CLI equivalent
   (`peekaboo prepare` for debugging/bench or keep internal and test via `view`). Document the
   cache location and how to disable/clear it.

**Proposed backlog:** `M1-18` (P0, area `app`/`core`). Verify with a generated portrait/landscape
JPEG fixture: opening a 50 MP JPEG shows a non-empty canvas, `]` switches to the next image, and
peak working set stays within profile + GPUI baseline. Also add a test that launching with a file
path results in `state.info.is_some()` and an opened image (not just a selected strip path).

---

### 2. Full-frame decode contradicts the memory model; `QuotaManager` is not wired in

**Evidence**

- `crates/peekaboo-core/src/decode.rs:193-204` (`decode_limited`) decodes the full image into a
  `DynamicImage`. Callers:
  - `analysis.rs:73-74` (`compare_images`, two full frames at once);
  - `analysis.rs:143` (`pick_color`);
  - `histogram.rs:149` (`histogram_file_with_stride`);
  - `ops.rs:29` (`convert_image`, used by MCP convert and CLI batch convert/resize).
- `DecodeLimits::default()` caps a single decode buffer at `decode_buffers_mb` = **24 MB**
  (`decode.rs:254-260` tests the 16/24/48 MB caps; `lib.rs` budget). A 50 MP photo (e.g.
  8688×5792 = 50,320,896 px) needs
  ≈ 144 MiB as RGB8 or ≈ 192 MiB as RGBA8, so **`pick-color`, `histogram`, `compare` and
  `convert` reject the project's own 50 MP fixture class** with `limit_error`. Only `thumb` avoids
  this, via JPEG reduced-scale decode.
- `QuotaManager` appears only in `quota.rs`, `lib.rs` exports and unit tests; no production module
  reserves allocations through it. Only `TileCache` and `ThumbnailCache` enforce their own local
  byte caps; the framebuffer, staging buffer, full-frame decode and thumbnail strip GPU textures
  are outside the profile total.
- `lib.rs:128` (`Budget.note`) claims "Every large allocation is reserved against its category
  cap and the profile total"; `docs/ARCHITECTURE.md:59` repeats this. Both are currently false.
- `docs/CLI.md:115` describes `pick-color` as going through the `TileCache` "not a full decode";
  the code does a full `decode_limited` before constructing the `RegionDecoder`. `ARCHITECTURE.md`
  hard rule 1 ("never decode an entire image") is therefore violated by four core entry points.
- CLI commands hardcode `DecodeLimits::default()`; there is no `--profile` on `histogram` /
  `pick-color` / `compare` / `batch`, so an agent cannot opt into `roomy` for one call.

**Consequence**

The memory story is policy + two caches today, not an enforced system. Agent-facing commands fail
on normal camera photos, while docs promise tile-bounded behavior. This is an architectural
inconsistency, not just a missing feature.

**Recommendation**

Pick one of two honest states and encode it in tests:

- **Preferred:** implement a streaming tile decoder (row/MCU bands → 512 px tiles) and route
  `compare`, `pick-color`, `histogram`, `convert`/`batch`, and GUI ingest through it. Wire
  `QuotaManager` into framebuffer, upload staging, tile cache, thumbnail cache and decode
  scratch; add a CLI `--profile` / `PEEKABOO_PROFILE`; return a structured error naming the
  profile when a caller truly exceeds it (e.g. full-frame output that cannot stream). Keep
  `DecodeLimits` as the untrusted-header safety net.
- **If streaming is deferred:** change the claims, not the numbers. Make `Budget.note` and
  `ARCHITECTURE.md` say "policy + per-cache caps; decode is capped per buffer", mark
  `QuotaManager` as reserved for future central enforcement, and document the 50 MP limitation
  of `pick-color`/`histogram`/`compare`/`convert` prominently in `CLI.md` and the skill.

**Proposed backlog:** `M1-19` (P0, area `core`). Acceptance includes a 50 MP JPEG row in the test
matrix for `pick-color` and `histogram` under the default profile, plus a `QuotaManager`
reservation assertion from at least framebuffer and tile cache code paths.

---

### 3. EXIF orientation is read but never applied

**Evidence**

- `crates/peekaboo-core/src/exif.rs:251` only maps tag `0x0112` to the display name `Orientation`.
- A workspace search for `orientation`/`apply_orientation` finds no pixel-transform use in
  `thumb.rs`, `decode.rs`, `prepared.rs`, `render.rs`, `ops.rs`, `strip.rs`, or `peekaboo-app`.
  The `image` crate decoders do not auto-apply EXIF orientation.

**Consequence**

A portrait phone photo stored with `Orientation = 6` (or 3/8) displays sideways in the viewer
and thumbnails, exports sideways from `thumb`/`convert`/`batch`, and `pick-color` coordinates
follow the raw sensor grid rather than what the user sees. This is the default for most iPhone
and Android camera JPEGs, so the first real photo many users open will look wrong.

**Recommendation**

Normalize orientation at the ingest/decode boundary and make it consistent across surfaces:

- Read `Orientation` header-only; apply the 8-case transform once when producing preview/tiles
  (rotate tile grid + pixels, or bake upright pixels in prepared tiles). Prefer reporting
  display dimensions in `info` and retaining raw dimensions only if needed in an additive field.
- `thumb` / `convert` / `batch` output upright pixels and either omit the orientation tag or keep
  it consistent (do not double-rotate); add tests for values 2–8 with asymmetric pixel patterns.
- `pick-color` and `histogram` operate on the display-oriented image.
- Viewer rotation (`R`) remains a separate view transform layered on top.

**Proposed backlog:** `M1-20` (P0, area `core`). Verify with synthetic JPEGs carrying EXIF
orientation 6/3/8: pixel at a corner and output dimensions must match the upright image.

---

## P1 — performance and product completeness

### 4. Histogram scans every tile eagerly and causes the 50 MP memory miss

**Evidence**

- `crates/peekaboo-app/src/shell.rs:367-400`: on opening any prepared image the shell spawns
  `histogram_tiles(&dir, grid, quota, 1)` — every tile, every pixel — automatically, concurrently
  with the first-frame tile loads.
- `histogram_from_tiles` (`histogram.rs:99-120`) releases each tile from the cache after
  accumulating, but on Windows/macOS mmap'd pages touched across all 204 tiles remain resident
  until the OS trims them (`histogram_tiles` is recorded as the +81 MB cause in
  `docs/BENCHMARKS.md`; macOS 50 MP `phys_footprint` 189.0 MB vs 108.0 MB idle; gate ≤ 160 MB).
- Windows shows a smaller +20.2 MB delta, but the full scan still adds I/O and CPU on the open
  path.

**Consequence**

Permanent benchmark miss, avoidable memory/I/O churn, and contention with first-frame tile
loading. The sidebar chart does not need an exact census of 50 million pixels.

**Recommendation**

- Only compute when the histogram sidebar is actually visible/expanded.
- Derive from tiles already decoded for the current viewport when possible; otherwise sample a
  bounded set of evenly spaced tiles with a pixel `stride` (e.g. ≤ 16 tiles × stride 4 ≈ <1% of
  pixels is more than enough for 256-bin display), expose `sampled_pixels` and an `approximate`
  flag in JSON, and keep the exact full-image report as an explicit CLI/MCP option.
- Add the 50 MP histogram case to the benchmark gate after the change; target returning macOS
  50 MP peak to within a few MB of the idle baseline.

**Proposed backlog:** `M1-21` (P1, area `core`/`app`/`bench`).

---

### 5. Every dirty frame allocates a full framebuffer copy and a new GPU texture

**Evidence**

- `crates/peekaboo-app/src/shell.rs:154-184`: `upload` copies only dirty rows RGBA→BGRA into
  `staging`, then does `self.staging.clone()`, builds a fresh `RenderImage`, replaces
  `self.image` and calls `window.drop_image(old)`.
- `docs/ARCHITECTURE.md:39` notes GPUI 0.2.2 `RenderImage` is immutable, so dirty-rect saves CPU
  conversion but not the allocation/copy/upload.
- For a 3024×1964 Retina canvas this is about 23.7 MB allocated, copied and uploaded per changed
  frame (and a fresh GPU texture created/destroyed), even when only a small rectangle changed.

**Consequence**

Pan/pinch at 60 fps churns tens of MB per frame through the allocator and driver; measured frame
time is fine at p95 3.5–4.1 ms, but allocator pressure, peak memory and visible jank on lower-end
Windows GPUs/4K displays are at risk. This is the main architectural ceiling on interactive
smoothness.

**Recommendation**

- Investigate a custom GPUI paint path with a mutable wgpu texture and partial `write_texture` of
  the dirty rect; if GPUI 0.2.2 lacks the hook, evaluate a minimal upstream patch or pin a newer
  GPUI only after re-running ADR 0001 gates.
- Short term: coalesce input events to one upload per frame, avoid the extra staging clone if the
  API permits moving the buffer, and add allocation/upload bytes per second to the GUI bench so
  regressions are visible.

**Proposed backlog:** `M1-22` (P1, area `app`/`bench`).

---

### 6. Startup order works against the window-visible target; targets are unachievable as written

**Evidence**

- `crates/peekaboo-app/src/shell.rs:36-45`: `state.open_prepared(dir)?` runs **before**
  `Application::new()`, so manifest parsing, mmap, `inspect` and `read_exif` delay window creation.
- README status 2026-12-24: macOS window visible 164.2 ms idle / 219.6 ms 50 MP (miss < 200 ms);
  Windows 284.5 ms idle / 253.2 ms 50 MP (miss < 200 / ≤ 230 ms); idle footprint 108 MB macOS /
  68 MB Windows vs the ≤ 40 MB target. 50 MP also starts the histogram task from finding 4.
- The ADR 0001 baseline-relative amendment covers Retina macOS; Windows and the fixed 40 MB idle
  target have no equivalent, so the benchmark permanently reports misses for framework cost.
- No `#![windows_subsystem = "windows"]` attribute exists in `crates/peekaboo-app/src/main.rs`, so
  on Windows a console window accompanies the GUI when launched from Explorer or a shortcut
  (and `peekaboo view` captures stderr through pipes, which still works with a GUI subsystem).

**Consequence**

Startup targets are missed partly by construction, and the published product promise ("≤ 40 MB
idle window") contradicts the confirmed GPUI baseline. On Windows the console flash makes the
file-association experience look unfinished.

**Recommendation**

- Create the window first, show an empty/loading state, then load image/EXIF/histogram on
  background executors; slow thumbnail-strip scan is already async. Benchmark both
  "window visible" and "first pixel visible" so the second number is the real UX metric.
- Amend targets explicitly: keep absolute ceilings, add a per-platform GPUI baseline floor and a
  baseline-relative app delta (the pattern already accepted for Retina). Update README's marketing
  claim to match the measured floor (e.g. "under 100 MB idle" with GPUI, or cite the delta).
- Add the Windows GUI subsystem attribute for release builds (keep debug builds console-attached
  for logs); verify `peekaboo view` still sees structured errors.

**Proposed backlog:** `M1-23` (P1, area `app`/`bench`), plus a docs update in `INF-06`.

---

### 7. Per-binary size gates, MCP/CLI parity and OCR availability

**Evidence**

- Windows release binaries: `peekaboo` 1.47 MB, `peekaboo-mcp` 1.14 MB, `peekaboo-gui` 4.58 MiB.
  The ≤ 4.0 MiB gate fails only on the GUI, which statically links GPUI. Release profile is
  already `lto = "fat"`, `codegen-units = 1`, `opt-level = "z"`, `panic = "abort"`, `strip = true`.
- MCP catalogue (`crates/peekaboo-mcp/src/tools.rs:40-158`) has 9 tools: `image_info`,
  `list_images`, `budget`, `compare_images`, `pick_color`, `ocr`, plus opt-in `thumbnail`,
  `convert`, `rename`. Missing from MCP: `exif`, `histogram`, `formats` (all read-only and
  already in core), and batch plans. `tools/list` emits no MCP annotations
  (`readOnlyHint`/`destructiveHint`).
- `ocr` is implemented only as a macOS Vision sidecar (`packs/ocr`); on Windows and Linux it
  fails with "pack not installed". The team's active Windows machine (Windows reference machine) cannot use OCR at
  all. There is no top-level `peekaboo ocr` command (only `peekaboo pack run ocr`).

**Consequence**

Agents on MCP cannot inspect EXIF/histogram/formats even though the CLI can, contradicting the
"agent-native, same contract" positioning. Windows users lose the only AI pack that exists. The
single 4.0 MiB gate is measuring framework weight, not app bloat.

**Recommendation**

- Split the size gate per artifact: CLI/MCP ≤ 4.0 MiB; GUI tracked against a recorded GPUI
  minimal-binary baseline (or a separate ≤ 5 MiB ceiling) so the miss reflects a real decision.
- Add MCP read-only tools `exif`, `histogram`, `formats`, and an opt-in `batch` write tool with
  the same plan validation as CLI; emit annotations; extend contract tests.
- Add a Windows OCR pack built on the offline WinRT `Windows.Media.Ocr` API (no model download,
  same `peekaboo-ocr <PATH>` → JSON contract), and a thin `peekaboo ocr` CLI alias.

**Proposed backlog:** `M2-14` (P1, area `mcp`) and `M4-05` (P1, area `packs`).

---

### 8. Format claims, file associations and colour are inconsistent

**Evidence**

- Only PNG and JPEG are compiled in (`image` features `png`, `jpeg`), yet the Windows association
  script registers `jpg/jpeg/png/gif/bmp/webp/tiff` (`docs/DISTRIBUTION.md:103`,
  `packaging/windows/associate.ps1`), and `validate.py` enforces those extensions.
- `docs/CLI.md:115` still claims `pick-color` is tile-bounded; `M3-06` (committed `5922758`) adds
  `formats` and `unsupported_format` sniffing, which is the right direction, and
  `docs/CODECS.md` now records the sidecar codec plan (`M3-07`).
- No ICC handling or EXIF orientation (finding 3); Display P3 iPhone photos render as if sRGB.
- RAW/HEIC/AVIF/JXL (`M3-05`) and ICC/HDR (`M3-04`) remain open; Linux GUI is a stub (`M1-17`)
  while Linux release artifacts exist.

**Consequence**

The OS promises formats the app cannot decode; wide-gamut phone photos look wrong; the most
common phone format (HEIC) and RAW are unviewable; Linux users get a stub GUI from a normal
release artifact.

**Recommendation**

- Make association lists derived from `format_capabilities()` so they only advertise decodable
  formats until packs land (or enable WebP/GIF/BMP/TIFF behind a decoder pack).
- For `M3-05`, implement in this order: OS-native HEIC/WIC/ImageIO decoder where available →
  embedded-preview fast path for RAW (view in milliseconds without full RAW decode) → sidecar
  codecs. For `M3-04`, start with an ICC→sRGB transform for display; HDR tone mapping later.
- Either schedule `M1-17` before Linux artifacts are advertised as a GUI, or mark the Linux GUI
  clearly as preview in `DISTRIBUTION.md` and release notes.

No new backlog id required beyond existing `M3-04`/`M3-05`/`M1-17`; add acceptance detail and
reprioritise.

---

## P2 — docs and loop hygiene

### 9. Documentation drift is now its own defect class

**Evidence**

- `docs/ARCHITECTURE.md:3` still says the app "ships the macOS GPUI shell", quotes window visible
  140.2 ms (superseded by 164/219 ms macOS and 284/253 ms Windows), and says "Every number below
  is a design target until measured"; line 27 still labels the shell `(macOS)`; line 14 claims
  "std threads + bounded channels" in the stack while production core has no threads (only
  `watch.rs` and `packs::supervisor` do).
- `docs/AGENT-NATIVE.md:18-20` lists GUI as "macOS shell"; lines 64-68 say "All three CLI
  subcommands (`info`, `thumb`, `budget`)" — there are more than four times that many now.
- `README.md:24` says "an MCP server next" while nine MCP tools are implemented; line 21 still
  promises ≤ 40 MB idle without the GPUI caveat (caveat only in the status block).
- `ROADMAP.md` M1 items are all checked except Linux while the core viewer cannot open a photo;
  `docs/DISTRIBUTION.md:107` is the only place that says so plainly.
- Several old `dev-loop/backlog.toml` verify commands use `test -f`, which fails under Windows
  `cmd`; new entries should use cross-platform `python`/`cargo` commands.

**Consequence**

Agents and humans reading architecture/agent-native docs get a different product than the code
implements; benchmarks repeat numbers in multiple files and go stale together.

**Recommendation**

- Make `docs/BENCHMARKS.md` the single home for measured numbers; have `ARCHITECTURE.md` and
  `README.md` link to it with only a dated one-line summary, or generate the status block.
- Run one truth pass across `ARCHITECTURE.md`, `AGENT-NATIVE.md`, `CLI.md`, `README.md`,
  `ROADMAP.md`, `DISTRIBUTION.md` after `M3-06`/`M3-07` land; include a checklist in the PR
  template.
- Add a "Known limitations" section in README leading with "GUI currently supports prepared tile
  directories only" until `M1-18` lands, rather than leaving it buried in `DISTRIBUTION.md`.

**Proposed backlog:** `INF-06` (P1, area `docs`).

---

## Backlog entries added 2026-12-24

Ids below avoid collisions with existing items including `M2-13` and `M3-06`/`M3-07`.
Verification commands deliberately avoid Unix-only `test -f`. These blocks are now appended to
`dev-loop/backlog.toml`; keep them in sync here if acceptance criteria change.

```toml
[[requirement]]
id = "M1-18"
title = "Open arbitrary image files in the GUI through a bounded image-to-tile ingest pipeline"
milestone = "M1"
area = "app"
priority = "P0"
status = "open"
depends_on = ["M1-19"]
source = "docs/DESIGN-REVIEW-2026-12-24.md §1; docs/DISTRIBUTION.md:107; docs/ARCHITECTURE.md:3"
acceptance = [
  "peekaboo-gui <image> and OS file association show the image in the canvas without --cache-dir",
  "Previous/next loads the selected file into the canvas asynchronously and cancels stale work",
  "Large images are prepared via a bounded streaming decode into a cache keyed by source fingerprint; the source file is never modified",
  "First frame uses a reduced preview; EXIF and histogram do not block it",
]
verify = ["cargo test -p peekaboo-core -p peekaboo-app", "python dev-loop/audit.py"]

[[requirement]]
id = "M1-19"
title = "Streaming tile decode for agent commands and real QuotaManager enforcement"
milestone = "M1"
area = "core"
priority = "P0"
status = "open"
source = "docs/DESIGN-REVIEW-2026-12-24.md §2; docs/ARCHITECTURE.md hard rule 1"
acceptance = [
  "pick-color, histogram, compare and convert/batch handle a 50 MP PNG/JPEG under the default profile without a full-frame allocation",
  "QuotaManager reserves framebuffer, staging, tile cache, thumbnail cache and decode scratch; tests assert the reservations",
  "CLI accepts --profile or PEEKABOO_PROFILE for pixel commands and errors name the profile used",
  "Budget.note and ARCHITECTURE memory text match the implementation",
]
verify = ["cargo test -p peekaboo-core -p peekaboo-cli"]

[[requirement]]
id = "M1-20"
title = "Normalise EXIF orientation across viewer, thumbnails and write paths"
milestone = "M1"
area = "core"
priority = "P0"
status = "open"
source = "docs/DESIGN-REVIEW-2026-12-24.md §3; crates/peekaboo-core/src/exif.rs:251"
acceptance = [
  "Juxtaposed test JPEGs with Orientation 2-8 render and count dimensions upright in viewer/prepared tiles, thumb, convert and batch",
  "pick-color coordinates and histogram operate on the display-oriented image",
  "Write paths do not double-rotate (orientation tag cleared or kept consistent)",
]
verify = ["cargo test -p peekaboo-core -p peekaboo-app"]

[[requirement]]
id = "M1-21"
title = "Bound histogram cost: lazy sampling instead of scanning every tile on open"
milestone = "M1"
area = "app"
priority = "P1"
status = "open"
source = "docs/DESIGN-REVIEW-2026-12-24.md §4; docs/BENCHMARKS.md 50 MP +81 MB"
acceptance = [
  "Histogram is not computed until the sidebar needs it",
  "GUI histogram samples a bounded subset of tiles/pixels and reports sampled_pixels plus an approximate flag",
  "Exact full histogram remains available via CLI/MCP",
  "50 MP peak footprint returns within a few MB of idle on macOS; Windows delta measured and recorded",
]
verify = ["cargo test -p peekaboo-core -p peekaboo-app"]

[[requirement]]
id = "M1-22"
title = "Reduce GPU upload churn: partial texture update or frame coalescing"
milestone = "M1"
area = "app"
priority = "P1"
status = "open"
source = "docs/DESIGN-REVIEW-2026-12-24.md §5; crates/peekaboo-app/src/shell.rs:154-184"
acceptance = [
  "Bench records allocation bytes and uploaded bytes per panning second",
  "A dirty frame does not allocate/copy a full framebuffer when the API allows incremental update; otherwise frame coalescing reduces uploads and is documented",
  "Panning p95 remains within the ADR gate on macOS and Windows",
]
verify = ["cargo test -p peekaboo-app", "python benches/check_ceilings.py --self-test"]

[[requirement]]
id = "M1-23"
title = "Create the window first, load image/EXIF/histogram asynchronously; amend per-platform targets"
milestone = "M1"
area = "bench"
priority = "P1"
status = "open"
source = "docs/DESIGN-REVIEW-2026-12-24.md §6; README status 2026-12-24"
acceptance = [
  "Prepared image, EXIF and histogram work starts only after the window exists",
  "Bench reports window-visible and first-pixel-visible times on macOS and Windows",
  "Idle and 50 MP targets are recorded as absolute ceiling plus framework-baseline delta for every platform; README claim matches",
  "Release Windows binary uses the GUI subsystem (no console window) and CLI view still receives structured errors",
]
verify = ["cargo test -p peekaboo-app", "python benches/check_ceilings.py --self-test"]

[[requirement]]
id = "M2-14"
title = "MCP parity: exif, histogram, formats read tools, opt-in batch, tool annotations"
milestone = "M2"
area = "mcp"
priority = "P1"
status = "open"
source = "docs/DESIGN-REVIEW-2026-12-24.md §7; docs/AGENT-NATIVE.md"
acceptance = [
  "tools/list exposes exif, histogram and formats as read-only tools and batch as an opt-in write tool",
  "Every tool carries readOnlyHint/destructiveHint annotations and contract tests cover success and structured errors",
  "Write tools remain disabled without --allow-writes",
]
verify = ["cargo test -p peekaboo-mcp", "cargo test -p peekaboo-cli"]

[[requirement]]
id = "M4-05"
title = "Windows OCR sidecar using offline Windows.Media.Ocr (no model download)"
milestone = "M4"
area = "dist"
priority = "P1"
status = "open"
source = "docs/DESIGN-REVIEW-2026-12-24.md §7; packs/ocr is macOS-only"
acceptance = [
  "packs/ocr-windows implements the peekaboo-ocr <PATH> -> JSON contract on Windows without network or model downloads",
  "peekaboo pack run ocr and MCP ocr succeed on Windows when the pack is installed and fail clearly when not",
  "Documentation lists per-platform OCR availability and a thin peekaboo ocr alias exists",
]
verify = ["cargo test -p peekaboo-packs -p peekaboo-mcp"]

[[requirement]]
id = "INF-06"
title = "Documentation truth pass and known-limitations section"
milestone = "INF"
area = "docs"
priority = "P1"
status = "open"
source = "docs/DESIGN-REVIEW-2026-12-24.md §9"
acceptance = [
  "ARCHITECTURE, AGENT-NATIVE, CLI, README, ROADMAP and DISTRIBUTION match tested behaviour after M3-06",
  "Measured numbers live only in BENCHMARKS.md with links from other docs",
  "README has a Known limitations section leading with GUI ingest status until M1-18 lands",
  "New backlog verify commands are cross-platform (no Unix-only test -f)",
]
verify = ["python dev-loop/audit.py", "python dev-loop/dev_loop.py lint"]
```

---

## Suggested execution order

1. `M1-20` EXIF orientation — small, fixes visibly wrong output on most phone photos.
2. `M1-18` + `M1-19` ingest and streaming decode — the product cannot be called a viewer until
   these land; land orientation inside the same decode boundary if possible.
3. `M1-21` histogram sampling — recovers the macOS memory gate in a small diff.
4. `M1-23` startup order + target amendment, then `M1-22` upload path.
5. `M2-14` MCP parity and `M4-05` Windows OCR — agent value on the team's Windows machines.
6. `INF-06` docs truth pass once `M3-06` is committed; re-run `docs/BENCHMARKS.md` on both
   platforms and refresh the status block.