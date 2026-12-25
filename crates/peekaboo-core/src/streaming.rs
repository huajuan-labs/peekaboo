//! Bounded-memory RGBA band decoding for PNG and JPEG files.
//!
//! [`RowStream`] never allocates a full image frame. It reads source pixels forward into a
//! small caller-visible band of `band_rows` RGBA rows (`width * band_rows * 4` bytes) plus a
//! codec-native scratch row/band, reserving the exact combined scratch size in
//! [`Category::DecodeBuffers`] of a [`QuotaManager`] for as long as the stream lives.
//!
//! - Non-interlaced PNG is decoded row by row via `png` (`EXPAND` transforms, matching `image`).
//! - Baseline/extended-sequential JPEG is decoded MCU stripe by stripe via `zune-jpeg`'s
//!   `scanline_output` session straight into our native scratch band (no full-frame `Vec<u8>`).
//! - Interlaced (Adam7) PNG and progressive/multi-scan JPEG need whole-frame buffering; `open`
//!   returns `Ok(None)` for them so callers can fall back to `decode_limited` under
//!   [`DecodeLimits`], which refuses oversized frames with a clear error.
//! - JPEGs with EXIF Orientation 2-8 are normalised to display orientation first. The rotated
//!   RGBA frame is staged in a temporary file (not RAM), then streamed in bands; the temp file
//!   is removed when the stream is dropped.

