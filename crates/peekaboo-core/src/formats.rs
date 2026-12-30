//! Magic-number sniffing and a capability report for formats Peekaboo does not decode
//! in-process (HEIC, AVIF, JPEG XL, PSD/PSB, SVG/SVGZ and camera RAW).
//!
//! `peekaboo-core` decodes JPEG and PNG with its built-in decoders. Files from the optional
//! format families are recognised here from their header bytes so that every decode entry
//! point fails with a clear [`DecodeError::UnsupportedFormat`] naming the format and the
//! optional decoder routes, instead of a generic "failed to guess format" error. No decoder
//! is linked into this crate; see `docs/CODECS.md` for the selection rationale.

use std::io::Read;
use std::path::Path;

use serde::Serialize;

use crate::decode::DecodeError;

/// Number of leading bytes read when sniffing a file.
pub const SNIFF_BYTES: usize = 64;

/// One local install command for the `codec` pack on the host platform (FMT-01).
#[cfg(not(windows))]
macro_rules! codec_pack_install {
    () => {
        "bash packs/codec/build.sh"
    };
}

#[cfg(windows)]
macro_rules! codec_pack_install {
    () => {
        "powershell -File packs\\codec\\build.ps1"
    };
}

/// Optional pack that supplies HEIC, AVIF, JPEG XL, PSD/PSB and SVG/SVGZ (FMT-01 / FMT-05 / FMT-06).
pub const CODEC_PACK: &str = "codec";
/// Measured size of the complete `codec` pack (release sidecar, macOS arm64, FMT-01).
pub const CODEC_PACK_SIZE: &str = "6.08 MiB";
/// The single local install command for the `codec` pack on this host.
pub const CODEC_PACK_INSTALL: &str = codec_pack_install!();

/// Optional pack that provides a format family named in [`format_capabilities`].
pub fn pack_for_format(format: &str) -> Option<&'static str> {
    match format {
        "HEIC" | "AVIF" | "JPEG XL" | "PSD/PSB" | "SVG" => Some(CODEC_PACK),
        "RAW" => Some("raw"),
        _ => None,
    }
}

/// Why an optional format is unavailable: pack name, measured size and the single host install
/// command when a published pack exists. RAW names the planned pack without inventing a size or
/// command. Never suggests an automatic download or silent install.
pub fn pack_unavailable_reason(format: &str) -> String {
    match pack_for_format(format) {
        Some(CODEC_PACK) => format!(
            "codec pack '{CODEC_PACK}' is not installed ({CODEC_PACK_SIZE}); install it with `{CODEC_PACK_INSTALL}` (explicit, no download)"
        ),
        Some(pack) => format!(
            "codec pack '{pack}' is not installed (planned; no published build or size yet)"
        ),
        None => "no codec pack provides this format".to_string(),
    }
}

/// Format families that need an optional decoder (OS codec or sidecar pack).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OptionalFormat {
    /// HEIC / HEIF still images (HEVC-coded).
    Heic,
    /// AVIF still images (AV1-coded).
    Avif,
    /// JPEG XL (container or naked codestream).
    JpegXl,
    /// Adobe Photoshop PSD / PSB merged composite preview (FMT-05).
    Psd,
    /// Static SVG / gzip-compressed SVGZ raster preview (FMT-06).
    Svg,
    /// Camera RAW containers (CR2/CR3, NEF, ARW, DNG, RAF, RW2, ORF, ...).
    Raw,
}

