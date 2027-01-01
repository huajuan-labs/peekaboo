//! Thumbnail generation.
//!
//! JPEG thumbnails are decoded at a native reduced IDCT scale (1/2, 1/4 or 1/8) chosen so
//! the scaled frame still covers the requested size, then downscaled. Non-interlaced PNGs
//! are streamed in bands through a box-filter downscaler that only keeps target-sized
//! accumulators in memory (`QuotaManager` `DecodeBuffers` reserved). Other formats and
//! interlaced/progressive inputs fall back to `decode_limited` under `DecodeLimits`.

use std::error::Error;
use std::path::{Path, PathBuf};

use crate::Profile;
use crate::decode::{
    DecodeError, DecodeLimits, ProfileError, StreamReader, decode_limited, inspect_limited,
};
use crate::exif::read_orientation;
use crate::quota::{Category, QuotaManager};
use crate::region::Region;
use crate::streaming::RowStream;
use image::{DynamicImage, ImageFormat, RgbImage, RgbaImage};
use zune_jpeg::zune_core::options::DecoderOptions;
use zune_jpeg::{JpegDecoder, JpegScale};

/// Native reduced-IDCT scales from most to least reduced.
const JPEG_SCALES: [JpegScale; 3] = [JpegScale::Eighth, JpegScale::Quarter, JpegScale::Half];

/// Decoded RGBA thumbnail returned by [`thumbnail_rgba`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThumbnailImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl ThumbnailImage {
    /// Byte size of the pixel buffer, used for thumbnail-cache accounting.
    pub fn bytes(&self) -> usize {
        self.rgba.len()
    }
}

/// Result of a region-aware thumbnail write: the output path and the region actually used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThumbnailOutcome {
    pub path: PathBuf,
    pub region: Region,
}

/// Default thumbnail destination: `<stem>_thumb.png` next to the input file.
pub fn default_thumb_path(input: &Path) -> PathBuf {
    let mut out = input.to_path_buf();
    let stem = input.file_stem().unwrap_or_default().to_string_lossy();
    out.set_file_name(format!("{stem}_thumb.png"));
    out
}

/// Writes a downscaled PNG thumbnail and returns its path.
///
/// JPEG inputs are decoded at a reduced IDCT scale (see [`scaled_jpeg_thumbnail`]); other
/// formats decode at full size and then downscale.
pub fn write_thumbnail(
    input: &Path,
    size: u32,
    out: Option<&Path>,
) -> Result<PathBuf, Box<dyn Error>> {
    write_thumbnail_with_limits(input, size, out, DecodeLimits::default())
}

/// Same as [`write_thumbnail`] with explicit allocation limits; oversized dimensions or decode
/// buffers fail with [`DecodeError`] before any pixel allocation.
pub fn write_thumbnail_with_limits(
    input: &Path,
    size: u32,
    out: Option<&Path>,
    limits: DecodeLimits,
) -> Result<PathBuf, Box<dyn Error>> {
    write_thumbnail_with_quota(
        input,
        size,
        out,
        limits,
        &QuotaManager::new(Profile::for_decode_limits(limits)),
    )
}

/// [`write_thumbnail_with_limits`] under an explicit memory profile; errors name `profile`.
pub fn write_thumbnail_with_profile(
    input: &Path,
    size: u32,
    out: Option<&Path>,
    profile: Profile,
) -> Result<PathBuf, Box<dyn Error>> {
    write_thumbnail_region_with_profile(input, size, out, None, profile).map(|o| o.path)
}

/// [`write_thumbnail_with_profile`] cropped to `region` (whole image when `None`).
///
/// The region is validated against display-oriented source dimensions before any pixel is
/// decoded; non-positive or out-of-bounds regions fail with a structured `invalid_argument`
/// [`RegionError`] and are never clamped. The returned [`ThumbnailOutcome`] reports the region
/// actually used. Cropped reads stream covering bands/rows only (PNG and baseline JPEG) or
/// fall back to `decode_limited`, staying within the selected profile.
pub fn write_thumbnail_region_with_profile(
    input: &Path,
    size: u32,
    out: Option<&Path>,
    region: Option<Region>,
    profile: Profile,
) -> Result<ThumbnailOutcome, Box<dyn Error>> {
    write_thumbnail_region_with_quota(
        input,
        size,
        out,
        region,
        DecodeLimits::for_profile(profile),
        &QuotaManager::new(profile),
        crate::meta::MetaPolicy::default(),
    )
    .map_err(|e| ProfileError::wrap(profile, e))
}