use std::fs::{File, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use image::ImageFormat;
use png::{BitDepth, ColorType, Transformations};
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;
use zune_jpeg::{JpegDecoder, ScanlineReadStatus};

use crate::decode::{DecodeError, DecodeLimits};
use crate::exif::{Orientation, display_dimensions, read_orientation};
use crate::formats::sniff_path;
use crate::quota::{Category, QuotaManager, Reservation};

/// Target bytes per band reservation budget share for one stream.
const BAND_BUDGET_FRACTION_DIVISOR: usize = 4;
const MIN_BAND_ROWS: usize = 64;
const MAX_BAND_ROWS: usize = 256;
const PNG_INTERNAL_BUFFER_CAP: usize = 4 * 1024 * 1024;

/// Temporary file guard for an oriented RGBA backing store. Declared after the file handle so
/// Windows removes it only after the handle has been closed.
struct TempPathGuard {
    path: PathBuf,
}

impl Drop for TempPathGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

enum Source {
    Png {
        reader: Box<png::Reader<BufReader<File>>>,
        color_type: ColorType,
        bit_depth: BitDepth,
    },
    Jpeg {
        decoder: Box<JpegDecoder<BufReader<File>>>,
        row_bytes: usize,
        luma_only: bool,
    },
    RgbaFile {
        file: File,
        _guard: TempPathGuard,
    },
}

/// A bounded forward RGBA band reader over a PNG or baseline JPEG file.
pub struct RowStream {
    width: u32,
    height: u32,
    next_row: u32,
    band_rows: usize,
    has_alpha: bool,
    /// RGBA output band (`band_rows * width * 4` bytes).
    rgba: Vec<u8>,
    /// Codec-native scratch: single expanded row for PNG, native row band for JPEG.
    native: Vec<u8>,
    source: Source,
    _reservation: Reservation,
}

fn band_rows_for(width: u32, height: u32, quota: &QuotaManager) -> usize {
    // Budget for this stream's RGBA band + native JPEG scratch (~7 bytes/pixel worst case).
    let per_stream_budget = (quota.cap_bytes(Category::DecodeBuffers)
        / BAND_BUDGET_FRACTION_DIVISOR)
        .clamp(512 * 1024, 8 * 1024 * 1024);
    let denom = width.max(1) as usize * 7;
    let rows = (per_stream_budget / denom).clamp(MIN_BAND_ROWS, MAX_BAND_ROWS);
    rows.min(height.max(1) as usize)
}

impl RowStream {
    /// Opens `path` for streaming decode. Returns `Ok(None)` for interlaced PNG or progressive
    /// JPEG (which cannot stream forward without full-frame buffering).
    ///
    /// Checks untrusted header dimensions against `limits` (`max_width`/`max_height` safety net)
    /// and reserves the band scratch buffers in `quota` under `Category::DecodeBuffers`.
    pub fn open(
        path: &Path,
        limits: DecodeLimits,
        quota: &QuotaManager,
    ) -> Result<Option<Self>, DecodeError> {
        if let Some(format) = sniff_path(path)? {
            return Err(format.error());
        }
        let mut probe = image::ImageReader::open(path)?;
        probe = probe.with_guessed_format()?;
        let raw = match probe.format() {
            Some(ImageFormat::Png) => open_png(path, limits, quota)?,
            Some(ImageFormat::Jpeg) => open_jpeg(path, limits, quota)?,
            _ => {
                // Unrecognised or non-PNG/JPEG input: let full decode path report it.
                return Ok(None);
            }
        };
        let Some(raw) = raw else {
            return Ok(None);
        };
        let orientation = read_orientation(path);
        if orientation == Orientation::NoTransforms {
            return Ok(Some(raw));
        }
        orient_stream(raw, orientation, quota).map(Some)
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Maximum number of RGBA rows returned by one [`RowStream::next_band`] call.
    pub fn band_rows(&self) -> usize {
        self.band_rows
    }

    pub fn has_alpha(&self) -> bool {
        self.has_alpha
    }

    /// Heap scratch bytes reserved against `Category::DecodeBuffers` for this stream.
    pub fn scratch_bytes(&self) -> usize {
        self.rgba.len() + self.native.len()
    }

    /// Reads the next band of up to `band_rows` RGBA rows.
    ///
    /// Returns `Some(slice)` where `slice.len() == rows * width * 4`, or `None` once every
    /// row has been read. The slice borrows internal storage and is valid until the next call.
    pub fn next_band(&mut self) -> Result<Option<&[u8]>, DecodeError> {
        if self.next_row >= self.height {
            return Ok(None);
        }
        let width = self.width as usize;
        let rows_wanted = self.band_rows.min((self.height - self.next_row) as usize);
        let rgba_row_bytes = width * 4;
        let rgba = &mut self.rgba[..rows_wanted * rgba_row_bytes];

        match &mut self.source {
            Source::Png {
                reader,
                color_type,
                bit_depth,
            } => {
                let mut rows_read = 0;
                while rows_read < rows_wanted {
                    let next = reader
                        .read_row(&mut self.native)
                        .map_err(|e| DecodeError::Stream(e.to_string()))?;
                    if next.is_none() {
                        break;
                    }
                    let dst =
                        &mut rgba[rows_read * rgba_row_bytes..(rows_read + 1) * rgba_row_bytes];
                    expand_png_row(&self.native, dst, width, *color_type, *bit_depth)?;
                    rows_read += 1;
                }
                if rows_read == 0 {
                    return Err(DecodeError::Stream(
                        "PNG stream ended before declared image height".into(),
                    ));
                }
                self.next_row += rows_read as u32;
                Ok(Some(&rgba[..rows_read * rgba_row_bytes]))
            }
            Source::Jpeg {
                decoder,
                row_bytes,
                luma_only,
            } => {
                let native = &mut self.native[..rows_wanted * *row_bytes];
                let mut got = 0_usize;
                {
                    let mut session = decoder.scanline_output();
                    let started = session
                        .start()
                        .map_err(|e| DecodeError::Jpeg(e.to_string()))?;
                    match started {
                        zune_jpeg::ScanlineStatus::Ready => {}
                        zune_jpeg::ScanlineStatus::Complete => return Ok(None),
                        zune_jpeg::ScanlineStatus::NeedMoreInput => {
                            return Err(DecodeError::Stream(
                                "JPEG header did not complete while streaming".into(),
                            ));
                        }
                        _ => {
                            return Err(DecodeError::Stream(
                                "unexpected JPEG scanline session status at start".into(),
                            ));
                        }
                    }
                    while got < rows_wanted {
                        let out = &mut native[got * *row_bytes..rows_wanted * *row_bytes];
                        let status = session
                            .read_scanlines(out, *row_bytes)
                            .map_err(|e| DecodeError::Jpeg(e.to_string()))?;
                        match status {
                            ScanlineReadStatus::RowsProcessed { rows } if rows > 0 => {
                                got += rows;
                            }
                            ScanlineReadStatus::Complete => break,
                            ScanlineReadStatus::NeedMoreInput => {
                                return Err(DecodeError::Stream(
                                    "unexpected end of JPEG entropy data while reading scanlines"
                                        .into(),
                                ));
                            }
                            ScanlineReadStatus::RowsProcessed { .. } => {
                                return Err(DecodeError::Stream(
                                    "JPEG scanline reader made no progress".into(),
                                ));
                            }
                            _ => {
                                return Err(DecodeError::Stream(
                                    "unexpected JPEG scanline read status".into(),
                                ));
                            }
                        }
                    }
                }
                if got == 0 {
                    return Err(DecodeError::Stream(
                        "JPEG stream ended before declared image height".into(),
                    ));
                }
                if *luma_only {
                    for (row_idx, row) in native[..got * *row_bytes].chunks_exact(width).enumerate()
                    {
                        let dst =
                            &mut rgba[row_idx * rgba_row_bytes..(row_idx + 1) * rgba_row_bytes];
                        for (px, &y) in dst.as_chunks_mut::<4>().0.iter_mut().zip(row) {
                            px[0] = y;
                            px[1] = y;
                            px[2] = y;
                            px[3] = 255;
                        }
                    }
                } else {
                    for (row_idx, row) in native[..got * *row_bytes]
                        .chunks_exact(width * 3)
                        .enumerate()
                    {
                        let dst =
                            &mut rgba[row_idx * rgba_row_bytes..(row_idx + 1) * rgba_row_bytes];
                        for (px, rgb) in dst
                            .as_chunks_mut::<4>()
                            .0
                            .iter_mut()
                            .zip(row.as_chunks::<3>().0.iter())
                        {
                            px[0] = rgb[0];
                            px[1] = rgb[1];
                            px[2] = rgb[2];
                            px[3] = 255;
                        }
                    }
                }
                self.next_row += got as u32;
                Ok(Some(&rgba[..got * rgba_row_bytes]))
            }
            Source::RgbaFile { file, .. } => {
                let want = rows_wanted * rgba_row_bytes;
                file.read_exact(&mut rgba[..want]).map_err(|e| {
                    DecodeError::Stream(format!("oriented stream read failed: {e}"))
                })?;
                self.next_row += rows_wanted as u32;
                Ok(Some(&rgba[..want]))
            }
        }
    }
}

/// Materialises an oriented RGBA backing file in bounded memory, then returns a stream over it.
///
/// Orientations 2-4 can flip whole rows while streaming. Orientations 5-8 transpose the frame:
/// each raw band contributes short contiguous segments to output rows, scattered via seeks so the
/// raw band buffer stays the only large allocation.
fn orient_stream(
    mut raw: RowStream,
    orientation: Orientation,
    quota: &QuotaManager,
) -> Result<RowStream, DecodeError> {
    let raw_w = raw.width;
    let raw_h = raw.height;
    let (out_w, out_h) = display_dimensions(raw_w, raw_h, orientation);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!(
        "peekaboo-orient-{}-{stamp}.rgba",
        std::process::id()
    ));
    // Declared before `file` so on any early return Windows closes the handle before removing it.
    let guard = TempPathGuard { path };
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&guard.path)?;
    let total_bytes = u64::from(out_w) * u64::from(out_h) * 4;
    file.set_len(total_bytes)?;

    let raw_row_bytes = raw_w as usize * 4;
    let work_len = match orientation {
        Orientation::FlipHorizontal | Orientation::Rotate180 | Orientation::FlipVertical => {
            raw_row_bytes
        }
        _ => raw.band_rows * 4,
    };
    let _work_reservation = quota
        .reserve(Category::DecodeBuffers, work_len)
        .map_err(|e| DecodeError::from_quota(quota, e))?;
    let mut work = vec![0_u8; work_len];
    let mut y = 0_u32;

    match orientation {
        Orientation::FlipHorizontal | Orientation::Rotate180 | Orientation::FlipVertical => {
            while let Some(band) = raw.next_band()? {
                let rows = band.len() / raw_row_bytes;
                for r in 0..rows {
                    let row = &band[r * raw_row_bytes..(r + 1) * raw_row_bytes];
                    let dst = &mut work[..raw_row_bytes];
                    if matches!(
                        orientation,
                        Orientation::FlipHorizontal | Orientation::Rotate180
                    ) {
                        let pixels = raw_w as usize;
                        for px in 0..pixels {
                            let src = (pixels - 1 - px) * 4;
                            let dst_px = px * 4;
                            dst[dst_px..dst_px + 4].copy_from_slice(&row[src..src + 4]);
                        }
                    } else {
                        dst.copy_from_slice(row);
                    }
                    let raw_y = y + r as u32;
                    let out_y = if matches!(
                        orientation,
                        Orientation::Rotate180 | Orientation::FlipVertical
                    ) {
                        raw_h - 1 - raw_y
                    } else {
                        raw_y
                    };
                    let offset = u64::from(out_y) * u64::from(out_w) * 4;
                    file.seek(SeekFrom::Start(offset))?;
                    file.write_all(&work[..raw_row_bytes])?;
                }
                y += rows as u32;
            }
        }
        _ => {
            while let Some(band) = raw.next_band()? {
                let rows = band.len() / raw_row_bytes;
                let seg_bytes = rows * 4;
                for rx in 0..raw_w as usize {
                    let dst = &mut work[..seg_bytes];
                    for j in 0..rows {
                        let src_row = if matches!(
                            orientation,
                            Orientation::Rotate90 | Orientation::Rotate270FlipH
                        ) {
                            rows - 1 - j
                        } else {
                            j
                        };
                        let src = src_row * raw_row_bytes + rx * 4;
                        dst[j * 4..j * 4 + 4].copy_from_slice(&band[src..src + 4]);
                    }
                    let raw_y0 = y;
                    let (out_y, out_x0) = match orientation {
                        Orientation::Rotate90FlipH => (rx as u32, raw_y0),
                        Orientation::Rotate90 => (rx as u32, raw_h - (raw_y0 + rows as u32)),
                        Orientation::Rotate270FlipH => {
                            (raw_w - 1 - rx as u32, raw_h - (raw_y0 + rows as u32))
                        }
                        Orientation::Rotate270 => (raw_w - 1 - rx as u32, raw_y0),
                        _ => unreachable!("handled by row-wise branch"),
                    };
                    let offset = (u64::from(out_y) * u64::from(out_w) + u64::from(out_x0)) * 4;
                    file.seek(SeekFrom::Start(offset))?;
                    file.write_all(&work[..seg_bytes])?;
                }
                y += rows as u32;
            }
        }
    }
    file.flush()?;
    file.seek(SeekFrom::Start(0))?;

    let has_alpha = raw.has_alpha();
    drop(_work_reservation);
    drop(raw);

    let band_rows = band_rows_for(out_w, out_h, quota);
    let rgba = vec![0_u8; band_rows * out_w as usize * 4];
    let reservation = quota
        .reserve(Category::DecodeBuffers, rgba.len())
        .map_err(|e| DecodeError::from_quota(quota, e))?;
    Ok(RowStream {
        width: out_w,
        height: out_h,
        next_row: 0,
        band_rows,
        has_alpha,
        rgba,
        native: Vec::new(),
        source: Source::RgbaFile {
            file,
            _guard: guard,
        },
        _reservation: reservation,
    })
}

