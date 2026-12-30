//! Peekaboo codec pack: optional HEIC / AVIF (`heifer`), JPEG XL (`jxl-oxide`) and
//! PSD/PSB merged-composite preview and static SVG/SVGZ raster decoding as a standalone line-JSON sidecar.
//!
//! One JSON object per stdin line, one JSON reply per stdout line (see `docs/PACKS.md`):
//!
//! ```text
//! {"op":"ping"}                                             -> {"schema_version":1,"pong":true,...}
//! {"op":"info","path":"photo.heic"}                         -> {"schema_version":1,"format":"HEIC","width":..,"height":..}
//! {"op":"decode","path":"photo.heic","out":"photo.png"}     -> {"schema_version":1,"format":"HEIC","width":..,"height":..,"out":"photo.png","png_bytes":..}
//! {"op":"decode",...,"max_pixels":50000000}                 optional pixel budget (default 50 MP, hard cap 200 MP)
//! {"op":"capabilities"}                                     -> handshake JSON (formats, region/scaled/tile support, version)
//! {"op":"decode_region","path":...,"region":{"x":0,"y":0,"w":64,"h":48},
//!  "target":{"width":32,"height":24},"limits":{"max_alloc_bytes":...,"max_pixels":...,
//!  "max_output_bytes":...},"tile_size":256}                 -> line-JSON `tile` frames then `done`
//! ```
//!
//! Failures reply `{"schema_version":1,"error":"..."}` and keep the process alive so the host
//! supervisor can reuse it. This binary is never linked into `peekaboo-core`, `peekaboo-gui`
//! or `peekaboo-mcp`; it is built and installed as an opt-in local pack by
//! `packs/codec/build.sh`.

mod psd;
mod svg;

use std::fs;
use std::io::{BufRead, BufWriter, Cursor, Write};
use std::path::Path;

use serde::Deserialize;
use serde_json::{json, Value};

use crate::psd::{decode_psd, parse_header as parse_psd_header};
use crate::svg::{decode_svg, parse_header as parse_svg_header};

const SCHEMA_VERSION: u32 = 1;
const PACK_NAME: &str = "codec";
const PACK_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Default pixel budget for one decode (50 MP), matching heifer's recommended untrusted-input limit.
const DEFAULT_MAX_PIXELS: u64 = 50_000_000;
/// Hard cap on the `max_pixels` a request may ask for.
const HARD_MAX_PIXELS: u64 = 200_000_000;
/// Refuse to load inputs larger than this into memory.
const MAX_INPUT_BYTES: u64 = 512 * 1024 * 1024;
/// Default maximum edge of one streamed tile (FMT-02).
const DEFAULT_TILE_EDGE: u32 = 256;
/// Hard maximum edge of one streamed tile (FMT-02).
const HARD_TILE_EDGE: u32 = 1024;
/// Default cap on streamed RGBA tile bytes (128 MiB).
const DEFAULT_MAX_OUTPUT_BYTES: u64 = 128 * 1024 * 1024;
/// Default cap on decoded RGBA samples (256 MiB).
const DEFAULT_MAX_ALLOC_BYTES: u64 = 256 * 1024 * 1024;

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
    Psd,
    Psb,
    Svg,
}

impl Codec {
    fn name(self) -> &'static str {
        match self {
            Codec::Heic => "HEIC",
            Codec::Avif => "AVIF",
            Codec::Jxl => "JPEG XL",
            Codec::Psd => "PSD",
            Codec::Psb => "PSB",
            Codec::Svg => "SVG",
        }
    }
}

