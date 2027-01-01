//! Explicit opt-in write operations for agent-facing surfaces (MCP, CLI batch).
//!
//! These are the only mutating operations in `core`. They are never called automatically; the
//! host must grant write permission before calling them. All of them refuse to overwrite the
//! input file and honour [`DecodeLimits`] plus [`QuotaManager`] reservations. PNG and baseline
//! JPEG inputs convert through streaming bands without a full-frame heap allocation.

use std::error::Error;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use image::{ImageBuffer, ImageFormat};

use crate::Profile;
use crate::decode::{DecodeError, DecodeLimits, ProfileError, decode_limited};
use crate::meta::{MetaPolicy, SegmentInserter, SourceMetadata};
use crate::quota::{Category, QuotaManager};
use crate::streaming::RowStream;
use crate::thumb::same_file;

/// Temporary raw RGB file removed on drop (used to stream into the block-scanning JPEG encoder).
struct TempRgbFile {
    path: PathBuf,
}

impl Drop for TempRgbFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Convert an image to `format` (inferred from `output`'s extension) and write it to `output`.
/// Streams PNG and baseline JPEG without a full-frame allocation under `limits` and a default quota.
pub fn convert_image(
    input: &Path,
    output: &Path,
    limits: DecodeLimits,
) -> Result<ImageFormat, Box<dyn Error>> {
    let qm = QuotaManager::new(Profile::for_decode_limits(limits));
    convert_image_with_quota(input, output, limits, &qm)
}

/// [`convert_image`] under an explicit memory profile; errors name the profile used.
pub fn convert_image_with_profile(
    input: &Path,
    output: &Path,
    profile: Profile,
) -> Result<ImageFormat, Box<dyn Error>> {
    convert_image_with_quota(
        input,
        output,
        DecodeLimits::for_profile(profile),
        &QuotaManager::new(profile),
    )
    .map_err(|e| ProfileError::wrap(profile, e))
}

/// [`convert_image`] sharing a caller-supplied [`QuotaManager`] for decode scratch reservations.
pub fn convert_image_with_quota(
    input: &Path,
    output: &Path,
    limits: DecodeLimits,
    quota: &QuotaManager,
) -> Result<ImageFormat, Box<dyn Error>> {
    convert_image_with_policy(input, output, limits, quota, MetaPolicy::default())
}

/// [`convert_image_with_quota`] with an explicit [`MetaPolicy`] (AGENT-07).
///
/// The default policy strips everything (EXIF/GPS, XMP, IPTC, ICC). `keep_icc`
/// re-embeds the source ICC profile (PNG iCCP / JPEG APP2) and `keep_exif`
/// re-embeds the EXIF block (PNG eXIf / JPEG APP1); a policy that cannot be
/// satisfied fails before any output exists instead of silently changing the
/// result. Pixel dimensions and colour space are never changed by the policy.
pub fn convert_image_with_policy(
    input: &Path,
    output: &Path,
    limits: DecodeLimits,
    quota: &QuotaManager,
    policy: MetaPolicy,
) -> Result<ImageFormat, Box<dyn Error>> {
    if same_file(input, output)? {
        return Err(format!("refusing to overwrite the input file '{}'", input.display()).into());
    }
    let format = ImageFormat::from_path(output)?;
    if !matches!(format, ImageFormat::Png | ImageFormat::Jpeg) {
        return Err(format!("unsupported output format {format:?} (expected png or jpeg)").into());
    }

    let source = read_source_for_policy(input, policy)?;
    let stream = RowStream::open(input, limits, quota)?;
    if let Some(mut stream) = stream {
        match format {
            ImageFormat::Png => write_streaming_png(&mut stream, output, quota, &policy, &source)?,
            ImageFormat::Jpeg => {
                write_streaming_jpeg(&mut stream, output, quota, &policy, &source)?
            }
            _ => unreachable!("checked above"),
        }
        return Ok(format);
    }

    // Interlaced PNG / progressive JPEG fallback: bounded by DecodeLimits.
    let image = decode_limited(input, limits)?;
    crate::meta::save_dynamic_with_meta(&image, output, format, &policy, &source)
        .map_err(DecodeError::Stream)?;
    Ok(format)
}

/// Reads the source metadata a policy wants to keep, failing loudly when the
/// policy asks for a segment the source does not carry.
fn read_source_for_policy(
    input: &Path,
    policy: MetaPolicy,
) -> Result<SourceMetadata, Box<dyn Error>> {
    if !policy.needs_source() {
        return Ok(SourceMetadata::default());
    }
    let source_format = ImageFormat::from_path(input).unwrap_or(ImageFormat::Png);
    let source = SourceMetadata::read(input, source_format)
        .map_err(|e| DecodeError::Stream(format!("metadata read failed: {e}")))?;
    source.require(policy, input)?;
    Ok(source)
}

/// [`convert_image_with_policy`] under an explicit memory profile (batch path).
pub fn convert_image_with_policy_profile(
    input: &Path,
    output: &Path,
    profile: Profile,
    policy: MetaPolicy,
) -> Result<ImageFormat, Box<dyn Error>> {
    convert_image_with_policy(
        input,
        output,
        DecodeLimits::for_profile(profile),
        &QuotaManager::new(profile),
        policy,
    )
    .map_err(|e| ProfileError::wrap(profile, e))
}

fn write_streaming_png(
    stream: &mut RowStream,
    output: &Path,
    quota: &QuotaManager,
    policy: &MetaPolicy,
    source: &SourceMetadata,
) -> Result<(), Box<dyn Error>> {
    let width = stream.width();
    let height = stream.height();
    let out_file = File::create(output)?;
    let mut encoder = png::Encoder::new(BufWriter::new(out_file), width, height);
    let has_alpha = stream.has_alpha();
    if has_alpha {
        encoder.set_color(png::ColorType::Rgba);
    } else {
        encoder.set_color(png::ColorType::Rgb);
    }
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|e| DecodeError::Stream(e.to_string()))?;
    write_png_meta_chunks(&mut writer, policy, source)?;

    // Account StreamWriter's three row buffers and our RGB row scratch.
    let extra = width as usize * 4 * 4;
    let _extra_res = quota
        .reserve(Category::DecodeBuffers, extra)
        .map_err(|e| DecodeError::from_quota(quota, e))?;
    let mut rgb_row = vec![0_u8; width as usize * 3];

    let mut sw = writer
        .stream_writer()
        .map_err(|e| DecodeError::Stream(e.to_string()))?;
    while let Some(band) = stream.next_band()? {
        if has_alpha {
            sw.write_all(band)
                .map_err(|e| DecodeError::Stream(e.to_string()))?;
        } else {
            for row in band.chunks_exact(width as usize * 4) {
                for (dst, px) in rgb_row
                    .as_chunks_mut::<3>()
                    .0
                    .iter_mut()
                    .zip(row.as_chunks::<4>().0.iter())
                {
                    dst[0] = px[0];
                    dst[1] = px[1];
                    dst[2] = px[2];
                }
                sw.write_all(&rgb_row)
                    .map_err(|e| DecodeError::Stream(e.to_string()))?;
            }
        }
    }
    sw.finish()
        .map_err(|e| DecodeError::Stream(e.to_string()))?;
    writer
        .finish()
        .map_err(|e| DecodeError::Stream(e.to_string()))?;
    Ok(())
}

