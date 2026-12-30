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

fn be32(v: u32) -> Vec<u8> {
    v.to_be_bytes().to_vec()
}

fn icc_profile(name: &str) -> Vec<u8> {
    let mut desc = Vec::from(&b"desc"[..]);
    desc.extend_from_slice(&[0; 4]);
    desc.extend_from_slice(&be32(name.len() as u32 + 1));
    desc.extend_from_slice(name.as_bytes());
    desc.push(0);
    desc.extend_from_slice(&be32(0));
    desc.extend_from_slice(&[0; 72]);

    let mut icc = vec![0_u8; 132 + 12];
    icc[12..16].copy_from_slice(b"mntr");
    icc[16..20].copy_from_slice(b"RGB ");
    icc[20..24].copy_from_slice(b"XYZ ");
    icc[128..132].copy_from_slice(&be32(1));
    icc[132..136].copy_from_slice(b"desc");
    icc[136..140].copy_from_slice(&be32(144));
    icc[140..144].copy_from_slice(&be32(desc.len() as u32));
    icc.extend_from_slice(&desc);
    let size = icc.len() as u32;
    icc[0..4].copy_from_slice(&size.to_be_bytes());
    icc
}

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

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = be32(data.len() as u32);
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(&out[4..]).to_be_bytes());
    out
}

fn write_png_with_icc(path: &Path, icc: &[u8], rgb: image::RgbImage) {
    use std::io::Write;
    let mut out = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
    let mut ihdr = be32(rgb.width());
    ihdr.extend_from_slice(&be32(rgb.height()));
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    out.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
    let mut iccp = b"ICC Profile\0\0".to_vec();
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(icc).unwrap();
    iccp.extend_from_slice(&encoder.finish().unwrap());
    out.extend_from_slice(&png_chunk(b"iCCP", &iccp));
    let mut raw = Vec::new();
    for y in 0..rgb.height() {
        raw.push(0); // filter None
        for x in 0..rgb.width() {
            let p = rgb.get_pixel(x, y);
            raw.extend_from_slice(&p.0);
        }
    }
    let mut idat = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    idat.write_all(&raw).unwrap();
    out.extend_from_slice(&png_chunk(b"IDAT", &idat.finish().unwrap()));
    out.extend_from_slice(&png_chunk(b"IEND", &[]));
    std::fs::write(path, out).unwrap();
}

fn cli_run(bin: &str, args: &[&str]) -> Value {
    let out = Command::new(bin).args(args).output().unwrap();
    assert!(out.status.success(), "stderr: {:?}", out.stderr);
    serde_json::from_slice(&out.stdout).unwrap()
}

fn mcp_call(name: &str, args: Value) -> Value {
    let result = call(
        name,
        Some(&args),
        &Permissions::new(false),
        &Sidecars::default(),
    );
    assert!(!result.is_error, "MCP {name} failed: {:?}", result);
    serde_json::from_str(&result.content[0].text).unwrap()
}

