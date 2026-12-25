//! Explicit decoder allocation limits for untrusted image files.
//!
//! Peekaboo parses untrusted images, so dimensions and buffer sizes are checked *before* any
//! pixel allocation. Limits are derived from the active [`Budget`] (`decode_buffers_mb`) so the
//! decode path honours the same policy as [`QuotaManager`]: oversized images and decompression
//! bombs fail with a clear [`DecodeError`] instead of exhausting memory.

use std::error::Error;
use std::fmt;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbImage};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::{ZByteIoError, ZByteReaderTrait, ZSeekFrom};
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::exif::{display_dimensions, read_orientation};
use crate::formats::sniff_path;
use crate::quota::QuotaError;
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
    /// Direct `zune-jpeg` decode failed (malformed stream, truncated data, ...).
    Jpeg(String),
    /// A `QuotaManager` reservation was refused for the active profile.
    Quota {
        profile: &'static str,
        message: String,
    },
    /// Streaming row/band decode failed (malformed or truncated image data).
    Stream(String),
}

impl DecodeError {
    pub(crate) fn from_quota(quota: &crate::QuotaManager, err: QuotaError) -> Self {
        DecodeError::Quota {
            profile: quota.profile().name(),
            message: err.to_string(),
        }
    }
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
            DecodeError::Jpeg(msg) => write!(f, "JPEG decode failed: {msg}"),
            DecodeError::Quota { profile, message } => write!(
                f,
                "memory budget exceeded for profile '{profile}': {message}"
            ),
            DecodeError::Stream(msg) => write!(f, "streaming decode failed: {msg}"),
        }
    }
}

impl Error for DecodeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            DecodeError::Image(err) => Some(err),
            DecodeError::Io(err) => Some(err),
            DecodeError::Jpeg(_) | DecodeError::Stream(_) | DecodeError::Quota { .. } => None,
            _ => None,
        }
    }
}

impl From<image::ImageError> for DecodeError {
    fn from(err: image::ImageError) -> Self {
        DecodeError::Image(err)
    }
}

/// Error wrapper that names the active memory profile in `Display` while keeping the inner
/// error downcastable (via `Error::source` and `ProfileError::inner`) for stable error codes.
#[derive(Debug)]
pub struct ProfileError {
    pub profile: Profile,
    pub inner: Box<dyn Error>,
}

impl ProfileError {
    /// Wraps `err` with `profile` unless it is already a [`ProfileError`].
    pub fn wrap(profile: Profile, err: Box<dyn Error>) -> Box<dyn Error> {
        if err.downcast_ref::<Self>().is_some() {
            err
        } else {
            Box::new(Self {
                profile,
                inner: err,
            })
        }
    }
}

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (profile '{}')", self.inner, self.profile.name())
    }
}

impl Error for ProfileError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.inner.as_ref())
    }
}

impl From<std::io::Error> for DecodeError {
    fn from(err: std::io::Error) -> Self {
        DecodeError::Io(err)
    }
}

/// Window size of the streaming JPEG reader.
pub(crate) const STREAM_BUFFER_BYTES: usize = 1024 * 1024;

/// Buffered forward-only file reader for `zune-jpeg`.
///
/// `zune-jpeg`'s blanket `BufRead + Seek` reader routes its hot per-byte path through
/// `BufRead::read`, roughly doubling decode time. This reader keeps a 1 MiB window and
/// serves the hot path from a slice (like the in-memory cursor) while never holding the
/// whole JPEG: a 50 MP file is ~22 MB, which would otherwise dominate peak RSS.
pub(crate) struct StreamReader {
    file: File,
    buf: Vec<u8>,
    pos: usize,
    filled: usize,
    base: u64,
    len: u64,
}

