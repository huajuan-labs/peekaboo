//! Bounded in-memory MCP `image` preview generation (AGENT-01).
//!
//! Pixels come from `peekaboo_core::thumbnail_rgba_region_with_profile` (reduced-IDCT JPEG,
//! streaming band PNG, profile-bounded `QuotaManager`), are encoded in memory as JPEG or PNG,
//! and are shrunk along a deterministic quality/scale ladder until the encoded byte length is
//! within `max_bytes`. Nothing is written to disk, and no network or background process is used.

use std::io::Cursor;
use std::path::Path;

use base64::Engine as _;
use image::codecs::jpeg::JpegEncoder;
use image::{ExtendedColorType, ImageFormat, RgbaImage};
use peekaboo_core::{Profile, Region};
use serde_json::{Value, json};

use crate::protocol::Content;

pub const DEFAULT_PREVIEW_MAX_EDGE: u32 = 1024;
pub const MIN_PREVIEW_MAX_EDGE: u32 = 16;
pub const MAX_PREVIEW_MAX_EDGE: u32 = 4096;

pub const DEFAULT_PREVIEW_MAX_BYTES: u64 = 512 * 1024;
pub const MIN_PREVIEW_MAX_BYTES: u64 = 1024;
pub const MAX_PREVIEW_MAX_BYTES: u64 = 8 * 1024 * 1024;

pub const DEFAULT_PREVIEW_QUALITY: u8 = 85;

/// Scale ladder tried (relative to the already-bounded thumbnail dimensions) to meet `max_bytes`.
const SCALE_LADDER: [f64; 8] = [1.0, 0.8, 0.64, 0.5, 0.35, 0.25, 0.15, 0.08];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewFormat {
    Jpeg,
    Png,
}

impl PreviewFormat {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "jpeg" | "jpg" => Some(Self::Jpeg),
            "png" => Some(Self::Png),
            _ => None,
        }
    }

    pub fn token(self) -> &'static str {
        match self {
            Self::Jpeg => "jpeg",
            Self::Png => "png",
        }
    }

    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PreviewOptions {
    pub max_edge: u32,
    pub max_bytes: u64,
    pub format: PreviewFormat,
    pub quality: u8,
    pub profile: Profile,
}

impl PreviewOptions {
    pub fn from_args(args: &Value, profile: Profile) -> Result<Self, String> {
        let max_edge = optional_u64(args, "max_edge", u64::from(DEFAULT_PREVIEW_MAX_EDGE))?;
        if !(u64::from(MIN_PREVIEW_MAX_EDGE)..=u64::from(MAX_PREVIEW_MAX_EDGE)).contains(&max_edge)
        {
            return Err(format!(
                "'max_edge' must be between {MIN_PREVIEW_MAX_EDGE} and {MAX_PREVIEW_MAX_EDGE}"
            ));
        }
        let max_bytes = optional_u64(args, "max_bytes", DEFAULT_PREVIEW_MAX_BYTES)?;
        if !(MIN_PREVIEW_MAX_BYTES..=MAX_PREVIEW_MAX_BYTES).contains(&max_bytes) {
            return Err(format!(
                "'max_bytes' must be between {MIN_PREVIEW_MAX_BYTES} and {MAX_PREVIEW_MAX_BYTES}"
            ));
        }
        let format = match args.get("format") {
            None | Some(Value::Null) => PreviewFormat::Jpeg,
            Some(Value::String(s)) => PreviewFormat::parse(s).ok_or_else(|| {
                "invalid 'format' (expected jpeg or png; use png to preserve alpha)".to_string()
            })?,
            Some(_) => return Err("'format' must be a string (jpeg or png)".to_string()),
        };
        let quality_u64 = optional_u64(args, "quality", u64::from(DEFAULT_PREVIEW_QUALITY))?;
        if !(1..=100).contains(&quality_u64) {
            return Err("'quality' must be an integer between 1 and 100".to_string());
        }
        Ok(Self {
            max_edge: max_edge as u32,
            max_bytes,
            format,
            quality: quality_u64 as u8,
            profile,
        })
    }

    fn qualities(&self) -> Vec<u8> {
        let mut list = vec![self.quality];
        for candidate in [75_u8, 60, 45, 30] {
            if candidate < self.quality && !list.contains(&candidate) {
                list.push(candidate);
            }
        }
        list
    }
}

fn optional_u64(args: &Value, key: &str, default: u64) -> Result<u64, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Number(n)) => n
            .as_u64()
            .ok_or_else(|| format!("'{key}' must be a positive integer")),
        Some(_) => Err(format!("'{key}' must be an integer")),
    }
}

#[derive(Debug)]
pub struct PreviewError {
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug)]
pub struct RenderedPreview {
    pub block: Content,
    pub meta: Value,
}

