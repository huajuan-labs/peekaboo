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
use crate::color::{ColorSpace, SrgbTransform, read_header};
use crate::decode::{DecodeError, DecodeLimits, ProfileError, decode_limited, inspect_limited};
use crate::display_color::RenderingIntent;
use crate::quota::QuotaManager;
use crate::region::{Region, RegionError};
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
    /// Bounding box of differing pixels in display-oriented source pixels, in
    /// absolute image coordinates inside the compared region; `None` when every
    /// compared pixel is equal. Computed during the streaming pass with no
    /// additional frame allocation (VIEW-03).
    pub changed_bbox: Option<Region>,
}

/// Running bounding box of differing pixels, in absolute source coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DiffBBox {
    min_x: u32,
    min_y: u32,
    max_x: u32,
    max_y: u32,
}

impl DiffBBox {
    fn include(&mut self, x: u32, y: u32) {
        self.min_x = self.min_x.min(x);
        self.min_y = self.min_y.min(y);
        self.max_x = self.max_x.max(x);
        self.max_y = self.max_y.max(y);
    }

    fn into_region(self) -> Region {
        Region {
            x: self.min_x,
            y: self.min_y,
            w: self.max_x - self.min_x + 1,
            h: self.max_y - self.min_y + 1,
        }
    }
}

/// Result of [`compare_images`]. Field names are part of the public JSON contract.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CompareResult {
    pub a: ImageInfo,
    pub b: ImageInfo,
    /// Region actually compared, in display-oriented source pixels. `None` only when the
    /// images have different dimensions and no region was requested (no pixel diff exists).
    pub region: Option<Region>,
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
    /// Region actually sampled: the requested region, or the whole image when none was given.
    pub region: Region,
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
    pub hex: String,
    /// Colour space of `r`/`g`/`b`/`hex`: `raw` by default, or the normalised space
    /// (`srgb`, `display-p3`, `adobe-rgb`, `rgb-icc`, `unmanaged`) under `--color-space srgb`.
    pub color_space: String,
    /// True when `--color-space srgb` was requested but the profile is unsupported, so the
    /// raw values were returned unchanged rather than guessed.
    pub color_unmanaged: bool,
}

#[allow(clippy::too_many_arguments)]
fn accumulate_rgba_diff(
    a: &[u8],
    b: &[u8],
    x0: u32,
    y: u32,
    changed_pixels: &mut u64,
    max_channel_delta: &mut u8,
    delta_sum: &mut u128,
    bbox: &mut Option<DiffBBox>,
) {
    for (index, (pa, pb)) in a
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0.iter())
        .enumerate()
    {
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
            let px = x0.saturating_add(index as u32);
            match bbox {
                Some(bbox) => bbox.include(px, y),
                None => {
                    *bbox = Some(DiffBBox {
                        min_x: px,
                        min_y: y,
                        max_x: px,
                        max_y: y,
                    });
                }
            }
        }
    }
}

fn build_compare_result(
    a_info: ImageInfo,
    b_info: ImageInfo,
    region: Option<Region>,
    pixel_stats: Option<(u64, u8, u128, Option<Region>)>,
) -> CompareResult {
    let same_format = a_info.format == b_info.format;
    let same_dimensions = a_info.width == b_info.width && a_info.height == b_info.height;
    let same_color_type = a_info.color_type == b_info.color_type;
    let same_bytes = a_info.bytes == b_info.bytes;
    let metadata_equal = same_format && same_dimensions && same_color_type && same_bytes;
    let (pixels, identical) = match pixel_stats {
        Some((changed_pixels, max_channel_delta, delta_sum, changed_bbox)) => {
            let total_pixels = region.map_or_else(
                || u64::from(a_info.width) * u64::from(a_info.height),
                |r| r.area(),
            );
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
                    changed_bbox: changed_bbox.filter(|_| changed_pixels > 0),
                }),
                changed_pixels == 0,
            )
        }
        None => (None, false),
    };
    CompareResult {
        a: a_info,
        b: b_info,
        region,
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
    compare_images_region_with_quota(a, b, None, limits, quota)
}

