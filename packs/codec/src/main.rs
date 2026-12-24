//! Peekaboo codec pack: optional HEIC / AVIF (`heifer`) and JPEG XL (`jxl-oxide`) decoding as
//! a standalone line-JSON sidecar.
//!
//! One JSON object per stdin line, one JSON reply per stdout line (see `docs/PACKS.md`):
//!
//! ```text
//! {"op":"ping"}                                             -> {"schema_version":1,"pong":true,...}
//! {"op":"info","path":"photo.heic"}                         -> {"schema_version":1,"format":"HEIC","width":..,"height":..}
//! {"op":"decode","path":"photo.heic","out":"photo.png"}     -> {"schema_version":1,"format":"HEIC","width":..,"height":..,"out":"photo.png","png_bytes":..}
//! {"op":"decode",...,"max_pixels":50000000}                 optional pixel budget (default 50 MP, hard cap 200 MP)
//! ```
//!
//! Failures reply `{"schema_version":1,"error":"..."}` and keep the process alive so the host
//! supervisor can reuse it. This binary is never linked into `peekaboo-core`, `peekaboo-gui`
//! or `peekaboo-mcp`; it is built and installed as an opt-in local pack by
//! `packs/codec/build.sh`.

use std::fs;
use std::io::{BufRead, BufWriter, Cursor, Write};
use std::path::Path;

use serde::Deserialize;
use serde_json::{json, Value};

const SCHEMA_VERSION: u32 = 1;
const PACK_NAME: &str = "codec";
const PACK_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Default pixel budget for one decode (50 MP), matching heifer's recommended untrusted-input limit.
const DEFAULT_MAX_PIXELS: u64 = 50_000_000;
/// Hard cap on the `max_pixels` a request may ask for.
const HARD_MAX_PIXELS: u64 = 200_000_000;
/// Refuse to load inputs larger than this into memory.
const MAX_INPUT_BYTES: u64 = 512 * 1024 * 1024;

/// JPEG XL container signature: a 12-byte box `\0\0\0\x0cJXL \r\n\x87\n`.
const JXL_CONTAINER_SIGNATURE: [u8; 12] = [
    0x00, 0x00, 0x00, 0x0C, b'J', b'X', b'L', b' ', 0x0D, 0x0A, 0x87, 0x0A,
];

/// Codec families this pack can decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Codec {
    Heic,
    Avif,
    Jxl,
}

impl Codec {
    fn name(self) -> &'static str {
        match self {
            Codec::Heic => "HEIC",
            Codec::Avif => "AVIF",
            Codec::Jxl => "JPEG XL",
        }
    }
}

/// Detect the codec family from the first header bytes (ISO-BMFF `ftyp` brands or JPEG XL).
fn detect(bytes: &[u8]) -> Option<Codec> {
    if bytes.starts_with(&JXL_CONTAINER_SIGNATURE) || bytes.starts_with(&[0xFF, 0x0A]) {
        return Some(Codec::Jxl);
    }
    if bytes.len() < 16 || &bytes[4..8] != b"ftyp" {
        return None;
    }
    let box_size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let end = box_size.clamp(16, bytes.len());
    let (chunks, _) = bytes[16..end].as_chunks::<4>();
    let mut avif = false;
    let mut heif = false;
    for brand in std::iter::once(&bytes[8..12]).chain(chunks.iter().map(|chunk| chunk.as_slice())) {
        if brand == b"avif" || brand == b"avis" {
            avif = true;
        } else if brand == b"heic"
            || brand == b"heix"
            || brand == b"hevc"
            || brand == b"hevx"
            || brand == b"heim"
            || brand == b"heis"
            || brand == b"hevm"
            || brand == b"hevs"
            || brand == b"mif1"
            || brand == b"msf1"
        {
            heif = true;
        }
    }
    if avif {
        Some(Codec::Avif)
    } else if heif {
        Some(Codec::Heic)
    } else {
        None
    }
}

/// Decoded pixels ready to be written as an 8-bit PNG.
struct Decoded {
    width: u32,
    height: u32,
    color: png::ColorType,
    samples: Vec<u8>,
}

