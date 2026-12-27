//! Bounded, header-only EXIF reader for JPEG files.
//!
//! Reads only the JPEG APP1 segment carrying `Exif\0\0` + TIFF metadata; never
//! decodes pixel data. Uses the standard library only, so no new dependency
//! enters `peekaboo-core` (see INF-01 / INF-02). Every offset, count and length
//! is bounds-checked and capped so malformed files cannot cause large reads or
//! unbounded loops.

use std::error::Error;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use serde::Serialize;

pub use image::metadata::Orientation;

/// Upper bound for the APP1/TIFF payload we are willing to inspect.
const MAX_EXIF_BYTES: usize = 256 * 1024;
/// Upper bound on IFD entries per directory.
const MAX_IFD_ENTRIES: usize = 256;

/// One EXIF tag with a human-readable name and formatted value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExifEntry {
    pub tag: u16,
    pub name: String,
    pub value: String,
}

/// Metadata extracted from a JPEG's EXIF APP1 segment (empty when none is present).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct ExifData {
    pub entries: Vec<ExifEntry>,
}

struct Tiff<'a> {
    data: &'a [u8],
    little: bool,
}

impl<'a> Tiff<'a> {
    fn u16(&self, off: usize) -> Option<u16> {
        let b = self.data.get(off..off + 2)?;
        Some(if self.little {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        })
    }

    fn u32(&self, off: usize) -> Option<u32> {
        let b = self.data.get(off..off + 4)?;
        Some(if self.little {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        })
    }

    /// Reads one IFD, formats its entries, and returns pointers to sub-IFDs if present.
    fn read_ifd(
        &self,
        offset: usize,
        entries: &mut Vec<ExifEntry>,
    ) -> Option<(Option<usize>, Option<usize>)> {
        let count = self.u16(offset)? as usize;
        if count > MAX_IFD_ENTRIES {
            return None;
        }
        let mut exif_ifd = None;
        let mut gps_ifd = None;
        for i in 0..count {
            let entry = offset.checked_add(2 + i * 12)?;
            let tag = self.u16(entry)?;
            if tag == 0x8769 {
                exif_ifd = self.u32(entry + 8).map(|v| v as usize);
            } else if tag == 0x8825 {
                gps_ifd = self.u32(entry + 8).map(|v| v as usize);
            }
            if let Some(value) = self.format_value(entry, tag) {
                entries.push(ExifEntry {
                    tag,
                    name: tag_name(tag),
                    value,
                });
            }
        }
        Some((exif_ifd, gps_ifd))
    }

    fn raw_bytes(&self, entry: usize) -> Option<(u16, u32, Vec<u8>)> {
        let ty = self.u16(entry + 2)?;
        let count = self.u32(entry + 4)?;
        let unit = match ty {
            1 | 2 | 7 => 1,
            3 => 2,
            4 => 4,
            5 | 10 => 8,
            _ => return None,
        };
        let size = (count as usize).checked_mul(unit)?;
        if size > MAX_EXIF_BYTES {
            return None;
        }
        let start = if size <= 4 {
            entry + 8
        } else {
            self.u32(entry + 8)? as usize
        };
        Some((ty, count, self.data.get(start..start + size)?.to_vec()))
    }