impl StreamReader {
    pub(crate) fn open(path: &Path) -> std::io::Result<Self> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        let cap = STREAM_BUFFER_BYTES.min(len.max(1) as usize);
        Ok(Self {
            file,
            buf: vec![0; cap],
            pos: 0,
            filled: 0,
            base: 0,
            len,
        })
    }

    fn refill(&mut self) -> std::io::Result<usize> {
        self.base += self.pos as u64;
        self.pos = 0;
        self.filled = 0;
        let n = self.file.read(&mut self.buf)?;
        self.filled = n;
        Ok(n)
    }

    /// Makes at least `want` bytes available at `buf[pos..filled]` without advancing.
    fn ensure(&mut self, want: usize) -> Result<(), ZByteIoError> {
        if self.filled - self.pos >= want {
            return Ok(());
        }
        let remaining = self.filled - self.pos;
        if want > self.buf.len() {
            self.buf.resize(want, 0);
        }
        if remaining > 0 && self.pos > 0 {
            self.buf.copy_within(self.pos..self.filled, 0);
        }
        self.base += self.pos as u64;
        self.pos = 0;
        self.filled = remaining;
        while self.filled < want {
            let n = self.file.read(&mut self.buf[self.filled..])?;
            if n == 0 {
                break;
            }
            self.filled += n;
        }
        Ok(())
    }
}

impl ZByteReaderTrait for StreamReader {
    #[inline(always)]
    fn read_byte_no_error(&mut self) -> u8 {
        if self.pos == self.filled && self.refill().unwrap_or(0) == 0 {
            return 0;
        }
        let byte = self.buf[self.pos];
        self.pos += 1;
        byte
    }

    fn read_exact_bytes(&mut self, out: &mut [u8]) -> Result<(), ZByteIoError> {
        let mut done = 0;
        while done < out.len() {
            let available = self.filled - self.pos;
            if available == 0 {
                if self.refill()? == 0 {
                    return Err(ZByteIoError::NotEnoughBytes(done, out.len()));
                }
                continue;
            }
            let take = available.min(out.len() - done);
            out[done..done + take].copy_from_slice(&self.buf[self.pos..self.pos + take]);
            self.pos += take;
            done += take;
        }
        Ok(())
    }