impl Decoded {
    fn color_name(&self) -> &'static str {
        match self.color {
            png::ColorType::Grayscale => "gray",
            png::ColorType::GrayscaleAlpha => "gray_alpha",
            png::ColorType::Rgb => "rgb",
            png::ColorType::Rgba => "rgba",
            _ => "unknown",
        }
    }
}

fn check_pixels(width: u32, height: u32, max_pixels: u64) -> Result<(), String> {
    let pixels = u64::from(width) * u64::from(height);
    if pixels == 0 {
        return Err("image has zero pixels".to_owned());
    }
    if pixels > max_pixels {
        return Err(format!(
            "image is {width}x{height} ({pixels} pixels), above the max_pixels limit of {max_pixels}"
        ));
    }
    Ok(())
}

/// Decode a HEIC / AVIF file to sRGB RGBA8 through heifer, honouring the pixel budget.
fn decode_heif(bytes: &[u8], max_pixels: u64) -> Result<Decoded, String> {
    let options = heifer::Options::new().with_max_pixels(max_pixels);
    let image = heifer::decode_srgb_rgba8(bytes, &options)
        .map_err(|err| format!("heifer decode failed: {err}"))?;
    check_pixels(image.width, image.height, max_pixels)?;
    let expected = image.width as usize * image.height as usize * 4;
    if image.data.len() != expected {
        return Err(format!(
            "heifer returned {} samples for {}x{} RGBA",
            image.data.len(),
            image.width,
            image.height
        ));
    }
    if image.has_alpha {
        Ok(Decoded {
            width: image.width,
            height: image.height,
            color: png::ColorType::Rgba,
            samples: image.data,
        })
    } else {
        // Opaque photo: drop the constant alpha channel so the PNG stays RGB.
        let mut rgb = Vec::with_capacity(image.width as usize * image.height as usize * 3);
        for px in image.data.as_chunks::<4>().0 {
            rgb.extend_from_slice(&px[..3]);
        }
        Ok(Decoded {
            width: image.width,
            height: image.height,
            color: png::ColorType::Rgb,
            samples: rgb,
        })
    }
}

/// Decode a JPEG XL still (container or naked codestream) to 8-bit PNG samples.
fn decode_jxl(bytes: &[u8], max_pixels: u64) -> Result<Decoded, String> {
    let image = jxl_oxide::JxlImage::builder()
        .read(Cursor::new(bytes))
        .map_err(|err| format!("jxl-oxide parse failed: {err}"))?;
    check_pixels(image.width(), image.height(), max_pixels)?;
    let render = image
        .render_frame(0)
        .map_err(|err| format!("jxl-oxide render failed: {err}"))?;
    let mut stream = render.stream();
    let width = stream.width();
    let height = stream.height();
    let channels = stream.channels() as usize;
    let color = match channels {
        1 => png::ColorType::Grayscale,
        2 => png::ColorType::GrayscaleAlpha,
        3 => png::ColorType::Rgb,
        4 => png::ColorType::Rgba,
        other => return Err(format!("unsupported JPEG XL channel count: {other}")),
    };
    let mut samples = vec![0u8; width as usize * height as usize * channels];
    let written = stream.write_to_buffer::<u8>(&mut samples);
    if written != samples.len() {
        return Err(format!(
            "jxl-oxide wrote {written} of {} samples",
            samples.len()
        ));
    }
    Ok(Decoded {
        width,
        height,
        color,
        samples,
    })
}

