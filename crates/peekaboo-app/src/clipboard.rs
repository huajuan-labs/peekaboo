//! Clipboard payloads and file-manager reveal for explicit copy actions (UXH-09).
//!
//! Nothing in this module writes to the clipboard on its own: the shell only calls
//! these helpers from a direct user action (shortcut, menu or context menu). Image
//! payloads are always PNG (the format understood by macOS, Windows and Wayland
//! clipboards) and bounded by the same memory ceiling as file export.

use std::ffi::OsString;
use std::path::Path;

use gpui::{Image, ImageFormat};
use peekaboo_core::EditedImage;

/// Maximum decoded RGBA bytes for one clipboard image (same ceiling as export).
pub const MAX_CLIPBOARD_IMAGE_BYTES: u64 = crate::edit_export::MAX_EXPORT_BYTES;

/// Formats an RGBA sample as `#rrggbb` (alpha is intentionally omitted).
pub fn color_hex(r: u8, g: u8, b: u8) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// Encodes a composed image as a standard PNG clipboard payload.
pub fn clipboard_png(edited: &EditedImage) -> Result<Vec<u8>, String> {
    let bytes = u64::from(edited.width)
        .checked_mul(u64::from(edited.height))
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| crate::i18n::tr("图片过大，无法复制到剪贴板").to_string())?;
    if bytes > MAX_CLIPBOARD_IMAGE_BYTES {
        return Err(crate::i18n::tr("图片过大，无法复制到剪贴板").to_string());
    }
    if edited.rgba.len() != bytes as usize {
        return Err(crate::i18n::tr("图片数据不完整，无法复制").to_string());
    }
    let png = crate::edit_export::encode_png_bytes(edited)?;
    if png.len() as u64 > MAX_CLIPBOARD_IMAGE_BYTES {
        return Err(crate::i18n::tr("图片过大，无法复制到剪贴板").to_string());
    }
    Ok(png)
}

/// Wraps a composed image as a GPUI clipboard image (PNG).
pub fn clipboard_image(edited: &EditedImage) -> Result<Image, String> {
    Ok(Image::from_bytes(ImageFormat::Png, clipboard_png(edited)?))
}

/// Returns the `(program, args)` that reveals `path` in the platform file manager.
///
/// macOS selects the file in Finder, Windows selects it in Explorer, and other
/// platforms open its containing directory with `xdg-open`.
pub fn reveal_command(path: &Path) -> (OsString, Vec<OsString>) {
    if cfg!(target_os = "macos") {
        (
            OsString::from("open"),
            vec![OsString::from("-R"), path.as_os_str().to_os_string()],
        )
    } else if cfg!(target_os = "windows") {
        let mut selector = OsString::from("/select,");
        selector.push(path.as_os_str());
        (OsString::from("explorer"), vec![selector])
    } else {
        let dir = if path.is_dir() {
            path
        } else {
            path.parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
        };
        (
            OsString::from("xdg-open"),
            vec![dir.as_os_str().to_os_string()],
        )
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    #[test]
    fn color_hex_formats_rgb_without_alpha() {
        assert_eq!(color_hex(0x12, 0xab, 0xff), "#12abff");
        assert_eq!(color_hex(0, 0, 0), "#000000");
        assert_eq!(color_hex(255, 255, 255), "#ffffff");
    }

    #[test]
    fn clipboard_png_roundtrips_rgba_and_rejects_oversized_buffers() {
        let edited = EditedImage {
            width: 2,
            height: 1,
            rgba: vec![255, 0, 0, 255, 0, 0, 255, 128],
        };
        let png = clipboard_png(&edited).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let image = clipboard_image(&edited).unwrap();
        assert_eq!(image.format, ImageFormat::Png);
        assert_eq!(image.bytes, png);

        let bad = EditedImage {
            width: 2,
            height: 2,
            rgba: vec![0; 8],
        };
        assert!(clipboard_png(&bad).is_err());
    }

    #[test]
    fn reveal_command_targets_the_platform_file_manager() {
        let (program, args) = reveal_command(Path::new("/tmp/peekaboo/demo.png"));
        if cfg!(target_os = "macos") {
            assert_eq!(program, OsStr::new("open"));
            assert_eq!(
                args,
                vec![
                    OsString::from("-R"),
                    OsString::from("/tmp/peekaboo/demo.png")
                ]
            );
        } else if cfg!(target_os = "windows") {
            assert_eq!(program, OsStr::new("explorer"));
            assert_eq!(args, vec![OsString::from("/select,/tmp/peekaboo/demo.png")]);
        } else {
            assert_eq!(program, OsStr::new("xdg-open"));
            assert_eq!(args, vec![OsString::from("/tmp/peekaboo")]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn reveal_command_opens_directory_itself_on_linux() {
        let dir = std::env::temp_dir().join("peekaboo-reveal-test-dir");
        std::fs::create_dir_all(&dir).unwrap();
        let (_, args) = reveal_command(&dir);
        if !cfg!(target_os = "macos") {
            assert_eq!(args, vec![dir.as_os_str().to_os_string()]);
        }
        std::fs::remove_dir(&dir).unwrap();
    }
}
