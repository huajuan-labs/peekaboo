//! Read-only image analysis shared by the CLI and MCP surfaces: structural comparison and
//! single-pixel colour sampling.
//!
//! Both operations are read-only and honour [`DecodeLimits`]. Pixel sampling goes through
//! the [`TileCache`] pipeline: the decoded frame feeds a [`RegionDecoder`] and only the
//! 512 px tile containing the requested pixel is fetched through the cache.

use std::error::Error;
use std::path::Path;

use serde::Serialize;

use crate::ImageInfo;
use crate::cache::{RegionDecoder, TileCache, TileGrid};
use crate::decode::{DecodeLimits, decode_limited, inspect_limited};

/// Tile size used by [`pick_color`]; one 512x512 RGBA tile is the cache quota.
pub const PROBE_TILE_SIZE: u32 = 512;

/// Pixel-level difference between two images with identical dimensions.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PixelDiff {
    pub total_pixels: u64,
    pub changed_pixels: u64,
    pub changed_ratio: f64,
    pub max_channel_delta: u8,
    pub mean_abs_delta: f64,
}

/// Result of [`compare_images`]. Field names are part of the public JSON contract.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CompareResult {
    pub a: ImageInfo,
    pub b: ImageInfo,
    pub same_format: bool,
    pub same_dimensions: bool,
    pub same_color_type: bool,
    pub same_bytes: bool,
    pub metadata_equal: bool,
    /// Present only when both images have the same dimensions.
    pub pixels: Option<PixelDiff>,
    /// True when both images have the same dimensions and every RGBA pixel is equal.
    pub identical: bool,
}

/// Samples one pixel as RGBA plus a `#rrggbb` hex string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ColorSample {
    pub x: u32,
    pub y: u32,
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
    pub hex: String,
}

/// Compares two images: header metadata differences plus a pixel diff when dimensions match.
pub fn compare_images(
    a: &Path,
    b: &Path,
    limits: DecodeLimits,
) -> Result<CompareResult, Box<dyn Error>> {
    let a_info = inspect_limited(a, limits)?;
    let b_info = inspect_limited(b, limits)?;
    let same_format = a_info.format == b_info.format;
    let same_dimensions = a_info.width == b_info.width && a_info.height == b_info.height;
    let same_color_type = a_info.color_type == b_info.color_type;
    let same_bytes = a_info.bytes == b_info.bytes;
    let metadata_equal = same_format && same_dimensions && same_color_type && same_bytes;

    let (pixels, identical) = if same_dimensions {
        let a_pixels = decode_limited(a, limits)?.to_rgba8();
        let b_pixels = decode_limited(b, limits)?.to_rgba8();
        let total_pixels = u64::from(a_info.width) * u64::from(a_info.height);
        let mut changed_pixels = 0_u64;
        let mut max_channel_delta = 0_u8;
        let mut delta_sum = 0_u128;
        for (pa, pb) in a_pixels.pixels().zip(b_pixels.pixels()) {
            let mut differs = false;
            for channel in 0..4 {
                let delta = pa.0[channel].abs_diff(pb.0[channel]);
                if delta != 0 {
                    differs = true;
                    max_channel_delta = max_channel_delta.max(delta);
                    delta_sum += u128::from(delta);
                }
            }
            if differs {
                changed_pixels += 1;
            }
        }
        let changed_ratio = if total_pixels == 0 {
            0.0
        } else {
            changed_pixels as f64 / total_pixels as f64
        };
        let mean_abs_delta = if total_pixels == 0 {
            0.0
        } else {
            delta_sum as f64 / (total_pixels as f64 * 4.0)
        };
        (
            Some(PixelDiff {
                total_pixels,
                changed_pixels,
                changed_ratio,
                max_channel_delta,
                mean_abs_delta,
            }),
            changed_pixels == 0,
        )
    } else {
        (None, false)
    };

    Ok(CompareResult {
        a: a_info,
        b: b_info,
        same_format,
        same_dimensions,
        same_color_type,
        same_bytes,
        metadata_equal,
        pixels,
        identical,
    })
}

