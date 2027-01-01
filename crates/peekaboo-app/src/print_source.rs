//! Read-only print source selection (PRINT-01).
//!
//! Native JPEG/PNG and OS-codec proxy files are printed directly by path; the
//! system print panel reads them without ever modifying the source. When
//! non-destructive edits are active, a single bounded temporary PNG is composed
//! from the prepared tiles and removed after the print job closes.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder};
use peekaboo_core::{DecodeLimits, IngestCache, compose_from_tiles};

use crate::codec_bridge;
use crate::edit_export::MAX_EXPORT_BYTES;
use crate::state::ShellState;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Print request derived from the currently opened image (PRINT-01 / PRINT-02).
pub struct PrintRequest<'a> {
    /// Read-only path to the native image, codec proxy or composed edit PNG.
    pub path: &'a Path,
    /// Original user file: fallback PDF exports go beside this, never beside a cache proxy.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub original_path: &'a Path,
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    pub title: &'a str,
    pub width: u32,
    pub height: u32,
    /// `true` scales the image to fit the printable area; `false` prints at 1:1.
    pub fit: bool,
}

/// Next unused `<stem>-print.pdf` beside the original user file (never overwrites).
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub fn next_print_pdf_path(original: &Path) -> Result<PathBuf, String> {
    let stem = original
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("image");
    let parent = original
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    for suffix in 1..=999 {
        let name = if suffix == 1 {
            format!("{stem}-print.pdf")
        } else {
            format!("{stem}-print-{suffix}.pdf")
        };
        let candidate = parent.join(name);
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(crate::i18n::tr("找不到可用的打印 PDF 文件名").to_string())
}

/// A path ready for the print panel plus an optional temporary file owned by it.
/// Dropping `PrintSource` removes the temporary PNG, if one was created.
#[derive(Debug)]
pub struct PrintSource {
    pub path: PathBuf,
    temp: Option<PathBuf>,
}

impl Drop for PrintSource {
    fn drop(&mut self) {
        if let Some(path) = self.temp.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Resolve what should be sent to the print panel for the currently opened image.
pub fn prepare_print_source(
    state: &ShellState,
    cache: &IngestCache,
) -> Result<PrintSource, String> {
    let info = state
        .info
        .as_ref()
        .ok_or_else(|| crate::i18n::tr("未打开图片").to_string())?;
    if state.edits_active() {
        let (tiles_dir, grid, ops, _) = state.export_edit_job()?;
        let edited = compose_from_tiles(&tiles_dir, grid, &ops, MAX_EXPORT_BYTES)
            .map_err(|err| crate::fmt!("无法合成打印图像：{err}", err = err))?;
        let temp = write_temp_png(edited.width, edited.height, &edited.rgba)?;
        return Ok(PrintSource {
            path: temp.clone(),
            temp: Some(temp),
        });
    }
    let limits = DecodeLimits::for_profile(state.profile);
    let source = codec_bridge::prepare_ingest_source(Path::new(&info.path), cache, &limits)?;
    Ok(PrintSource {
        path: source.ingest_path,
        temp: None,
    })
}

/// Encode a straight RGBA8 buffer to a uniquely named temporary PNG.
fn write_temp_png(width: u32, height: u32, rgba: &[u8]) -> Result<PathBuf, String> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| crate::i18n::tr("打印图像尺寸溢出").to_string())?;
    if rgba.len() < expected {
        return Err(crate::i18n::tr("打印图像像素不足").to_string());
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "peekaboo-print-{}-{nanos}-{seq}.png",
        std::process::id()
    ));
    let mut png = Vec::with_capacity(expected / 2);
    PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::Adaptive)
        .write_image(&rgba[..expected], width, height, ExtendedColorType::Rgba8)
        .map_err(|err| crate::fmt!("无法编码打印图像：{err}", err = err))?;
    std::fs::write(&path, &png)
        .map_err(|err| crate::fmt!("无法写入临时打印文件：{err}", err = err))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use peekaboo_core::Profile;

    #[test]
    fn temp_print_png_preserves_rgba_pixels_and_cleans_up_on_drop() {
        let rgba = vec![255, 0, 0, 255, 0, 0, 255, 128, 12, 34, 56, 255, 0, 0, 0, 0];
        let path = write_temp_png(2, 2, &rgba).unwrap();
        let decoded = image::open(&path).unwrap().to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 2));
        assert_eq!(decoded.as_raw(), rgba.as_slice());
        let copy = path.clone();
        let source = PrintSource {
            path,
            temp: Some(copy.clone()),
        };
        drop(source);
        assert!(!copy.exists());
    }

    #[test]
    fn prepare_print_source_rejects_no_image_and_never_changes_native_source_bytes() {
        let mut state = ShellState::new(Profile::Default);
        let cache = IngestCache::ephemeral();
        assert!(prepare_print_source(&state, &cache).is_err());

        let dir = std::env::temp_dir().join(format!(
            "peekaboo-print-native-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("sample.png");
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([10, 20, 30, 255]));
        img.save(&src).unwrap();
        let before = std::fs::read(&src).unwrap();

        state.info = Some(peekaboo_core::ImageInfo {
            path: src.to_string_lossy().into_owned(),
            format: "PNG".to_string(),
            width: 4,
            height: 4,
            color_type: "RGBA".to_string(),
            bytes: before.len() as u64,
        });
        let source = prepare_print_source(&state, &cache).unwrap();
        assert_eq!(source.path, src);
        assert!(source.temp.is_none());
        assert_eq!(std::fs::read(&src).unwrap(), before);
        drop(source);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
