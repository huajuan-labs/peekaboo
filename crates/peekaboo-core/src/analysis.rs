//! Read-only image analysis shared by the CLI and MCP surfaces: structural comparison and
//! single-pixel colour sampling.
//!
//! Both operations are read-only and honour [`DecodeLimits`] plus [`QuotaManager`] reservations
//! when using the profile/quota entry points. PNG (non-interlaced) and baseline JPEG inputs are
//! decoded forward in bounded RGBA bands ([`RowStream`]), never as a full frame; interlaced PNG
//! and progressive JPEG inputs fall back to `decode_limited` under the active `DecodeLimits`.

use std::error::Error;
use std::fmt;
use std::path::Path;

use serde::Serialize;

use crate::ImageInfo;
use crate::Profile;
use crate::decode::{DecodeError, DecodeLimits, ProfileError, decode_limited, inspect_limited};
use crate::quota::QuotaManager;
use crate::streaming::RowStream;

#[derive(Debug)]
struct OutOfBoundsError(String);

impl fmt::Display for OutOfBoundsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Error for OutOfBoundsError {}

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

fn accumulate_rgba_diff(
    a: &[u8],
    b: &[u8],
    changed_pixels: &mut u64,
    max_channel_delta: &mut u8,
    delta_sum: &mut u128,
) {
    for (pa, pb) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
        let mut differs = false;
        for channel in 0..4 {
            let delta = pa[channel].abs_diff(pb[channel]);
            if delta != 0 {
                differs = true;
                *max_channel_delta = (*max_channel_delta).max(delta);
                *delta_sum += u128::from(delta);
            }
        }
        if differs {
            *changed_pixels += 1;
        }
    }
}

fn build_compare_result(
    a_info: ImageInfo,
    b_info: ImageInfo,
    pixel_stats: Option<(u64, u8, u128)>,
) -> CompareResult {
    let same_format = a_info.format == b_info.format;
    let same_dimensions = a_info.width == b_info.width && a_info.height == b_info.height;
    let same_color_type = a_info.color_type == b_info.color_type;
    let same_bytes = a_info.bytes == b_info.bytes;
    let metadata_equal = same_format && same_dimensions && same_color_type && same_bytes;
    let (pixels, identical) = match pixel_stats {
        Some((changed_pixels, max_channel_delta, delta_sum)) => {
            let total_pixels = u64::from(a_info.width) * u64::from(a_info.height);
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
        }
        None => (None, false),
    };
    CompareResult {
        a: a_info,
        b: b_info,
        same_format,
        same_dimensions,
        same_color_type,
        same_bytes,
        metadata_equal,
        pixels,
        identical,
    }
}

/// Compares two images: header metadata differences plus a pixel diff when dimensions match.
/// Streams bands for PNG/baseline JPEG so 50 MP files never allocate a full frame.
pub fn compare_images(
    a: &Path,
    b: &Path,
    limits: DecodeLimits,
) -> Result<CompareResult, Box<dyn Error>> {
    let qm = QuotaManager::new(Profile::for_decode_limits(limits));
    compare_images_with_quota(a, b, limits, &qm)
}

/// [`compare_images`] with the profile's `DecodeLimits` and `QuotaManager`; errors name `profile`.
pub fn compare_images_with_profile(
    a: &Path,
    b: &Path,
    profile: Profile,
) -> Result<CompareResult, Box<dyn Error>> {
    let limits = DecodeLimits::for_profile(profile);
    let qm = QuotaManager::new(profile);
    compare_images_with_quota(a, b, limits, &qm).map_err(|e| ProfileError::wrap(profile, e))
}

/// [`compare_images`] sharing a caller-supplied [`QuotaManager`] for decode scratch reservations.
pub fn compare_images_with_quota(
    a: &Path,
    b: &Path,
    limits: DecodeLimits,
    quota: &QuotaManager,
) -> Result<CompareResult, Box<dyn Error>> {
    let a_info = inspect_limited(a, limits)?;
    let b_info = inspect_limited(b, limits)?;
    if a_info.width != b_info.width || a_info.height != b_info.height {
        return Ok(build_compare_result(a_info, b_info, None));
    }

    let stream_a = RowStream::open(a, limits, quota)?;
    let stream_b = RowStream::open(b, limits, quota)?;
    let mut changed_pixels = 0_u64;
    let mut max_channel_delta = 0_u8;
    let mut delta_sum = 0_u128;

    match (stream_a, stream_b) {
        (Some(mut sa), Some(mut sb)) => {
            let width = a_info.width;
            let height = a_info.height;
            let row_bytes = width as usize * 4;
            let mut y = 0_u32;
            while y < height {
                let ba = sa.next_band()?.ok_or_else(|| {
                    Box::new(DecodeError::Stream("stream A ended early".into())) as Box<dyn Error>
                })?;
                let bb = sb.next_band()?.ok_or_else(|| {
                    Box::new(DecodeError::Stream("stream B ended early".into())) as Box<dyn Error>
                })?;
                let common_rows = ba.len().min(bb.len()) / row_bytes;
                if common_rows == 0 {
                    return Err(Box::new(DecodeError::Stream(
                        "image stream returned zero rows".into(),
                    )));
                }
                let common = common_rows * row_bytes;
                accumulate_rgba_diff(
                    &ba[..common],
                    &bb[..common],
                    &mut changed_pixels,
                    &mut max_channel_delta,
                    &mut delta_sum,
                );
                y += common_rows as u32;
            }
        }
        (sa, sb) => {
            drop(sa);
            drop(sb);
            let a_rgba = decode_limited(a, limits)?.to_rgba8();
            let b_rgba = decode_limited(b, limits)?.to_rgba8();
            accumulate_rgba_diff(
                a_rgba.as_raw(),
                b_rgba.as_raw(),
                &mut changed_pixels,
                &mut max_channel_delta,
                &mut delta_sum,
            );
        }
    }

    Ok(build_compare_result(
        a_info,
        b_info,
        Some((changed_pixels, max_channel_delta, delta_sum)),
    ))
}