impl OptionalFormat {
    /// Human- and JSON-facing format name.
    pub fn name(self) -> &'static str {
        match self {
            OptionalFormat::Heic => "HEIC",
            OptionalFormat::Avif => "AVIF",
            OptionalFormat::JpegXl => "JPEG XL",
            OptionalFormat::Psd => "PSD/PSB",
            OptionalFormat::Svg => "SVG",
            OptionalFormat::Raw => "RAW",
        }
    }

    /// Where a decoder can come from when this build does not have one: the required
    /// pack, its measured size and one install command for this host (FMT-01).
    pub fn hint(self) -> &'static str {
        match self {
            OptionalFormat::Heic => concat!(
                "HEIC/HEIF is not decoded by this build; install the optional 'codec' pack (6.08 MiB) with `",
                codec_pack_install!(),
                "`, or use an OS codec (macOS ImageIO; Windows HEIF Image Extension + HEVC Video Extensions)"
            ),
            OptionalFormat::Avif => concat!(
                "AVIF is not decoded by this build; install the optional 'codec' pack (6.08 MiB) with `",
                codec_pack_install!(),
                "`, or use an OS codec (macOS 13+ ImageIO; Windows HEIF Image Extension + AV1 Video Extension)"
            ),
            OptionalFormat::JpegXl => concat!(
                "JPEG XL is not decoded by this build; install the optional 'codec' pack (6.08 MiB) with `",
                codec_pack_install!(),
                "`, or use an OS codec (Windows JPEG XL Image Extension)"
            ),
            OptionalFormat::Psd => concat!(
                "PSD/PSB merged composite preview is not decoded by this build; install the optional 'codec' pack (6.08 MiB) with `",
                codec_pack_install!(),
                "` (composite only, 8/16-bit RGB and grayscale; no layer, text or full PSD editing)"
            ),
            OptionalFormat::Svg => concat!(
                "SVG/SVGZ static raster preview is not decoded by this build; install the optional 'codec' pack (6.08 MiB) with `",
                codec_pack_install!(),
                "` (static SVG only; scripts, external resources and network access disabled)"
            ),
            OptionalFormat::Raw => {
                "camera RAW is not decoded by this build; the planned 'raw' pack has no published build yet; use an OS codec (macOS ImageIO; Windows Raw Image Extension) or an external sidecar: LGPL RAW decoders never link into this binary"
            }
        }
    }

    /// The structured error every decode entry point returns for this format.
    pub fn error(self) -> DecodeError {
        DecodeError::UnsupportedFormat {
            format: self.name(),
            hint: self.hint(),
        }
    }
}

/// Extensions that mark a TIFF-based container as camera RAW rather than plain TIFF.
const RAW_TIFF_EXTENSIONS: &[&str] = &[
    "3fr", "ari", "arw", "cr2", "dcr", "dng", "erf", "iiq", "kdc", "mef", "mos", "nef", "nrw",
    "orf", "pef", "raw", "rw2", "rwl", "sr2", "srf", "srw",
];

/// JPEG XL container signature: a 12-byte box `\0\0\0\x0cJXL \r\n\x87\n`.
const JXL_CONTAINER_SIGNATURE: [u8; 12] = [
    0x00, 0x00, 0x00, 0x0C, b'J', b'X', b'L', b' ', 0x0D, 0x0A, 0x87, 0x0A,
];

fn is_jxl(bytes: &[u8]) -> bool {
    bytes.starts_with(&JXL_CONTAINER_SIGNATURE) || bytes.starts_with(&[0xFF, 0x0A])
}

/// Classify an ISO base media file (`ftyp` box): HEIC/HEIF, AVIF or Canon CR3 RAW.
fn classify_ftyp(bytes: &[u8]) -> Option<OptionalFormat> {
    if bytes.len() < 16 || &bytes[4..8] != b"ftyp" {
        return None;
    }
    let box_size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    // Major brand at 8..12, minor version at 12..16, then 4-byte compatible brands.
    let end = box_size.clamp(16, bytes.len());
    let compatible = &bytes[16..end];
    let (chunks, _) = compatible.as_chunks::<4>();
    let mut crx = false;
    let mut avif = false;
    let mut heif = false;
    let brands = std::iter::once(&bytes[8..12]).chain(chunks.iter().map(|chunk| chunk.as_slice()));
    for brand in brands {
        if brand == b"crx " || brand == b"crx\0" {
            crx = true;
        } else if brand == b"avif" || brand == b"avis" {
            avif = true;
        } else if matches!(
            brand,
            b"heic"
                | b"heix"
                | b"hevc"
                | b"hevx"
                | b"heim"
                | b"heis"
                | b"hevm"
                | b"hevs"
                | b"mif1"
                | b"msf1"
        ) {
            heif = true;
        }
    }
    if crx {
        Some(OptionalFormat::Raw)
    } else if avif {
        Some(OptionalFormat::Avif)
    } else if heif {
        Some(OptionalFormat::Heic)
    } else {
        None
    }
}

