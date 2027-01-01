//! Explicit metadata handling on write paths (AGENT-07).
//!
//! Re-encoding a file through Peekaboo's streaming write paths never copies the
//! source's metadata by default: EXIF (including GPS), XMP and IPTC blocks are
//! dropped, so converting or resizing is a safe way to remove identifying
//! segments. [`MetaPolicy`] makes that behaviour explicit and lets callers opt
//! in to preserving the ICC colour profile and/or the EXIF block; preservation
//! that cannot be satisfied (no such segment in the source, or an oversized
//! one) fails with a structured error instead of silently changing the output.
//!
//! Only small metadata segments are ever read back, each capped at
//! [`MAX_META_SEGMENT_BYTES`]; pixels always stream through the existing
//! bounded paths and are never re-decoded for metadata purposes.

use std::io::Read;
use std::io::Write;
use std::path::Path;

use image::ImageFormat;

/// Hard cap for one extracted metadata segment (an ICC profile or EXIF block).
pub const MAX_META_SEGMENT_BYTES: usize = 8 * 1024 * 1024;

/// Which metadata blocks the output keeps. The default (`stripped`) drops EXIF
/// (including GPS), XMP, IPTC and ICC, so nothing identifying survives a
/// convert or resize.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MetaPolicy {
    /// Preserve the source ICC colour profile (PNG iCCP / JPEG APP2).
    pub keep_icc: bool,
    /// Preserve the source EXIF block (PNG eXIf / JPEG APP1), GPS included.
    pub keep_exif: bool,
}

impl MetaPolicy {
    /// Builds the policy from batch-plan options: `strip_metadata: false`
    /// keeps EXIF, `keep_icc: true` preserves the colour profile. Unspecified
    /// options default to stripping (the historical behaviour of every write
    /// path, now explicit).
    pub fn from_options(strip_metadata: Option<bool>, keep_icc: Option<bool>) -> Self {
        Self {
            keep_icc: keep_icc.unwrap_or(false),
            keep_exif: !strip_metadata.unwrap_or(true),
        }
    }

    /// True when any metadata segment must be read back from the source.
    pub fn needs_source(&self) -> bool {
        self.keep_icc || self.keep_exif
    }

    /// Stable label for receipts: what happened to the metadata.
    pub fn label(&self) -> String {
        match (self.keep_exif, self.keep_icc) {
            (false, false) => "stripped".to_string(),
            (false, true) => "stripped+icc".to_string(),
            (true, false) => "kept".to_string(),
            (true, true) => "kept+icc".to_string(),
        }
    }
}

/// Metadata segments extracted from a source file (never copied blindly).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceMetadata {
    /// Raw ICC profile bytes (uncompressed), when the source carries one.
    pub icc: Option<Vec<u8>>,
    /// Raw EXIF payload: the TIFF blob after `Exif\0\0` (JPEG APP1) or the
    /// PNG eXIf chunk payload.
    pub exif: Option<Vec<u8>>,
}

impl SourceMetadata {
    /// Reads the metadata segments Peekaboo can preserve from `path`.
    ///
    /// Only PNG and baseline JPEG carry segments this module understands; other
    /// formats yield an empty result (which then makes an unsatisfiable
    /// `MetaPolicy` fail loudly instead of silently dropping the profile).
    pub fn read(path: &Path, format: ImageFormat) -> Result<Self, String> {
        match format {
            ImageFormat::Png => read_png_metadata(path),
            ImageFormat::Jpeg => read_jpeg_metadata(path),
            _ => Ok(Self::default()),
        }
    }

    /// Validates the policy against the extracted segments, naming what is
    /// missing. Call before any pixel work so failures happen before a
    /// partial output exists.
    pub fn require(&self, policy: MetaPolicy, input: &Path) -> Result<(), String> {
        let input = input.display();
        if policy.keep_icc && self.icc.is_none() {
            return Err(format!(
                "no ICC profile found in '{input}' (keep_icc requires a source that carries one)"
            ));
        }
        if policy.keep_exif && self.exif.is_none() {
            return Err(format!(
                "no EXIF block found in '{input}' (keep_exif requires a source that carries one)"
            ));
        }
        Ok(())
    }
}