fn write_thumbnail_with_quota(
    input: &Path,
    size: u32,
    out: Option<&Path>,
    limits: DecodeLimits,
    quota: &QuotaManager,
) -> Result<PathBuf, Box<dyn Error>> {
    write_thumbnail_region_with_quota(
        input,
        size,
        out,
        None,
        limits,
        quota,
        crate::meta::MetaPolicy::default(),
    )
    .map(|o| o.path)
}

fn write_thumbnail_region_with_quota(
    input: &Path,
    size: u32,
    out: Option<&Path>,
    region: Option<Region>,
    limits: DecodeLimits,
    quota: &QuotaManager,
    policy: crate::meta::MetaPolicy,
) -> Result<ThumbnailOutcome, Box<dyn Error>> {
    let info = inspect_limited(input, limits)?;
    let eff = region.unwrap_or_else(|| Region::full(info.width, info.height));
    eff.validate(info.width, info.height)?;
    let thumb = scaled_thumbnail(input, size, limits, quota, region)?;
    let out = out.map_or_else(|| default_thumb_path(input), Path::to_path_buf);
    // Never overwrite the source image, even if --out points at it (directly or via a symlink).
    if same_file(input, &out)? {
        return Err(format!("refusing to overwrite the input file '{}'", input.display()).into());
    }
    write_thumbnail_file(&thumb, input, &out, &policy)?;
    Ok(ThumbnailOutcome {
        path: out,
        region: eff,
    })
}

/// Writes a resized output honouring a [`MetaPolicy`] (AGENT-07): the default
/// strips every metadata segment, `keep_icc` / `keep_exif` re-embed the source
/// segments and fail loudly when the source does not carry them. Pixel
/// dimensions come from the resize itself; metadata never changes them.
pub fn write_thumbnail_file(
    thumb: &image::DynamicImage,
    input: &Path,
    out: &Path,
    policy: &crate::meta::MetaPolicy,
) -> Result<(), Box<dyn Error>> {
    let source = if policy.needs_source() {
        let source_format = image::ImageFormat::from_path(input).unwrap_or(image::ImageFormat::Png);
        let source = crate::meta::SourceMetadata::read(input, source_format)
            .map_err(|e| -> Box<dyn Error> { e.into() })?;
        source
            .require(*policy, input)
            .map_err(|e| -> Box<dyn Error> { e.into() })?;
        source
    } else {
        crate::meta::SourceMetadata::default()
    };
    let format = image::ImageFormat::from_path(out).unwrap_or(image::ImageFormat::Png);
    crate::meta::save_dynamic_with_meta(thumb, out, format, policy, &source)
        .map_err(|e| -> Box<dyn Error> { e.into() })
}

/// [`write_thumbnail_region_with_profile`] with an explicit [`crate::meta::MetaPolicy`]
/// (AGENT-07), used by the MCP `thumbnail` tool.
pub fn write_thumbnail_region_with_policy(
    input: &Path,
    size: u32,
    out: Option<&Path>,
    region: Option<Region>,
    profile: Profile,
    policy: crate::meta::MetaPolicy,
) -> Result<ThumbnailOutcome, Box<dyn Error>> {
    write_thumbnail_region_with_quota(
        input,
        size,
        out,
        region,
        DecodeLimits::for_profile(profile),
        &QuotaManager::new(profile),
        policy,
    )
    .map_err(|e| crate::decode::ProfileError::wrap(profile, e))
}

/// [`write_thumbnail_with_profile`] with an explicit metadata policy (AGENT-07).
pub fn write_thumbnail_with_meta(
    input: &Path,
    size: u32,
    out: Option<&Path>,
    profile: Profile,
    policy: crate::meta::MetaPolicy,
) -> Result<PathBuf, Box<dyn Error>> {
    write_thumbnail_region_with_quota(
        input,
        size,
        out,
        None,
        DecodeLimits::for_profile(profile),
        &QuotaManager::new(profile),
        policy,
    )
    .map(|o| o.path)
    .map_err(|e| crate::decode::ProfileError::wrap(profile, e))
}

/// Decodes a thumbnail as RGBA pixels without touching the filesystem for output.
///
/// JPEG inputs go through the reduced-IDCT scaled decoder; other formats decode within
/// `limits` and downscale. Used by the viewer's thumbnail strip and any embedder that wants
/// decoded thumbnails instead of a PNG file.
pub fn thumbnail_rgba(
    input: &Path,
    size: u32,
    limits: DecodeLimits,
) -> Result<ThumbnailImage, Box<dyn Error>> {
    thumbnail_rgba_region(input, size, limits, None)
}