/// Decodes a bounded thumbnail of `path` (optionally `region`) and encodes an MCP image block.
pub fn preview_file(
    path: &Path,
    region: Option<Region>,
    opts: &PreviewOptions,
) -> Result<(RenderedPreview, Region), PreviewError> {
    let (thumb, eff) = peekaboo_core::thumbnail_rgba_region_with_profile(
        path,
        opts.max_edge,
        region,
        opts.profile,
    )
    .map_err(|e| {
        if peekaboo_core::region_error_of(e.as_ref()).is_some() {
            PreviewError {
                code: "invalid_argument",
                message: e.to_string(),
            }
        } else {
            PreviewError {
                code: "preview_failed",
                message: format!("cannot build preview for '{}': {e}", path.display()),
            }
        }
    })?;
    let (w0, h0) = (thumb.width, thumb.height);
    let img = RgbaImage::from_raw(w0, h0, thumb.rgba).ok_or_else(|| PreviewError {
        code: "preview_failed",
        message: "thumbnail buffer length does not match dimensions".to_string(),
    })?;

    let qualities = match opts.format {
        PreviewFormat::Jpeg => opts.qualities(),
        PreviewFormat::Png => Vec::new(),
    };
    let mut last_dims = (0, 0);
    for scale in SCALE_LADDER {
        let tw = ((f64::from(w0) * scale).round().max(1.0) as u32).min(opts.max_edge);
        let th = ((f64::from(h0) * scale).round().max(1.0) as u32).min(opts.max_edge);
        if (tw, th) == last_dims {
            continue;
        }
        last_dims = (tw, th);
        let resized: RgbaImage = if scale == 1.0 {
            img.clone()
        } else {
            image::imageops::resize(&img, tw, th, image::imageops::FilterType::Triangle)
        };
        match opts.format {
            PreviewFormat::Jpeg => {
                for &q in &qualities {
                    if let Some(rendered) = encode_jpeg(&resized, q, opts)? {
                        return Ok((rendered, eff));
                    }
                }
            }
            PreviewFormat::Png => {
                let mut buf = Cursor::new(Vec::new());
                image::DynamicImage::ImageRgba8(resized)
                    .write_to(&mut buf, ImageFormat::Png)
                    .map_err(|e| PreviewError {
                        code: "preview_failed",
                        message: format!("PNG encode failed: {e}"),
                    })?;
                if (buf.get_ref().len() as u64) <= opts.max_bytes {
                    return Ok((finish(buf.into_inner(), tw, th, opts), eff));
                }
            }
        }
    }

    Err(PreviewError {
        code: "image_too_large",
        message: format!(
            "preview cannot fit within max_bytes={} (longest edge {}); increase max_bytes or max_edge",
            opts.max_bytes, opts.max_edge
        ),
    })
}

fn encode_jpeg(
    img: &RgbaImage,
    quality: u8,
    opts: &PreviewOptions,
) -> Result<Option<RenderedPreview>, PreviewError> {
    let (w, h) = img.dimensions();
    // Composite over white so transparent pixels do not turn black when alpha is dropped.
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for px in img.pixels() {
        let a = u32::from(px[3]);
        for c in 0..3 {
            let blended = (u32::from(px[c]) * a + 255 * (255 - a) + 127) / 255;
            rgb.push(blended as u8);
        }
    }
    let mut buf = Vec::new();
    JpegEncoder::new_with_quality(&mut buf, quality)
        .encode(&rgb, w, h, ExtendedColorType::Rgb8)
        .map_err(|e| PreviewError {
            code: "preview_failed",
            message: format!("JPEG encode failed: {e}"),
        })?;
    if (buf.len() as u64) > opts.max_bytes {
        return Ok(None);
    }
    let rendered = finish(buf, w, h, opts);
    Ok(Some(rendered))
}

fn finish(bytes: Vec<u8>, width: u32, height: u32, opts: &PreviewOptions) -> RenderedPreview {
    let byte_len = bytes.len() as u64;
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    RenderedPreview {
        block: Content::image(encoded, opts.format.mime_type()),
        meta: json!({
            "format": opts.format.token(),
            "mime_type": opts.format.mime_type(),
            "width": width,
            "height": height,
            "bytes": byte_len,
            "max_edge": opts.max_edge,
            "max_bytes": opts.max_bytes,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn impossible_byte_budget_returns_image_too_large_and_never_exceeds_cap() {
        let dir = std::env::temp_dir().join(format!(
            "peekaboo-preview-bytecap-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("noise.png");
        let mut img = image::RgbaImage::new(256, 256);
        let mut s = 0x9e37_79b9_u32;
        for px in img.pixels_mut() {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            *px = image::Rgba([(s >> 24) as u8, (s >> 16) as u8, (s >> 8) as u8, 255]);
        }
        img.save(&path).unwrap();

        // Cap smaller than any non-trivial PNG: must fail with image_too_large, never emit an oversized block.
        let tiny = PreviewOptions {
            max_edge: 256,
            max_bytes: 200,
            format: PreviewFormat::Png,
            quality: 85,
            profile: Profile::Default,
        };
        let err = preview_file(&path, None, &tiny).unwrap_err();
        assert_eq!(err.code, "image_too_large");

        // Reachable cap: returned image is strictly within max_bytes and max_edge.
        let cap = PreviewOptions {
            max_bytes: 8192,
            ..tiny
        };
        let (rendered, _) = preview_file(&path, None, &cap).unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(rendered.block.data.as_deref().unwrap())
            .unwrap();
        assert!(bytes.len() as u64 <= 8192);
        assert_eq!(rendered.meta["bytes"], bytes.len());

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