fn capped(segment: &[u8], kind: &str) -> Result<(), String> {
    if segment.len() > MAX_META_SEGMENT_BYTES {
        return Err(format!(
            "{kind} segment in the source exceeds the {} MiB metadata cap",
            MAX_META_SEGMENT_BYTES / (1024 * 1024)
        ));
    }
    Ok(())
}

/// Reads PNG iCCP (inflated) and eXIf payloads by streaming chunks.
fn read_png_metadata(path: &Path) -> Result<SourceMetadata, String> {
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut sig = [0_u8; 8];
    std::io::Read::read_exact(&mut file, &mut sig).map_err(|e| e.to_string())?;
    if sig != *b"\x89PNG\r\n\x1a\n" {
        return Err("not a PNG file".into());
    }
    let mut out = SourceMetadata::default();
    let mut header = [0_u8; 8];
    loop {
        use std::io::Read as _;
        if std::io::Read::read(&mut file, &mut header).map_err(|e| e.to_string())? != 8 {
            // Truncated tail: stop with what we have; the pixel decode path
            // will report a proper error if the file is damaged.
            break;
        }
        let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let kind = [header[4], header[5], header[6], header[7]];
        if length > MAX_META_SEGMENT_BYTES * 2 {
            // Oversized chunk we would never keep: skip instead of buffering.
            std::io::Seek::seek(&mut file, std::io::SeekFrom::Current((length + 4) as i64))
                .map_err(|e| e.to_string())?;
            continue;
        }
        let mut data = vec![0_u8; length];
        std::io::Read::read_exact(&mut file, &mut data).map_err(|e| e.to_string())?;
        let mut crc = [0_u8; 4];
        std::io::Read::read_exact(&mut file, &mut crc).map_err(|e| e.to_string())?;
        match &kind {
            b"iCCP" if out.icc.is_none() => {
                // profile name \0 compression method(0) + zlib stream.
                let nul = data
                    .iter()
                    .position(|&b| b == 0)
                    .ok_or("malformed iCCP chunk (no name terminator)")?;
                if data.get(nul + 1) == Some(&0) {
                    let mut decoder = flate2::read::ZlibDecoder::new(&data[nul + 2..]);
                    let mut profile = Vec::new();
                    decoder
                        .read_to_end(&mut profile)
                        .map_err(|e| format!("malformed iCCP chunk: {e}"))?;
                    capped(&profile, "ICC")?;
                    out.icc = Some(profile);
                }
            }
            b"eXIf" if out.exif.is_none() => {
                capped(&data, "EXIF")?;
                out.exif = Some(data);
            }
            b"IEND" => break,
            _ => {}
        }
        if &kind == b"IEND" {
            break;
        }
    }
    Ok(out)
}