/// Region-aware variant of [`thumbnail_rgba`] that decodes only the requested display-oriented
/// ROI (streaming bands for PNG and baseline JPEG) and writes nothing to the filesystem.
pub fn thumbnail_rgba_region(
    input: &Path,
    size: u32,
    limits: DecodeLimits,
    region: Option<Region>,
) -> Result<ThumbnailImage, Box<dyn Error>> {
    if let Some(region) = region {
        let info = inspect_limited(input, limits)?;
        region.validate(info.width, info.height)?;
    }
    let image = scaled_thumbnail(
        input,
        size,
        limits,
        &QuotaManager::new(Profile::for_decode_limits(limits)),
        region,
    )?
    .to_rgba8();
    let (width, height) = image.dimensions();
    Ok(ThumbnailImage {
        width,
        height,
        rgba: image.into_raw(),
    })
}

/// Shared decode path: scaled JPEG decode when a reduced scale covers `size`, streaming
/// box-filter downscale for non-interlaced PNG, and `decode_limited` for the rest.
///
/// With `region` set, only that display-oriented rectangle is thumbnailed: PNG and baseline
/// JPEG stream bands and accumulate only covering rows/columns; other inputs (or interlaced /
/// progressive files) fall back to `decode_limited` followed by a crop.
fn scaled_thumbnail(
    input: &Path,
    size: u32,
    limits: DecodeLimits,
    quota: &QuotaManager,
    region: Option<Region>,
) -> Result<DynamicImage, Box<dyn Error>> {
    if let Some(region) = region {
        if let Some(thumb) = streaming_band_thumbnail(input, size, limits, quota, Some(region))? {
            return Ok(fit_thumbnail(thumb, size));
        }
        let image = decode_limited(input, limits)?;
        return Ok(fit_thumbnail(crop_region(image, region)?, size));
    }
    let format = image::ImageReader::open(input)?
        .with_guessed_format()?
        .format();
    match format {
        Some(ImageFormat::Jpeg) => {
            let orientation = read_orientation(input);
            match scaled_jpeg_thumbnail(input, size, limits)? {
                Some(mut thumb) => {
                    thumb.apply_orientation(orientation);
                    Ok(fit_thumbnail(thumb, size))
                }
                None => Ok(fit_thumbnail(decode_limited(input, limits)?, size)),
            }
        }
        Some(ImageFormat::Png) => {
            if let Some(thumb) = streaming_band_thumbnail(input, size, limits, quota, None)? {
                Ok(fit_thumbnail(thumb, size))
            } else {
                Ok(fit_thumbnail(decode_limited(input, limits)?, size))
            }
        }
        _ => Ok(fit_thumbnail(decode_limited(input, limits)?, size)),
    }
}

/// Crops a display-oriented image to `region`, refusing out-of-bounds rectangles.
fn crop_region(image: DynamicImage, region: Region) -> Result<DynamicImage, Box<dyn Error>> {
    region.validate(image.width(), image.height())?;
    Ok(image.crop_imm(region.x, region.y, region.w, region.h))
}

/// Downscales to fit `size` on the longest edge without ever upscaling small images.
fn fit_thumbnail(image: DynamicImage, size: u32) -> DynamicImage {
    let (width, height) = (image.width(), image.height());
    if width <= size && height <= size {
        image
    } else {
        image.thumbnail(size, size)
    }
}

fn thumbnail_target_dims(width: u32, height: u32, size: u32) -> (u32, u32) {
    if width <= size && height <= size {
        return (width.max(1), height.max(1));
    }
    let ratio =
        (f64::from(size) / f64::from(width.max(1))).min(f64::from(size) / f64::from(height.max(1)));
    let tw = ((f64::from(width) * ratio).round() as u64).max(1) as u32;
    let th = ((f64::from(height) * ratio).round() as u64).max(1) as u32;
    (tw, th)
}