    fn read_bytes(&mut self, out: &mut [u8]) -> Result<usize, ZByteIoError> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.pos == self.filled && self.refill()? == 0 {
            return Ok(0);
        }
        let take = (self.filled - self.pos).min(out.len());
        out[..take].copy_from_slice(&self.buf[self.pos..self.pos + take]);
        self.pos += take;
        Ok(take)
    }

    fn peek_bytes(&mut self, out: &mut [u8]) -> Result<usize, ZByteIoError> {
        if out.is_empty() {
            return Ok(0);
        }
        self.ensure(out.len())?;
        let take = (self.filled - self.pos).min(out.len());
        out[..take].copy_from_slice(&self.buf[self.pos..self.pos + take]);
        Ok(take)
    }

    fn peek_exact_bytes(&mut self, out: &mut [u8]) -> Result<(), ZByteIoError> {
        self.ensure(out.len())?;
        let available = self.filled - self.pos;
        if available < out.len() {
            return Err(ZByteIoError::NotEnoughBytes(available, out.len()));
        }
        out.copy_from_slice(&self.buf[self.pos..self.pos + out.len()]);
        Ok(())
    }

    fn z_seek(&mut self, from: ZSeekFrom) -> Result<u64, ZByteIoError> {
        let current = self.base + self.pos as u64;
        let target = match from {
            ZSeekFrom::Start(pos) => pos as i64,
            ZSeekFrom::Current(delta) => current as i64 + delta,
            ZSeekFrom::End(delta) => self.len as i64 + delta,
        };
        if target < 0 {
            return Err(ZByteIoError::SeekError("seek before start of file"));
        }
        let target = target as u64;
        let buf_end = self.base + self.filled as u64;
        if target >= self.base && target <= buf_end {
            self.pos = (target - self.base) as usize;
        } else {
            self.file.seek(SeekFrom::Start(target))?;
            self.base = target;
            self.pos = 0;
            self.filled = 0;
        }
        Ok(target)
    }

    fn is_eof(&mut self) -> Result<bool, ZByteIoError> {
        Ok(self.base + self.pos as u64 >= self.len)
    }

    fn z_position(&mut self) -> Result<u64, ZByteIoError> {
        Ok(self.base + self.pos as u64)
    }

    fn read_remaining(&mut self, sink: &mut Vec<u8>) -> Result<usize, ZByteIoError> {
        let mut added = 0;
        let available = self.filled - self.pos;
        if available > 0 {
            sink.extend_from_slice(&self.buf[self.pos..self.filled]);
            added += available;
        }
        self.base += self.filled as u64;
        self.pos = 0;
        self.filled = 0;
        let mut chunk = [0_u8; 16 * 1024];
        loop {
            let n = self.file.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            sink.extend_from_slice(&chunk[..n]);
            self.base += n as u64;
            added += n;
        }
        Ok(added)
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
    let (raw_width, raw_height) = decoder.dimensions();
    limits.check_dimensions(raw_width, raw_height)?;
    let (width, height) = display_dimensions(raw_width, raw_height, read_orientation(path));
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
/// JPEG pixels are returned already rotated/flipped according to EXIF Orientation.
pub fn decode_limited(path: &Path, limits: DecodeLimits) -> Result<DynamicImage, DecodeError> {
    if let Some(format) = sniff_path(path)? {
        return Err(format.error());
    }
    let orientation = read_orientation(path);
    let mut reader = ImageReader::open(path)?.with_guessed_format()?;
    reader.limits(limits.image_limits());
    let mut decoded = if reader.format() == Some(ImageFormat::Jpeg) {
        decode_jpeg_streaming(path, limits)?
    } else {
        let decoder = reader.into_decoder()?;
        let (width, height) = decoder.dimensions();
        limits.check_dimensions(width, height)?;
        limits.check_alloc(decoder.total_bytes())?;
        DynamicImage::from_decoder(decoder)?
    };
    decoded.apply_orientation(orientation);
    Ok(decoded)
}

/// Decodes a full-resolution JPEG via streaming `zune-jpeg` (`StreamReader`, 1 MiB window).
///
/// `image`'s JPEG backend reads the entire file into a `Vec<u8>` before decoding; streaming
/// avoids holding that copy in RAM (≈20 MB lower peak RSS on a 22 MB 50 MP JPEG, M2-12).
/// Uses the same output colour-space mapping and pre-allocation limit checks as `image`.
fn decode_jpeg_streaming(path: &Path, limits: DecodeLimits) -> Result<DynamicImage, DecodeError> {
    let options = DecoderOptions::default()
        .set_strict_mode(false)
        .set_max_width(limits.max_width as usize)
        .set_max_height(limits.max_height as usize);
    let mut decoder = JpegDecoder::new_with_options(StreamReader::open(path)?, options);
    decoder
        .decode_headers()
        .map_err(|e| DecodeError::Jpeg(e.to_string()))?;
    let (width, height) = decoder
        .dimensions()
        .ok_or_else(|| DecodeError::Jpeg("JPEG header did not report dimensions".into()))?;
    let width = u32::try_from(width).map_err(|e| DecodeError::Jpeg(e.to_string()))?;
    let height = u32::try_from(height).map_err(|e| DecodeError::Jpeg(e.to_string()))?;
    limits.check_dimensions(width, height)?;

    // Same colour-space selection as `image`'s JPEG backend.
    let out_cs = match decoder.input_colorspace() {
        Some(cs @ (ColorSpace::RGB | ColorSpace::RGBA | ColorSpace::Luma | ColorSpace::LumaA)) => {
            cs
        }
        _ => ColorSpace::RGB,
    };
    let out_opts = (*decoder.options()).jpeg_set_out_colorspace(out_cs);
    decoder.set_options(out_opts);
    let buffer_len = decoder
        .output_buffer_size()
        .ok_or_else(|| DecodeError::Jpeg("output buffer size overflow".into()))?;
    limits.check_alloc(buffer_len as u64)?;
    let mut pixels = vec![0_u8; buffer_len];
    decoder
        .decode_into(&mut pixels)
        .map_err(|e| DecodeError::Jpeg(e.to_string()))?;

    let bad_len = || DecodeError::Jpeg("decoded buffer length mismatch".into());
    let (w, h) = (width, height);
    match out_cs {
        ColorSpace::Luma => image::GrayImage::from_raw(w, h, pixels)
            .map(DynamicImage::ImageLuma8)
            .ok_or_else(bad_len),
        ColorSpace::LumaA => image::ImageBuffer::from_raw(w, h, pixels)
            .map(DynamicImage::ImageLumaA8)
            .ok_or_else(bad_len),
        ColorSpace::RGBA => image::RgbaImage::from_raw(w, h, pixels)
            .map(DynamicImage::ImageRgba8)
            .ok_or_else(bad_len),
        _ => RgbImage::from_raw(w, h, pixels)
            .map(DynamicImage::ImageRgb8)
            .ok_or_else(bad_len),
    }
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
    fn jpeg_full_decode_uses_streaming_path_and_honours_limits() {
        let dir = temp_dir("jpeg-stream");
        let jpg = dir.join("photo.jpg");
        image::RgbImage::from_fn(256, 192, |x, y| image::Rgb([x as u8, y as u8, 128]))
            .save(&jpg)
            .unwrap();

        let decoded = decode_limited(&jpg, DecodeLimits::default()).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (256, 192));
        assert!(matches!(decoded, DynamicImage::ImageRgb8(_)));

        let narrow = DecodeLimits {
            max_width: 100,
            ..DecodeLimits::default()
        };
        // Either our check_dimensions or zune's DecoderOptions max_width rejects it pre-allocation.
        assert!(matches!(
            decode_limited(&jpg, narrow),
            Err(DecodeError::DimensionsExceeded { .. }) | Err(DecodeError::Jpeg(_))
        ));
        let tight = DecodeLimits {
            max_alloc_bytes: 1024,
            ..DecodeLimits::default()
        };
        assert!(matches!(
            decode_limited(&jpg, tight),
            Err(DecodeError::AllocationExceeded { .. })
        ));

        // Corrupt SOF0 segment header (claims 17-byte segment, truncated payload) fails cleanly.
        let corrupt = dir.join("corrupt.jpg");
        std::fs::write(&corrupt, [0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08]).unwrap();
        assert!(decode_limited(&corrupt, DecodeLimits::default()).is_err());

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

    #[test]
    fn exif_orientation_normalises_inspect_decode_and_row_stream() {
        use crate::Profile;
        use crate::quota::QuotaManager;
        use crate::streaming::RowStream;

        let dir = temp_dir("orientation");
        for value in 2..=8_u8 {
            let path = dir.join(format!("o{value}.jpg"));
            crate::test_support::write_oriented_jpeg(&path, 64, 48, value);
            let expected_dims = crate::test_support::oriented_dims(64, 48, value);
            let info = inspect_limited(&path, DecodeLimits::default()).unwrap();
            assert_eq!(
                (info.width, info.height),
                expected_dims,
                "orientation {value}"
            );

            let decoded = decode_limited(&path, DecodeLimits::default()).unwrap();
            assert_eq!(
                (decoded.width(), decoded.height()),
                expected_dims,
                "orientation {value}"
            );
            crate::test_support::assert_upright_quadrants(&decoded.to_rgb8(), value);

            let quota = QuotaManager::new(Profile::Default);
            let mut stream = RowStream::open(&path, DecodeLimits::default(), &quota)
                .unwrap()
                .expect("baseline JPEG must stream");
            assert_eq!((stream.width(), stream.height()), expected_dims);
            let mut bands = Vec::new();
            while let Some(band) = stream.next_band().unwrap() {
                bands.extend_from_slice(band);
            }
            let expected = decoded.to_rgba8().into_raw();
            assert_eq!(bands.len(), expected.len(), "orientation {value}");
            let max_diff = bands
                .iter()
                .zip(expected.iter())
                .map(|(a, b)| a.abs_diff(*b))
                .max()
                .unwrap();
            assert!(max_diff <= 3, "orientation {value}: max diff {max_diff}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