/// Reads JPEG APP2 `ICC_PROFILE` (reassembled) and APP1 `Exif\0\0` payloads.
fn read_jpeg_metadata(path: &Path) -> Result<SourceMetadata, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut buffer = Vec::new();
    // JPEG metadata segments live in the first few KiB of the file; cap the
    // scan at 16 MiB so a pathological file cannot balloon memory.
    file.take(16 * 1024 * 1024)
        .read_to_end(&mut buffer)
        .map_err(|e| e.to_string())?;
    let mut cursor: usize = if buffer.get(0..2) == Some(&[0xFF, 0xD8]) {
        2
    } else {
        return Err("not a JPEG file".into());
    };
    let mut out = SourceMetadata::default();
    let mut icc_parts: Vec<Vec<u8>> = Vec::new();
    let mut icc_total = 0_usize;
    while cursor + 4 <= buffer.len() {
        if buffer[cursor] != 0xFF {
            return Err("malformed JPEG segment stream".into());
        }
        let marker = buffer[cursor + 1];
        cursor += 2;
        // Standalone markers (no length payload).
        if matches!(marker, 0xD8..=0xD9 | 0x01 | 0xD0..=0xD7) {
            if marker == 0xD9 {
                break;
            }
            continue;
        }
        if cursor + 2 > buffer.len() {
            break;
        }
        let length = u16::from_be_bytes([buffer[cursor], buffer[cursor + 1]]) as usize;
        if length < 2 || cursor + length > buffer.len() {
            break;
        }
        let payload = &buffer[cursor + 2..cursor + length];
        match marker {
            0xE2 if out.icc.is_none()
                && payload.len() > 14
                && payload.starts_with(b"ICC_PROFILE\0") =>
            {
                let seq = payload[12] as usize;
                let total = payload[13] as usize;
                if total == 0 || seq == 0 || seq > total {
                    return Err("malformed ICC_PROFILE APP2 segment".into());
                }
                if icc_parts.len() < seq {
                    icc_parts.resize(seq, Vec::new());
                }
                icc_parts[seq - 1] = payload[14..].to_vec();
                icc_total = icc_total.max(total);
                if icc_parts.len() == total && icc_parts.iter().all(|p| !p.is_empty()) {
                    let profile = icc_parts.concat();
                    capped(&profile, "ICC")?;
                    out.icc = Some(profile);
                }
            }
            0xE1 if out.exif.is_none() && payload.len() > 6 && payload.starts_with(b"Exif\0\0") => {
                let blob = payload[6..].to_vec();
                capped(&blob, "EXIF")?;
                out.exif = Some(blob);
            }
            0xDA => break,
            _ => {}
        }
        cursor += length;
    }
    Ok(out)
}

/// Builds the PNG iCCP chunk payload: profile name \0 compression method \0
/// followed by the zlib-deflated profile.
pub fn png_iccp_payload(icc: &[u8]) -> Result<Vec<u8>, String> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(icc).map_err(|e| e.to_string())?;
    let compressed = encoder.finish().map_err(|e| e.to_string())?;
    let mut payload = Vec::with_capacity(compressed.len() + 9);
    payload.extend_from_slice(b"peekaboo\0");
    payload.push(0); // compression method: deflate
    payload.extend_from_slice(&compressed);
    Ok(payload)
}

/// Splits an ICC profile into JPEG APP2 `ICC_PROFILE` segments (each marker's
/// payload ≤ 65533 bytes, sequential numbering as the ICC spec requires).
pub fn jpeg_icc_app2_segments(icc: &[u8]) -> Vec<Vec<u8>> {
    const ICC_HEADER: usize = 14; // "ICC_PROFILE\0" + seq + count
    // A JPEG segment's payload (after the 2-byte length field) caps at 65533-2.
    const PER_SEGMENT: usize = 65531 - ICC_HEADER;
    let total = icc.len().div_ceil(PER_SEGMENT).max(1);
    let mut segments = Vec::with_capacity(total);
    for (index, chunk) in icc.chunks(PER_SEGMENT).enumerate() {
        let mut segment = Vec::with_capacity(ICC_HEADER + chunk.len());
        segment.extend_from_slice(b"ICC_PROFILE\0");
        segment.push((index + 1) as u8);
        segment.push(total as u8);
        segment.extend_from_slice(chunk);
        segments.push(segment);
    }
    if segments.is_empty() {
        let mut segment = Vec::with_capacity(ICC_HEADER);
        segment.extend_from_slice(b"ICC_PROFILE\0");
        segment.push(1);
        segment.push(1);
        segments.push(segment);
    }
    segments
}