    fn format_value(&self, entry: usize, tag: u16) -> Option<String> {
        let (ty, count, bytes) = self.raw_bytes(entry)?;
        if bytes.is_empty() {
            return None;
        }
        match ty {
            2 => {
                let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
                let text = String::from_utf8_lossy(&bytes[..end]).trim().to_string();
                (!text.is_empty()).then_some(text)
            }
            1 | 7 => Some(
                bytes
                    .iter()
                    .take(16)
                    .map(|b| b.to_string())
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            3 => {
                let vals: Vec<u16> = (0..count as usize)
                    .filter_map(|i| self.u16_at(&bytes, i * 2))
                    .collect();
                format_numbers(
                    tag,
                    &vals.iter().map(|v| v.to_string()).collect::<Vec<_>>(),
                    3,
                )
            }
            4 => {
                let vals: Vec<u32> = (0..count as usize)
                    .filter_map(|i| self.u32_at(&bytes, i * 4))
                    .collect();
                format_numbers(
                    tag,
                    &vals.iter().map(|v| v.to_string()).collect::<Vec<_>>(),
                    4,
                )
            }
            5 | 10 => {
                let mut vals = Vec::new();
                for i in 0..count as usize {
                    let Some((num, den)) = self.rational_at(&bytes, i * 8, ty == 10) else {
                        continue;
                    };
                    vals.push(format_rational(tag, num, den));
                }
                (!vals.is_empty()).then(|| vals.join(", "))
            }
            _ => None,
        }
    }

    fn u16_at(&self, bytes: &[u8], off: usize) -> Option<u16> {
        let b = bytes.get(off..off + 2)?;
        Some(if self.little {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        })
    }

    fn u32_at(&self, bytes: &[u8], off: usize) -> Option<u32> {
        let b = bytes.get(off..off + 4)?;
        Some(if self.little {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        })
    }

    fn rational_at(&self, bytes: &[u8], off: usize, signed: bool) -> Option<(i64, i64)> {
        let b = bytes.get(off..off + 8)?;
        if signed {
            let num = if self.little {
                i32::from_le_bytes([b[0], b[1], b[2], b[3]])
            } else {
                i32::from_be_bytes([b[0], b[1], b[2], b[3]])
            };
            let den = if self.little {
                i32::from_le_bytes([b[4], b[5], b[6], b[7]])
            } else {
                i32::from_be_bytes([b[4], b[5], b[6], b[7]])
            };
            Some((num as i64, den as i64))
        } else {
            let num = if self.little {
                u32::from_le_bytes([b[0], b[1], b[2], b[3]])
            } else {
                u32::from_be_bytes([b[0], b[1], b[2], b[3]])
            };
            let den = if self.little {
                u32::from_le_bytes([b[4], b[5], b[6], b[7]])
            } else {
                u32::from_be_bytes([b[4], b[5], b[6], b[7]])
            };
            Some((num as i64, den as i64))
        }
    }
}

fn format_rational(tag: u16, num: i64, den: i64) -> String {
    if den == 0 {
        return "0".to_string();
    }
    match tag {
        0x829A => {
            // Exposure time: prefer fraction notation (1/250 s).
            if num == 1 {
                format!("1/{den} s")
            } else {
                format!("{:.3} s", num as f64 / den as f64)
            }
        }
        0x829D => format!("f/{:.1}", num as f64 / den as f64),
        0x920A => format!("{:.1} mm", num as f64 / den as f64),
        _ if num % den == 0 => (num / den).to_string(),
        _ => format!("{num}/{den}"),
    }
}

fn format_numbers(tag: u16, vals: &[String], ty: u16) -> Option<String> {
    if vals.is_empty() {
        return None;
    }
    let joined = vals.join(", ");
    Some(match (tag, ty) {
        (0x8827, _) => joined,
        (0xA405, _) => format!("{joined} mm"),
        _ => joined,
    })
}

fn tag_name(tag: u16) -> String {
    let name = match tag {
        // IFD0
        0x010E => "ImageDescription",
        0x010F => "Make",
        0x0110 => "Model",
        0x0112 => "Orientation",
        0x0131 => "Software",
        0x0132 => "DateTime",
        0x013B => "Artist",
        0x8298 => "Copyright",
        // Exif IFD
        0x829A => "ExposureTime",
        0x829D => "FNumber",
        0x8827 => "ISOSpeedRatings",
        0x9003 => "DateTimeOriginal",
        0x9004 => "DateTimeDigitized",
        0x9204 => "ExposureBiasValue",
        0x9209 => "Flash",
        0x920A => "FocalLength",
        0xA002 => "PixelXDimension",
        0xA003 => "PixelYDimension",
        0xA405 => "FocalLengthIn35mmFilm",
        0xA434 => "LensModel",
        // GPS IFD
        0x0001 => "GPSLatitudeRef",
        0x0002 => "GPSLatitude",
        0x0003 => "GPSLongitudeRef",
        0x0004 => "GPSLongitude",
        0x0005 => "GPSAltitudeRef",
        0x0006 => "GPSAltitude",
        _ => return format!("Tag 0x{tag:04x}"),
    };
    name.to_string()
}

fn parse_tiff(tiff: &[u8]) -> Option<ExifData> {
    if tiff.len() < 8 {
        return None;
    }
    let little = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let tiff = Tiff { data: tiff, little };
    if tiff.u16(2)? != 42 {
        return None;
    }
    let mut entries = Vec::new();
    let (exif_ifd, gps_ifd) = tiff.read_ifd(tiff.u32(4)? as usize, &mut entries)?;
    if let Some(off) = exif_ifd {
        tiff.read_ifd(off, &mut entries)?;
    }
    if let Some(off) = gps_ifd {
        tiff.read_ifd(off, &mut entries)?;
    }
    entries.sort_by_key(|e| e.tag);
    Some(ExifData { entries })
}

impl ExifData {
    /// EXIF capture time in Unix nanoseconds (`DateTimeOriginal` → `DateTimeDigitized`
    /// → `DateTime`), or `None` when absent or unparseable. Pure stdlib, no timezone
    /// dependence: EXIF date strings are wall-clock local time without a zone.
    pub fn captured_ns(&self) -> Option<u64> {
        for tag in [0x9003, 0x9004, 0x0132] {
            if let Some(value) = self
                .entries
                .iter()
                .find(|entry| entry.tag == tag)
                .and_then(|entry| parse_exif_datetime(&entry.value))
            {
                return Some(value);
            }
        }
        None
    }

