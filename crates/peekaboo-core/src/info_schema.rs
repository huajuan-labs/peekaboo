//! Stable Image Info Schema v1 — defined once in `core` and shared by the CLI, MCP,
//! index L1 records and the GUI info sidebar.
//!
//! Versioning rule: adding fields bumps the minor version (`1.1`, `1.2`, …); removing or
//! renaming fields bumps the major version (`2.0`) and is listed in `CHANGELOG.md`.
//! Field names are stable within a major version. The colour block is part of v1 and is
//! populated from header-only ICC metadata (M3-04); fields stay `null` when a file has
//! no embedded profile or the profile's property is absent.

use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::color::color_info_from_header;
use crate::decode::{DecodeError, DecodeLimits};
use crate::exif::{self, ExifData};
use crate::formats::sniff_path;
use crate::scan::{L1_HEADER_BYTES, parse_header};

/// Current major version of the shared Image Info Schema.
pub const IMAGE_INFO_SCHEMA_VERSION: u32 = 1;
/// Stable identifier for documentation and parity tests.
pub const IMAGE_INFO_SCHEMA_NAME: &str = "peekaboo-image-info-v1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SizeV1 {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DimensionsV1 {
    /// Encoded dimensions before EXIF orientation is applied.
    pub raw: SizeV1,
    /// Display dimensions after applying EXIF orientation (5–8 swap axes).
    pub display: SizeV1,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColorInfoV1 {
    /// Colour space name from the embedded ICC profile (`null` when untagged).
    pub space: Option<String>,
    /// Whether an embedded ICC profile was detected within the bounded header.
    pub icc_present: Option<bool>,
    /// Embedded ICC profile description (ICC v2 `desc` or v4 `mluc`).
    pub icc_name: Option<String>,
    /// Wide-gamut flag derived from the profile description.
    pub wide_gamut: Option<bool>,
    /// HDR flag derived from the profile description / transfer curve.
    pub hdr: Option<bool>,
    /// Transfer function label derived from the profile's TRC tag.
    pub transfer: Option<String>,
    /// Bits per channel derived from the header's colour type.
    pub bits_per_channel: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FramesV1 {
    /// Number of frames; `1` for still JPEG/PNG.
    pub count: u32,
    /// Animation loop flag; `null` for still images.
    #[serde(rename = "loop")]
    pub loop_animation: Option<bool>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct DpiV1 {
    pub x: f32,
    pub y: f32,
}

// Bitwise equality keeps `DpiV1` (and every L1/index type embedding it) `Eq` while
// preserving the exact `f32` values emitted in JSON. DPI values are finite positive
// rationals from EXIF; NaN cannot round-trip through JSON.
impl PartialEq for DpiV1 {
    fn eq(&self, other: &Self) -> bool {
        self.x.to_bits() == other.x.to_bits() && self.y.to_bits() == other.y.to_bits()
    }
}
impl Eq for DpiV1 {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExifSubsetV1 {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub make: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Raw EXIF Orientation value (1..=8), `None` when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub orientation: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FingerprintV1 {
    pub size: u64,
    pub mtime_ns: u64,
}

/// Canonical header-only image metadata shared across every surface.
///
/// Only the header is parsed (bounded by [`L1_HEADER_BYTES`]); no full pixel buffer is decoded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageInfoV1 {
    pub schema_version: u32,
    pub path: String,
    pub format: String,
    pub dimensions: DimensionsV1,
    /// Raw EXIF Orientation value (1..=8); `null` when no EXIF Orientation tag is present.
    pub orientation: Option<u16>,
    pub color: ColorInfoV1,
    pub alpha: bool,
    pub frames: FramesV1,
    pub dpi: Option<DpiV1>,
    pub exif: Option<ExifSubsetV1>,
    pub fingerprint: FingerprintV1,
}

impl ImageInfoV1 {
    /// Display width after EXIF orientation, matching the existing `ImageInfo.width` contract.
    pub fn width(&self) -> u32 {
        self.dimensions.display.width
    }

    /// Display height after EXIF orientation, matching the existing `ImageInfo.height` contract.
    pub fn height(&self) -> u32 {
        self.dimensions.display.height
    }

    /// Label used by the GUI info sidebar for the decoded colour type.
    pub fn color_type(&self) -> String {
        match (self.color.bits_per_channel, self.alpha) {
            (Some(32), true) => "Rgba32F",
            (Some(32), false) => "Rgb32F",
            (Some(16), true) => "Rgba16",
            (Some(16), false) => "Rgb16",
            (Some(8), true) => "Rgba8",
            _ => "Rgb8",
        }
        .to_string()
    }
}

fn bits_per_channel(color_type: &str) -> Option<u32> {
    if color_type.ends_with("32F") {
        Some(32)
    } else if color_type.ends_with("16") {
        Some(16)
    } else if color_type.ends_with("8") {
        Some(8)
    } else {
        None
    }
}

fn has_alpha(color_type: &str) -> bool {
    color_type.starts_with("Rgba") || color_type.starts_with("La")
}

fn exif_tag(data: &ExifData, tag: u16) -> Option<String> {
    data.entries
        .iter()
        .find(|entry| entry.tag == tag)
        .map(|entry| entry.value.clone())
}

/// Builds the canonical v1 object from already-parsed header fields, so L1 scanning and
/// standalone inspection produce byte-identical JSON without parsing the header twice.
#[allow(clippy::too_many_arguments)]
pub fn image_info_v1_from_parts(
    path: &Path,
    header: &[u8],
    format: String,
    raw_width: u32,
    raw_height: u32,
    color_type: &str,
    orientation: Option<u16>,
    exif: Option<&ExifData>,
    size: u64,
    mtime_ns: u64,
) -> ImageInfoV1 {
    let orientation_enum = orientation
        .and_then(|value| u8::try_from(value).ok())
        .and_then(image::metadata::Orientation::from_exif)
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let (display_width, display_height) =
        exif::display_dimensions(raw_width, raw_height, orientation_enum);
    let exif_subset = exif.and_then(|data| {
        let capture_time = exif_tag(data, 0x9003).or_else(|| exif_tag(data, 0x0132));
        let make = exif_tag(data, 0x010F);
        let model = exif_tag(data, 0x0110);
        let orientation = data.orientation_u16();
        if capture_time.is_none() && make.is_none() && model.is_none() && orientation.is_none() {
            return None;
        }
        Some(ExifSubsetV1 {
            capture_time,
            make,
            model,
            orientation,
        })
    });
    ImageInfoV1 {
        schema_version: IMAGE_INFO_SCHEMA_VERSION,
        path: path.display().to_string(),
        format,
        dimensions: DimensionsV1 {
            raw: SizeV1 {
                width: raw_width,
                height: raw_height,
            },
            display: SizeV1 {
                width: display_width,
                height: display_height,
            },
        },
        orientation,
        color: color_info_from_header(header, bits_per_channel(color_type)),
        alpha: has_alpha(color_type),
        frames: FramesV1 {
            count: 1,
            loop_animation: None,
        },
        dpi: None,
        exif: exif_subset,
        fingerprint: FingerprintV1 { size, mtime_ns },
    }
}

/// Reads only the image header under `limits`; no pixel buffer is decoded. Optional format
/// families (HEIC, AVIF, JPEG XL, RAW) fail with `DecodeError::UnsupportedFormat`.
pub fn image_info_v1_limited(
    path: &Path,
    limits: DecodeLimits,
) -> Result<ImageInfoV1, DecodeError> {
    if let Some(format) = sniff_path(path)? {
        return Err(format.error());
    }
    let metadata = fs::metadata(path)?;
    let mut file = File::open(path)?;
    let mut header = Vec::with_capacity(L1_HEADER_BYTES);
    (&mut file)
        .take(L1_HEADER_BYTES as u64)
        .read_to_end(&mut header)?;
    let truncated = header.len() >= L1_HEADER_BYTES;
    let (format, raw_width, raw_height, color_type) = parse_header(&header, limits)?;
    let exif_data = match exif::read_exif_from_header(&header) {
        Some(data) => Some(data),
        None if truncated => exif::read_exif(path).ok().flatten(),
        None => None,
    };
    let orientation = exif_data.as_ref().and_then(ExifData::orientation_u16);
    Ok(image_info_v1_from_parts(
        path,
        &header,
        format,
        raw_width,
        raw_height,
        &color_type,
        orientation,
        exif_data.as_ref(),
        metadata.len(),
        mtime_ns(&metadata),
    ))
}

/// Modification time in nanoseconds since the UNIX epoch (`0` when unavailable), matching
/// the L0 fingerprint in [`crate::scan`].
pub(crate) fn mtime_ns(metadata: &fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

/// Convenience wrapper using the default [`DecodeLimits`].
pub fn image_info_v1(path: &Path) -> Result<ImageInfoV1, DecodeError> {
    image_info_v1_limited(path, DecodeLimits::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_parts_applies_orientation_and_exif_subset() {
        let data = ExifData {
            entries: vec![
                crate::exif::ExifEntry {
                    tag: 0x0112,
                    name: "Orientation".into(),
                    value: "6".into(),
                },
                crate::exif::ExifEntry {
                    tag: 0x010F,
                    name: "Make".into(),
                    value: "Acme".into(),
                },
            ],
        };
        let info = image_info_v1_from_parts(
            Path::new("photo.jpg"),
            &[],
            "Jpeg".into(),
            4000,
            3000,
            "Rgb8",
            Some(6),
            Some(&data),
            12345,
            999,
        );
        assert_eq!(info.schema_version, 1);
        assert_eq!(
            info.dimensions.raw,
            SizeV1 {
                width: 4000,
                height: 3000
            }
        );
        assert_eq!(
            info.dimensions.display,
            SizeV1 {
                width: 3000,
                height: 4000
            }
        );
        assert_eq!(info.orientation, Some(6));
        assert_eq!(info.color.bits_per_channel, Some(8));
        assert!(!info.alpha);
        assert_eq!(info.frames.count, 1);
        assert_eq!(info.fingerprint.size, 12345);
        assert_eq!(info.exif.as_ref().unwrap().make.as_deref(), Some("Acme"));
        assert_eq!(info.exif.as_ref().unwrap().orientation, Some(6));
        assert!(info.color.space.is_none());
        assert_eq!(info.color.icc_present, Some(false));
    }

    #[test]
    fn color_type_derives_alpha_and_bits() {
        let info = image_info_v1_from_parts(
            Path::new("a.png"),
            &[],
            "Png".into(),
            10,
            20,
            "Rgba16",
            None,
            None,
            10,
            0,
        );
        assert!(info.alpha);
        assert_eq!(info.color.bits_per_channel, Some(16));
        assert_eq!(info.orientation, None);
        assert!(info.exif.is_none());
    }
}