/// Camera RAW containers that are identifiable from magic bytes alone, plus TIFF-based RAW
/// formats identified by a RAW extension (`.cr2`, `.nef`, `.dng`, ...).
fn is_raw(bytes: &[u8], extension: Option<&str>) -> bool {
    if bytes.starts_with(b"FUJIFILMCCD-RAW ")
        || bytes.starts_with(b"FOVb")
        || bytes.starts_with(b"\0MRM")
    {
        return true;
    }
    let tiff_based = bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*");
    tiff_based && extension.is_some_and(|ext| RAW_TIFF_EXTENSIONS.contains(&ext))
}

/// Sniff header bytes (and an optional lowercase extension without the dot) for an optional
/// format family. Returns `None` for formats outside this list (including JPEG and PNG).
/// Static SVG header (`<svg`, optionally after an XML declaration) or gzip-compressed
/// SVGZ identified by gzip magic plus the `.svgz` extension.
fn is_svg(bytes: &[u8], extension: Option<&str>) -> bool {
    if bytes.starts_with(&[0x1F, 0x8B]) {
        return extension == Some("svgz");
    }
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(256)]);
    head.to_ascii_lowercase().contains("<svg")
}

pub fn sniff_format(bytes: &[u8], extension: Option<&str>) -> Option<OptionalFormat> {
    if bytes.starts_with(b"8BPS") {
        return Some(OptionalFormat::Psd);
    }
    if is_svg(bytes, extension) {
        return Some(OptionalFormat::Svg);
    }
    if is_jxl(bytes) {
        return Some(OptionalFormat::JpegXl);
    }
    if let Some(format) = classify_ftyp(bytes) {
        return Some(format);
    }
    if is_raw(bytes, extension) {
        return Some(OptionalFormat::Raw);
    }
    None
}

/// Read the first [`SNIFF_BYTES`] of `path` and sniff it. Opening or reading errors are
/// returned as [`DecodeError::Io`] so the existing error contract for missing files holds.
pub fn sniff_path(path: &Path) -> Result<Option<OptionalFormat>, DecodeError> {
    let mut head = Vec::with_capacity(SNIFF_BYTES);
    std::fs::File::open(path)?
        .take(SNIFF_BYTES as u64)
        .read_to_end(&mut head)?;
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase());
    Ok(sniff_format(&head, extension.as_deref()))
}

/// One row of the `peekaboo formats` capability report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FormatCapability {
    /// Format family name.
    pub format: &'static str,
    /// Lowercase file extensions without the dot.
    pub extensions: &'static [&'static str],
    /// Decoder route: `builtin` (linked into this build) or `optional` (OS codec or codec pack).
    pub decoder: &'static str,
    /// Whether this build can decode the format right now.
    pub available: bool,
    /// Why the format is unavailable and where a decoder can come from; omitted when available.
    #[serde(skip_serializing_if = "is_empty_hint")]
    pub hint: &'static str,
}

fn is_empty_hint(hint: &&'static str) -> bool {
    hint.is_empty()
}

const fn builtin(format: &'static str, extensions: &'static [&'static str]) -> FormatCapability {
    FormatCapability {
        format,
        extensions,
        decoder: "builtin",
        available: true,
        hint: "",
    }
}

fn optional(format: OptionalFormat, extensions: &'static [&'static str]) -> FormatCapability {
    FormatCapability {
        format: format.name(),
        extensions,
        decoder: "optional",
        available: false,
        hint: format.hint(),
    }
}