/// Builds the JPEG APP1 EXIF payload (`Exif\0\0` + TIFF blob) when it fits in
/// one segment; oversized blocks fail loudly instead of being truncated.
pub fn jpeg_exif_app1(exif: &[u8]) -> Result<Vec<u8>, String> {
    const EXIF_HEADER: usize = 6;
    if exif.len() + EXIF_HEADER > 65531 {
        return Err(format!(
            "EXIF block is {} bytes and exceeds a single JPEG APP1 segment; not preserved",
            exif.len()
        ));
    }
    let mut payload = Vec::with_capacity(EXIF_HEADER + exif.len());
    payload.extend_from_slice(b"Exif\0\0");
    payload.extend_from_slice(exif);
    Ok(payload)
}

/// Builds one complete JPEG APP segment: `FF <marker> <len+2 BE> <payload>`.
pub fn jpeg_app_segment(marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut full = Vec::with_capacity(payload.len() + 4);
    full.push(0xFF);
    full.push(marker);
    full.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    full.extend_from_slice(payload);
    full
}

/// Writer that inserts complete JPEG segments right after the SOI marker,
/// then passes everything through unchanged. The JPEG encoder always writes
/// SOI first; anything else before the marker is a bug we refuse.
pub struct SegmentInserter<W: Write> {
    inner: W,
    segments: Vec<Vec<u8>>,
    state: InserterState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InserterState {
    WaitingForSoi,
    Inserted,
}

impl<W: Write> SegmentInserter<W> {
    /// Creates an inserter that emits `segments` (complete encoded segments,
    /// as built by [`jpeg_app_segment`]) after the SOI marker.
    pub fn new(inner: W, segments: Vec<Vec<u8>>) -> Self {
        Self {
            inner,
            segments,
            state: InserterState::WaitingForSoi,
        }
    }
}

impl<W: Write> Write for SegmentInserter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self.state {
            InserterState::Inserted => self.inner.write(buf),
            InserterState::WaitingForSoi => {
                if buf.len() < 2 {
                    return Err(std::io::Error::other(
                        "JPEG encoder emitted SOI in pieces; metadata insertion aborted",
                    ));
                }
                if buf[0] != 0xFF || buf[1] != 0xD8 {
                    return Err(std::io::Error::other(
                        "JPEG stream did not start with a SOI marker",
                    ));
                }
                self.inner.write_all(&buf[..2])?;
                for segment in &self.segments {
                    self.inner.write_all(segment)?;
                }
                self.state = InserterState::Inserted;
                self.inner.write_all(&buf[2..])?;
                Ok(buf.len())
            }
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Builds the complete JPEG segments a policy wants, in APP1 (EXIF) then
/// APP2 (ICC) order.
pub fn jpeg_segments_for(
    policy: &MetaPolicy,
    source: &SourceMetadata,
) -> Result<Vec<Vec<u8>>, String> {
    let mut segments = Vec::new();
    if policy.keep_exif
        && let Some(exif) = &source.exif
    {
        let payload = jpeg_exif_app1(exif)?;
        segments.push(jpeg_app_segment(0xE1, &payload));
    }
    if policy.keep_icc
        && let Some(icc) = &source.icc
    {
        for segment in jpeg_icc_app2_segments(icc) {
            segments.push(jpeg_app_segment(0xE2, &segment));
        }
    }
    Ok(segments)
}

/// Saves a decoded image honouring a [`MetaPolicy`]: PNG output embeds iCCP /
/// eXIf chunks and JPEG output inserts APP1/APP2 segments after the SOI.
/// Other formats fall back to `save_with_format` (metadata dropped), because
/// only PNG and JPEG have segments Peekaboo can write.
pub fn save_dynamic_with_meta(
    image: &image::DynamicImage,
    output: &Path,
    format: ImageFormat,
    policy: &MetaPolicy,
    source: &SourceMetadata,
) -> Result<(), String> {
    match format {
        ImageFormat::Png => {
            let file = std::fs::File::create(output).map_err(|e| e.to_string())?;
            let mut encoder =
                png::Encoder::new(std::io::BufWriter::new(file), image.width(), image.height());
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
            if policy.keep_icc
                && let Some(icc) = &source.icc
            {
                let payload = png_iccp_payload(icc)?;
                writer
                    .write_chunk(png::chunk::iCCP, &payload)
                    .map_err(|e| e.to_string())?;
            }
            if policy.keep_exif
                && let Some(exif) = &source.exif
            {
                writer
                    .write_chunk(png::chunk::eXIf, exif)
                    .map_err(|e| e.to_string())?;
            }
            let rgba = image.to_rgba8();
            writer
                .write_image_data(rgba.as_raw())
                .map_err(|e| e.to_string())?;
            writer.finish().map_err(|e| e.to_string())?;
            Ok(())
        }
        ImageFormat::Jpeg => {
            let segments = jpeg_segments_for(policy, source)?;
            let file = std::fs::File::create(output).map_err(|e| e.to_string())?;
            let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(
                SegmentInserter::new(file, segments),
                90,
            );
            encoder
                .encode_image(&image::DynamicImage::ImageRgb8(image.to_rgb8()))
                .map_err(|e| e.to_string())
        }
        _ => image
            .save_with_format(output, format)
            .map_err(|e| e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_png(path: &Path, icc: Option<&[u8]>, exif: Option<&[u8]>, pixels: u32) {
        use image::{Rgb, RgbImage};
        let image = RgbImage::from_fn(pixels, pixels, |x, _| Rgb([x as u8, 34, 56]));
        let file = std::fs::File::create(path).unwrap();
        let mut encoder = png::Encoder::new(file, pixels, pixels);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        if let Some(icc) = icc {
            writer
                .write_chunk(png::chunk::iCCP, &png_iccp_payload(icc).unwrap())
                .unwrap();
        }
        if let Some(exif) = exif {
            writer.write_chunk(png::chunk::eXIf, exif).unwrap();
        }
        writer.write_image_data(image.as_raw()).unwrap();
        writer.finish().unwrap();
    }

    fn write_jpeg(path: &Path, icc: Option<&[u8]>, exif: Option<&[u8]>, pixels: u32) {
        let image = image::RgbImage::from_fn(pixels, pixels, |x, _| image::Rgb([x as u8, 34, 56]));
        let file = std::fs::File::create(path).unwrap();
        let mut segments = Vec::new();
        if let Some(icc) = icc {
            for segment in jpeg_icc_app2_segments(icc) {
                segments.push(jpeg_app_segment(0xE2, &segment));
            }
        }
        if let Some(exif) = exif {
            segments.push(jpeg_app_segment(0xE1, &jpeg_exif_app1(exif).unwrap()));
        }
        let file = SegmentInserter::new(file, segments);
        let mut encoder = image::codecs::jpeg::JpegEncoder::new(file);
        encoder.encode_image(&image).unwrap();
    }

    #[test]
    fn meta_policy_labels_cover_every_combination() {
        assert_eq!(MetaPolicy::default().label(), "stripped");
        assert_eq!(
            MetaPolicy {
                keep_icc: true,
                keep_exif: false
            }
            .label(),
            "stripped+icc"
        );
        assert_eq!(
            MetaPolicy {
                keep_icc: false,
                keep_exif: true
            }
            .label(),
            "kept"
        );
        assert_eq!(
            MetaPolicy {
                keep_icc: true,
                keep_exif: true
            }
            .label(),
            "kept+icc"
        );
        assert!(MetaPolicy::from_options(None, None).label() == "stripped");
        assert!(MetaPolicy::from_options(Some(false), None).keep_exif);
        assert!(MetaPolicy::from_options(Some(false), None).keep_exif);
        assert!(MetaPolicy::from_options(None, Some(true)).keep_icc);
    }

    #[test]
    fn png_metadata_round_trips_through_reader() {
        let dir = std::env::temp_dir().join(format!("peekaboo-meta-png-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let icc = vec![7_u8; 512];
        let exif = vec![9_u8; 128];
        let path = dir.join("full.png");
        write_png(&path, Some(&icc), Some(&exif), 16);
        let meta = SourceMetadata::read(&path, ImageFormat::Png).unwrap();
        assert_eq!(meta.icc.as_deref(), Some(icc.as_slice()));
        assert_eq!(meta.exif.as_deref(), Some(exif.as_slice()));
        meta.require(
            MetaPolicy {
                keep_icc: true,
                keep_exif: true,
            },
            &path,
        )
        .unwrap();

        let plain = dir.join("plain.png");
        write_png(&plain, None, None, 12);
        let meta = SourceMetadata::read(&plain, ImageFormat::Png).unwrap();
        assert_eq!(meta, SourceMetadata::default());
        assert!(
            meta.require(
                MetaPolicy {
                    keep_icc: true,
                    keep_exif: false
                },
                &plain
            )
            .is_err()
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn jpeg_metadata_round_trips_through_reader() {
        let dir = std::env::temp_dir().join(format!("peekaboo-meta-jpeg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let icc = vec![3_u8; 70_000]; // forces multi-segment APP2
        let exif = vec![5_u8; 64];
        let path = dir.join("full.jpg");
        write_jpeg(&path, Some(&icc), Some(&exif), 24);
        let meta = SourceMetadata::read(&path, ImageFormat::Jpeg).unwrap();
        assert_eq!(meta.icc.as_deref(), Some(icc.as_slice()));
        assert_eq!(meta.exif.as_deref(), Some(exif.as_slice()));

        let plain = dir.join("plain.jpg");
        write_jpeg(&plain, None, None, 16);
        let meta = SourceMetadata::read(&plain, ImageFormat::Jpeg).unwrap();
        assert_eq!(meta, SourceMetadata::default());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn oversized_exif_fails_loudly_and_small_segments_survive_splitting() {
        let long = vec![1_u8; 70_000];
        assert!(jpeg_exif_app1(&long).is_err());
        let segments = jpeg_icc_app2_segments(&long);
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0][12], 1);
        assert_eq!(segments[1][12], 2);
        assert_eq!(segments[0][13], 2);
        let reassembled: Vec<u8> = segments.iter().flat_map(|s| s[14..].to_vec()).collect();
        assert_eq!(reassembled, long);
    }

    #[test]
    fn batch_strip_metadata_and_keep_icc_are_explicit_and_recorded_in_receipts() {
        let dir = std::env::temp_dir().join(format!(
            "peekaboo-meta-batch-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        // Minimal TIFF block (II, version 42, IFD offset 8, zero entries, no next IFD).
        let exif: &[u8] = b"II*\0\x08\0\0\0\0\0\0\0\0\0";
        let icc: &[u8] = b"test-icc-profile-bytes-for-agent-07";
        let src = dir.join("src.png");
        write_png(&src, Some(icc), Some(exif), 16);
        let src_jpg = dir.join("src.jpg");
        write_jpeg(&src_jpg, Some(icc), Some(exif), 16);
        let plain = dir.join("plain.png");
        write_png(&plain, None, None, 16);

        let plan = crate::batch::Plan {
            operations: vec![
                serde_json::from_value(serde_json::json!({
                    "op": "convert", "path": src, "out": dir.join("c_default.png")
                }))
                .unwrap(),
                serde_json::from_value(serde_json::json!({
                    "op": "convert", "path": src, "out": dir.join("c_icc.png"), "keep_icc": true
                }))
                .unwrap(),
                serde_json::from_value(serde_json::json!({
                    "op": "convert", "path": src, "out": dir.join("c_exif.png"), "strip_metadata": false
                }))
                .unwrap(),
                serde_json::from_value(serde_json::json!({
                    "op": "convert", "path": src_jpg, "out": dir.join("c_jpeg_keep.jpg"),
                    "keep_icc": true, "strip_metadata": false
                }))
                .unwrap(),
                serde_json::from_value(serde_json::json!({
                    "op": "resize", "path": src, "out": dir.join("r_default.png"), "size": 8
                }))
                .unwrap(),
                serde_json::from_value(serde_json::json!({
                    "op": "resize", "path": src, "out": dir.join("r_icc.jpg"), "size": 8, "keep_icc": true
                }))
                .unwrap(),
                serde_json::from_value(serde_json::json!({
                    "op": "convert", "path": plain, "out": dir.join("fail.png"), "keep_icc": true
                }))
                .unwrap(),
            ],
        };

        let journal = dir.join("batch.journal");
        let report = crate::batch::run_batch_plan_journaled(
            &plan,
            None,
            &journal,
            crate::Profile::Default,
            crate::batch::BatchOptions::default(),
        )
        .unwrap();
        assert_eq!(report.results.len(), 7);
        assert!(report.results[0].metadata_stripped.unwrap());
        assert!(!report.results[2].metadata_stripped.unwrap());
        assert_eq!(report.results[6].status, "error");

        // Receipt on disk records metadata_stripped per operation.
        let receipt_path = dir.join("receipt.json");
        assert!(receipt_path.exists());
        let receipt: crate::batch::BatchReceipt =
            serde_json::from_str(&std::fs::read_to_string(&receipt_path).unwrap()).unwrap();
        assert_eq!(receipt.done.len(), 6);
        assert_eq!(receipt.failed.len(), 1);
        let expected = [true, true, false, false, true, true];
        for (entry, want) in receipt.done.iter().zip(expected) {
            assert_eq!(entry.metadata_stripped, Some(want));
        }

        // Default convert strips everything and keeps pixels + dimensions identical.
        let out_default = dir.join("c_default.png");
        let meta = SourceMetadata::read(&out_default, image::ImageFormat::Png).unwrap();
        assert!(meta.icc.is_none() && meta.exif.is_none());
        let decoded = image::open(&out_default).unwrap().to_rgb8();
        assert_eq!(decoded.dimensions(), (16, 16));
        assert_eq!(decoded.get_pixel(3, 0).0, [3, 34, 56]);

        // keep_icc embeds only ICC; strip_metadata=false embeds only EXIF.
        let out_icc =
            SourceMetadata::read(&dir.join("c_icc.png"), image::ImageFormat::Png).unwrap();
        assert_eq!(out_icc.icc.as_deref(), Some(icc));
        assert!(out_icc.exif.is_none());

        let out_exif =
            SourceMetadata::read(&dir.join("c_exif.png"), image::ImageFormat::Png).unwrap();
        assert_eq!(out_exif.exif.as_deref(), Some(exif));
        assert!(out_exif.icc.is_none());

        // JPEG output round-trips multi-segment APP2 ICC and APP1 EXIF.
        let out_jpeg =
            SourceMetadata::read(&dir.join("c_jpeg_keep.jpg"), image::ImageFormat::Jpeg).unwrap();
        assert_eq!(out_jpeg.icc.as_deref(), Some(icc));
        assert_eq!(out_jpeg.exif.as_deref(), Some(exif));

        // Resize honours dimensions and ICC policy.
        let resized = image::open(dir.join("r_default.png")).unwrap();
        assert_eq!(image::GenericImageView::dimensions(&resized), (8, 8));
        let r_meta =
            SourceMetadata::read(&dir.join("r_default.png"), image::ImageFormat::Png).unwrap();
        assert!(r_meta.icc.is_none() && r_meta.exif.is_none());
        let r_icc_meta =
            SourceMetadata::read(&dir.join("r_icc.jpg"), image::ImageFormat::Jpeg).unwrap();
        assert_eq!(r_icc_meta.icc.as_deref(), Some(icc));

        // Unsatisfiable keep_icc failed before an output file could appear.
        assert!(!dir.join("fail.png").exists());

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
