# Printing (PRINT-01 / PRINT-02 / PRINT-03)

Peekaboo can send the currently opened image to the host print flow on macOS, Windows and Linux without modifying the source file.

## How to print

| Action | Shortcut | Menu |
| --- | --- | --- |
| Fit to printable area | ⌘P / Ctrl+P (`secondary-p`) | 文件 → 打印… |
| Print at actual size (1:1) | ⇧⌘P / Ctrl+Shift+P (`secondary-shift-p`) | 文件 → 按实际大小打印… |

## Platform matrix

| Platform | Flow | Paper, orientation, copies | Fit vs 1:1 | Fallback |
| --- | --- | --- | --- | --- |
| macOS | AppKit `NSPrintOperation` (`crates/peekaboo-app/src/macos_print.rs`) | Native `NSPrintInfo` panel owns paper size, orientation, margins, copies and printer | `NSImageScaleProportionallyUpOrDown` + `NSPrintFitPagination` vs `NSImageScaleNone` + `NSPrintClipPagination` | Cancel produces no status message |
| Windows 10/11 | Offline GDI+ sidecar `packs/print-windows/peekaboo-print.exe` (`System.Drawing.Printing.PrintDialog`) | Native print dialog owns paper size, orientation, copies, margins and printer | Proportional scale to `MarginBounds` vs 1 image pixel = 1/72 inch, clipped to `MarginBounds` | If the sidecar is missing or fails, export `<stem>-print.pdf` beside the original file |
| Linux | Print-ready PDF 1.4 sent to CUPS `lp` (`crates/peekaboo-app/src/print_pdf.rs`, `platform_print.rs`) | Paper `A4` (default) or `Letter` via `PEEKABOO_PRINT_PAPER`; orientation derived from image aspect (landscape for wide images); copies `1..=99` via `PEEKABOO_PRINT_COPIES` and `lp -n`; `lp -o orientation-requested=3|4` | Fit scales proportionally into a 36 pt margin; 1:1 maps one image pixel to one PDF point (1/72 inch) and clips to the margin box; `lp -o fit-to-page` when fitting | Without a CUPS queue, export `<stem>-print.pdf` beside the original file (and best-effort `xdg-open`) |

The Linux PDF is a self-contained PDF 1.4 document with one page per copy, an embedded FlateDecode RGB image XObject, a valid xref table and explicit `/MediaBox`. No third-party print library, GUI toolkit or network service is added to `peekaboo-core` or `peekaboo-gui`; only `flate2` (MIT/Apache-2.0) is used for PDF stream compression.

Windows installs the offline print sidecar through the same M4-04 pack lifecycle as the other Windows sidecars:

```powershell
cargo build --release -p peekaboo-cli
powershell -File packs\print-windows\build.ps1
```

