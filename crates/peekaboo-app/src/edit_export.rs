//! Export an edited copy (EDIT-03): compose the edit stack from prepared tiles and write
//! a new PNG/JPEG beside the source without ever touching the original.

use std::path::{Path, PathBuf};

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder};
use peekaboo_core::{EditOp, EditedImage, TileGrid, compose_from_tiles};

/// Default upper bound for one exported edited image (RGBA bytes).
pub const MAX_EXPORT_BYTES: u64 = 256 * 1024 * 1024;

/// Result of a successful export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportResult {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
}

/// Composes `ops` over the prepared tiles and writes a new file next to `source_path`.
///
/// JPEG sources export as JPEG (quality 92, alpha flattened on white); every other
/// source exports as PNG so transparency and HEIC/AVIF/WebP proxies stay lossless.
/// Existing files are never overwritten: `name-edited.png`, `name-edited-2.png`, ...
pub fn export_edited_copy(
    tiles_dir: &Path,
    grid: TileGrid,
    ops: &[EditOp],
    source_path: &Path,
    max_bytes: u64,
) -> Result<ExportResult, String> {
    let edited = compose_from_tiles(tiles_dir, grid, ops, max_bytes)
        .map_err(|err| format!("无法合成编辑结果：{err}"))?;
    let ext = source_path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let jpeg = matches!(ext.as_str(), "jpg" | "jpeg");
    let bytes = if jpeg {
        encode_jpeg(&edited)?
    } else {
        encode_png(&edited)?
    };
    let extension = if jpeg { "jpg" } else { "png" };
    let target = unique_target(source_path, extension)?;
    write_atomic(&target, &bytes)?;
    Ok(ExportResult {
        path: target,
        width: edited.width,
        height: edited.height,
    })
}

fn unique_target(source_path: &Path, extension: &str) -> Result<PathBuf, String> {
    let parent = source_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stem = source_path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .unwrap_or("image");
    for index in 1..=9999_u32 {
        let name = if index == 1 {
            format!("{stem}-edited.{extension}")
        } else {
            format!("{stem}-edited-{index}.{extension}")
        };
        let candidate = parent.join(name);
        if candidate != source_path && !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err("无法找到可用的导出文件名（已有过多同名副本）".into())
}

fn encode_png(edited: &EditedImage) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Adaptive)
        .write_image(
            &edited.rgba,
            edited.width,
            edited.height,
            ExtendedColorType::Rgba8,
        )
        .map_err(|err| format!("PNG 编码失败：{err}"))?;
    Ok(out)
}

fn encode_jpeg(edited: &EditedImage) -> Result<Vec<u8>, String> {
    let pixels = (edited.width as usize) * (edited.height as usize);
    let mut rgb = Vec::with_capacity(pixels * 3);
    for pixel in edited.rgba.as_chunks::<4>().0 {
        let alpha = u32::from(pixel[3]);
        let inverse = 255 - alpha;
        for channel in &pixel[..3] {
            let value = (u32::from(*channel) * alpha + 255 * inverse + 127) / 255;
            rgb.push(value as u8);
        }
    }
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut out, 92);
    encoder
        .encode(&rgb, edited.width, edited.height, ExtendedColorType::Rgb8)
        .map_err(|err| format!("JPEG 编码失败：{err}"))?;
    Ok(out)
}