fn expand_png_row(
    raw: &[u8],
    dst: &mut [u8],
    width: usize,
    color_type: ColorType,
    bit_depth: BitDepth,
) -> Result<(), DecodeError> {
    let depth16 = match bit_depth {
        BitDepth::Eight => false,
        BitDepth::Sixteen => true,
        other => {
            return Err(DecodeError::Stream(format!(
                "unexpected PNG bit depth after EXPAND: {other:?}"
            )));
        }
    };
    let step = match (color_type, depth16) {
        (ColorType::Grayscale, false) => 1,
        (ColorType::Grayscale, true) => 2,
        (ColorType::GrayscaleAlpha, false) => 2,
        (ColorType::GrayscaleAlpha, true) => 4,
        (ColorType::Rgb, false) => 3,
        (ColorType::Rgb, true) => 6,
        (ColorType::Rgba, false) => 4,
        (ColorType::Rgba, true) => 8,
        (ColorType::Indexed, _) => {
            return Err(DecodeError::Stream(
                "indexed PNG row was not expanded by EXPAND transform".into(),
            ));
        }
    };
    if raw.len() < width * step {
        return Err(DecodeError::Stream(
            "PNG decoded row shorter than expected".into(),
        ));
    }
    for (px, src) in dst
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(raw.chunks_exact(step).take(width))
    {
        if depth16 {
            // 16-bit big-endian samples: take high byte, matching image::to_rgba8() scale (>> 8).
            match color_type {
                ColorType::Grayscale => {
                    px[0] = src[0];
                    px[1] = src[0];
                    px[2] = src[0];
                    px[3] = 255;
                }
                ColorType::GrayscaleAlpha => {
                    px[0] = src[0];
                    px[1] = src[0];
                    px[2] = src[0];
                    px[3] = src[2];
                }
                ColorType::Rgb => {
                    px[0] = src[0];
                    px[1] = src[2];
                    px[2] = src[4];
                    px[3] = 255;
                }
                ColorType::Rgba => {
                    px[0] = src[0];
                    px[1] = src[2];
                    px[2] = src[4];
                    px[3] = src[6];
                }
                ColorType::Indexed => unreachable!(),
            }
        } else {
            match color_type {
                ColorType::Grayscale => {
                    px[0] = src[0];
                    px[1] = src[0];
                    px[2] = src[0];
                    px[3] = 255;
                }
                ColorType::GrayscaleAlpha => {
                    px[0] = src[0];
                    px[1] = src[0];
                    px[2] = src[0];
                    px[3] = src[1];
                }
                ColorType::Rgb => {
                    px[0] = src[0];
                    px[1] = src[1];
                    px[2] = src[2];
                    px[3] = 255;
                }
                ColorType::Rgba => {
                    px[0] = src[0];
                    px[1] = src[1];
                    px[2] = src[2];
                    px[3] = src[3];
                }
                ColorType::Indexed => unreachable!(),
            }
        }
    }
    Ok(())
}

