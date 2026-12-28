# Design tokens

> Status: **implemented and confirmed for the GPUI shell (M1-10, INF-05, 2026-12-24).** Base values were extracted from the four Ardot artboards (`https://ardot.tencent.com/file/760889738276329`, 2026-12-23); state, focus, opacity and motion tokens that were not in the draft have now been confirmed against WCAG contrast ratios, CoreText font metrics of the mapped OS fonts on macOS (`PingFang SC`, `SF Mono`) and GPUI 0.2.2 interactive styles. `design/tokens.json` and this document agree; the JSON remains the machine-readable source of truth.
>
> Machine-readable copy: [design/tokens.json](../design/tokens.json). This document is the human explanation; if the two disagree, the JSON wins and the table is a bug.

## How to use

1. **One source of truth.** `design/tokens.json` is machine-readable; `crates/peekaboo-app/src/theme.rs` is generated from it by `python3 design/gen_theme.py` (the few derived shell-layout offsets live in `shellLayout` in the same JSON). Widget code never writes a hex value, a px size or a font name inline. `python3 design/gen_theme.py --check` runs in CI and fails on drift, inline widget colours/fonts, or `core` referencing `theme`.
2. **Flat by construction.** The design uses **no shadows and no gradients**. Depth is a ladder of surface fills; borders are hairlines, never decoration.
3. **Draft vs confirmed extensions.** Values from the Ardot draft are listed in the base tables; state/focus/motion extensions that were not in the draft are confirmed in [State, focus and motion](#state-focus-and-motion) (INF-05) and no longer live under a separate `proposed` key.
4. **Tokens are UI-shell only.** `core` (decoding, tile cache, framebuffer) must not import this module.

## Color

### Surfaces (depth ladder, darkest to lightest)

| Token | Hex | Role | Seen in |
| --- | --- | --- | --- |
| `bg-canvas` | `#050506` | Backdrop behind the image; the darkest layer | Viewer canvas, empty-state body |
| `bg-app` | `#070708` | Window body; also foreground on accent fills | Window, settings content |
| `bg-panel` | `#0B0B0D` | Chrome surfaces: title bar, sidebars, thumbnail strip, cards at rest, drop zone, recent rows, settings nav | All four artboards |
| `bg-control` | `#101013` | Inputs, chips, keycaps, icon containers, zoom stepper, message/tool cards, thumbnails | All four artboards |
| `bg-control-active` | `#1A1A1F` | Pressed / active icon button, selected nav item, user message bubble | Viewer toolbar, AI panel, settings |
| `bg-track` | `#27272A` | Progress track, switch track in the off state | Info sidebar, settings |

### Borders and dividers

| Token | Value | Role | Seen in |
| --- | --- | --- | --- |
| `border-subtle` | `1px #1A1A1F` | Hairline outline for panels, cards, inputs, chips, keycaps; 1px dividers | Sidebars, cards, settings |
| `border-strong` | `1px #27272A` | Outer window edge, drop zone, text input, zoom-control divider | Window, empty state, AI input |
| `border-selected` | `2px #F5F5F7` | Selected thumbnail; active budget card uses the same color at 1.5px | Thumbnail strip, settings |

### Text and icons

| Token | Hex | Role | Contrast on `bg-panel` |
| --- | --- | --- | --- |
| `text-primary` | `#F5F5F7` | Body text, values, icons at rest, selected labels | 18.1 : 1 |
| `text-secondary` | `#A1A1AA` | Row labels, unselected icons, supporting copy | 7.7 : 1 |
| `text-tertiary` | `#6E6E77` | Eyebrow section labels, footnotes, timestamps, counters, separators | **3.9 : 1 — see Accessibility** |

### Accent and status

| Token | Hex | Role | Seen in |
| --- | --- | --- | --- |
| `accent` | `#F5F5F7` | Primary button fill, switch on, progress fill, selected outline, send button | Empty state, settings, AI panel |
| `on-accent` | `#070708` | Text and glyphs on any `accent` fill | Primary button, send button, switch thumb |
| `status-ok` | `#22C55E` | Ready / running status dot (6px) | Sidebar footer, AI header, empty-state footer |

macOS window controls `#FF5F57` / `#FEBC2E` / `#28C840` appear in the draft's title bar but are **platform chrome**, not tokens: draw the native controls on macOS and the native title bar on Windows/Linux.

No `status-warn`, `status-danger` or error color exists in the draft; see Gaps.

## Typography

### Families

| Token | Family | Weights | Fallback stack |
| --- | --- | --- | --- |
| `font-ui` | Noto Sans SC | 400 Regular, 500 Medium | `"PingFang SC", "Microsoft YaHei UI", "Noto Sans CJK SC", system-ui, sans-serif` |
| `font-mono` | Geist Mono | 400 Regular, 500 Medium | `ui-monospace, "SF Mono", "Cascadia Mono", "JetBrains Mono", monospace` |

Bundling warning: see [Fonts and binary size](#fonts-and-binary-size) before adding either font to the binary.

### Scale

| Token | Family | Size | Line height | Weight | Color | Use |
| --- | --- | --- | --- | --- | --- | --- |
| `type-metric` | mono | 20 | 28 | 500 | primary | Budget figures in setting cards (`96 MB`, `140 MB`) |
| `type-title` | ui | 16 | 24 | 500 | primary | Empty-state headline (`拖入图片开始查看`) |
| `type-heading` | ui | 14 | 20 | 500 | primary | Panel and dialog titles (`AI 助手`), settings section headers |
| `type-body` | ui | 13 | 20 | 400 | primary / secondary | Row labels, inputs, chat text, buttons; **500** for emphasis (file name, button labels, card titles) |
| `type-body-mono` | mono | 13 | 20 | 400 / 500 | primary | Values in info and EXIF rows, current memory usage |
| `type-caption` | ui | 12 | 18 | 400 | secondary | Hints, status labels, disclaimers; **500** for eyebrows (`图像信息`, `EXIF`, `内存预算`) in tertiary |
| `type-caption-mono` | mono | 12 | 18 | 400 / 500 | secondary / tertiary | Canvas info chip, zoom percentage, recent-file metadata, thumbnail counter |
| `type-micro` | mono / ui | 11 | 16 | 400 | secondary / tertiary | Keycap legends, tool-result footnotes, AI disclaimers |

Line heights **16, 18 and 20** come from the draft; **20 (`type-heading`), 24 (`type-title`) and 28 (`type-metric`)** were confirmed in INF-05 against CoreText vertical metrics of the OS fonts used by `theme.rs`. Measured `ascent + descent + leading` on macOS: `PingFang SC` 11px = 15.40px, 12px = 16.80px, 13px = 18.20px, 14px = **19.60px** (leaves 0.40px inside 20px line height — fits, with tight leading), 16px = 22.40px; `SF Mono` 20px = 20.00px. Every line height is also ≥ 1.4× font size and guarded by a unit test in `crates/peekaboo-app/src/main.rs`.

## Spacing

4px base, with 6 and 10 as half-step values that already appear repeatedly in the draft. Values are logical pixels.

| Token | Value | Typical use |
| --- | --- | --- |
| `space-0_5` | 2 | Zoom stepper inner gap, settings nav gap |
| `space-1` | 4 | Toolbar icon gap, tight inner gap of budget cards |
| `space-1_5` | 6 | Chips gap, result-header gap, status badge gap |
| `space-2` | 8 | Section-internal gap: rows in a section, chip rows, footer gaps |
| `space-2_5` | 10 | Thumbnail gap, chip horizontal padding, bubble / recent-row padding, input padding |
| `space-3` | 12 | Panel gap, card padding, thumbnail-strip padding, column gap |
| `space-3_5` | 14 | AI panel vertical gap |
| `space-4` | 16 | Panel padding, canvas overlay inset, primary-button horizontal padding |
| `space-5` | 20 | Settings content padding and gap, sidebar section gap |
| `space-6` | 24 | Drop-zone padding |
| `space-7` | 28 | Empty-state stack gap |
| `space-10` | 40 | Canvas padding around the image, empty-state body padding |
| *(not a UI token)* | 120 | Artboard gutter in the Ardot file only |

## Radius

| Token | Value | Applied to |
| --- | --- | --- |
| `radius-xs` | 2 | Progress track and fill |
| `radius-sm` | 4 | Thumbnails, keycaps, photo frame |
| `radius-md` | 6 | Icon buttons, chips, nav items, canvas info chip, status badges |
| `radius-lg` | 8 | Primary button, zoom stepper, recent rows, settings cards, drop-zone button |
| `radius-xl` | 10 | Message bubbles, tool cards, text input, switch track |
| `radius-2xl` | 12 | Window, settings dialog, drop zone |
| `radius-full` | 999 | Send button (26px → 13), status dots, switch thumb |

## Sizes

### Window and layout

| Token | Value | Notes |
| --- | --- | --- |
| `window-default` | 1440 × 900 | Draft size, not a minimum |
| `titlebar-height` | 44 | Title bar, also reused by the settings dialog |
| `sidebar-info-width` | 300 | Info sidebar, fixed |
| `sidebar-ai-width` | 360 | AI sidebar, fixed |
| `settings-size` | 760 × 520 | Preferences dialog |
| `settings-nav-width` | 180 | Preferences navigation column |
| `thumbnail-strip-height` | 96 | Bottom strip, spans the **full window width** beneath the canvas and the sidebar (main row is `canvas + sidebar`, the strip is a sibling below it) |
| `canvas-padding` | 40 | Space between viewport edge and the image |
| `canvas-overlay-inset` | 16 | Bottom-right zoom pill, top-right preview badge and transient hint / error overlays |

The draft's main window is `title bar` → `main (canvas + sidebar)` → full-width `thumbnail strip`. The viewer's sidebar is 300 wide; switching to the AI panel swaps it for a 360-wide panel on the same right edge (canvas narrows by 60px).

### Controls

| Token | Value | Applied to |
| --- | --- | --- |
| `control-xs` | 20 | Keycap height, switch height (36 × 20, knob 16, 2px inset) |
| `control-sm` | 24 | Zoom stepper − / + hit areas (24 × 24) |
| `control-md` | 26 | Chips, send button (26 × 26 circle) |
| `control-lg` | 28 | Toolbar icon buttons (28 × 28), zoom stepper height |
| `control-xl` | 32 | Primary buttons, settings nav items |
| `icon-sm` | 16 | Toolbar and inline icons |
| `icon-lg` | 40 | Empty-state illustration |
| `status-dot` | 6 | Status dot, `radius-full` |
| `progress-height` | 4 | Track and fill; the draft draws the fill at 76px on a full-width track (268px = 300 sidebar − 2 × 16 padding). Illustrative only: 76 / 268 ≈ 28%, while the sample copy says 38.2 of 140 MB |
| `divider` | 1 | Horizontal or vertical hairline |
| `thumbnail-size` | 72 × 72 | Thumbnail strip items, radius 4, selected outline 2px `accent` |
| `recent-thumbnail` | 36 × 36 | Recent-file rows (row height 36, radius 8, padding 10, gap 12) |

### Per-component notes

| Component | Spec in the draft |
| --- | --- |
| Icon button | 28 × 28, radius 6; rest: transparent fill, 16px icon in `text-secondary`; active: `bg-control-active` fill, icon `text-primary` |
| Zoom stepper | Height 28, radius 8, `bg-control`, 1px `border-subtle`, horizontal padding 4 / 10; 12px mono 500 value, 44px wide, centered; `适应` label 12px ui in `text-secondary` |
| Canvas info chip | Height 26, radius 6, `bg-panel`, 1px `border-subtle`, padding 10, gap 8; 12px mono `text-secondary`; 3px dot `#6E6E77` between fields |
| Canvas hint | 12px ui `text-tertiary`, no background, 16px from left and bottom edges |
| Info sidebar | 300 wide, `bg-panel`, 1px `border-subtle`, padding 16, section gap 20, row gap 8; label 13px ui `text-secondary`, value 13px mono `text-primary` |
| AI sidebar | 360 wide, `bg-panel`, padding 16, gap 14; header 14px ui 500; user bubble radius 10, padding 10, `bg-control-active`; tool cards radius 10, padding 12, `bg-control`, 1px `border-subtle`, gap 8; suggestion chips 26 high, padding 10, radius 6, `bg-control`, 1px `border-subtle`; input radius 10, padding 10, `bg-control`, 1px `border-strong` |
| Primary button | Height 32, horizontal padding 16, radius 8, `accent` fill, 13px ui 500 `on-accent` |
| Settings card | Radius 8, padding 12, `bg-panel`, 1px `border-subtle`, inner gap 4; active card: 1.5px `accent` outline; metric 20px mono 500 |
| Drop zone | 560 × 300, radius 12, `bg-panel`, 1px `border-strong`, padding 24, gap 12, contents centered; 40px icon, 16px title, 13px `text-secondary` subtitle |
| Keycap | Height 20, horizontal padding 6, radius 4, `bg-control`, 1px `border-subtle`, 11px mono `text-secondary` |

## State, focus and motion

Confirmed in **INF-05** (no longer `proposed`). These live in `color`, `border`, `opacity` and `motion` in `design/tokens.json` and are generated into `theme.rs` by `design/gen_theme.py`.

| Token | Confirmed value | `theme.rs` / verification |
| --- | --- | --- |
| `state-hover` | `#1A1A1F` (same hex as `bg-control-active`) | `STATE_HOVER`; used by shell button `.hover(...)`; preserves fill-step ladder (`#101013` → `#1A1A1F`) |
| `state-pressed` | `#27272A` | `STATE_PRESSED`; used by shell button `.active(...)`; on this darker pressed surface text uses `text-secondary` (**5.81 : 1**), never `text-tertiary-accessible` (4.08 : 1) |
| `disabled-opacity` | `0.4` | `DISABLED_OPACITY`; disabled foreground is `text-secondary` at 40% opacity (~2.16 : 1 on `bg-control`, inactive-component exemption under WCAG 1.4.3), paired with no fill change and non-interactive semantics |
| `focus-ring` / `focus-ring-width` / `focus-ring-offset` | `#F5F5F7`, `2px`, `2px` | `FOCUS_RING` / `FOCUS_RING_WIDTH` / `FOCUS_RING_OFFSET`; non-text contrast **15.92–18.71 : 1** on `bg-canvas`/`bg-panel`/`bg-control`/`state-hover` (well above WCAG 1.4.11's 3 : 1). GPUI 0.2.2 has no layout-free CSS `outline` property and `.focus(...)` requires `track_focus`; draw focus rings on an absolute overlay border (or paint quad) outside the control box so the 2px stroke never shifts inner content |
| `text-tertiary-accessible` | `#85858F` | `TEXT_TERTIARY_ACCESSIBLE`; WCAG AA on every resting and hover surface: 5.58 on `bg-canvas`, 5.51 on `bg-app`, 5.38 on `bg-panel`, 5.20 on `bg-control`, **4.75** on `bg-control-active`/`state-hover` |
| `motion-fast` | `120ms`, cubic-bezier `(0.2, 0, 0, 1)` | `MOTION_FAST_MS` / `MOTION_FAST_EASING`; ≈ 7 frames at 60Hz (14 at 120Hz) for hover/press transitions; shell buttons currently switch fills immediately (0ms transition), which is allowed |
| `motion-base` | `180ms`, cubic-bezier `(0.2, 0, 0, 1)` | `MOTION_BASE_MS` / `MOTION_BASE_EASING`; ≈ 11 frames at 60Hz for panel/dialog transitions; budget for panel transitions when added |
| `motion-reduced` | `0ms` | `MOTION_REDUCED_MS`; honour OS reduce-motion and keep idle windows repainting zero frames (the shell already repaints only on dirty state) |
| `hist-red` / `hist-green` / `hist-blue` / `hist-luma` | `#EF4444` / `#22C55E` / `#3B82F6` / `#A1A1AA` | M3-03 histogram channel bars in the info sidebar (28px max height, 1px gap) |

Histogram channel tokens (`hist-red` / `hist-green` / `hist-blue` / `hist-luma` = `#EF4444` / `#22C55E` / `#3B82F6` / `#A1A1AA`, generated as `HIST_*`) were added separately for M3-03 (28px max bar height, 1px gap).

Do not animate the image viewport itself; zoom and pan must track input on the same frame.

## Accessibility

Measured with the WCAG 2.x relative-luminance formula on the drafted hex values:

| Pair | Ratio | Verdict |
| --- | --- | --- |
| `text-primary` on `bg-panel` | 18.1 : 1 | Passes AAA |
| `text-secondary` on `bg-panel` | 7.7 : 1 | Passes AAA |
| `text-secondary` on `bg-control-active` | 6.8 : 1 | Passes AA |
| `text-tertiary` on `bg-panel` | 3.9 : 1 | **Fails AA (4.5 : 1) for normal text** at the 11–12px sizes it is used at |
| `text-tertiary` on `bg-control` | 3.8 : 1 | Fails AA |
| `text-tertiary` on `bg-canvas` | 4.04 : 1 | Fails AA — non-essential eyebrows/footnotes only |
| `text-tertiary-accessible` on `bg-canvas` / `bg-panel` / `bg-control` / `state-hover` | 5.58 / 5.38 / 5.20 / 4.75 : 1 | **Passes AA** |
| `on-accent` on `accent` | 18.5 : 1 | Passes AAA |
| `border-subtle` on `bg-panel` | 1.13 : 1 | Decorative only — control outlines are below the 3 : 1 non-text threshold; controls are identified mainly by the fill step |

Decisions (resolved in INF-05):

- `text-tertiary` (`#6E6E77`) is retained from the Ardot draft **only** for non-essential eyebrows, footnotes, timestamps and counters — it is never the only carrier of essential information. Instructional / essential hints (`没有打开图片`, `未打开图片`, canvas gesture legend) use **`text-tertiary-accessible` (`#85858F`)** in `shell.rs`, which passes AA on `bg-canvas` (5.58 : 1). On `state-pressed` (`#27272A`), where `#85858F` is 4.08 : 1, labels use `text-secondary` (5.81 : 1).
- Because outlines are low-contrast, keep the fill-step differentiation (`bg-panel` → `bg-control` → `state-hover` → `state-pressed`) on every interactive control and never rely on the border alone to signal an input.
- `focus-ring` (`2px #F5F5F7`, 2px offset, ≥ 15.92 : 1) is the confirmed keyboard-focus indicator; controls that take keyboard focus must paint it via an overlay border/quad (GPUI 0.2.2 has no `outline` style and `.focus()` needs `track_focus`).

## Fonts and binary size

The draft names **Noto Sans SC** and **Geist Mono**. Neither is installed everywhere, and bundling them collides with the project's size positioning (CLI binary today: 848 KB; see [BENCHMARKS.md](BENCHMARKS.md)).

- A full Noto Sans SC is several megabytes per weight and a CJK face per platform is worse. **Do not bundle a CJK font**; `design/gen_theme.py` emits `#[cfg(target_os = ...)]` `FONT_UI` / `FONT_MONO` constants mapping `font-ui` to the OS face (`PingFang SC` on macOS, `Microsoft YaHei UI` on Windows, `Noto Sans CJK SC` on Linux) and `font-mono` to `SF Mono` / `Cascadia Mono` / `JetBrains Mono`, keeping Noto Sans SC only as a design-reference name.
- Geist Mono is small enough to consider bundling (one weight, Latin + digits, which is all the mono token is used for). Because GPUI uses system font faces without bundling them, fall back to the OS mono stack.
- Consequence: text metrics will differ slightly per platform. Layouts above are sized with padding and fixed control heights, not intrinsic text widths, so they survive the fallback — keep it that way.

## Gaps in the draft

- Light chrome is optional (UX-05): dark remains the default and `design/tokens.json` §`lightColor` generates `theme::PALETTE_LIGHT` alongside `theme::PALETTE_DARK`; `design/gen_theme.py --check` enforces the same WCAG AA / focus-ring contrast floors on both palettes. `bg-canvas` stays `#050506` in light chrome so photo colour judgement is unaffected, and the interface settings offer `跟随系统` / `浅色界面` / `深色界面` (persisted in `preferences.json` as `appearance`, following the OS via GPUI's window appearance observer by default).
- No scrollbars designed (thumbnail strip overflow, long EXIF lists, settings overflow). Use the platform/CPUI default until designed.
- No warning, error or danger colors, no toast/banner, no context menu or dropdown, no tooltip. Add them with the same contrast test before use.
- No zoom-to-fit, selection rectangle or crop mode overlays.
- Memory profiles `96 / 140 / 256 MB` shown in the UI are product values from [ARCHITECTURE.md](ARCHITECTURE.md); they are data, not design tokens. (Startup and idle memory targets now follow the per-platform ceiling + baseline-delta policy in [BENCHMARKS.md](BENCHMARKS.md#targets-and-recorded-misses).)

## Enforcement (M1-10)

- `design/gen_theme.py` generates `crates/peekaboo-app/src/theme.rs` from `design/tokens.json` (colour, typography, spacing, radius, border, size, derived shell-layout, opacity and motion constants). Design-reference font families are mapped to OS faces per [Fonts and binary size](#fonts-and-binary-size).
- `python3 design/gen_theme.py --check` runs in CI (`.github/workflows/ci.yml`) and fails if `theme.rs` drifts from `tokens.json`, if any widget outside `theme.rs` contains a hex colour or font name inline, or if `crates/peekaboo-core/src` mentions `theme`.
- A unit test in `crates/peekaboo-app/src/main.rs` (`confirmed_interaction_tokens_meet_contrast_and_line_height_floors`) asserts the AA contrast of `text-tertiary-accessible` on resting/hover surfaces, `text-secondary` on `state-pressed`, non-text contrast of `focus-ring`, and line-height floors.
