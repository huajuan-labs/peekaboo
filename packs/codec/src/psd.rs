//! Pure-Rust PSD / PSB merged-composite preview decoder (FMT-05).
//!
//! Reads the merged composite stored in the PSD/PSB Image Data section — skipping colour mode
//! data, image resources and layer/mask information — and returns an 8-bit PNG-ready raster.
//! This is a *preview* decoder: no layer, mask, adjustment, text, vector or channel editing is
//! attempted, and no OS-only shim is used. Everything is bounded by explicit pixel and byte
//! budgets before allocation, so crafted headers and decompression bombs fail cleanly.
//!
//! Supported subset:
//! - signature `8BPS`, version 1 (PSD) or 2 (PSB)
//! - colour modes: Grayscale (1) and RGB (3), 8-bit and 16-bit
//! - compression: Raw (0), RLE / PackBits (1), ZIP (2), ZIP with prediction (3)
//! - channels: 1..=2 for grayscale, 3..=4 for RGB (optional alpha)

use flate2::{Decompress, FlushDecompress, Status};

use crate::Decoded;

const SIGNATURE: &[u8; 4] = b"8BPS";
const VERSION_PSD: u16 = 1;
const VERSION_PSB: u16 = 2;
const MODE_GRAYSCALE: u16 = 1;
const MODE_RGB: u16 = 3;
const COMPRESSION_RAW: u16 = 0;
const COMPRESSION_RLE: u16 = 1;
const COMPRESSION_ZIP: u16 = 2;
const COMPRESSION_ZIP_PREDICTION: u16 = 3;

/// Parsed PSD/PSB file header (26 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PsdHeader {
    /// 1 for PSD, 2 for PSB.
    pub version: u16,
    pub channels: u16,
    pub height: u32,
    pub width: u32,
    pub depth: u16,
    pub color_mode: u16,
}

impl PsdHeader {
    fn is_psb(&self) -> bool {
        self.version == VERSION_PSB
    }
}

fn be_u16(bytes: &[u8], offset: usize) -> Result<u16, String> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| format!("truncated PSD header at offset {offset}"))?;
    Ok(u16::from_be_bytes([slice[0], slice[1]]))
}