/// Box-filter downscale of a non-interlaced PNG or baseline JPEG streamed in bands, holding
/// only target-sized accumulators in memory. With `region` set, only rows/columns inside that
/// display-oriented rectangle contribute and the target size is derived from the region's
/// dimensions. Returns `None` for interlaced PNG / progressive JPEG (caller falls back to
/// `decode_limited`).
fn streaming_band_thumbnail(
    input: &Path,
    size: u32,
    limits: DecodeLimits,
    quota: &QuotaManager,
    region: Option<Region>,
) -> Result<Option<DynamicImage>, Box<dyn Error>> {
    let Some(mut stream) = RowStream::open(input, limits, quota)? else {
        return Ok(None);
    };
    let (width, height) = (stream.width(), stream.height());
    let eff = region.unwrap_or_else(|| Region::full(width, height));
    eff.validate(width, height)?;
    let (tw, th) = thumbnail_target_dims(eff.w, eff.h, size);
    limits.check_alloc(u64::from(tw) * u64::from(th) * 4)?;

    // Accumulators: th rows x tw columns x RGBA f32 sums. Plus one horizontally reduced row.
    let acc_elems = th as usize * tw as usize * 4;
    let acc_bytes = acc_elems * size_of::<f32>() + tw as usize * 4 * size_of::<f32>();
    let _acc_res = quota
        .reserve(Category::DecodeBuffers, acc_bytes)
        .map_err(|e| DecodeError::from_quota(quota, e))?;
    let mut acc = vec![0_f32; acc_elems];
    let mut row_horiz = vec![0_f32; tw as usize * 4];

    let wf = eff.w as f32;
    let hf = eff.h as f32;
    let twf = tw as f32;
    let thf = th as f32;

    // Precompute horizontal overlap ranges per target column once (small: 2 indices per col).
    let mut x_spans: Vec<(usize, usize)> = Vec::with_capacity(tw as usize);
    for tx in 0..tw as usize {
        let x0 = tx as f32 * wf / twf;
        let x1 = (tx + 1) as f32 * wf / twf;
        let s_start = x0.floor() as usize;
        let s_end = (x1.ceil() as usize).min(eff.w as usize);
        x_spans.push((s_start, s_end));
    }

    let region_top = eff.y as usize;
    let region_bottom = region_top + eff.h as usize;
    let mut row_index = 0_usize;
    while let Some(band) = stream.next_band()? {
        let band_rows = band.len() / (width as usize * 4);
        for r in 0..band_rows {
            let gy = row_index + r;
            if gy < region_top || gy >= region_bottom {
                continue;
            }
            let sy = gy - region_top;
            let sy0 = sy as f32;
            let sy1 = sy0 + 1.0;
            // Accumulate horizontally averaged source row into overlapping target rows.
            let ty_start = ((sy0 * thf / hf).floor() as usize).min(th as usize - 1);
            let ty_end = (((sy1 * thf / hf).ceil() as usize).min(th as usize)).max(ty_start + 1);
            let row_slice = &band[r * width as usize * 4..(r + 1) * width as usize * 4];

            for (tx, &(s_start, s_end)) in x_spans.iter().enumerate() {
                let x0 = tx as f32 * wf / twf;
                let x1 = (tx + 1) as f32 * wf / twf;
                let mut c = [0_f32; 4];
                for sx in s_start..s_end {
                    let wx = (sx as f32 + 1.0).min(x1) - (sx as f32).max(x0);
                    if wx <= 0.0 {
                        continue;
                    }
                    let gx = eff.x as usize + sx;
                    let px = &row_slice[gx * 4..gx * 4 + 4];
                    c[0] += wx * f32::from(px[0]);
                    c[1] += wx * f32::from(px[1]);
                    c[2] += wx * f32::from(px[2]);
                    c[3] += wx * f32::from(px[3]);
                }
                let inv_span = twf / wf; // 1 / (x1 - x0)
                row_horiz[tx * 4] = c[0] * inv_span;
                row_horiz[tx * 4 + 1] = c[1] * inv_span;
                row_horiz[tx * 4 + 2] = c[2] * inv_span;
                row_horiz[tx * 4 + 3] = c[3] * inv_span;
            }

            for ty in ty_start..ty_end {
                let y0 = ty as f32 * hf / thf;
                let y1 = (ty + 1) as f32 * hf / thf;
                let wy = sy1.min(y1) - sy0.max(y0);
                if wy <= 0.0 {
                    continue;
                }
                let dst = &mut acc[ty * tw as usize * 4..(ty + 1) * tw as usize * 4];
                for (d, &h) in dst.iter_mut().zip(row_horiz.iter()) {
                    *d += wy * h;
                }
            }
        }
        row_index += band_rows;
        if row_index >= region_bottom {
            break;
        }
    }
    if row_index < region_bottom {
        return Err(Box::new(DecodeError::Stream(format!(
            "stream ended after {row_index} rows before region bottom {region_bottom}"
        ))));
    }

    let inv_y_span = thf / hf; // 1 / (H / th)
    let mut out = RgbaImage::new(tw, th);
    for (px, c) in out
        .as_mut()
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(acc.as_chunks::<4>().0.iter())
    {
        for ch in 0..4 {
            px[ch] = (c[ch] * inv_y_span).round().clamp(0.0, 255.0) as u8;
        }
    }
    Ok(Some(DynamicImage::ImageRgba8(out)))
}