fn write_atomic(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("export");
    let tmp = parent.join(format!(".{name}.tmp-{}", std::process::id()));
    if let Err(err) = std::fs::write(&tmp, bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("无法写入 {}：{err}", tmp.display()));
    }
    if let Err(err) = std::fs::rename(&tmp, target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("无法保存 {}：{err}", target.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "peekaboo-export-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 1024x512 prepared image with a red left tile and a blue right tile.
    fn prepared_fixture(tag: &str) -> (PathBuf, TileGrid) {
        let dir = temp_dir(tag);
        let manifest = serde_json::json!({
            "image_w": 1024,
            "image_h": 512,
            "tile_size": 512,
            "overview_w": 64,
            "overview_h": 32,
            "overview_file": "overview.png",
            "source_file": ""
        });
        std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        image::RgbImage::from_pixel(64, 32, image::Rgb([0, 0, 0]))
            .save(dir.join("overview.png"))
            .unwrap();
        for (tx, color) in [(0, [255_u8, 0, 0, 255]), (1, [0, 0, 255, 255])] {
            let mut pixels = Vec::with_capacity(512 * 512 * 4);
            for _ in 0..(512 * 512) {
                pixels.extend_from_slice(&color);
            }
            std::fs::write(dir.join(format!("tile_{tx}_0.rgba")), pixels).unwrap();
        }
        (dir, TileGrid::new(1024, 512, 512))
    }

    #[test]
    fn export_png_applies_crop_adjust_and_mosaic_and_never_overwrites() {
        let (dir, grid) = prepared_fixture("png");
        let source = dir.join("photo.png");
        std::fs::write(&source, b"original-source-bytes").unwrap();
        let ops = vec![
            EditOp::Crop {
                x: 400,
                y: 0,
                width: 200,
                height: 100,
            },
            EditOp::Adjust {
                brightness: 0,
                contrast: 0,
                grayscale: true,
            },
            EditOp::Mosaic {
                x: 495,
                y: 20,
                width: 30,
                height: 40,
                block: 10,
            },
        ];
        let first = export_edited_copy(&dir, grid, &ops, &source, MAX_EXPORT_BYTES).unwrap();
        assert_eq!(first.path, dir.join("photo-edited.png"));
        assert_eq!((first.width, first.height), (200, 100));
        let decoded = image::open(&first.path).unwrap().to_rgba8();
        assert_eq!((decoded.width(), decoded.height()), (200, 100));
        // Source pixel x=400 is red; grayscale turns it into luma 76.
        assert_eq!(decoded.get_pixel(0, 0).0[..3], [76, 76, 76]);
        // Mosaic block x=505..515 straddles the 512 tile seam: it averages 7 red (luma 76)
        // and 5 blue (luma ~29) source pixels. Source x=510 maps to output x=110.
        let mosaic = decoded.get_pixel(110, 30).0;
        assert!(mosaic[0] > 35 && mosaic[0] < 70, "mosaic pixel {mosaic:?}");
        // Output x=130 is source x=530: pure blue tile outside mosaic stays luma ~29.
        let blue = decoded.get_pixel(130, 30).0;
        assert!(
            (28..=30).contains(&blue[0]) && blue[0] == blue[1],
            "blue {blue:?}"
        );
        // The source file is untouched.
        assert_eq!(std::fs::read(&source).unwrap(), b"original-source-bytes");

        let second = export_edited_copy(&dir, grid, &ops, &source, MAX_EXPORT_BYTES).unwrap();
        assert_eq!(second.path, dir.join("photo-edited-2.png"));
        assert!(second.path.exists());
        assert_eq!(std::fs::read(&source).unwrap(), b"original-source-bytes");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn export_jpeg_uses_jpg_extension_and_reports_caps() {
        let (dir, grid) = prepared_fixture("jpeg");
        let source = dir.join("shot.JPG");
        std::fs::write(&source, b"jpeg-source").unwrap();
        let ops = [EditOp::Adjust {
            brightness: 10,
            contrast: 0,
            grayscale: false,
        }];
        let result = export_edited_copy(&dir, grid, &ops, &source, MAX_EXPORT_BYTES).unwrap();
        assert_eq!(result.path, dir.join("shot-edited.jpg"));
        let bytes = std::fs::read(&result.path).unwrap();
        assert!(bytes.starts_with(&[0xFF, 0xD8]), "JPEG magic expected");
        let err = export_edited_copy(&dir, grid, &ops, &source, 16).unwrap_err();
        assert!(err.contains("无法合成编辑结果"), "unexpected error: {err}");
        assert_eq!(std::fs::read(&source).unwrap(), b"jpeg-source");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn export_transparent_png_keeps_alpha_and_errors_when_cap_too_small() {
        let (dir, grid) = prepared_fixture("alpha");
        let source = dir.join("icon.webp");
        std::fs::write(&source, b"webp-source").unwrap();
        let ops = [EditOp::Crop {
            x: 10,
            y: 8,
            width: 100,
            height: 50,
        }];
        let exported = export_edited_copy(&dir, grid, &ops, &source, MAX_EXPORT_BYTES).unwrap();
        assert_eq!(
            exported.path.extension().and_then(|e| e.to_str()),
            Some("png")
        );
        assert_eq!((exported.width, exported.height), (100, 50));
        let err = export_edited_copy(&dir, grid, &ops, &source, 10).unwrap_err();
        assert!(err.contains("无法合成编辑结果"), "unexpected error: {err}");
        // Failed export leaves no temp file behind.
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp files left behind: {leftovers:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn export_from_exif_rotated_source_tiles_is_upright_without_orientation_tag() {
        use peekaboo_core::{IngestCache, Profile, exif::read_orientation, ingest_image};

        let dir = temp_dir("exif-orient");
        let raw_w = 300_u32;
        let raw_h = 160_u32;
        // Raw image: left half red, right half blue.
        let raw = image::RgbImage::from_fn(raw_w, raw_h, |x, _y| {
            if x < raw_w / 2 {
                image::Rgb([220, 30, 30])
            } else {
                image::Rgb([30, 30, 220])
            }
        });
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95)
            .encode_image(&raw)
            .unwrap();

        // EXIF Orientation = 6 (display applies 90 deg CW -> 160x300 upright, red on top).
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&42_u16.to_le_bytes());
        tiff.extend_from_slice(&8_u32.to_le_bytes());
        tiff.extend_from_slice(&1_u16.to_le_bytes());
        tiff.extend_from_slice(&0x0112_u16.to_le_bytes());
        tiff.extend_from_slice(&3_u16.to_le_bytes());
        tiff.extend_from_slice(&1_u32.to_le_bytes());
        tiff.extend_from_slice(&6_u16.to_le_bytes());
        tiff.extend_from_slice(&[0_u8; 2]);
        tiff.extend_from_slice(&0_u32.to_le_bytes());
        let seg_len = u16::try_from(2 + 6 + tiff.len()).unwrap();
        let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xE1];
        bytes.extend_from_slice(&seg_len.to_be_bytes());
        bytes.extend_from_slice(b"Exif\0\0");
        bytes.extend_from_slice(&tiff);
        bytes.extend_from_slice(&jpeg[2..]);
        let source = dir.join("rotated.jpg");
        std::fs::write(&source, &bytes).unwrap();
        assert_eq!(read_orientation(&source).to_exif(), 6);

        let cache = IngestCache::new(dir.join("cache"));
        let prepared = ingest_image(&source, &cache, Profile::Default).unwrap();
        let tiles_dir = prepared.tiles_dir().to_path_buf();
        let grid = prepared.grid();
        assert_eq!((grid.image_w, grid.image_h), (160, 300));

        let exported =
            export_edited_copy(&tiles_dir, grid, &[], &source, MAX_EXPORT_BYTES).unwrap();
        assert_eq!((exported.width, exported.height), (160, 300));
        assert_eq!(read_orientation(&exported.path).to_exif(), 1);
        assert!(peekaboo_core::read_exif(&exported.path).unwrap().is_none());
        let decoded = image::open(&exported.path).unwrap().to_rgb8();
        // Under 90 deg CW rotation, raw left column (red) becomes the top row.
        let top = decoded.get_pixel(80, 40).0;
        let bottom = decoded.get_pixel(80, 260).0;
        assert!(
            top[0] > 170 && top[2] < 90,
            "expected red at top, got {top:?}"
        );
        assert!(
            bottom[2] > 170 && bottom[0] < 90,
            "expected blue at bottom, got {bottom:?}"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