fn open_png(
    path: &Path,
    limits: DecodeLimits,
    quota: &QuotaManager,
) -> Result<Option<RowStream>, DecodeError> {
    let file = File::open(path)?;
    let mut decoder = png::Decoder::new(BufReader::with_capacity(256 * 1024, file));
    decoder.set_transformations(Transformations::EXPAND);
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    let internal_cap = (limits.max_alloc_bytes / 4)
        .clamp(2 * 1024 * 1024, PNG_INTERNAL_BUFFER_CAP as u64) as usize;
    decoder.set_limits(png::Limits {
        bytes: internal_cap,
    });
    let reader = decoder
        .read_info()
        .map_err(|e| DecodeError::Stream(e.to_string()))?;
    let info = reader.info();
    let width = info.width;
    let height = info.height;
    limits.check_dimensions(width, height)?;
    if info.interlaced {
        return Ok(None);
    }
    let (color_type, bit_depth) = reader.output_color_type();
    let has_alpha = matches!(color_type, ColorType::Rgba | ColorType::GrayscaleAlpha);
    let line_bytes = reader
        .output_line_size(width)
        .ok_or_else(|| DecodeError::Stream("PNG row size overflow".into()))?;
    let band_rows = band_rows_for(width, height, quota);
    let rgba = vec![0_u8; band_rows * width as usize * 4];
    let native = vec![0_u8; line_bytes.max(width as usize * 4)];
    let total_scratch = rgba.len() + native.len();
    let reservation = quota
        .reserve(Category::DecodeBuffers, total_scratch)
        .map_err(|e| DecodeError::from_quota(quota, e))?;
    Ok(Some(RowStream {
        width,
        height,
        next_row: 0,
        band_rows,
        has_alpha,
        rgba,
        native,
        source: Source::Png {
            reader: Box::new(reader),
            color_type,
            bit_depth,
        },
        _reservation: reservation,
    }))
}

