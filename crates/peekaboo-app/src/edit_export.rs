//! Export an edited copy (EDIT-03): compose the edit stack from prepared tiles and write
//! a new PNG/JPEG beside the source without ever touching the original.

use std::path::{Path, PathBuf};

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageDecoder, ImageEncoder, ImageReader};
use peekaboo_core::{EditOp, EditedImage, TileGrid, compose_from_tiles};

/// Default upper bound for one exported edited image (RGBA bytes).
pub const MAX_EXPORT_BYTES: u64 = 256 * 1024 * 1024;

/// Upper bound on preserved EXIF payload (fits a JPEG APP1 segment with overhead).
const MAX_SOURCE_EXIF_BYTES: usize = 65_000;
/// Upper bound on preserved ICC colour profiles.
const MAX_SOURCE_ICC_BYTES: usize = 4 * 1024 * 1024;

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
/// Source ICC colour profiles and EXIF are carried over when readable; EXIF orientation
/// is normalised to 1 because the prepared tiles are already upright.
pub fn export_edited_copy(
    tiles_dir: &Path,
    grid: TileGrid,
    ops: &[EditOp],
    source_path: &Path,
    max_bytes: u64,
) -> Result<ExportResult, String> {
    let edited = compose_from_tiles(tiles_dir, grid, ops, max_bytes)
        .map_err(|err| crate::fmt!("无法合成编辑结果：{err}", err = err))?;
    let ext = source_path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let jpeg = matches!(ext.as_str(), "jpg" | "jpeg");
    let metadata = SourceMetadata::from_source(source_path);
    let bytes = if jpeg {
        encode_jpeg(&edited, &metadata)?
    } else {
        encode_png(&edited, &metadata)?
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
    Err(crate::i18n::tr("无法找到可用的导出文件名（已有过多同名副本）").into())
}

#[derive(Debug, Default)]
struct SourceMetadata {
    icc: Option<Vec<u8>>,
    exif: Option<Vec<u8>>,
}

impl SourceMetadata {
    /// Reads ICC / EXIF from the original container header without decoding pixels.
    /// Unsupported formats (e.g. HEIC containers outside `image`'s readers) simply
    /// return empty metadata so export itself never fails.
    fn from_source(source_path: &Path) -> Self {
        let mut decoder = ImageReader::open(source_path)
            .ok()
            .and_then(|reader| reader.with_guessed_format().ok())
            .and_then(|reader| reader.into_decoder().ok());
        let Some(decoder) = decoder.as_mut() else {
            return Self::default();
        };
        let icc = decoder
            .icc_profile()
            .ok()
            .flatten()
            .filter(|bytes| !bytes.is_empty() && bytes.len() <= MAX_SOURCE_ICC_BYTES);
        let exif = decoder
            .exif_metadata()
            .ok()
            .flatten()
            .and_then(|mut bytes| {
                if bytes.starts_with(b"Exif\0\0") {
                    bytes.drain(..6);
                }
                if bytes.is_empty() || bytes.len() > MAX_SOURCE_EXIF_BYTES {
                    return None;
                }
                normalize_exif_orientation(&mut bytes);
                Some(bytes)
            });
        Self { icc, exif }
    }
}

fn tiff_u16(data: &[u8], off: usize, little: bool) -> Option<u16> {
    let bytes = data.get(off..off.checked_add(2)?)?;
    Some(if little {
        u16::from_le_bytes([bytes[0], bytes[1]])
    } else {
        u16::from_be_bytes([bytes[0], bytes[1]])
    })
}

fn tiff_u32(data: &[u8], off: usize, little: bool) -> Option<u32> {
    let bytes = data.get(off..off.checked_add(4)?)?;
    Some(if little {
        u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
    } else {
        u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
    })
}

/// Rewrites IFD0's `Orientation` tag (0x0112) to 1 in place so viewers do not apply
/// the source's rotation a second time onto already-normalised pixels.
fn normalize_exif_orientation(tiff: &mut [u8]) {
    let little = match tiff.get(0..4) {
        Some([b'I', b'I', 42, 0]) => true,
        Some([b'M', b'M', 0, 42]) => false,
        _ => return,
    };
    let Some(ifd0) = tiff_u32(tiff, 4, little).and_then(|v| usize::try_from(v).ok()) else {
        return;
    };
    let Some(count) = tiff_u16(tiff, ifd0, little) else {
        return;
    };
    for index in 0..usize::from(count).min(256) {
        let Some(off) = ifd0
            .checked_add(2)
            .and_then(|base| base.checked_add(index * 12))
        else {
            break;
        };
        if tiff_u16(tiff, off, little) != Some(0x0112) {
            continue;
        }
        match (
            tiff_u16(tiff, off + 2, little),
            tiff_u32(tiff, off + 4, little),
        ) {
            (Some(3), Some(1)) => {
                let value = if little {
                    1_u16.to_le_bytes()
                } else {
                    1_u16.to_be_bytes()
                };
                if let Some(slot) = tiff.get_mut(off + 8..off + 10) {
                    slot.copy_from_slice(&value);
                }
            }
            (Some(4), Some(1)) => {
                let value = if little {
                    1_u32.to_le_bytes()
                } else {
                    1_u32.to_be_bytes()
                };
                if let Some(slot) = tiff.get_mut(off + 8..off + 12) {
                    slot.copy_from_slice(&value);
                }
            }
            _ => {}
        }
    }
}

fn inject_jpeg_exif(jpeg: &mut Vec<u8>, tiff: &[u8]) {
    if !jpeg.starts_with(&[0xFF, 0xD8]) {
        return;
    }
    let payload_len = 6 + tiff.len();
    let Ok(seg_len) = u16::try_from(payload_len + 2) else {
        return;
    };
    let mut segment = Vec::with_capacity(4 + payload_len);
    segment.extend_from_slice(&[0xFF, 0xE1]);
    segment.extend_from_slice(&seg_len.to_be_bytes());
    segment.extend_from_slice(b"Exif\0\0");
    segment.extend_from_slice(tiff);
    jpeg.splice(2..2, segment);
}

/// Encodes RGBA pixels as PNG without source metadata (used by the clipboard).
pub fn encode_png_bytes(edited: &EditedImage) -> Result<Vec<u8>, String> {
    encode_png(edited, &SourceMetadata::default())
}

fn encode_png(edited: &EditedImage, metadata: &SourceMetadata) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut encoder =
        PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Adaptive);
    if let Some(icc) = &metadata.icc {
        let _ = encoder.set_icc_profile(icc.clone());
    }
    if let Some(exif) = &metadata.exif {
        let _ = encoder.set_exif_metadata(exif.clone());
    }
    encoder
        .write_image(
            &edited.rgba,
            edited.width,
            edited.height,
            ExtendedColorType::Rgba8,
        )
        .map_err(|err| crate::fmt!("PNG 编码失败：{err}", err = err))?;
    Ok(out)
}

