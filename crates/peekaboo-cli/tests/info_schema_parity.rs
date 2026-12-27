//! Cross-surface parity for Image Info Schema v1 (INF-09):
//! `peekaboo info`, MCP `image_info`, index L1 records and the GUI's canonical source
//! must agree on every key and value for the same fixture set.

use std::path::Path;
use std::process::Command;

use peekaboo_core::{
    IMAGE_INFO_SCHEMA_NAME, IMAGE_INFO_SCHEMA_VERSION, Index, IndexRecord, ScanOptions,
    image_info_v1,
};
use peekaboo_mcp::ocr::Sidecars;
use peekaboo_mcp::tools::{Permissions, call};
use serde_json::{Value, json};

const EXPECTED_KEYS: &[&str] = &[
    "alpha",
    "color",
    "dimensions",
    "dpi",
    "exif",
    "fingerprint",
    "format",
    "frames",
    "orientation",
    "path",
    "schema_version",
];

fn assert_canonical_shape(value: &Value) {
    let obj = value.as_object().expect("image info must be a JSON object");
    let mut keys: Vec<_> = obj.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, EXPECTED_KEYS, "Image Info Schema v1 key drift");
    assert_eq!(value["schema_version"], IMAGE_INFO_SCHEMA_VERSION);
    assert_eq!(value["dimensions"].as_object().unwrap().len(), 2);
    assert!(value["dimensions"].get("raw").is_some());
    assert!(value["dimensions"].get("display").is_some());
    let color = value["color"].as_object().unwrap();
    for key in [
        "space",
        "icc_present",
        "icc_name",
        "wide_gamut",
        "hdr",
        "transfer",
        "bits_per_channel",
    ] {
        assert!(color.contains_key(key), "missing color.{key}");
    }
    assert_eq!(value["frames"].as_object().unwrap().len(), 2);
    assert!(value["frames"].get("count").is_some());
    assert!(value["frames"].get("loop").is_some());
    assert_eq!(value["fingerprint"].as_object().unwrap().len(), 2);
    assert!(value["fingerprint"].get("size").is_some());
    assert!(value["fingerprint"].get("mtime_ns").is_some());
}

/// 64x48 JPEG with an EXIF Orientation=6 tag (display dimensions swap to 48x64).
fn write_oriented_jpeg(path: &Path, orientation: u8) {
    let rgb = image::RgbImage::from_fn(64, 48, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
    });
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95)
        .encode_image(&rgb)
        .unwrap();
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"II");
    tiff.extend_from_slice(&42u16.to_le_bytes());
    tiff.extend_from_slice(&8u32.to_le_bytes());
    tiff.extend_from_slice(&1u16.to_le_bytes());
    tiff.extend_from_slice(&0x0112u16.to_le_bytes());
    tiff.extend_from_slice(&3u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&(u16::from(orientation)).to_le_bytes());
    tiff.extend_from_slice(&[0, 0]);
    tiff.extend_from_slice(&0u32.to_le_bytes());
    let mut payload = b"Exif\0\0".to_vec();
    payload.extend_from_slice(&tiff);
    let mut app1 = vec![0xFF, 0xE1];
    app1.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    app1.extend_from_slice(&payload);
    let mut out = Vec::with_capacity(jpeg.len() + app1.len());
    out.extend_from_slice(&jpeg[..2]);
    out.extend_from_slice(&app1);
    out.extend_from_slice(&jpeg[2..]);
    std::fs::write(path, out).unwrap();
}

fn fixture_set(dir: &Path) -> Vec<std::path::PathBuf> {
    let rgb = dir.join("rgb.png");
    image::RgbImage::from_fn(64, 48, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
    })
    .save(&rgb)
    .unwrap();

    let rgba = dir.join("rgba.png");
    image::RgbaImage::from_pixel(12, 10, image::Rgba([1, 2, 3, 255]))
        .save(&rgba)
        .unwrap();

    let oriented = dir.join("oriented.jpg");
    write_oriented_jpeg(&oriented, 6);

    let plain = dir.join("plain.jpg");
    image::RgbImage::from_pixel(32, 24, image::Rgb([9, 8, 7]))
        .save(&plain)
        .unwrap();

    vec![rgb, rgba, oriented, plain]
}

fn cli_info(bin: &str, path: &Path) -> Value {
    let out = Command::new(bin)
        .args(["info", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {:?}", out.stderr);
    serde_json::from_slice(&out.stdout).unwrap()
}

fn mcp_info(path: &Path) -> Value {
    let result = call(
        "image_info",
        Some(&json!({ "path": path.display().to_string() })),
        &Permissions::new(false),
        &Sidecars::default(),
    );
    assert!(!result.is_error, "MCP image_info failed: {:?}", result);
    serde_json::from_str(&result.content[0].text).unwrap()
}

fn l1_info(index: &Index, path: &Path) -> Value {
    let record: &IndexRecord = index
        .get(path)
        .unwrap_or_else(|| panic!("missing index record for {}", path.display()));
    let l1 = record.l1.as_ref().expect("missing L1 record");
    let v1 = l1
        .info_v1
        .as_ref()
        .expect("missing canonical info_v1 in L1 record");
    serde_json::to_value(v1).unwrap()
}

#[test]
fn cli_mcp_and_index_l1_emit_identical_image_info_v1() {
    assert_eq!(IMAGE_INFO_SCHEMA_NAME, "peekaboo-image-info-v1");
    let dir = std::env::temp_dir().join(format!(
        "peekaboo-info-schema-parity-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let fixtures = fixture_set(&dir);
    let bin = env!("CARGO_BIN_EXE_peekaboo");

    let options = ScanOptions {
        roots: vec![dir.clone()],
        ..Default::default()
    };
    let mut index = Index::new(dir.join("index.jsonl"));
    index.refresh(&options).unwrap();

    for path in &fixtures {
        let cli = cli_info(bin, path);
        let mcp = mcp_info(path);
        let index_v1 = l1_info(&index, path);
        let core_v1 = serde_json::to_value(image_info_v1(path).unwrap()).unwrap();

        assert_canonical_shape(&cli);
        assert_eq!(cli, mcp, "CLI/MCP drift for {}", path.display());
        assert_eq!(cli, index_v1, "CLI/L1 drift for {}", path.display());
        assert_eq!(cli, core_v1, "CLI/core drift for {}", path.display());
        assert_eq!(cli["path"], path.display().to_string());
    }

    // Orientation is applied consistently in the display dimensions only.
    let oriented = cli_info(bin, &fixtures[2]);
    assert_eq!(oriented["dimensions"]["raw"]["width"], 64);
    assert_eq!(oriented["dimensions"]["raw"]["height"], 48);
    assert_eq!(oriented["dimensions"]["display"]["width"], 48);
    assert_eq!(oriented["dimensions"]["display"]["height"], 64);
    assert_eq!(oriented["orientation"], 6);
    assert_eq!(oriented["exif"]["orientation"], 6);

    // Legacy `inspect` display dimensions remain compatible with v1 display dimensions.
    let legacy = peekaboo_core::inspect(&fixtures[2]).unwrap();
    assert_eq!(legacy.width, oriented["dimensions"]["display"]["width"]);
    assert_eq!(legacy.height, oriented["dimensions"]["display"]["height"]);
    assert_eq!(legacy.format, oriented["format"]);
    assert_eq!(legacy.color_type, "Rgb8");

    std::fs::remove_dir_all(&dir).unwrap();
}
