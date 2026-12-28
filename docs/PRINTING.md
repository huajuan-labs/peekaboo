# Printing (PRINT-01)

Peekaboo can send the currently opened image to the macOS system print panel without modifying the source file.

## How to print

| Action | Shortcut | Menu |
| --- | --- | --- |
| Fit to printable area | ⌘P (`secondary-p`) | 文件 → 打印… |
| Print at actual size (1:1) | ⇧⌘P (`secondary-shift-p`) | 文件 → 按实际大小打印… |

On Windows and Linux the menu items are present but report `打印面板目前仅在 macOS 可用`; no third-party print dependency is bundled.

## What the system panel owns

`NSPrintOperation` presents the native macOS print panel, which owns paper size, orientation, copies, margins and printer selection. `NSPrintInfo` only supplies a sensible default orientation (landscape for wide images, portrait otherwise) and default pagination:

- **打印… (fit):** `NSImageScaleProportionallyUpOrDown` + `NSPrintFitPagination` — the image is scaled proportionally to fit the printable area.
- **按实际大小打印… (1:1):** `NSImageScaleNone` + `NSPrintClipPagination` — no scaling; the image is placed at its native pixel dimensions and clipped to the sheet.

The panel blocks until the user prints or cancels. Cancelling produces no status message; submitting reports `已发送到打印` in the shell status strip.

## Read-only source guarantee

Printing never writes to the opened image:

- For native JPEG/PNG and OS-codec proxy images, the ingest path is passed directly to `NSImage initByReferencingFile:` — no copy, no re-encode.
- When non-destructive edits are active (`state.edits_active()`), `print_source::prepare_print_source` composes the edited tiles into a bounded temporary PNG in the system temp directory. `PrintSource` deletes that file on `Drop` (immediately after the print panel returns).
- No AI print enhancement is bundled; any future enhancement stays in an optional sidecar plugin.

The macOS bridge lives in `crates/peekaboo-app/src/macos_print.rs` and shares the crate's single set of Objective-C runtime declarations in `objc.rs` with the trackpad magnify backend. No new crate dependency and no network access are involved.

## Verification

- Automated smoke test (no blocking dialog): `cargo test -p peekaboo-app --locked macos_print` — verifies `print_panel_operation_prepares_from_read_only_image`, which prepares a real `NSPrintOperation` from an 8×8 PNG without calling `runOperation`.
- Read-only source selection and temp cleanup: `cargo test -p peekaboo-app --locked print_source`.
- Shortcut and menu registration: `cargo test -p peekaboo-app --locked print_shortcuts_and_file_menu_items_are_registered`.
- Manual check on a Mac with an available printer or "Save as PDF": open a JPEG or PNG, press ⌘P, confirm paper size / orientation / copies are editable, then press ⇧⌘P and confirm the 1:1 option; cancel both panels and confirm the source file's bytes and mtime are unchanged.

Printing is a local OS dialog, so unlike headless JSON capabilities it has no CLI/MCP equivalent; the hard GUI/agent parity rule applies to image data and commands, not to native modal dialogs.