The script compiles `peekaboo-print.cs` (C# 5 compatible) with the Windows-bundled .NET Framework `csc.exe`, writes a UTF-8 (no BOM) `print` entry into `<packs>/packs.json` and installs it via `peekaboo pack install print --allow-writes --from-local`. The GUI discovers the installed `.exe` from `PEEKABOO_PRINT_BIN`, then the pack store (`print/<version>/peekaboo-print.exe`), then `PATH`. `peekaboo pack status` reports `available: true` for the `print` pack. When no sidecar is installed the GUI never shows a "not available" placeholder — it exports the print-ready PDF instead.

## Multi-image print layouts (PRINT-03)

`文件 → 打印布局…` (⌘⌥P / Ctrl+Alt+P) or Settings → 打印 → 打开打印预览… opens a print preview for the images in the current list (the folder / collection strip, or the single open image when no list is loaded). Nothing is printed until you confirm with **打印**; `Esc` or **取消** closes the preview and `←`/`→` (or `PageUp`/`PageDown`) flip pages.

| Preset | Grid per page | Paper orientation | Caption strip |
| --- | --- | --- | --- |
| 1 张 / 页 | 1×1 | portrait | below the image |
| 2 张 / 页 | 2×1 | landscape | below each image |
| 4 张 / 页 (default) | 2×2 | landscape | below each image |
| 3×3 联系表 | 3×3 | landscape | below each image |

- **Options** (preview toolbar and Settings → 打印, persisted in `preferences.json` as `print_layout`, `print_layout_margins`, `print_layout_captions`): page margins (24 pt page margin + 12 pt gutter; off = borderless with a 6 pt gutter) and optional filename captions (12 pt strip, 7 pt Helvetica, names truncated to the strip width; characters outside WinAnsi print as `?`).
- **Bounded rendering:** every slot is decoded through `codec_bridge::thumbnail_rgba` at the slot's longest edge at 120 DPI, clamped to 32–512 px (reduced-IDCT JPEG / banded PNG), so no full-resolution decode of the images happens and at most one page of thumbnails (≤ 9) is kept for the preview. A slot that fails to decode keeps its place as a light-grey placeholder with its caption; one unreadable file never blocks the sheet. A job includes at most 99 images; the preview reports how many were skipped.
- **PDF:** `print_layout::build_layout_pdf` writes a multi-page PDF 1.4 with one FlateDecode RGB XObject per slot, proportional centred placement (`fit_in_slot`), explicit `/MediaBox` per page and a consistent xref table; page size comes from `PEEKABOO_PRINT_PAPER` (A4 default, Letter optional). The temporary PDF lives in the system temp directory and is deleted on `Drop` after the print flow returns.
- **Platform flows:** macOS prints the layout PDF through PDFKit (`PDFDocument printOperationForPrintInfo:scalingMode:autoRotate:` in `macos_print.rs`) and falls back to exporting the PDF beside the original file when PDFKit is unavailable; Linux spools the PDF to CUPS `lp` and falls back to the PDF export; Windows exports the multi-page PDF beside the original file (the GDI+ sidecar prints a single image only). Fallback exports are new `<stem>-print.pdf` files and never overwrite existing files.
- **Read-only:** sources are only opened for reading; the preview and the PDF writer never write beside them, and the preview keeps no reference to the decoded images after it closes.
- **Verification:** `cargo test -p peekaboo-app --locked print_layout` covers preset grids, pagination, margins/caption geometry, `fit_in_slot`, thumbnail bounds, caption escaping and the multi-page PDF structure/xref; `print_preview` covers page navigation and layout switching; `platform_print` covers the never-overwriting PDF fallback; `macos_print::pdf_print_operation_prepares_from_layout_pdf` prepares a real PDFKit print operation without calling `runOperation`.

## Read-only source guarantee

Printing never writes to the opened image:

- For native JPEG/PNG and codec/proxy images, the ingest path is passed directly to the print flow — no copy, no re-encode.
- When non-destructive edits are active (`state.edits_active()`), `print_source::prepare_print_source` composes the edited tiles into a bounded temporary PNG in the system temp directory. `PrintSource` deletes that file on `Drop` (immediately after the print flow returns).
- A fallback PDF is written as a **new** `<stem>-print.pdf` (or `-print-2.pdf`, …) beside the original file; existing files are never overwritten. When the source came from a codec cache proxy, the PDF still goes beside the user's original file (`PrintRequest::original_path`).
- No AI print enhancement is bundled; any future enhancement stays in an optional sidecar plugin.

The macOS bridge lives in `crates/peekaboo-app/src/macos_print.rs` and shares the crate's single set of Objective-C runtime declarations in `objc.rs` with the trackpad magnify backend. No new crate dependency and no network access are involved.

## Verification

- Automated (all platforms): `cargo test -p peekaboo-app --locked print_pdf` checks PDF structure, xref offsets, RGB round-trip, copies, fit vs 1:1 geometry and size limits; `cargo test -p peekaboo-app --locked platform_print` checks the Windows line-JSON request, CUPS `lp` arguments and the never-overwrite PDF fallback; `cargo test -p peekaboo-app --locked print_source` checks temp cleanup and source immutability; `cargo test -p peekaboo-app --locked print_layout` and `print_preview` cover the multi-image layouts (PRINT-03).
- Automated (macOS): `cargo test -p peekaboo-app --locked macos_print` prepares a real `NSPrintOperation` from an 8×8 PNG without calling `runOperation`.
- Automated (Windows CI): `powershell -File packs\print-windows\smoke.ps1` builds and installs the `print` pack, asserts `pack status` reports it available, and verifies the structured error contract without opening a modal dialog.
- Shortcut and menu registration: `cargo test -p peekaboo-app --locked print_shortcuts_and_file_menu_items_are_registered` (⌘P / ⇧⌘P / ⌘⌥P and the three 文件 menu items).
- `python3 dev-loop/audit.py` confirms the offline/sidecar boundaries and that no macOS-only placeholder remains.
- Manual check: on Windows open a JPEG/PNG, press Ctrl+P and confirm paper size / orientation / copies are editable, then Ctrl+Shift+P for 1:1; on Linux with CUPS run `lpstat -p` first, then press Ctrl+P / Ctrl+Shift+P and confirm the spooler job options (`lp -n`, `-o orientation-requested`, `-o fit-to-page`); without CUPS confirm `<stem>-print.pdf` is created beside the original file and opens in a PDF viewer. Cancel both flows and confirm the source file's bytes and mtime are unchanged.

Printing is a local OS dialog, so unlike headless JSON capabilities it has no CLI/MCP equivalent; the hard GUI/agent parity rule applies to image data and commands, not to native modal dialogs.