/// [`compare_images`] restricted to `region` (whole image when `None`) under an explicit
/// memory profile; errors name `profile`. Both images must contain the region (validated
/// against display dimensions; out-of-bounds is a structured `invalid_argument` error).
pub fn compare_images_region_with_profile(
    a: &Path,
    b: &Path,
    region: Option<Region>,
    profile: Profile,
) -> Result<CompareResult, Box<dyn Error>> {
    let limits = DecodeLimits::for_profile(profile);
    let qm = QuotaManager::new(profile);
    compare_images_region_with_quota(a, b, region, limits, &qm)
        .map_err(|e| ProfileError::wrap(profile, e))
}

/// [`compare_images_region_with_profile`] sharing a caller-supplied [`QuotaManager`].
///
/// When both images have the same display dimensions the pixel diff covers only `region`
/// (or the whole image when `None`); `pixels.total_pixels` is the region's pixel count and
/// `identical` means every pixel inside the compared region is equal. Streaming skips rows
/// outside the region, compares only the covering columns, and stops after the region's
/// last row.
pub fn compare_images_region_with_quota(
    a: &Path,
    b: &Path,
    region: Option<Region>,
    limits: DecodeLimits,
    quota: &QuotaManager,
) -> Result<CompareResult, Box<dyn Error>> {
    let a_info = inspect_limited(a, limits)?;
    let b_info = inspect_limited(b, limits)?;
    if let Some(r) = region {
        r.validate(a_info.width, a_info.height)?;
        r.validate(b_info.width, b_info.height)?;
    }
    if a_info.width != b_info.width || a_info.height != b_info.height {
        return Ok(build_compare_result(a_info, b_info, region, None));
    }
    let eff = region.unwrap_or_else(|| Region::full(a_info.width, a_info.height));

    let stream_a = RowStream::open(a, limits, quota)?;
    let stream_b = RowStream::open(b, limits, quota)?;
    let mut changed_pixels = 0_u64;
    let mut max_channel_delta = 0_u8;
    let mut delta_sum = 0_u128;
    let mut bbox: Option<DiffBBox> = None;
    let width = a_info.width as usize;
    let row_bytes = width * 4;
    let region_bottom = u64::from(eff.y) + u64::from(eff.h);
    let col_start = eff.x as usize * 4;
    let col_len = eff.w as usize * 4;

    match (stream_a, stream_b) {
        (Some(mut sa), Some(mut sb)) => {
            let mut y = 0_u32;
            let mut region_rows = 0_u64;
            while y < a_info.height {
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
                for r in 0..common_rows {
                    let gy = u64::from(y) + r as u64;
                    if gy < u64::from(eff.y) || gy >= region_bottom {
                        continue;
                    }
                    let start = r * row_bytes + col_start;
                    accumulate_rgba_diff(
                        &ba[start..start + col_len],
                        &bb[start..start + col_len],
                        eff.x,
                        gy as u32,
                        &mut changed_pixels,
                        &mut max_channel_delta,
                        &mut delta_sum,
                        &mut bbox,
                    );
                    region_rows += 1;
                }
                y += common_rows as u32;
                if u64::from(y) >= region_bottom {
                    break;
                }
            }
            if region_rows != u64::from(eff.h) {
                return Err(Box::new(DecodeError::Stream(format!(
                    "compared {region_rows} rows of the region but expected {}",
                    eff.h
                ))));
            }
        }
        (sa, sb) => {
            drop(sa);
            drop(sb);
            let a_rgba = decode_limited(a, limits)?.to_rgba8();
            let b_rgba = decode_limited(b, limits)?.to_rgba8();
            let a_raw = a_rgba.as_raw();
            let b_raw = b_rgba.as_raw();
            for gy in eff.y..eff.y + eff.h {
                let start = (gy as usize * width + eff.x as usize) * 4;
                accumulate_rgba_diff(
                    &a_raw[start..start + col_len],
                    &b_raw[start..start + col_len],
                    eff.x,
                    gy,
                    &mut changed_pixels,
                    &mut max_channel_delta,
                    &mut delta_sum,
                    &mut bbox,
                );
            }
        }
    }

    Ok(build_compare_result(
        a_info,
        b_info,
        Some(eff),
        Some((
            changed_pixels,
            max_channel_delta,
            delta_sum,
            bbox.map(DiffBBox::into_region),
        )),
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

fn sample_from_rgba_pixel(
    px: &[u8],
    x: u32,
    y: u32,
    region: Region,
    color_space: &ColorSpace,
    transform: Option<&SrgbTransform>,
    intent: RenderingIntent,
) -> ColorSample {
    let (r, g, b, a) = (px[0], px[1], px[2], px[3]);
    let (r, g, b) = match transform {
        Some(t) => t.convert_rgba8_with_intent(r, g, b, intent),
        None => (r, g, b),
    };
    ColorSample {
        x,
        y,
        region,
        r,
        g,
        b,
        a,
        hex: format!("#{r:02x}{g:02x}{b:02x}"),
        color_space: match color_space {
            ColorSpace::Raw => "raw".to_string(),
            ColorSpace::Srgb => transform
                .map(|t| t.color_space.clone())
                .unwrap_or_else(|| "srgb".to_string()),
        },
        color_unmanaged: transform.is_some_and(|t| t.color_unmanaged),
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
    pick_color_region_with_quota(path, x, y, None, limits, quota)
}

/// [`pick_color`] constrained to `region` (whole image when `None`) under an explicit memory
/// profile; errors name `profile`.
///
/// The sample point stays in absolute display-oriented source pixels and must lie inside the
/// region; a point outside the region or an out-of-bounds/non-positive region is a structured
/// `invalid_argument` error. The result reports the region actually used.
pub fn pick_color_region_with_profile(
    path: &Path,
    x: u32,
    y: u32,
    region: Option<Region>,
    profile: Profile,
) -> Result<ColorSample, Box<dyn Error>> {
    pick_color_region_with_color_space(path, x, y, region, profile, ColorSpace::Raw)
}

/// [`pick_color_region_with_profile`] with explicit `color_space` (`raw` or `srgb`, M3-04).
pub fn pick_color_region_with_color_space(
    path: &Path,
    x: u32,
    y: u32,
    region: Option<Region>,
    profile: Profile,
    color_space: ColorSpace,
) -> Result<ColorSample, Box<dyn Error>> {
    pick_color_region_with_color_space_and_intent(
        path,
        x,
        y,
        region,
        profile,
        color_space,
        RenderingIntent::RelativeColorimetric,
    )
}

/// [`pick_color_region_with_color_space`] with an explicit ICC rendering intent (M3-11).
pub fn pick_color_region_with_color_space_and_intent(
    path: &Path,
    x: u32,
    y: u32,
    region: Option<Region>,
    profile: Profile,
    color_space: ColorSpace,
    intent: RenderingIntent,
) -> Result<ColorSample, Box<dyn Error>> {
    pick_color_region_with_quota_and_color_space_and_intent(
        path,
        x,
        y,
        region,
        DecodeLimits::for_profile(profile),
        &QuotaManager::new(profile),
        color_space,
        intent,
    )
    .map_err(|e| ProfileError::wrap(profile, e))
}

/// [`pick_color_region_with_profile`] sharing a caller-supplied [`QuotaManager`].
pub fn pick_color_region_with_quota(
    path: &Path,
    x: u32,
    y: u32,
    region: Option<Region>,
    limits: DecodeLimits,
    quota: &QuotaManager,
) -> Result<ColorSample, Box<dyn Error>> {
    pick_color_region_with_quota_and_color_space(path, x, y, region, limits, quota, ColorSpace::Raw)
}

/// [`pick_color_region_with_quota`] with explicit `color_space` (M3-04).
pub fn pick_color_region_with_quota_and_color_space(
    path: &Path,
    x: u32,
    y: u32,
    region: Option<Region>,
    limits: DecodeLimits,
    quota: &QuotaManager,
    color_space: ColorSpace,
) -> Result<ColorSample, Box<dyn Error>> {
    pick_color_region_with_quota_and_color_space_and_intent(
        path,
        x,
        y,
        region,
        limits,
        quota,
        color_space,
        RenderingIntent::RelativeColorimetric,
    )
}

/// [`pick_color_region_with_quota_and_color_space`] with an explicit rendering intent (M3-11).
#[allow(clippy::too_many_arguments)]
pub fn pick_color_region_with_quota_and_color_space_and_intent(
    path: &Path,
    x: u32,
    y: u32,
    region: Option<Region>,
    limits: DecodeLimits,
    quota: &QuotaManager,
    color_space: ColorSpace,
    intent: RenderingIntent,
) -> Result<ColorSample, Box<dyn Error>> {
    let transform = match color_space {
        ColorSpace::Raw => None,
        ColorSpace::Srgb => read_header(path).map(|header| SrgbTransform::from_header(&header)),
    };
    let info = inspect_limited(path, limits)?;
    let eff = region.unwrap_or_else(|| Region::full(info.width, info.height));
    eff.validate(info.width, info.height)?;
    if x >= info.width || y >= info.height {
        return Err(OutOfBoundsError(format!(
            "pixel ({x}, {y}) is outside the {}x{} image",
            info.width, info.height
        ))
        .into());
    }
    if !eff.contains(x, y) {
        return Err(RegionError::new(format!(
            "pixel ({x}, {y}) is outside region ({}, {}, {}, {})",
            eff.x, eff.y, eff.w, eff.h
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
        return Ok(sample_from_rgba_pixel(
            &band[start..start + 4],
            x,
            y,
            eff,
            &color_space,
            transform.as_ref(),
            intent,
        ));
    }

    // Interlaced PNG / progressive JPEG fallback: still bounded by DecodeLimits.
    let rgba = decode_limited(path, limits)?.to_rgba8();
    let start = ((y as usize * info.width as usize) + x as usize) * 4;
    Ok(sample_from_rgba_pixel(
        &rgba.as_raw()[start..start + 4],
        x,
        y,
        eff,
        &color_space,
        transform.as_ref(),
        intent,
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
        assert_eq!(diff.changed_bbox, None);

        let changed_result = compare_images(&a, &c, DecodeLimits::default()).unwrap();
        assert!(changed_result.same_dimensions);
        assert!(!changed_result.identical);
        let diff = changed_result.pixels.unwrap();
        assert_eq!(diff.changed_pixels, 1);
        assert_eq!(diff.max_channel_delta, 100);
        assert!((diff.changed_ratio - 1.0 / (16.0 * 12.0)).abs() < 1e-9);
        assert!((diff.mean_abs_delta - 100.0 / (16.0 * 12.0 * 4.0)).abs() < 1e-9);
        assert_eq!(
            diff.changed_bbox,
            Some(Region {
                x: 3,
                y: 4,
                w: 1,
                h: 1
            })
        );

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

    #[test]
    fn region_pick_color_and_compare_scope_and_report_the_region() {
        let dir = temp_dir("region");
        let a = dir.join("a.png");
        let b = dir.join("b.png");
        image::RgbaImage::from_pixel(20, 10, image::Rgba([10, 20, 30, 255]))
            .save(&a)
            .unwrap();
        let mut changed = image::RgbaImage::from_pixel(20, 10, image::Rgba([10, 20, 30, 255]));
        changed.put_pixel(4, 5, image::Rgba([200, 100, 50, 255])); // inside region below
        changed.put_pixel(15, 5, image::Rgba([0, 0, 0, 255])); // outside region
        changed.save(&b).unwrap();

        let region = Region {
            x: 2,
            y: 2,
            w: 8,
            h: 6,
        };
        let sample =
            pick_color_region_with_profile(&a, 4, 5, Some(region), Profile::Default).unwrap();
        assert_eq!(sample.region, region);
        assert_eq!((sample.x, sample.y), (4, 5));
        assert_eq!((sample.r, sample.g, sample.b), (10, 20, 30));

        // Missing region reports the whole image as the region used.
        let full_sample = pick_color_with_profile(&a, 4, 5, Profile::Default).unwrap();
        assert_eq!(full_sample.region, Region::full(20, 10));

        // Sample point outside the region is a structured invalid_argument error.
        let err =
            pick_color_region_with_profile(&a, 1, 5, Some(region), Profile::Default).unwrap_err();
        let re = crate::region_error_of(err.as_ref()).unwrap();
        assert_eq!(re.code(), "invalid_argument");
        assert!(re.to_string().contains("outside region"), "{re}");
        // Out-of-bounds region is invalid_argument (never clamped).
        let oob = Region {
            x: 18,
            y: 0,
            w: 5,
            h: 4,
        };
        let err =
            pick_color_region_with_profile(&a, 18, 1, Some(oob), Profile::Default).unwrap_err();
        assert_eq!(
            crate::region_error_of(err.as_ref()).unwrap().code(),
            "invalid_argument"
        );

        // Compare restricted to a region: only changes inside the region count.
        let cmp =
            compare_images_region_with_profile(&a, &b, Some(region), Profile::Default).unwrap();
        assert_eq!(cmp.region, Some(region));
        assert!(!cmp.identical);
        let diff = cmp.pixels.unwrap();
        assert_eq!(diff.total_pixels, 8 * 6);
        assert_eq!(diff.changed_pixels, 1);
        assert_eq!(diff.max_channel_delta, 190);
        assert!((diff.changed_ratio - 1.0 / 48.0).abs() < 1e-9);
        assert!((diff.mean_abs_delta - 290.0 / (48.0 * 4.0)).abs() < 1e-9);
        // Bounding box is in absolute source pixels inside the compared region.
        assert_eq!(
            diff.changed_bbox,
            Some(Region {
                x: 4,
                y: 5,
                w: 1,
                h: 1
            })
        );

        // A region that excludes both changed pixels reports identical.
        let clean = Region {
            x: 10,
            y: 0,
            w: 5,
            h: 10,
        };
        let cmp_clean =
            compare_images_region_with_profile(&a, &b, Some(clean), Profile::Default).unwrap();
        assert_eq!(cmp_clean.region, Some(clean));
        assert!(cmp_clean.identical);
        let clean_diff = cmp_clean.pixels.unwrap();
        assert_eq!(clean_diff.changed_pixels, 0);
        assert_eq!(clean_diff.changed_bbox, None);

        // Missing region compares the full image and reports the full-image region.
        let cmp_full = compare_images_with_profile(&a, &b, Profile::Default).unwrap();
        assert_eq!(cmp_full.region, Some(Region::full(20, 10)));
        let diff_full = cmp_full.pixels.unwrap();
        assert_eq!(diff_full.total_pixels, 200);
        assert_eq!(diff_full.changed_pixels, 2);
        assert_eq!(
            diff_full.changed_bbox,
            Some(Region {
                x: 4,
                y: 5,
                w: 12,
                h: 1
            })
        );

        // Region is validated against both images.
        let small = dir.join("small.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([0, 0, 0, 255]))
            .save(&small)
            .unwrap();
        let err = compare_images_region_with_profile(&a, &small, Some(clean), Profile::Default)
            .unwrap_err();
        assert_eq!(
            crate::region_error_of(err.as_ref()).unwrap().code(),
            "invalid_argument"
        );
        // Mismatched dimensions without a region: no pixel diff, region null.
        let cmp_small = compare_images_with_profile(&a, &small, Profile::Default).unwrap();
        assert!(cmp_small.pixels.is_none());
        assert_eq!(cmp_small.region, None);

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