/// Samples the pixel at `(x, y)` through the [`TileCache`] pipeline: the image is decoded
/// under [`DecodeLimits`] into a worker-side [`RegionDecoder`] and only the 512 px tile
/// containing the pixel is fetched through the cache.
pub fn pick_color(path: &Path, x: u32, y: u32) -> Result<ColorSample, Box<dyn Error>> {
    let limits = DecodeLimits::default();
    let info = inspect_limited(path, limits)?;
    if x >= info.width || y >= info.height {
        return Err(format!(
            "pixel ({x}, {y}) is outside the {}x{} image",
            info.width, info.height
        )
        .into());
    }
    let rgba = decode_limited(path, limits)?.to_rgba8();
    let (width, height) = (rgba.width(), rgba.height());
    let grid = TileGrid::new(width, height, PROBE_TILE_SIZE);
    let decoder = RegionDecoder::new(width, height, rgba.into_raw())?;
    let quota = PROBE_TILE_SIZE as usize * PROBE_TILE_SIZE as usize * 4;
    let mut cache = TileCache::new(grid, decoder, quota);
    let (tx, ty) = (x / PROBE_TILE_SIZE, y / PROBE_TILE_SIZE);
    let sample = cache.with_tile(tx, ty, |tile| {
        let local_x = (x - tile.x) as usize;
        let local_y = (y - tile.y) as usize;
        let i = (local_y * tile.width as usize + local_x) * 4;
        let (r, g, b, a) = (
            tile.rgba[i],
            tile.rgba[i + 1],
            tile.rgba[i + 2],
            tile.rgba[i + 3],
        );
        ColorSample {
            x,
            y,
            r,
            g,
            b,
            a,
            hex: format!("#{r:02x}{g:02x}{b:02x}"),
        }
    })?;
    Ok(sample)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-analysis-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn compare_reports_metadata_and_pixel_differences() {
        let dir = temp_dir("compare");
        let a = dir.join("a.png");
        let b = dir.join("b.png");
        let c = dir.join("c.png");
        image::RgbaImage::from_pixel(16, 12, image::Rgba([10, 20, 30, 255]))
            .save(&a)
            .unwrap();
        image::RgbaImage::from_pixel(16, 12, image::Rgba([10, 20, 30, 255]))
            .save(&b)
            .unwrap();
        let mut changed = image::RgbaImage::from_pixel(16, 12, image::Rgba([10, 20, 30, 255]));
        changed.put_pixel(3, 4, image::Rgba([110, 20, 30, 255]));
        changed.save(&c).unwrap();

        let same = compare_images(&a, &b, DecodeLimits::default()).unwrap();
        assert!(same.metadata_equal);
        assert!(same.identical);
        let diff = same.pixels.unwrap();
        assert_eq!(diff.changed_pixels, 0);
        assert_eq!(diff.max_channel_delta, 0);
        assert_eq!(diff.total_pixels, 16 * 12);

        let changed_result = compare_images(&a, &c, DecodeLimits::default()).unwrap();
        assert!(changed_result.same_dimensions);
        assert!(!changed_result.identical);
        let diff = changed_result.pixels.unwrap();
        assert_eq!(diff.changed_pixels, 1);
        assert_eq!(diff.max_channel_delta, 100);
        assert!((diff.changed_ratio - 1.0 / (16.0 * 12.0)).abs() < 1e-9);
        assert!((diff.mean_abs_delta - 100.0 / (16.0 * 12.0 * 4.0)).abs() < 1e-9);

        let other = dir.join("other.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([1, 2, 3, 255]))
            .save(&other)
            .unwrap();
        let different_size = compare_images(&a, &other, DecodeLimits::default()).unwrap();
        assert!(!different_size.same_dimensions);
        assert!(!different_size.metadata_equal);
        assert!(!different_size.identical);
        assert!(different_size.pixels.is_none());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pick_color_samples_pixels_across_tile_boundaries() {
        let dir = temp_dir("pick");
        let png = dir.join("pixels.png");
        let mut image = image::RgbaImage::new(600, 300);
        image.put_pixel(0, 0, image::Rgba([1, 2, 3, 255]));
        image.put_pixel(520, 10, image::Rgba([200, 100, 50, 128]));
        image.put_pixel(599, 299, image::Rgba([9, 8, 7, 6]));
        image.save(&png).unwrap();

        let first = pick_color(&png, 0, 0).unwrap();
        assert_eq!(
            (first.r, first.g, first.b, first.a, first.hex.as_str()),
            (1, 2, 3, 255, "#010203")
        );
        let second = pick_color(&png, 520, 10).unwrap();
        assert_eq!(
            (second.r, second.g, second.b, second.a),
            (200, 100, 50, 128)
        );
        assert_eq!(second.hex, "#c86432");
        let corner = pick_color(&png, 599, 299).unwrap();
        assert_eq!((corner.r, corner.g, corner.b, corner.a), (9, 8, 7, 6));

        let err = pick_color(&png, 600, 0).unwrap_err().to_string();
        assert!(err.contains("outside the 600x300 image"), "{err}");

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