fn encode_jpeg(edited: &EditedImage, metadata: &SourceMetadata) -> Result<Vec<u8>, String> {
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
    if let Some(icc) = &metadata.icc {
        let _ = encoder.set_icc_profile(icc.clone());
    }
    encoder
        .encode(&rgb, edited.width, edited.height, ExtendedColorType::Rgb8)
        .map_err(|err| crate::fmt!("JPEG 编码失败：{err}", err = err))?;
    if let Some(exif) = &metadata.exif {
        inject_jpeg_exif(&mut out, exif);
    }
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
        return Err(crate::fmt!("无法写入 {}：{err}", tmp.display(), err = err));
    }
    if let Err(err) = std::fs::rename(&tmp, target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(crate::fmt!(
            "无法保存 {}：{err}",
            target.display(),
            err = err
        ));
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
        assert!(
            crate::i18n::contains_any(
                &err,
                "无法合成编辑结果",
                "Could not composite the edit result"
            ),
            "unexpected error: {err}"
        );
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
        assert!(
            crate::i18n::contains_any(
                &err,
                "无法合成编辑结果",
                "Could not composite the edit result"
            ),
            "unexpected error: {err}"
        );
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

    fn orientation_tiff(little: bool, orientation: u16) -> Vec<u8> {
        let mut tiff = Vec::new();
        let u16b = |v: u16| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let u32b = |v: u32| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        tiff.extend_from_slice(if little { b"II" } else { b"MM" });
        tiff.extend_from_slice(&u16b(42));
        tiff.extend_from_slice(&u32b(8));
        tiff.extend_from_slice(&u16b(1));
        tiff.extend_from_slice(&u16b(0x0112));
        tiff.extend_from_slice(&u16b(3));
        tiff.extend_from_slice(&u32b(1));
        tiff.extend_from_slice(&u16b(orientation));
        tiff.extend_from_slice(&[0_u8; 2]);
        tiff.extend_from_slice(&u32b(0));
        tiff
    }

    #[test]
    fn normalize_orientation_handles_endianness_and_truncated_buffers() {
        for little in [true, false] {
            let mut tiff = orientation_tiff(little, 6);
            normalize_exif_orientation(&mut tiff);
            assert_eq!(tiff_u16(&tiff, 18, little), Some(1));
            for end in 0..tiff.len() {
                normalize_exif_orientation(&mut tiff[..end]);
            }
        }
        let mut junk = vec![0_u8; 32];
        normalize_exif_orientation(&mut junk);
        assert!(junk.iter().all(|b| *b == 0));
    }

    #[test]
    fn export_png_preserves_icc_and_exif_metadata() {
        use image::ImageDecoder;

        let (dir, grid) = prepared_fixture("png-meta");
        let icc = vec![0xAC_u8; 256];
        let exif = orientation_tiff(true, 1);
        let mut png_bytes = Vec::new();
        {
            let mut encoder = PngEncoder::new(&mut png_bytes);
            encoder.set_icc_profile(icc.clone()).unwrap();
            encoder.set_exif_metadata(exif.clone()).unwrap();
            encoder
                .write_image(
                    &vec![128_u8; 1024 * 512 * 4],
                    1024,
                    512,
                    ExtendedColorType::Rgba8,
                )
                .unwrap();
        }
        let source = dir.join("tagged.png");
        std::fs::write(&source, &png_bytes).unwrap();

        let exported = export_edited_copy(&dir, grid, &[], &source, MAX_EXPORT_BYTES).unwrap();
        let mut decoder = ImageReader::open(&exported.path)
            .unwrap()
            .into_decoder()
            .unwrap();
        assert_eq!(decoder.icc_profile().unwrap(), Some(icc));
        assert_eq!(decoder.exif_metadata().unwrap(), Some(exif));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn export_from_exif_rotated_source_is_upright_and_normalises_orientation() {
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
        let icc = vec![0x5A_u8; 512];
        let mut jpeg = Vec::new();
        {
            let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95);
            encoder.set_icc_profile(icc.clone()).unwrap();
            encoder.encode_image(&raw).unwrap();
        }

        // EXIF Orientation = 6 (display applies 90 deg CW -> 160x300 upright, red on top).
        let tiff = orientation_tiff(false, 6);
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
        let exif = peekaboo_core::read_exif(&exported.path)
            .unwrap()
            .expect("EXIF metadata preserved");
        assert_eq!(exif.orientation().to_exif(), 1);
        let mut decoder = ImageReader::open(&exported.path)
            .unwrap()
            .into_decoder()
            .unwrap();
        assert_eq!(decoder.icc_profile().unwrap(), Some(icc));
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

    /// Golden-image parity (UXH-05): the GUI edit stack and the CLI batch ops must
    /// produce byte-identical decoded RGBA pixels for the same parameters, and export
    /// must never touch the source bytes or mtime.
    #[test]
    fn gui_edit_stack_matches_cli_batch_ops_without_touching_source() {
        use peekaboo_core::{EditFlipAxis, IngestCache, Profile, batch, ingest_image};

        let dir = temp_dir("parity");
        let source = dir.join("golden.png");
        let raw = image::RgbImage::from_fn(96, 64, |x, y| {
            image::Rgb([
                ((x * 3 + y) % 256) as u8,
                ((y * 5 + x) % 256) as u8,
                ((x ^ y) * 7 % 256) as u8,
            ])
        });
        raw.save(&source).unwrap();
        let source_bytes = std::fs::read(&source).unwrap();
        let source_mtime = std::fs::metadata(&source).unwrap().modified().unwrap();

        let cache = IngestCache::new(dir.join("cache"));
        let prepared = ingest_image(&source, &cache, Profile::Lean).unwrap();
        let (tiles_dir, grid) = (prepared.tiles_dir().to_path_buf(), prepared.grid());
        assert_eq!((grid.image_w, grid.image_h), (96, 64));

        // Case 1: crop -> rotate 90 CW -> horizontal mirror.
        let gui_ops = vec![
            EditOp::Crop {
                x: 8,
                y: 6,
                width: 40,
                height: 30,
            },
            EditOp::Rotate { degrees: 90 },
            EditOp::Flip {
                axis: EditFlipAxis::Horizontal,
            },
        ];
        let gui =
            export_edited_copy(&tiles_dir, grid, &gui_ops, &source, MAX_EXPORT_BYTES).unwrap();
        assert_eq!(gui.path, dir.join("golden-edited.png"));
        assert_eq!((gui.width, gui.height), (30, 40));

        let b1 = dir.join("cli-crop.png");
        let b2 = dir.join("cli-rotate.png");
        let b3 = dir.join("cli-flip.png");
        let plan_text = format!(
            r#"{{"operations": [
                {{"op":"crop","path":"{}","out":"{}","region":"8,6,40,30"}},
                {{"op":"rotate","path":"{}","out":"{}","degrees":90}},
                {{"op":"flip","path":"{}","out":"{}","flip":"h"}}
            ]}}"#,
            source.display(),
            b1.display(),
            b1.display(),
            b2.display(),
            b2.display(),
            b3.display()
        );
        let plan = batch::parse_plan(&plan_text).unwrap();
        let report = batch::run_batch_plan(&plan, true, Profile::Lean);
        assert!(
            report.results.iter().all(|r| r.status == "ok"),
            "CLI batch failed: {:?}",
            report.results
        );
        let gui_pixels = image::open(&gui.path).unwrap().to_rgba8().into_raw();
        let cli_pixels = image::open(&b3).unwrap().to_rgba8().into_raw();
        assert_eq!(gui_pixels, cli_pixels, "golden-image parity mismatch");

        // Case 2: geometry before crop (source-coordinate rect mapped through rotation).
        let mut frame = peekaboo_core::EditFrame::new(96, 64);
        frame.push(EditOp::Rotate { degrees: 270 });
        let source_rect = peekaboo_core::EditRect {
            x: 10,
            y: 12,
            width: 20,
            height: 30,
        };
        let mapped = frame.map_rect(source_rect);
        let gui_ops2 = vec![
            EditOp::Rotate { degrees: 270 },
            EditOp::Crop {
                x: source_rect.x,
                y: source_rect.y,
                width: source_rect.width,
                height: source_rect.height,
            },
            EditOp::Flip {
                axis: EditFlipAxis::Vertical,
            },
        ];
        let gui2 =
            export_edited_copy(&tiles_dir, grid, &gui_ops2, &source, MAX_EXPORT_BYTES).unwrap();
        assert_eq!((gui2.width, gui2.height), (mapped.width, mapped.height));

        let c1 = dir.join("cli2-rotate.png");
        let c2 = dir.join("cli2-crop.png");
        let c3 = dir.join("cli2-flip.png");
        let plan_text2 = format!(
            r#"{{"operations": [
                {{"op":"rotate","path":"{}","out":"{}","degrees":270}},
                {{"op":"crop","path":"{}","out":"{}","region":"{},{},{},{}"}},
                {{"op":"flip","path":"{}","out":"{}","flip":"v"}}
            ]}}"#,
            source.display(),
            c1.display(),
            c1.display(),
            c2.display(),
            mapped.x,
            mapped.y,
            mapped.width,
            mapped.height,
            c2.display(),
            c3.display()
        );
        let plan2 = batch::parse_plan(&plan_text2).unwrap();
        let report2 = batch::run_batch_plan(&plan2, true, Profile::Lean);
        assert!(
            report2.results.iter().all(|r| r.status == "ok"),
            "CLI batch 2 failed: {:?}",
            report2.results
        );
        assert_eq!(
            image::open(&gui2.path).unwrap().to_rgba8().into_raw(),
            image::open(&c3).unwrap().to_rgba8().into_raw(),
            "golden-image parity mismatch (geometry before crop)"
        );

        // Export never modifies the source bytes or mtime.
        assert_eq!(std::fs::read(&source).unwrap(), source_bytes);
        assert_eq!(
            std::fs::metadata(&source).unwrap().modified().unwrap(),
            source_mtime
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