/// Samples the pixel at `(x, y)` using a streaming band read under the default profile.
/// Stops decoding as soon as the band containing row `y` is read.
pub fn pick_color(path: &Path, x: u32, y: u32) -> Result<ColorSample, Box<dyn Error>> {
    pick_color_with_quota(
        path,
        x,
        y,
        DecodeLimits::default(),
        &QuotaManager::new(Profile::Default),
    )
}

/// [`pick_color`] under an explicit memory profile; errors name the profile used.
pub fn pick_color_with_profile(
    path: &Path,
    x: u32,
    y: u32,
    profile: Profile,
) -> Result<ColorSample, Box<dyn Error>> {
    pick_color_with_quota(
        path,
        x,
        y,
        DecodeLimits::for_profile(profile),
        &QuotaManager::new(profile),
    )
    .map_err(|e| ProfileError::wrap(profile, e))
}

fn sample_from_rgba_pixel(px: &[u8], x: u32, y: u32) -> ColorSample {
    let (r, g, b, a) = (px[0], px[1], px[2], px[3]);
    ColorSample {
        x,
        y,
        r,
        g,
        b,
        a,
        hex: format!("#{r:02x}{g:02x}{b:02x}"),
    }
}

/// [`pick_color`] sharing a caller-supplied [`QuotaManager`] for decode scratch reservations.
pub fn pick_color_with_quota(
    path: &Path,
    x: u32,
    y: u32,
    limits: DecodeLimits,
    quota: &QuotaManager,
) -> Result<ColorSample, Box<dyn Error>> {
    let info = inspect_limited(path, limits)?;
    if x >= info.width || y >= info.height {
        return Err(OutOfBoundsError(format!(
            "pixel ({x}, {y}) is outside the {}x{} image",
            info.width, info.height
        ))
        .into());
    }
    if let Some(mut stream) = RowStream::open(path, limits, quota)? {
        let row_bytes = info.width as usize * 4;
        let band_rows = stream.band_rows() as u32;
        let target_band_start = (y / band_rows) * band_rows;
        let mut current_row = 0_u32;
        while current_row < target_band_start {
            let band = stream.next_band()?.ok_or_else(|| {
                Box::new(DecodeError::Stream(
                    "image stream ended before target row".into(),
                )) as Box<dyn Error>
            })?;
            current_row += (band.len() / row_bytes) as u32;
        }
        let band = stream.next_band()?.ok_or_else(|| {
            Box::new(DecodeError::Stream(
                "image stream ended at target band".into(),
            )) as Box<dyn Error>
        })?;
        let local_row = (y - current_row) as usize;
        let start = local_row * row_bytes + x as usize * 4;
        return Ok(sample_from_rgba_pixel(&band[start..start + 4], x, y));
    }

    // Interlaced PNG / progressive JPEG fallback: still bounded by DecodeLimits.
    let rgba = decode_limited(path, limits)?.to_rgba8();
    let start = ((y as usize * info.width as usize) + x as usize) * 4;
    Ok(sample_from_rgba_pixel(
        &rgba.as_raw()[start..start + 4],
        x,
        y,
    ))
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

    #[test]
    fn pick_color_and_histogram_use_display_oriented_coordinates() {
        let dir = temp_dir("orient-pick");
        for value in 2..=8_u8 {
            let path = dir.join(format!("o{value}.jpg"));
            crate::test_support::write_oriented_jpeg(&path, 64, 48, value);
            let (ew, eh) = crate::test_support::oriented_dims(64, 48, value);
            let expected = crate::test_support::expected_quadrants(value);

            for (qx, qy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let x = if qx == 0 { ew / 4 } else { ew * 3 / 4 };
                let y = if qy == 0 { eh / 4 } else { eh * 3 / 4 };
                let sample = pick_color(&path, x, y).unwrap();
                let want = expected.get_pixel(qx, qy).0;
                let got = [sample.r, sample.g, sample.b];
                assert!(
                    got.iter()
                        .zip(want.iter())
                        .all(|(a, b)| a.abs_diff(*b) <= 45),
                    "orientation {value} pick ({x},{y}): got {got:?}, want {want:?}"
                );
                assert_eq!(sample.a, 255);
            }
            let err = pick_color(&path, ew, 0).unwrap_err().to_string();
            assert!(
                err.contains(&format!("outside the {ew}x{eh} image")),
                "orientation {value}: {err}"
            );

            let hist = crate::histogram::histogram_file(&path).unwrap();
            assert_eq!(
                hist.sampled_pixels,
                u64::from(ew * eh),
                "orientation {value}"
            );
            assert_eq!(hist.red.iter().sum::<u64>(), u64::from(ew * eh));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
