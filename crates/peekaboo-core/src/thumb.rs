//! Thumbnail generation.
//!
//! JPEG thumbnails are decoded at a native reduced IDCT scale (1/2, 1/4 or 1/8) chosen so
//! the scaled frame still covers the requested size, then downscaled. A 50 MP JPEG is
//! therefore never decoded at full resolution. Other formats decode normally and downscale
//! until their codecs expose scaled decoding.

use std::error::Error;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::decode::{DecodeLimits, decode_limited};
use image::{DynamicImage, ImageFormat, RgbImage};
use zune_jpeg::zune_core::bytestream::{ZByteIoError, ZByteReaderTrait, ZSeekFrom};
use zune_jpeg::zune_core::options::DecoderOptions;
use zune_jpeg::{JpegDecoder, JpegScale};

/// Native reduced-IDCT scales from most to least reduced.
const JPEG_SCALES: [JpegScale; 3] = [JpegScale::Eighth, JpegScale::Quarter, JpegScale::Half];

/// Window size of the streaming JPEG reader.
const STREAM_BUFFER_BYTES: usize = 1024 * 1024;

/// Buffered forward-only file reader for `zune-jpeg`.
///
/// `zune-jpeg`'s blanket `BufRead + Seek` reader routes its hot per-byte path through
/// `BufRead::read`, roughly doubling decode time. This reader keeps a 1 MiB window and
/// serves the hot path from a slice (like the in-memory cursor) while never holding the
/// whole JPEG: a 50 MP file is ~22 MB, which would otherwise dominate peak RSS.
struct StreamReader {
    file: File,
    buf: Vec<u8>,
    pos: usize,
    filled: usize,
    base: u64,
    len: u64,
}

impl StreamReader {
    fn open(path: &Path) -> std::io::Result<Self> {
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
    let thumb = scaled_thumbnail(input, size, limits)?;
    let out = out.map_or_else(|| default_thumb_path(input), Path::to_path_buf);
    // Never overwrite the source image, even if --out points at it (directly or via a symlink).
    if same_file(input, &out)? {
        return Err(format!("refusing to overwrite the input file '{}'", input.display()).into());
    }
    thumb.save(&out)?;
    Ok(out)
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
    let image = scaled_thumbnail(input, size, limits)?.to_rgba8();
    let (width, height) = image.dimensions();
    Ok(ThumbnailImage {
        width,
        height,
        rgba: image.into_raw(),
    })
}

/// Shared decode path: scaled JPEG decode when a reduced scale covers `size`, otherwise a
/// full decode under `limits` followed by downscaling.
fn scaled_thumbnail(
    input: &Path,
    size: u32,
    limits: DecodeLimits,
) -> Result<DynamicImage, Box<dyn Error>> {
    let format = image::ImageReader::open(input)?
        .with_guessed_format()?
        .format();
    match format {
        Some(ImageFormat::Jpeg) => match scaled_jpeg_thumbnail(input, size, limits)? {
            Some(thumb) => Ok(thumb),
            None => Ok(decode_limited(input, limits)?.thumbnail(size, size)),
        },
        _ => Ok(decode_limited(input, limits)?.thumbnail(size, size)),
    }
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
}