    /// Raw EXIF Orientation value (1..=8), `None` when absent or invalid.
    pub(crate) fn orientation_value(&self) -> Option<u16> {
        self.entries
            .iter()
            .find(|entry| entry.tag == 0x0112)
            .and_then(|entry| entry.value.trim().parse::<u16>().ok())
            .filter(|value| (1..=8).contains(value))
    }

    /// The EXIF Orientation value as a pixel transform, defaulting to `1` when absent or invalid.
    pub fn orientation(&self) -> Orientation {
        self.orientation_value()
            .and_then(|value| u8::try_from(value).ok())
            .and_then(Orientation::from_exif)
            .unwrap_or(Orientation::NoTransforms)
    }

    /// The raw EXIF Orientation tag value (1–8) for JSON reporting (VIEW-05),
    /// defaulting to `1` when absent or invalid.
    pub fn orientation_or_default(&self) -> u32 {
        self.entries
            .iter()
            .find(|entry| entry.tag == 0x0112)
            .and_then(|entry| entry.value.trim().parse::<u32>().ok())
            .filter(|value| (1..=8).contains(value))
            .unwrap_or(1)
    }
}

/// Parses `YYYY:MM:DD HH:MM:SS` into Unix nanoseconds (UTC interpretation, no timezone crate).
pub(crate) fn parse_exif_datetime(value: &str) -> Option<u64> {
    let bytes = value.as_bytes();
    if bytes.len() < 19
        || bytes.get(4) != Some(&b':')
        || bytes.get(7) != Some(&b':')
        || bytes.get(10) != Some(&b' ')
        || bytes.get(13) != Some(&b':')
        || bytes.get(16) != Some(&b':')
    {
        return None;
    }
    let num = |range: std::ops::Range<usize>| -> Option<i64> {
        std::str::from_utf8(&bytes[range]).ok()?.parse::<i64>().ok()
    };
    let year = num(0..4)?;
    let month = num(5..7)?;
    let day = num(8..10)?;
    let hour = num(11..13)?;
    let minute = num(14..16)?;
    let second = num(17..19)?;
    if !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    // Howard Hinnant's civil-from-days algorithm (proleptic Gregorian).
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = month + if month <= 2 { 9 } else { -3 };
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days * 86400 + hour * 3600 + minute * 60 + second;
    u64::try_from(secs)
        .ok()
        .map(|s| s.saturating_mul(1_000_000_000))
}

/// Returns the display dimensions after applying EXIF orientation. Orientations 5-8 swap axes.
pub fn display_dimensions(width: u32, height: u32, orientation: Orientation) -> (u32, u32) {
    match orientation {
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Rotate90FlipH
        | Orientation::Rotate270FlipH => (height, width),
        _ => (width, height),
    }
}

/// Reads only the EXIF Orientation transform from a JPEG header. Non-JPEGs, missing EXIF and
/// malformed tags all default to `NoTransforms` so decoding can still proceed normally.
pub fn read_orientation(path: &Path) -> Orientation {
    read_exif(path)
        .ok()
        .flatten()
        .map(|data| data.orientation())
        .unwrap_or(Orientation::NoTransforms)
}

/// Reads EXIF metadata from a JPEG without decoding pixels. Returns `Ok(None)`
/// for non-JPEG files or images without an EXIF APP1 segment.
pub fn read_exif(path: &Path) -> Result<Option<ExifData>, Box<dyn Error>> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut soi = [0u8; 2];
    reader.read_exact(&mut soi)?;
    if soi != [0xFF, 0xD8] {
        return Ok(None);
    }
    loop {
        // Skip padding 0xFF bytes before a marker.
        let mut marker = 0u8;
        loop {
            reader.read_exact(std::slice::from_mut(&mut marker))?;
            if marker != 0xFF {
                break;
            }
        }
        match marker {
            0x01 | 0xD0..=0xD7 | 0xD8 => continue,
            0xD9 | 0xDA => return Ok(None), // end of image / start of scan
            _ => {}
        }
        let mut len_bytes = [0u8; 2];
        reader.read_exact(&mut len_bytes)?;
        let len = u16::from_be_bytes(len_bytes) as usize;
        if len < 2 {
            return Ok(None);
        }
        if marker == 0xE1 && len - 2 <= MAX_EXIF_BYTES {
            let mut payload = vec![0u8; len - 2];
            reader.read_exact(&mut payload)?;
            if payload.starts_with(b"Exif\0\0") {
                return Ok(parse_tiff(&payload[6..]));
            }
        } else {
            reader.seek(SeekFrom::Current((len - 2) as i64))?;
        }
    }
}

