//! Static SVG / SVGZ raster preview through `resvg` / `usvg` (FMT-06).
//!
//! Security policy (applies to every `info`, `decode` and `decode_region` request):
//! - static SVG only: `<script>` elements are rejected with a structured error;
//! - `resources_dir` is `None` and both `image_href` resolvers return `None`, so no external
//!   file, data URL or network resource is ever loaded;
//! - `usvg` has no network stack; fonts come exclusively from the local system font database
//!   (`fontdb::load_system_fonts`). A missing family falls back to the system serif/default font
//!   and missing glyphs are omitted — no font is downloaded or embedded;
//! - raw SVG documents are capped at 2 MiB, SVGZ at 512 KiB compressed / 8 MiB decompressed,
//!   and the raster dimensions are checked against `max_pixels` and `max_alloc_bytes` before
//!   any pixmap allocation.

use std::io::Read;

use flate2::read::GzDecoder;
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg;

use crate::Decoded;

/// Maximum raw SVG XML size (2 MiB).
pub const MAX_SVG_BYTES: u64 = 2 * 1024 * 1024;
/// Maximum gzip-compressed SVGZ input size (512 KiB).
const MAX_SVGZ_BYTES: u64 = 512 * 1024;
/// Maximum decompressed SVGZ XML size (8 MiB).
const MAX_SVGZ_XML_BYTES: u64 = 8 * 1024 * 1024;

/// Parsed SVG document header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SvgHeader {
    pub width: u32,
    pub height: u32,
    pub svgz: bool,
}

fn is_gzip(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0x1F, 0x8B])
}

/// Inflate an SVGZ payload with a hard decompressed ceiling.
fn inflate_svgz(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut decoder = GzDecoder::new(bytes);
    let mut xml = Vec::new();
    decoder
        .by_ref()
        .take(MAX_SVGZ_XML_BYTES.saturating_add(1))
        .read_to_end(&mut xml)
        .map_err(|err| format!("SVGZ decompression failed: {err}"))?;
    if xml.len() as u64 > MAX_SVGZ_XML_BYTES {
        return Err(format!(
            "SVGZ expands to more than {MAX_SVGZ_XML_BYTES} bytes (decompression bomb rejected)"
        ));
    }
    Ok(xml)
}

fn xml_bytes(bytes: &[u8]) -> Result<(Vec<u8>, bool), String> {
    let svgz = is_gzip(bytes);
    let limit = if svgz { MAX_SVGZ_BYTES } else { MAX_SVG_BYTES };
    if bytes.len() as u64 > limit {
        return Err(format!(
            "SVG document is {} bytes, above the {limit} byte input ceiling",
            bytes.len()
        ));
    }
    let xml = if svgz { inflate_svgz(bytes)? } else { bytes.to_vec() };
    Ok((xml, svgz))
}

fn check_static_svg(xml: &[u8]) -> Result<(), String> {
    let text = String::from_utf8_lossy(xml).to_ascii_lowercase();
    if !text.contains("<svg") {
        return Err("unsupported format: not an SVG document".into());
    }
    if text.contains("<script") {
        return Err("unsafe SVG: <script> elements are disabled in static raster preview".into());
    }
    Ok(())
}

/// Build a locked-down `usvg` parse option set: no resources, no external fetches.
fn parse_options(load_fonts: bool) -> usvg::Options<'static> {
    let mut opt = usvg::Options::default();
    opt.resources_dir = None;
    opt.image_href_resolver = usvg::ImageHrefResolver {
        resolve_data: Box::new(|_mime, _data, _opt| None),
        resolve_string: Box::new(|_href, _opt| None),
    };
    if load_fonts {
        opt.fontdb_mut().load_system_fonts();
    }
    opt
}

fn parse_tree(xml: &[u8], load_fonts: bool) -> Result<usvg::Tree, String> {
    check_static_svg(xml)?;
    usvg::Tree::from_data(xml, &parse_options(load_fonts))
        .map_err(|err| format!("SVG parse failed: {err}"))
}

/// Whether the local system font database can resolve a generic SVG family
/// (`sans-serif` / `serif`), matching `usvg`'s default font selector.
/// Fontless hosts omit glyphs rather than downloading or embedding a font.
pub fn has_system_fonts() -> bool {
    let mut opt = usvg::Options::default();
    opt.fontdb_mut().load_system_fonts();
    let families = [usvg::fontdb::Family::SansSerif, usvg::fontdb::Family::Serif];
    opt.fontdb
        .query(&usvg::fontdb::Query {
            families: &families,
            ..Default::default()
        })
        .is_some()
}

/// Read the declared raster dimensions without rendering (for `info`).
pub fn parse_header(bytes: &[u8]) -> Result<SvgHeader, String> {
    let (xml, svgz) = xml_bytes(bytes)?;
    let tree = parse_tree(&xml, false)?;
    let size = tree.size();
    let width = size.width().ceil() as u32;
    let height = size.height().ceil() as u32;
    if width == 0 || height == 0 {
        return Err("SVG has zero raster width or height".into());
    }
    Ok(SvgHeader {
        width,
        height,
        svgz,
    })
}

/// Render a static SVG/SVGZ document to a bounded 8-bit RGBA PNG raster.
pub fn decode_svg(bytes: &[u8], max_pixels: u64, max_alloc_bytes: u64) -> Result<Decoded, String> {
    let (xml, _) = xml_bytes(bytes)?;
    let tree = parse_tree(&xml, true)?;
    let size = tree.size().to_int_size();
    let width = size.width();
    let height = size.height();
    if width == 0 || height == 0 {
        return Err("SVG has zero raster width or height".into());
    }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > max_pixels {
        return Err(format!(
            "SVG raster is {width}x{height} ({pixels} pixels), above the max_pixels limit of {max_pixels}"
        ));
    }
    let rgba_bytes = pixels * 4;
    if rgba_bytes > max_alloc_bytes {
        return Err(format!(
            "SVG raster requires {rgba_bytes} RGBA bytes, above max_alloc_bytes {max_alloc_bytes}"
        ));
    }
    let mut pixmap = Pixmap::new(width, height)
        .ok_or_else(|| format!("SVG raster {width}x{height} cannot be allocated"))?;
    resvg::render(&tree, Transform::default(), &mut pixmap.as_mut());

    // `tiny-skia` stores premultiplied RGBA; PNG requires straight alpha.
    let mut samples = Vec::with_capacity(rgba_bytes as usize);
    for px in pixmap.data().as_chunks::<4>().0 {
        let a = u32::from(px[3]);
        if a == 0 {
            samples.extend_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 {
            samples.extend_from_slice(&px[..3]);
            samples.push(255);
        } else {
            let straight = |v: u8| ((u32::from(v) * 255 + a / 2) / a).min(255) as u8;
            samples.extend_from_slice(&[
                straight(px[0]),
                straight(px[1]),
                straight(px[2]),
                px[3],
            ]);
        }
    }
    Ok(Decoded {
        width,
        height,
        color: png::ColorType::Rgba,
        samples,
    })
}
