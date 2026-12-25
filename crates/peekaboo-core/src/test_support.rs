//! Shared test fixtures for EXIF-orientation coverage.

use std::path::Path;

use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, Rgb, RgbImage};

use crate::exif::{Orientation, display_dimensions};

const TL: Rgb<u8> = Rgb([220, 30, 30]);
const TR: Rgb<u8> = Rgb([30, 200, 30]);
const BL: Rgb<u8> = Rgb([30, 30, 220]);
const BR: Rgb<u8> = Rgb([230, 210, 30]);

fn quadrant_color(x: u32, y: u32) -> Rgb<u8> {
    match (x == 0, y == 0) {
        (true, true) => TL,
        (false, true) => TR,
        (true, false) => BL,
        (false, false) => BR,
    }
}

/// A raw (sensor-orientation) image with four solid, distinct quadrants.
pub fn quadrant_rgb(width: u32, height: u32) -> RgbImage {
    let mut image = RgbImage::new(width, height);
    for y in 0..height {
        for x in 0..width {
            let qx = u32::from(x >= width / 2);
            let qy = u32::from(y >= height / 2);
            image.put_pixel(x, y, quadrant_color(qx, qy));
        }
    }
    image
}

pub fn orientation(value: u8) -> Orientation {
    Orientation::from_exif(value).expect("valid EXIF orientation")
}

pub fn oriented_dims(width: u32, height: u32, value: u8) -> (u32, u32) {
    display_dimensions(width, height, orientation(value))
}

/// Encodes a JPEG whose APP1 EXIF segment carries the requested Orientation tag.
pub fn write_oriented_jpeg(path: &Path, width: u32, height: u32, value: u8) {
    let rgb = quadrant_rgb(width, height);
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 95)
        .encode_image(&rgb)
        .expect("encode fixture JPEG");
    assert_eq!(&jpeg[..2], &[0xFF, 0xD8], "JPEG starts with SOI");

    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"II");
    tiff.extend_from_slice(&42u16.to_le_bytes());
    tiff.extend_from_slice(&8u32.to_le_bytes()); // IFD0 offset
    tiff.extend_from_slice(&1u16.to_le_bytes()); // one entry
    tiff.extend_from_slice(&0x0112u16.to_le_bytes());
    tiff.extend_from_slice(&3u16.to_le_bytes()); // SHORT
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&(u16::from(value)).to_le_bytes());
    tiff.extend_from_slice(&[0, 0]); // inline value padding
    tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD

    let mut payload = b"Exif\0\0".to_vec();
    payload.extend_from_slice(&tiff);
    let mut app1 = vec![0xFF, 0xE1];
    app1.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    app1.extend_from_slice(&payload);

    let mut out = Vec::with_capacity(jpeg.len() + app1.len());
    out.extend_from_slice(&jpeg[..2]);
    out.extend_from_slice(&app1);
    out.extend_from_slice(&jpeg[2..]);
    std::fs::write(path, out).expect("write fixture JPEG");
}

/// The four quadrant colors after applying `value` to the raw fixture above.
pub fn expected_quadrants(value: u8) -> RgbImage {
    let mut image = RgbImage::new(2, 2);
    for y in 0..2 {
        for x in 0..2 {
            image.put_pixel(x, y, quadrant_color(x, y));
        }
    }
    let mut image = DynamicImage::ImageRgb8(image);
    image.apply_orientation(orientation(value));
    image.to_rgb8()
}

pub fn assert_upright_quadrants(actual: &RgbImage, value: u8) {
    let expected = expected_quadrants(value);
    let (width, height) = actual.dimensions();
    assert!(width >= 4 && height >= 4, "fixture output too small");
    let samples = [
        (width / 4, height / 4, 0, 0),
        (width * 3 / 4, height / 4, 1, 0),
        (width / 4, height * 3 / 4, 0, 1),
        (width * 3 / 4, height * 3 / 4, 1, 1),
    ];
    for (x, y, qx, qy) in samples {
        let got = actual.get_pixel(x, y).0;
        let want = expected.get_pixel(qx, qy).0;
        let diff = got
            .iter()
            .zip(want.iter())
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        assert!(
            diff <= 45,
            "orientation {value} at ({x},{y}): got {got:?}, want {want:?} (max diff {diff})"
        );
    }
}