#[test]
fn icc_metadata_and_color_space_parity_across_cli_mcp_and_index() {
    let dir = std::env::temp_dir().join(format!("peekaboo-m304-parity-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");

    let p3 = dir.join("display-p3.png");
    write_png_with_icc(
        &p3,
        &icc_profile("Display P3"),
        image::RgbImage::from_pixel(4, 4, image::Rgb([180, 120, 90])),
    );
    let untagged = dir.join("untagged.png");
    image::RgbImage::from_pixel(4, 4, image::Rgb([255, 0, 0]))
        .save(&untagged)
        .unwrap();

    let options = ScanOptions {
        roots: vec![dir.clone()],
        ..Default::default()
    };
    let mut index = Index::new(dir.join("index.jsonl"));
    index.refresh(&options).unwrap();

    let p3_cli = cli_info(bin, &p3);
    assert_canonical_shape(&p3_cli);
    assert_eq!(p3_cli, mcp_info(&p3));
    assert_eq!(p3_cli, l1_info(&index, &p3));
    assert_eq!(p3_cli["color"]["icc_present"], true);
    assert_eq!(p3_cli["color"]["icc_name"], "Display P3");
    assert_eq!(p3_cli["color"]["space"], "Display P3");
    assert_eq!(p3_cli["color"]["wide_gamut"], true);
    assert_eq!(p3_cli["color"]["hdr"], false);
    assert_eq!(p3_cli["color"]["transfer"], "sRGB");
    assert_eq!(p3_cli["color"]["bits_per_channel"], 8);

    let plain_cli = cli_info(bin, &untagged);
    assert_eq!(plain_cli["color"]["icc_present"], false);
    assert_eq!(plain_cli["color"]["space"], Value::Null);

    // pick-color: raw default keeps original numeric values, srgb normalises P3 primaries.
    let p3_str = p3.display().to_string();
    let raw_sample = cli_run(bin, &["pick-color", &p3_str, "--at", "0,0"]);
    assert_eq!(raw_sample["color_space"], "raw");
    assert_eq!(raw_sample["color_unmanaged"], false);
    assert_eq!(
        (
            raw_sample["r"].as_u64(),
            raw_sample["g"].as_u64(),
            raw_sample["b"].as_u64()
        ),
        (Some(180), Some(120), Some(90))
    );
    assert_eq!(
        raw_sample,
        mcp_call("pick_color", json!({"path": p3_str, "x": 0, "y": 0}))
    );

    let expected = peekaboo_core::SrgbTransform::from_header(&std::fs::read(&p3).unwrap())
        .convert_rgba8(180, 120, 90);
    assert_ne!((expected.0, expected.1, expected.2), (180, 120, 90));
    let srgb_sample = cli_run(
        bin,
        &[
            "pick-color",
            &p3_str,
            "--at",
            "0,0",
            "--color-space",
            "srgb",
        ],
    );
    assert_eq!(srgb_sample["color_space"], "display-p3");
    assert_eq!(srgb_sample["color_unmanaged"], false);
    assert_eq!(
        (
            srgb_sample["r"].as_u64(),
            srgb_sample["g"].as_u64(),
            srgb_sample["b"].as_u64()
        ),
        (
            Some(u64::from(expected.0)),
            Some(u64::from(expected.1)),
            Some(u64::from(expected.2))
        )
    );
    assert_eq!(
        srgb_sample,
        mcp_call(
            "pick_color",
            json!({"path": p3_str, "x": 0, "y": 0, "color_space": "srgb"})
        )
    );

    // histogram: raw default unchanged, srgb reports space and shifted bins.
    let raw_hist = cli_run(bin, &["histogram", &p3_str]);
    assert_eq!(raw_hist["color_space"], "raw");
    assert_eq!(raw_hist["red"][180], 16);
    assert_eq!(raw_hist, mcp_call("histogram", json!({"path": p3_str})));
    let srgb_hist = cli_run(bin, &["histogram", &p3_str, "--color-space", "srgb"]);
    assert_eq!(srgb_hist["color_space"], "display-p3");
    assert_eq!(srgb_hist["sampled_pixels"], 16);
    assert_eq!(
        srgb_hist,
        mcp_call("histogram", json!({"path": p3_str, "color_space": "srgb"}))
    );

    // M3-11: rendering intent is configurable in CLI/MCP and reported in JSON.
    let p3_saturated = dir.join("display-p3-saturated.png");
    write_png_with_icc(
        &p3_saturated,
        &icc_profile("Display P3"),
        image::RgbImage::from_pixel(4, 4, image::Rgb([255, 0, 0])),
    );
    let sat_str = p3_saturated.display().to_string();
    let rel = cli_run(
        bin,
        &[
            "pick-color",
            &sat_str,
            "--at",
            "0,0",
            "--color-space",
            "srgb",
            "--rendering-intent",
            "relative-colorimetric",
        ],
    );
    let per = cli_run(
        bin,
        &[
            "pick-color",
            &sat_str,
            "--at",
            "0,0",
            "--color-space",
            "srgb",
            "--rendering-intent",
            "perceptual",
        ],
    );
    assert_eq!(rel["rendering_intent"], "relative-colorimetric");
    assert_eq!(per["rendering_intent"], "perceptual");
    assert_eq!(rel["r"], 255);
    assert!(per["r"].as_u64().unwrap() < 255);
    assert_eq!(
        per,
        mcp_call(
            "pick_color",
            json!({"path": sat_str, "x": 0, "y": 0, "color_space": "srgb", "rendering_intent": "perceptual"})
        )
    );
    let per_hist = cli_run(
        bin,
        &[
            "histogram",
            &sat_str,
            "--color-space",
            "srgb",
            "--rendering-intent",
            "perceptual",
        ],
    );
    assert_eq!(per_hist["rendering_intent"], "perceptual");
    assert_eq!(
        per_hist,
        mcp_call(
            "histogram",
            json!({"path": sat_str, "color_space": "srgb", "rendering_intent": "perceptual"})
        )
    );

    // Invalid --color-space / --rendering-intent is rejected with structured invalid_argument.
    let bad = Command::new(bin)
        .args([
            "pick-color",
            &p3_str,
            "--at",
            "0,0",
            "--color-space",
            "bogus",
        ])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(1));
    let err: Value = serde_json::from_slice(&bad.stderr).unwrap();
    assert_eq!(err["error"]["code"], "invalid_argument");

    std::fs::remove_dir_all(&dir).unwrap();
}