/// Parses EXIF from an in-memory bounded header read of a JPEG (used by the layered scan's
/// L1 header pass so the file is opened once). Same parsing as [`read_exif`]; returns `None`
/// for non-JPEG bytes, files without an EXIF APP1 segment, malformed EXIF, or when the
/// buffer ends before the EXIF segment. Callers that capped the header read can fall back
/// to [`read_exif`] when the buffer was truncated.
pub fn read_exif_from_header(bytes: &[u8]) -> Option<ExifData> {
    if bytes.len() < 2 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut pos = 2usize;
    loop {
        // Skip padding 0xFF bytes before a marker.
        let marker = loop {
            let &byte = bytes.get(pos)?;
            pos += 1;
            if byte != 0xFF {
                break byte;
            }
        };
        match marker {
            0x01 | 0xD0..=0xD7 | 0xD8 => continue,
            0xD9 | 0xDA => return None, // end of image / start of scan
            _ => {}
        }
        let hi = *bytes.get(pos)?;
        let lo = *bytes.get(pos + 1)?;
        pos += 2;
        let len = u16::from_be_bytes([hi, lo]) as usize;
        if len < 2 {
            return None;
        }
        let payload_len = len - 2;
        if marker == 0xE1 && payload_len <= MAX_EXIF_BYTES {
            let end = pos.checked_add(payload_len)?;
            let payload = bytes.get(pos..end)?;
            if let Some(tiff) = payload.strip_prefix(b"Exif\0\0") {
                return parse_tiff(tiff);
            }
        }
        pos = pos.checked_add(payload_len)?;
        if pos > bytes.len() {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Builds a minimal JPEG with an EXIF APP1 containing IFD0 + ExifIFD.
    fn jpeg_with_exif(little: bool) -> Vec<u8> {
        let w16 = |v: u16| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let w32 = |v: u32| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        // TIFF: header(8) + IFD0 (2 entries + count = 28) + ExifIFD (3 entries + count = 40) + data
        let mut tiff = Vec::new();
        tiff.extend_from_slice(if little { b"II" } else { b"MM" });
        tiff.extend_from_slice(&w16(42));
        tiff.extend_from_slice(&w32(8)); // IFD0 offset
        // IFD0: 2 entries (Make ASCII, ExifIFD pointer)
        tiff.extend_from_slice(&w16(2));
        tiff.extend_from_slice(&w16(0x010F));
        tiff.extend_from_slice(&w16(2)); // ASCII
        tiff.extend_from_slice(&w32(6)); // count
        tiff.extend_from_slice(&w32(8 + 2 + 2 * 12 + 4)); // data offset
        tiff.extend_from_slice(&w16(0x8769));
        tiff.extend_from_slice(&w16(4)); // LONG
        tiff.extend_from_slice(&w32(1));
        tiff.extend_from_slice(&w32(8 + 2 + 2 * 12 + 4 + 6)); // ExifIFD offset
        tiff.extend_from_slice(&w32(0)); // next IFD
        tiff.extend_from_slice(b"TestC\0"); // "TestC" (6 bytes incl NUL)
        // ExifIFD: 3 entries (ExposureTime 1/250, FNumber 28/10, ISO 400)
        let exif_off = 8 + 2 + 2 * 12 + 4 + 6;
        let data_off = exif_off + 2 + 3 * 12 + 4;
        tiff.extend_from_slice(&w16(3));
        // ExposureTime
        tiff.extend_from_slice(&w16(0x829A));
        tiff.extend_from_slice(&w16(5)); // RATIONAL
        tiff.extend_from_slice(&w32(1));
        tiff.extend_from_slice(&w32(data_off as u32));
        // FNumber
        tiff.extend_from_slice(&w16(0x829D));
        tiff.extend_from_slice(&w16(5));
        tiff.extend_from_slice(&w32(1));
        tiff.extend_from_slice(&w32((data_off + 8) as u32));
        // ISO
        tiff.extend_from_slice(&w16(0x8827));
        tiff.extend_from_slice(&w16(3)); // SHORT
        tiff.extend_from_slice(&w32(1));
        // Inline values are left-aligned in the 4-byte value/offset field.
        tiff.extend_from_slice(&w16(400));
        tiff.extend_from_slice(&[0, 0]);
        tiff.extend_from_slice(&w32(0)); // next IFD
        tiff.extend_from_slice(&w32(1));
        tiff.extend_from_slice(&w32(250));
        tiff.extend_from_slice(&w32(28));
        tiff.extend_from_slice(&w32(10));

        let mut payload = b"Exif\0\0".to_vec();
        payload.extend_from_slice(&tiff);
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        jpeg.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        jpeg.extend_from_slice(&payload);
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        jpeg
    }

    #[test]
    fn reads_exif_from_little_and_big_endian_jpeg() {
        let dir = std::env::temp_dir().join(format!("peekaboo-exif-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, little) in [("le.jpg", true), ("be.jpg", false)] {
            let path = dir.join(name);
            std::fs::write(&path, jpeg_with_exif(little)).unwrap();
            let data = read_exif(&path).unwrap().unwrap();
            let get = |tag| {
                data.entries
                    .iter()
                    .find(|e| e.tag == tag)
                    .map(|e| e.value.as_str())
            };
            assert_eq!(get(0x010F), Some("TestC"));
            assert_eq!(get(0x829A), Some("1/250 s"));
            assert_eq!(get(0x829D), Some("f/2.8"));
            assert_eq!(get(0x8827), Some("400"));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn returns_none_for_png_and_jpeg_without_exif() {
        let dir = std::env::temp_dir().join(format!("peekaboo-exif-none-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("a.png");
        image::RgbImage::from_pixel(4, 4, image::Rgb([1, 2, 3]))
            .save(&png)
            .unwrap();
        assert!(read_exif(&png).unwrap().is_none());
        let jpeg = dir.join("plain.jpg");
        let mut f = std::fs::File::create(&jpeg).unwrap();
        f.write_all(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, 0xFF, 0xD9])
            .unwrap();
        assert!(read_exif(&jpeg).unwrap().is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn header_parser_matches_the_streaming_reader() {
        let dir = std::env::temp_dir().join(format!("peekaboo-exif-bytes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, little) in [("le.jpg", true), ("be.jpg", false)] {
            let bytes = jpeg_with_exif(little);
            let path = dir.join(name);
            std::fs::write(&path, &bytes).unwrap();
            assert_eq!(
                read_exif_from_header(&bytes),
                read_exif(&path).unwrap(),
                "header parser must match read_exif"
            );
            let cut = bytes.len() - 3;
            assert!(
                read_exif_from_header(&bytes[..cut]).is_none(),
                "a truncated header reports None so the caller can fall back"
            );
        }
        assert!(read_exif_from_header(b"\x89PNG\r\n\x1a\n").is_none());
        assert!(read_exif_from_header(&[]).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn captured_ns_uses_date_time_original_then_falls_back_and_rejects_garbage() {
        let data = ExifData {
            entries: vec![
                ExifEntry {
                    tag: 0x9003,
                    name: "DateTimeOriginal".into(),
                    value: "2024:01:02 03:04:05".into(),
                },
                ExifEntry {
                    tag: 0x0132,
                    name: "DateTime".into(),
                    value: "2020:01:01 00:00:00".into(),
                },
            ],
        };
        assert_eq!(
            data.captured_ns(),
            parse_exif_datetime("2024:01:02 03:04:05")
        );
        assert_eq!(data.captured_ns().unwrap() / 1_000_000_000, 1_704_164_645);
        let bad = ExifData {
            entries: vec![ExifEntry {
                tag: 0x9003,
                name: "DateTimeOriginal".into(),
                value: "not a date".into(),
            }],
        };
        assert_eq!(bad.captured_ns(), None);
        assert_eq!(parse_exif_datetime("1969:12:31 23:59:59"), None);
        assert_eq!(parse_exif_datetime("2024:13:01 00:00:00"), None);
    }

    #[test]
    fn malformed_offsets_and_lengths_do_not_panic() {
        assert!(parse_tiff(&[]).is_none());
        assert!(parse_tiff(b"XX\x2a\x00\x08\x00\x00\x00").is_none());
        assert!(parse_tiff(&[b'I', b'I', 42, 0, 255, 255, 255, 255]).is_none());
    }
}
