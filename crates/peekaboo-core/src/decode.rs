//! Explicit decoder allocation limits for untrusted image files.
//!
//! Peekaboo parses untrusted images, so dimensions and buffer sizes are checked *before* any
//! pixel allocation. Limits are derived from the active [`Budget`] (`decode_buffers_mb`) so the
//! decode path honours the same policy as [`QuotaManager`]: oversized images and decompression
//! bombs fail with a clear [`DecodeError`] instead of exhausting memory.

use std::error::Error;
use std::fmt;
use std::path::Path;

use image::{DynamicImage, ImageDecoder, ImageReader};

use crate::formats::sniff_path;
use crate::{Budget, ImageInfo, Profile, color_name};

/// Hard ceiling on either image dimension, independent of the byte budget.
const MAX_DIMENSION: u32 = 32_768;

/// Allocation limits applied before decoding pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeLimits {
    /// Largest accepted width in pixels.
    pub max_width: u32,
    /// Largest accepted height in pixels.
    pub max_height: u32,
    /// Largest single decode buffer in bytes (output pixels, not file size).
    pub max_alloc_bytes: u64,
}

impl DecodeLimits {
    /// Caps derived from the memory profile's `decode_buffers_mb` category.
    pub fn for_profile(profile: Profile) -> Self {
        let budget = Budget::for_profile(profile);
        Self {
            max_width: MAX_DIMENSION,
            max_height: MAX_DIMENSION,
            max_alloc_bytes: u64::from(budget.decode_buffers_mb) * 1024 * 1024,
        }
    }

    /// Convert to the `image` crate's limit representation, so format decoders enforce the
    /// same caps while parsing headers.
    pub fn image_limits(&self) -> image::Limits {
        // `image::Limits` is non_exhaustive: mutate a default instance.
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(self.max_width);
        limits.max_image_height = Some(self.max_height);
        limits.max_alloc = Some(self.max_alloc_bytes);
        limits
    }

    /// Reject dimensions outside the caps before computing a buffer size.
    pub fn check_dimensions(&self, width: u32, height: u32) -> Result<(), DecodeError> {
        if width > self.max_width || height > self.max_height {
            return Err(DecodeError::DimensionsExceeded {
                width,
                height,
                max_width: self.max_width,
                max_height: self.max_height,
            });
        }
        Ok(())
    }

    /// Reject a buffer allocation larger than the cap, e.g. a scaled JPEG decode buffer.
    pub fn check_alloc(&self, bytes: u64) -> Result<(), DecodeError> {
        if bytes > self.max_alloc_bytes {
            return Err(DecodeError::AllocationExceeded {
                bytes,
                max_bytes: self.max_alloc_bytes,
            });
        }
        Ok(())
    }

    /// Check dimensions and the worst-case RGBA8 frame size implied by them. Used before any
    /// pixel buffer is allocated for a header that advertises huge dimensions.
    pub fn check_frame(&self, width: u32, height: u32) -> Result<(), DecodeError> {
        self.check_dimensions(width, height)?;
        let bytes = u64::from(width)
            .saturating_mul(u64::from(height))
            .saturating_mul(4);
        self.check_alloc(bytes)
    }
}

impl Default for DecodeLimits {
    fn default() -> Self {
        Self::for_profile(Profile::Default)
    }
}

/// A failure caused by decoding limits or malformed input.
#[derive(Debug)]
pub enum DecodeError {
    /// Declared dimensions exceed the configured caps.
    DimensionsExceeded {
        width: u32,
        height: u32,
        max_width: u32,
        max_height: u32,
    },
    /// The pixel buffer the decoder would allocate exceeds the byte cap.
    AllocationExceeded { bytes: u64, max_bytes: u64 },
    /// The file is in a format this build has no decoder for (HEIC, AVIF, JPEG XL, RAW).
    UnsupportedFormat {
        /// Format family name, e.g. `HEIC`.
        format: &'static str,
        /// Where an optional decoder can come from.
        hint: &'static str,
    },
    /// The underlying codec failed (truncated header, corrupt stream, codec limit, ...).
    Image(image::ImageError),
    /// The file could not be read.
    Io(std::io::Error),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::DimensionsExceeded {
                width,
                height,
                max_width,
                max_height,
            } => write!(
                f,
                "image dimensions {width}x{height} exceed limit {max_width}x{max_height}"
            ),
            DecodeError::AllocationExceeded { bytes, max_bytes } => write!(
                f,
                "decode buffer {bytes} bytes exceeds limit {max_bytes} bytes"
            ),
            DecodeError::UnsupportedFormat { format, hint } => {
                write!(f, "unsupported format {format}: {hint}")
            }
            DecodeError::Image(err) => write!(f, "image decode failed: {err}"),
            DecodeError::Io(err) => write!(f, "image read failed: {err}"),
        }
    }
}

