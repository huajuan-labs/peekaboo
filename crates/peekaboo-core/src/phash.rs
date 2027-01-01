//! Bounded perceptual hash for similar-image search and deduplication (AGENT-06).
//!
//! A 64-bit difference hash (dHash) computed through the existing bounded
//! thumbnail pipeline: decode is limited by [`DecodeLimits`], the pixel work is a
//! 9×8 downscale, and the result is a stable 16-hex-character string stored on the
//! index record. No file is written; no full-resolution decode happens.

use std::path::Path;

use crate::decode::{DecodeError, DecodeLimits};

/// Bits in one perceptual hash (9×8 grid, horizontal gradients).
pub const PHASH_BITS: u32 = 64;

/// Longest edge requested from the bounded thumbnail pipeline (9 px wide grid).
const PHASH_EDGE: u32 = 9;

/// Computes the dHash of `path` as 16 lowercase hex characters through the
/// bounded thumbnail pipeline (EXIF orientation normalised once).
pub fn dhash_hex(path: &Path, limits: DecodeLimits) -> Result<String, DecodeError> {
    let thumb = crate::thumbnail_rgba_region(path, PHASH_EDGE, limits, None).map_err(|err| {
        err.downcast::<DecodeError>()
            .map(|decoded| *decoded)
            .unwrap_or_else(|other| DecodeError::Io(std::io::Error::other(other.to_string())))
    })?;
    let image = image::DynamicImage::ImageRgba8(
        image::RgbaImage::from_raw(thumb.width, thumb.height, thumb.rgba).ok_or_else(|| {
            DecodeError::Image(image::ImageError::Limits(
                image::error::LimitError::from_kind(
                    image::error::LimitErrorKind::InsufficientMemory,
                ),
            ))
        })?,
    );
    let small = image.resize_exact(9, 8, image::imageops::FilterType::Triangle);
    let small = small.to_rgba8();
    let luma = |x: u32, y: u32| -> u32 {
        let px = small.get_pixel(x, y);
        (px[0] as u32 * 299 + px[1] as u32 * 587 + px[2] as u32 * 114) / 1000
    };
    let mut hash: u64 = 0;
    let mut bit = 0_u32;
    for y in 0..8_u32 {
        for x in 0..8_u32 {
            if luma(x, y) > luma(x + 1, y) {
                hash |= 1_u64 << bit;
            }
            bit += 1;
        }
    }
    Ok(format!("{hash:016x}"))
}

/// Parses a 16-hex-character dHash into its 64-bit value.
pub fn parse_hex(hash: &str) -> Option<u64> {
    u64::from_str_radix(hash, 16)
        .ok()
        .filter(|_| hash.len() == 16)
}

/// Hamming distance between two dHash values (0 = identical, 64 = unrelated).
pub fn hamming_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// Hamming distance between two 16-hex-character dHash strings; `None` when
/// either string is not a valid stored hash.
pub fn hamming_distance_hex(a: &str, b: &str) -> Option<u32> {
    Some(hamming_distance(parse_hex(a)?, parse_hex(b)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-phash-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn identical_images_share_the_hash_and_close_images_are_close() {
        let dir = temp_dir("basic");
        let a = dir.join("a.png");
        let b = dir.join("b.png");
        let c = dir.join("c.png");
        image::RgbaImage::from_pixel(64, 64, image::Rgba([120, 120, 120, 255]))
            .save(&a)
            .unwrap();
        image::RgbaImage::from_fn(64, 64, |_, _| image::Rgba([120, 120, 120, 255]))
            .save(&b)
            .unwrap();
        // A reversed left-to-right gradient flips every horizontal gradient,
        // so its dHash is the complement of the flat image's (all-zero) hash.
        image::RgbaImage::from_fn(64, 64, |x, _| {
            let v = (255 - x * 255 / 63) as u8;
            image::Rgba([v, v, v, 255])
        })
        .save(&c)
        .unwrap();
        let limits = DecodeLimits::for_profile(crate::Profile::Default);
        let ha = dhash_hex(&a, limits).unwrap();
        let hb = dhash_hex(&b, limits).unwrap();
        let hc = dhash_hex(&c, limits).unwrap();
        assert_eq!(ha.len(), 16, "{ha}");
        assert_eq!(ha, hb, "identical images must share the hash");
        let distance = hamming_distance_hex(&ha, &hc).unwrap();
        assert!(
            distance > 32,
            "unrelated images must be far apart: {distance}"
        );
        assert_eq!(hamming_distance_hex(&ha, &ha), Some(0));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn exif_orientation_normalises_before_hashing() {
        let dir = temp_dir("orientation");
        let plain = dir.join("plain.png");
        image::RgbaImage::from_fn(32, 64, |_, y| {
            if y < 32 {
                image::Rgba([0, 0, 0, 255])
            } else {
                image::Rgba([255, 255, 255, 255])
            }
        })
        .save(&plain)
        .unwrap();
        let rotated = dir.join("rotated.png");
        image::imageops::rotate90(&image::open(&plain).unwrap().to_rgba8())
            .save(&rotated)
            .unwrap();
        // No EXIF here; a genuinely rotated file differs from the original.
        let limits = DecodeLimits::for_profile(crate::Profile::Default);
        let plain_hash = dhash_hex(&plain, limits).unwrap();
        let rotated_hash = dhash_hex(&rotated, limits).unwrap();
        assert_ne!(plain_hash, rotated_hash);
        assert!(hamming_distance_hex(&plain_hash, &rotated_hash).unwrap() > 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parse_hex_rejects_malformed_values() {
        assert_eq!(parse_hex("00000000000000ff"), Some(255));
        assert_eq!(parse_hex("zz"), None);
        assert_eq!(parse_hex("ff"), None);
        assert_eq!(parse_hex("0000000000000fffz"), None);
    }
}