fn be_u32(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| format!("truncated PSD header at offset {offset}"))?;
    Ok(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn be_u64(bytes: &[u8], offset: usize) -> Result<u64, String> {
    let slice = bytes
        .get(offset..offset + 8)
        .ok_or_else(|| format!("truncated PSB section length at offset {offset}"))?;
    Ok(u64::from_be_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

/// Parse and validate the 26-byte PSD/PSB header. Rejects unsupported colour modes and
/// bit depths with a clear `unsupported` message rather than trying to guess.
pub fn parse_header(bytes: &[u8]) -> Result<PsdHeader, String> {
    if bytes.len() < 4 || &bytes[..4] != SIGNATURE {
        return Err("unsupported format: not a PSD/PSB document (expected 8BPS signature)".into());
    }
    let version = be_u16(bytes, 4)?;
    if version != VERSION_PSD && version != VERSION_PSB {
        return Err(format!(
            "unsupported PSD/PSB version {version} (expected 1 for PSD or 2 for PSB)"
        ));
    }
    let channels = be_u16(bytes, 12)?;
    let height = be_u32(bytes, 14)?;
    let width = be_u32(bytes, 18)?;
    let depth = be_u16(bytes, 22)?;
    let color_mode = be_u16(bytes, 24)?;
    if width == 0 || height == 0 {
        return Err("PSD/PSB has zero width or height".into());
    }
    if depth != 8 && depth != 16 {
        return Err(format!(
            "unsupported PSD/PSB bit depth {depth} (composite preview supports 8-bit and 16-bit)"
        ));
    }
    if color_mode != MODE_GRAYSCALE && color_mode != MODE_RGB {
        return Err(format!(
            "unsupported PSD/PSB colour mode {color_mode} (composite preview supports grayscale and RGB)"
        ));
    }
    let allowed = match color_mode {
        MODE_GRAYSCALE => 1..=2,
        MODE_RGB => 3..=4,
        _ => unreachable!(),
    };
    if !allowed.contains(&channels) {
        return Err(format!(
            "unsupported PSD/PSB channel count {channels} for colour mode {color_mode} (expected {}..={})",
            allowed.start(),
            allowed.end()
        ));
    }
    Ok(PsdHeader {
        version,
        channels,
        height,
        width,
        depth,
        color_mode,
    })
}

/// Skip one of the three PSD/PSB variable-length sections after the header.
fn skip_section(bytes: &[u8], cursor: &mut usize, is_psb: bool, name: &str) -> Result<(), String> {
    let len = if is_psb {
        be_u64(bytes, *cursor)?
    } else {
        u64::from(be_u32(bytes, *cursor)?)
    };
    let start = *cursor + if is_psb { 8 } else { 4 };
    let end = start
        .checked_add(len as usize)
        .ok_or_else(|| format!("PSD/PSB {name} section length overflows"))?;
    if end > bytes.len() {
        return Err(format!(
            "truncated PSD/PSB {name} section: need {} bytes, have {}",
            end.saturating_sub(start),
            bytes.len().saturating_sub(start)
        ));
    }
    *cursor = end;
    Ok(())
}

/// Decode PackBits RLE for one row. `row_bytes` is the exact expected output length.
fn unpackbits_row(input: &[u8], row_bytes: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(row_bytes);
    let mut i = 0;
    while i < input.len() && out.len() < row_bytes {
        let n = input[i] as i8;
        i += 1;
        if n >= 0 {
            let count = n as usize + 1;
            let end = i
                .checked_add(count)
                .ok_or_else(|| "PackBits literal length overflow".to_owned())?;
            if end > input.len() || out.len() + count > row_bytes {
                return Err("PackBits literal run exceeds row bounds".into());
            }
            out.extend_from_slice(&input[i..end]);
            i = end;
        } else if n != -128 {
            let count = (1 - i32::from(n)) as usize;
            let byte = *input
                .get(i)
                .ok_or_else(|| "truncated PackBits repeat run".to_owned())?;
            i += 1;
            if out.len() + count > row_bytes {
                return Err("PackBits repeat run exceeds row bounds".into());
            }
            out.resize(out.len() + count, byte);
        }
    }
    if out.len() != row_bytes {
        return Err(format!(
            "PackBits row decoded {} bytes, expected {row_bytes}",
            out.len()
        ));
    }
    Ok(out)
}

/// Reverse the ZIP-with-prediction delta across one channel.
/// 8-bit rows are byte-wise deltas; 16-bit rows are big-endian u16 word-wise deltas,
/// carrying the previous sample across row boundaries (Adobe ZIP prediction).
fn undo_prediction(data: &mut [u8], depth: u16) {
    if depth == 8 {
        let mut prev = 0u8;
        for byte in data.iter_mut() {
            *byte = byte.wrapping_add(prev);
            prev = *byte;
        }
    } else {
        let mut prev = 0u16;
        for pair in data.as_chunks_mut::<2>().0 {
            let word = u16::from_be_bytes([pair[0], pair[1]]);
            let value = word.wrapping_add(prev);
            pair[0] = (value >> 8) as u8;
            pair[1] = value as u8;
            prev = value;
        }
    }
}

/// Decode one channel's data according to the PSD/PSB compression method.
fn decode_channel(
    bytes: &[u8],
    cursor: &mut usize,
    header: &PsdHeader,
    compression: u16,
    max_alloc_bytes: u64,
) -> Result<Vec<u8>, String> {
    let row_bytes = header.width as usize * (header.depth as usize / 8);
    let expected = row_bytes
        .checked_mul(header.height as usize)
        .ok_or_else(|| "PSD/PSB channel size overflows".to_owned())?;
    if expected as u64 > max_alloc_bytes {
        return Err(format!(
            "PSD/PSB channel requires {expected} bytes, above max_alloc_bytes {max_alloc_bytes}"
        ));
    }
    let mut channel = Vec::with_capacity(expected);
    match compression {
        COMPRESSION_RAW => {
            let end = cursor
                .checked_add(expected)
                .ok_or_else(|| "PSD/PSB raw channel offset overflows".to_owned())?;
            let data = bytes
                .get(*cursor..end)
                .ok_or_else(|| format!("truncated PSD/PSB raw channel: need {expected} bytes"))?;
            channel.extend_from_slice(data);
            *cursor = end;
        }
        COMPRESSION_RLE => {
            let count_width = if header.is_psb() { 4 } else { 2 };
            for _ in 0..header.height {
                let len = if header.is_psb() {
                    be_u32(bytes, *cursor)? as usize
                } else {
                    be_u16(bytes, *cursor)? as usize
                };
                *cursor += count_width;
                let end = cursor
                    .checked_add(len)
                    .ok_or_else(|| "PSD/PSB RLE row offset overflows".to_owned())?;
                let row = bytes
                    .get(*cursor..end)
                    .ok_or_else(|| format!("truncated PSD/PSB RLE row: need {len} bytes"))?;
                channel.extend_from_slice(&unpackbits_row(row, row_bytes)?);
                *cursor = end;
            }
        }
        COMPRESSION_ZIP | COMPRESSION_ZIP_PREDICTION => {
            let count_width = if header.is_psb() { 4 } else { 2 };
            let mut row_lengths = Vec::with_capacity(header.height as usize);
            let mut total = 0usize;
            for _ in 0..header.height {
                let len = if header.is_psb() {
                    be_u32(bytes, *cursor)? as usize
                } else {
                    be_u16(bytes, *cursor)? as usize
                };
                *cursor += count_width;
                if len != row_bytes {
                    return Err(format!(
                        "unsupported PSD/PSB ZIP row length {len} (expected {row_bytes})"
                    ));
                }
                total += len;
                row_lengths.push(len);
            }
            if total != expected {
                return Err(format!(
                    "PSD/PSB ZIP row lengths sum to {total}, expected {expected}"
                ));
            }
            // Incremental decompression reports the exact compressed bytes consumed
            // (`total_in`), so the next channel starts right after this zlib stream.
            let mut decompress = Decompress::new(true);
            let mut input = *cursor;
            let mut chunk = [0u8; 4096];
            loop {
                let before_in = decompress.total_in();
                let before_out = decompress.total_out();
                let status = decompress
                    .decompress(&bytes[input..], &mut chunk, FlushDecompress::None)
                    .map_err(|err| format!("PSD/PSB ZIP decompression failed: {err}"))?;
                let used_in = (decompress.total_in() - before_in) as usize;
                let produced = (decompress.total_out() - before_out) as usize;
                input += used_in;
                if channel.len().saturating_add(produced) > expected {
                    return Err(format!(
                        "PSD/PSB ZIP decompression produced more than {expected} bytes"
                    ));
                }
                channel.extend_from_slice(&chunk[..produced]);
                match status {
                    Status::StreamEnd => break,
                    Status::Ok | Status::BufError if used_in == 0 && produced == 0 => {
                        return Err("truncated PSD/PSB ZIP stream".into());
                    }
                    Status::Ok | Status::BufError => {}
                }
            }
            *cursor = input;
            if channel.len() != expected {
                return Err(format!(
                    "truncated PSD/PSB ZIP stream: decoded {} of {expected} bytes",
                    channel.len()
                ));
            }
            if compression == COMPRESSION_ZIP_PREDICTION {
                undo_prediction(&mut channel, header.depth);
            }
        }
        other => {
            return Err(format!(
                "unsupported PSD/PSB compression {other} (composite preview supports 0=raw, 1=RLE, 2=ZIP, 3=ZIP+prediction)"
            ));
        }
    }
    Ok(channel)
}

/// Decode the merged composite image of a PSD or PSB document into 8-bit PNG samples.
/// `max_pixels` follows M1-15 decoder limits, `max_alloc_bytes` bounds the channel buffers.
pub fn decode_psd(bytes: &[u8], max_pixels: u64, max_alloc_bytes: u64) -> Result<Decoded, String> {
    let header = parse_header(bytes)?;
    let pixels = u64::from(header.width) * u64::from(header.height);
    if pixels > max_pixels {
        return Err(format!(
            "PSD/PSB is {}x{} ({pixels} pixels), above the max_pixels limit of {max_pixels}",
            header.width, header.height
        ));
    }
    let channels = header.channels as usize;
    let sample_bytes = header.depth as usize / 8;
    let plane_bytes = pixels
        .checked_mul(sample_bytes as u64)
        .ok_or_else(|| "PSD/PSB plane size overflows".to_owned())?;
    let all_planes = plane_bytes
        .checked_mul(channels as u64)
        .ok_or_else(|| "PSD/PSB composite size overflows".to_owned())?;
    if all_planes > max_alloc_bytes {
        return Err(format!(
            "PSD/PSB composite requires {all_planes} decoded bytes, above max_alloc_bytes {max_alloc_bytes}"
        ));
    }
    if pixels as usize * channels > max_alloc_bytes as usize {
        return Err(format!(
            "PSD/PSB 8-bit output requires {} bytes, above max_alloc_bytes {max_alloc_bytes}",
            pixels as usize * channels
        ));
    }

    let mut cursor = 26usize;
    skip_section(bytes, &mut cursor, header.is_psb(), "colour mode data")?;
    skip_section(bytes, &mut cursor, header.is_psb(), "image resources")?;
    skip_section(bytes, &mut cursor, header.is_psb(), "layer and mask information")?;
    let compression = be_u16(bytes, cursor)?;
    cursor += 2;

    let mut planes = Vec::with_capacity(channels);
    for _ in 0..channels {
        planes.push(decode_channel(
            bytes,
            &mut cursor,
            &header,
            compression,
            max_alloc_bytes,
        )?);
    }

    let color = match (header.color_mode, channels) {
        (MODE_GRAYSCALE, 1) => png::ColorType::Grayscale,
        (MODE_GRAYSCALE, 2) => png::ColorType::GrayscaleAlpha,
        (MODE_RGB, 3) => png::ColorType::Rgb,
        (MODE_RGB, 4) => png::ColorType::Rgba,
        _ => unreachable!("channel_count validates colour mode"),
    };
    let mut samples = vec![0u8; pixels as usize * channels];
    for (px, slot) in samples.chunks_exact_mut(channels).enumerate() {
        for (c, plane) in planes.iter().enumerate() {
            let start = px * sample_bytes;
            // 16-bit PSD samples are big-endian; the high byte gives the 8-bit preview value.
            slot[c] = if header.depth == 16 {
                (u16::from_be_bytes([plane[start], plane[start + 1]]) >> 8) as u8
            } else {
                plane[start]
            };
        }
    }
    Ok(Decoded {
        width: header.width,
        height: header.height,
        color,
        samples,
    })
}