fn open_jpeg(
    path: &Path,
    limits: DecodeLimits,
    quota: &QuotaManager,
) -> Result<Option<RowStream>, DecodeError> {
    if jpeg_header_progressive_or_multiscan(path)? {
        return Ok(None);
    }
    let options = DecoderOptions::default()
        .set_strict_mode(false)
        .set_max_width(limits.max_width as usize)
        .set_max_height(limits.max_height as usize);
    let reader = BufReader::with_capacity(1024 * 1024, File::open(path)?);
    let mut decoder = JpegDecoder::new_with_options(reader, options);
    decoder
        .decode_headers()
        .map_err(|e| DecodeError::Jpeg(e.to_string()))?;
    let (width, height) = decoder
        .dimensions()
        .ok_or_else(|| DecodeError::Jpeg("JPEG header did not report dimensions".into()))?;
    let width = u32::try_from(width).map_err(|e| DecodeError::Jpeg(e.to_string()))?;
    let height = u32::try_from(height).map_err(|e| DecodeError::Jpeg(e.to_string()))?;
    limits.check_dimensions(width, height)?;

    let luma_only = matches!(decoder.input_colorspace(), Some(ColorSpace::Luma));
    let out_cs = if luma_only {
        ColorSpace::Luma
    } else {
        ColorSpace::RGB
    };
    let opts = (*decoder.options()).jpeg_set_out_colorspace(out_cs);
    decoder.set_options(opts);
    let row_bytes = width as usize * if luma_only { 1 } else { 3 };
    let band_rows = band_rows_for(width, height, quota);
    let rgba = vec![0_u8; band_rows * width as usize * 4];
    let native = vec![0_u8; band_rows * row_bytes];
    let total_scratch = rgba.len() + native.len();
    let reservation = quota
        .reserve(Category::DecodeBuffers, total_scratch)
        .map_err(|e| DecodeError::from_quota(quota, e))?;
    Ok(Some(RowStream {
        width,
        height,
        next_row: 0,
        band_rows,
        has_alpha: false,
        rgba,
        native,
        source: Source::Jpeg {
            decoder: Box::new(decoder),
            row_bytes,
            luma_only,
        },
        _reservation: reservation,
    }))
}