fn write_streaming_jpeg(
    stream: &mut RowStream,
    output: &Path,
    quota: &QuotaManager,
    policy: &MetaPolicy,
    source: &SourceMetadata,
) -> Result<(), Box<dyn Error>> {
    let width = stream.width();
    let height = stream.height();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = std::env::temp_dir().join(format!(
        "peekaboo-convert-{}-{stamp}.rgb",
        std::process::id()
    ));

    // Extra reservation for the RGB row buffer plus a bounded working set of mmap pages read
    // sequentially by the JPEG encoder. Clean mapped pages are reclaimable by the OS.
    let extra = width as usize * 3 + 4 * 1024 * 1024;
    let _extra_res = quota
        .reserve(Category::DecodeBuffers, extra)
        .map_err(|e| DecodeError::from_quota(quota, e))?;

    let mut tmp_file = File::create(&tmp_path)?;
    let guard = TempRgbFile {
        path: tmp_path.clone(),
    };
    {
        let mut writer = BufWriter::with_capacity(256 * 1024, &mut tmp_file);
        let mut rgb_row = vec![0_u8; width as usize * 3];
        while let Some(band) = stream.next_band()? {
            for row in band.chunks_exact(width as usize * 4) {
                for (dst, px) in rgb_row
                    .as_chunks_mut::<3>()
                    .0
                    .iter_mut()
                    .zip(row.as_chunks::<4>().0.iter())
                {
                    dst[0] = px[0];
                    dst[1] = px[1];
                    dst[2] = px[2];
                }
                writer.write_all(&rgb_row)?;
            }
        }
        writer.flush()?;
    }
    tmp_file.sync_data()?;
    drop(tmp_file);

    let map_file = File::open(&guard.path)?;
    let expected_len = width as usize * height as usize * 3;
    // SAFETY: read-only mapping of a freshly written temp file owned by this process; the
    // length is checked against the expected RGB size and never mutated while mapped.
    let mmap = unsafe { memmap2::MmapOptions::new().map(&map_file)? };
    if mmap.len() != expected_len {
        return Err(Box::new(DecodeError::Stream(
            "streamed RGB byte count did not match image dimensions".into(),
        )));
    }
    let out_file = File::create(output)?;
    {
        let img: ImageBuffer<image::Rgb<u8>, &[u8]> =
            ImageBuffer::from_raw(width, height, mmap.as_ref())
                .ok_or_else(|| DecodeError::Stream("failed to wrap mapped RGB rows".into()))?;
        let segments =
            crate::meta::jpeg_segments_for(policy, source).map_err(DecodeError::Stream)?;
        let mut encoder = image::codecs::jpeg::JpegEncoder::new(BufWriter::new(
            SegmentInserter::new(out_file, segments),
        ));
        // `encode_image` scans 8x8 blocks forward, inspecting each pixel exactly once.
        encoder.encode_image(&img)?;
    }
    drop(mmap);
    Ok(())
}