/// Detect the codec family from the first header bytes (ISO-BMFF `ftyp` brands, JPEG XL
/// or the `8BPS` Photoshop signature).
fn detect(bytes: &[u8]) -> Option<Codec> {
    if bytes.starts_with(&JXL_CONTAINER_SIGNATURE) || bytes.starts_with(&[0xFF, 0x0A]) {
        return Some(Codec::Jxl);
    }
    if bytes.starts_with(&[0x1F, 0x8B]) {
        return Some(Codec::Svg);
    }
    if String::from_utf8_lossy(&bytes[..bytes.len().min(256)])
        .to_ascii_lowercase()
        .contains("<svg")
    {
        return Some(Codec::Svg);
    }
    if bytes.starts_with(b"8BPS") && bytes.len() >= 6 {
        return match u16::from_be_bytes([bytes[4], bytes[5]]) {
            1 => Some(Codec::Psd),
            2 => Some(Codec::Psb),
            _ => None,
        };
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
#[derive(Debug)]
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

/// Minimal RFC 4648 base64 encoder (no extra crate dependency in the sidecar).
fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.as_chunks::<3>().0 {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push(TABLE[(n & 63) as usize] as char);
    }
    let rem = bytes.as_chunks::<3>().1;
    match rem.len() {
        1 => {
            let n = u32::from(rem[0]) << 16;
            out.push(TABLE[((n >> 18) & 63) as usize] as char);
            out.push(TABLE[((n >> 12) & 63) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = (u32::from(rem[0]) << 16) | (u32::from(rem[1]) << 8);
            out.push(TABLE[((n >> 18) & 63) as usize] as char);
            out.push(TABLE[((n >> 12) & 63) as usize] as char);
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

/// Normalise decoded samples to RGBA8 so every tile is a fixed 4-channel layout.
fn to_rgba8(decoded: &Decoded) -> Result<Vec<u8>, String> {
    let channels: usize = match decoded.color {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        other => return Err(format!("unsupported PNG color type for tiles: {other:?}")),
    };
    let expected = decoded.width as usize * decoded.height as usize * channels;
    if decoded.samples.len() != expected {
        return Err(format!(
            "decoded sample count {} does not match {}x{}x{channels}",
            decoded.samples.len(),
            decoded.width,
            decoded.height
        ));
    }
    let mut rgba = Vec::with_capacity(decoded.width as usize * decoded.height as usize * 4);
    if channels == 4 {
        return Ok(decoded.samples.clone());
    }
    for i in 0..(decoded.width as usize * decoded.height as usize) {
        let base = i * channels;
        match channels {
            1 => {
                let v = decoded.samples[base];
                rgba.extend_from_slice(&[v, v, v, 255]);
            }
            2 => {
                let v = decoded.samples[base];
                rgba.extend_from_slice(&[v, v, v, decoded.samples[base + 1]]);
            }
            3 => {
                rgba.extend_from_slice(&decoded.samples[base..base + 3]);
                rgba.push(255);
            }
            _ => unreachable!(),
        }
    }
    Ok(rgba)
}

/// Capability handshake (FMT-02): formats, region/scaled/tile support, version and
/// licence/patent isolation metadata for the host's M4-04 lifecycle accounting.
fn capabilities() -> Value {
    json!({
        "schema_version": SCHEMA_VERSION,
        "op": "capabilities",
        "pong": true,
        "pack": PACK_NAME,
        "version": PACK_VERSION,
        "formats": ["HEIC", "AVIF", "JPEG XL", "PSD", "PSB", "SVG"],
        "decoders": ["HEIC", "AVIF", "JPEG XL", "PSD", "PSB", "SVG"],
        "region_decode": true,
        "scaled_decode": true,
        "tile_stream": true,
        "max_pixels": DEFAULT_MAX_PIXELS,
        "max_alloc_bytes": DEFAULT_MAX_ALLOC_BYTES,
        "max_output_bytes": DEFAULT_MAX_OUTPUT_BYTES,
        "max_tile_edge": HARD_TILE_EDGE,
        "licence": "Apache-2.0",
        "patent_note": "HEIC/AVIF are patent-encumbered; heifer grants no patent rights. JPEG XL via jxl-oxide has no known patent pool. PSD/PSB is a pure-Rust merged-composite preview (no layer, text or full PSD editing); SVG/SVGZ is a static resvg raster preview with scripts, external resources and network disabled. No codec code is linked into the viewer.",
    })
}

/// One streamed region/scaled decode producing bounded RGBA8 base64 tile lines.
/// The host never allocates a full frame; every tile is at most `tile_size` on a side.
fn decode_region_lines(request: &Request) -> Result<Vec<String>, String> {
    let path = request
        .path
        .as_deref()
        .ok_or_else(|| "missing field `path`".to_owned())?;
    let region = request
        .region
        .as_ref()
        .ok_or_else(|| "decode_region requires `region`".to_owned())?;
    if region.w == 0 || region.h == 0 {
        return Err("region width and height must be >= 1".to_owned());
    }
    let limits = request.limits.as_ref();
    let max_pixels = limits
        .and_then(|l| l.max_pixels)
        .unwrap_or(DEFAULT_MAX_PIXELS);
    if max_pixels == 0 || max_pixels > HARD_MAX_PIXELS {
        return Err(format!("`max_pixels` must be between 1 and {HARD_MAX_PIXELS}"));
    }
    let max_alloc_bytes = limits
        .and_then(|l| l.max_alloc_bytes)
        .unwrap_or(DEFAULT_MAX_ALLOC_BYTES);
    let max_output_bytes = limits
        .and_then(|l| l.max_output_bytes)
        .unwrap_or(DEFAULT_MAX_OUTPUT_BYTES);
    let tile_size = request.tile_size.unwrap_or(DEFAULT_TILE_EDGE);
    if tile_size == 0 || tile_size > HARD_TILE_EDGE {
        return Err(format!("`tile_size` must be between 1 and {HARD_TILE_EDGE}"));
    }
    let format = request.format.as_deref().unwrap_or("rgba8");
    if format != "rgba8" {
        return Err(format!("unsupported tile format '{format}' (expected rgba8)"));
    }
    let bytes = read_input(Path::new(path))?;
    let codec = detect(&bytes).ok_or_else(|| {
        "unsupported format: this pack decodes HEIC, AVIF, JPEG XL, PSD, PSB and SVG only".to_owned()
    })?;
    let decoded = match codec {
        Codec::Heic | Codec::Avif => decode_heif(&bytes, max_pixels)?,
        Codec::Jxl => decode_jxl(&bytes, max_pixels)?,
        Codec::Psd | Codec::Psb => decode_psd(&bytes, max_pixels, max_alloc_bytes)?,
        Codec::Svg => decode_svg(&bytes, max_pixels, max_alloc_bytes)?,
    };
    let full_rgba = to_rgba8(&decoded)?;
    if full_rgba.len() as u64 > max_alloc_bytes {
        return Err(format!(
            "decoded RGBA {} bytes exceeds max_alloc_bytes {max_alloc_bytes}",
            full_rgba.len()
        ));
    }
    let src_w = decoded.width as usize;
    let src_h = decoded.height as usize;
    let end_x = region.x as usize + region.w as usize;
    let end_y = region.y as usize + region.h as usize;
    if end_x > src_w || end_y > src_h {
        return Err(format!(
            "region {}+{}x{}+{} is outside the {src_w}x{src_h} source",
            region.x, region.y, region.w, region.h
        ));
    }
    let (out_w, out_h) = match &request.target {
        Some(target) => {
            if target.width == 0 || target.height == 0 {
                return Err("target width and height must be >= 1".to_owned());
            }
            (target.width as usize, target.height as usize)
        }
        None => (region.w as usize, region.h as usize),
    };
    let scaled_bytes = out_w as u64 * out_h as u64 * 4;
    if scaled_bytes > max_alloc_bytes {
        return Err(format!(
            "target {out_w}x{out_h} RGBA ({scaled_bytes} bytes) exceeds max_alloc_bytes {max_alloc_bytes}"
        ));
    }
    if scaled_bytes > max_output_bytes {
        return Err(format!(
            "target {out_w}x{out_h} RGBA ({scaled_bytes} bytes) exceeds max_output_bytes {max_output_bytes}"
        ));
    }
    // Crop and nearest-neighbour scale into a single bounded RGBA buffer.
    let mut cropped = Vec::with_capacity(scaled_bytes as usize);
    for y in 0..out_h {
        let sy = region.y as usize + (y * region.h as usize / out_h);
        for x in 0..out_w {
            let sx = region.x as usize + (x * region.w as usize / out_w);
            let start = (sy * src_w + sx) * 4;
            cropped.extend_from_slice(&full_rgba[start..start + 4]);
        }
    }
    let started = std::time::Instant::now();
    let mut lines = Vec::new();
    let tile_edge = tile_size as usize;
    let mut tiles = 0_usize;
    for ty in (0..out_h).step_by(tile_edge) {
        let th = (out_h - ty).min(tile_edge);
        for tx in (0..out_w).step_by(tile_edge) {
            let tw = (out_w - tx).min(tile_edge);
            let mut tile = Vec::with_capacity(tw * th * 4);
            for row in 0..th {
                let start = ((ty + row) * out_w + tx) * 4;
                tile.extend_from_slice(&cropped[start..start + tw * 4]);
            }
            lines.push(
                json!({
                    "schema_version": SCHEMA_VERSION,
                    "event": "tile",
                    "pack": PACK_NAME,
                    "x": tx,
                    "y": ty,
                    "width": tw,
                    "height": th,
                    "channels": 4,
                    "encoding": "base64",
                    "data": base64_encode(&tile),
                })
                .to_string(),
            );
            tiles += 1;
        }
    }
    lines.push(
        json!({
            "schema_version": SCHEMA_VERSION,
            "event": "done",
            "pack": PACK_NAME,
            "width": out_w,
            "height": out_h,
            "tiles": tiles,
            "wall_ms": started.elapsed().as_millis(),
        })
        .to_string(),
    );
    Ok(lines)
}

#[derive(Debug, Deserialize)]
struct Region {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

#[derive(Debug, Deserialize)]
struct TargetSize {
    width: u32,
    height: u32,
}

#[derive(Debug, Deserialize)]
struct DecodeLimitsRequest {
    #[serde(default)]
    max_alloc_bytes: Option<u64>,
    #[serde(default)]
    max_pixels: Option<u64>,
    #[serde(default)]
    max_output_bytes: Option<u64>,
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
    #[serde(default)]
    region: Option<Region>,
    #[serde(default)]
    target: Option<TargetSize>,
    #[serde(default)]
    limits: Option<DecodeLimitsRequest>,
    #[serde(default)]
    tile_size: Option<u32>,
    #[serde(default)]
    format: Option<String>,
}

fn handle(request: &Request) -> Result<Value, String> {
    match request.op.as_str() {
        "ping" => Ok(capabilities()),
        "capabilities" => Ok(capabilities()),
        "info" => {
            let path = request
                .path
                .as_deref()
                .ok_or_else(|| "missing field `path`".to_owned())?;
            let bytes = read_input(Path::new(path))?;
            let codec = detect(&bytes).ok_or_else(|| {
                "unsupported format: this pack decodes HEIC, AVIF, JPEG XL, PSD and PSB only".to_owned()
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
                Codec::Psd | Codec::Psb => {
                    let header = parse_psd_header(&bytes)?;
                    (header.width, header.height)
                }
                Codec::Svg => {
                    let header = parse_svg_header(&bytes)?;
                    (header.width, header.height)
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
                "unsupported format: this pack decodes HEIC, AVIF, JPEG XL, PSD and PSB only".to_owned()
            })?;
            let decoded = match codec {
                Codec::Heic | Codec::Avif => decode_heif(&bytes, max_pixels)?,
                Codec::Jxl => decode_jxl(&bytes, max_pixels)?,
                Codec::Psd | Codec::Psb => {
                    decode_psd(&bytes, max_pixels, DEFAULT_MAX_ALLOC_BYTES)?
                }
                Codec::Svg => decode_svg(&bytes, max_pixels, DEFAULT_MAX_ALLOC_BYTES)?,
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
        "decode_region" => {
            // Validation happens before streaming; `respond_lines` handles the tile frames.
            let _ = decode_region_lines(request)?;
            Ok(json!({"schema_version": SCHEMA_VERSION, "op": "decode_region"}))
        }
        other => Err(format!(
            "unknown op `{other}` (expected ping, capabilities, info, decode or decode_region)"
        )),
    }
}

/// Run one request line through the protocol, turning every failure into an error object.
#[cfg(test)]
fn respond(line: &str) -> Value {
    respond_lines(line)
        .last()
        .and_then(|line| serde_json::from_str(line).ok())
        .unwrap_or_else(|| json!({"schema_version": SCHEMA_VERSION, "error": "empty reply"}))
}

/// Run one request line, returning one JSON line for simple ops or a stream of
/// `tile` lines followed by `done` for `decode_region`.
fn respond_lines(line: &str) -> Vec<String> {
    let request = match serde_json::from_str::<Request>(line) {
        Ok(request) => request,
        Err(err) => {
            return vec![json!({
                "schema_version": SCHEMA_VERSION,
                "pack": PACK_NAME,
                "error": format!("invalid request: {err}")
            })
            .to_string()];
        }
    };
    if request.op == "decode_region" {
        return match decode_region_lines(&request) {
            Ok(lines) => lines,
            Err(err) => vec![json!({
                "schema_version": SCHEMA_VERSION,
                "pack": PACK_NAME,
                "event": "error",
                "error": err
            })
            .to_string()],
        };
    }
    let value = match handle(&request) {
        Ok(value) => value,
        Err(err) => json!({"schema_version": SCHEMA_VERSION, "pack": PACK_NAME, "error": err}),
    };
    vec![value.to_string()]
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
        for reply in respond_lines(line) {
            if writeln!(out, "{reply}").is_err() || out.flush().is_err() {
                break;
            }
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
    fn detect_heic_avif_jxl_psd_psb_and_svg_headers() {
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
        assert_eq!(detect(include_bytes!("../testdata/tiny.psd")), Some(Codec::Psd));
        assert_eq!(detect(include_bytes!("../testdata/tiny.psb")), Some(Codec::Psb));
        assert_eq!(detect(b"8BPS\x00\x03"), None);
        assert_eq!(detect(include_bytes!("../testdata/shapes.svg")), Some(Codec::Svg));
        assert_eq!(detect(include_bytes!("../testdata/shapes.svgz")), Some(Codec::Svg));
        assert_eq!(detect(b"not an image at all"), None);
        assert_eq!(detect(&[]), None);
    }

    #[test]
    fn ping_reports_the_pack_and_decoders() {
        let reply = respond(r#"{"op":"ping"}"#);
        assert_eq!(reply["schema_version"], 1);
        assert_eq!(reply["pong"], true);
        assert_eq!(reply["pack"], "codec");
        assert_eq!(reply["decoders"].as_array().unwrap().len(), 6);
    }

    #[test]
    fn capabilities_handshake_advertises_formats_region_scaled_and_licence() {
        let reply = respond(r#"{"op":"capabilities"}"#);
        assert_eq!(reply["schema_version"], 1);
        assert_eq!(reply["pack"], "codec");
        assert_eq!(reply["version"], PACK_VERSION);
        assert_eq!(
            reply["formats"],
            json!(["HEIC", "AVIF", "JPEG XL", "PSD", "PSB", "SVG"])
        );
        assert_eq!(reply["region_decode"], true);
        assert_eq!(reply["scaled_decode"], true);
        assert_eq!(reply["tile_stream"], true);
        assert_eq!(reply["max_pixels"], DEFAULT_MAX_PIXELS);
        assert_eq!(reply["max_tile_edge"], HARD_TILE_EDGE);
        assert!(reply["patent_note"].as_str().unwrap().contains("patent"));
        assert_eq!(reply["licence"], "Apache-2.0");
    }

    fn base64_decode(text: &str) -> Vec<u8> {
        let table = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let clean: Vec<u8> = text
            .bytes()
            .filter(|b| *b != b'=' && !b.is_ascii_whitespace())
            .collect();
        let mut out = Vec::new();
        for chunk in clean.as_chunks::<4>().0 {
            let n = (table.iter().position(|&b| b == chunk[0]).unwrap() as u32) << 18
                | (table.iter().position(|&b| b == chunk[1]).unwrap() as u32) << 12
                | (table.iter().position(|&b| b == chunk[2]).unwrap() as u32) << 6
                | (table.iter().position(|&b| b == chunk[3]).unwrap() as u32);
            out.push((n >> 16) as u8);
            out.push((n >> 8) as u8);
            out.push(n as u8);
        }
        let rem = clean.as_chunks::<4>().1;
        if rem.len() == 2 {
            let n = (table.iter().position(|&b| b == rem[0]).unwrap() as u32) << 18
                | (table.iter().position(|&b| b == rem[1]).unwrap() as u32) << 12;
            out.push((n >> 16) as u8);
        } else if rem.len() == 3 {
            let n = (table.iter().position(|&b| b == rem[0]).unwrap() as u32) << 18
                | (table.iter().position(|&b| b == rem[1]).unwrap() as u32) << 12
                | (table.iter().position(|&b| b == rem[2]).unwrap() as u32) << 6;
            out.push((n >> 16) as u8);
            out.push((n >> 8) as u8);
        }
        out
    }

    #[test]
    fn decode_region_streams_bounded_rgba8_tiles_without_full_frame_in_host() {
        let dir = temp_dir("region");
        let jxl = dir.join("tiny.jxl");
        fs::write(&jxl, include_bytes!("../testdata/tiny.jxl")).unwrap();
        let line = json!({
            "op": "decode_region",
            "path": jxl.to_string_lossy(),
            "region": {"x": 0, "y": 0, "w": 16, "h": 12},
            "target": {"width": 8, "height": 6},
            "tile_size": 4,
            "limits": {"max_alloc_bytes": 1024 * 1024, "max_pixels": 1000, "max_output_bytes": 1024 * 1024}
        })
        .to_string();
        let lines = respond_lines(&line);
        let done: Value = serde_json::from_str(lines.last().unwrap()).unwrap();
        assert_eq!(done["event"], "done");
        assert_eq!(done["width"], 8);
        assert_eq!(done["height"], 6);
        assert_eq!(done["tiles"], 4);
        let first: Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(first["event"], "tile");
        assert_eq!(first["encoding"], "base64");
        assert_eq!(first["channels"], 4);
        assert_eq!(first["width"], 4);
        assert_eq!(first["height"], 4);
        let pixels = base64_decode(first["data"].as_str().unwrap());
        assert_eq!(pixels.len(), 4 * 4 * 4);
        // Lossless JXL fixture is uniform [200, 40, 60, 255].
        assert_eq!(&pixels[..4], &[200, 40, 60, 255]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn decode_region_rejects_bad_region_and_limits_before_emitting_tiles() {
        let dir = temp_dir("region-bad");
        let jxl = dir.join("tiny.jxl");
        fs::write(&jxl, include_bytes!("../testdata/tiny.jxl")).unwrap();
        for (region, limits, expected) in [
            (
                json!({"x": 10, "y": 0, "w": 16, "h": 12}),
                json!({}),
                "outside",
            ),
            (
                json!({"x": 0, "y": 0, "w": 0, "h": 4}),
                json!({}),
                ">= 1",
            ),
            (
                json!({"x": 0, "y": 0, "w": 16, "h": 12}),
                json!({"max_output_bytes": 8}),
                "max_output_bytes",
            ),
            (
                json!({"x": 0, "y": 0, "w": 16, "h": 12}),
                json!({"max_alloc_bytes": 8}),
                "max_alloc_bytes",
            ),
        ] {
            let line = json!({
                "op": "decode_region",
                "path": jxl.to_string_lossy(),
                "region": region,
                "limits": limits,
            })
            .to_string();
            let lines = respond_lines(&line);
            assert_eq!(lines.len(), 1, "no partial tiles on error");
            let err: Value = serde_json::from_str(&lines[0]).unwrap();
            assert_eq!(err["pack"], "codec");
            assert!(
                err["error"].as_str().unwrap().contains(expected),
                "expected '{expected}' in {err}"
            );
        }
        fs::remove_dir_all(&dir).unwrap();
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

    fn assert_rgb_composite(decoded: &Decoded) {
        assert_eq!(decoded.width, 4);
        assert_eq!(decoded.height, 3);
        assert_eq!(decoded.color, png::ColorType::Rgb);
        assert_eq!(decoded.samples.len(), 4 * 3 * 3);
        for y in 0..3usize {
            for x in 0..4usize {
                let i = (y * 4 + x) * 3;
                assert_eq!(decoded.samples[i], 20 + x as u8 * 40, "R at {x},{y}");
                assert_eq!(decoded.samples[i + 1], 30 + y as u8 * 60, "G at {x},{y}");
                assert_eq!(decoded.samples[i + 2], 200 - x as u8 * 10, "B at {x},{y}");
            }
        }
    }

    #[test]
    fn psd_fixtures_decode_rgb_raw_rle_zip_and_prediction() {
        for fixture in [
            include_bytes!("../testdata/tiny.psd").as_slice(),
            include_bytes!("../testdata/tiny-zip.psd").as_slice(),
            include_bytes!("../testdata/tiny-pred.psd").as_slice(),
        ] {
            let decoded = decode_psd(fixture, DEFAULT_MAX_PIXELS, DEFAULT_MAX_ALLOC_BYTES).unwrap();
            assert_rgb_composite(&decoded);
        }
    }

    #[test]
    fn psb_fixtures_decode_16bit_grayscale_and_8bit_rgba_rle() {
        let gray = decode_psd(
            include_bytes!("../testdata/tiny.psb"),
            DEFAULT_MAX_PIXELS,
            DEFAULT_MAX_ALLOC_BYTES,
        )
        .unwrap();
        assert_eq!(gray.width, 4);
        assert_eq!(gray.height, 3);
        assert_eq!(gray.color, png::ColorType::Grayscale);
        assert_eq!(gray.samples.len(), 12);
        for y in 0..3usize {
            for x in 0..4usize {
                let expected = ((0x1000 + y * 0x2000 + x * 0x0300) & 0xFFFF) >> 8;
                assert_eq!(gray.samples[y * 4 + x], expected as u8, "gray at {x},{y}");
            }
        }

        let rgba = decode_psd(
            include_bytes!("../testdata/tiny-rgba.psb"),
            DEFAULT_MAX_PIXELS,
            DEFAULT_MAX_ALLOC_BYTES,
        )
        .unwrap();
        assert_eq!(rgba.color, png::ColorType::Rgba);
        assert_eq!(rgba.samples.len(), 4 * 3 * 4);
        for y in 0..3usize {
            for x in 0..4usize {
                let i = (y * 4 + x) * 4;
                assert_eq!(rgba.samples[i], 20 + x as u8 * 40);
                assert_eq!(rgba.samples[i + 1], 30 + y as u8 * 60);
                assert_eq!(rgba.samples[i + 2], 200 - x as u8 * 10);
                assert_eq!(rgba.samples[i + 3], [255, 128, 64, 32][x]);
            }
        }
    }

    #[test]
    fn psd_unsupported_modes_and_oversized_dimensions_return_structured_errors() {
        let mode = decode_psd(
            include_bytes!("../testdata/unsupported-mode.psd"),
            DEFAULT_MAX_PIXELS,
            DEFAULT_MAX_ALLOC_BYTES,
        )
        .unwrap_err();
        assert!(mode.contains("unsupported PSD/PSB colour mode"), "{mode}");

        let limit = decode_psd(
            include_bytes!("../testdata/oversized.psd"),
            DEFAULT_MAX_PIXELS,
            DEFAULT_MAX_ALLOC_BYTES,
        )
        .unwrap_err();
        assert!(limit.contains("above the max_pixels limit"), "{limit}");

        let alloc = decode_psd(
            include_bytes!("../testdata/tiny.psd"),
            1000,
            16,
        )
        .unwrap_err();
        assert!(alloc.contains("max_alloc_bytes"), "{alloc}");

        let truncated = decode_psd(b"8BPS\x00\x01", DEFAULT_MAX_PIXELS, DEFAULT_MAX_ALLOC_BYTES)
            .unwrap_err();
        assert!(truncated.contains("truncated"), "{truncated}");
    }

    #[test]
    fn psd_protocol_info_decode_and_region_stream_work_end_to_end() {
        let dir = temp_dir("psd");
        let src = dir.join("tiny.psd");
        fs::write(&src, include_bytes!("../testdata/tiny.psd")).unwrap();
        let path = src.to_string_lossy();

        let info = respond(&json!({"op": "info", "path": path}).to_string());
        assert_eq!(info["error"], Value::Null);
        assert_eq!(info["format"], "PSD");
        assert_eq!(info["width"], 4);
        assert_eq!(info["height"], 3);

        let out = dir.join("tiny.png");
        let decoded = respond(
            &json!({
                "op": "decode",
                "path": path,
                "out": out.to_string_lossy(),
            })
            .to_string(),
        );
        assert_eq!(decoded["error"], Value::Null, "{decoded}");
        assert_eq!(decoded["format"], "PSD");
        assert_eq!(decoded["color_type"], "rgb");
        let png = fs::read(&out).unwrap();
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));

        let line = json!({
            "op": "decode_region",
            "path": path,
            "region": {"x": 1, "y": 0, "w": 2, "h": 2},
            "tile_size": 4,
        })
        .to_string();
        let lines = respond_lines(&line);
        let done: Value = serde_json::from_str(lines.last().unwrap()).unwrap();
        assert_eq!(done["event"], "done", "{done}");
        assert_eq!(done["width"], 2);
        assert_eq!(done["height"], 2);
        let first: Value = serde_json::from_str(&lines[0]).unwrap();
        let pixels = base64_decode(first["data"].as_str().unwrap());
        assert_eq!(pixels.len(), 2 * 2 * 4);
        assert_eq!(&pixels[..4], &[60, 30, 190, 255]);
        assert_eq!(&pixels[4..8], &[100, 30, 180, 255]);
        fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn svg_fixtures_render_basic_shapes_and_svgz_identically() {
        let plain = decode_svg(
            include_bytes!("../testdata/shapes.svg"),
            DEFAULT_MAX_PIXELS,
            DEFAULT_MAX_ALLOC_BYTES,
        )
        .unwrap();
        let gz = decode_svg(
            include_bytes!("../testdata/shapes.svgz"),
            DEFAULT_MAX_PIXELS,
            DEFAULT_MAX_ALLOC_BYTES,
        )
        .unwrap();
        assert_eq!(plain.width, 8);
        assert_eq!(plain.height, 6);
        assert_eq!(plain.color, png::ColorType::Rgba);
        assert_eq!(plain.samples, gz.samples);
        assert_eq!(plain.samples.len(), 8 * 6 * 4);
        // Red rectangle on the left, blue circle on the right.
        assert_eq!(&plain.samples[0..4], &[255, 0, 0, 255]);
        assert_eq!(&plain.samples[(3 * 8 + 6) * 4..(3 * 8 + 6) * 4 + 4], &[0, 0, 255, 255]);

        let header = crate::svg::parse_header(include_bytes!("../testdata/shapes.svgz")).unwrap();
        assert_eq!((header.width, header.height, header.svgz), (8, 6, true));
    }

    #[test]
    fn svg_text_fixture_renders_with_system_font_fallback() {
        let decoded = decode_svg(
            include_bytes!("../testdata/text.svg"),
            DEFAULT_MAX_PIXELS,
            DEFAULT_MAX_ALLOC_BYTES,
        )
        .unwrap();
        assert_eq!((decoded.width, decoded.height), (24, 12));
        assert_eq!(decoded.samples.len(), 24 * 12 * 4);
        // White background is present; glyph pixels depend on installed system fonts.
        // A fontless host (for example an Ubuntu CI runner without font packages) omits
        // glyphs under the documented no-download font policy rather than failing.
        assert_eq!(&decoded.samples[0..4], &[255, 255, 255, 255]);
        if crate::svg::has_system_fonts() {
            assert!(
                decoded.samples.as_chunks::<4>().0.iter().any(|px| px[0] < 200),
                "sans-serif text should rasterise with a system font (or fallback)"
            );
        } else {
            assert!(
                decoded.samples.as_chunks::<4>().0.iter().all(|px| px[0] == 255),
                "fontless host must omit glyphs without downloading a font"
            );
        }
    }

    #[test]
    fn svg_rejects_scripts_bombs_malformed_and_oversized_documents() {
        let err = decode_svg(
            include_bytes!("../testdata/script.svg"),
            DEFAULT_MAX_PIXELS,
            DEFAULT_MAX_ALLOC_BYTES,
        )
        .unwrap_err();
        assert!(err.contains("<script>"), "{err}");

        let err = decode_svg(
            include_bytes!("../testdata/malformed.svg"),
            DEFAULT_MAX_PIXELS,
            DEFAULT_MAX_ALLOC_BYTES,
        )
        .unwrap_err();
        assert!(err.contains("SVG parse failed"), "{err}");

        let err = decode_svg(
            include_bytes!("../testdata/oversized.svg"),
            DEFAULT_MAX_PIXELS,
            DEFAULT_MAX_ALLOC_BYTES,
        )
        .unwrap_err();
        assert!(err.contains("max_pixels"), "{err}");

        let huge = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8\" height=\"8\"><!--{}--></svg>",
            "x".repeat(2 * 1024 * 1024)
        );
        let err = decode_svg(huge.as_bytes(), DEFAULT_MAX_PIXELS, DEFAULT_MAX_ALLOC_BYTES)
            .unwrap_err();
        assert!(err.contains("input ceiling"), "{err}");

        let err = decode_svg(
            include_bytes!("../testdata/shapes.svg"),
            16,
            DEFAULT_MAX_ALLOC_BYTES,
        )
        .unwrap_err();
        assert!(err.contains("max_pixels"), "{err}");

        let err = decode_svg(
            include_bytes!("../testdata/shapes.svg"),
            DEFAULT_MAX_PIXELS,
            64,
        )
        .unwrap_err();
        assert!(err.contains("max_alloc_bytes"), "{err}");
    }

    #[test]
    fn svg_external_href_is_ignored_without_network() {
        let decoded = decode_svg(
            include_bytes!("../testdata/external.svg"),
            DEFAULT_MAX_PIXELS,
            DEFAULT_MAX_ALLOC_BYTES,
        )
        .unwrap();
        assert_eq!((decoded.width, decoded.height), (6, 4));
        assert_eq!(&decoded.samples[0..4], &[0, 255, 0, 255]);
        assert_eq!(&decoded.samples[(3 * 6 + 5) * 4..(3 * 6 + 5) * 4 + 4], &[0, 0, 0, 0]);
    }

    #[test]
    fn svg_protocol_info_decode_and_region_stream_work_end_to_end() {
        let dir = temp_dir("svg");
        let src = dir.join("shapes.svg");
        fs::write(&src, include_bytes!("../testdata/shapes.svg")).unwrap();
        let path = src.to_string_lossy();

        let info = respond(&json!({"op": "info", "path": path}).to_string());
        assert_eq!(info["error"], Value::Null, "{info}");
        assert_eq!(info["format"], "SVG");
        assert_eq!(info["width"], 8);
        assert_eq!(info["height"], 6);

        let out = dir.join("shapes.png");
        let decoded = respond(
            &json!({
                "op": "decode",
                "path": path,
                "out": out.to_string_lossy(),
            })
            .to_string(),
        );
        assert_eq!(decoded["error"], Value::Null, "{decoded}");
        assert_eq!(decoded["format"], "SVG");
        assert_eq!(decoded["color_type"], "rgba");
        let png = fs::read(&out).unwrap();
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));

        let line = json!({
            "op": "decode_region",
            "path": path,
            "region": {"x": 0, "y": 0, "w": 4, "h": 2},
            "tile_size": 4,
        })
        .to_string();
        let lines = respond_lines(&line);
        let done: Value = serde_json::from_str(lines.last().unwrap()).unwrap();
        assert_eq!(done["event"], "done", "{done}");
        assert_eq!(done["width"], 4);
        assert_eq!(done["height"], 2);
        let first: Value = serde_json::from_str(&lines[0]).unwrap();
        let pixels = base64_decode(first["data"].as_str().unwrap());
        assert_eq!(pixels.len(), 4 * 2 * 4);
        assert_eq!(&pixels[..4], &[255, 0, 0, 255]);
        fs::remove_dir_all(&dir).unwrap();
    }

}