/// True when `out` resolves to the same existing file as `input`.
pub(crate) fn same_file(input: &Path, out: &Path) -> Result<bool, Box<dyn Error>> {
    let input = std::fs::canonicalize(input)?;
    let out = if out.exists() {
        std::fs::canonicalize(out)?
    } else {
        let parent = out.parent().unwrap_or_else(|| Path::new("."));
        std::fs::canonicalize(parent)?.join(out.file_name().unwrap_or_default())
    };
    Ok(input == out)
}

/// Picks the most reduced JPEG IDCT scale whose scaled frame still covers `size` on its
/// longest edge. Returns `None` when even half scale would be smaller than `size`.
fn choose_jpeg_scale(width: u32, height: u32, size: u32) -> Option<JpegScale> {
    let longest = u64::from(width.max(height));
    JPEG_SCALES.into_iter().find(|scale| {
        let numerator = scale.numerator() as u64;
        let denominator = scale.denominator() as u64;
        (longest * numerator).div_ceil(denominator) >= u64::from(size)
    })
}

/// Decodes a JPEG at the most reduced native IDCT scale that still covers `size` and
/// downscales it to `size`.
///
/// Returns `Ok(None)` when no reduced scale covers `size` (a small image) or the JPEG has
/// no reduced-IDCT frame (e.g. lossless), so the caller can fall back to a normal decode.
fn scaled_jpeg_thumbnail(
    input: &Path,
    size: u32,
    limits: DecodeLimits,
) -> Result<Option<DynamicImage>, Box<dyn Error>> {
    // Stream the JPEG through a 1 MiB window: the 22 MB 50 MP file is never
    // materialised as one buffer, keeping peak RSS near the scaled frame size.
    let reader = StreamReader::open(input)?;
    // Cap the declared header dimensions before creating the decoder's internal buffers.
    let options = DecoderOptions::default()
        .set_max_width(limits.max_width as usize)
        .set_max_height(limits.max_height as usize);
    let mut decoder = JpegDecoder::new_with_options(reader, options);
    decoder.decode_headers()?;
    let (width, height) = decoder
        .dimensions()
        .ok_or("JPEG header did not report dimensions")?;
    let width = u32::try_from(width)?;
    let height = u32::try_from(height)?;
    limits.check_dimensions(width, height)?;
    let Some(scale) = choose_jpeg_scale(width, height, size) else {
        return Ok(None);
    };
    let Some((scaled_w, scaled_h)) = decoder.scaled_dimensions(scale) else {
        return Ok(None);
    };
    let buffer_len = decoder
        .scaled_output_buffer_size(scale)
        .ok_or("JPEG scaled output size overflow")?;
    limits.check_alloc(buffer_len as u64)?;
    let mut pixels = vec![0_u8; buffer_len];
    decoder.decode_scaled_into(scale, &mut pixels)?;
    let scaled = RgbImage::from_raw(scaled_w as u32, scaled_h as u32, pixels)
        .ok_or("JPEG scaled decode returned an unexpected buffer size")?;
    Ok(Some(DynamicImage::ImageRgb8(scaled).thumbnail(size, size)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::STREAM_BUFFER_BYTES;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-thumb-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Solid-quadrant RGB image: left half red, right half blue.
    fn quadrant_jpeg(path: &Path, width: u32, height: u32) {
        let mut rgb = RgbImage::new(width, height);
        for y in 0..height {
            for x in 0..width {
                let px = if x < width / 2 {
                    image::Rgb([220, 30, 30])
                } else {
                    image::Rgb([30, 30, 220])
                };
                rgb.put_pixel(x, y, px);
            }
        }
        rgb.save(path).unwrap();
    }

    #[test]
    fn default_thumbnail_stays_beside_input() {
        let p = default_thumb_path(Path::new("some/dir/photo.jpeg"));
        assert_eq!(p, PathBuf::from("some/dir/photo_thumb.png"));
    }

    #[test]
    fn choose_jpeg_scale_picks_the_most_reduced_scale_that_still_covers_the_size() {
        // 50 MP: 1/8 is still 1086 px on the longest edge.
        assert_eq!(choose_jpeg_scale(8688, 5792, 128), Some(JpegScale::Eighth));
        // Exact boundary: 1024 / 8 = 128 covers the target.
        assert_eq!(choose_jpeg_scale(1024, 768, 128), Some(JpegScale::Eighth));
        // 1000 / 8 = 125 < 128, so fall back to quarter scale.
        assert_eq!(choose_jpeg_scale(1000, 800, 128), Some(JpegScale::Quarter));
        // 300 / 8 and / 4 are too small, half scale (150) covers 128.
        assert_eq!(choose_jpeg_scale(300, 200, 128), Some(JpegScale::Half));
        // 200 / 2 = 100 < 128: no reduced scale fits.
        assert_eq!(choose_jpeg_scale(200, 150, 128), None);
        assert_eq!(choose_jpeg_scale(0, 0, 128), None);
    }

    /// Acceptance: a JPEG is decoded at a reduced IDCT scale, not at full resolution.
    #[test]
    fn jpeg_thumbnail_decodes_at_a_reduced_scale() {
        let dir = temp_dir("scaled");
        let jpeg = dir.join("photo.jpg");
        quadrant_jpeg(&jpeg, 1024, 768);

        // 1024 / 8 = 128 covers a 128 px target, so the decoded frame is 128x96.
        let scale = choose_jpeg_scale(1024, 768, 128).unwrap();
        assert_eq!(scale, JpegScale::Eighth);

        let out = write_thumbnail(&jpeg, 128, None).unwrap();
        assert_eq!(out, dir.join("photo_thumb.png"));
        let thumb = image::open(&out).unwrap().to_rgb8();
        assert_eq!((thumb.width(), thumb.height()), (128, 96));
        // Left half red, right half blue survive scaled decode + downscale.
        let left = thumb.get_pixel(32, 48);
        let right = thumb.get_pixel(96, 48);
        assert!(left[0] > 170 && left[2] < 90, "left pixel {left:?}");
        assert!(right[2] > 170 && right[0] < 90, "right pixel {right:?}");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Acceptance for the streaming reader: a JPEG larger than the 1 MiB window decodes
    /// correctly across refills and header seeks.
    #[test]
    fn jpeg_larger_than_the_stream_window_decodes_correctly() {
        let dir = temp_dir("large");
        let jpeg = dir.join("large.jpg");
        let (width, height) = (2048_u32, 1536_u32);
        let mut rgb = RgbImage::new(width, height);
        for y in 0..height {
            for x in 0..width {
                let px = if x < width / 2 {
                    image::Rgb([
                        ((x * 7 + y * 13) % 256) as u8,
                        40,
                        200_u8.wrapping_sub((y % 120) as u8),
                    ])
                } else {
                    image::Rgb([
                        200_u8.wrapping_sub((x % 120) as u8),
                        ((x * 11 + y * 3) % 256) as u8,
                        30,
                    ])
                };
                rgb.put_pixel(x, y, px);
            }
        }
        rgb.save(&jpeg).unwrap();
        let size = std::fs::metadata(&jpeg).unwrap().len();
        assert!(
            size > STREAM_BUFFER_BYTES as u64,
            "fixture is only {size} bytes; it must exceed the stream window"
        );

        let out = write_thumbnail(&jpeg, 128, None).unwrap();
        let thumb = image::open(&out).unwrap().to_rgb8();
        assert_eq!((thumb.width(), thumb.height()), (128, 96));
        let left = thumb.get_pixel(32, 48);
        let right = thumb.get_pixel(96, 48);
        assert!(left[2] > 100 && left[1] < 80, "left pixel {left:?}");
        assert!(right[0] > 80 && right[2] < 80, "right pixel {right:?}");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn small_jpeg_falls_back_to_full_decode_and_downscales() {
        let dir = temp_dir("small");
        let jpeg = dir.join("small.jpg");
        quadrant_jpeg(&jpeg, 200, 150);
        assert_eq!(choose_jpeg_scale(200, 150, 128), None);

        let out = dir.join("small_thumb.png");
        let written = write_thumbnail(&jpeg, 128, Some(&out)).unwrap();
        assert_eq!(written, out);
        let thumb = image::open(&out).unwrap();
        assert_eq!(thumb.width(), 128);
        assert_eq!(thumb.height(), 96);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn png_thumbnail_still_works_through_the_full_decode_path() {
        let dir = temp_dir("png");
        let png = dir.join("sample.png");
        image::RgbImage::from_fn(64, 48, |x, y| {
            image::Rgb([(x * 4) as u8, (y * 4) as u8, 128])
        })
        .save(&png)
        .unwrap();

        let out = write_thumbnail(&png, 32, None).unwrap();
        let thumb = image::open(&out).unwrap();
        assert_eq!((thumb.width(), thumb.height()), (32, 24));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn scaled_jpeg_thumbnail_honours_explicit_decode_limits() {
        let dir = temp_dir("limits");
        let jpeg = dir.join("photo.jpg");
        quadrant_jpeg(&jpeg, 1024, 768);

        // Dimension cap below the declared width must reject before allocating the scaled buffer.
        let narrow = DecodeLimits {
            max_width: 512,
            ..DecodeLimits::default()
        };
        assert!(write_thumbnail_with_limits(&jpeg, 128, None, narrow).is_err());

        // 1/8 scale of 1024x768 is 128x96 RGB = 36,864 bytes.
        let tight = DecodeLimits {
            max_alloc_bytes: 36_863,
            ..DecodeLimits::default()
        };
        assert!(write_thumbnail_with_limits(&jpeg, 128, None, tight).is_err());

        let enough = DecodeLimits {
            max_alloc_bytes: 36_864,
            ..DecodeLimits::default()
        };
        let out = dir.join("ok_thumb.png");
        assert!(write_thumbnail_with_limits(&jpeg, 128, Some(&out), enough).is_ok());
        assert!(out.exists());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn thumbnail_rgba_uses_the_scaled_jpeg_path_and_returns_opaque_pixels() {
        let dir = temp_dir("rgba");
        let jpeg = dir.join("photo.jpg");
        quadrant_jpeg(&jpeg, 1024, 768);

        let thumb = thumbnail_rgba(&jpeg, 128, DecodeLimits::default()).unwrap();
        assert_eq!((thumb.width, thumb.height), (128, 96));
        assert_eq!(thumb.rgba.len(), 128 * 96 * 4);
        assert_eq!(thumb.bytes(), 128 * 96 * 4);
        assert!(thumb.rgba.as_chunks::<4>().0.iter().all(|px| px[3] == 255));
        let at = |x: usize, y: usize| {
            let i = (y * 128 + x) * 4;
            [thumb.rgba[i], thumb.rgba[i + 1], thumb.rgba[i + 2]]
        };
        let left = at(32, 48);
        let right = at(96, 48);
        assert!(left[0] > 170 && left[2] < 90, "left pixel {left:?}");
        assert!(right[2] > 170 && right[0] < 90, "right pixel {right:?}");

        // PNG goes through the full-decode path and still returns RGBA.
        let png = dir.join("sample.png");
        image::RgbImage::from_pixel(64, 48, image::Rgb([9, 8, 7]))
            .save(&png)
            .unwrap();
        let png_thumb = thumbnail_rgba(&png, 32, DecodeLimits::default()).unwrap();
        assert_eq!((png_thumb.width, png_thumb.height), (32, 24));
        assert_eq!(&png_thumb.rgba[..4], &[9, 8, 7, 255]);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Acceptance: no write operation may clobber the input file, even when --out targets it.
    #[test]
    fn thumbnail_refuses_to_overwrite_the_input_file() {
        let dir = temp_dir("no-clobber");
        let png = dir.join("sample.png");
        image::RgbImage::from_fn(32, 24, |_, _| image::Rgb([7, 8, 9]))
            .save(&png)
            .unwrap();
        let before = std::fs::read(&png).unwrap();

        let err = write_thumbnail(&png, 16, Some(&png)).unwrap_err();
        assert!(err.to_string().contains("refusing to overwrite"));
        assert_eq!(std::fs::read(&png).unwrap(), before);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn exif_orientation_applies_to_thumbnails_and_writes_upright_png() {
        let dir = temp_dir("orientation");
        for value in 2..=8_u8 {
            let jpeg = dir.join(format!("o{value}.jpg"));
            crate::test_support::write_oriented_jpeg(&jpeg, 64, 48, value);
            let (display_w, display_h) = crate::test_support::oriented_dims(64, 48, value);
            let (tw, th) = thumbnail_target_dims(display_w, display_h, 32);

            let thumb = thumbnail_rgba(&jpeg, 32, DecodeLimits::default()).unwrap();
            assert_eq!((thumb.width, thumb.height), (tw, th), "orientation {value}");
            let rgba = RgbaImage::from_raw(thumb.width, thumb.height, thumb.rgba).unwrap();
            crate::test_support::assert_upright_quadrants(
                &DynamicImage::ImageRgba8(rgba).to_rgb8(),
                value,
            );

            let out = dir.join(format!("o{value}_thumb.png"));
            write_thumbnail(&jpeg, 32, Some(&out)).unwrap();
            let written = image::open(&out).unwrap().to_rgb8();
            assert_eq!(written.dimensions(), (tw, th), "orientation {value}");
            crate::test_support::assert_upright_quadrants(&written, value);
            assert!(
                crate::exif::read_exif(&out).unwrap().is_none(),
                "written PNG must not carry an EXIF orientation tag"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn region_thumbnails_crop_in_display_coordinates_and_report_the_region() {
        let dir = temp_dir("region");
        // 64x48 PNG: left half red, right half blue.
        let png = dir.join("half.png");
        image::RgbImage::from_fn(64, 48, |x, _| {
            image::Rgb(if x < 32 { [220, 30, 30] } else { [30, 30, 220] })
        })
        .save(&png)
        .unwrap();

        let region = Region {
            x: 32,
            y: 0,
            w: 32,
            h: 48,
        };
        let out = dir.join("right_thumb.png");
        let outcome = write_thumbnail_region_with_profile(
            &png,
            16,
            Some(&out),
            Some(region),
            Profile::Default,
        )
        .unwrap();
        assert_eq!(outcome.path, out);
        assert_eq!(outcome.region, region);
        let thumb = image::open(&out).unwrap().to_rgb8();
        // 32x48 cropped region scaled to fit 16 -> 11x16.
        assert_eq!(thumb.dimensions(), thumbnail_target_dims(32, 48, 16));
        assert!(
            thumb.pixels().all(|p| p[2] > 170 && p[0] < 90),
            "cropped thumbnail must contain only the blue half"
        );

        // A vertical band crops in y too: bottom half of the left (red) half.
        let band = Region {
            x: 0,
            y: 24,
            w: 32,
            h: 24,
        };
        let out_band = dir.join("band_thumb.png");
        let outcome = write_thumbnail_region_with_profile(
            &png,
            32,
            Some(&out_band),
            Some(band),
            Profile::Default,
        )
        .unwrap();
        assert_eq!(outcome.region, band);
        let thumb = image::open(&out_band).unwrap().to_rgb8();
        assert_eq!(thumb.dimensions(), thumbnail_target_dims(32, 24, 32));
        assert!(thumb.pixels().all(|p| p[0] > 170 && p[2] < 90));

        // Missing region reports the whole image as the region used.
        let full = write_thumbnail_region_with_profile(
            &png,
            32,
            Some(&dir.join("full_thumb.png")),
            None,
            Profile::Default,
        )
        .unwrap();
        assert_eq!(full.region, Region::full(64, 48));

        // Out-of-bounds region is a structured invalid_argument error and writes nothing.
        let oob = Region {
            x: 40,
            y: 0,
            w: 32,
            h: 48,
        };
        let oob_out = dir.join("oob_thumb.png");
        let err = write_thumbnail_region_with_profile(
            &png,
            16,
            Some(&oob_out),
            Some(oob),
            Profile::Default,
        )
        .unwrap_err();
        assert_eq!(
            crate::region_error_of(err.as_ref()).unwrap().code(),
            "invalid_argument"
        );
        assert!(!oob_out.exists());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn region_thumbnail_uses_display_coordinates_for_oriented_jpeg_and_matches_full_decode() {
        let dir = temp_dir("region-orient");
        for value in 2..=8_u8 {
            let jpeg = dir.join(format!("o{value}.jpg"));
            crate::test_support::write_oriented_jpeg(&jpeg, 64, 48, value);
            let (ew, eh) = crate::test_support::oriented_dims(64, 48, value);
            let expected = crate::test_support::expected_quadrants(value);
            // Top-left display quadrant (all one colour after orientation).
            let region = Region {
                x: 0,
                y: 0,
                w: ew / 2,
                h: eh / 2,
            };
            let out = dir.join(format!("o{value}_q.png"));
            let outcome = write_thumbnail_region_with_profile(
                &jpeg,
                16,
                Some(&out),
                Some(region),
                Profile::Default,
            )
            .unwrap();
            assert_eq!(outcome.region, region, "orientation {value}");
            let thumb = image::open(&out).unwrap().to_rgb8();
            assert_eq!(
                thumb.dimensions(),
                thumbnail_target_dims(region.w, region.h, 16),
                "orientation {value}"
            );
            let want = expected.get_pixel(0, 0).0;
            let mid = thumb.get_pixel(thumb.width() / 2, thumb.height() / 2).0;
            assert!(
                mid.iter()
                    .zip(want.iter())
                    .all(|(a, b)| a.abs_diff(*b) <= 45),
                "orientation {value}: got {mid:?}, want {want:?}"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