impl Error for DecodeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            DecodeError::Image(err) => Some(err),
            DecodeError::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<image::ImageError> for DecodeError {
    fn from(err: image::ImageError) -> Self {
        DecodeError::Image(err)
    }
}

impl From<std::io::Error> for DecodeError {
    fn from(err: std::io::Error) -> Self {
        DecodeError::Io(err)
    }
}

/// Reads only the image header under `limits`; no pixel buffer is decoded. Files in optional
/// format families (HEIC, AVIF, JPEG XL, RAW) fail with [`DecodeError::UnsupportedFormat`].
pub fn inspect_limited(path: &Path, limits: DecodeLimits) -> Result<ImageInfo, DecodeError> {
    if let Some(format) = sniff_path(path)? {
        return Err(format.error());
    }
    let bytes = std::fs::metadata(path)?.len();
    let mut reader = ImageReader::open(path)?.with_guessed_format()?;
    reader.limits(limits.image_limits());
    let format = reader
        .format()
        .map(|f| format!("{f:?}"))
        .unwrap_or_else(|| "Unknown".to_string());
    let decoder = reader.into_decoder()?;
    let (width, height) = decoder.dimensions();
    limits.check_dimensions(width, height)?;
    Ok(ImageInfo {
        path: path.display().to_string(),
        format,
        width,
        height,
        color_type: color_name(decoder.color_type()).to_string(),
        bytes,
    })
}