/// Reads only JPEG header markers up to SOS to detect progressive SOF2 (or other non-sequential
/// SOF markers). `num_scans` multi-scan non-progressive JPEGs are rare; `zune-jpeg` handles
/// their scanline state internally within our bounded band reads.
fn jpeg_header_progressive_or_multiscan(path: &Path) -> Result<bool, DecodeError> {
    let mut file = File::open(path)?;
    let mut head = vec![0_u8; 256 * 1024];
    let mut filled = 0_usize;
    while filled < head.len() {
        let n = file.read(&mut head[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    head.truncate(filled);
    if head.len() < 4 || head[0] != 0xFF || head[1] != 0xD8 {
        return Ok(false);
    }
    let mut pos = 2_usize;
    while pos + 4 <= head.len() {
        while pos < head.len() && head[pos] == 0xFF {
            pos += 1;
        }
        if pos >= head.len() {
            break;
        }
        let marker = head[pos];
        pos += 1;
        if marker == 0xD8 || marker == 0xD9 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if marker == 0xDA {
            break;
        }
        if pos + 2 > head.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([head[pos], head[pos + 1]]) as usize;
        if seg_len < 2 {
            break;
        }
        if (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            // SOF0 (0xC0) and extended sequential SOF1 (0xC1) are non-progressive.
            return Ok(marker != 0xC0 && marker != 0xC1);
        }
        pos += seg_len;
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quota::Category;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-stream-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn png_bands_match_full_decode_and_release_reservation() {
        let dir = temp_dir("png-bands");
        let path = dir.join("tall.png");
        let img = image::RgbaImage::from_fn(97, 513, |x, y| {
            image::Rgba([
                (x * 3 % 256) as u8,
                (y * 5 % 256) as u8,
                ((x + y) % 251) as u8,
                (x % 255 + y % 2) as u8,
            ])
        });
        img.save(&path).unwrap();
        let expected = crate::decode_limited(&path, DecodeLimits::default())
            .unwrap()
            .to_rgba8();

        let qm = QuotaManager::new(crate::Profile::Default);
        {
            let mut stream = RowStream::open(&path, DecodeLimits::default(), &qm)
                .unwrap()
                .expect("non-interlaced PNG is streamable");
            assert_eq!((stream.width(), stream.height()), (97, 513));
            assert_eq!(
                qm.used_bytes(Category::DecodeBuffers),
                stream.scratch_bytes()
            );
            assert_eq!(
                stream.scratch_bytes(),
                stream.rgba.len() + stream.native.len()
            );
            assert!(stream.scratch_bytes() < 200_000);

            let mut assembled = Vec::with_capacity((97 * 513 * 4) as usize);
            let mut bands = 0;
            while let Some(band) = stream.next_band().unwrap() {
                assembled.extend_from_slice(band);
                bands += 1;
            }
            assert!(bands > 1, "expected multiple bands, got {bands}");
            assert_eq!(assembled.as_slice(), expected.as_raw().as_slice());
            assert!(stream.next_band().unwrap().is_none());
            assert_eq!(
                qm.used_bytes(Category::DecodeBuffers),
                stream.scratch_bytes()
            );
        }
        assert_eq!(
            qm.used_bytes(Category::DecodeBuffers),
            0,
            "reservation released on drop"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn baseline_jpeg_streams_in_bands_without_full_frame() {
        let dir = temp_dir("jpg-bands");
        let path = dir.join("photo.jpg");
        image::RgbImage::from_fn(777, 900, |x, y| {
            image::Rgb([(x % 251) as u8, (y % 241) as u8, ((x * 2 + y) % 250) as u8])
        })
        .save(&path)
        .unwrap();
        let expected = crate::decode_limited(&path, DecodeLimits::default())
            .unwrap()
            .to_rgba8();

        let qm = QuotaManager::new(crate::Profile::Default);
        let mut stream = RowStream::open(&path, DecodeLimits::default(), &qm)
            .unwrap()
            .expect("baseline JPEG is streamable");
        assert_eq!(stream.height(), 900);
        let mut assembled = Vec::new();
        let mut bands = 0;
        while let Some(band) = stream.next_band().unwrap() {
            assembled.extend_from_slice(band);
            bands += 1;
        }
        assert!(
            bands >= 2,
            "expected multiple bands for 900 rows, got {bands}"
        );
        assert_eq!(assembled.len(), 777 * 900 * 4);
        let mut max_diff = 0_u8;
        for (a, b) in assembled.iter().zip(expected.as_raw().iter()) {
            max_diff = max_diff.max(a.abs_diff(*b));
        }
        assert!(
            max_diff <= 2,
            "JPEG band decode differs from full decode by {max_diff}"
        );
        drop(stream);
        assert_eq!(qm.used_bytes(Category::DecodeBuffers), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reservation_failure_reports_profile_name() {
        let dir = temp_dir("quota-refused");
        let path = dir.join("small.png");
        image::RgbaImage::from_pixel(128, 128, image::Rgba([10, 20, 30, 255]))
            .save(&path)
            .unwrap();
        let qm = QuotaManager::new(crate::Profile::Lean);
        // Exhaust decode_buffers cap so RowStream's reservation must fail.
        let cap = qm.cap_bytes(Category::DecodeBuffers);
        let _hold = qm.reserve(Category::DecodeBuffers, cap).unwrap();
        let err = match RowStream::open(&path, DecodeLimits::default(), &qm) {
            Ok(_) => panic!("reservation should have been refused"),
            Err(e) => e,
        };
        assert!(err.to_string().contains("profile 'lean'"), "{err}");
        assert_eq!(qm.used_bytes(Category::DecodeBuffers), cap);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    struct DirGuard(std::path::PathBuf);

    impl Drop for DirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn quota_manager_reserves_framebuffer_staging_caches_and_decode_scratch() {
        use crate::cache::{RegionDecoder, TileGrid};
        use crate::render::{Framebuffer, StagingFrame};
        use crate::strip::ThumbnailCache;
        use crate::thumb::ThumbnailImage;

        const MB: usize = 1024 * 1024;
        let qm = QuotaManager::new(crate::Profile::Default);

        // 1. Framebuffer reservation tracks resize_checked and refuses over-cap resizes.
        let mut fb = Framebuffer::new_with_quota(64, 48, &qm).unwrap();
        assert_eq!(qm.used_bytes(Category::Framebuffer), 64 * 48 * 4);
        fb.resize_checked(128, 64).unwrap();
        assert_eq!(qm.used_bytes(Category::Framebuffer), 128 * 64 * 4);
        let before = qm.used_bytes(Category::Framebuffer);
        assert!(fb.resize_checked(4096, 4096).is_err());
        assert_eq!(qm.used_bytes(Category::Framebuffer), before);

        // 2. StagingFrame reserves Category::UiShell and follows framebuffer size on upload.
        let mut staging = StagingFrame::new(16, 16, &qm).unwrap();
        assert_eq!(qm.used_bytes(Category::UiShell), 16 * 16 * 4);
        fb.clear([0, 0, 0]);
        fb.rgba_mut()[0] = 10;
        fb.rgba_mut()[1] = 20;
        fb.rgba_mut()[2] = 30;
        fb.clear_dirty();
        fb.mark_dirty(crate::viewport::PixelRect {
            x0: 0,
            y0: 0,
            x1: 1,
            y1: 1,
        });
        let dirty = staging.upload_from(&mut fb).unwrap().unwrap();
        assert_eq!(dirty.width(), 1);
        assert_eq!(staging.bytes(), 128 * 64 * 4);
        assert_eq!(qm.used_bytes(Category::UiShell), 128 * 64 * 4);
        assert_eq!(&staging.bgra()[0..4], &[30, 20, 10, 255]);

        // 3. TileCache reservation holds the effective tile-cache quota for cache lifetime.
        let grid = TileGrid::new(256, 256, 128);
        let decoder = RegionDecoder::new(256, 256, vec![7_u8; 256 * 256 * 4]).unwrap();
        let tile_quota = 4 * MB;
        let mut tiles =
            crate::cache::TileCache::new_with_quota(grid, decoder, tile_quota, &qm).unwrap();
        assert_eq!(qm.used_bytes(Category::TileCache), tile_quota);
        tiles.with_tile(0, 0, |_| ()).unwrap();
        assert_eq!(tiles.used_bytes(), 128 * 128 * 4);
        assert_eq!(qm.used_bytes(Category::TileCache), tile_quota);

        // 4. ThumbnailCache reservation holds its quota for cache lifetime.
        let thumb_quota = 2 * MB;
        let mut thumbs = ThumbnailCache::new_with_quota(thumb_quota, &qm).unwrap();
        assert_eq!(qm.used_bytes(Category::ThumbnailCache), thumb_quota);
        let stored = thumbs.store(
            0,
            ThumbnailImage {
                width: 64,
                height: 64,
                rgba: vec![1_u8; 64 * 64 * 4],
            },
        );
        assert!(stored.is_some());
        assert_eq!(thumbs.used_bytes(), 64 * 64 * 4);

        // 5. Decode scratch from a live RowStream adds to the same ledger; total matches sum.
        let dir = DirGuard(temp_dir("five-resources"));
        let png_path = dir.0.join("s.png");
        image::RgbaImage::from_pixel(256, 256, image::Rgba([7, 7, 7, 255]))
            .save(&png_path)
            .unwrap();
        let stream = RowStream::open(&png_path, DecodeLimits::default(), &qm)
            .unwrap()
            .unwrap();
        let expected_total = qm.used_bytes(Category::UiShell)
            + qm.used_bytes(Category::Framebuffer)
            + qm.used_bytes(Category::TileCache)
            + qm.used_bytes(Category::ThumbnailCache)
            + qm.used_bytes(Category::DecodeBuffers);
        assert_eq!(qm.used_total_bytes(), expected_total);
        assert!(stream.scratch_bytes() > 0);
        drop(stream);

        drop(thumbs);
        drop(tiles);
        drop(staging);
        drop(fb);
        assert_eq!(qm.used_total_bytes(), 0);
        for cat in Category::ALL {
            assert_eq!(qm.used_bytes(cat), 0);
        }
    }

    fn fifty_mp_pixel(x: u32, y: u32) -> [u8; 3] {
        [
            ((x / 7 + y / 11) % 251) as u8,
            ((x / 13 + y / 5) % 241) as u8,
            ((x / 17 + y / 19) % 239) as u8,
        ]
    }

    /// Streams a 50 MP non-interlaced RGB PNG fixture to disk without ever building a
    /// full-frame buffer in memory.
    fn write_fifty_mp_png(path: &Path, width: u32, height: u32) {
        use std::io::Write as _;
        let file = File::create(path).unwrap();
        let mut encoder = png::Encoder::new(file, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        {
            let mut sw = writer.stream_writer().unwrap();
            let mut row = vec![0_u8; width as usize * 3];
            for y in 0..height {
                for (x, dst) in row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    let px = fifty_mp_pixel(x as u32, y);
                    dst.copy_from_slice(&px);
                }
                sw.write_all(&row).unwrap();
            }
            sw.finish().unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn fifty_mp_png_and_jpeg_pixel_commands_run_under_default_profile_without_full_frame() {
        const W: u32 = 8688; // 8688 x 5792 = 50,320,896 px (50 MP full-frame)
        const H: u32 = 5792;
        const TOTAL_PX: u64 = (W as u64) * (H as u64);
        const MB: usize = 1024 * 1024;

        let dir = DirGuard(temp_dir("fifty-mp"));
        let png = dir.0.join("big50.png");
        write_fifty_mp_png(&png, W, H);

        let limits = DecodeLimits::for_profile(crate::Profile::Default);
        let qm = QuotaManager::new(crate::Profile::Default);

        // RowStream band scratch stays bounded (< 8 MiB on a 50 MP frame).
        {
            let stream = RowStream::open(&png, limits, &qm).unwrap().unwrap();
            assert_eq!((stream.width(), stream.height()), (W, H));
            assert!(
                stream.scratch_bytes() < 8 * MB,
                "scratch={}",
                stream.scratch_bytes()
            );
            assert_eq!(
                qm.used_bytes(Category::DecodeBuffers),
                stream.scratch_bytes()
            );
        }
        assert_eq!(qm.used_bytes(Category::DecodeBuffers), 0);

        // pick-color on 50 MP PNG is exact at scattered rows (last band included).
        for (x, y) in [(0, 0), (4321, 2717), (W - 23, H - 17)] {
            let expected = fifty_mp_pixel(x, y);
            let s = crate::pick_color_with_profile(&png, x, y, crate::Profile::Default).unwrap();
            assert_eq!([s.r, s.g, s.b], expected, "PNG pixel mismatch at ({x},{y})");
        }

        // histogram on 50 MP PNG samples every pixel with bounded band peak bytes.
        let hist = crate::histogram_file_with_profile(&png, 1, crate::Profile::Default).unwrap();
        assert_eq!(hist.sampled_pixels, TOTAL_PX);
        assert_eq!(hist.red.iter().sum::<u64>(), TOTAL_PX);
        assert!(hist.peak_bytes < 8 * MB, "band peak={}", hist.peak_bytes);

        // convert PNG -> PNG streams and round-trips pixel-identically.
        let png_copy = dir.0.join("big50_copy.png");
        crate::convert_image_with_profile(&png, &png_copy, crate::Profile::Default).unwrap();
        let cmp =
            crate::compare_images_with_profile(&png, &png_copy, crate::Profile::Default).unwrap();
        assert!(cmp.same_dimensions);
        assert!(
            cmp.identical,
            "50 MP PNG round-trip changed pixels: {cmp:?}"
        );
        drop(cmp);
        std::fs::remove_file(&png_copy).unwrap();

        // convert PNG -> JPEG streams and produces a valid 50 MP baseline JPEG fixture.
        let jpg = dir.0.join("big50.jpg");
        crate::convert_image_with_profile(&png, &jpg, crate::Profile::Default).unwrap();
        let jpg_info = crate::inspect(&jpg).unwrap();
        assert_eq!((jpg_info.width, jpg_info.height), (W, H));

        // JPEG streaming RowStream scratch is also bounded.
        {
            let stream = RowStream::open(&jpg, limits, &qm).unwrap().unwrap();
            assert!(
                stream.scratch_bytes() < 8 * MB,
                "jpeg scratch={}",
                stream.scratch_bytes()
            );
        }
        assert_eq!(qm.used_bytes(Category::DecodeBuffers), 0);

        // JPEG pick-color: sample block interiors (away from DCT block edges).
        for (x, y) in [(35, 44), (4354, 2752), (8666, 5765)] {
            let expected = fifty_mp_pixel(x, y);
            let s = crate::pick_color_with_profile(&jpg, x, y, crate::Profile::Default).unwrap();
            for ch in 0..3 {
                let got = [s.r, s.g, s.b][ch];
                assert!(
                    got.abs_diff(expected[ch]) <= 20,
                    "JPEG pixel ({x},{y}) ch{ch}: got {got}, expected {}",
                    expected[ch]
                );
            }
        }

        // JPEG histogram & compare run on streaming bands.
        let jhist = crate::histogram_file_with_profile(&jpg, 1, crate::Profile::Default).unwrap();
        assert_eq!(jhist.sampled_pixels, TOTAL_PX);
        assert!(jhist.peak_bytes < 8 * MB);
        let self_cmp =
            crate::compare_images_with_profile(&jpg, &jpg, crate::Profile::Default).unwrap();
        assert!(self_cmp.identical);
        let cross_cmp =
            crate::compare_images_with_profile(&png, &jpg, crate::Profile::Default).unwrap();
        assert!(cross_cmp.same_dimensions);
        let diff = cross_cmp.pixels.unwrap();
        assert_eq!(diff.total_pixels, TOTAL_PX);
        assert!(
            diff.mean_abs_delta < 8.0,
            "mean_abs_delta={}",
            diff.mean_abs_delta
        );

        // JPEG convert -> PNG streams without full-frame allocation.
        let jpg_to_png = dir.0.join("jpg_to_png.png");
        crate::convert_image_with_profile(&jpg, &jpg_to_png, crate::Profile::Default).unwrap();
        let back_info = crate::inspect(&jpg_to_png).unwrap();
        assert_eq!((back_info.width, back_info.height), (W, H));
        std::fs::remove_file(&jpg_to_png).unwrap();

        // PNG thumbnail via streaming box filter (batch resize uses this path).
        let thumb_out = dir.0.join("thumb.png");
        crate::write_thumbnail_with_profile(&png, 128, Some(&thumb_out), crate::Profile::Default)
            .unwrap();
        let thumb_info = crate::inspect(&thumb_out).unwrap();
        assert_eq!(thumb_info.width, 128);
        assert!(thumb_info.height > 0);
    }
}