fn read_input(path: &Path) -> Result<Vec<u8>, String> {
    let meta =
        fs::metadata(path).map_err(|err| format!("cannot stat {}: {err}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.len() > MAX_INPUT_BYTES {
        return Err(format!(
            "{} is {} bytes, above the {} byte input limit",
            path.display(),
            meta.len(),
            MAX_INPUT_BYTES
        ));
    }
    fs::read(path).map_err(|err| format!("cannot read {}: {err}", path.display()))
}

fn write_png(path: &Path, decoded: &Decoded) -> Result<u64, String> {
    let file =
        fs::File::create(path).map_err(|err| format!("cannot create {}: {err}", path.display()))?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), decoded.width, decoded.height);
    encoder.set_color(decoded.color);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|err| format!("png header failed: {err}"))?;
    writer
        .write_image_data(&decoded.samples)
        .map_err(|err| format!("png write failed: {err}"))?;
    writer
        .finish()
        .map_err(|err| format!("png finish failed: {err}"))?;
    fs::metadata(path)
        .map(|meta| meta.len())
        .map_err(|err| format!("cannot stat {}: {err}", path.display()))
}

#[derive(Debug, Deserialize)]
struct Request {
    op: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    out: Option<String>,
    #[serde(default)]
    max_pixels: Option<u64>,
}

fn handle(request: &Request) -> Result<Value, String> {
    match request.op.as_str() {
        "ping" => Ok(json!({
            "schema_version": SCHEMA_VERSION,
            "pong": true,
            "pack": PACK_NAME,
            "version": PACK_VERSION,
            "decoders": ["HEIC", "AVIF", "JPEG XL"],
        })),
        "info" => {
            let path = request
                .path
                .as_deref()
                .ok_or_else(|| "missing field `path`".to_owned())?;
            let bytes = read_input(Path::new(path))?;
            let codec = detect(&bytes).ok_or_else(|| {
                "unsupported format: this pack decodes HEIC, AVIF and JPEG XL only".to_owned()
            })?;
            let (width, height) = match codec {
                Codec::Heic | Codec::Avif => {
                    let info = heifer::read_info(&bytes)
                        .map_err(|err| format!("heifer read_info failed: {err}"))?;
                    (info.width, info.height)
                }
                Codec::Jxl => {
                    let image = jxl_oxide::JxlImage::builder()
                        .read(Cursor::new(&bytes))
                        .map_err(|err| format!("jxl-oxide parse failed: {err}"))?;
                    (image.width(), image.height())
                }
            };
            Ok(json!({
                "schema_version": SCHEMA_VERSION,
                "op": "info",
                "format": codec.name(),
                "width": width,
                "height": height,
            }))
        }
        "decode" => {
            let path = request
                .path
                .as_deref()
                .ok_or_else(|| "missing field `path`".to_owned())?;
            let out = request
                .out
                .as_deref()
                .ok_or_else(|| "missing field `out`".to_owned())?;
            if Path::new(out) == Path::new(path) {
                return Err(
                    "`out` must differ from `path` (the input is never overwritten)".to_owned(),
                );
            }
            let max_pixels = request.max_pixels.unwrap_or(DEFAULT_MAX_PIXELS);
            if max_pixels == 0 || max_pixels > HARD_MAX_PIXELS {
                return Err(format!(
                    "`max_pixels` must be between 1 and {HARD_MAX_PIXELS}"
                ));
            }
            let bytes = read_input(Path::new(path))?;
            let codec = detect(&bytes).ok_or_else(|| {
                "unsupported format: this pack decodes HEIC, AVIF and JPEG XL only".to_owned()
            })?;
            let decoded = match codec {
                Codec::Heic | Codec::Avif => decode_heif(&bytes, max_pixels)?,
                Codec::Jxl => decode_jxl(&bytes, max_pixels)?,
            };
            let png_bytes = write_png(Path::new(out), &decoded)?;
            Ok(json!({
                "schema_version": SCHEMA_VERSION,
                "op": "decode",
                "format": codec.name(),
                "width": decoded.width,
                "height": decoded.height,
                "color_type": decoded.color_name(),
                "out": out,
                "png_bytes": png_bytes,
            }))
        }
        other => Err(format!(
            "unknown op `{other}` (expected ping, info or decode)"
        )),
    }
}

/// Run one request line through the protocol, turning every failure into an error object.
fn respond(line: &str) -> Value {
    match serde_json::from_str::<Request>(line) {
        Ok(request) => match handle(&request) {
            Ok(value) => value,
            Err(err) => json!({"schema_version": SCHEMA_VERSION, "error": err}),
        },
        Err(err) => {
            json!({"schema_version": SCHEMA_VERSION, "error": format!("invalid request: {err}")})
        }
    }
}

