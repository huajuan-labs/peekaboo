# Design tokens

> Status: **draft, not implemented.** Extracted from the four Ardot artboards (`https://ardot.tencent.com/file/760889738276329`, 2026-12-23). These values are the reference for the Peekaboo shell; nothing on the GUI side is built yet, so no token here is verified against real rendering or real font metrics. The shell moved from CPUI to GPUI after the M0.5 gate failed on macOS Retina; the tokens are shell-agnostic, but the proposed values still need confirming against GPUI's text layout and rendering.
>
> Machine-readable copy: [design/tokens.json](../design/tokens.json). This document is the human explanation; if the two disagree, the JSON wins and the table is a bug.

## How to use

1. **One source of truth.** `design/tokens.json` is machine-readable; `crates/peekaboo-app/src/theme.rs` is generated from it by `python3 design/gen_theme.py` (the few derived shell-layout offsets live in `shellLayout` in the same JSON). Widget code never writes a hex value, a px size or a font name inline. `python3 design/gen_theme.py --check` runs in CI and fails on drift, inline widget colours/fonts, or `core` referencing `theme`.
2. **Flat by construction.** The design uses **no shadows and no gradients**. Depth is a ladder of surface fills; borders are hairlines, never decoration.
3. **Draft vs proposed.** Values marked *(proposed)* are **not in the Ardot draft**. They are gaps the implementation needs to fill (hover, focus, disabled, motion); confirm them before shipping.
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
| `type-metric` | mono | 20 | 28 *(proposed)* | 500 | primary | Budget figures in setting cards (`96 MB`, `140 MB`) |
| `type-title` | ui | 16 | 24 *(proposed)* | 500 | primary | Empty-state headline (`拖入图片开始查看`) |
| `type-heading` | ui | 14 | 20 *(proposed)* | 500 | primary | Panel and dialog titles (`AI 助手`), settings section headers |
| `type-body` | ui | 13 | 20 | 400 | primary / secondary | Row labels, inputs, chat text, buttons; **500** for emphasis (file name, button labels, card titles) |
| `type-body-mono` | mono | 13 | 20 | 400 / 500 | primary | Values in info and EXIF rows, current memory usage |
| `type-caption` | ui | 12 | 18 | 400 | secondary | Hints, status labels, disclaimers; **500** for eyebrows (`图像信息`, `EXIF`, `内存预算`) in tertiary |
| `type-caption-mono` | mono | 12 | 18 | 400 / 500 | secondary / tertiary | Canvas info chip, zoom percentage, recent-file metadata, thumbnail counter |
| `type-micro` | mono / ui | 11 | 16 | 400 | secondary / tertiary | Keycap legends, tool-result footnotes, AI disclaimers |

Only line heights **16, 18 and 20** were set explicitly in the draft (for 11, 12 and 13 px). The 24 and 28 values above are recommendations so CPUI has a fixed number rather than a font-default guess.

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
| `canvas-overlay-inset` | 16 | Info chip (top-left) and hint text (bottom-left) |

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

## Proposed additions (not in the Ardot draft)

The draft only draws resting states plus one active/selected state per surface. These are the minimum extras the GPUI shell needs; treat them as proposals until confirmed.

| Token | Proposed value | Why |
| --- | --- | --- |
| `state-hover` | `bg-control-active` (`#1A1A1F`) | Hover on icon buttons, nav items, recent rows |
| `state-pressed` | `#27272A` | Pressed fill one step above hover |
| `state-disabled-fg` | `text-tertiary` at 40% opacity | Disabled icon/label; pair with no fill change |
| `focus-ring` | 2px `#F5F5F7`, 2px offset | Keyboard focus. Missing from the draft and required for keyboard and accessibility users |
| `motion-fast` | 120ms, `cubic-bezier(0.2, 0, 0, 1)` | Hover / press feedback |
| `motion-base` | 180ms, `cubic-bezier(0.2, 0, 0, 1)` | Sidebar switch, settings dialog |
| `motion-reduced` | 0ms | Honour the OS "reduce motion" setting; idle windows must repaint zero frames anyway |
| `hist-red` / `hist-green` / `hist-blue` / `hist-luma` | `#EF4444` / `#22C55E` / `#3B82F6` / `#A1A1AA` | M3-03 histogram channel bars in the info sidebar (28px max height, 1px gap) |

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
| `on-accent` on `accent` | 18.5 : 1 | Passes AAA |
| `border-subtle` on `bg-panel` | 1.13 : 1 | Decorative only — control outlines are below the 3 : 1 non-text threshold; controls are identified mainly by the fill step |

Decisions needed:

- `text-tertiary` is used for footnotes, eyebrows and timestamps. Either raise it to **`#85858F`** (5.2 : 1 on `bg-control`, 4.75 : 1 on `bg-control-active`, 5.4 : 1 on `bg-panel`) or keep `#6E6E77` and rule that tertiary text is never the only carrier of essential information. Recommendation: raise the value and update the Ardot swatch.
- Because outlines are low-contrast, keep the fill-step differentiation (`bg-panel` → `bg-control` → `bg-control-active`) on every interactive control and never rely on the border alone to signal an input.
- Keyboard focus is not drawn in the draft. The proposed `focus-ring` must be designed before M1 is called accessible.

## Fonts and binary size

The draft names **Noto Sans SC** and **Geist Mono**. Neither is installed everywhere, and bundling them collides with the project's size positioning (CLI binary today: 848 KB; see [BENCHMARKS.md](BENCHMARKS.md)).

- A full Noto Sans SC is several megabytes per weight and a CJK face per platform is worse. **Do not bundle a CJK font**; map `font-ui` to the OS face (`PingFang SC` on macOS, `Microsoft YaHei UI` on Windows, `Noto Sans CJK SC` on Linux) and keep Noto Sans SC only as a design-reference name.
- Geist Mono is small enough to consider bundling (one weight, Latin + digits, which is all the mono token is used for). If CPUI cannot load a font from memory without a large dependency, fall back to the OS mono stack.
- Consequence: text metrics will differ slightly per platform. Layouts above are sized with padding and fixed control heights, not intrinsic text widths, so they survive the fallback — keep it that way.

## Gaps in the draft

- No light theme. Assumption: dark-first; light theme is a later, optional skin. Record it as such rather than claiming light-mode support.
- No scrollbars designed (thumbnail strip overflow, long EXIF lists, settings overflow). Use the platform/CPUI default until designed.
- No warning, error or danger colors, no toast/banner, no context menu or dropdown, no tooltip. Add them with the same contrast test before use.
- No zoom-to-fit, selection rectangle or crop mode overlays.
- Memory profiles `96 / 140 / 256 MB` and the `≤ 40 MB` idle target shown in the UI are product values from [ARCHITECTURE.md](ARCHITECTURE.md); they are data, not design tokens.

## Enforcement (M1-10)

- `design/gen_theme.py` generates `crates/peekaboo-app/src/theme.rs` from `design/tokens.json` (all colour, typography, spacing, radius, border, size and derived shell-layout constants; `proposed` values are excluded until confirmed). Design-reference font families are mapped to OS faces per [Fonts and binary size](#fonts-and-binary-size).
- `python3 design/gen_theme.py --check` runs in CI (`.github/workflows/ci.yml`) and fails if `theme.rs` drifts from `tokens.json`, if any widget outside `theme.rs` contains a hex colour or font name inline, or if `crates/peekaboo-core/src` mentions `theme`.
- Still open for later: a unit test in `peekaboo-app` asserting the contrast table above for `text-primary`, `text-secondary`, `accent` pairs (and the tertiary exception, if kept).