fn optional_with_packs(
    format: OptionalFormat,
    extensions: &'static [&'static str],
    available_packs: &[String],
) -> FormatCapability {
    if pack_for_format(format.name()).is_some_and(|pack| available_packs.iter().any(|p| p == pack))
    {
        FormatCapability {
            format: format.name(),
            extensions,
            decoder: "pack",
            available: true,
            hint: "",
        }
    } else {
        optional(format, extensions)
    }
}

/// Built-in and optional format families with their decoder route and availability.
///
/// With no installed packs, `available` is a build-time fact. Callers that know which packs
/// are currently available (for example `peekaboo formats` reading the local pack store)
/// can pass those names to [`format_capabilities_for_packs`] for a runtime capability report.
pub fn format_capabilities() -> Vec<FormatCapability> {
    format_capabilities_for_packs(&[])
}

/// Capability report reflecting a set of currently available runtime packs (FMT-05).
/// Never invokes a pack or the network: `available_packs` comes from the local pack status.
pub fn format_capabilities_for_packs(available_packs: &[String]) -> Vec<FormatCapability> {
    vec![
        builtin("JPEG", &["jpg", "jpeg"]),
        builtin("PNG", &["png"]),
        optional_with_packs(OptionalFormat::Heic, &["heic", "heif"], available_packs),
        optional_with_packs(OptionalFormat::Avif, &["avif"], available_packs),
        optional_with_packs(OptionalFormat::JpegXl, &["jxl"], available_packs),
        optional_with_packs(OptionalFormat::Psd, &["psd", "psb"], available_packs),
        optional_with_packs(OptionalFormat::Svg, &["svg", "svgz"], available_packs),
        optional_with_packs(
            OptionalFormat::Raw,
            &[
                "3fr", "ari", "arw", "cr2", "cr3", "dcr", "dng", "erf", "iiq", "kdc", "mef", "mos",
                "nef", "nrw", "orf", "pef", "raf", "raw", "rw2", "rwl", "sr2", "srf", "srw", "x3f",
            ],
            available_packs,
        ),
    ]
}