/// Writes the policy-requested iCCP / eXIf chunks after the PNG header, before
/// any IDAT, so the output keeps its colour profile when asked for.
fn write_png_meta_chunks(
    writer: &mut png::Writer<BufWriter<File>>,
    policy: &MetaPolicy,
    source: &SourceMetadata,
) -> Result<(), Box<dyn Error>> {
    if policy.keep_icc
        && let Some(icc) = &source.icc
    {
        let payload = crate::meta::png_iccp_payload(icc).map_err(DecodeError::Stream)?;
        writer
            .write_chunk(png::chunk::iCCP, &payload)
            .map_err(|e| DecodeError::Stream(e.to_string()))?;
    }
    if policy.keep_exif
        && let Some(exif) = &source.exif
    {
        writer
            .write_chunk(png::chunk::eXIf, exif)
            .map_err(|e| DecodeError::Stream(e.to_string()))?;
    }
    Ok(())
}

/// Rename `from` to `to`. Refuses to overwrite an existing destination or the source itself.
pub fn rename_image(from: &Path, to: &Path) -> Result<(), Box<dyn Error>> {
    if same_file(from, to)? {
        return Err(format!("refusing to overwrite the input file '{}'", from.display()).into());
    }
    if to.exists() {
        return Err(format!("destination already exists: '{}'", to.display()).into());
    }
    std::fs::rename(from, to)?;
    Ok(())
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
        let dir = std::env::temp_dir().join(format!("peekaboo-ops-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn convert_writes_requested_format_and_refuses_input_overwrite() {
        let dir = temp_dir("convert");
        let png = dir.join("a.png");
        image::RgbImage::from_fn(24, 16, |x, y| image::Rgb([x as u8, y as u8, 128]))
            .save(&png)
            .unwrap();
        let jpg = dir.join("a.jpg");

        let fmt = convert_image(&png, &jpg, DecodeLimits::default()).unwrap();
        assert_eq!(fmt, ImageFormat::Jpeg);
        assert!(jpg.exists());
        let decoded = decode_limited(&jpg, DecodeLimits::default()).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (24, 16));

        let before = std::fs::read(&png).unwrap();
        let err = convert_image(&png, &png, DecodeLimits::default()).unwrap_err();
        assert!(err.to_string().contains("refusing to overwrite"));
        assert_eq!(std::fs::read(&png).unwrap(), before);

        let gif = dir.join("a.gif");
        assert!(convert_image(&png, &gif, DecodeLimits::default()).is_err());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rename_moves_file_and_refuses_existing_destination() {
        let dir = temp_dir("rename");
        let a = dir.join("a.png");
        let b = dir.join("b.png");
        image::RgbImage::from_fn(8, 8, |_, _| image::Rgb([1, 2, 3]))
            .save(&a)
            .unwrap();
        rename_image(&a, &b).unwrap();
        assert!(!a.exists());
        assert!(b.exists());

        let c = dir.join("c.png");
        image::RgbImage::from_fn(8, 8, |_, _| image::Rgb([4, 5, 6]))
            .save(&c)
            .unwrap();
        assert!(rename_image(&c, &b).is_err());
        assert!(c.exists());
        assert!(rename_image(&b, &b).is_err());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn convert_writes_upright_pixels_and_does_not_copy_exif_orientation() {
        let dir = temp_dir("orientation");
        for value in 2..=8_u8 {
            let src = dir.join(format!("o{value}.jpg"));
            crate::test_support::write_oriented_jpeg(&src, 64, 48, value);
            let expected_dims = crate::test_support::oriented_dims(64, 48, value);

            for ext in ["png", "jpg"] {
                let out = dir.join(format!("o{value}_out.{ext}"));
                convert_image(&src, &out, DecodeLimits::default()).unwrap();
                let info = crate::inspect_limited(&out, DecodeLimits::default()).unwrap();
                assert_eq!(
                    (info.width, info.height),
                    expected_dims,
                    "orientation {value} -> {ext}"
                );
                assert_eq!(
                    crate::exif::read_exif(&out).unwrap().and_then(|d| {
                        d.entries
                            .iter()
                            .find(|e| e.tag == 0x0112)
                            .map(|e| e.value.clone())
                    }),
                    None,
                    "output {ext} must not carry an EXIF Orientation tag"
                );
                let decoded = decode_limited(&out, DecodeLimits::default()).unwrap();
                crate::test_support::assert_upright_quadrants(&decoded.to_rgb8(), value);
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