fn main() {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let reply = respond(line);
        if writeln!(out, "{reply}").is_err() || out.flush().is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ftyp(major: &[u8; 4], compatible: &[&[u8; 4]]) -> Vec<u8> {
        let size = 16 + 4 * compatible.len();
        let mut out = Vec::new();
        out.extend_from_slice(&(size as u32).to_be_bytes());
        out.extend_from_slice(b"ftyp");
        out.extend_from_slice(major);
        out.extend_from_slice(&0u32.to_be_bytes());
        for brand in compatible {
            out.extend_from_slice(*brand);
        }
        out
    }

    #[test]
    fn detect_heic_avif_and_jxl_headers() {
        assert_eq!(
            detect(&ftyp(b"heic", &[b"mif1", b"heic"])),
            Some(Codec::Heic)
        );
        assert_eq!(
            detect(&ftyp(b"avif", &[b"avif", b"mif1"])),
            Some(Codec::Avif)
        );
        let mut container = JXL_CONTAINER_SIGNATURE.to_vec();
        container.extend_from_slice(&[0; 8]);
        assert_eq!(detect(&container), Some(Codec::Jxl));
        assert_eq!(detect(&[0xFF, 0x0A, 0x00]), Some(Codec::Jxl));
        assert_eq!(detect(&[0xFF, 0xD8, 0xFF, 0xE0]), None);
        assert_eq!(detect(b"not an image at all"), None);
        assert_eq!(detect(&[]), None);
    }

    #[test]
    fn ping_reports_the_pack_and_decoders() {
        let reply = respond(r#"{"op":"ping"}"#);
        assert_eq!(reply["schema_version"], 1);
        assert_eq!(reply["pong"], true);
        assert_eq!(reply["pack"], "codec");
        assert_eq!(reply["decoders"].as_array().unwrap().len(), 3);
    }

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "peekaboo-codec-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn approx(actual: u8, expected: u8, tolerance: i32) -> bool {
        (i32::from(actual) - i32::from(expected)).abs() <= tolerance
    }

    #[test]
    fn decodes_heic_and_avif_fixtures_to_srgb_pixels() {
        for (name, bytes) in [
            ("HEIC", include_bytes!("../testdata/tiny.heic").as_slice()),
            ("AVIF", include_bytes!("../testdata/tiny.avif").as_slice()),
        ] {
            assert_eq!(detect(bytes).unwrap().name(), name);
            let decoded = decode_heif(bytes, DEFAULT_MAX_PIXELS)
                .unwrap_or_else(|err| panic!("{name}: {err}"));
            assert_eq!((decoded.width, decoded.height), (16, 12), "{name}");
            // The fixture is opaque, so the constant alpha channel is dropped.
            assert_eq!(decoded.color, png::ColorType::Rgb, "{name}");
            assert_eq!(decoded.samples.len(), 16 * 12 * 3, "{name}");
            let (r, g, b) = (decoded.samples[0], decoded.samples[1], decoded.samples[2]);
            assert!(
                approx(r, 200, 40) && approx(g, 40, 40) && approx(b, 60, 40),
                "{name} first pixel {r},{g},{b} is too far from 200,40,60"
            );
        }
    }

    #[test]
    fn decodes_jxl_lossless_fixture_exactly() {
        let bytes = include_bytes!("../testdata/tiny.jxl").as_slice();
        assert_eq!(detect(bytes).unwrap().name(), "JPEG XL");
        let decoded = decode_jxl(bytes, DEFAULT_MAX_PIXELS).unwrap();
        assert_eq!((decoded.width, decoded.height), (16, 12));
        assert_eq!(decoded.color, png::ColorType::Rgba);
        assert_eq!(decoded.samples.len(), 16 * 12 * 4);
        assert_eq!(&decoded.samples[..4], &[200, 40, 60, 255]);
    }

    #[test]
    fn protocol_info_and_decode_round_trip_to_a_png_file() {
        let dir = temp_dir("protocol");
        let heic = dir.join("tiny.heic");
        fs::write(&heic, include_bytes!("../testdata/tiny.heic")).unwrap();

        let info_line = serde_json::to_string(&json!({
            "op": "info",
            "path": heic.to_string_lossy(),
        }))
        .unwrap();
        let info = respond(&info_line);
        assert_eq!(info["format"], "HEIC");
        assert_eq!(info["width"], 16);
        assert_eq!(info["height"], 12);

        let out = dir.join("tiny.png");
        let decode_line = serde_json::to_string(&json!({
            "op": "decode",
            "path": heic.to_string_lossy(),
            "out": out.to_string_lossy(),
        }))
        .unwrap();
        let reply = respond(&decode_line);
        assert_eq!(reply["schema_version"], 1);
        assert_eq!(reply["op"], "decode");
        assert_eq!(reply["format"], "HEIC");
        assert_eq!(reply["width"], 16);
        assert_eq!(reply["height"], 12);
        assert_eq!(reply["color_type"], "rgb");
        assert!(reply["png_bytes"].as_u64().unwrap() > 0);
        let png_meta = png::Decoder::new(std::io::BufReader::new(fs::File::open(&out).unwrap()))
            .read_info()
            .unwrap();
        assert_eq!(png_meta.info().width, 16);
        assert_eq!(png_meta.info().height, 12);

        // The pixel budget is enforced before any output is written.
        let limited_out = dir.join("limited.png");
        let limited_line = serde_json::to_string(&json!({
            "op": "decode",
            "path": heic.to_string_lossy(),
            "out": limited_out.to_string_lossy(),
            "max_pixels": 10,
        }))
        .unwrap();
        let limited = respond(&limited_line);
        let message = limited["error"].as_str().unwrap();
        // heifer rejects the picture itself against the same limit before we see its size.
        assert!(
            message.contains("max_pixels") || message.contains("size limit"),
            "{limited}"
        );
        assert!(!limited_out.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn bad_requests_return_error_objects_instead_of_panicking() {
        let invalid = respond("not json");
        assert!(invalid["error"]
            .as_str()
            .unwrap()
            .contains("invalid request"));

        let unknown = respond(r#"{"op":"upscale"}"#);
        assert!(unknown["error"].as_str().unwrap().contains("unknown op"));

        let missing_out = respond(r#"{"op":"decode","path":"a.heic"}"#);
        assert!(missing_out["error"].as_str().unwrap().contains("out"));

        let bad_limit = respond(r#"{"op":"decode","path":"a.heic","out":"b.png","max_pixels":0}"#);
        assert!(bad_limit["error"].as_str().unwrap().contains("max_pixels"));
    }

    #[test]
    fn missing_and_unsupported_files_are_structured_errors() {
        let missing = respond(r#"{"op":"info","path":"definitely-not-here.heic"}"#);
        assert!(missing["error"].as_str().unwrap().contains("cannot stat"));

        let dir = std::env::temp_dir().join(format!("peekaboo-codec-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let text = dir.join("notes.txt");
        fs::write(&text, b"plain text, not a photo").unwrap();
        let line = serde_json::to_string(&json!({
            "op": "decode",
            "path": text.to_string_lossy(),
            "out": dir.join("out.png").to_string_lossy(),
        }))
        .unwrap();
        let reply = respond(&line);
        assert!(reply["error"]
            .as_str()
            .unwrap()
            .contains("unsupported format"));
        assert!(!dir.join("out.png").exists(), "no output on failure");

        // `out` must never point at the input file.
        let same = serde_json::to_string(&json!({
            "op": "decode",
            "path": text.to_string_lossy(),
            "out": text.to_string_lossy(),
        }))
        .unwrap();
        assert!(respond(&same)["error"]
            .as_str()
            .unwrap()
            .contains("must differ"));
        fs::remove_dir_all(&dir).unwrap();
    }
}