/// Format families provided by an available runtime pack, for `peekaboo pack status`.
pub fn formats_for_pack(pack: &str) -> Vec<&'static str> {
    format_capabilities_for_packs(&[pack.to_owned()])
        .into_iter()
        .filter(|cap| cap.decoder == "pack")
        .map(|cap| cap.format)
        .collect()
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
    fn sniff_heic_avif_and_cr3_from_the_ftyp_box() {
        assert_eq!(
            sniff_format(&ftyp(b"heic", &[b"mif1", b"heic"]), Some("heic")),
            Some(OptionalFormat::Heic)
        );
        assert_eq!(
            sniff_format(&ftyp(b"avif", &[b"avif", b"mif1", b"miaf"]), Some("avif")),
            Some(OptionalFormat::Avif)
        );
        // Generic HEIF major brand: the compatible brands decide between AVIF and HEIC.
        assert_eq!(
            sniff_format(&ftyp(b"mif1", &[b"avif", b"miaf"]), Some("heic")),
            Some(OptionalFormat::Avif)
        );
        assert_eq!(
            sniff_format(&ftyp(b"mif1", &[b"heic"]), Some("heic")),
            Some(OptionalFormat::Heic)
        );
        // Canon CR3 uses the same container with the `crx ` brand.
        assert_eq!(
            sniff_format(&ftyp(b"crx ", &[b"isom", b"crx "]), Some("cr3")),
            Some(OptionalFormat::Raw)
        );
        // Unrelated ISO-BMFF files (MP4) are not claimed.
        assert_eq!(
            sniff_format(&ftyp(b"isom", &[b"mp41", b"avc1"]), Some("mp4")),
            None
        );
    }

    #[test]
    fn sniff_jpeg_xl_container_and_naked_codestream() {
        let mut container = JXL_CONTAINER_SIGNATURE.to_vec();
        container.extend_from_slice(&[0; 16]);
        assert_eq!(
            sniff_format(&container, Some("jxl")),
            Some(OptionalFormat::JpegXl)
        );
        assert_eq!(
            sniff_format(&[0xFF, 0x0A, 0x00, 0x01], Some("jxl")),
            Some(OptionalFormat::JpegXl)
        );
        // JPEG (FF D8 FF) must never be confused with the JPEG XL codestream (FF 0A).
        assert_eq!(
            sniff_format(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 0], Some("jpg")),
            None
        );
    }

    #[test]
    fn sniff_raw_magic_and_tiff_extensions() {
        assert_eq!(
            sniff_format(b"FUJIFILMCCD-RAW 0200", Some("raf")),
            Some(OptionalFormat::Raw)
        );
        assert_eq!(
            sniff_format(b"FOVb0001", Some("x3f")),
            Some(OptionalFormat::Raw)
        );
        let tiff = [b'I', b'I', 0x2A, 0x00, 0x08, 0x00, 0x00, 0x00];
        assert_eq!(sniff_format(&tiff, Some("nef")), Some(OptionalFormat::Raw));
        assert_eq!(sniff_format(&tiff, Some("dng")), Some(OptionalFormat::Raw));
        // Plain TIFF (or TIFF without a RAW extension) is left to the normal decoder path.
        assert_eq!(sniff_format(&tiff, Some("tif")), None);
        assert_eq!(sniff_format(&tiff, None), None);
    }

    #[test]
    fn supported_and_too_short_inputs_are_not_claimed() {
        assert_eq!(sniff_format(&[], None), None);
        assert_eq!(sniff_format(&[0xFF], Some("jpg")), None);
        assert_eq!(
            sniff_format(
                &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A],
                Some("png")
            ),
            None
        );
    }

    #[test]
    fn sniff_psd_and_psb_from_the_8bps_signature() {
        assert_eq!(
            sniff_format(b"8BPS\x00\x01", Some("psd")),
            Some(OptionalFormat::Psd)
        );
        assert_eq!(
            sniff_format(b"8BPS\x00\x02", Some("psb")),
            Some(OptionalFormat::Psd)
        );
        assert_eq!(sniff_format(b"8BPS", None), Some(OptionalFormat::Psd));
        assert_eq!(
            sniff_format(b"8BPS", Some("png")),
            Some(OptionalFormat::Psd)
        );
    }

    #[test]
    fn sniff_svg_and_svgz_headers() {
        assert_eq!(
            sniff_format(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>", Some("svg")),
            Some(OptionalFormat::Svg)
        );
        assert_eq!(
            sniff_format(b"<?xml version=\"1.0\"?><SVG/>", Some("svg")),
            Some(OptionalFormat::Svg)
        );
        assert_eq!(
            sniff_format(&[0x1F, 0x8B, 0x08], Some("svgz")),
            Some(OptionalFormat::Svg)
        );
        assert_eq!(sniff_format(&[0x1F, 0x8B, 0x08], Some("gz")), None);
        assert_eq!(sniff_format(b"<html>svg</html>", Some("html")), None);
    }

    #[test]
    fn capability_report_lists_builtin_and_optional_formats() {
        let caps = format_capabilities();
        let jpeg = caps.iter().find(|c| c.format == "JPEG").unwrap();
        assert!(jpeg.available && jpeg.decoder == "builtin" && jpeg.hint.is_empty());
        let png = caps.iter().find(|c| c.format == "PNG").unwrap();
        assert!(png.available && png.decoder == "builtin");
        for name in ["HEIC", "AVIF", "JPEG XL", "PSD/PSB", "SVG", "RAW"] {
            let row = caps.iter().find(|c| c.format == name).unwrap();
            assert_eq!(row.decoder, "optional");
            assert!(!row.available);
            assert!(!row.hint.is_empty(), "{name} needs a decoder hint");
            assert!(!row.extensions.is_empty());
        }
        assert_eq!(
            caps.iter()
                .find(|c| c.format == "PSD/PSB")
                .unwrap()
                .extensions,
            &["psd", "psb"]
        );
        assert_eq!(
            caps.iter().find(|c| c.format == "SVG").unwrap().extensions,
            &["svg", "svgz"]
        );
    }

    #[test]
    fn formats_report_reflects_installed_codec_pack() {
        let with_pack = format_capabilities_for_packs(&[CODEC_PACK.to_owned()]);
        for name in ["HEIC", "AVIF", "JPEG XL", "PSD/PSB", "SVG"] {
            let row = with_pack.iter().find(|c| c.format == name).unwrap();
            assert_eq!(row.decoder, "pack", "{name}");
            assert!(row.available, "{name}");
            assert!(row.hint.is_empty(), "{name}");
        }
        let raw = with_pack.iter().find(|c| c.format == "RAW").unwrap();
        assert!(!raw.available && raw.decoder == "optional");
        assert_eq!(
            formats_for_pack(CODEC_PACK),
            vec!["HEIC", "AVIF", "JPEG XL", "PSD/PSB", "SVG"]
        );
        assert_eq!(formats_for_pack("raw"), vec!["RAW"]);
        assert!(formats_for_pack("nonexistent").is_empty());
    }

    #[test]
    fn optional_hints_name_the_pack_size_and_one_install_command() {
        for format in [
            OptionalFormat::Heic,
            OptionalFormat::Avif,
            OptionalFormat::JpegXl,
        ] {
            let hint = format.hint();
            assert!(hint.contains("'codec' pack"), "{hint}");
            assert!(hint.contains("6.08 MiB"), "{hint}");
            assert!(hint.contains(codec_pack_install!()), "{hint}");
            assert_eq!(
                hint.matches(codec_pack_install!()).count(),
                1,
                "hint must carry exactly one install command: {hint}"
            );
        }
        let psd = OptionalFormat::Psd.hint();
        assert!(psd.contains("'codec' pack"), "{psd}");
        assert!(psd.contains("composite only"), "{psd}");
        assert!(psd.contains("no layer, text or full PSD editing"), "{psd}");
        assert_eq!(
            psd.matches(codec_pack_install!()).count(),
            1,
            "hint must carry exactly one install command: {psd}"
        );
        let svg = OptionalFormat::Svg.hint();
        assert!(svg.contains("'codec' pack"), "{svg}");
        assert!(
            svg.contains("scripts, external resources and network access disabled"),
            "{svg}"
        );
        assert_eq!(svg.matches(codec_pack_install!()).count(), 1, "{svg}");
        let raw = OptionalFormat::Raw.hint();
        assert!(raw.contains("'raw' pack"), "{raw}");
        assert!(
            !raw.contains("build.sh") && !raw.contains("build.ps1"),
            "no fake install command for an unpublished pack: {raw}"
        );
    }

    #[test]
    fn pack_reasons_name_pack_size_and_one_command() {
        for format in ["HEIC", "AVIF", "JPEG XL", "PSD/PSB", "SVG"] {
            let reason = pack_unavailable_reason(format);
            assert!(
                reason.contains("codec pack 'codec' is not installed"),
                "{reason}"
            );
            assert!(reason.contains(CODEC_PACK_SIZE), "{reason}");
            assert!(reason.contains(CODEC_PACK_INSTALL), "{reason}");
            assert_eq!(reason.matches(CODEC_PACK_INSTALL).count(), 1, "{reason}");
        }
        let raw = pack_unavailable_reason("RAW");
        assert!(raw.contains("codec pack 'raw' is not installed"), "{raw}");
        assert!(raw.contains("planned"), "{raw}");
        assert!(
            !raw.contains("build.sh") && !raw.contains("build.ps1") && !raw.contains("MiB"),
            "no invented size or command for RAW: {raw}"
        );
        assert_eq!(
            pack_unavailable_reason("JPEG"),
            "no codec pack provides this format"
        );
        assert_eq!(pack_for_format("PNG"), None);
        assert_eq!(pack_for_format("HEIC"), Some(CODEC_PACK));
        assert_eq!(pack_for_format("PSD/PSB"), Some(CODEC_PACK));
        assert_eq!(pack_for_format("SVG"), Some(CODEC_PACK));
    }
}