/// Decodes a full image under `limits`, checking dimensions and buffer size before allocating.
pub fn decode_limited(path: &Path, limits: DecodeLimits) -> Result<DynamicImage, DecodeError> {
    if let Some(format) = sniff_path(path)? {
        return Err(format.error());
    }
    let mut reader = ImageReader::open(path)?.with_guessed_format()?;
    reader.limits(limits.image_limits());
    let decoder = reader.into_decoder()?;
    let (width, height) = decoder.dimensions();
    limits.check_dimensions(width, height)?;
    limits.check_alloc(decoder.total_bytes())?;
    Ok(DynamicImage::from_decoder(decoder)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-decode-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// CRC32 for a PNG chunk, used to craft a syntactically valid header with absurd dimensions.
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFF_u32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    /// PNG signature + IHDR declaring `width x height`, with no IDAT payload. A real decoder
    /// would try to allocate `width * height * 4` bytes; we must reject the header first.
    fn crafted_png_header(path: &Path, width: u32, height: u32) {
        let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(b"IHDR");
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
        let crc = crc32(&ihdr);
        png.extend_from_slice(&ihdr);
        png.extend_from_slice(&crc.to_be_bytes());
        std::fs::write(path, png).unwrap();
    }

    #[test]
    fn limits_derive_from_the_profile_budget() {
        let lean = DecodeLimits::for_profile(Profile::Lean);
        let default = DecodeLimits::default();
        let roomy = DecodeLimits::for_profile(Profile::Roomy);
        assert_eq!(lean.max_alloc_bytes, 16 * 1024 * 1024);
        assert_eq!(default.max_alloc_bytes, 24 * 1024 * 1024);
        assert_eq!(roomy.max_alloc_bytes, 48 * 1024 * 1024);
        assert!(lean.max_alloc_bytes < default.max_alloc_bytes);
        assert!(default.max_alloc_bytes < roomy.max_alloc_bytes);
        let image_limits = default.image_limits();
        assert_eq!(image_limits.max_image_width, Some(MAX_DIMENSION));
        assert_eq!(image_limits.max_image_height, Some(MAX_DIMENSION));
        assert_eq!(image_limits.max_alloc, Some(24 * 1024 * 1024));
    }

    #[test]
    fn oversized_dimensions_fail_before_allocating() {
        let dir = temp_dir("oversized");
        let png = dir.join("bomb.png");
        crafted_png_header(&png, 0xFFFF_FFFF, 0xFFFF_FFFF);

        let err = decode_limited(&png, DecodeLimits::default()).unwrap_err();
        assert!(
            matches!(err, DecodeError::DimensionsExceeded { .. })
                || matches!(err, DecodeError::Image(_)),
            "crafted dimensions must be rejected by a limit, got {err}"
        );
        assert!(!err.to_string().is_empty());

        let info_err = inspect_limited(&png, DecodeLimits::default()).unwrap_err();
        assert!(
            matches!(info_err, DecodeError::DimensionsExceeded { .. })
                || matches!(info_err, DecodeError::Image(_)),
            "inspect must reject crafted dimensions too, got {info_err}"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn explicit_dimension_and_alloc_caps_reject_small_but_oversized_images() {
        let dir = temp_dir("caps");
        let png = dir.join("ok.png");
        image::RgbImage::from_fn(64, 48, |x, y| image::Rgb([x as u8, y as u8, 128]))
            .save(&png)
            .unwrap();

        // 64x48 RGB = 9216 bytes.
        let caps = DecodeLimits {
            max_width: 64,
            max_height: 48,
            max_alloc_bytes: 9_216,
        };
        assert!(decode_limited(&png, caps).is_ok());
        assert!(inspect_limited(&png, caps).is_ok());

        // The codec enforces our strict dimension cap while parsing the header; our own check
        // is a second line of defence for codecs that ignore it. Either way the failure is clear.
        let narrow = DecodeLimits {
            max_width: 63,
            ..caps
        };
        for err in [
            decode_limited(&png, narrow).unwrap_err(),
            inspect_limited(&png, narrow).unwrap_err(),
        ] {
            assert!(
                matches!(
                    err,
                    DecodeError::DimensionsExceeded { .. } | DecodeError::Image(_)
                ),
                "narrow cap must reject the image, got {err}"
            );
            assert!(err.to_string().contains("limit") || err.to_string().contains("dimension"));
        }

        let tight = DecodeLimits {
            max_alloc_bytes: 9_215,
            ..caps
        };
        assert!(matches!(
            decode_limited(&png, tight).unwrap_err(),
            DecodeError::AllocationExceeded { bytes: 9_216, .. }
        ));
        // Header-only inspection needs no pixel buffer.
        assert!(inspect_limited(&png, tight).is_ok());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn truncated_headers_fail_with_a_clear_error() {
        let dir = temp_dir("truncated");
        let png = dir.join("valid.png");
        image::RgbImage::from_fn(32, 32, |_, _| image::Rgb([10, 20, 30]))
            .save(&png)
            .unwrap();
        let bytes = std::fs::read(&png).unwrap();
        // Truncations inside the header / before IDAT must fail, never panic or allocate.
        for len in [0, 4, 8, 16, 24] {
            let partial = dir.join(format!("trunc-{len}.png"));
            std::fs::write(&partial, &bytes[..len]).unwrap();
            let err = decode_limited(&partial, DecodeLimits::default()).unwrap_err();
            assert!(
                matches!(err, DecodeError::Image(_) | DecodeError::Io(_)),
                "truncated header ({len} bytes) must fail cleanly, got {err}"
            );
            assert!(err.to_string().starts_with("image "));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn optional_formats_fail_with_a_named_unsupported_error() {
        let dir = temp_dir("heic");
        // Minimal ISO-BMFF header advertising the HEIC brand.
        let mut heic = Vec::new();
        heic.extend_from_slice(&24u32.to_be_bytes());
        heic.extend_from_slice(b"ftypheic");
        heic.extend_from_slice(&0u32.to_be_bytes());
        heic.extend_from_slice(b"mif1heic");
        let path = dir.join("photo.heic");
        std::fs::write(&path, &heic).unwrap();

        for err in [
            inspect_limited(&path, DecodeLimits::default()).unwrap_err(),
            decode_limited(&path, DecodeLimits::default()).unwrap_err(),
        ] {
            assert!(
                matches!(err, DecodeError::UnsupportedFormat { format: "HEIC", .. }),
                "HEIC must be named as unsupported, got {err}"
            );
            assert!(err.to_string().starts_with("unsupported format HEIC:"));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
